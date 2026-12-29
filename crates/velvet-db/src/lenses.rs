//! Foundation 3B Part C: Declarative Lenses over the Foundation 1 works graph.
//!
//! A lens ([`LensQuery`]) runs under ONE connection-lock hold (a consistent
//! snapshot; the brain is the only writer) through one of two plans, both
//! bounded by construction and both producing the same global order, so a
//! cursor is valid across plans:
//!
//! * **Driver** — a set predicate with few candidates. Drivers are probed in
//!   priority order (`person_id` → `studio_id` → season → `tags_all` →
//!   `tags_any` → `airing_status` ∈ {releasing, upcoming, cancelled}). Each
//!   driver's pinned branches share ONE raw-hit budget of [`DRIVER_CAP`]
//!   rows; a branch that returns its overflow sentinel row rejects the
//!   driver outright (a truncated set is never served). The bounded set is
//!   materialized by primary key in 64-id chunks with every residual
//!   computed in SQL, then counted, sorted, and cut in Rust (≤ 1,000 rows).
//! * **Walk** — one ordered stream per `(domain, entity_kind)` partition over
//!   the sort's lens index (or one stream over `idx_work_schedule_next` for
//!   `next_airing`), fetched in chunks of at most 64 rows by exact seeks:
//!   the partition prefix or an inclusive range from a key (a saturated
//!   chunk drops its last key's rows and resumes at that key's first row),
//!   an equal-key tail only for runs longer than a chunk, a strict range
//!   past an exhausted run, and the NULL phase. Each row
//!   carries an `ok` column computed in SQL from every residual, so a
//!   chunk's `LIMIT` bounds the index rows it touches whatever the
//!   selectivity. Rust k-way merges the streams; every chunk is debited
//!   against a [`VISIT_BUDGET`] of fetched rows *before* it is fetched, and
//!   exhausting it ends the page with `partial: true` and a cursor on the
//!   last visited row.
//!
//! Every statement pins its index (`INDEXED BY`, or a rowid lookup), and the
//! plan tests assert the bound columns of every seek. Spoiler-flagged tag
//! rows are invisible to every predicate, relevance, count, and item tag
//! unless the lens sets `exclude_spoilers=false`.

mod cursor;
mod import;
#[cfg(test)]
mod tests;
mod view;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

use crate::sqlite::{Connection, Statement, Value as TursoValue};
use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use velvet_proto::lenses::{
    AnimeSeason, AppliedLens, DiscoveryPage, ITEM_TAG_LIMIT, LensError, LensItem, LensParams,
    LensQuery, LensSort, LensTag, WorkSchedule,
};
use velvet_proto::{EntityKind, WorkDomain, WorkStatus};

use crate::VelvetDb;
use cursor::CursorPayload;
pub(crate) use view::LensViewCache;

/// Rows per walk chunk.
const CHUNK_ROWS: i64 = 64;
/// First equal-key tail fetch when resuming from a cursor; doubles to
/// [`CHUNK_ROWS`] while saturated, so resuming on a non-repeating key costs
/// a few rows instead of a whole chunk.
const TAIL_FIRST: i64 = 8;
/// Fetched walk rows per request.
pub(crate) const VISIT_BUDGET: i64 = 4096;
/// Raw driver hits per driver (shared across its branches).
pub(crate) const DRIVER_CAP: usize = 1000;
/// `IN (...)` arities for primary-key batches.
const IN_BUCKETS: [usize; 4] = [1, 4, 16, 64];
const CURSOR_KEY: &str = "lens.cursor_key";

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS work_schedule (
    work_id         INTEGER PRIMARY KEY REFERENCES works(work_id) ON DELETE CASCADE,
    season          TEXT,
    season_year     INTEGER,
    next_airing_at  INTEGER,
    next_episode    INTEGER,
    updated_at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_work_schedule_season ON work_schedule(season_year, season, work_id);
CREATE INDEX IF NOT EXISTS idx_work_schedule_next ON work_schedule(next_airing_at, work_id)
    WHERE next_airing_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_works_lens_year ON works(domain, entity_kind, year, work_id);
CREATE INDEX IF NOT EXISTS idx_works_lens_title ON works(domain, entity_kind, sort_title, work_id);
CREATE INDEX IF NOT EXISTS idx_works_lens_updated ON works(domain, entity_kind, updated_at, work_id);
CREATE INDEX IF NOT EXISTS idx_works_lens_runtime ON works(domain, entity_kind, runtime_mins, work_id);
CREATE INDEX IF NOT EXISTS idx_works_lens_status ON works(status, work_id) WHERE status IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_work_tags_work_rank ON work_tags(work_id, is_spoiler, rank DESC, tag_slug);
CREATE INDEX IF NOT EXISTS idx_entity_aliases_work_tmdb ON entity_aliases(work_id)
    WHERE namespace = 'tmdb' AND state = 'confirmed' AND span_json IS NULL;
"#;

/// Create the lens-owned objects (idempotent) and the cursor key.
pub(crate) async fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)
        .await
        .context("failed to migrate lens schema")?;
    let mut key = [0u8; 32];
    getrandom::fill(&mut key)
        .map_err(|err| anyhow!("no system randomness for the lens cursor key: {err}"))?;
    conn.execute(
        "INSERT OR IGNORE INTO brain_kv (key, value, updated_at) VALUES (?1, ?2, ?3)",
        (CURSOR_KEY, hex(&key), Utc::now().to_rfc3339()),
    )
    .await
    .context("failed to store the lens cursor key")?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex32(raw: &str) -> Option<[u8; 32]> {
    let raw = raw.as_bytes();
    if raw.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, pair) in raw.chunks(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out[i] = (hi * 16 + lo) as u8;
    }
    Some(out)
}

/// The persisted cursor key, regenerated if it went missing or malformed
/// (which only invalidates outstanding cursors).
async fn cursor_key(conn: &Connection) -> Result<[u8; 32]> {
    let mut rows = conn
        .prepare_cached("SELECT value FROM brain_kv WHERE key = ?1")
        .await?
        .query((CURSOR_KEY,))
        .await?;
    let stored = match rows.next().await? {
        Some(row) => row.get::<String>(0).ok(),
        None => None,
    };
    drop(rows);
    if let Some(key) = stored.as_deref().and_then(unhex32) {
        return Ok(key);
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key)
        .map_err(|err| anyhow!("no system randomness for the lens cursor key: {err}"))?;
    conn.execute(
        "INSERT INTO brain_kv (key, value, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        (CURSOR_KEY, hex(&key), Utc::now().to_rfc3339()),
    )
    .await
    .context("failed to regenerate the lens cursor key")?;
    Ok(key)
}

// ---------------------------------------------------------------------------
// Errors and stats
// ---------------------------------------------------------------------------

/// Why a lens request failed: a client error with fixed text (HTTP 400) or
/// a database failure (HTTP 503).
#[derive(Debug)]
pub enum DiscoverError {
    Lens(LensError),
    Db(anyhow::Error),
}

impl std::fmt::Display for DiscoverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lens(err) => f.write_str(err.message()),
            Self::Db(err) => write!(f, "lens query failed: {err:#}"),
        }
    }
}

impl std::error::Error for DiscoverError {}

impl From<LensError> for DiscoverError {
    fn from(err: LensError) -> Self {
        Self::Lens(err)
    }
}

impl From<anyhow::Error> for DiscoverError {
    fn from(err: anyhow::Error) -> Self {
        Self::Db(err)
    }
}

impl From<crate::sqlite::Error> for DiscoverError {
    fn from(err: crate::sqlite::Error) -> Self {
        Self::Db(err.into())
    }
}

/// Per-request bounds (the constants in production; tests shrink them to
/// force each plan and budget exhaustion on small fixtures).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    pub driver_cap: usize,
    pub visit_budget: i64,
    /// Domains an empty `domain` stands for, and the only domains a lens may
    /// name: [`WorkDomain::CORE`] unless the household opted into wrestling.
    pub scope: &'static [WorkDomain],
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            driver_cap: DRIVER_CAP,
            visit_budget: VISIT_BUDGET,
            scope: &WorkDomain::CORE,
        }
    }
}

/// Work a request did (asserted by tests: rows visited, not plan text).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct LensStats {
    /// `walk`, `schedule`, or `driver:<name>`.
    pub plan: String,
    /// Raw driver hits read across every probed driver.
    pub driver_rows: u64,
    /// Drivers rejected by their overflow sentinel.
    pub drivers_rejected: u32,
    /// Rows materialized by primary key in a driver plan.
    pub materialized: u64,
    /// Walk rows debited against the visit budget (≥ fetched).
    pub walk_debited: u64,
    /// Walk rows actually fetched.
    pub walk_fetched: u64,
    /// Walk rows popped by the merge.
    pub walk_popped: u64,
    /// Rows read by item hydration (works, tags, aliases, catalog).
    pub hydrate_rows: u64,
    /// Statements executed.
    pub statements: u64,
}

// ---------------------------------------------------------------------------
// Keys and the global order
// ---------------------------------------------------------------------------

/// A sort key as SQLite orders it (NULL < INTEGER < TEXT; text bytewise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Key {
    Null,
    Int(i64),
    Text(String),
}

impl Key {
    fn from_value(value: TursoValue) -> Result<Self> {
        Ok(match value {
            TursoValue::Null => Self::Null,
            TursoValue::Integer(i) => Self::Int(i),
            TursoValue::Real(f) => Self::Int(f as i64),
            TursoValue::Text(s) => Self::Text(s),
            TursoValue::Blob(_) => return Err(anyhow!("unexpected BLOB sort key")),
        })
    }

    fn to_value(&self) -> TursoValue {
        match self {
            Self::Null => TursoValue::Null,
            Self::Int(i) => TursoValue::Integer(*i),
            Self::Text(s) => TursoValue::Text(s.clone()),
        }
    }
}

fn cmp_keys(a: &Key, b: &Key) -> Ordering {
    match (a, b) {
        (Key::Int(x), Key::Int(y)) => x.cmp(y),
        (Key::Text(x), Key::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Key::Int(_), Key::Text(_)) => Ordering::Less,
        (Key::Text(_), Key::Int(_)) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

/// A place in a lens's global order; rows strictly after it come next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Position {
    pub key: Key,
    pub id: i64,
}

/// The global order of the C1 table: key in the sort's direction with NULL
/// keys last in both directions, ties by `work_id` in the tie direction.
pub(crate) fn cmp_global(sort: LensSort, a: (&Key, i64), b: (&Key, i64)) -> Ordering {
    let tie = if sort.tie_desc() {
        b.1.cmp(&a.1)
    } else {
        a.1.cmp(&b.1)
    };
    match (a.0, b.0) {
        (Key::Null, Key::Null) => tie,
        (Key::Null, _) => Ordering::Greater,
        (_, Key::Null) => Ordering::Less,
        (x, y) => {
            let o = cmp_keys(x, y);
            if sort.key_desc() { o.reverse() } else { o }.then(tie)
        }
    }
}

#[derive(Debug, Clone)]
struct Row {
    key: Key,
    id: i64,
    ok: bool,
}

impl Row {
    fn position(&self) -> Position {
        Position {
            key: self.key.clone(),
            id: self.id,
        }
    }
}

// ---------------------------------------------------------------------------
// Residual predicates
// ---------------------------------------------------------------------------

/// Residual predicates over `works w`: pinned `LEFT JOIN` probes plus a
/// boolean condition, with their own `?1..?n` params.
///
/// Every probe binds its table's full key (`work_tags (work_id, tag_slug)`,
/// the five-column `entity_edges` primary key, or the `work_schedule`
/// rowid), so each joins at most one row and the stream stays one row per
/// work. Turso evaluates correlated `EXISTS` subqueries on every row even
/// behind a false `AND`, and a pinned join probe costs about half as much,
/// so probes are joins rather than subqueries.
struct Residual {
    joins: String,
    cond: String,
    params: Vec<TursoValue>,
}

impl Residual {
    fn is_trivial(&self) -> bool {
        self.params.is_empty() && self.joins.is_empty() && self.cond == "1"
    }

    /// `CASE WHEN … THEN 1 ELSE 0 END` (NULL comparisons count as false).
    fn ok_column(&self) -> String {
        if self.cond == "1" {
            "1".into()
        } else {
            format!("CASE WHEN {} THEN 1 ELSE 0 END", self.cond)
        }
    }
}

/// Which predicates the access path already guarantees.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Path {
    /// A partition stream: domain and kind are bound by the seek.
    Partition,
    /// The schedule stream: only `next_airing_at IS NOT NULL` is bound.
    Schedule,
    /// A driver set: the driver's own predicate holds by construction.
    Driver(DriverKind),
}

struct ResidualBuilder {
    joins: Vec<String>,
    terms: Vec<String>,
    params: Vec<TursoValue>,
}

impl ResidualBuilder {
    fn new() -> Self {
        Self {
            joins: Vec::new(),
            terms: Vec::new(),
            params: Vec::new(),
        }
    }

    fn param(&mut self, value: TursoValue) -> String {
        self.params.push(value);
        format!("?{}", self.params.len())
    }

    fn in_list(&mut self, values: impl IntoIterator<Item = TursoValue>) -> String {
        let list: Vec<String> = values.into_iter().map(|v| self.param(v)).collect();
        format!("IN ({})", list.join(", "))
    }

    /// A pinned `work_tags` probe; returns its alias.
    fn tag_join(&mut self, slug: &str, min_rank: Option<u8>, spoilers: bool) -> String {
        let alias = format!("t{}", self.joins.len());
        let slug = self.param(TursoValue::Text(slug.to_string()));
        let mut sql = format!(
            "LEFT JOIN work_tags {alias} INDEXED BY sqlite_autoindex_work_tags_1 \
             ON {alias}.work_id = w.work_id AND {alias}.tag_slug = {slug}"
        );
        if let Some(rank) = min_rank {
            let rank = self.param(TursoValue::Integer(i64::from(rank)));
            sql.push_str(&format!(" AND {alias}.rank >= {rank}"));
        }
        if !spoilers {
            sql.push_str(&format!(" AND {alias}.is_spoiler = 0"));
        }
        self.joins.push(sql);
        alias
    }

    /// A pinned `entity_edges` probe on its full primary key; returns its
    /// alias. `work_is_src` puts the work on the source side.
    fn edge_join(
        &mut self,
        work_is_src: bool,
        edge_kind: &str,
        other_kind: &str,
        other: &str,
    ) -> String {
        let alias = format!("e{}", self.joins.len());
        let other = self.param(TursoValue::Text(other.to_string()));
        let (src_kind, src_id, dst_kind, dst_id) = if work_is_src {
            (
                "'work'".to_string(),
                "CAST(w.work_id AS TEXT)".to_string(),
                format!("'{other_kind}'"),
                other,
            )
        } else {
            (
                format!("'{other_kind}'"),
                other,
                "'work'".to_string(),
                "CAST(w.work_id AS TEXT)".to_string(),
            )
        };
        self.joins.push(format!(
            "LEFT JOIN entity_edges {alias} INDEXED BY sqlite_autoindex_entity_edges_1 \
             ON {alias}.src_kind = {src_kind} AND {alias}.src_id = {src_id} AND {alias}.edge_kind = '{edge_kind}' \
             AND {alias}.dst_kind = {dst_kind} AND {alias}.dst_id = {dst_id}"
        ));
        alias
    }

    fn finish(self) -> Residual {
        Residual {
            joins: self.joins.join(" "),
            cond: if self.terms.is_empty() {
                "1".to_string()
            } else {
                self.terms.join(" AND ")
            },
            params: self.params,
        }
    }
}

const PERSON_OUT_EDGES: [&str; 3] = ["directed_by", "written_by", "scored_by"];
const STUDIO_EDGES: [&str; 2] = ["produced_by", "distributed_by"];

/// Every residual of `q` the access path does not guarantee.
fn build_residual(q: &LensQuery, path: Path) -> Residual {
    let mut b = ResidualBuilder::new();
    let spoilers = !q.exclude_spoilers;
    if path != Path::Partition {
        if !q.domain.is_empty() && q.domain.len() < WorkDomain::ALL.len() {
            let list = b.in_list(q.domain.iter().map(|d| TursoValue::Text(d.as_str().into())));
            b.terms.push(format!("w.domain {list}"));
        }
        if !q.formats.is_empty() && q.formats.len() < EntityKind::ALL.len() {
            let list = b.in_list(
                q.formats
                    .iter()
                    .map(|k| TursoValue::Text(k.as_str().into())),
            );
            b.terms.push(format!("w.entity_kind {list}"));
        }
    }
    if let Some(y) = q.min_year {
        let p = b.param(TursoValue::Integer(i64::from(y)));
        b.terms.push(format!("w.year >= {p}"));
    }
    if let Some(y) = q.max_year {
        let p = b.param(TursoValue::Integer(i64::from(y)));
        b.terms.push(format!("w.year <= {p}"));
    }
    if let Some(m) = q.max_runtime_mins {
        let p = b.param(TursoValue::Integer(i64::from(m)));
        b.terms.push(format!("w.runtime_mins <= {p}"));
    }
    if let Some(e) = q.max_episodes {
        let p = b.param(TursoValue::Integer(i64::from(e)));
        b.terms.push(format!("w.episode_count <= {p}"));
    }
    if let Some(status) = q.airing_status
        && path != Path::Driver(DriverKind::Status)
    {
        let p = b.param(TursoValue::Text(status.as_str().into()));
        b.terms.push(format!("w.status = {p}"));
    }
    if let Some(year) = q.season_year
        && path != Path::Driver(DriverKind::Season)
    {
        let alias = format!("s{}", b.joins.len());
        b.joins.push(format!(
            "LEFT JOIN work_schedule {alias} ON {alias}.work_id = w.work_id"
        ));
        let y = b.param(TursoValue::Integer(i64::from(year)));
        b.terms.push(format!("{alias}.season_year = {y}"));
        if let Some(season) = q.season {
            let s = b.param(TursoValue::Text(season.as_str().into()));
            b.terms.push(format!("{alias}.season = {s}"));
        }
    }
    if path != Path::Driver(DriverKind::TagsAll) {
        for slug in &q.tags_all {
            let alias = b.tag_join(slug, Some(q.min_tag_rank), spoilers);
            b.terms.push(format!("{alias}.work_id IS NOT NULL"));
        }
    }
    if !q.tags_any.is_empty() && path != Path::Driver(DriverKind::TagsAny) {
        let hits: Vec<String> = q
            .tags_any
            .iter()
            .map(|slug| {
                let alias = b.tag_join(slug, Some(q.min_tag_rank), spoilers);
                format!("{alias}.work_id IS NOT NULL")
            })
            .collect();
        b.terms.push(format!("({})", hits.join(" OR ")));
    }
    for slug in &q.tags_none {
        // Any visible rank excludes (min_tag_rank does not apply).
        let alias = b.tag_join(slug, None, spoilers);
        b.terms.push(format!("{alias}.work_id IS NULL"));
    }
    if let Some(person) = &q.person_id
        && path != Path::Driver(DriverKind::Person)
    {
        let mut hits: Vec<String> = PERSON_OUT_EDGES
            .iter()
            .map(|kind| b.edge_join(true, kind, "person", person))
            .collect();
        hits.push(b.edge_join(false, "acted_in", "person", person));
        let hits: Vec<String> = hits
            .iter()
            .map(|a| format!("{a}.src_id IS NOT NULL"))
            .collect();
        b.terms.push(format!("({})", hits.join(" OR ")));
    }
    if let Some(studio) = &q.studio_id
        && path != Path::Driver(DriverKind::Studio)
    {
        let hits: Vec<String> = STUDIO_EDGES
            .iter()
            .map(|kind| {
                let alias = b.edge_join(true, kind, "studio", studio);
                format!("{alias}.src_id IS NOT NULL")
            })
            .collect();
        b.terms.push(format!("({})", hits.join(" OR ")));
    }
    b.finish()
}

/// `MAX` visible matched rank over `tags_all ∪ tags_any` (-1 when nothing
/// matches), through its own pinned probes appended to `residual`.
fn relevance_expr(q: &LensQuery, residual: &mut Residual) -> String {
    let mut slugs: Vec<&String> = q.tags_all.iter().chain(&q.tags_any).collect();
    slugs.sort();
    slugs.dedup();
    let mut b = ResidualBuilder {
        joins: Vec::new(),
        terms: Vec::new(),
        params: std::mem::take(&mut residual.params),
    };
    let ranks: Vec<String> = slugs
        .iter()
        .enumerate()
        .map(|(i, slug)| {
            let alias = format!("r{i}");
            let s = b.param(TursoValue::Text((*slug).clone()));
            let m = b.param(TursoValue::Integer(i64::from(q.min_tag_rank)));
            let spoiler = if q.exclude_spoilers {
                format!(" AND {alias}.is_spoiler = 0")
            } else {
                String::new()
            };
            b.joins.push(format!(
                "LEFT JOIN work_tags {alias} INDEXED BY sqlite_autoindex_work_tags_1 \
                 ON {alias}.work_id = w.work_id AND {alias}.tag_slug = {s} AND {alias}.rank >= {m}{spoiler}"
            ));
            format!("COALESCE({alias}.rank, -1)")
        })
        .collect();
    residual.params = b.params;
    if !b.joins.is_empty() {
        if !residual.joins.is_empty() {
            residual.joins.push(' ');
        }
        residual.joins.push_str(&b.joins.join(" "));
    }
    match ranks.len() {
        0 => "-1".into(),
        1 => ranks.into_iter().next().unwrap_or_default(),
        _ => format!("MAX({})", ranks.join(", ")),
    }
}

// ---------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------

/// Statements of one request: fixed shapes come from the connection's
/// cache, dynamic (residual-dependent) shapes are prepared uncached once per
/// request and reused across partitions and chunks.
struct Stmts<'c> {
    conn: &'c Connection,
    map: HashMap<String, Statement>,
}

impl<'c> Stmts<'c> {
    fn new(conn: &'c Connection) -> Self {
        Self {
            conn,
            map: HashMap::new(),
        }
    }

    async fn rows(
        &mut self,
        sql: &str,
        fixed: bool,
        params: Vec<TursoValue>,
        stats: &mut LensStats,
    ) -> Result<Vec<Vec<TursoValue>>> {
        if !self.map.contains_key(sql) {
            let stmt = if fixed {
                self.conn.prepare_cached(sql).await
            } else {
                self.conn.prepare(sql).await
            }
            .with_context(|| format!("failed to prepare lens statement: {sql}"))?;
            self.map.insert(sql.to_string(), stmt);
        }
        let stmt = self
            .map
            .get_mut(sql)
            .ok_or_else(|| anyhow!("statement vanished"))?;
        stats.statements += 1;
        let mut rows = stmt.query(params).await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let mut values = Vec::with_capacity(row.column_count());
            for i in 0..row.column_count() {
                values.push(row.get_value(i)?);
            }
            out.push(values);
        }
        Ok(out)
    }
}

fn int_of(value: &TursoValue) -> Result<i64> {
    match value {
        TursoValue::Integer(i) => Ok(*i),
        TursoValue::Real(f) => Ok(*f as i64),
        other => Err(anyhow!("expected an integer, found {other:?}")),
    }
}

fn opt_int_of(value: &TursoValue) -> Option<i64> {
    match value {
        TursoValue::Integer(i) => Some(*i),
        TursoValue::Real(f) => Some(*f as i64),
        _ => None,
    }
}

fn text_of(value: &TursoValue) -> Option<String> {
    match value {
        TursoValue::Text(s) => Some(s.clone()),
        _ => None,
    }
}

/// `IN (?{first}, …)` padded to an [`IN_BUCKETS`] arity by repeating the
/// last id (IN ignores duplicates).
fn padded_ids(first: usize, ids: &[i64], params: &mut Vec<TursoValue>) -> String {
    let size = IN_BUCKETS
        .iter()
        .copied()
        .find(|&b| b >= ids.len())
        .unwrap_or(ids.len());
    for i in 0..size {
        params.push(TursoValue::Integer(ids[i.min(ids.len() - 1)]));
    }
    let list: Vec<String> = (first..first + size).map(|i| format!("?{i}")).collect();
    format!("IN ({})", list.join(", "))
}

// ---------------------------------------------------------------------------
// Walk
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Bound {
    /// First chunk of a NOT NULL key: the partition prefix only.
    Open,
    /// Inclusive range from a key (`>=` ascending, `<=` descending): the
    /// first chunk of a nullable or schedule stream (from a sentinel), and
    /// every chunk after a saturated one.
    From,
    /// The rest of one key's run after a chunk that was all that key.
    Tail,
    /// Strictly past a key whose run a tail exhausted.
    Range,
    /// The NULL-key phase.
    Null,
}

/// The sort's column and lens index on `works` (`None` for the schedule
/// stream of `next_airing`; `relevance` never walks).
fn walk_index(sort: LensSort) -> Option<(&'static str, &'static str)> {
    match sort {
        LensSort::YearDesc | LensSort::YearAsc | LensSort::Relevance => {
            Some(("year", "idx_works_lens_year"))
        }
        LensSort::RuntimeAsc => Some(("runtime_mins", "idx_works_lens_runtime")),
        LensSort::TitleAsc => Some(("sort_title", "idx_works_lens_title")),
        LensSort::Updated => Some(("updated_at", "idx_works_lens_updated")),
        LensSort::NextAiring => None,
    }
}

/// SQL of one walk chunk. Params: residual `?1..?R`, then (partition
/// streams) domain, kind, limit, bound values; (schedule) limit, bounds.
fn walk_sql(sort: LensSort, bound: Bound, residual: &Residual) -> String {
    let r = residual.params.len();
    let ok = residual.ok_column();
    let key_op = if sort.key_desc() { "<" } else { ">" };
    let tie_op = if sort.tie_desc() { "<" } else { ">" };
    let dir = if sort.key_desc() { "DESC" } else { "ASC" };
    let tdir = if sort.tie_desc() { "DESC" } else { "ASC" };
    match walk_index(sort) {
        Some((col, index)) => {
            let (dom, kind, lim, b1, b2) = (r + 1, r + 2, r + 3, r + 4, r + 5);
            let bound_sql = match bound {
                Bound::Open => String::new(),
                Bound::From if sort.key_desc() => format!(" AND w.{col} <= ?{b1}"),
                Bound::From => format!(" AND w.{col} >= ?{b1}"),
                Bound::Tail => format!(" AND w.{col} = ?{b1} AND w.work_id {tie_op} ?{b2}"),
                Bound::Range => format!(" AND w.{col} {key_op} ?{b1}"),
                Bound::Null => format!(" AND w.{col} IS NULL AND w.work_id {tie_op} ?{b1}"),
            };
            let joins = &residual.joins;
            format!(
                "SELECT w.{col}, w.work_id, {ok} FROM works w INDEXED BY {index} {joins} \
                 WHERE w.domain = ?{dom} AND w.entity_kind = ?{kind}{bound_sql} \
                 ORDER BY w.{col} {dir}, w.work_id {tdir} LIMIT ?{lim}"
            )
        }
        None => {
            let (lim, b1, b2) = (r + 1, r + 2, r + 3);
            let bound_sql = match bound {
                Bound::Open | Bound::Null => String::new(),
                Bound::From => format!(" AND s.next_airing_at >= ?{b1}"),
                Bound::Tail => format!(" AND s.next_airing_at = ?{b1} AND s.work_id > ?{b2}"),
                Bound::Range => format!(" AND s.next_airing_at > ?{b1}"),
            };
            let joins = &residual.joins;
            format!(
                "SELECT s.next_airing_at, s.work_id, {ok} FROM work_schedule s INDEXED BY idx_work_schedule_next \
                 CROSS JOIN works w ON w.work_id = s.work_id {joins} \
                 WHERE s.next_airing_at IS NOT NULL{bound_sql} \
                 ORDER BY s.next_airing_at, s.work_id LIMIT ?{lim}"
            )
        }
    }
}

#[derive(Debug, Clone)]
enum StreamState {
    Open,
    From { key: Key },
    Tail { key: Key, id: i64, lim: i64 },
    Range { key: Key },
    Null { id: i64 },
    Done,
}

struct Stream {
    partition: Option<(WorkDomain, EntityKind)>,
    state: StreamState,
    /// Has the stream fetched yet (its first chunk is `first_lim` rows)?
    started: bool,
    buf: VecDeque<Row>,
    first_lim: i64,
}

enum WalkSource<'a, 'c> {
    Sql {
        residual: Residual,
        stmts: &'a mut Stmts<'c>,
    },
    View {
        view: &'a view::LensView,
        query: &'a LensQuery,
        path: Path,
    },
}

/// Both backends use the same seek, chunk accounting and merge state.
struct Walk<'a, 'c> {
    sort: LensSort,
    source: WalkSource<'a, 'c>,
    budget: i64,
}

impl Walk<'_, '_> {
    /// Fetch at least one row into `stream` unless it is done. `Ok(false)`
    /// means the visit budget cannot cover the next chunk.
    async fn refill(&mut self, stream: &mut Stream, stats: &mut LensStats) -> Result<bool> {
        loop {
            let (bound, want) = match &stream.state {
                StreamState::Done => return Ok(true),
                StreamState::Open => (Bound::Open, CHUNK_ROWS),
                StreamState::From { .. } => (Bound::From, CHUNK_ROWS),
                StreamState::Tail { lim, .. } => (Bound::Tail, *lim),
                StreamState::Range { .. } => (Bound::Range, CHUNK_ROWS),
                StreamState::Null { .. } => (Bound::Null, CHUNK_ROWS),
            };
            let want = if stream.started {
                want
            } else {
                want.min(stream.first_lim)
            };
            let lim = want.min(self.budget);
            if lim <= 0 {
                return Ok(false);
            }
            // Debit before fetching: the budget bounds rows touched.
            self.budget -= lim;
            stats.walk_debited += lim as u64;
            stream.started = true;
            let mut rows = match &mut self.source {
                WalkSource::View { view, query, path } => {
                    view.fetch_walk(query, *path, self.sort, stream, lim)
                }
                WalkSource::Sql { residual, stmts } => {
                    let mut params = residual.params.clone();
                    if let Some((domain, kind)) = stream.partition {
                        params.push(TursoValue::Text(domain.as_str().into()));
                        params.push(TursoValue::Text(kind.as_str().into()));
                    }
                    params.push(TursoValue::Integer(lim));
                    match &stream.state {
                        StreamState::Open | StreamState::Done => {}
                        StreamState::From { key } | StreamState::Range { key } => {
                            params.push(key.to_value())
                        }
                        StreamState::Tail { key, id, .. } => {
                            params.push(key.to_value());
                            params.push(TursoValue::Integer(*id));
                        }
                        StreamState::Null { id } => params.push(TursoValue::Integer(*id)),
                    }
                    let sql = walk_sql(self.sort, bound, residual);
                    let raw = stmts
                        .rows(&sql, residual.is_trivial(), params, stats)
                        .await?;
                    let mut rows = Vec::with_capacity(raw.len());
                    for mut values in raw {
                        let ok = int_of(&values[2])? != 0;
                        let id = int_of(&values[1])?;
                        let key =
                            Key::from_value(std::mem::replace(&mut values[0], TursoValue::Null))?;
                        rows.push(Row { key, id, ok });
                    }
                    rows
                }
            };
            let got = rows.len() as i64;
            stats.walk_fetched += got as u64;
            let saturated = got == lim;
            let null_start = if self.sort.tie_desc() {
                i64::MAX
            } else {
                i64::MIN
            };
            let after_range = if stream.partition.is_some() && self.sort.nullable() {
                StreamState::Null { id: null_start }
            } else {
                StreamState::Done
            };
            let next = match &stream.state {
                StreamState::Open | StreamState::From { .. } | StreamState::Range { .. } => {
                    match rows.last() {
                        Some(last) if last.key == Key::Null => {
                            return Err(anyhow!("lens range seek returned a NULL key"));
                        }
                        Some(last) if saturated => {
                            let key = last.key.clone();
                            let id = last.id;
                            let trailing = rows.iter().rev().take_while(|r| r.key == key).count();
                            if trailing < rows.len() {
                                // The last key's run may continue past the
                                // chunk: drop it and resume at its first row
                                // with one inclusive seek.
                                rows.truncate(rows.len() - trailing);
                                StreamState::From { key }
                            } else {
                                StreamState::Tail {
                                    key,
                                    id,
                                    lim: CHUNK_ROWS,
                                }
                            }
                        }
                        _ => after_range,
                    }
                }
                StreamState::Tail { key, lim, .. } => match rows.last() {
                    Some(last) if saturated => StreamState::Tail {
                        key: key.clone(),
                        id: last.id,
                        lim: (lim * 2).min(CHUNK_ROWS),
                    },
                    _ => StreamState::Range { key: key.clone() },
                },
                StreamState::Null { .. } => match rows.last() {
                    Some(last) if saturated => StreamState::Null { id: last.id },
                    _ => StreamState::Done,
                },
                StreamState::Done => StreamState::Done,
            };
            stream.state = next;
            let got = rows.len();
            stream.buf.extend(rows);
            if got > 0 {
                return Ok(true);
            }
        }
    }
}

/// What a plan produced: rows in global order plus paging facts.
struct PlanOutput {
    rows: Vec<Row>,
    has_more: bool,
    /// Position the next page resumes strictly after.
    resume: Option<Position>,
    partial: bool,
    total: Option<u64>,
}

async fn run_walk(
    q: &LensQuery,
    sort: LensSort,
    start: Option<&Position>,
    budget: i64,
    stmts: &mut Stmts<'_>,
    stats: &mut LensStats,
    view: Option<&view::LensView>,
) -> Result<PlanOutput> {
    let limit = q.limit as usize;
    let first_lim = (q.limit as i64 + 1).min(CHUNK_ROWS);
    let initial = match start {
        None if walk_index(sort).is_none() => StreamState::From {
            key: Key::Int(i64::MIN),
        },
        None if sort.nullable() => StreamState::From {
            key: Key::Int(if sort.key_desc() { i64::MAX } else { i64::MIN }),
        },
        None => StreamState::Open,
        Some(Position { key: Key::Null, id }) => StreamState::Null { id: *id },
        Some(Position { key, id }) => StreamState::Tail {
            key: key.clone(),
            id: *id,
            lim: TAIL_FIRST,
        },
    };
    let (path, partitions): (Path, Vec<Option<(WorkDomain, EntityKind)>>) =
        if walk_index(sort).is_some() {
            let domains: Vec<WorkDomain> = if q.domain.is_empty() {
                WorkDomain::ALL.to_vec()
            } else {
                q.domain.clone()
            };
            let kinds: Vec<EntityKind> = if q.formats.is_empty() {
                EntityKind::ALL.to_vec()
            } else {
                q.formats.clone()
            };
            let mut parts = Vec::with_capacity(domains.len() * kinds.len());
            for d in &domains {
                for k in &kinds {
                    parts.push(Some((*d, *k)));
                }
            }
            (Path::Partition, parts)
        } else {
            (Path::Schedule, vec![None])
        };
    stats.plan = if path == Path::Partition {
        "walk".into()
    } else {
        "schedule".into()
    };
    let source = match view {
        Some(view) => WalkSource::View {
            view,
            query: q,
            path,
        },
        None => WalkSource::Sql {
            residual: build_residual(q, path),
            stmts,
        },
    };
    let mut streams: Vec<Stream> = partitions
        .into_iter()
        .map(|partition| Stream {
            partition,
            state: initial.clone(),
            started: false,
            buf: VecDeque::new(),
            first_lim,
        })
        .collect();
    let mut walk = Walk {
        sort,
        source,
        budget,
    };
    let mut out = Vec::with_capacity(limit);
    let mut last: Option<Position> = start.cloned();
    let mut budget_hit = false;
    let mut lookahead = false;
    'merge: loop {
        for stream in &mut streams {
            if stream.buf.is_empty()
                && !matches!(stream.state, StreamState::Done)
                && !walk.refill(stream, stats).await?
            {
                budget_hit = true;
                break 'merge;
            }
        }
        let mut best: Option<usize> = None;
        for (i, stream) in streams.iter().enumerate() {
            if let Some(head) = stream.buf.front() {
                let better = match best {
                    None => true,
                    Some(b) => {
                        let cur = streams[b].buf.front().expect("best has a head");
                        cmp_global(sort, (&head.key, head.id), (&cur.key, cur.id)) == Ordering::Less
                    }
                };
                if better {
                    best = Some(i);
                }
            }
        }
        let Some(best) = best else {
            break;
        };
        let row = streams[best].buf.pop_front().expect("best has a head");
        stats.walk_popped += 1;
        if out.len() < limit {
            last = Some(row.position());
            if row.ok {
                out.push(row);
            }
        } else if row.ok {
            lookahead = true;
            break;
        } else {
            last = Some(row.position());
        }
    }
    let has_more = lookahead || budget_hit;
    if has_more && last.is_none() {
        return Err(anyhow!(
            "lens visit budget ended before any row was visited"
        ));
    }
    Ok(PlanOutput {
        partial: budget_hit && out.len() < limit,
        total: (start.is_none() && !has_more).then_some(out.len() as u64),
        resume: if has_more { last } else { None },
        has_more,
        rows: out,
    })
}

// ---------------------------------------------------------------------------
// Drivers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DriverKind {
    Person,
    Studio,
    Season,
    TagsAll,
    TagsAny,
    Status,
}

impl DriverKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Studio => "studio",
            Self::Season => "season",
            Self::TagsAll => "tags_all",
            Self::TagsAny => "tags_any",
            Self::Status => "status",
        }
    }
}

/// Present drivers in priority order. `finished` is never a driver.
fn drivers(q: &LensQuery) -> Vec<DriverKind> {
    let mut out = Vec::new();
    if q.person_id.is_some() {
        out.push(DriverKind::Person);
    }
    if q.studio_id.is_some() {
        out.push(DriverKind::Studio);
    }
    if q.season_year.is_some() {
        out.push(DriverKind::Season);
    }
    if !q.tags_all.is_empty() {
        out.push(DriverKind::TagsAll);
    }
    if !q.tags_any.is_empty() {
        out.push(DriverKind::TagsAny);
    }
    if matches!(
        q.airing_status,
        Some(WorkStatus::Releasing | WorkStatus::Upcoming | WorkStatus::Cancelled)
    ) {
        out.push(DriverKind::Status);
    }
    out
}

/// One pinned branch of a driver: fixed SQL ending in `LIMIT ?n` (the
/// remaining shared budget + 1) and its leading params.
struct Branch {
    sql: &'static str,
    params: Vec<TursoValue>,
}

fn branches(q: &LensQuery, kind: DriverKind) -> Vec<Vec<Branch>> {
    let t = |s: &str| TursoValue::Text(s.to_string());
    let visibilities: &[i64] = if q.exclude_spoilers { &[0] } else { &[0, 1] };
    let tag_branches = |slug: &String| -> Vec<Branch> {
        visibilities
            .iter()
            .map(|v| Branch {
                sql: "SELECT work_id FROM work_tags INDEXED BY idx_work_tags_slug_rank \
                      WHERE tag_slug = ?1 AND is_spoiler = ?2 AND rank >= ?3 LIMIT ?4",
                params: vec![
                    t(slug),
                    TursoValue::Integer(*v),
                    TursoValue::Integer(i64::from(q.min_tag_rank)),
                ],
            })
            .collect()
    };
    match kind {
        DriverKind::Person => {
            let person = q.person_id.clone().unwrap_or_default();
            let mut group: Vec<Branch> = PERSON_OUT_EDGES
                .iter()
                .map(|edge| Branch {
                    sql: "SELECT CAST(src_id AS INTEGER) FROM entity_edges INDEXED BY idx_entity_edges_dst \
                          WHERE dst_kind = 'person' AND dst_id = ?1 AND edge_kind = ?2 AND src_kind = 'work' LIMIT ?3",
                    params: vec![t(&person), t(edge)],
                })
                .collect();
            group.push(Branch {
                sql: "SELECT CAST(dst_id AS INTEGER) FROM entity_edges INDEXED BY sqlite_autoindex_entity_edges_1 \
                      WHERE src_kind = 'person' AND src_id = ?1 AND edge_kind = 'acted_in' AND dst_kind = 'work' LIMIT ?2",
                params: vec![t(&person)],
            });
            vec![group]
        }
        DriverKind::Studio => {
            let studio = q.studio_id.clone().unwrap_or_default();
            vec![
                STUDIO_EDGES
                    .iter()
                    .map(|edge| Branch {
                        // (src_kind, src_id, edge_kind, dst_kind, dst_id) is the edge PK,
                        // so src_id is already unique for fixed (studio, edge) without DISTINCT.
                        sql: "SELECT CAST(src_id AS INTEGER) FROM entity_edges INDEXED BY idx_entity_edges_dst \
                              WHERE dst_kind = 'studio' AND dst_id = ?1 AND edge_kind = ?2 AND src_kind = 'work' LIMIT ?3",
                        params: vec![t(&studio), t(edge)],
                    })
                    .collect(),
            ]
        }
        DriverKind::Season => {
            let year = TursoValue::Integer(i64::from(q.season_year.unwrap_or_default()));
            vec![vec![match q.season {
                Some(season) => Branch {
                    sql: "SELECT work_id FROM work_schedule INDEXED BY idx_work_schedule_season \
                          WHERE season_year = ?1 AND season = ?2 LIMIT ?3",
                    params: vec![year, t(season.as_str())],
                },
                None => Branch {
                    sql: "SELECT work_id FROM work_schedule INDEXED BY idx_work_schedule_season \
                          WHERE season_year = ?1 LIMIT ?2",
                    params: vec![year],
                },
            }]]
        }
        // One group per tag: membership is the intersection of the groups.
        DriverKind::TagsAll => q.tags_all.iter().map(tag_branches).collect(),
        // One group of every tag's branches: membership is the union.
        DriverKind::TagsAny => vec![q.tags_any.iter().flat_map(tag_branches).collect()],
        DriverKind::Status => vec![vec![Branch {
            sql: "SELECT work_id FROM works INDEXED BY idx_works_lens_status \
                  WHERE status IS NOT NULL AND status = ?1 LIMIT ?2",
            params: vec![t(q
                .airing_status
                .map(WorkStatus::as_str)
                .unwrap_or_default())],
        }]],
    }
}

/// The driver's candidate set, or `None` when its branches together exceed
/// [`DRIVER_CAP`] raw hits (the overflow sentinel).
async fn probe_driver(
    q: &LensQuery,
    kind: DriverKind,
    cap: usize,
    stmts: &mut Stmts<'_>,
    stats: &mut LensStats,
) -> Result<Option<Vec<i64>>> {
    let mut remaining = cap;
    let mut groups: Vec<HashSet<i64>> = Vec::new();
    for group in branches(q, kind) {
        let mut members = HashSet::new();
        for branch in group {
            let mut params = branch.params;
            params.push(TursoValue::Integer(remaining as i64 + 1));
            let rows = stmts.rows(branch.sql, true, params, stats).await?;
            stats.driver_rows += rows.len() as u64;
            if rows.len() > remaining {
                stats.drivers_rejected += 1;
                return Ok(None);
            }
            remaining -= rows.len();
            for row in rows {
                if let Some(id) = opt_int_of(&row[0]).filter(|id| *id > 0) {
                    members.insert(id);
                }
            }
        }
        groups.push(members);
    }
    let mut groups = groups.into_iter();
    let Some(mut set) = groups.next() else {
        return Ok(Some(Vec::new()));
    };
    for other in groups {
        set.retain(|id| other.contains(id));
    }
    let mut ids: Vec<i64> = set.into_iter().collect();
    ids.sort_unstable();
    Ok(Some(ids))
}

/// Materialize a driver set by primary key: `(key, id, ok)` per member.
async fn materialize(
    q: &LensQuery,
    kind: DriverKind,
    sort: LensSort,
    ids: &[i64],
    stmts: &mut Stmts<'_>,
    stats: &mut LensStats,
) -> Result<Vec<Row>> {
    let mut residual = build_residual(q, Path::Driver(kind));
    let key_sql = match sort {
        LensSort::Relevance => relevance_expr(q, &mut residual),
        other => format!(
            "w.{}",
            walk_index(other)
                .map(|(col, _)| col)
                .ok_or_else(|| anyhow!("{} never runs as a driver plan", other.as_str()))?
        ),
    };
    let ok = residual.ok_column();
    let joins = &residual.joins;
    let mut out = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for chunk in ids.chunks(64) {
        let mut params = residual.params.clone();
        let list = padded_ids(params.len() + 1, chunk, &mut params);
        let sql = format!(
            "SELECT {key_sql}, w.work_id, {ok} FROM works w {joins} WHERE w.work_id {list}"
        );
        let rows = stmts.rows(&sql, false, params, stats).await?;
        stats.materialized += rows.len() as u64;
        for mut values in rows {
            let id = int_of(&values[1])?;
            if !seen.insert(id) {
                continue;
            }
            let ok = int_of(&values[2])? != 0;
            let key = Key::from_value(std::mem::replace(&mut values[0], TursoValue::Null))?;
            out.push(Row { key, id, ok });
        }
    }
    Ok(out)
}

fn run_driver(
    q: &LensQuery,
    sort: LensSort,
    start: Option<&Position>,
    rows: Vec<Row>,
) -> PlanOutput {
    let mut rows: Vec<Row> = rows.into_iter().filter(|r| r.ok).collect();
    let total = rows.len() as u64;
    rows.sort_by(|a, b| cmp_global(sort, (&a.key, a.id), (&b.key, b.id)));
    let after: Vec<Row> = match start {
        None => rows,
        Some(p) => rows
            .into_iter()
            .filter(|r| cmp_global(sort, (&r.key, r.id), (&p.key, p.id)) == Ordering::Greater)
            .collect(),
    };
    let limit = q.limit as usize;
    let has_more = after.len() > limit;
    let page: Vec<Row> = after.into_iter().take(limit).collect();
    PlanOutput {
        resume: if has_more {
            page.last().map(Row::position)
        } else {
            None
        },
        has_more,
        partial: false,
        total: Some(total),
        rows: page,
    }
}

// ---------------------------------------------------------------------------
// Hydration
// ---------------------------------------------------------------------------

async fn hydrate(
    q: &LensQuery,
    ids: &[i64],
    stmts: &mut Stmts<'_>,
    stats: &mut LensStats,
) -> Result<Vec<LensItem>> {
    let mut items: HashMap<i64, LensItem> = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(64) {
        let mut params = Vec::new();
        let list = padded_ids(1, chunk, &mut params);
        let sql = format!(
            "SELECT w.work_id, w.entity_kind, w.domain, w.canonical_title, w.year, w.runtime_mins, \
             w.episode_count, w.status, w.poster_url, w.backdrop_url, s.season, s.season_year, \
             s.next_airing_at, s.next_episode FROM works w LEFT JOIN work_schedule s ON s.work_id = w.work_id \
             WHERE w.work_id {list}"
        );
        let rows = stmts.rows(&sql, true, params, stats).await?;
        stats.hydrate_rows += rows.len() as u64;
        for v in rows {
            let work_id = int_of(&v[0])?;
            let (Some(kind), Some(domain)) = (
                text_of(&v[1]).and_then(|s| EntityKind::parse(&s)),
                text_of(&v[2]).and_then(|s| WorkDomain::parse(&s)),
            ) else {
                tracing::warn!(
                    work_id,
                    "lens skipped a work with an unknown kind or domain"
                );
                continue;
            };
            let narrow16 = |v: &TursoValue| opt_int_of(v).and_then(|i| u16::try_from(i).ok());
            items.insert(
                work_id,
                LensItem {
                    work_id,
                    media_id: None,
                    kind,
                    domain,
                    status: text_of(&v[7]).and_then(|s| WorkStatus::parse(&s)),
                    tags: Vec::new(),
                    title: text_of(&v[3]).unwrap_or_default(),
                    year: narrow16(&v[4]),
                    runtime_mins: narrow16(&v[5]),
                    episode_count: opt_int_of(&v[6]).and_then(|i| u32::try_from(i).ok()),
                    poster_url: text_of(&v[8]),
                    backdrop_url: text_of(&v[9]),
                    season: text_of(&v[10]).and_then(|s| AnimeSeason::parse(&s)),
                    season_year: narrow16(&v[11]),
                    next_airing_at: opt_int_of(&v[12]),
                    next_episode: opt_int_of(&v[13]).and_then(|i| u32::try_from(i).ok()),
                },
            );
        }
    }
    // Per-work bounded reads: ≤ 5 tag rows per visibility (index-ordered),
    // ≤ 1 legacy alias, ≤ 2 un-spanned confirmed TMDb aliases.
    let visibilities: &[i64] = if q.exclude_spoilers { &[0] } else { &[0, 1] };
    let mut candidates: Vec<(i64, Vec<String>)> = Vec::with_capacity(items.len());
    for id in ids {
        let Some(item) = items.get_mut(id) else {
            continue;
        };
        let mut tags = Vec::new();
        for spoiler in visibilities {
            let rows = stmts
                .rows(
                    "SELECT tag_slug, tag_name, rank, is_spoiler FROM work_tags INDEXED BY idx_work_tags_work_rank \
                     WHERE work_id = ?1 AND is_spoiler = ?2 ORDER BY rank DESC, tag_slug LIMIT ?3",
                    true,
                    vec![
                        TursoValue::Integer(*id),
                        TursoValue::Integer(*spoiler),
                        TursoValue::Integer(ITEM_TAG_LIMIT as i64),
                    ],
                    stats,
                )
                .await?;
            stats.hydrate_rows += rows.len() as u64;
            for v in rows {
                tags.push(LensTag {
                    slug: text_of(&v[0]).unwrap_or_default(),
                    name: text_of(&v[1]).unwrap_or_default(),
                    rank: opt_int_of(&v[2])
                        .and_then(|r| u8::try_from(r.clamp(0, 100)).ok())
                        .unwrap_or(0),
                    spoiler: opt_int_of(&v[3]).unwrap_or(0) != 0,
                });
            }
        }
        tags.sort_by(|a, b| b.rank.cmp(&a.rank).then_with(|| a.slug.cmp(&b.slug)));
        tags.truncate(ITEM_TAG_LIMIT);
        item.tags = tags;

        let tmdb = stmts
            .rows(
                // Crosswalk links (TMDb show → AniList cour) never turn a native `al:` card back
                // into the legacy `anime:<tmdb>` id.
                "SELECT entity_kind, external_id FROM entity_aliases INDEXED BY idx_entity_aliases_work_tmdb \
                 WHERE work_id = ?1 AND namespace = 'tmdb' AND state = 'confirmed' AND span_json IS NULL \
                 AND provenance != 'crosswalk' LIMIT 2",
                true,
                vec![TursoValue::Integer(*id)],
                stats,
            )
            .await?;
        stats.hydrate_rows += tmdb.len() as u64;
        let legacy = stmts
            .rows(
                "SELECT external_id FROM entity_aliases INDEXED BY idx_entity_aliases_legacy_work \
                 WHERE work_id = ?1 AND namespace = 'legacy' LIMIT 1",
                true,
                vec![TursoValue::Integer(*id)],
                stats,
            )
            .await?;
        stats.hydrate_rows += legacy.len() as u64;
        let mut cands = Vec::with_capacity(2);
        // One un-spanned confirmed TMDb alias emits; two suppress.
        if let [only] = tmdb.as_slice()
            && let (Some(kind), Some(ext)) = (text_of(&only[0]), text_of(&only[1]))
            && is_digits(&ext)
        {
            match kind.as_str() {
                "movie" => cands.push(format!("movie:{ext}")),
                "tv" => cands.push(format!("{}:{ext}", show_prefix(item.domain))),
                _ => {}
            }
        }
        if let Some(key) = legacy.first().and_then(|v| text_of(&v[0])) {
            if let Some(raw) = key.strip_prefix("movie:").filter(|r| is_digits(r)) {
                cands.push(format!("movie:{raw}"));
            } else if let Some(raw) = key.strip_prefix("show:").filter(|r| is_digits(r)) {
                cands.push(format!("{}:{raw}", show_prefix(item.domain)));
            }
        }
        cands.dedup();
        if !cands.is_empty() {
            candidates.push((*id, cands));
        }
    }
    // Emit a candidate only when the local catalog holds exactly that id.
    let all: Vec<String> = {
        let mut v: Vec<String> = candidates.iter().flat_map(|(_, c)| c.clone()).collect();
        v.sort();
        v.dedup();
        v
    };
    let mut present = HashSet::new();
    for chunk in all.chunks(64) {
        let size = IN_BUCKETS
            .iter()
            .copied()
            .find(|&b| b >= chunk.len())
            .unwrap_or(chunk.len());
        let params: Vec<TursoValue> = (0..size)
            .map(|i| TursoValue::Text(chunk[i.min(chunk.len() - 1)].clone()))
            .collect();
        let list: Vec<String> = (1..=size).map(|i| format!("?{i}")).collect();
        let sql = format!(
            "SELECT id FROM catalog_items WHERE id IN ({})",
            list.join(", ")
        );
        let rows = stmts.rows(&sql, true, params, stats).await?;
        stats.hydrate_rows += rows.len() as u64;
        present.extend(rows.into_iter().filter_map(|v| text_of(&v[0])));
    }
    for (id, cands) in candidates {
        if let Some(item) = items.get_mut(&id) {
            item.media_id = cands.into_iter().find(|c| present.contains(c));
        }
    }
    Ok(ids.iter().filter_map(|id| items.remove(id)).collect())
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `/api/v1/media` prefix of a TMDb show id in this work's domain.
fn show_prefix(domain: WorkDomain) -> &'static str {
    if domain == WorkDomain::Anime {
        "anime"
    } else {
        "series"
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

impl VelvetDb {
    /// Run a fully specified lens (see the module docs). `now` is unused by
    /// an explicit query beyond what [`Self::discover_params`] does.
    pub async fn discover(
        &self,
        query: &LensQuery,
        now: DateTime<Utc>,
    ) -> Result<DiscoveryPage, DiscoverError> {
        self.discover_params(&LensParams::from(query), now).await
    }

    /// Resolve client parameters against `now` (or a cursor's frozen
    /// defaults) and run the lens over the core domains
    /// ([`WorkDomain::CORE`]): an empty `domain` never reaches an opt-in
    /// domain, and naming one is [`LensError::InvalidDomain`].
    pub async fn discover_params(
        &self,
        params: &LensParams,
        now: DateTime<Utc>,
    ) -> Result<DiscoveryPage, DiscoverError> {
        self.discover_params_scoped(params, now, false).await
    }

    /// [`Self::discover_params`] for a household whose opt-in wrestling
    /// section is `wrestling_enabled`: when on, an empty `domain` spans
    /// every domain and `domain=wrestling` is allowed.
    pub async fn discover_params_scoped(
        &self,
        params: &LensParams,
        now: DateTime<Utc>,
        wrestling_enabled: bool,
    ) -> Result<DiscoveryPage, DiscoverError> {
        let limits = Limits {
            scope: WorkDomain::visible(wrestling_enabled),
            ..Limits::default()
        };
        Ok(self.discover_with_stats(params, now, limits).await?.0)
    }

    pub(crate) async fn discover_with_stats(
        &self,
        params: &LensParams,
        now: DateTime<Utc>,
        limits: Limits,
    ) -> Result<(DiscoveryPage, LensStats), DiscoverError> {
        let mut stats = LensStats::default();
        // Cheap structural checks before taking the connection.
        let pre = params.resolve(now)?;
        let conn = self.lock_conn().await?;
        let mut stmts = Stmts::new(&conn);
        let mut key = None;
        // 1. Authenticate the cursor first.
        let payload = match &pre.query.cursor {
            None => None,
            Some(raw) => {
                let k = cursor_key(&conn).await?;
                key = Some(k);
                Some(cursor::decode(&k, raw)?)
            }
        };
        // 2. Its frozen season default fills only what the request omits.
        let resolved = match &payload {
            None => pre,
            Some(p) => params.resolve_frozen(now, p.frozen_season()?)?,
        };
        // The asked lens (echoed, and hashed into cursors) stays exactly as
        // requested; the planner runs a copy whose empty `domain` is the
        // household's scope, so an opt-in domain is never reached implicitly.
        let asked = &resolved.query;
        if asked.domain.iter().any(|d| !limits.scope.contains(d)) {
            return Err(LensError::InvalidDomain.into());
        }
        let scoped;
        let q = if asked.domain.is_empty() && limits.scope.len() < WorkDomain::ALL.len() {
            scoped = LensQuery {
                domain: limits.scope.to_vec(),
                ..asked.clone()
            };
            &scoped
        } else {
            asked
        };
        let requested = q.sort;
        let start = match &payload {
            None => None,
            Some(p) => {
                // ...and its effective sort only when `relevance` was asked.
                let frozen_sort = if requested == LensSort::Relevance {
                    if !matches!(p.sort, LensSort::Relevance | LensSort::YearDesc) {
                        return Err(LensError::CursorMismatch.into());
                    }
                    p.sort
                } else {
                    requested
                };
                // 3. Both sorts and the explicit-or-frozen defaults are hashed.
                if cursor::fingerprint(asked, frozen_sort) != p.fp || p.sort != frozen_sort {
                    return Err(LensError::CursorMismatch.into());
                }
                Some((frozen_sort, p.position()?))
            }
        };

        let view = self.cache.lenses.get(&conn, &self.cache.search).await;
        // Plan: next_airing always walks the schedule index; otherwise the
        // first driver whose bounded set fits, else a walk.
        let mut driver: Option<(DriverKind, Vec<i64>)> = None;
        if requested != LensSort::NextAiring {
            for kind in drivers(q) {
                let ids = match &view {
                    Some(view) => view.probe(q, kind, limits.driver_cap, &mut stats),
                    None => {
                        probe_driver(q, kind, limits.driver_cap, &mut stmts, &mut stats).await?
                    }
                };
                if let Some(ids) = ids {
                    driver = Some((kind, ids));
                    break;
                }
            }
        }
        let effective = match &start {
            Some((frozen, _)) => *frozen,
            None if requested == LensSort::Relevance => {
                if q.has_positive_tags() && driver.is_some() {
                    LensSort::Relevance
                } else {
                    LensSort::YearDesc
                }
            }
            None => requested,
        };
        if effective == LensSort::Relevance && driver.is_none() {
            return Err(LensError::StaleCursor.into());
        }
        let position = start.as_ref().map(|(_, p)| p);
        let out = match driver {
            Some((kind, ids)) => {
                stats.plan = format!("driver:{}", kind.name());
                let rows = match &view {
                    Some(view) => view.materialize(q, kind, effective, &ids, &mut stats),
                    None => materialize(q, kind, effective, &ids, &mut stmts, &mut stats).await?,
                };
                run_driver(q, effective, position, rows)
            }
            None => {
                run_walk(
                    q,
                    effective,
                    position,
                    limits.visit_budget,
                    &mut stmts,
                    &mut stats,
                    view.as_deref(),
                )
                .await?
            }
        };
        let ids: Vec<i64> = out.rows.iter().map(|r| r.id).collect();
        let items = match &view {
            Some(view) => view.hydrate(q, &ids, &mut stats),
            None => hydrate(q, &ids, &mut stmts, &mut stats).await?,
        };
        let next_cursor = match &out.resume {
            Some(at) if out.has_more => {
                let k = match key {
                    Some(k) => k,
                    None => cursor_key(&conn).await?,
                };
                let frozen = resolved.season_default;
                Some(cursor::encode(
                    &k,
                    &CursorPayload::new(
                        cursor::fingerprint(asked, effective),
                        effective,
                        at,
                        frozen,
                    ),
                ))
            }
            _ => None,
        };
        drop(stmts);
        drop(conn);
        let mut applied = asked.clone();
        applied.cursor = None;
        Ok((
            DiscoveryPage {
                items,
                has_more: out.has_more,
                next_cursor,
                total_estimate: out.total,
                partial: out.partial,
                applied_lens: AppliedLens {
                    preset: resolved.preset,
                    query: applied,
                    effective_sort: effective,
                },
            },
            stats,
        ))
    }

    /// Replace the schedule rows of these works (an empty schedule deletes
    /// the row) in one transaction. Returns rows written or removed.
    pub async fn upsert_work_schedules(&self, schedules: &[WorkSchedule]) -> Result<u64> {
        self.lens_write_tx("upsert work schedules", async |conn: &Connection| {
            let mut n = 0;
            for s in schedules {
                n += write_schedule(conn, s).await?;
            }
            Ok(n)
        })
        .await
    }

    pub async fn work_schedule(&self, work_id: i64) -> Result<Option<WorkSchedule>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .prepare_cached(
                "SELECT season, season_year, next_airing_at, next_episode FROM work_schedule WHERE work_id = ?1",
            )
            .await?
            .query((work_id,))
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        Ok(Some(WorkSchedule {
            work_id,
            season: text_of(&row.get_value(0)?).and_then(|s| AnimeSeason::parse(&s)),
            season_year: opt_int_of(&row.get_value(1)?).and_then(|v| u16::try_from(v).ok()),
            next_airing_at: opt_int_of(&row.get_value(2)?),
            next_episode: opt_int_of(&row.get_value(3)?).and_then(|v| u32::try_from(v).ok()),
        }))
    }

    pub async fn clear_work_schedule(&self, work_id: i64) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let n = conn
            .execute("DELETE FROM work_schedule WHERE work_id = ?1", (work_id,))
            .await?;
        Ok(n > 0)
    }

    /// Display name recorded for one studio graph entity (`anilist:studio:569`).
    pub async fn studio_name(&self, entity_id: &str) -> Result<Option<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .prepare_cached(
                "SELECT metadata_json FROM entity_edges INDEXED BY idx_entity_edges_dst \
                 WHERE dst_kind = 'studio' AND dst_id = ?1 AND edge_kind = 'produced_by' LIMIT 1",
            )
            .await?
            .query((entity_id.to_string(),))
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let meta_raw = text_of(&row.get_value(0)?).unwrap_or_default();
        Ok(serde_json::from_str::<serde_json::Value>(&meta_raw)
            .ok()
            .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
            .filter(|s| !s.trim().is_empty()))
    }

    /// Top animation studios ordered by anime work count (index-pinned on
    /// `idx_entity_edges_dst`, filtered and aggregated in SQL). Returns
    /// `(entity_id, display_name, work_count)`.
    pub async fn top_anime_studios(&self, limit: usize) -> Result<Vec<(String, String, u64)>> {
        let cap = limit.clamp(1, 24) as i64;
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .prepare_cached(
                "SELECT e.dst_id, MAX(e.metadata_json), COUNT(*) AS cnt \
                 FROM entity_edges AS e INDEXED BY idx_entity_edges_dst \
                 JOIN works AS w ON w.work_id = CAST(e.src_id AS INTEGER) \
                 WHERE e.dst_kind = 'studio' AND e.edge_kind = 'produced_by' \
                   AND e.src_kind = 'work' AND w.domain = 'anime' \
                 GROUP BY e.dst_id \
                 ORDER BY cnt DESC, e.dst_id ASC \
                 LIMIT ?1",
            )
            .await?
            .query((cap,))
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let Some(studio_id) = text_of(&row.get_value(0)?) else {
                continue;
            };
            let meta_raw = text_of(&row.get_value(1)?).unwrap_or_default();
            let count = int_of(&row.get_value(2)?).unwrap_or(0).max(0) as u64;
            let name = serde_json::from_str::<serde_json::Value>(&meta_raw)
                .ok()
                .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| studio_id.clone());
            out.push((studio_id, name, count));
        }
        Ok(out)
    }
}

/// Replace (or, when empty, delete) one schedule row on `conn`.
async fn write_schedule(conn: &Connection, s: &WorkSchedule) -> Result<u64> {
    if s.is_empty() {
        return Ok(conn
            .prepare_cached("DELETE FROM work_schedule WHERE work_id = ?1")
            .await?
            .execute((s.work_id,))
            .await?);
    }
    let opt = |v: Option<i64>| v.map_or(TursoValue::Null, TursoValue::Integer);
    conn.prepare_cached(
            "INSERT INTO work_schedule (work_id, season, season_year, next_airing_at, next_episode, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (work_id) DO UPDATE SET season = excluded.season, \
             season_year = excluded.season_year, next_airing_at = excluded.next_airing_at, \
             next_episode = excluded.next_episode, updated_at = excluded.updated_at",
        )
        .await?
        .execute(vec![
            TursoValue::Integer(s.work_id),
            s.season
                .map_or(TursoValue::Null, |v| TursoValue::Text(v.as_str().into())),
            opt(s.season_year.map(i64::from)),
            opt(s.next_airing_at),
            opt(s.next_episode.map(i64::from)),
            TursoValue::Text(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)),
        ])
        .await
        .with_context(|| format!("failed to write the schedule of work {}", s.work_id))
}
