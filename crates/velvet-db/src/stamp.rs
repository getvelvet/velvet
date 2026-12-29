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
//! which files are open, so that a stamp is never read from one, and a second
//! open shares the first one's handle.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::{Mutex, MutexGuard};
use turso::core;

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

/// The database files this process has open through the engine.
///
/// There is one, behind a mutex that [`crate::VelvetDb::open`] holds from the
/// probe until the schema is migrated. Two opens of the same file can then
/// not interleave, not even when neither has created it yet.
pub(crate) struct OpenDatabases(Vec<OpenDatabase>);

struct OpenDatabase {
    /// Device and inode, or volume and index on Windows: a file has many names.
    id: (u64, u64),
    /// For another open to share, while a `VelvetDb` has it.
    handle: Weak<turso::Database>,
    /// Alive exactly as long as the engine keeps the files open. A statement
    /// or a rollback in the background can outlive every `VelvetDb`.
    engine: Weak<core::Database>,
}

/// Lock the process-wide [`OpenDatabases`].
pub(crate) async fn open_databases() -> MutexGuard<'static, OpenDatabases> {
    static OPEN: Mutex<OpenDatabases> = Mutex::const_new(OpenDatabases(Vec::new()));
    OPEN.lock().await
}

impl OpenDatabases {
    /// The entry of the file at `path`, under any name, while the engine has
    /// it open. Never opens the file itself.
    fn find(&self, path: &Path) -> Option<&OpenDatabase> {
        let id = file_id(&path.to_string_lossy())?;
        self.0
            .iter()
            .find(|db| db.id == id && db.engine.strong_count() > 0)
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.find(path).is_some()
    }

    /// The handle to share when this process has the database at `path` open.
    /// `None` means that it does not, and that the files are safe to open. In
    /// between, when only a straggler is left, this waits for it to finish.
    pub(crate) async fn get(&self, path: &Path) -> Result<Option<Arc<turso::Database>>> {
        let started = Instant::now();
        while let Some(db) = self.find(path) {
            if let Some(handle) = db.handle.upgrade() {
                return Ok(Some(handle));
            }
            anyhow::ensure!(
                started.elapsed() < CLOSE_TIMEOUT,
                "database {} was closed but is still in use by this process",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(None)
    }

    /// Remember the database just opened at `path`. Does nothing for an
    /// in-memory one.
    pub(crate) fn insert(&mut self, path: &Path, handle: &Arc<turso::Database>) -> Result<()> {
        self.0.retain(|db| db.engine.strong_count() > 0);
        let name = path.to_string_lossy();
        let Some(id) = file_id(&name) else {
            return Ok(());
        };
        // The engine keeps one `Database` per file and returns it from here
        // without opening anything.
        let options =
            core::OpenOptions::new(Arc::new(core::SqliteDialect)).flags(core::OpenFlags::ReadOnly);
        let engine = core::Database::io_for_path(&name)
            .and_then(|io| core::Database::open(io, &name, options))
            .with_context(|| format!("failed to track open database {}", path.display()))?;
        self.0.push(OpenDatabase {
            id,
            handle: Arc::downgrade(handle),
            engine: Arc::downgrade(&engine),
        });
        Ok(())
    }

    /// The committed `user_version` of the database at `path`, or `None` when
    /// there is no readable SQLite 3 database there (a new or in-memory one,
    /// or one the engine should report on itself), or when this process has
    /// it open and the engine has to be asked.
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
}
