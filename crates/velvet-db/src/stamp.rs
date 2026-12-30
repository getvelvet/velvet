//! The database header read straight from the files, and the locks that this
//! has to leave alone.
//!
//! [`crate::VelvetDb::open`] needs the schema epoch before it lets SQLite open
//! the database read-write, because that alone creates the `-wal`, `-shm` and
//! `.lock` files. [`OpenDatabases::header`] writes, locks and creates nothing.
//!
//! The main file is not enough. After a crash, and in every database that
//! Turso wrote, the current page 1 is usually the last committed one in the
//! WAL, while the header of the main file can be many epochs behind.
//!
//! Reading them has one hazard. POSIX record locks belong to the process, and
//! closing any descriptor of a file drops every lock the process holds on it.
//! SQLite shares and defers its own descriptors for that reason, but it cannot
//! know of ours: a probe would unlock a database that is open here, and another
//! program could then delete its WAL. [`OpenDatabases`] knows which files are
//! open, the main one and the WAL, so that neither is ever read directly.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::{Mutex, MutexGuard, watch};

use crate::works::search::{file_id, file_info};

const DB_HEADER: usize = 100;
const MAGIC: &[u8] = b"SQLite format 3\0";
const USER_VERSION: usize = 60;
const WRITER_VERSION: usize = 96;
const WAL_HEADER: usize = 32;
const FRAME_HEADER: usize = 24;
/// Either WAL magic number, without the bit that names the checksum's byte order.
const WAL_MAGIC: u32 = 0x377f_0682;

/// `sqlite_version_number` that Turso 0.8.x writes into the header.
pub(crate) const TURSO_VERSION: u32 = 3_047_000;

/// How long an open waits for a database that is being closed.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Device and inode, or volume and index on Windows: a file has many names.
type FileId = (u64, u64);

/// Marks a database as open until the last connection to it has closed.
///
/// Every [`crate::sqlite::Connection`] to a file holds one, and lets go of it
/// only after SQLite has closed the files. It also has the exclusive lock on
/// `<database>.lock` that keeps a second `velvet-brain` process away. SQLite's
/// own locks would let one in, and its caches would miss our writes.
pub(crate) struct OpenLease {
    path: PathBuf,
    /// Always `Some` until dropped.
    lock: Option<File>,
    closed: watch::Sender<bool>,
    /// Keeps the inode number of the WAL from being given to another file.
    /// SQLite deletes the WAL before the lease ends, and a new database that
    /// got its number would pass for this one. SQLite never locks the WAL, so
    /// closing this descriptor unlocks nothing. Being a field, it is closed
    /// after `closed` is set. NTFS does not reuse a file index like that.
    #[cfg(unix)]
    wal: std::sync::Mutex<Option<File>>,
}

impl OpenLease {
    /// Lock the database at `path`, a [`resolve`]d one that no lease has yet.
    pub(crate) fn acquire(path: &Path) -> Result<Arc<Self>> {
        let lock_path = crate::append_os_suffix(path, ".lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("failed to open database lock {}", lock_path.display()))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => anyhow::bail!(
                "database {} is already open by another velvet-brain process (lock {} busy)",
                path.display(),
                lock_path.display()
            ),
            Err(TryLockError::Error(err)) => {
                return Err(err).with_context(|| format!("failed to lock {}", lock_path.display()));
            }
        }
        Ok(Arc::new(Self {
            path: path.to_path_buf(),
            lock: Some(lock),
            closed: watch::Sender::new(false),
            #[cfg(unix)]
            wal: std::sync::Mutex::default(),
        }))
    }

    /// The one name that every connection opens the database by.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The WAL in use, which this holds on to. One that was renamed still is
    /// in use; one that was deleted gives way to its successor, if any.
    fn hold_wal(&self) -> Option<FileId> {
        let path = crate::append_os_suffix(&self.path, "-wal");
        #[cfg(unix)]
        {
            let mut held = self.wal.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(id) = held.as_ref().and_then(linked) {
                return Some(id);
            }
            *held = file_id(&path).and_then(|_| File::open(&path).ok());
            if let Some(id) = held.as_ref().and_then(linked) {
                return Some(id);
            }
        }
        file_id(&path)
    }

    /// Whether the WAL in use is no longer where the next connection looks for
    /// it. SQLite would create another there, and use both for one database.
    /// Windows does not let a file be renamed that SQLite has open.
    fn wal_was_moved(&self) -> bool {
        #[cfg(unix)]
        {
            // The name first: a connection that is closing may delete the WAL
            // in between, and one that has no name left was not moved.
            let named = file_id(crate::append_os_suffix(&self.path, "-wal"));
            let held = self.wal.lock().unwrap_or_else(|e| e.into_inner());
            let held = held.as_ref().and_then(linked);
            held.is_some() && held != named
        }
        #[cfg(not(unix))]
        false
    }
}

/// The file behind a descriptor, unless it was deleted.
#[cfg(unix)]
fn linked(file: &File) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;

    let meta = file.metadata().ok()?;
    (meta.nlink() > 0).then(|| (meta.dev(), meta.ino()))
}

impl Drop for OpenLease {
    fn drop(&mut self) {
        // Whoever waits for `closed` takes the lock next. Closing the file is
        // not enough: a child process has a copy until it calls exec, and the
        // lock belongs to all of them.
        if let Some(lock) = self.lock.take() {
            let _ = lock.unlock();
        }
        self.closed.send_replace(true);
    }
}

/// The name SQLite gives the database at `path`. It follows a symlink before
/// it names the WAL, so everything that looks for a sidecar has to as well.
///
/// A symlink that leads nowhere is an error, not a new database: its target
/// can be on a drive that is not mounted, with the latest commits in a WAL
/// next to the symlink. A name that does not exist at all is fine.
pub(crate) fn resolve(path: &Path) -> Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => std::fs::canonicalize(path).with_context(|| {
            format!(
                "refusing to open database {}: it is a symlink, and its target cannot be \
                 reached. Restore the target (is its drive mounted?), or remove the symlink to \
                 start with a new database",
                path.display()
            )
        }),
        Ok(_) => Ok(path.to_path_buf()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

/// Refuse a sidecar that lies next to a symlink instead of the database.
///
/// Turso named the WAL after the path it was given, so a database that was
/// opened through a symlink can have its latest commits, and even a newer
/// schema epoch, in `<symlink>-wal`. SQLite only looks next to `resolved`, and
/// would go on without them. `resolved` is what [`resolve`] made of `supplied`.
pub(crate) fn refuse_stray_sidecars(supplied: &Path, resolved: &Path) -> Result<()> {
    if supplied == resolved {
        return Ok(());
    }
    for suffix in ["-wal", "-shm"] {
        let stray = crate::append_os_suffix(supplied, suffix);
        let expected = crate::append_os_suffix(resolved, suffix);
        // This follows a symlink: one that leads nowhere has no data to lose.
        match std::fs::metadata(&stray) {
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("failed to inspect {}", stray.display()));
            }
        }
        let id = file_id(&stray);
        if id.is_some() && id == file_id(&expected) {
            continue;
        }
        anyhow::bail!(
            "refusing to open database {supplied}: it is a symlink to {resolved}, but {stray} \
             lies next to the symlink. It can hold the latest changes, and SQLite would ignore \
             it there. With Velvet stopped, back up these files, then move the one ending in -wal \
             to {resolved}-wal, or move the database and its -wal together. If {resolved}-wal \
             already exists, do not overwrite it, and go back to the Velvet version that was in \
             use before. A leftover -shm file can be deleted.",
            supplied = supplied.display(),
            resolved = resolved.display(),
            stray = stray.display(),
        );
    }
    Ok(())
}

/// Refuse a database file that has more than one hard link.
///
/// SQLite names the WAL, and Velvet its lock, after the path. Two processes
/// that open two links would each have their own, and corrupt the database.
pub(crate) fn refuse_hard_links(path: &Path) -> Result<()> {
    let links = match file_info(path) {
        Ok(info) => info.map_or(1, |info| info.links),
        Err(err) if err.kind() == ErrorKind::NotFound => 1,
        Err(err) => {
            return Err(err).with_context(|| format!("failed to inspect {}", path.display()));
        }
    };
    anyhow::ensure!(
        links <= 1,
        "refusing to open database {}: the file has {links} hard links, and opening it under \
         two names would corrupt it. Remove the other links, or replace this one with a copy of \
         its own, then start Velvet again",
        path.display()
    );
    Ok(())
}

/// The database files this process has open through SQLite.
///
/// There is one, behind a mutex that [`crate::VelvetDb::open`] holds from the
/// probe until the schema is migrated. Two opens of the same file can then
/// not interleave, not even when neither has created it yet. Nothing waits for
/// a database to close while it holds the mutex: see [`open_databases_for`].
pub(crate) struct OpenDatabases(Vec<OpenDatabase>);

struct OpenDatabase {
    main: FileId,
    /// Tracked on its own: renaming one file does not take the other along.
    wal: Option<FileId>,
    /// For another open to share, while a connection has it.
    lease: Weak<OpenLease>,
    /// Set by [`OpenLease`]. Its reference count reaches zero earlier, when
    /// the lock is not released yet.
    closed: watch::Receiver<bool>,
}

/// Lock the process-wide [`OpenDatabases`].
pub(crate) async fn open_databases() -> MutexGuard<'static, OpenDatabases> {
    static OPEN: Mutex<OpenDatabases> = Mutex::const_new(OpenDatabases(Vec::new()));
    OPEN.lock().await
}

/// Lock the process-wide [`OpenDatabases`] to open the database at `path`, and
/// get the lease to share if this process already has it open. `None` means
/// that it does not, and that both files are safe to open.
///
/// In between, while the last connection closes, this waits for it to finish.
/// It lets go of the mutex to do so: the close can depend on a task that needs
/// it, and other databases have no part in this. What was true before the wait
/// may not be after it, so every round starts over.
pub(crate) async fn open_databases_for(
    path: &Path,
) -> Result<(MutexGuard<'static, OpenDatabases>, Option<Arc<OpenLease>>)> {
    let mut deadline = None;
    loop {
        let open = open_databases().await;
        let mut closed = match open.usage(path)? {
            Usage::Unused => return Ok((open, None)),
            Usage::Open(lease) => return Ok((open, Some(lease))),
            Usage::Closing(closed) => closed,
        };
        drop(open);
        let deadline = *deadline.get_or_insert_with(|| tokio::time::Instant::now() + CLOSE_TIMEOUT);
        tokio::time::timeout_at(deadline, closed.wait_for(|closed| *closed))
            .await
            .map(drop)
            .with_context(|| {
                format!(
                    "database {} was closed but is still in use by this process",
                    path.display()
                )
            })?;
    }
}

/// What this process does with the files that opening a path would open.
enum Usage {
    Unused,
    /// The database is open, and this lease is there to share.
    Open(Arc<OpenLease>),
    /// Its last connection is closing. This turns `true` when that is done.
    Closing(watch::Receiver<bool>),
}

/// The main file and the WAL that opening `path` would open, without doing so.
fn files_at(path: &Path) -> (Option<FileId>, Option<FileId>) {
    (
        file_id(path),
        file_id(crate::append_os_suffix(path, "-wal")),
    )
}

impl OpenDatabase {
    fn is_open(&self) -> bool {
        !*self.closed.borrow()
    }

    fn uses(&self, file: Option<FileId>) -> bool {
        file.is_some() && (file == Some(self.main) || file == self.wal)
    }
}

impl OpenDatabases {
    /// Every open database that uses a file which opening `path` would open.
    fn users(&self, path: &Path) -> impl Iterator<Item = &OpenDatabase> {
        let (main, wal) = files_at(path);
        self.0
            .iter()
            .filter(move |db| db.is_open() && (db.uses(main) || db.uses(wal)))
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.users(path).next().is_some()
    }

    /// Whether this process uses the database at `path`.
    ///
    /// It is an error when one of the files belongs to another open database,
    /// as after renaming a database without its WAL, or when the database is
    /// open under another name or its WAL was moved. SQLite would pair one
    /// file with two WALs.
    fn usage(&self, path: &Path) -> Result<Usage> {
        let (main, _) = files_at(path);
        let is_other = |db: &&OpenDatabase| Some(db.main) != main;
        let Some(db) = self.users(path).max_by_key(is_other) else {
            return Ok(Usage::Unused);
        };
        let Some(lease) = db.lease.upgrade() else {
            return Ok(Usage::Closing(db.closed.clone()));
        };
        anyhow::ensure!(
            !is_other(&db),
            "database {} shares a file with another database that is open in this process",
            path.display()
        );
        anyhow::ensure!(
            same_name(path, lease.path()),
            "database {} is already open in this process as {}",
            path.display(),
            lease.path().display()
        );
        anyhow::ensure!(
            !lease.wal_was_moved(),
            "database {path} is open in this process, but its write-ahead log was moved away \
             from {path}-wal. Move it back, or stop Velvet before changing its files",
            path = lease.path().display()
        );
        Ok(Usage::Open(lease))
    }

    /// Remember the database just opened under `lease`.
    pub(crate) fn insert(&mut self, lease: &Arc<OpenLease>) {
        self.0.retain(OpenDatabase::is_open);
        if let Some(main) = file_id(lease.path()) {
            self.0.push(OpenDatabase {
                main,
                wal: lease.hold_wal(),
                lease: Arc::downgrade(lease),
                closed: lease.closed.subscribe(),
            });
        }
    }

    /// Remember the WAL that SQLite created, or created anew, after
    /// [`Self::insert`]. From then on it stays until the last connection closes.
    /// A lease can outlive that and be shared again, with yet another WAL.
    pub(crate) fn record_wal(&mut self, lease: &Arc<OpenLease>) {
        if let Some(db) = self
            .0
            .iter_mut()
            .find(|db| std::ptr::eq(db.lease.as_ptr(), Arc::as_ptr(lease)))
        {
            db.wal = lease.hold_wal();
        }
    }

    /// The committed header of the database at `path`, or `None` when there is
    /// no SQLite 3 database there (a new one, or one that SQLite should report
    /// on itself), or when this process has one of its files open and SQLite
    /// has to be asked. A file that is there but cannot be read is an error:
    /// without it, the header could be that of an earlier commit.
    pub(crate) fn header(&self, path: &Path) -> Result<Option<Header>> {
        if self.contains(path) {
            return Ok(None);
        }
        read_header(path)
    }

    #[cfg(test)]
    pub(crate) fn user_version(&self, path: &Path) -> Option<i64> {
        self.header(path).unwrap().map(|header| header.user_version)
    }
}

/// Whether both names lead to one directory entry. Hard links do not: SQLite
/// would look for a WAL next to each.
fn same_name(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// What an open wants to know from page 1.
#[derive(Clone, Copy)]
pub(crate) struct Header {
    /// A signed 32-bit integer, as the pragma reports it.
    pub(crate) user_version: i64,
    /// The `sqlite_version_number` of the library that last wrote page 1.
    pub(crate) writer: u32,
}

impl Header {
    fn parse(page: &[u8]) -> Self {
        Self {
            user_version: i64::from(word(page, USER_VERSION) as i32),
            writer: word(page, WRITER_VERSION),
        }
    }
}

/// Opens and closes both files: only for [`OpenDatabases::header`].
fn read_header(path: &Path) -> Result<Option<Header>> {
    let read_main = || -> io::Result<Option<Header>> {
        let Some(mut main) = open_existing(path)? else {
            return Ok(None);
        };
        let mut header = [0; DB_HEADER];
        let complete = read_full(&mut main, &mut header)?;
        Ok((complete && header.starts_with(MAGIC)).then(|| Header::parse(&header)))
    };
    let Some(main) =
        read_main().with_context(|| format!("failed to read database {}", path.display()))?
    else {
        return Ok(None);
    };
    let wal_path = crate::append_os_suffix(path, "-wal");
    let read_wal = || match open_existing(&wal_path)? {
        Some(wal) => wal_header(BufReader::new(wal)),
        None => Ok(None),
    };
    let wal = read_wal()
        .with_context(|| format!("failed to read write-ahead log {}", wal_path.display()))?;
    Ok(Some(wal.unwrap_or(main)))
}

fn open_existing(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Fill `buf`, or return `false` when the file ends first.
fn read_full(from: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    match from.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}

/// The header in the last committed copy of page 1 in the WAL, if any.
/// As in recovery, frames count up to the first one whose salts or cumulative
/// checksum do not match: what follows is torn, or left from an earlier WAL.
/// Failing to read is not the same as that, and could hide a later commit.
fn wal_header(mut wal: impl Read) -> io::Result<Option<Header>> {
    let mut header = [0; WAL_HEADER];
    if !read_full(&mut wal, &mut header)? {
        return Ok(None);
    }
    let magic = word(&header, 0);
    let page_size = word(&header, 8);
    if magic & !1 != WAL_MAGIC
        || !(512..=65536).contains(&page_size)
        || !page_size.is_power_of_two()
    {
        return Ok(None);
    }
    let mut sum = Checksum {
        big_endian: magic & 1 == 1,
        state: (0, 0),
    };
    sum.add(&header[..24]);
    if sum.state != (word(&header, 24), word(&header, 28)) {
        return Ok(None);
    }
    let mut frame = vec![0; FRAME_HEADER + page_size as usize];
    let (mut committed, mut pending) = (None, None);
    while read_full(&mut wal, &mut frame)? {
        sum.add(&frame[..8]);
        sum.add(&frame[FRAME_HEADER..]);
        if frame[8..16] != header[16..24] || sum.state != (word(&frame, 16), word(&frame, 20)) {
            break;
        }
        if word(&frame, 0) == 1 {
            pending = Some(Header::parse(&frame[FRAME_HEADER..]));
        }
        // A commit frame names the database size after it; others say zero.
        if word(&frame, 4) != 0 {
            committed = pending;
        }
    }
    Ok(committed)
}

struct Checksum {
    big_endian: bool,
    state: (u32, u32),
}

impl Checksum {
    fn add(&mut self, bytes: &[u8]) {
        let read = if self.big_endian {
            u32::from_be_bytes
        } else {
            u32::from_le_bytes
        };
        let (mut a, mut b) = self.state;
        for &[w0, w1, w2, w3, x0, x1, x2, x3] in bytes.as_chunks::<8>().0 {
            a = a.wrapping_add(read([w0, w1, w2, w3])).wrapping_add(b);
            b = b.wrapping_add(read([x0, x1, x2, x3])).wrapping_add(a);
        }
        self.state = (a, b);
    }
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};
    use std::task::Poll;

    use super::*;
    use crate::VelvetDb;

    const CHILD_PATH: &str = "VELVET_TEST_LOCK_PATH";
    const LOCK_ACQUIRED: i32 = 40;
    const LOCK_REFUSED: i32 = 41;

    /// The body of the child process of [`is_locked`]; passes on its own.
    #[test]
    fn child_tries_to_lock() {
        let Some(path) = std::env::var_os(CHILD_PATH) else {
            return;
        };
        let file = File::options().read(true).write(true).open(path).unwrap();
        // SAFETY: `flock` is plain data, and zero means the whole file.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        lock.l_whence = libc::SEEK_SET as _;
        // SAFETY: `file` is open and `lock` outlives the call.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock) };
        let error = std::io::Error::last_os_error().raw_os_error();
        std::process::exit(match (result, error) {
            (0, _) => LOCK_ACQUIRED,
            (_, Some(libc::EACCES | libc::EAGAIN)) => LOCK_REFUSED,
            _ => 1,
        });
    }

    /// Whether another process is kept from locking the file.
    fn is_locked(path: &Path) -> bool {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "stamp::tests::child_tries_to_lock"])
            .env(CHILD_PATH, path)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        match status.code() {
            Some(LOCK_ACQUIRED) => false,
            Some(LOCK_REFUSED) => true,
            _ => panic!("the child did not try to lock: {status}"),
        }
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let id = uuid::Uuid::new_v4().simple();
            let dir = std::env::temp_dir().join(format!("velvet-db-{name}-{id}"));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// SQLite locks the database and the WAL index, but never the WAL itself.
    fn assert_locked(path: &Path, after: &str) {
        let shm = crate::append_os_suffix(path, "-shm");
        assert!(is_locked(path), "database unlocked after {after}");
        assert!(is_locked(&shm), "WAL index unlocked after {after}");
    }

    #[tokio::test]
    async fn a_second_open_keeps_the_locks_of_the_first() {
        let dir = TempDir::new("keep-locks");
        let path = dir.0.join("velvet.db");
        let alias = dir.0.join("alias.db");
        std::os::unix::fs::symlink(&path, &alias).unwrap();

        let first = VelvetDb::open(&path).await.unwrap();
        assert_locked(&path, "the first open");
        for name in [&path, &alias] {
            assert_eq!(open_databases().await.user_version(name), None);
            assert_locked(&path, "a probe");
            let second = VelvetDb::open(name).await.unwrap();
            assert_locked(&path, "a second open");
            drop(second);
            assert_locked(&path, "closing the second");
        }

        // Closed for good: the file is free, and safe to read again.
        drop(first);
        assert!(!is_locked(&path));
        let stamp = open_databases().await.user_version(&path).unwrap();
        assert_eq!(stamp >> 16, crate::SCHEMA_EPOCH);
        // SQLite follows the symlink, so there is no second set of sidecars.
        assert!(!crate::append_os_suffix(&alias, ".lock").exists());
    }

    /// A probe goes by the path as it is, not by a lossy copy that names no
    /// file. An open refuses such a path on every platform.
    #[tokio::test]
    async fn a_path_that_is_not_utf8_keeps_the_locks() {
        use std::os::unix::ffi::OsStrExt;

        let dir = TempDir::new("non-utf8");
        let real = dir.0.join("real");
        let path = real.join("velvet.db");
        let _first = VelvetDb::open(&path).await.unwrap();

        let link = dir.0.join(std::ffi::OsStr::from_bytes(b"alias-\xff"));
        // Apple file systems refuse the name, which leaves only the open to test.
        let linked = std::os::unix::fs::symlink(&real, &link);
        assert_eq!(linked.is_ok(), cfg!(not(target_vendor = "apple")));
        let alias = link.join("velvet.db");
        assert_eq!(open_databases().await.contains(&alias), linked.is_ok());

        assert_eq!(open_databases().await.user_version(&alias), None);
        assert_locked(&path, "a probe");
        let err = VelvetDb::open(&alias).await.err().unwrap();
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
        assert_locked(&path, "a refused open");
        let lossy = dir.0.join("alias-\u{fffd}");
        assert!(!lossy.exists(), "a refused open created a directory");
    }

    /// A closed `VelvetDb` does not mean closed files: whatever connection is
    /// left needs its locks, and the next open shares its lease.
    #[tokio::test]
    async fn an_open_joins_a_connection_that_outlived_its_handle() {
        let dir = TempDir::new("straggler");
        let path = dir.0.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let straggler = db.conn.clone();
        drop(db);
        assert_eq!(open_databases().await.user_version(&path), None);
        assert_locked(&path, "a probe next to a straggler");
        let reopened = VelvetDb::open(&path).await.unwrap();
        drop(straggler);
        assert_locked(&path, "the end of the straggler");
        drop(reopened);
        assert!(!is_locked(&path));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_first_opens_share_one_locked_database() {
        let dir = TempDir::new("concurrent-open");
        let path = dir.0.join("velvet.db");
        let opens: Vec<_> = (0..8)
            .map(|_| tokio::spawn(VelvetDb::open(path.clone())))
            .collect();
        let mut handles = Vec::new();
        for open in opens {
            handles.push(open.await.unwrap().unwrap());
        }
        handles.truncate(1);
        assert_locked(&path, "closing all but one");
    }

    /// Close `db`, but leave its lease as if in the middle of its drop:
    /// unreachable, and not yet ended.
    fn close_up_to_the_lease(db: VelvetDb) -> OpenLease {
        let lease = db.lease.clone().unwrap();
        drop(db);
        Arc::into_inner(lease).expect("a connection outlived its handle")
    }

    /// Poll `open` until it waits for `lease`, for which it has a receiver of
    /// its own. Being pending is not enough: another test may hold the
    /// process-wide lock.
    async fn wait_for_lease(
        lease: &OpenLease,
        mut open: std::pin::Pin<&mut impl Future<Output = Result<VelvetDb>>>,
    ) {
        let before = lease.closed.receiver_count();
        std::future::poll_fn(|cx| {
            assert!(open.as_mut().poll(cx).is_pending(), "did not wait");
            if lease.closed.receiver_count() > before {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }

    /// No reference is left to count while a lease is being dropped, but the
    /// lock file is still locked. The next open has to wait for that too.
    #[tokio::test]
    async fn an_open_waits_until_the_lease_has_ended() {
        let dir = TempDir::new("slow-close");
        let path = dir.0.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let lease = close_up_to_the_lease(db);
        assert!(open_databases().await.contains(&path));
        // As in a child process that was forked, but has not called exec yet.
        let _inherited = lease.lock.as_ref().unwrap().try_clone().unwrap();

        let mut reopen = std::pin::pin!(VelvetDb::open(&path));
        wait_for_lease(&lease, reopen.as_mut()).await;
        drop(lease);
        let _reopened = reopen.await.unwrap();
        assert_locked(&path, "reopening");
    }

    /// Whoever waits for a database to close leaves the others alone. That
    /// includes the task that has yet to finish the close.
    #[tokio::test]
    async fn a_closing_database_does_not_hold_up_another() {
        let dir = TempDir::new("closing-neighbor");
        let path = dir.0.join("velvet.db");
        let other = dir.0.join("other.db");
        let lease = close_up_to_the_lease(VelvetDb::open(&path).await.unwrap());
        let mut reopen = std::pin::pin!(VelvetDb::open(&path));
        wait_for_lease(&lease, reopen.as_mut()).await;

        // `reopen` is not polled here, so it could not let go of anything. The
        // limit only ends a deadlock; other tests take the lock as well.
        let opens = async {
            tokio::try_join!(
                VelvetDb::open(&other),
                VelvetDb::open(&other),
                VelvetDb::open(&other)
            )
        };
        let opened = tokio::time::timeout(Duration::from_secs(60), opens).await;
        let _others = opened.expect("another database was held up").unwrap();
        assert_locked(&other, "opening it next to a closing database");
        assert!(open_databases().await.contains(&path));

        drop(lease);
        let _reopened = reopen.await.unwrap();
        assert_locked(&path, "reopening");
    }

    /// SQLite deletes the WAL before the lease ends. File systems like ext4
    /// give its inode number to the next new file, which is not the WAL.
    #[tokio::test]
    async fn a_new_file_never_passes_for_a_deleted_wal() {
        use std::os::unix::fs::MetadataExt;

        let dir = TempDir::new("deleted-wal");
        let path = dir.0.join("velvet.db");
        let wal = crate::append_os_suffix(&path, "-wal");
        let recorded = async || {
            let open = open_databases().await;
            let id = open.users(&path).next().unwrap().wal;
            id.expect("no WAL on record")
        };
        let db = VelvetDb::open(&path).await.unwrap();
        assert_eq!(Some(recorded().await), file_id(&wal));

        // The lease outlives the files, and the next open shares it. That one
        // has a new WAL, and the deleted one is let go.
        let lease = db.lease.clone().unwrap();
        drop(db);
        assert!(!wal.exists());
        let db = VelvetDb::open(&path).await.unwrap();
        assert!(Arc::ptr_eq(&lease, db.lease.as_ref().unwrap()));
        assert_eq!(Some(recorded().await), file_id(&wal));
        drop(lease);

        let lease = close_up_to_the_lease(db);
        assert!(!wal.exists());
        // Where numbers are never reused, only this shows that it is held.
        let held = lease.wal.lock().unwrap().as_ref().unwrap().metadata();
        let held = held.unwrap();
        assert_eq!((held.dev(), held.ino()), recorded().await);
        assert_eq!(held.nlink(), 0);
        for n in 0..32 {
            let new = dir.0.join(format!("new-{n}.db"));
            std::fs::write(&new, b"").unwrap();
            assert!(!open_databases().await.contains(&new), "file {n}");
        }
    }

    /// A WAL that is in use stays so under any name, even though there is
    /// nothing left where its own database expects it.
    #[tokio::test]
    async fn a_live_wal_is_not_shared_under_another_name() {
        let dir = TempDir::new("renamed-wal");
        let path = dir.0.join("velvet.db");
        let other = dir.0.join("other.db");
        drop(VelvetDb::open(&other).await.unwrap());
        let _first = VelvetDb::open(&path).await.unwrap();
        let wal = crate::append_os_suffix(&path, "-wal");
        let moved = crate::append_os_suffix(&other, "-wal");
        std::fs::rename(&wal, &moved).unwrap();
        assert_eq!(open_databases().await.user_version(&other), None);
        let err = VelvetDb::open(&other).await.err().unwrap().to_string();
        assert!(err.contains("shares a file"), "{err}");

        // Its own database must not get a second WAL either: that one would be
        // in use as well, but not on record, and free for `other` to take.
        let aside = dir.0.join("aside");
        std::fs::rename(&moved, &aside).unwrap();
        let assert_refused = async |case: &str| {
            let err = VelvetDb::open(&path).await.err().expect(case).to_string();
            assert!(err.contains("was moved away"), "{case}: {err}");
            assert_locked(&path, case);
        };
        assert_refused("a reopen without the WAL").await;
        assert!(!wal.exists(), "a refused open created another WAL");
        std::fs::copy(&aside, &wal).unwrap();
        assert_refused("a reopen with another WAL").await;
        std::fs::remove_file(&wal).unwrap();

        // The one WAL there is stays on record, so `other` cannot share it.
        std::fs::rename(&aside, &moved).unwrap();
        let err = VelvetDb::open(&other).await.err().unwrap().to_string();
        assert!(err.contains("shares a file"), "{err}");

        // Back in place, it can be shared again.
        std::fs::rename(&moved, &wal).unwrap();
        drop(VelvetDb::open(&path).await.unwrap());
        assert_locked(&path, "a reopen with the WAL back in place");
    }

    /// Reopening races with the end of every kind of connection: the shared
    /// one inside an abandoned write, the bulk one and the search reader.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn reopening_during_an_abandoned_write_keeps_the_locks() {
        let dir = TempDir::new("teardown-race");
        let path = dir.0.join("velvet.db");
        for round in 0..25 {
            let db = VelvetDb::open(&path).await.unwrap();
            assert!(db.committed_revision().await.unwrap().is_some());
            let (entered, inside) = tokio::sync::oneshot::channel();
            let writer = db.clone();
            let write = tokio::spawn(async move {
                writer
                    .write_tx("abandoned", async |conn| {
                        conn.execute(
                            "INSERT INTO brain_kv (key, value, updated_at) VALUES ('ghost', 'x', 'now')",
                            (),
                        )
                        .await?;
                        let _ = entered.send(());
                        std::future::pending::<Result<()>>().await
                    })
                    .await
            });
            inside.await.unwrap();
            let close = tokio::task::spawn_blocking(move || drop(db));
            write.abort();
            let opens: Vec<_> = (0..3)
                .map(|_| tokio::spawn(VelvetDb::open(path.clone())))
                .collect();
            let mut reopened = Vec::new();
            for open in opens {
                reopened.push(open.await.unwrap().unwrap());
            }
            close.await.unwrap();
            assert!(write.await.unwrap_err().is_cancelled());
            assert_locked(&path, &format!("round {round}"));
            assert_eq!(reopened[0].kv_get("ghost").await.unwrap(), None);
        }
    }

    /// The WAL is a file of its own: it stays behind, in use, when the
    /// database it belongs to is renamed.
    #[tokio::test]
    async fn a_replaced_database_does_not_share_the_wal_left_behind() {
        let dir = TempDir::new("renamed-main");
        let path = dir.0.join("velvet.db");
        let shm = crate::append_os_suffix(&path, "-shm");
        let moved = dir.0.join("moved.db");
        let other = dir.0.join("other.db");
        drop(VelvetDb::open(&other).await.unwrap());

        let first = VelvetDb::open(&path).await.unwrap();
        std::fs::rename(&path, &moved).unwrap();
        let assert_refused = async |name: &Path, reason: &str, case: &str| {
            assert_eq!(open_databases().await.user_version(name), None, "{case}");
            let err = VelvetDb::open(name).await.err().expect(case);
            assert!(err.to_string().contains(reason), "{case}: {err}");
            assert!(is_locked(&shm), "WAL index unlocked: {case}");
            assert!(is_locked(&moved), "database unlocked: {case}");
        };
        assert_refused(&path, "shares a file", "no database").await;
        assert!(!path.exists(), "a refused open created a database");
        std::fs::copy(&other, &path).unwrap();
        assert_refused(&path, "shares a file", "another database").await;

        // It is the same database under its new name, or under a second one,
        // but SQLite would start another WAL for it there.
        assert_refused(&moved, "already open in this process", "renamed").await;
        let link = dir.0.join("link.db");
        std::fs::hard_link(&moved, &link).unwrap();
        assert_refused(&link, "already open in this process", "hard link").await;

        // Closing, it holds on to the WAL until its last connection is gone.
        let straggler = first.conn.clone();
        drop(first);
        assert!(open_databases().await.contains(&path));
        assert!(is_locked(&moved));
        drop(straggler);
        assert!(!open_databases().await.contains(&path));
        assert!(!is_locked(&moved));
    }

    fn files(dir: &Path) -> std::collections::BTreeMap<std::ffi::OsString, Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
            .collect()
    }

    /// Copy a database with a commit that is only in its WAL, as a crash (or
    /// any end of a Turso process) leaves it. The key `latest` is that commit.
    async fn copy_with_live_wal(dir: &Path, main: &Path, wal: &Path) {
        let source = dir.join("source.db");
        let db = VelvetDb::open(&source).await.unwrap();
        drop(db);
        let db = VelvetDb::open(&source).await.unwrap();
        db.kv_set("latest", "only in the WAL").await.unwrap();
        std::fs::copy(&source, main).unwrap();
        std::fs::copy(crate::append_os_suffix(&source, "-wal"), wal).unwrap();
    }

    /// Turso kept the WAL next to the symlink it was given. SQLite would look
    /// next to the database, and open it without the latest commits.
    #[tokio::test]
    async fn a_wal_next_to_a_symlink_is_never_ignored() {
        let dir = TempDir::new("symlink-wal");
        let (real, links) = (dir.0.join("real"), dir.0.join("links"));
        std::fs::create_dir(&real).unwrap();
        std::fs::create_dir(&links).unwrap();
        let path = real.join("velvet.db");
        let link = links.join("velvet.db");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let expected = crate::append_os_suffix(&path, "-wal");
        for suffix in ["-wal", "-shm"] {
            let stray = crate::append_os_suffix(&link, suffix);
            copy_with_live_wal(&dir.0, &path, &stray).await;
            let before = (files(&real), files(&links));
            assert_eq!(before.0.len(), 1);

            let err = VelvetDb::open(&link).await.err().unwrap().to_string();
            assert!(err.contains("lies next to the symlink"), "{err}");
            for name in [&stray, &expected] {
                assert!(err.contains(name.to_str().unwrap()), "{err}");
            }
            // No lock, no snapshot, and not a byte changed on either side.
            assert_eq!((files(&real), files(&links)), before);

            // What the message says to do keeps the latest commit.
            std::fs::rename(&stray, &expected).unwrap();
            let db = VelvetDb::open(&link).await.unwrap();
            let latest = db.kv_get("latest").await.unwrap();
            assert_eq!(latest.as_deref(), Some("only in the WAL"));
            drop(db);
            std::fs::remove_dir_all(&real).unwrap();
            std::fs::create_dir(&real).unwrap();
        }

        // Sidecars that are symlinks as well lead to the right place, whether
        // or not there is a file at the moment.
        let stray = crate::append_os_suffix(&link, "-wal");
        std::os::unix::fs::symlink(&expected, &stray).unwrap();
        copy_with_live_wal(&dir.0, &path, &expected).await;
        for _ in 0..2 {
            let db = VelvetDb::open(&link).await.unwrap();
            assert!(db.kv_get("latest").await.unwrap().is_some());
            drop(db);
            assert!(!expected.exists());
        }
    }

    /// The target can come back with a drive. Until then, neither a new
    /// database there nor a lock is created, and the WAL is left alone.
    #[tokio::test]
    async fn a_symlink_that_leads_nowhere_is_refused() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("dangling-symlink");
        let (real, links) = (dir.0.join("real"), dir.0.join("links"));
        std::fs::create_dir(&real).unwrap();
        std::fs::create_dir(&links).unwrap();
        let link = links.join("velvet.db");
        let wal = crate::append_os_suffix(&link, "-wal");
        // No such file, no such directory, and a loop.
        for target in [
            real.join("velvet.db"),
            dir.0.join("unmounted/velvet.db"),
            link.clone(),
        ] {
            symlink(&target, &link).unwrap();
            for has_wal in [false, true] {
                if has_wal {
                    std::fs::write(&wal, b"latest commits").unwrap();
                }
                let err = VelvetDb::open(&link).await.err().unwrap().to_string();
                assert!(err.contains("its target cannot be reached"), "{err}");
                assert!(err.contains(link.to_str().unwrap()), "{err}");
                let entries = std::fs::read_dir(&links).unwrap().count();
                assert_eq!(entries, 1 + usize::from(has_wal));
                assert!(files(&real).is_empty());
                assert!(!dir.0.join("unmounted").exists());
            }
            assert_eq!(std::fs::read(&wal).unwrap(), b"latest commits");
            std::fs::remove_file(&wal).unwrap();
            std::fs::remove_file(&link).unwrap();
        }

        // The same goes for the directory, while one that is there will do.
        let data = dir.0.join("data");
        symlink(dir.0.join("unmounted"), &data).unwrap();
        assert!(VelvetDb::open(data.join("velvet.db")).await.is_err());
        assert!(!dir.0.join("unmounted").exists());
        std::fs::remove_file(&data).unwrap();
        symlink(&real, &data).unwrap();
        drop(VelvetDb::open(data.join("velvet.db")).await.unwrap());
        assert!(real.join("velvet.db").is_file());
    }

    /// Each name would get a lock and a WAL of its own, in this process or in
    /// another one.
    #[tokio::test]
    async fn a_database_with_two_hard_links_is_refused() {
        let dir = TempDir::new("hard-link");
        let path = dir.0.join("velvet.db");
        drop(VelvetDb::open(&path).await.unwrap());
        std::fs::remove_file(crate::append_os_suffix(&path, ".lock")).unwrap();
        let link = dir.0.join("link.db");
        std::fs::hard_link(&path, &link).unwrap();

        let before = files(&dir.0);
        assert_eq!(before.len(), 2, "{:?}", before.keys());
        for name in [&path, &link] {
            let err = VelvetDb::open(name).await.err().unwrap().to_string();
            assert!(err.contains("2 hard links"), "{err}");
            assert!(err.contains(name.to_str().unwrap()), "{err}");
            assert_eq!(files(&dir.0), before);
        }
        std::fs::remove_file(&link).unwrap();

        // A link that appears while the database is open is no better, even
        // for an open that would share the lease.
        let first = VelvetDb::open(&path).await.unwrap();
        std::fs::hard_link(&path, &link).unwrap();
        let err = VelvetDb::open(&path).await.err().unwrap().to_string();
        assert!(err.contains("2 hard links"), "{err}");
        assert_locked(&path, "a refused open");
        std::fs::remove_file(&link).unwrap();
        drop(VelvetDb::open(&path).await.unwrap());
        drop(first);
    }

    /// Without the WAL, the header is that of an earlier commit: it could hide
    /// a newer schema, and a snapshot would lack the latest changes.
    #[tokio::test]
    async fn an_unreadable_wal_stops_the_open_before_it_writes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("unreadable-wal");
        let data = dir.0.join("data");
        std::fs::create_dir(&data).unwrap();
        let path = data.join("velvet.db");
        let wal = crate::append_os_suffix(&path, "-wal");
        copy_with_live_wal(&dir.0, &path, &wal).await;
        // A database that Turso wrote would get a snapshot.
        let mut main = std::fs::read(&path).unwrap();
        main[WRITER_VERSION..][..4].copy_from_slice(&TURSO_VERSION.to_be_bytes());
        std::fs::write(&path, main).unwrap();

        let before = files(&data);
        let set_mode = |mode| {
            std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(0o000);
        // Permissions do not stop root. `a_wal_that_fails_to_read` still runs.
        let is_root = File::open(&wal).is_ok();
        let opened = if is_root {
            None
        } else {
            Some(VelvetDb::open(&path).await)
        };
        set_mode(0o600);
        if let Some(opened) = opened {
            let err = format!("{:#}", opened.err().expect("opened without its WAL"));
            assert!(err.contains("failed to read write-ahead log"), "{err}");
            assert_eq!(files(&data), before);
        }
        let db = VelvetDb::open(&path).await.unwrap();
        assert!(db.kv_get("latest").await.unwrap().is_some());
    }

    /// A WAL may end anywhere, but an error is not an end.
    #[tokio::test]
    async fn a_wal_that_fails_to_read() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("bad sector"))
            }
        }

        let dir = TempDir::new("broken-wal");
        let (main, wal) = (dir.0.join("main"), dir.0.join("wal"));
        copy_with_live_wal(&dir.0, &main, &wal).await;
        let wal = std::fs::read(wal).unwrap();
        for len in [0, WAL_HEADER - 1, WAL_HEADER, wal.len() - 1, wal.len()] {
            assert!(wal_header(&wal[..len]).is_ok(), "torn after {len}");
            let err = wal_header(wal[..len].chain(Broken)).err();
            let err = err.unwrap_or_else(|| panic!("ignored an error after {len}"));
            assert_eq!(err.to_string(), "bad sector");
        }
    }
}
