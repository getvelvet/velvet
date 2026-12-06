//! Authenticated on-disk cache of precompiled (`.cwasm`) plugin artifacts.
//!
//! A precompiled artifact is native code: loading one that somebody else
//! wrote is arbitrary code execution inside the brain, and Wasmtime only
//! checks an artifact's header, never its machine code. So the cache trusts
//! nothing it finds on disk until it has authenticated it:
//!
//! - **Key.** An artifact is filed under the SHA-256 of a domain-separated
//!   preimage: the cache schema, the component's own SHA-256, the Wasmtime
//!   version, the target triple, the host's engine configuration flags, and
//!   Wasmtime's precompile-compatibility hash. Anything that changes the
//!   machine code a component compiles to changes the key.
//! - **Envelope.** The file is `magic | version | key | payload length |
//!   payload | HMAC-SHA256`. The MAC covers everything before it and is keyed
//!   by a random per-install key kept beside the artifacts, so an artifact
//!   cannot be forged, altered, or filed under another component's key by
//!   anyone who cannot read that key.
//! - **Loading.** On Unix the file is opened with `O_NOFOLLOW` and then
//!   judged through that one descriptor: a regular file, owned by this user,
//!   mode `0600`, exactly one link. It is read once into memory, the MAC is
//!   checked in constant time, and the caller deserializes that same buffer.
//!   The path is never opened a second time.
//! - **Writing.** A `0600` temporary file is created exclusively, synced, and
//!   renamed into place.
//! - **Collection.** Every load holds a shared lock on the cache; collection
//!   needs the exclusive lock and is skipped when it cannot get it at once.
//!   It never removes an artifact the current load uses or a temporary file
//!   that could still be being written, and keeps a bounded number of
//!   recently used older artifacts so an upgrade can be rolled back without
//!   recompiling.
//!
//! The per-install key shares the cache directory with the artifacts, so this
//! does not defend against a process that already runs as the brain's user and
//! can read it. It does defend against artifacts restored from elsewhere,
//! files planted through a write-only primitive, corruption, and a cache
//! directory whose permissions were loosened.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use ring::hmac;
use sha2::{Digest, Sha256};

/// Extension of precompiled native artifacts in the plugin cache dir.
pub(crate) const CWASM_EXT: &str = "cwasm";
const KEY_FILE: &str = "hmac.key";
const LOCK_FILE: &str = "cache.lock";
const TMP_MARKER: &str = ".tmp-";
/// Bumped whenever the key preimage or the envelope layout changes.
const KEY_SCHEMA: &[u8] = b"velvet.cwasm.key.v1";
const MAGIC: &[u8; 8] = b"VLVTCWSM";
const ENVELOPE_VERSION: u32 = 1;
const HEADER_LEN: usize = MAGIC.len() + 4 + 32 + 8;
const MAC_LEN: usize = 32;
const MAC_KEY_LEN: usize = 32;
/// Largest artifact file the cache will read or write (4 parallel loads <= 256 MiB).
const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum time to wait for the cache lock before falling back to in-memory compile.
const LOCK_WAIT_BUDGET: Duration = Duration::from_secs(2);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(5);
/// Artifacts kept that the current load does not use (most recent first).
const MAX_IDLE_ARTIFACTS: usize = crate::MAX_PLUGINS;
/// Bytes of artifacts the current load does not use.
const MAX_IDLE_BYTES: u64 = 256 * 1024 * 1024;
/// A temporary file younger than this may belong to a writer on a filesystem
/// whose locks cannot be trusted, and is left alone.
const TMP_GRACE: Duration = Duration::from_secs(10 * 60);
/// A hit refreshes an artifact's access time at most this often.
const RECENCY_GRANULARITY: Duration = Duration::from_secs(60 * 60);

/// Everything about the engine that decides what a component compiles to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EngineIdentity {
    pub wasmtime_version: String,
    pub target: String,
    /// The host's own engine configuration, spelled out.
    pub flags: String,
    /// SHA-256 over Wasmtime's precompile-compatibility hash.
    pub compat: [u8; 32],
}

impl EngineIdentity {
    pub(crate) fn of(engine: &wasmtime::Engine, flags: String) -> Self {
        Self {
            wasmtime_version: env!("VELVET_WASMTIME_VERSION").to_owned(),
            target: env!("VELVET_TARGET_TRIPLE").to_owned(),
            flags,
            compat: compat_digest(engine),
        }
    }

    /// The cache key of the component whose bytes hash to `wasm_sha256`.
    pub(crate) fn artifact_key(&self, wasm_sha256: &[u8; 32]) -> [u8; 32] {
        derive_key(KEY_SCHEMA, wasm_sha256, self)
    }
}

/// Feeds a [`std::hash::Hash`] value into SHA-256 instead of a 64-bit hasher.
struct Sha256Sink(Sha256);

impl std::hash::Hasher for Sha256Sink {
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    fn finish(&self) -> u64 {
        0
    }
}

fn compat_digest(engine: &wasmtime::Engine) -> [u8; 32] {
    use std::hash::Hash;
    let mut sink = Sha256Sink(Sha256::new());
    engine.precompile_compatibility_hash().hash(&mut sink);
    sink.0.finalize().into()
}

fn derive_key(schema: &[u8], wasm_sha256: &[u8; 32], identity: &EngineIdentity) -> [u8; 32] {
    // Every field is length-prefixed, so no two field lists share a preimage.
    let mut hasher = Sha256::new();
    for field in [
        schema,
        wasm_sha256.as_slice(),
        identity.wasmtime_version.as_bytes(),
        identity.target.as_bytes(),
        identity.flags.as_bytes(),
        identity.compat.as_slice(),
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    hasher.finalize().into()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn artifact_name(key: &[u8; 32]) -> String {
    format!("{}.{CWASM_EXT}", hex(key))
}

/// The key an artifact file name stands for, if it is one of ours.
fn key_of_name(name: &str) -> Option<[u8; 32]> {
    let stem = name.strip_suffix(CWASM_EXT)?.strip_suffix('.')?;
    if stem.len() != 64 || !stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut key = [0u8; 32];
    for (slot, pair) in key.iter_mut().zip(stem.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(key)
}

/// Whether the cache may write: the brain's own host does, inspection
/// (`doctor`, offline installs) only reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    ReadWrite,
    ReadOnly,
}

/// Why a file found under an artifact's name was not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reject {
    /// A symlink, directory, device, or anything else that is not a plain file.
    NotRegularFile,
    /// Owned by another user.
    Owner,
    /// Readable or writable by group or others.
    Mode,
    /// More than one hard link.
    Links,
    /// Too short or too long to be an artifact.
    Size,
    /// Not this envelope layout.
    Format,
    /// The MAC does not match: altered, or written under another install key.
    Mac,
    /// A valid artifact for a different key (a renamed or swapped file).
    Key,
    /// The file could not be read.
    Io,
}

pub(crate) enum Lookup {
    /// The authenticated file contents; see [`payload`].
    Hit(Vec<u8>),
    Miss,
    Rejected(Reject),
}

/// The precompiled artifact inside an authenticated envelope.
pub(crate) fn payload(envelope: &[u8]) -> &[u8] {
    &envelope[HEADER_LEN..envelope.len() - MAC_LEN]
}

/// One load's handle on the cache directory. Holds a shared lock and, on Unix,
/// an open directory descriptor (`O_DIRECTORY | O_NOFOLLOW`) so every lock,
/// key, artifact, and GC operation stays pinned to the verified directory.
pub(crate) struct ArtifactCache {
    dir: PathBuf,
    dir_handle: private::DirHandle,
    access: Access,
    mac_key: hmac::Key,
    lock: File,
}

impl ArtifactCache {
    /// Open (and with [`Access::ReadWrite`], create) the cache in `dir`.
    /// Fails when the directory or its key cannot be trusted; the caller then
    /// compiles in memory.
    pub(crate) fn open(dir: &Path, access: Access) -> Result<Self> {
        if access == Access::ReadWrite && fs::symlink_metadata(dir).is_err() {
            fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let dir_handle = private::open_secure_dir(dir, access)
            .with_context(|| format!("plugin cache directory {}", dir.display()))?;

        let lock = private::open_lock_at(&dir_handle, LOCK_FILE, access)
            .context("open plugin cache lock")?;
        acquire_shared_lock(&lock).context("lock plugin cache")?;
        let secret = match read_mac_key(&dir_handle) {
            Ok(secret) => secret,
            Err(reason) if access == Access::ReadOnly => {
                bail!("plugin cache key unusable ({reason:?})")
            }
            Err(_) => {
                // Only one process creates the key; the others wait and read it.
                lock.unlock().context("unlock plugin cache")?;
                acquire_exclusive_lock(&lock).context("lock plugin cache for key creation")?;
                let secret = match read_mac_key(&dir_handle) {
                    Ok(secret) => secret,
                    Err(reason) => {
                        tracing::info!(reason = ?reason, "creating plugin cache key");
                        create_mac_key(&dir_handle).context("create plugin cache key")?
                    }
                };
                lock.unlock().context("unlock plugin cache")?;
                acquire_shared_lock(&lock).context("lock plugin cache")?;
                secret
            }
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            dir_handle,
            access,
            mac_key: hmac::Key::new(hmac::HMAC_SHA256, &secret),
            lock,
        })
    }

    pub(crate) fn writable(&self) -> bool {
        self.access == Access::ReadWrite
    }

    pub(crate) fn path_for(&self, key: &[u8; 32]) -> PathBuf {
        self.dir.join(artifact_name(key))
    }

    /// Read and authenticate the artifact filed under `key`.
    pub(crate) fn load(&self, key: &[u8; 32]) -> Lookup {
        let name = artifact_name(key);
        let (mut file, len) = match private::open_private_at(
            &self.dir_handle,
            &name,
            HEADER_LEN as u64 + MAC_LEN as u64,
            MAX_ARTIFACT_BYTES,
        ) {
            Ok(Some(opened)) => opened,
            Ok(None) => return Lookup::Miss,
            Err(reason) => return Lookup::Rejected(reason),
        };
        // Validate the fixed header BEFORE allocating the body buffer so a
        // corrupt or forged file cannot reserve tens of MiB before failing.
        let mut header = [0u8; HEADER_LEN];
        if file.read_exact(&mut header).is_err() {
            return Lookup::Rejected(Reject::Io);
        }
        let expected_payload = match validate_header(&header, key, len) {
            Ok(n) => n,
            Err(reason) => return Lookup::Rejected(reason),
        };
        let total = len as usize;
        let mut envelope = Vec::new();
        if envelope.try_reserve_exact(total).is_err() {
            return Lookup::Rejected(Reject::Io);
        }
        envelope.extend_from_slice(&header);
        let remaining = expected_payload + MAC_LEN;
        if (&file)
            .take((remaining + 1) as u64)
            .read_to_end(&mut envelope)
            .is_err()
        {
            return Lookup::Rejected(Reject::Io);
        }
        if envelope.len() != total {
            return Lookup::Rejected(Reject::Size);
        }
        if let Err(reason) = self.authenticate(&envelope, key) {
            return Lookup::Rejected(reason);
        }
        if self.writable() {
            note_use(&file);
        }
        Lookup::Hit(envelope)
    }

    fn authenticate(&self, envelope: &[u8], key: &[u8; 32]) -> Result<(), Reject> {
        if envelope.len() < HEADER_LEN + MAC_LEN || envelope.len() as u64 > MAX_ARTIFACT_BYTES {
            return Err(Reject::Size);
        }
        let (signed, mac) = envelope.split_at(envelope.len() - MAC_LEN);
        // Constant-time; nothing in the payload is interpreted before this passes.
        hmac::verify(&self.mac_key, signed, mac).map_err(|_| Reject::Mac)?;
        validate_header(&signed[..HEADER_LEN], key, envelope.len() as u64)?;
        Ok(())
    }

    /// File `artifact` under `key`, replacing whatever is there.
    pub(crate) fn store(&self, key: &[u8; 32], artifact: &[u8]) -> Result<()> {
        if !self.writable() {
            bail!("plugin cache is read-only");
        }
        let total_len = (HEADER_LEN as u64)
            .saturating_add(artifact.len() as u64)
            .saturating_add(MAC_LEN as u64);
        if total_len > MAX_ARTIFACT_BYTES {
            bail!(
                "precompiled artifact exceeds cache limit ({total_len} > {MAX_ARTIFACT_BYTES} bytes)"
            );
        }
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|e| anyhow::anyhow!("system randomness unavailable: {e}"))?;
        let final_name = artifact_name(key);
        let tmp_name = format!("{}{TMP_MARKER}{}", hex(key), hex(&nonce));
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
        header.extend_from_slice(key);
        header.extend_from_slice(&(artifact.len() as u64).to_le_bytes());
        let mut mac = hmac::Context::with_key(&self.mac_key);
        mac.update(&header);
        mac.update(artifact);
        let mac = mac.sign();

        let mut file = private::create_private_new_at(&self.dir_handle, &tmp_name)
            .with_context(|| format!("create {}", self.dir.join(&tmp_name).display()))?;
        let result = (|| -> io::Result<()> {
            file.write_all(&header)?;
            file.write_all(artifact)?;
            file.write_all(mac.as_ref())?;
            file.sync_all()?;
            drop(file);
            private::rename_at(&self.dir_handle, &tmp_name, &final_name)
        })();
        if result.is_err() {
            let _ = private::unlink_at(&self.dir_handle, &tmp_name);
        }
        result.with_context(|| format!("write {}", self.dir.join(&final_name).display()))
    }

    /// Remove the file under `key` (used only in tests; live reloads replace
    /// rejected artifacts atomically via `store` without unlinking by name).
    #[cfg(test)]
    pub(crate) fn discard(&self, key: &[u8; 32]) {
        if self.writable() {
            let _ = private::unlink_at(&self.dir_handle, &artifact_name(key));
        }
    }

    /// Bound the cache: keep every artifact in `live`, the most recently used
    /// idle ones up to [`MAX_IDLE_ARTIFACTS`] / [`MAX_IDLE_BYTES`], and
    /// temporary files that may still be being written. Does nothing unless
    /// this is the only load using the cache right now.
    pub(crate) fn collect_garbage(self, live: &HashSet<[u8; 32]>) {
        if !self.writable() {
            return;
        }
        // Trade the shared lock for the exclusive one; another load in
        // progress (in any process) keeps it and this collection is skipped.
        if self.lock.unlock().is_err() || self.lock.try_lock().is_err() {
            return;
        }
        let Ok(names) = private::list_dir_entries(&self.dir_handle, &self.dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut idle: Vec<(SystemTime, u64, String)> = Vec::new();
        for name in names {
            let Ok(meta) = private::lstat_at(&self.dir_handle, &name) else {
                continue;
            };
            if name.contains(TMP_MARKER) {
                let age = meta
                    .modified
                    .and_then(|at| now.duration_since(at).ok());
                if age.is_some_and(|age| age >= TMP_GRACE) {
                    let _ = private::unlink_at(&self.dir_handle, &name);
                }
                continue;
            }
            if !name.ends_with(&format!(".{CWASM_EXT}")) {
                continue;
            }
            match key_of_name(&name) {
                Some(key) if live.contains(&key) => {}
                Some(_) => {
                    let used = [meta.accessed, meta.modified].into_iter().flatten().max();
                    idle.push((used.unwrap_or(SystemTime::UNIX_EPOCH), meta.len, name));
                }
                // Not a name this cache writes (e.g. an older cache layout).
                None => {
                    let _ = private::unlink_at(&self.dir_handle, &name);
                }
            }
        }
        idle.sort_by_key(|(used, _, _)| std::cmp::Reverse(*used));
        let mut kept_bytes = 0u64;
        for (index, (_, len, name)) in idle.iter().enumerate() {
            kept_bytes = kept_bytes.saturating_add(*len);
            if index >= MAX_IDLE_ARTIFACTS || kept_bytes > MAX_IDLE_BYTES {
                let _ = private::unlink_at(&self.dir_handle, name);
            }
        }
    }
}

fn validate_header(header: &[u8], key: &[u8; 32], file_len: u64) -> Result<usize, Reject> {
    if header.len() != HEADER_LEN {
        return Err(Reject::Size);
    }
    let (magic, rest) = header.split_at(MAGIC.len());
    let (version, rest) = rest.split_at(4);
    let (stored_key, payload_len_bytes) = rest.split_at(32);
    if magic != MAGIC || version != ENVELOPE_VERSION.to_le_bytes() {
        return Err(Reject::Format);
    }
    if stored_key != key {
        return Err(Reject::Key);
    }
    let payload_len = u64::from_le_bytes(
        payload_len_bytes
            .try_into()
            .map_err(|_| Reject::Format)?,
    );
    let expected_total = payload_len
        .checked_add((HEADER_LEN + MAC_LEN) as u64)
        .ok_or(Reject::Size)?;
    if expected_total != file_len || expected_total > MAX_ARTIFACT_BYTES {
        return Err(Reject::Size);
    }
    usize::try_from(payload_len).map_err(|_| Reject::Size)
}

fn acquire_shared_lock(file: &File) -> io::Result<()> {
    let deadline = Instant::now() + LOCK_WAIT_BUDGET;
    loop {
        match file.try_lock_shared() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(LOCK_POLL_INTERVAL);
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for shared plugin cache lock",
                ));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

fn acquire_exclusive_lock(file: &File) -> io::Result<()> {
    let deadline = Instant::now() + LOCK_WAIT_BUDGET;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(LOCK_POLL_INTERVAL);
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for exclusive plugin cache lock",
                ));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// Mark an artifact as recently used (its access time; the modification time
/// keeps saying when it was built). Best effort.
fn note_use(file: &File) {
    let stale = file
        .metadata()
        .ok()
        .and_then(|meta| meta.accessed().ok())
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .is_none_or(|age| age >= RECENCY_GRANULARITY);
    if stale {
        let _ = file.set_times(fs::FileTimes::new().set_accessed(SystemTime::now()));
    }
}

fn read_mac_key(dir: &private::DirHandle) -> Result<[u8; MAC_KEY_LEN], Reject> {
    let (mut file, _) =
        private::open_private_at(dir, KEY_FILE, MAC_KEY_LEN as u64, MAC_KEY_LEN as u64)?
            .ok_or(Reject::Io)?;
    let mut secret = [0u8; MAC_KEY_LEN];
    file.read_exact(&mut secret).map_err(|_| Reject::Io)?;
    Ok(secret)
}

/// Replace whatever is at `KEY_FILE` with a fresh random key. The caller holds
/// the exclusive cache lock.
fn create_mac_key(dir: &private::DirHandle) -> Result<[u8; MAC_KEY_LEN]> {
    let mut secret = [0u8; MAC_KEY_LEN];
    getrandom::fill(&mut secret)
        .map_err(|e| anyhow::anyhow!("system randomness unavailable: {e}"))?;
    match private::unlink_at(dir, KEY_FILE) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("remove unusable key"),
    }
    let mut file = private::create_private_new_at(dir, KEY_FILE)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(&secret)?;
        file.sync_all()
    })();
    if let Err(err) = write_res {
        let _ = private::unlink_at(dir, KEY_FILE);
        return Err(err.into());
    }
    Ok(secret)
}

/// Owner-only files and directories.
///
/// On Unix, the cache directory is opened once with `O_DIRECTORY | O_NOFOLLOW`
/// and every lock, key, artifact, and GC operation runs descriptor-relative
/// (`openat`/`renameat`/`unlinkat`/`fstatat`). On macOS, any extended ACL on
/// the directory, key, or artifact causes fail-closed rejection so inherited
/// ACL grants cannot undermine `0700`/`0600` checks. On non-Unix platforms
/// (Windows), on-disk AOT reuse fails closed until owner/DACL verification is
/// wired and tested natively, while in-process hot-install memoization remains
/// active.
mod private {
    use super::*;

    pub(super) struct EntryMeta {
        pub len: u64,
        pub accessed: Option<SystemTime>,
        pub modified: Option<SystemTime>,
    }

    #[cfg(unix)]
    pub(super) struct DirHandle {
        fd: File,
    }

    #[cfg(not(unix))]
    pub(super) struct DirHandle;

    #[cfg(target_os = "macos")]
    fn has_extended_acl(fd: std::os::unix::io::RawFd) -> io::Result<bool> {
        const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
        unsafe extern "C" {
            fn acl_get_fd_np(fd: libc::c_int, ty: libc::c_int) -> *mut libc::c_void;
            fn acl_free(obj_p: *mut libc::c_void) -> libc::c_int;
        }
        // SAFETY: `fd` is a valid open descriptor owned by the caller.
        let acl = unsafe { acl_get_fd_np(fd, ACL_TYPE_EXTENDED) };
        if acl.is_null() {
            let err = io::Error::last_os_error();
            // ENOENT means no extended ACL is attached to this object.
            if err.raw_os_error() == Some(libc::ENOENT) {
                return Ok(false);
            }
            return Err(err);
        }
        // SAFETY: `acl` was returned non-null by `acl_get_fd_np`.
        unsafe {
            acl_free(acl);
        }
        Ok(true)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn has_extended_acl(_fd: std::os::unix::io::RawFd) -> io::Result<bool> {
        Ok(false)
    }

    #[cfg(unix)]
    fn c_name(name: &str) -> io::Result<std::ffi::CString> {
        std::ffi::CString::new(name).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid path component")
        })
    }

    #[cfg(unix)]
    pub(super) fn open_secure_dir(dir: &Path, access: Access) -> Result<DirHandle> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let cpath = CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| anyhow::anyhow!("cache directory path contains NUL"))?;
        // Open without following symlinks BEFORE any chmod or inspection.
        // SAFETY: `cpath` is a NUL-terminated path string.
        let raw_fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: `raw_fd` is a freshly opened owned file descriptor.
        let fd = unsafe { File::from_raw_fd(raw_fd) };
        let meta = fd.metadata()?;
        if !meta.is_dir() {
            bail!("not a directory");
        }
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            bail!("owned by another user");
        }
        if has_extended_acl(fd.as_raw_fd()).context("check directory ACL")? {
            bail!("extended ACL present on cache directory");
        }
        if meta.mode() & 0o077 != 0 {
            if access == Access::ReadWrite {
                // SAFETY: `fd` is a verified owner-owned non-symlink directory descriptor.
                if unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) } != 0 {
                    return Err(io::Error::last_os_error()).context("restrict to owner");
                }
                let updated = fd.metadata()?;
                if updated.mode() & 0o077 != 0 {
                    bail!(
                        "accessible to other users after chmod (mode {:o})",
                        updated.mode() & 0o7777
                    );
                }
            } else {
                bail!(
                    "accessible to other users (mode {:o})",
                    meta.mode() & 0o7777
                );
            }
        }
        Ok(DirHandle { fd })
    }

    #[cfg(not(unix))]
    pub(super) fn open_secure_dir(_dir: &Path, _access: Access) -> Result<DirHandle> {
        bail!(
            "on-disk precompiled plugin cache requires verified owner-only filesystem ACLs; using in-memory compilation"
        )
    }

    #[cfg(unix)]
    pub(super) fn open_lock_at(dir: &DirHandle, name: &str, access: Access) -> io::Result<File> {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let cname = c_name(name)?;
        let flags = if access == Access::ReadWrite {
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC
        } else {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC
        };
        // SAFETY: `dir.fd` is a valid directory fd and `cname` is NUL-terminated.
        let raw_fd = unsafe { libc::openat(dir.fd.as_raw_fd(), cname.as_ptr(), flags, 0o600) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_fd` is a freshly opened owned file descriptor.
        let file = unsafe { File::from_raw_fd(raw_fd) };
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "plugin cache lock is not a regular file",
            ));
        }
        // SAFETY: `geteuid` has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "plugin cache lock has unexpected owner or link count",
            ));
        }
        if access == Access::ReadWrite && (meta.mode() & 0o7777) != 0o600 {
            // SAFETY: verified owner-owned regular file fd.
            if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(file)
    }

    #[cfg(not(unix))]
    pub(super) fn open_lock_at(_dir: &DirHandle, _name: &str, _access: Access) -> io::Result<File> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
    }

    /// Create a new owner-only file inside `dir`; fails if anything already has the name.
    #[cfg(unix)]
    pub(super) fn create_private_new_at(dir: &DirHandle, name: &str) -> io::Result<File> {
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let cname = c_name(name)?;
        let flags = libc::O_WRONLY
            | libc::O_CREAT
            | libc::O_EXCL
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC;
        // SAFETY: `dir.fd` is a valid directory fd and `cname` is NUL-terminated.
        let raw_fd = unsafe { libc::openat(dir.fd.as_raw_fd(), cname.as_ptr(), flags, 0o600) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_fd` is a freshly opened owned file descriptor.
        let file = unsafe { File::from_raw_fd(raw_fd) };
        // The umask can only have removed bits; make the mode exact.
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            let err = io::Error::last_os_error();
            let _ = unlink_at(dir, name);
            return Err(err);
        }
        match has_extended_acl(file.as_raw_fd()) {
            Ok(false) => Ok(file),
            Ok(true) => {
                let _ = unlink_at(dir, name);
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "newly created private cache file inherited an extended ACL",
                ))
            }
            Err(err) => {
                let _ = unlink_at(dir, name);
                Err(err)
            }
        }
    }

    #[cfg(not(unix))]
    pub(super) fn create_private_new_at(_dir: &DirHandle, _name: &str) -> io::Result<File> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
    }

    /// Open `name` inside `dir` for reading without following a symlink and judge
    /// it through the open descriptor. `Ok(None)` means nothing has that name.
    #[cfg(unix)]
    pub(super) fn open_private_at(
        dir: &DirHandle,
        name: &str,
        min_len: u64,
        max_len: u64,
    ) -> Result<Option<(File, u64)>, Reject> {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let cname = c_name(name).map_err(|_| Reject::Io)?;
        // `O_NONBLOCK`: a planted FIFO must not hang the open.
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        // SAFETY: `dir.fd` is a valid directory fd and `cname` is NUL-terminated.
        let raw_fd = unsafe { libc::openat(dir.fd.as_raw_fd(), cname.as_ptr(), flags) };
        if raw_fd < 0 {
            let err = io::Error::last_os_error();
            return match err.kind() {
                io::ErrorKind::NotFound => Ok(None),
                _ if err.raw_os_error() == Some(libc::ELOOP) => Err(Reject::NotRegularFile),
                _ => Err(Reject::Io),
            };
        }
        // SAFETY: `raw_fd` is a freshly opened owned file descriptor.
        let file = unsafe { File::from_raw_fd(raw_fd) };
        let meta = file.metadata().map_err(|_| Reject::Io)?;
        if !meta.file_type().is_file() {
            return Err(Reject::NotRegularFile);
        }
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(Reject::Owner);
        }
        if meta.mode() & 0o7777 != 0o600 {
            return Err(Reject::Mode);
        }
        if has_extended_acl(file.as_raw_fd()).unwrap_or(true) {
            return Err(Reject::Mode);
        }
        if meta.nlink() != 1 {
            return Err(Reject::Links);
        }
        if meta.len() < min_len || meta.len() > max_len {
            return Err(Reject::Size);
        }
        Ok(Some((file, meta.len())))
    }

    #[cfg(not(unix))]
    pub(super) fn open_private_at(
        _dir: &DirHandle,
        _name: &str,
        _min_len: u64,
        _max_len: u64,
    ) -> Result<Option<(File, u64)>, Reject> {
        Err(Reject::Io)
    }

    #[cfg(unix)]
    pub(super) fn rename_at(dir: &DirHandle, from: &str, to: &str) -> io::Result<()> {
        use std::os::unix::io::AsRawFd;
        let cfrom = c_name(from)?;
        let cto = c_name(to)?;
        // SAFETY: `dir.fd` is a valid directory fd and both strings are NUL-terminated.
        let rc = unsafe {
            libc::renameat(
                dir.fd.as_raw_fd(),
                cfrom.as_ptr(),
                dir.fd.as_raw_fd(),
                cto.as_ptr(),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(not(unix))]
    pub(super) fn rename_at(_dir: &DirHandle, _from: &str, _to: &str) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
    }

    #[cfg(unix)]
    pub(super) fn unlink_at(dir: &DirHandle, name: &str) -> io::Result<()> {
        use std::os::unix::io::AsRawFd;
        let cname = c_name(name)?;
        // SAFETY: `dir.fd` is a valid directory fd and `cname` is NUL-terminated.
        let rc = unsafe { libc::unlinkat(dir.fd.as_raw_fd(), cname.as_ptr(), 0) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(not(unix))]
    pub(super) fn unlink_at(_dir: &DirHandle, _name: &str) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
    }

    #[cfg(unix)]
    pub(super) fn lstat_at(dir: &DirHandle, name: &str) -> io::Result<EntryMeta> {
        use std::os::unix::io::AsRawFd;
        let cname = c_name(name)?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `dir.fd` is a valid directory fd, `cname` is NUL-terminated, `st` is valid.
        let rc = unsafe {
            libc::fstatat(
                dir.fd.as_raw_fd(),
                cname.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let to_time = |secs: i64, nanos: i64| -> Option<SystemTime> {
            if secs < 0 {
                return None;
            }
            SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs as u64, nanos.clamp(0, 999_999_999) as u32))
        };
        Ok(EntryMeta {
            len: st.st_size.max(0) as u64,
            accessed: to_time(st.st_atime as i64, st.st_atime_nsec as i64),
            modified: to_time(st.st_mtime as i64, st.st_mtime_nsec as i64),
        })
    }

    #[cfg(not(unix))]
    pub(super) fn lstat_at(_dir: &DirHandle, _name: &str) -> io::Result<EntryMeta> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
    }

    #[cfg(unix)]
    pub(super) fn list_dir_entries(dir: &DirHandle, _path: &Path) -> io::Result<Vec<String>> {
        use std::ffi::CStr;
        use std::os::unix::io::AsRawFd;
        // Duplicate the verified directory fd so `fdopendir` owns its own fd
        // and `closedir` does not close `dir.fd`.
        // SAFETY: `dir.fd` is a valid directory fd.
        let dup_fd = unsafe { libc::fcntl(dir.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // Reset offset in case this descriptor was read before.
        unsafe {
            libc::lseek(dup_fd, 0, libc::SEEK_SET);
        }
        // SAFETY: `dup_fd` is a valid owned directory fd; `fdopendir` takes ownership on success.
        let dp = unsafe { libc::fdopendir(dup_fd) };
        if dp.is_null() {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(dup_fd);
            }
            return Err(err);
        }
        let mut names = Vec::new();
        loop {
            // SAFETY: `dp` is an open DIR* owned by this function.
            let ent = unsafe { libc::readdir(dp) };
            if ent.is_null() {
                break;
            }
            // SAFETY: `d_name` is a NUL-terminated C string inside `dirent`.
            let cstr = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            if let Ok(s) = cstr.to_str()
                && s != "."
                && s != ".."
            {
                names.push(s.to_owned());
            }
        }
        // SAFETY: `dp` is valid and closed exactly once.
        unsafe {
            libc::closedir(dp);
        }
        Ok(names)
    }

    #[cfg(not(unix))]
    pub(super) fn list_dir_entries(_dir: &DirHandle, _path: &Path) -> io::Result<Vec<String>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "velvet-artifact-cache-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key(n: u8) -> [u8; 32] {
        [n; 32]
    }

    fn open(dir: &TempDir) -> ArtifactCache {
        ArtifactCache::open(&dir.0, Access::ReadWrite).unwrap()
    }

    fn rejected(cache: &ArtifactCache, key: &[u8; 32]) -> Reject {
        match cache.load(key) {
            Lookup::Rejected(reason) => reason,
            Lookup::Hit(_) => panic!("artifact was accepted"),
            Lookup::Miss => panic!("artifact is missing"),
        }
    }

    fn identity() -> EngineIdentity {
        EngineIdentity {
            wasmtime_version: "51.0.0".into(),
            target: "x86_64-unknown-linux-gnu".into(),
            flags: "pooling=1".into(),
            compat: [7; 32],
        }
    }

    #[test]
    fn an_artifact_round_trips_and_a_missing_one_is_a_miss() {
        let dir = TempDir::new("roundtrip");
        let cache = open(&dir);
        assert!(matches!(cache.load(&key(1)), Lookup::Miss));
        cache.store(&key(1), b"native code").unwrap();
        match cache.load(&key(1)) {
            Lookup::Hit(envelope) => assert_eq!(payload(&envelope), b"native code"),
            _ => panic!("stored artifact did not load"),
        }
        // A later session (another boot) reads the same key and artifact.
        drop(cache);
        assert!(matches!(open(&dir).load(&key(1)), Lookup::Hit(_)));
    }

    #[test]
    fn every_flipped_byte_and_every_length_change_is_rejected() {
        let dir = TempDir::new("tamper");
        let cache = open(&dir);
        cache
            .store(&key(1), b"native code that must not change")
            .unwrap();
        let path = cache.path_for(&key(1));
        let pristine = fs::read(&path).unwrap();
        // In place, so the inode, mode and link count stay acceptable.
        let rewrite = |bytes: &[u8]| {
            OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap()
                .write_all(bytes)
                .unwrap()
        };
        for offset in 0..pristine.len() {
            let mut bytes = pristine.clone();
            bytes[offset] ^= 0x01;
            rewrite(&bytes);
            let reason = rejected(&cache, &key(1));
            assert!(
                matches!(
                    reason,
                    Reject::Mac | Reject::Format | Reject::Key | Reject::Size
                ),
                "flip at byte {offset}: unexpected {reason:?}"
            );
        }
        rewrite(&pristine[..pristine.len() - 1]);
        assert_eq!(rejected(&cache, &key(1)), Reject::Size);
        let mut longer = pristine.clone();
        longer.push(0);
        rewrite(&longer);
        assert_eq!(rejected(&cache, &key(1)), Reject::Size);
        rewrite(b"short");
        assert_eq!(rejected(&cache, &key(1)), Reject::Size);
        rewrite(&pristine);
        assert!(matches!(cache.load(&key(1)), Lookup::Hit(_)));
    }

    #[test]
    fn an_artifact_filed_under_another_key_is_rejected() {
        let dir = TempDir::new("swap");
        let cache = open(&dir);
        cache.store(&key(1), b"component one").unwrap();
        fs::rename(cache.path_for(&key(1)), cache.path_for(&key(2))).unwrap();
        assert_eq!(rejected(&cache, &key(2)), Reject::Key);
    }

    #[test]
    fn an_artifact_from_another_install_is_rejected() {
        let (ours, theirs) = (TempDir::new("ours"), TempDir::new("theirs"));
        let (cache, other) = (open(&ours), open(&theirs));
        other.store(&key(1), b"built elsewhere").unwrap();
        fs::rename(other.path_for(&key(1)), cache.path_for(&key(1))).unwrap();
        assert_eq!(rejected(&cache, &key(1)), Reject::Mac);
    }

    #[test]
    fn the_key_covers_everything_that_changes_the_machine_code() {
        let base = identity();
        let wasm = [9u8; 32];
        let original = base.artifact_key(&wasm);
        assert_eq!(
            original,
            identity().artifact_key(&wasm),
            "the key is deterministic"
        );
        let mut variants = vec![
            base.artifact_key(&[8u8; 32]),
            derive_key(b"velvet.cwasm.key.v2", &wasm, &base),
            EngineIdentity {
                wasmtime_version: "51.0.1".into(),
                ..base.clone()
            }
            .artifact_key(&wasm),
            EngineIdentity {
                target: "aarch64-unknown-linux-gnu".into(),
                ..base.clone()
            }
            .artifact_key(&wasm),
            EngineIdentity {
                flags: "pooling=0".into(),
                ..base.clone()
            }
            .artifact_key(&wasm),
            EngineIdentity {
                compat: [6; 32],
                ..base.clone()
            }
            .artifact_key(&wasm),
            // Bytes moved between neighbouring fields are a different key.
            EngineIdentity {
                wasmtime_version: "51.0.0x".into(),
                target: "86_64-unknown-linux-gnu".into(),
                ..base.clone()
            }
            .artifact_key(&wasm),
        ];
        variants.push(original);
        let distinct: HashSet<[u8; 32]> = variants.iter().copied().collect();
        assert_eq!(
            distinct.len(),
            variants.len(),
            "every drifted field yields its own key"
        );
    }

    #[test]
    fn the_compatibility_hash_is_stable_for_one_engine_configuration() {
        let config = || {
            let mut config = wasmtime::Config::new();
            config.wasm_component_model(true);
            config
        };
        let a = compat_digest(&wasmtime::Engine::new(&config()).unwrap());
        let b = compat_digest(&wasmtime::Engine::new(&config()).unwrap());
        assert_eq!(a, b);
        let mut other = config();
        other.epoch_interruption(true);
        assert_ne!(a, compat_digest(&wasmtime::Engine::new(&other).unwrap()));
    }

    #[test]
    fn a_read_only_cache_never_writes_and_needs_an_existing_key() {
        let dir = TempDir::new("readonly");
        assert!(
            ArtifactCache::open(&dir.0, Access::ReadOnly).is_err(),
            "no directory"
        );
        fs::create_dir_all(&dir.0).unwrap();
        assert!(
            ArtifactCache::open(&dir.0, Access::ReadOnly).is_err(),
            "no key"
        );
        assert!(!dir.0.join(KEY_FILE).exists() && !dir.0.join(LOCK_FILE).exists());

        open(&dir).store(&key(1), b"artifact").unwrap();
        let reader = ArtifactCache::open(&dir.0, Access::ReadOnly).unwrap();
        assert!(matches!(reader.load(&key(1)), Lookup::Hit(_)));
        assert!(reader.store(&key(2), b"nope").is_err());
        reader.discard(&key(1));
        assert!(
            reader.path_for(&key(1)).exists(),
            "a reader removes nothing"
        );
        reader.collect_garbage(&HashSet::new());
        assert!(dir.0.join(artifact_name(&key(1))).exists());
    }

    fn age(path: &Path, by: Duration) {
        let then = SystemTime::now() - by;
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(fs::FileTimes::new().set_accessed(then).set_modified(then))
            .unwrap();
    }

    #[test]
    fn collection_keeps_live_artifacts_recent_idle_ones_and_fresh_temp_files() {
        let dir = TempDir::new("gc");
        let cache = open(&dir);
        // More live artifacts than the idle bound: all must survive.
        let live: HashSet<[u8; 32]> = (0..MAX_IDLE_ARTIFACTS as u8 + 4).map(key).collect();
        for key in &live {
            cache.store(key, b"live").unwrap();
            age(&cache.path_for(key), Duration::from_secs(90 * 24 * 3600));
        }
        // Idle artifacts, oldest first: only the newest MAX_IDLE_ARTIFACTS stay.
        let idle: Vec<[u8; 32]> = (0..MAX_IDLE_ARTIFACTS as u8 + 3)
            .map(|n| key(100 + n))
            .collect();
        for (rank, key) in idle.iter().enumerate() {
            cache.store(key, b"idle").unwrap();
            age(
                &cache.path_for(key),
                Duration::from_secs(3600 * (idle.len() - rank) as u64),
            );
        }
        let fresh_tmp = dir.0.join(format!("{}{TMP_MARKER}1-1", hex(&key(200))));
        let stale_tmp = dir.0.join(format!("{}{TMP_MARKER}1-2", hex(&key(201))));
        fs::write(&fresh_tmp, b"being written").unwrap();
        fs::write(&stale_tmp, b"abandoned").unwrap();
        age(&stale_tmp, TMP_GRACE + Duration::from_secs(60));
        let legacy = dir.0.join("deadbeef-0000.cwasm");
        fs::write(&legacy, b"old layout").unwrap();
        let unrelated = dir.0.join("notes.txt");
        fs::write(&unrelated, b"not ours").unwrap();

        let paths = |keys: &[[u8; 32]]| -> Vec<PathBuf> {
            keys.iter()
                .map(|key| dir.0.join(artifact_name(key)))
                .collect()
        };
        cache.collect_garbage(&live);

        let live_keys: Vec<[u8; 32]> = live.iter().copied().collect();
        assert!(
            paths(&live_keys).iter().all(|path| path.exists()),
            "live artifacts are never collected"
        );
        let idle_paths = paths(&idle);
        assert!(
            idle_paths[..3].iter().all(|path| !path.exists()),
            "the least recently used idle artifacts go"
        );
        assert!(
            idle_paths[3..].iter().all(|path| path.exists()),
            "recent idle artifacts stay"
        );
        assert!(
            fresh_tmp.exists(),
            "a temporary file that may still be written stays"
        );
        assert!(!stale_tmp.exists(), "an abandoned temporary file goes");
        assert!(!legacy.exists(), "artifacts of an older cache layout go");
        assert!(
            unrelated.exists() && dir.0.join(KEY_FILE).exists() && dir.0.join(LOCK_FILE).exists()
        );
    }

    #[test]
    fn collection_is_skipped_while_another_load_uses_the_cache() {
        let dir = TempDir::new("gc-busy");
        let cache = open(&dir);
        cache.store(&key(1), b"idle").unwrap();
        fs::write(dir.0.join("deadbeef-0000.cwasm"), b"old layout").unwrap();
        let other_load = open(&dir);
        cache.collect_garbage(&HashSet::new());
        assert!(
            dir.0.join("deadbeef-0000.cwasm").exists(),
            "nothing is removed under another load"
        );
        other_load.collect_garbage(&HashSet::new());
        assert!(!dir.0.join("deadbeef-0000.cwasm").exists());
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn mode(path: &Path) -> u32 {
            fs::metadata(path).unwrap().permissions().mode() & 0o7777
        }

        #[test]
        fn the_cache_and_everything_it_writes_is_owner_only() {
            let dir = TempDir::new("modes");
            fs::create_dir_all(&dir.0).unwrap();
            fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).unwrap();
            let cache = open(&dir);
            cache.store(&key(1), b"artifact").unwrap();
            assert_eq!(mode(&dir.0), 0o700);
            assert_eq!(mode(&cache.path_for(&key(1))), 0o600);
            assert_eq!(mode(&dir.0.join(KEY_FILE)), 0o600);
            assert_eq!(mode(&dir.0.join(LOCK_FILE)), 0o600);
        }

        #[test]
        fn a_loosened_linked_or_symlinked_artifact_is_rejected() {
            let dir = TempDir::new("perms");
            let cache = open(&dir);
            cache.store(&key(1), b"artifact").unwrap();
            let path = cache.path_for(&key(1));

            for loose in [0o644, 0o660, 0o604, 0o700, 0o400] {
                fs::set_permissions(&path, fs::Permissions::from_mode(loose)).unwrap();
                assert_eq!(rejected(&cache, &key(1)), Reject::Mode, "mode {loose:o}");
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(matches!(cache.load(&key(1)), Lookup::Hit(_)));

            let twin = dir.0.join("twin");
            fs::hard_link(&path, &twin).unwrap();
            assert_eq!(rejected(&cache, &key(1)), Reject::Links);
            fs::remove_file(&twin).unwrap();

            // A valid artifact reached through a symlink is still refused.
            let elsewhere = dir.0.join("elsewhere");
            fs::rename(&path, &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
            assert_eq!(rejected(&cache, &key(1)), Reject::NotRegularFile);
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            assert_eq!(rejected(&cache, &key(1)), Reject::NotRegularFile);
        }

        #[test]
        fn an_untrustworthy_key_is_replaced_and_its_artifacts_stop_loading() {
            let dir = TempDir::new("key");
            let cache = open(&dir);
            cache.store(&key(1), b"artifact").unwrap();
            drop(cache);
            let key_path = dir.0.join(KEY_FILE);
            let original = fs::read(&key_path).unwrap();

            // Readable by others: no longer a secret.
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(
                ArtifactCache::open(&dir.0, Access::ReadOnly).is_err(),
                "a reader refuses it"
            );
            let cache = open(&dir);
            assert_eq!(mode(&key_path), 0o600);
            assert_ne!(
                fs::read(&key_path).unwrap(),
                original,
                "a fresh key is generated"
            );
            assert_eq!(
                rejected(&cache, &key(1)),
                Reject::Mac,
                "artifacts under the old key are refused"
            );
            drop(cache);

            // A symlinked key is replaced by a real file, and its target is untouched.
            let planted = dir.0.join("planted");
            fs::write(&planted, [0x41u8; MAC_KEY_LEN]).unwrap();
            fs::set_permissions(&planted, fs::Permissions::from_mode(0o600)).unwrap();
            fs::remove_file(&key_path).unwrap();
            std::os::unix::fs::symlink(&planted, &key_path).unwrap();
            drop(open(&dir));
            assert!(fs::symlink_metadata(&key_path).unwrap().is_file());
            assert_ne!(fs::read(&key_path).unwrap(), [0x41u8; MAC_KEY_LEN]);
            assert_eq!(fs::read(&planted).unwrap(), [0x41u8; MAC_KEY_LEN]);
        }

        #[test]
        fn a_directory_other_users_can_reach_is_refused_by_readers_and_fixed_by_the_owner() {
            let dir = TempDir::new("dir");
            drop(open(&dir));
            fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(ArtifactCache::open(&dir.0, Access::ReadOnly).is_err());
            assert_eq!(mode(&dir.0), 0o755, "a reader changes nothing");
            drop(open(&dir));
            assert_eq!(mode(&dir.0), 0o700);
        }

        #[test]
        fn a_symlink_cache_dir_is_rejected_without_changing_its_targets_mode() {
            let target = TempDir::new("symlink-target");
            fs::create_dir_all(&target.0).unwrap();
            fs::set_permissions(&target.0, fs::Permissions::from_mode(0o755)).unwrap();
            let link = TempDir::new("symlink-link");
            std::os::unix::fs::symlink(&target.0, &link.0).unwrap();

            assert!(ArtifactCache::open(&link.0, Access::ReadWrite).is_err());
            assert_eq!(
                mode(&target.0),
                0o755,
                "symlink target permissions must never be modified"
            );
            assert!(ArtifactCache::open(&link.0, Access::ReadOnly).is_err());
            let _ = fs::remove_file(&link.0);
        }
    }
}
