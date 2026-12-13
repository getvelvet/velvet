//! Hardened, SHA-256-verified plugin installer & atomic hot-reload transaction.
//!
//! Shared by both the CLI (`velvet-brain plugin install|remove`) and the
//! setup-authenticated HTTP API (`/api/v1/setup/plugins`).
//!
//! Security invariants:
//! - Remote installs strictly require public HTTPS (port 443, no credentials,
//!   no `%`-encoded paths, no fragment), `PublicOnlyResolver` + `.no_proxy()`,
//!   per-hop redirect validation (max 5 hops), exact HTTP 200, and bounded size.
//! - Remote bytes are NEVER extracted, inspected, or loaded without passing
//!   constant-time SHA-256 verification against either an explicit digest or a
//!   verified sibling `SHA256SUMS.txt` manifest.
//! - Every component is pre-validated in an isolated `PluginHost` with a
//!   deny-all `HttpTransport` and empty `SecretConfig`, both standalone and
//!   merged with the existing installed plugin inventory, enforcing
//!   `meta.id == filename_stem` and zero silent ID collisions. Next to a
//!   running brain that host is a validation sibling of the live one: it
//!   shares the live engine (so a component is compiled once, not once per
//!   stage) and nothing else.
//! - Activation uses `PluginHost::reload_components_checked` with automatic
//!   backup restoration and route rollback on failure.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::future::Future;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use reqwest::StatusCode;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex as AsyncMutex;
use url::{Host, Url};
use velvet_plugins::{
    CompileCache, HttpTransport, LoadedPluginInfo, MAX_PLUGIN_FILE_BYTES, MAX_PLUGINS,
    OutboundRequest, OutboundResponse, PluginHost, SecretConfig,
};
use velvet_proto::net::{is_local_hostname, is_public_ip};

use crate::BrainState;
use crate::cli::archive::{
    self, MAX_SHA256SUMS_BYTES, PLUGIN_SUFFIX, WASM_COMPONENT_MAGIC, checked_plugin_filename,
    checked_plugin_id,
};

pub(crate) const MAX_PLUGIN_DOWNLOAD_BYTES: u64 = 20 * 1024 * 1024;
pub(crate) const MAX_PLUGIN_UNPACKED_BYTES: u64 = archive::MAX_PLUGIN_UNPACKED_BYTES;
pub(crate) const PLUGIN_INSTALLS_PER_WINDOW: usize = 6;
pub(crate) const PLUGIN_RATE_WINDOW: Duration = Duration::from_secs(10 * 60);
pub(crate) const BUNDLED_CORE_PLUGINS: &[&str] = &["tmdb", "trakt", "anilist"];

pub(crate) type Components = BTreeMap<String, Vec<u8>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationMode {
    ExplicitSha256,
    #[serde(rename = "sha256sums_sibling")]
    Sha256SumsSibling,
    LocalPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallPolicy {
    /// Setup HTTP API: remote HTTPS only, protects bundled core plugins, checks addon collisions.
    HttpSetup,
    /// Host CLI: allows local paths and updating core plugins on disk.
    HostCli,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupPluginView {
    pub id: String,
    pub filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abi: Option<String>,
    pub roles: Vec<String>,
    pub allowed_hosts: Vec<String>,
    pub bundled: bool,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInstallOutcome {
    pub installed: Vec<SetupPluginView>,
    pub filenames: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub verification: VerificationMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    pub reloaded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginInstallError {
    InvalidUrl(&'static str),
    ChecksumMismatch,
    SumsUnavailable(&'static str),
    DownloadFailed(Option<u16>),
    TooLarge,
    InvalidArchive(&'static str),
    NotAComponent(&'static str),
    IdMismatch { filename: String, declared: String },
    IdReserved(String),
    IdCollision(String),
    PluginLimit,
    PluginBundled(String),
    NotFound(String),
    InstallInProgress,
    RolledBack(&'static str),
    RollbackFailed,
    Storage(String),
}

impl PluginInstallError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "INVALID_URL",
            Self::ChecksumMismatch => "CHECKSUM_MISMATCH",
            Self::SumsUnavailable(_) => "SUMS_UNAVAILABLE",
            Self::DownloadFailed(_) => "DOWNLOAD_FAILED",
            Self::TooLarge => "TOO_LARGE",
            Self::InvalidArchive(_) => "INVALID_ARCHIVE",
            Self::NotAComponent(_) => "NOT_A_COMPONENT",
            Self::IdMismatch { .. } => "ID_MISMATCH",
            Self::IdReserved(_) => "ID_RESERVED",
            Self::IdCollision(_) => "ID_COLLISION",
            Self::PluginLimit => "PLUGIN_LIMIT",
            Self::PluginBundled(_) => "PLUGIN_BUNDLED",
            Self::NotFound(_) => "PLUGIN_NOT_FOUND",
            Self::InstallInProgress => "INSTALL_IN_PROGRESS",
            Self::RolledBack(_) => "ROLLED_BACK",
            Self::RollbackFailed => "ROLLBACK_FAILED",
            Self::Storage(_) => "STORAGE_ERROR",
        }
    }

    pub(crate) fn hint(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => {
                "Provide a public HTTPS URL (port 443, no credentials or percent-encoding) ending in .component.wasm, .tar.gz, .tgz, or .zip."
            }
            Self::ChecksumMismatch => {
                "Verify the expected SHA-256 digest and re-download from a trusted publisher."
            }
            Self::SumsUnavailable(_) => {
                "Supply an explicit 64-character hex sha256 digest, or host a sibling SHA256SUMS.txt file in the same directory."
            }
            Self::DownloadFailed(_) => "Verify the URL is reachable and returns HTTP 200 OK.",
            Self::TooLarge => "Plugin downloads are capped at 20 MiB (16 MiB per component).",
            Self::InvalidArchive(_) => {
                "Ensure the archive is a valid .tar.gz, .tgz, or .zip containing .component.wasm files without symlinks or traversal."
            }
            Self::NotAComponent(_) => {
                "Ensure every file is a valid Velvet WIT Wasm component (.component.wasm)."
            }
            Self::IdMismatch { .. } => {
                "The component filename stem must match its declared plugin metadata id."
            }
            Self::IdReserved(_) => {
                "Bundled core plugins and credential-bearing provider-pack plugin IDs are managed via velvet-brain update or the host CLI."
            }
            Self::IdCollision(_) => {
                "Choose a plugin id that does not collide with an existing plugin or custom addon."
            }
            Self::PluginLimit => "Remove an unused plugin before installing more.",
            Self::PluginBundled(_) => {
                "Core bundled plugins cannot be removed via the web setup API; manage them on the Brain host."
            }
            Self::NotFound(_) => "List installed plugins with GET /api/v1/setup/plugins.",
            Self::InstallInProgress => "Wait for the current plugin operation to finish and retry.",
            Self::RolledBack(_) => {
                "The previous plugin set was automatically restored; check the component package."
            }
            Self::RollbackFailed => {
                "Inspect the Brain logs and plugins directory on the host to finish recovery."
            }
            Self::Storage(_) => "Check permissions and free space on the Brain plugins directory.",
        }
    }
}

impl std::fmt::Display for PluginInstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(msg) => f.write_str(msg),
            Self::ChecksumMismatch => f.write_str("SHA-256 mismatch: checksum verification failed"),
            Self::SumsUnavailable(msg) => f.write_str(msg),
            Self::DownloadFailed(Some(status)) => {
                write!(f, "remote plugin download failed (HTTP {status})")
            }
            Self::DownloadFailed(None) => f.write_str("remote plugin download failed"),
            Self::TooLarge => f.write_str("remote plugin download exceeds the size limit"),
            Self::InvalidArchive(msg) => f.write_str(msg),
            Self::NotAComponent(msg) => f.write_str(msg),
            Self::IdMismatch { filename, declared } => write!(
                f,
                "component filename '{filename}' does not match declared plugin id '{declared}'"
            ),
            Self::IdReserved(id) => {
                write!(
                    f,
                    "plugin id '{id}' is reserved for host-managed core or credential-bearing plugins"
                )
            }
            Self::IdCollision(id) => {
                write!(
                    f,
                    "plugin id '{id}' collides with an existing plugin or custom addon"
                )
            }
            Self::PluginLimit => {
                write!(
                    f,
                    "plugin directory would exceed the {MAX_PLUGINS}-component limit"
                )
            }
            Self::PluginBundled(id) => {
                write!(f, "bundled core plugin '{id}' cannot be removed over HTTP")
            }
            Self::NotFound(id) => write!(f, "plugin '{id}' is not installed"),
            Self::InstallInProgress => {
                f.write_str("another plugin install or removal is already in progress")
            }
            Self::RolledBack(msg) => {
                write!(f, "plugin activation failed and was rolled back: {msg}")
            }
            Self::RollbackFailed => {
                f.write_str("plugin activation failed and automatic rollback could not complete")
            }
            Self::Storage(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PluginInstallError {}

/// Abstract remote fetcher so E2E tests can inject a loopback fixture transport
/// while keeping URL validation, SHA-256 verification, archive parsing, Wasmtime
/// validation, and atomic rollback 100% real (with zero production bypasses).
pub trait ArtifactFetcher: Send + Sync {
    fn fetch<'a>(
        &'a self,
        url: &'a Url,
        max_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, PluginInstallError>> + Send + 'a>>;
}

pub struct PublicHttpsFetcher;

impl ArtifactFetcher for PublicHttpsFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a Url,
        max_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, PluginInstallError>> + Send + 'a>> {
        Box::pin(async move { download_public_https(url, max_bytes).await })
    }
}

pub(crate) struct PluginInstallService {
    lock: AsyncMutex<()>,
    rate: Mutex<VecDeque<Instant>>,
    fetcher: Arc<dyn ArtifactFetcher>,
}

impl Default for PluginInstallService {
    fn default() -> Self {
        Self::new(Arc::new(PublicHttpsFetcher))
    }
}

impl PluginInstallService {
    pub(crate) fn new(fetcher: Arc<dyn ArtifactFetcher>) -> Self {
        Self {
            lock: AsyncMutex::new(()),
            rate: Mutex::new(VecDeque::new()),
            fetcher,
        }
    }

    pub(crate) async fn acquire_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lock.lock().await
    }

    pub(crate) fn allow_http_install(&self) -> bool {
        let now = Instant::now();
        let cutoff = now.checked_sub(PLUGIN_RATE_WINDOW).unwrap_or(now);
        let mut ring = self.rate.lock().unwrap_or_else(|e| e.into_inner());
        while ring.front().is_some_and(|t| *t < cutoff) {
            ring.pop_front();
        }
        if ring.len() >= PLUGIN_INSTALLS_PER_WINDOW {
            return false;
        }
        ring.push_back(now);
        true
    }
}

/// Zero-egress transport used during pre-activation Wasmtime component validation
/// so untrusted guest initialization can never make outbound network calls.
struct DenyAllTransport;

/// Outbound requests refused by [`DenyAllTransport`] since process start.
static VALIDATION_EGRESS_ATTEMPTS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// How many outbound requests plugin validation has refused in this process.
/// A component that passes validation must leave this untouched; benchmarks
/// and tests assert on it.
#[doc(hidden)]
pub fn validation_egress_attempts() -> u64 {
    VALIDATION_EGRESS_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed)
}

impl HttpTransport for DenyAllTransport {
    fn send(
        &self,
        _req: OutboundRequest,
    ) -> Pin<Box<dyn Future<Output = Result<OutboundResponse, String>> + Send + 'static>> {
        VALIDATION_EGRESS_ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Box::pin(async { Err("network access is disabled during plugin validation".into()) })
    }
}

pub(crate) fn is_bundled_core_plugin(id: &str) -> bool {
    BUNDLED_CORE_PLUGINS.contains(&id)
}

/// Plugin IDs reserved against remote installation over the setup HTTP API:
/// bundled core catalog plugins, trusted curation (`seadex`), and any plugin ID
/// matching a credential slot (which automatically receives host-injected
/// provider API tokens in `velvet_plugins::policy`).
pub(crate) fn is_reserved_http_plugin_id(id: &str) -> bool {
    is_bundled_core_plugin(id) || id == "seadex" || velvet_plugins::is_known_slot(id)
}

pub(crate) fn is_public_https_443(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && match url.host() {
            Some(Host::Domain(name)) => {
                !is_local_hostname(name.to_ascii_lowercase().trim_end_matches('.'))
            }
            Some(Host::Ipv4(ip)) => is_public_ip(ip.into()),
            Some(Host::Ipv6(ip)) => is_public_ip(ip.into()),
            None => false,
        }
}

pub(crate) fn parse_sha256_hex(raw: &str) -> Result<[u8; 32], PluginInstallError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PluginInstallError::InvalidUrl(
            "sha256 must be exactly 64 hexadecimal characters",
        ));
    }
    let mut out = [0u8; 32];
    hex::decode_to_slice(trimmed, &mut out)
        .map_err(|_| PluginInstallError::InvalidUrl("sha256 must be valid hexadecimal"))?;
    Ok(out)
}

pub(crate) fn validate_remote_plugin_url(
    raw: &str,
    allow_query: bool,
) -> Result<(Url, String), PluginInstallError> {
    let url = Url::parse(raw.trim())
        .map_err(|_| PluginInstallError::InvalidUrl("invalid plugin download URL"))?;
    if !is_public_https_443(&url) {
        return Err(PluginInstallError::InvalidUrl(
            "plugin downloads require a public HTTPS URL on port 443 without credentials",
        ));
    }
    if url.fragment().is_some() {
        return Err(PluginInstallError::InvalidUrl(
            "plugin download URL must not contain a fragment",
        ));
    }
    if !allow_query && url.query().is_some() {
        return Err(PluginInstallError::InvalidUrl(
            "sibling SHA256SUMS.txt verification does not allow query strings; pass an explicit sha256 digest instead",
        ));
    }
    if url.path().contains('%') {
        return Err(PluginInstallError::InvalidUrl(
            "plugin download URL path must not contain percent-encoded characters",
        ));
    }
    if url.path().ends_with('/') {
        return Err(PluginInstallError::InvalidUrl(
            "plugin download URL must end with a component or archive filename",
        ));
    }
    let name = url
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .filter(|s| !s.is_empty())
        .ok_or(PluginInstallError::InvalidUrl(
            "plugin download URL is missing a filename",
        ))?
        .to_owned();
    if !is_supported_asset_name(&name) {
        return Err(PluginInstallError::InvalidUrl(
            "plugin filename must be a valid <id>.component.wasm, .tar.gz, .tgz, or .zip asset",
        ));
    }
    Ok((url, name))
}

fn is_tar_gz(name: &str) -> bool {
    name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

fn is_zip(name: &str) -> bool {
    name.ends_with(".zip")
}

fn is_archive_name(name: &str) -> bool {
    is_tar_gz(name) || is_zip(name)
}

fn is_supported_asset_name(name: &str) -> bool {
    if is_archive_name(name) {
        !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    } else {
        checked_plugin_filename(name).is_ok()
    }
}

pub(crate) fn derive_sibling_sha256sums_url(artifact_url: &Url) -> Result<Url, PluginInstallError> {
    let mut sums = artifact_url.clone();
    sums.set_query(None);
    sums.set_fragment(None);
    {
        let mut segs = sums
            .path_segments_mut()
            .map_err(|_| PluginInstallError::InvalidUrl("cannot derive SHA256SUMS.txt URL"))?;
        segs.pop();
        segs.push("SHA256SUMS.txt");
    }
    if !is_public_https_443(&sums) {
        return Err(PluginInstallError::InvalidUrl(
            "derived SHA256SUMS.txt URL is not public HTTPS",
        ));
    }
    Ok(sums)
}

fn safe_source_origin(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    format!("https://{host}{}", url.path())
}

async fn download_public_https(url: &Url, max_bytes: u64) -> Result<Vec<u8>, PluginInstallError> {
    if !is_public_https_443(url) {
        return Err(PluginInstallError::InvalidUrl(
            "plugin downloads require a public HTTPS URL on port 443 without credentials",
        ));
    }
    let client = velvet_artwork::public_client_builder()
        .https_only(true)
        .referer(false)
        .no_proxy()
        .no_gzip()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(60))
        .redirect(Policy::custom(|hop| {
            // Allow at most 5 redirect hops, re-checking public HTTPS + port 443 on every hop.
            if hop.previous().len() < 5 && is_public_https_443(hop.url()) {
                hop.follow()
            } else {
                hop.error("plugin download redirect refused")
            }
        }))
        .build()
        .map_err(|_| PluginInstallError::DownloadFailed(None))?;

    let mut response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|_| PluginInstallError::DownloadFailed(None))?;

    if response.status() != StatusCode::OK {
        return Err(PluginInstallError::DownloadFailed(Some(
            response.status().as_u16(),
        )));
    }
    if response.content_length().unwrap_or(0) > max_bytes {
        return Err(PluginInstallError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| PluginInstallError::DownloadFailed(None))?
    {
        if (bytes.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
            return Err(PluginInstallError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn extract_verified_components(
    name: &str,
    bytes: Vec<u8>,
) -> Result<Components, PluginInstallError> {
    if is_tar_gz(name) {
        let components = archive::extract_plugin_tar_gz(&bytes).map_err(|_| {
            PluginInstallError::InvalidArchive("invalid or unsafe .tar.gz plugin archive")
        })?;
        if components.is_empty() {
            return Err(PluginInstallError::InvalidArchive(
                "archive contains no .component.wasm files",
            ));
        }
        return Ok(components);
    }
    if is_zip(name) {
        let components = archive::extract_plugin_zip(&bytes).map_err(|_| {
            PluginInstallError::InvalidArchive("invalid or unsafe .zip plugin archive")
        })?;
        if components.is_empty() {
            return Err(PluginInstallError::InvalidArchive(
                "zip archive contains no .component.wasm files",
            ));
        }
        return Ok(components);
    }
    checked_plugin_filename(name)
        .map_err(|_| PluginInstallError::InvalidArchive("expected a .component.wasm filename"))?;
    if bytes.len() as u64 > MAX_PLUGIN_FILE_BYTES {
        return Err(PluginInstallError::TooLarge);
    }
    if !bytes.starts_with(WASM_COMPONENT_MAGIC) {
        return Err(PluginInstallError::NotAComponent(
            "binary is not a loadable Velvet component (invalid Wasm component header)",
        ));
    }
    let mut map = Components::new();
    map.insert(name.to_owned(), bytes);
    Ok(map)
}

async fn fetch_and_verify_remote(
    fetcher: &dyn ArtifactFetcher,
    raw_url: &str,
    explicit_sha256: Option<[u8; 32]>,
) -> Result<(Components, String, VerificationMode, String), PluginInstallError> {
    let (url, asset_name) = validate_remote_plugin_url(raw_url, explicit_sha256.is_some())?;
    let source_origin = safe_source_origin(&url);

    let (expected_digest, verification) = match explicit_sha256 {
        Some(digest) => (digest, VerificationMode::ExplicitSha256),
        None => {
            let sums_url = derive_sibling_sha256sums_url(&url)?;
            let sums_bytes = fetcher
                .fetch(&sums_url, MAX_SHA256SUMS_BYTES as u64)
                .await
                .map_err(|err| match err {
                    PluginInstallError::TooLarge => {
                        PluginInstallError::SumsUnavailable("sibling SHA256SUMS.txt exceeds 64 KiB")
                    }
                    _ => PluginInstallError::SumsUnavailable(
                        "sibling SHA256SUMS.txt is unavailable; pass an explicit sha256 digest",
                    ),
                })?;
            let parsed = archive::parse_sha256sums(&sums_bytes, &asset_name).map_err(|_| {
                PluginInstallError::SumsUnavailable(
                    "sibling SHA256SUMS.txt does not contain a valid unique entry for this asset",
                )
            })?;
            (parsed, VerificationMode::Sha256SumsSibling)
        }
    };

    let raw_bytes = fetcher.fetch(&url, MAX_PLUGIN_DOWNLOAD_BYTES).await?;
    let actual_digest: [u8; 32] = Sha256::digest(&raw_bytes).into();
    if !bool::from(actual_digest.ct_eq(&expected_digest)) {
        return Err(PluginInstallError::ChecksumMismatch);
    }

    let components = extract_verified_components(&asset_name, raw_bytes)?;
    Ok((
        components,
        hex::encode(actual_digest),
        verification,
        source_origin,
    ))
}

/// Read local `.component.wasm`, `.tar.gz`, `.tgz`, `.zip`, or directory (Host CLI only).
pub(crate) fn load_local_source_components(
    source: &Path,
    explicit_sha256: Option<[u8; 32]>,
) -> Result<(Components, Option<String>), PluginInstallError> {
    if source.is_dir() {
        if explicit_sha256.is_some() {
            return Err(PluginInstallError::InvalidUrl(
                "--sha256 requires a single component file or archive, not a directory",
            ));
        }
        return Ok((read_local_directory(source)?, None));
    }
    let name =
        source
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(PluginInstallError::InvalidArchive(
                "expected a valid plugin filename",
            ))?;
    if !is_supported_asset_name(name) {
        return Err(PluginInstallError::InvalidArchive(
            "expected a <id>.component.wasm, .tar.gz, .tgz, or .zip file",
        ));
    }
    let bytes = read_regular_file_bounded(source, MAX_PLUGIN_DOWNLOAD_BYTES)?;
    let actual_digest: [u8; 32] = Sha256::digest(&bytes).into();
    if let Some(expected) = explicit_sha256
        && !bool::from(actual_digest.ct_eq(&expected))
    {
        return Err(PluginInstallError::ChecksumMismatch);
    }
    let components = extract_verified_components(name, bytes)?;
    Ok((components, Some(hex::encode(actual_digest))))
}

fn read_regular_file_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, PluginInstallError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options
        .open(path)
        .map_err(|_| PluginInstallError::Storage("could not open local plugin source".into()))?;
    let meta = file
        .metadata()
        .map_err(|_| PluginInstallError::Storage("could not inspect local plugin source".into()))?;
    if !meta.is_file() {
        return Err(PluginInstallError::InvalidArchive(
            "plugin source must be a regular file",
        ));
    }
    if meta.len() > limit {
        return Err(PluginInstallError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PluginInstallError::Storage("could not read local plugin source".into()))?;
    if bytes.len() as u64 > limit {
        return Err(PluginInstallError::TooLarge);
    }
    Ok(bytes)
}

fn read_local_directory(dir: &Path) -> Result<Components, PluginInstallError> {
    let mut components = Components::new();
    let mut total: u64 = 0;
    let entries = fs::read_dir(dir).map_err(|_| {
        PluginInstallError::Storage("could not read plugin source directory".into())
    })?;
    for entry in entries {
        let entry = entry
            .map_err(|_| PluginInstallError::Storage("could not read directory entry".into()))?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str().filter(|n| n.ends_with(PLUGIN_SUFFIX)) else {
            continue;
        };
        checked_plugin_filename(name)
            .map_err(|_| PluginInstallError::InvalidArchive("invalid component filename"))?;
        if !entry
            .file_type()
            .map_err(|_| PluginInstallError::Storage("stat directory entry failed".into()))?
            .is_file()
        {
            return Err(PluginInstallError::InvalidArchive(
                "component entry must be a regular file",
            ));
        }
        let remaining = MAX_PLUGIN_UNPACKED_BYTES.saturating_sub(total);
        let bytes = read_regular_file_bounded(&entry.path(), MAX_PLUGIN_FILE_BYTES.min(remaining))?;
        if !bytes.starts_with(WASM_COMPONENT_MAGIC) {
            return Err(PluginInstallError::NotAComponent(
                "file is not a Wasm Component Model binary",
            ));
        }
        total = total.saturating_add(bytes.len() as u64);
        if components.len() >= MAX_PLUGINS {
            return Err(PluginInstallError::PluginLimit);
        }
        if components.insert(name.to_owned(), bytes).is_some() {
            return Err(PluginInstallError::InvalidArchive(
                "duplicate component filename",
            ));
        }
    }
    if components.is_empty() {
        return Err(PluginInstallError::InvalidArchive(
            "directory contains no .component.wasm files",
        ));
    }
    Ok(components)
}

pub(crate) fn component_files(dir: &Path) -> Result<Vec<String>, PluginInstallError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(PluginInstallError::Storage(
                "could not read plugins directory".into(),
            ));
        }
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|_| PluginInstallError::Storage("could not read plugins entry".into()))?;
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(PLUGIN_SUFFIX) {
                files.push(name);
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

pub(crate) fn sanitize_display(raw: &str) -> String {
    raw.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{200E}'
                        | '\u{200F}'
                        | '\u{061C}'
                )
        })
        .take(128)
        .collect()
}

pub(crate) fn list_plugins_view(
    state: &BrainState,
) -> Result<Vec<SetupPluginView>, PluginInstallError> {
    let files = component_files(&state.config.plugins_dir)?;
    let loaded = state.plugins.loaded_plugins();
    let loaded_by_file: BTreeMap<String, LoadedPluginInfo> = loaded
        .into_iter()
        .filter_map(|p| {
            let fname = p.path.file_name()?.to_str()?.to_owned();
            Some((fname, p))
        })
        .collect();

    let mut out = Vec::new();
    let mut seen_files = HashSet::new();
    for filename in files {
        seen_files.insert(filename.clone());
        let stem = filename
            .strip_suffix(PLUGIN_SUFFIX)
            .unwrap_or(&filename)
            .to_owned();
        if let Some(info) = loaded_by_file.get(&filename) {
            out.push(SetupPluginView {
                id: info.id.clone(),
                filename,
                name: Some(sanitize_display(&info.name)),
                version: Some(sanitize_display(&info.version)),
                abi: Some(info.abi.clone()),
                roles: info.roles.clone(),
                allowed_hosts: info.allowed_hosts.clone(),
                bundled: is_bundled_core_plugin(&info.id),
                state: "loaded".into(),
            });
        } else {
            out.push(SetupPluginView {
                id: stem.clone(),
                filename,
                name: None,
                version: None,
                abi: None,
                roles: Vec::new(),
                allowed_hosts: Vec::new(),
                bundled: is_bundled_core_plugin(&stem),
                state: "unloaded".into(),
            });
        }
    }
    // Include any loaded plugin whose file wasn't in the regular-file scan (e.g. symlink).
    for (filename, info) in loaded_by_file {
        if !seen_files.contains(&filename) {
            out.push(SetupPluginView {
                id: info.id.clone(),
                filename,
                name: Some(sanitize_display(&info.name)),
                version: Some(sanitize_display(&info.version)),
                abi: Some(info.abi.clone()),
                roles: info.roles.clone(),
                allowed_hosts: info.allowed_hosts.clone(),
                bundled: is_bundled_core_plugin(&info.id),
                state: "loaded".into(),
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.filename.cmp(&b.filename)));
    Ok(out)
}

/// Setup serializes all three live changes (install, remove and reload).
/// Signal only after the host published different supplier routes, before
/// any asynchronous staging cleanup. Failed activations keep the old routes.
pub(crate) async fn reload_live(
    state: &BrainState,
    required: Option<&BTreeSet<String>>,
) -> Result<Vec<LoadedPluginInfo>> {
    let host = &state.plugins;
    let dir = &state.config.plugins_dir;
    let generation = host.credential_generation();
    let loaded = match required {
        Some(names) => host.reload_components_checked(dir, names).await?,
        None => {
            host.reload_components(dir).await?;
            host.loaded_plugins()
        }
    };
    if host.credential_generation() != generation {
        state.prefetch.clear_resolve_cache();
        state.seasons.invalidate();
        state.radar.configuration_changed();
    }
    Ok(loaded)
}

/// Install verified remote plugin(s) into a live `BrainState` over HTTP setup API.
pub(crate) async fn install_remote_live(
    state: &Arc<BrainState>,
    raw_url: &str,
    explicit_sha256: Option<[u8; 32]>,
    policy: InstallPolicy,
) -> Result<PluginInstallOutcome, PluginInstallError> {
    let _guard = state
        .plugin_install
        .lock
        .try_lock()
        .map_err(|_| PluginInstallError::InstallInProgress)?;

    let (components, sha256, verification, source_origin) = fetch_and_verify_remote(
        state.plugin_install.fetcher.as_ref(),
        raw_url,
        explicit_sha256,
    )
    .await?;

    let addon_ids: HashSet<String> = state
        .plugins
        .custom_addons()
        .into_iter()
        .map(|a| a.id)
        .collect();
    let existing_loaded: Vec<LoadedPluginInfo> = state.plugins.loaded_plugins();

    let (filenames, loaded_after) = stage_validate_and_publish(
        &state.config.plugins_dir,
        components,
        policy,
        &addon_ids,
        &existing_loaded,
        Some(state),
        None,
    )
    .await?;

    let installed = filenames
        .iter()
        .filter_map(|fname| {
            let info = loaded_after
                .iter()
                .find(|p| p.path.file_name().and_then(|n| n.to_str()) == Some(fname.as_str()))?;
            Some(SetupPluginView {
                id: info.id.clone(),
                filename: fname.clone(),
                name: Some(sanitize_display(&info.name)),
                version: Some(sanitize_display(&info.version)),
                abi: Some(info.abi.clone()),
                roles: info.roles.clone(),
                allowed_hosts: info.allowed_hosts.clone(),
                bundled: is_bundled_core_plugin(&info.id),
                state: "loaded".into(),
            })
        })
        .collect();

    Ok(PluginInstallOutcome {
        installed,
        filenames,
        sha256: Some(sha256),
        verification,
        source_origin: Some(source_origin),
        reloaded: true,
    })
}

/// Offline / host CLI installer supporting both local sources and strict
/// SHA-256-verified remote HTTPS URLs. `artifact_cache` is the brain's
/// precompiled-artifact directory: validation reads the artifacts of the
/// plugins that are already installed instead of recompiling them, and never
/// writes there.
pub(crate) async fn install_cli_source(
    plugins_dir: &Path,
    source: &str,
    explicit_sha256: Option<[u8; 32]>,
    fetcher: &dyn ArtifactFetcher,
    artifact_cache: Option<&Path>,
) -> Result<PluginInstallOutcome, PluginInstallError> {
    let (components, sha256, verification, source_origin) = if source.contains("://") {
        let (comps, digest, mode, origin) =
            fetch_and_verify_remote(fetcher, source, explicit_sha256).await?;
        (comps, Some(digest), mode, Some(origin))
    } else {
        let (comps, digest) = load_local_source_components(Path::new(source), explicit_sha256)?;
        (comps, digest, VerificationMode::LocalPath, None)
    };

    let empty_addons = HashSet::new();
    let (filenames, validated_infos) = stage_validate_and_publish(
        plugins_dir,
        components,
        InstallPolicy::HostCli,
        &empty_addons,
        &[],
        None,
        artifact_cache,
    )
    .await?;

    let installed = filenames
        .iter()
        .filter_map(|fname| {
            let info = validated_infos
                .iter()
                .find(|p| p.path.file_name().and_then(|n| n.to_str()) == Some(fname.as_str()))?;
            Some(SetupPluginView {
                id: info.id.clone(),
                filename: fname.clone(),
                name: Some(sanitize_display(&info.name)),
                version: Some(sanitize_display(&info.version)),
                abi: Some(info.abi.clone()),
                roles: info.roles.clone(),
                allowed_hosts: info.allowed_hosts.clone(),
                bundled: is_bundled_core_plugin(&info.id),
                state: "unloaded".into(),
            })
        })
        .collect();

    Ok(PluginInstallOutcome {
        installed,
        filenames,
        sha256,
        verification,
        source_origin,
        reloaded: false,
    })
}

/// Run blocking filesystem work (file locks, staging, renames) on the
/// blocking pool so an install never parks an async worker.
async fn blocking<T, F>(work: F) -> Result<T, PluginInstallError>
where
    F: FnOnce() -> Result<T, PluginInstallError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| PluginInstallError::Storage("plugin install task failed".into()))?
}

/// What `Staging` must restore if the install or removal future is cancelled,
/// panics, or returns early after mutating `plugins_dir`.
enum RollbackPlan {
    Install {
        plugins_root: PathBuf,
        installed_list: Vec<String>,
    },
    Remove {
        plugins_root: PathBuf,
        filename: String,
    },
}

/// The private staging area of one install or removal. Dropping it while an
/// active [`RollbackPlan`] is still armed restores the backed-up files first
/// (retaining backups on disk if rollback fails), then removes the staging
/// directory and releases the plugins-directory lock.
struct Staging {
    stage: Option<tempfile::TempDir>,
    armed: Option<RollbackPlan>,
    _lock: fs::File,
}

impl Staging {
    /// Lock `plugins_dir` against other installers (bounded wait, FIFO-safe on
    /// Unix) and create a staging directory inside it (same filesystem, so
    /// publishing is a rename).
    fn open(plugins_dir: &Path, prefix: &str) -> Result<Self, PluginInstallError> {
        let lock = open_plugins_lock(plugins_dir)?;
        let stage = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(plugins_dir)
            .map_err(|_| {
                PluginInstallError::Storage("could not create staging directory".into())
            })?;
        Ok(Self {
            stage: Some(stage),
            armed: None,
            _lock: lock,
        })
    }

    fn path(&self) -> &Path {
        self.stage
            .as_ref()
            .expect("staging tempdir present until drop/retain")
            .path()
    }

    fn candidates(&self) -> std::path::PathBuf {
        self.path().join("candidates")
    }

    fn merged(&self) -> std::path::PathBuf {
        self.path().join("merge")
    }

    fn backups(&self) -> std::path::PathBuf {
        self.path().join("backups")
    }

    fn arm(&mut self, plan: RollbackPlan) {
        self.armed = Some(plan);
    }

    fn disarm(&mut self) {
        self.armed = None;
    }

    /// Leave the staging directory behind for manual recovery.
    fn retain(mut self, context: &str, error: &std::io::Error) -> PluginInstallError {
        self.armed = None;
        if let Some(stage) = self.stage.take() {
            let retained = stage.keep();
            tracing::error!(error = %error, staging = %retained.display(), "{context}; staging directory retained");
        }
        PluginInstallError::RollbackFailed
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let Some(plan) = self.armed.take() else {
            return;
        };
        let Some(stage) = self.stage.as_ref() else {
            return;
        };
        let res = match plan {
            RollbackPlan::Install {
                plugins_root,
                installed_list,
            } => rollback_files(
                &plugins_root,
                &stage.path().join("backups"),
                &installed_list,
            ),
            RollbackPlan::Remove {
                plugins_root,
                filename,
            } => crate::fs_acl::rename_replacing(
                &stage.path().join(&filename),
                &plugins_root.join(&filename),
            ),
        };
        if let Err(err) = res
            && let Some(stage) = self.stage.take()
        {
            let retained = stage.keep();
            tracing::error!(
                error = %err,
                staging = %retained.display(),
                "plugin rollback during drop failed; staging directory retained"
            );
        }
    }
}

/// Open and exclusively lock `plugins_dir/.components.lock` with a bounded wait
/// so an external holder or planted FIFO cannot stall shutdown indefinitely.
fn open_plugins_lock(plugins_dir: &Path) -> Result<fs::File, PluginInstallError> {
    let lock_path = plugins_dir.join(".components.lock");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lock = options
        .open(&lock_path)
        .map_err(|_| PluginInstallError::Storage("could not open plugins lock".into()))?;
    let meta = lock
        .metadata()
        .map_err(|_| PluginInstallError::Storage("could not inspect plugins lock".into()))?;
    if !meta.file_type().is_file() {
        return Err(PluginInstallError::Storage(
            "plugins lock path must be a regular file".into(),
        ));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(PluginInstallError::InstallInProgress);
            }
            Err(fs::TryLockError::Error(_)) => {
                return Err(PluginInstallError::Storage(
                    "could not lock plugins directory".into(),
                ));
            }
        }
    }
}

/// Lock the plugins directory and write the incoming components into a
/// private candidate directory.
fn stage_candidates(
    plugins_dir: &Path,
    components: &Components,
    policy: InstallPolicy,
) -> Result<Staging, PluginInstallError> {
    fs::create_dir_all(plugins_dir)
        .map_err(|_| PluginInstallError::Storage("could not create plugins directory".into()))?;
    let staging = Staging::open(plugins_dir, ".velvet-install-")?;
    let candidate_dir = staging.candidates();
    fs::create_dir(&candidate_dir)
        .map_err(|_| PluginInstallError::Storage("could not create candidate stage".into()))?;

    for (name, bytes) in components {
        let expected_id =
            name.strip_suffix(PLUGIN_SUFFIX)
                .ok_or(PluginInstallError::InvalidArchive(
                    "invalid component filename",
                ))?;
        if policy == InstallPolicy::HttpSetup && is_reserved_http_plugin_id(expected_id) {
            return Err(PluginInstallError::IdReserved(expected_id.to_owned()));
        }
        if !bytes.starts_with(WASM_COMPONENT_MAGIC) {
            return Err(PluginInstallError::NotAComponent(
                "file is not a loadable Velvet component (invalid Wasm component header)",
            ));
        }
        let dest = candidate_dir.join(name);
        let mut f = crate::fs_acl::create_private_new(&dest)
            .map_err(|_| PluginInstallError::Storage("could not stage component".into()))?;
        std::io::Write::write_all(&mut f, bytes)
            .and_then(|()| f.sync_all())
            .map_err(|_| PluginInstallError::Storage("could not flush staged component".into()))?;
    }
    Ok(staging)
}

/// Check the inventory limit and case-insensitive aliases, then build the
/// directory the merged plugin set is validated from. Returns the component
/// files already installed.
fn stage_merged_inventory(
    plugins_dir: &Path,
    staging: &Staging,
    incoming_names: &BTreeSet<String>,
) -> Result<Vec<String>, PluginInstallError> {
    let existing_files = component_files(plugins_dir)?;
    for existing in &existing_files {
        if let Some(clash) = incoming_names
            .iter()
            .find(|name| existing.eq_ignore_ascii_case(name) && existing != *name)
        {
            return Err(PluginInstallError::IdCollision(
                clash
                    .strip_suffix(PLUGIN_SUFFIX)
                    .unwrap_or(clash)
                    .to_owned(),
            ));
        }
    }
    let mut final_inventory: BTreeSet<String> = existing_files.iter().cloned().collect();
    final_inventory.extend(incoming_names.iter().cloned());
    if final_inventory.len() > MAX_PLUGINS {
        return Err(PluginInstallError::PluginLimit);
    }

    let (candidate_dir, merge_dir) = (staging.candidates(), staging.merged());
    fs::create_dir(&merge_dir)
        .map_err(|_| PluginInstallError::Storage("could not create merge stage".into()))?;
    for existing in &existing_files {
        if incoming_names.contains(existing) {
            continue;
        }
        copy_or_link(&plugins_dir.join(existing), &merge_dir.join(existing))?;
    }
    for name in incoming_names {
        copy_or_link(&candidate_dir.join(name), &merge_dir.join(name))?;
    }
    Ok(existing_files)
}

/// Back up the files about to be overwritten, then move the staged
/// components into `plugins_dir`, restoring the backups if a move fails.
fn publish_candidates(
    plugins_dir: &Path,
    mut staging: Staging,
    installed_list: &[String],
) -> Result<Staging, PluginInstallError> {
    let (candidate_dir, backups) = (staging.candidates(), staging.backups());
    fs::create_dir(&backups)
        .map_err(|_| PluginInstallError::Storage("could not create backup stage".into()))?;
    for name in installed_list {
        let dest = plugins_dir.join(name);
        match fs::symlink_metadata(&dest) {
            Ok(meta) if meta.is_file() => {
                copy_or_link(&dest, &backups.join(name))?;
            }
            Ok(_) => {
                return Err(PluginInstallError::Storage(format!(
                    "destination {name} must be a regular file"
                )));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => {
                return Err(PluginInstallError::Storage(
                    "could not inspect destination plugin file".into(),
                ));
            }
        }
    }

    for (index, name) in installed_list.iter().enumerate() {
        if let Err(err) =
            crate::fs_acl::rename_replacing(&candidate_dir.join(name), &plugins_dir.join(name))
        {
            tracing::warn!(file = %name, error = %err, "plugin publish failed; rolling back");
            if let Err(rb_err) = rollback_files(plugins_dir, &backups, &installed_list[..index]) {
                return Err(staging.retain("plugin rollback failed", &rb_err));
            }
            return Err(PluginInstallError::RolledBack(
                "could not replace plugin file",
            ));
        }
    }
    staging.arm(RollbackPlan::Install {
        plugins_root: plugins_dir.to_path_buf(),
        installed_list: installed_list.to_vec(),
    });
    Ok(staging)
}

/// The host that validates incoming components: no credentials, a transport
/// that refuses every request, and nothing it loads is ever routed to.
///
/// Next to a live host it is a sibling on the live engine, so each incoming
/// component is compiled exactly once for validation and activation alike
/// and no second engine is built. Offline (host CLI) it is a standalone host
/// that only reads the brain's precompiled artifacts.
async fn validation_host(
    live_host: Option<&PluginHost>,
    candidate_dir: &Path,
    artifact_cache: Option<&Path>,
) -> anyhow::Result<PluginHost> {
    let transport = Arc::new(DenyAllTransport);
    match live_host {
        Some(live) => {
            let sibling = live.validation_sibling(SecretConfig::default(), transport)?;
            sibling.reload_components(candidate_dir).await?;
            Ok(sibling)
        }
        None => {
            let cache = artifact_cache.map_or(CompileCache::None, |dir| {
                CompileCache::ReadOnly(dir.to_path_buf())
            });
            PluginHost::load_with_cache(candidate_dir, SecretConfig::default(), transport, cache)
                .await
        }
    }
}

async fn stage_validate_and_publish(
    plugins_dir: &Path,
    components: Components,
    policy: InstallPolicy,
    addon_ids: &HashSet<String>,
    existing_loaded: &[LoadedPluginInfo],
    live: Option<&BrainState>,
    artifact_cache: Option<&Path>,
) -> Result<(Vec<String>, Vec<LoadedPluginInfo>), PluginInstallError> {
    if components.is_empty() {
        return Err(PluginInstallError::InvalidArchive(
            "source contains no .component.wasm files",
        ));
    }
    let plugins_root = plugins_dir.to_path_buf();
    let incoming_names: BTreeSet<String> = components.keys().cloned().collect();
    let installed_list: Vec<String> = incoming_names.iter().cloned().collect();

    let staging = {
        let plugins_root = plugins_root.clone();
        blocking(move || stage_candidates(&plugins_root, &components, policy)).await?
    };
    let candidate_dir = staging.candidates();

    // Step 1: Isolated standalone validation with a deny-all network transport
    // and empty SecretConfig so untrusted guest init can never phone home.
    // The validator stays alive until activation is over: the components it
    // compiled are the ones the live reload then adopts.
    let validator = validation_host(live.map(|s| &s.plugins), &candidate_dir, artifact_cache)
        .await
        .map_err(|_| PluginInstallError::NotAComponent("component validation failed"))?;
    let staged_loaded = validator.loaded_plugins();

    let mut validated_by_file: BTreeMap<String, LoadedPluginInfo> = BTreeMap::new();
    for name in &incoming_names {
        let expected_id =
            name.strip_suffix(PLUGIN_SUFFIX)
                .ok_or(PluginInstallError::InvalidArchive(
                    "invalid component filename",
                ))?;
        let Some(info) = staged_loaded
            .iter()
            .find(|p| p.path == candidate_dir.join(name))
        else {
            return Err(PluginInstallError::NotAComponent(
                "file is not a loadable Velvet component or has a duplicate plugin id",
            ));
        };
        if info.id != expected_id {
            return Err(PluginInstallError::IdMismatch {
                filename: name.clone(),
                declared: info.id.clone(),
            });
        }
        if policy == InstallPolicy::HttpSetup && is_reserved_http_plugin_id(&info.id) {
            return Err(PluginInstallError::IdReserved(info.id.clone()));
        }
        if addon_ids.contains(&info.id) {
            return Err(PluginInstallError::IdCollision(info.id.clone()));
        }
        validated_by_file.insert(name.clone(), info.clone());
    }

    // Step 2: Inventory limit + case-insensitive alias guard + merged-set validation.
    let (staging, existing_files) = {
        let (plugins_root, incoming_names) = (plugins_root.clone(), incoming_names.clone());
        blocking(move || {
            let existing = stage_merged_inventory(&plugins_root, &staging, &incoming_names)?;
            Ok((staging, existing))
        })
        .await?
    };
    validator
        .reload_components(&staging.merged())
        .await
        .map_err(|_| PluginInstallError::NotAComponent("merged plugin validation failed"))?;
    let merged_loaded = validator.loaded_plugins();

    let merged_files: HashSet<String> = merged_loaded
        .iter()
        .filter_map(|p| {
            p.path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_owned)
        })
        .collect();
    for name in &incoming_names {
        if !merged_files.contains(name) {
            return Err(PluginInstallError::IdCollision(
                name.strip_suffix(PLUGIN_SUFFIX).unwrap_or(name).to_owned(),
            ));
        }
    }
    // Verify no unrelated already-loaded regular plugin file was silently displaced.
    let existing_set: HashSet<&str> = existing_files.iter().map(String::as_str).collect();
    for prev in existing_loaded {
        if let Some(prev_fname) = prev.path.file_name().and_then(|n| n.to_str())
            && existing_set.contains(prev_fname)
            && !incoming_names.contains(prev_fname)
            && !merged_files.contains(prev_fname)
        {
            return Err(PluginInstallError::IdCollision(prev.id.clone()));
        }
    }

    // Steps 3 + 4: Back up overwritten destination files, then atomically
    // move staged files into plugins_dir with rollback armed until activation.
    let mut staging = {
        let (plugins_root, installed_list) = (plugins_root.clone(), installed_list.clone());
        blocking(move || publish_candidates(&plugins_root, staging, &installed_list)).await?
    };

    // Step 5: Live verified reload (with automatic rollback if activation fails!).
    let outcome =
        match live {
            Some(state) => match reload_live(state, Some(&incoming_names)).await {
                Ok(loaded_after) => {
                    staging.disarm();
                    Ok((installed_list, loaded_after))
                }
                Err(err) => {
                    tracing::warn!(error = %err, "checked plugin reload failed; rolling back");
                    // `reload_components_checked` already left the previous live
                    // plugin routes untouched; no secondary reload is needed.
                    return blocking(move || {
                        staging.disarm();
                        match rollback_files(&plugins_root, &staging.backups(), &installed_list) {
                            Ok(()) => Err(PluginInstallError::RolledBack(
                                "plugin failed live activation",
                            )),
                            Err(rb_err) => Err(staging
                                .retain("plugin rollback after failed reload failed", &rb_err)),
                        }
                    })
                    .await;
                }
            },
            None => {
                staging.disarm();
                let infos: Vec<LoadedPluginInfo> = installed_list
                    .iter()
                    .filter_map(|name| validated_by_file.remove(name))
                    .collect();
                Ok((installed_list, infos))
            }
        };
    // Remove the staging directory and release the lock off the async worker.
    blocking(move || {
        drop(staging);
        Ok(())
    })
    .await?;
    outcome
}

/// Remove an installed plugin safely from a live `BrainState`.
pub(crate) async fn remove_plugin_live(
    state: &Arc<BrainState>,
    raw_id: &str,
    policy: InstallPolicy,
) -> Result<String, PluginInstallError> {
    let id = checked_plugin_id(raw_id)
        .map_err(|_| PluginInstallError::InvalidUrl("invalid plugin id"))?
        .to_owned();
    if policy == InstallPolicy::HttpSetup && is_bundled_core_plugin(&id) {
        return Err(PluginInstallError::PluginBundled(id));
    }
    let _guard = state
        .plugin_install
        .lock
        .try_lock()
        .map_err(|_| PluginInstallError::InstallInProgress)?;

    let plugins_dir = state.config.plugins_dir.clone();
    let filename = format!("{id}{PLUGIN_SUFFIX}");
    let loaded_files: Vec<String> = state
        .plugins
        .loaded_plugins()
        .into_iter()
        .filter_map(|p| {
            p.path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_owned)
        })
        .collect();

    // Lock, back the file up, and remove it (blocking filesystem work).
    let (mut staging, remaining_required) = {
        let (plugins_dir, filename, id) = (plugins_dir.clone(), filename.clone(), id.clone());
        blocking(move || {
            if !plugins_dir.is_dir() {
                return Err(PluginInstallError::NotFound(id));
            }
            let mut staging = Staging::open(&plugins_dir, ".velvet-remove-")?;
            let target = plugins_dir.join(&filename);
            let meta = match fs::symlink_metadata(&target) {
                Ok(meta) => meta,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    return Err(PluginInstallError::NotFound(id));
                }
                Err(_) => {
                    return Err(PluginInstallError::Storage(
                        "could not inspect plugin file".into(),
                    ));
                }
            };
            if !meta.is_file() {
                return Err(PluginInstallError::Storage(
                    "plugin entry must be a regular file".into(),
                ));
            }
            copy_or_link(&target, &staging.path().join(&filename))?;

            let remaining_required: BTreeSet<String> = loaded_files
                .into_iter()
                .filter(|fname| fname != &filename)
                .filter(|fname| {
                    fs::symlink_metadata(plugins_dir.join(fname)).is_ok_and(|m| m.is_file())
                })
                .collect();

            fs::remove_file(&target)
                .map_err(|_| PluginInstallError::Storage("could not remove plugin file".into()))?;
            staging.arm(RollbackPlan::Remove {
                plugins_root: plugins_dir.clone(),
                filename: filename.clone(),
            });
            Ok((staging, remaining_required))
        })
        .await?
    };

    let reloaded = reload_live(state, Some(&remaining_required)).await;
    let restore = reloaded.is_err();
    if !restore {
        staging.disarm();
    } else if let Err(err) = &reloaded {
        tracing::warn!(plugin = %id, error = %err, "reload after plugin removal failed; restoring");
    }
    let (plugins_root, staged_name) = (plugins_dir.clone(), filename.clone());
    blocking(move || {
        if restore {
            staging.disarm();
            let backup = staging.path().join(&staged_name);
            return match crate::fs_acl::rename_replacing(&backup, &plugins_root.join(&staged_name))
            {
                Ok(()) => Err(PluginInstallError::RolledBack(
                    "reload after plugin removal failed",
                )),
                Err(rb_err) => Err(staging.retain("plugin removal rollback failed", &rb_err)),
            };
        }
        drop(staging);
        Ok(())
    })
    .await?;
    Ok(filename)
}

fn copy_or_link(src: &Path, dst: &Path) -> Result<(), PluginInstallError> {
    if fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    let mut reader = fs::File::open(src).map_err(|_| {
        PluginInstallError::Storage("could not read plugin file for staging".into())
    })?;
    let mut writer = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|_| PluginInstallError::Storage("could not create staged plugin file".into()))?;
    std::io::copy(&mut reader, &mut writer)
        .and_then(|_| writer.sync_all())
        .map_err(|_| {
            PluginInstallError::Storage("could not copy plugin file for staging".into())
        })?;
    Ok(())
}

fn rollback_files(
    plugins_dir: &Path,
    backups_dir: &Path,
    published: &[String],
) -> std::io::Result<()> {
    for name in published {
        let backup = backups_dir.join(name);
        let dest = plugins_dir.join(name);
        if backup.exists() {
            crate::fs_acl::rename_replacing(&backup, &dest)?;
        } else {
            match fs::remove_file(&dest) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_restores_overwritten_files_and_removes_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let plugins = dir.path().join("plugins");
        let backups = dir.path().join("backups");
        fs::create_dir_all(&plugins).unwrap();
        fs::create_dir_all(&backups).unwrap();

        fs::write(plugins.join("existing.component.wasm"), b"new-broken-bytes").unwrap();
        fs::write(backups.join("existing.component.wasm"), b"old-good-bytes").unwrap();
        fs::write(plugins.join("added.component.wasm"), b"brand-new-bytes").unwrap();

        let published = vec![
            "existing.component.wasm".to_owned(),
            "added.component.wasm".to_owned(),
        ];
        rollback_files(&plugins, &backups, &published).unwrap();

        assert_eq!(
            fs::read(plugins.join("existing.component.wasm")).unwrap(),
            b"old-good-bytes"
        );
        assert!(!plugins.join("added.component.wasm").exists());
    }

    #[test]
    fn url_validator_enforces_https_443_no_percent_and_sibling_query_rule() {
        assert!(
            validate_remote_plugin_url(
                "https://releases.example.com/v1/nyaa.component.wasm",
                false
            )
            .is_ok()
        );
        assert!(
            validate_remote_plugin_url("https://releases.example.com/v1/pack.tar.gz", false)
                .is_ok()
        );
        assert!(
            validate_remote_plugin_url("https://releases.example.com/v1/pack.zip", false).is_ok()
        );
        assert!(
            validate_remote_plugin_url("https://releases.example.com/v1/pack.zip?sig=abc", true)
                .is_ok()
        );
        assert!(
            validate_remote_plugin_url("https://releases.example.com/v1/pack.zip?sig=abc", false)
                .is_err()
        );
        assert!(
            validate_remote_plugin_url("https://releases.example.com:8443/v1/pack.zip", true)
                .is_err()
        );
        assert!(
            validate_remote_plugin_url(
                "https://releases.example.com/v1/a%2Fb.component.wasm",
                true
            )
            .is_err()
        );
        assert!(validate_remote_plugin_url("https://releases.example.com/v1/", true).is_err());
        assert!(validate_remote_plugin_url("https://127.0.0.1/v1/pack.zip", true).is_err());
        assert!(
            validate_remote_plugin_url("https://[::ffff:127.0.0.1]/v1/pack.zip", true).is_err()
        );
        assert!(
            validate_remote_plugin_url("http://releases.example.com/v1/pack.zip", true).is_err()
        );

        let (url, name) =
            validate_remote_plugin_url("https://releases.example.com/org/v1/pack.zip", false)
                .unwrap();
        assert_eq!(name, "pack.zip");
        let sums = derive_sibling_sha256sums_url(&url).unwrap();
        assert_eq!(
            sums.as_str(),
            "https://releases.example.com/org/v1/SHA256SUMS.txt"
        );
    }

    #[test]
    fn http_reserved_plugin_ids_protect_core_curation_and_credential_slots() {
        for reserved in [
            "tmdb",
            "trakt",
            "anilist",
            "seadex",
            "mdblist",
            "realdebrid",
            "premiumize",
            "torbox",
            "alldebrid",
        ] {
            assert!(
                is_reserved_http_plugin_id(reserved),
                "expected '{reserved}' to be reserved over HTTP setup"
            );
        }
        for allowed in ["nyaa", "torrentio", "comet", "scraper-v1-fixture"] {
            assert!(
                !is_reserved_http_plugin_id(allowed),
                "expected '{allowed}' to be allowed over HTTP setup"
            );
        }
    }
}
