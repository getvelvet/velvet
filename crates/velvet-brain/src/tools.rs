//! Host binary discovery for optional external tools (`ffmpeg`, `adb`, `launchctl`).
//!
//! Under macOS `launchd`, `PATH` is stripped to `/usr/bin:/bin:/usr/sbin:/sbin`,
//! so Homebrew binaries under `/opt/homebrew/bin` or `/usr/local/bin` are invisible
//! unless searched explicitly.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
const MACOS_FALLBACK_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"];

/// True when `path` is an existing regular file with at least one execute bit set.
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Returns whether standard system fallback directories should be consulted.
/// True when `PATH` is unset/empty or includes `/usr/bin` or `/bin`, covering
/// both `launchd`/service environments and interactive shells while keeping
/// isolated test sandboxes (`PATH=/tmp/...`) hermetic.
fn use_system_fallbacks(path_env: Option<&OsStr>) -> bool {
    match path_env {
        None => true,
        Some(raw) if raw.is_empty() => true,
        Some(raw) => std::env::split_paths(raw)
            .any(|dir| dir == Path::new("/usr/bin") || dir == Path::new("/bin")),
    }
}

/// Resolve an external tool by optional environment override, absolute `PATH`
/// entries, and (under real system/service PATHs) well-known fallback dirs.
pub fn find_executable(
    name: &str,
    env_var: Option<&str>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH");
    if let Some(var) = env_var
        && let Some(raw) = std::env::var_os(var)
        && !raw.is_empty()
    {
        let explicit = PathBuf::from(&raw);
        if explicit.components().count() > 1 || explicit.is_absolute() {
            return is_executable_file(&explicit).then_some(explicit);
        }
        return search_dirs(
            explicit.as_os_str(),
            path_env.as_deref(),
            extra_dirs,
            use_system_fallbacks(path_env.as_deref()),
        );
    }
    search_dirs(
        OsStr::new(name),
        path_env.as_deref(),
        extra_dirs,
        use_system_fallbacks(path_env.as_deref()),
    )
}

fn search_dirs(
    name: &OsStr,
    path_env: Option<&OsStr>,
    extra_dirs: &[PathBuf],
    include_fallbacks: bool,
) -> Option<PathBuf> {
    if let Some(raw) = path_env {
        for dir in std::env::split_paths(raw) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    if include_fallbacks {
        #[cfg(target_os = "macos")]
        for dir in MACOS_FALLBACK_DIRS {
            let candidate = Path::new(dir).join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        for dir in extra_dirs {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Locate `ffmpeg` (`VELVET_FFMPEG`, then `PATH`, then macOS Homebrew/MacPorts dirs).
pub fn find_ffmpeg() -> Option<PathBuf> {
    find_executable("ffmpeg", Some("VELVET_FFMPEG"), &[])
}

/// Locate `adb` (`VELVET_ADB`, then `PATH`, then macOS Homebrew and Android SDK platform-tools).
pub fn find_adb() -> Option<PathBuf> {
    let mut extra = Vec::new();
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(root) = std::env::var_os(var).map(PathBuf::from)
            && root.is_absolute()
        {
            extra.push(root.join("platform-tools"));
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && home.is_absolute()
    {
        extra.push(home.join("Library/Android/sdk/platform-tools"));
    }
    find_executable("adb", Some("VELVET_ADB"), &extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    fn write_exec(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn search_dirs_prefers_absolute_path_and_skips_non_executable_files() {
        let dir = tempfile::tempdir().unwrap();
        let non_exec = dir.path().join("bin-a");
        let exec = dir.path().join("bin-b");
        fs::create_dir(&non_exec).unwrap();
        fs::create_dir(&exec).unwrap();
        fs::write(non_exec.join("demo-tool"), "not executable").unwrap();
        write_exec(&exec.join("demo-tool"));

        let joined = std::env::join_paths([&non_exec, &exec]).unwrap();
        assert_eq!(
            search_dirs(OsStr::new("demo-tool"), Some(&joined), &[], false),
            Some(exec.join("demo-tool"))
        );
    }

    #[test]
    fn system_fallback_respects_isolated_test_path_vs_launchd_path() {
        assert!(use_system_fallbacks(None));
        assert!(use_system_fallbacks(Some(OsStr::new(""))));
        assert!(use_system_fallbacks(Some(OsStr::new(
            "/usr/bin:/bin:/usr/sbin:/sbin"
        ))));
        assert!(!use_system_fallbacks(Some(OsStr::new(
            "/var/folders/test/sandbox"
        ))));
    }
}
