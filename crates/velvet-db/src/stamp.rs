//! `PRAGMA user_version` read straight from the database files.
//!
//! [`crate::VelvetDb::open`] needs the schema epoch before it lets the engine
//! open the database read-write, because that alone creates a missing `-wal`.
//! Nothing here writes, locks or creates a file.
//!
//! The main file is not enough. Turso leaves the WAL in place when it closes,
//! so the current page 1 is usually the last committed one in there, while
//! the header of the main file can be many epochs behind.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

const DB_HEADER: usize = 100;
const MAGIC: &[u8] = b"SQLite format 3\0";
const USER_VERSION: usize = 60;
const WAL_HEADER: usize = 32;
const FRAME_HEADER: usize = 24;
/// Either WAL magic number, without the bit that names the checksum's byte order.
const WAL_MAGIC: u32 = 0x377f_0682;

/// The committed `user_version` of the database at `path`, or `None` when
/// there is no readable SQLite 3 database there (a new or in-memory one, or
/// one the engine should report on itself).
///
/// Closing a file drops the POSIX locks this process holds on it, so do not
/// call this while the process has the same database open.
pub(crate) fn user_version(path: &Path) -> Option<i64> {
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
