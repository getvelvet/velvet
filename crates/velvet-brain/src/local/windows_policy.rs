//! Pure Windows path, component, and protected-root policy checks.
//!
//! Kept platform-independent so every adversarial Windows path rule is unit-tested
//! on Linux as well as native Windows CI.

#![cfg_attr(not(windows), allow(dead_code))]

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WindowsRootAnchor {
    /// Local drive letter (uppercase `'A'..='Z'`), e.g. `D:\Movies` -> `('D', ["Movies"])`.
    Drive(char),
    /// Volume GUID root (`\\?\Volume{GUID}\...`), storing `Volume{GUID}` verbatim.
    VolumeGuid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedWindowsRoot {
    pub anchor: WindowsRootAnchor,
    pub components: Vec<String>,
}

/// Environment-derived system roots used to block dangerous Windows directories.
#[derive(Debug, Clone)]
pub(crate) struct WindowsEnvRoots {
    pub system_drive: String,
    pub system_root: String,
    pub program_files: String,
    pub program_files_x86: String,
    pub program_w6432: String,
    pub program_data: String,
    pub user_profile: Option<String>,
}

impl WindowsEnvRoots {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn from_env() -> Self {
        let env_or = |name: &str, fallback: &str| {
            std::env::var(name)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| fallback.to_owned())
        };
        let system_drive = env_or("SystemDrive", "C:");
        let drive_prefix = if system_drive.ends_with(':') {
            system_drive.clone()
        } else {
            format!("{}:", system_drive.trim_end_matches('\\'))
        };
        Self {
            system_root: env_or("SystemRoot", &format!("{drive_prefix}\\Windows")),
            program_files: env_or("ProgramFiles", &format!("{drive_prefix}\\Program Files")),
            program_files_x86: env_or(
                "ProgramFiles(x86)",
                &format!("{drive_prefix}\\Program Files (x86)"),
            ),
            program_w6432: env_or("ProgramW6432", &format!("{drive_prefix}\\Program Files")),
            program_data: env_or("ProgramData", &format!("{drive_prefix}\\ProgramData")),
            user_profile: std::env::home_dir()
                .and_then(|p| p.to_str().map(str::to_owned))
                .or_else(|| {
                    std::env::var("USERPROFILE")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                }),
            system_drive: drive_prefix,
        }
    }
}

/// Validate a single relative path component for Windows local libraries.
///
/// Rejects:
/// - empty, `.`, `..`
/// - embedded separators (`/`, `\`) or NUL/control chars
/// - Alternate Data Streams (`:`)
/// - trailing dots or trailing spaces (silently stripped by Win32)
/// - reserved DOS device names (`CON`, `PRN`, `AUX`, `NUL`, `COM0`..`COM9`, `LPT0`..`LPT9`,
///   including with extensions like `NUL.mkv` or superscript digits `COM¹`/`LPT²`).
pub(crate) fn is_valid_windows_component(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    if name
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
    {
        return false;
    }
    !is_reserved_dos_device_name(name)
}

fn is_reserved_dos_device_name(name: &str) -> bool {
    // Win32 checks the stem before the first dot (and strips trailing spaces before the dot).
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let rest = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"));
    if let Some(suffix) = rest {
        let mut chars = suffix.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            return ch.is_ascii_digit() || matches!(ch, '\u{00B9}' | '\u{00B2}' | '\u{00B3}');
        }
    }
    false
}

/// Validate a volume GUID token (`Volume{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`).
fn is_valid_volume_guid(token: &str) -> bool {
    let Some(inner) = token
        .strip_prefix("Volume{")
        .and_then(|s| s.strip_suffix('}'))
    else {
        return false;
    };
    let parts: Vec<&str> = inner.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(&len, part)| part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Parse and strictly validate a configured Windows local library root.
///
/// Accepts:
/// - `D:\` or `D:\Movies\4K` (local drive root + validated segments)
/// - `\\?\D:\Movies`
/// - `\\?\Volume{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}\Movies`
///
/// Rejects UNC paths, `\\.\`, `\??\`, `\\?\UNC\`, `\\?\GLOBALROOT\`,
/// drive-relative (`C:foo`), root-relative (`\foo`), `..`, ADS (`:`),
/// trailing dots/spaces, and reserved DOS names.
pub(crate) fn parse_windows_root(raw: &str) -> Result<ParsedWindowsRoot, &'static str> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("empty or NUL path");
    }
    let upper = raw.to_ascii_uppercase();
    if upper.starts_with(r"\\?\UNC\")
        || upper.starts_with(r"\\?\GLOBALROOT")
        || raw.starts_with(r"\\.\")
        || raw.starts_with(r"\??\")
    {
        return Err("UNC and Win32 device namespace paths are not allowed");
    }

    let (anchor, remainder) = if let Some(after_verbatim) = raw.strip_prefix(r"\\?\") {
        let bytes = after_verbatim.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            (
                WindowsRootAnchor::Drive((bytes[0] as char).to_ascii_uppercase()),
                &after_verbatim[3..],
            )
        } else {
            let (vol, rest) = match after_verbatim.split_once('\\') {
                Some((v, r)) => (v, r),
                None => (after_verbatim, ""),
            };
            if !is_valid_volume_guid(vol) {
                return Err("unsupported verbatim Windows root");
            }
            (WindowsRootAnchor::VolumeGuid(vol.to_owned()), rest)
        }
    } else if raw.starts_with(r"\\") || raw.starts_with("//") {
        return Err("UNC network paths are not allowed");
    } else {
        let bytes = raw.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
        {
            (
                WindowsRootAnchor::Drive((bytes[0] as char).to_ascii_uppercase()),
                &raw[3..],
            )
        } else {
            return Err("root must be a fully qualified local drive path (e.g. D:\\Movies)");
        }
    };

    let mut components = Vec::new();
    for segment in remainder.split(['\\', '/']) {
        if segment.is_empty() {
            continue;
        }
        if !is_valid_windows_component(segment) {
            return Err("root contains an invalid Windows path segment");
        }
        components.push(segment.to_owned());
    }

    Ok(ParsedWindowsRoot { anchor, components })
}

/// Normalize a Windows path to `(lowercase_root, Vec<lowercase_segments>)` for case-insensitive
/// prefix / overlap / protected-root comparisons.
fn split_normalized_windows(raw: &str) -> Option<(String, Vec<String>)> {
    let trimmed = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let bytes = trimmed.as_bytes();
    let (root, rest) = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = format!("{}:", (bytes[0] as char).to_ascii_lowercase());
        let after = &trimmed[2..];
        let after = after
            .strip_prefix('\\')
            .or_else(|| after.strip_prefix('/'))?;
        (drive, after)
    } else if trimmed.starts_with("Volume{") {
        let (vol, after) = match trimmed.split_once('\\') {
            Some((v, r)) => (v, r),
            None => (trimmed, ""),
        };
        (vol.to_ascii_lowercase(), after)
    } else {
        return None;
    };

    let mut segments = Vec::new();
    for seg in rest.split(['\\', '/']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            segments.pop();
            continue;
        }
        segments.push(seg.to_lowercase());
    }
    Some((root, segments))
}

fn path_starts_with_ci(path: &(String, Vec<String>), prefix: &(String, Vec<String>)) -> bool {
    path.0 == prefix.0 && path.1.len() >= prefix.1.len() && path.1[..prefix.1.len()] == prefix.1[..]
}

/// Case-insensitive, segment-boundary overlap test between two Windows paths.
///
/// `C:\Media` and `C:\MediaEvil` return `false`.
/// `c:\media` and `C:\Media\Movies` return `true`.
pub(crate) fn windows_paths_overlap(a: &str, b: &str) -> bool {
    let (Some(pa), Some(pb)) = (split_normalized_windows(a), split_normalized_windows(b)) else {
        return false;
    };
    path_starts_with_ci(&pa, &pb) || path_starts_with_ci(&pb, &pa)
}

/// Check whether a Windows path (configured or resolved via `GetFinalPathNameByHandleW`)
/// falls inside a protected OS, system-metadata, or user-config root.
pub(crate) fn is_protected_windows_path(raw: &str, env: &WindowsEnvRoots) -> bool {
    let Some(parsed) = split_normalized_windows(raw) else {
        return true;
    };

    let sys_drive = env.system_drive.trim_end_matches('\\').to_ascii_lowercase();
    // Reject the exact system drive root (`C:\`), analogous to Unix `/`.
    // Non-system drive roots (`D:\`, `E:\`) are allowed for external media drives.
    if parsed.0 == sys_drive && parsed.1.is_empty() {
        return true;
    }

    // Reject exact `C:\Users` directory and any `C:\Users\<any>\AppData` subtree.
    if parsed.0 == sys_drive && parsed.1.len() == 1 && parsed.1[0] == "users" {
        return true;
    }
    if parsed.0 == sys_drive
        && parsed.1.len() >= 3
        && parsed.1[0] == "users"
        && parsed.1[2] == "appdata"
    {
        return true;
    }

    // Forbidden path segments anywhere on any drive.
    if parsed.1.iter().any(|seg| {
        matches!(
            seg.as_str(),
            ".ssh"
                | ".gnupg"
                | ".config"
                | "system volume information"
                | "$recycle.bin"
                | "recycler"
                | "$windows.~bt"
                | "$windows.~ws"
                | "$sysreset"
                | "config.msi"
        )
    }) {
        return true;
    }

    // Protected system directories.
    let mut blocked_prefixes: Vec<String> = vec![
        env.system_root.clone(),
        env.program_files.clone(),
        env.program_files_x86.clone(),
        env.program_w6432.clone(),
        env.program_data.clone(),
        format!("{}\\Recovery", env.system_drive),
        format!("{}\\Boot", env.system_drive),
        format!("{}\\PerfLogs", env.system_drive),
        format!("{}\\$WinREAgent", env.system_drive),
        format!("{}\\Windows.old", env.system_drive),
        format!("{}\\Users\\Default", env.system_drive),
    ];

    if let Some(profile) = &env.user_profile {
        if let Some(norm_profile) = split_normalized_windows(profile) {
            // Exact user profile root (`C:\Users\me`) is rejected, while subdirs like
            // `C:\Users\me\Videos` remain allowed.
            if parsed == norm_profile {
                return true;
            }
        }
        blocked_prefixes.push(format!("{}\\AppData", profile.trim_end_matches('\\')));
    }

    for blocked in &blocked_prefixes {
        if let Some(norm_blocked) = split_normalized_windows(blocked)
            && path_starts_with_ci(&parsed, &norm_blocked)
        {
            return true;
        }
    }

    false
}

/// Convert a relative `Path` (from walking inside a library root) into a forward-slash
/// normalized DB `rel_path`, rejecting invalid segments.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_windows_rel_path(components: &[&str]) -> Option<String> {
    if components.is_empty() {
        return None;
    }
    for &seg in components {
        if !is_valid_windows_component(seg) {
            return None;
        }
    }
    Some(components.join("/"))
}

/// Helper to check whether a candidate `PathBuf` overlaps any protected path on Windows.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn overlaps_any_protected(path: &str, protected: &[PathBuf]) -> bool {
    protected.iter().any(|p| {
        p.to_str()
            .is_some_and(|prot| windows_paths_overlap(path, prot))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env() -> WindowsEnvRoots {
        WindowsEnvRoots {
            system_drive: "C:".into(),
            system_root: r"C:\Windows".into(),
            program_files: r"C:\Program Files".into(),
            program_files_x86: r"C:\Program Files (x86)".into(),
            program_w6432: r"C:\Program Files".into(),
            program_data: r"C:\ProgramData".into(),
            user_profile: Some(r"C:\Users\alice".into()),
        }
    }

    #[test]
    fn component_validator_blocks_ads_dos_devices_and_trailing_dots() {
        assert!(is_valid_windows_component("Movie (2024).mkv"));
        assert!(is_valid_windows_component("Season 01"));
        assert!(!is_valid_windows_component("movie.mkv:secret"));
        assert!(!is_valid_windows_component("movie.mkv::$DATA"));
        assert!(!is_valid_windows_component("CON"));
        assert!(!is_valid_windows_component("nul.mkv"));
        assert!(!is_valid_windows_component("COM1.mp4"));
        assert!(!is_valid_windows_component("LPT9"));
        assert!(!is_valid_windows_component("COM\u{00B9}.mkv"));
        assert!(!is_valid_windows_component("trailing."));
        assert!(!is_valid_windows_component("trailing "));
        assert!(!is_valid_windows_component(".."));
        assert!(!is_valid_windows_component("a\\b"));
        assert!(!is_valid_windows_component("a/b"));
    }

    #[test]
    fn root_parser_accepts_local_drives_and_volume_guids_and_rejects_unc_and_devices() {
        let parsed = parse_windows_root(r"d:\Movies\4K").unwrap();
        assert_eq!(parsed.anchor, WindowsRootAnchor::Drive('D'));
        assert_eq!(parsed.components, vec!["Movies", "4K"]);

        let bare = parse_windows_root(r"E:\").unwrap();
        assert_eq!(bare.anchor, WindowsRootAnchor::Drive('E'));
        assert!(bare.components.is_empty());

        let guid =
            parse_windows_root(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Cinema").unwrap();
        assert_eq!(
            guid.anchor,
            WindowsRootAnchor::VolumeGuid("Volume{12345678-1234-1234-1234-123456789abc}".into())
        );
        assert_eq!(guid.components, vec!["Cinema"]);

        assert!(parse_windows_root(r"\\server\share\Movies").is_err());
        assert!(parse_windows_root(r"\\?\UNC\server\share\Movies").is_err());
        assert!(parse_windows_root(r"\\.\PhysicalDrive0").is_err());
        assert!(parse_windows_root(r"\??\C:\Movies").is_err());
        assert!(parse_windows_root(r"\\?\GLOBALROOT\Device\Harddisk0").is_err());
        assert!(parse_windows_root(r"C:Movies").is_err());
        assert!(parse_windows_root(r"\Movies").is_err());
        assert!(parse_windows_root(r"D:\Movies\..\Windows").is_err());
        assert!(parse_windows_root(r"D:\Movies\CON.mkv").is_err());
        assert!(parse_windows_root(r"D:\Movies\a.mkv:stream").is_err());
    }

    #[test]
    fn protected_roots_block_system_and_profile_appdata_but_allow_media_and_usb_roots() {
        let env = test_env();
        assert!(is_protected_windows_path(r"C:\", &env));
        assert!(is_protected_windows_path(r"c:\", &env));
        assert!(is_protected_windows_path(r"c:\windows\System32", &env));
        assert!(is_protected_windows_path(r"\\?\C:\Windows", &env));
        assert!(is_protected_windows_path(r"C:\Program Files\Velvet", &env));
        assert!(is_protected_windows_path(
            r"C:\Program Files (x86)\Foo",
            &env
        ));
        assert!(is_protected_windows_path(r"C:\ProgramData\Velvet", &env));
        assert!(is_protected_windows_path(r"C:\Users", &env));
        assert!(is_protected_windows_path(r"C:\Users\alice", &env));
        assert!(is_protected_windows_path(
            r"C:\Users\alice\AppData\Local\Velvet",
            &env
        ));
        assert!(is_protected_windows_path(
            r"C:\Users\other\AppData\Roaming\Secret",
            &env
        ));
        assert!(is_protected_windows_path(r"D:\$Recycle.Bin", &env));
        assert!(is_protected_windows_path(
            r"E:\System Volume Information",
            &env
        ));
        assert!(is_protected_windows_path(r"D:\Backup\.ssh", &env));

        assert!(!is_protected_windows_path(r"D:\", &env));
        assert!(!is_protected_windows_path(r"E:\Movies", &env));
        assert!(!is_protected_windows_path(r"C:\Media\Movies", &env));
        assert!(!is_protected_windows_path(r"C:\Users\alice\Videos", &env));
    }

    #[test]
    fn overlap_is_case_insensitive_and_respects_segment_boundaries() {
        assert!(windows_paths_overlap(r"c:\media", r"C:\Media\Movies"));
        assert!(windows_paths_overlap(r"\\?\C:\Media", r"c:\media\sub"));
        assert!(!windows_paths_overlap(r"C:\Media", r"C:\MediaEvil"));
        assert!(!windows_paths_overlap(r"C:\Media", r"D:\Media"));
    }

    #[test]
    fn rel_path_normalizes_to_forward_slashes() {
        assert_eq!(
            normalize_windows_rel_path(&["Season 01", "Episode 01.mkv"]).as_deref(),
            Some("Season 01/Episode 01.mkv")
        );
        assert_eq!(normalize_windows_rel_path(&["CON", "a.mkv"]), None);
        assert_eq!(normalize_windows_rel_path(&["a.mkv:ads"]), None);
    }
}
