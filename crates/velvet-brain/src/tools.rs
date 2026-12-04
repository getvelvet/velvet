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
        Some(raw) => {
            #[cfg(windows)]
            {
                let sys_root = std::env::var_os("SystemRoot")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
                let sys32 = sys_root.join("System32");
                std::env::split_paths(raw).any(|dir| {
                    dir.to_string_lossy()
                        .eq_ignore_ascii_case(&sys32.to_string_lossy())
                        || dir == Path::new("/usr/bin")
                        || dir == Path::new("/bin")
                })
            }
            #[cfg(not(windows))]
            {
                std::env::split_paths(raw)
                    .any(|dir| dir == Path::new("/usr/bin") || dir == Path::new("/bin"))
            }
        }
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

fn candidate_in_dir(dir: &Path, name: &OsStr) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let exact = dir.join(name);
        if is_executable_file(&exact) {
            return Some(exact);
        }
        let has_exe = exact
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !has_exe {
            let mut with_exe = name.to_os_string();
            with_exe.push(".exe");
            let exe_path = dir.join(with_exe);
            if is_executable_file(&exe_path) {
                return Some(exe_path);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let candidate = dir.join(name);
        is_executable_file(&candidate).then_some(candidate)
    }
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
            if let Some(found) = candidate_in_dir(&dir, name) {
                return Some(found);
            }
        }
    }
    if include_fallbacks {
        #[cfg(target_os = "macos")]
        for dir in MACOS_FALLBACK_DIRS {
            if let Some(found) = candidate_in_dir(Path::new(dir), name) {
                return Some(found);
            }
        }
        for dir in extra_dirs {
            if !dir.is_absolute() {
                continue;
            }
            if let Some(found) = candidate_in_dir(dir, name) {
                return Some(found);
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
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        && local.is_absolute()
    {
        extra.push(local.join("Android").join("Sdk").join("platform-tools"));
    }
    find_executable("adb", Some("VELVET_ADB"), &extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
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
        let sys_path = std::env::join_paths(["/usr/bin", "/bin", "/usr/sbin", "/sbin"]).unwrap();
        assert!(use_system_fallbacks(Some(&sys_path)));
        assert!(!use_system_fallbacks(Some(OsStr::new(
            "/var/folders/test/sandbox"
        ))));
    }
}
