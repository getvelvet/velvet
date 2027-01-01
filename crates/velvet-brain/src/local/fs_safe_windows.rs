//! Windows handle-relative local media filesystem primitives.
//!
//! Uses `NtCreateFile` with `OBJECT_ATTRIBUTES.RootDirectory` (the NT equivalent of
//! POSIX `openat`) and `FILE_OPEN_REPARSE_POINT` so symlinks, junctions, volume mount
//! points, AppExecLinks, and cloud-file placeholders are never followed and TOCTOU
//! races across directory components cannot escape the configured library root.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};
use velvet_db::local::FileRevision;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE, OBJ_CASE_INSENSITIVE,
    RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_GENERIC_READ, FILE_ID_INFO,
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_TRAVERSE, FILE_TYPE_DISK,
    FileAttributeTagInfo, FileBasicInfo, FileFullDirectoryInfo, FileFullDirectoryRestartInfo,
    FileIdInfo, FileStandardInfo, GetDriveTypeW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetFileType, GetFinalPathNameByHandleW, GetLogicalDrives,
    GetVolumeInformationByHandleW, ReOpenFile, SYNCHRONIZE, VOLUME_NAME_DOS, VOLUME_NAME_GUID,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetThreadErrorMode,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_REMOVABLE};

use super::LocalLibraryConfig;
use super::windows_policy::{
    WindowsEnvRoots, WindowsRootAnchor, is_protected_windows_path, is_valid_windows_component,
    normalize_windows_rel_path, parse_windows_root,
};

pub const SUPPORTED: bool = true;
pub const MIN_VIDEO: i64 = 1024 * 1024;
pub const MAX_SIDECAR: i64 = 16 * 1024 * 1024;

const SHARE_RWD: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const DIR_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const INSPECT_ACCESS: u32 = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
/// 100-ns intervals between 1601-01-01 (Windows FILETIME epoch) and 1970-01-01 (Unix epoch).
const WINDOWS_TO_UNIX_EPOCH_100NS: i64 = 116_444_736_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub kind: EntryKind,
    pub dev: i64,
    pub ino: i64,
    pub size_bytes: i64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
}

impl Stat {
    pub fn identity(&self) -> (i64, i64) {
        (self.dev, self.ino)
    }

    pub fn revision(&self) -> FileRevision {
        FileRevision {
            dev: self.dev,
            ino: self.ino,
            size_bytes: self.size_bytes,
            mtime_ns: self.mtime_ns,
        }
    }

    pub fn dir_revision(&self) -> (i64, i64, i64, i64) {
        (self.dev, self.ino, self.mtime_ns, self.ctime_ns)
    }
}

fn relocated_roots() -> &'static Mutex<HashMap<String, PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn filetime_to_unix_ns(ft_100ns: i64) -> i64 {
    ft_100ns
        .saturating_sub(WINDOWS_TO_UNIX_EPOCH_100NS)
        .saturating_mul(100)
}

fn nt_open(root: Option<HANDLE>, name_u16: &[u16], access: u32, options: u32) -> io::Result<File> {
    let byte_len = name_u16
        .len()
        .checked_mul(2)
        .and_then(|n| u16::try_from(n).ok())
        .ok_or(ErrorKind::InvalidInput)?;
    let mut name_buf = name_u16.to_vec();
    let unicode = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: name_buf.as_mut_ptr(),
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.unwrap_or(std::ptr::null_mut()),
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut iosb: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    let mut handle: HANDLE = std::ptr::null_mut();
    let create_options = options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
    // SAFETY: `oa`, `unicode`, `name_buf`, and `iosb` live for the entire `NtCreateFile` call.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &oa,
            &mut iosb,
            std::ptr::null(),
            0,
            SHARE_RWD,
            FILE_OPEN,
            create_options,
            std::ptr::null(),
            0,
        )
    };
    if status < 0 {
        // SAFETY: pure status-code conversion.
        let win32 = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(win32 as i32));
    }
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::other("NtCreateFile returned an invalid handle"));
    }
    // SAFETY: `NtCreateFile` succeeded and returned an owned NT file handle.
    Ok(unsafe { File::from_raw_handle(handle as _) })
}

fn volume_fs_name(file: &File) -> Option<String> {
    let h = file.as_raw_handle() as HANDLE;
    let mut fs_buf = [0u16; 64];
    // SAFETY: valid handle and writable buffer of length 64.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            h,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
    Some(String::from_utf16_lossy(&fs_buf[..len]))
}

fn is_fat_family(file: &File) -> bool {
    volume_fs_name(file).is_some_and(|fs| {
        let up = fs.to_ascii_uppercase();
        up.contains("FAT")
    })
}

pub fn dir_cache_reliable(root: &File) -> bool {
    volume_fs_name(root).is_some_and(|fs| {
        let up = fs.to_ascii_uppercase();
        up == "NTFS" || up == "REFS"
    })
}

pub fn stat(file: &File) -> io::Result<Stat> {
    let h = file.as_raw_handle() as HANDLE;
    // SAFETY: valid owned handle.
    let file_type = unsafe { GetFileType(h) };

    let mut by_handle: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h, &mut by_handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    if unsafe {
        GetFileInformationByHandleEx(
            h,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut standard: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    if unsafe {
        GetFileInformationByHandleEx(
            h,
            FileStandardInfo,
            (&mut standard as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    // Query reparse tag / attributes explicitly so symlinks, junctions, mount points,
    // AppExecLinks, and cloud placeholders are always caught.
    let mut attr_tag: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
    let has_reparse_tag = unsafe {
        GetFileInformationByHandleEx(
            h,
            FileAttributeTagInfo,
            (&mut attr_tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    } != 0
        && attr_tag.ReparseTag != 0;

    let attrs = basic.FileAttributes | by_handle.dwFileAttributes;
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || has_reparse_tag;
    let is_dir = standard.Directory || (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
    let disallowed_file_attrs = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_DEVICE;

    let kind = if file_type != FILE_TYPE_DISK || is_reparse {
        EntryKind::Other
    } else if is_dir {
        EntryKind::Dir
    } else if (attrs & disallowed_file_attrs) != 0 {
        EntryKind::Other
    } else {
        EntryKind::File
    };

    // Always source `dev` from `dwVolumeSerialNumber` so volume identity stays consistent
    // across API calls.
    let dev = by_handle.dwVolumeSerialNumber as i64;
    let mut id_info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    let raw_ino = if unsafe {
        GetFileInformationByHandleEx(
            h,
            FileIdInfo,
            (&mut id_info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0
    {
        let id_bytes = id_info.FileId.Identifier;
        if id_bytes[8..].iter().all(|&b| b == 0) {
            i64::from_le_bytes(id_bytes[..8].try_into().unwrap())
        } else {
            let digest = Sha256::digest(id_bytes);
            i64::from_le_bytes(digest[..8].try_into().unwrap())
        }
    } else {
        (((by_handle.nFileIndexHigh as u64) << 32) | (by_handle.nFileIndexLow as u64)) as i64
    };

    // On FAT/exFAT, file indices are derived from directory-entry position and can be
    // recycled after delete. Mix CreationTime into `ino` so a recycled slot never
    // aliases a previous video's watch history.
    let ino = if is_fat_family(file) && kind == EntryKind::File {
        let mut h = Sha256::new();
        h.update(b"velvet-fat-id-v1");
        h.update(raw_ino.to_le_bytes());
        h.update(basic.CreationTime.to_le_bytes());
        i64::from_le_bytes(h.finalize()[..8].try_into().unwrap())
    } else {
        raw_ino
    };

    Ok(Stat {
        kind,
        dev,
        ino,
        size_bytes: standard.EndOfFile.max(0),
        mtime_ns: filetime_to_unix_ns(basic.LastWriteTime),
        ctime_ns: filetime_to_unix_ns(basic.ChangeTime),
    })
}

fn final_path_with_flags(file: &File, flags: u32) -> io::Result<String> {
    let h = file.as_raw_handle() as HANDLE;
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: valid handle and writable UTF-16 buffer.
        let len =
            unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, flags) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = len as usize;
        if len < buf.len() {
            return Ok(String::from_utf16_lossy(&buf[..len]));
        }
        buf.resize(len + 1, 0);
    }
}

fn final_dos_path(file: &File) -> io::Result<String> {
    final_path_with_flags(file, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS)
        .or_else(|_| final_path_with_flags(file, FILE_NAME_NORMALIZED | VOLUME_NAME_GUID))
}

fn verify_drive_type_allowed(drive_letter: char) -> io::Result<()> {
    let root_str = format!("{drive_letter}:\\\0");
    let wide: Vec<u16> = root_str.encode_utf16().collect();
    // SAFETY: NUL-terminated UTF-16 drive root string.
    let dtype = unsafe { GetDriveTypeW(wide.as_ptr()) };
    if matches!(dtype, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM) {
        Ok(())
    } else {
        Err(io::Error::new(
            ErrorKind::InvalidInput,
            "local library must reside on a local disk or removable drive",
        ))
    }
}

fn validate_component_os(name: &OsStr) -> io::Result<Vec<u16>> {
    let Some(s) = name.to_str() else {
        return Err(ErrorKind::InvalidInput.into());
    };
    if !is_valid_windows_component(s) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(s.encode_utf16().collect())
}

fn descend(mut dir: File, path: &Path) -> io::Result<File> {
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(ErrorKind::InvalidInput.into());
        };
        dir = open_dir(&dir, name)?;
    }
    Ok(dir)
}

pub fn open_absolute_dir(path: &Path) -> io::Result<File> {
    let raw = path.to_str().ok_or(ErrorKind::InvalidInput)?;
    let parsed =
        parse_windows_root(raw).map_err(|msg| io::Error::new(ErrorKind::InvalidInput, msg))?;

    let nt_anchor = match &parsed.anchor {
        WindowsRootAnchor::Drive(letter) => {
            verify_drive_type_allowed(*letter)?;
            format!("\\??\\{letter}:\\")
        }
        WindowsRootAnchor::VolumeGuid(guid) => format!("\\??\\{guid}\\"),
    };
    let anchor_u16: Vec<u16> = nt_anchor.encode_utf16().collect();
    let mut dir = nt_open(None, &anchor_u16, DIR_ACCESS, FILE_DIRECTORY_FILE)?;
    if stat(&dir)?.kind != EntryKind::Dir {
        return Err(ErrorKind::InvalidInput.into());
    }
    for segment in &parsed.components {
        dir = open_dir(&dir, OsStr::new(segment))?;
    }

    // Re-check resolved final DOS path against the protected-root policy to catch
    // 8.3 short names (`C:\PROGRA~1`), SUBST aliases (`X:` -> `C:\Windows`), and casing.
    let final_path = final_dos_path(&dir)?;
    let env = WindowsEnvRoots::from_env();
    if is_protected_windows_path(&final_path, &env) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "resolved local library root points inside a protected Windows directory",
        ));
    }
    Ok(dir)
}

/// A directory of Velvet's own, like the one its configuration is in. Links on
/// the way to it are followed, and the rules for library roots don't apply.
pub fn open_trusted_dir(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = std::fs::OpenOptions::new()
        .access_mode(DIR_ACCESS)
        .share_mode(SHARE_RWD)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    if !dir.metadata()?.is_dir() {
        return Err(ErrorKind::NotADirectory.into());
    }
    Ok(dir)
}

pub fn read_sentinel_stamp(root: &File, sentinel_name: &str) -> io::Result<String> {
    let marker = open_regular_anchored(root, Path::new(sentinel_name))?;
    let before = stat(&marker)?.revision();
    const MAX_MARKER: u64 = 4096;
    let mut bytes = Vec::new();
    (&marker).take(MAX_MARKER + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MARKER || stat(&marker)?.revision() != before {
        return Err(io::Error::other(
            "library sentinel is too large or changed during verification",
        ));
    }
    let digest = if bytes.is_empty() {
        String::new()
    } else {
        hex::encode(Sha256::digest(bytes))
    };
    Ok(format!("{sentinel_name}:{digest}"))
}

fn read_cfg_sentinel_stamp(root: &File, cfg: &LocalLibraryConfig) -> io::Result<Option<String>> {
    cfg.sentinel
        .as_deref()
        .map(|name| read_sentinel_stamp(root, name))
        .transpose()
}

fn try_open_and_stamp(path: &Path, cfg: &LocalLibraryConfig) -> io::Result<(File, Option<String>)> {
    let root = open_absolute_dir(path)?;
    let stamp = read_cfg_sentinel_stamp(&root, cfg)?;
    Ok((root, stamp))
}

/// Attempt to relocate a sentinel-verified removable Windows drive whose drive letter
/// changed (`E:\Movies` -> `F:\Movies`).
fn try_relocate_removable(
    cfg: &LocalLibraryConfig,
    saved_identity: (i64, i64),
    saved_sentinel: Option<&str>,
) -> io::Result<(File, Option<String>)> {
    let raw = cfg.path.to_str().ok_or(ErrorKind::InvalidInput)?;
    let parsed =
        parse_windows_root(raw).map_err(|msg| io::Error::new(ErrorKind::InvalidInput, msg))?;
    let WindowsRootAnchor::Drive(orig_letter) = parsed.anchor else {
        return Err(ErrorKind::NotFound.into());
    };

    // 1. Check cached relocated path first.
    let cached = relocated_roots()
        .lock()
        .ok()
        .and_then(|map| map.get(&cfg.id).cloned());
    if let Some(candidate) = cached
        && let Ok((root, stamp)) = try_open_and_stamp(&candidate, cfg)
        && stat(&root)?.identity() == saved_identity
        && saved_sentinel.is_none_or(|s| stamp.as_deref() == Some(s))
    {
        return Ok((root, stamp));
    }

    // 2. Scan mounted non-system drive letters while suppressing "Insert disk" dialogs.
    let mut old_mode = 0u32;
    // SAFETY: thread-local error mode toggle restored immediately after scanning.
    let restored = unsafe {
        SetThreadErrorMode(
            SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX,
            &mut old_mode,
        ) != 0
    };
    struct ModeGuard(bool, u32);
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    SetThreadErrorMode(self.1, std::ptr::null_mut());
                }
            }
        }
    }
    let _guard = ModeGuard(restored, old_mode);

    let env = WindowsEnvRoots::from_env();
    let sys_letter = env
        .system_drive
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase());
    // SAFETY: pure Win32 bitmask query.
    let mask = unsafe { GetLogicalDrives() };

    for bit in 0u32..26 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        if letter == orig_letter || Some(letter) == sys_letter {
            continue;
        }
        let root_str = format!("{letter}:\\\0");
        let wide: Vec<u16> = root_str.encode_utf16().collect();
        let dtype = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if !matches!(dtype, DRIVE_REMOVABLE | DRIVE_FIXED) {
            continue;
        }
        let mut candidate = PathBuf::from(format!("{letter}:\\"));
        for seg in &parsed.components {
            candidate.push(seg);
        }
        if let Ok((root, stamp)) = try_open_and_stamp(&candidate, cfg)
            && stat(&root)?.identity() == saved_identity
            && saved_sentinel.is_none_or(|s| stamp.as_deref() == Some(s))
        {
            if let Ok(mut map) = relocated_roots().lock() {
                map.insert(cfg.id.clone(), candidate);
            }
            return Ok((root, stamp));
        }
    }
    Err(ErrorKind::NotFound.into())
}

pub fn verify_removable_mount(_path: &Path, _root: &File) -> io::Result<()> {
    Ok(())
}

pub fn open_root(
    cfg: &LocalLibraryConfig,
    saved: Option<(i64, i64)>,
    saved_sentinel: Option<&str>,
) -> io::Result<(File, Option<String>)> {
    match try_open_and_stamp(&cfg.path, cfg) {
        Ok((root, stamp)) => {
            if let Some(expected) = saved
                && cfg.removable
                && cfg.sentinel.is_some()
                && stat(&root)?.identity() != expected
                && let Ok(relocated) = try_relocate_removable(cfg, expected, saved_sentinel)
            {
                return Ok(relocated);
            }
            Ok((root, stamp))
        }
        Err(err) => {
            if let Some(expected) = saved
                && cfg.removable
                && cfg.sentinel.is_some()
                && let Ok(relocated) = try_relocate_removable(cfg, expected, saved_sentinel)
            {
                return Ok(relocated);
            }
            Err(err)
        }
    }
}

pub fn verify_root(
    cfg: &LocalLibraryConfig,
    expected: (i64, i64),
    sentinel: Option<&str>,
) -> io::Result<File> {
    let (root, stamp) = open_root(cfg, Some(expected), sentinel)?;
    if stat(&root)?.identity() != expected {
        return Err(io::Error::other("library root identity changed"));
    }
    if sentinel.is_some() && stamp.as_deref() != sentinel {
        return Err(io::Error::other("library sentinel changed"));
    }
    Ok(root)
}

pub fn open_dir(parent: &File, name: &OsStr) -> io::Result<File> {
    let wide = validate_component_os(name)?;
    let dir = nt_open(
        Some(parent.as_raw_handle() as HANDLE),
        &wide,
        DIR_ACCESS,
        FILE_DIRECTORY_FILE,
    )?;
    if stat(&dir)?.kind != EntryKind::Dir {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(dir)
}

pub fn inspect(dir: &File, name: &OsStr) -> io::Result<File> {
    let wide = validate_component_os(name)?;
    // Attribute-only open never requests data access or triggers cloud hydration.
    nt_open(
        Some(dir.as_raw_handle() as HANDLE),
        &wide,
        INSPECT_ACCESS,
        0,
    )
}

pub fn read_regular(pin: &File) -> io::Result<File> {
    let before = stat(pin)?;
    if before.kind != EntryKind::File {
        return Err(ErrorKind::InvalidInput.into());
    }
    // Reopen by handle without re-traversing the directory entry.
    // SAFETY: `pin` is a valid owned handle.
    let handle = unsafe {
        ReOpenFile(
            pin.as_raw_handle() as HANDLE,
            FILE_GENERIC_READ,
            SHARE_RWD,
            FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `ReOpenFile` returned a fresh owned file handle.
    let opened = unsafe { File::from_raw_handle(handle as _) };
    let after = stat(&opened)?;
    if after.kind != EntryKind::File || after.identity() != before.identity() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(opened)
}

pub fn open_regular_anchored(root: &File, relative: &Path) -> io::Result<File> {
    let name = relative.file_name().ok_or(ErrorKind::InvalidInput)?;
    let parent = relative.parent().ok_or(ErrorKind::InvalidInput)?;
    let dir = descend(root.try_clone()?, parent)?;
    let pin = inspect(&dir, name)?;
    read_regular(&pin)
}

fn is_windows_system_volume_entry(name: &str, attrs: u32) -> bool {
    if (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM))
        == (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)
    {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "." | ".."
            | "system volume information"
            | "$recycle.bin"
            | "recycler"
            | "$windows.~bt"
            | "$windows.~ws"
            | "$sysreset"
            | "config.msi"
            | "pagefile.sys"
            | "hiberfil.sys"
            | "swapfile.sys"
    )
}

pub fn read_names(dir: &File) -> io::Result<Vec<io::Result<OsString>>> {
    let h = dir.as_raw_handle() as HANDLE;
    // Aligned 64 KiB buffer (`u64` guarantees 8-byte alignment for `FILE_FULL_DIR_INFO`).
    let mut buf = vec![0u64; 8192];
    let byte_cap = (buf.len() * std::mem::size_of::<u64>()) as u32;
    let mut out = Vec::new();
    let mut first = true;

    loop {
        let info_class = if first {
            FileFullDirectoryRestartInfo
        } else {
            FileFullDirectoryInfo
        };
        first = false;
        // SAFETY: `h` is an open directory handle with `FILE_LIST_DIRECTORY` and `buf` is 8-byte aligned.
        let ok = unsafe {
            GetFileInformationByHandleEx(h, info_class, buf.as_mut_ptr().cast(), byte_cap)
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            let raw = err.raw_os_error().map(|c| c as u32);
            if matches!(raw, Some(ERROR_NO_MORE_FILES | ERROR_FILE_NOT_FOUND)) {
                break;
            }
            return Err(err);
        }

        let base = buf.as_ptr() as *const u8;
        let total_bytes = byte_cap as usize;
        let mut offset = 0usize;
        loop {
            if !offset.is_multiple_of(std::mem::align_of::<FILE_FULL_DIR_INFO>())
                || offset + std::mem::size_of::<FILE_FULL_DIR_INFO>() > total_bytes
            {
                break;
            }
            // SAFETY: `offset` is alignment- and bounds-checked inside `buf`.
            let entry = unsafe { &*(base.add(offset) as *const FILE_FULL_DIR_INFO) };
            let name_bytes = entry.FileNameLength as usize;
            let name_offset = offset + std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
            if !name_bytes.is_multiple_of(2)
                || !name_offset.is_multiple_of(std::mem::align_of::<u16>())
                || name_offset + name_bytes > total_bytes
            {
                break;
            }
            let name_u16_len = name_bytes / 2;
            // SAFETY: derive the slice pointer from `base` with verified alignment and bounds.
            let name_ptr = unsafe { base.add(name_offset) } as *const u16;
            let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_u16_len) };
            let os_name = OsString::from_wide(slice);
            let skip = os_name
                .to_str()
                .is_some_and(|s| is_windows_system_volume_entry(s, entry.FileAttributes));
            if !skip {
                out.push(Ok(os_name));
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            offset = offset.saturating_add(entry.NextEntryOffset as usize);
        }
    }

    Ok(out)
}

pub fn read_exact_at(file: &File, mut offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        match file.seek_read(&mut buf[filled..], offset) {
            Ok(0) => {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "unexpected EOF during positional read",
                ));
            }
            Ok(n) => {
                filled += n;
                offset = offset.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(buf)
}

pub fn db_rel_path(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        parts.push(name.to_str()?);
    }
    normalize_windows_rel_path(&parts)
}

pub fn skip_entry(name: &str) -> bool {
    name.starts_with("._")
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
        || matches!(
            name,
            ".DS_Store"
                | ".Spotlight-V100"
                | ".Trashes"
                | ".fseventsd"
                | ".TemporaryItems"
                | ".DocumentRevisions-V100"
                | ".MobileBackups"
                | ".timemachine"
                | "com.apple.TimeMachine.localsnapshots"
                | ".apdisk"
                | "Icon\r"
        )
}

pub fn is_case_sensitive(_root: &File) -> bool {
    false
}

pub fn stable_inodes(root: &File) -> bool {
    dir_cache_reliable(root)
}

pub fn is_network_fs(root: &File) -> bool {
    let Ok(final_path) = final_path_with_flags(root, VOLUME_NAME_DOS) else {
        return false;
    };
    final_path.starts_with(r"\\?\UNC\") || final_path.starts_with(r"\\")
}

pub fn normalize_display_text(text: &str) -> String {
    text.to_owned()
}

pub fn stem_match_key(stem: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        stem.to_owned()
    } else {
        stem.to_lowercase()
    }
}

pub fn detect_numbered_remount(_path: &Path) -> Option<PathBuf> {
    None
}
