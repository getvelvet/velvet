//! TOCTOU-free pre-flight diagnostics for local media library roots.
//!
//! Security invariants:
//! - Lexical policy validation runs BEFORE any filesystem syscall so protected
//!   and automount paths never touch the kernel.
//! - Real filesystem inspection uses the scanner's anchored `O_NOFOLLOW` /
//!   `FILE_OPEN_REPARSE_POINT` primitives (`fs_safe`), never `canonicalize`.
//! - Blocking I/O runs under a bounded semaphore permit (retained until the
//!   blocking thread finishes, even after an HTTP timeout) so stalled NAS mounts
//!   cannot exhaust the blocking pool.
//! - Returned diagnostics use coarse machine codes and safe OS-specific
//!   remediation guidance, never echoing raw `io::Error` strings, host UIDs,
//!   inodes, canonical/SUBST target paths, or filenames.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use super::{LocalLibraryConfig, LocalLibraryKind, RootIssue, fs_safe};
use crate::config::BrainConfig;

const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);
const ENUMERATION_PROBE_CAP: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticStatus {
    Ready,
    Warning,
    Blocked,
    Unchecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Warning,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticIssue {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticCheck {
    pub id: String,
    pub status: CheckStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<DiagnosticIssue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsInfo {
    pub case_sensitive: Option<bool>,
    pub network_fs: Option<bool>,
    pub stable_inodes: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SentinelStatus {
    NotConfigured,
    Present,
    Empty,
    Missing,
    Mismatch,
    Unreadable,
    Unchecked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentinelInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub status: SentinelStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalLibraryDiagnostic {
    pub ok: bool,
    pub status: DiagnosticStatus,
    pub os: String,
    pub checks: Vec<DiagnosticCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<DiagnosticIssue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_info: Option<FsInfo>,
    pub sentinel: SentinelInfo,
}

pub(crate) fn current_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(windows) {
        "windows"
    } else {
        "other"
    }
}

pub(crate) fn permission_remediation() -> String {
    if cfg!(target_os = "macos") {
        "Grant velvet-brain access in System Settings → Privacy & Security → Files & Folders (or Full Disk Access for external drives), then restart the Velvet service.".into()
    } else if cfg!(windows) {
        "Grant read and list-folder NTFS permissions on this folder to the Windows account running velvet-brain.".into()
    } else {
        "Grant read and traverse (r-x) permissions on this folder and its parent directories to the user running velvet-brain.".into()
    }
}

pub(crate) fn protected_root_remediation() -> String {
    if cfg!(target_os = "macos") {
        "Choose a dedicated media folder such as ~/Movies or /Volumes/Media/Movies (system roots, ~/Library, /net, /Network, and Velvet data directories are blocked).".into()
    } else if cfg!(windows) {
        "Choose a dedicated local media folder such as D:\\Movies or C:\\Users\\<you>\\Videos (system roots, AppData, UNC network shares, and Velvet data directories are blocked).".into()
    } else {
        "Choose a dedicated media folder such as /srv/media/movies or /run/media/<user>/Drive/Movies (system roots, home root, automounts, and Velvet data directories are blocked).".into()
    }
}

pub(crate) fn symlink_remediation() -> String {
    if cfg!(windows) {
        "Use the direct local drive path without symlinks, junctions, or reparse points along the path.".into()
    } else {
        "Configure the real directory path directly without symbolic links in the root or any parent component.".into()
    }
}

/// Classify a lexical `validate_libraries` error into a coarse machine code + OS hint.
pub(crate) fn classify_policy_error(err: &anyhow::Error) -> DiagnosticIssue {
    let raw = err.to_string();
    if raw.contains("protected root") {
        DiagnosticIssue {
            code: "protected_root".into(),
            message: "This path falls inside a protected OS, automount, or Velvet-owned directory."
                .into(),
            remediation: Some(protected_root_remediation()),
        }
    } else if raw.contains("overlapping root") {
        DiagnosticIssue {
            code: "overlapping_root".into(),
            message: "This path overlaps with an already configured local library.".into(),
            remediation: Some(
                "Choose a separate directory that is neither a parent nor a child of another configured library."
                    .into(),
            ),
        }
    } else if raw.contains("duplicate local library id") {
        DiagnosticIssue {
            code: "duplicate_id".into(),
            message: "Another local library already uses this identifier.".into(),
            remediation: Some("Choose a unique library id.".into()),
        }
    } else if raw.contains("sentinel") {
        DiagnosticIssue {
            code: "invalid_sentinel".into(),
            message: "Sentinel must be a single regular filename without path separators.".into(),
            remediation: Some("Use a plain filename such as .velvet-mounted.".into()),
        }
    } else if raw.contains("UNC") || raw.contains("device namespace") {
        DiagnosticIssue {
            code: "unsupported_path".into(),
            message: "UNC network shares and Win32 device namespace paths are not allowed.".into(),
            remediation: Some(
                "Use a local drive path (e.g. D:\\Movies) or mount the drive locally.".into(),
            ),
        }
    } else {
        DiagnosticIssue {
            code: "invalid_path".into(),
            message: "Library path must be a valid, fully qualified absolute directory path."
                .into(),
            remediation: Some(protected_root_remediation()),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TestCandidate {
    pub id: String,
    pub path: PathBuf,
    pub removable: bool,
    pub sentinel: Option<String>,
}

/// Run a TOCTOU-free preflight diagnostic on a candidate folder path without
/// modifying `velvet.toml` or database state.
pub(crate) async fn test_candidate(
    config: &BrainConfig,
    existing: &[LocalLibraryConfig],
    exclude_id: Option<&str>,
    candidate: TestCandidate,
    permits: Arc<Semaphore>,
) -> Result<LocalLibraryDiagnostic, PreflightBusy> {
    let sentinel_name = candidate.sentinel.clone();
    let probe_cfg = LocalLibraryConfig {
        id: candidate.id.clone(),
        name: "preflight".into(),
        path: candidate.path.clone(),
        kind: LocalLibraryKind::Mixed,
        enabled: true,
        removable: candidate.removable,
        sentinel: candidate.sentinel.clone(),
        nfo_precedence: Default::default(),
        own_tab: false,
    };

    // Step 1: Pure lexical policy validation BEFORE any syscall.
    let mut combined: Vec<LocalLibraryConfig> = existing
        .iter()
        .filter(|lib| exclude_id.is_none_or(|skip| lib.id != skip))
        .cloned()
        .collect();
    combined.push(probe_cfg.clone());

    if let Err(err) = config.validate_library_list(&combined, None) {
        let issue = classify_policy_error(&err);
        return Ok(LocalLibraryDiagnostic {
            ok: false,
            status: DiagnosticStatus::Blocked,
            os: current_os().into(),
            checks: vec![
                DiagnosticCheck {
                    id: "path_policy".into(),
                    status: CheckStatus::Failed,
                    issue: Some(issue.clone()),
                },
                skipped_check("safe_open"),
                skipped_check("mount"),
                skipped_check("enumeration"),
                skipped_check("sentinel"),
            ],
            issue: Some(issue),
            fs_info: None,
            sentinel: SentinelInfo {
                name: sentinel_name.clone(),
                status: if sentinel_name.is_some() {
                    SentinelStatus::Unchecked
                } else {
                    SentinelStatus::NotConfigured
                },
            },
        });
    }

    // Step 2: Acquire a bounded permit and keep it owned by the blocking task
    // so a hung NAS mount cannot exhaust the blocking pool after timeout.
    let permit = permits.try_acquire_owned().map_err(|_| PreflightBusy)?;
    let handle = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        run_blocking_preflight(&probe_cfg)
    });

    match tokio::time::timeout(PREFLIGHT_TIMEOUT, handle).await {
        Ok(Ok(diag)) => Ok(diag),
        Ok(Err(_)) => Ok(blocked_timeout_or_internal(
            sentinel_name,
            "preflight_failed",
            "Pre-flight inspection failed unexpectedly.",
            None,
        )),
        Err(_) => Ok(blocked_timeout_or_internal(
            sentinel_name,
            "timeout",
            "Directory inspection timed out after 5 seconds.",
            Some(
                "Check whether a network mount (SMB/NFS) or sleeping external drive is stalled."
                    .into(),
            ),
        )),
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PreflightBusy;

fn skipped_check(id: &str) -> DiagnosticCheck {
    DiagnosticCheck {
        id: id.into(),
        status: CheckStatus::Skipped,
        issue: None,
    }
}

fn blocked_timeout_or_internal(
    sentinel_name: Option<String>,
    code: &str,
    message: &str,
    remediation: Option<String>,
) -> LocalLibraryDiagnostic {
    let issue = DiagnosticIssue {
        code: code.into(),
        message: message.into(),
        remediation,
    };
    LocalLibraryDiagnostic {
        ok: false,
        status: DiagnosticStatus::Blocked,
        os: current_os().into(),
        checks: vec![
            DiagnosticCheck {
                id: "path_policy".into(),
                status: CheckStatus::Passed,
                issue: None,
            },
            DiagnosticCheck {
                id: "safe_open".into(),
                status: CheckStatus::Failed,
                issue: Some(issue.clone()),
            },
            skipped_check("mount"),
            skipped_check("enumeration"),
            skipped_check("sentinel"),
        ],
        issue: Some(issue),
        fs_info: None,
        sentinel: SentinelInfo {
            name: sentinel_name.clone(),
            status: if sentinel_name.is_some() {
                SentinelStatus::Unchecked
            } else {
                SentinelStatus::NotConfigured
            },
        },
    }
}

fn run_blocking_preflight(cfg: &LocalLibraryConfig) -> LocalLibraryDiagnostic {
    let os = current_os().to_owned();
    let sentinel_name = cfg.sentinel.clone();
    let mut checks = vec![DiagnosticCheck {
        id: "path_policy".into(),
        status: CheckStatus::Passed,
        issue: None,
    }];

    // Stage 1: Anchored O_NOFOLLOW / FILE_OPEN_REPARSE_POINT open.
    let root = match fs_safe::open_absolute_dir(&cfg.path) {
        Ok(root) => {
            checks.push(DiagnosticCheck {
                id: "safe_open".into(),
                status: CheckStatus::Passed,
                issue: None,
            });
            root
        }
        Err(err) => {
            let issue = classify_open_error(cfg, &err);
            checks.push(DiagnosticCheck {
                id: "safe_open".into(),
                status: CheckStatus::Failed,
                issue: Some(issue.clone()),
            });
            checks.push(skipped_check("mount"));
            checks.push(skipped_check("enumeration"));
            checks.push(skipped_check("sentinel"));
            return LocalLibraryDiagnostic {
                ok: false,
                status: DiagnosticStatus::Blocked,
                os,
                checks,
                issue: Some(issue),
                fs_info: None,
                sentinel: SentinelInfo {
                    name: sentinel_name.clone(),
                    status: if sentinel_name.is_some() {
                        SentinelStatus::Unchecked
                    } else {
                        SentinelStatus::NotConfigured
                    },
                },
            };
        }
    };

    // Inspect filesystem characteristics from the opened descriptor.
    let fs_info = measure_fs_info(&root);

    // Stage 2: Removable mount verification (e.g. macOS /Volumes/<Name> 1 conflict).
    let mut warning_issue: Option<DiagnosticIssue> = None;
    if cfg.removable
        && let Err(err) = fs_safe::verify_removable_mount(&cfg.path, &root)
    {
        let issue = classify_mount_error(cfg, &err);
        checks.push(DiagnosticCheck {
            id: "mount".into(),
            status: CheckStatus::Failed,
            issue: Some(issue.clone()),
        });
        checks.push(skipped_check("enumeration"));
        checks.push(skipped_check("sentinel"));
        return LocalLibraryDiagnostic {
            ok: false,
            status: DiagnosticStatus::Blocked,
            os,
            checks,
            issue: Some(issue),
            fs_info: Some(fs_info),
            sentinel: SentinelInfo {
                name: sentinel_name.clone(),
                status: if sentinel_name.is_some() {
                    SentinelStatus::Unchecked
                } else {
                    SentinelStatus::NotConfigured
                },
            },
        };
    }
    if fs_info.network_fs == Some(true) {
        let warn = DiagnosticIssue {
            code: "network_fs".into(),
            message: "This folder is on a network filesystem; directory-mtime caching is disabled and scans may take longer.".into(),
            remediation: Some(
                "Configure a sentinel filename (such as .velvet-mounted) and mark removable=true so an unmounted share is never mistaken for an empty library.".into(),
            ),
        };
        checks.push(DiagnosticCheck {
            id: "mount".into(),
            status: CheckStatus::Warning,
            issue: Some(warn.clone()),
        });
        warning_issue = Some(warn);
    } else {
        checks.push(DiagnosticCheck {
            id: "mount".into(),
            status: CheckStatus::Passed,
            issue: None,
        });
    }

    // Stage 3: Bounded directory enumeration check on the pinned root descriptor
    // (verifies directory readability without returning host filenames or counts).
    match fs_safe::read_names(&root) {
        Ok(entries) => {
            for entry in entries.into_iter().take(ENUMERATION_PROBE_CAP) {
                if let Err(err) = entry {
                    let issue = classify_open_error(cfg, &err);
                    checks.push(DiagnosticCheck {
                        id: "enumeration".into(),
                        status: CheckStatus::Failed,
                        issue: Some(issue.clone()),
                    });
                    checks.push(skipped_check("sentinel"));
                    return LocalLibraryDiagnostic {
                        ok: false,
                        status: DiagnosticStatus::Blocked,
                        os,
                        checks,
                        issue: Some(issue),
                        fs_info: Some(fs_info),
                        sentinel: SentinelInfo {
                            name: sentinel_name.clone(),
                            status: if sentinel_name.is_some() {
                                SentinelStatus::Unchecked
                            } else {
                                SentinelStatus::NotConfigured
                            },
                        },
                    };
                }
            }
            checks.push(DiagnosticCheck {
                id: "enumeration".into(),
                status: CheckStatus::Passed,
                issue: None,
            });
        }
        Err(err) => {
            let issue = classify_open_error(cfg, &err);
            checks.push(DiagnosticCheck {
                id: "enumeration".into(),
                status: CheckStatus::Failed,
                issue: Some(issue.clone()),
            });
            checks.push(skipped_check("sentinel"));
            return LocalLibraryDiagnostic {
                ok: false,
                status: DiagnosticStatus::Blocked,
                os,
                checks,
                issue: Some(issue),
                fs_info: Some(fs_info),
                sentinel: SentinelInfo {
                    name: sentinel_name.clone(),
                    status: if sentinel_name.is_some() {
                        SentinelStatus::Unchecked
                    } else {
                        SentinelStatus::NotConfigured
                    },
                },
            };
        }
    }

    // Stage 4: Sentinel verification.
    let sentinel = match sentinel_name.as_deref() {
        None => {
            checks.push(skipped_check("sentinel"));
            SentinelInfo {
                name: None,
                status: SentinelStatus::NotConfigured,
            }
        }
        Some(name) => match fs_safe::read_sentinel_stamp(&root, name) {
            Ok(stamp) => {
                if stamp.ends_with(':') {
                    let warn = DiagnosticIssue {
                        code: "sentinel_empty".into(),
                        message: "Sentinel file is present but empty (presence-only verification)."
                            .into(),
                        remediation: Some(
                            "Write a short unique token (e.g. a UUID) into the sentinel file to bind this mount cryptographically."
                                .into(),
                        ),
                    };
                    checks.push(DiagnosticCheck {
                        id: "sentinel".into(),
                        status: CheckStatus::Warning,
                        issue: Some(warn.clone()),
                    });
                    if warning_issue.is_none() {
                        warning_issue = Some(warn);
                    }
                    SentinelInfo {
                        name: Some(name.into()),
                        status: SentinelStatus::Empty,
                    }
                } else {
                    checks.push(DiagnosticCheck {
                        id: "sentinel".into(),
                        status: CheckStatus::Passed,
                        issue: None,
                    });
                    SentinelInfo {
                        name: Some(name.into()),
                        status: SentinelStatus::Present,
                    }
                }
            }
            Err(err) => {
                let (sentinel_status, issue) = classify_sentinel_error(name, &err);
                checks.push(DiagnosticCheck {
                    id: "sentinel".into(),
                    status: CheckStatus::Failed,
                    issue: Some(issue.clone()),
                });
                return LocalLibraryDiagnostic {
                    ok: false,
                    status: DiagnosticStatus::Blocked,
                    os,
                    checks,
                    issue: Some(issue),
                    fs_info: Some(fs_info),
                    sentinel: SentinelInfo {
                        name: Some(name.into()),
                        status: sentinel_status,
                    },
                };
            }
        },
    };

    let status = if warning_issue.is_some() {
        DiagnosticStatus::Warning
    } else {
        DiagnosticStatus::Ready
    };

    LocalLibraryDiagnostic {
        ok: true,
        status,
        os,
        checks,
        issue: warning_issue,
        fs_info: Some(fs_info),
        sentinel,
    }
}

fn measure_fs_info(root: &std::fs::File) -> FsInfo {
    #[cfg(target_os = "macos")]
    {
        FsInfo {
            case_sensitive: Some(fs_safe::is_case_sensitive(root)),
            network_fs: Some(fs_safe::is_network_fs(root)),
            stable_inodes: Some(fs_safe::stable_inodes(root)),
        }
    }
    #[cfg(windows)]
    {
        FsInfo {
            case_sensitive: None,
            network_fs: Some(fs_safe::is_network_fs(root)),
            stable_inodes: Some(fs_safe::stable_inodes(root)),
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = root;
        FsInfo {
            case_sensitive: None,
            network_fs: None,
            stable_inodes: None,
        }
    }
}

fn is_symlink_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        if err.raw_os_error() == Some(libc::ELOOP) {
            return true;
        }
    }
    #[cfg(windows)]
    {
        if err.kind() == ErrorKind::InvalidInput {
            return true;
        }
    }
    let _ = err;
    false
}

fn is_not_dir_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        if err.raw_os_error() == Some(libc::ENOTDIR) {
            return true;
        }
    }
    err.kind() == ErrorKind::NotADirectory
}

fn is_permission_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        let raw = err.raw_os_error();
        if raw == Some(libc::EPERM) || raw == Some(libc::EACCES) {
            return true;
        }
    }
    err.kind() == ErrorKind::PermissionDenied
}

fn classify_open_error(cfg: &LocalLibraryConfig, err: &std::io::Error) -> DiagnosticIssue {
    if is_symlink_error(err) {
        return DiagnosticIssue {
            code: "symlink_refused".into(),
            message: "A symbolic link, junction, or reparse point was encountered along this path."
                .into(),
            remediation: Some(symlink_remediation()),
        };
    }
    if is_not_dir_error(err) {
        return DiagnosticIssue {
            code: "not_a_directory".into(),
            message: "The target path exists but is not a directory.".into(),
            remediation: Some("Specify a directory containing your media files.".into()),
        };
    }
    if is_permission_error(err) {
        let msg_text = err.to_string();
        if msg_text.contains("protected")
            || msg_text.contains("automount")
            || msg_text.contains("pseudo")
        {
            return DiagnosticIssue {
                code: "protected_root".into(),
                message:
                    "This directory resolves inside a protected system or automount filesystem."
                        .into(),
                remediation: Some(protected_root_remediation()),
            };
        }
        return DiagnosticIssue {
            code: "permission_denied".into(),
            message: "Velvet Brain does not have permission to open or read this directory.".into(),
            remediation: Some(permission_remediation()),
        };
    }
    if err.kind() == ErrorKind::NotFound {
        if fs_safe::detect_numbered_remount(&cfg.path).is_some() {
            return DiagnosticIssue {
                code: "mount_conflict".into(),
                message: "macOS mounted this volume under a numbered suffix due to a stale mount directory.".into(),
                remediation: Some(
                    "Eject the drive, remove the stale empty directory under /Volumes, and reconnect the drive."
                        .into(),
                ),
            };
        }
        return DiagnosticIssue {
            code: "not_found".into(),
            message: "Directory does not exist or is not currently mounted.".into(),
            remediation: Some(if cfg.removable {
                "Connect and mount the external drive or share, then test again.".into()
            } else {
                "Verify the folder path exists on the Brain host.".into()
            }),
        };
    }
    DiagnosticIssue {
        code: "unreadable".into(),
        message: "Directory could not be opened safely.".into(),
        remediation: Some(permission_remediation()),
    }
}

fn classify_mount_error(cfg: &LocalLibraryConfig, _err: &std::io::Error) -> DiagnosticIssue {
    if fs_safe::detect_numbered_remount(&cfg.path).is_some() {
        return DiagnosticIssue {
            code: "mount_conflict".into(),
            message: "Expected external volume appears mounted at a numbered /Volumes suffix."
                .into(),
            remediation: Some(
                "Eject the drive, remove the stale empty folder at the original mount point, and reconnect the drive."
                    .into(),
            ),
        };
    }
    DiagnosticIssue {
        code: "removable_not_mounted".into(),
        message: "The removable volume is not mounted at this path (found on boot volume instead)."
            .into(),
        remediation: Some(
            "Connect and mount the external volume, then retry or trigger a rescan.".into(),
        ),
    }
}

fn classify_sentinel_error(
    sentinel_name: &str,
    err: &std::io::Error,
) -> (SentinelStatus, DiagnosticIssue) {
    if err.kind() == ErrorKind::NotFound {
        (
            SentinelStatus::Missing,
            DiagnosticIssue {
                code: "sentinel_missing".into(),
                message: format!(
                    "Configured sentinel file '{sentinel_name}' was not found in the library root."
                ),
                remediation: Some(format!(
                    "Create a small regular file named '{sentinel_name}' inside the library folder (or clear the sentinel setting)."
                )),
            },
        )
    } else if is_symlink_error(err) || err.kind() == ErrorKind::Unsupported {
        (
            SentinelStatus::Unreadable,
            DiagnosticIssue {
                code: "sentinel_invalid".into(),
                message: format!(
                    "Sentinel '{sentinel_name}' must be a regular file, not a symlink or directory."
                ),
                remediation: Some(format!(
                    "Replace '{sentinel_name}' with a regular file (≤ 4 KiB)."
                )),
            },
        )
    } else if is_permission_error(err) {
        (
            SentinelStatus::Unreadable,
            DiagnosticIssue {
                code: "permission_denied".into(),
                message: format!("Cannot read sentinel file '{sentinel_name}'."),
                remediation: Some(permission_remediation()),
            },
        )
    } else {
        (
            SentinelStatus::Unreadable,
            DiagnosticIssue {
                code: "sentinel_invalid".into(),
                message: format!(
                    "Sentinel file '{sentinel_name}' exceeds 4 KiB or changed during verification."
                ),
                remediation: Some(format!(
                    "Keep '{sentinel_name}' as a static regular file under 4 KiB."
                )),
            },
        )
    }
}

/// Build a zero-I/O diagnostic snapshot from the last runtime scan status/issue
/// (used by `GET /api/v1/setup/local-libraries`).
pub(crate) fn diagnostic_from_runtime(
    cfg: &LocalLibraryConfig,
    status: &str,
    issue: Option<&RootIssue>,
    has_sentinel_stamp: bool,
) -> LocalLibraryDiagnostic {
    let os = current_os().to_owned();
    let sentinel_name = cfg.sentinel.clone();
    if !cfg.enabled || status == "disabled" {
        return LocalLibraryDiagnostic {
            ok: true,
            status: DiagnosticStatus::Unchecked,
            os,
            checks: vec![DiagnosticCheck {
                id: "path_policy".into(),
                status: CheckStatus::Passed,
                issue: None,
            }],
            issue: None,
            fs_info: None,
            sentinel: SentinelInfo {
                name: sentinel_name.clone(),
                status: if sentinel_name.is_some() {
                    SentinelStatus::Unchecked
                } else {
                    SentinelStatus::NotConfigured
                },
            },
        };
    }

    if let Some(root_issue) = issue {
        let diag_issue = DiagnosticIssue {
            code: root_issue.code.clone(),
            message: sanitize_issue_message(&root_issue.code, &cfg.path),
            remediation: sanitize_issue_hint(&root_issue.code),
        };
        let sentinel_status = match (sentinel_name.as_deref(), root_issue.code.as_str()) {
            (None, _) => SentinelStatus::NotConfigured,
            (Some(_), "sentinel_mismatch") => SentinelStatus::Mismatch,
            (Some(_), "sentinel_missing") => SentinelStatus::Missing,
            (Some(_), _) => SentinelStatus::Unchecked,
        };
        return LocalLibraryDiagnostic {
            ok: false,
            status: DiagnosticStatus::Blocked,
            os,
            checks: vec![
                DiagnosticCheck {
                    id: "path_policy".into(),
                    status: CheckStatus::Passed,
                    issue: None,
                },
                DiagnosticCheck {
                    id: if matches!(
                        root_issue.code.as_str(),
                        "sentinel_mismatch" | "sentinel_missing"
                    ) {
                        "sentinel"
                    } else if root_issue.code == "mount_conflict" {
                        "mount"
                    } else {
                        "safe_open"
                    }
                    .into(),
                    status: CheckStatus::Failed,
                    issue: Some(diag_issue.clone()),
                },
            ],
            issue: Some(diag_issue),
            fs_info: None,
            sentinel: SentinelInfo {
                name: sentinel_name,
                status: sentinel_status,
            },
        };
    }

    if status == "online" {
        let sentinel_status = match sentinel_name.as_deref() {
            None => SentinelStatus::NotConfigured,
            Some(_) if has_sentinel_stamp => SentinelStatus::Present,
            Some(_) => SentinelStatus::Unchecked,
        };
        return LocalLibraryDiagnostic {
            ok: true,
            status: DiagnosticStatus::Ready,
            os,
            checks: vec![
                DiagnosticCheck {
                    id: "path_policy".into(),
                    status: CheckStatus::Passed,
                    issue: None,
                },
                DiagnosticCheck {
                    id: "safe_open".into(),
                    status: CheckStatus::Passed,
                    issue: None,
                },
                DiagnosticCheck {
                    id: "mount".into(),
                    status: CheckStatus::Passed,
                    issue: None,
                },
                DiagnosticCheck {
                    id: "enumeration".into(),
                    status: CheckStatus::Passed,
                    issue: None,
                },
                DiagnosticCheck {
                    id: "sentinel".into(),
                    status: if sentinel_name.is_some() {
                        CheckStatus::Passed
                    } else {
                        CheckStatus::Skipped
                    },
                    issue: None,
                },
            ],
            issue: None,
            fs_info: None,
            sentinel: SentinelInfo {
                name: sentinel_name,
                status: sentinel_status,
            },
        };
    }

    LocalLibraryDiagnostic {
        ok: true,
        status: DiagnosticStatus::Unchecked,
        os,
        checks: vec![DiagnosticCheck {
            id: "path_policy".into(),
            status: CheckStatus::Passed,
            issue: None,
        }],
        issue: None,
        fs_info: None,
        sentinel: SentinelInfo {
            name: sentinel_name.clone(),
            status: if sentinel_name.is_some() {
                SentinelStatus::Unchecked
            } else {
                SentinelStatus::NotConfigured
            },
        },
    }
}

/// Produce a clean, host-path-free user-facing message for a runtime scan issue code.
pub(crate) fn sanitize_issue_message(code: &str, _path: &Path) -> String {
    match code {
        "permission_denied" => {
            "Velvet Brain does not have permission to access this library directory.".into()
        }
        "not_found" => "Library directory was not found or is not currently mounted.".into(),
        "mount_conflict" => {
            "macOS mounted this external volume under a numbered /Volumes suffix.".into()
        }
        "sentinel_mismatch" => {
            "Library sentinel file is missing, unreadable, or its content changed.".into()
        }
        "sentinel_missing" => "Configured library sentinel file is missing.".into(),
        "symlink_refused" => {
            "A symbolic link or reparse point was encountered along the library path.".into()
        }
        "protected_root" => {
            "Library path points inside a protected system or app directory.".into()
        }
        _ => "Library could not be verified during the last scan.".into(),
    }
}

/// Produce a clean, host-path-free OS remediation hint for a runtime scan issue code.
pub(crate) fn sanitize_issue_hint(code: &str) -> Option<String> {
    match code {
        "permission_denied" => Some(permission_remediation()),
        "symlink_refused" => Some(symlink_remediation()),
        "protected_root" => Some(protected_root_remediation()),
        "mount_conflict" => Some(
            "Eject the drive, remove the stale empty directory under /Volumes, and reconnect the drive."
                .into(),
        ),
        "sentinel_mismatch" | "sentinel_missing" => Some(
            "Verify the configured sentinel file exists inside the library root and matches its expected content."
                .into(),
        ),
        _ => None,
    }
}
