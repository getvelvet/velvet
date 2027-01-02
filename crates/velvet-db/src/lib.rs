pub mod adapters;
pub mod imdb;
pub mod local;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, anyhow};
#[cfg(test)]
use chrono::TimeZone;
use chrono::{DateTime, Utc};
use stamp::OpenLease;
use tokio::sync::Mutex;
use velvet_proto::{
    AdaptivePalette, CardStyle, DeviceProfile, ExternalIds, HistoryRemoveResponse,
    HistoryRestoreResponse, HomeRail, HomeSnapshot, MediaItem, MediaKind, TrailerResponse,
    UpNextRef, WatchProgress,
};

pub(crate) mod sqlite;
use sqlite::{Connection, Value as TursoValue};

pub mod pins;
pub mod plans;
pub mod profiles;
pub mod radar;
pub mod reception;
mod releases;
pub mod saved;
pub mod speech;
mod stamp;
pub mod viewer;
use viewer::ByViewer;
mod works;

pub use releases::{
    CacheState, CacheStateRow, OutcomeReport, PlaybackOutcomeKind, ReleaseFactsRow,
    ReleaseOutcomeRow, alternate_btih,
};
pub use works::playheads::{
    Acquired, FenceOutcome, FencedProgress, HOUSEHOLD_VIEWER, LeaseExpectation, LeaseOwner,
    Playhead, PlayheadKey, ProgressFence, RetiredPlay,
};
pub use works::{
    ConnectionMembers, EpisodeHint, FranchiseSpine, IdentityMatch, IdentityQuery, LEGACY_NAMESPACE,
    MAX_RECALL_HOPS, MAX_SPINE_WORKS, MatchTier, NextUnit, NextUnitPolicy, RecallHits, RecallVia,
    RecallWork, ReconcileReport, Resolution, ResolvedWork, ResumePoint, SpineEntry,
    TitleParentalEvidence, WorkSearchHit, choose_alias, is_placeholder_certification,
};

const CONTINUE_RAIL_LIMIT: usize = 24;

/// One indexed episode of a show, on a local disk or a media server.
#[derive(Clone, Debug)]
pub struct ShowCopy {
    pub local: bool,
    /// The local library or the media server.
    pub source: String,
    pub library_keys: Vec<String>,
    pub tmdb_id: Option<u64>,
    pub imdb_id: Option<String>,
    pub season: u16,
    pub episode: u16,
}

/// A show whose next episode is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowRef<'a> {
    Imdb(&'a str),
    Tmdb(u64),
    /// A local-only `lshow_…` id.
    Local(&'a str),
}

pub struct ShowWatchState<'a> {
    pub show: ShowRef<'a>,
    pub anchor: &'a WatchProgress,
    pub rows: &'a [WatchProgress],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpNextPick {
    pub display_season: Option<u16>,
    pub season: u16,
    pub episode: u16,
    pub air_date: Option<String>,
    pub air_timestamp: Option<DateTime<Utc>>,
}

struct RawContinueGroup {
    key: String,
    rows: Vec<WatchProgress>,
    winning: usize,
    any_anime: bool,
    is_movie: bool,
}

impl RawContinueGroup {
    fn is_borderline_anime(&self) -> bool {
        !self.is_movie
            && !self.any_anime
            && self
                .rows
                .iter()
                .any(|r| !r.watched && r.percent >= 88.0 && r.percent < 90.0)
    }

    /// The show + its newest watched episode row, for Up Next: from the TMDb air
    /// ledger, or from the files of a local-only show.
    /// Native `al:` / `work:` titles never yield a TMDb id: their numeric ids
    /// live in other namespaces and would collide with unrelated TMDb shows.
    fn watched_anchor(&self) -> Option<(ShowRef<'_>, &WatchProgress)> {
        if self.is_movie || !self.rows[self.winning].watched {
            return None;
        }
        let show = if let Some(id) = local::parse_local_show_id(&self.key) {
            ShowRef::Local(id)
        } else if let Some(id) = self
            .key
            .strip_prefix("show:")
            .filter(|s| imdb::valid_imdb_id(s))
        {
            ShowRef::Imdb(id)
        } else {
            ShowRef::Tmdb(
                parse_tmdb_media_id(&self.key)
                    .or_else(|| parse_tmdb_media_id(&self.rows[self.winning].media_id))?,
            )
        };
        let anchor = self
            .rows
            .iter()
            .filter(|r| r.watched && r.season.is_some())
            .max_by(|a, b| progress_recency_cmp(a, b))?;
        Some((show, anchor))
    }
}

fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut bytes = prefix.as_bytes().to_vec();
    while let Some(last) = bytes.last_mut() {
        if *last < 0x7F {
            *last += 1;
            return String::from_utf8(bytes).ok();
        }
        bytes.pop();
    }
    None
}

const PROGRESS_COLS: &str = "media_id, kind, title, season, episode, position_secs, duration_secs, percent, watched, last_played";
/// Bound for the `get_device` memo (cleared when full).
const DEVICE_MEMO_CAPACITY: usize = 1024;

/// High half of `user_version`: Velvet's monotonically increasing migration
/// epoch. Always increment by 1 when changing DDL or any migration fixup
/// (including migrations in submodules) and never decrease it: older builds
/// refuse databases written by a newer epoch so downgrades cannot corrupt newer
/// state. Must stay in `1..=0x7FFF` so `(SCHEMA_EPOCH << 16)` remains a
/// positive signed 32-bit SQLite `user_version`.
/// The one exception is an index that every build of the same epoch maintains
/// correctly: [`migration_rows_present`] can ask for it by name instead, and
/// going back to an older build stays possible.
/// The low half stores the engine's schema cookie, so even out-of-band DDL
/// with our stamp intact forces the compatibility pass.
const SCHEMA_EPOCH: i64 = 0x5611;
const _: () = assert!(SCHEMA_EPOCH > 0 && SCHEMA_EPOCH <= 0x7FFF);

/// Number of pre-migration database snapshots (`<db>.pre-<epoch>`) retained
/// alongside the live database file.
const MAX_MIGRATION_BACKUPS: usize = 2;

/// Connection tuning: a bounded 8 MiB page cache, in-memory temp B-trees,
/// no mmap (keeps mapped pages out of RSS), and bounded WAL checkpointing.
const PRAGMAS: &[&str] = &[
    "PRAGMA cache_size = -8192",
    "PRAGMA temp_store = MEMORY",
    "PRAGMA mmap_size = 0",
    "PRAGMA synchronous = FULL",
    "PRAGMA wal_autocheckpoint = 1000",
    "PRAGMA journal_size_limit = 16777216",
];

/// Foreground and bulk statement cache capacities (default rusqlite LRU is 16).
const FOREGROUND_STMT_CACHE: usize = 128;
const BULK_STMT_CACHE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnrolledRole {
    Remote,
    Tv(String),
}

/// Opaque stamp of a committed database view. Not an ordered or persisted ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommittedRevision((u32, u64));

#[derive(Clone)]
pub struct VelvetDb {
    // Fields drop in this order, so that the connection that closes last is a
    // read-write one and SQLite's final WAL checkpoint runs cleanly:
    // `cache` (with `SearchCache`'s observer), then `bulk`, then `conn`.
    cache: Arc<DbCache>,
    /// Second connection reserved for long bulk publish transactions (adapter
    /// syncs, local scans, inventory deletes) so foreground reads on `conn`
    /// keep running against the last committed snapshot while a publish is in
    /// flight. `None` for in-memory databases or while evicted.
    bulk: Arc<BulkWriter>,
    conn: Arc<Mutex<Connection>>,
    /// Opens the bulk connection again after a failed rollback evicted it.
    /// `None` for in-memory databases.
    lease: Option<Arc<OpenLease>>,
    /// Writer gate acquired BEFORE `conn` by foreground writers, and AFTER
    /// `bulk.conn` by bulk publishes. Prevents a foreground writer from holding
    /// `conn` while waiting on `busy_timeout`, keeping foreground reads unblocked.
    write_gate: Arc<Mutex<()>>,
}

/// Read-through memory caches. Every write path updates or invalidates its
/// cache while still holding the connection lock, and every cache fill
/// happens under the same lock, so readers can never observe a cache that
/// disagrees with a committed write. (The brain is the database's only
/// writer.)
#[derive(Default)]
struct DbCache {
    /// Every `watch_progress` row as stored (not normalized), grouped by
    /// `media_id`. Loaded once at open; maintained on every upsert, so
    /// progress lookups for home/feeds/search/detail never touch SQL.
    progress: RwLock<ByViewer<HashMap<String, Vec<WatchProgress>>>>,
    // A timer decision belongs to a specific receipt, independent of the
    // disposable playback lease. Acquire after progress when both are held.
    timer_stops: RwLock<ByViewer<HashSet<ProgressVersion>>>,
    /// `catalog_rails` payloads in `position, id` order.
    rails: RwLock<Option<Arc<Vec<HomeRail>>>>,
    rail_count: RwLock<Option<u64>>,
    /// `get_device` memo (positive and negative lookups).
    devices: RwLock<HashMap<String, Option<DeviceProfile>>>,
    /// Role of every enrolled bearer token by SHA-256 hash (loaded at open,
    /// updated by [`VelvetDb::enroll_device`]).
    enrolled: RwLock<HashMap<String, EnrolledRole>>,
    /// Device IDs bound to an enrolled TV bearer (`enrolled_devices.device_id`).
    enrolled_tvs: RwLock<HashSet<String>>,
    /// Per-title history removal tombstones (`canonical_history_key -> cleared_through`).
    /// Loaded once at open; maintained on remove, restore, and newer-play upserts.
    tombstones: RwLock<ByViewer<HashMap<String, DateTime<Utc>>>>,
    /// The order of recent source switches (see [`works::playheads::SwitchOrder`]).
    switch_order: RwLock<works::playheads::SwitchOrder>,
    /// Per-viewer Saved ("save for later") titles, loaded once at open and maintained on write.
    saved: RwLock<ByViewer<saved::SavedCache>>,
    /// Legacy title key ↔ canonical work (Foundation 1), updated after COMMIT.
    works: RwLock<works::WorkIndex>,
    /// Legacy title keys (`show:<tmdb>`, `movie:<tmdb>`, `tt…`) whose new
    /// works belong to a fixed domain (an opt-in section's curated titles),
    /// whatever the watch-history evidence alone would say.
    reserved_domains: RwLock<HashMap<String, velvet_proto::WorkDomain>>,
    /// Lazy, versioned view of the committed title and recall corpus.
    search: works::search::SearchCache,
    lenses: lenses::LensViewCache,
    /// TMDb ids of titles known by IMDb id (see [`imdb::ImdbIndex`]).
    imdb: imdb::ImdbIndex,
    /// Playable local-only shows, replaced after every inventory commit.
    local_shows: RwLock<local::LocalShowViews>,
    /// Set while a COMMIT is in flight until its cache publish ran. Still set
    /// when the next holder takes the connection lock means the holder was
    /// cancelled mid-commit: the caches are reloaded from disk.
    publishing: AtomicBool,
    /// Bench/test write failpoints (row counts; `usize::MAX` = disabled).
    failpoints: WriteFailpoints,
}

/// Inject a write error after N rows of a bulk publish (bench/tests only), so
/// rollback atomicity can be verified against the real transaction code.
#[derive(Debug)]
pub(crate) struct Failpoint(std::sync::atomic::AtomicUsize);

impl Default for Failpoint {
    fn default() -> Self {
        Self(std::sync::atomic::AtomicUsize::new(usize::MAX))
    }
}

impl Failpoint {
    fn limit(&self) -> usize {
        self.0.load(AtomicOrdering::Relaxed)
    }

    fn set(&self, after: Option<usize>) {
        self.0
            .store(after.unwrap_or(usize::MAX), AtomicOrdering::Relaxed);
    }
}

/// Fail with an injected error once `written` rows reach `limit`.
pub(crate) fn check_failpoint(limit: usize, written: usize) -> Result<()> {
    if written >= limit {
        anyhow::bail!("injected write failure after {written} rows");
    }
    Ok(())
}

#[derive(Debug, Default)]
struct WriteFailpoints {
    adapter_sync: Failpoint,
    local_scan: Failpoint,
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ProgressVersion(String, Option<u16>, Option<u16>, DateTime<Utc>);

impl From<&WatchProgress> for ProgressVersion {
    fn from(p: &WatchProgress) -> Self {
        Self(p.media_id.clone(), p.season, p.episode, p.last_played)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HistorySnapshotRow {
    #[serde(flatten)]
    progress: WatchProgress,
    #[serde(default)]
    timer_stopped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    part_bookmark: Option<velvet_proto::PartBookmark>,
}

impl DbCache {
    fn timer_stopped(&self, row: &WatchProgress) -> bool {
        let stops = read(&self.timer_stops);
        !stops.is_empty() && stops.contains(&ProgressVersion::from(row))
    }

    fn normalize_watched(&self, row: &mut WatchProgress, kind: Option<MediaKind>) {
        if !row.watched
            && row.percent >= watched_threshold(MediaKind::Anime)
            && !self.timer_stopped(row)
        {
            normalize_watched(row, kind);
        }
    }

    /// Mirror one row the database just inserted/updated.
    fn store_progress(&self, progress: &WatchProgress, bridge: &works::LegacyBridge) {
        self.store_progress_many(std::slice::from_ref(&progress), bridge);
    }

    /// Mirror rows in write order under one cache write lock.
    fn store_progress_many(&self, written: &[&WatchProgress], bridge: &works::LegacyBridge) {
        if written.is_empty() {
            return;
        }
        let mut map = write(&self.progress);
        let mut stops = write(&self.timer_stops);
        for progress in written {
            let rows = map.entry(progress.media_id.clone()).or_default();
            match rows
                .iter_mut()
                .find(|r| r.season == progress.season && r.episode == progress.episode)
            {
                Some(row) => {
                    if !stops.is_empty() {
                        stops.remove(&ProgressVersion::from(&*row));
                    }
                    *row = (*progress).clone();
                }
                None => rows.push((*progress).clone()),
            }
            if bridge.timer_stopped(progress) {
                stops.insert(ProgressVersion::from(*progress));
            }
        }
    }

    /// Exact `(media_id, season, episode)` row, normalized like a SQL read.
    fn exact_progress(
        &self,
        media_id: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Option<WatchProgress> {
        let map = read(&self.progress);
        let mut progress = map
            .get(media_id)?
            .iter()
            .find(|r| r.season == season && r.episode == episode)?
            .clone();
        self.normalize_watched(&mut progress, None);
        Some(progress)
    }

    /// Latest progress for one requested id: movies use their single
    /// `season = -1` row; TV/Anime pick the newest row across the exact id
    /// and its `series:` / `anime:` / `tv:` aliases (ties: exact, series, anime, tv).
    /// Only TMDb-namespaced ids get aliases: `al:206814` never borrows the
    /// progress of the unrelated TMDb show `series:206814`. A title known by
    /// both an IMDb and a TMDb id has the rows of both.
    fn latest_progress(
        &self,
        map: &HashMap<String, Vec<WatchProgress>>,
        id: &str,
        kind: MediaKind,
    ) -> Option<WatchProgress> {
        let linked = self.linked_spellings(id);
        if kind == MediaKind::Movie {
            let mut best: Option<&WatchProgress> = None;
            for key in std::iter::once(id).chain(linked.iter().map(String::as_str)) {
                for row in map.get(key).into_iter().flatten() {
                    if row.season.is_none()
                        && row.episode.is_none()
                        && best.is_none_or(|b| row.last_played > b.last_played)
                    {
                        best = Some(row);
                    }
                }
            }
            let mut progress = best?.clone();
            self.normalize_watched(&mut progress, None);
            return Some(progress);
        }
        let mut aliases: Vec<String> = match show_alias_raw(id) {
            Some(raw) => show_progress_ids(raw),
            None => Vec::new(),
        };
        aliases.extend(linked);
        let mut best: Option<&WatchProgress> = None;
        for key in std::iter::once(id).chain(aliases.iter().map(String::as_str)) {
            for row in map.get(key).into_iter().flatten() {
                if best.is_none_or(|b| row.last_played > b.last_played) {
                    best = Some(row);
                }
            }
        }
        let mut progress = best?.clone();
        self.normalize_watched(&mut progress, None);
        self.normalize_watched(&mut progress, Some(kind));
        Some(progress)
    }

    /// Most recent history removal of a title, under any of its keys.
    fn tombstone(&self, media_id: &str) -> Option<DateTime<Utc>> {
        let tombstones = read(&self.tombstones);
        if tombstones.is_empty() {
            return None;
        }
        self.title_keys(media_id)
            .iter()
            .filter_map(|key| tombstones.get(key))
            .max()
            .copied()
    }

    fn invalidate_rails(&self) {
        *write(&self.rails) = None;
        *write(&self.rail_count) = None;
    }
}

/// Connection guard proven to hold `write_gate` before `conn`.
/// Taking `&WriteConn` in commit/tx helpers makes bypassing
/// [`VelvetDb::lock_write_conn`] a compile error.
///
/// Dropped inside a transaction (a cancelled caller, or an early return
/// between `BEGIN` and `COMMIT`), it rolls back before it lets go of the
/// connection and the gate. The next [`VelvetDb::lock_conn`] would do the
/// same, but a bulk publish has its own connection and would wait for the
/// abandoned write lock until some foreground call came along.
#[must_use = "dropping the write connection rolls back its open transaction"]
pub(crate) struct WriteConn {
    conn: tokio::sync::OwnedMutexGuard<Connection>,
    _gate: tokio::sync::OwnedMutexGuard<()>,
}

impl std::ops::Deref for WriteConn {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl Drop for WriteConn {
    fn drop(&mut self) {
        if self.conn.is_autocommit() {
            return;
        }
        tracing::warn!("rolling back a transaction abandoned by a cancelled database call");
        // If this fails, the transaction stays open and `lock_conn` undoes it.
        if let Err(err) = self.conn.rollback_sync() {
            tracing::warn!(error = %err, "failed to roll back an abandoned transaction");
        }
    }
}

/// Retention policy for [`VelvetDb::run_housekeeping`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HousekeepingPolicy {
    /// Drop `trailer_cache` rows older than this many days (default: 7).
    pub trailer_cache_ttl_days: i64,
    /// Drop `release_facts` rows older than this many days (default: 90).
    pub release_facts_ttl_days: i64,
    /// Drop `release_outcome` rows older than this many days (default: 180).
    pub release_outcome_ttl_days: i64,
}

impl Default for HousekeepingPolicy {
    fn default() -> Self {
        Self {
            trailer_cache_ttl_days: 7,
            release_facts_ttl_days: 90,
            release_outcome_ttl_days: 180,
        }
    }
}

/// Row counts deleted by [`VelvetDb::run_housekeeping`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HousekeepingReport {
    pub retired_playheads: u64,
    pub trailer_cache: u64,
    pub release_facts: u64,
    pub release_outcome: u64,
    pub debrid_cache: u64,
    pub plans: u64,
}

impl HousekeepingReport {
    pub fn total(self) -> u64 {
        self.retired_playheads
            + self.trailer_cache
            + self.release_facts
            + self.release_outcome
            + self.debrid_cache
            + self.plans
    }
}

impl VelvetDb {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            let conn = Connection::open_in_memory(FOREGROUND_STMT_CACHE)
                .context("failed to open in-memory SQLite database")?;
            configure_conn(&conn, false).await?;
            let this = Self::new(conn, None);
            this.migrate().await?;
            this.load_caches().await?;
            this.reconcile_works().await?;
            this.know_stored_titles().await?;
            return Ok(this);
        }
        // SQLite takes UTF-8 names on Windows, and snapshots are named in it.
        anyhow::ensure!(
            path.to_str().is_some(),
            "database path {} is not valid UTF-8",
            path.display()
        );
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create database directory {}", parent.display())
            })?;
        }
        let supplied = path;
        let path = &stamp::resolve(supplied)?;
        stamp::refuse_stray_sidecars(supplied, path)?;
        let (mut open_databases, shared) = stamp::open_databases_for(path).await?;
        // Also when the lease is shared: the link can be newer than that.
        stamp::refuse_hard_links(path)?;
        let is_shared = shared.is_some();
        let mut from_turso = false;
        let lease = match shared {
            Some(lease) => lease,
            None => {
                // A database from a newer Velvet is refused before SQLite, or
                // even the lock file, can touch its directory. The check after
                // connecting stays, for a database that this cannot make sense
                // of and for one that this process already has open.
                if let Some(header) = open_databases.header(path)? {
                    check_schema_epoch(header.user_version, Some(path))?;
                }
                let lease = OpenLease::acquire(path)?;
                // Look again under the lock: until then, another process may
                // have created or migrated the database.
                if let Some(header) = open_databases.header(path)? {
                    let stored_epoch = check_schema_epoch(header.user_version, Some(path))?;
                    from_turso = header.writer == stamp::TURSO_VERSION;
                    if stored_epoch < SCHEMA_EPOCH || from_turso {
                        snapshot_before_migration(path, stored_epoch)?;
                    }
                }
                lease
            }
        };
        let conn = Connection::create(&lease, FOREGROUND_STMT_CACHE)
            .with_context(|| format!("failed to open SQLite database {}", path.display()))?;
        if !is_shared {
            open_databases.insert(&lease);
        }
        configure_conn(&conn, true).await?;
        let stamp = read_integer_pragma(&conn, "PRAGMA user_version").await?;
        let stored_epoch = check_schema_epoch(stamp, Some(path))?;
        // Only a failed migration can leave an old database open here, and
        // copying one that is open would unlock it (see `stamp`).
        anyhow::ensure!(
            !is_shared || stored_epoch == SCHEMA_EPOCH,
            "database {} needs a migration but is still open in this process",
            path.display()
        );
        // Foreground writes that collide with a bulk publish wait for its
        // commit (previously they queued on the shared mutex indefinitely).
        conn.busy_timeout(FOREGROUND_BUSY_TIMEOUT)?;

        let this = Self::new(conn, Some(Arc::clone(&lease)));
        this.migrate().await?;
        if from_turso {
            // Dirty page 1 and checkpoint so header offset 96 updates from
            // Turso's `3047000` to bundled SQLite's version; subsequent
            // restarts then leave the pristine pre-upgrade `.pre-<epoch>` copy
            // untouched instead of overwriting it.
            let conn = this.lock_conn().await?;
            let stamp = read_integer_pragma(&conn, "PRAGMA user_version").await?;
            conn.execute(format!("PRAGMA user_version = {stamp}"), ())
                .await?;
            match conn.query("PRAGMA wal_checkpoint(TRUNCATE)", ()).await {
                Ok(mut rows) => {
                    if let Ok(Some(row)) = rows.next().await
                        && row.get::<i64>(0).unwrap_or(0) != 0
                    {
                        tracing::warn!(
                            "post-Turso header checkpoint was busy; header update remains in WAL until next checkpoint"
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "post-Turso header checkpoint failed; header update remains in WAL"
                    );
                }
            }
        }
        open_databases.record_wal(&lease);
        drop(open_databases);
        this.load_caches().await?;
        this.reconcile_works().await?;
        this.know_stored_titles().await?;
        // Connect the bulk writer only after migrations so it never caches a
        // pre-migration schema.
        *this.bulk.conn.lock().await = Some(connect_bulk(&lease).await?);
        Ok(this)
    }

    fn new(conn: Connection, lease: Option<Arc<OpenLease>>) -> Self {
        Self {
            cache: Arc::new(DbCache {
                search: works::search::SearchCache::new(lease.as_ref()),
                ..DbCache::default()
            }),
            bulk: Arc::default(),
            conn: Arc::new(Mutex::new(conn)),
            lease,
            write_gate: Arc::new(Mutex::new(())),
        }
    }

    /// Acquire the writer gate before `conn`, so a foreground write waiting on
    /// an active bulk publish never holds `conn` and stalls foreground reads.
    /// Lock ordering: always `bulk.conn` -> `write_gate` -> `conn`.
    pub(crate) async fn lock_write_conn(&self) -> Result<WriteConn> {
        let _gate = self.write_gate.clone().lock_owned().await;
        let conn = self.lock_conn_owned().await?;
        Ok(WriteConn { conn, _gate })
    }

    /// Run `write` inside one `BEGIN IMMEDIATE` transaction on the foreground
    /// connection while holding `write_gate`, committing on `Ok` and rolling
    /// back on `Err`.
    pub(crate) async fn write_tx<T>(
        &self,
        context: &'static str,
        write: impl AsyncFnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let conn = self.lock_write_conn().await?;
        run_write_tx(&conn, context, write).await
    }

    /// Run `write` inside one `BEGIN IMMEDIATE` transaction on the bulk
    /// connection (or the shared one for in-memory databases), committing on
    /// `Ok` and rolling back on `Err`. Readers on the shared connection see
    /// either the previous snapshot or the whole commit, never a partial one.
    ///
    /// A cancelled caller or failed rollback evicts any connection left inside
    /// an open transaction so a surviving `VelvetDb` clone can never reuse a
    /// dirty bulk connection, and the next publish reconnects cleanly.
    pub(crate) async fn bulk_write_tx<T>(
        &self,
        context: &'static str,
        write: impl AsyncFnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.bulk_write_tx_then(context, write, |value| value).await
    }

    /// [`Self::bulk_write_tx`], then run `publish` on what was written before the
    /// next writer gets the gate, so memory always follows commit order.
    ///
    /// The `publishing` flag stays out of this. Readers use another connection
    /// and would take it for a cancelled commit, and there is no `.await` between
    /// a successful COMMIT and `publish` that a caller could be cancelled at.
    pub(crate) async fn bulk_write_tx_then<T, U>(
        &self,
        context: &'static str,
        write: impl AsyncFnOnce(&Connection) -> Result<T>,
        publish: impl FnOnce(T) -> U,
    ) -> Result<U> {
        let Some(lease) = &self.lease else {
            let conn = self.lock_write_conn().await?;
            return run_write_tx(&conn, context, write).await.map(publish);
        };
        // The connection first: the checkpoint after the last publish can still
        // have it, and foreground writers must not wait for that at the gate.
        let mut guard = self.bulk.conn.clone().lock_owned().await;
        let gate = self.write_gate.clone().lock_owned().await;
        // Heal or evict any leftover open transaction before starting.
        if let Some(conn) = guard.as_ref()
            && !conn.is_autocommit()
            && conn.rollback_sync().is_err()
        {
            *guard = None;
        }
        if guard.is_none() {
            *guard = Some(connect_bulk(lease).await?);
        }
        let mut tx = BulkTxGuard(Some((guard, gate)));
        let result = run_write_tx(tx.conn(), context, write).await.map(publish);
        if let Some((mut guard, gate)) = tx.0.take() {
            if result.is_err() && guard.as_ref().is_some_and(|c| !c.is_autocommit()) {
                tracing::warn!("evicting bulk connection after failed rollback");
                *guard = None;
            } else if result.is_ok() {
                // No `.await` may follow the COMMIT, or a cancelled caller
                // could skip its in-memory publication.
                drop(gate);
                self.bulk.checkpoint_in_background(guard);
            }
        }
        result
    }

    /// Bench/test hook: make `publish_adapter_sync` fail (and roll back)
    /// once it has written `after` item rows. `None` disables it.
    #[doc(hidden)]
    pub fn set_adapter_sync_failpoint(&self, after: Option<usize>) {
        self.cache.failpoints.adapter_sync.set(after);
    }

    /// Bench/test hook: make `apply_local_scan` fail (and roll back) once it
    /// has written `after` file rows. `None` disables it.
    #[doc(hidden)]
    pub fn set_local_scan_failpoint(&self, after: Option<usize>) {
        self.cache.failpoints.local_scan.set(after);
    }

    pub(crate) fn adapter_sync_fail_limit(&self) -> usize {
        self.cache.failpoints.adapter_sync.limit()
    }

    pub(crate) fn local_scan_fail_limit(&self) -> usize {
        self.cache.failpoints.local_scan.limit()
    }

    /// Lock the shared connection, first undoing whatever a cancelled holder
    /// left behind (a dropped request future can stop between any two
    /// awaits): an open transaction is rolled back, and a COMMIT whose cache
    /// publish never ran makes the caches reload from disk.
    pub(crate) async fn lock_conn(&self) -> Result<tokio::sync::MutexGuard<'_, Connection>> {
        let conn = self.conn.lock().await;
        self.recover_if_abandoned(&conn).await?;
        Ok(conn)
    }

    /// [`Self::lock_conn`] for a scan that moves to the blocking pool, and
    /// keeps the connection until it is done even if its caller is cancelled.
    pub(crate) async fn lock_conn_owned(&self) -> Result<tokio::sync::OwnedMutexGuard<Connection>> {
        let conn = self.conn.clone().lock_owned().await;
        self.recover_if_abandoned(&conn).await?;
        Ok(conn)
    }

    async fn recover_if_abandoned(&self, conn: &Connection) -> Result<()> {
        let dangling = !conn.is_autocommit();
        if dangling || self.cache.publishing.load(AtomicOrdering::Acquire) {
            // On failure the marker (open transaction / publishing flag) stays,
            // so the next caller retries the repair instead of using a
            // connection that is mid-transaction or caches that are stale.
            self.recover_cancelled_holder(conn, dangling).await?;
        }
        Ok(())
    }

    async fn recover_cancelled_holder(&self, conn: &Connection, dangling: bool) -> Result<()> {
        if dangling {
            tracing::warn!("rolling back a transaction abandoned by a cancelled database call");
            if let Err(err) = conn.rollback_sync()
                && !conn.is_autocommit()
            {
                return Err(
                    anyhow::Error::new(err).context("failed to roll back an abandoned transaction")
                );
            }
        }
        if self.cache.publishing.load(AtomicOrdering::Acquire) {
            if !dangling {
                // The COMMIT completed but its publish never ran.
                tracing::warn!("reloading caches after a cancelled commit");
                self.reload_caches_from(conn)
                    .await
                    .context("cache reload after a cancelled commit failed")?;
            }
            self.cache.publishing.store(false, AtomicOrdering::Release);
        }
        Ok(())
    }

    async fn reload_caches_from(&self, conn: &Connection) -> Result<()> {
        self.load_caches_from(conn).await?;
        *write(&self.cache.works) = works::load_index(conn).await?;
        write(&self.cache.devices).clear();
        self.cache.invalidate_rails();
        Ok(())
    }

    /// COMMIT, then run `publish` (cache updates) with no await in between.
    /// The `publishing` flag brackets the COMMIT so a cancellation inside it
    /// is detected by the next [`Self::lock_conn`].
    pub(crate) async fn commit_and_publish(
        &self,
        conn: &WriteConn,
        context: &'static str,
        publish: impl FnOnce(),
    ) -> Result<()> {
        self.cache.publishing.store(true, AtomicOrdering::Release);
        let result = commit_or_rollback(conn, context).await;
        if result.is_ok() {
            publish();
        }
        self.cache.publishing.store(false, AtomicOrdering::Release);
        result
    }

    /// Fill the progress + enrollment caches (one scan each at startup).
    async fn load_caches(&self) -> Result<()> {
        let conn = self.lock_conn().await?;
        self.load_caches_from(&conn).await
    }

    async fn load_caches_from(&self, conn: &Connection) -> Result<()> {
        let mut rows = conn
            .query(
                &format!("SELECT {PROGRESS_COLS}, timer_stopped, viewer_id FROM watch_progress"),
                (),
            )
            .await
            .context("failed to load watch progress")?;
        let mut timers = ByViewer::<HashSet<ProgressVersion>>::default();
        let mut progress = ByViewer::<HashMap<String, Vec<WatchProgress>>>::default();
        while let Some(row) = rows.next().await? {
            match raw_row_to_progress(&row) {
                Ok(p) => {
                    let id: String = row.get(11)?;
                    if row.get::<i64>(10)? != 0 {
                        timers.for_id(id.clone()).insert(ProgressVersion::from(&p));
                    }
                    progress
                        .for_id(id)
                        .entry(p.media_id.clone())
                        .or_default()
                        .push(p);
                }
                Err(err) => tracing::warn!(error = %err, "skipping malformed watch_progress row"),
            }
        }
        drop(rows);
        let mut rows = conn
            .query(
                "SELECT token_hash, role, device_id FROM enrolled_devices",
                (),
            )
            .await
            .context("failed to load enrolled devices")?;
        let mut enrolled = HashMap::new();
        let mut enrolled_tvs = HashSet::new();
        while let Some(row) = rows.next().await? {
            let token_hash = row.get::<String>(0)?;
            let device_id = row.get::<Option<String>>(2)?;
            if let Some(id) = &device_id {
                enrolled_tvs.insert(id.clone());
            }
            match (row.get::<String>(1)?.as_str(), device_id) {
                ("remote", _) => {
                    enrolled.insert(token_hash, EnrolledRole::Remote);
                }
                ("tv", Some(id)) => {
                    enrolled.insert(token_hash, EnrolledRole::Tv(id));
                }
                // An unknown role never authenticates.
                _ => tracing::warn!("skipping enrolled device with an invalid role"),
            }
        }
        drop(rows);
        let mut rows = conn
            .query(
                "SELECT title_key, cleared_through, viewer_id FROM history_tombstones",
                (),
            )
            .await
            .context("failed to load history tombstones")?;
        let mut tombstones = ByViewer::<HashMap<String, DateTime<Utc>>>::default();
        while let Some(row) = rows.next().await? {
            let title_key = row.get::<String>(0)?;
            let raw_ts = row.get::<String>(1)?;
            match DateTime::parse_from_rfc3339(&raw_ts) {
                Ok(dt) => {
                    tombstones
                        .for_id(row.get(2)?)
                        .insert(title_key, dt.with_timezone(&Utc));
                }
                Err(err) => {
                    tracing::warn!(
                        title_key = %title_key,
                        error = %err,
                        "skipping malformed history_tombstones row"
                    );
                }
            }
        }
        let saved = saved::load_cache(conn).await?;
        let local_shows = local::load_show_views(conn).await?;
        {
            let mut map = write(&self.cache.progress);
            *write(&self.cache.timer_stops) = timers;
            *map = progress;
        }
        *write(&self.cache.enrolled) = enrolled;
        *write(&self.cache.enrolled_tvs) = enrolled_tvs;
        *write(&self.cache.tombstones) = tombstones;
        *write(&self.cache.saved) = saved;
        *write(&self.cache.local_shows) = local_shows;
        Ok(())
    }

    async fn migrate(&self) -> Result<()> {
        let conn = self.lock_conn().await?;
        let stamp = read_integer_pragma(&conn, "PRAGMA user_version").await?;
        let stored_epoch = check_schema_epoch(stamp, None)?;
        if stored_epoch == SCHEMA_EPOCH
            && Some(stamp) == schema_stamp(&conn).await?
            && migration_rows_present(&conn).await?
            && !works::needs_entity_name_backfill(&conn).await?
        {
            return Ok(());
        }
        // Commit schema creation, compatibility fixups and the fingerprint
        // together. A partial or rolled-back migration is never current.
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let result = async {
            Self::migrate_schema(&conn).await?;
            if let Some(stamp) = schema_stamp(&conn).await? {
                conn.execute(format!("PRAGMA user_version = {stamp}"), ())
                    .await?;
            }
            Ok(())
        }
        .await;
        if let Err(err) = result {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(err);
        }
        commit_or_rollback(&conn, "failed to commit Turso schema migration").await
    }

    async fn migrate_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(viewer::PROGRESS).await?;
        conn.execute_batch(viewer::TOMBSTONES).await?;
        conn.execute_batch(
            r#"
                CREATE TABLE IF NOT EXISTS catalog_items (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_catalog_items_kind ON catalog_items(kind);

                CREATE TABLE IF NOT EXISTS catalog_rails (
                    id TEXT PRIMARY KEY,
                    section TEXT NOT NULL,
                    title TEXT NOT NULL,
                    card_style TEXT NOT NULL,
                    position INTEGER NOT NULL DEFAULT 0,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_catalog_rails_position ON catalog_rails(position);

                CREATE TABLE IF NOT EXISTS devices (
                    device_id TEXT PRIMARY KEY,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS trailer_cache (
                    cache_key TEXT PRIMARY KEY,
                    payload TEXT NOT NULL,
                    fetched_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS brain_kv (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS enrolled_devices (
                    token_hash TEXT PRIMARY KEY,
                    device_name TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    role TEXT NOT NULL DEFAULT 'remote',
                    device_id TEXT
                );

                CREATE TABLE IF NOT EXISTS history_removals (
                    viewer_id TEXT NOT NULL DEFAULT 'household',
                    removal_id TEXT PRIMARY KEY,
                    title_key TEXT NOT NULL,
                    media_id TEXT NOT NULL,
                    rows_json TEXT NOT NULL,
                    cleared_through TEXT NOT NULL,
                    removed_at TEXT NOT NULL,
                    restored INTEGER NOT NULL DEFAULT 0
                );
                "#,
        )
        .await
        .context("failed to migrate Turso schema")?;
        let mut columns = conn
            .query("PRAGMA table_info(enrolled_devices)", ())
            .await?;
        let mut has_role = false;
        let mut has_device_id = false;
        while let Some(row) = columns.next().await? {
            match row.get::<String>(1)?.as_str() {
                "role" => has_role = true,
                "device_id" => has_device_id = true,
                _ => {}
            }
        }
        drop(columns);
        // Existing bearers were issued before TV enrollment and remain phone remotes.
        if !has_role {
            conn.execute(
                "ALTER TABLE enrolled_devices ADD COLUMN role TEXT NOT NULL DEFAULT 'remote'",
                (),
            )
            .await?;
        }
        if !has_device_id {
            conn.execute("ALTER TABLE enrolled_devices ADD COLUMN device_id TEXT", ())
                .await?;
        }
        conn.execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_enrolled_tv ON enrolled_devices(device_id)",
            (),
        )
        .await?;
        let mut tombstone_cols = conn
            .query("PRAGMA table_info(history_tombstones)", ())
            .await?;
        let mut has_tombstone_removal_id = false;
        while let Some(row) = tombstone_cols.next().await? {
            if row.get::<String>(1)?.as_str() == "removal_id" {
                has_tombstone_removal_id = true;
            }
        }
        drop(tombstone_cols);
        if !has_tombstone_removal_id {
            conn.execute(
                "ALTER TABLE history_tombstones ADD COLUMN removal_id TEXT",
                (),
            )
            .await?;
        }
        works::migrate(conn).await?;
        for table in ["watch_progress", "watch_receipts"] {
            let mut cols = conn
                .query(format!("PRAGMA table_info({table})"), ())
                .await?;
            let mut present = false;
            while let Some(row) = cols.next().await? {
                present |= row.get::<String>(1)? == "timer_stopped";
            }
            drop(cols);
            if !present {
                conn.execute(
                    format!(
                        "ALTER TABLE {table} ADD COLUMN timer_stopped INTEGER NOT NULL DEFAULT 0"
                    ),
                    (),
                )
                .await?;
            }
        }
        pins::migrate(conn).await?;
        saved::migrate(conn).await?;
        profiles::migrate(conn).await?;
        radar::migrate(conn).await?;
        reception::migrate(conn).await?;
        speech::migrate(conn).await?;
        conn.execute_batch(plans::SCHEMA)
            .await
            .context("failed to migrate the plan schema")?;
        lenses::init_schema(conn).await?;
        releases::init_schema(conn).await?;
        local::init_schema(conn).await?;
        adapters::init_schema(conn).await?;
        // Legacy private playheads need the shared library metadata above.
        viewer::migrate(conn).await?;
        Ok(())
    }

    pub async fn upsert_watch_progress(&self, progress: &WatchProgress) -> Result<u64> {
        self.know_title(&progress.media_id).await?;
        let conn = self.lock_write_conn().await?;
        self.upsert_watch_progress_locked(&conn, progress).await
    }

    /// Monotonic inbound watch-state import from an external media-server adapter.
    ///
    /// Preserves local completion (`watched = true` is never cleared or rewound),
    /// never rewinds local resume position, and treats undated observations
    /// (`dated = false`) conservatively (insert-if-missing or promote unwatched -> watched).
    pub async fn import_adapter_watch_state(
        &self,
        progress: &WatchProgress,
        dated: bool,
    ) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        viewer::scope(
            HOUSEHOLD_VIEWER.to_owned(),
            self.import_adapter_watch_state_locked(&conn, progress, dated),
        )
        .await
    }

    /// [`Self::import_adapter_watch_state`] for many observations, holding the
    /// connection for at most 256 at a time. Each observation is applied
    /// independently (a failing one is skipped, exactly like individual calls).
    /// Returns how many rows changed.
    pub async fn import_adapter_watch_states(
        &self,
        observations: &[(WatchProgress, bool)],
    ) -> usize {
        viewer::scope(
            HOUSEHOLD_VIEWER.to_owned(),
            self.import_household_observations(observations),
        )
        .await
    }

    async fn import_household_observations(&self, observations: &[(WatchProgress, bool)]) -> usize {
        let mut changed = 0;
        for chunk in observations.chunks(256) {
            let Ok(conn) = self.lock_write_conn().await else {
                continue;
            };
            for (progress, dated) in chunk {
                if let Ok(true) = self
                    .import_adapter_watch_state_locked(&conn, progress, *dated)
                    .await
                {
                    changed += 1;
                }
            }
        }
        changed
    }

    async fn import_adapter_watch_state_locked(
        &self,
        conn: &WriteConn,
        progress: &WatchProgress,
        dated: bool,
    ) -> Result<bool> {
        let season = progress.season.map(i64::from).unwrap_or(-1);
        let episode = progress.episode.map(i64::from).unwrap_or(-1);
        let existing =
            {
                let mut rows = conn
                .prepare_cached(
                    "SELECT media_id, kind, title, season, episode, position_secs, duration_secs,
                            percent, watched, last_played
                     FROM watch_progress
                     WHERE media_id = ?1 AND season = ?2 AND episode = ?3 AND viewer_id = ?4",
                )
                .await?
                .query((progress.media_id.as_str(), season, episode, viewer::current()))
                .await?;
                match rows.next().await? {
                    Some(row) => Some(raw_row_to_progress(&row)?),
                    None => None,
                }
            };
        let Some(local) = existing else {
            return Ok(self.upsert_watch_progress_locked(conn, progress).await? > 0);
        };
        if local.watched {
            return Ok(false);
        }
        if progress.watched {
            let mut merged = progress.clone();
            merged.watched = true;
            merged.position_secs = local.position_secs.max(progress.position_secs);
            merged.duration_secs = progress.duration_secs.or(local.duration_secs);
            merged.percent = local.percent.max(progress.percent).max(100.0);
            merged.last_played = if dated {
                local.last_played.max(progress.last_played)
            } else {
                local.last_played
            };
            return Ok(self.upsert_watch_progress_locked(conn, &merged).await? > 0);
        }
        if dated
            && progress.last_played >= local.last_played
            && progress.position_secs > local.position_secs + 1.0
        {
            let mut merged = progress.clone();
            merged.watched = false;
            merged.duration_secs = progress.duration_secs.or(local.duration_secs);
            merged.percent = local.percent.max(progress.percent);
            merged.last_played = local.last_played.max(progress.last_played);
            return Ok(self.upsert_watch_progress_locked(conn, &merged).await? > 0);
        }
        Ok(false)
    }

    /// Single legacy upsert on a locked connection, dual-written into the
    /// Foundation 1 receipt projection in the same transaction. Proven no-ops
    /// (per the authoritative progress cache) skip the transaction.
    pub(crate) async fn upsert_watch_progress_locked(
        &self,
        conn: &WriteConn,
        progress: &WatchProgress,
    ) -> Result<u64> {
        viewer::writable(conn, &viewer::current()).await?;
        if let Some(cleared_through) = self.cache.tombstone(&progress.media_id)
            && progress.last_played <= cleared_through
        {
            return Ok(0);
        }
        // Read-only fast path: the progress cache is authoritative, so a
        // write it proves stale or identical touches neither store. Every
        // mutation below runs inside the dual-write transaction.
        if !works::predicts_change(&self.cache, progress) {
            return Ok(0);
        }
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin watch progress transaction")?;
        let mut bridge = works::LegacyBridge::new();
        let result: Result<u64> = async {
            let changed = upsert_watch_progress_conn(conn, progress, false).await?;
            if changed > 0 {
                bridge.note_written(progress);
                bridge.flush(conn, &self.cache).await?;
                self.write_part_bookmark(conn, &bridge, progress, None)
                    .await?;
            }
            Ok(changed)
        }
        .await;
        match result {
            Ok(changed) => {
                self.commit_and_publish(
                    conn,
                    "failed to commit watch progress transaction",
                    || {
                        if changed > 0 {
                            self.cache.store_progress(progress, &bridge);
                        }
                        bridge.publish(&self.cache);
                    },
                )
                .await?;
                Ok(changed)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// Atomically upsert a batch of watch progress entries inside a single
    /// write transaction, returning how many rows were inserted or updated.
    /// A unit whose viewer playhead holds a newer fenced receipt is skipped;
    /// that check runs inside the same `BEGIN IMMEDIATE` transaction as the
    /// upserts, so no live write can slip between them.
    pub async fn upsert_watch_progress_batch(&self, items: &[WatchProgress]) -> Result<u64> {
        if items.is_empty() {
            return Ok(0);
        }
        if let Some(item) = items.iter().find(|p| imdb::is_imdb_only(&p.media_id)) {
            self.know_title(&item.media_id).await?;
        }
        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &viewer::current()).await?;
        let eligible: Vec<&WatchProgress> = items
            .iter()
            .filter(|progress| {
                self.cache
                    .tombstone(&progress.media_id)
                    .is_none_or(|cleared_through| progress.last_played > cleared_through)
            })
            .collect();
        if eligible.is_empty() {
            return Ok(0);
        }
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin watch progress batch transaction")?;
        let mut bridge = works::LegacyBridge::new();
        let result: Result<(u64, Vec<&WatchProgress>)> = async {
            let fence = works::playheads::ReceiptFence::scan(&conn, &self.cache).await?;
            let mut changed = 0u64;
            let mut written = Vec::new();
            // Choose one winner per unit before writing. Compare with committed
            // rows under the same writer gate so splitting or replaying batches
            // cannot demote a tie. Live edits use a separate write path.
            let mut winners = Vec::<&WatchProgress>::new();
            let mut indices = HashMap::new();
            for row in eligible
                .into_iter()
                .filter(|p| fence.admits(p, &self.cache))
            {
                let key = (&row.media_id, row.season, row.episode);
                let index = *indices.entry(key).or_insert(winners.len());
                if index == winners.len() {
                    winners.push(row);
                } else if import_order(row, winners[index]).is_gt() {
                    winners[index] = row;
                }
            }
            {
                let map = read(&self.cache.progress);
                winners.retain(|row| {
                    map.get(&row.media_id)
                        .and_then(|rows| {
                            rows.iter()
                                .find(|r| r.season == row.season && r.episode == row.episode)
                        })
                        .is_none_or(|old| import_order(row, old).is_gt())
                });
            }
            for progress in winners {
                let n = upsert_watch_progress_conn(&conn, progress, false).await?;
                if n > 0 {
                    written.push(progress);
                    bridge.note_written(progress);
                }
                changed += n;
            }
            bridge.flush(&conn, &self.cache).await?;
            for row in &written {
                self.write_part_bookmark(&conn, &bridge, row, None).await?;
            }
            Ok((changed, written))
        }
        .await;
        match result {
            Ok((changed, written)) => {
                self.commit_and_publish(
                    &conn,
                    "failed to commit watch progress batch transaction",
                    || {
                        self.cache.store_progress_many(&written, &bridge);
                        bridge.publish(&self.cache);
                    },
                )
                .await?;
                Ok(changed)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// Most recent history-removal cutoff for `media_id`'s title, if any.
    pub fn history_tombstone(&self, media_id: &str) -> Option<DateTime<Utc>> {
        self.cache.tombstone(media_id)
    }

    /// Every stored progress row of `media_id`'s title across its spellings
    /// (`series:` / `anime:` / `tv:` aliases, and its IMDb id), as stored (not
    /// normalized).
    pub fn title_watch_progress(&self, media_id: &str) -> Vec<WatchProgress> {
        let map = read(&self.cache.progress);
        self.cache
            .spellings(media_id)
            .iter()
            .filter_map(|s| map.get(s))
            .flatten()
            .cloned()
            .collect()
    }

    /// [`Self::title_watch_progress`] of many titles in order, each row
    /// normalized for its own kind and then for the title's. Memory only, but
    /// for the first title known by an IMDb id alone.
    pub async fn watch_progress_for_titles(
        &self,
        titles: &[(&str, MediaKind)],
    ) -> Result<Vec<Vec<WatchProgress>>> {
        if let Some((id, _)) = titles.iter().find(|(id, _)| imdb::is_imdb_only(id)) {
            self.know_title(id).await?;
        }
        Ok(titles
            .iter()
            .map(|(id, kind)| {
                let mut rows = self.title_watch_progress(id);
                for row in &mut rows {
                    self.normalize_watched(row, None);
                    self.normalize_watched(row, Some(*kind));
                }
                rows
            })
            .collect())
    }

    /// Every stored progress row covering a work across its native spellings
    /// (`work:`, `al:`, `mal:`) plus confirmed TMDb crosswalk spans (mapped to
    /// `season = 1, episode = unit`).
    pub async fn work_unit_progress_coords(
        &self,
        media_id: &str,
        work_id: Option<i64>,
    ) -> Result<Vec<(Option<u16>, Option<u16>)>> {
        let mut coords: HashSet<(Option<u16>, Option<u16>)> = self
            .title_watch_progress(media_id)
            .into_iter()
            .map(|r| (r.season, r.episode))
            .collect();
        let resolved_work = work_id
            .filter(|&w| w > 0)
            .or_else(|| self.native_work_for_key(media_id));
        if let Some(wid) = resolved_work {
            let mut spellings = HashSet::new();
            spellings.insert(format!("work:{wid}"));
            let aliases = self.get_aliases_for_work(wid).await?;
            for alias in &aliases {
                if alias.state != velvet_proto::works::AliasState::Confirmed {
                    continue;
                }
                match alias.namespace.as_str() {
                    "anilist" => {
                        spellings.insert(format!("al:{}", alias.external_id));
                    }
                    "mal" => {
                        spellings.insert(format!("mal:{}", alias.external_id));
                    }
                    "tmdb" if alias.entity_kind == "movie" => {
                        spellings.insert(format!("movie:{}", alias.external_id));
                    }
                    _ => {}
                }
            }
            {
                let map = read(&self.cache.progress);
                for spelling in &spellings {
                    for row in map.get(spelling).into_iter().flatten() {
                        coords.insert((row.season, row.episode));
                    }
                }
            }
            if let Ok(overlay) = self.legacy_overlay(&[wid]).await
                && let Some(units) = overlay.get(&wid)
            {
                for &unit in units.keys() {
                    if let Ok(ep) = u16::try_from(unit) {
                        coords.insert((Some(1), Some(ep)));
                    }
                }
            }
        }
        let mut out: Vec<_> = coords.into_iter().collect();
        out.sort_unstable();
        Ok(out)
    }

    /// Delete the progress rows of `units` (`(season, episode)`, `(None, None)`
    /// for a movie) under every spelling of `media_id`'s title, returning the
    /// rows removed. Unlike [`Self::remove_history`] this writes no tombstone
    /// and no undo snapshot: an "unmark watched" never blocks a later play or
    /// mark. The receipt projection of every affected title is rebuilt in the
    /// same transaction from the rows that survive, so work-native views (anime
    /// units, Up Next) drop the deleted units too.
    pub async fn delete_watch_progress_units(
        &self,
        media_id: &str,
        units: &[(Option<u16>, Option<u16>)],
    ) -> Result<Vec<WatchProgress>> {
        self.delete_watch_progress_units_for_work(media_id, None, units)
            .await
    }

    /// Same as [`Self::delete_watch_progress_units`], additionally resolving
    /// confirmed work aliases (`work:`, `al:`, `mal:`, `movie:`) and confirmed
    /// TMDb TV crosswalk coordinates so an unmark clears every identity storing
    /// the same unit.
    pub async fn delete_watch_progress_units_for_work(
        &self,
        media_id: &str,
        work_id: Option<i64>,
        units: &[(Option<u16>, Option<u16>)],
    ) -> Result<Vec<WatchProgress>> {
        if units.is_empty() {
            return Ok(Vec::new());
        }
        type UnitCoord = (Option<u16>, Option<u16>);
        let targets: HashSet<UnitCoord> = units.iter().copied().collect();
        let mut targets_by_spelling: HashMap<String, HashSet<UnitCoord>> = HashMap::new();
        for spelling in self.cache.spellings(media_id) {
            targets_by_spelling
                .entry(spelling)
                .or_default()
                .extend(targets.iter().copied());
        }

        // Resolve confirmed aliases + TMDb crosswalk coordinates for native works.
        let resolved_work = work_id
            .filter(|&w| w > 0)
            .or_else(|| self.native_work_for_key(media_id));
        if let Some(wid) = resolved_work {
            targets_by_spelling
                .entry(format!("work:{wid}"))
                .or_default()
                .extend(targets.iter().copied());
            let aliases = self.get_aliases_for_work(wid).await?;
            for alias in aliases
                .into_iter()
                .filter(|a| a.state == velvet_proto::works::AliasState::Confirmed)
            {
                match alias.namespace.as_str() {
                    "anilist" => {
                        targets_by_spelling
                            .entry(format!("al:{}", alias.external_id))
                            .or_default()
                            .extend(targets.iter().copied());
                    }
                    "mal" => {
                        targets_by_spelling
                            .entry(format!("mal:{}", alias.external_id))
                            .or_default()
                            .extend(targets.iter().copied());
                    }
                    "tmdb" if alias.entity_kind == "movie" && targets.contains(&(None, None)) => {
                        targets_by_spelling
                            .entry(format!("movie:{}", alias.external_id))
                            .or_default()
                            .insert((None, None));
                    }
                    "tmdb" if alias.entity_kind == "tv" && alias.provenance == "crosswalk" => {
                        let Ok(tmdb) = alias.external_id.parse::<u64>() else {
                            continue;
                        };
                        let legacy_spellings = self.cache.spellings(&format!("series:{tmdb}"));
                        let map = read(&self.cache.progress);
                        for spelling in legacy_spellings {
                            for row in map.get(&spelling).into_iter().flatten() {
                                let (Some(season), Some(episode)) = (row.season, row.episode)
                                else {
                                    continue;
                                };
                                let Some(unit) =
                                    crosswalk_span_unit(alias.span.as_ref(), season, episode)
                                else {
                                    continue;
                                };
                                let Ok(unit_ep) = u16::try_from(unit) else {
                                    continue;
                                };
                                if targets.contains(&(Some(1), Some(unit_ep))) {
                                    targets_by_spelling
                                        .entry(spelling.clone())
                                        .or_default()
                                        .insert((Some(season), Some(episode)));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &viewer::current()).await?;
        // Group spellings by their canonical history key so each touched title
        // clears and re-projects all of its own survivors together.
        let mut spellings_by_title: HashMap<String, Vec<String>> = HashMap::new();
        for spelling in targets_by_spelling.keys() {
            let tk = canonical_history_key(spelling);
            let entry = spellings_by_title.entry(tk).or_default();
            for s in title_spellings(spelling) {
                if !entry.contains(&s) {
                    entry.push(s);
                }
            }
        }

        let (deleted, affected_titles) = {
            let map = read(&self.cache.progress);
            let mut deleted = Vec::new();
            let mut affected: Vec<(String, Vec<String>, Vec<WatchProgress>)> = Vec::new();
            for (tk, spellings) in spellings_by_title {
                let mut title_deleted = false;
                let mut title_survivors = Vec::new();
                for spelling in &spellings {
                    let spelling_targets = targets_by_spelling.get(spelling);
                    for row in map.get(spelling).into_iter().flatten() {
                        if spelling_targets.is_some_and(|t| {
                            t.contains(&(row.season, row.episode))
                                || (is_native_media_id(spelling)
                                    && row.episode.is_some()
                                    && matches!(row.season, None | Some(1))
                                    && (t.contains(&(None, row.episode))
                                        || t.contains(&(Some(1), row.episode))))
                        }) {
                            deleted.push(row.clone());
                            title_deleted = true;
                        } else {
                            title_survivors.push(row.clone());
                        }
                    }
                }
                if title_deleted {
                    affected.push((tk, spellings, title_survivors));
                }
            }
            (deleted, affected)
        };
        if deleted.is_empty() {
            return Ok(deleted);
        }
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin watch progress delete transaction")?;
        let mut bridge = works::LegacyBridge::new();
        let result: Result<()> = async {
            for row in &deleted {
                self.write_part_bookmark(&conn, &bridge, row, None).await?;
                conn.prepare_cached(
                    "DELETE FROM watch_progress WHERE media_id = ?1 AND season = ?2 AND episode = ?3 AND viewer_id = ?4",
                )
                .await
                .context("failed to prepare watch progress delete")?
                .execute((
                    row.media_id.clone(),
                    row.season.map_or(-1, i64::from),
                    row.episode.map_or(-1, i64::from),
                    viewer::current(),
                ))
                .await
                .context("failed to delete watch progress row")?;
            }
            // Projection: clear every affected title's projected receipts, then
            // re-project every surviving row of its spellings. No tombstone is
            // written.
            let now = Utc::now();
            for (tk, spellings, survivors) in &affected_titles {
                bridge.note_cleared(tk, spellings, now);
                for row in survivors {
                    bridge.note_progress(row, self.cache.timer_stopped(row));
                }
            }
            bridge.flush(&conn, &self.cache).await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                self.commit_and_publish(
                    &conn,
                    "failed to commit watch progress delete transaction",
                    || {
                        let mut map = write(&self.cache.progress);
                        let mut timers = write(&self.cache.timer_stops);
                        for row in &deleted {
                            timers.remove(&ProgressVersion::from(row));
                            if let Some(rows) = map.get_mut(&row.media_id) {
                                rows.retain(|r| {
                                    !(r.season == row.season && r.episode == row.episode)
                                });
                                if rows.is_empty() {
                                    map.remove(&row.media_id);
                                }
                            }
                        }
                        drop(timers);
                        drop(map);
                        bridge.publish(&self.cache);
                    },
                )
                .await?;
                Ok(deleted)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// Apply thresholds to a stored row unless this exact receipt was a timer stop.
    pub fn normalize_watched(&self, row: &mut WatchProgress, kind: Option<MediaKind>) {
        self.cache.normalize_watched(row, kind);
    }

    pub async fn watch_progress(
        &self,
        media_id: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Result<Option<WatchProgress>> {
        Ok(self.cache.exact_progress(media_id, season, episode))
    }

    /// Returns all per-episode progress rows for a TV/Anime show by TMDb ID
    /// (matching `series:<id>`, `anime:<id>`, and legacy `tv:<id>`), ordered by
    /// season then episode.
    pub async fn series_watch_progress(&self, tmdb_id: u64) -> Result<Vec<WatchProgress>> {
        self.show_watch_progress(&tmdb_id.to_string()).await
    }

    /// [`Self::series_watch_progress`] by the raw id that follows `series:`:
    /// a TMDb number, or `tt…` for a show known only by its IMDb id. Rows under
    /// the show's other id are included.
    pub async fn show_watch_progress(&self, raw_id: &str) -> Result<Vec<WatchProgress>> {
        let media_id = format!("series:{raw_id}");
        self.know_title(&media_id).await?;
        let mut out: Vec<WatchProgress> = self
            .title_watch_progress(&media_id)
            .into_iter()
            .filter(|r| r.season.is_some() && r.episode.is_some())
            .collect();
        out.sort_by_key(|p| (p.season, p.episode));
        for p in &mut out {
            self.normalize_watched(p, None);
        }
        Ok(out)
    }

    /// Latest progress for any media kind. Movies use their single
    /// `season = -1` row; TV/Anime return the most recently played episode row
    /// across both the `series:<id>` and `anime:<id>` spellings. Served from
    /// the in-memory progress cache (no SQL).
    pub async fn latest_media_progress(
        &self,
        media_id: &str,
        kind: MediaKind,
    ) -> Result<Option<WatchProgress>> {
        let map = read(&self.cache.progress);
        Ok(self.cache.latest_progress(&map, media_id, kind))
    }

    /// Batched [`Self::latest_media_progress`] preserving movie `season = -1`
    /// semantics, TV/Anime `series:` / `anime:` aliases and deterministic
    /// alias-priority tie-breaking. Keyed by requested media id; items without
    /// progress are absent. Pure memory lookups.
    pub async fn latest_progress_for_ids(
        &self,
        items: &[(String, MediaKind)],
    ) -> Result<HashMap<String, WatchProgress>> {
        let map = read(&self.cache.progress);
        let mut out = HashMap::new();
        if map.is_empty() {
            return Ok(out);
        }
        for (id, kind) in items {
            if out.contains_key(id) {
                continue;
            }
            if let Some(progress) = self.cache.latest_progress(&map, id, *kind) {
                out.insert(id.clone(), progress);
            }
        }
        Ok(out)
    }

    /// Attach the latest watch progress to every item using batched queries.
    pub async fn attach_latest_progress(&self, items: &mut [MediaItem]) -> Result<()> {
        if let Some(item) = items.iter().find(|i| imdb::is_imdb_only(&i.id)) {
            self.know_title(&item.id).await?;
        }
        self.attach_latest_progress_now(items);
        Ok(())
    }

    /// Synchronous core of [`Self::attach_latest_progress`] (memory only).
    fn attach_latest_progress_now(&self, items: &mut [MediaItem]) {
        // The same warm catalog card can be served to several viewers. A
        // miss for this viewer must also remove every previous projection.
        items.iter_mut().for_each(clear_catalog_progress);
        self.stamp_saved_items(items);
        let map = read(&self.cache.progress);
        if map.is_empty() {
            return;
        }
        for item in items.iter_mut() {
            if let Some(progress) = self.cache.latest_progress(&map, &item.id, item.kind) {
                item.progress = Some(progress);
            }
        }
    }

    pub async fn upsert_catalog_item(&self, item: &MediaItem) -> Result<()> {
        self.upsert_catalog_item_observed(item, Utc::now()).await
    }

    pub async fn upsert_catalog_item_observed(
        &self,
        item: &MediaItem,
        observed_at: DateTime<Utc>,
    ) -> Result<()> {
        let observed_at = observed_at.to_rfc3339();
        let conn = self.lock_write_conn().await?;
        let items = std::slice::from_ref(item);
        if !works::catalog_may_promote(&self.cache, items) {
            upsert_catalog_items_conn(
                &conn,
                &self.cache,
                items,
                &Utc::now().to_rfc3339(),
                &observed_at,
                false,
            )
            .await?;
            return Ok(());
        }
        // A tv-domain legacy title: decide anime promotion from the merged
        // item, atomically with the catalog write.
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin catalog upsert")?;
        let result = async {
            let merged = upsert_catalog_items_conn(
                &conn,
                &self.cache,
                items,
                &Utc::now().to_rfc3339(),
                &observed_at,
                false,
            )
            .await?;
            works::promote_catalog_domains(&conn, &self.cache, &merged).await
        }
        .await;
        match result {
            Ok(pending) => {
                self.commit_and_publish(&conn, "failed to commit catalog upsert", || {
                    pending.publish(&self.cache)
                })
                .await
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// Upsert a page of items under one lock and one transaction (feed pages
    /// write 20-100 rows per request), merging with any existing hydrated rows
    /// so bare feed/search entries never wipe IMDb IDs, logos, trailers, or
    /// other enriched metadata. Returns the merged items (as persisted) in
    /// input order so callers can serve the enriched copies.
    pub async fn upsert_catalog_items(&self, items: &[MediaItem]) -> Result<Vec<MediaItem>> {
        self.upsert_catalog_items_observed(items, Utc::now()).await
    }

    pub async fn upsert_catalog_items_observed(
        &self,
        items: &[MediaItem],
        observed_at: DateTime<Utc>,
    ) -> Result<Vec<MediaItem>> {
        let merged = self.upsert_catalog_page(items, observed_at, None).await?;
        Ok(merged.unwrap_or_default())
    }

    /// [`Self::upsert_catalog_items_observed`] for cards of a custom addon,
    /// together with the `artwork:src:*` rows their Brain artwork paths need.
    /// All of it is written, or, when `current` turns false before the commit,
    /// none of it, and the answer is `None`. Artwork of another host never
    /// stays in these rows: its URL can carry the addon's keys.
    pub async fn upsert_addon_catalog_items(
        &self,
        items: &[MediaItem],
        artwork_sources: &[(String, String)],
        observed_at: DateTime<Utc>,
        current: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Option<Vec<MediaItem>>> {
        let addon = AddonCatalogWrite {
            artwork_sources,
            current,
        };
        self.upsert_catalog_page(items, observed_at, Some(addon))
            .await
    }

    async fn upsert_catalog_page(
        &self,
        items: &[MediaItem],
        observed_at: DateTime<Utc>,
        addon: Option<AddonCatalogWrite<'_>>,
    ) -> Result<Option<Vec<MediaItem>>> {
        let is_current = || addon.as_ref().is_none_or(|addon| (addon.current)());
        if items.is_empty() {
            return Ok(is_current().then(Vec::new));
        }
        let observed_at = observed_at.to_rfc3339();
        let conn = self.lock_write_conn().await?;
        if !is_current() {
            return Ok(None);
        }
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin catalog upsert")?;
        let result = async {
            let now = Utc::now().to_rfc3339();
            if let Some(addon) = &addon {
                insert_kv_if_absent(&conn, addon.artwork_sources, &now).await?;
            }
            let merged = upsert_catalog_items_conn(
                &conn,
                &self.cache,
                items,
                &now,
                &observed_at,
                addon.is_some(),
            )
            .await?;
            let pending = works::promote_catalog_domains(&conn, &self.cache, &merged).await?;
            Ok::<_, anyhow::Error>((merged, pending))
        }
        .await;
        match result {
            Ok(_) if !is_current() => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Ok(None)
            }
            Ok((merged, pending)) => {
                self.commit_and_publish(&conn, "failed to commit catalog upsert", || {
                    pending.publish(&self.cache)
                })
                .await?;
                Ok(Some(merged))
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    pub async fn get_catalog_item(&self, id: &str) -> Result<Option<MediaItem>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT payload FROM catalog_items WHERE id = ?1",
                (id.to_string(),),
            )
            .await
            .context("failed to fetch catalog item")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let payload: String = row.get(0)?;
        let mut item = decode_catalog_item(&payload)
            .with_context(|| format!("catalog item {id} contains invalid JSON"))?;
        self.stamp_saved_item(&mut item);
        Ok(Some(item))
    }

    /// Fetch existing catalog items by id, skipping individually malformed payloads.
    pub async fn get_catalog_items(&self, ids: &[&str]) -> Result<HashMap<String, MediaItem>> {
        self.get_catalog_items_with_invalid(ids)
            .await
            .map(|(items, _)| items)
    }

    /// Batch lookup for callers that must distinguish a missing row from an unreadable one.
    pub async fn get_catalog_items_with_invalid(
        &self,
        ids: &[&str],
    ) -> Result<(HashMap<String, MediaItem>, HashSet<String>)> {
        let (mut items, invalid) = self.get_catalog_items_with_raw_artwork(ids).await?;
        items.values_mut().for_each(drop_foreign_artwork);
        Ok((items, invalid))
    }

    /// [`Self::get_catalog_items_with_invalid`] with artwork URLs as stored.
    /// Only for a caller that turns them into Brain paths: they can carry the
    /// keys of a custom addon.
    pub async fn get_catalog_items_with_raw_artwork(
        &self,
        ids: &[&str],
    ) -> Result<(HashMap<String, MediaItem>, HashSet<String>)> {
        let mut unique = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut out = HashMap::with_capacity(unique.len());
        let mut invalid = HashSet::new();
        if unique.is_empty() {
            return Ok((out, invalid));
        }
        let conn = self.lock_conn().await?;
        for chunk in unique.chunks(500) {
            let sql = format!(
                "SELECT id, payload FROM catalog_items WHERE id {}",
                in_clause(chunk.len())
            );
            let params: Vec<TursoValue> = chunk
                .iter()
                .map(|&id| TursoValue::Text(id.into()))
                .collect();
            let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
            while let Some(row) = rows.next().await? {
                let id: String = row.get(0)?;
                if let Ok(payload) = row.get::<String>(1)
                    && let Ok(mut item) = serde_json::from_str::<MediaItem>(&payload)
                {
                    clear_catalog_progress(&mut item);
                    out.insert(id, item);
                } else {
                    invalid.insert(id);
                }
            }
        }
        Ok((out, invalid))
    }

    pub async fn search_catalog(
        &self,
        query: &str,
        kind: Option<MediaKind>,
        limit: usize,
    ) -> Result<Vec<MediaItem>> {
        let needle = format!("%{}%", query.to_lowercase());
        let conn = self.lock_conn().await?;
        let mut rows = if let Some(kind) = kind {
            conn.query(
                r#"
                    SELECT payload FROM catalog_items
                    WHERE lower(json_extract(payload, '$.title')) LIKE ?1 AND kind = ?2
                    ORDER BY updated_at DESC LIMIT ?3
                    "#,
                (needle, kind.as_str().to_string(), limit as i64),
            )
            .await?
        } else {
            conn.query(
                r#"
                    SELECT payload FROM catalog_items
                    WHERE lower(json_extract(payload, '$.title')) LIKE ?1
                    ORDER BY updated_at DESC LIMIT ?2
                    "#,
                (needle, limit as i64),
            )
            .await?
        };
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let payload: String = row.get(0)?;
            out.push(decode_catalog_item(&payload).context("catalog item contains invalid JSON")?);
        }
        Ok(out)
    }

    pub async fn upsert_home_rail(&self, rail: &HomeRail, position: i64) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin home rail transaction")?;
        let mut promoted = works::PendingIndex::default();
        let result: Result<()> = async {
            let merged_items = upsert_catalog_items_conn(&conn, &self.cache, &rail.items, &now, &now, false).await?;
            promoted = works::promote_catalog_domains(&conn, &self.cache, &merged_items).await?;
            let merged_rail = HomeRail {
                items: merged_items,
                ..rail.clone()
            };
            conn.execute(
                r#"
                INSERT INTO catalog_rails(id, section, title, card_style, position, payload, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(id) DO UPDATE SET
                    section = excluded.section,
                    title = excluded.title,
                    card_style = excluded.card_style,
                    position = excluded.position,
                    payload = excluded.payload,
                    updated_at = excluded.updated_at
                "#,
                (
                    merged_rail.id.clone(),
                    merged_rail.section.clone(),
                    merged_rail.title.clone(),
                    card_style_str(merged_rail.card_style).to_string(),
                    position,
                    serde_json::to_string(&merged_rail).context("failed to encode home rail")?,
                    now,
                ),
            )
            .await
            .context("failed to upsert catalog rail")?;
            Ok(())
        }
        .await;
        let outcome = match result {
            Ok(()) => {
                self.commit_and_publish(&conn, "failed to commit home rail transaction", || {
                    promoted.publish(&self.cache)
                })
                .await
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        };
        self.cache.invalidate_rails();
        outcome
    }

    pub async fn replace_demo_with_warm_rail(
        &self,
        rail: &HomeRail,
        position: i64,
        demo_rail_id: &str,
    ) -> Result<()> {
        self.replace_demo_with_warm_rail_observed(rail, position, demo_rail_id, Utc::now())
            .await
    }

    pub async fn replace_demo_with_warm_rail_observed(
        &self,
        rail: &HomeRail,
        position: i64,
        demo_rail_id: &str,
        observed_at: DateTime<Utc>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin warm rail transaction")?;
        let mut promoted = works::PendingIndex::default();
        let result: Result<()> = async {
            let merged_items = upsert_catalog_items_conn(&conn, &self.cache, &rail.items, &now, &observed_at.to_rfc3339(), false).await?;
            promoted = works::promote_catalog_domains(&conn, &self.cache, &merged_items).await?;
            let merged_rail = HomeRail {
                items: merged_items,
                ..rail.clone()
            };
            let rail_payload =
                serde_json::to_string(&merged_rail).context("failed to encode home rail")?;
            conn.execute(
                r#"
                INSERT INTO catalog_rails(id, section, title, card_style, position, payload, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(id) DO UPDATE SET
                    section = excluded.section,
                    title = excluded.title,
                    card_style = excluded.card_style,
                    position = excluded.position,
                    payload = excluded.payload,
                    updated_at = excluded.updated_at
                "#,
                (
                    merged_rail.id.clone(),
                    merged_rail.section.clone(),
                    merged_rail.title.clone(),
                    card_style_str(merged_rail.card_style).to_string(),
                    position,
                    rail_payload,
                    now,
                ),
            )
            .await
            .context("failed to upsert catalog rail")?;
            conn.execute(
                "DELETE FROM catalog_rails WHERE id = ?1",
                (demo_rail_id.to_string(),),
            )
            .await
            .context("failed to delete demo rail")?;
            Ok(())
        }
        .await;
        let outcome = match result {
            Ok(()) => {
                self.commit_and_publish(&conn, "failed to commit warm rail transaction", || {
                    promoted.publish(&self.cache)
                })
                .await
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        };
        // Invalidate even on failure: a failed COMMIT leaves state unknown.
        self.cache.invalidate_rails();
        outcome
    }

    pub async fn catalog_rail_count(&self) -> Result<u64> {
        if let Some(count) = *read(&self.cache.rail_count) {
            return Ok(count);
        }
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query("SELECT COUNT(*) FROM catalog_rails", ())
            .await
            .context("failed to count catalog rails")?;
        let row = rows
            .next()
            .await?
            .ok_or_else(|| anyhow!("count query returned no rows"))?;
        let count = row.get::<i64>(0)? as u64;
        *write(&self.cache.rail_count) = Some(count);
        Ok(count)
    }

    /// Warm catalog rails in `position, id` order (cached until a rail write).
    async fn catalog_rails(&self) -> Result<Arc<Vec<HomeRail>>> {
        if let Some(rails) = read(&self.cache.rails).clone() {
            return Ok(rails);
        }
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT payload FROM catalog_rails ORDER BY position ASC, id ASC",
                (),
            )
            .await
            .context("failed to read warm catalog rails")?;
        let mut rails = Vec::new();
        while let Some(row) = rows.next().await? {
            let payload: String = row.get(0)?;
            let mut rail = serde_json::from_str::<HomeRail>(&payload)
                .context("catalog rail contains invalid JSON")?;
            for item in &mut rail.items {
                clear_catalog_progress(item);
                drop_foreign_artwork(item);
            }
            rails.push(rail);
        }
        let rails = Arc::new(rails);
        *write(&self.cache.rails) = Some(rails.clone());
        *write(&self.cache.rail_count) = Some(rails.len() as u64);
        Ok(rails)
    }

    pub async fn register_device(&self, profile: &DeviceProfile) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            r#"
                INSERT INTO devices(device_id, payload, updated_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(device_id) DO UPDATE SET
                    payload = excluded.payload,
                    updated_at = excluded.updated_at
                "#,
            (
                profile.device_id.clone(),
                serde_json::to_string(profile).context("failed to encode device profile")?,
                Utc::now().to_rfc3339(),
            ),
        )
        .await
        .context("failed to register device")?;
        let mut devices = write(&self.cache.devices);
        if devices.len() >= DEVICE_MEMO_CAPACITY {
            devices.clear();
        }
        devices.insert(profile.device_id.clone(), Some(profile.clone()));
        Ok(())
    }

    pub async fn get_device(&self, device_id: &str) -> Result<Option<DeviceProfile>> {
        if let Some(hit) = read(&self.cache.devices).get(device_id) {
            return Ok(hit.clone());
        }
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT payload FROM devices WHERE device_id = ?1",
                (device_id.to_string(),),
            )
            .await
            .context("failed to fetch device")?;
        let profile = match rows.next().await? {
            Some(row) => {
                let payload: String = row.get(0)?;
                Some(
                    serde_json::from_str::<DeviceProfile>(&payload)
                        .with_context(|| format!("device {device_id} contains invalid JSON"))?,
                )
            }
            None => None,
        };
        let mut devices = write(&self.cache.devices);
        if devices.len() >= DEVICE_MEMO_CAPACITY {
            devices.clear();
        }
        devices.insert(device_id.to_string(), profile.clone());
        Ok(profile)
    }

    pub async fn devices(&self) -> Result<Vec<DeviceProfile>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query("SELECT payload FROM devices ORDER BY updated_at DESC", ())
            .await
            .context("failed to list devices")?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let payload: String = row.get(0)?;
            out.push(serde_json::from_str(&payload).context("device contains invalid JSON")?);
        }
        Ok(out)
    }

    /// Forget just this screen. A TV can register again under the same ID,
    /// so its viewer default and capability judgments must go with it.
    pub async fn delete_device(&self, device_id: &str) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let result = async {
            conn.execute(
                "DELETE FROM profile_defaults WHERE device_id=?1",
                [device_id],
            )
            .await?;
            conn.execute("DELETE FROM radar_results WHERE device_id=?1", [device_id])
                .await?;
            conn.execute(
                "DELETE FROM brain_kv WHERE key=?1",
                [device_override_key(device_id)],
            )
            .await?;
            conn.execute("DELETE FROM devices WHERE device_id=?1", [device_id])
                .await
                .context("failed to delete device")
        }
        .await;
        match result {
            Ok(deleted) => {
                self.commit_and_publish(&conn, "failed to commit device deletion", || {
                    write(&self.cache.devices).remove(device_id);
                })
                .await?;
                Ok(deleted > 0)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    pub async fn cache_trailer(&self, cache_key: &str, response: &TrailerResponse) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            r#"
                INSERT INTO trailer_cache(cache_key, payload, fetched_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(cache_key) DO UPDATE SET
                    payload = excluded.payload,
                    fetched_at = excluded.fetched_at
                "#,
            (
                cache_key.to_string(),
                serde_json::to_string(response).context("failed to encode trailer response")?,
                Utc::now().to_rfc3339(),
            ),
        )
        .await
        .context("failed to cache trailer")?;
        Ok(())
    }

    /// Drop a cached trailer entry so the next resolve fetches a fresh URL
    /// (used when a stream URL has expired mid-playback).
    pub async fn delete_cached_trailer(&self, cache_key: &str) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            "DELETE FROM trailer_cache WHERE cache_key = ?1",
            (cache_key.to_string(),),
        )
        .await
        .context("failed to remove cached trailer")?;
        Ok(())
    }

    /// Cached trailer plus the time it was fetched, so callers can apply TTLs
    /// (YouTube `expire=` stream URLs, short-lived failure entries).
    pub async fn cached_trailer_entry(
        &self,
        cache_key: &str,
    ) -> Result<Option<(TrailerResponse, DateTime<Utc>)>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT payload, fetched_at FROM trailer_cache WHERE cache_key = ?1",
                (cache_key.to_string(),),
            )
            .await
            .context("failed to fetch cached trailer")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let payload: String = row.get(0)?;
        let fetched_at: String = row.get(1)?;
        let response = serde_json::from_str(&payload)
            .with_context(|| format!("trailer cache {cache_key} contains invalid JSON"))?;
        let fetched_at = parse_timestamp(&fetched_at);
        Ok(Some((response, fetched_at)))
    }

    /// Run periodic bounded TTL housekeeping across ephemeral and cache tables
    /// (`playhead_retired`, `trailer_cache`, `release_facts`, `release_outcome`,
    /// expired `debrid_cache_state`, and expired `plans`) in a single
    /// `write_gate`-serialized transaction.
    pub async fn run_housekeeping(
        &self,
        now: DateTime<Utc>,
        policy: HousekeepingPolicy,
    ) -> Result<HousekeepingReport> {
        let retired_cutoff =
            (now - chrono::Duration::days(works::playheads::RETIRED_TTL_DAYS)).to_rfc3339();
        let trailer_cutoff =
            (now - chrono::Duration::days(policy.trailer_cache_ttl_days.max(0))).to_rfc3339();
        let facts_cutoff =
            releases::fmt_ts(now - chrono::Duration::days(policy.release_facts_ttl_days.max(0)));
        let outcome_cutoff =
            releases::fmt_ts(now - chrono::Duration::days(policy.release_outcome_ttl_days.max(0)));
        let debrid_cutoff = releases::fmt_ts(now);
        let plans_cutoff =
            (now - chrono::Duration::hours(plans::PLAN_RETENTION_HOURS)).to_rfc3339();

        self.write_tx("failed to commit housekeeping", async move |conn| {
            let retired_playheads = conn
                .execute(
                    "DELETE FROM playhead_retired WHERE retired_at < ?1",
                    (retired_cutoff,),
                )
                .await
                .context("failed to prune playhead_retired")?;
            let trailer_cache = conn
                .execute(
                    "DELETE FROM trailer_cache WHERE fetched_at < ?1",
                    (trailer_cutoff,),
                )
                .await
                .context("failed to prune trailer_cache")?;
            let release_facts = conn
                .execute(
                    "DELETE FROM release_facts WHERE probed_at < ?1",
                    (facts_cutoff,),
                )
                .await
                .context("failed to prune release_facts")?;
            let release_outcome = conn
                .execute(
                    "DELETE FROM release_outcome WHERE updated_at < ?1",
                    (outcome_cutoff,),
                )
                .await
                .context("failed to prune release_outcome")?;
            let debrid_cache = conn
                .execute(
                    "DELETE FROM debrid_cache_state WHERE expires_at <= ?1",
                    (debrid_cutoff,),
                )
                .await
                .context("failed to prune debrid_cache_state")?;
            let plans = conn
                .execute("DELETE FROM plans WHERE created_at < ?1", (plans_cutoff,))
                .await
                .context("failed to prune plans")?;
            Ok(HousekeepingReport {
                retired_playheads,
                trailer_cache,
                release_facts,
                release_outcome,
                debrid_cache,
                plans,
            })
        })
        .await
    }

    /// Read a `brain_kv` entry along with its `updated_at` timestamp in one query.
    pub async fn kv_get_with_updated_at(
        &self,
        key: &str,
    ) -> Result<Option<(String, DateTime<Utc>)>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT value, updated_at FROM brain_kv WHERE key = ?1",
                (key.to_string(),),
            )
            .await
            .context("failed to read brain key/value entry")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let value: String = row.get(0)?;
        let updated_at = parse_timestamp(&row.get::<String>(1)?);
        Ok(Some((value, updated_at)))
    }

    /// Persist a bearer hash and rotate the phone pairing code in the same transaction.
    /// A previously enrolled TV ID cannot be reassigned with a new pairing code.
    /// The enrollment caches are updated after commit, still under the
    /// connection lock, so lookups never disagree with the table.
    pub async fn enroll_device(
        &self,
        token_hash: &str,
        device_name: &str,
        role: &EnrolledRole,
        next_code: &str,
    ) -> Result<bool> {
        let (role_name, device_id) = match role {
            EnrolledRole::Remote => ("remote", None),
            EnrolledRole::Tv(id) => ("tv", Some(id.clone())),
        };
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin device enrollment")?;
        let now = Utc::now().to_rfc3339();
        let result: Result<bool> = async {
            let inserted = conn
                .execute(
                    "INSERT INTO enrolled_devices(token_hash, device_name, created_at, role, device_id)
                     VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(device_id) DO NOTHING",
                    (
                        token_hash.to_string(),
                        device_name.to_string(),
                        now.clone(),
                        role_name,
                        device_id.clone(),
                    ),
                )
                .await
                .context("failed to enroll device")?;
            if inserted == 0 {
                return Ok(false);
            }
            if matches!(role, EnrolledRole::Remote) {
                conn.execute(
                    "INSERT INTO brain_kv(key, value, updated_at) VALUES ('pair_code', ?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    (next_code.to_string(), now),
                )
                .await
                .context("failed to rotate pairing code")?;
            }
            Ok(true)
        }
        .await;
        match result {
            Ok(true) => {
                self.commit_and_publish(&conn, "failed to commit device enrollment", || {
                    if let Some(id) = device_id {
                        write(&self.cache.enrolled_tvs).insert(id);
                    }
                    write(&self.cache.enrolled).insert(token_hash.to_string(), role.clone());
                })
                .await?;
                Ok(true)
            }
            Ok(false) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Ok(false)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// O(1) memory lookup of a bearer token hash's enrollment role.
    pub async fn enrolled_role(&self, token_hash: &str) -> Result<Option<EnrolledRole>> {
        Ok(read(&self.cache.enrolled).get(token_hash).cloned())
    }

    /// O(1) memory lookup: whether a TV bearer is bound to `device_id`.
    pub async fn tv_enrolled(&self, device_id: &str) -> Result<bool> {
        Ok(read(&self.cache.enrolled_tvs).contains(device_id))
    }

    pub async fn kv_set(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn
            .execute(
                r#"
                INSERT INTO brain_kv(key, value, updated_at) VALUES (?1, ?2, ?3)
                ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
                "#,
                (key.to_string(), value.to_string(), Utc::now().to_rfc3339()),
            )
            .await
            .context("failed to write brain key/value entry")?;
        Ok(())
    }

    pub async fn kv_set_many_if_absent(&self, entries: &[(String, String)]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let conn = self.lock_write_conn().await?;
        let now = Utc::now().to_rfc3339();
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin brain key/value batch transaction")?;
        let result = insert_kv_if_absent(&conn, entries, &now).await;
        if let Err(err) = result {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(err);
        }
        commit_or_rollback(&conn, "failed to commit brain key/value batch").await
    }

    pub async fn kv_get(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT value FROM brain_kv WHERE key = ?1",
                (key.to_string(),),
            )
            .await
            .context("failed to read brain key/value entry")?;
        Ok(match rows.next().await? {
            Some(row) => Some(row.get(0)?),
            None => None,
        })
    }

    pub async fn kv_delete(&self, key: &str) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute("DELETE FROM brain_kv WHERE key = ?1", (key.to_string(),))
            .await
            .context("failed to delete brain key/value entry")?;
        Ok(())
    }

    pub async fn kv_scan_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let conn = self.lock_conn().await?;
        let mut rows = if let Some(upper) = prefix_upper_bound(prefix) {
            conn.query(
                "SELECT key, value FROM brain_kv WHERE key >= ?1 AND key < ?2",
                (prefix.to_string(), upper),
            )
            .await?
        } else {
            conn.query(
                "SELECT key, value FROM brain_kv WHERE substr(key, 1, length(?1)) = ?1",
                (prefix.to_string(),),
            )
            .await?
        };
        let mut entries = Vec::new();
        while let Some(row) = rows.next().await? {
            entries.push((row.get(0)?, row.get(1)?));
        }
        Ok(entries)
    }

    pub async fn kv_keys_with_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = if let Some(upper) = prefix_upper_bound(prefix) {
            conn.query(
                "SELECT key FROM brain_kv WHERE key >= ?1 AND key < ?2",
                (prefix.to_string(), upper),
            )
            .await?
        } else {
            conn.query(
                "SELECT key FROM brain_kv WHERE substr(key, 1, length(?1)) = ?1",
                (prefix.to_string(),),
            )
            .await?
        };
        let mut keys = Vec::new();
        while let Some(row) = rows.next().await? {
            keys.push(row.get(0)?);
        }
        Ok(keys)
    }

    pub async fn kv_delete_prefix(&self, prefix: &str) -> Result<u64> {
        let conn = self.lock_write_conn().await?;
        let deleted = if let Some(upper) = prefix_upper_bound(prefix) {
            conn.execute(
                "DELETE FROM brain_kv WHERE key >= ?1 AND key < ?2",
                (prefix.to_string(), upper),
            )
            .await
            .context("failed to delete brain key/value prefix")?
        } else {
            conn.execute(
                "DELETE FROM brain_kv WHERE substr(key, 1, length(?1)) = ?1",
                (prefix.to_string(),),
            )
            .await
            .context("failed to delete brain key/value prefix")?
        };
        Ok(deleted)
    }

    /// Paginated scan of stored `catalog_items` ordered by `id`, for bounded
    /// background maintenance passes without loading the full table at once.
    pub async fn catalog_items_batch(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MediaItem>> {
        let limit = limit.clamp(1, 500) as i64;
        let conn = self.lock_conn().await?;
        let mut rows = match after_id {
            Some(cursor) => {
                conn.query(
                    "SELECT payload FROM catalog_items WHERE id > ?1 ORDER BY id ASC LIMIT ?2",
                    (cursor.to_string(), limit),
                )
                .await?
            }
            None => {
                conn.query(
                    "SELECT payload FROM catalog_items ORDER BY id ASC LIMIT ?1",
                    (limit,),
                )
                .await?
            }
        };
        let mut items = Vec::new();
        while let Some(row) = rows.next().await? {
            if let Some(payload) = nullable_text(row.get_value(0)?)
                && let Ok(item) = decode_catalog_item(&payload)
            {
                items.push(item);
            }
        }
        Ok(items)
    }

    /// Collect local `/api/v1/artwork/...` paths referenced by active household
    /// items (Continue Watching / watch progress, Saved items, and live Adapter
    /// and local inventory) so on-disk LRU eviction keeps them pinned.
    pub async fn active_artwork_paths(&self) -> Result<Vec<String>> {
        let conn = self.lock_conn().await?;
        let mut paths = Vec::new();
        let mut seen = HashSet::new();
        let mut push_local = |p: Option<String>| {
            if let Some(s) = p
                && is_local_artwork_path(&s)
                && seen.insert(s.clone())
            {
                paths.push(s);
            }
        };

        let mut rows = conn
            .query(
                "SELECT c.payload FROM catalog_items c \
                 WHERE c.id IN ( \
                     SELECT DISTINCT media_id FROM watch_progress \
                     UNION \
                     SELECT DISTINCT media_id FROM saved_items \
                 )",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            if let Some(payload) = nullable_text(row.get_value(0)?)
                && let Ok(item) = serde_json::from_str::<MediaItem>(&payload)
            {
                push_local(item.poster_path);
                push_local(item.landscape_path);
                push_local(item.backdrop_path);
                push_local(item.clearlogo_path);
            }
        }

        let mut adapter_rows = conn
            .query(
                "SELECT poster_path, landscape_path, backdrop_path, clearlogo_path \
                 FROM adapter_items WHERE missing_since IS NULL \
                 UNION ALL SELECT poster_path, still_path, backdrop_path, clearlogo_path \
                 FROM local_files WHERE missing_since IS NULL \
                 UNION ALL SELECT NULL, still_path, NULL, NULL \
                 FROM local_extras WHERE missing_since IS NULL \
                 UNION ALL SELECT poster_path, NULL, backdrop_path, clearlogo_path \
                 FROM local_shows",
                (),
            )
            .await?;
        while let Some(row) = adapter_rows.next().await? {
            for col in 0..4 {
                push_local(nullable_text(row.get_value(col)?));
            }
        }
        Ok(paths)
    }

    /// Priority catalog items for artwork self-heal: every distinct catalog row
    /// referenced by `watch_progress` or `saved_items` across all viewers.
    pub async fn active_catalog_items(&self) -> Result<Vec<MediaItem>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT c.payload FROM catalog_items c \
                 WHERE c.id IN ( \
                     SELECT DISTINCT media_id FROM watch_progress \
                     UNION \
                     SELECT DISTINCT media_id FROM saved_items \
                 )",
                (),
            )
            .await?;
        let mut items = Vec::new();
        while let Some(row) = rows.next().await? {
            if let Some(payload) = nullable_text(row.get_value(0)?)
                && let Ok(item) = decode_catalog_item(&payload)
            {
                items.push(item);
            }
        }
        Ok(items)
    }

    /// Self-heal for native catalog rows carrying a TMDb id nothing vouches
    /// for. A fallback once parsed `al:206814` as TMDb #206814 and cached that
    /// unrelated TMDb show ("Love Me, Don't Go") under `catalog_items.id =
    /// "al:206814"`; other paths cached a franchise-level (crosswalk) TMDb id
    /// on a single cour. Deletes every `al:<n>` / `work:<n>` row with a cached
    /// `ids.tmdb = x` unless a confirmed, non-crosswalk TMDb alias `x` on that
    /// same work proves it (a crosswalk span never makes a cour "be" the TMDb
    /// show), together with its hydration marker, and returns the purged ids
    /// so the caller can re-hydrate them from AniList. Idempotent; a clean
    /// database costs one narrow scan.
    pub async fn purge_poisoned_native_catalog_rows(&self) -> Result<Vec<String>> {
        let conn = self.lock_write_conn().await?;
        let mut rows = conn
            .query(
                "SELECT id, payload FROM catalog_items \
                 WHERE (id >= 'al:' AND id < 'al;') OR (id >= 'work:' AND id < 'work;')",
                (),
            )
            .await
            .context("failed to scan native catalog rows")?;
        let mut suspects = Vec::new();
        while let Some(row) = rows.next().await? {
            let id: String = row.get(0)?;
            let Some(native) = id
                .strip_prefix("al:")
                .or_else(|| id.strip_prefix("work:"))
                .filter(|raw| !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|raw| raw.parse::<u64>().ok())
            else {
                continue;
            };
            let cached_tmdb = nullable_text(row.get_value(1)?)
                .and_then(|payload| serde_json::from_str::<serde_json::Value>(&payload).ok())
                .and_then(|v| v.get("ids")?.get("tmdb")?.as_u64())
                .filter(|&t| t > 0);
            if let Some(tmdb) = cached_tmdb {
                suspects.push((id, native, tmdb));
            }
        }
        drop(rows);
        let mut purged = Vec::new();
        for (id, native, tmdb) in suspects {
            let mut proof = if id.starts_with("al:") {
                conn.query(
                    "SELECT 1 FROM entity_aliases AS a JOIN entity_aliases AS t ON t.work_id = a.work_id \
                     WHERE a.namespace = 'anilist' AND a.external_id = ?1 AND a.state = 'confirmed' \
                       AND t.namespace = 'tmdb' AND t.external_id = ?2 AND t.state = 'confirmed' \
                       AND t.provenance != 'crosswalk' AND t.span_json IS NULL LIMIT 1",
                    (native.to_string(), tmdb.to_string()),
                )
                .await?
            } else {
                conn.query(
                    "SELECT 1 FROM entity_aliases WHERE work_id = ?1 AND namespace = 'tmdb' \
                     AND external_id = ?2 AND state = 'confirmed' AND provenance != 'crosswalk' \
                     AND span_json IS NULL LIMIT 1",
                    (i64::try_from(native).unwrap_or(i64::MAX), tmdb.to_string()),
                )
                .await?
            };
            let proven = proof.next().await?.is_some();
            drop(proof);
            if proven {
                continue;
            }
            conn.execute("DELETE FROM catalog_items WHERE id = ?1", (id.clone(),))
                .await
                .context("failed to purge poisoned catalog row")?;
            conn.execute(
                "DELETE FROM brain_kv WHERE key = ?1",
                (format!("hydrated:{id}"),),
            )
            .await
            .context("failed to clear poisoned hydration marker")?;
            tracing::warn!(%id, tmdb, "purged a native catalog row carrying an unproven TMDb id");
            purged.push(id);
        }
        Ok(purged)
    }

    /// Canonical native work for each requested media id, when one is known:
    /// `al:<id>` via its confirmed AniList alias, `work:<id>` when that work
    /// exists, and TMDb `anime:` / `series:` / `tv:` ids via a confirmed,
    /// non-seed TMDb alias on an AniList-linked work (the franchise's first
    /// linked cour: whole-show aliases first, then the lowest season/episode
    /// span). Ids with no such work are absent. One lock for the whole batch.
    pub async fn native_work_ids_for_media(
        &self,
        media_ids: &[&str],
    ) -> Result<HashMap<String, i64>> {
        let mut out = HashMap::new();
        if media_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.lock_conn().await?;
        for &media_id in media_ids {
            if out.contains_key(media_id) {
                continue;
            }
            let found = if let Some(raw) = anilist_raw(media_id) {
                let mut rows = conn
                    .query(
                        "SELECT work_id FROM entity_aliases WHERE namespace = 'anilist' \
                         AND external_id = ?1 AND state = 'confirmed' ORDER BY work_id LIMIT 1",
                        (raw.to_string(),),
                    )
                    .await?;
                match rows.next().await? {
                    Some(row) => Some(row.get::<i64>(0)?),
                    None => None,
                }
            } else if let Some(wid) = media_id
                .strip_prefix("work:")
                .filter(|_| is_native_media_id(media_id))
                .and_then(|raw| raw.parse::<i64>().ok())
            {
                let mut rows = conn
                    .query("SELECT work_id FROM works WHERE work_id = ?1", (wid,))
                    .await?;
                match rows.next().await? {
                    Some(row) => Some(row.get::<i64>(0)?),
                    None => None,
                }
            } else if media_id.starts_with("movie:") {
                None
            } else if let Some(tmdb) = parse_tmdb_media_id(media_id) {
                let mut rows = conn
                    .query(
                        "SELECT t.work_id, t.span_json FROM entity_aliases AS t \
                         WHERE t.namespace = 'tmdb' AND t.entity_kind = 'tv' AND t.external_id = ?1 \
                           AND t.state = 'confirmed' AND t.provenance != 'seed' \
                           AND EXISTS (SELECT 1 FROM entity_aliases AS a WHERE a.work_id = t.work_id \
                                       AND a.namespace = 'anilist' AND a.state = 'confirmed') \
                           AND EXISTS (SELECT 1 FROM works AS w WHERE w.work_id = t.work_id \
                                       AND w.entity_kind IN ('cour', 'series', 'ona', 'short'))",
                        (tmdb.to_string(),),
                    )
                    .await?;
                let mut best: Option<((u32, u32, i64), i64)> = None;
                while let Some(row) = rows.next().await? {
                    let wid: i64 = row.get(0)?;
                    let span = nullable_text(row.get_value(1)?).and_then(|raw| {
                        serde_json::from_str::<velvet_proto::works::AliasSpan>(&raw).ok()
                    });
                    let rank = match span {
                        None => (0, 0, wid),
                        Some(s) => (
                            u32::from(s.season.unwrap_or(1)).saturating_add(1),
                            s.ep_start.unwrap_or(1),
                            wid,
                        ),
                    };
                    if best.is_none_or(|(r, _)| rank < r) {
                        best = Some((rank, wid));
                    }
                }
                best.map(|(_, wid)| wid)
            } else {
                None
            };
            if let Some(wid) = found {
                out.insert(media_id.to_string(), wid);
            }
        }
        Ok(out)
    }

    /// Like `native_work_ids_for_media`, but resolves the legacy shows in
    /// one query per chunk instead of probing the aliases once per card.
    pub async fn native_work_ids_for_cards(
        &self,
        media_ids: &[&str],
    ) -> Result<HashMap<String, i64>> {
        let mut native = Vec::new();
        let mut shows = Vec::new();
        for &id in media_ids {
            if is_native_media_id(id) {
                native.push(id);
            } else if !id.starts_with("movie:")
                && let Some(tmdb) = parse_tmdb_media_id(id)
            {
                shows.push((id, tmdb.to_string()));
            }
        }
        let mut out = self.native_work_ids_for_media(&native).await?;
        if shows.is_empty() {
            return Ok(out);
        }
        let mut ids: Vec<_> = shows.iter().map(|(_, tmdb)| tmdb.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        let conn = self.lock_conn().await?;
        let mut best = HashMap::new();
        for chunk in ids.chunks(500) {
            let sql = format!(
                "SELECT t.external_id, t.work_id, t.span_json FROM entity_aliases AS t \
                 WHERE t.namespace = 'tmdb' AND t.entity_kind = 'tv' AND t.external_id {} \
                   AND t.state = 'confirmed' AND t.provenance != 'seed' \
                   AND EXISTS (SELECT 1 FROM entity_aliases AS a WHERE a.work_id = t.work_id \
                               AND a.namespace = 'anilist' AND a.state = 'confirmed') \
                   AND EXISTS (SELECT 1 FROM works AS w WHERE w.work_id = t.work_id \
                               AND w.entity_kind IN ('cour', 'series', 'ona', 'short'))",
                in_clause(chunk.len())
            );
            let params: Vec<_> = chunk
                .iter()
                .map(|&id| TursoValue::Text(id.into()))
                .collect();
            let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
            while let Some(row) = rows.next().await? {
                let id: String = row.get(0)?;
                let wid: i64 = row.get(1)?;
                let span = nullable_text(row.get_value(2)?).and_then(|raw| {
                    serde_json::from_str::<velvet_proto::works::AliasSpan>(&raw).ok()
                });
                let rank = match span {
                    None => (0, 0, wid),
                    Some(s) => (
                        u32::from(s.season.unwrap_or(1)) + 1,
                        s.ep_start.unwrap_or(1),
                        wid,
                    ),
                };
                let previous = best.entry(id).or_insert(rank);
                *previous = (*previous).min(rank);
            }
        }
        for (media, tmdb) in shows {
            if let Some(&(_, _, wid)) = best.get(&tmdb) {
                out.insert(media.to_string(), wid);
            }
        }
        Ok(out)
    }

    pub async fn build_home_snapshot(&self, brain_name: &str) -> Result<HomeSnapshot> {
        self.build_home_snapshot_with(brain_name, |_| None).await
    }

    pub async fn build_home_snapshot_with<F>(
        &self,
        brain_name: &str,
        resolve_up_next: F,
    ) -> Result<HomeSnapshot>
    where
        F: Fn(&ShowWatchState<'_>) -> Option<UpNextPick>,
    {
        let mut rails = Vec::with_capacity(6);
        let mut cw_movies = Vec::new();
        let mut cw_tv = Vec::new();
        let mut cw_anime = Vec::new();
        // Anime lives only in `continue-anime`; `continue-tv` stays live-action.
        for item in self.continue_watching_items_with(resolve_up_next).await? {
            if item.kind == MediaKind::Movie {
                cw_movies.push(item);
            } else if item_is_anime(&item) {
                cw_anime.push(item);
            } else if item.kind == MediaKind::Series {
                cw_tv.push(item);
            }
        }
        for (id, section, items) in [
            ("continue-movies", "movies", cw_movies),
            ("continue-tv", "tv", cw_tv),
            ("continue-anime", "anime", cw_anime),
        ] {
            rails.push(HomeRail {
                id: id.into(),
                section: section.into(),
                title: "Continue Watching".into(),
                card_style: CardStyle::Landscape,
                items,
            });
        }

        // Warm sections: merge rails per section (deduped by id), then attach
        // progress to all three sections in one memory pass.
        let warm_rails = self.catalog_rails().await?;
        let mut sections: Vec<HomeRail> = Vec::with_capacity(3);
        for section in ["movies", "tv", "anime"] {
            let mut merged: Option<HomeRail> = None;
            let mut seen = HashSet::new();
            for rail in warm_rails.iter().filter(|r| r.section == section) {
                let acc = merged.get_or_insert_with(|| HomeRail {
                    id: rail.id.clone(),
                    section: rail.section.clone(),
                    title: rail.title.clone(),
                    card_style: rail.card_style,
                    items: Vec::with_capacity(rail.items.len()),
                });
                // Warm rails merge several feeds; never emit the same id twice.
                acc.items.extend(
                    rail.items
                        .iter()
                        .filter(|item| seen.insert(item.id.as_str()))
                        .cloned(),
                );
            }
            sections.push(merged.unwrap_or_else(|| empty_warm_rail(section)));
        }
        {
            let map = read(&self.cache.progress);
            if !map.is_empty() {
                for item in sections.iter_mut().flat_map(|r| r.items.iter_mut()) {
                    if let Some(progress) = self.cache.latest_progress(&map, &item.id, item.kind) {
                        item.progress = Some(progress);
                    }
                }
            }
        }
        rails.extend(sections);
        for rail in &mut rails {
            self.stamp_saved_items(&mut rail.items);
        }

        Ok(HomeSnapshot {
            generated_at: Utc::now(),
            brain_name: brain_name.to_string(),
            rails,
        })
    }

    pub async fn continue_watching_items(&self) -> Result<Vec<MediaItem>> {
        self.continue_watching_items_with(|_| None).await
    }

    /// Up to 24 titles per rail, sorted by playback or the next episode's air date.
    pub async fn continue_watching_items_with<F>(
        &self,
        resolve_up_next: F,
    ) -> Result<Vec<MediaItem>>
    where
        F: Fn(&ShowWatchState<'_>) -> Option<UpNextPick>,
    {
        let in_progress = has_resume_point;
        let mut raw_groups = self.raw_continue_groups();
        let extras = self
            .extras_among(raw_groups.iter().map(|g| g.key.as_str()))
            .await?;
        raw_groups.retain(|g| !extras.contains(&g.key));
        // A legacy `anime:<tmdb>` bookmark whose AniList franchise has newer native
        // progress (even a finished franchise) is history, never a card to replay.
        let superseded = self.legacy_groups_superseded_by_native(&raw_groups).await?;
        if !superseded.is_empty() {
            raw_groups.retain(|g| !superseded.contains(&g.key));
        }

        // Pre-filter purely in memory before querying `catalog_items` so completed movies and
        // caught-up shows with no Up Next episode never hit SQL or JSON deserialization.
        enum PreEvaluated {
            Ready {
                group: RawContinueGroup,
                progress: WatchProgress,
                sort_at: DateTime<Utc>,
                up_next: Option<UpNextRef>,
            },
            /// Non-`anime:` show with a row in 88.0..90.0%: catalog metadata (`item_is_anime`)
            /// decides whether it crosses the 88% anime watched threshold.
            NeedsCatalog(RawContinueGroup),
            /// Watched native `al:` / `work:` title: Up Next comes from the Franchise
            /// Spine (next unit of the cour, or the next main cour's first episode).
            NativeUpNext {
                group: RawContinueGroup,
                work_id: i64,
            },
        }

        let mut kept = Vec::new();
        for mut group in raw_groups {
            if group.is_movie {
                for row in &mut group.rows {
                    self.normalize_watched(row, Some(MediaKind::Movie));
                }
                let winning = &group.rows[group.winning];
                if in_progress(winning) {
                    let progress = winning.clone();
                    let sort_at = progress.last_played;
                    kept.push(PreEvaluated::Ready {
                        group,
                        progress,
                        sort_at,
                        up_next: None,
                    });
                }
                continue;
            }
            if group.is_borderline_anime() {
                kept.push(PreEvaluated::NeedsCatalog(group));
                continue;
            }
            let kind_hint = if group.any_anime {
                Some(MediaKind::Anime)
            } else {
                Some(MediaKind::Series)
            };
            for row in &mut group.rows {
                self.normalize_watched(row, kind_hint);
            }
            if let Some((progress, sort_at, up_next)) =
                Self::evaluate_show_card(&group, &in_progress, &resolve_up_next)
            {
                kept.push(PreEvaluated::Ready {
                    group,
                    progress,
                    sort_at,
                    up_next,
                });
            } else if is_native_media_id(&group.key)
                && group.rows[group.winning].watched
                && let Some(work_id) = self.native_work_for_key(&group.key)
            {
                kept.push(PreEvaluated::NativeUpNext { group, work_id });
            }
        }

        // Native Up Next targets resolved up front so their catalog rows load in one batch.
        let mut native_next: HashMap<String, (NextUnit, String)> = HashMap::new();
        for entry in &kept {
            if let PreEvaluated::NativeUpNext { group, work_id } = entry
                && let Some(next) = self.native_up_next(*work_id).await?
            {
                let target_id = if next.work.work_id == *work_id {
                    group.key.clone()
                } else {
                    self.native_media_id_for_work(next.work.work_id).await?
                };
                native_next.insert(group.key.clone(), (next, target_id));
            }
        }
        let mut keys: Vec<&str> = kept
            .iter()
            .map(|entry| match entry {
                PreEvaluated::Ready { group, .. }
                | PreEvaluated::NeedsCatalog(group)
                | PreEvaluated::NativeUpNext { group, .. } => group.key.as_str(),
            })
            .collect();
        keys.extend(native_next.values().map(|(_, target)| target.as_str()));
        let payloads = self.fetch_catalog_payloads_for_keys(&keys).await?;

        let mut cards = Vec::with_capacity(kept.len());
        for entry in kept {
            let (group, progress, sort_at, up_next, mut item) = match entry {
                PreEvaluated::Ready {
                    group,
                    progress,
                    sort_at,
                    up_next,
                } => {
                    let item = Self::materialize_continue_item(&group, &payloads);
                    (group, progress, sort_at, up_next, item)
                }
                PreEvaluated::NeedsCatalog(mut group) => {
                    let item = Self::materialize_continue_item(&group, &payloads);
                    for row in &mut group.rows {
                        self.normalize_watched(row, Some(item.kind));
                    }
                    let Some((progress, sort_at, up_next)) =
                        Self::evaluate_show_card(&group, &in_progress, &resolve_up_next)
                    else {
                        continue;
                    };
                    (group, progress, sort_at, up_next, item)
                }
                PreEvaluated::NativeUpNext { group, .. } => {
                    let Some((next, target_id)) = native_next.remove(&group.key) else {
                        continue;
                    };
                    let anchor = group.rows[group.winning].clone();
                    let item = if target_id == group.key {
                        Self::materialize_continue_item(&group, &payloads)
                    } else {
                        // The next main cour is its own card (its own id, art and title).
                        Self::catalog_item_for_history_key(&target_id, true, &payloads)
                            .unwrap_or_else(|| native_fallback_item(&target_id, &next.work))
                    };
                    let sort_at = anchor.last_played;
                    if next.unit_kind == velvet_proto::works::UnitKind::Film || next.unit.is_none()
                    {
                        // The next main entry is a film: its own plain card, never a
                        // synthesized S1E1 and never the previous cour's progress.
                        let mut item = item;
                        item.progress = None;
                        item.up_next = None;
                        cards.push((sort_at, item));
                        continue;
                    }
                    let up_next = UpNextRef {
                        display_season: None,
                        season: 1,
                        episode: next.unit.and_then(|u| u16::try_from(u).ok()).unwrap_or(1),
                        air_date: None,
                    };
                    (group, anchor, sort_at, Some(up_next), item)
                }
            };
            let _ = group;
            item.progress = Some(progress);
            item.up_next = up_next;
            cards.push((sort_at, item));
        }

        cards.sort_unstable_by(|(a, item_a), (b, item_b)| (b, &item_b.id).cmp(&(a, &item_a.id)));
        // One card per id (a cour's own in-progress card beats the previous cour's
        // Up Next pointing at it): the most recent sort wins.
        let mut seen_ids = HashSet::new();
        cards.retain(|(_, item)| seen_ids.insert(item.id.clone()));
        let mut counts = [0; 3];
        let mut items: Vec<_> = cards
            .into_iter()
            .filter_map(|(_, item)| {
                let bucket = if item.kind == MediaKind::Movie {
                    0
                } else if item_is_anime(&item) {
                    2
                } else {
                    1
                };
                counts[bucket] += 1;
                (counts[bucket] <= CONTINUE_RAIL_LIMIT).then_some(item)
            })
            .collect();
        self.stamp_saved_items(&mut items);
        Ok(items)
    }

    /// Canonical work behind a native `al:` / `work:` progress key (legacy bridge).
    fn native_work_for_key(&self, key: &str) -> Option<i64> {
        read(&self.cache.works).get(key).map(|w| w.work_id)
    }

    /// `al:<anilist id>` for a work with a confirmed AniList alias, else `work:<id>`.
    async fn native_media_id_for_work(&self, work_id: i64) -> Result<String> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT external_id FROM entity_aliases WHERE work_id = ?1 AND namespace = 'anilist' \
                 AND state = 'confirmed' ORDER BY alias_id LIMIT 1",
                (work_id,),
            )
            .await?;
        Ok(match rows.next().await? {
            Some(row) => format!("al:{}", row.get::<String>(0)?),
            None => format!("work:{work_id}"),
        })
    }

    /// Next aired unit on the Franchise Spine after a native work's watched
    /// frontier: the next episode of the cour, else the next main entry's first.
    /// Units watched under the legacy TMDb id (mapped through crosswalk spans)
    /// count as watched. Never an unaired, upcoming or out-of-range unit; a
    /// guessed (speculative) unit only when a releasing cour's schedule
    /// confirms it aired (see [`unit_has_aired`]).
    pub async fn native_up_next(&self, work_id: i64) -> Result<Option<NextUnit>> {
        let spine_ids: Vec<i64> = match self.franchise_spine(work_id).await {
            Ok(spine) => spine.entries.iter().map(|e| e.work.work_id).collect(),
            Err(_) => vec![work_id],
        };
        let overlay = self.legacy_overlay(&spine_ids).await?;
        let extra = overlay_watched_receipts(&overlay);
        let Some(next) = self
            .next_unwatched_unit_with(
                &viewer::current(),
                work_id,
                NextUnitPolicy::Frontier,
                &extra,
            )
            .await?
        else {
            return Ok(None);
        };
        let releasing = next.work.status == Some(velvet_proto::works::WorkStatus::Releasing);
        let next_episode = if releasing {
            self.work_schedule(next.work.work_id)
                .await?
                .and_then(|s| s.next_episode)
        } else {
            None
        };
        if next.speculative && next_episode.is_none() {
            return Ok(None);
        }
        if !unit_has_aired(&next.work, next_episode, next.unit.unwrap_or(1)) {
            return Ok(None);
        }
        Ok(Some(next))
    }

    /// Legacy TMDb progress mapped onto spine units through confirmed
    /// crosswalk spans: `work_id → unit → newest row` (rows renumbered to
    /// `season = 1, episode = unit`, normalized at the 88% anime threshold).
    pub async fn legacy_overlay(
        &self,
        work_ids: &[i64],
    ) -> Result<HashMap<i64, HashMap<u32, WatchProgress>>> {
        let mut out: HashMap<i64, HashMap<u32, WatchProgress>> = HashMap::new();
        let mut rows_by_tmdb: HashMap<u64, Vec<WatchProgress>> = HashMap::new();
        for &wid in work_ids {
            let aliases = self.get_aliases_for_work(wid).await?;
            for alias in aliases.into_iter().filter(|a| {
                a.namespace == "tmdb"
                    && a.entity_kind == "tv"
                    && a.provenance == "crosswalk"
                    && a.state == velvet_proto::works::AliasState::Confirmed
            }) {
                let Ok(tmdb) = alias.external_id.parse::<u64>() else {
                    continue;
                };
                if let std::collections::hash_map::Entry::Vacant(slot) = rows_by_tmdb.entry(tmdb) {
                    let mut rows = self.series_watch_progress(tmdb).await?;
                    for row in &mut rows {
                        self.normalize_watched(row, Some(MediaKind::Anime));
                    }
                    slot.insert(rows);
                }
                for row in &rows_by_tmdb[&tmdb] {
                    let (Some(season), Some(episode)) = (row.season, row.episode) else {
                        continue;
                    };
                    let Some(unit) = crosswalk_span_unit(alias.span.as_ref(), season, episode)
                    else {
                        continue;
                    };
                    let mut mapped = row.clone();
                    mapped.season = Some(1);
                    mapped.episode = u16::try_from(unit).ok();
                    let slot = out
                        .entry(wid)
                        .or_default()
                        .entry(unit)
                        .or_insert_with(|| mapped.clone());
                    if mapped.last_played > slot.last_played {
                        *slot = mapped;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Legacy show groups (`show:<tmdb>`) whose crosswalk-linked AniList
    /// franchise has newer native progress than the legacy rows themselves.
    async fn legacy_groups_superseded_by_native(
        &self,
        groups: &[RawContinueGroup],
    ) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        let native_latest: Vec<(i64, DateTime<Utc>)> = groups
            .iter()
            .filter(|g| is_native_media_id(&g.key))
            .filter_map(|g| {
                Some((
                    self.native_work_for_key(&g.key)?,
                    g.rows[g.winning].last_played,
                ))
            })
            .collect();
        if native_latest.is_empty() {
            return Ok(out);
        }
        for group in groups {
            let Some(tmdb) = parse_tmdb_media_id(&group.key) else {
                continue;
            };
            if group.is_movie {
                continue;
            }
            let linked = self.crosswalk_works_for_tmdb(tmdb).await?;
            let Some(&first) = linked.first() else {
                continue;
            };
            let mut members: HashSet<i64> = linked.iter().copied().collect();
            if let Ok(spine) = self.franchise_spine(first).await {
                members.extend(spine.entries.iter().map(|e| e.work.work_id));
            }
            let legacy_latest = group.rows.iter().map(|r| r.last_played).max();
            if native_latest
                .iter()
                .any(|(wid, at)| members.contains(wid) && legacy_latest.is_none_or(|l| *at > l))
            {
                out.insert(group.key.clone());
            }
        }
        Ok(out)
    }

    /// Works the TMDb → AniList crosswalk linked a TMDb TV show onto.
    async fn crosswalk_works_for_tmdb(&self, tmdb: u64) -> Result<Vec<i64>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT DISTINCT work_id FROM entity_aliases WHERE namespace = 'tmdb' AND entity_kind = 'tv' \
                 AND external_id = ?1 AND provenance = 'crosswalk' AND state = 'confirmed' ORDER BY work_id",
                (tmdb.to_string(),),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(row.get::<i64>(0)?);
        }
        Ok(out)
    }

    /// Shared TMDb metadata needs the union of personal Up Next windows.
    /// Resolve each viewer separately so another viewer's resume point, timer
    /// stop or later completion can't change which season wins for this one.
    pub async fn air_ledger_anchors(&self) -> Result<Vec<(u64, u16)>> {
        // Reconcile a cancelled commit before enumerating personal histories.
        if self.cache.publishing.load(AtomicOrdering::Acquire) {
            let _conn = self.lock_conn().await?;
        }
        let viewers: Vec<_> = read(&self.cache.progress).viewers().cloned().collect();
        let mut candidates = Vec::new();
        for id in viewers {
            candidates.extend(viewer::scope(id, self.watched_series_candidates()).await?);
        }
        candidates.sort_unstable_by_key(|&(id, season, at)| (std::cmp::Reverse(at), id, season));
        let mut seen = HashSet::new();
        Ok(candidates
            .into_iter()
            .map(|(id, season, _)| (id, season))
            .filter(|anchor| seen.insert(*anchor))
            .collect())
    }

    // A restart with only a special in history must warm its regular season.
    // Ignore placements from libraries this viewer cannot see.
    async fn add_ledger_candidates(
        &self,
        group: &RawContinueGroup,
        candidates: &mut Vec<(u64, u16, DateTime<Utc>)>,
    ) -> Result<()> {
        let Some((ShowRef::Tmdb(id), anchor)) = group.watched_anchor() else {
            return Ok(());
        };
        if let Some(season) = anchor.season.filter(|s| *s > 0)
            && !group
                .rows
                .iter()
                .any(|p| p.watched && p.season == Some(0) && p.last_played >= anchor.last_played)
        {
            candidates.push((id, season, anchor.last_played));
            return Ok(());
        }
        let files = self.local_tmdb_episodes(id);
        let viewer = viewer::current();
        let allowed = match viewer.as_str() {
            HOUSEHOLD_VIEWER => None,
            viewer::GUEST => {
                velvet_proto::profiles::Profile::guest()
                    .source_policy
                    .allowed_local_libraries
            }
            v if v.starts_with("viewer:") || files.is_none() => None,
            _ => self
                .stored_profile(&viewer)
                .await?
                .map(|p| p.profile.source_policy.allowed_local_libraries)
                .unwrap_or_else(|| Some(Vec::new())),
        };
        let host = |p: &WatchProgress| match p.season? {
            0 => files.as_ref()?.iter().find_map(|(lib, ep)| {
                (ep.season == 0
                    && Some(ep.episode) == p.episode
                    && allowed.as_ref().is_none_or(|libs| libs.contains(lib)))
                .then_some(ep.placement?.season)
            }),
            s => Some(s),
        };
        let newest = |regular_only: bool| {
            group
                .rows
                .iter()
                .filter(|p| p.watched && (!regular_only || p.season != Some(0)))
                .filter_map(|p| Some((p, host(p)?)))
                .max_by_key(|(p, s)| (p.last_played, *s))
        };
        if let Some((row, season)) = newest(false) {
            candidates.push((id, season, row.last_played));
            // Warm the fallback window too if an early special was watched last.
            if row.season == Some(0)
                && let Some((regular, later)) = newest(true)
                && later > season
            {
                candidates.push((id, later, regular.last_played));
            }
        }
        Ok(())
    }

    pub async fn watched_series_candidates(&self) -> Result<Vec<(u64, u16, DateTime<Utc>)>> {
        let raw_groups = self.raw_continue_groups();
        let mut candidates = Vec::new();
        let mut borderline = Vec::new();
        for mut group in raw_groups {
            if group.is_movie {
                continue;
            }
            if group.is_borderline_anime() {
                borderline.push(group);
                continue;
            }
            let kind_hint = if group.any_anime {
                Some(MediaKind::Anime)
            } else {
                Some(MediaKind::Series)
            };
            for row in &mut group.rows {
                self.normalize_watched(row, kind_hint);
            }
            self.add_ledger_candidates(&group, &mut candidates).await?;
        }
        if !borderline.is_empty() {
            let keys: Vec<&str> = borderline.iter().map(|g| g.key.as_str()).collect();
            let payloads = self.fetch_catalog_payloads_for_keys(&keys).await?;
            for mut group in borderline {
                let item = Self::materialize_continue_item(&group, &payloads);
                for row in &mut group.rows {
                    self.normalize_watched(row, Some(item.kind));
                }
                self.add_ledger_candidates(&group, &mut candidates).await?;
            }
        }
        candidates.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        Ok(candidates)
    }

    fn evaluate_show_card<F>(
        group: &RawContinueGroup,
        in_progress: &impl Fn(&WatchProgress) -> bool,
        resolve_up_next: &F,
    ) -> Option<(WatchProgress, DateTime<Utc>, Option<UpNextRef>)>
    where
        F: Fn(&ShowWatchState<'_>) -> Option<UpNextPick>,
    {
        let winning = &group.rows[group.winning];
        if in_progress(winning) {
            return Some((winning.clone(), winning.last_played, None));
        }
        let (show, anchor) = group.watched_anchor()?;
        let pick = resolve_up_next(&ShowWatchState {
            show,
            anchor,
            rows: &group.rows,
        })?;
        let partial = group
            .rows
            .iter()
            .filter(|row| {
                in_progress(row)
                    && row.season == Some(pick.season)
                    && row.episode == Some(pick.episode)
            })
            .max_by(|a, b| progress_recency_cmp(a, b));
        if let Some(row) = partial {
            Some((row.clone(), row.last_played.max(anchor.last_played), None))
        } else {
            let up_next = UpNextRef {
                display_season: pick.display_season,
                season: pick.season,
                episode: pick.episode,
                air_date: pick.air_date,
            };
            let sort_at = pick
                .air_timestamp
                .unwrap_or(anchor.last_played)
                .max(anchor.last_played);
            Some((anchor.clone(), sort_at, Some(up_next)))
        }
    }

    fn materialize_continue_item(
        group: &RawContinueGroup,
        payloads: &HashMap<String, String>,
    ) -> MediaItem {
        let mut item = Self::catalog_item_for_history_key(&group.key, true, payloads)
            .unwrap_or_else(|| fallback_item_for_progress(&group.rows[group.winning]));
        if item.kind != MediaKind::Movie && (group.any_anime || item_is_anime(&item)) {
            item.kind = MediaKind::Anime;
        }
        item
    }

    /// The shows this viewer has played, by every TMDb and IMDb id they are
    /// known to go by. History can use either one, and so can the files.
    fn played_shows(&self) -> (Vec<u64>, Vec<String>) {
        let keys: HashSet<String> = read(&self.cache.progress)
            .values()
            .flatten()
            .filter(|row| row.kind != MediaKind::Movie)
            .map(|row| self.cache.title_key(&row.media_id))
            .collect();
        let (mut tmdb, mut imdb) = (Vec::new(), Vec::new());
        for key in keys {
            if let Some(id) = key
                .strip_prefix("show:")
                .filter(|id| imdb::valid_imdb_id(id))
            {
                tmdb.extend(self.tmdb_id_for_show(id));
                imdb.push(id.to_owned());
            } else if let Some(id) = parse_tmdb_media_id(&key) {
                tmdb.push(id);
                imdb.extend(self.imdb_ids_for_show(id));
            }
        }
        (tmdb, imdb)
    }

    /// Every live indexed episode copy of the shows this viewer has played.
    /// One light query per inventory, since Home needs them all at once.
    pub async fn played_show_copies(&self) -> Result<Vec<ShowCopy>> {
        self.load_imdb_index().await?;
        let (tmdb, imdb) = self.played_shows();
        if tmdb.is_empty() && imdb.is_empty() {
            return Ok(Vec::new());
        }
        let params = [serde_json::to_string(&tmdb)?, serde_json::to_string(&imdb)?];
        let conn = self.lock_conn().await?;
        let mut out = Vec::new();
        for (local, sql) in [
            (
                true,
                "SELECT DISTINCT f.library_id, '[]', f.tmdb_id, f.imdb_id, u.season, u.episode
                 FROM local_files f
                 JOIN local_libraries l USING(library_id)
                 JOIN local_file_units u ON u.file_id = f.file_id
                 WHERE l.status = 'online' AND f.missing_since IS NULL AND f.media_kind != 'movie'
                   AND (f.tmdb_id IN (SELECT value FROM json_each(?1))
                        OR f.imdb_id IN (SELECT value FROM json_each(?2)))",
            ),
            (
                false,
                "SELECT DISTINCT i.adapter_id, i.library_keys_json, i.tmdb_id, i.imdb_id, u.season, u.episode
                 FROM adapter_items i
                 JOIN adapter_item_units u ON u.item_uid = i.item_uid
                 WHERE i.missing_since IS NULL AND i.media_kind != 'movie'
                   AND (i.tmdb_id IN (SELECT value FROM json_each(?1))
                        OR i.imdb_id IN (SELECT value FROM json_each(?2)))",
            ),
        ] {
            let mut rows = conn
                .query(sql, (params[0].as_str(), params[1].as_str()))
                .await?;
            while let Some(r) = rows.next().await? {
                let (Ok(season), Ok(episode @ 1..)) = (
                    u16::try_from(r.get::<i64>(4)?),
                    u16::try_from(r.get::<i64>(5)?),
                ) else {
                    continue;
                };
                out.push(ShowCopy {
                    local,
                    source: r.get(0)?,
                    library_keys: serde_json::from_str(&r.get::<String>(1)?)?,
                    tmdb_id: r
                        .get::<Option<i64>>(2)?
                        .and_then(|id| u64::try_from(id).ok()),
                    imdb_id: r.get(3)?,
                    season,
                    episode,
                });
            }
        }
        Ok(out)
    }

    /// Which of these title keys are bonus videos. They keep their own progress
    /// on the page of their film or show, and are no title of the viewer's.
    async fn extras_among<'a>(
        &self,
        keys: impl Iterator<Item = &'a str>,
    ) -> Result<HashSet<String>> {
        let ids: Vec<&str> = keys.filter_map(|key| key.strip_prefix("local:")).collect();
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT file_id FROM local_extras
                 WHERE file_id IN (SELECT value FROM json_each(?1))",
                (serde_json::to_string(&ids)?,),
            )
            .await?;
        let mut out = HashSet::new();
        while let Some(r) = rows.next().await? {
            out.insert(format!("local:{}", r.get::<String>(0)?));
        }
        Ok(out)
    }

    fn raw_continue_groups(&self) -> Vec<RawContinueGroup> {
        let groups = {
            let map = read(&self.cache.progress);
            let mut groups = HashMap::<String, Vec<WatchProgress>>::new();
            for row in map.values().flatten() {
                groups
                    .entry(self.cache.title_key(&row.media_id))
                    .or_default()
                    .push(row.clone());
            }
            groups
        };
        groups
            .into_iter()
            .filter_map(|(key, rows)| {
                let (winning, _) = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.watched || row.percent > 1.0 || position_only(row))
                    .max_by(|(_, a), (_, b)| progress_recency_cmp(a, b))?;
                let any_anime = rows
                    .iter()
                    .any(|r| r.kind == MediaKind::Anime || r.media_id.starts_with("anime:"));
                let is_movie = key.starts_with("movie:")
                    || (!key.starts_with("show:") && rows[winning].kind == MediaKind::Movie);
                Some(RawContinueGroup {
                    key,
                    rows,
                    winning,
                    any_anime,
                    is_movie,
                })
            })
            .collect()
    }

    /// Snapshot qualifying history groups from the in-memory progress cache,
    /// serialized behind any active DB write so a history fetch immediately
    /// after `upsert_watch_progress` observes the newly committed row.
    async fn snapshot_qualifying_history_groups(
        &self,
        filter_movies: Option<bool>,
    ) -> Result<Vec<(String, WatchProgress, bool)>> {
        // Brief lock acquires happens-after ordering with any in-flight write
        // transaction before reading `cache.progress`.
        {
            let _conn = self.lock_conn().await?;
        }
        let mut groups: HashMap<String, (Option<WatchProgress>, bool)> = HashMap::new();
        {
            let map = read(&self.cache.progress);
            for row in map.values().flatten() {
                let key = self.cache.title_key(&row.media_id);
                let is_anime_row =
                    row.kind == MediaKind::Anime || row.media_id.starts_with("anime:");
                let entry = groups.entry(key).or_insert((None, false));
                entry.1 |= is_anime_row;
                if row.watched || row.percent >= 1.0 || position_only(row) {
                    let replace = entry
                        .0
                        .as_ref()
                        .is_none_or(|cur| progress_recency_cmp(row, cur).is_gt());
                    if replace {
                        entry.0 = Some(row.clone());
                    }
                }
            }
        }
        let extras = self.extras_among(groups.keys().map(String::as_str)).await?;
        let mut out: Vec<(String, WatchProgress, bool)> = groups
            .into_iter()
            .filter_map(|(key, (winning, any_anime_row))| {
                let winning = winning.filter(|_| !extras.contains(&key))?;
                let is_movie = !key.starts_with("show:") && winning.kind == MediaKind::Movie;
                if let Some(want_movie) = filter_movies
                    && is_movie != want_movie
                {
                    return None;
                }
                Some((key, winning, any_anime_row))
            })
            .collect();
        out.sort_by(|a, b| {
            b.1.last_played
                .cmp(&a.1.last_played)
                .then_with(|| a.0.cmp(&b.0))
        });
        Ok(out)
    }

    async fn fetch_catalog_payloads_for_keys(
        &self,
        keys: &[&str],
    ) -> Result<HashMap<String, String>> {
        let mut candidate_ids = Vec::with_capacity(keys.len() * 3);
        let mut unique = HashSet::with_capacity(keys.len() * 3);
        for key in keys {
            if let Some(raw) = key.strip_prefix("show:") {
                for alias in [
                    format!("anime:{raw}"),
                    format!("series:{raw}"),
                    format!("tv:{raw}"),
                ] {
                    if unique.insert(alias.clone()) {
                        candidate_ids.push(alias);
                    }
                }
            } else if unique.insert((*key).to_string()) {
                candidate_ids.push((*key).to_string());
            }
        }
        let mut payloads: HashMap<String, String> = HashMap::with_capacity(candidate_ids.len());
        if candidate_ids.is_empty() {
            return Ok(payloads);
        }
        let conn = self.lock_conn().await?;
        for chunk in candidate_ids.chunks(500) {
            let sql = format!(
                "SELECT id, payload FROM catalog_items WHERE id {}",
                in_clause(chunk.len())
            );
            let params: Vec<TursoValue> = chunk.iter().cloned().map(TursoValue::Text).collect();
            let mut rows = conn
                .query(&sql, params)
                .await
                .context("failed to read history catalog rows")?;
            while let Some(row) = rows.next().await? {
                let id: String = row.get(0)?;
                if let Some(payload) = nullable_text(row.get_value(1)?) {
                    payloads.insert(id, payload);
                }
            }
        }
        Ok(payloads)
    }

    fn catalog_item_for_history_key(
        title_key: &str,
        prefer_anime: bool,
        payloads: &HashMap<String, String>,
    ) -> Option<MediaItem> {
        let catalog_entry = if let Some(raw) = title_key.strip_prefix("show:") {
            let kinds = if prefer_anime {
                ["anime", "series", "tv"]
            } else {
                ["series", "anime", "tv"]
            };
            kinds.into_iter().find_map(|kind| {
                let id = format!("{kind}:{raw}");
                payloads.get(&id).map(|payload| (id, payload))
            })
        } else {
            payloads.get(title_key).map(|p| (title_key.to_string(), p))
        };
        catalog_entry.and_then(|(id, payload)| match decode_catalog_item(payload) {
            Ok(item) => Some(item),
            Err(err) => {
                tracing::warn!(%id, error = %err, "skipping malformed history catalog payload");
                None
            }
        })
    }

    fn materialize_history_entry(
        &self,
        title_key: &str,
        mut winning_row: WatchProgress,
        any_anime_row: bool,
        payloads: &HashMap<String, String>,
    ) -> MediaItem {
        let catalog_item = Self::catalog_item_for_history_key(title_key, true, payloads);
        let kind_hint = match &catalog_item {
            Some(item) => {
                if item_is_anime(item) || (item.kind != MediaKind::Movie && any_anime_row) {
                    MediaKind::Anime
                } else {
                    item.kind
                }
            }
            None => {
                if winning_row.kind != MediaKind::Movie && any_anime_row {
                    MediaKind::Anime
                } else {
                    winning_row.kind
                }
            }
        };

        self.normalize_watched(&mut winning_row, Some(kind_hint));

        let mut item = catalog_item.unwrap_or_else(|| fallback_item_for_progress(&winning_row));
        if item.kind != MediaKind::Movie && any_anime_row {
            item.kind = MediaKind::Anime;
        }
        item.progress = Some(winning_row);
        item
    }

    /// Paginated Watch History for one section (`"movies"`, `"tv"`, or `"anime"`),
    /// ordered by most recently played qualifying row descending.
    pub async fn history_items(
        &self,
        section: &str,
        page: u32,
        page_size: usize,
    ) -> Result<(Vec<MediaItem>, bool)> {
        self.history_page(section, page, page_size, false, |batch| {
            std::future::ready(Ok(batch))
        })
        .await
    }

    /// Keep one stable history snapshot while applying viewer eligibility
    /// to bounded batches. The mixed section is used by Wrestling.
    pub async fn history_items_by_batch<Fut: Future<Output = Result<Vec<MediaItem>>>>(
        &self,
        section: &str,
        page: u32,
        page_size: usize,
        filter: impl FnMut(Vec<MediaItem>) -> Fut,
    ) -> Result<(Vec<MediaItem>, bool)> {
        self.history_page(section, page, page_size, true, filter)
            .await
    }

    async fn history_page<Fut: Future<Output = Result<Vec<MediaItem>>>>(
        &self,
        section: &str,
        page: u32,
        page_size: usize,
        filtered: bool,
        mut filter: impl FnMut(Vec<MediaItem>) -> Fut,
    ) -> Result<(Vec<MediaItem>, bool)> {
        if page_size == 0 || !matches!(section, "movies" | "tv" | "anime" | "mixed") {
            return Ok((Vec::new(), false));
        }
        let filter_movies = (section != "mixed").then_some(section == "movies");
        let groups = self
            .snapshot_qualifying_history_groups(filter_movies)
            .await?;
        if groups.is_empty() {
            return Ok((Vec::new(), false));
        }
        let offset = (page.saturating_sub(1) as usize).saturating_mul(page_size);
        let needed = offset.saturating_add(page_size).saturating_add(1);

        // Fast path for movies: section membership is already exact in memory,
        // so we only fetch catalog rows for the single requested page (+1 tie window).
        if section == "movies" && !filtered {
            if offset >= groups.len() {
                return Ok((Vec::new(), false));
            }
            let page_end = offset.saturating_add(page_size).min(groups.len());
            let has_more = page_end < groups.len();
            // Expand slice across any timestamp ties at both boundaries so
            // `item.id` tie-breaking stays exact.
            let mut lo = offset;
            let lo_ts = groups[offset].1.last_played;
            while lo > 0 && groups[lo - 1].1.last_played == lo_ts {
                lo -= 1;
            }
            let mut hi = page_end;
            let hi_ts = groups[page_end - 1].1.last_played;
            while hi < groups.len() && groups[hi].1.last_played == hi_ts {
                hi += 1;
            }
            let slice = &groups[lo..hi];
            let keys: Vec<&str> = slice.iter().map(|(k, _, _)| k.as_str()).collect();
            let payloads = self.fetch_catalog_payloads_for_keys(&keys).await?;
            let mut entries: Vec<MediaItem> = slice
                .iter()
                .map(|(k, row, any_anime)| {
                    self.materialize_history_entry(k, row.clone(), *any_anime, &payloads)
                })
                .collect();
            entries.sort_by(|a, b| {
                let a_ts = a.progress.as_ref().map(|p| p.last_played);
                let b_ts = b.progress.as_ref().map(|p| p.last_played);
                b_ts.cmp(&a_ts).then_with(|| a.id.cmp(&b.id))
            });
            let rel_start = offset - lo;
            let rel_end = (rel_start + page_size).min(entries.len());
            let mut page_items: Vec<MediaItem> = entries.drain(rel_start..rel_end).collect();
            self.stamp_saved_items(&mut page_items);
            return Ok((page_items, has_more));
        }

        // Walk sorted groups in bounded batches and stop once we
        // have collected `offset + page_size + 1` matching entries (plus any ties
        // at the boundary timestamp).
        const BATCH: usize = 64;
        let mut matched: Vec<MediaItem> = Vec::with_capacity(needed.min(groups.len()));
        let mut idx = 0;
        while idx < groups.len() {
            let end = (idx + BATCH).min(groups.len());
            let chunk = &groups[idx..end];
            let keys: Vec<&str> = chunk.iter().map(|(k, _, _)| k.as_str()).collect();
            let payloads = self.fetch_catalog_payloads_for_keys(&keys).await?;
            let mut batch = Vec::with_capacity(chunk.len());
            for (k, row, any_anime) in chunk {
                let item = self.materialize_history_entry(k, row.clone(), *any_anime, &payloads);
                let keep = match section {
                    "movies" | "mixed" => true,
                    "anime" => item.kind != MediaKind::Movie && item_is_anime(&item),
                    "tv" => item.kind != MediaKind::Movie && !item_is_anime(&item),
                    _ => false,
                };
                if keep {
                    batch.push(item);
                }
            }
            matched.extend(filter(batch).await?);
            idx = end;
            // Finish ties at the page boundary without unbounded SQL batches.
            if matched.len() >= needed
                && (idx == groups.len()
                    || groups[idx].1.last_played != groups[idx - 1].1.last_played)
            {
                break;
            }
        }
        matched.sort_by(|a, b| {
            let a_ts = a.progress.as_ref().map(|p| p.last_played);
            let b_ts = b.progress.as_ref().map(|p| p.last_played);
            b_ts.cmp(&a_ts).then_with(|| a.id.cmp(&b.id))
        });
        let total = matched.len();
        if offset >= total {
            return Ok((Vec::new(), false));
        }
        let end = offset.saturating_add(page_size).min(total);
        let has_more = end < total;
        let mut page_items: Vec<MediaItem> = matched.drain(offset..end).collect();
        self.stamp_saved_items(&mut page_items);
        Ok((page_items, has_more))
    }

    /// Distinct `(media_id, kind, tmdb_id)` of the most recently played qualifying
    /// history titles missing both `poster_path` and `backdrop_path` in `catalog_items`.
    /// TMDb titles carry their TMDb id; native AniList / work titles (`al:<id>`,
    /// `work:<id>`) carry `None` and hydrate from the works graph instead, so an
    /// AniList id is never handed to TMDb.
    pub async fn unhydrated_history_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, MediaKind, Option<u64>)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let groups = self.snapshot_qualifying_history_groups(None).await?;
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        const BATCH: usize = 64;
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(limit.min(groups.len()));
        let mut idx = 0;
        while idx < groups.len() && out.len() < limit {
            let mut end = (idx + BATCH).min(groups.len());
            let boundary_ts = groups[end - 1].1.last_played;
            while end < groups.len() && groups[end].1.last_played == boundary_ts {
                end += 1;
            }
            let chunk = &groups[idx..end];
            let keys: Vec<&str> = chunk.iter().map(|(k, _, _)| k.as_str()).collect();
            let payloads = self.fetch_catalog_payloads_for_keys(&keys).await?;
            let mut batch_entries: Vec<MediaItem> = chunk
                .iter()
                .map(|(k, row, any_anime)| {
                    self.materialize_history_entry(k, row.clone(), *any_anime, &payloads)
                })
                .collect();
            batch_entries.sort_by(|a, b| {
                let a_ts = a.progress.as_ref().map(|p| p.last_played);
                let b_ts = b.progress.as_ref().map(|p| p.last_played);
                b_ts.cmp(&a_ts).then_with(|| a.id.cmp(&b.id))
            });
            for item in batch_entries {
                if item.poster_path.is_some() || item.backdrop_path.is_some() {
                    continue;
                }
                let tmdb_id = if is_native_media_id(&item.id) {
                    None
                } else {
                    match item.ids.tmdb.or_else(|| parse_tmdb_media_id(&item.id)) {
                        Some(id) => Some(id),
                        None => continue,
                    }
                };
                if seen.insert(item.id.clone()) {
                    out.push((item.id, item.kind, tmdb_id));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            idx = end;
        }
        Ok(out)
    }

    /// Atomically remove all watch-progress rows for `media_id` (including its
    /// `series:` / `anime:` aliases), record a 24h undo snapshot when rows existed,
    /// and write a per-title tombstone so stale heartbeats or imports cannot resurrect it.
    pub async fn remove_history(&self, media_id: &str) -> Result<HistoryRemoveResponse> {
        self.know_title(media_id).await?;
        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &viewer::current()).await?;
        let title_keys = self.cache.title_keys(media_id);
        let title_key = title_keys[0].clone();
        let aliases = self.cache.history_ids(media_id);

        let sql = format!(
            "SELECT {PROGRESS_COLS} FROM watch_progress WHERE media_id {} AND viewer_id = ?{} ORDER BY media_id ASC, season ASC, episode ASC",
            in_clause(aliases.len()),
            aliases.len() + 1
        );
        let mut params: Vec<TursoValue> = aliases.iter().cloned().map(TursoValue::Text).collect();
        params.push(TursoValue::Text(viewer::current()));
        let mut db_rows = conn
            .query(&sql, params.clone())
            .await
            .context("failed to read watch progress rows for removal")?;
        let mut rows = Vec::new();
        while let Some(row) = db_rows.next().await? {
            rows.push(raw_row_to_progress(&row)?);
        }
        drop(db_rows);

        let now = Utc::now();
        // Anchor `cleared_through` at `max(newest_row, now)` so late reports from
        // other devices or external imports predating the removal cannot slip past
        // the tombstone (assumes NTP-synced client/server clocks).
        let cleared_through = rows
            .iter()
            .map(|r| r.last_played)
            .max()
            .map_or(now, |max_played| max_played.max(now));
        let existing_tombstone = self.cache.tombstone(media_id);
        let effective_cleared_through =
            existing_tombstone.map_or(cleared_through, |prev| prev.max(cleared_through));
        let removal_id = uuid::Uuid::new_v4().to_string();
        let removed_at = now.to_rfc3339();
        let prune_cutoff = (now - chrono::Duration::hours(24)).to_rfc3339();
        let effective_str = effective_cleared_through.to_rfc3339();

        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin history removal transaction")?;
        let mut bridge = works::LegacyBridge::new();
        let result: Result<()> = async {
            // Undo must never restore a file-local time without its file.
            let mut parts = HashMap::new();
            let scope = format!(
                "media_id {} AND viewer_id = ?{}",
                in_clause(aliases.len()), aliases.len() + 1
            );
            let mut removed = conn.query(
                &format!("DELETE FROM part_bookmarks WHERE {scope}
                 RETURNING season_num, unit_num, updated_at, candidate_id, start_secs, media_id"),
                params.clone(),
            ).await?;
            while let Some(row) = removed.next().await? {
                let coord = ProgressVersion(row.get(5)?, non_negative_u16(row.get(0)?), non_negative_u16(row.get(1)?),
                    parse_timestamp(&row.get::<String>(2)?));
                parts.insert(coord, velvet_proto::PartBookmark {
                    candidate_id: row.get(3)?, start_secs: row.get(4)?,
                });
            }
            drop(removed);
            let del_sql = format!("DELETE FROM watch_progress WHERE {scope}");
            conn.execute(&del_sql, params)
                .await
                .context("failed to delete watch progress rows")?;
            if !rows.is_empty() {
                let snapshot: Vec<_> = rows.iter().map(|row| HistorySnapshotRow {
                    timer_stopped: self.cache.timer_stopped(row),
                    part_bookmark: parts.remove(&ProgressVersion::from(row)),
                    progress: row.clone(),
                }).collect();
                let rows_json = serde_json::to_string(&snapshot)
                    .context("failed to encode removed watch progress rows")?;
                conn.execute(
                    r#"
                    INSERT INTO history_removals(
                        removal_id, title_key, media_id, rows_json, cleared_through, removed_at, restored, viewer_id
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)
                    "#,
                    (
                        removal_id.clone(),
                        title_key.clone(),
                        media_id.to_string(),
                        rows_json,
                        effective_str.clone(),
                        removed_at,
                        viewer::current(),
                    ),
                )
                .await
                .context("failed to insert history removal snapshot")?;
                conn.execute(
                    "DELETE FROM history_removals WHERE removed_at < ?1",
                    (prune_cutoff,),
                )
                .await
                .context("failed to prune expired history removals")?;
            }
            // Only bind a new tombstone removal_id when rows were actually snapshotted;
            // a duplicate zero-row removal (retry or second TV) must NOT overwrite an
            // existing tombstone's usable Undo token.
            let tombstone_removal_id: Option<String> = (!rows.is_empty()).then(|| removal_id.clone());
            conn.execute(
                r#"
                INSERT INTO history_tombstones(title_key, cleared_through, removal_id, viewer_id)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(viewer_id, title_key) DO UPDATE SET
                    cleared_through = excluded.cleared_through,
                    removal_id = COALESCE(excluded.removal_id, history_tombstones.removal_id)
                "#,
                (title_key.clone(), effective_str, tombstone_removal_id, viewer::current()),
            )
            .await
            .context("failed to upsert history tombstone")?;
            // The receipt projection of this title goes with its rows; native
            // receipts (other viewers, cuts, merged ranges) are untouched.
            for key in &title_keys {
                bridge.note_cleared(key, &aliases, effective_cleared_through);
            }
            bridge.flush(&conn, &self.cache).await?;
            Ok(())
        }
        .await;

        match result {
            Ok(()) => {
                self.commit_and_publish(
                    &conn,
                    "failed to commit history removal transaction",
                    || {
                        {
                            let mut map = write(&self.cache.progress);
                            let mut timers = write(&self.cache.timer_stops);
                            for alias in &aliases {
                                timers.retain(|stop| &stop.0 != alias);
                                map.remove(alias);
                            }
                        }
                        write(&self.cache.tombstones).insert(title_key, effective_cleared_through);
                        bridge.publish(&self.cache);
                    },
                )
                .await?;
                Ok(HistoryRemoveResponse {
                    removal_id,
                    media_id: media_id.to_string(),
                    removed_rows: rows.len(),
                })
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// Restore a previously removed title's progress snapshot by `removal_id`.
    /// Returns `Ok(None)` if no snapshot exists, the 24-hour undo window has
    /// expired, or a newer removal of the same title has superseded this token.
    pub async fn restore_history(
        &self,
        removal_id: &str,
    ) -> Result<Option<HistoryRestoreResponse>> {
        Ok(self
            .restore_history_checked(removal_id)
            .await?
            .map(|(r, _)| r))
    }

    /// Like [`Self::restore_history`], also returning whether this call freshly
    /// applied the restore (`true`) vs replayed an already-restored token (`false`).
    pub async fn restore_history_checked(
        &self,
        removal_id: &str,
    ) -> Result<Option<(HistoryRestoreResponse, bool)>> {
        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &viewer::current()).await?;
        let now = Utc::now();
        let cutoff = now - chrono::Duration::hours(24);
        let mut query_rows = conn
            .query(
                "SELECT rowid, title_key, media_id, rows_json, restored, removed_at FROM history_removals WHERE removal_id = ?1 AND viewer_id = ?2",
                (removal_id.to_string(),viewer::current()),
            )
            .await
            .context("failed to read history removal snapshot")?;
        let Some(row) = query_rows.next().await? else {
            return Ok(None);
        };
        let this_rowid: i64 = row.get(0)?;
        let title_key: String = row.get(1)?;
        let media_id: String = row.get(2)?;
        let rows_json: String = row.get(3)?;
        let restored: i64 = row.get(4)?;
        let removed_at_str: String = row.get(5)?;
        drop(query_rows);

        if restored == 0 && parse_timestamp(&removed_at_str) < cutoff {
            let _ = conn
                .execute(
                    "DELETE FROM history_removals WHERE removed_at < ?1",
                    (cutoff.to_rfc3339(),),
                )
                .await;
            return Ok(None);
        }

        // Guard against superseded Undo tokens: if a newer removal of the same
        // title occurred after this snapshot (either recorded on an active
        // tombstone or as a newer `history_removals` row), refuse to restore or
        // replay stale progress. The two removals may have gone by different
        // ids of the title, so every key it goes by counts.
        let title_keys = self.cache.title_keys(&title_key);
        let keys_clause = in_clause(title_keys.len());
        let key_params = |rest: Vec<TursoValue>| -> Vec<TursoValue> {
            let keys = title_keys.iter().cloned().map(TursoValue::Text);
            keys.chain(rest).collect()
        };
        let next_param = title_keys.len() + 1;
        let viewer_param = || TursoValue::Text(viewer::current());
        let mut tomb_rows = conn
            .query(
                &format!(
                    "SELECT removal_id FROM history_tombstones WHERE title_key {keys_clause} AND viewer_id = ?{next_param}"
                ),
                key_params(vec![viewer_param()]),
            )
            .await
            .context("failed to check active history tombstones")?;
        let mut tombstoned = false;
        let mut tombstone_ids = Vec::new();
        while let Some(row) = tomb_rows.next().await? {
            tombstoned = true;
            tombstone_ids.extend(nullable_text(row.get_value(0)?));
        }
        drop(tomb_rows);
        if !tombstone_ids.is_empty() && !tombstone_ids.iter().any(|id| id == removal_id) {
            return Ok(None);
        }
        let mut newer_rows = conn
            .query(
                &format!(
                    "SELECT 1 FROM history_removals WHERE title_key {keys_clause} AND viewer_id = ?{next_param} \
                     AND removal_id != ?{} AND (removed_at > ?{} OR (removed_at = ?{} AND rowid > ?{})) LIMIT 1",
                    next_param + 1,
                    next_param + 2,
                    next_param + 2,
                    next_param + 3,
                ),
                key_params(vec![
                    viewer_param(),
                    TursoValue::Text(removal_id.to_string()),
                    TursoValue::Text(removed_at_str.clone()),
                    TursoValue::Integer(this_rowid),
                ]),
            )
            .await
            .context("failed to check for newer history removals")?;
        let has_newer_removal = newer_rows.next().await?.is_some();
        drop(newer_rows);
        if has_newer_removal {
            return Ok(None);
        }

        let snapshot: Vec<HistorySnapshotRow> = serde_json::from_str(&rows_json)
            .context("history removal snapshot contains invalid JSON")?;
        let timers: HashSet<_> = snapshot
            .iter()
            .filter(|r| r.timer_stopped)
            .map(|r| ProgressVersion::from(&r.progress))
            .collect();
        let parts: HashMap<_, _> = snapshot
            .iter()
            .filter_map(|r| Some((ProgressVersion::from(&r.progress), r.part_bookmark.clone()?)))
            .collect();
        let rows: Vec<_> = snapshot.into_iter().map(|r| r.progress).collect();
        let kind_hint = kind_hint_for_title(&conn, &title_key, &media_id, &rows).await;
        let snapshot_latest = rows
            .iter()
            .max_by(|a, b| progress_recency_cmp(a, b))
            .cloned()
            .map(|mut p| {
                if !timers.contains(&ProgressVersion::from(&p)) {
                    normalize_watched(&mut p, kind_hint);
                }
                p
            });
        let latest_for_title = || {
            let aliases = self.cache.history_ids(&media_id);
            let map = read(&self.cache.progress);
            aliases
                .iter()
                .filter_map(|id| map.get(id))
                .flatten()
                .max_by(|a, b| progress_recency_cmp(a, b))
                .cloned()
                .map(|mut p| {
                    self.normalize_watched(&mut p, kind_hint);
                    p
                })
                .or_else(|| snapshot_latest.clone())
        };

        if restored != 0 {
            // If the title was tombstoned again after this restore, do not replay
            // stale snapshot progress.
            if tombstoned {
                return Ok(None);
            }
            let latest_progress = latest_for_title();
            return Ok(Some((
                HistoryRestoreResponse {
                    removal_id: removal_id.to_string(),
                    media_id,
                    restored_rows: rows.len(),
                    latest_progress,
                },
                false,
            )));
        }

        let prune_cutoff = cutoff.to_rfc3339();
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin history restore transaction")?;
        let mut bridge = works::LegacyBridge::new();
        let result: Result<Vec<WatchProgress>> = async {
            conn.execute(
                &format!(
                    "DELETE FROM history_tombstones WHERE title_key {keys_clause} AND viewer_id = ?{next_param}"
                ),
                key_params(vec![viewer_param()]),
            )
            .await
            .context("failed to delete history tombstones")?;
            for key in &title_keys {
                bridge.note_tombstone_lifted(key);
            }
            let mut written = Vec::with_capacity(rows.len());
            for progress in &rows {
                let timed = timers.contains(&ProgressVersion::from(progress));
                let changed = upsert_watch_progress_conn(&conn, progress, timed).await?;
                if changed > 0 {
                    written.push(progress.clone());
                    bridge.note_progress(progress, timed);
                }
            }
            conn.execute(
                "UPDATE history_removals SET restored = 1 WHERE removal_id = ?1 AND viewer_id = ?2",
                (removal_id.to_string(), viewer::current()),
            )
            .await
            .context("failed to mark history removal restored")?;
            conn.execute(
                "DELETE FROM history_removals WHERE removed_at < ?1 AND removal_id != ?2",
                (prune_cutoff, removal_id.to_string()),
            )
            .await
            .context("failed to prune expired history removals")?;
            bridge.flush(&conn, &self.cache).await?;
            for row in &written {
                if let Some(part) = parts.get(&ProgressVersion::from(row)) {
                    self.write_part_bookmark(&conn, &bridge, row, Some(part)).await?;
                }
            }
            Ok(written)
        }
        .await;

        match result {
            Ok(written) => {
                self.commit_and_publish(
                    &conn,
                    "failed to commit history restore transaction",
                    || {
                        {
                            let mut tombstones = write(&self.cache.tombstones);
                            for key in &title_keys {
                                tombstones.remove(key);
                            }
                        }
                        let refs: Vec<&WatchProgress> = written.iter().collect();
                        self.cache.store_progress_many(&refs, &bridge);
                        bridge.publish(&self.cache);
                    },
                )
                .await?;
                let latest_progress = latest_for_title();
                Ok(Some((
                    HistoryRestoreResponse {
                        removal_id: removal_id.to_string(),
                        media_id,
                        restored_rows: rows.len(),
                        latest_progress,
                    },
                    true,
                )))
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }
}

/// Strict TMDb id of a TMDb-namespaced media id: `movie:`, `series:`, `tv:`,
/// `anime:` (plus `show:`, the canonical history key for those three show
/// spellings). Native ids are never TMDb ids: `al:206814` is an AniList id
/// and `work:12` a Velvet work id, so both return `None` instead of
/// colliding with TMDb #206814 / #12 (the "Love Me, Don't Go" bug).
pub fn parse_tmdb_media_id(media_id: &str) -> Option<u64> {
    let (prefix, raw) = media_id.split_once(':')?;
    if !matches!(prefix, "movie" | "series" | "tv" | "anime" | "show") {
        return None;
    }
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&id| id > 0)
}

fn anilist_raw(media_id: &str) -> Option<&str> {
    media_id
        .strip_prefix("al:")
        .or_else(|| media_id.strip_prefix("anilist:"))
        .filter(|raw| !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
}

/// Native work-graph ids: `al:` (also `anilist:`) and `work:`.
pub fn is_native_media_id(media_id: &str) -> bool {
    anilist_raw(media_id).is_some()
        || media_id
            .strip_prefix("work:")
            .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
}

/// Raw id shared by the `series:` / `anime:` / `tv:` spellings of one show
/// (a bare id counts as its own raw form); `None` for every other namespace.
fn show_alias_raw(media_id: &str) -> Option<&str> {
    match media_id.split_once(':') {
        Some(("series" | "anime" | "tv", raw)) if !raw.is_empty() => Some(raw),
        Some(_) => None,
        None => Some(media_id),
    }
}

/// Persisted overrides are independent of the TV's hardware defaults.
pub fn device_override_key(id: &str) -> String {
    format!("device_profile_override:{id}")
}

/// Canonical per-title key used for Watch History collapsing and tombstones.
/// Unifies `series:<raw>`, `anime:<raw>`, and legacy `tv:<raw>` under `show:<raw>`.
pub fn canonical_history_key(media_id: &str) -> String {
    if let Some(raw) = media_id
        .strip_prefix("series:")
        .or_else(|| media_id.strip_prefix("anime:"))
        .or_else(|| media_id.strip_prefix("tv:"))
    {
        format!("show:{raw}")
    } else {
        media_id.to_string()
    }
}

fn show_progress_ids(raw: &str) -> Vec<String> {
    vec![
        format!("series:{raw}"),
        format!("anime:{raw}"),
        format!("tv:{raw}"),
    ]
}

/// Every `watch_progress.media_id` spelling of a title, including the
/// canonical `show:<id>` key the receipt projection also knows.
fn title_spellings(media_id: &str) -> Vec<String> {
    let title_key = canonical_history_key(media_id);
    let mut spellings = title_key
        .strip_prefix("show:")
        .map(show_progress_ids)
        .unwrap_or_default();
    spellings.push(title_key);
    spellings
}

/// Continue Watching and episode details must select the same bookmark,
/// including an imported lease with a position but no duration.
pub fn has_resume_point(row: &WatchProgress) -> bool {
    !row.watched && (row.percent > 1.0 || position_only(row))
}

// Older named leases kept a real position but neither a runtime nor a
// percentage. A missing duration must not bury an imported resume point.
fn position_only(row: &WatchProgress) -> bool {
    row.duration_secs.is_none() && row.position_secs > 0.0 && row.percent == 0.0
}

fn progress_recency_cmp(a: &WatchProgress, b: &WatchProgress) -> std::cmp::Ordering {
    a.last_played
        .cmp(&b.last_played)
        .then_with(|| a.season.cmp(&b.season))
        .then_with(|| a.episode.cmp(&b.episode))
        .then_with(|| a.media_id.cmp(&b.media_id))
}

async fn kind_hint_for_title(
    conn: &Connection,
    title_key: &str,
    media_id: &str,
    rows: &[WatchProgress],
) -> Option<MediaKind> {
    if media_id.starts_with("anime:")
        || rows
            .iter()
            .any(|r| r.kind == MediaKind::Anime || r.media_id.starts_with("anime:"))
    {
        return Some(MediaKind::Anime);
    }
    if let Some(raw) = title_key.strip_prefix("show:")
        && let Ok(mut db_rows) = conn
            .query(
                "SELECT payload FROM catalog_items WHERE id IN (?1, ?2, ?3)",
                (
                    format!("anime:{raw}"),
                    format!("series:{raw}"),
                    format!("tv:{raw}"),
                ),
            )
            .await
    {
        while let Ok(Some(row)) = db_rows.next().await {
            if let Ok(payload) = row.get::<String>(0)
                && let Ok(item) = serde_json::from_str::<MediaItem>(&payload)
                && item_is_anime(&item)
            {
                return Some(MediaKind::Anime);
            }
        }
    }
    None
}

async fn configure_conn(conn: &Connection, file_backed: bool) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    if file_backed {
        let mut rows = conn.query("PRAGMA journal_mode = WAL", ()).await?;
        let mode = rows
            .next()
            .await?
            .and_then(|r| r.get::<String>(0).ok())
            .unwrap_or_default();
        if !mode.eq_ignore_ascii_case("wal") {
            anyhow::bail!(
                "SQLite WAL mode could not be enabled (got journal_mode={mode:?}); \
                 ensure the data directory is on a local filesystem that supports WAL shared memory"
            );
        }
    }
    // Foreign keys are required on every open, including when the schema
    // has already been stamped.
    run_pragma(conn, "PRAGMA foreign_keys = ON").await?;
    let fk = read_integer_pragma(conn, "PRAGMA foreign_keys").await?;
    anyhow::ensure!(fk == 1, "SQLite failed to enable PRAGMA foreign_keys = ON");
    for pragma in PRAGMAS {
        if let Err(err) = run_pragma(conn, pragma).await {
            tracing::warn!(pragma, error = %err, "database pragma rejected; continuing with the default");
        }
    }
    Ok(())
}

async fn read_integer_pragma(conn: &Connection, sql: &str) -> Result<i64> {
    let mut rows = conn.query(sql, ()).await?;
    let value = rows
        .next()
        .await?
        .context("missing database PRAGMA value")?
        .get::<i64>(0)?;
    while rows.next().await?.is_some() {}
    Ok(value)
}

/// Data-only compatibility fixes must still run even when no DDL changed, and
/// so must an index that came without a new [`SCHEMA_EPOCH`].
async fn migration_rows_present(conn: &Connection) -> Result<bool> {
    let row = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM work_id_sequence WHERE singleton = 1)
            AND EXISTS (SELECT 1 FROM search_revision WHERE id = 1)
            AND EXISTS (SELECT 1 FROM brain_kv WHERE key = 'lens.cursor_key')
            AND EXISTS (SELECT 1 FROM sqlite_schema
               WHERE type = 'index' AND name = 'adapter_items_newest')
            AND NOT EXISTS (SELECT 1 FROM brain_kv
               WHERE key >= 'segments:v1:introdb:' AND key < 'segments:v1:introdb;')
            AND NOT EXISTS (SELECT 1 FROM brain_kv
               WHERE key >= 'segments:v2:slots:introdb:' AND key < 'segments:v2:slots:introdb;')",
        )
        .await?
        .query_row(())
        .await?;
    Ok(row.get::<i64>(0)? != 0)
}

async fn schema_stamp(conn: &Connection) -> Result<Option<i64>> {
    let cookie = read_integer_pragma(conn, "PRAGMA schema_version").await?;
    // If the cookie does not fit, stay on the safe migration path.
    Ok(u16::try_from(cookie)
        .ok()
        .map(|cookie| (SCHEMA_EPOCH << 16) | i64::from(cookie)))
}

/// DDL identifiers and declarations come only from the schema modules.
async fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    declaration: &str,
) -> Result<()> {
    let mut columns = conn
        .query(format!("PRAGMA table_info({table})"), ())
        .await?;
    while let Some(row) = columns.next().await? {
        if row.get::<String>(1)? == column {
            return Ok(());
        }
    }
    drop(columns);
    conn.execute(
        format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"),
        (),
    )
    .await?;
    Ok(())
}

fn check_schema_epoch(stamp: i64, path: Option<&Path>) -> Result<i64> {
    let stored_epoch = stamp >> 16;
    if !(0..=SCHEMA_EPOCH).contains(&stored_epoch) {
        let loc = path
            .map(|p| format!(" ({})", p.display()))
            .unwrap_or_default();
        anyhow::bail!(
            "refusing to open database{loc}: schema epoch {stored_epoch:#x} is newer than \
             this Velvet build supports ({SCHEMA_EPOCH:#x}). Upgrade velvet-brain or restore \
             a pre-migration backup (`*.pre-*`) before downgrading."
        );
    }
    Ok(stored_epoch)
}

fn append_os_suffix(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    std::path::PathBuf::from(os)
}

fn stage_synced_copy(src: &Path, tmp: &Path) -> Result<()> {
    std::fs::copy(src, tmp).with_context(|| {
        format!(
            "failed to copy pre-migration snapshot {} -> {}",
            src.display(),
            tmp.display()
        )
    })?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(tmp)
        .with_context(|| format!("failed to sync pre-migration snapshot {}", tmp.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to sync pre-migration snapshot {}", tmp.display()))?;
    Ok(())
}

fn rename_replace(tmp: &Path, dst: &Path) -> Result<()> {
    #[cfg(windows)]
    if dst.exists() {
        std::fs::remove_file(dst)
            .with_context(|| format!("failed to replace existing snapshot {}", dst.display()))?;
    }
    std::fs::rename(tmp, dst).with_context(|| {
        format!(
            "failed to publish pre-migration snapshot {} -> {}",
            tmp.display(),
            dst.display()
        )
    })
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(anyhow::Error::new(err).context(format!(
            "failed to remove stale snapshot {}",
            path.display()
        ))),
    }
}

fn snapshot_before_migration(path: &Path, stored_epoch: i64) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let db_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("database path has no valid file name")?;
    let backup_path = parent.join(format!("{db_name}.pre-{stored_epoch:04x}"));
    let wal_src = append_os_suffix(path, "-wal");
    let wal_dst = append_os_suffix(&backup_path, "-wal");

    // Stage and fsync both files to temporary paths BEFORE touching any
    // existing snapshot, then remove any old main snapshot, publish/clear the
    // WAL, and finally publish the new main snapshot so an interrupted write
    // can never pair an old main file with a newer WAL or stale WAL.
    let tmp_suffix = format!(".tmp-{}", std::process::id());
    let main_tmp = append_os_suffix(&backup_path, &tmp_suffix);
    let wal_tmp = append_os_suffix(&wal_dst, &tmp_suffix);
    let has_wal = wal_src.is_file();

    let res = (|| -> Result<()> {
        stage_synced_copy(path, &main_tmp)?;
        if has_wal {
            stage_synced_copy(&wal_src, &wal_tmp)?;
        }
        remove_if_exists(&backup_path)?;
        if has_wal {
            rename_replace(&wal_tmp, &wal_dst)?;
        } else {
            remove_if_exists(&wal_dst)?;
        }
        rename_replace(&main_tmp, &backup_path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&main_tmp);
        let _ = std::fs::remove_file(&wal_tmp);
    }
    res?;

    tracing::info!(
        from_epoch = %format!("{stored_epoch:#x}"),
        to_epoch = %format!("{SCHEMA_EPOCH:#x}"),
        backup = %backup_path.display(),
        "saved pre-migration database snapshot"
    );
    prune_migration_backups(parent, db_name, MAX_MIGRATION_BACKUPS);
    Ok(())
}

fn prune_migration_backups(parent: &Path, db_name: &str, keep: usize) {
    let prefix = format!("{db_name}.pre-");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let mut snapshots: Vec<(i64, std::path::PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        if suffix.ends_with("-wal") || suffix.contains(".tmp-") {
            continue;
        }
        if let Ok(epoch) = i64::from_str_radix(suffix, 16) {
            snapshots.push((epoch, entry.path()));
        }
    }
    if snapshots.len() <= keep {
        return;
    }
    snapshots.sort_by_key(|(epoch, _)| *epoch);
    for (_, old_path) in &snapshots[..snapshots.len() - keep] {
        let _ = std::fs::remove_file(old_path);
        let _ = std::fs::remove_file(append_os_suffix(old_path, "-wal"));
    }
}

/// Run a PRAGMA, draining any result row it returns.
async fn run_pragma(conn: &Connection, pragma: &str) -> Result<()> {
    let mut rows = conn.query(pragma, ()).await?;
    while rows.next().await?.is_some() {}
    Ok(())
}

/// Import only. Newest wins, then watched. Resolve remaining ties by
/// progress and stable metadata so even conflicting exports converge.
fn import_order(a: &WatchProgress, b: &WatchProgress) -> std::cmp::Ordering {
    a.last_played
        .cmp(&b.last_played)
        .then_with(|| a.watched.cmp(&b.watched))
        .then_with(|| a.percent.total_cmp(&b.percent))
        .then_with(|| a.position_secs.total_cmp(&b.position_secs))
        .then_with(|| {
            a.duration_secs
                .partial_cmp(&b.duration_secs)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .then_with(|| a.title.cmp(&b.title))
        .then_with(|| a.kind.as_str().cmp(b.kind.as_str()))
}

/// Insert or update one legacy row: a newer-or-equal `last_played` that
/// changes anything wins. One cached statement; returns rows changed
/// (0 when the stored row is newer or identical).
async fn upsert_watch_progress_conn(
    conn: &Connection,
    progress: &WatchProgress,
    timer_stopped: bool,
) -> Result<u64> {
    let season = progress.season.map(i64::from).unwrap_or(-1);
    let episode = progress.episode.map(i64::from).unwrap_or(-1);
    conn.prepare_cached(
        r#"
        INSERT INTO watch_progress (
            media_id, kind, title, season, episode, position_secs, duration_secs,
            percent, watched, last_played, timer_stopped, viewer_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        ON CONFLICT (viewer_id, media_id, season, episode) DO UPDATE SET
            kind = excluded.kind,
            title = excluded.title,
            position_secs = excluded.position_secs,
            duration_secs = excluded.duration_secs,
            percent = excluded.percent,
            watched = excluded.watched,
            timer_stopped = excluded.timer_stopped,
            last_played = excluded.last_played
        WHERE watch_progress.last_played <= excluded.last_played
          AND (
            watch_progress.kind != excluded.kind OR watch_progress.title != excluded.title OR
            watch_progress.position_secs != excluded.position_secs OR
            watch_progress.duration_secs IS NOT excluded.duration_secs OR
            watch_progress.percent != excluded.percent OR watch_progress.watched != excluded.watched OR
            watch_progress.timer_stopped != excluded.timer_stopped OR
            watch_progress.last_played != excluded.last_played
          )
        "#,
    )
    .await
    .context("failed to prepare watch progress upsert")?
    .execute((
        progress.media_id.clone(),
        progress.kind.as_str().to_string(),
        progress.title.clone(),
        season,
        episode,
        progress.position_secs,
        progress.duration_secs,
        f64::from(progress.percent),
        if progress.watched { 1i64 } else { 0i64 },
        progress.last_played.to_rfc3339(),
        i64::from(timer_stopped),
        viewer::current(),
    ))
    .await
    .context("failed to upsert watch progress")
}

fn raw_row_to_progress(row: &sqlite::Row) -> Result<WatchProgress> {
    let raw_kind = row.get::<String>(1)?;
    Ok(WatchProgress {
        media_id: row.get(0)?,
        kind: MediaKind::parse(&raw_kind)
            .ok_or_else(|| anyhow!("unknown media kind {raw_kind:?}"))?,
        title: row.get(2)?,
        season: non_negative_u16(row.get::<i64>(3)?),
        episode: non_negative_u16(row.get::<i64>(4)?),
        position_secs: row.get(5)?,
        duration_secs: row.get(6)?,
        percent: row.get::<f64>(7)? as f32,
        watched: row.get::<i64>(8)? != 0,
        last_played: DateTime::parse_from_rfc3339(&row.get::<String>(9)?)
            .map(|dt| dt.with_timezone(&Utc))
            .context("invalid watch progress timestamp")?,
    })
}

fn non_negative_u16(value: i64) -> Option<u16> {
    if value < 0 {
        None
    } else {
        u16::try_from(value).ok()
    }
}

fn nullable_text(value: TursoValue) -> Option<String> {
    match value {
        TursoValue::Text(s) => Some(s),
        _ => None,
    }
}

fn fallback_item_for_progress(progress: &WatchProgress) -> MediaItem {
    // Only TMDb-namespaced ids carry a TMDb id; `al:` / `work:` stay `None`.
    let tmdb = parse_tmdb_media_id(&progress.media_id);
    MediaItem {
        id: progress.media_id.clone(),
        ids: ExternalIds {
            tmdb,
            imdb: None,
            trakt: None,
        },
        kind: progress.kind,
        title: progress.title.clone(),
        year: None,
        premiered: None,
        overview: String::new(),
        rating: None,
        rating_source: None,
        mdblist_score: None,
        runtime_mins: None,
        certification: None,
        director: None,
        genres: Vec::new(),
        poster_path: None,
        landscape_path: None,
        backdrop_path: None,
        clearlogo_path: None,
        trailer_youtube_key: None,
        // Leave original_language unset on unhydrated fallbacks so authoritative
        // catalog/TMDb metadata wins during stream resolution (anime still falls
        // back to "ja" in Brain only after authoritative lookup has no answer).
        original_language: None,
        palette: Default::default(),
        progress: Some(progress.clone()),
        up_next: None,
        work_id: None,
        airing: None,
        poster_has_title: true,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    }
}

/// Minimal card for a native work no catalog row describes yet (Continue
/// Watching hydration fills its art and title from AniList).
fn native_fallback_item(media_id: &str, work: &velvet_proto::works::WorkRecord) -> MediaItem {
    MediaItem {
        id: media_id.to_string(),
        ids: ExternalIds {
            tmdb: None,
            imdb: None,
            trakt: None,
        },
        kind: if work.entity_kind == velvet_proto::works::EntityKind::Movie {
            MediaKind::Movie
        } else {
            MediaKind::Anime
        },
        title: work.canonical_title.clone(),
        year: work.year,
        premiered: None,
        overview: work.overview.clone().unwrap_or_default(),
        rating: None,
        rating_source: None,
        mdblist_score: None,
        runtime_mins: work.runtime_mins,
        certification: None,
        director: None,
        genres: Vec::new(),
        poster_path: None,
        landscape_path: None,
        backdrop_path: None,
        clearlogo_path: None,
        trailer_youtube_key: None,
        original_language: None,
        palette: Default::default(),
        progress: None,
        up_next: None,
        work_id: Some(work.work_id),
        airing: None,
        poster_has_title: true,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    }
}

fn in_clause(len: usize) -> String {
    if len == 1 {
        "= ?1".into()
    } else {
        let placeholders = (1..=len)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("IN ({placeholders})")
    }
}

pub fn is_fresh(updated_at: DateTime<Utc>, now: DateTime<Utc>, max_age_secs: u64) -> bool {
    let age = now.signed_duration_since(updated_at).num_seconds();
    age >= 0 && (age as u64) < max_age_secs
}

/// Unparseable timestamps are treated as ancient so the entry counts as stale.
fn parse_timestamp(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

/// Percent at which a title counts as watched: anime episodes end with
/// credits plus a next-episode preview, so 88%; everything else 90%.
pub fn watched_threshold(kind: MediaKind) -> f32 {
    match kind {
        MediaKind::Anime => 88.0,
        MediaKind::Movie | MediaKind::Series => 90.0,
    }
}

/// Mark `progress` watched when it crossed the completion threshold. The
/// `kind_hint` (e.g. the catalog item's kind) wins over the progress row's
/// own kind, since imported anime rows are often stored as `series`.
/// Work-relative unit of TMDb `(season, episode)` inside one crosswalk alias
/// span. A whole-show alias (no span) maps season 1 episode N to unit N; an
/// open-ended span (`ep_end: None`) keeps mapping newly aired episodes.
pub fn crosswalk_span_unit(
    span: Option<&velvet_proto::works::AliasSpan>,
    season: u16,
    episode: u16,
) -> Option<u32> {
    let episode = u32::from(episode);
    match span {
        None => (season == 1 && episode >= 1).then_some(episode),
        Some(s) => {
            if s.season.unwrap_or(1) != season {
                return None;
            }
            let start = s.ep_start.unwrap_or(1);
            if episode < start || s.ep_end.is_some_and(|end| episode > end) {
                return None;
            }
            Some(s.work_ep_start.unwrap_or(1) + (episode - start))
        }
    }
}

/// Has `unit` of `work` aired? Never past a known episode count; never for an
/// upcoming work; for a releasing work only below the scheduled next episode
/// (`next_episode` 3 → units 1–2 aired, even with no episode count), and not
/// at all when that schedule is unknown (a planned total is not an aired
/// count). Finished / cancelled / unknown-status works: within the count.
pub fn unit_has_aired(
    work: &velvet_proto::works::WorkRecord,
    next_episode: Option<u32>,
    unit: u32,
) -> bool {
    use velvet_proto::works::WorkStatus;
    if work.episode_count.is_some_and(|n| unit > n) {
        return false;
    }
    match work.status {
        Some(WorkStatus::Upcoming) => false,
        Some(WorkStatus::Releasing) => next_episode.is_some_and(|n| unit < n),
        _ => true,
    }
}

/// Watched rows of a [`Database::legacy_overlay`] as synthetic viewer
/// receipts (work-relative episodes), for merging into "next unit" picks.
pub fn overlay_watched_receipts(
    overlay: &HashMap<i64, HashMap<u32, WatchProgress>>,
) -> HashMap<i64, Vec<velvet_proto::works::WatchReceipt>> {
    overlay
        .iter()
        .map(|(&work_id, units)| {
            let receipts = units
                .iter()
                .filter(|(_, row)| row.watched)
                .map(|(&unit, row)| velvet_proto::works::WatchReceipt {
                    viewer_id: viewer::current(),
                    work_id,
                    unit_kind: velvet_proto::works::UnitKind::Episode,
                    season: None,
                    unit_start: Some(unit),
                    unit_end: Some(unit),
                    cut: velvet_proto::works::WatchCut::default(),
                    position_secs: row.position_secs,
                    duration_secs: row.duration_secs,
                    percent: row.percent,
                    watched: true,
                    source_print: None,
                    last_played: row.last_played,
                })
                .collect::<Vec<_>>();
            (work_id, receipts)
        })
        .filter(|(_, r)| !r.is_empty())
        .collect()
}

pub fn normalize_watched(progress: &mut WatchProgress, kind_hint: Option<MediaKind>) {
    let kind = if progress.media_id.starts_with("anime:") {
        MediaKind::Anime
    } else {
        kind_hint.unwrap_or(progress.kind)
    };
    if !progress.watched && progress.percent >= watched_threshold(kind) {
        progress.watched = true;
    }
}

fn item_is_anime(item: &MediaItem) -> bool {
    item.kind == MediaKind::Anime
        || item.id.starts_with("anime:")
        || item.genres.iter().any(|g| g.eq_ignore_ascii_case("anime"))
        || item
            .progress
            .as_ref()
            .is_some_and(|p| p.kind == MediaKind::Anime || p.media_id.starts_with("anime:"))
}

fn empty_warm_rail(section: &str) -> HomeRail {
    let (id, title) = match section {
        "movies" => ("movies-warm", "Movies"),
        "tv" => ("tv-warm", "TV Shows"),
        _ => ("anime-warm", "Anime"),
    };
    HomeRail {
        id: id.into(),
        section: section.into(),
        title: title.into(),
        card_style: CardStyle::Poster,
        items: Vec::new(),
    }
}

fn card_style_str(style: CardStyle) -> &'static str {
    match style {
        CardStyle::Poster => "poster",
        CardStyle::Landscape => "landscape",
    }
}

fn non_blank_opt(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

fn is_local_artwork_path(path: &str) -> bool {
    path.starts_with("/api/v1/artwork/")
}

/// Artwork that is fetched from another host instead of from the Brain.
pub fn is_external_artwork(path: &str) -> bool {
    !path.starts_with('/') || path.starts_with("//")
}

/// Image hosts of the built-in catalogs. Their URLs carry no keys, and clients
/// load them directly while the Brain has no copy (`prewarm_artwork = false`).
const CATALOG_ARTWORK_ORIGINS: [&str; 7] = [
    "https://image.tmdb.org/",
    "https://s1.anilist.co/",
    "https://s2.anilist.co/",
    "https://s3.anilist.co/",
    "https://s4.anilist.co/",
    "https://media.trakt.tv/",
    "https://walter.trakt.tv/",
];

/// External artwork from anywhere but the built-in catalogs. Rows written
/// before addon artwork was proxied hold such URLs, addon keys included.
pub fn is_foreign_artwork(path: &str) -> bool {
    is_external_artwork(path)
        && !CATALOG_ARTWORK_ORIGINS
            .iter()
            .any(|origin| path.starts_with(origin))
}

fn drop_foreign_artwork(item: &mut MediaItem) {
    drop_artwork(item, is_foreign_artwork);
}

fn drop_artwork(item: &mut MediaItem, unwanted: fn(&str) -> bool) {
    for field in [
        &mut item.poster_path,
        &mut item.landscape_path,
        &mut item.backdrop_path,
        &mut item.clearlogo_path,
    ] {
        field.take_if(|path| unwanted(path));
    }
}

fn merge_artwork_path(existing: Option<String>, incoming: Option<String>) -> Option<String> {
    let existing = non_blank_opt(existing);
    let incoming = non_blank_opt(incoming);
    match (existing, incoming) {
        (Some(old), Some(new)) if is_local_artwork_path(&old) && !is_local_artwork_path(&new) => {
            Some(old)
        }
        (old, new) => new.or(old),
    }
}

/// Merge an incoming catalog item over a previously persisted copy so bare
/// feed/search items never wipe hydrated fields (IMDb/Trakt IDs, clearlogos,
/// trailers, runtime, certification, local artwork, palette, or Anime kind).
pub fn merge_catalog_item(existing: MediaItem, mut incoming: MediaItem) -> MediaItem {
    let expected_tmdb = parse_tmdb_media_id(&incoming.id);
    // Never carry fields across a Movie <-> Series/Anime boundary or from a
    // mismatched TMDb identity onto a refreshed catalog row.
    if (existing.kind == MediaKind::Movie) != (incoming.kind == MediaKind::Movie)
        || (existing.ids.tmdb.is_some()
            && incoming.ids.tmdb.is_some()
            && existing.ids.tmdb != incoming.ids.tmdb)
        || (expected_tmdb.is_some()
            && existing.ids.tmdb.is_some()
            && existing.ids.tmdb != expected_tmdb)
    {
        return incoming;
    }
    if existing.kind == MediaKind::Anime && incoming.kind == MediaKind::Series {
        incoming.kind = MediaKind::Anime;
    }
    incoming.ids.tmdb = incoming.ids.tmdb.or(existing.ids.tmdb);
    incoming.ids.imdb =
        non_blank_opt(incoming.ids.imdb).or_else(|| non_blank_opt(existing.ids.imdb));
    incoming.ids.trakt = incoming.ids.trakt.or(existing.ids.trakt);
    if incoming.title.trim().is_empty() {
        incoming.title = existing.title;
    }
    incoming.year = incoming.year.or(existing.year);
    incoming.premiered =
        non_blank_opt(incoming.premiered).or_else(|| non_blank_opt(existing.premiered));
    if incoming.overview.trim().is_empty() {
        incoming.overview = existing.overview;
    }
    if incoming.rating_source.is_none()
        && (incoming.rating.is_none() || existing.rating_source.is_some())
    {
        incoming.rating = existing.rating;
        incoming.rating_source = existing.rating_source;
    }
    incoming.mdblist_score = incoming.mdblist_score.or(existing.mdblist_score);
    incoming.runtime_mins = incoming.runtime_mins.or(existing.runtime_mins);
    incoming.certification =
        non_blank_opt(incoming.certification).or_else(|| non_blank_opt(existing.certification));
    incoming.director =
        non_blank_opt(incoming.director).or_else(|| non_blank_opt(existing.director));
    if incoming.genres.is_empty() {
        incoming.genres = existing.genres;
    }
    // The title flag describes whichever poster survives the merge.
    let keeps_old_poster = non_blank_opt(existing.poster_path.clone())
        .is_some_and(|old| is_local_artwork_path(&old))
        && non_blank_opt(incoming.poster_path.clone())
            .is_none_or(|new| !is_local_artwork_path(&new));
    if keeps_old_poster {
        incoming.poster_has_title = existing.poster_has_title;
    }
    // Likewise the composed-backdrop flag follows whichever backdrop survives.
    let keeps_old_backdrop = non_blank_opt(existing.backdrop_path.clone())
        .is_some_and(|old| is_local_artwork_path(&old))
        && non_blank_opt(incoming.backdrop_path.clone())
            .is_none_or(|new| !is_local_artwork_path(&new));
    if keeps_old_backdrop {
        incoming.backdrop_is_composed = existing.backdrop_is_composed;
    }
    incoming.work_id = incoming.work_id.or(existing.work_id);
    incoming.poster_path = merge_artwork_path(existing.poster_path, incoming.poster_path);
    incoming.landscape_path = merge_artwork_path(existing.landscape_path, incoming.landscape_path);
    incoming.backdrop_path = merge_artwork_path(existing.backdrop_path, incoming.backdrop_path);
    incoming.clearlogo_path = merge_artwork_path(existing.clearlogo_path, incoming.clearlogo_path);
    incoming.trailer_youtube_key = non_blank_opt(incoming.trailer_youtube_key)
        .or_else(|| non_blank_opt(existing.trailer_youtube_key));
    incoming.original_language = non_blank_opt(incoming.original_language)
        .or_else(|| non_blank_opt(existing.original_language));
    if incoming.palette == AdaptivePalette::default() {
        incoming.palette = existing.palette;
    }
    incoming
}

/// Busy timeout for the bulk publish connection.
const BULK_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Busy timeout for the shared connection: long enough to outlast a large
/// first-scan publish on the bulk connection.
const FOREGROUND_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Prepare only on the first changed row, reusing SQLite's statement LRU cache.
struct InventoryWrite<'a> {
    conn: &'a Connection,
    sql: &'static str,
    stmt: Option<sqlite::Statement>,
}

impl<'a> InventoryWrite<'a> {
    fn new(conn: &'a Connection, sql: &'static str) -> Self {
        Self {
            conn,
            sql,
            stmt: None,
        }
    }

    async fn execute(&mut self, params: impl sqlite::IntoParams) -> sqlite::Result<u64> {
        let stmt = match &mut self.stmt {
            Some(stmt) => stmt,
            None => self.stmt.insert(self.conn.prepare_cached(self.sql).await?),
        };
        stmt.execute(params).await
    }
}

async fn run_write_tx<T>(
    conn: &Connection,
    context: &'static str,
    write: impl AsyncFnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    conn.execute("BEGIN IMMEDIATE", ()).await?;
    match write(conn).await {
        Ok(value) => {
            commit_or_rollback(conn, context).await?;
            Ok(value)
        }
        Err(err) => {
            let _ = conn.rollback_sync();
            Err(err)
        }
    }
}

async fn connect_bulk(lease: &Arc<OpenLease>) -> Result<Connection> {
    let bulk = Connection::open(lease, BULK_STMT_CACHE).with_context(|| {
        format!(
            "failed to open bulk SQLite connection {}",
            lease.path().display()
        )
    })?;
    configure_conn(&bulk, true).await?;
    // Disable inline auto-checkpoint during bulk COMMIT so Tokio workers never
    // stall on WAL checkpoint I/O; `BulkWriter` runs a PASSIVE checkpoint on
    // `spawn_blocking` immediately after the publish.
    let _ = run_pragma(&bulk, "PRAGMA wal_autocheckpoint = 0").await;
    // Bulk publishes are background work: wait out foreground writers.
    bulk.busy_timeout(BULK_BUSY_TIMEOUT)?;
    Ok(bulk)
}

type BulkGuard = tokio::sync::OwnedMutexGuard<Option<Connection>>;

/// The bulk connection, and the WAL checkpoint that follows each publish.
///
/// Dropping it, with the last `VelvetDb`, closes the connection before the
/// drop returns. Otherwise a checkpoint could keep the files open for a while
/// longer, and Windows refuses to delete or replace a file SQLite has open.
#[derive(Default)]
struct BulkWriter {
    conn: Arc<Mutex<Option<Connection>>>,
    /// Holds the connection from a publish until its checkpoint is done.
    checkpoint: CheckpointSlot,
}

type CheckpointSlot = Arc<std::sync::Mutex<Option<BulkGuard>>>;

impl BulkWriter {
    /// Run a `PASSIVE` checkpoint on the blocking pool. The connection stays
    /// locked meanwhile, so the next publish awaits it instead of blocking.
    fn checkpoint_in_background(&self, conn: BulkGuard) {
        *lock_slot(&self.checkpoint) = Some(conn);
        let job = CheckpointJob(Some(Arc::clone(&self.checkpoint)));
        drop(tokio::task::spawn_blocking(move || job.run()));
    }
}

impl Drop for BulkWriter {
    fn drop(&mut self) {
        // Cancels a checkpoint that has not started, and waits for one that
        // has: it holds the slot. That cannot deadlock, because a running one
        // only does file I/O and has its thread already. Closing the last
        // connection checkpoints the whole WAL anyway.
        lock_slot(&self.checkpoint).take();
    }
}

fn lock_slot(slot: &CheckpointSlot) -> std::sync::MutexGuard<'_, Option<BulkGuard>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// A queued checkpoint. It owns no part of the database, only the slot.
struct CheckpointJob(Option<CheckpointSlot>);

impl CheckpointJob {
    fn run(mut self) {
        let Some(slot) = self.0.take() else {
            return;
        };
        let mut slot = lock_slot(&slot);
        // Let go of the connection before the slot, see `BulkWriter::drop`.
        if let Some(guard) = slot.take()
            && let Some(conn) = guard.as_ref()
        {
            let _ = conn.checkpoint_passive_sync();
        }
    }
}

impl Drop for CheckpointJob {
    fn drop(&mut self) {
        // The runtime shut down before the checkpoint ran.
        if let Some(slot) = self.0.take() {
            lock_slot(&slot).take();
        }
    }
}

/// Holds the bulk connection and writer gate for one transaction; if dropped
/// mid-transaction (cancelled caller) it synchronously rolls back (or evicts
/// the connection if rollback fails) BEFORE releasing `write_gate`.
struct BulkTxGuard(Option<(BulkGuard, tokio::sync::OwnedMutexGuard<()>)>);

impl BulkTxGuard {
    fn conn(&self) -> &Connection {
        self.0
            .as_ref()
            .and_then(|(g, _)| g.as_ref())
            .expect("bulk connection present")
    }
}

impl Drop for BulkTxGuard {
    fn drop(&mut self) {
        let Some((mut guard, _gate)) = self.0.take() else {
            return;
        };
        if let Some(conn) = guard.as_ref()
            && !conn.is_autocommit()
        {
            tracing::warn!("rolling back a bulk transaction abandoned by a cancelled caller");
            if conn.rollback_sync().is_err() || !conn.is_autocommit() {
                *guard = None;
            }
        }
    }
}

/// `COMMIT` the open transaction; if that fails, `ROLLBACK` so the shared
/// connection is never left inside a transaction, then return the error.
async fn commit_or_rollback(conn: &Connection, context: &'static str) -> Result<()> {
    if let Err(err) = conn.execute("COMMIT", ()).await {
        let _ = conn.rollback_sync();
        return Err(anyhow::Error::new(err).context(context));
    }
    Ok(())
}

// Older payloads can contain a whole Saved or Continue Watching card.
// Only the history projection can supply these fields, including after undo.
fn clear_catalog_progress(item: &mut MediaItem) {
    item.saved = false;
    item.owned = None;
    item.print_ready = None;
    item.progress = None;
    item.watched = false;
    item.up_next = None;
}

fn decode_catalog_item(payload: &str) -> serde_json::Result<MediaItem> {
    let mut item = serde_json::from_str(payload)?;
    clear_catalog_progress(&mut item);
    drop_foreign_artwork(&mut item);
    Ok(item)
}

/// What a page of a custom addon adds to a catalog upsert.
struct AddonCatalogWrite<'a> {
    artwork_sources: &'a [(String, String)],
    /// Whether the addon is still configured as when the page was asked for.
    current: &'a (dyn Fn() -> bool + Send + Sync),
}

async fn insert_kv_if_absent(
    conn: &Connection,
    entries: &[(String, String)],
    now: &str,
) -> Result<()> {
    for (key, value) in entries {
        conn.execute(
            "INSERT OR IGNORE INTO brain_kv(key, value, updated_at) VALUES (?1, ?2, ?3)",
            (key.clone(), value.clone(), now.to_owned()),
        )
        .await
        .context("failed to write brain key/value batch entry")?;
    }
    Ok(())
}

/// Upsert catalog items on an already-locked connection, merging each incoming
/// item with any stored row (one batched `SELECT ... IN (...)` per chunk) and
/// returning the merged items in input order. With `brain_artwork_only` no
/// external artwork is kept, whichever side of the merge it is from.
async fn upsert_catalog_items_conn(
    conn: &Connection,
    cache: &DbCache,
    items: &[MediaItem],
    now: &str,
    observed_at: &str,
    brain_artwork_only: bool,
) -> Result<Vec<MediaItem>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique_ids = Vec::with_capacity(items.len());
    let mut seen = HashSet::with_capacity(items.len());
    let mut duplicates = HashSet::new();
    for item in items {
        let id = item.id.as_str();
        if seen.insert(id) {
            unique_ids.push(id);
        } else {
            duplicates.insert(id);
        }
    }
    let mut existing_map: HashMap<String, MediaItem> = HashMap::new();
    for chunk in unique_ids.chunks(500) {
        let sql = format!(
            "SELECT id, payload FROM catalog_items WHERE id {}",
            in_clause(chunk.len())
        );
        let params: Vec<TursoValue> = chunk
            .iter()
            .map(|id| TursoValue::Text((*id).into()))
            .collect();
        let mut rows = conn
            .query(&sql, params)
            .await
            .context("failed to read existing catalog items")?;
        while let Some(row) = rows.next().await? {
            let id: String = row.get(0)?;
            if let Some(payload) = nullable_text(row.get_value(1)?) {
                match decode_catalog_item(&payload) {
                    Ok(parsed) => {
                        existing_map.insert(id, parsed);
                    }
                    Err(err) => tracing::warn!(
                        id = %id,
                        error = %err,
                        "stored catalog payload is invalid JSON; overwriting without merge"
                    ),
                }
            }
        }
    }

    let mut lookup_alias = None;
    let mut upsert = conn
        .prepare_cached(
            "INSERT INTO catalog_items(id, kind, payload, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, payload = excluded.payload,
             updated_at = excluded.updated_at",
        )
        .await
        .context("failed to prepare catalog item upsert")?;
    let mut merged_items = Vec::with_capacity(items.len());
    for item in items {
        let mut merged = match existing_map.remove(&item.id) {
            Some(existing) => merge_catalog_item(existing, item.clone()),
            None => item.clone(),
        };
        clear_catalog_progress(&mut merged);
        if brain_artwork_only {
            drop_artwork(&mut merged, is_external_artwork);
        }
        if item.rating_source == Some(velvet_proto::RatingSource::Tmdb)
            && let Some(tmdb) = item.ids.tmdb
        {
            // The v1 TMDb catalog carries an already vote-gated score. Associate
            // it only with a unique, confirmed whole-work alias.
            let kind = if item.kind == MediaKind::Movie {
                "movie"
            } else {
                "tv"
            };
            let stmt = match &mut lookup_alias {
                Some(stmt) => stmt,
                None => lookup_alias.insert(
                    conn.prepare_cached(
                        "SELECT DISTINCT work_id FROM entity_aliases WHERE namespace = 'tmdb'
                     AND entity_kind = ?1 AND external_id = ?2 AND state = 'confirmed'
                     AND span_json IS NULL LIMIT 2",
                    )
                    .await?,
                ),
            };
            let mut rows = stmt.query((kind, tmdb.to_string())).await?;
            if let Some(row) = rows.next().await?
                && rows.next().await?.is_none()
            {
                let work_id = row.get(0)?;
                drop(rows);
                works::write_work_rating(
                    conn,
                    work_id,
                    "tmdb",
                    item.rating.and_then(works::score_100),
                    observed_at,
                )
                .await?;
                merged.rating = works::read_work_rating(conn, work_id, "tmdb")
                    .await?
                    .map(|score| f32::from(score) / 10.0);
            }
        }
        let payload = serde_json::to_string(&merged).context("failed to encode catalog item")?;
        upsert
            .execute((merged.id.as_str(), merged.kind.as_str(), payload, now))
            .await
            .context("failed to upsert catalog item")?;
        if duplicates.contains(merged.id.as_str()) {
            existing_map.insert(merged.id.clone(), merged.clone());
        }
        cache.imdb.learn_from(&merged);
        merged_items.push(merged);
    }
    Ok(merged_items)
}

pub mod lenses;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_path(name: &str) -> std::path::PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "velvet-db-test-{name}-{}-{nanos}-{n}",
            std::process::id()
        ))
    }

    async fn test_db(name: &str) -> (VelvetDb, std::path::PathBuf) {
        let path = temp_path(name);
        let db = VelvetDb::open(&path).await.unwrap();
        (db, path)
    }

    fn sample_progress(percent: f32, watched: bool) -> WatchProgress {
        WatchProgress {
            media_id: "movie:693134".into(),
            kind: MediaKind::Movie,
            title: "Dune: Part Two".into(),
            season: None,
            episode: None,
            position_secs: 2400.0,
            duration_secs: Some(9960.0),
            percent,
            watched,
            last_played: Utc.with_ymd_and_hms(2025, 2, 3, 4, 5, 6).unwrap(),
        }
    }

    #[tokio::test]
    async fn watch_progress_upsert_is_idempotent_and_read_back() {
        let (db, path) = test_db("progress").await;
        let progress = sample_progress(42.0, false);
        assert_eq!(db.upsert_watch_progress(&progress).await.unwrap(), 1);
        assert_eq!(db.upsert_watch_progress(&progress).await.unwrap(), 0);
        let loaded = db
            .watch_progress("movie:693134", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.percent, 42.0);
        assert!(!loaded.watched);
        assert_eq!(loaded.position_secs, 2400.0);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn catalog_devices_trailer_and_kv_round_trip() {
        let (db, path) = test_db("roundtrip").await;
        let item = MediaItem {
            id: "movie:1".into(),
            ids: ExternalIds {
                tmdb: Some(1),
                imdb: None,
                trakt: None,
            },
            kind: MediaKind::Movie,
            title: "Test Film".into(),
            year: Some(2024),
            premiered: None,
            overview: "overview".into(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: vec!["Drama".into()],
            poster_path: None,
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            original_language: None,
            palette: AdaptivePalette::default(),
            progress: None,
            up_next: None,
            work_id: None,
            airing: None,
            poster_has_title: true,
            backdrop_is_composed: false,
            connections: Vec::new(),
            run: None,
            print_ready: None,
            owned: None,
            ended: None,
            saved: false,
            watched: false,
        };
        db.upsert_catalog_item(&item).await.unwrap();
        assert_eq!(
            db.get_catalog_item("movie:1").await.unwrap().unwrap().title,
            "Test Film"
        );
        assert_eq!(
            db.search_catalog("test", Some(MediaKind::Movie), 10)
                .await
                .unwrap()
                .len(),
            1
        );

        let device = DeviceProfile::fire_tv_aftdct31("tv-1");
        db.register_device(&device).await.unwrap();
        assert_eq!(
            db.get_device("tv-1").await.unwrap().unwrap().model,
            "AFTDCT31"
        );

        let trailer = TrailerResponse {
            youtube_key: "abc".into(),
            stream_url: Some("https://example.invalid/video.mp4".into()),
            mime_type: Some("video/mp4".into()),
            width: Some(1920),
            height: Some(1080),
            title: Some("Trailer".into()),
        };
        db.cache_trailer("movie:1", &trailer).await.unwrap();
        assert_eq!(
            db.cached_trailer_entry("movie:1")
                .await
                .unwrap()
                .unwrap()
                .0
                .youtube_key,
            "abc"
        );

        db.kv_set("hello", "world").await.unwrap();
        assert_eq!(db.kv_get("hello").await.unwrap().as_deref(), Some("world"));
        let _ = std::fs::remove_file(path);
    }

    /// The addon is edited while its page is being written.
    #[tokio::test]
    async fn an_obsolete_addon_page_leaves_no_rows_and_no_artwork_mappings() {
        let (db, path) = test_db("addon-page").await;
        let card = |poster: Option<&str>| -> MediaItem {
            serde_json::from_value(serde_json::json!({
                "id": "movie:tt1", "ids": {"tmdb": null, "imdb": "tt1", "trakt": null},
                "kind": "movie", "title": "One", "overview": "", "genres": [],
                "poster_path": poster, "palette": AdaptivePalette::default()
            }))
            .unwrap()
        };
        let mapping = [(
            "artwork:src:poster:a".to_owned(),
            "https://a.test/".to_owned(),
        )];
        for valid_checks in 0..3 {
            let asked = AtomicUsize::new(0);
            let current = || asked.fetch_add(1, Ordering::SeqCst) < valid_checks;
            let items = [card(Some("/api/v1/artwork/poster/a.webp"))];
            let stored = db
                .upsert_addon_catalog_items(&items, &mapping, Utc::now(), &current)
                .await
                .unwrap();
            let kept = valid_checks == 2;
            assert_eq!(stored.is_some(), kept, "{valid_checks}");
            let row = db.get_catalog_item("movie:tt1").await.unwrap();
            assert_eq!(row.is_some(), kept, "{valid_checks}");
            let source = db.kv_get(&mapping[0].0).await.unwrap();
            assert_eq!(source.is_some(), kept, "{valid_checks}");
        }

        // No side of the merge brings in artwork of another host.
        let mut raw = card(Some("https://a.test/KEY/poster.jpg"));
        raw.id = "movie:tt2".into();
        for incoming_poster in [raw.poster_path.clone(), None] {
            db.upsert_catalog_item(&raw).await.unwrap();
            let incoming = MediaItem {
                poster_path: incoming_poster,
                ..raw.clone()
            };
            let stored = db
                .upsert_addon_catalog_items(&[incoming], &[], Utc::now(), &|| true)
                .await
                .unwrap();
            assert_eq!(stored.unwrap()[0].poster_path, None);
            let row = db.get_catalog_item("movie:tt2").await.unwrap().unwrap();
            assert_eq!(row.poster_path, None);
        }
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn upsert_watch_progress_batch_is_transactional_and_idempotent() {
        let (db, db_path) = test_db("batch-upsert").await;
        assert_eq!(db.upsert_watch_progress_batch(&[]).await.unwrap(), 0);

        let batch = vec![
            WatchProgress {
                media_id: "movie:693134".into(),
                kind: MediaKind::Movie,
                title: "Dune: Part Two".into(),
                season: None,
                episode: None,
                position_secs: 0.0,
                duration_secs: None,
                percent: 100.0,
                watched: true,
                last_played: Utc.with_ymd_and_hms(2025, 2, 3, 4, 5, 6).unwrap(),
            },
            episode_progress("series:83867", MediaKind::Series, 1, 3, 42.5, false, 5),
        ];

        assert_eq!(db.upsert_watch_progress_batch(&batch).await.unwrap(), 2);
        assert_eq!(db.upsert_watch_progress_batch(&batch).await.unwrap(), 0);

        // Older timestamp is ignored; newer timestamp updates.
        let older = episode_progress("series:83867", MediaKind::Series, 1, 3, 10.0, false, 2);
        let newer = episode_progress("series:83867", MediaKind::Series, 1, 3, 75.0, false, 9);
        assert_eq!(
            db.upsert_watch_progress_batch(&[older, newer])
                .await
                .unwrap(),
            1
        );
        let saved = db
            .watch_progress("series:83867", Some(1), Some(3))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.percent, 75.0);

        let _ = std::fs::remove_file(db_path);
    }

    #[tokio::test]
    async fn tied_partial_imports_converge_without_restricting_live_rewinds() {
        let (db, path) = test_db("import-rewind").await;
        let early = sample_progress(20.0, false);
        let mut late = sample_progress(70.0, false);
        late.last_played = early.last_played;
        assert_eq!(
            db.upsert_watch_progress_batch(&[late.clone(), early.clone()])
                .await
                .unwrap(),
            1
        );
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        assert_eq!(
            db.upsert_watch_progress_batch(std::slice::from_ref(&early))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.upsert_watch_progress_batch(std::slice::from_ref(&late))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.watch_progress(&early.media_id, None, None)
                .await
                .unwrap()
                .unwrap()
                .percent,
            70.0
        );
        assert_eq!(db.upsert_watch_progress(&early).await.unwrap(), 1);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn upsert_watch_progress_batch_rolls_back_cache_and_disk_on_failure() {
        let (db, db_path) = test_db("batch-rollback").await;
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "CREATE TRIGGER fail_second_row BEFORE INSERT ON watch_progress \
                 WHEN NEW.media_id = 'movie:fail-trigger' \
                 BEGIN SELECT RAISE(ABORT, 'forced batch failure'); END",
                (),
            )
            .await
            .unwrap();
        }
        let first = sample_progress(35.0, false);
        let mut second = sample_progress(60.0, false);
        second.media_id = "movie:fail-trigger".into();

        assert!(
            db.upsert_watch_progress_batch(&[first.clone(), second])
                .await
                .is_err(),
            "forced trigger error must fail the batch"
        );
        // Neither the in-memory cache nor a freshly reopened database may retain the first row.
        assert!(
            db.watch_progress(&first.media_id, None, None)
                .await
                .unwrap()
                .is_none(),
            "in-memory cache leaked rolled-back row"
        );
        drop(db);
        let reopened = VelvetDb::open(&db_path).await.unwrap();
        assert!(
            reopened
                .watch_progress(&first.media_id, None, None)
                .await
                .unwrap()
                .is_none(),
            "reopened DB leaked rolled-back row"
        );
        let _ = std::fs::remove_file(db_path);
    }

    #[tokio::test]
    async fn home_snapshot_has_landscape_continue_and_warm_rails_quickly() {
        let (db, path) = test_db("home").await;
        db.upsert_watch_progress(&sample_progress(42.0, false))
            .await
            .unwrap();
        let mut watched = sample_progress(100.0, true);
        watched.media_id = "movie:watched".into();
        db.upsert_watch_progress(&watched).await.unwrap();
        let mut done = sample_progress(96.0, false);
        done.media_id = "movie:done".into();
        db.upsert_watch_progress(&done).await.unwrap();

        let item = fallback_item_for_progress(&sample_progress(42.0, false));
        let rail = HomeRail {
            id: "movies-warm".into(),
            section: "movies".into(),
            title: "Movies".into(),
            card_style: CardStyle::Poster,
            items: vec![item],
        };
        db.upsert_home_rail(&rail, 0).await.unwrap();

        let snapshot = db.build_home_snapshot("Test Brain").await.unwrap();
        assert_eq!(snapshot.rails.len(), 6);
        assert_eq!(snapshot.rails[0].id, "continue-movies");
        assert_eq!(snapshot.rails[0].card_style, CardStyle::Landscape);
        assert_eq!(snapshot.rails[0].items.len(), 1);
        assert_eq!(snapshot.rails[0].items[0].id, "movie:693134");
        assert_eq!(snapshot.rails[3].section, "movies");
        assert_eq!(snapshot.rails[3].items.len(), 1);
        assert_eq!(snapshot.rails[4].title, "TV Shows");
        assert_eq!(snapshot.rails[5].title, "Anime");

        for _ in 0..3 {
            let _ = db.build_home_snapshot("Test Brain").await.unwrap();
        }
        let start = std::time::Instant::now();
        let _ = db.build_home_snapshot("Test Brain").await.unwrap();
        if std::env::var_os("VELVET_PERF_GATES").is_some() {
            assert!(
                start.elapsed().as_millis() < 5,
                "home snapshot took {:?}",
                start.elapsed()
            );
        }
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn concurrent_queries_and_writes_do_not_panic_under_load() {
        let (db, path) = test_db("concurrent-load").await;
        db.upsert_watch_progress(&sample_progress(45.0, false))
            .await
            .unwrap();
        let mut tasks = Vec::new();
        for i in 0..16 {
            let db = db.clone();
            tasks.push(tokio::spawn(async move {
                let profile = DeviceProfile::fire_tv_aftdct31(format!("tv-{i}"));
                db.register_device(&profile).await.unwrap();
                let snap = db.build_home_snapshot("Concurrent Brain").await.unwrap();
                assert!(!snap.rails.is_empty());
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let _ = std::fs::remove_file(path);
    }

    fn episode_progress(
        media_id: &str,
        kind: MediaKind,
        season: u16,
        episode: u16,
        percent: f32,
        watched: bool,
        day: u32,
    ) -> WatchProgress {
        WatchProgress {
            media_id: media_id.into(),
            kind,
            title: "Show".into(),
            season: Some(season),
            episode: Some(episode),
            position_secs: 600.0,
            duration_secs: Some(1440.0),
            percent,
            watched,
            last_played: Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0).unwrap(),
        }
    }

    fn next_episode(air_day: u32) -> UpNextPick {
        UpNextPick {
            display_season: None,
            season: 1,
            episode: 4,
            air_date: Some(format!("2026-10-{air_day:02}")),
            air_timestamp: Some(Utc.with_ymd_and_hms(2026, 10, air_day, 0, 0, 0).unwrap()),
        }
    }

    #[tokio::test]
    async fn air_ledger_anchors_union_only_current_personal_winners() {
        let (db, path) = test_db("cw-viewer-anchors").await;
        for (id, media, season, day, watched) in [
            (HOUSEHOLD_VIEWER, "series:42", 2, 1, true),
            ("profile:sam", "series:42", 3, 2, true),
            ("profile:sam", "anime:42", 1, 3, true),
            ("viewer:alex", "tv:42", 4, 4, true),
            ("profile:lee", "series:42", 1, 5, true),
            ("profile:lee", "series:42", 5, 6, false),
            ("profile:kim", "tv:42", 2, 7, true),
        ] {
            let row = episode_progress(
                media,
                MediaKind::Series,
                season,
                1,
                if watched { 100.0 } else { 20.0 },
                watched,
                day,
            );
            viewer::scope(id.into(), db.upsert_watch_progress(&row))
                .await
                .unwrap();
        }
        assert_eq!(
            db.air_ledger_anchors().await.unwrap(),
            [(42, 2), (42, 4), (42, 1)]
        );
        viewer::scope("profile:sam".into(), async {
            assert_eq!(db.watched_series_candidates().await.unwrap().len(), 1);
            db.remove_history("series:42").await.unwrap();
            assert_eq!(db.air_ledger_anchors().await.unwrap(), [(42, 2), (42, 4)]);
            assert!(db.watched_series_candidates().await.unwrap().is_empty());
        })
        .await;
        assert_eq!(db.watched_series_candidates().await.unwrap()[0].1, 2);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn up_next_collapses_aliases_and_survives_history_undo() {
        let (db, path) = test_db("cw-up-next-undo").await;
        let mut catalog = make_catalog_item(
            "series:42",
            MediaKind::Series,
            Some(42),
            vec!["Anime"],
            None,
        );
        catalog.up_next = Some(UpNextRef {
            display_season: None,
            season: 1,
            episode: 9,
            air_date: None,
        });
        db.upsert_catalog_item(&catalog).await.unwrap();
        assert!(
            db.get_catalog_item("series:42")
                .await
                .unwrap()
                .unwrap()
                .up_next
                .is_none()
        );

        let watched = episode_progress("series:42", MediaKind::Series, 1, 3, 88.6, false, 4);
        db.upsert_watch_progress(&watched).await.unwrap();
        assert_eq!(
            db.watched_series_candidates().await.unwrap(),
            [(42, 1, watched.last_played)]
        );
        db.upsert_watch_progress(&episode_progress(
            "anime:42",
            MediaKind::Anime,
            1,
            4,
            0.5,
            false,
            5,
        ))
        .await
        .unwrap();
        let resolve = |show: &ShowWatchState<'_>| {
            assert_eq!(show.show, ShowRef::Tmdb(42));
            assert_eq!(show.rows.len(), 2);
            assert_eq!(show.anchor.episode, Some(3));
            assert!(show.anchor.watched);
            Some(next_episode(3))
        };
        let cards = db.continue_watching_items_with(resolve).await.unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].kind, MediaKind::Anime);
        assert_eq!(cards[0].up_next.as_ref().unwrap().episode, 4);
        let anchor = cards[0].progress.as_ref().unwrap();
        assert_eq!(anchor.media_id, "series:42");
        assert_eq!(anchor.episode, Some(3));
        assert_eq!(
            db.watched_series_candidates().await.unwrap(),
            [(42, 1, anchor.last_played)]
        );

        let removed = db.remove_history(&cards[0].id).await.unwrap();
        assert_eq!(removed.removed_rows, 2);
        assert!(
            db.continue_watching_items_with(resolve)
                .await
                .unwrap()
                .is_empty()
        );
        db.restore_history(&removed.removal_id)
            .await
            .unwrap()
            .unwrap();
        let restored = db.continue_watching_items_with(resolve).await.unwrap();
        assert_eq!(restored[0].up_next, cards[0].up_next);
        assert_eq!(restored[0].progress.as_ref().unwrap().episode, Some(3));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn up_next_resumes_partial_target_and_orders_each_rail_by_effective_recency() {
        let (db, path) = test_db("cw-up-next-order").await;
        let mut rows = vec![
            episode_progress("series:1", MediaKind::Series, 1, 4, 40.0, false, 2),
            episode_progress("series:1", MediaKind::Series, 1, 3, 100.0, true, 10),
            episode_progress("series:2", MediaKind::Series, 1, 3, 100.0, true, 3),
            movie_progress_at("movie:1", 40.0, false, 1),
        ];
        rows.extend((3..=28).map(|id| {
            episode_progress(
                &format!("series:{id}"),
                MediaKind::Series,
                1,
                3,
                100.0,
                true,
                9,
            )
        }));
        db.upsert_watch_progress_batch(&rows).await.unwrap();

        let home = db
            .build_home_snapshot_with("Test", |show| {
                Some(next_episode(if show.show == ShowRef::Tmdb(2) {
                    20
                } else {
                    3
                }))
            })
            .await
            .unwrap();
        let tv = &home
            .rails
            .iter()
            .find(|rail| rail.id == "continue-tv")
            .unwrap()
            .items;
        assert_eq!(tv.len(), 24);
        assert_eq!(tv[0].id, "series:2");
        assert_eq!(tv[0].up_next.as_ref().unwrap().episode, 4);
        assert_eq!(tv[1].id, "series:1");
        assert_eq!(tv[1].up_next, None);
        assert_eq!(tv[1].progress.as_ref().unwrap().episode, Some(4));
        let movies = &home
            .rails
            .iter()
            .find(|rail| rail.id == "continue-movies")
            .unwrap()
            .items;
        assert_eq!(movies.len(), 1);
        assert_eq!(movies[0].id, "movie:1");
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn continue_watching_skips_stale_rows_superseded_by_newer_episodes() {
        let (db, path) = test_db("cw-stale").await;
        // Edgerunners-style history: S2E1 abandoned at 60%, then later episodes watched.
        db.upsert_watch_progress(&episode_progress(
            "series:105248",
            MediaKind::Series,
            2,
            1,
            60.0,
            false,
            1,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:105248",
            MediaKind::Series,
            1,
            10,
            100.0,
            true,
            20,
        ))
        .await
        .unwrap();
        // A different show whose newest row is genuinely in progress stays.
        db.upsert_watch_progress(&episode_progress(
            "series:1",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            2,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:1",
            MediaKind::Series,
            1,
            2,
            40.0,
            false,
            3,
        ))
        .await
        .unwrap();
        let snapshot = db.build_home_snapshot("Test").await.unwrap();
        let tv = snapshot
            .rails
            .iter()
            .find(|r| r.id == "continue-tv")
            .unwrap();
        let ids: Vec<&str> = tv.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["series:1"]);
        assert_eq!(tv.items[0].progress.as_ref().unwrap().episode, Some(2));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn anime_counts_as_watched_at_88_percent_and_stays_out_of_continue_tv() {
        let (db, path) = test_db("cw-anime").await;
        db.upsert_watch_progress(&episode_progress(
            "anime:260463",
            MediaKind::Anime,
            1,
            3,
            88.6,
            false,
            5,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "anime:30",
            MediaKind::Anime,
            1,
            4,
            60.0,
            false,
            6,
        ))
        .await
        .unwrap();
        // Live-action at 89% is still in progress (90% threshold).
        db.upsert_watch_progress(&episode_progress(
            "series:7",
            MediaKind::Series,
            1,
            1,
            89.0,
            false,
            7,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:8",
            MediaKind::Series,
            1,
            1,
            91.0,
            false,
            8,
        ))
        .await
        .unwrap();
        let snapshot = db.build_home_snapshot("Test").await.unwrap();
        let rail = |id: &str| -> Vec<String> {
            snapshot
                .rails
                .iter()
                .find(|r| r.id == id)
                .unwrap()
                .items
                .iter()
                .map(|i| i.id.clone())
                .collect()
        };
        assert_eq!(rail("continue-anime"), ["anime:30"]);
        assert_eq!(rail("continue-tv"), ["series:7"]);

        let done = db
            .watch_progress("anime:260463", Some(1), Some(3))
            .await
            .unwrap()
            .unwrap();
        assert!(done.watched, "anime episode at 88.6% must count as watched");
        let mut imported = episode_progress("series:9", MediaKind::Series, 1, 1, 88.5, false, 9);
        normalize_watched(&mut imported, None);
        assert!(!imported.watched);
        normalize_watched(&mut imported, Some(MediaKind::Anime));
        assert!(imported.watched);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn latest_media_progress_is_series_aware() {
        let (db, path) = test_db("latest-progress").await;
        db.upsert_watch_progress(&episode_progress(
            "series:42",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            1,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:42",
            MediaKind::Series,
            1,
            2,
            30.0,
            false,
            4,
        ))
        .await
        .unwrap();
        assert!(
            db.watch_progress("series:42", None, None)
                .await
                .unwrap()
                .is_none()
        );
        let latest = db
            .latest_media_progress("series:42", MediaKind::Series)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((latest.season, latest.episode), (Some(1), Some(2)));
        // An anime-kind catalog id still finds history stored under series:<id>.
        let via_anime = db
            .latest_media_progress("anime:42", MediaKind::Anime)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(via_anime.episode, Some(2));
        db.upsert_watch_progress(&sample_progress(42.0, false))
            .await
            .unwrap();
        assert!(
            db.latest_media_progress("movie:693134", MediaKind::Movie)
                .await
                .unwrap()
                .is_some()
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn batched_progress_matches_single_lookups_in_one_query() {
        let (db, path) = test_db("batched-progress").await;
        db.upsert_watch_progress(&episode_progress(
            "series:42",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            1,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:42",
            MediaKind::Series,
            1,
            2,
            30.0,
            false,
            4,
        ))
        .await
        .unwrap();
        // Anime finished at 88.6% stored as series: must normalize to watched.
        db.upsert_watch_progress(&episode_progress(
            "series:77",
            MediaKind::Series,
            1,
            3,
            88.6,
            false,
            6,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&sample_progress(42.0, false))
            .await
            .unwrap();
        // 120 items with no history: batch must still answer in one call.
        let mut keys: Vec<(String, MediaKind)> = (0..120)
            .map(|i| (format!("movie:{}", 900_000 + i), MediaKind::Movie))
            .collect();
        keys.push(("series:42".into(), MediaKind::Series));
        keys.push(("anime:42".into(), MediaKind::Anime));
        keys.push(("anime:77".into(), MediaKind::Anime));
        keys.push(("movie:693134".into(), MediaKind::Movie));
        let batch = db.latest_progress_for_ids(&keys).await.unwrap();
        assert_eq!(batch.len(), 4);
        for (id, kind) in &keys {
            let single = db.latest_media_progress(id, *kind).await.unwrap();
            let key = |p: &WatchProgress| {
                (
                    p.media_id.clone(),
                    p.season,
                    p.episode,
                    p.watched,
                    p.percent.to_bits(),
                    p.last_played,
                )
            };
            assert_eq!(
                batch.get(id).map(key),
                single.as_ref().map(key),
                "{id} batch/single mismatch"
            );
        }
        assert_eq!(batch["anime:42"].episode, Some(2));
        assert!(batch["anime:77"].watched);
        assert!(db.latest_progress_for_ids(&[]).await.unwrap().is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn progress_cache_matches_disk_after_reopen_and_pragmas_apply() {
        let (db, path) = test_db("cache-reopen").await;
        // Pragmas are accepted by Turso (open() would only warn otherwise).
        {
            let conn = db.conn.lock().await;
            for pragma in PRAGMAS {
                run_pragma(&conn, pragma)
                    .await
                    .unwrap_or_else(|e| panic!("{pragma}: {e:#}"));
            }
            let mut rows = conn.query("PRAGMA cache_size", ()).await.unwrap();
            let row = rows.next().await.unwrap().unwrap();
            assert_eq!(row.get::<i64>(0).unwrap(), -8192);
        }
        db.upsert_watch_progress(&episode_progress(
            "series:5",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            1,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:5",
            MediaKind::Series,
            1,
            2,
            30.0,
            false,
            3,
        ))
        .await
        .unwrap();
        // Older write for an existing row is ignored by SQL and by the cache.
        assert_eq!(
            db.upsert_watch_progress(&episode_progress(
                "series:5",
                MediaKind::Series,
                1,
                2,
                10.0,
                false,
                2
            ))
            .await
            .unwrap(),
            0
        );
        db.upsert_watch_progress_batch(&[
            sample_progress(20.0, false),
            episode_progress("anime:5", MediaKind::Anime, 1, 3, 50.0, false, 4),
        ])
        .await
        .unwrap();
        db.enroll_device(
            "token-hash",
            "TV",
            &EnrolledRole::Tv("tv-c".into()),
            "000000",
        )
        .await
        .unwrap();
        db.enroll_device("phone-hash", "Phone", &EnrolledRole::Remote, "111111")
            .await
            .unwrap();
        db.register_device(&DeviceProfile::fire_tv_aftdct31("tv-c"))
            .await
            .unwrap();
        let mut fel_device = DeviceProfile::fire_tv_aftdct31("tv-fel");
        fel_device.supports_dv_fel = true;
        db.register_device(&fel_device).await.unwrap();
        let snapshot = |db: &VelvetDb| {
            let db = db.clone();
            async move {
                let keys = vec![
                    ("series:5".to_string(), MediaKind::Series),
                    ("anime:5".to_string(), MediaKind::Anime),
                    ("movie:693134".to_string(), MediaKind::Movie),
                ];
                let latest = db.latest_progress_for_ids(&keys).await.unwrap();
                let mut flat: Vec<_> = latest
                    .into_iter()
                    .map(|(k, p)| {
                        (
                            k,
                            p.media_id,
                            p.season,
                            p.episode,
                            p.percent.to_bits(),
                            p.watched,
                            p.last_played,
                        )
                    })
                    .collect();
                flat.sort();
                let series = db.series_watch_progress(5).await.unwrap();
                let cw: Vec<_> = db
                    .continue_watching_items()
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|i| i.id)
                    .collect();
                (
                    flat,
                    series.len(),
                    series
                        .iter()
                        .map(|p| (p.season, p.episode))
                        .collect::<Vec<_>>(),
                    cw,
                )
            }
        };
        let before = snapshot(&db).await;
        assert_eq!(before.1, 3);
        assert_eq!(
            before.2,
            vec![(Some(1), Some(1)), (Some(1), Some(2)), (Some(1), Some(3))]
        );
        assert_eq!(
            before.3,
            vec!["anime:5".to_string(), "movie:693134".to_string()]
        );
        let saved = db
            .watch_progress("series:5", Some(1), Some(2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.percent, 30.0);
        drop(db);

        // A fresh process sees exactly the same answers from the cache it rebuilt.
        let reopened = VelvetDb::open(&path).await.unwrap();
        assert_eq!(snapshot(&reopened).await, before);
        assert_eq!(
            reopened.enrolled_role("token-hash").await.unwrap(),
            Some(EnrolledRole::Tv("tv-c".into()))
        );
        assert_eq!(
            reopened.enrolled_role("phone-hash").await.unwrap(),
            Some(EnrolledRole::Remote)
        );
        assert_eq!(reopened.enrolled_role("other").await.unwrap(), None);
        assert!(reopened.tv_enrolled("tv-c").await.unwrap());
        assert!(!reopened.tv_enrolled("tv-other").await.unwrap());
        let legacy_device = reopened.get_device("tv-c").await.unwrap().unwrap();
        assert_eq!(legacy_device.model, "AFTDCT31");
        assert!(!legacy_device.supports_dv_fel);
        assert_eq!(
            reopened.get_device("tv-fel").await.unwrap(),
            Some(fel_device)
        );
        assert!(reopened.get_device("nope").await.unwrap().is_none());
        // The negative memo is replaced by a later registration.
        reopened
            .register_device(&DeviceProfile::chromecast_sabrina("nope"))
            .await
            .unwrap();
        assert!(reopened.get_device("nope").await.unwrap().is_some());
        // Indexes the queries rely on exist.
        {
            let conn = reopened.conn.lock().await;
            let mut rows = conn
                .query("SELECT name FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'watch_progress'", ())
                .await
                .unwrap();
            let mut names = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                names.push(row.get::<String>(0).unwrap());
            }
            assert!(
                names.iter().any(|n| n == "idx_watch_progress_media_played"),
                "{names:?}"
            );
            assert!(
                !names.iter().any(|n| n == "idx_watch_progress_continue"),
                "{names:?}"
            );
        }
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn rail_cache_is_invalidated_by_rail_writes() {
        let (db, path) = test_db("rail-cache").await;
        assert_eq!(db.catalog_rail_count().await.unwrap(), 0);
        let item = |id: &str| {
            fallback_item_for_progress(&WatchProgress {
                media_id: id.into(),
                ..sample_progress(0.0, false)
            })
        };
        let rail = |id: &str, items: Vec<MediaItem>| HomeRail {
            id: id.into(),
            section: "movies".into(),
            title: "Movies".into(),
            card_style: CardStyle::Poster,
            items,
        };
        db.upsert_home_rail(&rail("demo-movies", vec![item("movie:1")]), 0)
            .await
            .unwrap();
        assert_eq!(db.catalog_rail_count().await.unwrap(), 1);
        let first = db.build_home_snapshot("T").await.unwrap();
        assert_eq!(first.rails[3].items.len(), 1);
        db.replace_demo_with_warm_rail(
            &rail("warm-movies", vec![item("movie:2"), item("movie:3")]),
            0,
            "demo-movies",
        )
        .await
        .unwrap();
        assert_eq!(db.catalog_rail_count().await.unwrap(), 1);
        let second = db.build_home_snapshot("T").await.unwrap();
        let ids: Vec<&str> = second.rails[3]
            .items
            .iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(ids, ["movie:2", "movie:3"]);
        // Progress written after the rails were cached still shows up.
        db.upsert_watch_progress(&WatchProgress {
            media_id: "movie:3".into(),
            ..sample_progress(33.0, false)
        })
        .await
        .unwrap();
        let third = db.build_home_snapshot("T").await.unwrap();
        assert_eq!(
            third.rails[3].items[1].progress.as_ref().unwrap().percent,
            33.0
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn kv_get_with_updated_at_and_is_fresh_classify_by_age() {
        let (db, path) = test_db("kv-fresh").await;
        assert!(
            db.kv_get_with_updated_at("missing")
                .await
                .unwrap()
                .is_none()
        );
        db.kv_set("k", "v").await.unwrap();
        let (val, updated_at) = db.kv_get_with_updated_at("k").await.unwrap().unwrap();
        assert_eq!(val, "v");
        let now = Utc::now();
        assert!(is_fresh(updated_at, now, 3600));
        assert!(!is_fresh(updated_at, now, 0));
        let old = now - chrono::Duration::hours(13);
        assert!(!is_fresh(old, now, 12 * 3600));
        assert!(is_fresh(old, now, 30 * 24 * 3600));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn older_enrollment_rows_migrate_to_remote_role() {
        let path = temp_path("legacy-enrollment");
        {
            let legacy = Connection::open_raw(&path).unwrap();
            legacy
                .execute_batch(
                    "CREATE TABLE enrolled_devices (
                    token_hash TEXT PRIMARY KEY, device_name TEXT NOT NULL, created_at TEXT NOT NULL
                );
                INSERT INTO enrolled_devices VALUES ('legacy', 'Phone', '2026-01-01');",
                )
                .await
                .unwrap();
        }
        let db = VelvetDb::open(&path).await.unwrap();
        assert_eq!(
            db.enrolled_role("legacy").await.unwrap(),
            Some(EnrolledRole::Remote)
        );
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn trailer_entry_and_enrollment_round_trip() {
        let (db, path) = test_db("trailer-enroll").await;
        let trailer = TrailerResponse {
            youtube_key: "abc".into(),
            stream_url: None,
            mime_type: None,
            width: None,
            height: None,
            title: None,
        };
        db.cache_trailer("movie:1", &trailer).await.unwrap();
        let (cached, fetched_at) = db.cached_trailer_entry("movie:1").await.unwrap().unwrap();
        assert_eq!(cached.youtube_key, "abc");
        assert!(Utc::now().signed_duration_since(fetched_at).num_seconds() < 60);

        assert_eq!(db.enrolled_role("hash").await.unwrap(), None);
        let tv = EnrolledRole::Tv("living-room".into());
        assert!(
            db.enroll_device("hash", "Living Room", &tv, "012345")
                .await
                .unwrap()
        );
        assert_eq!(db.enrolled_role("hash").await.unwrap(), Some(tv.clone()));
        assert!(db.tv_enrolled("living-room").await.unwrap());
        assert!(
            !db.enroll_device("another", "Living Room", &tv, "111111")
                .await
                .unwrap()
        );
        assert_eq!(db.enrolled_role("another").await.unwrap(), None);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn attach_latest_progress_batches_movies_series_and_anime_aliases() {
        let (db, path) = test_db("batch-progress").await;
        let mut empty: Vec<MediaItem> = Vec::new();
        db.attach_latest_progress(&mut empty).await.unwrap();

        db.upsert_watch_progress(&sample_progress(42.0, false))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:42",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            1,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:42",
            MediaKind::Series,
            1,
            2,
            88.5,
            false,
            5,
        ))
        .await
        .unwrap();

        let make = |id: &str, kind: MediaKind| MediaItem {
            id: id.into(),
            ids: ExternalIds::default(),
            kind,
            title: id.into(),
            year: None,
            premiered: None,
            overview: String::new(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: Vec::new(),
            poster_path: None,
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            original_language: None,
            palette: AdaptivePalette::default(),
            progress: None,
            up_next: None,
            work_id: None,
            airing: None,
            poster_has_title: true,
            backdrop_is_composed: false,
            connections: Vec::new(),
            run: None,
            print_ready: None,
            owned: None,
            ended: None,
            saved: false,
            watched: false,
        };
        let mut items = vec![
            make("movie:693134", MediaKind::Movie),
            make("series:42", MediaKind::Series),
            make("anime:42", MediaKind::Anime),
            make("movie:missing", MediaKind::Movie),
        ];
        db.attach_latest_progress(&mut items).await.unwrap();
        assert_eq!(items[0].progress.as_ref().unwrap().percent, 42.0);
        assert_eq!(items[1].progress.as_ref().unwrap().episode, Some(2));
        assert!(!items[1].progress.as_ref().unwrap().watched);
        assert_eq!(items[2].progress.as_ref().unwrap().episode, Some(2));
        assert!(
            items[2].progress.as_ref().unwrap().watched,
            "anime 88.5% normalizes to watched even when stored under series:42"
        );
        assert!(items[3].progress.is_none());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn catalog_upserts_and_warm_rails_preserve_hydrated_metadata() {
        let (db, path) = test_db("preserve-hydrated").await;
        let palette = AdaptivePalette {
            focus_rgb: [0x11, 0x22, 0x33],
            ambient_rgb: [0x44, 0x55, 0x66],
            on_focus_rgb: [0xee, 0xee, 0xee],
        };
        let hydrated = MediaItem {
            id: "anime:326247".into(),
            ids: ExternalIds {
                tmdb: Some(326247),
                imdb: Some("tt32624700".into()),
                trakt: Some(9876),
            },
            kind: MediaKind::Anime,
            title: "Fool Night".into(),
            year: Some(2026),
            premiered: Some("2026-11-26".into()),
            overview: "A sunless future.".into(),
            rating: Some(8.2),
            rating_source: None,
            mdblist_score: Some(84),
            runtime_mins: Some(25),
            certification: Some("TV-MA".into()),
            director: Some("Atsushi Yukawa".into()),
            genres: vec!["Animation".into(), "Sci-Fi".into(), "Anime".into()],
            poster_path: Some("/api/v1/artwork/poster/abc.webp".into()),
            landscape_path: Some("/api/v1/artwork/landscape/def.webp".into()),
            backdrop_path: Some("/api/v1/artwork/backdrop/ghi.webp".into()),
            clearlogo_path: Some("/api/v1/artwork/clearlogo/jkl.webp".into()),
            trailer_youtube_key: Some("yt123".into()),
            original_language: Some("ja".into()),
            palette,
            progress: None,
            up_next: None,
            work_id: None,
            airing: None,
            poster_has_title: true,
            backdrop_is_composed: false,
            connections: Vec::new(),
            run: None,
            print_ready: None,
            owned: None,
            ended: None,
            saved: false,
            watched: false,
        };
        db.upsert_catalog_item(&hydrated).await.unwrap();

        // Bare feed item (positions #4..20 from TMDb feeds) arrives with no IMDb ID,
        // no clearlogo/trailer/cert/runtime, raw remote poster URL, and plain Series kind.
        let bare = MediaItem {
            id: "anime:326247".into(),
            ids: ExternalIds {
                tmdb: Some(326247),
                imdb: None,
                trakt: None,
            },
            kind: MediaKind::Series,
            title: "Fool Night".into(),
            year: Some(2026),
            premiered: None,
            overview: "Updated synopsis.".into(),
            rating: Some(8.5),
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: vec![],
            poster_path: Some("https://image.tmdb.org/t/p/w500/remote.jpg".into()),
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            original_language: None,
            palette: AdaptivePalette::default(),
            progress: None,
            up_next: None,
            work_id: None,
            airing: None,
            poster_has_title: true,
            backdrop_is_composed: false,
            connections: Vec::new(),
            run: None,
            print_ready: None,
            owned: None,
            ended: None,
            saved: false,
            watched: false,
        };

        // 1. Batch feed upsert preserves hydrated fields while applying non-empty updates.
        db.upsert_catalog_items(std::slice::from_ref(&bare))
            .await
            .unwrap();
        let after_batch = db.get_catalog_item("anime:326247").await.unwrap().unwrap();
        assert_eq!(after_batch.ids.imdb.as_deref(), Some("tt32624700"));
        assert_eq!(after_batch.original_language.as_deref(), Some("ja"));
        assert_eq!(after_batch.ids.trakt, Some(9876));
        assert_eq!(after_batch.kind, MediaKind::Anime);
        assert_eq!(
            after_batch.clearlogo_path.as_deref(),
            Some("/api/v1/artwork/clearlogo/jkl.webp")
        );
        assert_eq!(
            after_batch.poster_path.as_deref(),
            Some("/api/v1/artwork/poster/abc.webp")
        );
        assert_eq!(after_batch.runtime_mins, Some(25));
        assert_eq!(after_batch.certification.as_deref(), Some("TV-MA"));
        assert_eq!(after_batch.trailer_youtube_key.as_deref(), Some("yt123"));
        assert_eq!(after_batch.palette, palette);
        assert_eq!(after_batch.overview, "Updated synopsis.");
        assert_eq!(after_batch.rating, Some(8.5));

        // 2. Warm rail replacement preserves hydrated fields in BOTH catalog_items and catalog_rails.
        let warm_rail = HomeRail {
            id: "warm-anime".into(),
            section: "anime".into(),
            title: "Anime".into(),
            card_style: CardStyle::Poster,
            items: vec![bare.clone()],
        };
        db.replace_demo_with_warm_rail(&warm_rail, 2, "demo-anime")
            .await
            .unwrap();
        let after_warm = db.get_catalog_item("anime:326247").await.unwrap().unwrap();
        assert_eq!(after_warm.ids.imdb.as_deref(), Some("tt32624700"));
        assert_eq!(after_warm.trailer_youtube_key.as_deref(), Some("yt123"));

        let snap = db.build_home_snapshot("Test").await.unwrap();
        let anime_rail = snap
            .rails
            .iter()
            .find(|r| r.id == "warm-anime")
            .expect("warm-anime rail present");
        assert_eq!(anime_rail.items[0].ids.imdb.as_deref(), Some("tt32624700"));
        assert_eq!(
            anime_rail.items[0].clearlogo_path.as_deref(),
            Some("/api/v1/artwork/clearlogo/jkl.webp")
        );

        // 3. upsert_home_rail also preserves hydrated fields, and whitespace-only
        //    IMDb IDs never overwrite a stored ID while real updates still apply.
        db.upsert_home_rail(&warm_rail, 2).await.unwrap();
        let after_rail = db.get_catalog_item("anime:326247").await.unwrap().unwrap();
        assert_eq!(after_rail.ids.imdb.as_deref(), Some("tt32624700"));

        let mut blank_imdb = bare.clone();
        blank_imdb.ids.imdb = Some("   ".into());
        db.upsert_catalog_item(&blank_imdb).await.unwrap();
        assert_eq!(
            db.get_catalog_item("anime:326247")
                .await
                .unwrap()
                .unwrap()
                .ids
                .imdb
                .as_deref(),
            Some("tt32624700")
        );

        let mut updated_imdb = bare;
        updated_imdb.ids.imdb = Some("tt99999999".into());
        db.upsert_catalog_item(&updated_imdb).await.unwrap();
        assert_eq!(
            db.get_catalog_item("anime:326247")
                .await
                .unwrap()
                .unwrap()
                .ids
                .imdb
                .as_deref(),
            Some("tt99999999")
        );

        let _ = std::fs::remove_file(path);
    }

    fn make_catalog_item(
        id: &str,
        kind: MediaKind,
        tmdb: Option<u64>,
        genres: Vec<&str>,
        poster_path: Option<&str>,
    ) -> MediaItem {
        MediaItem {
            id: id.into(),
            ids: ExternalIds {
                tmdb,
                imdb: None,
                trakt: None,
            },
            kind,
            title: id.into(),
            year: Some(2025),
            premiered: None,
            overview: String::new(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            original_language: None,
            genres: genres.into_iter().map(str::to_string).collect(),
            poster_path: poster_path.map(str::to_string),
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            palette: AdaptivePalette::default(),
            progress: None,
            up_next: None,
            work_id: None,
            airing: None,
            poster_has_title: true,
            backdrop_is_composed: false,
            connections: Vec::new(),
            run: None,
            print_ready: None,
            owned: None,
            ended: None,
            saved: false,
            watched: false,
        }
    }

    fn movie_progress_at(media_id: &str, percent: f32, watched: bool, day: u32) -> WatchProgress {
        WatchProgress {
            media_id: media_id.into(),
            kind: MediaKind::Movie,
            title: format!("Movie {media_id}"),
            season: None,
            episode: None,
            position_secs: f64::from(percent) * 60.0,
            duration_secs: Some(6000.0),
            percent,
            watched,
            last_played: Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0).unwrap(),
        }
    }

    #[tokio::test]
    async fn history_items_inclusion_ordering_pagination_and_accidental_open_resilience() {
        let (db, path) = test_db("history-order").await;

        // Excluded: accidental <1% unwatched open.
        db.upsert_watch_progress(&movie_progress_at("movie:10", 0.5, false, 20))
            .await
            .unwrap();
        // Included: Trakt-style watched=true even at 0%.
        db.upsert_watch_progress(&movie_progress_at("movie:11", 0.0, true, 12))
            .await
            .unwrap();
        // Included: threshold boundary percent == 1.0.
        db.upsert_watch_progress(&movie_progress_at("movie:12", 1.0, false, 15))
            .await
            .unwrap();
        // Tie on last_played with movie:12 -> id ASC tie-break ("movie:09" < "movie:12").
        db.upsert_watch_progress(&movie_progress_at("movie:09", 45.0, false, 15))
            .await
            .unwrap();
        // Completed movie on newest day.
        db.upsert_watch_progress(&movie_progress_at("movie:13", 100.0, true, 18))
            .await
            .unwrap();

        let (page1, has_more1) = db.history_items("movies", 1, 2).await.unwrap();
        assert!(has_more1);
        let ids1: Vec<&str> = page1.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids1, ["movie:13", "movie:09"]);

        let (page2, has_more2) = db.history_items("movies", 2, 2).await.unwrap();
        assert!(!has_more2);
        let ids2: Vec<&str> = page2.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids2, ["movie:12", "movie:11"]);

        let (page3, has_more3) = db.history_items("movies", 3, 2).await.unwrap();
        assert!(page3.is_empty());
        assert!(!has_more3);

        // Accidental <1% newer episode open must NOT drop or replace an older qualifying episode.
        db.upsert_watch_progress(&episode_progress(
            "series:200",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            10,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:200",
            MediaKind::Series,
            1,
            2,
            0.3,
            false,
            25,
        ))
        .await
        .unwrap();
        // A show with only an accidental <1% open is excluded completely.
        db.upsert_watch_progress(&episode_progress(
            "series:201",
            MediaKind::Series,
            1,
            1,
            0.4,
            false,
            26,
        ))
        .await
        .unwrap();
        // Another TV show played on day 14 must sort ahead of series:200 (whose qualifying row is day 10).
        db.upsert_watch_progress(&episode_progress(
            "series:202",
            MediaKind::Series,
            1,
            1,
            30.0,
            false,
            14,
        ))
        .await
        .unwrap();

        let (tv, has_more_tv) = db.history_items("tv", 1, 30).await.unwrap();
        assert!(!has_more_tv);
        let tv_ids: Vec<&str> = tv.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(tv_ids, ["series:202", "series:200"]);
        let s200_prog = tv[1].progress.as_ref().unwrap();
        assert_eq!((s200_prog.season, s200_prog.episode), (Some(1), Some(1)));
        assert!(s200_prog.watched);

        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn history_items_collapses_aliases_classifies_sections_and_lists_unhydrated() {
        let (db, path) = test_db("history-aliases").await;

        // Both series:42 and anime:42 in catalog + progress: must collapse once into anime, preferring anime:42.
        db.upsert_catalog_item(&make_catalog_item(
            "series:42",
            MediaKind::Series,
            Some(42),
            vec!["Animation"],
            Some("/api/v1/artwork/poster/series42.webp"),
        ))
        .await
        .unwrap();
        db.upsert_catalog_item(&make_catalog_item(
            "anime:42",
            MediaKind::Anime,
            Some(42),
            vec!["Animation", "Anime"],
            Some("/api/v1/artwork/poster/anime42.webp"),
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:42",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            5,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "anime:42",
            MediaKind::Anime,
            1,
            2,
            88.5,
            false,
            12,
        ))
        .await
        .unwrap();

        // Series stored with "Anime" genre in catalog_items classifies as anime and applies 88% threshold.
        db.upsert_catalog_item(&make_catalog_item(
            "series:77",
            MediaKind::Series,
            Some(77),
            vec!["Animation", "Anime"],
            None,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:77",
            MediaKind::Series,
            1,
            3,
            88.2,
            false,
            10,
        ))
        .await
        .unwrap();

        // Live-action TV show with no artwork -> appears in tv and in unhydrated candidates.
        db.upsert_watch_progress(&episode_progress(
            "series:88",
            MediaKind::Series,
            1,
            1,
            50.0,
            false,
            15,
        ))
        .await
        .unwrap();

        // Anime movie stays in movies, never anime.
        db.upsert_catalog_item(&make_catalog_item(
            "movie:99",
            MediaKind::Movie,
            Some(99),
            vec!["Animation", "Anime"],
            None,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&movie_progress_at("movie:99", 80.0, false, 20))
            .await
            .unwrap();

        let (anime, _) = db.history_items("anime", 1, 30).await.unwrap();
        let anime_ids: Vec<&str> = anime.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(anime_ids, ["anime:42", "series:77"]);
        assert_eq!(
            anime[0].poster_path.as_deref(),
            Some("/api/v1/artwork/poster/anime42.webp")
        );
        assert!(anime[0].progress.as_ref().unwrap().watched);
        assert!(anime[1].progress.as_ref().unwrap().watched);

        let (tv, _) = db.history_items("tv", 1, 30).await.unwrap();
        let tv_ids: Vec<&str> = tv.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(tv_ids, ["series:88"]);

        let (movies, _) = db.history_items("movies", 1, 30).await.unwrap();
        let movie_ids: Vec<&str> = movies.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(movie_ids, ["movie:99"]);

        // Unhydrated candidates ordered most-recent first, excluding anime:42 (has poster).
        let unhydrated = db.unhydrated_history_candidates(2).await.unwrap();
        assert_eq!(
            unhydrated,
            vec![
                ("movie:99".to_string(), MediaKind::Movie, Some(99)),
                ("series:88".to_string(), MediaKind::Series, Some(88)),
            ]
        );
        let all_unhydrated = db.unhydrated_history_candidates(10).await.unwrap();
        assert_eq!(all_unhydrated.len(), 3);
        assert_eq!(all_unhydrated[2].0, "series:77");

        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn remove_and_restore_history_are_atomic_alias_aware_and_idempotent() {
        let (db, path) = test_db("history-remove-restore").await;

        db.upsert_watch_progress(&episode_progress(
            "series:55",
            MediaKind::Series,
            1,
            1,
            100.0,
            true,
            4,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "anime:55",
            MediaKind::Anime,
            1,
            2,
            88.5,
            false,
            8,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&movie_progress_at("movie:60", 40.0, false, 9))
            .await
            .unwrap();

        // Removing via `series:55` atomically deletes both `series:55` and `anime:55` rows.
        let removed = db.remove_history("series:55").await.unwrap();
        assert_eq!(removed.media_id, "series:55");
        assert_eq!(removed.removed_rows, 2);
        assert!(db.series_watch_progress(55).await.unwrap().is_empty());
        assert!(db.history_items("anime", 1, 30).await.unwrap().0.is_empty());
        assert!(db.history_items("tv", 1, 30).await.unwrap().0.is_empty());
        // Unrelated titles stay intact.
        assert_eq!(db.history_items("movies", 1, 30).await.unwrap().0.len(), 1);

        // Unknown removal_id returns None.
        assert!(
            db.restore_history("does-not-exist")
                .await
                .unwrap()
                .is_none()
        );

        // Lossless restore brings back both alias rows and normalized latest_progress.
        let restored = db
            .restore_history(&removed.removal_id)
            .await
            .unwrap()
            .expect("removal snapshot must exist");
        assert_eq!(restored.removal_id, removed.removal_id);
        assert_eq!(restored.media_id, "series:55");
        assert_eq!(restored.restored_rows, 2);
        let latest = restored.latest_progress.as_ref().unwrap();
        assert_eq!(latest.media_id, "anime:55");
        assert_eq!(latest.episode, Some(2));
        assert!(latest.watched, "anime 88.5% must be normalized on restore");

        let rows = db.series_watch_progress(55).await.unwrap();
        assert_eq!(rows.len(), 2);

        // Second restore call is idempotent.
        let restored_again = db
            .restore_history(&removed.removal_id)
            .await
            .unwrap()
            .expect("idempotent restore must succeed");
        assert_eq!(restored_again.restored_rows, 2);
        assert_eq!(
            restored_again.latest_progress.as_ref().unwrap().episode,
            Some(2)
        );

        // Removing a title with no rows records no undo snapshot (restore returns None)
        // but still succeeds with removed_rows == 0.
        let empty_remove = db.remove_history("movie:999").await.unwrap();
        assert_eq!(empty_remove.removed_rows, 0);
        assert!(
            db.restore_history(&empty_remove.removal_id)
                .await
                .unwrap()
                .is_none()
        );

        // Restore must never overwrite a newer play written after removal, and returns live latest progress.
        let removed_movie = db.remove_history("movie:60").await.unwrap();
        assert_eq!(removed_movie.removed_rows, 1);
        let mut newer_movie = movie_progress_at("movie:60", 75.0, false, 15);
        newer_movie.last_played = Utc::now() + chrono::Duration::seconds(60);
        assert_eq!(db.upsert_watch_progress(&newer_movie).await.unwrap(), 1);
        let restored_movie = db
            .restore_history(&removed_movie.removal_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored_movie.latest_progress.unwrap().percent, 75.0);
        let current = db
            .watch_progress("movie:60", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.percent, 75.0);

        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn history_tombstones_block_stale_upserts_and_batch_reimports_even_after_newer_play() {
        let (db, path) = test_db("history-tombstones").await;
        let base = Utc::now();
        let make_ep = |media_id: &str,
                       kind: MediaKind,
                       ep: u16,
                       pct: f32,
                       watched: bool,
                       offset_secs: i64| WatchProgress {
            media_id: media_id.into(),
            kind,
            title: "Tombstone Show".into(),
            season: Some(1),
            episode: Some(ep),
            position_secs: f64::from(pct) * 10.0,
            duration_secs: Some(1000.0),
            percent: pct,
            watched,
            last_played: base + chrono::Duration::seconds(offset_secs),
        };

        db.upsert_watch_progress(&make_ep(
            "series:300",
            MediaKind::Series,
            1,
            100.0,
            true,
            -600,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&make_ep(
            "anime:300",
            MediaKind::Anime,
            2,
            50.0,
            false,
            -300,
        ))
        .await
        .unwrap();

        let removed = db.remove_history("series:300").await.unwrap();
        assert_eq!(removed.removed_rows, 2);

        // Reopen DB to verify tombstone persistence in load_caches().
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();

        // Stale single upserts (including between newest removed row and removal time) are blocked.
        assert_eq!(
            db.upsert_watch_progress(&make_ep(
                "series:300",
                MediaKind::Series,
                1,
                100.0,
                true,
                -600
            ))
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            db.upsert_watch_progress(&make_ep("anime:300", MediaKind::Anime, 2, 75.0, false, -60))
                .await
                .unwrap(),
            0
        );
        assert!(db.series_watch_progress(300).await.unwrap().is_empty());

        // Stale-only batch is completely blocked.
        assert_eq!(
            db.upsert_watch_progress_batch(&[
                make_ep("series:300", MediaKind::Series, 1, 100.0, true, -600),
                make_ep("anime:300", MediaKind::Anime, 2, 50.0, false, -300),
            ])
            .await
            .unwrap(),
            0
        );
        assert!(db.series_watch_progress(300).await.unwrap().is_empty());

        // Mixed batch with newer play FIRST (+120s) and older row SECOND (-120s):
        // newer play succeeds, older row stays blocked.
        let changed = db
            .upsert_watch_progress_batch(&[
                make_ep("series:300", MediaKind::Series, 3, 25.0, false, 120),
                make_ep("series:300", MediaKind::Series, 1, 100.0, true, -120),
            ])
            .await
            .unwrap();
        assert_eq!(changed, 1);
        let rows = db.series_watch_progress(300).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].episode, Some(3));

        // Tombstone MUST persist across newer plays (and DB reopen) so a later
        // re-run import cannot resurrect removed episodes E1–E2, while newer plays still succeed.
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        assert_eq!(
            db.upsert_watch_progress_batch(&[
                make_ep("series:300", MediaKind::Series, 1, 100.0, true, -600),
                make_ep("anime:300", MediaKind::Anime, 2, 50.0, false, -300),
            ])
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            db.upsert_watch_progress(&make_ep(
                "series:300",
                MediaKind::Series,
                4,
                40.0,
                false,
                240
            ))
            .await
            .unwrap(),
            1
        );
        let rows = db.series_watch_progress(300).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].episode, Some(3));
        assert_eq!(rows[1].episode, Some(4));

        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn superseded_undo_token_cannot_reverse_newer_removal_and_tv_aliases_collapse() {
        let (db, path) = test_db("history-superseded-undo-and-tv-alias").await;
        let base = Utc::now();

        // Seed both legacy `tv:42` and `series:42` progress rows: History must collapse them into 1 card,
        // and removing `series:42` must delete both spellings.
        db.upsert_watch_progress(&WatchProgress {
            media_id: "tv:42".into(),
            kind: MediaKind::Series,
            title: "Legacy Alias Show".into(),
            season: Some(1),
            episode: Some(1),
            position_secs: 900.0,
            duration_secs: Some(1800.0),
            percent: 50.0,
            watched: false,
            last_played: base - chrono::Duration::minutes(20),
        })
        .await
        .unwrap();
        db.upsert_watch_progress(&WatchProgress {
            media_id: "series:42".into(),
            kind: MediaKind::Series,
            title: "Legacy Alias Show".into(),
            season: Some(1),
            episode: Some(2),
            position_secs: 600.0,
            duration_secs: Some(1800.0),
            percent: 33.0,
            watched: false,
            last_played: base - chrono::Duration::minutes(10),
        })
        .await
        .unwrap();

        let (tv_hist, _) = db.history_items("tv", 1, 30).await.unwrap();
        assert_eq!(
            tv_hist.len(),
            1,
            "tv:42 and series:42 must collapse to one History card"
        );
        let ep_rows = db.series_watch_progress(42).await.unwrap();
        assert_eq!(
            ep_rows.len(),
            2,
            "series_watch_progress must include legacy tv:42 rows"
        );

        let removal_a = db.remove_history("series:42").await.unwrap();
        assert_eq!(
            removal_a.removed_rows, 2,
            "must remove both tv:42 and series:42 rows"
        );
        let (tv_after_a, _) = db.history_items("tv", 1, 30).await.unwrap();
        assert!(tv_after_a.is_empty());

        // A duplicate zero-row removal (retry or second TV) must NOT invalidate usable Undo token A.
        let dup_empty = db.remove_history("series:42").await.unwrap();
        assert_eq!(dup_empty.removed_rows, 0);
        let (restored_after_dup, fresh_after_dup) = db
            .restore_history_checked(&removal_a.removal_id)
            .await
            .unwrap()
            .expect("zero-row duplicate removal must not destroy Undo token A");
        assert!(fresh_after_dup);
        assert_eq!(restored_after_dup.restored_rows, 2);

        // Remove again (fresh token A2), play again, then remove a second time (removal B).
        let removal_a2 = db.remove_history("series:42").await.unwrap();
        assert_eq!(removal_a2.removed_rows, 2);

        // Title is played again, then removed a second time (removal B).
        db.upsert_watch_progress(&WatchProgress {
            media_id: "series:42".into(),
            kind: MediaKind::Series,
            title: "Legacy Alias Show".into(),
            season: Some(1),
            episode: Some(3),
            position_secs: 1200.0,
            duration_secs: Some(1800.0),
            percent: 66.0,
            watched: false,
            last_played: base + chrono::Duration::minutes(5),
        })
        .await
        .unwrap();
        let removal_b = db.remove_history("series:42").await.unwrap();
        assert_eq!(removal_b.removed_rows, 1);

        // Older Undo token A2 MUST be rejected and must NOT delete removal B's tombstone or restore old rows.
        assert!(
            db.restore_history(&removal_a2.removal_id)
                .await
                .unwrap()
                .is_none(),
            "superseded Undo token A2 must not reverse newer removal B"
        );
        let (tv_still_empty, _) = db.history_items("tv", 1, 30).await.unwrap();
        assert!(tv_still_empty.is_empty());

        // Newer Undo token B succeeds on first call (freshly_restored = true) and replays cleanly
        // with freshly_restored = false, then is rejected if a third removal C occurs.
        let (restored_b, fresh1) = db
            .restore_history_checked(&removal_b.removal_id)
            .await
            .unwrap()
            .expect("latest removal B must restore");
        assert!(fresh1);
        assert_eq!(restored_b.restored_rows, 1);
        let (_, fresh2) = db
            .restore_history_checked(&removal_b.removal_id)
            .await
            .unwrap()
            .expect("idempotent replay while not superseded");
        assert!(!fresh2, "replay must not re-broadcast");

        let _removal_c = db.remove_history("series:42").await.unwrap();
        assert!(
            db.restore_history(&removal_b.removal_id)
                .await
                .unwrap()
                .is_none(),
            "already-restored token B must not replay after later removal C"
        );

        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn history_items_falls_back_cleanly_on_malformed_catalog_payload() {
        let (db, path) = test_db("history-malformed-catalog").await;
        db.upsert_watch_progress(&movie_progress_at("movie:777", 50.0, false, 15))
            .await
            .unwrap();
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "INSERT OR REPLACE INTO catalog_items(id, kind, payload, updated_at) VALUES (?1, 'movie', '{not valid json', ?2)",
                ("movie:777".to_string(), Utc::now().to_rfc3339()),
            )
            .await
            .unwrap();
        }
        let (items, _) = db.history_items("movies", 1, 30).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "movie:777");
        assert!(items[0].original_language.is_none());
        let _ = std::fs::remove_file(path);
    }

    // -----------------------------------------------------------------------
    // Namespace-safe media ids ("Love Me, Don't Go": al:206814 vs TMDb #206814)
    // -----------------------------------------------------------------------

    #[test]
    fn only_tmdb_namespaces_parse_as_tmdb_ids() {
        for (id, want) in [
            ("movie:603", Some(603)),
            ("series:1399", Some(1399)),
            ("tv:1399", Some(1399)),
            ("anime:209867", Some(209_867)),
            ("show:209867", Some(209_867)),
            ("al:206814", None),
            ("work:12", None),
            ("anilist:206814", None),
            ("anime:abc", None),
            ("anime:0", None),
            ("anime:", None),
            ("206814", None),
        ] {
            assert_eq!(parse_tmdb_media_id(id), want, "{id}");
        }
        assert!(is_native_media_id("al:206814") && is_native_media_id("work:9"));
        assert!(is_native_media_id("anilist:206814") && !is_native_media_id("anilist:"));
        assert!(
            !is_native_media_id("anime:9")
                && !is_native_media_id("al:")
                && !is_native_media_id("al:x1")
        );
    }

    #[test]
    fn al_fallback_items_carry_no_tmdb_id() {
        let al = episode_progress("al:206814", MediaKind::Anime, 1, 3, 40.0, false, 12);
        assert_eq!(fallback_item_for_progress(&al).ids.tmdb, None);
        let work = episode_progress("work:42", MediaKind::Anime, 1, 3, 40.0, false, 12);
        assert_eq!(fallback_item_for_progress(&work).ids.tmdb, None);
        let tmdb = episode_progress("anime:209867", MediaKind::Anime, 1, 3, 40.0, false, 12);
        assert_eq!(fallback_item_for_progress(&tmdb).ids.tmdb, Some(209_867));
    }

    #[tokio::test]
    async fn latest_progress_never_aliases_al_ids_onto_tmdb_shows() {
        let (db, path) = test_db("al-alias-collision").await;
        // Dragon Ball Super: Beerus (AniList 206814), and an unrelated TMDb show #206814.
        db.upsert_watch_progress(&episode_progress(
            "al:206814",
            MediaKind::Anime,
            1,
            1,
            40.0,
            false,
            20,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "anime:206814",
            MediaKind::Anime,
            1,
            5,
            30.0,
            false,
            25,
        ))
        .await
        .unwrap();
        let al = db
            .latest_media_progress("al:206814", MediaKind::Anime)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((al.media_id.as_str(), al.episode), ("al:206814", Some(1)));
        let tmdb = db
            .latest_media_progress("series:206814", MediaKind::Series)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (tmdb.media_id.as_str(), tmdb.episode),
            ("anime:206814", Some(5))
        );
        let batch = db
            .latest_progress_for_ids(&[
                ("al:206814".into(), MediaKind::Anime),
                ("tv:206814".into(), MediaKind::Series),
            ])
            .await
            .unwrap();
        assert_eq!(batch["al:206814"].media_id, "al:206814");
        assert_eq!(batch["tv:206814"].media_id, "anime:206814");
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn native_history_candidates_and_up_next_never_reach_tmdb() {
        let (db, path) = test_db("al-history-candidates").await;
        db.upsert_watch_progress(&episode_progress(
            "al:206814",
            MediaKind::Anime,
            1,
            1,
            100.0,
            true,
            20,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "series:88",
            MediaKind::Series,
            1,
            1,
            50.0,
            false,
            15,
        ))
        .await
        .unwrap();
        let candidates = db.unhydrated_history_candidates(10).await.unwrap();
        assert!(
            candidates.contains(&("al:206814".to_string(), MediaKind::Anime, None)),
            "al: hydrates from the works graph, never as TMDb 206814: {candidates:?}"
        );
        assert!(candidates.contains(&("series:88".to_string(), MediaKind::Series, Some(88))));
        assert!(!candidates.iter().any(|(_, _, tmdb)| *tmdb == Some(206_814)));

        // Watched native rows never feed AniList ids into the TMDb air-ledger Up Next.
        let asked = std::sync::Mutex::new(Vec::new());
        let _ = db
            .continue_watching_items_with(|s| {
                asked.lock().unwrap().push(match s.show {
                    ShowRef::Tmdb(id) => id,
                    ShowRef::Local(_) | ShowRef::Imdb(_) => 0,
                });
                None
            })
            .await
            .unwrap();
        assert!(
            !asked.lock().unwrap().contains(&206_814),
            "{:?}",
            asked.lock().unwrap()
        );
        assert!(
            db.watched_series_candidates()
                .await
                .unwrap()
                .iter()
                .all(|c| c.0 != 206_814)
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn poisoned_native_catalog_rows_self_heal() {
        use velvet_proto::works::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let (db, path) = test_db("al-poison-heal").await;
        let mut poisoned = make_catalog_item(
            "al:206814",
            MediaKind::Series,
            Some(206_814),
            vec!["Drama"],
            Some("/api/v1/artwork/poster/x.webp"),
        );
        poisoned.title = "Love Me, Don't Go".into();
        db.upsert_catalog_item(&poisoned).await.unwrap();
        db.kv_set("hydrated:al:206814", "v2:no_imdb").await.unwrap();
        // Different numbers, proven by a confirmed (non-crosswalk) TMDb alias: kept.
        let linked = db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Linked",
            ))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "154587", linked))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("tmdb", "tv", "209867", linked))
            .await
            .unwrap();
        db.upsert_catalog_item(&make_catalog_item(
            "al:154587",
            MediaKind::Anime,
            Some(209_867),
            vec![],
            None,
        ))
        .await
        .unwrap();
        // Different numbers with nothing vouching for them: purged.
        db.upsert_catalog_item(&make_catalog_item(
            "al:182255",
            MediaKind::Anime,
            Some(1234),
            vec![],
            None,
        ))
        .await
        .unwrap();
        // Coinciding numbers proven by a confirmed TMDb alias on the AniList work.
        let wid = db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Coincidence",
            ))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "777", wid))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("tmdb", "tv", "777", wid))
            .await
            .unwrap();
        db.upsert_catalog_item(&make_catalog_item(
            "al:777",
            MediaKind::Anime,
            Some(777),
            vec![],
            None,
        ))
        .await
        .unwrap();
        // A crosswalk span never proves a cour's own TMDb id (franchise-level).
        let cour = db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Cour Two",
            ))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "778", cour))
            .await
            .unwrap();
        let mut xwalk = EntityAlias::new("tmdb", "tv", "209867", cour);
        xwalk.provenance = "crosswalk".into();
        db.upsert_alias(&xwalk).await.unwrap();
        db.upsert_catalog_item(&make_catalog_item(
            "al:778",
            MediaKind::Anime,
            Some(209_867),
            vec![],
            None,
        ))
        .await
        .unwrap();
        // No cached TMDb id at all: nothing to prove, kept.
        db.upsert_catalog_item(&make_catalog_item(
            "al:779",
            MediaKind::Anime,
            None,
            vec![],
            None,
        ))
        .await
        .unwrap();
        // A poisoned `work:` row heals too.
        db.upsert_catalog_item(&make_catalog_item(
            "work:9999",
            MediaKind::Series,
            Some(9999),
            vec![],
            None,
        ))
        .await
        .unwrap();

        let mut purged = db.purge_poisoned_native_catalog_rows().await.unwrap();
        purged.sort();
        assert_eq!(purged, ["al:182255", "al:206814", "al:778", "work:9999"]);
        assert!(db.get_catalog_item("al:206814").await.unwrap().is_none());
        assert!(db.kv_get("hydrated:al:206814").await.unwrap().is_none());
        assert!(db.get_catalog_item("al:154587").await.unwrap().is_some());
        assert!(db.get_catalog_item("al:777").await.unwrap().is_some());
        assert!(db.get_catalog_item("al:779").await.unwrap().is_some());
        assert!(
            db.purge_poisoned_native_catalog_rows()
                .await
                .unwrap()
                .is_empty(),
            "idempotent"
        );

        // The healed title is now an unhydrated native candidate (AniList, not TMDb).
        db.upsert_watch_progress(&episode_progress(
            "al:206814",
            MediaKind::Anime,
            1,
            1,
            40.0,
            false,
            20,
        ))
        .await
        .unwrap();
        let candidates = db.unhydrated_history_candidates(10).await.unwrap();
        assert!(candidates.contains(&("al:206814".to_string(), MediaKind::Anime, None)));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn native_work_ids_resolve_al_work_and_linked_tmdb_ids() {
        use velvet_proto::AliasSpan;
        use velvet_proto::works::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let (db, path) = test_db("native-work-ids").await;
        let cour1 = db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Frieren",
            ))
            .await
            .unwrap();
        let cour2 = db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Frieren 2",
            ))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "154587", cour1))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "182255", cour2))
            .await
            .unwrap();
        for (wid, start, end) in [(cour2, 29, 38), (cour1, 1, 28)] {
            let mut a = EntityAlias::new("tmdb", "tv", "209867", wid);
            a.provenance = "crosswalk".into();
            a.span = Some(AliasSpan {
                season: Some(1),
                ep_start: Some(start),
                ep_end: Some(end),
                work_ep_start: Some(1),
            });
            db.upsert_alias(&a).await.unwrap();
        }
        // A seed-only TMDb shell never counts as an AniList link.
        let shell = db
            .create_work(&WorkRecord::new(
                EntityKind::Series,
                WorkDomain::Tv,
                "Shell",
            ))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("tmdb", "tv", "555", shell))
            .await
            .unwrap();

        let ids = [
            "al:182255",
            "anilist:182255",
            "anime:209867",
            "series:209867",
            "work:1",
            "anime:555",
            "al:206814",
            "movie:209867",
        ];
        let found = db.native_work_ids_for_media(&ids).await.unwrap();
        assert_eq!(found.get("al:182255"), Some(&cour2));
        assert_eq!(found.get("anilist:182255"), Some(&cour2));
        assert_eq!(
            db.resolve_legacy_media_id("anilist:182255").await.unwrap(),
            Some(cour2)
        );
        assert_eq!(found.get("anime:209867"), Some(&cour1), "root cour wins");
        assert_eq!(found.get("series:209867"), Some(&cour1));
        assert!(!found.contains_key("anime:555"));
        assert!(!found.contains_key("al:206814"));
        assert!(!found.contains_key("movie:209867"));
        // First play under the longer spelling must not create a second
        // legacy-backed work which would shadow the confirmed AniList link.
        db.upsert_watch_progress(&episode_progress(
            "anilist:182255",
            MediaKind::Anime,
            1,
            2,
            40.0,
            false,
            12,
        ))
        .await
        .unwrap();
        assert_eq!(
            db.resolve_legacy_media_id("anilist:182255").await.unwrap(),
            Some(cour2)
        );
        let _ = std::fs::remove_file(path);
    }

    /// Two AniList cours (12 + 12) linked by `sequel_to`, both crosswalk-linked to
    /// TMDb show `tmdb` with one flat 24-episode TMDb season.
    async fn two_cour_franchise(db: &VelvetDb, tmdb: &str) -> (i64, i64) {
        use velvet_proto::AliasSpan;
        use velvet_proto::works::{
            EdgeKind, EntityAlias, EntityEdge, EntityKind, WorkDomain, WorkRecord,
        };
        let mut c1 = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Cour One");
        c1.episode_count = Some(12);
        let mut c2 = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Cour Two");
        c2.episode_count = Some(12);
        let c1 = db.create_work(&c1).await.unwrap();
        let c2 = db.create_work(&c2).await.unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "600", c1))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "601", c2))
            .await
            .unwrap();
        db.upsert_edge(&EntityEdge::between_works(c2, EdgeKind::SequelTo, c1))
            .await
            .unwrap();
        for (wid, start, end) in [(c1, 1, 12), (c2, 13, 24)] {
            let mut a = EntityAlias::new("tmdb", "tv", tmdb, wid);
            a.provenance = "crosswalk".into();
            a.span = Some(AliasSpan {
                season: Some(1),
                ep_start: Some(start),
                ep_end: Some(end),
                work_ep_start: Some(1),
            });
            db.upsert_alias(&a).await.unwrap();
        }
        (c1, c2)
    }

    #[tokio::test]
    async fn radar_inventory_follows_confirmed_spans_without_equating_sibling_cours() {
        use velvet_proto::{AliasState, EntityAlias};
        let (db, path) = test_db("radar-cour-inventory").await;
        let (first, second) = two_cour_franchise(&db, "900").await;
        let mut pending = EntityAlias::new("tmdb", "tv", "901", second);
        pending.state = AliasState::Proposed;
        db.upsert_alias(&pending).await.unwrap();
        // A parent ID alone cannot select one cour, but a change to its
        // inventory can invalidate both, including pre-link requests.
        let show = db
            .radar_inventory_changes(&["series:900".into()])
            .await
            .unwrap();
        assert!(show.contains("al:600", None));
        assert!(show.contains("anilist:601", None));
        assert!(show.contains(&format!("work:{first}"), None));
        assert!(show.contains(&format!("work:{second}"), None));
        assert!(!show.contains("movie:900", None));
        assert!(!show.contains("tv:901", None));
        let cour = db
            .radar_inventory_changes(&[format!("work:{second}")])
            .await
            .unwrap();
        assert!(cour.contains("al:601", None));
        assert!(cour.contains("tv:900", None));
        assert!(!cour.contains("al:600", Some(first)));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn native_only_shows_stay_in_continue_watching_with_spine_up_next() {
        let (db, path) = test_db("native-cw-up-next").await;
        let (_c1, c2) = two_cour_franchise(&db, "900").await;
        // Finished cour 1 episode 1 natively: Up Next is episode 2 of the same cour.
        db.upsert_watch_progress(&episode_progress(
            "al:600",
            MediaKind::Anime,
            1,
            1,
            100.0,
            true,
            10,
        ))
        .await
        .unwrap();
        let cw = db.continue_watching_items().await.unwrap();
        let card = cw
            .iter()
            .find(|i| i.id == "al:600")
            .expect("native show stays in Continue Watching");
        assert_eq!(
            card.up_next.as_ref().map(|u| (u.season, u.episode)),
            Some((1, 2))
        );

        // Finished the whole cour: Up Next is the next main cour's first episode, as its own card.
        for ep in 2..=12 {
            db.upsert_watch_progress(&episode_progress(
                "al:600",
                MediaKind::Anime,
                1,
                ep,
                100.0,
                true,
                10 + u32::from(ep),
            ))
            .await
            .unwrap();
        }
        let cw = db.continue_watching_items().await.unwrap();
        assert!(
            !cw.iter().any(|i| i.id == "al:600"),
            "{:?}",
            cw.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        let next = cw
            .iter()
            .find(|i| i.id == "al:601")
            .expect("next cour card");
        assert_eq!(next.up_next.as_ref().map(|u| u.episode), Some(1));
        assert_eq!(next.work_id, Some(c2));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn native_up_next_skips_episodes_watched_under_the_legacy_tmdb_id() {
        let (db, path) = test_db("native-cw-legacy-skip").await;
        let (c1, c2) = two_cour_franchise(&db, "900").await;
        // TMDb-era S1E2..=S1E5 finished (older), then cour 1 E1 finished natively.
        for ep in 2..=5 {
            db.upsert_watch_progress(&episode_progress(
                "anime:900",
                MediaKind::Anime,
                1,
                ep,
                100.0,
                true,
                5,
            ))
            .await
            .unwrap();
        }
        db.upsert_watch_progress(&episode_progress(
            "al:600",
            MediaKind::Anime,
            1,
            1,
            100.0,
            true,
            10,
        ))
        .await
        .unwrap();
        let cw = db.continue_watching_items().await.unwrap();
        let card = cw.iter().find(|i| i.id == "al:600").expect("native card");
        assert_eq!(
            card.up_next.as_ref().map(|u| u.episode),
            Some(6),
            "E2-E5 were watched under the TMDb id"
        );

        // Cour 1 finished natively; TMDb S1E13-S1E14 (cour 2 E1-E2) finished earlier.
        for ep in [13, 14] {
            db.upsert_watch_progress(&episode_progress(
                "anime:900",
                MediaKind::Anime,
                1,
                ep,
                100.0,
                true,
                6,
            ))
            .await
            .unwrap();
        }
        for ep in 2..=12 {
            db.upsert_watch_progress(&episode_progress(
                "al:600",
                MediaKind::Anime,
                1,
                ep,
                100.0,
                true,
                11,
            ))
            .await
            .unwrap();
        }
        let next = db.native_up_next(c1).await.unwrap().expect("next cour");
        assert_eq!((next.work.work_id, next.unit), (c2, Some(3)));
        let cw = db.continue_watching_items().await.unwrap();
        let card = cw
            .iter()
            .find(|i| i.id == "al:601")
            .expect("next cour card");
        assert_eq!(card.up_next.as_ref().map(|u| u.episode), Some(3));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn releasing_native_cours_offer_only_aired_units() {
        use velvet_proto::lenses::WorkSchedule;
        use velvet_proto::works::{EntityAlias, EntityKind, WorkDomain, WorkRecord, WorkStatus};
        let (db, path) = test_db("native-cw-airing").await;
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Airing Now");
        cour.status = Some(WorkStatus::Releasing);
        let wid = db.create_work(&cour).await.unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "700", wid))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "al:700",
            MediaKind::Anime,
            1,
            1,
            100.0,
            true,
            10,
        ))
        .await
        .unwrap();
        let schedule = |next_episode| WorkSchedule {
            work_id: wid,
            season: None,
            season_year: None,
            next_airing_at: None,
            next_episode,
        };

        // Episode 3 airs next: episode 2 has aired even with no episode count.
        db.upsert_work_schedules(&[schedule(Some(3))])
            .await
            .unwrap();
        assert_eq!(
            db.native_up_next(wid).await.unwrap().and_then(|n| n.unit),
            Some(2)
        );
        let cw = db.continue_watching_items().await.unwrap();
        assert_eq!(
            cw.iter()
                .find(|i| i.id == "al:700")
                .and_then(|i| i.up_next.as_ref())
                .map(|u| u.episode),
            Some(2)
        );

        // Episode 2 airs next: nothing aired to offer.
        db.upsert_work_schedules(&[schedule(Some(2))])
            .await
            .unwrap();
        assert!(db.native_up_next(wid).await.unwrap().is_none());

        // Unknown schedule: a planned total is not an aired count.
        db.clear_work_schedule(wid).await.unwrap();
        let mut counted = db.get_work(wid).await.unwrap().unwrap();
        counted.episode_count = Some(12);
        db.update_work(&counted).await.unwrap();
        assert!(db.native_up_next(wid).await.unwrap().is_none());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn a_film_next_on_the_spine_is_a_plain_card_without_a_synthesized_episode() {
        use velvet_proto::works::{
            EdgeKind, EntityAlias, EntityEdge, EntityKind, WorkDomain, WorkRecord,
        };
        let (db, path) = test_db("native-cw-film").await;
        let mut c1 = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Cour One");
        c1.episode_count = Some(2);
        let c1 = db.create_work(&c1).await.unwrap();
        let film = db
            .create_work(&WorkRecord::new(
                EntityKind::Movie,
                WorkDomain::Anime,
                "The Movie",
            ))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "800", c1))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("anilist", "anime", "801", film))
            .await
            .unwrap();
        db.upsert_edge(&EntityEdge::between_works(film, EdgeKind::SequelTo, c1))
            .await
            .unwrap();
        for ep in 1..=2 {
            db.upsert_watch_progress(&episode_progress(
                "al:800",
                MediaKind::Anime,
                1,
                ep,
                100.0,
                true,
                10,
            ))
            .await
            .unwrap();
        }
        let cw = db.continue_watching_items().await.unwrap();
        let card = cw.iter().find(|i| i.id == "al:801").expect("film card");
        assert_eq!(card.kind, MediaKind::Movie);
        assert!(card.up_next.is_none(), "never a synthesized S1E1 on a film");
        assert!(
            card.progress.is_none(),
            "never the previous cour's progress"
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn finished_native_progress_never_resurrects_older_legacy_bookmarks() {
        let (db, path) = test_db("native-cw-supersede").await;
        let (_c1, _c2) = two_cour_franchise(&db, "900").await;
        // TMDb-era bookmark S1E3 (older), then episodes 1..=4 finished natively on the spine.
        db.upsert_watch_progress(&episode_progress(
            "anime:900",
            MediaKind::Anime,
            1,
            3,
            40.0,
            false,
            5,
        ))
        .await
        .unwrap();
        for ep in 1..=4 {
            db.upsert_watch_progress(&episode_progress(
                "al:600",
                MediaKind::Anime,
                1,
                ep,
                100.0,
                true,
                6,
            ))
            .await
            .unwrap();
        }
        let cw = db.continue_watching_items().await.unwrap();
        let ids: Vec<&str> = cw.iter().map(|i| i.id.as_str()).collect();
        assert!(
            !ids.iter().any(|id| id.ends_with(":900")),
            "legacy S1E3 must not resurface: {ids:?}"
        );
        assert_eq!(
            cw.iter()
                .find(|i| i.id == "al:600")
                .and_then(|i| i.up_next.as_ref())
                .map(|u| u.episode),
            Some(5)
        );

        // TMDb S1E14 partial (cour 2 E2), then cour 2 E2 finished natively.
        db.upsert_watch_progress(&episode_progress(
            "anime:900",
            MediaKind::Anime,
            1,
            14,
            50.0,
            false,
            20,
        ))
        .await
        .unwrap();
        db.upsert_watch_progress(&episode_progress(
            "al:601",
            MediaKind::Anime,
            1,
            2,
            100.0,
            true,
            21,
        ))
        .await
        .unwrap();
        let cw = db.continue_watching_items().await.unwrap();
        let ids: Vec<&str> = cw.iter().map(|i| i.id.as_str()).collect();
        assert!(
            !ids.iter().any(|id| id.ends_with(":900")),
            "legacy S1E14 must not resurface: {ids:?}"
        );
        assert_eq!(
            cw.iter()
                .find(|i| i.id == "al:601")
                .and_then(|i| i.up_next.as_ref())
                .map(|u| u.episode),
            Some(3)
        );

        // Finishing the franchise natively still keeps the older legacy card away.
        for ep in 3..=12 {
            db.upsert_watch_progress(&episode_progress(
                "al:601",
                MediaKind::Anime,
                1,
                ep,
                100.0,
                true,
                22,
            ))
            .await
            .unwrap();
        }
        let cw = db.continue_watching_items().await.unwrap();
        let ids: Vec<&str> = cw.iter().map(|i| i.id.as_str()).collect();
        assert!(
            !ids.iter()
                .any(|id| id.ends_with(":900") || id.starts_with("al:60")),
            "{ids:?}"
        );

        // A newer legacy row (watched elsewhere) wins back its card.
        db.upsert_watch_progress(&episode_progress(
            "anime:900",
            MediaKind::Anime,
            1,
            15,
            30.0,
            false,
            28,
        ))
        .await
        .unwrap();
        let cw = db.continue_watching_items().await.unwrap();
        assert!(cw.iter().any(|i| i.id.ends_with(":900")));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn deleting_watch_progress_units_spans_aliases_rebuilds_projection_and_never_tombstones()
    {
        let (db, path) = test_db("delete-units").await;
        let at = |m: u32| Utc.with_ymd_and_hms(2026, 11, 1, 20, m, 0).unwrap();
        let ep = |media_id: &str, e: u16, m: u32| WatchProgress {
            media_id: media_id.into(),
            kind: MediaKind::Series,
            title: "Show".into(),
            season: Some(1),
            episode: Some(e),
            position_secs: 1.0,
            duration_secs: Some(1.0),
            percent: 100.0,
            watched: true,
            last_played: at(m),
        };
        for row in [
            ep("series:7", 1, 1),
            ep("series:7", 2, 2),
            ep("anime:7", 3, 3),
        ] {
            assert_eq!(db.upsert_watch_progress(&row).await.unwrap(), 1);
        }
        let work = db
            .resolve_legacy_media_id("series:7")
            .await
            .unwrap()
            .unwrap();
        let projected = |db: VelvetDb| async move {
            let mut units: Vec<u32> = db
                .watch_receipts_for_work(HOUSEHOLD_VIEWER, work)
                .await
                .unwrap()
                .into_iter()
                .filter_map(|r| r.unit_start)
                .collect();
            units.sort_unstable();
            units
        };
        assert_eq!(projected(db.clone()).await, [1, 2, 3]);

        // E1 (series:) and E3 (anime: spelling) go; E2 stays everywhere.
        let deleted = db
            .delete_watch_progress_units(
                "series:7",
                &[(Some(1), Some(1)), (Some(1), Some(3)), (Some(1), Some(9))],
            )
            .await
            .unwrap();
        let mut gone: Vec<(String, Option<u16>)> = deleted
            .iter()
            .map(|r| (r.media_id.clone(), r.episode))
            .collect();
        gone.sort();
        assert_eq!(
            gone,
            [
                ("anime:7".to_string(), Some(3)),
                ("series:7".to_string(), Some(1))
            ]
        );
        let left: Vec<Option<u16>> = db
            .series_watch_progress(7)
            .await
            .unwrap()
            .iter()
            .map(|r| r.episode)
            .collect();
        assert_eq!(left, [Some(2)]);
        assert_eq!(projected(db.clone()).await, [2]);
        assert!(
            db.watch_progress("anime:7", Some(1), Some(3))
                .await
                .unwrap()
                .is_none()
        );
        // Nothing left to delete is a no-op.
        assert!(
            db.delete_watch_progress_units("tv:7", &[(Some(1), Some(1))])
                .await
                .unwrap()
                .is_empty()
        );

        // No tombstone: an older report for a deleted unit still lands.
        assert_eq!(
            db.upsert_watch_progress(&ep("series:7", 1, 0))
                .await
                .unwrap(),
            1
        );
        assert_eq!(projected(db.clone()).await, [1, 2]);

        // A movie row is `(None, None)`; the delete is durable across a reopen.
        let movie = sample_progress(100.0, true);
        db.upsert_watch_progress(&movie).await.unwrap();
        assert_eq!(
            db.delete_watch_progress_units(&movie.media_id, &[(None, None)])
                .await
                .unwrap()
                .len(),
            1
        );
        drop(db);
        let reopened = VelvetDb::open(&path).await.unwrap();
        assert!(
            reopened
                .watch_progress(&movie.media_id, None, None)
                .await
                .unwrap()
                .is_none()
        );
        let left: Vec<Option<u16>> = reopened
            .series_watch_progress(7)
            .await
            .unwrap()
            .iter()
            .map(|r| r.episode)
            .collect();
        assert_eq!(left, [Some(1), Some(2)]);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn foreground_writers_serialize_behind_write_gate_and_do_not_stall_reads() {
        let (db, path) = test_db("write-gate").await;
        db.kv_set("probe", "ok").await.unwrap();

        // Hold `write_gate` (simulating a bulk publish in progress).
        let gate = db.write_gate.clone().lock_owned().await;

        let w_device = tokio::spawn({
            let db = db.clone();
            async move {
                db.register_device(&DeviceProfile::fire_tv_aftdct31("tv-gate"))
                    .await
                    .unwrap();
            }
        });
        let w_trailer = tokio::spawn({
            let db = db.clone();
            async move {
                db.cache_trailer(
                    "movie:603",
                    &TrailerResponse {
                        youtube_key: "abc12345678".into(),
                        stream_url: None,
                        mime_type: None,
                        width: None,
                        height: None,
                        title: None,
                    },
                )
                .await
                .unwrap();
            }
        });
        let w_enroll = tokio::spawn({
            let db = db.clone();
            async move {
                assert!(
                    db.enroll_device("gate-tok", "Living Room", &EnrolledRole::Remote, "654321")
                        .await
                        .unwrap()
                );
            }
        });
        let w_plan = tokio::spawn({
            let db = db.clone();
            async move {
                let now = Utc::now();
                let _ = db
                    .insert_plan(crate::plans::StoredPlan {
                        plan_id: "plan-gate".into(),
                        principal_id: "p1".into(),
                        idempotency_key: None,
                        intent: "play".into(),
                        payload_hash: "h".into(),
                        plan_json: "{}".into(),
                        created_at: now,
                        expires_at: now + chrono::Duration::minutes(5),
                        state: "planned".into(),
                        command_id: None,
                        commit_state: None,
                        committed_at: None,
                        result_json: None,
                    })
                    .await
                    .unwrap();
            }
        });

        // Give writer tasks a moment to park on `write_gate`.
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert!(!w_device.is_finished());
        assert!(!w_trailer.is_finished());
        assert!(!w_enroll.is_finished());
        assert!(!w_plan.is_finished());

        // Foreground reads on `conn` must NOT be stalled by waiting writers.
        let val = tokio::time::timeout(std::time::Duration::from_millis(200), db.kv_get("probe"))
            .await
            .expect("read must not stall while writers queue on write_gate")
            .unwrap();
        assert_eq!(val.as_deref(), Some("ok"));

        // Release the gate and confirm all queued writers complete cleanly.
        drop(gate);
        w_device.await.unwrap();
        w_trailer.await.unwrap();
        w_enroll.await.unwrap();
        w_plan.await.unwrap();
        assert!(db.get_device("tv-gate").await.unwrap().is_some());
        assert!(
            db.cached_trailer_entry("movie:603")
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            db.enrolled_role("gate-tok").await.unwrap(),
            Some(EnrolledRole::Remote)
        );
        assert!(db.get_plan("plan-gate").await.unwrap().is_some());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn enroll_device_publishes_via_commit_and_publish_and_recovers_cache() {
        let (db, path) = test_db("enroll-publish").await;
        let tv = EnrolledRole::Tv("tv-pub".into());
        assert!(
            db.enroll_device("tok-tv", "TV", &tv, "000000")
                .await
                .unwrap()
        );
        assert!(db.tv_enrolled("tv-pub").await.unwrap());
        assert_eq!(db.enrolled_role("tok-tv").await.unwrap(), Some(tv.clone()));
        // Duplicate TV device_id rolls back cleanly without corrupting connection or cache.
        assert!(
            !db.enroll_device("tok-tv-2", "TV2", &tv, "000000")
                .await
                .unwrap()
        );
        assert!(db.conn.lock().await.is_autocommit());
        assert_eq!(db.enrolled_role("tok-tv-2").await.unwrap(), None);

        // Simulate a cancelled commit_and_publish where the row committed on disk
        // before the in-memory cache was updated (`publishing = true`).
        write(&db.cache.enrolled).clear();
        write(&db.cache.enrolled_tvs).clear();
        db.cache.publishing.store(true, AtomicOrdering::Release);
        let _ = db.kv_get("any").await.unwrap();
        assert!(db.tv_enrolled("tv-pub").await.unwrap());
        assert_eq!(db.enrolled_role("tok-tv").await.unwrap(), Some(tv));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn run_housekeeping_prunes_expired_caches_and_preserves_fresh_rows() {
        let (db, path) = test_db("housekeeping").await;
        let now = Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap();
        let policy = HousekeepingPolicy::default();

        // Seed stale and fresh rows in every table covered by run_housekeeping.
        {
            let conn = db.lock_write_conn().await.unwrap();
            let old_retired =
                (now - chrono::Duration::days(works::playheads::RETIRED_TTL_DAYS + 2)).to_rfc3339();
            let new_retired = (now - chrono::Duration::days(1)).to_rfc3339();
            conn.execute(
                "INSERT INTO playhead_retired (playback_id, viewer_id, title_key, season_num, unit_num, owner_name, retired_at)
                 VALUES (?1, 'household', 'movie:1', -1, -1, 'tv', ?2)",
                ("pb-old", old_retired),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO playhead_retired (playback_id, viewer_id, title_key, season_num, unit_num, owner_name, retired_at)
                 VALUES (?1, 'household', 'movie:2', -1, -1, 'tv', ?2)",
                ("pb-new", new_retired),
            )
            .await
            .unwrap();

            let old_trailer =
                (now - chrono::Duration::days(policy.trailer_cache_ttl_days + 2)).to_rfc3339();
            let new_trailer = (now - chrono::Duration::days(1)).to_rfc3339();
            conn.execute(
                "INSERT INTO trailer_cache (cache_key, payload, fetched_at) VALUES (?1, '{}', ?2)",
                ("tr-old", old_trailer),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO trailer_cache (cache_key, payload, fetched_at) VALUES (?1, '{}', ?2)",
                ("tr-new", new_trailer),
            )
            .await
            .unwrap();

            let old_plan =
                (now - chrono::Duration::hours(plans::PLAN_RETENTION_HOURS + 2)).to_rfc3339();
            let new_plan = (now - chrono::Duration::hours(1)).to_rfc3339();
            for (id, ts) in [("plan-old", old_plan), ("plan-new", new_plan)] {
                conn.execute(
                    "INSERT INTO plans (plan_id, principal_id, intent, payload_hash, plan_json, created_at, expires_at, state)
                     VALUES (?1, 'p1', 'play', 'h', '{}', ?2, ?2, 'planned')",
                    (id, ts),
                )
                .await
                .unwrap();
            }
        }

        let old_facts_at = now - chrono::Duration::days(policy.release_facts_ttl_days + 5);
        let new_facts_at = now - chrono::Duration::days(5);
        for (h, at) in [
            ("1".repeat(40), old_facts_at),
            ("2".repeat(40), new_facts_at),
        ] {
            db.upsert_release_facts(&ReleaseFactsRow {
                info_hash: h,
                file_idx: 0,
                container: "mkv".into(),
                duration_ms: None,
                vcodec: Some("hevc".into()),
                width: Some(1920),
                height: Some(1080),
                bit_depth: Some(10),
                fps_num: None,
                fps_den: None,
                hdr: None,
                dv_profile: None,
                dv_bl_compat: None,
                dv_has_el: false,
                has_cues: -1,
                has_font_attachments: false,
                attachment_bytes: 0,
                has_ordered_chapters: false,
                os_file_hash: None,
                size_bytes: None,
                audio_tracks_json: "[]".into(),
                sub_tracks_json: "[]".into(),
                evidence: 0,
                probed_at: at,
            })
            .await
            .unwrap();
        }

        let old_out_at = now - chrono::Duration::days(policy.release_outcome_ttl_days + 5);
        let new_out_at = now - chrono::Duration::days(5);
        for (h, at) in [("1".repeat(40), old_out_at), ("2".repeat(40), new_out_at)] {
            db.record_release_outcome(&OutcomeReport {
                info_hash: h,
                file_idx: 0,
                device_model: "Shield TV".into(),
                kind: PlaybackOutcomeKind::Ok,
                ttff_ms: Some(500),
                drops_per_min: None,
                error_code: None,
                at,
            })
            .await
            .unwrap();
        }

        db.upsert_debrid_cache_states(&[
            CacheStateRow {
                provider_id: "rd".into(),
                info_hash: "1".repeat(40),
                state: CacheState::Ready,
                observed_at: now - chrono::Duration::hours(2),
                expires_at: now - chrono::Duration::minutes(1),
            },
            CacheStateRow {
                provider_id: "rd".into(),
                info_hash: "2".repeat(40),
                state: CacheState::Ready,
                observed_at: now,
                expires_at: now + chrono::Duration::hours(1),
            },
        ])
        .await
        .unwrap();

        let report = db.run_housekeeping(now, policy).await.unwrap();
        assert_eq!(report.retired_playheads, 1);
        assert_eq!(report.trailer_cache, 1);
        assert_eq!(report.release_facts, 1);
        assert_eq!(report.release_outcome, 1);
        assert_eq!(report.debrid_cache, 1);
        assert_eq!(report.plans, 1);
        assert_eq!(report.total(), 6);

        // Fresh rows survive; stale rows are gone.
        let facts = db
            .release_facts(&[("1".repeat(40), 0), ("2".repeat(40), 0)])
            .await
            .unwrap();
        assert_eq!(facts.len(), 1);
        assert!(facts.contains_key(&("2".repeat(40), 0)));
        let outcomes = db
            .release_outcomes("Shield TV", &[("1".repeat(40), 0), ("2".repeat(40), 0)])
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes.contains_key(&("2".repeat(40), 0)));
        assert!(db.get_plan("plan-old").await.unwrap().is_none());
        assert!(db.get_plan("plan-new").await.unwrap().is_some());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn upgrade_0x5608_to_0x5609_preserves_profiles_history_saved_radar_and_snapshots()
    -> Result<()> {
        use velvet_proto::{
            PlaybackPrefs,
            profiles::Profile,
            radar::{Mode, Request},
        };
        let dir = temp_path("profiles-upgrade");
        let path = dir.join("velvet.db");
        let db = VelvetDb::open(&path).await?;
        let id = "profile:sam";
        let progress = sample_progress(42.0, false);
        let request = Request {
            media_id: progress.media_id.clone(),
            kind: progress.kind,
            title: progress.title.clone(),
            mode: Mode::Copy,
            work_id: None,
            season: None,
            episode: None,
        };
        let revision = viewer::scope(id.into(), async {
            db.upsert_watch_progress(&progress).await?;
            let (key, _) = db
                .set_saved(&request.media_id, request.kind, &request.title, None, true)
                .await?;
            assert!(db.monitor_title(&key, &request).await?);
            Ok::<_, anyhow::Error>(db.radar_entries("", "").await?[0].revision.clone())
        })
        .await?;
        let playback = PlaybackPrefs {
            audio_lang: "ja".into(),
            ..Default::default()
        };
        let old = serde_json::json!({
            "profile": {"id": id, "name":"Sam", "avatar":"moon", "color":"teal",
                "source_matching":"exact", "audio_mode":"sub", "audio_language":"ja"},
            "playback": playback
        });
        {
            let conn = db.lock_write_conn().await?;
            conn.execute(
                "INSERT INTO household_profiles VALUES (?1, 'sam', ?2)",
                (id, old.to_string()),
            )
            .await?;
            // Restore the precise previous layout, including a real Phase 1 JSON row.
            conn.execute_batch(
                "DROP TABLE profile_pins;
                ALTER TABLE works DROP COLUMN certification;
                ALTER TABLE local_files DROP COLUMN certification;
                ALTER TABLE adapter_items DROP COLUMN certification;
                ALTER TABLE adapter_items DROP COLUMN library_keys_json;
                ALTER TABLE adapter_scopes DROP COLUMN library_entries_json;",
            )
            .await?;
            conn.execute(format!("PRAGMA user_version = {}", 0x5608_i64 << 16), ())
                .await?;
        }
        drop(db);
        let before = std::fs::read(&path)?;
        for _ in 0..2 {
            let db = VelvetDb::open(&path).await?;
            assert_eq!(std::fs::read(dir.join("velvet.db.pre-5608"))?, before);
            {
                let conn = db.lock_conn().await?;
                assert_eq!(
                    read_integer_pragma(&conn, "PRAGMA user_version").await? >> 16,
                    SCHEMA_EPOCH
                );
                conn.query("SELECT f.certification,i.certification,i.library_keys_json,s.library_entries_json,w.certification
                    FROM local_files f,adapter_items i,adapter_scopes s,works w LIMIT 0", ()).await?;
            }
            assert!(db.profile_pin_summaries().await?.is_empty());
            let stored = db.stored_profile(id).await?.unwrap();
            assert_eq!(
                stored.profile,
                serde_json::from_value::<Profile>(old["profile"].clone())?
            );
            assert!(!stored.profile.is_restricted());
            assert_eq!(serde_json::to_value(stored.playback)?, old["playback"]);
            assert!(!db.is_saved(&progress.media_id, None));
            viewer::scope(id.into(), async {
                let loaded = db
                    .watch_progress(&progress.media_id, None, None)
                    .await?
                    .unwrap();
                assert_eq!(loaded.position_secs, progress.position_secs);
                assert_eq!(loaded.last_played, progress.last_played);
                assert_eq!(db.recent_watch_receipts(id, 1).await?.len(), 1);
                assert!(db.is_saved(&request.media_id, None));
                let entries = db.radar_entries("", "").await?;
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].request, request);
                assert_eq!(entries[0].revision, revision);
                Ok::<_, anyhow::Error>(())
            })
            .await?;
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn profile_pin_storage_tracks_viewer_retirement() -> Result<()> {
        let (db, path) = test_db("pin-retirement").await;
        let mut pin = profiles::StoredPin {
            profile_id: "viewer:sam".into(),
            salt: "private-salt".into(),
            hash: "private-hash".into(),
            pin_len: 4,
            iterations: 310_000,
            updated_at: Utc::now().to_rfc3339(),
        };
        db.set_profile_pin(&pin).await?;
        pin.pin_len = 6;
        db.set_profile_pin(&pin).await?;
        db.move_viewer_data("viewer:sam", "profile:sam").await?;
        assert!(db.profile_pin(&pin.profile_id).await?.is_none());
        assert_eq!(
            db.profile_pin_summaries().await?,
            [("profile:sam".to_owned(), 6)]
        );
        let moved = db.profile_pin("profile:sam").await?.unwrap();
        assert_eq!(moved.iterations, pin.iterations);
        assert_eq!(moved.hash, pin.hash);
        db.delete_viewer_data("profile:sam", "brain").await?;
        assert!(db.profile_pin_summaries().await?.is_empty());
        assert!(db.set_profile_pin(&moved).await.is_err());
        pin.profile_id = HOUSEHOLD_VIEWER.into();
        db.set_profile_pin(&pin).await?;
        assert!(db.clear_profile_pin(HOUSEHOLD_VIEWER).await?);
        assert!(!db.clear_profile_pin(HOUSEHOLD_VIEWER).await?);
        drop(db);
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[tokio::test]
    async fn previous_epoch_progress_and_receipts_keep_normal_completion_thresholds() {
        let dir = temp_path("timer-migration");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        db.upsert_watch_progress(&sample_progress(94.0, false))
            .await
            .unwrap();
        {
            let conn = db.lock_write_conn().await.unwrap();
            for table in ["watch_progress", "watch_receipts"] {
                conn.execute(format!("ALTER TABLE {table} DROP COLUMN timer_stopped"), ())
                    .await
                    .unwrap();
            }
            conn.execute(
                format!("PRAGMA user_version = {}", (SCHEMA_EPOCH - 1) << 16),
                (),
            )
            .await
            .unwrap();
        }
        drop(db);
        for _ in 0..2 {
            let db = VelvetDb::open(&path).await.unwrap();
            assert!(
                db.watch_progress("movie:693134", None, None)
                    .await
                    .unwrap()
                    .unwrap()
                    .watched
            );
            assert!(db.recent_watch_receipts(HOUSEHOLD_VIEWER, 1).await.unwrap()[0].watched);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn open_refuses_newer_schema_epoch_without_mutating_or_backing_up() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-db-downgrade-guard-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("velvet.db");

        // Create a valid database, then advance its epoch past SCHEMA_EPOCH.
        let db = VelvetDb::open(&path).await.unwrap();
        let newer_epoch = SCHEMA_EPOCH + 1;
        let newer_stamp = (newer_epoch << 16) | 7;
        {
            let conn = db.lock_conn().await.unwrap();
            conn.execute(format!("PRAGMA user_version = {newer_stamp}"), ())
                .await
                .unwrap();
        }
        drop(db);

        let err = match VelvetDb::open(&path).await {
            Ok(_) => panic!("opening a newer-epoch database must fail"),
            Err(err) => err,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("newer than this Velvet build supports"),
            "unexpected downgrade error: {msg}"
        );

        // No pre-migration snapshot was written and user_version is untouched.
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".pre-"))
            .collect();
        assert!(backups.is_empty(), "refused open must not write snapshots");

        let conn = Connection::open_raw(&path).unwrap();
        let stamp_after = read_integer_pragma(&conn, "PRAGMA user_version")
            .await
            .unwrap();
        assert_eq!(stamp_after, newer_stamp);
        drop(conn);

        // Negative / overflow user_version is also rejected.
        assert!(check_schema_epoch(-1, None).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Name, bytes and modification time of every file in `dir`.
    fn dir_state(dir: &Path) -> Vec<(std::ffi::OsString, Vec<u8>, std::time::SystemTime)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name(),
                    std::fs::read(entry.path()).unwrap(),
                    entry.metadata().unwrap().modified().unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    /// Open `path` like a process that crashes before its last checkpoint.
    fn open_keeping_the_wal(path: &Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).unwrap();
        let no_checkpoint = rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        conn.set_db_config(no_checkpoint, true).unwrap();
        conn
    }

    /// The refusal comes before the engine opens the file: not a byte, a
    /// timestamp or a sidecar changes, wherever the newer stamp is stored.
    #[tokio::test]
    async fn refusing_a_newer_database_leaves_every_file_untouched() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-db-refuse-untouched-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("velvet.db");
        let wal = append_os_suffix(&path, "-wal");
        let newer = ((SCHEMA_EPOCH + 1) << 16) | 7;
        drop(VelvetDb::open(&path).await.unwrap());
        let set_stamp = |checkpoint: bool| {
            let conn = if checkpoint {
                rusqlite::Connection::open(&path).unwrap()
            } else {
                open_keeping_the_wal(&path)
            };
            conn.pragma_update(None, "user_version", newer).unwrap();
        };
        let refused = async || {
            let before = dir_state(&dir);
            assert_eq!(
                stamp::open_databases().await.user_version(&path),
                Some(newer)
            );
            let err = VelvetDb::open(&path).await.err().expect("must refuse");
            assert!(err.to_string().contains("is newer than"), "{err}");
            assert!(dir_state(&dir) == before, "a refused open changed a file");
        };

        // As a crash, or Turso, leaves it: only the WAL knows the newer stamp.
        set_stamp(false);
        let main = std::fs::read(&path).unwrap();
        assert_ne!(main[60..64], (newer as u32).to_be_bytes());
        refused().await;

        // A torn write after the last commit does not hide it.
        let mut torn = std::fs::read(&wal).unwrap();
        let clean = torn.clone();
        torn.extend_from_slice(&clean[32..32 + 3000]);
        std::fs::write(&wal, &torn).unwrap();
        refused().await;

        // Fully checkpointed, and no sidecar that an open could reuse.
        set_stamp(true);
        assert!(!wal.exists());
        let main = std::fs::read(&path).unwrap();
        assert_eq!(main[60..64], (newer as u32).to_be_bytes());
        refused().await;
        assert!(!wal.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The stamp read from the files is the one the engine reports, and a
    /// commit whose frames are damaged does not count (as in recovery).
    #[tokio::test]
    async fn stamp_read_from_the_files_is_the_last_valid_commit() {
        let dir =
            std::env::temp_dir().join(format!("velvet-db-stamp-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("velvet.db");
        let wal = append_os_suffix(&path, "-wal");
        assert_eq!(stamp::open_databases().await.user_version(&path), None);
        std::fs::write(&path, b"not a database").unwrap();
        assert_eq!(stamp::open_databases().await.user_version(&path), None);
        std::fs::remove_file(&path).unwrap();

        let engine = || -> i64 {
            open_keeping_the_wal(&path)
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap()
        };
        drop(VelvetDb::open(&path).await.unwrap());
        let migrated = engine();
        assert_eq!(migrated >> 16, SCHEMA_EPOCH);
        assert_eq!(
            stamp::open_databases().await.user_version(&path),
            Some(migrated)
        );

        open_keeping_the_wal(&path)
            .pragma_update(None, "user_version", -5)
            .unwrap();
        assert_eq!(engine(), -5);
        assert_eq!(stamp::open_databases().await.user_version(&path), Some(-5));

        // Damage the last frame: both fall back to the commit before it.
        let mut bytes = std::fs::read(&wal).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&wal, &bytes).unwrap();
        assert_eq!(
            stamp::open_databases().await.user_version(&path),
            Some(migrated)
        );
        assert_eq!(engine(), migrated);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dropping the last handle closes the files, whatever became of the
    /// checkpoint after its last publish. Windows refuses to delete a file
    /// that SQLite has open; elsewhere the lock file tells.
    #[test]
    fn dropping_the_last_handle_closes_the_files_despite_a_checkpoint() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        rt.block_on(async {
            let (release, busy) = std::sync::mpsc::channel::<()>();
            let mut busy = Some(busy);
            for round in 0..20 {
                let dir = std::env::temp_dir().join(format!(
                    "velvet-db-teardown-{}",
                    uuid::Uuid::new_v4().simple()
                ));
                let db = VelvetDb::open(dir.join("velvet.db")).await.unwrap();
                // At first the checkpoint stays queued behind the only blocking
                // thread. Later ones race with the drop.
                if let Some(busy) = busy.take() {
                    drop(tokio::task::spawn_blocking(move || busy.recv()));
                }
                db.bulk_write_tx("publish", async |conn| {
                    conn.execute(
                        "INSERT INTO brain_kv (key, value, updated_at) \
                         VALUES ('big', hex(zeroblob(1000000)), 'now')",
                        (),
                    )
                    .await?;
                    Ok(())
                })
                .await
                .unwrap();
                drop(db);
                let lock = std::fs::File::open(dir.join("velvet.db.lock")).unwrap();
                assert!(lock.try_lock().is_ok(), "still open in round {round}");
                drop(lock);
                assert!(!dir.join("velvet.db-wal").exists());
                std::fs::remove_dir_all(&dir).unwrap();
                let _ = release.send(());
            }
        });
    }

    /// A runtime that shuts down with a checkpoint still queued must not leave
    /// the bulk connection locked for a handle that outlives it.
    #[test]
    fn a_checkpoint_lost_with_its_runtime_frees_the_bulk_connection() {
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .max_blocking_threads(1)
                .build()
                .unwrap()
        };
        let dir = std::env::temp_dir().join(format!(
            "velvet-db-lost-checkpoint-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let publish = async |db: &VelvetDb| {
            let write = db.bulk_write_tx("publish", async |conn| {
                conn.execute("DELETE FROM brain_kv", ()).await?;
                Ok(())
            });
            tokio::time::timeout(std::time::Duration::from_secs(10), write)
                .await
                .expect("the bulk connection is still locked")
                .unwrap();
        };
        let first = runtime();
        let (release, busy) = std::sync::mpsc::channel::<()>();
        let db = first.block_on(async {
            let db = VelvetDb::open(dir.join("velvet.db")).await.unwrap();
            drop(tokio::task::spawn_blocking(move || busy.recv()));
            publish(&db).await;
            db
        });
        first.shutdown_background();
        drop(release);
        runtime().block_on(publish(&db));
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A foreground write dropped inside its transaction gives the write lock
    /// back by itself. The bulk connection never goes through `lock_conn`, so
    /// before `WriteConn` rolled back it waited out its busy timeout.
    #[tokio::test]
    async fn a_cancelled_foreground_write_does_not_block_a_bulk_publish() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-db-cancelled-write-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = VelvetDb::open(dir.join("velvet.db")).await.unwrap();
        let insert = "INSERT INTO brain_kv (key, value, updated_at) VALUES (?1, 'x', 'now')";
        let (entered, inside) = tokio::sync::oneshot::channel();
        let cancelled = db.write_tx("cancelled", async |conn| {
            conn.execute(insert, ("ghost",)).await?;
            let _ = entered.send(());
            std::future::pending::<Result<()>>().await
        });
        tokio::select! {
            _ = cancelled => unreachable!("the write never finishes"),
            entered = inside => entered.unwrap(),
        }
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            db.bulk_write_tx("bulk", async |conn| {
                conn.execute(insert, ("bulk",)).await?;
                Ok(())
            }),
        )
        .await
        .expect("the abandoned transaction still holds the write lock")
        .unwrap();
        assert_eq!(db.kv_get("ghost").await.unwrap(), None);
        assert_eq!(db.kv_get("bulk").await.unwrap().as_deref(), Some("x"));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn open_snapshots_db_and_wal_before_epoch_upgrade_and_retains_last_two() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-db-pre-migration-snap-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("velvet.db");

        // Fresh open creates no pre-migration backups.
        let db = VelvetDb::open(&path).await.unwrap();
        let backups_fresh: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".pre-"))
            .collect();
        assert!(backups_fresh.is_empty(), "fresh DB must not create backups");

        // Seed two older pre-migration backups (including -wal siblings) so we
        // can verify that creating a third prunes the oldest down to 2.
        let oldest_epoch = SCHEMA_EPOCH - 3;
        let middle_epoch = SCHEMA_EPOCH - 2;
        let prev_epoch = SCHEMA_EPOCH - 1;
        let oldest_snap = dir.join(format!("velvet.db.pre-{oldest_epoch:04x}"));
        let oldest_wal = dir.join(format!("velvet.db.pre-{oldest_epoch:04x}-wal"));
        let middle_snap = dir.join(format!("velvet.db.pre-{middle_epoch:04x}"));
        let middle_wal = dir.join(format!("velvet.db.pre-{middle_epoch:04x}-wal"));
        std::fs::write(&oldest_snap, b"old-db").unwrap();
        std::fs::write(&oldest_wal, b"old-wal").unwrap();
        std::fs::write(&middle_snap, b"mid-db").unwrap();
        std::fs::write(&middle_wal, b"mid-wal").unwrap();

        // Simulate an existing database from the previous schema epoch.
        {
            let conn = db.lock_conn().await.unwrap();
            let prev_stamp = (prev_epoch << 16) | 1;
            conn.execute(format!("PRAGMA user_version = {prev_stamp}"), ())
                .await
                .unwrap();
        }
        drop(db);

        // Ensure a pre-existing stale -wal on the target slot is cleaned up or
        // matched cleanly against the live -wal.
        let prev_snap = dir.join(format!("velvet.db.pre-{prev_epoch:04x}"));
        let prev_wal = dir.join(format!("velvet.db.pre-{prev_epoch:04x}-wal"));
        std::fs::write(&prev_wal, b"stale-wal-to-overwrite-or-remove").unwrap();

        let live_wal = dir.join("velvet.db-wal");
        let had_live_wal = live_wal.is_file();
        let pre_bytes = std::fs::read(&path).unwrap();

        let upgraded = VelvetDb::open(&path).await.unwrap();
        let stamp_after = {
            let conn = upgraded.lock_conn().await.unwrap();
            read_integer_pragma(&conn, "PRAGMA user_version")
                .await
                .unwrap()
        };
        assert_eq!(stamp_after >> 16, SCHEMA_EPOCH);

        // Newest backup exists with exact pre-migration bytes; oldest was pruned.
        assert!(prev_snap.is_file(), "expected pre-migration snapshot");
        assert_eq!(std::fs::read(&prev_snap).unwrap(), pre_bytes);
        if had_live_wal {
            assert!(prev_wal.is_file());
        } else {
            assert!(
                !prev_wal.exists(),
                "stale -wal must be removed when live DB has no -wal"
            );
        }
        assert!(middle_snap.is_file(), "second newest backup must be kept");
        assert!(middle_wal.is_file());
        assert!(!oldest_snap.exists(), "oldest backup must be pruned");
        assert!(!oldest_wal.exists(), "oldest backup -wal must be pruned");

        // Re-opening at the current epoch does not create extra backups.
        drop(upgraded);
        let _reopened = VelvetDb::open(&path).await.unwrap();
        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".pre-") && !n.ends_with("-wal"))
            .collect();
        assert_eq!(remaining.len(), MAX_MIGRATION_BACKUPS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn open_refuses_newer_schema_epoch_in_uncheckpointed_wal_without_mutating_files() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-db-wal-downgrade-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("velvet.db");
        let wal_path = append_os_suffix(&path, "-wal");

        // Create a valid DB at SCHEMA_EPOCH, then write a newer user_version
        // ONLY into an uncheckpointed -wal file while main header still holds SCHEMA_EPOCH.
        let db = VelvetDb::open(&path).await.unwrap();
        drop(db);

        let newer_stamp = ((SCHEMA_EPOCH + 1) << 16) | 3;
        {
            let c1 = rusqlite::Connection::open(&path).unwrap();
            c1.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
                .unwrap();
            // Pin a second reader transaction so c1 cannot auto-checkpoint on close.
            let c2 = rusqlite::Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            c2.execute_batch("BEGIN").unwrap();
            let _: i64 = c2
                .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))
                .unwrap();
            c1.execute_batch(&format!("PRAGMA user_version = {newer_stamp};"))
                .unwrap();
            // Copy out the uncheckpointed main + WAL pair into a clean sibling dir
            // while c2 holds the WAL uncheckpointed.
            let wal_bytes = std::fs::read(&wal_path).unwrap();
            assert!(
                !wal_bytes.is_empty(),
                "expected non-empty uncheckpointed WAL"
            );
            let staged_dir = dir.join("staged");
            std::fs::create_dir_all(&staged_dir).unwrap();
            let staged_db = staged_dir.join("velvet.db");
            let staged_wal = staged_dir.join("velvet.db-wal");
            std::fs::copy(&path, &staged_db).unwrap();
            std::fs::write(&staged_wal, &wal_bytes).unwrap();
            drop(c2);
            drop(c1);

            let db_before = std::fs::read(&staged_db).unwrap();
            let wal_before = std::fs::read(&staged_wal).unwrap();
            let entries_before: HashSet<_> = std::fs::read_dir(&staged_dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();

            let err = match VelvetDb::open(&staged_db).await {
                Ok(_) => panic!("opening DB with newer epoch in WAL must fail"),
                Err(err) => err,
            };
            assert!(
                err.to_string()
                    .contains("newer than this Velvet build supports"),
                "unexpected error: {err:#}"
            );
            assert_eq!(std::fs::read(&staged_db).unwrap(), db_before);
            assert_eq!(std::fs::read(&staged_wal).unwrap(), wal_before);
            let entries_after: HashSet<_> = std::fs::read_dir(&staged_dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            assert_eq!(
                entries_after, entries_before,
                "refused WAL preflight must not create .lock, -shm, or .pre-* files"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn readonly_sqlite_can_inspect_live_wal_and_drop_checkpoints_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-db-wal-ro-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("velvet.db");

        let db = VelvetDb::open(&path).await.unwrap();
        db.kv_set("live-check", "visible").await.unwrap();

        // Read-only SQLite connection inspects live WAL DB without lock contention.
        let ro = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let val: String = ro
            .query_row(
                "SELECT value FROM brain_kv WHERE key = 'live-check'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(val, "visible");
        drop(ro);

        // Cross-process advisory lock (`velvet.db.lock`) must reject an
        // independent handle while `db` is open.
        let lock_path = append_os_suffix(&path, ".lock");
        let contender = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        assert!(
            contender.try_lock().is_err(),
            "velvet.db.lock must be held exclusively while VelvetDb is open"
        );
        drop(contender);

        // Dropping VelvetDb checkpoints the WAL cleanly and releases the lock.
        drop(db);
        let wal_path = append_os_suffix(&path, "-wal");
        let wal_len = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert_eq!(
            wal_len, 0,
            "dropping the last VelvetDb handle must checkpoint and clear -wal"
        );
        let after_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        after_lock
            .try_lock()
            .expect("velvet.db.lock must be released after VelvetDb drops");
        let _ = after_lock.unlock();

        let check = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let integrity: String = check
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let fk_rows: i64 = check
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fk_rows, 0);
        drop(check);

        // Simulate a current-epoch Turso-created header (version 3047000 at
        // offset 96): first open takes a pre-<epoch> snapshot and updates header
        // offset 96 via checkpoint; second restart leaves the original backup
        // bytes untouched.
        let mut raw = std::fs::read(&path).unwrap();
        raw[96..100].copy_from_slice(&stamp::TURSO_VERSION.to_be_bytes());
        std::fs::write(&path, &raw).unwrap();

        let upgraded = VelvetDb::open(&path).await.unwrap();
        upgraded.kv_set("after-turso", "v1").await.unwrap();
        drop(upgraded);

        let snap_path = dir.join(format!("velvet.db.pre-{SCHEMA_EPOCH:04x}"));
        assert!(snap_path.is_file(), "expected a pre-upgrade Turso snapshot");
        let original_snap = std::fs::read(&snap_path).unwrap();
        assert_eq!(original_snap, raw);

        // Second restart must NOT overwrite the pristine pre-upgrade snapshot.
        let restarted = VelvetDb::open(&path).await.unwrap();
        restarted.kv_set("after-turso", "v2").await.unwrap();
        drop(restarted);
        assert_eq!(
            std::fs::read(&snap_path).unwrap(),
            original_snap,
            "subsequent restart must preserve the original pre-Turso snapshot"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
