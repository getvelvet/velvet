//! Foundation 1: canonical works, non-1:1 external aliases, multilingual
//! titles, spoiler-aware tags, the typed entity graph, and audience-aware
//! watch receipts.
//!
//! # The legacy bridge
//!
//! `watch_progress` stays the source of truth for everything legacy callers
//! can express. Its rows are *projected* into `watch_receipts`:
//!
//! * One canonical work per legacy title key ([`canonical_history_key`], the
//!   same key `history_tombstones` use), recorded as the reserved alias
//!   `('legacy', 'work', '<title_key>')`.
//! * The **projection space** is per managed viewer, cut `default`, on a
//!   legacy-backed work, at a coordinate a legacy row can express (see
//!   [`UnitCoord::from_legacy`]). Inside it a receipt is always exactly the
//!   *winning* legacy row for that coordinate: newest `last_played`, ties
//!   broken `series:` → `anime:` → `tv:` (the same rule as episode detail).
//!   Tombstone-covered rows never project.
//! * Every legacy write (single, batch, remove, restore) updates the
//!   projection in the same transaction under the same connection lock; a
//!   native [`VelvetDb::upsert_watch_receipt`] that lands inside the space is
//!   routed through the legacy write path instead. Receipts outside the space
//!   (other viewers, other cuts, merged ranges, recaps, non-legacy works) are
//!   native and never touched by legacy removal, tombstones, or reconcile.
//! * Every open reconciles the projection against `watch_progress` (missing,
//!   stale, and orphaned projected receipts are repaired in one transaction;
//!   a clean database writes nothing), so a crash, a cancelled request, or a
//!   down-level binary can never leave the two diverged.
//!
//! In-memory state ([`WorkIndex`]) only changes after a confirmed COMMIT.

mod api;
mod graph;
mod parental;
pub mod playheads;
mod recall_index;
pub(crate) mod search;
mod spine;
#[cfg(test)]
mod tests;
mod text;

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::OnceLock;

use crate::sqlite::{Connection, Value as TursoValue};
use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Utc};
use velvet_proto::{
    AliasSpan, AliasState, EdgeKind, EdgeNodeKind, EntityAlias, EntityEdge, EntityKind, MediaItem,
    MediaKind, TitleKind, UnitKind, WatchCut, WatchProgress, WatchReceipt, WorkDomain, WorkRecord,
    WorkStatus,
};

use super::{
    DbCache, VelvetDb, canonical_history_key, commit_or_rollback, item_is_anime, nullable_text,
    parse_timestamp, read, write,
};
pub use graph::{ConnectionMembers, MAX_RECALL_HOPS, RecallHits, RecallVia, RecallWork};
pub(crate) use graph::{needs_entity_name_backfill, tx_upsert_entity_name};
pub use parental::{TitleParentalEvidence, is_placeholder_certification};
pub(crate) use text::title_tokens;
pub(crate) use text::{normalize_title, sort_title_for};

/// Reserved alias namespace for legacy title keys (bridge-owned).
pub const LEGACY_NAMESPACE: &str = "legacy";
const LEGACY_ALIAS_KIND: &str = "work";
const SEED_PROVENANCE: &str = "seed";
const USER_PROVENANCE: &str = "user";
/// Rows per multi-row statement (fixed shape so `prepare_cached` hits).
const CHUNK: usize = 32;
/// SQLite `IN (...)` chunk for id lookups.
const IN_CHUNK: usize = 500;
/// Hard cap on works visited by a franchise spine traversal.
pub const MAX_SPINE_WORKS: usize = 512;
/// Most search hits returned per query (larger limits are clamped); every
/// ranking tier applies the same effective limit.
const SEARCH_CANDIDATE_CAP: usize = 2_000;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS works (
    work_id          INTEGER PRIMARY KEY,
    entity_kind      TEXT NOT NULL,
    domain           TEXT NOT NULL,
    canonical_title  TEXT NOT NULL,
    sort_title       TEXT NOT NULL,
    year             INTEGER,
    runtime_mins     INTEGER,
    episode_count    INTEGER,
    original_lang    TEXT,
    status           TEXT,
    poster_url       TEXT,
    backdrop_url     TEXT,
    overview         TEXT,
    metadata_json    TEXT NOT NULL DEFAULT '{}',
    updated_at       TEXT NOT NULL,
    certification    TEXT
);

CREATE TABLE IF NOT EXISTS work_ratings (
    work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    source TEXT NOT NULL,
    score_100 INTEGER,
    votes INTEGER,
    observed_at TEXT NOT NULL,
    PRIMARY KEY (work_id, source)
);

-- Durable, monotonic work id allocator: a deleted work's id is never
-- reassigned, so a delayed alias or receipt can never land on another title.
CREATE TABLE IF NOT EXISTS work_id_sequence (
    singleton  INTEGER PRIMARY KEY CHECK (singleton = 1),
    next_id    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS entity_aliases (
    alias_id     INTEGER PRIMARY KEY,
    namespace    TEXT NOT NULL,
    entity_kind  TEXT NOT NULL,
    external_id  TEXT NOT NULL,
    work_id      INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    span_json    TEXT,
    confidence   REAL NOT NULL DEFAULT 1.0,
    provenance   TEXT NOT NULL DEFAULT 'seed',
    state        TEXT NOT NULL DEFAULT 'confirmed',
    updated_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_entity_aliases_lookup
    ON entity_aliases(namespace, entity_kind, external_id, state);
CREATE INDEX IF NOT EXISTS idx_entity_aliases_work
    ON entity_aliases(work_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_entity_aliases_identity
    ON entity_aliases(namespace, entity_kind, external_id, work_id, COALESCE(span_json, ''));
CREATE UNIQUE INDEX IF NOT EXISTS idx_entity_aliases_legacy
    ON entity_aliases(entity_kind, external_id) WHERE namespace = 'legacy';
CREATE UNIQUE INDEX IF NOT EXISTS idx_entity_aliases_legacy_work
    ON entity_aliases(work_id) WHERE namespace = 'legacy';

CREATE TABLE IF NOT EXISTS work_titles (
    work_id     INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    title_kind  TEXT NOT NULL,
    lang        TEXT,
    title       TEXT NOT NULL,
    norm_title  TEXT NOT NULL,
    PRIMARY KEY (work_id, title_kind, title)
);
CREATE INDEX IF NOT EXISTS idx_work_titles_norm ON work_titles(norm_title);

CREATE TABLE IF NOT EXISTS work_title_tokens (
    token    TEXT NOT NULL,
    work_id  INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    PRIMARY KEY (token, work_id)
);
CREATE INDEX IF NOT EXISTS idx_work_title_tokens_work ON work_title_tokens(work_id, token);

CREATE TABLE IF NOT EXISTS work_tags (
    work_id     INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    tag_slug    TEXT NOT NULL,
    tag_name    TEXT NOT NULL,
    category    TEXT,
    rank        INTEGER NOT NULL DEFAULT 100,
    is_spoiler  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (work_id, tag_slug)
);
CREATE INDEX IF NOT EXISTS idx_work_tags_slug_rank ON work_tags(tag_slug, is_spoiler, rank DESC);

CREATE TABLE IF NOT EXISTS entity_edges (
    src_kind      TEXT NOT NULL,
    src_id        TEXT NOT NULL,
    edge_kind     TEXT NOT NULL,
    dst_kind      TEXT NOT NULL,
    dst_id        TEXT NOT NULL,
    ordinal       INTEGER,
    weight        REAL NOT NULL DEFAULT 1.0,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (src_kind, src_id, edge_kind, dst_kind, dst_id)
);
CREATE INDEX IF NOT EXISTS idx_entity_edges_dst ON entity_edges(dst_kind, dst_id, edge_kind);

CREATE TABLE IF NOT EXISTS watch_receipts (
    viewer_id      TEXT NOT NULL DEFAULT 'household',
    work_id        INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    unit_kind      TEXT NOT NULL,
    season_num     INTEGER NOT NULL DEFAULT -1,
    unit_start     INTEGER NOT NULL DEFAULT -1,
    unit_end       INTEGER NOT NULL DEFAULT -1,
    cut            TEXT NOT NULL DEFAULT 'default',
    position_secs  REAL NOT NULL,
    duration_secs  REAL NOT NULL,
    percent        REAL NOT NULL,
    watched        INTEGER NOT NULL DEFAULT 0,
    timer_stopped  INTEGER NOT NULL DEFAULT 0,
    source_print   TEXT,
    last_played    TEXT NOT NULL,
    PRIMARY KEY (viewer_id, work_id, unit_kind, season_num, unit_start, unit_end, cut)
);
CREATE INDEX IF NOT EXISTS idx_watch_receipts_viewer_recent
    ON watch_receipts(viewer_id, last_played DESC);
CREATE INDEX IF NOT EXISTS idx_watch_receipts_work ON watch_receipts(work_id);
"#;

/// SQL predicate selecting receipts inside the legacy projection space of
/// one work (viewer/cut/work bound by the caller). Mirrors
/// [`UnitCoord::to_legacy`] exactly.
const PROJECTION_PREDICATE: &str = "((unit_kind = 'film' AND unit_start = -1 AND unit_end = -1 \
       AND season_num BETWEEN -1 AND 65535) \
    OR (unit_kind = 'special' AND season_num = 0 AND unit_start = unit_end AND unit_start BETWEEN 0 AND 65535) \
    OR (unit_kind = 'episode' AND season_num != 0 AND season_num BETWEEN -1 AND 65535 \
       AND unit_start = unit_end AND unit_start BETWEEN 0 AND 65535))";

const WORK_COLS: &str = "work_id, entity_kind, domain, canonical_title, sort_title, year, runtime_mins, \
    episode_count, original_lang, status, poster_url, backdrop_url, overview, metadata_json, updated_at";
const ALIAS_COLS: &str = "alias_id, namespace, entity_kind, external_id, work_id, span_json, confidence, provenance, state, updated_at";
const EDGE_COLS: &str =
    "src_kind, src_id, edge_kind, dst_kind, dst_id, ordinal, weight, metadata_json";
const RECEIPT_COLS: &str = "viewer_id, work_id, unit_kind, season_num, unit_start, unit_end, cut, position_secs, \
    duration_secs, percent, watched, source_print, last_played";

pub(crate) fn score_100(rating: f32) -> Option<u8> {
    (rating.is_finite() && rating > 0.0 && rating <= 10.0)
        .then(|| (rating * 10.0).round() as u8)
        .filter(|score| *score > 0)
}

pub(crate) async fn write_work_rating(
    conn: &Connection,
    work_id: i64,
    source: &str,
    rating: Option<u8>,
    observed_at: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO work_ratings (work_id, source, score_100, observed_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (work_id, source) DO UPDATE SET
             score_100 = excluded.score_100, votes = excluded.votes, observed_at = excluded.observed_at
         WHERE excluded.observed_at >= work_ratings.observed_at",
        (
            work_id,
            source.to_owned(),
            rating.map_or(TursoValue::Null, |score| TursoValue::Integer(i64::from(score))),
            observed_at.to_owned(),
        ),
    ).await?;
    Ok(())
}

pub(crate) async fn read_work_rating(
    conn: &Connection,
    work_id: i64,
    source: &str,
) -> Result<Option<u8>> {
    let mut rows = conn
        .query(
            "SELECT score_100 FROM work_ratings WHERE work_id = ?1 AND source = ?2",
            (work_id, source.to_owned()),
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(match row.get_value(0)? {
        TursoValue::Integer(score) if (1..=100).contains(&score) => Some(score as u8),
        _ => None,
    })
}

impl VelvetDb {
    pub async fn work_rating(&self, work_id: i64, source: &str) -> Result<Option<u8>> {
        let conn = self.lock_conn().await?;
        read_work_rating(&conn, work_id, source).await
    }
}

// Existing databases used NOT NULL for scores. Keep all observations and
// their original timestamps while widening the column to store withdrawals.
async fn migrate_rating_withdrawals(conn: &Connection) -> Result<()> {
    let mut columns = conn.query("PRAGMA table_info(work_ratings)", ()).await?;
    let mut score_required = false;
    while let Some(row) = columns.next().await? {
        if row.get::<String>(1)? == "score_100" {
            score_required = row.get::<i64>(3)? != 0;
        }
    }
    drop(columns);
    if !score_required {
        return Ok(());
    }
    conn.execute_batch(
        "CREATE TABLE work_ratings_nullable (
            work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
            source TEXT NOT NULL,
            score_100 INTEGER,
            votes INTEGER,
            observed_at TEXT NOT NULL,
            PRIMARY KEY (work_id, source)
        );
        INSERT INTO work_ratings_nullable (work_id, source, score_100, votes, observed_at)
            SELECT work_id, source, score_100, votes, observed_at FROM work_ratings;
        DROP TABLE work_ratings;
        ALTER TABLE work_ratings_nullable RENAME TO work_ratings;",
    )
    .await
    .context("failed to migrate work rating withdrawals")
}

/// Create Foundation 1 objects and require foreign-key enforcement (the
/// cascades below depend on it). Runs inside the schema transaction.
pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)
        .await
        .context("failed to migrate Foundation 1 work schema")?;
    crate::ensure_column(conn, "works", "certification", "TEXT").await?;
    playheads::migrate(conn).await?;
    let mut rows = conn.query("PRAGMA foreign_keys", ()).await?;
    let enabled = match rows.next().await? {
        Some(row) => row.get::<i64>(0)? == 1,
        None => false,
    };
    drop(rows);
    ensure!(enabled, "PRAGMA foreign_keys must be ON for work cascades");
    migrate_rating_withdrawals(conn).await?;
    // Seed the id sequence once, from the highest id that exists before any
    // later delete could hide it (works created before the sequence existed).
    conn.execute(
        "INSERT OR IGNORE INTO work_id_sequence (singleton, next_id) \
         SELECT 1, COALESCE((SELECT work_id FROM works ORDER BY work_id DESC LIMIT 1), 0) + 1",
        (),
    )
    .await
    .context("failed to seed the work id sequence")?;
    graph::migrate(conn).await?;
    search::migrate(conn).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// SQL value helpers
// ---------------------------------------------------------------------------

fn text(s: impl Into<String>) -> TursoValue {
    TursoValue::Text(s.into())
}

fn int(i: i64) -> TursoValue {
    TursoValue::Integer(i)
}

fn real(f: f64) -> TursoValue {
    TursoValue::Real(f)
}

fn opt_text(s: Option<&str>) -> TursoValue {
    s.map_or(TursoValue::Null, |s| TursoValue::Text(s.to_string()))
}

fn opt_int(i: Option<i64>) -> TursoValue {
    i.map_or(TursoValue::Null, TursoValue::Integer)
}

fn col_i64(row: &crate::sqlite::Row, idx: usize) -> Result<i64> {
    match row.get_value(idx)? {
        TursoValue::Integer(i) => Ok(i),
        TursoValue::Real(f) => Ok(f as i64),
        other => Err(anyhow!("column {idx}: expected integer, found {other:?}")),
    }
}

fn col_opt_i64(row: &crate::sqlite::Row, idx: usize) -> Result<Option<i64>> {
    match row.get_value(idx)? {
        TursoValue::Null => Ok(None),
        TursoValue::Integer(i) => Ok(Some(i)),
        TursoValue::Real(f) => Ok(Some(f as i64)),
        other => Err(anyhow!("column {idx}: expected integer, found {other:?}")),
    }
}

fn col_f64(row: &crate::sqlite::Row, idx: usize) -> Result<f64> {
    match row.get_value(idx)? {
        TursoValue::Real(f) => Ok(f),
        TursoValue::Integer(i) => Ok(i as f64),
        other => Err(anyhow!("column {idx}: expected real, found {other:?}")),
    }
}

fn col_text(row: &crate::sqlite::Row, idx: usize) -> Result<String> {
    nullable_text(row.get_value(idx)?).ok_or_else(|| anyhow!("column {idx}: expected text"))
}

fn col_opt_text(row: &crate::sqlite::Row, idx: usize) -> Result<Option<String>> {
    Ok(nullable_text(row.get_value(idx)?))
}

/// Fixed-width UTC timestamps (`2026-10-01T12:00:00.000000000Z`) so text
/// comparison and `ORDER BY` in SQL are always chronological.
fn ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

fn now_ts() -> String {
    ts(Utc::now())
}

/// `?1, ?2, ...` placeholders for `rows` rows of `cols` columns.
fn values_clause(rows: usize, cols: usize) -> String {
    let mut out = String::with_capacity(rows * cols * 5);
    for r in 0..rows {
        if r > 0 {
            out.push_str(", ");
        }
        out.push('(');
        for c in 0..cols {
            if c > 0 {
                out.push_str(", ");
            }
            out.push('?');
            out.push_str(&(r * cols + c + 1).to_string());
        }
        out.push(')');
    }
    out
}

/// `IN (...)` lists are padded to one of a few sizes (repeating the last
/// value, which IN ignores) so `prepare_cached` holds a bounded set of
/// statement shapes.
const IN_BUCKETS: [usize; 6] = [1, 4, 16, 64, 256, IN_CHUNK];

/// `IN (?{first}, ...)` for `len` values padded to their bucket; pads
/// `params` (whose last element is the last value) in place.
fn padded_in(first: usize, len: usize, params: &mut Vec<TursoValue>) -> String {
    let size = IN_BUCKETS
        .iter()
        .copied()
        .find(|&b| b >= len)
        .unwrap_or(len);
    if let Some(last) = params.last().cloned() {
        params.resize(params.len() + (size - len), last);
    }
    let list: Vec<String> = (first..first + size).map(|i| format!("?{i}")).collect();
    format!("IN ({})", list.join(", "))
}

/// Statement text for a fixed multi-row shape, built once per shape.
fn cached_shape(cell: &'static OnceLock<String>, build: impl FnOnce() -> String) -> &'static str {
    cell.get_or_init(build).as_str()
}

/// Run `sql` (one row of `cols` params) or its `CHUNK`-row variant over
/// `rows`, returning the summed change count.
async fn execute_rows(
    conn: &Connection,
    single: &'static str,
    chunked: &'static str,
    cols: usize,
    rows: Vec<Vec<TursoValue>>,
) -> Result<u64> {
    let mut changed = 0;
    let mut iter = rows.into_iter().peekable();
    while iter.peek().is_some() {
        let batch: Vec<Vec<TursoValue>> = iter.by_ref().take(CHUNK).collect();
        if batch.len() == CHUNK {
            let params: Vec<TursoValue> = batch.into_iter().flatten().collect();
            debug_assert_eq!(params.len(), CHUNK * cols);
            changed += conn.prepare_cached(chunked).await?.execute(params).await?;
        } else {
            for row in batch {
                changed += conn.prepare_cached(single).await?.execute(row).await?;
            }
        }
    }
    Ok(changed)
}

// ---------------------------------------------------------------------------
// Legacy work index (DbCache)
// ---------------------------------------------------------------------------

/// A legacy title key's canonical work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LegacyWork {
    pub work_id: i64,
    pub domain: WorkDomain,
}

/// `title_key ↔ work` for every legacy-backed work. Loaded at open and
/// mutated only after COMMIT.
#[derive(Default)]
pub(crate) struct WorkIndex {
    by_key: HashMap<String, LegacyWork>,
    key_by_work: HashMap<i64, String>,
}

impl WorkIndex {
    pub(crate) fn get(&self, key: &str) -> Option<LegacyWork> {
        self.by_key.get(key).copied()
    }

    pub(crate) fn key_of(&self, work_id: i64) -> Option<&str> {
        self.key_by_work.get(&work_id).map(String::as_str)
    }

    fn insert(&mut self, key: String, work: LegacyWork) {
        if let Some(old) = self.by_key.insert(key.clone(), work)
            && old.work_id != work.work_id
        {
            self.key_by_work.remove(&old.work_id);
        }
        self.key_by_work.insert(work.work_id, key);
    }

    fn remove_work(&mut self, work_id: i64) {
        if let Some(key) = self.key_by_work.remove(&work_id) {
            self.by_key.remove(&key);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.by_key.len()
    }
}

/// Index changes made inside a transaction; published after COMMIT and
/// dropped on rollback.
#[derive(Default)]
#[must_use = "pending index changes must be published after COMMIT"]
pub(crate) struct PendingIndex {
    upserts: HashMap<String, LegacyWork>,
    /// Work ids that became legacy-backed in this transaction.
    claimed: HashSet<i64>,
    removed: Vec<i64>,
}

impl PendingIndex {
    fn get(&self, key: &str) -> Option<LegacyWork> {
        self.upserts.get(key).copied()
    }

    fn lookup(&self, cache: &DbCache, key: &str) -> Option<LegacyWork> {
        self.get(key).or_else(|| read(&cache.works).get(key))
    }

    /// Is `work_id` legacy-backed (on disk or in this transaction)?
    fn is_claimed(&self, cache: &DbCache, work_id: i64) -> bool {
        self.claimed.contains(&work_id) || read(&cache.works).key_of(work_id).is_some()
    }

    fn set(&mut self, key: String, work: LegacyWork) {
        self.claimed.insert(work.work_id);
        self.upserts.insert(key, work);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.upserts.is_empty() && self.removed.is_empty()
    }

    /// Apply to the cache. Call only after a confirmed COMMIT.
    pub(crate) fn publish(self, cache: &DbCache) {
        if self.is_empty() {
            return;
        }
        // Same lock order as stamp_saved_items. Publish both indexes together.
        let mut saved = write(&cache.saved);
        let mut index = write(&cache.works);
        for work_id in self.removed {
            index.remove_work(work_id);
        }
        for (key, work) in self.upserts {
            for personal in saved.every_mut() {
                personal.link_work(&key, work.work_id);
            }
            index.insert(key, work);
        }
    }
}

/// Rebuild the legacy index from disk.
pub(crate) async fn load_index(conn: &Connection) -> Result<WorkIndex> {
    let mut rows = conn
        .query(
            "SELECT a.external_id, a.work_id, w.domain FROM entity_aliases a \
             JOIN works w ON w.work_id = a.work_id \
             WHERE a.namespace = 'legacy' AND a.entity_kind = 'work'",
            (),
        )
        .await
        .context("failed to load legacy work index")?;
    let mut index = WorkIndex::default();
    while let Some(row) = rows.next().await? {
        let key = col_text(&row, 0)?;
        let work_id = col_i64(&row, 1)?;
        match WorkDomain::parse(&col_text(&row, 2)?) {
            Some(domain) => index.insert(key, LegacyWork { work_id, domain }),
            None => tracing::warn!(work_id, "skipping legacy work with an unknown domain"),
        }
    }
    Ok(index)
}

// ---------------------------------------------------------------------------
// Projection coordinates
// ---------------------------------------------------------------------------

/// A receipt's unit coordinate (the PK columns after viewer/work).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct UnitCoord {
    pub unit_kind: UnitKind,
    pub season_num: i64,
    pub unit_start: i64,
    pub unit_end: i64,
}

impl UnitCoord {
    /// Lossless image of a legacy `(season, episode)`:
    /// episode rows → `episode` (season 0 → `special`); whole-work rows
    /// (no episode) → `film`.
    pub(crate) fn from_legacy(season: Option<u16>, episode: Option<u16>) -> Self {
        let season_num = season.map_or(-1, i64::from);
        match episode {
            Some(ep) => Self {
                unit_kind: if season == Some(0) {
                    UnitKind::Special
                } else {
                    UnitKind::Episode
                },
                season_num,
                unit_start: i64::from(ep),
                unit_end: i64::from(ep),
            },
            None => Self {
                unit_kind: UnitKind::Film,
                season_num,
                unit_start: -1,
                unit_end: -1,
            },
        }
    }

    /// Inverse of [`Self::from_legacy`]; `None` outside the projection space.
    pub(crate) fn to_legacy(self) -> Option<(Option<u16>, Option<u16>)> {
        let season = match self.season_num {
            -1 => None,
            s => Some(u16::try_from(s).ok()?),
        };
        let unit = |v: i64| u16::try_from(v).ok();
        match self.unit_kind {
            UnitKind::Film if self.unit_start == -1 && self.unit_end == -1 => Some((season, None)),
            UnitKind::Special if season == Some(0) && self.unit_start == self.unit_end => {
                Some((season, Some(unit(self.unit_start)?)))
            }
            UnitKind::Episode if season != Some(0) && self.unit_start == self.unit_end => {
                Some((season, Some(unit(self.unit_start)?)))
            }
            _ => None,
        }
    }

    fn of_receipt(r: &WatchReceipt) -> Self {
        Self {
            unit_kind: r.unit_kind,
            season_num: r.season.map_or(-1, i64::from),
            unit_start: r.unit_start.map_or(-1, i64::from),
            unit_end: r.unit_end.map_or(-1, i64::from),
        }
    }
}

/// Tie-break rank of a legacy spelling (lower wins on equal `last_played`).
fn spelling_rank(media_id: &str) -> u8 {
    if media_id.starts_with("series:") {
        0
    } else if media_id.starts_with("anime:") {
        1
    } else if media_id.starts_with("tv:") {
        2
    } else if media_id.starts_with("show:") {
        3
    } else {
        0
    }
}

/// Does `a` beat `b` as the projected row of one coordinate?
fn beats(a: &WatchProgress, b: &WatchProgress) -> bool {
    match a.last_played.cmp(&b.last_played) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => spelling_rank(&a.media_id) < spelling_rank(&b.media_id),
    }
}

/// Is this a tv-or-anime row that proves anime?
fn row_is_anime(row: &WatchProgress) -> bool {
    row.kind == MediaKind::Anime || row.media_id.starts_with("anime:")
}

/// The projected receipt values of a winning legacy row.
#[derive(Clone, Debug, PartialEq)]
struct Projected {
    position_secs: f64,
    duration_secs: f64,
    percent: f64,
    watched: bool,
    timer_stopped: bool,
    last_played: DateTime<Utc>,
}

impl Projected {
    fn of(row: &WatchProgress, timer_stopped: bool) -> Self {
        Self {
            position_secs: row.position_secs,
            duration_secs: encode_duration(row.duration_secs),
            percent: f64::from(row.percent),
            watched: row.watched,
            timer_stopped,
            last_played: row.last_played,
        }
    }

    /// Exact comparison (same encoding both sides). `f64` NaN never equals,
    /// which only costs a redundant rewrite.
    fn same_as(&self, other: &Self) -> bool {
        self.position_secs == other.position_secs
            && self.duration_secs == other.duration_secs
            && self.percent == other.percent
            && self.watched == other.watched
            && self.timer_stopped == other.timer_stopped
            && self.last_played == other.last_played
    }
}

/// `duration_secs` is NOT NULL: unknown durations are stored as `-1`.
fn encode_duration(d: Option<f64>) -> f64 {
    d.unwrap_or(-1.0)
}

fn decode_duration(d: f64) -> Option<f64> {
    (d >= 0.0).then_some(d)
}

// ---------------------------------------------------------------------------
// Legacy bridge (dual-write)
// ---------------------------------------------------------------------------

/// Facts about a legacy title key gathered while creating its work.
struct KeyEvidence {
    title: String,
    newest_kind: MediaKind,
    any_anime: bool,
}

/// Collects legacy writes made inside one transaction and keeps their
/// projection in step before COMMIT. Publish with [`Self::publish`] after
/// COMMIT; drop on rollback.
#[must_use = "a bridge must be flushed before COMMIT and published after it"]
pub(crate) struct LegacyBridge {
    /// Rows written in this transaction, keyed like the legacy PK.
    written: HashMap<(String, Option<u16>, Option<u16>), WatchProgress>,
    timers: HashSet<super::ProgressVersion>,
    /// Write order of `written` keys (first occurrence).
    order: Vec<(String, Option<u16>, Option<u16>)>,
    /// History removals in this transaction: title key, the spellings whose
    /// rows were deleted, and the new tombstone.
    cleared: Vec<(String, Vec<String>, DateTime<Utc>)>,
    /// Title keys whose tombstone was deleted in this transaction.
    lifted: HashSet<String>,
    pending: PendingIndex,
}

impl LegacyBridge {
    pub(crate) fn new() -> Self {
        Self {
            written: HashMap::new(),
            timers: HashSet::new(),
            order: Vec::new(),
            cleared: Vec::new(),
            lifted: HashSet::new(),
            pending: PendingIndex::default(),
        }
    }

    pub(crate) fn timer_stopped(&self, row: &WatchProgress) -> bool {
        !self.timers.is_empty() && self.timers.contains(&super::ProgressVersion::from(row))
    }

    pub(crate) fn note_progress(&mut self, row: &WatchProgress, timed: bool) {
        if timed {
            self.timers.insert(super::ProgressVersion::from(row));
        }
        self.note_written(row);
    }

    /// A legacy row the database just inserted or updated.
    pub(crate) fn note_written(&mut self, row: &WatchProgress) {
        let key = (row.media_id.clone(), row.season, row.episode);
        if !self.written.contains_key(&key) {
            self.order.push(key.clone());
        }
        self.written.insert(key, row.clone());
    }

    /// History removal deleted the rows of `deleted` spellings of
    /// `title_key` and tombstoned it through `cleared_through`.
    pub(crate) fn note_cleared(
        &mut self,
        title_key: &str,
        deleted: &[String],
        cleared_through: DateTime<Utc>,
    ) {
        self.cleared
            .push((title_key.to_string(), deleted.to_vec(), cleared_through));
    }

    /// `title_key`'s tombstone was deleted (history restore).
    pub(crate) fn note_tombstone_lifted(&mut self, title_key: &str) {
        self.lifted.insert(title_key.to_string());
    }

    fn is_noop(&self) -> bool {
        self.written.is_empty() && self.cleared.is_empty() && self.lifted.is_empty()
    }

    /// Bring the projection of every touched title in line with the legacy
    /// rows as they stand inside this transaction.
    pub(crate) async fn flush(&mut self, conn: &Connection, cache: &DbCache) -> Result<()> {
        if self.is_noop() {
            return Ok(());
        }
        // 1. Removals: rebuild each cleared title's projection from ALL rows
        //    resolving to the same canonical `work_id` that survive the removal
        //    (other spellings like `work:<id>` when `al:<id>` is removed) and
        //    are newer than their own key's tombstone.
        for (key, deleted, cleared_through) in std::mem::take(&mut self.cleared) {
            let Some(work) = self.pending.lookup(cache, &key) else {
                continue;
            };
            let sql = format!(
                "DELETE FROM watch_receipts WHERE viewer_id = ?2 AND cut = 'default' \
                 AND work_id = ?1 AND {PROJECTION_PREDICATE}"
            );
            conn.prepare_cached(&sql)
                .await?
                .execute((work.work_id, crate::viewer::current()))
                .await
                .context("failed to clear projected receipts")?;
            let survivors: Vec<Vec<TursoValue>> = {
                let progress = read(&cache.progress);
                let tombstones = read(&cache.tombstones);
                let mut winners: HashMap<UnitCoord, &WatchProgress> = HashMap::new();
                for related_key in keys_for_work(&self.pending, cache, work.work_id, &key) {
                    let key_cutoff = if related_key == key {
                        Some(cleared_through)
                    } else if self.lifted.contains(&related_key) {
                        None
                    } else {
                        tombstones.get(&related_key).copied()
                    };
                    for spelling in spellings_of_key(&related_key)
                        .iter()
                        .filter(|s| !deleted.contains(s))
                    {
                        for row in progress.get(spelling).into_iter().flatten() {
                            if key_cutoff.is_some_and(|t| row.last_played <= t) {
                                continue;
                            }
                            let coord = UnitCoord::from_legacy(row.season, row.episode);
                            if winners.get(&coord).is_none_or(|cur| beats(row, cur)) {
                                winners.insert(coord, row);
                            }
                        }
                    }
                }
                winners
                    .into_iter()
                    .map(|(coord, row)| {
                        projection_params(
                            work.work_id,
                            coord,
                            &Projected::of(row, cache.timer_stopped(row)),
                        )
                    })
                    .collect()
            };
            upsert_projected(conn, survivors).await?;
        }
        if self.written.is_empty() && self.lifted.is_empty() {
            return Ok(());
        }
        // Touched title keys in first-write order, with their written rows.
        let mut keys: Vec<String> = Vec::new();
        let mut by_key: HashMap<String, Vec<&WatchProgress>> = HashMap::new();
        let mut touched: Vec<(String, UnitCoord, Option<u16>, Option<u16>)> = Vec::new();
        let mut coord_seen = HashSet::new();
        for pk in &self.order {
            let key = canonical_history_key(&pk.0);
            let rows = by_key.entry(key.clone()).or_insert_with(|| {
                keys.push(key.clone());
                Vec::new()
            });
            rows.push(&self.written[pk]);
            let coord = UnitCoord::from_legacy(pk.1, pk.2);
            if coord_seen.insert((key.clone(), coord)) {
                touched.push((key, coord, pk.1, pk.2));
            }
        }
        // A lifted tombstone changes which rows count for every coordinate of
        // its title, so the title's whole projection is recomputed.
        let mut lifted: Vec<&String> = self.lifted.iter().collect();
        lifted.sort();
        {
            let progress = read(&cache.progress);
            for key in lifted {
                let coords: Vec<(Option<u16>, Option<u16>)> = spellings_of_key(key)
                    .iter()
                    .filter_map(|s| progress.get(s))
                    .flatten()
                    .map(|r| (r.season, r.episode))
                    .collect();
                if coords.is_empty() {
                    continue;
                }
                if !by_key.contains_key(key) {
                    keys.push(key.clone());
                    by_key.insert(key.clone(), Vec::new());
                }
                for (season, episode) in coords {
                    let coord = UnitCoord::from_legacy(season, episode);
                    if coord_seen.insert((key.clone(), coord)) {
                        touched.push((key.clone(), coord, season, episode));
                    }
                }
            }
        }
        // 2. Identity: one work per touched title key (created on first sight).
        let missing: Vec<&String> = keys
            .iter()
            .filter(|k| self.pending.lookup(cache, k).is_none())
            .collect();
        if !missing.is_empty() {
            let evidence: Vec<(String, KeyEvidence)> = {
                let progress = read(&cache.progress);
                missing
                    .into_iter()
                    .map(|key| (key.clone(), key_evidence(key, &by_key[key], &progress)))
                    .collect()
            };
            create_legacy_works(conn, cache, &mut self.pending, evidence).await?;
        }
        // 3. Domain promotion from new anime rows (monotonic tv → anime).
        for key in &keys {
            let Some(work) = self.pending.lookup(cache, key) else {
                continue;
            };
            if work.domain == WorkDomain::Tv && by_key[key].iter().any(|r| row_is_anime(r)) {
                promote_to_anime(conn, &mut self.pending, key, work).await?;
            }
        }
        // 4. Projection: recompute the winner of every touched coordinate.
        let mut upserts: Vec<Vec<TursoValue>> = Vec::new();
        for (key, coord, season, episode) in touched {
            let work = self
                .pending
                .lookup(cache, &key)
                .ok_or_else(|| anyhow!("legacy work for {key} vanished mid-transaction"))?;
            match self.winner(cache, work.work_id, &key, season, episode) {
                Some(row) => {
                    let timed =
                        if self
                            .written
                            .contains_key(&(row.media_id.clone(), season, episode))
                        {
                            self.timer_stopped(&row)
                        } else {
                            cache.timer_stopped(&row)
                        };
                    upserts.push(projection_params(
                        work.work_id,
                        coord,
                        &Projected::of(&row, timed),
                    ))
                }
                None => delete_projected(conn, work.work_id, coord).await?,
            }
        }
        upsert_projected(conn, upserts).await
    }

    /// Winning legacy row of `(work_id, season, episode)` across all history keys
    /// resolving to `work_id`: overlay first, then the cache; each key's own
    /// tombstone is honored.
    fn winner(
        &self,
        cache: &DbCache,
        work_id: i64,
        key: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Option<WatchProgress> {
        let tombstones = read(&cache.tombstones);
        let progress = read(&cache.progress);
        let mut best: Option<WatchProgress> = None;
        for related_key in keys_for_work(&self.pending, cache, work_id, key) {
            let cleared_through = if self.lifted.contains(&related_key) {
                None
            } else {
                tombstones.get(&related_key).copied()
            };
            for spelling in spellings_of_key(&related_key) {
                let overlay = self.written.get(&(spelling.clone(), season, episode));
                let row = overlay.cloned().or_else(|| {
                    progress
                        .get(&spelling)?
                        .iter()
                        .find(|r| r.season == season && r.episode == episode)
                        .cloned()
                });
                let Some(row) = row else { continue };
                if cleared_through.is_some_and(|t| row.last_played <= t) {
                    continue;
                }
                if best.as_ref().is_none_or(|b| beats(&row, b)) {
                    best = Some(row);
                }
            }
        }
        best
    }

    pub(crate) fn publish(self, cache: &DbCache) {
        self.pending.publish(cache);
    }
}

/// Every canonical history key currently mapped to `work_id` (always including `seed_key`).
fn keys_for_work(
    pending: &PendingIndex,
    cache: &DbCache,
    work_id: i64,
    seed_key: &str,
) -> Vec<String> {
    let mut keys: Vec<String> = vec![seed_key.to_string()];
    let index = read(&cache.works);
    for (k, w) in index.by_key.iter() {
        if w.work_id == work_id
            && !pending.removed.contains(&work_id)
            && !keys.iter().any(|existing| existing == k)
        {
            keys.push(k.clone());
        }
    }
    for (k, w) in &pending.upserts {
        if w.work_id == work_id && !keys.iter().any(|existing| existing == k) {
            keys.push(k.clone());
        }
    }
    keys
}

/// Title/kind evidence for a key from its rows written in this transaction
/// and the cached rows of all its spellings.
fn key_evidence(
    key: &str,
    written: &[&WatchProgress],
    progress: &HashMap<String, Vec<WatchProgress>>,
) -> KeyEvidence {
    let mut newest: Option<&WatchProgress> = None;
    let mut any_anime = false;
    let spellings = spellings_of_key(key);
    let cached = spellings.iter().filter_map(|s| progress.get(s)).flatten();
    for row in written.iter().copied().chain(cached) {
        any_anime |= row_is_anime(row);
        if newest.is_none_or(|n| beats(row, n)) {
            newest = Some(row);
        }
    }
    let (title, newest_kind) = newest.map_or((key.to_string(), MediaKind::Series), |r| {
        (r.title.clone(), r.kind)
    });
    KeyEvidence {
        title,
        newest_kind,
        any_anime,
    }
}

/// All `watch_progress.media_id` spellings of a canonical title key.
/// Includes `show:<raw>` itself: legacy accepts it as a media id and
/// `canonical_history_key` groups it with the other three.
fn spellings_of_key(key: &str) -> Vec<String> {
    match key.strip_prefix("show:") {
        Some(raw) => vec![
            format!("series:{raw}"),
            format!("anime:{raw}"),
            format!("tv:{raw}"),
            key.to_string(),
        ],
        None => vec![key.to_string()],
    }
}

fn projection_params(work_id: i64, coord: UnitCoord, p: &Projected) -> Vec<TursoValue> {
    vec![
        text(crate::viewer::current()),
        int(work_id),
        text(coord.unit_kind.as_str()),
        int(coord.season_num),
        int(coord.unit_start),
        int(coord.unit_end),
        real(p.position_secs),
        real(p.duration_secs),
        real(p.percent),
        int(i64::from(p.watched)),
        text(ts(p.last_played)),
        int(i64::from(p.timer_stopped)),
    ]
}

const PROJECTION_COLS: usize = 12;
const PROJECTION_UPSERT_TAIL: &str = " ON CONFLICT (viewer_id, work_id, unit_kind, season_num, unit_start, unit_end, cut) \
    DO UPDATE SET position_secs = excluded.position_secs, duration_secs = excluded.duration_secs, \
    percent = excluded.percent, watched = excluded.watched, timer_stopped = excluded.timer_stopped, source_print = NULL, last_played = excluded.last_played \
    WHERE watch_receipts.position_secs IS NOT excluded.position_secs \
       OR watch_receipts.duration_secs IS NOT excluded.duration_secs \
       OR watch_receipts.percent IS NOT excluded.percent \
       OR watch_receipts.watched IS NOT excluded.watched \
       OR watch_receipts.timer_stopped IS NOT excluded.timer_stopped \
       OR watch_receipts.source_print IS NOT NULL \
       OR watch_receipts.last_played IS NOT excluded.last_played";

fn projection_values(rows: usize) -> String {
    let mut out = String::new();
    for r in 0..rows {
        if r > 0 {
            out.push_str(", ");
        }
        let b = r * PROJECTION_COLS;
        out.push_str(&format!(
            "(?{}, ?{}, ?{}, ?{}, ?{}, ?{}, 'default', ?{}, ?{}, ?{}, ?{}, NULL, ?{}, ?{})",
            b + 1,
            b + 2,
            b + 3,
            b + 4,
            b + 5,
            b + 6,
            b + 7,
            b + 8,
            b + 9,
            b + 10,
            b + 11,
            b + 12
        ));
    }
    out
}

fn projection_upsert_sql(rows: usize) -> String {
    format!(
        "INSERT INTO watch_receipts ({RECEIPT_COLS}, timer_stopped) VALUES {}{PROJECTION_UPSERT_TAIL}",
        projection_values(rows)
    )
}

async fn upsert_projected(conn: &Connection, rows: Vec<Vec<TursoValue>>) -> Result<()> {
    static SINGLE: OnceLock<String> = OnceLock::new();
    static MULTI: OnceLock<String> = OnceLock::new();
    let single = cached_shape(&SINGLE, || projection_upsert_sql(1));
    let multi = cached_shape(&MULTI, || projection_upsert_sql(CHUNK));
    execute_rows(conn, single, multi, PROJECTION_COLS, rows)
        .await
        .context("failed to upsert projected receipts")?;
    Ok(())
}

async fn delete_projected(conn: &Connection, work_id: i64, coord: UnitCoord) -> Result<()> {
    conn.prepare_cached(
        "DELETE FROM watch_receipts WHERE viewer_id = ?6 AND cut = 'default' AND work_id = ?1 \
         AND unit_kind = ?2 AND season_num = ?3 AND unit_start = ?4 AND unit_end = ?5",
    )
    .await?
    .execute((
        work_id,
        coord.unit_kind.as_str().to_string(),
        coord.season_num,
        coord.unit_start,
        coord.unit_end,
        crate::viewer::current(),
    ))
    .await
    .context("failed to delete projected receipt")?;
    Ok(())
}

async fn promote_to_anime(
    conn: &Connection,
    pending: &mut PendingIndex,
    key: &str,
    work: LegacyWork,
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE works SET domain = 'anime', updated_at = ?2 WHERE work_id = ?1 AND domain = 'tv'",
    )
    .await?
    .execute((work.work_id, now_ts()))
    .await
    .context("failed to promote work domain to anime")?;
    pending.set(
        key.to_string(),
        LegacyWork {
            work_id: work.work_id,
            domain: WorkDomain::Anime,
        },
    );
    Ok(())
}

/// Canonical shape of a new legacy-backed work.
fn legacy_work_shape(key: &str, ev: &KeyEvidence, catalog_anime: bool) -> (EntityKind, WorkDomain) {
    if key.starts_with("movie:") {
        return (EntityKind::Movie, WorkDomain::Movie);
    }
    let anime = ev.any_anime || catalog_anime;
    if key.starts_with("show:") {
        return (
            EntityKind::Series,
            if anime {
                WorkDomain::Anime
            } else {
                WorkDomain::Tv
            },
        );
    }
    match ev.newest_kind {
        MediaKind::Movie => (EntityKind::Movie, WorkDomain::Movie),
        _ if anime => (EntityKind::Series, WorkDomain::Anime),
        _ => (EntityKind::Series, WorkDomain::Tv),
    }
}

/// External id implied by a legacy or native key (`movie:`, `show:`, `al:`, or IMDb `tt…`).
fn seed_alias_target(
    key: &str,
    domain: WorkDomain,
) -> Option<(&'static str, &'static str, String)> {
    if let Some(raw) = crate::anilist_raw(key) {
        return Some(("anilist", "anime", raw.to_string()));
    }
    let (kind, raw) = if let Some(raw) = key.strip_prefix("movie:") {
        ("movie", raw)
    } else if let Some(raw) = key.strip_prefix("show:") {
        ("tv", raw)
    } else {
        (
            if domain == WorkDomain::Movie {
                "movie"
            } else {
                "tv"
            },
            key,
        )
    };
    if is_imdb_id(raw) {
        Some(("imdb", kind, raw.to_ascii_lowercase()))
    } else if key != raw && !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        Some(("tmdb", kind, raw.to_string()))
    } else {
        None
    }
}

fn is_imdb_id(raw: &str) -> bool {
    let lower = raw.as_bytes();
    lower.len() > 2
        && lower[..2].eq_ignore_ascii_case(b"tt")
        && lower[2..].iter().all(u8::is_ascii_digit)
}

/// Catalog anime evidence (`item_is_anime`) for show keys, batched.
async fn catalog_anime_keys(conn: &Connection, keys: &[&str]) -> Result<HashSet<String>> {
    let mut ids = Vec::new();
    for key in keys {
        match key.strip_prefix("show:") {
            Some(raw) => ids.extend([
                format!("anime:{raw}"),
                format!("series:{raw}"),
                format!("tv:{raw}"),
                (*key).to_string(),
            ]),
            // Bare or otherwise unprefixed legacy keys are catalog ids verbatim.
            None => ids.push((*key).to_string()),
        }
    }
    let mut out = HashSet::new();
    for chunk in ids.chunks(IN_CHUNK) {
        let mut params: Vec<TursoValue> = chunk.iter().cloned().map(TursoValue::Text).collect();
        let sql = format!(
            "SELECT id, payload FROM catalog_items WHERE id {}",
            padded_in(1, chunk.len(), &mut params)
        );
        let mut rows = conn
            .prepare_cached(&sql)
            .await?
            .query(params)
            .await
            .context("failed to read catalog evidence")?;
        while let Some(row) = rows.next().await? {
            let id = col_text(&row, 0)?;
            // Same eligibility as catalog-write promotion: a movie (even an
            // anime-genre one) is never evidence that a series is anime.
            if let Some(payload) = col_opt_text(&row, 1)?
                && let Ok(item) = serde_json::from_str::<MediaItem>(&payload)
                && item.kind != MediaKind::Movie
                && item_is_anime(&item)
            {
                out.insert(canonical_history_key(&id));
            }
        }
    }
    Ok(out)
}

/// What a legacy key's TMDb/IMDb id already maps to.
#[derive(Default)]
struct SeedProbe {
    /// The unique confirmed, unspanned work of that id, if exactly one.
    adopt: Option<(i64, EntityKind, WorkDomain)>,
    /// Some alias (any state or span) already maps that id.
    mapped: bool,
}

/// Probe existing aliases for a batch of `(key, namespace, kind, external
/// id)` seeds: one indexed query per (namespace, kind) chunk; works are
/// read only for confirmed, unspanned hits.
async fn probe_seed_aliases(
    conn: &Connection,
    probes: &[(String, &'static str, &'static str, String)],
) -> Result<HashMap<String, SeedProbe>> {
    let mut groups: HashMap<(&str, &str), Vec<(&str, &str)>> = HashMap::new();
    for (key, namespace, kind, external_id) in probes {
        groups
            .entry((namespace, kind))
            .or_default()
            .push((key.as_str(), external_id.as_str()));
    }
    let mut out: HashMap<String, SeedProbe> = HashMap::new();
    let mut candidates: HashMap<String, Vec<(i64, EntityKind, WorkDomain)>> = HashMap::new();
    for ((namespace, kind), list) in groups {
        let mut keys_by_ext: HashMap<&str, Vec<&str>> = HashMap::new();
        for (key, ext) in &list {
            keys_by_ext.entry(ext).or_default().push(key);
        }
        let exts: Vec<&str> = keys_by_ext.keys().copied().collect();
        for chunk in exts.chunks(IN_CHUNK) {
            let mut params = vec![text(namespace), text(kind)];
            params.extend(chunk.iter().map(|e| text(*e)));
            let sql = format!(
                "SELECT external_id, work_id, state = 'confirmed' AND span_json IS NULL FROM entity_aliases \
                 WHERE namespace = ?1 AND entity_kind = ?2 AND external_id {}",
                padded_in(3, chunk.len(), &mut params)
            );
            let mut found = Vec::new();
            let mut rows = conn
                .prepare_cached(&sql)
                .await?
                .query(params)
                .await
                .context("failed to probe seed aliases")?;
            while let Some(row) = rows.next().await? {
                found.push((
                    col_text(&row, 0)?,
                    col_i64(&row, 1)?,
                    col_i64(&row, 2)? != 0,
                ));
            }
            drop(rows);
            for (ext, work_id, adoptable) in found {
                let keys = keys_by_ext.get(ext.as_str()).into_iter().flatten();
                let shape = if adoptable {
                    work_shape(conn, work_id).await?
                } else {
                    None
                };
                for key in keys {
                    out.entry((*key).to_string()).or_default().mapped = true;
                    if let Some((entity_kind, domain)) = shape {
                        candidates.entry((*key).to_string()).or_default().push((
                            work_id,
                            entity_kind,
                            domain,
                        ));
                    }
                }
            }
        }
    }
    for (key, mut found) in candidates {
        found.sort_unstable_by_key(|h| h.0);
        found.dedup_by_key(|h| h.0);
        if found.len() == 1 {
            out.entry(key).or_default().adopt = Some(found[0]);
        }
    }
    Ok(out)
}

/// Create (or adopt) the canonical work of every key in `evidence`.
async fn create_legacy_works(
    conn: &Connection,
    cache: &DbCache,
    pending: &mut PendingIndex,
    evidence: Vec<(String, KeyEvidence)>,
) -> Result<()> {
    let now = now_ts();
    // Repair path: a legacy alias on disk the index does not know (only
    // possible after an interrupted publish) is adopted, never duplicated.
    let mut existing: HashMap<String, (i64, WorkDomain)> = HashMap::new();
    {
        let keys: Vec<&str> = evidence.iter().map(|(k, _)| k.as_str()).collect();
        for chunk in keys.chunks(IN_CHUNK) {
            let mut params: Vec<TursoValue> = chunk.iter().map(|k| text(*k)).collect();
            let sql = format!(
                "SELECT external_id, work_id FROM entity_aliases \
                 WHERE namespace = 'legacy' AND entity_kind = 'work' AND external_id {}",
                padded_in(1, chunk.len(), &mut params)
            );
            let mut found = Vec::new();
            let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
            while let Some(row) = rows.next().await? {
                found.push((col_text(&row, 0)?, col_i64(&row, 1)?));
            }
            drop(rows);
            for (key, work_id) in found {
                if let Some((_, domain)) = work_shape(conn, work_id).await? {
                    existing.insert(key, (work_id, domain));
                }
            }
        }
        for (key, _) in &evidence {
            if !existing.contains_key(key)
                && let Some(wid) = key
                    .strip_prefix("work:")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|&id| id > 0)
                && let Some((_, domain)) = work_shape(conn, wid).await?
            {
                existing.insert(key.clone(), (wid, domain));
            }
        }
    }
    let show_keys: Vec<&str> = evidence
        .iter()
        .filter(|(k, ev)| !k.starts_with("movie:") && !ev.any_anime && !existing.contains_key(k))
        .map(|(k, _)| k.as_str())
        .collect();
    let catalog_anime = if show_keys.is_empty() {
        HashSet::new()
    } else {
        catalog_anime_keys(conn, &show_keys).await?
    };

    let mut probes = Vec::new();
    let mut shapes = HashMap::new();
    for (key, ev) in &evidence {
        if existing.contains_key(key) {
            continue;
        }
        let shape = legacy_work_shape(key, ev, catalog_anime.contains(key));
        if let Some((ns, kind, ext)) = seed_alias_target(key, shape.1) {
            probes.push((key.clone(), ns, kind, ext));
        }
        shapes.insert(key.clone(), shape);
    }
    let seeds = if probes.is_empty() {
        HashMap::new()
    } else {
        probe_seed_aliases(conn, &probes).await?
    };

    let mut ids = if shapes.is_empty() {
        None
    } else {
        Some(WorkIdAllocator::load(conn).await?)
    };
    // Seed tuples handed out in this call: a second spelling of the same id
    // (e.g. `movie:tt…` and a bare `tt…` in one batch) only proposes.
    let mut seeded: HashSet<(&'static str, &'static str, String)> = HashSet::new();
    let mut work_rows = Vec::new();
    let mut alias_rows = Vec::new();
    let mut token_rows = Vec::new();
    let mut promotions = Vec::new();
    // A work belongs to at most one legacy title key (also enforced by
    // `idx_entity_aliases_legacy_work`): never adopt one that is taken.
    for (key, ev) in evidence {
        if let Some(&(work_id, domain)) = existing.get(&key) {
            pending.set(key, LegacyWork { work_id, domain });
            continue;
        }
        let (entity_kind, shaped) = shapes[&key];
        let seed = seed_alias_target(&key, shaped);
        // A reserved key (an opt-in section's curated title) is created in
        // its section's domain, never in the domain its evidence suggests.
        let domain = read(&cache.reserved_domains)
            .get(&key)
            .copied()
            .unwrap_or(shaped);
        let is_anilist_key = crate::anilist_raw(&key).is_some();
        let compatible = |kind: EntityKind| match entity_kind {
            EntityKind::Movie => kind == EntityKind::Movie,
            _ if is_anilist_key => matches!(
                kind,
                EntityKind::Series
                    | EntityKind::Cour
                    | EntityKind::Ova
                    | EntityKind::Ona
                    | EntityKind::Special
                    | EntityKind::Short
                    | EntityKind::Movie
            ),
            _ => kind == EntityKind::Series,
        };
        let probe = seeds.get(&key);
        if let Some(&(work_id, kind, existing_domain)) = probe.and_then(|p| p.adopt.as_ref())
            && (compatible(kind)
                // A wrestling premium live event is seeded as a special; its
                // legacy `movie:` key adopts it rather than splitting it.
                || (entity_kind == EntityKind::Movie
                    && kind == EntityKind::Special
                    && existing_domain == WorkDomain::Wrestling))
        {
            if !pending.is_claimed(cache, work_id)
                && !has_projection_receipts(conn, work_id).await?
            {
                alias_rows.push(alias_params(
                    LEGACY_NAMESPACE,
                    LEGACY_ALIAS_KIND,
                    &key,
                    work_id,
                    None,
                    &now,
                ));
                let domain = if domain == WorkDomain::Anime && existing_domain == WorkDomain::Tv {
                    promotions.push(work_id);
                    WorkDomain::Anime
                } else {
                    existing_domain
                };
                pending.set(key, LegacyWork { work_id, domain });
                continue;
            } else if is_anilist_key {
                // Native `al:<id>` already maps to a real confirmed work: record progress against
                // it directly rather than spawning a phantom duplicate legacy work.
                pending.set(
                    key,
                    LegacyWork {
                        work_id,
                        domain: existing_domain,
                    },
                );
                continue;
            }
        }
        let work_id = ids
            .as_mut()
            .expect("an allocator exists whenever a work may be created")
            .next_id();
        // Legacy titles are not validated on write: trim and bound them like
        // native ones, falling back to the key when nothing printable is left.
        let bounded = |t: &str| {
            text::clamp_bytes(t.trim(), MAX_TITLE_BYTES)
                .trim()
                .to_string()
        };
        let title = [bounded(&ev.title), bounded(&key)]
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or_else(|| format!("work {work_id}"));
        let mut record = WorkRecord::new(entity_kind, domain, title);
        record.sort_title = sort_title_for(&record.canonical_title);
        work_rows.push(work_params(Some(work_id), &record, &now)?);
        alias_rows.push(alias_params(
            LEGACY_NAMESPACE,
            LEGACY_ALIAS_KIND,
            &key,
            work_id,
            None,
            &now,
        ));
        if let Some((ns, kind, ext)) = seed {
            // Never compete with an existing mapping of the same id (a curated
            // franchise or cour alias): the seed is only a proposal then.
            let fresh = seeded.insert((ns, kind, ext.clone()));
            let state = if probe.is_some_and(|p| p.mapped) || !fresh {
                AliasState::Proposed
            } else {
                AliasState::Confirmed
            };
            let mut row = alias_params(ns, kind, &ext, work_id, None, &now);
            row[7] = text(state.as_str());
            alias_rows.push(row);
        }
        let mut tokens = Vec::new();
        title_tokens(&normalize_title(&record.canonical_title), &mut tokens);
        token_rows.extend(tokens.into_iter().map(|t| vec![text(t), int(work_id)]));
        pending.set(key, LegacyWork { work_id, domain });
    }
    insert_works_with_ids(conn, work_rows).await?;
    if let Some(ids) = &ids {
        ids.persist(conn).await?;
    }
    // Plain INSERT: legacy keys were checked above, adopted works are
    // untaken, and seed aliases of brand-new works cannot collide, so any
    // conflict is a real fault and aborts the transaction.
    insert_aliases(conn, alias_rows).await?;
    insert_tokens(conn, token_rows).await?;
    for work_id in promotions {
        conn.prepare_cached("UPDATE works SET domain = 'anime', updated_at = ?2 WHERE work_id = ?1 AND domain = 'tv'")
            .await?
            .execute((work_id, now.clone()))
            .await?;
    }
    Ok(())
}

/// `(entity_kind, domain)` of one work, if it exists with known vocabulary.
async fn work_shape(conn: &Connection, work_id: i64) -> Result<Option<(EntityKind, WorkDomain)>> {
    let mut rows = conn
        .prepare_cached("SELECT entity_kind, domain FROM works WHERE work_id = ?1")
        .await?
        .query((work_id,))
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(EntityKind::parse(&col_text(&row, 0)?).zip(WorkDomain::parse(&col_text(&row, 1)?)))
}

/// Hands out never-before-used work ids inside one transaction; call
/// [`Self::persist`] before COMMIT.
pub(super) struct WorkIdAllocator {
    next: i64,
    start: i64,
}

impl WorkIdAllocator {
    pub(super) async fn load(conn: &Connection) -> Result<Self> {
        let mut rows = conn
            .prepare_cached("SELECT next_id FROM work_id_sequence WHERE singleton = 1")
            .await?
            .query(())
            .await?;
        let stored = match rows.next().await? {
            Some(row) => Some(col_i64(&row, 0)?),
            None => None,
        };
        drop(rows);
        // Never below the highest existing id (works inserted by any path).
        let floor = max_work_id(conn).await? + 1;
        let next = stored.unwrap_or(floor).max(floor);
        Ok(Self { next, start: next })
    }

    pub(super) fn next_id(&mut self) -> i64 {
        let id = self.next;
        self.next += 1;
        id
    }

    pub(super) async fn persist(&self, conn: &Connection) -> Result<()> {
        if self.next == self.start {
            return Ok(());
        }
        conn.prepare_cached(
            "INSERT INTO work_id_sequence (singleton, next_id) VALUES (1, ?1) \
             ON CONFLICT (singleton) DO UPDATE SET next_id = excluded.next_id",
        )
        .await?
        .execute((self.next,))
        .await
        .context("failed to advance the work id sequence")?;
        Ok(())
    }
}

/// Does `work_id` hold managed viewer/default receipts at legacy-expressible
/// coordinates? Adopting such a work would hand those native receipts to
/// the legacy projection (which would overwrite or delete them).
async fn has_projection_receipts(conn: &Connection, work_id: i64) -> Result<bool> {
    static SQL: OnceLock<String> = OnceLock::new();
    let sql = cached_shape(&SQL, || {
        format!(
            "SELECT 1 FROM watch_receipts WHERE (viewer_id = 'household' OR viewer_id LIKE 'profile:%' OR viewer_id LIKE 'viewer:%') AND cut = 'default' \
             AND work_id = ?1 AND {PROJECTION_PREDICATE} LIMIT 1"
        )
    });
    let mut rows = conn.prepare_cached(sql).await?.query((work_id,)).await?;
    Ok(rows.next().await?.is_some())
}

async fn max_work_id(conn: &Connection) -> Result<i64> {
    // Turso plans MAX(work_id) as a full scan; the rowid order is O(log n).
    let mut rows = conn
        .prepare_cached("SELECT work_id FROM works ORDER BY work_id DESC LIMIT 1")
        .await?
        .query(())
        .await?;
    match rows.next().await? {
        Some(row) => col_i64(&row, 0),
        None => Ok(0),
    }
}

const WORK_INSERT_COLS: usize = 15;

fn work_params(work_id: Option<i64>, w: &WorkRecord, now: &str) -> Result<Vec<TursoValue>> {
    Ok(vec![
        opt_int(work_id),
        text(w.entity_kind.as_str()),
        text(w.domain.as_str()),
        text(w.canonical_title.clone()),
        text(w.sort_title.clone()),
        opt_int(w.year.map(i64::from)),
        opt_int(w.runtime_mins.map(i64::from)),
        opt_int(w.episode_count.map(i64::from)),
        opt_text(w.original_lang.as_deref()),
        opt_text(w.status.map(WorkStatus::as_str)),
        opt_text(w.poster_url.as_deref()),
        opt_text(w.backdrop_url.as_deref()),
        opt_text(w.overview.as_deref()),
        text(serde_json::to_string(&w.metadata).context("failed to encode work metadata")?),
        text(now),
    ])
}

async fn insert_works_with_ids(conn: &Connection, rows: Vec<Vec<TursoValue>>) -> Result<()> {
    static SINGLE: OnceLock<String> = OnceLock::new();
    static MULTI: OnceLock<String> = OnceLock::new();
    let build = |n| {
        format!(
            "INSERT INTO works ({WORK_COLS}) VALUES {}",
            values_clause(n, WORK_INSERT_COLS)
        )
    };
    let single = cached_shape(&SINGLE, || build(1));
    let multi = cached_shape(&MULTI, || build(CHUNK));
    execute_rows(conn, single, multi, WORK_INSERT_COLS, rows)
        .await
        .context("failed to insert works")?;
    Ok(())
}

const ALIAS_INSERT_COLS: usize = 9;

fn alias_params(
    namespace: &str,
    kind: &str,
    external_id: &str,
    work_id: i64,
    span: Option<&AliasSpan>,
    now: &str,
) -> Vec<TursoValue> {
    vec![
        text(namespace),
        text(kind),
        text(external_id),
        int(work_id),
        opt_text(span.map(span_json).as_deref()),
        real(1.0),
        text(SEED_PROVENANCE),
        text(AliasState::Confirmed.as_str()),
        text(now),
    ]
}

async fn insert_aliases(conn: &Connection, rows: Vec<Vec<TursoValue>>) -> Result<()> {
    static SINGLE: OnceLock<String> = OnceLock::new();
    static MULTI: OnceLock<String> = OnceLock::new();
    let build = |n| {
        format!(
            "INSERT INTO entity_aliases (namespace, entity_kind, external_id, work_id, span_json, confidence, \
             provenance, state, updated_at) VALUES {}",
            values_clause(n, ALIAS_INSERT_COLS)
        )
    };
    let single = cached_shape(&SINGLE, || build(1));
    let multi = cached_shape(&MULTI, || build(CHUNK));
    execute_rows(conn, single, multi, ALIAS_INSERT_COLS, rows)
        .await
        .context("failed to insert aliases")?;
    Ok(())
}

async fn insert_tokens(conn: &Connection, rows: Vec<Vec<TursoValue>>) -> Result<()> {
    static SINGLE: OnceLock<String> = OnceLock::new();
    static MULTI: OnceLock<String> = OnceLock::new();
    let build = |n| {
        format!(
            "INSERT OR IGNORE INTO work_title_tokens (token, work_id) VALUES {}",
            values_clause(n, 2)
        )
    };
    let single = cached_shape(&SINGLE, || build(1));
    let multi = cached_shape(&MULTI, || build(CHUNK));
    execute_rows(conn, single, multi, 2, rows)
        .await
        .context("failed to insert title tokens")?;
    Ok(())
}

fn span_json(span: &AliasSpan) -> String {
    serde_json::to_string(span).expect("AliasSpan always serializes")
}

/// Catalog writes may reveal that a tv-domain legacy work is anime.
/// Returns the index changes to publish after COMMIT.
pub(crate) async fn promote_catalog_domains(
    conn: &Connection,
    cache: &DbCache,
    items: &[MediaItem],
) -> Result<PendingIndex> {
    let mut pending = PendingIndex::default();
    for item in items {
        if item.kind == MediaKind::Movie || !item_is_anime(item) {
            continue;
        }
        let key = canonical_history_key(&item.id);
        if let Some(work) = pending.lookup(cache, &key)
            && work.domain == WorkDomain::Tv
        {
            promote_to_anime(conn, &mut pending, &key, work).await?;
        }
    }
    Ok(pending)
}

/// Could a catalog write of `items` promote a legacy work? True when a
/// non-movie item belongs to a tv-domain legacy title — whether it is anime
/// is decided from the *merged* item inside the write transaction (a sparse
/// incoming item can still merge into an anime one). Memory only.
pub(crate) fn catalog_may_promote(cache: &DbCache, items: &[MediaItem]) -> bool {
    let index = read(&cache.works);
    if index.len() == 0 {
        return false;
    }
    items.iter().any(|item| {
        item.kind != MediaKind::Movie
            && index
                .get(&canonical_history_key(&item.id))
                .is_some_and(|w| w.domain == WorkDomain::Tv)
    })
}

/// Can a legacy write of `progress` change anything? Mirrors the SQL of
/// `upsert_watch_progress_conn` against the authoritative progress cache
/// (comparing instants, not text), so proven no-ops and stale writes skip
/// the database entirely and never reach a half-applied dual write.
pub(crate) fn predicts_change(cache: &DbCache, progress: &WatchProgress) -> bool {
    let map = read(&cache.progress);
    let Some(stored) = map.get(&progress.media_id).and_then(|rows| {
        rows.iter()
            .find(|r| r.season == progress.season && r.episode == progress.episode)
    }) else {
        return true;
    };
    stored.last_played <= progress.last_played
        && (stored.kind != progress.kind
            || stored.title != progress.title
            || stored.position_secs != progress.position_secs
            || stored.duration_secs != progress.duration_secs
            || stored.percent != progress.percent
            || stored.watched != progress.watched
            || stored.last_played != progress.last_played)
}

// ---------------------------------------------------------------------------
// Open-time reconcile (backfill + self-healing)
// ---------------------------------------------------------------------------

/// Outcome counters of one reconcile pass (for logs and tests).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileReport {
    pub works_created: usize,
    pub receipts_written: usize,
    pub receipts_deleted: usize,
    pub domains_promoted: usize,
}

impl ReconcileReport {
    pub fn is_clean(&self) -> bool {
        *self == Self::default()
    }
}

impl VelvetDb {
    /// Load the legacy index and repair the projection so `watch_receipts`
    /// mirrors `watch_progress` exactly (see the module docs). Runs on every
    /// open; a consistent database costs two narrow scans and no writes.
    pub(crate) async fn reconcile_works(&self) -> Result<ReconcileReport> {
        let conn = self.lock_write_conn().await?;
        // Tokens first: everything reconcile writes then uses the current
        // tokenizer, and a crash between the two can never leave stale
        // tokens under a current version stamp.
        ensure_tokenizer_version(&conn).await?;
        let index = load_index(&conn).await?;
        *write(&self.cache.works) = index;
        // Every profile shares the works index. Visit Everyone first, then
        // stable ids in order so any newly discovered aliases are deterministic.
        let mut viewers: Vec<_> = read(&self.cache.progress)
            .viewers()
            .filter(|id| id.as_str() != crate::HOUSEHOLD_VIEWER)
            .cloned()
            .collect();
        viewers.sort_unstable();
        let mut report = ReconcileReport::default();
        for id in std::iter::once(crate::HOUSEHOLD_VIEWER.to_owned()).chain(viewers) {
            let pass = crate::viewer::scope(id, reconcile_conn(&conn, &self.cache)).await?;
            report.works_created += pass.works_created;
            report.receipts_written += pass.receipts_written;
            report.receipts_deleted += pass.receipts_deleted;
            report.domains_promoted += pass.domains_promoted;
        }
        Ok(report)
    }
}

/// Give a work whose canonical title is blank (Unicode-whitespace only;
/// only ever written by earlier builds) a printable one — its legacy title
/// key, else `work <id>`. Runs inside the tokenizer rebuild transaction,
/// which visits every work and is forced by a version bump.
async fn repair_blank_title(conn: &Connection, work_id: i64) -> Result<()> {
    let mut rows = conn
        .query(
            "SELECT canonical_title FROM works WHERE work_id = ?1",
            (work_id,),
        )
        .await?;
    let blank = match rows.next().await? {
        Some(row) => col_text(&row, 0)?.trim().is_empty(),
        None => false,
    };
    drop(rows);
    if !blank {
        return Ok(());
    }
    let mut rows = conn
        .query(
            "SELECT external_id FROM entity_aliases WHERE namespace = 'legacy' AND work_id = ?1",
            (work_id,),
        )
        .await?;
    let key = match rows.next().await? {
        Some(row) => Some(col_text(&row, 0)?),
        None => None,
    };
    drop(rows);
    let title = key
        .map(|k| {
            text::clamp_bytes(k.trim(), MAX_TITLE_BYTES)
                .trim()
                .to_string()
        })
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| format!("work {work_id}"));
    conn.execute(
        "UPDATE works SET canonical_title = ?2, sort_title = ?3, updated_at = ?4 WHERE work_id = ?1",
        (work_id, title.clone(), sort_title_for(&title), now_ts()),
    )
    .await?;
    tracing::warn!(work_id, %title, "repaired a blank canonical title");
    Ok(())
}

/// Version of `text::title_tokens` / `normalize_title`. Bump it whenever
/// tokenization changes: the next open rebuilds every work's tokens.
pub(crate) const TOKENIZER_VERSION: &str = "6";
const TOKENIZER_KEY: &str = "works.tokenizer_version";

/// Make the stored tokenizer version current, rebuilding every work's
/// title tokens (one transaction) whenever it differs — including when it
/// is absent from a database that already has works (an interrupted
/// earlier upgrade). Only a database without works is simply stamped.
async fn ensure_tokenizer_version(conn: &Connection) -> Result<()> {
    let mut rows = conn
        .query(
            "SELECT value FROM brain_kv WHERE key = ?1",
            (TOKENIZER_KEY,),
        )
        .await?;
    let stored = match rows.next().await? {
        Some(row) => col_opt_text(&row, 0)?,
        None => None,
    };
    drop(rows);
    if stored.as_deref() == Some(TOKENIZER_VERSION) {
        return Ok(());
    }
    conn.execute("BEGIN IMMEDIATE", ())
        .await
        .context("failed to begin tokenizer upgrade")?;
    let result: Result<()> = async {
        let mut ids = Vec::new();
        {
            let mut rows = conn.query("SELECT work_id FROM works ORDER BY work_id", ()).await?;
            while let Some(row) = rows.next().await? {
                ids.push(col_i64(&row, 0)?);
            }
            drop(rows);
        }
        if !ids.is_empty() {
            tracing::info!(works = ids.len(), from = ?stored, to = TOKENIZER_VERSION, "rebuilding title search tokens");
            for id in ids {
                repair_blank_title(conn, id).await?;
                api::renormalize_titles(conn, id).await?;
                api::reindex_tokens(conn, id).await?;
            }
        }
        conn.execute(
            "INSERT INTO brain_kv (key, value, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            (TOKENIZER_KEY, TOKENIZER_VERSION, now_ts()),
        )
        .await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => commit_or_rollback(conn, "failed to commit tokenizer upgrade").await,
        Err(err) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(err)
        }
    }
}

/// A legacy title key found by reconcile without a work: its evidence and
/// the projection to write once the work exists.
type NewLegacyWork = (String, KeyEvidence, Vec<(UnitCoord, Projected)>);

pub(crate) async fn reconcile_conn(conn: &Connection, cache: &DbCache) -> Result<ReconcileReport> {
    let mut report = ReconcileReport::default();
    let actual = scan_projection(conn, cache).await?;

    // Diff against the expected projection (winner per coordinate, tombstones
    // honored) by reference, under the cache guards and without awaiting.
    let mut upserts: Vec<Vec<TursoValue>> = Vec::new();
    let mut deletes: Vec<(i64, UnitCoord)> = Vec::new();
    let mut promotions: Vec<(String, LegacyWork)> = Vec::new();
    let mut to_create: Vec<NewLegacyWork> = Vec::new();
    {
        let progress = read(&cache.progress);
        let tombstones = read(&cache.tombstones);
        let index = read(&cache.works);
        let mut expected: HashMap<String, (HashMap<UnitCoord, &WatchProgress>, bool)> =
            HashMap::new();
        for row in progress.values().flatten() {
            let key = canonical_history_key(&row.media_id);
            if tombstones.get(&key).is_some_and(|&t| row.last_played <= t) {
                continue;
            }
            let (coords, anime) = expected.entry(key).or_default();
            *anime |= row_is_anime(row);
            let coord = UnitCoord::from_legacy(row.season, row.episode);
            match coords.get(&coord) {
                Some(current) if !beats(row, current) => {}
                _ => {
                    coords.insert(coord, row);
                }
            }
        }
        let mut actual = actual;
        let mut by_work: HashMap<i64, HashMap<UnitCoord, &WatchProgress>> = HashMap::new();
        for (key, (coords, anime)) in &expected {
            let Some(work) = index.get(key) else {
                let newest = coords
                    .values()
                    .copied()
                    .fold(None::<&WatchProgress>, |acc, r| match acc {
                        Some(a) if !beats(r, a) => Some(a),
                        _ => Some(r),
                    });
                let ev = KeyEvidence {
                    title: newest.map_or_else(|| key.clone(), |r| r.title.clone()),
                    newest_kind: newest.map_or(MediaKind::Series, |r| r.kind),
                    any_anime: *anime,
                };
                let rows = coords
                    .iter()
                    .map(|(c, r)| (*c, Projected::of(r, cache.timer_stopped(r))))
                    .collect();
                to_create.push((key.clone(), ev, rows));
                continue;
            };
            if work.domain == WorkDomain::Tv && *anime {
                promotions.push((key.clone(), work));
            }
            let merged = by_work.entry(work.work_id).or_default();
            for (&coord, &row) in coords {
                if merged.get(&coord).is_none_or(|cur| beats(row, cur)) {
                    merged.insert(coord, row);
                }
            }
        }
        for (work_id, coords) in by_work {
            let have = actual.remove(&work_id).unwrap_or_default();
            for (coord, row) in &coords {
                let want = Projected::of(row, cache.timer_stopped(row));
                if have.get(coord).is_none_or(|got| !got.same_as(&want)) {
                    upserts.push(projection_params(work_id, *coord, &want));
                }
            }
            deletes.extend(
                have.into_keys()
                    .filter(|c| !coords.contains_key(c))
                    .map(|c| (work_id, c)),
            );
        }
        // Legacy works without surviving legacy rows: their projection is empty.
        for (work_id, have) in actual {
            deletes.extend(have.into_keys().map(|c| (work_id, c)));
        }
    }
    if to_create.is_empty() && upserts.is_empty() && deletes.is_empty() && promotions.is_empty() {
        return Ok(report);
    }

    let mut pending = PendingIndex::default();
    conn.execute("BEGIN IMMEDIATE", ())
        .await
        .context("failed to begin works reconcile")?;
    let result: Result<()> = async {
        for (key, work) in &promotions {
            promote_to_anime(conn, &mut pending, key, *work).await?;
        }
        report.domains_promoted = promotions.len();
        if !to_create.is_empty() {
            let (evidence, rows): (Vec<_>, Vec<_>) = to_create
                .into_iter()
                .map(|(key, ev, rows)| ((key.clone(), ev), (key, rows)))
                .unzip();
            create_legacy_works(conn, cache, &mut pending, evidence).await?;
            for (key, rows) in rows {
                let work = pending
                    .get(&key)
                    .ok_or_else(|| anyhow!("reconcile lost the work of {key}"))?;
                report.works_created += 1;
                upserts.extend(
                    rows.iter()
                        .map(|(coord, p)| projection_params(work.work_id, *coord, p)),
                );
            }
        }
        for (work_id, coord) in &deletes {
            delete_projected(conn, *work_id, *coord).await?;
        }
        report.receipts_deleted = deletes.len();
        report.receipts_written = upserts.len();
        upsert_projected(conn, upserts).await
    }
    .await;
    match result {
        Ok(()) => {
            commit_or_rollback(conn, "failed to commit works reconcile").await?;
            pending.publish(cache);
            tracing::info!(?report, "reconciled watch receipts with watch progress");
            Ok(report)
        }
        Err(err) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(err)
        }
    }
}

/// Every projected receipt of every legacy-backed work, by work and coordinate.
async fn scan_projection(
    conn: &Connection,
    cache: &DbCache,
) -> Result<HashMap<i64, HashMap<UnitCoord, Projected>>> {
    let legacy_works: HashSet<i64> = read(&cache.works).key_by_work.keys().copied().collect();
    let mut actual: HashMap<i64, HashMap<UnitCoord, Projected>> =
        HashMap::with_capacity(legacy_works.len());
    if legacy_works.is_empty() {
        return Ok(actual);
    }
    let mut rows = conn
        .prepare_cached(
            "SELECT work_id, unit_kind, season_num, unit_start, unit_end, position_secs, duration_secs, percent, \
             watched, last_played, source_print, timer_stopped FROM watch_receipts WHERE viewer_id = ?1 AND cut = 'default'",
        )
        .await?
        .query((crate::viewer::current(),))
        .await
        .context("failed to scan projected receipts")?;
    while let Some(row) = rows.next().await? {
        let work_id = col_i64(&row, 0)?;
        if !legacy_works.contains(&work_id) {
            continue; // native work: never projected
        }
        let Some(unit_kind) = UnitKind::parse(&col_text(&row, 1)?) else {
            continue;
        };
        let coord = UnitCoord {
            unit_kind,
            season_num: col_i64(&row, 2)?,
            unit_start: col_i64(&row, 3)?,
            unit_end: col_i64(&row, 4)?,
        };
        if coord.to_legacy().is_none() {
            continue; // merged range or recap: native
        }
        let mut projected = Projected {
            position_secs: col_f64(&row, 5)?,
            duration_secs: col_f64(&row, 6)?,
            percent: col_f64(&row, 7)?,
            watched: col_i64(&row, 8)? != 0,
            timer_stopped: col_i64(&row, 11)? != 0,
            last_played: parse_timestamp(&col_text(&row, 9)?),
        };
        if col_opt_text(&row, 10)?.is_some() {
            // A projected receipt never carries provenance: force a rewrite.
            projected.position_secs = f64::NAN;
        }
        actual.entry(work_id).or_default().insert(coord, projected);
    }
    Ok(actual)
}

// ---------------------------------------------------------------------------
// Public result types
// ---------------------------------------------------------------------------

/// An episode position in an external namespace's own numbering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EpisodeHint {
    pub season: Option<u16>,
    pub episode: Option<u32>,
}

impl EpisodeHint {
    pub fn new(season: Option<u16>, episode: Option<u32>) -> Self {
        Self { season, episode }
    }
}

/// One media item to map onto a canonical work (adapter sync / local scan).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityQuery {
    /// Alias entity kind: `movie` or `tv`.
    pub entity: &'static str,
    /// Work domain for exact-title recall: `movie`, `tv` or `anime`.
    pub domain: &'static str,
    pub tmdb: Option<i64>,
    pub imdb: Option<String>,
    /// Consulted only when TMDb/IMDb resolve nothing (adapters only).
    pub tvdb: Option<i64>,
    pub title: String,
    pub year: Option<i64>,
    pub hint: Option<EpisodeHint>,
}

/// Outcome of [`IdentityQuery`]: the canonical work plus external ids filled
/// from unambiguous confirmed aliases. `conflict` means TMDb and IMDb named
/// different works: the item is quarantined (no work, no ids).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityMatch {
    pub work_id: Option<i64>,
    pub tmdb: Option<i64>,
    pub imdb: Option<String>,
    pub conflict: bool,
}

impl IdentityMatch {
    pub fn matched(&self) -> bool {
        self.work_id.is_some() || self.tmdb.is_some() || self.imdb.is_some()
    }
}

/// A resolved external id.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedWork {
    pub work_id: i64,
    /// The alias that decided the resolution.
    pub alias: EntityAlias,
    /// The hinted episode translated into the work's own numbering when the
    /// alias carries a span start (TMDb S1E30 in span 25..=47 → 6).
    pub relative_unit: Option<u32>,
}

/// Outcome of resolving an external id.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    Resolved(ResolvedWork),
    /// Equally supported aliases point at different works; never guessed.
    Ambiguous(Vec<EntityAlias>),
    Unknown,
}

impl Resolution {
    pub fn work_id(&self) -> Option<i64> {
        match self {
            Self::Resolved(r) => Some(r.work_id),
            _ => None,
        }
    }
}

/// How a search hit matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchTier {
    /// A title equals the query.
    Exact,
    /// A title starts with the query.
    Prefix,
    /// Every query word prefixes some title word.
    Words,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkSearchHit {
    pub work: WorkRecord,
    pub matched_title: String,
    /// `None` when the canonical title matched.
    pub title_kind: Option<TitleKind>,
    pub tier: MatchTier,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineEntry {
    pub work: WorkRecord,
    /// Franchise order from the `part_of_franchise` edge, if any.
    pub ordinal: Option<i64>,
}

/// Ordered watch spine of a franchise (or of a work's sequel chain).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FranchiseSpine {
    pub franchise: Option<WorkRecord>,
    pub entries: Vec<SpineEntry>,
    /// A sequel/prequel cycle was found and broken deterministically.
    pub cycle_broken: bool,
    /// Traversal stopped at [`MAX_SPINE_WORKS`].
    pub truncated: bool,
}

/// Which unit counts as "next".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NextUnitPolicy {
    /// The first unwatched unit after the furthest watched one (catch-up;
    /// skipped units behind the frontier stay skipped, like Continue Watching).
    #[default]
    Frontier,
    /// The first unwatched unit in spine order (screening plans).
    FirstIncomplete,
}

/// Where to resume a partially watched unit. A merged receipt (`1..=2`)
/// reports its whole range: its position is within the merged file.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumePoint {
    pub position_secs: f64,
    pub duration_secs: Option<f64>,
    pub percent: f32,
    pub unit_start: Option<u32>,
    pub unit_end: Option<u32>,
    pub cut: WatchCut,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NextUnit {
    pub work: WorkRecord,
    pub unit_kind: UnitKind,
    pub season: Option<u16>,
    pub unit: Option<u32>,
    pub resume: Option<ResumePoint>,
    /// Guessed from receipts because the work's per-season episode counts
    /// are unknown (seasonal `series` works); verify against metadata.
    pub speculative: bool,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_vocab(field: &str, value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 32
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'),
        "{field} must be 1-32 chars of [a-z0-9_-], got {value:?}"
    );
    Ok(())
}

/// Longest title stored (canonical or alternative), in bytes. Whole-title
/// search tokens index complete titles, so this bounds the token size.
pub(crate) const MAX_TITLE_BYTES: usize = 1024;

/// Applied when a canonical title is written (create, or an update that
/// changes it); existing longer titles stay editable otherwise.
fn validate_title_length(title: &str) -> Result<()> {
    ensure!(
        title.len() <= MAX_TITLE_BYTES,
        "canonical_title must be at most {MAX_TITLE_BYTES} bytes"
    );
    Ok(())
}

fn validate_work(w: &WorkRecord) -> Result<()> {
    ensure!(
        !w.canonical_title.trim().is_empty(),
        "canonical_title must not be blank"
    );

    ensure!(w.metadata.is_object(), "metadata must be a JSON object");
    if let Some(lang) = &w.original_lang {
        ensure!(
            !lang.is_empty()
                && lang.len() <= 35
                && lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "original_lang must be a BCP-47 tag"
        );
    }
    Ok(())
}

fn validate_span(span: &AliasSpan) -> Result<()> {
    if let (Some(start), Some(end)) = (span.ep_start, span.ep_end) {
        ensure!(
            start <= end,
            "alias span ep_start {start} is after ep_end {end}"
        );
    }
    ensure!(
        span.work_ep_start.is_none() || span.ep_start.is_some(),
        "alias span work_ep_start needs ep_start"
    );
    Ok(())
}

fn validate_receipt(r: &WatchReceipt) -> Result<()> {
    ensure!(
        !r.viewer_id.trim().is_empty() && r.viewer_id.len() <= 128,
        "viewer_id must be 1-128 chars"
    );
    ensure!(r.work_id > 0, "work_id must be positive");
    ensure!(
        r.position_secs.is_finite() && r.position_secs >= 0.0,
        "position_secs must be finite and >= 0"
    );
    if let Some(d) = r.duration_secs {
        ensure!(
            d.is_finite() && d >= 0.0,
            "duration_secs must be finite and >= 0"
        );
    }
    ensure!(
        r.percent.is_finite() && (0.0..=100.0).contains(&r.percent),
        "percent must be within 0..=100"
    );
    match (r.unit_kind, r.unit_start, r.unit_end) {
        (UnitKind::Film, None, None) => {}
        (UnitKind::Film, _, _) => bail!("film receipts cover the whole work (no unit range)"),
        (_, Some(start), Some(end)) => {
            ensure!(start <= end, "unit_start {start} is after unit_end {end}")
        }
        (kind, _, _) => bail!("{kind} receipts need unit_start and unit_end"),
    }
    Ok(())
}

/// Parse a decimal work id endpoint.
fn work_id_of(id: &str) -> Result<i64> {
    let parsed: i64 = id
        .trim()
        .parse()
        .with_context(|| format!("work endpoint {id:?} is not a work id"))?;
    ensure!(parsed > 0, "work endpoint {id:?} is not a positive work id");
    Ok(parsed)
}

/// Endpoint kinds each edge kind accepts.
fn edge_endpoints(kind: EdgeKind) -> (&'static [EdgeNodeKind], &'static [EdgeNodeKind]) {
    use EdgeNodeKind::*;
    const WORK: &[EdgeNodeKind] = &[Work];
    const CREDIT: &[EdgeNodeKind] = &[Person, Studio];
    const PERSON: &[EdgeNodeKind] = &[Person];
    const COLLECTION: &[EdgeNodeKind] = &[Collection];
    let _ = (Work, Person, Studio, Collection);
    match kind {
        EdgeKind::PartOfFranchise
        | EdgeKind::SequelTo
        | EdgeKind::PrequelTo
        | EdgeKind::SideStoryOf
        | EdgeKind::SpinOffOf
        | EdgeKind::AlternativeOf
        | EdgeKind::SummaryOf
        | EdgeKind::CompilationOf => (WORK, WORK),
        EdgeKind::DirectedBy
        | EdgeKind::CreatedBy
        | EdgeKind::ShotBy
        | EdgeKind::WrittenBy
        | EdgeKind::ScoredBy
        | EdgeKind::ProducedBy
        | EdgeKind::DistributedBy => (WORK, CREDIT),
        EdgeKind::ActedIn => (PERSON, WORK),
        EdgeKind::InCollection => (WORK, COLLECTION),
        // Computed on read ("More like this"); no endpoint accepts it, so
        // it can never be persisted.
        EdgeKind::SimilarTo => (&[], &[]),
    }
}

// ---------------------------------------------------------------------------
// Row decoding
// ---------------------------------------------------------------------------

fn decode_work(row: &crate::sqlite::Row) -> Result<Option<WorkRecord>> {
    let work_id = col_i64(row, 0)?;
    let (Some(entity_kind), Some(domain)) = (
        EntityKind::parse(&col_text(row, 1)?),
        WorkDomain::parse(&col_text(row, 2)?),
    ) else {
        tracing::warn!(work_id, "skipping work with an unknown kind or domain");
        return Ok(None);
    };
    let narrow = |v: Option<i64>| v.and_then(|v| u16::try_from(v).ok());
    let metadata = col_text(row, 13)?;
    Ok(Some(WorkRecord {
        work_id,
        entity_kind,
        domain,
        canonical_title: col_text(row, 3)?,
        sort_title: col_text(row, 4)?,
        year: narrow(col_opt_i64(row, 5)?),
        runtime_mins: narrow(col_opt_i64(row, 6)?),
        episode_count: col_opt_i64(row, 7)?.and_then(|v| u32::try_from(v).ok()),
        original_lang: col_opt_text(row, 8)?,
        status: col_opt_text(row, 9)?.and_then(|s| WorkStatus::parse(&s)),
        poster_url: col_opt_text(row, 10)?,
        backdrop_url: col_opt_text(row, 11)?,
        overview: col_opt_text(row, 12)?,
        metadata: serde_json::from_str(&metadata).unwrap_or_else(|_| serde_json::json!({})),
        updated_at: parse_timestamp(&col_text(row, 14)?),
    }))
}

fn decode_alias(row: &crate::sqlite::Row) -> Result<Option<EntityAlias>> {
    let Some(state) = AliasState::parse(&col_text(row, 8)?) else {
        tracing::warn!("skipping alias with an unknown state");
        return Ok(None);
    };
    let span = match col_opt_text(row, 5)? {
        Some(raw) => match serde_json::from_str::<AliasSpan>(&raw) {
            Ok(span) if !span.is_empty() => Some(span),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(error = %err, "skipping alias with a malformed span");
                return Ok(None);
            }
        },
        None => None,
    };
    Ok(Some(EntityAlias {
        alias_id: col_i64(row, 0)?,
        namespace: col_text(row, 1)?,
        entity_kind: col_text(row, 2)?,
        external_id: col_text(row, 3)?,
        work_id: col_i64(row, 4)?,
        span,
        confidence: col_f64(row, 6)?,
        provenance: col_text(row, 7)?,
        state,
        updated_at: parse_timestamp(&col_text(row, 9)?),
    }))
}

fn decode_edge(row: &crate::sqlite::Row) -> Result<Option<EntityEdge>> {
    let (Some(src_kind), Some(edge_kind), Some(dst_kind)) = (
        EdgeNodeKind::parse(&col_text(row, 0)?),
        EdgeKind::parse(&col_text(row, 2)?),
        EdgeNodeKind::parse(&col_text(row, 3)?),
    ) else {
        tracing::warn!("skipping edge with an unknown kind");
        return Ok(None);
    };
    Ok(Some(EntityEdge {
        src_kind,
        src_id: col_text(row, 1)?,
        edge_kind,
        dst_kind,
        dst_id: col_text(row, 4)?,
        ordinal: col_opt_i64(row, 5)?,
        weight: col_f64(row, 6)?,
        metadata: serde_json::from_str(&col_text(row, 7)?)
            .unwrap_or_else(|_| serde_json::json!({})),
    }))
}

/// Decode a receipt; `watched` is normalized against `domain`.
fn decode_receipt(row: &crate::sqlite::Row, domain: WorkDomain) -> Result<Option<WatchReceipt>> {
    let (Some(unit_kind), Some(cut)) = (
        UnitKind::parse(&col_text(row, 2)?),
        WatchCut::parse(&col_text(row, 6)?),
    ) else {
        tracing::warn!("skipping receipt with an unknown unit kind or cut");
        return Ok(None);
    };
    let opt_u16 = |v: i64| (v >= 0).then(|| u16::try_from(v).ok()).flatten();
    let opt_u32 = |v: i64| (v >= 0).then(|| u32::try_from(v).ok()).flatten();
    let percent = col_f64(row, 9)? as f32;
    let duration = col_f64(row, 8)?;
    Ok(Some(WatchReceipt {
        viewer_id: col_text(row, 0)?,
        work_id: col_i64(row, 1)?,
        unit_kind,
        season: opt_u16(col_i64(row, 3)?),
        unit_start: opt_u32(col_i64(row, 4)?),
        unit_end: opt_u32(col_i64(row, 5)?),
        cut,
        position_secs: col_f64(row, 7)?,
        duration_secs: decode_duration(duration),
        percent,
        watched: col_i64(row, 13)? == 0 && domain.is_watched(col_i64(row, 10)? != 0, percent),
        source_print: col_opt_text(row, 11)?,
        last_played: parse_timestamp(&col_text(row, 12)?),
    }))
}

// ---------------------------------------------------------------------------
// Pure algorithms
// ---------------------------------------------------------------------------

/// Rank key of an alias candidate (lower wins): state, user decisions
/// before automated ones, coverage tier, confidence, narrower span, id.
type AliasRank = (u8, u8, u8, Reverse<OrderedF64>, u64, i64);

fn alias_rank(a: &EntityAlias, hint: Option<EpisodeHint>) -> AliasRank {
    let user_first = u8::from(a.provenance != USER_PROVENANCE);
    // With a hint, a covering span (non-covering ones are filtered out) is
    // more specific evidence than a whole-entity alias; without one, the
    // whole-entity alias is the honest answer.
    let tier = match (a.span.is_some(), hint.is_some()) {
        (true, true) | (false, false) => 0,
        (false, true) | (true, false) => 1,
    };
    let width = a.span.map_or(u64::MAX, |s| match (s.ep_start, s.ep_end) {
        (Some(start), Some(end)) => u64::from(end.saturating_sub(start)),
        _ => u64::MAX - 1,
    });
    (
        a.state.precedence(),
        user_first,
        tier,
        Reverse(OrderedF64(a.confidence)),
        width,
        a.alias_id,
    )
}

/// Total order for finite confidences (NaN sorts lowest).
#[derive(Debug, Clone, Copy, PartialEq)]
struct OrderedF64(f64);

impl Eq for OrderedF64 {}

impl PartialOrd for OrderedF64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Choose among the aliases of one external id. Spans that miss the hint
/// are excluded. Equally supported aliases (same state, provenance class,
/// tier, and confidence) of different works are ambiguous, as are several
/// spanned-only works without a hint: Velvet never guesses an identity.
pub fn choose_alias(mut candidates: Vec<EntityAlias>, hint: Option<EpisodeHint>) -> Resolution {
    // An empty hint (no season, no episode) carries no information: it must
    // resolve exactly like no hint at all.
    let hint = hint.filter(|h| h.season.is_some() || h.episode.is_some());
    if let Some(h) = hint {
        candidates.retain(|a| a.span.is_none_or(|s| s.covers(h.season, h.episode)));
    }
    if candidates.is_empty() {
        return Resolution::Unknown;
    }
    candidates.sort_by_key(|a| alias_rank(a, hint));
    let support = |a: &EntityAlias| {
        let (state, user, tier, confidence, _, _) = alias_rank(a, hint);
        (state, user, tier, confidence)
    };
    let best = candidates[0].clone();
    let best_support = support(&best);
    let spanned_only_without_hint = hint.is_none() && best.span.is_some();
    let contested: Vec<EntityAlias> = if spanned_only_without_hint {
        // Several equally trusted spans (cours) and no episode: no guess.
        // Weaker whole-entity aliases never make a lone span ambiguous.
        candidates
            .iter()
            .filter(|a| a.span.is_some() && a.state == best.state)
            .cloned()
            .collect()
    } else {
        candidates
            .iter()
            .filter(|a| support(a) == best_support)
            .cloned()
            .collect()
    };
    if contested.iter().any(|a| a.work_id != best.work_id) {
        return Resolution::Ambiguous(contested);
    }
    let relative_unit = match (hint.and_then(|h| h.episode), best.span) {
        (Some(ep), Some(span)) => span.relative_episode(ep),
        _ => None,
    };
    Resolution::Resolved(ResolvedWork {
        work_id: best.work_id,
        alias: best,
        relative_unit,
    })
}

/// Priority of a spine node (lower first).
type SpinePriority = (i64, u16, i64);

/// Order `nodes` so every `before → after` edge is respected where possible.
/// Strongly connected components (cycles) are condensed: the condensation
/// is ordered by Kahn's algorithm with each component's best priority, and
/// a cycle's members are emitted together by priority. Deterministic,
/// O((V + E) log V). Returns the order and whether any cycle was broken.
pub(crate) fn order_spine(
    nodes: &[(i64, SpinePriority)],
    edges: &[(i64, i64)],
) -> (Vec<i64>, bool) {
    let index: HashMap<i64, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (*id, i))
        .collect();
    let n = nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut self_loop = false;
    for &(before, after) in edges {
        if let (Some(&a), Some(&b)) = (index.get(&before), index.get(&after)) {
            if a == b {
                self_loop = true;
            } else {
                adj[a].push(b);
            }
        }
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }
    let comp = tarjan_scc(&adj);
    let comp_count = comp.iter().copied().max().map_or(0, |m| m + 1);
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); comp_count];
    for (node, &c) in comp.iter().enumerate() {
        members[c].push(node);
    }
    let mut cycle_broken = self_loop;
    for m in &mut members {
        cycle_broken |= m.len() > 1;
        m.sort_by_key(|&i| (nodes[i].1, nodes[i].0));
    }
    let comp_prio: Vec<(SpinePriority, i64)> = members
        .iter()
        .map(|m| (nodes[m[0]].1, nodes[m[0]].0))
        .collect();
    let mut comp_adj: Vec<HashSet<usize>> = vec![HashSet::new(); comp_count];
    let mut indegree = vec![0usize; comp_count];
    for (a, list) in adj.iter().enumerate() {
        for &b in list {
            let (ca, cb) = (comp[a], comp[b]);
            if ca != cb && comp_adj[ca].insert(cb) {
                indegree[cb] += 1;
            }
        }
    }
    let mut heap: BinaryHeap<Reverse<((SpinePriority, i64), usize)>> = (0..comp_count)
        .filter(|&c| indegree[c] == 0)
        .map(|c| Reverse((comp_prio[c], c)))
        .collect();
    let mut order = Vec::with_capacity(n);
    while let Some(Reverse((_, c))) = heap.pop() {
        order.extend(members[c].iter().map(|&i| nodes[i].0));
        let mut next: Vec<usize> = comp_adj[c].iter().copied().collect();
        next.sort_unstable();
        for d in next {
            indegree[d] -= 1;
            if indegree[d] == 0 {
                heap.push(Reverse((comp_prio[d], d)));
            }
        }
    }
    (order, cycle_broken)
}

/// Iterative Tarjan SCC: component id per node.
fn tarjan_scc(adj: &[Vec<usize>]) -> Vec<usize> {
    let n = adj.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut comp = vec![usize::MAX; n];
    let mut next_index = 0;
    let mut next_comp = 0;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        while let Some(&mut (v, ref mut child)) = work.last_mut() {
            if *child == 0 && index[v] == usize::MAX {
                index[v] = next_index;
                low[v] = next_index;
                next_index += 1;
                stack.push(v);
                on_stack[v] = true;
            }
            if *child < adj[v].len() {
                let w = adj[v][*child];
                *child += 1;
                if index[w] == usize::MAX {
                    work.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    comp[w] = next_comp;
                    if w == v {
                        break;
                    }
                }
                next_comp += 1;
            }
        }
    }
    comp
}
