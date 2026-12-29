//! `velvet-brain uninstall`: clean, safe teardown across Linux, macOS, and Windows.
//!
//! Safety guarantees:
//! - Stops and removes the OS background service (`systemd` / `launchd` / Task Scheduler).
//! - Removes user-installed binaries (`velvet-brain`, `velvet` symlink/alias, `velvet-brainw.exe`)
//!   only after verifying positive ownership (refusing Cargo builds, Docker, or system packages).
//! - **Preserves** config, secrets, `velvet.db`, watch history, artwork, plugins, and logs by
//!   default, printing their exact paths so nothing is lost accidentally.
//! - Explicit `--purge-data` requires `--yes` (non-TTY/`--json`) or interactive `yes` confirmation,
//!   supports `--dry-run`, enforces strict forbidden-target + local-library overlap + no-symlink
//!   guards, and deletes only allowlisted Velvet-owned files (never blind `remove_dir_all`).

use std::fs;
use std::io::{self, BufRead, ErrorKind, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    CliError, Output, absolute, config_path, local_url, service, strip_verbatim_prefix,
    update::{InstallKind, classify_install, resolve_primary_binary},
};
use crate::config::{self, BrainConfig, CliOptions};

#[derive(Debug, Clone)]
pub struct UninstallOptions {
    pub purge_data: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub keep_binary: bool,
    pub service_kind: Option<service::Kind>,
    pub json: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct PathEntry {
    path: PathBuf,
    kind: &'static str,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct KeptEntry {
    path: PathBuf,
    reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct RefusedEntry {
    path: PathBuf,
    code: &'static str,
    reason: String,
}

/// Velvet-owned filenames inside `data_dir` that `--purge-data` is permitted to delete.
const VELVET_DATA_FILES: &[&str] = &[
    "velvet.db",
    "velvet.db-wal",
    "velvet.db-shm",
    "admin.token",
    "brain-identity.pk8",
    "tv-pairing-code",
    "first-run-setup.url",
];

/// Velvet-owned `.lock` files inside `data_dir` that `--purge-data` may delete.
const VELVET_DATA_LOCKS: &[&str] = &[
    "velvet.db.lock",
    "admin.token.lock",
    "brain-identity.pk8.lock",
    "tv-pairing-code.lock",
    "first-run-setup.url.lock",
];

/// Whether `name` is a database snapshot that `velvet-db` made before a
/// migration: `velvet.db.pre-<epoch>`, in the four lowercase hex digits it
/// writes, or a sidecar of one.
fn is_migration_snapshot(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("velvet.db.pre-") else {
        return false;
    };
    let epoch = ["-wal", "-shm"]
        .iter()
        .find_map(|sidecar| rest.strip_suffix(sidecar))
        .unwrap_or(rest);
    epoch.len() == 4
        && epoch
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Velvet-owned subdirectories inside `data_dir` that `--purge-data` is permitted to delete
/// (only when `data_dir` also contains at least one positive Velvet marker file).
const VELVET_DATA_SUBDIRS: &[&str] = &["artwork", "cache", "watch"];

pub(super) async fn run(cli: &CliOptions, options: UninstallOptions) -> Result<Output> {
    let raw_cfg = config_path(cli);
    let resolved_cfg = absolute(&raw_cfg)?;
    let cfg_exists = resolved_cfg.is_file();
    let brain = config::load_client_brain(cli).ok();
    let invoked_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .map(strip_verbatim_prefix);
    let cwd = std::env::current_dir().ok().map(strip_verbatim_prefix);

    execute_uninstall(
        &resolved_cfg,
        cfg_exists,
        brain.as_ref(),
        invoked_exe.as_deref(),
        cwd.as_deref(),
        options,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_uninstall(
    config_file: &Path,
    config_exists: bool,
    brain: Option<&BrainConfig>,
    target_exe: Option<&Path>,
    cwd: Option<&Path>,
    options: UninstallOptions,
    manage_service: bool,
) -> Result<Output> {
    let mut to_remove: Vec<PathEntry> = Vec::new();
    let mut kept: Vec<KeptEntry> = Vec::new();
    let mut refused: Vec<RefusedEntry> = Vec::new();

    // 1. Plan binary removal (only when positive ownership is verified).
    let mut deferred_windows_self: Vec<PathBuf> = Vec::new();
    let mut windows_bin_dir: Option<PathBuf> = None;
    let resolved_primary = target_exe.map(resolve_primary_binary);

    if !options.keep_binary
        && let Some(ref exe) = resolved_primary
    {
        match classify_install(exe) {
            InstallKind::User => {
                if let Some(bin_dir) = exe.parent() {
                    let exe_name = exe.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if matches!(exe_name, "velvet-brain" | "velvet-brain.exe") {
                        to_remove.push(PathEntry {
                            path: exe.to_path_buf(),
                            kind: "binary",
                        });
                        // Sibling aliases / windowless helper / leftover `.old` files
                        collect_sibling_binaries(bin_dir, exe, &mut to_remove);
                        if cfg!(windows) {
                            windows_bin_dir = Some(strip_verbatim_prefix(bin_dir.to_path_buf()));
                        }
                    } else {
                        kept.push(KeptEntry {
                            path: exe.to_path_buf(),
                            reason: "unexpected binary name; skipped".into(),
                        });
                    }
                }
            }
            InstallKind::Docker => {
                kept.push(KeptEntry {
                    path: exe.to_path_buf(),
                    reason: "container binary; remove the container image instead".into(),
                });
            }
            InstallKind::CargoCheckout => {
                kept.push(KeptEntry {
                    path: exe.to_path_buf(),
                    reason: "Cargo build output; preserved".into(),
                });
            }
            InstallKind::Package | InstallKind::Unmanaged => {
                kept.push(KeptEntry {
                    path: exe.to_path_buf(),
                    reason: "managed or non-user binary; preserved".into(),
                });
            }
        }
    } else if let Some(ref exe) = resolved_primary {
        kept.push(KeptEntry {
            path: exe.to_path_buf(),
            reason: "kept (--keep-binary)".into(),
        });
    }

    // 2. Plan config / secrets / data / plugins / logs (preserved by default, validated for --purge-data).
    let service_kind = options
        .service_kind
        .or_else(|| service::Kind::detect().ok());
    let service_log = service_kind.and_then(|k| k.log_path().ok().flatten());

    let secrets_path = brain.map(|b| b.secrets_path.clone());
    let data_dir = brain.map(|b| b.data_dir.clone());
    let plugins_dir = brain.map(|b| b.plugins_dir.clone());
    let local_libraries: Vec<PathBuf> = brain
        .map(|b| b.local_libraries.iter().map(|l| l.path.clone()).collect())
        .unwrap_or_default();

    if options.purge_data {
        if !config_exists {
            refused.push(RefusedEntry {
                path: config_file.to_path_buf(),
                code: "unsafe_purge_target",
                reason:
                    "refusing --purge-data because config file does not exist (pass --config PATH)"
                        .into(),
            });
        } else if brain.is_none() {
            refused.push(RefusedEntry {
                path: config_file.to_path_buf(),
                code: "unsafe_purge_target",
                reason: "refusing --purge-data because config file could not be parsed as valid velvet.toml".into(),
            });
        } else {
            // Config file must have `.toml` extension
            if config_file
                .extension()
                .and_then(|s| s.to_str())
                .is_none_or(|ext| !ext.eq_ignore_ascii_case("toml"))
            {
                refused.push(RefusedEntry {
                    path: config_file.to_path_buf(),
                    code: "unsafe_purge_target",
                    reason: "refusing --purge-data on config file without .toml extension".into(),
                });
            } else {
                validate_and_queue_file(
                    config_file,
                    "config",
                    target_exe,
                    cwd,
                    &local_libraries,
                    &mut to_remove,
                    &mut refused,
                );
            }
            // Secrets file must strictly be named `secrets.toml`
            if let Some(ref sec) = secrets_path
                && sec.exists()
            {
                if sec
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_none_or(|n| !n.eq_ignore_ascii_case("secrets.toml"))
                {
                    refused.push(RefusedEntry {
                        path: sec.clone(),
                        code: "unsafe_purge_target",
                        reason: "refusing --purge-data on secrets path not named secrets.toml"
                            .into(),
                    });
                } else {
                    validate_and_queue_file(
                        sec,
                        "secrets",
                        target_exe,
                        cwd,
                        &local_libraries,
                        &mut to_remove,
                        &mut refused,
                    );
                }
            }
            // Data directory
            if let Some(ref data) = data_dir
                && data.exists()
            {
                validate_and_queue_dir(
                    data,
                    "data",
                    target_exe,
                    cwd,
                    &local_libraries,
                    &mut to_remove,
                    &mut refused,
                );
            }
            // Plugins directory
            if let Some(ref plugins) = plugins_dir
                && plugins.exists()
            {
                validate_and_queue_dir(
                    plugins,
                    "plugins",
                    target_exe,
                    cwd,
                    &local_libraries,
                    &mut to_remove,
                    &mut refused,
                );
            }
            // Service log file
            if let Some(ref log) = service_log
                && log.exists()
            {
                validate_and_queue_file(
                    log,
                    "log",
                    target_exe,
                    cwd,
                    &local_libraries,
                    &mut to_remove,
                    &mut refused,
                );
            }
        }
    } else {
        // Default: preserve all user config, secrets, database, watch history, plugins, and logs.
        if config_exists {
            kept.push(KeptEntry {
                path: config_file.to_path_buf(),
                reason: "preserved (pass --purge-data to delete)".into(),
            });
        }
        if let Some(ref sec) = secrets_path
            && sec.exists()
        {
            kept.push(KeptEntry {
                path: sec.clone(),
                reason: "preserved (pass --purge-data to delete)".into(),
            });
        }
        if let Some(ref data) = data_dir
            && data.exists()
        {
            kept.push(KeptEntry {
                path: data.clone(),
                reason: "preserved watch history & database (pass --purge-data to delete)".into(),
            });
        }
        if let Some(ref plugins) = plugins_dir
            && plugins.exists()
        {
            kept.push(KeptEntry {
                path: plugins.clone(),
                reason: "preserved plugins (pass --purge-data to delete)".into(),
            });
        }
        if let Some(ref log) = service_log
            && log.exists()
        {
            kept.push(KeptEntry {
                path: log.clone(),
                reason: "preserved logs (pass --purge-data to delete)".into(),
            });
        }
    }

    // If any purge target failed safety validation, refuse before mutating anything!
    if !refused.is_empty() && !options.dry_run {
        let first = &refused[0];
        return Err(CliError::runtime(
            first.code,
            format!("{}: {}", first.path.display(), first.reason),
            Some("Use --dry-run to inspect the resolved paths."),
        )
        .into());
    }

    // 3. Dry run returns full plan without changing system state.
    if options.dry_run {
        let svc_preview = if manage_service {
            service::inspect_local_service().await.map(|s| json!(s))
        } else {
            None
        };
        let human = format_dry_run(&to_remove, &kept, &refused, svc_preview.as_ref());
        return Ok(Output::new(json!({
            "dry_run": true,
            "purge_data": options.purge_data,
            "service": svc_preview,
            "remove": to_remove,
            "kept": kept,
            "refused": refused,
        }))?
        .human(human));
    }

    // 4. Require explicit confirmation for --purge-data.
    if options.purge_data && !options.yes {
        if options.json || !io::stdin().is_terminal() {
            return Err(CliError::usage(
                "confirmation_required",
                "--purge-data permanently deletes config, secrets, and watch history; pass --yes in non-interactive or --json mode",
            )
            .into());
        }
        eprintln!("The following Velvet data and files will be permanently deleted:");
        for entry in &to_remove {
            eprintln!("  [{}] {}", entry.kind, entry.path.display());
        }
        eprint!("Type 'yes' to confirm permanent deletion: ");
        let _ = io::stderr().flush();
        let mut answer = String::new();
        io::stdin()
            .lock()
            .read_line(&mut answer)
            .context("could not read confirmation")?;
        if answer.trim() != "yes" {
            return Err(CliError::usage("cancelled", "uninstall cancelled by user").into());
        }
    }

    // 5. Stop and remove OS background service first.
    let mut service_result: Option<Value> = None;
    if manage_service && let Some(kind) = service_kind {
        let out = service::uninstall(Some(kind)).await?;
        let failed = out.code != 0;
        service_result = Some(out.value);
        if failed {
            return Err(CliError::runtime(
                "service_uninstall_failed",
                "failed to stop or remove the Velvet Brain background service; kept binaries and data intact",
                Some("Inspect `velvet-brain service status` and retry."),
            )
            .into());
        }
    }

    // If purging data, confirm local Brain has actually stopped so Turso DB isn't locked.
    if options.purge_data
        && let Some(cfg) = brain
        && wait_for_brain_stopped(&local_url(cfg)).await
    {
        return Err(CliError::runtime(
            "brain_still_running",
            "a local Velvet Brain process is still responding on /health; stop it before running --purge-data",
            Some("Stop any running `velvet-brain serve` process and re-run uninstall."),
        )
        .into());
    }

    // 6. Execute deletions safely.
    let mut removed: Vec<PathEntry> = Vec::new();
    let mut deferred: Vec<PathBuf> = Vec::new();

    for entry in &to_remove {
        match entry.kind {
            "binary" | "alias" | "binary_old" => {
                // On Windows, the currently running binary cannot be unlinked directly;
                // defer it to a safe detached PowerShell helper after we finish.
                let is_self = target_exe.is_some_and(|e| e == entry.path);
                if cfg!(windows) && is_self {
                    deferred_windows_self.push(entry.path.clone());
                    deferred.push(entry.path.clone());
                    continue;
                }
                match remove_file_no_follow(&entry.path) {
                    Ok(true) => removed.push(entry.clone()),
                    Ok(false) => {}
                    Err(err) if cfg!(windows) => {
                        deferred_windows_self.push(entry.path.clone());
                        deferred.push(entry.path.clone());
                        tracing::debug!(error = %err, path = %entry.path.display(), "deferring locked Windows file");
                    }
                    Err(err) => {
                        kept.push(KeptEntry {
                            path: entry.path.clone(),
                            reason: format!("could not remove: {err}"),
                        });
                    }
                }
            }
            "config" | "secrets" | "log" => {
                // Also remove adjacent `.lock` file if present.
                if let Some(name) = entry.path.file_name() {
                    let mut lock_name = name.to_os_string();
                    lock_name.push(".lock");
                    let _ = remove_file_no_follow(&entry.path.with_file_name(lock_name));
                }
                match remove_file_no_follow(&entry.path) {
                    Ok(true) => {
                        removed.push(entry.clone());
                        if let Some(parent) = entry.path.parent() {
                            try_remove_empty_velvet_dir(parent);
                        }
                    }
                    Ok(false) => {}
                    Err(err) => {
                        kept.push(KeptEntry {
                            path: entry.path.clone(),
                            reason: format!("could not remove: {err}"),
                        });
                    }
                }
            }
            "data" => {
                let leftovers = purge_allowlisted_data_dir(&entry.path)?;
                removed.push(entry.clone());
                for item in leftovers {
                    kept.push(KeptEntry {
                        path: item,
                        reason: "unknown_entry (not created by Velvet; preserved)".into(),
                    });
                }
                if let Some(parent) = entry.path.parent() {
                    try_remove_empty_velvet_dir(parent);
                }
            }
            "plugins" => {
                let leftovers = purge_allowlisted_plugins_dir(&entry.path)?;
                removed.push(entry.clone());
                for item in leftovers {
                    kept.push(KeptEntry {
                        path: item,
                        reason: "unknown_entry (not a .component.wasm plugin; preserved)".into(),
                    });
                }
                if let Some(parent) = entry.path.parent() {
                    try_remove_empty_velvet_dir(parent);
                }
            }
            _ => {}
        }
    }

    // On Windows, spawn the injection-free detached cleanup helper for self-deletion
    // and user PATH cleanup. Report failure cleanly instead of silently ignoring it.
    #[cfg(windows)]
    if !deferred_windows_self.is_empty() || windows_bin_dir.is_some() {
        spawn_windows_cleanup(&deferred_windows_self, windows_bin_dir.as_deref()).map_err(
            |err| {
                CliError::runtime(
                    "cleanup_helper_failed",
                    format!("could not schedule Windows post-exit binary/PATH cleanup: {err}"),
                    Some("Remove the remaining binary and PATH entry manually."),
                )
            },
        )?;
    }
    #[cfg(not(windows))]
    {
        let _ = (&deferred_windows_self, &windows_bin_dir);
    }

    let human = format_uninstall_summary(
        options.purge_data,
        &removed,
        &deferred,
        &kept,
        service_result.as_ref(),
    );

    let payload = json!({
        "dry_run": false,
        "purge_data": options.purge_data,
        "service": service_result,
        "removed": removed,
        "deferred": deferred,
        "kept": kept,
        "refused": refused,
    });

    Ok(Output::new(payload)?.human(human))
}

fn collect_sibling_binaries(bin_dir: &Path, exe: &Path, out: &mut Vec<PathEntry>) {
    #[cfg(unix)]
    {
        let alias = bin_dir.join("velvet");
        if let Ok(meta) = fs::symlink_metadata(&alias)
            && meta.file_type().is_symlink()
            && let Ok(target) = fs::read_link(&alias)
        {
            let target_matches = target == Path::new("velvet-brain")
                || target == exe
                || bin_dir.join(&target).canonicalize().ok().as_deref() == Some(exe);
            if target_matches {
                out.push(PathEntry {
                    path: alias,
                    kind: "alias",
                });
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = exe;
        for (name, kind) in [
            ("velvet-brainw.exe", "binary"),
            ("velvet.exe", "alias"),
            ("velvet-brain.exe.old", "binary_old"),
            ("velvet-brainw.exe.old", "binary_old"),
            ("velvet.exe.old", "binary_old"),
        ] {
            let p = bin_dir.join(name);
            if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
                out.push(PathEntry { path: p, kind });
            }
        }
        // Also collect random-suffix `.old` leftovers from previous updates.
        if let Ok(entries) = fs::read_dir(bin_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if (name.starts_with("velvet-brain.exe.")
                    || name.starts_with("velvet-brainw.exe.")
                    || name.starts_with("velvet.exe."))
                    && name.ends_with(".old")
                    && entry.file_type().is_ok_and(|t| t.is_file())
                {
                    out.push(PathEntry {
                        path: entry.path(),
                        kind: "binary_old",
                    });
                }
            }
        }
    }
    // Remove update lock file in bin_dir if present.
    let lock_file = bin_dir.join(".velvet-update.lock");
    if fs::symlink_metadata(&lock_file).is_ok_and(|m| m.is_file()) {
        out.push(PathEntry {
            path: lock_file,
            kind: "binary_old",
        });
    }
}

fn validate_and_queue_file(
    path: &Path,
    kind: &'static str,
    target_exe: Option<&Path>,
    cwd: Option<&Path>,
    local_libraries: &[PathBuf],
    out: &mut Vec<PathEntry>,
    refused: &mut Vec<RefusedEntry>,
) {
    if !path.is_absolute() {
        refused.push(RefusedEntry {
            path: path.to_path_buf(),
            code: "unsafe_purge_target",
            reason: "refusing to purge a relative path".into(),
        });
        return;
    }
    if crate::fs_acl::is_reparse_point_or_symlink(path).unwrap_or(true) {
        refused.push(RefusedEntry {
            path: path.to_path_buf(),
            code: "unsafe_purge_target",
            reason: "refusing to follow symlink or reparse point".into(),
        });
        return;
    }
    if let Some(reason) = check_forbidden_path(path, target_exe, cwd, local_libraries) {
        refused.push(RefusedEntry {
            path: path.to_path_buf(),
            code: "unsafe_purge_target",
            reason,
        });
        return;
    }
    out.push(PathEntry {
        path: path.to_path_buf(),
        kind,
    });
}

fn validate_and_queue_dir(
    path: &Path,
    kind: &'static str,
    target_exe: Option<&Path>,
    cwd: Option<&Path>,
    local_libraries: &[PathBuf],
    out: &mut Vec<PathEntry>,
    refused: &mut Vec<RefusedEntry>,
) {
    if !path.is_absolute() {
        refused.push(RefusedEntry {
            path: path.to_path_buf(),
            code: "unsafe_purge_target",
            reason: "refusing to purge a relative directory path".into(),
        });
        return;
    }
    if crate::fs_acl::is_reparse_point_or_symlink(path).unwrap_or(true) {
        refused.push(RefusedEntry {
            path: path.to_path_buf(),
            code: "unsafe_purge_target",
            reason: "refusing to purge a symlink or NTFS junction".into(),
        });
        return;
    }
    if let Some(reason) = check_forbidden_path(path, target_exe, cwd, local_libraries) {
        refused.push(RefusedEntry {
            path: path.to_path_buf(),
            code: "unsafe_purge_target",
            reason,
        });
        return;
    }
    out.push(PathEntry {
        path: path.to_path_buf(),
        kind,
    });
}

/// Returns `Some(reason)` if `candidate` is a forbidden/dangerous purge target.
pub(super) fn check_forbidden_path(
    candidate: &Path,
    target_exe: Option<&Path>,
    cwd: Option<&Path>,
    local_libraries: &[PathBuf],
) -> Option<String> {
    // Reject any `..` traversal component directly so validation and deletion can never
    // diverge across a symlinked ancestor.
    if candidate.components().any(|c| c == Component::ParentDir) {
        return Some("target path contains parent-directory traversal (`..`)".into());
    }
    // Verify no ancestor directory from the path itself is a symlink/junction.
    let mut prefix = PathBuf::new();
    for comp in candidate.components() {
        prefix.push(comp);
        if matches!(comp, Component::Normal(_))
            && prefix != candidate
            && crate::fs_acl::is_reparse_point_or_symlink(&prefix).unwrap_or(false)
        {
            // Allow standard macOS `/var -> /private/var` or `/tmp -> /private/tmp` system roots
            // only if the target itself isn't a symlink; reject user-created symlink ancestors.
            #[cfg(target_os = "macos")]
            if matches!(prefix.to_str(), Some("/var" | "/tmp")) {
                continue;
            }
            return Some(format!(
                "target path traverses symlink or junction ancestor {}",
                prefix.display()
            ));
        }
    }

    let canon = fs::canonicalize(candidate)
        .map(strip_verbatim_prefix)
        .unwrap_or_else(|_| candidate.to_path_buf());

    // 1. Filesystem root (e.g. `/` or `C:\`)
    if canon.parent().is_none() || candidate.parent().is_none() {
        return Some("target is a filesystem root".into());
    }

    // 2. User home or standard top-level config/data roots
    for protected in protected_system_roots() {
        let p_canon = fs::canonicalize(&protected)
            .map(strip_verbatim_prefix)
            .unwrap_or(protected);
        if canon == p_canon || p_canon.starts_with(&canon) {
            return Some(format!(
                "target is or contains protected user directory {}",
                p_canon.display()
            ));
        }
    }

    // 3. CWD or any ancestor of CWD
    if let Some(cwd_path) = cwd {
        let cwd_canon = fs::canonicalize(cwd_path)
            .map(strip_verbatim_prefix)
            .unwrap_or_else(|_| cwd_path.to_path_buf());
        if cwd_canon == canon || cwd_canon.starts_with(&canon) {
            return Some("target is or contains the current working directory".into());
        }
    }

    // 4. Ancestor of current executable directory
    if let Some(exe) = target_exe
        && let Some(exe_dir) = exe.parent()
    {
        let exe_dir_canon = fs::canonicalize(exe_dir)
            .map(strip_verbatim_prefix)
            .unwrap_or_else(|_| exe_dir.to_path_buf());
        if canon.is_dir() && exe_dir_canon.starts_with(&canon) && exe_dir_canon != canon {
            return Some("target is an ancestor of the executable directory".into());
        }
    }

    // 5. Source checkout markers (.git or Cargo.toml)
    if canon.is_dir() && (canon.join(".git").exists() || canon.join("Cargo.toml").exists()) {
        return Some("target appears to be a source repository checkout".into());
    }

    // 6. Overlap with any configured local media library in either direction!
    for lib in local_libraries {
        let lib_canon = fs::canonicalize(lib)
            .map(strip_verbatim_prefix)
            .unwrap_or_else(|_| lib.clone());
        if canon == lib_canon || canon.starts_with(&lib_canon) || lib_canon.starts_with(&canon) {
            return Some(format!(
                "target overlaps configured local media library {}",
                lib_canon.display()
            ));
        }
    }

    None
}

fn protected_system_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for var in [
        "HOME",
        "USERPROFILE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        if let Some(val) = std::env::var_os(var)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            roots.push(val);
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        roots.push(home.join(".config"));
        roots.push(home.join(".local"));
        roots.push(home.join(".local/share"));
        roots.push(home.join(".local/bin"));
        roots.push(home.join("Library"));
        roots.push(home.join("Library/Logs"));
        roots.push(home.join("Library/LaunchAgents"));
    }
    roots
}

fn remove_file_no_follow(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    ErrorKind::IsADirectory,
                    "expected file, found directory",
                ));
            }
            fs::remove_file(path)?;
            Ok(true)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Remove only allowlisted Velvet-owned files/subdirs inside `data_dir`, then remove
/// `data_dir` itself ONLY if it is now completely empty. Returns any preserved unknown entries.
fn purge_allowlisted_data_dir(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut leftovers = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(leftovers),
        Err(err) => return Err(err).with_context(|| format!("read {}", dir.display())),
    };
    let collected: Vec<_> = entries.collect::<std::io::Result<Vec<_>>>()?;
    // Require at least one positive Velvet marker file in `data_dir` before recursively
    // purging generic cache subdirectories (`artwork`, `cache`, `watch`).
    let has_velvet_marker = collected.iter().any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        VELVET_DATA_FILES.contains(&name.as_str())
    });

    for entry in collected {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if crate::fs_acl::is_reparse_point_or_symlink(&path).unwrap_or(true) {
            leftovers.push(path);
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_file() {
            if VELVET_DATA_FILES.contains(&name.as_str())
                || VELVET_DATA_LOCKS.contains(&name.as_str())
                || is_migration_snapshot(&name)
            {
                if fs::remove_file(&path).is_err() {
                    leftovers.push(path);
                }
            } else {
                leftovers.push(path);
            }
        } else if meta.is_dir() {
            if has_velvet_marker && VELVET_DATA_SUBDIRS.contains(&name.as_str()) {
                remove_dir_no_follow_recursive(&path, &mut leftovers)?;
            } else {
                leftovers.push(path);
            }
        } else {
            leftovers.push(path);
        }
    }
    let _ = fs::remove_dir(dir);
    Ok(leftovers)
}

/// Remove only `*.component.wasm` and `.components*` inside `plugins_dir`, then remove
/// `plugins_dir` itself ONLY if completely empty. Returns any preserved unknown entries.
fn purge_allowlisted_plugins_dir(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut leftovers = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(leftovers),
        Err(err) => return Err(err).with_context(|| format!("read {}", dir.display())),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if crate::fs_acl::is_reparse_point_or_symlink(&path).unwrap_or(true) {
            leftovers.push(path);
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_file() && (name.ends_with(".component.wasm") || name.starts_with(".components"))
        {
            let _ = fs::remove_file(&path);
        } else {
            leftovers.push(path);
        }
    }
    let _ = fs::remove_dir(dir);
    Ok(leftovers)
}

/// Walk and delete regular files inside a known Velvet cache subdirectory without ever
/// following symlinks or Windows reparse points.
fn remove_dir_no_follow_recursive(dir: &Path, leftovers: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if crate::fs_acl::is_reparse_point_or_symlink(&path).unwrap_or(true) {
            leftovers.push(path);
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_file() {
            let _ = fs::remove_file(&path);
        } else if meta.is_dir() {
            remove_dir_no_follow_recursive(&path, leftovers)?;
        } else {
            leftovers.push(path);
        }
    }
    let _ = fs::remove_dir(dir);
    Ok(())
}

/// Only remove a Velvet-named parent directory (`velvet` / `Velvet`) if it is completely empty.
fn try_remove_empty_velvet_dir(dir: &Path) {
    let is_velvet_dir = dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("velvet"));
    if is_velvet_dir {
        let _ = fs::remove_dir(dir);
    }
}

async fn wait_for_brain_stopped(base: &url::Url) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(300))
        .timeout(Duration::from_millis(800))
        .build()
    else {
        return false;
    };
    let health_url = base.join("/health").expect("valid /health URL");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match client.get(health_url.clone()).send().await {
            // Any HTTP response (even 5xx) or timeout means something is still listening on the port.
            Ok(_) => {}
            Err(err) if err.is_connect() => return false,
            Err(_) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Spawn a detached hidden PowerShell cleanup helper on Windows that waits for this PID
/// to exit, deletes the deferred files using `-LiteralPath`, removes the bin directory
/// only if empty, and removes the Velvet bin entry from the user PATH registry value.
///
/// Zero shell interpolation and zero double quotes inside `SCRIPT`: all inputs travel
/// strictly via environment variables.
#[cfg(windows)]
fn spawn_windows_cleanup(files: &[PathBuf], bin_dir: Option<&Path>) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, DETACHED_PROCESS};

    const SCRIPT: &str = r#"
$pidVal = [int]$env:VELVET_UNINSTALL_PID
try { Wait-Process -Id $pidVal -Timeout 30 -ErrorAction SilentlyContinue } catch {}
if ($env:VELVET_UNINSTALL_FILES) {
  foreach ($f in ($env:VELVET_UNINSTALL_FILES -split [char]10)) {
    if ($f -and (Test-Path -LiteralPath $f)) {
      try { Remove-Item -LiteralPath $f -Force -ErrorAction SilentlyContinue } catch {}
    }
  }
}
if ($env:VELVET_UNINSTALL_BIN_DIR) {
  $bin = $env:VELVET_UNINSTALL_BIN_DIR.TrimEnd('\')
  try {
    $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    if ($envKey) {
      try {
        $raw = [string]$envKey.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $parts = @($raw -split ';' | Where-Object { $_ })
        $filtered = @($parts | Where-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ine $bin })
        if ($filtered.Count -ne $parts.Count) {
          $kind = $envKey.GetValueKind('Path')
          $envKey.SetValue('Path', ($filtered -join ';'), $kind)
          $poke = 'VELVET_PATH_REFRESH_' + [guid]::NewGuid().ToString('N')
          [Environment]::SetEnvironmentVariable($poke, '1', 'User')
          [Environment]::SetEnvironmentVariable($poke, $null, 'User')
        }
      } finally { $envKey.Close() }
    }
  } catch {}
  try { [IO.Directory]::Delete($bin, $false) } catch {}
  try {
    $parent = Split-Path -Parent $bin
    if ($parent -and (Split-Path -Leaf $parent) -ieq 'Velvet') {
      [IO.Directory]::Delete($parent, $false)
    }
  } catch {}
}
"#;

    let mut buf = vec![0u16; 260];
    // SAFETY: `buf` is a writable UTF-16 buffer of length `buf.len()`.
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let sys32 = if len > 0 && len < buf.len() {
        PathBuf::from(String::from_utf16_lossy(&buf[..len]))
    } else {
        PathBuf::from(r"C:\Windows\System32")
    };
    let ps = sys32
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");

    let files_joined = files
        .iter()
        .filter_map(|p| p.to_str())
        .collect::<Vec<_>>()
        .join("\n");

    let mut cmd = crate::process::std_command(ps);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        SCRIPT,
    ])
    .env("VELVET_UNINSTALL_PID", std::process::id().to_string())
    .env("VELVET_UNINSTALL_FILES", files_joined)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);

    if let Some(dir) = bin_dir
        && let Some(s) = dir.to_str()
    {
        cmd.env("VELVET_UNINSTALL_BIN_DIR", s);
    }

    cmd.spawn()
        .context("could not spawn Windows post-exit cleanup helper")?;
    Ok(())
}

fn format_dry_run(
    to_remove: &[PathEntry],
    kept: &[KeptEntry],
    refused: &[RefusedEntry],
    service: Option<&Value>,
) -> String {
    let mut lines = vec!["Velvet Brain Uninstall (dry run — nothing changed)".to_owned()];
    if let Some(svc) = service {
        let installed = svc
            .get("installed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        lines.push(format!(
            "  service: {}",
            if installed {
                "would stop and uninstall"
            } else {
                "not installed"
            }
        ));
    }
    if !to_remove.is_empty() {
        lines.push("\nWould remove:".into());
        for item in to_remove {
            lines.push(format!("  [{}] {}", item.kind, item.path.display()));
        }
    }
    if !kept.is_empty() {
        lines.push("\nWould preserve:".into());
        for item in kept {
            lines.push(format!("  {} ({})", item.path.display(), item.reason));
        }
    }
    if !refused.is_empty() {
        lines.push("\nRefused (unsafe target):".into());
        for item in refused {
            lines.push(format!(
                "  {} [{}]: {}",
                item.path.display(),
                item.code,
                item.reason
            ));
        }
    }
    lines.join("\n")
}

fn format_uninstall_summary(
    purge_data: bool,
    removed: &[PathEntry],
    deferred: &[PathBuf],
    kept: &[KeptEntry],
    service: Option<&Value>,
) -> String {
    let mut lines = vec![if purge_data {
        "Uninstalled Velvet Brain and purged local data.".to_owned()
    } else {
        "Uninstalled Velvet Brain (config, secrets, and watch history preserved).".to_owned()
    }];
    if let Some(svc) = service {
        let svc_removed = svc.get("removed").and_then(Value::as_bool).unwrap_or(false);
        lines.push(format!(
            "  service: {}",
            if svc_removed {
                "stopped and removed"
            } else {
                "not installed"
            }
        ));
    }
    if !removed.is_empty() {
        lines.push("\nRemoved:".into());
        for item in removed {
            lines.push(format!("  [{}] {}", item.kind, item.path.display()));
        }
    }
    if !deferred.is_empty() {
        lines.push("\nScheduled for removal on process exit:".into());
        for path in deferred {
            lines.push(format!("  {}", path.display()));
        }
    }
    if !kept.is_empty() {
        lines.push("\nPreserved:".into());
        for item in kept {
            lines.push(format!("  {} ({})", item.path.display(), item.reason));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn default_uninstall_preserves_config_secrets_and_watch_history() {
        let temp = tempfile::tempdir().unwrap();
        let cfg_dir = temp.path().join("velvet-cfg");
        let data_dir = temp.path().join("velvet-data");
        let plugins_dir = temp.path().join("velvet-plugins");
        let bin_dir = temp.path().join("velvet-bin");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let cfg_file = cfg_dir.join("velvet.toml");
        let secrets_file = cfg_dir.join("secrets.toml");
        let db_file = data_dir.join("velvet.db");
        let exe_file = bin_dir.join("velvet-brain");
        fs::write(&cfg_file, "[brain]\n").unwrap();
        fs::write(&secrets_file, "").unwrap();
        fs::write(&db_file, b"sqlite-watch-history").unwrap();
        fs::write(&exe_file, b"binary").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("velvet-brain", bin_dir.join("velvet")).unwrap();
        }

        // Bind and immediately release an ephemeral port so this test never probes a live
        // velvet-brain instance listening on default port 7420.
        let unused_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let brain = BrainConfig {
            bind_addr: format!("127.0.0.1:{unused_port}"),
            data_dir: data_dir.clone(),
            plugins_dir: plugins_dir.clone(),
            secrets_path: secrets_file.clone(),
            ..Default::default()
        };

        let out = execute_uninstall(
            &cfg_file,
            true,
            Some(&brain),
            Some(&exe_file),
            Some(temp.path()),
            UninstallOptions {
                purge_data: false,
                dry_run: false,
                yes: false,
                keep_binary: false,
                service_kind: None,
                json: true,
            },
            false,
        )
        .await
        .unwrap();

        assert_eq!(out.code, 0);
        // Binary and alias removed (on Windows, deleting `target_exe` is deferred
        // to the post-exit cleanup helper because a running .exe cannot be unlinked).
        #[cfg(unix)]
        {
            assert!(!exe_file.exists());
            assert!(fs::symlink_metadata(bin_dir.join("velvet")).is_err());
        }
        #[cfg(windows)]
        {
            let deferred = out.value["deferred"].as_array().expect("deferred array");
            assert!(
                deferred.iter().any(|v| v.as_str() == exe_file.to_str()),
                "expected {exe_file:?} in deferred list: {deferred:?}"
            );
        }
        // Config, secrets, and watch history DB completely preserved!
        assert!(cfg_file.exists());
        assert!(secrets_file.exists());
        assert_eq!(fs::read(&db_file).unwrap(), b"sqlite-watch-history");
    }

    #[tokio::test]
    async fn purge_data_requires_yes_in_json_mode_and_preserves_unknown_files() {
        let temp = tempfile::tempdir().unwrap();
        let cfg_dir = temp.path().join("velvet");
        let data_dir = temp.path().join("data");
        let plugins_dir = temp.path().join("plugins");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(data_dir.join("artwork")).unwrap();
        fs::create_dir_all(&plugins_dir).unwrap();

        let cfg_file = cfg_dir.join("velvet.toml");
        let secrets_file = cfg_dir.join("secrets.toml");
        fs::write(&cfg_file, "[brain]\n").unwrap();
        fs::write(&secrets_file, "").unwrap();
        fs::write(data_dir.join("velvet.db"), b"db").unwrap();
        fs::write(data_dir.join("velvet.db.pre-560b"), b"snapshot").unwrap();
        fs::write(data_dir.join("velvet.db.pre-560b-wal"), b"wal").unwrap();
        fs::write(data_dir.join("artwork/poster.jpg"), b"jpg").unwrap();
        fs::write(data_dir.join("user-notes.txt"), b"keep me").unwrap();
        fs::write(plugins_dir.join("tmdb.component.wasm"), b"\0asm").unwrap();
        fs::write(plugins_dir.join("README.txt"), b"keep me too").unwrap();

        // Bind and immediately release an ephemeral port so this test never probes a live
        // velvet-brain instance listening on default port 7420.
        let unused_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let brain = BrainConfig {
            bind_addr: format!("127.0.0.1:{unused_port}"),
            data_dir: data_dir.clone(),
            plugins_dir: plugins_dir.clone(),
            secrets_path: secrets_file.clone(),
            ..Default::default()
        };

        // Without --yes in --json mode -> confirmation_required (exit 2)
        let err = execute_uninstall(
            &cfg_file,
            true,
            Some(&brain),
            None,
            Some(temp.path()),
            UninstallOptions {
                purge_data: true,
                dry_run: false,
                yes: false,
                keep_binary: true,
                service_kind: None,
                json: true,
            },
            false,
        )
        .await
        .err()
        .unwrap();
        let cli_err = err.downcast_ref::<CliError>().unwrap();
        assert_eq!(cli_err.code, "confirmation_required");
        assert_eq!(cli_err.exit_code, 2);
        assert!(cfg_file.exists());

        // With --yes -> purges Velvet files, preserves non-Velvet unknown files!
        let out = execute_uninstall(
            &cfg_file,
            true,
            Some(&brain),
            None,
            Some(temp.path()),
            UninstallOptions {
                purge_data: true,
                dry_run: false,
                yes: true,
                keep_binary: true,
                service_kind: None,
                json: true,
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.code, 0);
        assert!(!cfg_file.exists());
        assert!(!secrets_file.exists());
        assert!(!data_dir.join("velvet.db").exists());
        assert!(!data_dir.join("velvet.db.pre-560b").exists());
        assert!(!data_dir.join("velvet.db.pre-560b-wal").exists());
        assert!(!data_dir.join("artwork").exists());
        assert!(!plugins_dir.join("tmdb.component.wasm").exists());
        // Unknown user files preserved!
        assert!(data_dir.join("user-notes.txt").exists());
        assert!(plugins_dir.join("README.txt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn purge_refuses_symlinks_local_libraries_and_source_checkouts() {
        let temp = tempfile::tempdir().unwrap();
        let real_target = temp.path().join("precious");
        fs::create_dir_all(&real_target).unwrap();
        fs::write(real_target.join("family-video.mkv"), b"movie").unwrap();

        let symlink_data = temp.path().join("data-link");
        std::os::unix::fs::symlink(&real_target, &symlink_data).unwrap();

        let cfg_file = temp.path().join("cfg/velvet.toml");
        fs::create_dir_all(cfg_file.parent().unwrap()).unwrap();
        fs::write(&cfg_file, "[brain]\n").unwrap();

        let brain = BrainConfig {
            data_dir: symlink_data.clone(),
            plugins_dir: temp.path().join("missing-plugins"),
            secrets_path: temp.path().join("cfg/secrets.toml"),
            ..Default::default()
        };

        let err = execute_uninstall(
            &cfg_file,
            true,
            Some(&brain),
            None,
            Some(temp.path()),
            UninstallOptions {
                purge_data: true,
                dry_run: false,
                yes: true,
                keep_binary: true,
                service_kind: None,
                json: true,
            },
            false,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            err.downcast_ref::<CliError>().map(|e| e.code.as_ref()),
            Some("unsafe_purge_target")
        );
        assert!(real_target.join("family-video.mkv").exists());

        // Local library overlap check
        assert!(
            check_forbidden_path(
                &real_target,
                None,
                Some(temp.path()),
                std::slice::from_ref(&real_target),
            )
            .is_some()
        );

        // Source repo check (.git / Cargo.toml)
        let repo_dir = temp.path().join("repo");
        fs::create_dir_all(&repo_dir).unwrap();
        fs::write(repo_dir.join("Cargo.toml"), "[workspace]\n").unwrap();
        assert!(check_forbidden_path(&repo_dir, None, Some(temp.path()), &[]).is_some());
    }

    /// Migration snapshots hold the whole watch history. Only the exact names
    /// that `velvet-db` gives them count.
    #[test]
    fn purge_removes_migration_snapshots_and_nothing_that_looks_like_one() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("data");
        fs::create_dir(&dir).unwrap();
        let snapshots = [
            "velvet.db.pre-560b",
            "velvet.db.pre-560b-wal",
            "velvet.db.pre-560b-shm",
            "velvet.db.pre-0000",
        ];
        let mut kept = vec![
            "velvet.db.pre-",
            "velvet.db.pre-560",
            "velvet.db.pre-560b0",
            "velvet.db.pre-560b.bak",
            "velvet.db.pre-560b-wal-wal",
            "velvet.db.pre-560g",
            "velvet.db.pre-move",
            "other.db.pre-560b",
            "notes.txt",
        ];
        for name in snapshots.iter().chain(&kept) {
            fs::write(dir.join(name), b"data").unwrap();
        }
        kept.push("velvet.db.pre-5605");
        fs::create_dir(dir.join("velvet.db.pre-5605")).unwrap();
        #[cfg(unix)]
        {
            kept.push("velvet.db.pre-5606");
            std::os::unix::fs::symlink("notes.txt", dir.join("velvet.db.pre-5606")).unwrap();
        }

        let mut leftovers = purge_allowlisted_data_dir(&dir).unwrap();
        leftovers.sort();
        let mut kept: Vec<_> = kept.iter().map(|name| dir.join(name)).collect();
        kept.sort();
        assert_eq!(leftovers, kept);
        for name in snapshots {
            assert!(!dir.join(name).exists(), "{name}");
        }
        for path in kept {
            assert!(path.symlink_metadata().is_ok(), "{}", path.display());
        }
    }
}
