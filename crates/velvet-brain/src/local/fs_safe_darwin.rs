//! Darwin-native TOCTOU-free filesystem helpers for local media libraries.
//!
//! macOS has neither Linux's `O_PATH` nor `/proc/self/fd`. Equivalent safety is
//! achieved by:
//! 1. Classifying entries with `fstatat(AT_SYMLINK_NOFOLLOW)` before opening.
//! 2. Opening only directories (`O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`) and
//!    non-dataless regular files (`O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC | O_NOCTTY`).
//! 3. Verifying `(st_dev, st_ino)` and file type on the opened descriptor before
//!    returning it (and rejecting cross-UID hardlinks).
//! 4. Enumerating directories via `openat(dir, ".", DIR)` + `fdopendir` + `readdir`
//!    so every directory walk stays anchored to the opened vnode.
//! 5. Validating both lexical root rules (case-insensitive, SSV symlink rewrite,
//!    user temp dir carve-out) and runtime `(st_dev, st_ino)` ancestor chains.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use icu_normalizer::ComposingNormalizerBorrowed;

use super::fs_safe::{DIR, identity, openat};

const FILE: i32 =
    libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NOCTTY;

/// macOS `UF_DATALESS` / `SF_DATALESS` flag (`0x40000000`) indicating an iCloud
/// or File Provider evicted stub whose open would trigger network hydration.
const SF_DATALESS: u32 = 0x4000_0000;

/// `_CS_DARWIN_USER_TEMP_DIR` from `<unistd.h>`.
const CS_DARWIN_USER_TEMP_DIR: libc::c_int = 65_537;

/// `_PC_CASE_SENSITIVE` from `<unistd.h>`.
const PC_CASE_SENSITIVE: libc::c_int = 11;

fn stat_at(dir: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: dir fd is valid, name is NUL-terminated, st is writable for libc::stat.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded and initialized st.
    Ok(unsafe { st.assume_init() })
}

fn identity_raw(st: &libc::stat) -> (i64, i64) {
    // Match std's MetadataExt::dev()/ino() conversion bit-for-bit.
    (st.st_dev as u64 as i64, st.st_ino as i64)
}

/// Rewrite macOS Signed System Volume fixed root symlinks (`/var`, `/tmp`, `/etc`)
/// lexically to `/private/<x>` only when the first component is exact lowercase.
/// Any other spelling (e.g. `/VAR`) is left untouched so `O_NOFOLLOW` rejects it.
pub fn rewrite_ssv_prefix(path: &Path) -> PathBuf {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return path.to_path_buf();
    }
    let Some(first) = components.next() else {
        return path.to_path_buf();
    };
    if let Component::Normal(name) = first
        && matches!(name.as_bytes(), b"var" | b"tmp" | b"etc")
    {
        let mut out = PathBuf::from("/private");
        out.push(name);
        out.extend(components);
        return out;
    }
    path.to_path_buf()
}

/// Current user's per-UID Darwin temp dir (`confstr(_CS_DARWIN_USER_TEMP_DIR)`),
/// falling back to `std::env::temp_dir()`, with SSV prefix normalized.
/// Used as a safe carve-out inside `/private/var/folders/...` (mode 0700, user-owned).
pub fn user_temp_dir() -> Option<PathBuf> {
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: buf is valid writable memory of length buf.len().
    let len = unsafe {
        libc::confstr(
            CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
        )
    };
    let raw = if len > 1 && len <= buf.len() {
        let bytes = &buf[..len - 1];
        PathBuf::from(OsStr::from_bytes(bytes))
    } else {
        std::env::temp_dir()
    };
    let normalized: PathBuf = rewrite_ssv_prefix(&raw).components().collect();
    normalized.is_absolute().then_some(normalized)
}

struct ProtectedIdentities {
    subtree: Vec<(i64, i64)>,
    exact: Vec<(i64, i64)>,
    carve_out: Option<(i64, i64)>,
}

impl ProtectedIdentities {
    fn load() -> Self {
        let stat_id = |p: &Path| -> Option<(i64, i64)> {
            let rewritten = rewrite_ssv_prefix(p);
            std::fs::metadata(rewritten).ok().map(|m| identity(&m))
        };
        let mut subtree_paths: Vec<PathBuf> = [
            "/System",
            "/Library",
            "/Applications",
            "/private",
            "/usr",
            "/bin",
            "/sbin",
            "/cores",
            "/opt",
            "/dev",
            "/Network",
            "/net",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        let mut exact_paths: Vec<PathBuf> = ["/", "/Volumes", "/Users", "/home"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            exact_paths.push(home.clone());
            for sub in ["Library", ".ssh", ".gnupg", ".config"] {
                subtree_paths.push(home.join(sub));
            }
        }
        let mut subtree = Vec::new();
        for p in &subtree_paths {
            if let Some(id) = stat_id(p)
                && !subtree.contains(&id)
            {
                subtree.push(id);
            }
        }
        let mut exact = Vec::new();
        for p in &exact_paths {
            if let Some(id) = stat_id(p)
                && !exact.contains(&id)
            {
                exact.push(id);
            }
        }
        let carve_out = user_temp_dir().and_then(|p| stat_id(&p));
        if let Some(id) = carve_out
            && !exact.contains(&id)
        {
            exact.push(id);
        }
        Self {
            subtree,
            exact,
            carve_out,
        }
    }

    fn check(&self, chain: &[(i64, i64)]) -> io::Result<()> {
        let Some(leaf) = chain.last() else {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "protected system root",
            ));
        };
        let mut inside_protected = false;
        for id in chain {
            if self.subtree.contains(id) {
                inside_protected = true;
            }
            if self.carve_out == Some(*id) {
                inside_protected = false;
            }
        }
        if inside_protected || self.exact.contains(leaf) {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "protected system root",
            ));
        }
        Ok(())
    }
}

fn protected_identities() -> &'static ProtectedIdentities {
    static PROTECTED: OnceLock<ProtectedIdentities> = OnceLock::new();
    PROTECTED.get_or_init(ProtectedIdentities::load)
}

pub fn open_absolute_dir(path: &Path) -> io::Result<File> {
    let rewritten = rewrite_ssv_prefix(path);
    let relative = rewritten
        .strip_prefix("/")
        .map_err(|_| ErrorKind::InvalidInput)?;
    let mut dir = File::open("/")?;
    let mut chain = vec![identity(&dir.metadata()?)];
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(ErrorKind::InvalidInput.into());
        };
        if is_autofs(&dir) {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "automount root is not permitted",
            ));
        }
        // On Darwin, openat(..., O_DIRECTORY | O_NOFOLLOW) on a symlink can return
        // ENOTDIR instead of ELOOP. Classify symlinks via fstatat(AT_SYMLINK_NOFOLLOW)
        // so callers consistently distinguish symlink escapes from non-directories.
        let c_name = CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput)?;
        let st = stat_at(&dir, &c_name)?;
        if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        dir = openat(&dir, name, DIR)?;
        chain.push(identity(&dir.metadata()?));
    }
    if is_autofs(&dir) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "automount root is not permitted",
        ));
    }
    protected_identities().check(&chain)?;
    Ok(dir)
}

/// For removable libraries configured under `/Volumes/<Name>...`, ensure the
/// opened root sits on a mounted volume rather than a stale empty directory on
/// the boot volume (which macOS creates/leaves behind when a volume remounts at
/// `/Volumes/<Name> 1`).
pub fn verify_removable_mount(path: &Path, root: &File) -> io::Result<()> {
    let mut comps = path.components();
    if comps.next() != Some(Component::RootDir) {
        return Ok(());
    }
    let Some(Component::Normal(first)) = comps.next() else {
        return Ok(());
    };
    if !first.as_encoded_bytes().eq_ignore_ascii_case(b"volumes") {
        return Ok(());
    }
    let Ok(volumes_meta) = std::fs::metadata("/Volumes") else {
        return Ok(());
    };
    let root_meta = root.metadata()?;
    if root_meta.dev() == volumes_meta.dev() {
        let hint = detect_numbered_remount(path)
            .map(|alt| format!(" (volume appears mounted at {})", alt.display()))
            .unwrap_or_default();
        return Err(io::Error::new(
            ErrorKind::NotFound,
            format!(
                "removable volume is not mounted at {}{hint}",
                path.display()
            ),
        ));
    }
    Ok(())
}

/// If a drive configured at `/Volumes/MediaDrive/...` remounted at
/// `/Volumes/MediaDrive 1`, return that mounted volume path for diagnostics.
pub fn detect_numbered_remount(path: &Path) -> Option<PathBuf> {
    let mut comps = path.components();
    if comps.next() != Some(Component::RootDir) {
        return None;
    }
    let Component::Normal(first) = comps.next()? else {
        return None;
    };
    if !first.as_encoded_bytes().eq_ignore_ascii_case(b"volumes") {
        return None;
    }
    let Component::Normal(vol_name) = comps.next()? else {
        return None;
    };
    let expected = format!("/Volumes/{}", vol_name.to_str()?);
    let prefix = format!("{expected} ");

    // Use thread-safe `getfsstat` with caller-owned storage instead of `getmntinfo`,
    // which returns a shared process-global buffer.
    // SAFETY: null pointer queries the current number of mounted filesystems.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return None;
    }
    let mut cap = (count as usize).saturating_add(8);
    let mut buf: Vec<MaybeUninit<libc::statfs>> = Vec::with_capacity(cap);
    // Retry once if new mounts appeared between count query and fetch.
    let mut filled = 0usize;
    for _ in 0..2 {
        buf.resize_with(cap, MaybeUninit::uninit);
        let Ok(buf_bytes) = i32::try_from(cap.saturating_mul(std::mem::size_of::<libc::statfs>()))
        else {
            return None;
        };
        // SAFETY: buf has room for `cap` statfs structs (`buf_bytes` bytes).
        let n = unsafe { libc::getfsstat(buf.as_mut_ptr().cast(), buf_bytes, libc::MNT_NOWAIT) };
        if n <= 0 {
            return None;
        }
        filled = n as usize;
        if filled < cap {
            break;
        }
        cap = filled.saturating_add(16);
    }
    for slot in &buf[..filled.min(buf.len())] {
        // SAFETY: getfsstat initialized the first `filled` elements.
        let entry = unsafe { slot.assume_init_ref() };
        // SAFETY: f_mntonname is a NUL-terminated fixed-size C char array.
        let mnt = unsafe { CStr::from_ptr(entry.f_mntonname.as_ptr()) };
        let Ok(mnt_str) = mnt.to_str() else {
            continue;
        };
        if let Some(suffix) = mnt_str.strip_prefix(&prefix)
            && !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(PathBuf::from(mnt_str));
        }
    }
    None
}

pub fn inspect(dir: &File, name: &OsStr) -> io::Result<File> {
    let c_name = CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput)?;
    let st = stat_at(dir, &c_name)?;
    let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
    let is_reg = (st.st_mode & libc::S_IFMT) == libc::S_IFREG;
    let flags = if is_dir {
        DIR
    } else if is_reg {
        if (st.st_flags & SF_DATALESS) != 0 {
            // Do not trigger iCloud/File Provider hydration; return a retriable error
            // (not Unsupported) so the scanner preserves any previously indexed row.
            return Err(io::Error::new(
                ErrorKind::ResourceBusy,
                "skipping dataless cloud-evicted file",
            ));
        }
        FILE
    } else {
        // Symlinks, FIFOs, sockets, and char/block devices are ignored without opening them.
        return Err(ErrorKind::Unsupported.into());
    };
    let file = openat(dir, name, flags)?;
    let meta = file.metadata()?;
    if identity(&meta) != identity_raw(&st) || meta.is_dir() != is_dir || meta.is_file() != is_reg {
        return Err(io::Error::other("entry changed during inspection"));
    }
    Ok(file)
}

pub fn read_regular(pin: &File) -> io::Result<File> {
    if !pin.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let file = pin.try_clone()?;
    let fd = file.as_raw_fd();
    // SAFETY: fcntl(F_GETFL/F_SETFL) on our owned valid regular-file descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if (flags & libc::O_NONBLOCK) != 0 {
        let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(file)
}

struct DirGuard(*mut libc::DIR);

impl Drop for DirGuard {
    fn drop(&mut self) {
        // SAFETY: self.0 was returned by fdopendir and has not been closed.
        unsafe {
            libc::closedir(self.0);
        }
    }
}

pub fn read_names(dir: &File) -> io::Result<Vec<io::Result<OsString>>> {
    // Opening "." relative to `dir` creates a fresh open file description at offset 0
    // on the same vnode without touching any pathname or `/dev/fd`.
    let fresh = openat(dir, OsStr::new("."), DIR)?;
    if identity(&fresh.metadata()?) != identity(&dir.metadata()?) {
        return Err(io::Error::other("directory changed during enumeration"));
    }
    // SAFETY: fdopendir takes ownership of the descriptor on success.
    let raw_fd = fresh.into_raw_fd();
    let dirp = unsafe { libc::fdopendir(raw_fd) };
    if dirp.is_null() {
        let err = io::Error::last_os_error();
        // SAFETY: fdopendir failed, so we still own raw_fd and must close it.
        unsafe {
            libc::close(raw_fd);
        }
        return Err(err);
    }
    let _guard = DirGuard(dirp);
    let mut out = Vec::new();
    loop {
        // SAFETY: thread-local errno pointer on Darwin.
        unsafe {
            *libc::__error() = 0;
        }
        // SAFETY: dirp is a live DIR* exclusively owned by this function.
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(0) {
                out.push(Err(err));
            }
            break;
        }
        // SAFETY: use `&raw const` so we never form a Rust reference to the full
        // fixed-size `d_name` array on a packed Darwin dirent record.
        let name_ptr = unsafe { (&raw const (*ent).d_name).cast::<libc::c_char>() };
        // SAFETY: `d_name` is NUL-terminated within the valid dirent record.
        let name = unsafe { CStr::from_ptr(name_ptr) }.to_bytes();
        if name != b"." && name != b".." {
            out.push(Ok(OsString::from_vec(name.to_vec())));
        }
    }
    Ok(out)
}

/// Returns whether the filesystem hosting `root` is case-sensitive.
/// Conservative default is `true` if `fpathconf` fails.
pub fn is_case_sensitive(root: &File) -> bool {
    // SAFETY: root is an open valid file descriptor.
    let val = unsafe { libc::fpathconf(root.as_raw_fd(), PC_CASE_SENSITIVE) };
    val != 0
}

fn statfs(file: &File) -> io::Result<libc::statfs> {
    let mut buf = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: file is a valid descriptor and buf is writable.
    if unsafe { libc::fstatfs(file.as_raw_fd(), buf.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatfs succeeded.
    Ok(unsafe { buf.assume_init() })
}

/// Returns `false` for filesystems with synthetic/reusable inodes (FAT/exFAT/NTFS/WebDAV/SMB)
/// so rename reconciliation also requires matching content hashes.
pub fn stable_inodes(root: &File) -> bool {
    let Ok(st) = statfs(root) else {
        return true;
    };
    // SAFETY: f_fstypename is a NUL-terminated fixed-size char array.
    let fstype = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) }
        .to_string_lossy()
        .to_ascii_lowercase();
    !matches!(
        fstype.as_str(),
        "msdos" | "exfat" | "ntfs" | "webdav" | "smbfs"
    )
}

/// Returns `true` when the open descriptor resides on macOS `autofs` (which can
/// trigger arbitrary NFS/SMB automounts on traversal).
pub fn is_autofs(file: &File) -> bool {
    let Ok(st) = statfs(file) else {
        return false;
    };
    // SAFETY: f_fstypename is a NUL-terminated fixed-size char array.
    let fstype = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) }
        .to_string_lossy()
        .to_ascii_lowercase();
    fstype == "autofs"
}

/// Returns `true` for non-local filesystems (`MNT_LOCAL == 0`, e.g. SMB/NFS/WebDAV)
/// where directory mtime caches cannot be trusted across scans.
pub fn is_network_fs(root: &File) -> bool {
    let Ok(st) = statfs(root) else {
        return false;
    };
    (st.f_flags & (libc::MNT_LOCAL as u32)) == 0
}

/// NFC normalization for display/matcher strings so NFD combining marks from HFS+/APFS
/// do not split words or diverge from UTF-8 NFC metadata.
pub fn normalize_display_text(text: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(text)
        .into_owned()
}

/// Normalized comparison key for sidecar longest-stem attachment on macOS.
pub fn stem_match_key(stem: &str, case_sensitive: bool) -> String {
    let nfc = ComposingNormalizerBorrowed::new_nfc().normalize(stem);
    if case_sensitive {
        nfc.into_owned()
    } else {
        nfc.to_lowercase()
    }
}

/// Lowercased NFC path key for case-insensitive overlap detection on macOS.
pub fn overlap_key(path: &Path) -> Vec<String> {
    let norm = ComposingNormalizerBorrowed::new_nfc();
    rewrite_ssv_prefix(path)
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(norm.normalize(&s.to_string_lossy()).to_lowercase()),
            _ => None,
        })
        .collect()
}

pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    let a = overlap_key(a);
    let b = overlap_key(b);
    a.starts_with(&b) || b.starts_with(&a)
}

fn path_starts_with_ci(path: &Path, prefix: &Path) -> bool {
    let p_parts = overlap_key(path);
    let pref_parts = overlap_key(prefix);
    p_parts.starts_with(&pref_parts)
}

fn path_eq_ci(a: &Path, b: &Path) -> bool {
    overlap_key(a) == overlap_key(b)
}

/// macOS-specific lexical root validation (runs alongside shared checks in `validate_libraries`).
pub fn is_protected_root(
    path: &Path,
    home: Option<&Path>,
    canonical_home: Option<&Path>,
    protected: &[PathBuf],
) -> bool {
    let rewritten: PathBuf = rewrite_ssv_prefix(path).components().collect();
    if rewritten == Path::new("/") {
        return true;
    }

    // Reject leading dot-prefixed virtual namespaces like `/.vol/...`, `/.nofollow/...`, `/.resolve/...`.
    if let Some(Component::Normal(first)) = rewritten.components().nth(1)
        && first.as_bytes().starts_with(b".")
    {
        return true;
    }

    // Reject exact-only roots (children allowed).
    for exact in ["/", "/Volumes", "/Users", "/home"] {
        if path_eq_ci(&rewritten, Path::new(exact)) {
            return true;
        }
    }
    if let Some(home) = home
        && path_eq_ci(&rewritten, home)
    {
        return true;
    }
    if let Some(home) = canonical_home
        && path_eq_ci(&rewritten, home)
    {
        return true;
    }

    // Reject sensitive components anywhere in the path (case-insensitive on macOS).
    for part in rewritten.components() {
        if let Component::Normal(name) = part
            && let Some(name) = name.to_str()
        {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                ".ssh"
                    | ".gnupg"
                    | ".config"
                    | "backups.backupdb"
                    | ".timemachine"
                    | "com.apple.timemachine.localsnapshots"
            ) {
                return true;
            }
        }
    }

    // Reject `$HOME/Library` subtree (Keychains, Mail, Messages, CloudStorage, Mobile Documents).
    if let Some(home) = home
        && path_starts_with_ci(&rewritten, &home.join("Library"))
    {
        return true;
    }
    if let Some(home) = canonical_home
        && path_starts_with_ci(&rewritten, &home.join("Library"))
    {
        return true;
    }

    // Reject overlap with app-owned protected paths (data_dir, config_dir, secrets_path).
    if protected.iter().any(|p| paths_overlap(p, &rewritten)) {
        return true;
    }

    // Allow the current user's own Darwin temp directory subtree (mode 0700, used by tests).
    let in_user_temp = user_temp_dir()
        .as_deref()
        .is_some_and(|tmp| path_starts_with_ci(&rewritten, tmp) && !path_eq_ci(&rewritten, tmp));

    // Reject macOS + Linux system and automount subtrees (case-insensitive).
    let system_subtrees = [
        "/System",
        "/Library",
        "/Applications",
        "/private",
        "/Network",
        "/net",
        "/root",
        "/boot",
        "/etc",
        "/proc",
        "/sys",
        "/dev",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib32",
        "/lib64",
        "/var",
        "/tmp",
        "/cores",
        "/opt",
    ];
    if !in_user_temp
        && system_subtrees
            .iter()
            .any(|p| path_starts_with_ci(&rewritten, Path::new(p)))
    {
        return true;
    }

    // Preserve `/run` rule (allow `/run/media/...` only).
    if path_starts_with_ci(&rewritten, Path::new("/run"))
        && !path_starts_with_ci(&rewritten, Path::new("/run/media"))
    {
        return true;
    }

    // Reject explicit non-canonical `/VAR`, `/TMP`, `/ETC` case tricks (not rewritten by SSV).
    if let Some(Component::Normal(first)) = path.components().nth(1) {
        let b = first.as_bytes();
        if (b.eq_ignore_ascii_case(b"var") && b != b"var")
            || (b.eq_ignore_ascii_case(b"tmp") && b != b"tmp")
            || (b.eq_ignore_ascii_case(b"etc") && b != b"etc")
        {
            return true;
        }
    }

    false
}
