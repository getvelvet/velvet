//! Private-file creation, permission verification, and ACL hardening across Unix and Windows.
//!
//! On Unix, private files (`secrets.toml`, `admin.token`, `brain-identity.pk8`,
//! `tv-pairing-code`) require mode `0600`.
//! On Windows, private files use a protected NTFS DACL granting full control only to
//! the current user's SID, `SYSTEM` (`SY`), and built-in `Administrators` (`BA`),
//! with inheritance disabled (`D:P(...)`) and no ACEs for `Everyone`, `Users`, or
//! other accounts.

use std::fs::{self, File};
use std::io;
use std::path::Path;

/// Create a brand-new private file (`create_new`), ensuring private permissions
/// before any bytes are written.
#[cfg(unix)]
pub(crate) fn create_private_new(path: &Path) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Create a brand-new private file (`CREATE_NEW`) with an explicit protected DACL
/// attached via `SECURITY_ATTRIBUTES` so the file is never readable by other local
/// users, even transiently before the first byte is written.
#[cfg(windows)]
pub(crate) fn create_private_new(path: &Path) -> io::Result<File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
    };

    let sddl = private_sddl()?;
    let sd = SecurityDescriptor::from_sddl(&sddl)?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.ptr,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and `sa` + `sd` stay alive for the call.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    drop(sd);
    let _ = LocalFree; // keep symbol usage tied cleanly to SecurityDescriptor::drop
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `CreateFileW` returned a fresh owned file handle.
    Ok(unsafe { File::from_raw_handle(handle as _) })
}

/// Rename `from` onto `to`, retrying briefly on Windows when AV or another reader
/// causes a transient sharing/lock violation.
pub(crate) fn rename_replacing(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
    #[cfg(windows)]
    {
        use std::time::Duration;
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
        };

        const DELAYS_MS: [u64; 5] = [10, 25, 50, 100, 200];
        let mut attempt = 0;
        loop {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(err) if attempt < DELAYS_MS.len() => {
                    let code = err.raw_os_error().map(|c| c as u32);
                    if matches!(
                        code,
                        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_ACCESS_DENIED)
                    ) {
                        std::thread::sleep(Duration::from_millis(DELAYS_MS[attempt]));
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
                Err(err) => return Err(err),
            }
        }
    }
}

/// Return whether an already-opened regular file handle has private permissions.
pub(crate) fn is_private_handle(file: &File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(file.metadata()?.permissions().mode() & 0o7777 == 0o600)
    }
    #[cfg(windows)]
    {
        windows_impl::is_private_handle(file)
    }
}

/// Return whether `path` is a symlink (Unix) or symlink / NTFS reparse point (Windows).
#[allow(clippy::needless_bool)] // Windows compiles an extra reparse-point branch below.
pub(crate) fn is_reparse_point_or_symlink(path: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Return whether `dir` is a regular directory (not a symlink/reparse point) that
/// cannot be written by other local users.
pub(crate) fn is_safe_install_dir(dir: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Ok(false);
        }
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        Ok(meta.uid() == euid && (meta.permissions().mode() & 0o022) == 0)
    }
    #[cfg(windows)]
    {
        windows_impl::is_safe_install_dir(dir)
    }
}

/// Validate a Windows SDDL string for an install directory: owner must be the
/// current user / SYSTEM / Administrators, and no non-private trustee may hold
/// write, append, delete, or full-control rights.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn sddl_dir_is_safe(sddl: &str, user_sid: &str) -> bool {
    if let Some(after_o) = sddl.split_once("O:").map(|(_, rest)| rest) {
        let end = ["G:", "D:", "S:"]
            .iter()
            .filter_map(|marker| after_o.find(marker))
            .min()
            .unwrap_or(after_o.len());
        let owner = after_o[..end].trim();
        if owner.is_empty() || !trustee_is_private(owner, user_sid) {
            return false;
        }
    }
    let Some(rest) = sddl.split_once("D:").map(|(_, after)| after) else {
        return false;
    };
    let dacl = rest
        .split_once("S:")
        .map(|(before, _)| before)
        .unwrap_or(rest);
    if !dacl.contains('(') {
        return false;
    }
    let mut saw_allow = false;
    let mut cursor = dacl;
    while let Some(start) = cursor.find('(') {
        let after_open = &cursor[start + 1..];
        let Some(end) = after_open.find(')') else {
            return false;
        };
        let ace = &after_open[..end];
        cursor = &after_open[end + 1..];
        let fields: Vec<&str> = ace.split(';').collect();
        if fields.len() < 6 {
            return false;
        }
        let ace_type = fields[0];
        let rights = fields[2];
        let trustee = fields[5];
        match ace_type {
            "A" | "OA" | "XA" | "ZA" => {
                saw_allow = true;
                if !trustee_is_private(trustee, user_sid) && sddl_rights_allow_write(rights) {
                    return false;
                }
            }
            "D" | "OD" | "XD" => {}
            _ => return false,
        }
    }
    saw_allow
}

#[cfg_attr(not(windows), allow(dead_code))]
fn sddl_rights_allow_write(rights: &str) -> bool {
    // Hex access mask (e.g. 0x1201bf): reject if any write/delete/DAC/owner/generic-write/all bits set.
    if let Some(hex_str) = rights
        .strip_prefix("0x")
        .or_else(|| rights.strip_prefix("0X"))
    {
        let Ok(mask) = u32::from_str_radix(hex_str, 16) else {
            return true;
        };
        // FILE_WRITE_DATA(0x2) | FILE_APPEND_DATA(0x4) | FILE_WRITE_EA(0x10) |
        // FILE_DELETE_CHILD(0x40) | FILE_WRITE_ATTRIBUTES(0x100) | DELETE(0x10000) |
        // WRITE_DAC(0x40000) | WRITE_OWNER(0x80000) | GENERIC_ALL(0x10000000) | GENERIC_WRITE(0x40000000)
        const WRITE_BITS: u32 = 0x500D_0156;
        return (mask & WRITE_BITS) != 0;
    }
    // Two-character SDDL right tokens: only pure read/execute tokens are safe for non-private trustees.
    if rights.is_empty() || !rights.len().is_multiple_of(2) {
        return true;
    }
    for chunk in rights.as_bytes().as_chunks::<2>().0 {
        let token = std::str::from_utf8(chunk).unwrap_or("");
        if !matches!(token, "FR" | "FX" | "GR" | "GX" | "RC") {
            return true;
        }
    }
    false
}

/// Return whether `path` is a regular file with private permissions (without
/// following symlinks / reparse points).
pub(crate) fn is_private_file(path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path must be a regular file",
            ));
        }
        Ok(meta.permissions().mode() & 0o7777 == 0o600)
    }
    #[cfg(windows)]
    {
        windows_impl::is_private_file(path)
    }
}

/// Repair an existing regular file's permissions to private (mode `0600` on Unix,
/// protected current-user-only DACL on Windows).
pub(crate) fn make_private_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let info = fs::symlink_metadata(path)?;
        if !info.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path must be a regular file",
            ));
        }
        if info.permissions().mode() & 0o7777 != 0o600 {
            let file = File::open(path)?;
            let opened = file.metadata()?;
            if opened.ino() != info.ino() || opened.dev() != info.dev() {
                return Err(io::Error::other(
                    "file changed while correcting permissions",
                ));
            }
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        windows_impl::make_private_file(path)
    }
}

fn trustee_is_private(trustee: &str, user_sid: &str) -> bool {
    let is_builtin_admin_rid = user_sid.ends_with("-500");
    trustee.eq_ignore_ascii_case(user_sid)
        || (is_builtin_admin_rid && trustee.eq_ignore_ascii_case("LA"))
        || trustee.eq_ignore_ascii_case("SY")
        || trustee.eq_ignore_ascii_case("BA")
        || trustee.eq_ignore_ascii_case("CO")
        || trustee.eq_ignore_ascii_case("S-1-5-18")
        || trustee.eq_ignore_ascii_case("S-1-5-32-544")
}

/// Validate a Windows SDDL security descriptor string (owner + DACL) against the
/// current user's SID.
///
/// Private means:
/// - If an `O:` owner section is present, the owner is the current user (`user_sid` or
///   `LA` for RID-500 built-in Administrator), `SY` (SYSTEM), or `BA` (Administrators).
/// - The string contains a non-empty `D:` DACL section.
/// - Every allow ACE (`A`, `OA`, `XA`, `ZA`) grants rights ONLY to the current user's
///   SID (`user_sid` or `LA` when RID-500), `SY`, `BA`, or `CO`.
/// - No allow ACE grants access to `WD` (Everyone), `AU` (Authenticated Users),
///   `BU` (Built-in Users), `IU` (Interactive), `OW`, or any other principal/SID.
/// - Deny ACEs (`D`, `OD`, `XD`) are permitted (they only restrict access further).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn sddl_is_private(sddl: &str, user_sid: &str) -> bool {
    // If an owner section (`O:<sid>`) is present, verify the owner is trusted.
    if let Some(after_o) = sddl.split_once("O:").map(|(_, rest)| rest) {
        let end = ["G:", "D:", "S:"]
            .iter()
            .filter_map(|marker| after_o.find(marker))
            .min()
            .unwrap_or(after_o.len());
        let owner = after_o[..end].trim();
        if owner.is_empty() || !trustee_is_private(owner, user_sid) {
            return false;
        }
    }

    let Some(rest) = sddl.split_once("D:").map(|(_, after)| after) else {
        return false;
    };
    // Stop before any SACL (`S:`) section.
    let dacl = rest
        .split_once("S:")
        .map(|(before, _)| before)
        .unwrap_or(rest);
    if !dacl.contains('(') {
        // Null or empty DACL — not a verified private allow-list.
        return false;
    }

    let mut saw_allow = false;
    let mut cursor = dacl;
    while let Some(start) = cursor.find('(') {
        let after_open = &cursor[start + 1..];
        let Some(end) = after_open.find(')') else {
            return false;
        };
        let ace = &after_open[..end];
        cursor = &after_open[end + 1..];

        let fields: Vec<&str> = ace.split(';').collect();
        if fields.len() < 6 {
            return false;
        }
        let ace_type = fields[0];
        let trustee = fields[5];
        match ace_type {
            "A" | "OA" | "XA" | "ZA" => {
                saw_allow = true;
                if !trustee_is_private(trustee, user_sid) {
                    return false;
                }
            }
            "D" | "OD" | "XD" => {
                // Deny ACEs further restrict access.
            }
            _ => {
                // Unknown or callback/audit ACE inside DACL: fail closed.
                return false;
            }
        }
    }
    saw_allow
}

#[cfg(windows)]
pub(crate) fn current_user_sid() -> io::Result<String> {
    windows_impl::current_user_sid()
}

#[cfg(windows)]
fn private_sddl() -> io::Result<String> {
    let sid = windows_impl::current_user_sid()?;
    Ok(format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)(A;;FA;;;BA)"))
}

#[cfg(windows)]
struct SecurityDescriptor {
    ptr: *mut core::ffi::c_void,
}

#[cfg(windows)]
impl SecurityDescriptor {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };

        let wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut ptr = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; on success `ptr` is owned and freed via `LocalFree`.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut ptr,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr })
    }
}

#[cfg(windows)]
impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `ptr` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.ptr);
            }
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{SecurityDescriptor, private_sddl, sddl_is_private};
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
        GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType,
        OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub(super) fn current_user_sid() -> io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` is a pseudo-handle valid for the calling process.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        struct TokenGuard(HANDLE);
        impl Drop for TokenGuard {
            fn drop(&mut self) {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
        let _guard = TokenGuard(token);

        let mut needed: u32 = 0;
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
            return Err(err);
        }
        // 8-byte aligned storage satisfies `TOKEN_USER` alignment on x64.
        let mut buf = vec![0u64; (needed as usize).div_ceil(std::mem::size_of::<u64>())];
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `buf` is 8-byte aligned and populated by `GetTokenInformation(TokenUser)`.
        let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
        let mut sid_wstr = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_wstr) } == 0
            || sid_wstr.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        let sid = unsafe {
            let mut len = 0usize;
            while *sid_wstr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_wstr, len);
            let s = String::from_utf16_lossy(slice);
            LocalFree(sid_wstr.cast());
            s
        };
        Ok(sid)
    }

    fn open_regular_for_acl(path: &Path, access: u32) -> io::Result<File> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated; `FILE_FLAG_OPEN_REPARSE_POINT` refuses symlink following.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fresh owned handle.
        let file = unsafe { File::from_raw_handle(handle as _) };
        verify_regular_disk_handle(&file)?;
        Ok(file)
    }

    fn verify_regular_disk_handle(file: &File) -> io::Result<()> {
        let h = file.as_raw_handle() as HANDLE;
        // SAFETY: valid owned handle.
        if unsafe { GetFileType(h) } != FILE_TYPE_DISK {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "private path must be a regular disk file",
            ));
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "private path must not be a directory or reparse point",
            ));
        }
        Ok(())
    }

    pub(super) fn is_private_handle(file: &File) -> io::Result<bool> {
        verify_regular_disk_handle(file)?;
        let h = file.as_raw_handle() as HANDLE;
        let mut sd = std::ptr::null_mut();
        let flags = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        // SAFETY: valid handle; on success `sd` must be freed via `LocalFree`.
        let status = unsafe {
            GetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if status != 0 || sd.is_null() {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let mut sddl_ptr = std::ptr::null_mut();
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                flags,
                &mut sddl_ptr,
                std::ptr::null_mut(),
            )
        };
        unsafe {
            LocalFree(sd);
        }
        if ok == 0 || sddl_ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        let sddl = unsafe {
            let mut len = 0usize;
            while *sddl_ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(sddl_ptr, len));
            LocalFree(sddl_ptr.cast());
            s
        };
        let user_sid = current_user_sid()?;
        Ok(sddl_is_private(&sddl, &user_sid))
    }

    pub(super) fn is_private_file(path: &Path) -> io::Result<bool> {
        let file = open_regular_for_acl(path, READ_CONTROL)?;
        is_private_handle(&file)
    }

    pub(super) fn is_safe_install_dir(dir: &Path) -> io::Result<bool> {
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated; `FILE_FLAG_BACKUP_SEMANTICS` opens a directory
        // handle and `FILE_FLAG_OPEN_REPARSE_POINT` refuses symlink/junction following.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_handle(handle as _) };
        let h = file.as_raw_handle() as HANDLE;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Ok(false);
        }
        let mut sd = std::ptr::null_mut();
        let flags = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let status = unsafe {
            GetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if status != 0 || sd.is_null() {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let mut sddl_ptr = std::ptr::null_mut();
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                flags,
                &mut sddl_ptr,
                std::ptr::null_mut(),
            )
        };
        unsafe {
            LocalFree(sd);
        }
        if ok == 0 || sddl_ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        let sddl = unsafe {
            let mut len = 0usize;
            while *sddl_ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(sddl_ptr, len));
            LocalFree(sddl_ptr.cast());
            s
        };
        let user_sid = current_user_sid()?;
        Ok(super::sddl_dir_is_safe(&sddl, &user_sid))
    }

    pub(super) fn make_private_file(path: &Path) -> io::Result<()> {
        let file = open_regular_for_acl(path, READ_CONTROL | WRITE_DAC)?;
        if is_private_handle(&file)? {
            return Ok(());
        }
        let sddl = private_sddl()?;
        let sd = SecurityDescriptor::from_sddl(&sddl)?;
        let mut dacl_present = 0;
        let mut dacl = std::ptr::null_mut();
        let mut dacl_defaulted = 0;
        // SAFETY: `sd.ptr` is a valid security descriptor owned by `sd`.
        if unsafe {
            GetSecurityDescriptorDacl(sd.ptr, &mut dacl_present, &mut dacl, &mut dacl_defaulted)
        } == 0
            || dacl_present == 0
            || dacl.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        let h = file.as_raw_handle() as HANDLE;
        // SAFETY: `h` has `WRITE_DAC` and `dacl` lives through the call.
        let status = unsafe {
            SetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        drop(sd);
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        if !is_private_handle(&file)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file owner or DACL remains untrusted after ACL repair",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::sddl_is_private;

    const USER: &str = "S-1-5-21-100-200-300-1001";

    #[test]
    fn sddl_accepts_owner_system_and_admins_only() {
        assert!(sddl_is_private(
            &format!("O:{USER}D:P(A;;FA;;;{USER})(A;;FA;;;SY)(A;;FA;;;BA)"),
            USER
        ));
        assert!(sddl_is_private(
            &format!("D:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;FA;;;{USER})"),
            USER
        ));
        // Built-in Administrator (RID 500) is serialized as `LA` by Windows SDDL.
        let admin_500 = "S-1-5-21-100-200-300-500";
        assert!(sddl_is_private(
            "O:LAD:P(A;;FA;;;LA)(A;;FA;;;SY)(A;;FA;;;BA)",
            admin_500
        ));
        // Non-500 users must NOT accept `LA`.
        assert!(!sddl_is_private(
            "O:LAD:P(A;;FA;;;LA)(A;;FA;;;SY)(A;;FA;;;BA)",
            USER
        ));
        // Explicit deny ACEs do not weaken privacy.
        assert!(sddl_is_private(
            &format!("O:{USER}D:P(D;;FA;;;WD)(A;;FA;;;{USER})"),
            USER
        ));
        // Untrusted owner must be rejected even if DACL looks private.
        assert!(!sddl_is_private(
            &format!("O:S-1-5-21-100-200-300-1002D:P(A;;FA;;;{USER})"),
            USER
        ));
    }

    #[test]
    fn sddl_rejects_everyone_users_other_accounts_and_null_dacl() {
        // Everyone
        assert!(!sddl_is_private(
            &format!("D:P(A;;FA;;;{USER})(A;;FR;;;WD)"),
            USER
        ));
        // Built-in Users
        assert!(!sddl_is_private(
            &format!("D:AI(A;ID;FA;;;{USER})(A;ID;0x1200a9;;;BU)"),
            USER
        ));
        // Authenticated Users
        assert!(!sddl_is_private(
            &format!("D:P(A;;FA;;;{USER})(A;;FR;;;AU)"),
            USER
        ));
        // Different local user SID
        assert!(!sddl_is_private(
            &format!("D:P(A;;FA;;;{USER})(A;;FR;;;S-1-5-21-100-200-300-1002)"),
            USER
        ));
        // Missing / null / empty DACL
        assert!(!sddl_is_private("D:", USER));
        assert!(!sddl_is_private("D:P", USER));
        assert!(!sddl_is_private("O:SY", USER));
    }

    #[test]
    fn sddl_dir_safety_allows_user_and_readonly_but_rejects_other_writers() {
        use super::sddl_dir_is_safe;
        assert!(sddl_dir_is_safe(
            &format!("O:{USER}D:P(A;;FA;;;{USER})(A;;FA;;;SY)(A;;FA;;;BA)"),
            USER
        ));
        // Read-only Builtin Users is safe for an install dir
        assert!(sddl_dir_is_safe(
            &format!("O:{USER}D:AI(A;;FA;;;{USER})(A;;FRFX;;;BU)"),
            USER
        ));
        // Authenticated Users with Modify/Write (typical under C:\) must be rejected!
        assert!(!sddl_dir_is_safe(
            &format!("O:{USER}D:AI(A;;FA;;;{USER})(A;;0x1301bf;;;AU)"),
            USER
        ));
        assert!(!sddl_dir_is_safe(
            &format!("O:{USER}D:AI(A;;FA;;;{USER})(A;;FW;;;WD)"),
            USER
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_create_and_verify_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.toml");
        {
            use std::io::Write;
            let mut file = super::create_private_new(&path).unwrap();
            file.write_all(b"tmdb = 'test'\n").unwrap();
        }
        assert!(super::is_private_file(&path).unwrap());
        super::make_private_file(&path).unwrap();
        assert!(super::is_private_file(&path).unwrap());
    }
}
