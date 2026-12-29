//! Pin ownership and inventory upgrades run in the database schema transaction.

use crate::sqlite::Connection;
use anyhow::{Context, Result};

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS print_pins (
    pin_id INTEGER PRIMARY KEY,
    work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    cut TEXT NOT NULL DEFAULT 'default',
    scope TEXT NOT NULL DEFAULT 'work',
    info_hash TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    release_group TEXT,
    curation_tier TEXT NOT NULL DEFAULT 'none',
    numbering_scheme TEXT NOT NULL DEFAULT 'season_ep',
    pinned_at TEXT NOT NULL,
    last_used_at TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    viewer_id TEXT NOT NULL DEFAULT 'household',
    UNIQUE(work_id, cut, viewer_id)
);
CREATE TABLE IF NOT EXISTS print_pin_files (
    pin_id INTEGER NOT NULL REFERENCES print_pins(pin_id) ON DELETE CASCADE,
    unit_kind TEXT NOT NULL,
    season_num INTEGER,
    unit_start INTEGER NOT NULL,
    unit_end INTEGER NOT NULL,
    file_idx INTEGER NOT NULL,
    file_path TEXT NOT NULL,
    byte_length INTEGER NOT NULL CHECK(byte_length BETWEEN 1 AND 9007199254740991),
    provider_file_id TEXT,
    confidence REAL NOT NULL DEFAULT 1.0 CHECK(confidence BETWEEN 0 AND 1),
    state TEXT NOT NULL DEFAULT 'verified' CHECK(state IN ('verified', 'quarantined')),
    path_only INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (pin_id, file_idx)
);
CREATE TABLE IF NOT EXISTS print_pin_units (
    pin_id INTEGER NOT NULL REFERENCES print_pins(pin_id) ON DELETE CASCADE,
    unit_kind TEXT NOT NULL,
    season_key INTEGER NOT NULL,
    unit_start INTEGER NOT NULL,
    unit_end INTEGER NOT NULL,
    file_idx INTEGER
);
CREATE TABLE IF NOT EXISTS print_choices (
    work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    cut TEXT NOT NULL,
    generation INTEGER NOT NULL,
    disabled INTEGER NOT NULL,
    learned INTEGER NOT NULL,
    viewer_id TEXT NOT NULL DEFAULT 'household',
    PRIMARY KEY (work_id, cut, viewer_id)
);
CREATE TABLE IF NOT EXISTS print_pin_sequence (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    next_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS print_pin_bindings (
    playback_id TEXT PRIMARY KEY NOT NULL,
    work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    pin_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    cut TEXT NOT NULL,
    scope TEXT NOT NULL,
    info_hash TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    release_group TEXT,
    curation_tier TEXT NOT NULL,
    numbering_scheme TEXT NOT NULL,
    pinned_at TEXT NOT NULL,
    last_used_at TEXT NOT NULL,
    file_idx INTEGER NOT NULL,
    file_path TEXT NOT NULL,
    byte_length INTEGER NOT NULL,
    provider_file_id TEXT,
    unit_kind TEXT NOT NULL,
    season_num INTEGER,
    unit_start INTEGER NOT NULL,
    unit_end INTEGER NOT NULL,
    confidence REAL NOT NULL,
    requested_unit INTEGER NOT NULL,
    path_only INTEGER NOT NULL DEFAULT 0,
    viewer_id TEXT NOT NULL DEFAULT 'household',
    learned INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS print_pin_failures (
    work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
    info_hash TEXT NOT NULL,
    file_path TEXT NOT NULL,
    byte_length INTEGER NOT NULL,
    reason TEXT NOT NULL,
    reported_at TEXT NOT NULL,
    PRIMARY KEY (work_id, info_hash, file_path, byte_length)
);
";

const INDEXES_AND_SEQUENCE: &str = "
CREATE INDEX IF NOT EXISTS print_pins_viewer ON print_pins(viewer_id, cut, pin_id);
CREATE INDEX IF NOT EXISTS print_choices_viewer ON print_choices(viewer_id, work_id, cut);
CREATE INDEX IF NOT EXISTS print_pin_bindings_viewer ON print_pin_bindings(viewer_id);
CREATE UNIQUE INDEX IF NOT EXISTS print_pin_files_key ON print_pin_files(pin_id, file_idx);
CREATE UNIQUE INDEX IF NOT EXISTS print_pin_files_path ON print_pin_files(pin_id, file_path);
CREATE UNIQUE INDEX IF NOT EXISTS print_pin_units_seek
    ON print_pin_units(pin_id, unit_kind, season_key, unit_start);
CREATE INDEX IF NOT EXISTS print_pin_units_file
    ON print_pin_units(pin_id, file_idx);
CREATE INDEX IF NOT EXISTS print_pin_bindings_work ON print_pin_bindings(work_id, viewer_id, last_used_at);
CREATE INDEX IF NOT EXISTS print_pin_bindings_generation ON print_pin_bindings(pin_id);
INSERT OR IGNORE INTO print_pin_sequence
SELECT 1, 1 + max(
    COALESCE((SELECT pin_id FROM print_pins ORDER BY pin_id DESC LIMIT 1), 0),
    COALESCE((SELECT pin_id FROM print_pin_bindings ORDER BY pin_id DESC LIMIT 1), 0)
);
";

async fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut columns = conn
        .query(format!("PRAGMA table_info({table})"), ())
        .await?;
    while let Some(row) = columns.next().await? {
        if row.get::<String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)
        .await
        .context("create print pin schema")?;
    for table in ["print_pin_files", "print_pin_bindings"] {
        if !has_column(conn, table, "path_only").await? {
            conn.execute(
                format!("ALTER TABLE {table} ADD COLUMN path_only INTEGER NOT NULL DEFAULT 0"),
                (),
            )
            .await?;
        }
    }
    if !has_column(conn, "print_pin_bindings", "viewer_id").await? {
        conn.execute_batch(
            "ALTER TABLE print_pin_bindings ADD COLUMN viewer_id TEXT NOT NULL DEFAULT 'household';
             DROP INDEX IF EXISTS print_pin_bindings_work;",
        )
        .await?;
    }
    // Rebuild the two old (work, cut) keys. Foreign keys stay enabled, so
    // move the inventory with its parent and drop the old children first.
    // Bindings have independent lifetimes. Their IDs and the allocator stay put.
    let pins = !has_column(conn, "print_pins", "viewer_id").await?;
    let choices = !has_column(conn, "print_choices", "viewer_id").await?;
    if pins {
        conn.execute_batch(
            "ALTER TABLE print_pin_files RENAME TO old_print_pin_files;
             ALTER TABLE print_pin_units RENAME TO old_print_pin_units;
             ALTER TABLE print_pins RENAME TO old_print_pins;",
        )
        .await?;
    }
    if choices {
        conn.execute("ALTER TABLE print_choices RENAME TO old_print_choices", ())
            .await?;
    }
    if pins || choices {
        conn.execute_batch(TABLES).await?;
    }
    if pins {
        conn.execute_batch(
            "INSERT INTO print_pins (pin_id, work_id, cut, scope, info_hash, provider_id,
                release_group, curation_tier, numbering_scheme, pinned_at, last_used_at, revision)
             SELECT pin_id, work_id, cut, scope, info_hash, provider_id,
                release_group, curation_tier, numbering_scheme, pinned_at, last_used_at, revision
             FROM old_print_pins;
             INSERT INTO print_pin_files (pin_id, unit_kind, season_num, unit_start, unit_end,
                file_idx, file_path, byte_length, provider_file_id, confidence, state, path_only)
             SELECT pin_id, unit_kind, season_num, unit_start, unit_end,
                file_idx, file_path, byte_length, provider_file_id, confidence, state, path_only
             FROM old_print_pin_files;
             INSERT INTO print_pin_units (pin_id, unit_kind, season_key, unit_start, unit_end, file_idx)
             SELECT pin_id, unit_kind, season_key, unit_start, unit_end, file_idx FROM old_print_pin_units;
             DROP TABLE old_print_pin_files;
             DROP TABLE old_print_pin_units;
             DROP TABLE old_print_pins;",
        ).await.context("preserve household print inventories")?;
    }
    if choices {
        conn.execute_batch(
            "INSERT INTO print_choices (work_id, cut, generation, disabled, learned)
             SELECT work_id, cut, generation, disabled, learned FROM old_print_choices;
             DROP TABLE old_print_choices;",
        )
        .await
        .context("preserve household print choices and opt-outs")?;
    }
    if !has_column(conn, "print_pin_bindings", "learned").await? {
        // An archived binding has no reliable provenance once its choice
        // was replaced. Never infer automation from a curated filename.
        conn.execute_batch(
            "ALTER TABLE print_pin_bindings ADD COLUMN learned INTEGER NOT NULL DEFAULT 0;
             UPDATE print_pin_bindings SET learned = 1 WHERE pin_id IN (
                SELECT p.pin_id FROM print_pins p JOIN print_choices c
                ON p.work_id = c.work_id AND p.cut = c.cut AND p.viewer_id = c.viewer_id
                WHERE c.learned = 1
             );",
        )
        .await
        .context("preserve learned print binding provenance")?;
    }
    // The old inventory retained its index names until DROP TABLE.
    conn.execute_batch(INDEXES_AND_SEQUENCE).await?;
    // IntroDB now uses a local bulk snapshot instead of per-episode KV rows.
    // Delete only the legacy v1 and v2 IntroDB key ranges using the existing
    // brain_kv primary index, preserving AniSkip slots and IMDb crosswalk keys.
    conn.execute_batch(
        "DELETE FROM brain_kv
         WHERE (key >= 'segments:v1:introdb:' AND key < 'segments:v1:introdb;')
            OR (key >= 'segments:v2:slots:introdb:' AND key < 'segments:v2:slots:introdb;');",
    )
    .await?;
    Ok(())
}
