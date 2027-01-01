//! Resolve filesystem names from directory descriptors, and read only pinned regular inodes.

use sha2::{Digest, Sha256};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileExt, MetadataExt},
};
use std::path::{Component, Path, PathBuf};
use velvet_db::local::FileRevision;

use super::LocalLibraryConfig;
#[cfg(target_os = "macos")]
use super::fs_safe_darwin as darwin;

pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));
pub const MIN_VIDEO: i64 = 1024 * 1024;
pub const MAX_SIDECAR: i64 = 16 * 1024 * 1024;
pub(super) const DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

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

pub fn identity(meta: &Metadata) -> (i64, i64) {
    (meta.dev() as i64, meta.ino() as i64)
}

pub fn revision(meta: &Metadata) -> FileRevision {
    let (dev, ino) = identity(meta);
    FileRevision {
        dev,
        ino,
        size_bytes: i64::try_from(meta.len()).unwrap_or(i64::MAX),
        mtime_ns: meta
            .mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec()),
    }
}

pub fn stat(file: &File) -> io::Result<Stat> {
    let meta = file.metadata()?;
    let (dev, ino) = identity(&meta);
    let kind = if meta.is_dir() {
        EntryKind::Dir
    } else if meta.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    };
    Ok(Stat {
        kind,
        dev,
        ino,
        size_bytes: i64::try_from(meta.len()).unwrap_or(i64::MAX),
        mtime_ns: meta
            .mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec()),
        ctime_ns: meta
            .ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.ctime_nsec()),
    })
}

pub fn dir_cache_reliable(root: &File) -> bool {
    !is_network_fs(root)
}

pub fn read_exact_at(file: &File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, offset)?;
    Ok(bytes)
}

pub fn db_rel_path(path: &Path) -> Option<String> {
    path.to_str().map(str::to_owned)
}

pub(super) fn openat(dir: &File, name: &OsStr, flags: i32) -> io::Result<File> {
    let name = CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput)?;
    // SAFETY: the descriptor and NUL-terminated name live through the call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn descend(mut dir: File, path: &Path) -> io::Result<File> {
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(ErrorKind::InvalidInput.into());
        };
        dir = openat(&dir, name, DIR)?;
    }
    Ok(dir)
}

#[cfg(target_os = "linux")]
fn is_disallowed_linux_fs(file: &File) -> bool {
    let mut st = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: file is an open valid descriptor and st is writable.
    if unsafe { libc::fstatfs(file.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: fstatfs succeeded.
    let st = unsafe { st.assume_init() };
    let magic = st.f_type as u64;
    matches!(
        magic,
        0x9fa0 // PROC_SUPER_MAGIC
            | 0x6265_6572 // SYSFS_MAGIC
            | 0x0187 // AUTOFS_SUPER_MAGIC
            | 0x1cd1 // DEVPTS_SUPER_MAGIC
            | 0x0027_e0eb // CGROUP_SUPER_MAGIC
            | 0x6367_7270 // CGROUP2_SUPER_MAGIC
            | 0x6462_6720 // DEBUGFS_MAGIC
            | 0x7472_6163 // TRACEFS_MAGIC
            | 0x7363_6673 // SECURITYFS_MAGIC
            | 0xcafe_4a11 // BPF_FS_MAGIC
            | 0x6265_6570 // CONFIGFS_MAGIC
            | 0xde5e_81e4 // EFIVARFS_MAGIC
    )
}

#[cfg(not(target_os = "macos"))]
pub fn open_absolute_dir(path: &Path) -> io::Result<File> {
    let relative = path
        .strip_prefix("/")
        .map_err(|_| ErrorKind::InvalidInput)?;
    let mut dir = File::open("/")?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(ErrorKind::InvalidInput.into());
        };
        #[cfg(target_os = "linux")]
        if is_disallowed_linux_fs(&dir) {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "pseudo or automount filesystem is not permitted",
            ));
        }
        // On Linux, openat(..., O_DIRECTORY | O_NOFOLLOW) can return ENOTDIR for a
        // symlink. Classify symlinks with fstatat(AT_SYMLINK_NOFOLLOW) so callers
        // consistently get ELOOP (symlink_refused).
        let c_name = CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput)?;
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: dir fd is valid, c_name is NUL-terminated, st is writable.
        let rc = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fstatat succeeded and initialized st.
        let st = unsafe { st.assume_init() };
        if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        dir = openat(&dir, name, DIR)?;
    }
    #[cfg(target_os = "linux")]
    if is_disallowed_linux_fs(&dir) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "pseudo or automount filesystem is not permitted",
        ));
    }
    Ok(dir)
}

#[cfg(target_os = "macos")]
pub fn open_absolute_dir(path: &Path) -> io::Result<File> {
    darwin::open_absolute_dir(path)
}

/// A directory of Velvet's own, like the one its configuration is in. Links on
/// the way to it are followed, and the rules for library roots don't apply.
pub fn open_trusted_dir(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path)
}

pub fn read_sentinel_stamp(root: &File, sentinel_name: &str) -> io::Result<String> {
    let marker = open_regular_anchored(root, Path::new(sentinel_name))?;
    let before = revision(&marker.metadata()?);
    const MAX_MARKER: u64 = 4096;
    let mut bytes = Vec::new();
    (&marker).take(MAX_MARKER + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MARKER || revision(&marker.metadata()?) != before {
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

pub fn verify_removable_mount(_path: &Path, _root: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        darwin::verify_removable_mount(_path, _root)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}

pub fn open_root(
    cfg: &LocalLibraryConfig,
    _saved: Option<(i64, i64)>,
    _saved_sentinel: Option<&str>,
) -> io::Result<(File, Option<String>)> {
    let root = open_absolute_dir(&cfg.path)?;
    #[cfg(target_os = "macos")]
    if cfg.removable {
        darwin::verify_removable_mount(&cfg.path, &root)?;
    }
    let stamp = cfg
        .sentinel
        .as_deref()
        .map(|name| read_sentinel_stamp(&root, name))
        .transpose()?;
    Ok((root, stamp))
}

pub fn verify_root(
    cfg: &LocalLibraryConfig,
    expected: (i64, i64),
    sentinel: Option<&str>,
) -> io::Result<File> {
    let (root, stamp) = open_root(cfg, Some(expected), sentinel)?;
    if identity(&root.metadata()?) != expected {
        return Err(io::Error::other("library root identity changed"));
    }
    if sentinel.is_some() && stamp.as_deref() != sentinel {
        return Err(io::Error::other("library sentinel changed"));
    }
    Ok(root)
}

pub fn open_dir(parent: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    openat(parent, name, DIR)
}

#[cfg(target_os = "linux")]
pub fn descriptor_path(file: &File) -> std::path::PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}

#[cfg(target_os = "linux")]
pub fn inspect(dir: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    // O_PATH obtains a reference without opening a special file for I/O.
    openat(dir, name, libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
}

#[cfg(target_os = "linux")]
pub fn read_regular(pin: &File) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    let before = pin.metadata()?;
    if !before.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    // Reopen the checked inode through the kernel's descriptor link, never the
    // directory entry again. A replacement FIFO/device cannot win this race.
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(descriptor_path(pin))?;
    let after = opened.metadata()?;
    if !after.is_file() || identity(&before) != identity(&after) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(opened)
}

#[cfg(target_os = "linux")]
pub fn read_names(dir: &File) -> io::Result<Vec<io::Result<OsString>>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(descriptor_path(dir))? {
        names.push(entry.map(|entry| entry.file_name()));
    }
    Ok(names)
}

#[cfg(target_os = "macos")]
pub fn inspect(dir: &File, name: &OsStr) -> io::Result<File> {
    darwin::inspect(dir, name)
}

#[cfg(target_os = "macos")]
pub fn read_regular(pin: &File) -> io::Result<File> {
    darwin::read_regular(pin)
}

#[cfg(target_os = "macos")]
pub fn read_names(dir: &File) -> io::Result<Vec<io::Result<OsString>>> {
    darwin::read_names(dir)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn read_names(_: &File) -> io::Result<Vec<io::Result<OsString>>> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn inspect(_: &File, _: &OsStr) -> io::Result<File> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn read_regular(_: &File) -> io::Result<File> {
    Err(ErrorKind::Unsupported.into())
}

/// Skip macOS/NAS OS metadata litter before inspecting or probing entries.
/// In particular, AppleDouble resource forks (`._Movie.2024.mkv`, `._Movie.2024.srt`)
/// end in media/subtitle extensions and must never be probed or attached as sidecars.
pub fn skip_entry(name: &str) -> bool {
    name.starts_with("._")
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
                | "$RECYCLE.BIN"
                | "System Volume Information"
        )
}

pub fn is_case_sensitive(_root: &File) -> bool {
    #[cfg(target_os = "macos")]
    {
        darwin::is_case_sensitive(_root)
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

pub fn stable_inodes(_root: &File) -> bool {
    #[cfg(target_os = "macos")]
    {
        darwin::stable_inodes(_root)
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

pub fn is_network_fs(_root: &File) -> bool {
    #[cfg(target_os = "macos")]
    {
        darwin::is_network_fs(_root)
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn normalize_display_text(text: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        darwin::normalize_display_text(text)
    }
    #[cfg(not(target_os = "macos"))]
    {
        text.to_owned()
    }
}

pub fn stem_match_key(stem: &str, _case_sensitive: bool) -> String {
    #[cfg(target_os = "macos")]
    {
        darwin::stem_match_key(stem, _case_sensitive)
    }
    #[cfg(not(target_os = "macos"))]
    {
        stem.to_owned()
    }
}

pub fn detect_numbered_remount(_path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        darwin::detect_numbered_remount(_path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn open_regular_anchored(root: &File, relative: &Path) -> io::Result<File> {
    let name = relative.file_name().ok_or(ErrorKind::InvalidInput)?;
    let parent = relative.parent().ok_or(ErrorKind::InvalidInput)?;
    let dir = descend(root.try_clone()?, parent)?;
    let pin = inspect(&dir, name)?;
    read_regular(&pin)
}
