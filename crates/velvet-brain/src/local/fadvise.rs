//! Keep streamed video from piling up in the Linux page cache.
//!
//! A container is charged for every page its reads bring in, and a film is
//! read once, front to back. Left alone, playing four films fills the cgroup
//! with gigabytes nobody will ask for again. Each relay therefore drops what
//! lies behind it as it goes, except the parts a player comes back to: a
//! window for short seeks, the header, and the index at the end.
//!
//! Advice never changes what a read returns. Dropped pages are read again
//! from disk. Other systems have no equivalent, so there it does nothing.

#[cfg(target_os = "linux")]
pub(super) use linux::{Residency, drop_scanned};
#[cfg(not(target_os = "linux"))]
pub(super) use other::{Residency, drop_scanned};

#[cfg(not(target_os = "linux"))]
mod other {
    use std::{fs::File, sync::Arc};

    use super::super::LibraryLease;
    use velvet_db::local::FileRevision;

    pub struct Residency;

    impl Residency {
        pub fn new(_: &Arc<File>, _: FileRevision, _: &Arc<LibraryLease>, _: u64, _: bool) -> Self {
            Self
        }

        pub fn advance(&mut self, _: u64) {}
    }

    pub fn drop_scanned(_: &File, _: FileRevision) {}
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::fs::File;
    use std::ops::Range;
    use std::os::fd::AsRawFd;
    use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
    use std::time::Duration;

    use tokio::time::Instant;

    use super::super::LibraryLease;
    use velvet_db::local::FileRevision;

    const MIB: u64 = 1024 * 1024;
    /// Kept behind the cursor: 10 to 30 seconds of a 4K remux.
    const HOT: u64 = 32 * MIB;
    /// How much is read from a file between two rounds of advice.
    const STEP: u64 = 8 * MIB;
    /// EBML header, SeekHead, Tracks.
    const HEAD: u64 = 2 * MIB;
    /// MKV `Cues` at the end of the file.
    const TAIL: u64 = 4 * MIB;
    /// A seek closes one response and opens another. Wait for it.
    const LINGER: Duration = Duration::from_secs(15);
    /// A viewer who has not read for this long (paused, or a TV that went to
    /// sleep with its socket open) no longer holds the whole file in memory.
    const STALLED: Duration = Duration::from_secs(5 * 60);

    /// Device and inode: what the kernel's page cache is keyed by.
    type Key = (i64, i64);

    /// Files with an open relay, or one that closed less than [`LINGER`] ago.
    static FILES: LazyLock<Mutex<HashMap<Key, Tracked>>> = LazyLock::new(Mutex::default);

    #[derive(Default)]
    struct Tracked {
        /// Open relays, and when and where each viewer last read. The brain's
        /// own samples are not viewers.
        readers: HashMap<u64, Option<(Instant, u64)>>,
        next_id: u64,
        /// Read since the last round of advice. Counted per file, because some
        /// players fetch a film in many short ranges.
        unswept: u64,
        /// How far anyone got. Behind a viewer everything is dropped, but one
        /// who seeks back, or shared the film with someone who left, has
        /// pages ahead that were read for nobody.
        reached: u64,
        /// When the last relay closed, while a task waits out [`LINGER`].
        idle: Option<Instant>,
        lingering: bool,
    }

    impl Tracked {
        fn viewers(&self) -> impl Iterator<Item = &(Instant, u64)> {
            self.readers.values().flatten()
        }

        /// Two viewers of one film: the one behind reads what the one ahead
        /// left in memory.
        fn shared(&self) -> bool {
            let watching = |(last, _): &&(Instant, u64)| last.elapsed() < STALLED;
            self.viewers().filter(watching).count() > 1
        }
    }

    fn files() -> MutexGuard<'static, HashMap<Key, Tracked>> {
        FILES.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drop `range`, except the header and the index.
    fn drop_body(file: &File, size: u64, range: Range<u64>) {
        let start = range.start.max(HEAD);
        let end = range.end.min(size.saturating_sub(TAIL));
        // A length of zero would mean "to the end of the file".
        if start < end {
            drop_pages(file, start, end - start);
        }
    }

    fn drop_pages(file: &File, offset: u64, len: u64) {
        let (Ok(offset), Ok(len)) = (libc::off_t::try_from(offset), libc::off_t::try_from(len))
        else {
            return;
        };
        // SAFETY: the descriptor is open for the whole call, which takes no
        // pointers. Advice is optional, so a refusal is ignored.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), offset, len, libc::POSIX_FADV_DONTNEED);
        }
    }

    /// One relay's claim on a file's cached pages.
    pub struct Residency {
        file: Arc<File>,
        lease: Arc<LibraryLease>,
        key: Key,
        id: u64,
        size: u64,
        at: u64,
        /// The brain takes one short piece for itself, and only once.
        sample: bool,
    }

    impl Residency {
        pub fn new(
            file: &Arc<File>,
            revision: FileRevision,
            lease: &Arc<LibraryLease>,
            at: u64,
            sample: bool,
        ) -> Self {
            let key = (revision.dev, revision.ino);
            let mut files = files();
            let tracked = files.entry(key).or_default();
            let id = tracked.next_id;
            tracked.next_id += 1;
            tracked
                .readers
                .insert(id, (!sample).then(|| (Instant::now(), at)));
            Self {
                file: file.clone(),
                lease: lease.clone(),
                key,
                id,
                size: revision.size_bytes.max(0) as u64,
                at,
                sample,
            }
        }

        /// The relay has read everything up to `at`.
        pub fn advance(&mut self, at: u64) {
            let from = std::mem::replace(&mut self.at, at);
            let reached = {
                let mut files = files();
                let Some(tracked) = files.get_mut(&self.key) else {
                    return;
                };
                if self.sample {
                    // Start early, for a folio the previous sample shared.
                    let from = from.saturating_sub(MIB);
                    let wanted = |(_, viewer): &(Instant, u64)| {
                        from < viewer + STEP && viewer.saturating_sub(HOT) < at
                    };
                    if tracked.shared() || tracked.viewers().any(wanted) {
                        // Left for a viewer's next round.
                        tracked.reached = tracked.reached.max(at);
                    } else {
                        drop(files);
                        drop_body(&self.file, self.size, from..at);
                    }
                    return;
                }
                tracked.readers.insert(self.id, Some((Instant::now(), at)));
                // Fetching the index does not move the viewer to the end.
                if from >= self.size.saturating_sub(TAIL) {
                    return;
                }
                tracked.reached = tracked.reached.max(at);
                tracked.unswept += at - from;
                if tracked.unswept < STEP {
                    return;
                }
                if tracked.shared() {
                    return;
                }
                tracked.unswept = 0;
                let kept = tracked.reached.min(at + HOT);
                std::mem::replace(&mut tracked.reached, kept)
            };
            // Start over from the header each time. The kernel passes over
            // what is already gone, and this catches large folios that
            // straddled the previous edge, and pages read by probes.
            drop_body(&self.file, self.size, 0..at.saturating_sub(HOT));
            // Further ahead than anyone got, pages were cached before, and
            // are about to be used.
            if reached > at + HOT {
                drop_body(&self.file, self.size, at + HOT..reached + STEP);
            }
        }
    }

    impl Drop for Residency {
        fn drop(&mut self) {
            {
                let mut files = files();
                let Some(tracked) = files.get_mut(&self.key) else {
                    return;
                };
                tracked.readers.remove(&self.id);
                if !tracked.readers.is_empty() {
                    return;
                }
                tracked.idle = Some(Instant::now());
                if std::mem::replace(&mut tracked.lingering, true) {
                    return;
                }
            }
            let (file, key, size) = (self.file.clone(), self.key, self.size);
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                files().remove(&key);
                return;
            };
            let mut lease = self.lease.subscribe();
            runtime.spawn(async move {
                let mut wait = LINGER;
                loop {
                    // Never hold a disabled library's file open.
                    let revoked = tokio::time::timeout(wait, lease.wait_for(|gone| *gone))
                        .await
                        .is_ok();
                    let file = file.clone();
                    let idle =
                        tokio::task::spawn_blocking(move || retire(&file, key, size, revoked));
                    match idle.await {
                        Ok(Some(left)) => wait = left,
                        _ => return,
                    }
                }
            });
        }
    }

    /// Drop what a finished playback left behind. Returns how much longer to
    /// wait if the file was used again in the meantime.
    fn retire(file: &File, key: Key, size: u64, now: bool) -> Option<Duration> {
        {
            let mut files = files();
            let tracked = files.get_mut(&key)?;
            if !tracked.readers.is_empty() {
                // Their own drop starts the next wait.
                tracked.lingering = false;
                return None;
            }
            let left = LINGER.saturating_sub(tracked.idle?.elapsed());
            if !now && !left.is_zero() {
                return Some(left);
            }
            files.remove(&key);
        }
        drop_body(file, size, 0..size);
        None
    }

    /// Indexing reads a little of every video in the library, and all of every
    /// image, once. Leave a file that is being played alone.
    pub fn drop_scanned(file: &File, revision: FileRevision) {
        if !files().contains_key(&(revision.dev, revision.ino)) {
            // To the end of the file, with its last partial page.
            drop_pages(file, 0, 0);
        }
    }

    #[cfg(test)]
    mod tests {
        use std::os::unix::fs::FileExt;

        use super::super::super::sidecar_art;
        use super::*;

        const SIZE: u64 = 128 * MIB;

        struct Film {
            // Not the system temporary directory: tmpfs never drops a page,
            // and neither does ZFS. Build on another file system.
            _dir: tempfile::TempDir,
            file: Arc<File>,
            revision: FileRevision,
            lease: Arc<LibraryLease>,
        }

        impl Film {
            fn new() -> Self {
                use std::os::unix::fs::MetadataExt;
                let exe = std::env::current_exe().unwrap();
                let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
                let path = dir.path().join("film");
                File::create(&path).unwrap().set_len(SIZE + 100).unwrap();
                let file = File::open(path).unwrap();
                let meta = file.metadata().unwrap();
                Self {
                    _dir: dir,
                    file: Arc::new(file),
                    revision: FileRevision {
                        dev: meta.dev() as i64,
                        ino: meta.ino() as i64,
                        size_bytes: SIZE as i64 + 100,
                        mtime_ns: 0,
                    },
                    lease: Arc::new(LibraryLease::new(1)),
                }
            }

            fn open(&self, at: u64) -> Residency {
                Residency::new(&self.file, self.revision, &self.lease, at, false)
            }

            /// Read a span as a relay does, one MiB at a time.
            fn play(&self, relay: &mut Residency, span: Range<u64>) {
                let mut buf = vec![0; MIB as usize];
                for at in (span.start..span.end).step_by(MIB as usize) {
                    self.file.read_exact_at(&mut buf, at).unwrap();
                    relay.advance(at + MIB);
                }
            }

            fn sample(&self, at: u64) {
                let mut sample = Residency::new(&self.file, self.revision, &self.lease, at, true);
                self.play(&mut sample, at..at + MIB);
            }

            /// Wait for the last task that holds the file open.
            async fn closed(&self) {
                while Arc::strong_count(&self.file) > 1 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }

            fn cached(&self, span: Range<u64>) -> u64 {
                // SAFETY: reads a system constant.
                let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
                self.pages(span) * page / MIB
            }

            /// Pages of `span` in the page cache.
            fn pages(&self, span: Range<u64>) -> u64 {
                let len = (span.end - span.start) as usize;
                let mut pages = vec![0u8; len / 4096 + 1];
                // SAFETY: a fresh read-only mapping of an open file, checked,
                // and unmapped below. `pages` has a byte for every 4 KiB,
                // the smallest page size, of the mapping.
                unsafe {
                    let map = libc::mmap(
                        std::ptr::null_mut(),
                        len,
                        libc::PROT_READ,
                        libc::MAP_SHARED,
                        self.file.as_raw_fd(),
                        span.start as libc::off_t,
                    );
                    assert_ne!(map, libc::MAP_FAILED);
                    assert_eq!(libc::mincore(map, len, pages.as_mut_ptr()), 0);
                    libc::munmap(map, len);
                }
                pages.iter().filter(|p| **p & 1 == 1).count() as u64
            }
        }

        // Inodes are reused, and a test's runtime ends before its tasks do.
        impl Drop for Film {
            fn drop(&mut self) {
                files().remove(&(self.revision.dev, self.revision.ino));
            }
        }

        #[tokio::test]
        async fn one_viewer_keeps_a_window_the_header_and_the_index() {
            let film = Film::new();
            film.play(&mut film.open(SIZE - TAIL), SIZE - TAIL..SIZE);
            let mut relay = film.open(0);
            film.play(&mut relay, 0..96 * MIB);
            assert_eq!(film.cached(0..HEAD), 2);
            assert_eq!(film.cached(SIZE - TAIL..SIZE), 4);
            assert_eq!(film.cached(64 * MIB..96 * MIB), 32);
            // A folio may straddle either edge of the dropped range.
            assert!(film.cached(HEAD..64 * MIB) <= 4);
            // Seeking back drops the window this viewer came from, but not
            // what someone else cached further on.
            film.file.read_at(&mut [0; 4096], 120 * MIB).unwrap();
            drop(relay);
            film.play(&mut film.open(4 * MIB), 4 * MIB..12 * MIB);
            assert!(film.cached(48 * MIB..96 * MIB) <= 1);
            assert!(film.pages(120 * MIB..121 * MIB) > 0);
        }

        #[tokio::test]
        async fn a_film_fetched_in_short_ranges_is_dropped_as_well() {
            let film = Film::new();
            for at in (0..96).step_by(2) {
                film.play(&mut film.open(at * MIB), at * MIB..(at + 2) * MIB);
            }
            assert_eq!(film.cached(64 * MIB..96 * MIB), 32);
            assert!(film.cached(HEAD..64 * MIB) <= 4);
        }

        #[tokio::test(start_paused = true)]
        async fn a_second_viewer_shares_the_pages_until_it_leaves_or_stalls() {
            let film = Film::new();
            let (mut ahead, mut behind) = (film.open(0), film.open(0));
            film.play(&mut ahead, 0..64 * MIB);
            film.sample(16 * MIB);
            assert_eq!(film.cached(0..64 * MIB), 64);
            // A TV that went to sleep does not count.
            tokio::time::advance(STALLED).await;
            film.play(&mut ahead, 64 * MIB..72 * MIB);
            assert!(film.cached(HEAD..32 * MIB) <= 2);
            film.play(&mut behind, 0..32 * MIB);
            film.play(&mut ahead, 72 * MIB..112 * MIB);
            assert_eq!(film.cached(0..32 * MIB), 32);
            assert_eq!(film.cached(40 * MIB..112 * MIB), 72);
            // The one left behind does not keep the other's half.
            drop(ahead);
            film.play(&mut behind, 32 * MIB..40 * MIB);
            assert_eq!(film.cached(8 * MIB..64 * MIB), 56);
            assert!(film.cached(72 * MIB..112 * MIB) <= 2);
        }

        #[tokio::test(start_paused = true)]
        async fn a_closed_relay_is_forgotten_after_a_pause_or_at_once_when_revoked() {
            let film = Film::new();
            film.play(&mut film.open(0), 0..40 * MIB);
            // A seek reopens the file well before the pause is over.
            tokio::time::sleep(LINGER / 2).await;
            let relay = film.open(0);
            tokio::time::sleep(LINGER * 2).await;
            assert_eq!(film.cached(8 * MIB..40 * MIB), 32);
            drop(relay);
            tokio::time::sleep(LINGER / 2).await;
            assert_eq!(film.cached(8 * MIB..40 * MIB), 32);
            film.closed().await;
            assert_eq!(film.cached(HEAD..40 * MIB), 0);
            assert_eq!(film.cached(0..HEAD), 2);

            film.play(&mut film.open(0), 0..40 * MIB);
            film.lease.revoke();
            let revoked = Instant::now();
            film.closed().await;
            assert!(revoked.elapsed() < LINGER);
            assert_eq!(film.cached(HEAD..40 * MIB), 0);
        }

        #[tokio::test]
        async fn samples_and_indexing_leave_nothing_unless_the_film_is_playing() {
            let film = Film::new();
            film.sample(16 * MIB);
            assert_eq!(film.cached(HEAD..SIZE), 0);
            let mut relay = film.open(16 * MIB);
            film.play(&mut relay, 16 * MIB..20 * MIB);
            film.sample(18 * MIB);
            drop_scanned(&film.file, film.revision);
            assert_eq!(film.cached(16 * MIB..20 * MIB), 4);
            drop(relay);
            files().remove(&(film.revision.dev, film.revision.ino));
            drop_scanned(&film.file, film.revision);
            assert_eq!(film.pages(0..film.revision.size_bytes as u64), 0);
        }

        #[test]
        fn reading_an_image_whole_leaves_nothing() {
            let film = Film::new();
            let image = FileRevision {
                size_bytes: 4 * MIB as i64,
                ..film.revision
            };
            let bytes = sidecar_art::read_image(&film.file, image).unwrap();
            assert_eq!(bytes.len() as u64, 4 * MIB);
            assert_eq!(film.pages(0..SIZE), 0);
        }
    }
}
