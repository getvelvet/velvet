//! `PRAGMA user_version` read straight from the database files.
//!
//! [`crate::VelvetDb::open`] needs the schema epoch before it lets the engine
//! open the database read-write, because that alone creates a missing `-wal`.
//! Nothing here writes, locks or creates a file.
//!
//! The main file is not enough. Turso leaves the WAL in place when it closes,
//! so the current page 1 is usually the last committed one in there, while
//! the header of the main file can be many epochs behind.
//!
//! Reading them has one hazard. POSIX record locks belong to the process, and
//! closing any descriptor of a file drops every lock the process holds on it,
//! including the ones that keep other processes out of a database the engine
//! has open. The engine is no safer: every `Builder::build` opens the file
//! anew, and unlocks it when that handle goes away. [`OpenDatabases`] knows
//! which files are open, the main one and the WAL, so that a stamp is never
//! read from one, and a second open shares the first one's handle.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::{Mutex, MutexGuard, watch};

use crate::works::search::file_id;

const DB_HEADER: usize = 100;
const MAGIC: &[u8] = b"SQLite format 3\0";
const USER_VERSION: usize = 60;
const WAL_HEADER: usize = 32;
const FRAME_HEADER: usize = 24;
/// Either WAL magic number, without the bit that names the checksum's byte order.
const WAL_MAGIC: u32 = 0x377f_0682;

/// How long an open waits for the last user of a closed database.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Device and inode, or volume and index on Windows: a file has many names.
type FileId = (u64, u64);

/// Marks a database as open until the last [`Leased`] part of it is gone.
///
/// The engine's own reference counts cannot tell. They reach zero before the
/// files are closed, and a connection lets go of its `Database` first and of
/// its pager, which has both files open too, only later.
pub(crate) struct OpenLease(watch::Sender<bool>);

impl Drop for OpenLease {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// A part of the engine that keeps database files open, with the lease that
/// says so. Every `turso` database or connection of this crate is in one, and
/// a clone has the lease as well.
#[derive(Clone)]
pub(crate) struct Leased<T> {
    // Fields drop in this order: the files are closed before the lease ends.
    value: T,
    lease: Arc<OpenLease>,
}

pub(crate) type LeasedConnection = Leased<turso::Connection>;

impl<T> Leased<T> {
    pub(crate) fn new(value: T, lease: Arc<OpenLease>) -> Self {
        Self { value, lease }
    }

    pub(crate) fn lease(&self) -> Arc<OpenLease> {
        Arc::clone(&self.lease)
    }
}

impl<T> std::ops::Deref for Leased<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl Leased<turso::Database> {
    /// Open the database under a new lease. The caller holds
    /// [`OpenDatabases`], and passes the result to [`OpenDatabases::insert`].
    pub(crate) async fn open(path: &str) -> turso::Result<Self> {
        let value = turso::Builder::new_local(path).build().await?;
        Ok(Self::new(
            value,
            Arc::new(OpenLease(watch::Sender::new(false))),
        ))
    }

    pub(crate) fn connect(&self) -> turso::Result<LeasedConnection> {
        Ok(Leased::new(self.value.connect()?, self.lease()))
    }
}

/// The database files this process has open through the engine.
///
/// There is one, behind a mutex that [`crate::VelvetDb::open`] holds from the
/// probe until the schema is migrated. Two opens of the same file can then
/// not interleave, not even when neither has created it yet.
pub(crate) struct OpenDatabases(Vec<OpenDatabase>);

struct OpenDatabase {
    main: FileId,
    /// Tracked on its own: renaming one file does not take the other along.
    wal: Option<FileId>,
    /// For another open to share, while a `VelvetDb` has it.
    handle: Weak<Leased<turso::Database>>,
    /// Set by [`OpenLease`]. A search reader or a rollback in the background
    /// can outlive every `VelvetDb`.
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

    /// The handle to share when this process has the database at `path` open,
    /// under any name. `None` means that it does not, and that both files are
    /// safe to open. In between, when only a straggler is left, this waits for
    /// it to finish. It is an error when one of the files belongs to another
    /// open database, as after renaming a database without its WAL.
    pub(crate) async fn get(&self, path: &Path) -> Result<Option<Arc<Leased<turso::Database>>>> {
        let deadline = tokio::time::Instant::now() + CLOSE_TIMEOUT;
        loop {
            let (main, _) = files_at(path);
            let (same, other): (Vec<_>, Vec<_>) =
                self.users(path).partition(|db| Some(db.main) == main);
            anyhow::ensure!(
                other.iter().all(|db| db.handle.strong_count() == 0),
                "database {} shares a file with another database that is open in this process",
                path.display()
            );
            let Some(closing) = other.first().or(same.first()) else {
                return Ok(None);
            };
            if other.is_empty()
                && let Some(handle) = closing.handle.upgrade()
            {
                return Ok(Some(handle));
            }
            let mut closed = closing.closed.clone();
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

    /// Remember the database just opened at `path`. Does nothing for an
    /// in-memory one.
    pub(crate) fn insert(&mut self, path: &Path, handle: &Arc<Leased<turso::Database>>) {
        self.0.retain(OpenDatabase::is_open);
        if let (Some(main), wal) = files_at(path) {
            self.0.push(OpenDatabase {
                main,
                wal,
                handle: Arc::downgrade(handle),
                closed: handle.lease.0.subscribe(),
            });
        }
    }

    /// Remember the WAL of the database opened at `path`, if the engine had
    /// not created it by [`Self::insert`].
    pub(crate) fn record_wal(&mut self, path: &Path) {
        let (main, wal) = files_at(path);
        if let Some(db) = self
            .0
            .iter_mut()
            .find(|db| db.is_open() && Some(db.main) == main)
        {
            db.wal = db.wal.or(wal);
        }
    }

    /// The committed `user_version` of the database at `path`, or `None` when
    /// there is no readable SQLite 3 database there (a new or in-memory one,
    /// or one the engine should report on itself), or when this process has
    /// one of its files open and the engine has to be asked.
    pub(crate) fn user_version(&self, path: &Path) -> Option<i64> {
        if self.contains(path) {
            return None;
        }
        read_user_version(path)
    }
}

/// Opens and closes both files: only for [`OpenDatabases::user_version`].
fn read_user_version(path: &Path) -> Option<i64> {
    let mut header = [0; DB_HEADER];
    File::open(path).ok()?.read_exact(&mut header).ok()?;
    if !header.starts_with(MAGIC) {
        return None;
    }
    let wal = File::open(crate::append_os_suffix(path, "-wal")).ok();
    Some(
        wal.and_then(|wal| wal_user_version(BufReader::new(wal)))
            .unwrap_or_else(|| signed(&header, USER_VERSION)),
    )
}

/// `user_version` in the last committed copy of page 1 in the WAL, if any.
/// As in recovery, frames count up to the first one whose salts or cumulative
/// checksum do not match: what follows is torn, or left from an earlier WAL.
fn wal_user_version(mut wal: impl Read) -> Option<i64> {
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
            pending = Some(signed(&frame, FRAME_HEADER + USER_VERSION));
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

/// `user_version` is a signed 32-bit integer, as the pragma reports it.
fn signed(bytes: &[u8], at: usize) -> i64 {
    i64::from(word(bytes, at) as i32)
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

    #[tokio::test]
    async fn a_second_open_keeps_the_locks_of_the_first() {
        let dir = TempDir::new("keep-locks");
        let path = dir.0.join("velvet.db");
        let wal = crate::append_os_suffix(&path, "-wal");
        let alias = dir.0.join("alias.db");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let assert_locked = |after: &str| {
            assert!(is_locked(&path), "database unlocked after {after}");
            assert!(is_locked(&wal), "WAL unlocked after {after}");
        };

        let first = VelvetDb::open(&path).await.unwrap();
        assert_locked("the first open");
        for name in [&path, &alias] {
            assert_eq!(open_databases().await.user_version(name), None);
            assert_locked("a probe");
            let second = VelvetDb::open(name).await.unwrap();
            assert_locked("a second open");
            drop(second);
            assert_locked("closing the second");
        }

        // Closed for good: the files are free, and safe to read again.
        drop(first);
        assert!(!is_locked(&path) && !is_locked(&wal));
        let stamp = open_databases().await.user_version(&path).unwrap();
        assert_eq!(stamp >> 16, crate::SCHEMA_EPOCH);
    }

    /// A probe goes by the path as it is, not by a lossy copy that names no
    /// file. The engine cannot open such a path, so an open refuses it.
    #[tokio::test]
    async fn a_path_that_is_not_utf8_keeps_the_locks() {
        use std::os::unix::ffi::OsStrExt;

        let dir = TempDir::new("non-utf8");
        let real = dir.0.join("real");
        let path = real.join("velvet.db");
        let wal = crate::append_os_suffix(&path, "-wal");
        let _first = VelvetDb::open(&path).await.unwrap();

        let link = dir.0.join(std::ffi::OsStr::from_bytes(b"alias-\xff"));
        // Apple file systems refuse the name, which leaves only the open to test.
        let linked = std::os::unix::fs::symlink(&real, &link);
        assert_eq!(linked.is_ok(), cfg!(not(target_vendor = "apple")));
        let alias = link.join("velvet.db");
        assert_eq!(open_databases().await.contains(&alias), linked.is_ok());

        assert_eq!(open_databases().await.user_version(&alias), None);
        assert!(is_locked(&path), "database unlocked by a probe");
        assert!(is_locked(&wal), "WAL unlocked by a probe");
        let err = VelvetDb::open(&alias).await.err().unwrap();
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
        assert!(is_locked(&path), "database unlocked by an open");
        assert!(is_locked(&wal), "WAL unlocked by an open");
        let lossy = dir.0.join("alias-\u{fffd}");
        assert!(!lossy.exists(), "a refused open created a directory");
    }

    /// A closed `VelvetDb` does not mean closed files: whatever still uses
    /// the engine's database needs its locks.
    #[tokio::test]
    async fn an_open_waits_for_a_connection_that_outlived_its_handle() {
        let dir = TempDir::new("straggler");
        let path = dir.0.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let straggler = db.conn.clone();
        drop(db);
        assert_eq!(open_databases().await.user_version(&path), None);
        assert!(is_locked(&path));
        // The next open waits for it, or its end would unlock the new one.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(straggler);
        });
        let _reopened = VelvetDb::open(&path).await.unwrap();
        assert!(is_locked(&path));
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
        assert!(is_locked(&path));
        assert!(is_locked(&crate::append_os_suffix(&path, "-wal")));
    }

    /// A connection that says when it begins to close, and then waits for
    /// permission, or for a failed test to drop the sender.
    struct SlowClose {
        connection: Option<turso::Connection>,
        began: Option<tokio::sync::oneshot::Sender<()>>,
        may_close: std::sync::mpsc::Receiver<()>,
        lease_ended: watch::Receiver<bool>,
    }

    impl Drop for SlowClose {
        fn drop(&mut self) {
            let _ = self.began.take().unwrap().send(());
            let _ = self.may_close.recv();
            drop(self.connection.take());
            assert!(!*self.lease_ended.borrow(), "lease ended before the close");
        }
    }

    /// No reference is left to count while the last connection closes, but its
    /// files are still open. The lease has to cover that too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_open_waits_until_the_last_connection_has_closed() {
        let dir = TempDir::new("slow-close");
        let path = dir.0.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let (began, closing) = tokio::sync::oneshot::channel();
        let (allow_close, may_close) = std::sync::mpsc::channel();
        let (last, lease) = {
            let conn = db.conn.lock().await;
            let slow = SlowClose {
                connection: Some(turso::Connection::clone(&conn)),
                began: Some(began),
                may_close,
                lease_ended: conn.lease().0.subscribe(),
            };
            let lease = Arc::downgrade(&conn.lease());
            (Leased::new(slow, conn.lease()), lease)
        };
        drop(db);
        let closer = tokio::task::spawn_blocking(move || drop(last));
        closing.await.unwrap();
        assert!(open_databases().await.contains(&path));

        // An open that waits for the lease has a receiver of its own. Being
        // pending is not enough: another test may hold the process-wide lock.
        let receivers = || lease.upgrade().unwrap().0.receiver_count();
        let before = receivers();
        let mut reopen = std::pin::pin!(VelvetDb::open(&path));
        std::future::poll_fn(|cx| {
            assert!(reopen.as_mut().poll(cx).is_pending(), "did not wait");
            if receivers() > before {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        allow_close.send(()).unwrap();
        let _reopened = reopen.await.unwrap();
        closer.await.unwrap();
        assert!(is_locked(&path));
        assert!(is_locked(&crate::append_os_suffix(&path, "-wal")));
    }

    /// Reopening races with the end of every kind of connection: the shared
    /// one inside a detached rollback, the bulk one and the search reader.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn reopening_during_a_detached_rollback_keeps_both_locks() {
        let dir = TempDir::new("teardown-race");
        let path = dir.0.join("velvet.db");
        let wal = crate::append_os_suffix(&path, "-wal");
        // Only a file that existed before the open gets a search reader.
        drop(VelvetDb::open(&path).await.unwrap());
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
            assert!(is_locked(&path), "database unlocked in round {round}");
            assert!(is_locked(&wal), "WAL unlocked in round {round}");
            assert_eq!(reopened[0].kv_get("ghost").await.unwrap(), None);
        }
    }

    /// The WAL is a file of its own: it stays behind, open and locked, when
    /// the database it belongs to is renamed.
    #[tokio::test]
    async fn a_replaced_database_does_not_unlock_the_wal_left_behind() {
        let dir = TempDir::new("renamed-main");
        let path = dir.0.join("velvet.db");
        let wal = crate::append_os_suffix(&path, "-wal");
        let moved = dir.0.join("moved.db");
        let other = dir.0.join("other.db");
        drop(VelvetDb::open(&other).await.unwrap());

        let first = VelvetDb::open(&path).await.unwrap();
        std::fs::rename(&path, &moved).unwrap();
        let assert_refused = async |case: &str| {
            assert_eq!(open_databases().await.user_version(&path), None, "{case}");
            assert!(is_locked(&wal), "WAL unlocked by a probe: {case}");
            let err = VelvetDb::open(&path).await.err().expect(case);
            assert!(err.to_string().contains("shares a file"), "{case}: {err}");
            assert!(is_locked(&wal), "WAL unlocked by an open: {case}");
            assert!(is_locked(&moved), "database unlocked: {case}");
        };
        assert_refused("no database").await;
        assert!(!path.exists(), "a refused open created a database");
        std::fs::copy(&other, &path).unwrap();
        assert_refused("another database").await;

        // Under its new name it is still the same open database.
        drop(VelvetDb::open(&moved).await.unwrap());
        assert!(is_locked(&wal) && is_locked(&moved));

        // Closing, it holds on to the WAL until its last connection is gone.
        let straggler = first.conn.clone();
        drop(first);
        assert!(open_databases().await.contains(&path));
        assert!(is_locked(&wal));
        drop(straggler);
        assert!(!open_databases().await.contains(&path));
        assert!(!is_locked(&wal));
    }
}
