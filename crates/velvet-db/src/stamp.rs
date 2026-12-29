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
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::{Mutex, MutexGuard, watch};

use crate::works::search::file_id;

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
        }))
    }

    /// The one name that every connection opens the database by.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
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
pub(crate) fn resolve(path: &Path) -> PathBuf {
    path.is_symlink()
        .then(|| std::fs::canonicalize(path).ok())
        .flatten()
        .unwrap_or_else(|| path.to_path_buf())
}

/// The database files this process has open through SQLite.
///
/// There is one, behind a mutex that [`crate::VelvetDb::open`] holds from the
/// probe until the schema is migrated. Two opens of the same file can then
/// not interleave, not even when neither has created it yet.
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

    /// The lease to share when this process has the database at `path` open.
    /// `None` means that it does not, and that both files are safe to open. In
    /// between, while the last connection closes, this waits for it to finish.
    ///
    /// It is an error when one of the files belongs to another open database,
    /// as after renaming a database without its WAL, or when the database is
    /// open under another name. SQLite would pair one file with two WALs.
    pub(crate) async fn get(&self, path: &Path) -> Result<Option<Arc<OpenLease>>> {
        let deadline = tokio::time::Instant::now() + CLOSE_TIMEOUT;
        loop {
            let (main, _) = files_at(path);
            let is_other = |db: &&OpenDatabase| Some(db.main) != main;
            let Some(db) = self.users(path).max_by_key(is_other) else {
                return Ok(None);
            };
            if let Some(lease) = db.lease.upgrade() {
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
                return Ok(Some(lease));
            }
            let mut closed = db.closed.clone();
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

    /// Remember the database just opened under `lease`.
    pub(crate) fn insert(&mut self, lease: &Arc<OpenLease>) {
        self.0.retain(OpenDatabase::is_open);
        if let (Some(main), wal) = files_at(lease.path()) {
            self.0.push(OpenDatabase {
                main,
                wal,
                lease: Arc::downgrade(lease),
                closed: lease.closed.subscribe(),
            });
        }
    }

    /// Remember the WAL that SQLite created, or created anew, after
    /// [`Self::insert`]. From then on it stays until the last connection closes.
    pub(crate) fn record_wal(&mut self, lease: &OpenLease) {
        let (main, wal) = files_at(lease.path());
        if let Some(db) = self
            .0
            .iter_mut()
            .find(|db| db.is_open() && Some(db.main) == main)
        {
            db.wal = wal;
        }
    }

    /// The committed header of the database at `path`, or `None` when there is
    /// no readable SQLite 3 database there (a new one, or one that SQLite
    /// should report on itself), or when this process has one of its files
    /// open and SQLite has to be asked.
    pub(crate) fn header(&self, path: &Path) -> Option<Header> {
        if self.contains(path) {
            return None;
        }
        read_header(path)
    }

    #[cfg(test)]
    pub(crate) fn user_version(&self, path: &Path) -> Option<i64> {
        self.header(path).map(|header| header.user_version)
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
fn read_header(path: &Path) -> Option<Header> {
    let mut header = [0; DB_HEADER];
    File::open(path).ok()?.read_exact(&mut header).ok()?;
    if !header.starts_with(MAGIC) {
        return None;
    }
    let wal = File::open(crate::append_os_suffix(path, "-wal")).ok();
    Some(
        wal.and_then(|wal| wal_header(BufReader::new(wal)))
            .unwrap_or_else(|| Header::parse(&header)),
    )
}

/// The header in the last committed copy of page 1 in the WAL, if any.
/// As in recovery, frames count up to the first one whose salts or cumulative
/// checksum do not match: what follows is torn, or left from an earlier WAL.
fn wal_header(mut wal: impl Read) -> Option<Header> {
    let mut header = [0; WAL_HEADER];
    wal.read_exact(&mut header).ok()?;
    let magic = word(&header, 0);
    let page_size = word(&header, 8);
    if magic & !1 != WAL_MAGIC
        || !(512..=65536).contains(&page_size)
        || !page_size.is_power_of_two()
    {
        return None;
    }
    let mut sum = Checksum {
        big_endian: magic & 1 == 1,
        state: (0, 0),
    };
    sum.add(&header[..24]);
    if sum.state != (word(&header, 24), word(&header, 28)) {
        return None;
    }
    let mut frame = vec![0; FRAME_HEADER + page_size as usize];
    let (mut committed, mut pending) = (None, None);
    while wal.read_exact(&mut frame).is_ok() {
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
    committed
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

    /// No reference is left to count while a lease is being dropped, but the
    /// lock file is still locked. The next open has to wait for that too.
    #[tokio::test]
    async fn an_open_waits_until_the_lease_has_ended() {
        let dir = TempDir::new("slow-close");
        let path = dir.0.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let lease = db.lease.clone().unwrap();
        drop(db);
        // As if in the middle of its drop: unreachable, and not yet ended.
        let lease = Arc::into_inner(lease).expect("a connection outlived its handle");
        assert!(open_databases().await.contains(&path));
        // As in a child process that was forked, but has not called exec yet.
        let _inherited = lease.lock.as_ref().unwrap().try_clone().unwrap();

        // An open that waits for the lease has a receiver of its own. Being
        // pending is not enough: another test may hold the process-wide lock.
        let before = lease.closed.receiver_count();
        let mut reopen = std::pin::pin!(VelvetDb::open(&path));
        std::future::poll_fn(|cx| {
            assert!(reopen.as_mut().poll(cx).is_pending(), "did not wait");
            if lease.closed.receiver_count() > before {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        drop(lease);
        let _reopened = reopen.await.unwrap();
        assert_locked(&path, "reopening");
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
}
