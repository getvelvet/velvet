//! `velvet-brain update`: verified, atomic self-update across Linux, macOS, and Windows.
//!
//! Security & reliability guarantees:
//! - Queries GitHub Releases (`getvelvet/velvet`) or an explicit HTTPS `VELVET_RELEASE_BASE`
//!   mirror over public-IP-only HTTPS with a strict host redirect allowlist.
//! - Streams the platform archive to a private `0700` staging directory while computing
//!   SHA-256 incrementally, and verifies against a strictly parsed single entry in
//!   `SHA256SUMS.txt` in constant time BEFORE unpacking a single byte.
//! - Extracts only an exact allowlist of release files (never joining archive names onto
//!   destination paths), binds the version three ways (release tag, archive `VERSION`, and
//!   staged binary `--version --json`), and refuses downgrades unless `--allow-downgrade`.
//! - Atomically swaps binaries (rename on Unix; random `.old` rename-aside for
//!   `velvet-brain.exe`, `velvet-brainw.exe`, and `velvet.exe` on Windows), refreshes only
//!   bundled core plugins (preserving user companion pack plugins), restarts the OS service
//!   if it was running, verifies `/health` reports the new version, and rolls back on failure.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::{StatusCode, header, redirect::Policy};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::{Host, Url};
use velvet_proto::net::{is_local_hostname, is_public_ip};

use super::{CliError, Output, archive, local_url, service, strip_verbatim_prefix};
use crate::config::{self, BrainConfig, CliOptions};
use crate::process;
use crate::update_check::{
    GITHUB_OWNER, GITHUB_REPO, build_release_url, compare_precedence, detect_install_kind,
    parse_comparable_version, parse_stable_release_tag, validate_release_tag,
};

const MAX_RELEASE_JSON_BYTES: usize = 1024 * 1024;
const USER_AGENT: &str = "velvet-brain";
const GITHUB_ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub version: Option<String>,
    pub allow_downgrade: bool,
    pub no_restart: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PlatformAsset {
    pub target: &'static str,
    pub archive_name: &'static str,
    pub pkg_root: &'static str,
    pub is_zip: bool,
}

pub(super) fn current_platform_asset() -> Result<PlatformAsset> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Ok(PlatformAsset {
        target: "x86_64-unknown-linux-gnu",
        archive_name: "velvet-brain-x86_64-unknown-linux-gnu.tar.gz",
        pkg_root: "velvet-brain-x86_64-unknown-linux-gnu",
        is_zip: false,
    });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return Ok(PlatformAsset {
        target: "aarch64-unknown-linux-gnu",
        archive_name: "velvet-brain-aarch64-unknown-linux-gnu.tar.gz",
        pkg_root: "velvet-brain-aarch64-unknown-linux-gnu",
        is_zip: false,
    });
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Ok(PlatformAsset {
        target: "aarch64-apple-darwin",
        archive_name: "velvet-brain-aarch64-apple-darwin.tar.gz",
        pkg_root: "velvet-brain-aarch64-apple-darwin",
        is_zip: false,
    });
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return Ok(PlatformAsset {
        target: "x86_64-apple-darwin",
        archive_name: "velvet-brain-x86_64-apple-darwin.tar.gz",
        pkg_root: "velvet-brain-x86_64-apple-darwin",
        is_zip: false,
    });
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return Ok(PlatformAsset {
        target: "x86_64-pc-windows-msvc",
        archive_name: "velvet-brain-x86_64-pc-windows-msvc.zip",
        pkg_root: "velvet-brain-x86_64-pc-windows-msvc",
        is_zip: true,
    });
    #[allow(unreachable_code)]
    Err(CliError::runtime(
        "unsupported_platform",
        format!(
            "no prebuilt release binary for {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        Some("Build from source or use Docker on this platform."),
    )
    .into())
}

#[derive(Debug, Clone)]
pub(super) enum ReleaseSource {
    GitHub,
    Mirror(Url),
    #[cfg(test)]
    #[cfg_attr(windows, allow(dead_code))]
    TestLoopback {
        api_base: Url,
        download_base: Url,
    },
}

impl ReleaseSource {
    fn from_env() -> Result<Self> {
        let Ok(raw) = std::env::var("VELVET_RELEASE_BASE") else {
            return Ok(Self::GitHub);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::GitHub);
        }
        let url = Url::parse(trimmed).map_err(|_| {
            CliError::runtime(
                "download_failed",
                "VELVET_RELEASE_BASE is not a valid URL",
                Some("Set VELVET_RELEASE_BASE to a public HTTPS URL without credentials."),
            )
        })?;
        if !is_public_https(&url) || url.query().is_some() || url.fragment().is_some() {
            return Err(CliError::runtime(
                "download_failed",
                "VELVET_RELEASE_BASE must be a public HTTPS URL without credentials, query, or fragment",
                None,
            )
            .into());
        }
        eprintln!("Warning: using custom VELVET_RELEASE_BASE mirror.");
        Ok(Self::Mirror(url))
    }

    fn label(&self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Mirror(_) => "mirror",
            #[cfg(test)]
            Self::TestLoopback { .. } => "test",
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedRelease {
    tag: String,
    version: semver::Version,
    release_url: Option<String>,
    archive_url: Url,
    sums_url: Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InstallKind {
    User,
    Docker,
    #[cfg_attr(windows, allow(dead_code))]
    Package,
    CargoCheckout,
    Unmanaged,
}

impl InstallKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Docker => "docker",
            Self::Package => "package",
            Self::CargoCheckout => "unmanaged",
            Self::Unmanaged => "unmanaged",
        }
    }
}

pub(super) fn classify_install(exe: &Path) -> InstallKind {
    if detect_install_kind() == "docker" {
        return InstallKind::Docker;
    }
    let s = exe.to_string_lossy();
    let lower = s.to_ascii_lowercase();
    if lower.contains("/target/debug/")
        || lower.contains("/target/release/")
        || lower.contains("\\target\\debug\\")
        || lower.contains("\\target\\release\\")
    {
        return InstallKind::CargoCheckout;
    }
    #[cfg(unix)]
    {
        if exe.starts_with("/usr/bin")
            || exe.starts_with("/usr/sbin")
            || exe.starts_with("/nix/store")
            || s.contains("/Cellar/")
            || s.contains("/homebrew/Cellar/")
        {
            return InstallKind::Package;
        }
    }
    if exe
        .parent()
        .is_some_and(|dir| crate::fs_acl::is_safe_install_dir(dir).unwrap_or(false))
    {
        InstallKind::User
    } else {
        InstallKind::Unmanaged
    }
}

/// Resolve `velvet.exe` (Windows hard link / copy) or non-symlink `velvet` alias back to
/// its sibling `velvet-brain(.exe)` primary binary so updates and uninstalls always target
/// the canonical binary rather than breaking alias recreation.
pub(super) fn resolve_primary_binary(exe: &Path) -> PathBuf {
    let name = exe.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let canonical_name = if name.eq_ignore_ascii_case("velvet.exe") {
        Some("velvet-brain.exe")
    } else if name == "velvet" {
        Some("velvet-brain")
    } else {
        None
    };
    if let Some(target_name) = canonical_name
        && let Some(parent) = exe.parent()
    {
        let sibling = parent.join(target_name);
        if fs::symlink_metadata(&sibling).is_ok_and(|m| m.is_file()) {
            return sibling;
        }
    }
    exe.to_path_buf()
}

pub(super) async fn run(cli: &CliOptions, options: UpdateOptions) -> Result<Output> {
    let source = ReleaseSource::from_env()?;
    let asset = current_platform_asset()?;
    let current_exe = strip_verbatim_prefix(
        std::env::current_exe()
            .context("could not determine current executable path")?
            .canonicalize()
            .context("could not resolve current executable path")?,
    );
    let primary_exe = resolve_primary_binary(&current_exe);
    let brain_config = config::load_brain(cli).ok();
    let config_path = cli
        .config_path
        .clone()
        .unwrap_or_else(config::default_config_path);

    execute_update(
        &source,
        asset,
        env!("VELVET_VERSION"),
        &primary_exe,
        brain_config.as_ref(),
        Some(&config_path),
        options,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_update(
    source: &ReleaseSource,
    asset: PlatformAsset,
    current_version: &str,
    target_exe: &Path,
    brain_config: Option<&BrainConfig>,
    config_path: Option<&Path>,
    options: UpdateOptions,
    manage_service: bool,
) -> Result<Output> {
    let client = build_download_client(source)?;
    let release = resolve_release(
        &client,
        source,
        asset,
        options.version.as_deref(),
        options.check_only,
    )
    .await?;

    let current_semver = parse_comparable_version(current_version);
    let update_available = match &current_semver {
        Some(cur) => compare_precedence(&release.version, cur).is_gt(),
        None => false,
    };
    let is_downgrade = match &current_semver {
        Some(cur) => compare_precedence(&release.version, cur).is_lt(),
        None => false,
    };
    let is_same = match &current_semver {
        Some(cur) => compare_precedence(&release.version, cur).is_eq(),
        None => false,
    };

    let install_kind = classify_install(target_exe);

    if options.check_only {
        let human = if update_available {
            format!(
                "Update available: {} -> {}\n  target:  {}\n  release: {}\n\nRun `velvet-brain update` to install.",
                current_version,
                release.version,
                asset.target,
                release.release_url.as_deref().unwrap_or("(custom mirror)")
            )
        } else if current_semver.is_none() {
            format!(
                "Development build ({current_version}); latest tagged release is {}.\n  release: {}",
                release.version,
                release.release_url.as_deref().unwrap_or("(custom mirror)")
            )
        } else {
            format!(
                "Velvet Brain is up to date ({current_version}; latest {}).",
                release.version
            )
        };
        return Ok(Output::new(json!({
            "current_version": current_version,
            "latest_version": release.version.to_string(),
            "tag": release.tag,
            "update_available": update_available,
            "target": asset.target,
            "install_kind": install_kind.as_str(),
            "source": source.label(),
            "release_url": release.release_url,
        }))?
        .human(human));
    }

    // Enforce version & downgrade policy before downloading the archive or touching disk.
    if current_semver.is_none() && options.version.is_none() {
        return Err(CliError::runtime(
            "uncomparable_version",
            format!("cannot auto-update development build {current_version} without an explicit --version TAG"),
            Some("Pass --version vX.Y.Z to install a specific release."),
        )
        .into());
    }
    if is_downgrade && !options.allow_downgrade {
        return Err(CliError::runtime(
            "downgrade_refused",
            format!(
                "refusing to downgrade from {current_version} to {}",
                release.version
            ),
            Some("Pass --allow-downgrade alongside --version to downgrade explicitly."),
        )
        .into());
    }
    if is_same && !options.allow_downgrade && options.version.is_none() {
        let human = format!("Velvet Brain is already up to date ({current_version}).");
        return Ok(Output::new(json!({
            "updated": false,
            "from": current_version,
            "to": release.version.to_string(),
            "already_up_to_date": true,
            "target": asset.target,
            "source": source.label(),
        }))?
        .human(human));
    }

    // Verify we own and can safely update this installation.
    match install_kind {
        InstallKind::Docker => {
            return Err(CliError::runtime(
                "managed_install",
                "velvet-brain is running inside a Docker container",
                Some("Update with: docker compose pull && docker compose up -d"),
            )
            .into());
        }
        InstallKind::Package => {
            return Err(CliError::runtime(
                "managed_install",
                format!(
                    "refusing to self-update package-managed binary at {}",
                    target_exe.display()
                ),
                Some("Upgrade Velvet using your system package manager."),
            )
            .into());
        }
        InstallKind::CargoCheckout => {
            return Err(CliError::runtime(
                "managed_install",
                format!(
                    "refusing to self-update Cargo build output at {}",
                    target_exe.display()
                ),
                Some(
                    "Rebuild from source with `cargo build --release` or install a release binary.",
                ),
            )
            .into());
        }
        InstallKind::Unmanaged => {
            return Err(CliError::runtime(
                "unsafe_install_dir",
                format!(
                    "install directory for {} is not writable only by your user account",
                    target_exe.display()
                ),
                Some("Install velvet-brain into a user-private directory (~/.local/bin or %LOCALAPPDATA%\\Velvet\\bin)."),
            )
            .into());
        }
        InstallKind::User => {}
    }

    let bin_dir = target_exe
        .parent()
        .context("executable has no parent directory")?;
    ensure_safe_target_binary(target_exe)?;

    // Serialize concurrent updates in this install directory.
    let _update_lock = config::lock_for_update(&bin_dir.join(".velvet-update"))?;

    // Re-check the on-disk installed binary's version under the lock so a queued
    // concurrent update cannot silently downgrade a newer release installed while waiting.
    if !options.allow_downgrade
        && let Some(on_disk_ver) = probe_binary_version(target_exe).await
        && compare_precedence(&release.version, &on_disk_ver).is_lt()
    {
        return Err(CliError::runtime(
            "downgrade_refused",
            format!(
                "refusing to downgrade installed {on_disk_ver} to {}",
                release.version
            ),
            Some("Pass --allow-downgrade alongside --version to downgrade explicitly."),
        )
        .into());
    }

    // Private 0700 staging directory on the SAME filesystem as bin_dir (guarantees atomic rename).
    let stage = tempfile::Builder::new()
        .prefix(".velvet-update-")
        .tempdir_in(bin_dir)
        .context("could not create staging directory in install folder")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700));
    }

    // 1. Download SHA256SUMS.txt and parse the unique expected digest for our asset.
    let sums_bytes = download_bounded_bytes(
        &client,
        release.sums_url.clone(),
        archive::MAX_SHA256SUMS_BYTES as u64,
        "SHA256SUMS.txt",
    )
    .await?;
    let expected_sha256 =
        archive::parse_sha256sums(&sums_bytes, asset.archive_name).map_err(|e| {
            CliError::runtime(
                "checksum_mismatch",
                format!("invalid SHA256SUMS.txt: {e}"),
                None,
            )
        })?;

    // 2. Stream archive to a private file in stage while computing SHA-256 incrementally.
    let archive_file_path = stage.path().join("release.archive");
    let actual_sha256 = download_and_hash_to_file(
        &client,
        release.archive_url.clone(),
        &archive_file_path,
        archive::MAX_ARCHIVE_DOWNLOAD_BYTES,
    )
    .await?;

    // Constant-time digest comparison BEFORE extracting a single byte!
    if actual_sha256.ct_eq(&expected_sha256).unwrap_u8() != 1 {
        return Err(CliError::runtime(
            "checksum_mismatch",
            format!(
                "SHA-256 mismatch for {}: download is corrupt or tampered; nothing was installed",
                asset.archive_name
            ),
            Some("Retry later or verify the release checksum manually."),
        )
        .into());
    }

    // 3. Extract allowlisted release files strictly.
    let archive_bytes = fs::read(&archive_file_path).context("read staged archive")?;
    let _ = fs::remove_file(&archive_file_path);
    let extracted = if asset.is_zip {
        archive::extract_release_zip(&archive_bytes, asset.pkg_root)
    } else {
        archive::extract_release_tar_gz(&archive_bytes, asset.pkg_root)
    }
    .map_err(|e| {
        CliError::runtime(
            "archive_invalid",
            format!("release archive failed validation: {e}"),
            None,
        )
    })?;
    drop(archive_bytes);

    // 4. Require archive VERSION file and bind it to the requested release version.
    let version_text = extracted.version_file.as_deref().ok_or_else(|| {
        CliError::runtime(
            "version_mismatch",
            "release archive is missing required VERSION file",
            None,
        )
    })?;
    let parsed_version_file = parse_comparable_version(version_text).ok_or_else(|| {
        CliError::runtime(
            "version_mismatch",
            format!("archive VERSION file is invalid: {version_text:?}"),
            None,
        )
    })?;
    if compare_precedence(&parsed_version_file, &release.version).is_ne() {
        return Err(CliError::runtime(
            "version_mismatch",
            format!(
                "archive VERSION ({version_text}) does not match requested release ({})",
                release.version
            ),
            None,
        )
        .into());
    }

    // 5. Write staged primary binary (and windowless binary on Windows) with 0700 mode,
    //    and run `<staged> --version --json` as a sanity + architecture + version check.
    let staged_primary_name = if asset.is_zip {
        "velvet-brain.exe"
    } else {
        "velvet-brain"
    };
    let staged_primary = stage.path().join(staged_primary_name);
    write_staged_executable(&staged_primary, &extracted.primary_binary)?;

    let staged_windowless = if let Some(ref win_bytes) = extracted.windowless_binary {
        let p = stage.path().join("velvet-brainw.exe");
        write_staged_executable(&p, win_bytes)?;
        Some(p)
    } else {
        None
    };

    let reported_version = verify_staged_binary_version(&staged_primary, &release.version).await?;

    // 6. Inspect OS service state BEFORE swapping so we know whether to restart it.
    let service_before = if manage_service {
        service::inspect_local_service().await
    } else {
        None
    };
    let service_was_running = service_before.as_ref().is_some_and(|s| s.running);
    let mut service_binary_warning: Option<String> = None;
    if let Some(ref svc) = service_before
        && svc.installed
        && !service_references_exe(&svc.path, target_exe)
    {
        service_binary_warning = Some(format!(
            "installed service unit at {} may point to a different binary than {}",
            svc.path.display(),
            target_exe.display()
        ));
    }

    // 7. Atomic binary swap with backup + rollback guard.
    let swap = perform_atomic_binary_swap(
        target_exe,
        bin_dir,
        stage.path(),
        &staged_primary,
        staged_windowless.as_deref(),
    )?;

    // 8. Restart OS background service if it was running AND points to this binary,
    //    verifying /health reports the expected version before touching plugins.
    let mut service_restarted = false;
    let mut verified_version: Option<String> = None;
    let mut rolled_back = false;

    if manage_service
        && service_was_running
        && !options.no_restart
        && service_binary_warning.is_none()
    {
        let restart_ok = service::restart(None).await.is_ok_and(|out| out.code == 0);
        if restart_ok {
            service_restarted = true;
            if let Some(cfg) = brain_config {
                verified_version =
                    wait_for_restarted_version(&local_url(cfg), &release.version).await;
                if verified_version.is_none() {
                    // On Windows, stop the replacement service first so its locked binary can be restored.
                    #[cfg(windows)]
                    let _ = crate::process::tokio_command("schtasks")
                        .args(["/End", "/TN", service::SCHTASKS_NAME])
                        .output()
                        .await;
                    if swap.rollback().is_ok() {
                        rolled_back = true;
                        let _ = service::restart(None).await;
                    }
                    return Err(CliError::runtime(
                        "service_unhealthy",
                        format!(
                            "restarted Brain did not become healthy with version {}{}",
                            release.version,
                            if rolled_back {
                                "; rolled back to previous binary"
                            } else {
                                ""
                            }
                        ),
                        Some("Inspect logs with `velvet-brain service status`."),
                    )
                    .into());
                }
            }
        } else {
            #[cfg(windows)]
            let _ = crate::process::tokio_command("schtasks")
                .args(["/End", "/TN", service::SCHTASKS_NAME])
                .output()
                .await;
            if swap.rollback().is_ok() {
                rolled_back = true;
                let _ = service::restart(None).await;
            }
            return Err(CliError::runtime(
                "service_restart_failed",
                format!(
                    "updated binary but failed to restart the background service{}",
                    if rolled_back {
                        "; rolled back to previous binary"
                    } else {
                        ""
                    }
                ),
                Some("Check `velvet-brain service status` and restart manually."),
            )
            .into());
        }
    }

    // 9. Refresh bundled core plugins ONLY AFTER binary swap + service health verification
    //    succeed (never deleting user companion pack plugins).
    let (plugins_refreshed, plugins_skipped_reason) = refresh_core_plugins(
        &extracted.plugins,
        brain_config,
        stage.path(),
        target_exe,
        config_path,
    )
    .await;

    // Best-effort cleanup of Windows `.old` files now that any running service has restarted.
    swap.cleanup_aside_best_effort();

    let mut human = format!(
        "Updated velvet-brain: {} -> {} (SHA-256 verified)",
        current_version, release.version
    );
    for replaced in &swap.replaced {
        human.push_str(&format!("\n  binary:  {}", replaced.display()));
    }
    if !plugins_refreshed.is_empty() {
        human.push_str(&format!("\n  plugins: {}", plugins_refreshed.join(", ")));
    } else if let Some(reason) = &plugins_skipped_reason {
        human.push_str(&format!("\n  plugins: skipped ({reason})"));
    }
    if service_restarted && verified_version.is_some() {
        human.push_str("\n  service: restarted and verified healthy");
    } else if service_restarted {
        human.push_str(
            "\n  service: restarted (health version not verified; no local config loaded)",
        );
    } else if service_was_running && service_binary_warning.is_some() {
        human.push_str("\n  service: not restarted (service unit points to a different binary)");
    } else if service_was_running && options.no_restart {
        human.push_str(
            "\n  service: not restarted (--no-restart); run `velvet-brain service restart`",
        );
    }
    if let Some(warn) = &service_binary_warning {
        human.push_str(&format!("\n  warning: {warn}"));
    }

    let version_verified = parse_comparable_version(&reported_version)
        .is_some_and(|v| compare_precedence(&v, &release.version).is_eq());

    let payload = json!({
        "updated": true,
        "from": current_version,
        "to": release.version.to_string(),
        "tag": release.tag,
        "target": asset.target,
        "source": source.label(),
        "release_url": release.release_url,
        "verified": {
            "sha256": true,
            "version": version_verified,
        },
        "replaced": swap.replaced,
        "plugins": {
            "refreshed": plugins_refreshed,
            "skipped_reason": plugins_skipped_reason,
        },
        "service": service_before.map(|svc| json!({
            "manager": svc.manager,
            "was_running": service_was_running,
            "restarted": service_restarted,
            "verified_version": verified_version,
            "warning": service_binary_warning,
        })),
        "rolled_back": rolled_back,
    });

    Ok(Output::new(payload)?.human(human))
}

async fn resolve_release(
    client: &reqwest::Client,
    source: &ReleaseSource,
    asset: PlatformAsset,
    requested_version: Option<&str>,
    verify_exists: bool,
) -> Result<ResolvedRelease> {
    if let Some(raw) = requested_version {
        let (tag, version) = validate_release_tag(raw).ok_or_else(|| {
            CliError::usage(
                "invalid_version",
                format!("invalid release tag {raw:?}; expected e.g. v0.2.0"),
            )
        })?;
        let (archive_url, sums_url, release_url) = match source {
            ReleaseSource::GitHub => (
                Url::parse(&format!(
                    "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{tag}/{}",
                    asset.archive_name
                ))?,
                Url::parse(&format!(
                    "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{tag}/SHA256SUMS.txt"
                ))?,
                build_release_url(&tag),
            ),
            ReleaseSource::Mirror(base) => {
                let base_str = base.as_str().trim_end_matches('/');
                (
                    Url::parse(&format!("{base_str}/{}", asset.archive_name))?,
                    Url::parse(&format!("{base_str}/SHA256SUMS.txt"))?,
                    None,
                )
            }
            #[cfg(test)]
            ReleaseSource::TestLoopback { download_base, .. } => {
                let base_str = download_base.as_str().trim_end_matches('/');
                (
                    Url::parse(&format!(
                        "{base_str}/releases/download/{tag}/{}",
                        asset.archive_name
                    ))?,
                    Url::parse(&format!(
                        "{base_str}/releases/download/{tag}/SHA256SUMS.txt"
                    ))?,
                    build_release_url(&tag),
                )
            }
        };
        // In `--check --version TAG` mode, confirm the release's SHA256SUMS.txt exists
        // and lists the asset for this platform before reporting availability.
        if verify_exists {
            let sums_bytes = download_bounded_bytes(
                client,
                sums_url.clone(),
                archive::MAX_SHA256SUMS_BYTES as u64,
                "SHA256SUMS.txt",
            )
            .await?;
            archive::parse_sha256sums(&sums_bytes, asset.archive_name).map_err(|e| {
                CliError::runtime(
                    "download_failed",
                    format!(
                        "release {tag} does not publish a valid checksum for {}: {e}",
                        asset.archive_name
                    ),
                    None,
                )
            })?;
        }
        return Ok(ResolvedRelease {
            tag,
            version,
            release_url,
            archive_url,
            sums_url,
        });
    }

    // No explicit version: query GitHub Releases API (or test loopback API).
    let api_url = match source {
        ReleaseSource::GitHub => Url::parse(&format!(
            "https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
        ))?,
        ReleaseSource::Mirror(_) => {
            return Err(CliError::runtime(
                "mirror_unsupported",
                "VELVET_RELEASE_BASE mirror requires an explicit --version TAG",
                Some("Run `velvet-brain update --version vX.Y.Z` when using a custom mirror."),
            )
            .into());
        }
        #[cfg(test)]
        ReleaseSource::TestLoopback { api_base, .. } => Url::parse(&format!(
            "{}/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest",
            api_base.as_str().trim_end_matches('/')
        ))?,
    };

    let response = client
        .get(api_url)
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|_| {
            CliError::runtime(
                "download_failed",
                "could not reach GitHub Releases API",
                Some("Check internet connectivity and retry."),
            )
        })?;

    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::FORBIDDEN {
        return Err(CliError::runtime(
            "rate_limited",
            format!("GitHub Releases API returned HTTP {}", status.as_u16()),
            Some("Wait before retrying, or specify --version vX.Y.Z directly."),
        )
        .into());
    }
    if !status.is_success() {
        return Err(CliError::runtime(
            "download_failed",
            format!(
                "GitHub Releases API returned HTTP {} (no public release found)",
                status.as_u16()
            ),
            None,
        )
        .into());
    }

    let body =
        read_response_bounded(response, MAX_RELEASE_JSON_BYTES as u64, "release metadata").await?;

    #[derive(Deserialize)]
    struct GithubRelease {
        tag_name: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
    }

    let parsed: GithubRelease = serde_json::from_slice(&body).map_err(|_| {
        CliError::runtime(
            "download_failed",
            "invalid JSON returned by GitHub Releases API",
            None,
        )
    })?;
    if parsed.draft || parsed.prerelease {
        return Err(CliError::runtime(
            "download_failed",
            "latest GitHub release is a draft or prerelease",
            Some("Pass --version vX.Y.Z explicitly to install a prerelease."),
        )
        .into());
    }
    let version = parse_stable_release_tag(&parsed.tag_name).ok_or_else(|| {
        CliError::runtime(
            "version_mismatch",
            format!("unexpected release tag from GitHub: {:?}", parsed.tag_name),
            None,
        )
    })?;
    let tag = parsed.tag_name;
    let release_url = build_release_url(&tag);

    let (archive_url, sums_url) = match source {
        ReleaseSource::GitHub => (
            Url::parse(&format!(
                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{tag}/{}",
                asset.archive_name
            ))?,
            Url::parse(&format!(
                "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/{tag}/SHA256SUMS.txt"
            ))?,
        ),
        ReleaseSource::Mirror(_) => unreachable!(),
        #[cfg(test)]
        ReleaseSource::TestLoopback { download_base, .. } => {
            let base_str = download_base.as_str().trim_end_matches('/');
            (
                Url::parse(&format!(
                    "{base_str}/releases/download/{tag}/{}",
                    asset.archive_name
                ))?,
                Url::parse(&format!(
                    "{base_str}/releases/download/{tag}/SHA256SUMS.txt"
                ))?,
            )
        }
    };

    Ok(ResolvedRelease {
        tag,
        version,
        release_url,
        archive_url,
        sums_url,
    })
}

fn is_public_https(url: &Url) -> bool {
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

fn is_allowed_github_download(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host(),
            Some(Host::Domain(host))
                if GITHUB_ALLOWED_HOSTS
                    .iter()
                    .any(|allowed| host.eq_ignore_ascii_case(allowed))
        )
}

fn build_download_client(source: &ReleaseSource) -> Result<reqwest::Client> {
    match source {
        ReleaseSource::GitHub => Ok(velvet_artwork::public_client_builder()
            .https_only(true)
            .no_proxy()
            .referer(false)
            .no_gzip()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .redirect(Policy::custom(|hop| {
                if hop.previous().len() <= 5 && is_allowed_github_download(hop.url()) {
                    hop.follow()
                } else {
                    hop.error("release download redirect refused")
                }
            }))
            .build()?),
        ReleaseSource::Mirror(base) => {
            let allowed_origin = base.origin().ascii_serialization();
            Ok(velvet_artwork::public_client_builder()
                .https_only(true)
                .no_proxy()
                .referer(false)
                .no_gzip()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(120))
                .redirect(Policy::custom(move |hop| {
                    if hop.previous().len() <= 5
                        && is_public_https(hop.url())
                        && hop.url().origin().ascii_serialization() == allowed_origin
                    {
                        hop.follow()
                    } else {
                        hop.error("mirror redirect refused")
                    }
                }))
                .build()?)
        }
        #[cfg(test)]
        ReleaseSource::TestLoopback { .. } => Ok(reqwest::Client::builder()
            .no_proxy()
            .referer(false)
            .no_gzip()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(15))
            .redirect(Policy::none())
            .build()?),
    }
}

async fn download_bounded_bytes(
    client: &reqwest::Client,
    url: Url,
    limit: u64,
    label: &str,
) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .header(header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|_| {
            CliError::runtime(
                "download_failed",
                format!("could not download {label}"),
                None,
            )
        })?;
    if !response.status().is_success() {
        return Err(CliError::runtime(
            "download_failed",
            format!(
                "downloading {label} failed (HTTP {})",
                response.status().as_u16()
            ),
            None,
        )
        .into());
    }
    read_response_bounded(response, limit, label).await
}

async fn read_response_bounded(
    mut response: reqwest::Response,
    limit: u64,
    label: &str,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        CliError::runtime(
            "download_failed",
            format!("interrupted while reading {label}"),
            None,
        )
    })? {
        if (out.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(CliError::runtime(
                "download_failed",
                format!("{label} exceeded maximum allowed size ({limit} bytes)"),
                None,
            )
            .into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn download_and_hash_to_file(
    client: &reqwest::Client,
    url: Url,
    dest: &Path,
    limit: u64,
) -> Result<[u8; 32]> {
    let mut response = client
        .get(url)
        .header(header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|_| {
            CliError::runtime(
                "download_failed",
                "could not download release archive",
                None,
            )
        })?;
    if !response.status().is_success() {
        return Err(CliError::runtime(
            "download_failed",
            format!(
                "downloading release archive failed (HTTP {})",
                response.status().as_u16()
            ),
            None,
        )
        .into());
    }

    let mut file = create_private_stage_file(dest)?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;

    while let Some(chunk) = response.chunk().await.map_err(|_| {
        CliError::runtime(
            "download_failed",
            "interrupted while downloading release archive",
            None,
        )
    })? {
        total = total.saturating_add(chunk.len() as u64);
        if total > limit {
            return Err(CliError::runtime(
                "download_failed",
                format!("release archive exceeded maximum allowed size ({limit} bytes)"),
                None,
            )
            .into());
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .context("write downloaded archive chunk")?;
    }
    file.flush()?;
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest)
}

fn create_private_stage_file(path: &Path) -> Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .with_context(|| format!("create staging file {}", path.display()))
}

fn write_staged_executable(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o700);
    }
    let mut file = opts
        .open(path)
        .with_context(|| format!("create staged binary {}", path.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;

    // Belt-and-braces on macOS: clear com.apple.quarantine on the open fd without shelling out.
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        let attr = c"com.apple.quarantine";
        // SAFETY: valid file descriptor and NUL-terminated C string.
        unsafe {
            let _ = libc::fremovexattr(file.as_raw_fd(), attr.as_ptr(), 0);
        }
    }

    Ok(())
}

async fn probe_binary_version(bin: &Path) -> Option<semver::Version> {
    let mut cmd = process::tokio_command(bin);
    cmd.env_clear()
        .args(["--version", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() || output.stdout.len() > 4096 {
        return None;
    }
    #[derive(Deserialize)]
    struct VersionReply {
        version: String,
    }
    let reply: VersionReply = serde_json::from_slice(&output.stdout).ok()?;
    parse_comparable_version(&reply.version)
}

async fn verify_staged_binary_version(
    staged_bin: &Path,
    expected: &semver::Version,
) -> Result<String> {
    let mut cmd = process::tokio_command(staged_bin);
    cmd.env_clear()
        .args(["--version", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .map_err(|_| {
            CliError::runtime(
                "version_mismatch",
                "staged binary timed out during --version check",
                None,
            )
        })?
        .map_err(|e| {
            CliError::runtime(
                "archive_invalid",
                format!("could not execute staged binary: {e}"),
                None,
            )
        })?;
    if !output.status.success() {
        return Err(CliError::runtime(
            "version_mismatch",
            "staged binary failed its --version check",
            None,
        )
        .into());
    }
    ensure!(
        output.stdout.len() <= 4096,
        "staged binary --version output exceeded 4 KiB"
    );
    #[derive(Deserialize)]
    struct VersionReply {
        version: String,
    }
    let reply: VersionReply = serde_json::from_slice(&output.stdout).map_err(|_| {
        CliError::runtime(
            "version_mismatch",
            "staged binary returned invalid JSON for --version --json",
            None,
        )
    })?;
    let parsed = parse_comparable_version(&reply.version).ok_or_else(|| {
        CliError::runtime(
            "version_mismatch",
            format!(
                "staged binary reported unparseable version {:?}",
                reply.version
            ),
            None,
        )
    })?;
    if compare_precedence(&parsed, expected).is_ne() {
        return Err(CliError::runtime(
            "version_mismatch",
            format!(
                "staged binary reported version {} instead of expected {}",
                reply.version, expected
            ),
            None,
        )
        .into());
    }
    Ok(reply.version)
}

fn ensure_safe_target_binary(target_exe: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(target_exe)
        .with_context(|| format!("inspect target binary {}", target_exe.display()))?;
    if !meta.is_file() || crate::fs_acl::is_reparse_point_or_symlink(target_exe)? {
        return Err(CliError::runtime(
            "unsafe_install_dir",
            format!(
                "target binary {} must be a regular file, not a symlink",
                target_exe.display()
            ),
            None,
        )
        .into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(CliError::runtime(
                "unsafe_install_dir",
                format!(
                    "target binary {} is not owned by the current user",
                    target_exe.display()
                ),
                None,
            )
            .into());
        }
    }
    Ok(())
}

struct SwapJournal {
    replaced: Vec<PathBuf>,
    backups: Vec<(PathBuf, PathBuf)>, // (backup_path, original_dest)
    aside_files: Vec<PathBuf>,        // Windows .old files to delete best-effort
}

impl SwapJournal {
    fn rollback(&self) -> Result<()> {
        let mut first_err: Option<anyhow::Error> = None;
        for (backup, dest) in self.backups.iter().rev() {
            if backup.exists()
                && let Err(err) = crate::fs_acl::rename_replacing(backup, dest)
                && first_err.is_none()
            {
                first_err = Some(err.into());
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn cleanup_aside_best_effort(&self) {
        for path in &self.aside_files {
            if fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn random_hex_suffix() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    hex::encode(bytes)
}

fn perform_atomic_binary_swap(
    target_exe: &Path,
    bin_dir: &Path,
    #[cfg_attr(windows, allow(unused_variables))] stage_dir: &Path,
    staged_primary: &Path,
    staged_windowless: Option<&Path>,
) -> Result<SwapJournal> {
    let mut journal = SwapJournal {
        replaced: Vec::new(),
        backups: Vec::new(),
        aside_files: Vec::new(),
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = staged_windowless;
        // Re-check symlink_metadata immediately before swapping.
        ensure_safe_target_binary(target_exe)?;

        let backup_primary = stage_dir.join("velvet-brain.bak");
        fs::hard_link(target_exe, &backup_primary)
            .or_else(|_| fs::copy(target_exe, &backup_primary).map(|_| ()))
            .context("could not back up current velvet-brain binary")?;
        journal
            .backups
            .push((backup_primary, target_exe.to_path_buf()));

        fs::set_permissions(staged_primary, fs::Permissions::from_mode(0o755))?;
        // Atomic rename onto target_exe replaces the directory entry with a new inode,
        // keeping macOS code-signed running binaries safe from in-place modification SIGKILL.
        if let Err(err) = crate::fs_acl::rename_replacing(staged_primary, target_exe) {
            let _ = journal.rollback();
            return Err(err).context("could not replace velvet-brain binary");
        }
        journal.replaced.push(target_exe.to_path_buf());

        // Atomically ensure sibling `velvet` symlink points to the primary binary's filename.
        if let Some(target_name) = target_exe.file_name() {
            let alias = bin_dir.join("velvet");
            let temp_link = bin_dir.join(format!(".velvet-link-{}", random_hex_suffix()));
            if std::os::unix::fs::symlink(target_name, &temp_link).is_ok() {
                if fs::rename(&temp_link, &alias).is_ok() {
                    journal.replaced.push(alias);
                } else {
                    let _ = fs::remove_file(&temp_link);
                }
            }
        }
        Ok(journal)
    }

    #[cfg(windows)]
    {
        let suffix = random_hex_suffix();
        // Clean up any stale fixed or random-suffix `.old` files left by previous updates
        // or install.ps1 (best-effort; files still locked by another running process are skipped).
        if let Ok(entries) = fs::read_dir(bin_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                let is_velvet_old = (name.starts_with("velvet-brain.exe.")
                    || name.starts_with("velvet-brainw.exe.")
                    || name.starts_with("velvet.exe."))
                    && name.ends_with(".old");
                if is_velvet_old && entry.file_type().is_ok_and(|t| t.is_file()) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }

        // 1. Primary velvet-brain.exe: rename running binary aside, then move staged into place.
        ensure_safe_target_binary(target_exe)?;
        let primary_aside = bin_dir.join(format!("velvet-brain.exe.{suffix}.old"));
        crate::fs_acl::rename_replacing(target_exe, &primary_aside)
            .context("could not move running velvet-brain.exe aside")?;
        journal
            .backups
            .push((primary_aside.clone(), target_exe.to_path_buf()));
        journal.aside_files.push(primary_aside);

        if let Err(err) = crate::fs_acl::rename_replacing(staged_primary, target_exe) {
            let _ = journal.rollback();
            return Err(err).context("could not install new velvet-brain.exe");
        }
        journal.replaced.push(target_exe.to_path_buf());

        // 2. Windowless velvet-brainw.exe (used by Task Scheduler), if shipped in archive.
        if let Some(staged_win) = staged_windowless {
            let dest_win = bin_dir.join("velvet-brainw.exe");
            if fs::symlink_metadata(&dest_win).is_ok_and(|m| m.is_file()) {
                let win_aside = bin_dir.join(format!("velvet-brainw.exe.{suffix}.old"));
                if crate::fs_acl::rename_replacing(&dest_win, &win_aside).is_ok() {
                    journal.backups.push((win_aside.clone(), dest_win.clone()));
                    journal.aside_files.push(win_aside);
                }
            }
            if let Err(err) = crate::fs_acl::rename_replacing(staged_win, &dest_win) {
                let _ = journal.rollback();
                return Err(err).context("could not install new velvet-brainw.exe");
            }
            journal.replaced.push(dest_win);
        }

        // 3. `velvet.exe` alias (hard link to new velvet-brain.exe, falling back to copy).
        let alias = bin_dir.join("velvet.exe");
        if fs::symlink_metadata(&alias).is_ok_and(|m| m.is_file()) {
            let alias_aside = bin_dir.join(format!("velvet.exe.{suffix}.old"));
            if crate::fs_acl::rename_replacing(&alias, &alias_aside).is_ok() {
                journal.backups.push((alias_aside.clone(), alias.clone()));
                journal.aside_files.push(alias_aside);
            }
        }
        let linked =
            fs::hard_link(target_exe, &alias).or_else(|_| fs::copy(target_exe, &alias).map(|_| ()));
        if let Err(err) = linked {
            let _ = journal.rollback();
            return Err(err).context("could not recreate velvet.exe alias");
        }
        journal.replaced.push(alias);

        Ok(journal)
    }
}

async fn refresh_core_plugins(
    plugins: &BTreeMap<String, Vec<u8>>,
    brain_config: Option<&BrainConfig>,
    stage_dir: &Path,
    new_binary: &Path,
    config_path: Option<&Path>,
) -> (Vec<String>, Option<String>) {
    if plugins.is_empty() {
        return (Vec::new(), Some("archive contained no plugins".into()));
    }
    let Some(cfg) = brain_config else {
        return (Vec::new(), Some("no local velvet.toml found".into()));
    };
    if !cfg.plugins_dir.is_absolute() && !cfg.plugins_dir.is_dir() {
        return (Vec::new(), Some("relative_plugins_dir".into()));
    }

    let staged_plugins_dir = stage_dir.join("plugins");
    if fs::create_dir_all(&staged_plugins_dir).is_err() {
        return (
            Vec::new(),
            Some("could not create plugin staging dir".into()),
        );
    }
    for (name, bytes) in plugins {
        if fs::write(staged_plugins_dir.join(name), bytes).is_err() {
            return (Vec::new(), Some("could not stage plugin files".into()));
        }
    }

    // Prefer delegating to the newly installed binary's `plugin install` so any WIT ABI
    // bump in the new release validates against the new host. Fall back to atomic direct
    // swap of verified `.component.wasm` files if the binary doesn't support it (e.g. test stub).
    let mut cmd = process::tokio_command(new_binary);
    cmd.args(["plugin", "install"])
        .arg(&staged_plugins_dir)
        .arg("--json");
    if let Some(cfg_path) = config_path
        && cfg_path.is_file()
    {
        cmd.arg("--config").arg(cfg_path);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    if let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await
        && output.status.success()
    {
        let names: Vec<String> = plugins.keys().cloned().collect();
        return (names, None);
    }

    // Fallback: atomic swap of only the archive's core plugin files (never deleting user plugins).
    match atomic_swap_plugin_files(&cfg.plugins_dir, &staged_plugins_dir, plugins) {
        Ok(names) => (names, None),
        Err(err) => (Vec::new(), Some(format!("plugin refresh failed: {err}"))),
    }
}

fn atomic_swap_plugin_files(
    dest_dir: &Path,
    staged_dir: &Path,
    plugins: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<String>> {
    fs::create_dir_all(dest_dir)?;
    let _lock = config::lock_for_update(&dest_dir.join(".components"))?;
    let backups = staged_dir.join("backups");
    fs::create_dir_all(&backups)?;

    let names: Vec<String> = plugins.keys().cloned().collect();
    for name in &names {
        let dest = dest_dir.join(name);
        match fs::symlink_metadata(&dest) {
            Ok(meta) if meta.is_file() => {
                fs::hard_link(&dest, backups.join(name))
                    .or_else(|_| fs::copy(&dest, backups.join(name)).map(|_| ()))?;
            }
            Ok(_) => bail!("destination plugin {name} must be a regular file"),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }

    for (index, name) in names.iter().enumerate() {
        let from = staged_dir.join(name);
        let to = dest_dir.join(name);
        // Copy to same filesystem as dest_dir first so rename is atomic even across mounts.
        let temp_dest = dest_dir.join(format!(".{name}.new.{}", random_hex_suffix()));
        let swap_res = fs::copy(&from, &temp_dest)
            .and_then(|_| crate::fs_acl::rename_replacing(&temp_dest, &to));
        if let Err(err) = swap_res {
            let _ = fs::remove_file(&temp_dest);
            for published in &names[..index] {
                let bak = backups.join(published);
                let dst = dest_dir.join(published);
                if bak.exists() {
                    let _ = fs::copy(&bak, &dst);
                } else {
                    let _ = fs::remove_file(&dst);
                }
            }
            return Err(err.into());
        }
    }
    Ok(names)
}

fn service_references_exe(unit_path: &Path, target_exe: &Path) -> bool {
    let Ok(bytes) = fs::read(unit_path) else {
        return true;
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
    if let Some(s) = target_exe.to_str()
        && text.contains(s)
    {
        return true;
    }
    if let Some(parent) = target_exe.parent()
        && let Some(win) = parent.join("velvet-brainw.exe").to_str()
        && text.contains(win)
    {
        return true;
    }
    false
}

async fn wait_for_restarted_version(base: &Url, expected: &semver::Version) -> Option<String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_secs(2))
        .build()
        .ok()?;
    let health_url = base.join("/health").ok()?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(resp) = client.get(health_url.clone()).send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<serde_json::Value>().await
            && let Some(ver_str) = val.get("version").and_then(|v| v.as_str())
            && let Some(parsed) = parse_comparable_version(ver_str)
            && compare_precedence(&parsed, expected).is_eq()
        {
            return Some(ver_str.to_owned());
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[cfg(unix)]
    use axum::{Router, routing::get};
    #[cfg(unix)]
    use flate2::{Compression, write::GzEncoder};

    #[cfg(unix)]
    fn make_stub_script(version: &str) -> Vec<u8> {
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  printf '{{\"version\":\"{version}\"}}\\n'\n  exit 0\nfi\nexit 1\n"
        )
        .into_bytes()
    }

    #[cfg(unix)]
    fn make_release_tarball(pkg_root: &str, version: &str, bin_bytes: &[u8]) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            let mut add = |path: &str, data: &[u8], mode: u32| {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(mode);
                builder.append_data(&mut h, path, data).unwrap();
            };
            add(&format!("{pkg_root}/velvet-brain"), bin_bytes, 0o755);
            add(
                &format!("{pkg_root}/VERSION"),
                format!("{version}\n").as_bytes(),
                0o644,
            );
            add(
                &format!("{pkg_root}/plugins/tmdb.component.wasm"),
                b"\0asm\x0d\x00\x01\x00",
                0o644,
            );
            let mut link_h = tar::Header::new_gnu();
            link_h.set_entry_type(tar::EntryType::Symlink);
            link_h.set_size(0);
            builder
                .append_link(&mut link_h, format!("{pkg_root}/velvet"), "velvet-brain")
                .unwrap();
            builder.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn full_update_verifies_sha256_swaps_binary_and_preserves_user_plugins() {
        use std::os::unix::fs::PermissionsExt;

        let asset = current_platform_asset().unwrap();
        let new_bin = make_stub_script("0.2.0");
        let tarball = make_release_tarball(asset.pkg_root, "0.2.0", &new_bin);
        let digest = hex::encode(Sha256::digest(&tarball));
        let sums = format!("{digest}  {}\n", asset.archive_name);

        let tb_clone = tarball.clone();
        let sums_clone = sums.clone();
        let archive_route = format!("/releases/download/v0.2.0/{}", asset.archive_name);
        let app = Router::new()
            .route(
                "/repos/getvelvet/velvet/releases/latest",
                get(|| async {
                    serde_json::json!({
                        "tag_name": "v0.2.0",
                        "draft": false,
                        "prerelease": false
                    })
                    .to_string()
                }),
            )
            .route(
                &archive_route,
                get(move || {
                    let data = tb_clone.clone();
                    async move { data }
                }),
            )
            .route(
                "/releases/download/v0.2.0/SHA256SUMS.txt",
                get(move || {
                    let s = sums_clone.clone();
                    async move { s }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base_url = Url::parse(&format!("http://{addr}")).unwrap();
        let source = ReleaseSource::TestLoopback {
            api_base: base_url.clone(),
            download_base: base_url,
        };

        let temp = tempfile::tempdir().unwrap();
        let bin_dir = temp.path().join("bin");
        let plugins_dir = temp.path().join("plugins");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let exe_path = bin_dir.join("velvet-brain");
        fs::write(&exe_path, make_stub_script("0.1.0")).unwrap();
        fs::set_permissions(&exe_path, fs::Permissions::from_mode(0o755)).unwrap();
        // Existing user companion plugin MUST be preserved!
        fs::write(plugins_dir.join("torrentio.component.wasm"), b"\0asm-user").unwrap();
        // Existing old core plugin should be replaced.
        fs::write(plugins_dir.join("tmdb.component.wasm"), b"\0asm-old").unwrap();

        let cfg = BrainConfig {
            plugins_dir: plugins_dir.clone(),
            ..Default::default()
        };

        // 1. --check reports update available without touching disk
        let check_out = execute_update(
            &source,
            asset,
            "0.1.0",
            &exe_path,
            Some(&cfg),
            None,
            UpdateOptions {
                check_only: true,
                version: None,
                allow_downgrade: false,
                no_restart: true,
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(check_out.value["update_available"], json!(true));
        assert_eq!(check_out.value["latest_version"], json!("0.2.0"));
        assert_eq!(fs::read(&exe_path).unwrap(), make_stub_script("0.1.0"));

        // 2. Downgrade refused without --allow-downgrade
        let downgrade_err = execute_update(
            &source,
            asset,
            "0.3.0",
            &exe_path,
            Some(&cfg),
            None,
            UpdateOptions {
                check_only: false,
                version: Some("v0.2.0".into()),
                allow_downgrade: false,
                no_restart: true,
            },
            false,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            downgrade_err
                .downcast_ref::<CliError>()
                .map(|e| e.code.as_ref()),
            Some("downgrade_refused")
        );

        // 3. Full update succeeds, updates binary + symlink + core plugin, preserves user plugin
        let out = execute_update(
            &source,
            asset,
            "0.1.0",
            &exe_path,
            Some(&cfg),
            None,
            UpdateOptions {
                check_only: false,
                version: None,
                allow_downgrade: false,
                no_restart: true,
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.value["updated"], json!(true));
        assert_eq!(out.value["to"], json!("0.2.0"));
        assert_eq!(out.value["verified"]["sha256"], json!(true));
        assert_eq!(fs::read(&exe_path).unwrap(), new_bin);
        assert_eq!(
            fs::read_link(bin_dir.join("velvet")).unwrap(),
            PathBuf::from("velvet-brain")
        );
        assert_eq!(
            fs::read(plugins_dir.join("tmdb.component.wasm")).unwrap(),
            b"\0asm\x0d\x00\x01\x00"
        );
        assert_eq!(
            fs::read(plugins_dir.join("torrentio.component.wasm")).unwrap(),
            b"\0asm-user"
        );

        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tampered_checksum_aborts_before_extraction_or_swap() {
        use std::os::unix::fs::PermissionsExt;

        let asset = current_platform_asset().unwrap();
        let tarball = make_release_tarball(asset.pkg_root, "0.2.0", &make_stub_script("0.2.0"));
        let wrong_digest = "0".repeat(64);
        let sums = format!("{wrong_digest}  {}\n", asset.archive_name);

        let tb_clone = tarball.clone();
        let archive_route = format!("/releases/download/v0.2.0/{}", asset.archive_name);
        let app = Router::new()
            .route(
                "/repos/getvelvet/velvet/releases/latest",
                get(|| async {
                    serde_json::json!({
                        "tag_name": "v0.2.0",
                        "draft": false,
                        "prerelease": false
                    })
                    .to_string()
                }),
            )
            .route(&archive_route, get(move || async move { tb_clone }))
            .route(
                "/releases/download/v0.2.0/SHA256SUMS.txt",
                get(move || async move { sums }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base_url = Url::parse(&format!("http://{addr}")).unwrap();
        let source = ReleaseSource::TestLoopback {
            api_base: base_url.clone(),
            download_base: base_url,
        };

        let temp = tempfile::tempdir().unwrap();
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let exe_path = bin_dir.join("velvet-brain");
        let original = make_stub_script("0.1.0");
        fs::write(&exe_path, &original).unwrap();
        fs::set_permissions(&exe_path, fs::Permissions::from_mode(0o755)).unwrap();

        let err = execute_update(
            &source,
            asset,
            "0.1.0",
            &exe_path,
            None,
            None,
            UpdateOptions {
                check_only: false,
                version: None,
                allow_downgrade: false,
                no_restart: true,
            },
            false,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            err.downcast_ref::<CliError>().map(|e| e.code.as_ref()),
            Some("checksum_mismatch")
        );
        // Binary completely untouched
        assert_eq!(fs::read(&exe_path).unwrap(), original);
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn version_mismatch_and_rollback_preserve_original_binary() {
        use std::os::unix::fs::PermissionsExt;

        let asset = current_platform_asset().unwrap();
        // Archive claims v0.2.0 in tag/VERSION, but staged binary lies and reports 0.9.9!
        let lying_bin = make_stub_script("0.9.9");
        let tarball = make_release_tarball(asset.pkg_root, "0.2.0", &lying_bin);
        let digest = hex::encode(Sha256::digest(&tarball));
        let sums = format!("{digest}  {}\n", asset.archive_name);

        let tb_clone = tarball.clone();
        let archive_route = format!("/releases/download/v0.2.0/{}", asset.archive_name);
        let app = Router::new()
            .route(
                "/repos/getvelvet/velvet/releases/latest",
                get(|| async {
                    serde_json::json!({
                        "tag_name": "v0.2.0",
                        "draft": false,
                        "prerelease": false
                    })
                    .to_string()
                }),
            )
            .route(&archive_route, get(move || async move { tb_clone }))
            .route(
                "/releases/download/v0.2.0/SHA256SUMS.txt",
                get(move || async move { sums }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base_url = Url::parse(&format!("http://{addr}")).unwrap();
        let source = ReleaseSource::TestLoopback {
            api_base: base_url.clone(),
            download_base: base_url,
        };

        let temp = tempfile::tempdir().unwrap();
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let exe_path = bin_dir.join("velvet-brain");
        let original = make_stub_script("0.1.0");
        fs::write(&exe_path, &original).unwrap();
        fs::set_permissions(&exe_path, fs::Permissions::from_mode(0o755)).unwrap();

        let err = execute_update(
            &source,
            asset,
            "0.1.0",
            &exe_path,
            None,
            None,
            UpdateOptions {
                check_only: false,
                version: None,
                allow_downgrade: false,
                no_restart: true,
            },
            false,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            err.downcast_ref::<CliError>().map(|e| e.code.as_ref()),
            Some("version_mismatch")
        );
        assert_eq!(fs::read(&exe_path).unwrap(), original);

        // Explicitly verify SwapJournal::rollback restores original binary
        let stage = tempfile::Builder::new().tempdir_in(&bin_dir).unwrap();
        let staged = stage.path().join("velvet-brain");
        fs::write(&staged, b"new-broken-bin").unwrap();
        let journal =
            perform_atomic_binary_swap(&exe_path, &bin_dir, stage.path(), &staged, None).unwrap();
        assert_eq!(fs::read(&exe_path).unwrap(), b"new-broken-bin");
        journal.rollback().unwrap();
        assert_eq!(fs::read(&exe_path).unwrap(), original);

        server.abort();
    }
}
