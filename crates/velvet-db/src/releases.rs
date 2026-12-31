//! Byte-truth tables (`docs/BYTE-TRUTH.md` §2.4, §4.2, §5):
//!
//! - `release_facts`: what a probed container actually holds, keyed `(info_hash, file_idx)`.
//! - `release_outcome`: per-device-model playback results that feed the ranker.
//! - `debrid_cache_state`: per-provider debrid cache answers with a TTL.
//!
//! Invariants every query here relies on:
//!
//! - `info_hash` is stored and looked up as `trim().to_ascii_lowercase()`.
//! - `file_idx` is an opaque `i64`: `>= 0` a torrent file index, `-1` the whole-torrent /
//!   single-file key, `<= -2` synthetic per-episode keys the brain derives for season packs.
//!   Nothing here clamps or filters it.
//! - Timestamps are RFC 3339 UTC with fixed millisecond precision and a `Z` suffix, clamped to
//!   years 0000..=9999. Every stored timestamp therefore has the same width, so SQL string
//!   comparison (`expires_at > ?`, `MAX(updated_at, ...)`) is chronological comparison.
//! - Reads skip malformed rows with a warning; one bad row never fails a batch.
//! - IN-list lookups bind fixed-width chunks of [`IN_CHUNK`] keys, padding the last chunk by
//!   repeating its final key, so every lookup of a kind reuses one cached prepared statement.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::sqlite::{Connection, Row, Value};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};

use super::VelvetDb;

/// Goose's VETO_OUTCOME_FAILED starts at the second consecutive decoder
/// failure. A network error neither adds to nor breaks the streak.
const DECODER_VETO: i64 = 2;

/// Keys bound per IN-list statement.
const IN_CHUNK: usize = 64;
/// Longest stored `device_model` / `last_error_code`, in characters.
const DEVICE_MODEL_MAX_CHARS: usize = 64;
const ERROR_CODE_MAX_CHARS: usize = 64;
const UNKNOWN_DEVICE_MODEL: &str = "unknown";
/// EWMA weight of the newest `drops_per_min` sample.
const DROPS_EWMA_ALPHA: f64 = 0.3;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS release_facts (
    info_hash TEXT NOT NULL,
    file_idx INTEGER NOT NULL DEFAULT -1,
    container TEXT NOT NULL,
    duration_ms INTEGER,
    vcodec TEXT,
    width INTEGER,
    height INTEGER,
    bit_depth INTEGER,
    fps_num INTEGER,
    fps_den INTEGER,
    hdr TEXT,
    dv_profile INTEGER,
    dv_bl_compat INTEGER,
    dv_has_el INTEGER NOT NULL DEFAULT 0,
    -- has_cues is tri-state: 1 = Cues present, 0 = verified absent, -1 = unknown
    -- (the probe never reached them). The column default stays 0 per spec; writers
    -- always store an explicit value.
    has_cues INTEGER NOT NULL DEFAULT 0,
    has_font_attachments INTEGER NOT NULL DEFAULT 0,
    attachment_bytes INTEGER NOT NULL DEFAULT 0,
    has_ordered_chapters INTEGER NOT NULL DEFAULT 0,
    os_file_hash TEXT,
    size_bytes INTEGER,
    audio_tracks_json TEXT NOT NULL DEFAULT '[]',
    sub_tracks_json TEXT NOT NULL DEFAULT '[]',
    -- Opaque evidence bitfield owned by the brain (1 = HDR evidence present, 2 = track
    -- inventory complete, 4 = stereoscopic 3D), so "unknown" is never read as a verified
    -- negative. A NULL hdr likewise means "no colour evidence".
    evidence INTEGER NOT NULL DEFAULT 0,
    probed_at TEXT NOT NULL,
    PRIMARY KEY (info_hash, file_idx)
);

CREATE TABLE IF NOT EXISTS release_outcome (
    info_hash TEXT NOT NULL,
    file_idx INTEGER NOT NULL DEFAULT -1,
    device_model TEXT NOT NULL,
    plays_ok INTEGER NOT NULL DEFAULT 0,
    decoder_fails INTEGER NOT NULL DEFAULT 0,
    network_fails INTEGER NOT NULL DEFAULT 0,
    last_ttff_ms INTEGER,
    avg_drops_pmin REAL,
    last_error_code TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (info_hash, file_idx, device_model)
);

CREATE TABLE IF NOT EXISTS debrid_cache_state (
    provider_id TEXT NOT NULL,
    info_hash TEXT NOT NULL,
    state TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    PRIMARY KEY (provider_id, info_hash)
);
CREATE INDEX IF NOT EXISTS idx_debrid_cache_state_hash ON debrid_cache_state(info_hash);
"#;

const FACTS_COLS: &str = "info_hash, file_idx, container, duration_ms, vcodec, width, height, \
    bit_depth, fps_num, fps_den, hdr, dv_profile, dv_bl_compat, dv_has_el, has_cues, \
    has_font_attachments, attachment_bytes, has_ordered_chapters, os_file_hash, size_bytes, \
    audio_tracks_json, sub_tracks_json, evidence, probed_at";

const OUTCOME_COLS: &str = "info_hash, file_idx, device_model, plays_ok, decoder_fails, \
    network_fails, last_ttff_ms, avg_drops_pmin, last_error_code, updated_at";

const CACHE_COLS: &str = "provider_id, info_hash, state, observed_at, expires_at";

/// Facts are immutable per file, but a probe that finishes late must not clobber a newer
/// one: the newest `probed_at` wins (ties re-apply, so replays are idempotent).
static UPSERT_FACTS_SQL: LazyLock<String> = LazyLock::new(|| {
    let updates = FACTS_COLS
        .split(',')
        .map(str::trim)
        .filter(|col| !matches!(*col, "info_hash" | "file_idx"))
        .map(|col| format!("{col} = excluded.{col}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO release_facts ({FACTS_COLS}) VALUES ({}) \
         ON CONFLICT(info_hash, file_idx) DO UPDATE SET {updates} \
         WHERE excluded.probed_at >= release_facts.probed_at",
        placeholders(1, FACTS_COLS.split(',').count())
    )
});

static SELECT_FACTS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {FACTS_COLS} FROM release_facts WHERE info_hash IN ({})",
        placeholders(1, IN_CHUNK)
    )
});

/// Consolidate an old base32 outcome into its hex row on the first new report.
/// Lifetime counters are disjoint. An unambiguously newer success ends the
/// other spelling's streak. Ties and mixed histories that might have ended
/// with a network error cannot prove a reset. Match release_outcomes below.
const JOIN_LEGACY_OUTCOMES: &str = "
    INSERT INTO release_outcome
        (info_hash,file_idx,device_model,plays_ok,decoder_fails,network_fails,
         last_ttff_ms,avg_drops_pmin,last_error_code,updated_at)
    SELECT ?1,file_idx,device_model,plays_ok,decoder_fails,network_fails,
           last_ttff_ms,avg_drops_pmin,last_error_code,updated_at
    FROM release_outcome WHERE info_hash=?2 AND file_idx=?3 AND device_model=?4
    ON CONFLICT(info_hash,file_idx,device_model) DO UPDATE SET
        plays_ok = release_outcome.plays_ok + excluded.plays_ok,
        decoder_fails = CASE
            WHEN excluded.updated_at > release_outcome.updated_at
                AND excluded.plays_ok > 0 AND excluded.decoder_fails = 0
                AND excluded.network_fails = 0 THEN 0
            WHEN release_outcome.updated_at > excluded.updated_at
                AND release_outcome.plays_ok > 0 AND release_outcome.decoder_fails = 0
                AND release_outcome.network_fails = 0 THEN 0
            ELSE release_outcome.decoder_fails + excluded.decoder_fails END,
        network_fails = release_outcome.network_fails + excluded.network_fails,
        last_ttff_ms = CASE WHEN excluded.updated_at > release_outcome.updated_at
            THEN excluded.last_ttff_ms ELSE release_outcome.last_ttff_ms END,
        avg_drops_pmin = CASE WHEN excluded.updated_at > release_outcome.updated_at
            THEN excluded.avg_drops_pmin ELSE release_outcome.avg_drops_pmin END,
        last_error_code = CASE WHEN excluded.updated_at > release_outcome.updated_at
            THEN excluded.last_error_code ELSE release_outcome.last_error_code END,
        updated_at = MAX(release_outcome.updated_at,excluded.updated_at)";

/// One atomic statement: insert-or-increment, EWMA, and the post-update row via RETURNING.
/// `excluded.plays_ok` is 1 exactly for an Ok report: it resets the decoder-failure streak and
/// keeps the last failure code; a failure report (`plays_ok = 0`) replaces the code.
static RECORD_OUTCOME_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "INSERT INTO release_outcome ({OUTCOME_COLS}) VALUES ({}) \
         ON CONFLICT(info_hash, file_idx, device_model) DO UPDATE SET \
             plays_ok = release_outcome.plays_ok + excluded.plays_ok, \
             decoder_fails = CASE WHEN excluded.plays_ok = 1 THEN 0 \
                 ELSE release_outcome.decoder_fails + excluded.decoder_fails END, \
             network_fails = release_outcome.network_fails + excluded.network_fails, \
             last_ttff_ms = COALESCE(excluded.last_ttff_ms, release_outcome.last_ttff_ms), \
             avg_drops_pmin = CASE \
                 WHEN excluded.avg_drops_pmin IS NULL THEN release_outcome.avg_drops_pmin \
                 WHEN release_outcome.avg_drops_pmin IS NULL THEN excluded.avg_drops_pmin \
                 ELSE release_outcome.avg_drops_pmin \
                     + {DROPS_EWMA_ALPHA:?} * (excluded.avg_drops_pmin - release_outcome.avg_drops_pmin) \
             END, \
             last_error_code = CASE WHEN excluded.plays_ok = 0 \
                 THEN excluded.last_error_code ELSE release_outcome.last_error_code END, \
             updated_at = MAX(release_outcome.updated_at, excluded.updated_at) \
         RETURNING {OUTCOME_COLS}",
        placeholders(1, 10)
    )
});

static SELECT_OUTCOMES_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {OUTCOME_COLS} FROM release_outcome WHERE device_model = ?1 AND info_hash IN ({})",
        placeholders(2, IN_CHUNK)
    )
});

/// The newest observation wins, so a slow check that started earlier never overwrites a
/// fresher answer (ties re-apply: the later row in a batch wins). VALUES rows apply in order,
/// so the multi-row form keeps that rule for duplicate keys inside one statement.
fn upsert_cache_sql(rows: usize) -> String {
    let values = (0..rows)
        .map(|r| format!("({})", placeholders(r * 5 + 1, 5)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO debrid_cache_state ({CACHE_COLS}) VALUES {values} \
         ON CONFLICT(provider_id, info_hash) DO UPDATE SET \
             state = excluded.state, observed_at = excluded.observed_at, expires_at = excluded.expires_at \
         WHERE excluded.observed_at > debrid_cache_state.observed_at \
            OR (excluded.observed_at = debrid_cache_state.observed_at \
                AND debrid_cache_state.state != 'unknown')"
    )
}

/// Bulk cache upserts bind this many rows per statement; the tail goes row by row, so both
/// statements stay cached and no padding row is ever re-applied.
const CACHE_UPSERT_CHUNK: usize = 32;
static UPSERT_CACHE_ONE_SQL: LazyLock<String> = LazyLock::new(|| upsert_cache_sql(1));
static UPSERT_CACHE_BULK_SQL: LazyLock<String> =
    LazyLock::new(|| upsert_cache_sql(CACHE_UPSERT_CHUNK));

static SELECT_FRESH_CACHE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {CACHE_COLS} FROM debrid_cache_state WHERE info_hash IN ({}) AND expires_at > ?{}",
        placeholders(1, IN_CHUNK),
        IN_CHUNK + 1
    )
});

const DELETE_CACHE_SQL: &str =
    "DELETE FROM debrid_cache_state WHERE provider_id = ?1 AND info_hash = ?2";
const PRUNE_CACHE_SQL: &str = "DELETE FROM debrid_cache_state WHERE expires_at <= ?1";
const DELETE_READY_BEFORE_SQL: &str = "DELETE FROM debrid_cache_state \
     WHERE provider_id = ?1 AND info_hash = ?2 AND state = 'ready' AND observed_at < ?3";

/// Probed container facts for one file of a release.
///
/// `has_cues` is tri-state: `1` Cues present, `0` verified absent, `-1` unknown. Any other
/// value is stored as its sign. `hdr: None` means "no colour evidence", and `evidence` is an
/// opaque bitfield owned by the brain (1 = HDR evidence, 2 = track inventory complete,
/// 4 = stereoscopic 3D) that is stored and returned unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseFactsRow {
    pub info_hash: String,
    pub file_idx: i64,
    pub container: String,
    pub duration_ms: Option<i64>,
    pub vcodec: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub bit_depth: Option<i64>,
    pub fps_num: Option<i64>,
    pub fps_den: Option<i64>,
    pub hdr: Option<String>,
    pub dv_profile: Option<i64>,
    pub dv_bl_compat: Option<i64>,
    pub dv_has_el: bool,
    pub has_cues: i64,
    pub has_font_attachments: bool,
    pub attachment_bytes: i64,
    pub has_ordered_chapters: bool,
    pub os_file_hash: Option<String>,
    pub size_bytes: Option<i64>,
    pub audio_tracks_json: String,
    pub sub_tracks_json: String,
    pub evidence: i64,
    pub probed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaybackOutcomeKind {
    Ok,
    DecoderError,
    NetworkError,
}

impl PlaybackOutcomeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::DecoderError => "decoder_error",
            Self::NetworkError => "network_error",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ok" => Some(Self::Ok),
            "decoder_error" => Some(Self::DecoderError),
            "network_error" => Some(Self::NetworkError),
            _ => None,
        }
    }
}

/// One playback result reported by a TV.
///
/// `ttff_ms` counts only on [`PlaybackOutcomeKind::Ok`] and `error_code` only on failures;
/// `drops_per_min` feeds the EWMA on any kind. Negative or non-finite measurements are ignored.
#[derive(Debug, Clone, PartialEq)]
pub struct OutcomeReport {
    pub info_hash: String,
    pub file_idx: i64,
    pub device_model: String,
    pub kind: PlaybackOutcomeKind,
    pub ttff_ms: Option<i64>,
    pub drops_per_min: Option<f64>,
    pub error_code: Option<String>,
    pub at: DateTime<Utc>,
}

/// Aggregated outcomes for `(info_hash, file_idx, device_model)`.
///
/// `plays_ok` and `network_fails` are lifetime counts. `decoder_fails` is a streak: decoder
/// errors since the last Ok report (an Ok resets it to 0; a network error never touches it), so
/// a later successful play clears a decoder veto. `last_ttff_ms` is the newest Ok report's TTFF that carried one,
/// `last_error_code` the newest failure's code (`None` when that failure carried none), and
/// `avg_drops_pmin` an EWMA (alpha 0.3, first sample taken as-is), all in arrival order.
/// `updated_at` never moves backwards.
#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseOutcomeRow {
    pub info_hash: String,
    pub file_idx: i64,
    pub device_model: String,
    pub plays_ok: i64,
    pub decoder_fails: i64,
    pub network_fails: i64,
    pub last_ttff_ms: Option<i64>,
    pub avg_drops_pmin: Option<f64>,
    pub last_error_code: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CacheState {
    Ready,
    Pending,
    Unavailable,
    Unknown,
}

impl CacheState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Pending => "pending",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ready" => Some(Self::Ready),
            "pending" => Some(Self::Pending),
            "unavailable" => Some(Self::Unavailable),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// One provider's cache answer for a hash. Fresh while `expires_at > now`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheStateRow {
    pub provider_id: String,
    pub info_hash: String,
    pub state: CacheState,
    pub observed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Read the same proof as release_facts within the outcome transaction.
/// Prefer canonical hex when the two spellings have equal probe times.
async fn synthetic_file_size(
    conn: &Connection,
    hash: &str,
    alias: Option<&str>,
    file: i64,
) -> Result<Option<u64>> {
    let mut rows = conn
        .prepare_cached(
            "SELECT size_bytes FROM release_facts WHERE file_idx=?1 AND info_hash IN (?2,?3)
             ORDER BY probed_at DESC, length(info_hash) DESC LIMIT 1",
        )
        .await?
        .query((file, hash, alias.unwrap_or(hash)))
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(row
        .get::<Option<i64>>(0)?
        .and_then(|n| u64::try_from(n).ok()))
}

/// Create the byte-truth tables. Idempotent; called at the end of `VelvetDb::migrate`.
pub(crate) async fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)
        .await
        .context("failed to migrate byte-truth tables")?;
    // `evidence` joined the table after its first cut; databases created before then gain it
    // here (appended, which is harmless: every query names its columns).
    let mut columns = conn.query("PRAGMA table_info(release_facts)", ()).await?;
    let mut has_evidence = false;
    while let Some(row) = columns.next().await? {
        has_evidence |= row.get::<String>(1)? == "evidence";
    }
    drop(columns);
    if !has_evidence {
        conn.execute(
            "ALTER TABLE release_facts ADD COLUMN evidence INTEGER NOT NULL DEFAULT 0",
            (),
        )
        .await
        .context("failed to add release_facts.evidence")?;
    }
    Ok(())
}

impl VelvetDb {
    /// Insert or replace the facts for `(info_hash, file_idx)`. A row with an older
    /// `probed_at` than the stored one is ignored.
    pub async fn upsert_release_facts(&self, row: &ReleaseFactsRow) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        let mut stmt = facts_upsert(&conn);
        write_facts(&mut stmt, row).await.map(|_| ())
    }

    /// Facts for every requested `(info_hash, file_idx)` that has them, keyed by the
    /// normalized key (lowercase hash, `file_idx` as given). Misses are absent.
    pub async fn release_facts(
        &self,
        keys: &[(String, i64)],
    ) -> Result<HashMap<(String, i64), ReleaseFactsRow>> {
        let lookup = EvidenceKeys::new(keys);
        if lookup.hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = {
            let conn = self.lock_conn().await?;
            query_in_chunks(&conn, &SELECT_FACTS_SQL, &[], &lookup.hashes, &[])
                .await
                .context("failed to read release facts")?
        };
        let mut out: HashMap<FileKey, ReleaseFactsRow> =
            HashMap::with_capacity(lookup.wanted.len());
        for row in rows {
            for key in lookup.requested(&row) {
                match row_to_facts(&row) {
                    Ok(facts) => {
                        // Prefer hex on equal timestamps regardless of query order.
                        if out.get(&key).is_none_or(|old| {
                            (facts.probed_at, facts.info_hash.len())
                                > (old.probed_at, old.info_hash.len())
                        }) {
                            out.insert(key, facts);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "skipping malformed release_facts row")
                    }
                }
            }
        }
        for ((hash, _), row) in &mut out {
            row.info_hash.clone_from(hash);
        }
        Ok(out)
    }

    /// Fold one playback report into its `(info_hash, file_idx, device_model)` row
    /// in a single transaction and return the updated aggregates.
    pub async fn record_release_outcome(
        &self,
        report: &OutcomeReport,
    ) -> Result<ReleaseOutcomeRow> {
        self.record_release_outcome_with_radar(report)
            .await
            .map(|(row, _)| row)
    }

    /// Commit a changed decoder veto and the withdrawal of dependent Radar
    /// results together. Some(empty) still fences a first scan in flight.
    pub async fn record_release_outcome_with_radar(
        &self,
        report: &OutcomeReport,
    ) -> Result<(ReleaseOutcomeRow, Option<Vec<crate::radar::Withdrawal>>)> {
        let info_hash = normalize_info_hash(&report.info_hash);
        if info_hash.is_empty() {
            bail!("playback outcome is missing an info hash");
        }
        let is_ok = report.kind == PlaybackOutcomeKind::Ok;
        let ttff_ms = if is_ok {
            report.ttff_ms.filter(|ms| *ms >= 0)
        } else {
            None
        };
        let error_code = if is_ok {
            None
        } else {
            normalize_error_code(report.error_code.as_deref())
        };
        let drops = report.drops_per_min.filter(|d| d.is_finite() && *d >= 0.0);
        let model = normalize_device_model(&report.device_model);
        let (key, legacy) = match alternate_btih(&info_hash) {
            Some(hex) if info_hash.len() == 32 => (hex, Some(info_hash.clone())),
            alias => (info_hash.clone(), alias),
        };
        let params: Vec<Value> = vec![
            Value::Text(key.clone()),
            Value::Integer(report.file_idx),
            Value::Text(model.clone()),
            Value::Integer(i64::from(is_ok)),
            Value::Integer(i64::from(report.kind == PlaybackOutcomeKind::DecoderError)),
            Value::Integer(i64::from(report.kind == PlaybackOutcomeKind::NetworkError)),
            ttff_ms.into(),
            drops.into(),
            error_code.into(),
            Value::Text(fmt_ts(report.at)),
        ];
        self.write_tx("combining playback outcomes", async move |conn| {
            if let Some(ref base32) = legacy {
                let changed = conn.prepare_cached(JOIN_LEGACY_OUTCOMES).await?
                    .execute((key.as_str(), base32.as_str(), report.file_idx, model.as_str())).await?;
                if changed != 0 {
                    conn.execute("DELETE FROM release_outcome WHERE info_hash=?1 AND file_idx=?2 AND device_model=?3",
                        (base32.as_str(), report.file_idx, model.as_str())).await?;
                }
            }
            // Only success discards the old streak. Read it after joining
            // legacy BTIH spellings and under the same writer transaction.
            let recovered = is_ok && conn.prepare_cached(
                "SELECT 1 FROM release_outcome WHERE info_hash=?1 AND file_idx=?2
                 AND device_model=?3 AND decoder_fails>=?4",
            ).await?
                .query((key.as_str(), report.file_idx, model.as_str(), DECODER_VETO))
                .await?.next().await?.is_some();
            let mut stmt = conn.prepare_cached(RECORD_OUTCOME_SQL.as_str()).await?;
            let mut rows = stmt
                .query(params)
                .await
                .context("failed to record playback outcome")?;
            let first = rows
                .next()
                .await
                .context("failed to record playback outcome")?;
            // Drain so the statement runs to completion and the write commits.
            while rows.next().await?.is_some() {}
            drop(rows);
            let row = first.ok_or_else(|| anyhow!("playback outcome upsert returned no row"))?;
            let mut result = row_to_outcome(&row).context("stored release_outcome row is malformed")?;
            result.info_hash = info_hash;
            let vetoed = report.kind == PlaybackOutcomeKind::DecoderError
                && result.decoder_fails == DECODER_VETO;
            let changed = if vetoed || recovered {
                let bytes = if report.file_idx >= 0 {
                    // An explicit index already identifies the file.
                    Some(0)
                } else {
                    synthetic_file_size(conn, &key, legacy.as_deref(), report.file_idx).await?
                };
                Some(if let Some(bytes) = bytes {
                    let tag = crate::radar::decoder_tag(&model, &key, report.file_idx, bytes);
                    crate::radar::withdraw_decoder(conn, &tag).await?
                } else {
                    Vec::new()
                })
            } else {
                None
            };
            Ok((result, changed))
        }).await
    }

    /// Outcome rows for one device model (normalized like reports), keyed by the normalized
    /// `(info_hash, file_idx)`. Misses are absent.
    pub async fn release_outcomes(
        &self,
        device_model: &str,
        keys: &[(String, i64)],
    ) -> Result<HashMap<(String, i64), ReleaseOutcomeRow>> {
        let lookup = EvidenceKeys::new(keys);
        if lookup.hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let model = [Value::Text(normalize_device_model(device_model))];
        let rows = {
            let conn = self.lock_conn().await?;
            query_in_chunks(&conn, &SELECT_OUTCOMES_SQL, &model, &lookup.hashes, &[])
                .await
                .context("failed to read release outcomes")?
        };
        let mut out: HashMap<FileKey, ReleaseOutcomeRow> =
            HashMap::with_capacity(lookup.wanted.len());
        for row in rows {
            for key in lookup.requested(&row) {
                let mut next = match row_to_outcome(&row) {
                    Ok(outcome) => outcome,
                    Err(err) => {
                        tracing::warn!(error = %err, "skipping malformed release_outcome row");
                        continue;
                    }
                };
                if let Some(old) = out.get_mut(&key) {
                    // Counts are disjoint. The most recent row owns gauges and
                    // last-error metadata, which cannot be replayed from totals.
                    if (next.updated_at, next.info_hash.len())
                        > (old.updated_at, old.info_hash.len())
                    {
                        std::mem::swap(&mut next, old);
                    }
                    // After the swap, old is the newest row. As in
                    // JOIN_LEGACY_OUTCOMES, check it before adding lifetime totals.
                    let reset = old.updated_at > next.updated_at
                        && old.plays_ok > 0
                        && old.decoder_fails == 0
                        && old.network_fails == 0;
                    if !reset {
                        old.decoder_fails = old.decoder_fails.saturating_add(next.decoder_fails);
                    }
                    old.plays_ok = old.plays_ok.saturating_add(next.plays_ok);
                    old.network_fails = old.network_fails.saturating_add(next.network_fails);
                } else {
                    out.insert(key, next);
                }
            }
        }
        for ((hash, _), row) in &mut out {
            row.info_hash.clone_from(hash);
        }
        Ok(out)
    }

    /// Upsert cache answers in one transaction. Rows with a blank provider or hash are skipped
    /// with a warning; for an existing key the newest `observed_at` wins.
    pub async fn upsert_debrid_cache_states(&self, rows: &[CacheStateRow]) -> Result<()> {
        let mut batch = Vec::with_capacity(rows.len());
        for row in rows {
            let provider_id = row.provider_id.trim();
            let info_hash = normalize_info_hash(&row.info_hash);
            if provider_id.is_empty() || info_hash.is_empty() {
                tracing::warn!(
                    provider_id = %row.provider_id,
                    info_hash = %row.info_hash,
                    "skipping debrid cache state with a blank provider or hash"
                );
                continue;
            }
            batch.push([
                Value::Text(provider_id.to_string()),
                Value::Text(info_hash),
                Value::Text(row.state.as_str().to_string()),
                Value::Text(fmt_ts(row.observed_at)),
                Value::Text(fmt_ts(row.expires_at)),
            ]);
        }
        if batch.is_empty() {
            return Ok(());
        }
        self.write_tx("failed to commit debrid cache states", async move |conn| {
            let full_chunks = batch.len() / CACHE_UPSERT_CHUNK;
            let mut rows = batch.into_iter();
            if full_chunks > 0 {
                let mut bulk = conn.prepare_cached(UPSERT_CACHE_BULK_SQL.as_str()).await?;
                for _ in 0..full_chunks {
                    let params: Vec<Value> =
                        rows.by_ref().take(CACHE_UPSERT_CHUNK).flatten().collect();
                    bulk.execute(params).await?;
                }
            }
            if rows.len() > 0 {
                let mut one = conn.prepare_cached(UPSERT_CACHE_ONE_SQL.as_str()).await?;
                for row in rows {
                    one.execute(row).await?;
                }
            }
            Ok(())
        })
        .await
        .context("failed to upsert debrid cache states")
    }

    /// Unexpired (`expires_at > now`) cache answers for the given hashes, every provider,
    /// ordered by `(info_hash, provider_id)`. Hashes are normalized and deduplicated.
    pub async fn fresh_debrid_cache_states(
        &self,
        hashes: &[String],
        now: DateTime<Utc>,
    ) -> Result<Vec<CacheStateRow>> {
        let mut seen = HashSet::with_capacity(hashes.len());
        let unique: Vec<String> = hashes
            .iter()
            .map(|h| normalize_info_hash(h))
            .filter(|h| !h.is_empty() && seen.insert(h.clone()))
            .collect();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        let now = [Value::Text(fmt_ts(now))];
        let rows = {
            let conn = self.lock_conn().await?;
            query_in_chunks(&conn, &SELECT_FRESH_CACHE_SQL, &[], &unique, &now)
                .await
                .context("failed to read debrid cache states")?
        };
        let mut out: Vec<CacheStateRow> = rows
            .iter()
            .filter_map(|row| match row_to_cache_state(row) {
                Ok(state) => Some(state),
                Err(err) => {
                    tracing::warn!(error = %err, "skipping malformed debrid_cache_state row");
                    None
                }
            })
            .collect();
        out.sort_unstable_by(|a, b| {
            (a.info_hash.as_str(), a.provider_id.as_str())
                .cmp(&(b.info_hash.as_str(), b.provider_id.as_str()))
        });
        // The primary key makes rows unique; this only guards against an IN-list
        // implementation that would emit a row once per padded duplicate key.
        out.dedup_by(|a, b| a.info_hash == b.info_hash && a.provider_id == b.provider_id);
        Ok(out)
    }

    /// Drop a provider's `ready` row for a hash only if it was observed before
    /// `before` (a failed resolve started then). A newer observation survives,
    /// and the check and the delete are one statement. Returns rows removed.
    pub async fn delete_ready_debrid_cache_state_before(
        &self,
        provider_id: &str,
        info_hash: &str,
        before: DateTime<Utc>,
    ) -> Result<u64> {
        let params = (
            provider_id.trim().to_string(),
            normalize_info_hash(info_hash),
            fmt_ts(before),
        );
        let conn = self.lock_write_conn().await?;
        let mut stmt = conn.prepare_cached(DELETE_READY_BEFORE_SQL).await?;
        let removed = stmt
            .execute(params)
            .await
            .context("failed to delete stale debrid cache state")?;
        Ok(removed)
    }

    /// Forget one provider's answer for a hash (a failed resolve clears its `ready` row).
    pub async fn delete_debrid_cache_state(
        &self,
        provider_id: &str,
        info_hash: &str,
    ) -> Result<()> {
        let params = (
            provider_id.trim().to_string(),
            normalize_info_hash(info_hash),
        );
        let conn = self.lock_write_conn().await?;
        let mut stmt = conn.prepare_cached(DELETE_CACHE_SQL).await?;
        stmt.execute(params)
            .await
            .context("failed to delete debrid cache state")?;
        Ok(())
    }

    /// A supplier or account changed. Only these short-lived observations
    /// are account-dependent, never the file facts or playback history.
    pub async fn clear_debrid_cache_states(&self) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute("DELETE FROM debrid_cache_state", ())
            .await
            .context("failed to clear debrid cache states")?;
        Ok(())
    }

    /// Delete every expired row (`expires_at <= now`, exactly the rows
    /// [`Self::fresh_debrid_cache_states`] treats as stale) and return how many went.
    pub async fn prune_debrid_cache_states(&self, now: DateTime<Utc>) -> Result<u64> {
        let now = fmt_ts(now);
        let conn = self.lock_write_conn().await?;
        let mut stmt = conn.prepare_cached(PRUNE_CACHE_SQL).await?;
        stmt.execute((now,))
            .await
            .context("failed to prune debrid cache states")
    }
}

/// An inventory update can retain a concurrently saved playback hash
/// for the same revision. Retain its richer facts as well. A revision
/// change clears the hash in local_files before writing new scan facts.
/// In that case the old revision's timestamp no longer orders the probes.
pub(crate) fn scan_facts_upsert(conn: &Connection) -> crate::InventoryWrite<'_> {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        format!(
            "{} AND (excluded.os_file_hash IS NOT NULL OR release_facts.os_file_hash IS NULL)
             OR NOT EXISTS (SELECT 1 FROM local_files
                            WHERE uid=excluded.info_hash AND os_hash IS NOT NULL)",
            UPSERT_FACTS_SQL.as_str()
        )
    });
    crate::InventoryWrite::new(conn, SQL.as_str())
}

/// Reuse the upsert within each bulk inventory transaction.
pub(crate) fn facts_upsert(conn: &Connection) -> crate::InventoryWrite<'_> {
    crate::InventoryWrite::new(conn, UPSERT_FACTS_SQL.as_str())
}

/// Returns `true` when the row was inserted or updated (i.e. `probed_at` won).
pub(crate) async fn write_facts(
    stmt: &mut crate::InventoryWrite<'_>,
    row: &ReleaseFactsRow,
) -> Result<bool> {
    let changed = stmt
        .execute(facts_params(row)?)
        .await
        .context("failed to upsert release facts")?;
    Ok(changed > 0)
}

fn facts_params(row: &ReleaseFactsRow) -> Result<Vec<Value>> {
    let info_hash = normalize_info_hash(&row.info_hash);
    if info_hash.is_empty() {
        bail!("release facts are missing an info hash");
    }
    Ok(vec![
        Value::Text(info_hash),
        Value::Integer(row.file_idx),
        Value::Text(row.container.clone()),
        row.duration_ms.into(),
        row.vcodec.clone().into(),
        row.width.into(),
        row.height.into(),
        row.bit_depth.into(),
        row.fps_num.into(),
        row.fps_den.into(),
        row.hdr.clone().into(),
        row.dv_profile.into(),
        row.dv_bl_compat.into(),
        Value::Integer(i64::from(row.dv_has_el)),
        Value::Integer(row.has_cues.signum()),
        Value::Integer(i64::from(row.has_font_attachments)),
        Value::Integer(row.attachment_bytes),
        Value::Integer(i64::from(row.has_ordered_chapters)),
        row.os_file_hash.clone().into(),
        row.size_bytes.into(),
        Value::Text(normalize_tracks_json(
            &row.audio_tracks_json,
            "audio_tracks_json",
        )?),
        Value::Text(normalize_tracks_json(
            &row.sub_tracks_json,
            "sub_tracks_json",
        )?),
        Value::Integer(row.evidence),
        Value::Text(fmt_ts(row.probed_at)),
    ])
}

/// Run `sql` once per fixed-width chunk of `keys`, binding `prefix ++ chunk ++ suffix`, and
/// collect every row. Rows are parsed by the caller after the connection mutex is released.
async fn query_in_chunks(
    conn: &Connection,
    sql: &str,
    prefix: &[Value],
    keys: &[String],
    suffix: &[Value],
) -> Result<Vec<Row>> {
    let mut stmt = conn.prepare_cached(sql).await?;
    let mut out = Vec::new();
    for chunk in keys.chunks(IN_CHUNK) {
        let mut params = Vec::with_capacity(prefix.len() + IN_CHUNK + suffix.len());
        params.extend_from_slice(prefix);
        params.extend(chunk.iter().cloned().map(Value::Text));
        // `chunks` never yields an empty slice.
        let last = &chunk[chunk.len() - 1];
        params.extend(std::iter::repeat_n(
            Value::Text(last.clone()),
            IN_CHUNK - chunk.len(),
        ));
        params.extend_from_slice(suffix);
        let mut rows = stmt.query(params).await?;
        while let Some(row) = rows.next().await? {
            out.push(row);
        }
    }
    Ok(out)
}

type FileKey = (String, i64);

/// Facts and playback outcomes describe the same file even when an addon
/// spells its BTIH differently. Query both forms in the same batch and
/// project only the requested keys. Cache rows keep their provider spelling.
struct EvidenceKeys {
    hashes: Vec<String>,
    wanted: HashSet<FileKey>,
    aliases: HashMap<String, String>,
}

impl EvidenceKeys {
    fn new(keys: &[FileKey]) -> Self {
        let mut wanted = HashSet::with_capacity(keys.len());
        let mut hashes = Vec::with_capacity(keys.len());
        let mut seen = HashSet::with_capacity(keys.len());
        let mut aliases = HashMap::new();
        for (hash, idx) in keys {
            let hash = normalize_info_hash(hash);
            if hash.is_empty() {
                continue;
            }
            if seen.insert(hash.clone()) {
                hashes.push(hash.clone());
                if let Some(other) = alternate_btih(&hash) {
                    hashes.push(other.clone());
                    seen.insert(other.clone());
                    aliases.insert(hash.clone(), other.clone());
                    aliases.insert(other, hash.clone());
                }
            }
            wanted.insert((hash, *idx));
        }
        Self {
            hashes,
            wanted,
            aliases,
        }
    }

    /// Each stored row contributes at most once per requested spelling. The
    /// SQL query binds whole hashes, so other files from a pack are skipped.
    fn requested(&self, row: &Row) -> impl Iterator<Item = FileKey> {
        let keys = match (row.get::<String>(0), row.get::<i64>(1)) {
            (Ok(hash), Ok(idx)) => {
                let other = self.aliases.get(&hash).map(|alias| (alias.clone(), idx));
                [Some((hash, idx)), other]
            }
            _ => {
                tracing::warn!("skipping release row with a malformed info_hash/file_idx key");
                [None, None]
            }
        };
        keys.into_iter()
            .flatten()
            .filter(|key| self.wanted.contains(key))
    }
}

/// Alternate lowercase spelling of a normalized BTIH, for file evidence
/// and invalidating rankings that used the other spelling.
pub fn alternate_btih(hash: &str) -> Option<String> {
    use data_encoding::{BASE32_NOPAD, HEXLOWER};
    match hash.len() {
        40 => Some(
            BASE32_NOPAD
                .encode(&HEXLOWER.decode(hash.as_bytes()).ok()?)
                .to_ascii_lowercase(),
        ),
        32 => Some(
            HEXLOWER.encode(
                &BASE32_NOPAD
                    .decode(hash.to_ascii_uppercase().as_bytes())
                    .ok()?,
            ),
        ),
        _ => None,
    }
}

fn row_to_facts(row: &Row) -> Result<ReleaseFactsRow> {
    Ok(ReleaseFactsRow {
        info_hash: row.get(0).context("info_hash")?,
        file_idx: row.get(1).context("file_idx")?,
        container: row.get(2).context("container")?,
        duration_ms: row.get(3).context("duration_ms")?,
        vcodec: row.get(4).context("vcodec")?,
        width: row.get(5).context("width")?,
        height: row.get(6).context("height")?,
        bit_depth: row.get(7).context("bit_depth")?,
        fps_num: row.get(8).context("fps_num")?,
        fps_den: row.get(9).context("fps_den")?,
        hdr: row.get(10).context("hdr")?,
        dv_profile: row.get(11).context("dv_profile")?,
        dv_bl_compat: row.get(12).context("dv_bl_compat")?,
        dv_has_el: row.get::<i64>(13).context("dv_has_el")? != 0,
        has_cues: row.get::<i64>(14).context("has_cues")?.signum(),
        has_font_attachments: row.get::<i64>(15).context("has_font_attachments")? != 0,
        attachment_bytes: row.get(16).context("attachment_bytes")?,
        has_ordered_chapters: row.get::<i64>(17).context("has_ordered_chapters")? != 0,
        os_file_hash: row.get(18).context("os_file_hash")?,
        size_bytes: row.get(19).context("size_bytes")?,
        audio_tracks_json: row.get(20).context("audio_tracks_json")?,
        sub_tracks_json: row.get(21).context("sub_tracks_json")?,
        evidence: row.get(22).context("evidence")?,
        probed_at: parse_ts(&row.get::<String>(23).context("probed_at")?).context("probed_at")?,
    })
}

fn row_to_outcome(row: &Row) -> Result<ReleaseOutcomeRow> {
    Ok(ReleaseOutcomeRow {
        info_hash: row.get(0).context("info_hash")?,
        file_idx: row.get(1).context("file_idx")?,
        device_model: row.get(2).context("device_model")?,
        plays_ok: row.get(3).context("plays_ok")?,
        decoder_fails: row.get(4).context("decoder_fails")?,
        network_fails: row.get(5).context("network_fails")?,
        last_ttff_ms: row.get(6).context("last_ttff_ms")?,
        avg_drops_pmin: row.get(7).context("avg_drops_pmin")?,
        last_error_code: row.get(8).context("last_error_code")?,
        updated_at: parse_ts(&row.get::<String>(9).context("updated_at")?).context("updated_at")?,
    })
}

fn row_to_cache_state(row: &Row) -> Result<CacheStateRow> {
    let raw_state: String = row.get(2).context("state")?;
    Ok(CacheStateRow {
        provider_id: row.get(0).context("provider_id")?,
        info_hash: row.get(1).context("info_hash")?,
        state: CacheState::parse(&raw_state)
            .ok_or_else(|| anyhow!("unknown cache state {raw_state:?}"))?,
        observed_at: parse_ts(&row.get::<String>(3).context("observed_at")?)
            .context("observed_at")?,
        expires_at: parse_ts(&row.get::<String>(4).context("expires_at")?).context("expires_at")?,
    })
}

/// `?start, ?start+1, ...` (`count` placeholders).
fn placeholders(start: usize, count: usize) -> String {
    (start..start + count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn normalize_info_hash(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Trimmed, at most 64 characters, `"unknown"` when blank.
pub(crate) fn normalize_device_model(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        UNKNOWN_DEVICE_MODEL.to_string()
    } else {
        cap_chars(trimmed, DEVICE_MODEL_MAX_CHARS)
    }
}

/// Trimmed, at most 64 characters, `None` when blank.
fn normalize_error_code(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| cap_chars(trimmed, ERROR_CODE_MAX_CHARS))
}

/// First `max` characters (never splitting one), with whitespace exposed by the cut trimmed
/// so normalization stays idempotent. `s` must already be trimmed.
fn cap_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((end, _)) => s[..end].trim_end().to_string(),
        None => s.to_string(),
    }
}

/// Blank means "no tracks" (`[]`); anything else must be a JSON array.
fn normalize_tracks_json(raw: &str, column: &'static str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok("[]".to_string());
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Array(_)) => Ok(trimmed.to_string()),
        Ok(_) => bail!("{column} must be a JSON array"),
        Err(err) => Err(anyhow::Error::new(err).context(format!("{column} is not valid JSON"))),
    }
}

static TS_MIN: LazyLock<DateTime<Utc>> = LazyLock::new(|| {
    NaiveDate::from_ymd_opt(0, 1, 1)
        .and_then(|d| d.and_hms_milli_opt(0, 0, 0, 0))
        .expect("valid minimum timestamp")
        .and_utc()
});
static TS_MAX: LazyLock<DateTime<Utc>> = LazyLock::new(|| {
    NaiveDate::from_ymd_opt(9999, 12, 31)
        .and_then(|d| d.and_hms_milli_opt(23, 59, 59, 999))
        .expect("valid maximum timestamp")
        .and_utc()
});

/// Fixed-width RFC 3339 (`YYYY-MM-DDTHH:MM:SS.mmmZ`). Clamping to four-digit years and
/// truncating to milliseconds are both monotone, so stored order equals time order.
pub(crate) fn fmt_ts(at: DateTime<Utc>) -> String {
    at.clamp(*TS_MIN, *TS_MAX)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .with_context(|| format!("invalid timestamp {raw:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_path(name: &str) -> std::path::PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "velvet-db-releases-test-{name}-{}-{nanos}-{n}",
            std::process::id()
        ))
    }

    async fn test_db(name: &str) -> (VelvetDb, std::path::PathBuf) {
        let path = temp_path(name);
        let db = VelvetDb::open(&path).await.unwrap();
        (db, path)
    }

    fn cleanup(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap() + Duration::milliseconds(250)
    }

    fn hash(n: usize) -> String {
        format!("{n:040x}")
    }

    fn full_facts(info_hash: &str, file_idx: i64) -> ReleaseFactsRow {
        ReleaseFactsRow {
            info_hash: info_hash.to_string(),
            file_idx,
            container: "mkv".into(),
            duration_ms: Some(7_265_123),
            vcodec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            bit_depth: Some(10),
            fps_num: Some(24_000),
            fps_den: Some(1001),
            hdr: Some("dv".into()),
            dv_profile: Some(8),
            dv_bl_compat: Some(1),
            dv_has_el: true,
            has_cues: 1,
            has_font_attachments: true,
            attachment_bytes: 4_194_304,
            has_ordered_chapters: true,
            os_file_hash: Some("8e245d9679d31e12".into()),
            size_bytes: Some(58_123_456_789),
            audio_tracks_json: r#"[{"codec":"truehd","channels":8,"lang":"en"}]"#.into(),
            sub_tracks_json: r#"[{"codec":"ass","lang":"en","forced":false}]"#.into(),
            evidence: 1 | 2,
            probed_at: t0(),
        }
    }

    fn sparse_facts(info_hash: &str) -> ReleaseFactsRow {
        ReleaseFactsRow {
            info_hash: info_hash.to_string(),
            file_idx: -1,
            container: "mp4".into(),
            duration_ms: None,
            vcodec: None,
            width: None,
            height: None,
            bit_depth: None,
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
            probed_at: t0(),
        }
    }

    fn report(
        info_hash: &str,
        device: &str,
        kind: PlaybackOutcomeKind,
        at: DateTime<Utc>,
    ) -> OutcomeReport {
        OutcomeReport {
            info_hash: info_hash.to_string(),
            file_idx: 0,
            device_model: device.to_string(),
            kind,
            ttff_ms: None,
            drops_per_min: None,
            error_code: None,
            at,
        }
    }

    fn cache_row(
        provider: &str,
        info_hash: &str,
        state: CacheState,
        observed: DateTime<Utc>,
        expires: DateTime<Utc>,
    ) -> CacheStateRow {
        CacheStateRow {
            provider_id: provider.to_string(),
            info_hash: info_hash.to_string(),
            state,
            observed_at: observed,
            expires_at: expires,
        }
    }

    async fn count(db: &VelvetDb, sql: &str) -> i64 {
        let conn = db.conn.lock().await;
        let mut rows = conn.query(sql, ()).await.unwrap();
        let n = rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap();
        while rows.next().await.unwrap().is_some() {}
        n
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[tokio::test]
    async fn schema_is_exact_and_idempotent_across_reopens() {
        let path = temp_path("schema");
        let db = VelvetDb::open(&path).await.unwrap();
        db.upsert_release_facts(&full_facts(&hash(1), 0))
            .await
            .unwrap();
        db.upsert_debrid_cache_states(&[cache_row(
            "rd",
            &hash(1),
            CacheState::Ready,
            t0(),
            t0() + Duration::hours(6),
        )])
        .await
        .unwrap();
        drop(db);

        let db = VelvetDb::open(&path).await.unwrap();
        // A third, direct run over the live connection is still a no-op.
        init_schema(&*db.conn.lock().await).await.unwrap();
        assert_eq!(db.release_facts(&[(hash(1), 0)]).await.unwrap().len(), 1);
        assert_eq!(
            db.fresh_debrid_cache_states(&[hash(1)], t0())
                .await
                .unwrap()
                .len(),
            1
        );

        let conn = db.conn.lock().await;
        for (table, expected) in [
            ("release_facts", FACTS_COLS),
            ("release_outcome", OUTCOME_COLS),
            ("debrid_cache_state", CACHE_COLS),
        ] {
            let mut rows = conn
                .query(format!("PRAGMA table_info({table})"), ())
                .await
                .unwrap();
            let mut cols = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                cols.push(row.get::<String>(1).unwrap());
            }
            let expected: Vec<String> = expected.split(',').map(|c| c.trim().to_string()).collect();
            assert_eq!(cols, expected, "{table} columns");
        }
        let mut rows = conn
            .query(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_debrid_cache_state_hash'",
                (),
            )
            .await
            .unwrap();
        assert_eq!(
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            1
        );
        drop(rows);
        drop(conn);
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn pre_evidence_release_facts_tables_gain_the_column() {
        let (db, path) = test_db("evidence-migration").await;
        {
            let conn = db.conn.lock().await;
            conn.execute_batch(&format!(
                "DROP TABLE release_facts;
                 CREATE TABLE release_facts (
                     info_hash TEXT NOT NULL, file_idx INTEGER NOT NULL DEFAULT -1, container TEXT NOT NULL,
                     duration_ms INTEGER, vcodec TEXT, width INTEGER, height INTEGER, bit_depth INTEGER,
                     fps_num INTEGER, fps_den INTEGER, hdr TEXT, dv_profile INTEGER, dv_bl_compat INTEGER,
                     dv_has_el INTEGER NOT NULL DEFAULT 0, has_cues INTEGER NOT NULL DEFAULT 0,
                     has_font_attachments INTEGER NOT NULL DEFAULT 0, attachment_bytes INTEGER NOT NULL DEFAULT 0,
                     has_ordered_chapters INTEGER NOT NULL DEFAULT 0, os_file_hash TEXT, size_bytes INTEGER,
                     audio_tracks_json TEXT NOT NULL DEFAULT '[]', sub_tracks_json TEXT NOT NULL DEFAULT '[]',
                     probed_at TEXT NOT NULL, PRIMARY KEY (info_hash, file_idx));
                 INSERT INTO release_facts (info_hash, file_idx, container, probed_at)
                     VALUES ('{}', -1, 'mkv', '2026-11-30T12:00:00.250Z');",
                hash(1)
            ))
            .await
            .unwrap();
            init_schema(&conn).await.unwrap();
            init_schema(&conn).await.unwrap();
        }
        let old = db.release_facts(&[(hash(1), -1)]).await.unwrap();
        assert_eq!(old[&(hash(1), -1)].evidence, 0);
        let mut fresh = full_facts(&hash(2), 0);
        fresh.evidence = 2 | 4;
        db.upsert_release_facts(&fresh).await.unwrap();
        assert_eq!(
            db.release_facts(&[(hash(2), 0)]).await.unwrap()[&(hash(2), 0)],
            fresh
        );
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn release_facts_round_trip_every_column_and_normalize() {
        let (db, path) = test_db("facts-round-trip").await;
        let full = full_facts(&hash(10), 3);
        let sparse = sparse_facts(&hash(11));
        db.upsert_release_facts(&full).await.unwrap();
        db.upsert_release_facts(&sparse).await.unwrap();

        // A season pack without explicit indexes: the whole-torrent key (-1) and synthetic
        // per-episode keys (<= -2) are distinct, opaque rows. An out-of-range tri-state is
        // stored as its sign and blank track JSON as `[]`.
        let s02e05 = -(1_000_000 + 2 * 10_000 + 5);
        let mut episode = sparse_facts(&hash(12));
        episode.file_idx = s02e05;
        episode.has_cues = 5;
        episode.audio_tracks_json = "  ".into();
        db.upsert_release_facts(&episode).await.unwrap();
        let mut pack_whole = full_facts(&hash(12), -1);
        pack_whole.container = "mp4".into();
        pack_whole.evidence = 1 | 2 | 4;
        db.upsert_release_facts(&pack_whole).await.unwrap();

        let got = db
            .release_facts(&[
                (hash(10), 3),
                (hash(11), -1),
                (hash(12), s02e05),
                (hash(12), s02e05 - 1),
                (hash(12), -1),
                (hash(12), -2),
            ])
            .await
            .unwrap();
        assert_eq!(got.len(), 4);
        assert_eq!(got[&(hash(10), 3)], full);
        assert_eq!(got[&(hash(11), -1)], sparse);
        assert_eq!(got[&(hash(12), -1)], pack_whole);
        let episode_row = &got[&(hash(12), s02e05)];
        assert_eq!(
            (
                episode_row.file_idx,
                episode_row.has_cues,
                episode_row.evidence
            ),
            (-1_020_005, 1, 0)
        );
        assert_eq!(episode_row.audio_tracks_json, "[]");

        // Sub-millisecond precision is truncated, never rounded up.
        let mut precise = full_facts(&hash(13), 0);
        precise.probed_at = t0() + Duration::nanoseconds(999_999);
        db.upsert_release_facts(&precise).await.unwrap();
        let got = db.release_facts(&[(hash(13), 0)]).await.unwrap();
        assert_eq!(got[&(hash(13), 0)].probed_at, t0());

        // Newest probe wins; a late, older probe is ignored; an equal one re-applies.
        let mut newer = sparse_facts(&hash(10));
        newer.file_idx = 3;
        newer.probed_at = t0() + Duration::seconds(5);
        db.upsert_release_facts(&newer).await.unwrap();
        let mut older = full_facts(&hash(10), 3);
        older.container = "avi".into();
        older.probed_at = t0() + Duration::seconds(1);
        db.upsert_release_facts(&older).await.unwrap();
        let got = db.release_facts(&[(hash(10), 3)]).await.unwrap();
        assert_eq!(got[&(hash(10), 3)], newer);
        let mut replay = newer.clone();
        replay.has_cues = 0;
        db.upsert_release_facts(&replay).await.unwrap();
        assert_eq!(
            db.release_facts(&[(hash(10), 3)]).await.unwrap()[&(hash(10), 3)],
            replay
        );

        // Integrity: blank hash and non-array track JSON are rejected outright.
        assert!(db.upsert_release_facts(&sparse_facts("   ")).await.is_err());
        let mut bad = sparse_facts(&hash(14));
        bad.sub_tracks_json = r#"{"codec":"ass"}"#.into();
        assert!(db.upsert_release_facts(&bad).await.is_err());
        bad.sub_tracks_json = "[{".into();
        assert!(db.upsert_release_facts(&bad).await.is_err());
        assert!(
            db.release_facts(&[(hash(14), -1)])
                .await
                .unwrap()
                .is_empty()
        );

        assert_eq!(count(&db, "SELECT COUNT(*) FROM release_facts").await, 5);
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn release_facts_lookups_are_case_and_whitespace_insensitive() {
        let (db, path) = test_db("facts-case").await;
        let mixed = "  ABCDEF0123456789ABCDEF0123456789ABCDEF01\t";
        let lower = "abcdef0123456789abcdef0123456789abcdef01";
        db.upsert_release_facts(&full_facts(mixed, 0))
            .await
            .unwrap();
        // The same release in another case is the same row.
        db.upsert_release_facts(&full_facts(lower, 0))
            .await
            .unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM release_facts").await, 1);

        let got = db
            .release_facts(&[
                ("AbCdEf0123456789aBcDeF0123456789AbCdEf01".into(), 0),
                (format!(" {lower} "), 0),
                (lower.to_uppercase(), 0),
                ("".into(), 0),
                ("   ".into(), 0),
            ])
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        let row = &got[&(lower.to_string(), 0)];
        assert_eq!(row.info_hash, lower);

        assert!(db.release_facts(&[]).await.unwrap().is_empty());
        assert!(
            db.release_facts(&[(" ".into(), 0)])
                .await
                .unwrap()
                .is_empty()
        );
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn release_facts_150_key_batch_crosses_chunks_with_misses() {
        let (db, path) = test_db("facts-batch").await;
        // 120 single-file releases plus a 12-file season pack.
        for n in 0..120 {
            db.upsert_release_facts(&full_facts(&hash(n), (n % 3) as i64))
                .await
                .unwrap();
        }
        let pack = hash(9_999);
        for idx in 0..12 {
            db.upsert_release_facts(&full_facts(&pack, idx))
                .await
                .unwrap();
        }

        let mut keys: Vec<(String, i64)> = Vec::new();
        let mut expected: HashSet<(String, i64)> = HashSet::new();
        for n in 0..110 {
            // Every fourth key asks for a file index that was never probed.
            let idx = if n % 4 == 0 { 7 } else { (n % 3) as i64 };
            let key = if n % 2 == 0 {
                hash(n).to_uppercase()
            } else {
                hash(n)
            };
            keys.push((key, idx));
            if n % 4 != 0 {
                expected.insert((hash(n), idx));
            }
        }
        for n in 500..535 {
            keys.push((hash(n), 0)); // unknown releases
        }
        for idx in [2, 5, 11, 40, 2] {
            keys.push((pack.clone(), idx)); // three pack hits, one miss, one duplicate
        }
        assert_eq!(keys.len(), 150);
        expected.extend([(pack.clone(), 2), (pack.clone(), 5), (pack.clone(), 11)]);

        let got = db.release_facts(&keys).await.unwrap();
        let got_keys: HashSet<(String, i64)> = got.keys().cloned().collect();
        assert_eq!(got_keys, expected);
        for ((h, idx), row) in &got {
            assert_eq!((&row.info_hash, row.file_idx), (h, *idx));
        }
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn outcomes_increment_each_kind_with_ewma_ttff_and_error_rules() {
        let (db, path) = test_db("outcomes").await;
        let h = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        let device = "Shield TV";

        let mut ok = report(h, device, PlaybackOutcomeKind::Ok, t0());
        ok.ttff_ms = Some(820);
        ok.drops_per_min = Some(10.0);
        ok.error_code = Some("IGNORED_ON_OK".into());
        let row = db.record_release_outcome(&ok).await.unwrap();
        assert_eq!(row.info_hash, h.to_ascii_lowercase());
        assert_eq!(
            (row.plays_ok, row.decoder_fails, row.network_fails),
            (1, 0, 0)
        );
        assert_eq!(row.last_ttff_ms, Some(820));
        assert_eq!(row.avg_drops_pmin, Some(10.0));
        assert_eq!(row.last_error_code, None);
        assert_eq!(row.updated_at, t0());

        let mut dec = report(
            h,
            device,
            PlaybackOutcomeKind::DecoderError,
            t0() + Duration::seconds(10),
        );
        dec.ttff_ms = Some(50); // ignored: not an Ok
        dec.drops_per_min = Some(20.0);
        dec.error_code = Some(format!("  {}", "E".repeat(100)));
        let row = db.record_release_outcome(&dec).await.unwrap();
        assert_eq!(
            (row.plays_ok, row.decoder_fails, row.network_fails),
            (1, 1, 0)
        );
        assert_eq!(row.last_ttff_ms, Some(820));
        assert!(approx(row.avg_drops_pmin.unwrap(), 13.0));
        assert_eq!(row.last_error_code, Some("E".repeat(64)));

        // A failure without a code clears the last code; no drops leaves the EWMA alone.
        let net = report(
            h,
            device,
            PlaybackOutcomeKind::NetworkError,
            t0() + Duration::seconds(20),
        );
        let row = db.record_release_outcome(&net).await.unwrap();
        assert_eq!(
            (row.plays_ok, row.decoder_fails, row.network_fails),
            (1, 1, 1)
        );
        assert!(approx(row.avg_drops_pmin.unwrap(), 13.0));
        assert_eq!(row.last_error_code, None);

        // Out-of-order (older) report: still counted, but updated_at never goes backwards.
        // The network error in between did not break the decoder streak.
        let mut late = report(
            h,
            device,
            PlaybackOutcomeKind::DecoderError,
            t0() + Duration::seconds(5),
        );
        late.error_code = Some("LATE".into());
        late.drops_per_min = Some(f64::NAN); // ignored
        let row = db.record_release_outcome(&late).await.unwrap();
        assert_eq!(
            (row.plays_ok, row.decoder_fails, row.network_fails),
            (1, 2, 1)
        );
        assert_eq!(row.last_error_code.as_deref(), Some("LATE"));
        assert!(approx(row.avg_drops_pmin.unwrap(), 13.0));
        assert_eq!(row.updated_at, t0() + Duration::seconds(20));

        // An Ok ends the decoder streak but keeps the last failure code and the lifetime
        // network count; negative drops/ttff are ignored.
        let mut ok2 = report(
            h,
            device,
            PlaybackOutcomeKind::Ok,
            t0() + Duration::seconds(30),
        );
        ok2.ttff_ms = Some(-4);
        ok2.drops_per_min = Some(-1.0);
        let row = db.record_release_outcome(&ok2).await.unwrap();
        assert_eq!(
            (row.plays_ok, row.decoder_fails, row.network_fails),
            (2, 0, 1)
        );
        assert_eq!(row.last_ttff_ms, Some(820));
        assert!(approx(row.avg_drops_pmin.unwrap(), 13.0));
        assert_eq!(row.last_error_code.as_deref(), Some("LATE"));

        let mut ok3 = report(
            h,
            device,
            PlaybackOutcomeKind::Ok,
            t0() + Duration::seconds(40),
        );
        ok3.ttff_ms = Some(0);
        ok3.drops_per_min = Some(0.0);
        let row = db.record_release_outcome(&ok3).await.unwrap();
        assert_eq!(
            (row.plays_ok, row.decoder_fails, row.network_fails),
            (3, 0, 1)
        );
        assert_eq!(row.last_ttff_ms, Some(0));
        let expected_avg = 13.0 + DROPS_EWMA_ALPHA * (0.0 - 13.0);
        assert!(approx(row.avg_drops_pmin.unwrap(), expected_avg));
        assert!(approx(expected_avg, 9.1));

        // The returned row is exactly what a lookup sees.
        let looked = db.release_outcomes(device, &[(h.into(), 0)]).await.unwrap();
        assert_eq!(looked[&(h.to_ascii_lowercase(), 0)], row);

        // Streak: decoder errors count up across network errors, and the next Ok clears them.
        let mut steps = Vec::new();
        for (i, kind) in [
            PlaybackOutcomeKind::DecoderError,
            PlaybackOutcomeKind::NetworkError,
            PlaybackOutcomeKind::DecoderError,
            PlaybackOutcomeKind::Ok,
            PlaybackOutcomeKind::DecoderError,
        ]
        .into_iter()
        .enumerate()
        {
            let at = t0() + Duration::seconds(50 + i as i64);
            let row = db
                .record_release_outcome(&report(h, device, kind, at))
                .await
                .unwrap();
            steps.push((row.plays_ok, row.decoder_fails, row.network_fails));
        }
        assert_eq!(
            steps,
            vec![(3, 1, 1), (3, 1, 2), (3, 2, 2), (4, 0, 2), (4, 1, 2)]
        );
        let row = db.record_release_outcome(&ok3).await.unwrap();
        assert_eq!(
            (row.plays_ok, row.decoder_fails, row.network_fails),
            (5, 0, 2)
        );
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn outcomes_are_isolated_per_device_and_file_with_normalized_models() {
        let (db, path) = test_db("outcomes-devices").await;
        let h = hash(77);
        let long_model = format!("{}{}", "Ü".repeat(63), "XYZ".repeat(20));
        for (device, kind) in [
            (" Shield TV ", PlaybackOutcomeKind::Ok),
            ("Shield TV", PlaybackOutcomeKind::Ok),
            ("shield tv", PlaybackOutcomeKind::DecoderError),
            ("", PlaybackOutcomeKind::NetworkError),
            ("   ", PlaybackOutcomeKind::NetworkError),
            (long_model.as_str(), PlaybackOutcomeKind::Ok),
        ] {
            db.record_release_outcome(&report(&h, device, kind, t0()))
                .await
                .unwrap();
        }
        // Synthetic per-episode key for a season pack: its own row, never clamped to -1.
        let s01e03 = -(1_000_000 + 10_000 + 3);
        let mut episode = report(&h, "Shield TV", PlaybackOutcomeKind::DecoderError, t0());
        episode.file_idx = s01e03;
        db.record_release_outcome(&episode).await.unwrap();

        let keys = [(h.to_uppercase(), 0), (h.clone(), s01e03), (h.clone(), -1)];
        let shield = db.release_outcomes("Shield TV", &keys).await.unwrap();
        assert_eq!(shield.len(), 2);
        assert_eq!(shield[&(h.clone(), 0)].plays_ok, 2);
        assert_eq!(shield[&(h.clone(), 0)].decoder_fails, 0);
        assert_eq!(shield[&(h.clone(), s01e03)].file_idx, -1_010_003);
        assert_eq!(shield[&(h.clone(), s01e03)].decoder_fails, 1);

        let lower = db.release_outcomes("shield tv", &keys).await.unwrap();
        assert_eq!(lower[&(h.clone(), 0)].decoder_fails, 1);
        assert_eq!(lower[&(h.clone(), 0)].plays_ok, 0);

        let unknown = db.release_outcomes("", &keys).await.unwrap();
        assert_eq!(unknown[&(h.clone(), 0)].device_model, "unknown");
        assert_eq!(unknown[&(h.clone(), 0)].network_fails, 2);
        assert_eq!(
            db.release_outcomes(" unknown ", &keys).await.unwrap().len(),
            1
        );

        let capped = db.release_outcomes(&long_model, &keys).await.unwrap();
        let model = &capped[&(h.clone(), 0)].device_model;
        assert_eq!(model.chars().count(), 64);
        assert_eq!(model, &format!("{}X", "Ü".repeat(63)));

        assert!(
            db.release_outcomes("Fire TV", &keys)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.release_outcomes("Shield TV", &[])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.record_release_outcome(&report(" ", "Shield TV", PlaybackOutcomeKind::Ok, t0()))
                .await
                .is_err()
        );
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn evidence_joins_btih_spellings_once_per_file_and_model() {
        let (db, path) = test_db("btih-evidence").await;
        let hex = "abcdef0123456789abcdef0123456789abcdef01";
        let base32 = "vpg66ajdivtytk6n54asgrlhrgv433yb";
        let mut old = full_facts(hex, 0);
        old.probed_at = t0();
        let mut newer = full_facts(base32, 0);
        newer.probed_at = t0() + Duration::seconds(9);
        db.upsert_release_facts(&old).await.unwrap();
        db.upsert_release_facts(&newer).await.unwrap();
        for (hash, model, index) in [
            (hex, "Fire", 0),
            (base32, "Fire", 0),
            (hex, "Cast", 0),
            (hex, "Fire", 1),
        ] {
            let mut failure = report(hash, model, PlaybackOutcomeKind::DecoderError, t0());
            failure.file_idx = index;
            db.record_release_outcome(&failure).await.unwrap();
        }
        let keys = [
            (hex.to_owned(), 0),
            (base32.to_owned(), 0),
            (hex.to_owned(), 0),
        ];
        for requested in [&keys[..1], &keys[1..2], &keys[..]] {
            let facts = db.release_facts(requested).await.unwrap();
            let outcomes = db.release_outcomes("Fire", requested).await.unwrap();
            assert_eq!(facts.len(), requested.len().min(2));
            assert_eq!(outcomes.len(), facts.len());
            for key in requested {
                assert_eq!(facts[key].probed_at, newer.probed_at);
                assert_eq!(outcomes[key].decoder_fails, 2);
                assert_eq!(outcomes[key].info_hash, key.0);
                assert_eq!(facts[key].info_hash, key.0);
            }
        }
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn newer_legacy_success_retires_the_other_spelling_streak_on_read_and_upgrade() {
        let (db, path) = test_db("btih-upgrade-success").await;
        let hex = "abcdef0123456789abcdef0123456789abcdef01";
        let base32 = "vpg66ajdivtytk6n54asgrlhrgv433yb";
        let keys = [(hex.to_owned(), 0), (base32.to_owned(), 0)];
        for (stale, recent) in [(hex, base32), (base32, hex)] {
            for (ok, network, seconds, expected) in [
                (1, 0, 10, 0), // a later success ends the streak
                (0, 1, 10, 1), // network errors do not
                (1, 0, -1, 1), // an earlier success cannot reset a later failure
                (1, 0, 0, 1),  // legacy timestamps cannot break a tie
            ] {
                let model = format!("TV-{}-{ok}-{seconds}", stale.len());
                for (hash, plays, decoder, net, time) in [
                    (stale, 0, 1, 0, t0()),
                    (recent, ok, 0, network, t0() + Duration::seconds(seconds)),
                ] {
                    db.lock_write_conn().await.unwrap().execute(
                        "INSERT INTO release_outcome
                         (info_hash,file_idx,device_model,plays_ok,decoder_fails,network_fails,updated_at)
                         VALUES (?1,0,?2,?3,?4,?5,?6)",
                        (hash, model.as_str(), plays, decoder, net, fmt_ts(time)),
                    ).await.unwrap();
                }
                let old = db.release_outcomes(&model, &keys).await.unwrap();
                let first = db
                    .record_release_outcome(&report(
                        recent,
                        &model,
                        PlaybackOutcomeKind::DecoderError,
                        t0() + Duration::seconds(20),
                    ))
                    .await
                    .unwrap();
                assert_eq!(first.decoder_fails, expected + 1, "{model}");
                let new = db.release_outcomes(&model, &keys).await.unwrap();
                for key in &keys {
                    assert_eq!(old[key].decoder_fails, expected, "{model}");
                    assert_eq!(new[key].decoder_fails, expected + 1, "{model}");
                    assert_eq!((new[key].plays_ok, new[key].network_fails), (ok, network));
                }
            }
        }
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn successful_play_clears_decoder_streak_across_btih_spellings() {
        use PlaybackOutcomeKind::{DecoderError, NetworkError, Ok as Played};
        let (db, path) = test_db("btih-streak").await;
        let hex = "abcdef0123456789abcdef0123456789abcdef01";
        let base32 = "vpg66ajdivtytk6n54asgrlhrgv433yb";
        // Upgrade path: older clients wrote independent per-spelling rows.
        for hash in [hex, base32] {
            db.lock_write_conn()
                .await
                .unwrap()
                .execute(
                    "INSERT INTO release_outcome
                 (info_hash,file_idx,device_model,plays_ok,decoder_fails,network_fails,updated_at)
                 VALUES (?1,0,'Fire',0,1,0,?2)",
                    (hash, fmt_ts(t0())),
                )
                .await
                .unwrap();
        }
        let keys = [(hex.to_owned(), 0), (base32.to_owned(), 0)];
        let old = db.release_outcomes("Fire", &keys).await.unwrap();
        assert!(old.values().all(|row| row.decoder_fails == 2));
        for (hash, kind, ok, failures) in [
            (base32, Played, 1, 0),
            (hex, DecoderError, 1, 1),
            (base32, Played, 2, 0),
            (base32, DecoderError, 2, 1),
            (hex, NetworkError, 2, 1),
            (hex, DecoderError, 2, 2),
            (base32, Played, 3, 0),
            (base32, DecoderError, 3, 1),
            (base32, DecoderError, 3, 2),
            (hex, Played, 4, 0),
        ] {
            let row = db
                .record_release_outcome(&report(hash, "Fire", kind, t0()))
                .await
                .unwrap();
            assert_eq!((row.plays_ok, row.decoder_fails), (ok, failures));
            let both = db.release_outcomes("Fire", &keys).await.unwrap();
            assert_eq!(both.len(), 2);
            for value in both.values() {
                assert_eq!((value.plays_ok, value.decoder_fails), (ok, failures));
            }
        }
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn concurrent_outcome_reports_never_lose_an_increment() {
        let (db, path) = test_db("outcomes-concurrent").await;
        let h = hash(5);
        let mut tasks = Vec::new();
        for task in 0..16 {
            let db = db.clone();
            let h = h.clone();
            tasks.push(tokio::spawn(async move {
                for i in 0..25 {
                    // Ok/network reports on one model; decoder errors on another, where no Ok
                    // ever resets the streak, so every count is exact under any interleaving.
                    let (device, kind) = match (task + i) % 3 {
                        0 => ("Shield TV", PlaybackOutcomeKind::Ok),
                        1 => ("Shield TV", PlaybackOutcomeKind::NetworkError),
                        _ => ("Fire TV", PlaybackOutcomeKind::DecoderError),
                    };
                    let at = t0() + Duration::milliseconds((task * 100 + i) as i64);
                    db.record_release_outcome(&report(&h, device, kind, at))
                        .await
                        .unwrap();
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let (mut expected_ok, mut expected_net, mut expected_dec) = (0, 0, 0);
        for task in 0..16 {
            for i in 0..25 {
                match (task + i) % 3 {
                    0 => expected_ok += 1,
                    1 => expected_net += 1,
                    _ => expected_dec += 1,
                }
            }
        }
        let shield = &db
            .release_outcomes("Shield TV", &[(h.clone(), 0)])
            .await
            .unwrap()[&(h.clone(), 0)];
        assert_eq!(
            (shield.plays_ok, shield.decoder_fails, shield.network_fails),
            (expected_ok, 0, expected_net)
        );
        let fire = &db
            .release_outcomes("Fire TV", &[(h.clone(), 0)])
            .await
            .unwrap()[&(h.clone(), 0)];
        assert_eq!(
            (fire.plays_ok, fire.decoder_fails, fire.network_fails),
            (0, expected_dec, 0)
        );
        assert_eq!(expected_ok + expected_net + expected_dec, 400);
        assert_eq!(
            shield.updated_at.max(fire.updated_at),
            t0() + Duration::milliseconds(15 * 100 + 24)
        );
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn debrid_cache_states_respect_ttl_boundaries_providers_delete_and_prune() {
        let (db, path) = test_db("cache-state").await;
        let now = t0();
        let ms = Duration::milliseconds(1);
        let h1 = hash(1);
        let h2 = hash(2);
        db.upsert_debrid_cache_states(&[
            cache_row(
                "rd",
                &h1.to_uppercase(),
                CacheState::Ready,
                now - Duration::hours(1),
                now + Duration::hours(5),
            ),
            cache_row(
                "ad",
                &h1,
                CacheState::Unavailable,
                now - Duration::minutes(30),
                now,
            ), // == now: stale
            cache_row(" tb ", &h1, CacheState::Pending, now - ms, now + ms),
            cache_row(
                "rd",
                &format!(" {} ", h2.to_uppercase()),
                CacheState::Unavailable,
                now - Duration::hours(1),
                now - ms,
            ),
            cache_row("  ", &h2, CacheState::Ready, now, now + Duration::hours(6)), // skipped
            cache_row("pm", " ", CacheState::Ready, now, now + Duration::hours(6)), // skipped
        ])
        .await
        .unwrap();
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM debrid_cache_state").await,
            4
        );

        let fresh = db
            .fresh_debrid_cache_states(
                &[h1.to_uppercase(), h2.clone(), format!(" {h1}"), "".into()],
                now,
            )
            .await
            .unwrap();
        let summary: Vec<(&str, &str, CacheState)> = fresh
            .iter()
            .map(|r| (r.provider_id.as_str(), r.info_hash.as_str(), r.state))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("rd", h1.as_str(), CacheState::Ready),
                ("tb", h1.as_str(), CacheState::Pending)
            ]
        );
        assert_eq!(fresh[0].observed_at, now - Duration::hours(1));
        assert_eq!(fresh[0].expires_at, now + Duration::hours(5));

        // One millisecond earlier, the `expires_at == now` row is still fresh.
        let earlier = db
            .fresh_debrid_cache_states(std::slice::from_ref(&h1), now - ms)
            .await
            .unwrap();
        let providers: Vec<&str> = earlier.iter().map(|r| r.provider_id.as_str()).collect();
        assert_eq!(providers, vec!["ad", "rd", "tb"]);
        // And at the pending row's own expiry it is gone.
        assert_eq!(
            db.fresh_debrid_cache_states(std::slice::from_ref(&h1), now + ms)
                .await
                .unwrap()
                .len(),
            1
        );

        // Newest observation wins; a stale answer that lands late is ignored.
        db.upsert_debrid_cache_states(&[cache_row(
            "rd",
            &h1,
            CacheState::Unavailable,
            now - Duration::hours(2),
            now + Duration::hours(9),
        )])
        .await
        .unwrap();
        let rd = db
            .fresh_debrid_cache_states(std::slice::from_ref(&h1), now)
            .await
            .unwrap();
        assert_eq!(rd[0].state, CacheState::Ready);
        // Within one batch, the later of two equal observations wins.
        db.upsert_debrid_cache_states(&[
            cache_row(
                "rd",
                &h1,
                CacheState::Pending,
                now,
                now + Duration::hours(1),
            ),
            cache_row(
                "rd",
                &h1,
                CacheState::Unknown,
                now,
                now + Duration::hours(2),
            ),
        ])
        .await
        .unwrap();
        let rd = db
            .fresh_debrid_cache_states(std::slice::from_ref(&h1), now)
            .await
            .unwrap();
        assert_eq!(
            (rd[0].state, rd[0].expires_at),
            (CacheState::Unknown, now + Duration::hours(2))
        );

        // The same rules hold for duplicates inside one multi-row statement: 40 rows (one bulk
        // chunk plus a tail) where key (pm, h3) appears at rows 3, 20 (equal observation, later
        // wins), 25 (older, ignored), and 35 (in the tail, older, ignored).
        let h3 = hash(3);
        let mut bulk: Vec<CacheStateRow> = (0..40)
            .map(|i| {
                cache_row(
                    "bulk",
                    &hash(1_000 + i),
                    CacheState::Ready,
                    now,
                    now + Duration::hours(1),
                )
            })
            .collect();
        bulk[3] = cache_row(
            "pm",
            &h3,
            CacheState::Pending,
            now,
            now + Duration::hours(1),
        );
        bulk[20] = cache_row(
            "pm",
            &h3.to_uppercase(),
            CacheState::Ready,
            now,
            now + Duration::hours(3),
        );
        bulk[25] = cache_row(
            "pm",
            &h3,
            CacheState::Unavailable,
            now - ms,
            now + Duration::hours(4),
        );
        bulk[35] = cache_row(
            "pm",
            &h3,
            CacheState::Unknown,
            now - ms,
            now + Duration::hours(5),
        );
        db.upsert_debrid_cache_states(&bulk).await.unwrap();
        let pm = db
            .fresh_debrid_cache_states(std::slice::from_ref(&h3), now)
            .await
            .unwrap();
        assert_eq!(pm.len(), 1);
        assert_eq!(
            (pm[0].state, pm[0].expires_at),
            (CacheState::Ready, now + Duration::hours(3))
        );
        let bulk_hashes: Vec<String> = (0..40).map(|i| hash(1_000 + i)).collect();
        assert_eq!(
            db.fresh_debrid_cache_states(&bulk_hashes, now)
                .await
                .unwrap()
                .len(),
            36
        );

        db.delete_debrid_cache_state(" rd ", &h1.to_uppercase())
            .await
            .unwrap();
        db.delete_debrid_cache_state("rd", &hash(404))
            .await
            .unwrap(); // no-op
        let fresh = db
            .fresh_debrid_cache_states(std::slice::from_ref(&h1), now)
            .await
            .unwrap();
        assert_eq!(
            fresh
                .iter()
                .map(|r| r.provider_id.as_str())
                .collect::<Vec<_>>(),
            vec!["tb"]
        );

        // Stale at `now`: ad (expires == now) and rd/h2 (expired). tb survives until now + 1 ms.
        assert_eq!(db.prune_debrid_cache_states(now).await.unwrap(), 2);
        assert_eq!(db.prune_debrid_cache_states(now).await.unwrap(), 0);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM debrid_cache_state").await,
            1 + 36 + 1
        );
        assert_eq!(db.prune_debrid_cache_states(now + ms).await.unwrap(), 1);
        // 36 bulk rows expire at now + 1 h, pm/h3 at now + 3 h.
        assert_eq!(
            db.prune_debrid_cache_states(now + Duration::hours(3))
                .await
                .unwrap(),
            37
        );
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM debrid_cache_state").await,
            0
        );

        assert!(
            db.fresh_debrid_cache_states(&[], now)
                .await
                .unwrap()
                .is_empty()
        );
        db.upsert_debrid_cache_states(&[]).await.unwrap();
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn malformed_rows_are_skipped_without_failing_the_batch() {
        let (db, path) = test_db("malformed").await;
        let good = hash(1);
        db.upsert_release_facts(&full_facts(&good, 0))
            .await
            .unwrap();
        db.record_release_outcome(&report(&good, "Shield TV", PlaybackOutcomeKind::Ok, t0()))
            .await
            .unwrap();
        db.upsert_debrid_cache_states(&[cache_row(
            "rd",
            &good,
            CacheState::Ready,
            t0(),
            t0() + Duration::hours(6),
        )])
        .await
        .unwrap();
        {
            let conn = db.conn.lock().await;
            conn.execute_batch(&format!(
                "INSERT INTO release_facts (info_hash, file_idx, container, probed_at) VALUES ('{h2}', 0, 'mkv', 'not-a-time');
                 INSERT INTO release_facts (info_hash, file_idx, container, width, probed_at) VALUES ('{h3}', 0, 'mkv', 'wide', '2026-11-30T12:00:00.000Z');
                 INSERT INTO release_outcome (info_hash, file_idx, device_model, plays_ok, updated_at) VALUES ('{h2}', 0, 'Shield TV', 'many', '2026-11-30T12:00:00.000Z');
                 INSERT INTO debrid_cache_state VALUES ('ad', '{good}', 'bogus', '2026-11-30T12:00:00.000Z', '2099-01-01T00:00:00.000Z');
                 INSERT INTO debrid_cache_state VALUES ('tb', '{good}', 'ready', 'yesterday', '2099-01-01T00:00:00.000Z');",
                h2 = hash(2),
                h3 = hash(3),
            ))
            .await
            .unwrap();
        }
        let facts = db
            .release_facts(&[(good.clone(), 0), (hash(2), 0), (hash(3), 0)])
            .await
            .unwrap();
        assert_eq!(
            facts.keys().cloned().collect::<Vec<_>>(),
            vec![(good.clone(), 0)]
        );
        let outcomes = db
            .release_outcomes("Shield TV", &[(good.clone(), 0), (hash(2), 0)])
            .await
            .unwrap();
        assert_eq!(
            outcomes.keys().cloned().collect::<Vec<_>>(),
            vec![(good.clone(), 0)]
        );
        let fresh = db
            .fresh_debrid_cache_states(std::slice::from_ref(&good), t0())
            .await
            .unwrap();
        assert_eq!(
            fresh
                .iter()
                .map(|r| r.provider_id.as_str())
                .collect::<Vec<_>>(),
            vec!["rd"]
        );
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn abandoned_transactions_are_rolled_back_before_use() {
        let (db, path) = test_db("abandoned-tx").await;
        {
            // A cancelled caller left this transaction open with an uncommitted row.
            let conn = db.conn.lock().await;
            conn.execute("BEGIN IMMEDIATE", ()).await.unwrap();
            conn.execute(
                "INSERT INTO debrid_cache_state VALUES ('rd', ?1, 'ready', '2026-11-30T12:00:00.000Z', '2099-01-01T00:00:00.000Z')",
                (hash(1),),
            )
            .await
            .unwrap();
        }
        assert!(
            db.fresh_debrid_cache_states(&[hash(1)], t0())
                .await
                .unwrap()
                .is_empty()
        );
        db.upsert_debrid_cache_states(&[cache_row(
            "rd",
            &hash(2),
            CacheState::Ready,
            t0(),
            t0() + Duration::hours(6),
        )])
        .await
        .unwrap();
        assert!(db.conn.lock().await.is_autocommit());

        // A dropped (cancelled) `WriteConn` rolls back its transaction on drop.
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute("BEGIN IMMEDIATE", ()).await.unwrap();
            conn.execute(
                "INSERT INTO debrid_cache_state VALUES ('ad', ?1, 'ready', '2026-11-30T12:00:00.000Z', '2099-01-01T00:00:00.000Z')",
                (hash(3),),
            )
            .await
            .unwrap();
            drop(conn);
        }
        assert!(
            db.fresh_debrid_cache_states(&[hash(3)], t0())
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.fresh_debrid_cache_states(&[hash(2)], t0())
                .await
                .unwrap()
                .len(),
            1
        );
        // The rest of the database keeps working on the same connection.
        db.kv_set("after-heal", "ok").await.unwrap();
        assert_eq!(
            db.kv_get("after-heal").await.unwrap().as_deref(),
            Some("ok")
        );
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn normalizers_and_timestamps_are_canonical() {
        assert_eq!(normalize_info_hash("  ABCdef\n"), "abcdef");
        assert_eq!(normalize_device_model(" \t"), "unknown");
        assert_eq!(normalize_device_model("  Bravia XR  "), "Bravia XR");
        let spaced = format!("{}{}tail", "a".repeat(63), " ".repeat(5));
        let capped = normalize_device_model(&spaced);
        assert_eq!(capped, "a".repeat(63));
        assert_eq!(normalize_device_model(&capped), capped);
        assert_eq!(normalize_error_code(Some("  ")), None);
        assert_eq!(normalize_error_code(None), None);
        assert_eq!(
            normalize_error_code(Some(&"é".repeat(70))),
            Some("é".repeat(64))
        );

        assert_eq!(
            fmt_ts(t0() + Duration::nanoseconds(123_456)),
            "2026-11-30T12:00:00.250Z"
        );
        assert_eq!(
            fmt_ts(Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()),
            "2026-01-02T03:04:05.000Z"
        );
        let far = Utc.with_ymd_and_hms(12_000, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(fmt_ts(far), "9999-12-31T23:59:59.999Z");
        let ancient = Utc.with_ymd_and_hms(-50, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(fmt_ts(ancient), "0000-01-01T00:00:00.000Z");
        assert_eq!(parse_ts(&fmt_ts(far)).unwrap(), *TS_MAX);
        assert_eq!(parse_ts(&fmt_ts(ancient)).unwrap(), *TS_MIN);

        // String order is time order across the whole clamped range.
        let times = [
            ancient,
            Utc.with_ymd_and_hms(999, 12, 31, 23, 59, 59).unwrap(),
            Utc.with_ymd_and_hms(1970, 1, 1, 0, 0, 0).unwrap(),
            t0() - Duration::milliseconds(1),
            t0(),
            t0() + Duration::milliseconds(1),
            t0() + Duration::seconds(1),
            far,
        ];
        let strings: Vec<String> = times.iter().map(|t| fmt_ts(*t)).collect();
        assert!(strings.windows(2).all(|w| w[0] < w[1]), "{strings:?}");
        assert!(strings.iter().all(|s| s.len() == 24));

        for kind in [
            PlaybackOutcomeKind::Ok,
            PlaybackOutcomeKind::DecoderError,
            PlaybackOutcomeKind::NetworkError,
        ] {
            assert_eq!(PlaybackOutcomeKind::parse(kind.as_str()), Some(kind));
        }
        for state in [
            CacheState::Ready,
            CacheState::Pending,
            CacheState::Unavailable,
            CacheState::Unknown,
        ] {
            assert_eq!(CacheState::parse(state.as_str()), Some(state));
        }
        assert_eq!(PlaybackOutcomeKind::parse("OK"), None);
        assert_eq!(CacheState::parse("cached"), None);
    }

    fn median(mut samples: Vec<std::time::Duration>) -> std::time::Duration {
        samples.sort();
        samples[samples.len() / 2]
    }

    #[tokio::test]
    async fn perf_500_key_lookups_and_500_row_cache_upserts() {
        let (db, path) = test_db("perf").await;
        // Background population: 2,000 releases with facts and cache answers.
        // Facts are seeded in one transaction so setup stays fast on fsync-bound disks.
        let now = t0();
        {
            let conn = db.conn.lock().await;
            conn.execute("BEGIN IMMEDIATE", ()).await.unwrap();
            let mut stmt = conn
                .prepare_cached(UPSERT_FACTS_SQL.as_str())
                .await
                .unwrap();
            for n in 0..2_000 {
                stmt.execute(facts_params(&full_facts(&hash(n), 0)).unwrap())
                    .await
                    .unwrap();
            }
            conn.execute("COMMIT", ()).await.unwrap();
        }
        let seed: Vec<CacheStateRow> = (0..2_000)
            .map(|n| {
                cache_row(
                    "rd",
                    &hash(n),
                    CacheState::Ready,
                    now,
                    now + Duration::hours(6),
                )
            })
            .collect();
        db.upsert_debrid_cache_states(&seed).await.unwrap();

        // 500 keys: 400 hits spread over the table, 100 misses, mixed case.
        let keys: Vec<(String, i64)> = (0..500)
            .map(|i| {
                let n = if i < 400 { i * 5 } else { 10_000 + i };
                (
                    if i % 2 == 0 {
                        hash(n).to_uppercase()
                    } else {
                        hash(n)
                    },
                    0,
                )
            })
            .collect();
        let hashes: Vec<String> = keys.iter().map(|(h, _)| h.clone()).collect();
        for _ in 0..3 {
            assert_eq!(db.release_facts(&keys).await.unwrap().len(), 400);
        }
        let mut lookup = Vec::new();
        for _ in 0..9 {
            let start = Instant::now();
            let got = db.release_facts(&keys).await.unwrap();
            lookup.push(start.elapsed());
            assert_eq!(got.len(), 400);
        }
        let mut fresh = Vec::new();
        for _ in 0..9 {
            let start = Instant::now();
            let got = db.fresh_debrid_cache_states(&hashes, now).await.unwrap();
            fresh.push(start.elapsed());
            assert_eq!(got.len(), 400);
        }
        let mut upsert = Vec::new();
        for round in 0..9 {
            let observed = now + Duration::seconds(round + 1);
            let rows: Vec<CacheStateRow> = (0..500)
                .map(|i| {
                    cache_row(
                        "ad",
                        &hash(i * 3),
                        CacheState::Unavailable,
                        observed,
                        observed + Duration::minutes(30),
                    )
                })
                .collect();
            let start = Instant::now();
            db.upsert_debrid_cache_states(&rows).await.unwrap();
            upsert.push(start.elapsed());
        }
        let (lookup, fresh, upsert) = (median(lookup), median(fresh), median(upsert));
        eprintln!(
            "releases perf (median of 9): release_facts 500 keys {lookup:?}, \
             fresh_debrid_cache_states 500 hashes {fresh:?}, upsert_debrid_cache_states 500 rows {upsert:?}"
        );
        if std::env::var_os("VELVET_PERF_GATES").is_some() {
            assert!(
                lookup.as_millis() < 5,
                "500-key release_facts lookup took {lookup:?}"
            );
            assert!(
                fresh.as_millis() < 5,
                "500-hash cache lookup took {fresh:?}"
            );
            assert!(
                upsert.as_millis() < 10,
                "500-row cache upsert took {upsert:?}"
            );
        }
        drop(db);
        cleanup(&path);
    }

    #[tokio::test]
    async fn guarded_ready_delete_spares_newer_observations() {
        let (db, dir) = test_db("guarded-delete").await;
        let t0 = Utc::now() - chrono::Duration::minutes(10);
        let row = |provider: &str, at: DateTime<Utc>| CacheStateRow {
            provider_id: provider.into(),
            info_hash: "A".repeat(40),
            state: CacheState::Ready,
            observed_at: at,
            expires_at: at + chrono::Duration::hours(6),
        };
        db.upsert_debrid_cache_states(&[row("realdebrid", t0), row("premiumize", Utc::now())])
            .await
            .unwrap();
        let started = Utc::now() - chrono::Duration::minutes(1);
        // Observed before the failed play started: removed.
        assert_eq!(
            db.delete_ready_debrid_cache_state_before("realdebrid", &"a".repeat(40), started)
                .await
                .unwrap(),
            1
        );
        // Refreshed after it started: kept.
        assert_eq!(
            db.delete_ready_debrid_cache_state_before("premiumize", &"a".repeat(40), started)
                .await
                .unwrap(),
            0
        );
        let left = db
            .fresh_debrid_cache_states(&["a".repeat(40)], Utc::now())
            .await
            .unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].provider_id, "premiumize");
        let _ = std::fs::remove_dir_all(dir);
    }
}
