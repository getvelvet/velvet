//! Resolve filesystem names from directory descriptors, and read only pinned regular inodes.

use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Component, Path};
use velvet_db::local::FileRevision;

use super::LocalLibraryConfig;

pub const MIN_VIDEO: i64 = 1024 * 1024;
pub const MAX_SIDECAR: i64 = 16 * 1024 * 1024;
const DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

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

fn openat(dir: &File, name: &std::ffi::OsStr, flags: i32) -> io::Result<File> {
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

pub fn open_absolute_dir(path: &Path) -> io::Result<File> {
    let relative = path
        .strip_prefix("/")
        .map_err(|_| ErrorKind::InvalidInput)?;
    descend(File::open("/")?, relative)
}

pub fn open_root(cfg: &LocalLibraryConfig) -> io::Result<(File, Option<String>)> {
    let root = open_absolute_dir(&cfg.path)?;
    let stamp = cfg
        .sentinel
        .as_deref()
        .map(|name| {
            let marker = open_regular_anchored(&root, Path::new(name))?;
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
            Ok(format!("{name}:{digest}"))
        })
        .transpose()?;
    Ok((root, stamp))
}

pub fn verify_root(
    cfg: &LocalLibraryConfig,
    expected: (i64, i64),
    sentinel: Option<&str>,
) -> io::Result<File> {
    let (root, stamp) = open_root(cfg)?;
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

#[cfg(not(target_os = "linux"))]
pub fn descriptor_path(_: &File) -> std::path::PathBuf {
    unreachable!("enabled local roots are validated as Linux-only")
}

#[cfg(not(target_os = "linux"))]
pub fn inspect(_: &File, _: &std::ffi::OsStr) -> io::Result<File> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
pub fn read_regular(_: &File) -> io::Result<File> {
    Err(ErrorKind::Unsupported.into())
}

pub fn open_regular_anchored(root: &File, relative: &Path) -> io::Result<File> {
    let name = relative.file_name().ok_or(ErrorKind::InvalidInput)?;
    let parent = relative.parent().ok_or(ErrorKind::InvalidInput)?;
    let dir = descend(root.try_clone()?, parent)?;
    let pin = inspect(&dir, name)?;
    read_regular(&pin)
}
