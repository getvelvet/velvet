//! Durable print inventory, indexed range lookup and exact playback bindings.

use std::collections::{BTreeMap, HashSet};

use crate::sqlite::{Connection, Row, Value as SqlValue, params};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use velvet_proto::pins::{
    FileDefect, FileIdentity, PinFile, PinFileState, PinHit, PinInventory, PinNextFrom,
    PinRevision, PinSelection, PinSpec, PinUnit, PrintPin, UnitSpan,
};
use velvet_proto::{UnitKind, WatchCut};

use crate::{VelvetDb, viewer};

mod choices;
mod schema;
pub use choices::{ChoiceEpoch, PrintChoice};
pub(crate) use schema::migrate;

pub const MAX_PIN_FILES: usize = 4096;
pub const MAX_FILE_BYTES: u64 = (1 << 53) - 1;

const ACTIVE: &str = "SELECT pin_id, revision, work_id, cut, scope, info_hash, provider_id,
    release_group, curation_tier, numbering_scheme, pinned_at, last_used_at
    FROM print_pins WHERE work_id = ?1 AND cut = ?2 AND viewer_id = ?3";
const UNIT_RUN: &str =
    "SELECT unit_end, file_idx FROM print_pin_units INDEXED BY print_pin_units_seek
    WHERE pin_id = ?1 AND unit_kind = ?2 AND season_key = ?3 AND unit_start <= ?4
    ORDER BY unit_start DESC LIMIT 1";
const EXACT_FILE: &str = "SELECT file_idx, file_path, byte_length, provider_file_id,
    unit_kind, season_num, unit_start, unit_end, confidence, state, path_only
    FROM print_pin_files INDEXED BY print_pin_files_key
    WHERE pin_id = ?1 AND file_idx = ?2";
const FILES: &str = "SELECT file_idx, file_path, byte_length, provider_file_id,
    unit_kind, season_num, unit_start, unit_end, confidence, state, path_only
    FROM print_pin_files INDEXED BY print_pin_files_key
    WHERE pin_id = ?1 ORDER BY file_idx";
const FAILURE: &str = "SELECT 1 FROM print_pin_failures
    WHERE work_id = ?1 AND info_hash = ?2 AND file_path = ?3 AND byte_length = ?4";
const FAILURES: &str = "SELECT file_path, byte_length FROM print_pin_failures
    WHERE work_id = ?1 AND info_hash = ?2";
const BINDING: &str = "SELECT pin_id, revision, work_id, cut, scope, info_hash, provider_id,
    release_group, curation_tier, numbering_scheme, pinned_at, last_used_at,
    file_idx, file_path, byte_length, provider_file_id,
    unit_kind, season_num, unit_start, unit_end, confidence, 'verified', path_only, requested_unit
    FROM print_pin_bindings WHERE playback_id = ?1 AND viewer_id = ?2";
const PRUNE_BINDINGS: &str = "DELETE FROM print_pin_bindings INDEXED BY print_pin_bindings_work
    WHERE work_id = ?1 AND last_used_at < ?2 AND viewer_id = ?3";
const TOUCH_BINDING: &str = "UPDATE print_pin_bindings
    SET last_used_at = ?2 WHERE playback_id = ?1 AND last_used_at < ?2 AND viewer_id = ?3";
const BINDING_RETENTION_DAYS: i64 = 90;
const DELETE_PIN: &str = "DELETE FROM print_pins WHERE pin_id = ?1 AND viewer_id = ?2";
const DELETE_FAILURE: &str = "DELETE FROM print_pin_failures
    WHERE work_id = ?1 AND info_hash = ?2 AND file_path = ?3 AND byte_length = ?4";
const ACTIVE_COPIES: &str = "SELECT pin_id FROM print_pins WHERE work_id = ?1 AND info_hash = ?2";
const MATCHING_FILE: &str = "SELECT file_idx FROM print_pin_files INDEXED BY print_pin_files_path
    WHERE pin_id = ?1 AND file_path = ?2 AND byte_length = ?3";
const MAPPED_FILE: &str = "SELECT 1 FROM print_pin_units INDEXED BY print_pin_units_file
    WHERE pin_id = ?1 AND file_idx = ?2 LIMIT 1";
const SET_FILE_STATE: &str = "UPDATE print_pin_files INDEXED BY print_pin_files_key
    SET state = ?3 WHERE pin_id = ?1 AND file_idx = ?2 AND state <> ?3";
const BUMP_REVISION: &str = "UPDATE print_pins SET revision = revision + 1 WHERE pin_id = ?1";
const TOUCH: &str = "UPDATE print_pins SET last_used_at = ?2
    WHERE pin_id = ?1 AND last_used_at < ?2 AND viewer_id = ?3";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinFault {
    Missing,
    Conflict,
    Quarantined,
    ProviderUnavailable,
}

impl std::fmt::Display for PinFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => "pin, playback binding or unit not found",
            Self::Conflict => "pin revision or playback selection changed",
            Self::Quarantined => "pinned unit is quarantined",
            Self::ProviderUnavailable => "pin provider cannot resolve the selected file",
        })
    }
}

impl std::error::Error for PinFault {}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn wire(value: impl serde_json_value::WireEnum) -> Result<String> {
    value.to_wire()
}

mod serde_json_value {
    // These values are stored with the same spelling as the corresponding wire enum.
    pub(super) trait WireEnum {
        fn to_wire(self) -> anyhow::Result<String>;
    }

    macro_rules! wire_enum {
        ($($ty:ty),* $(,)?) => {$(
            impl WireEnum for $ty {
                fn to_wire(self) -> anyhow::Result<String> {
                    match serde_json::to_value(self)? {
                        serde_json::Value::String(value) => Ok(value),
                        _ => anyhow::bail!("expected string enum"),
                    }
                }
            }
        )*};
    }

    use velvet_proto::pins::{CurationTier, FileDefect, NumberingScheme, PinScope};
    wire_enum!(CurationTier, FileDefect, NumberingScheme, PinScope);
}

fn pin_viewer() -> Result<String, PinFault> {
    let id = viewer::current();
    if id == viewer::GUEST {
        return Err(PinFault::Missing);
    }
    Ok(id)
}

/// Called inside viewer retirement's transaction. Inventory rows follow
/// their globally unique pin ID, including on deletion via the foreign keys.
/// The file defect ledger belongs to the work, independent of its viewers.
pub(crate) async fn retire(conn: &Connection, old: &str, new: Option<&str>) -> Result<()> {
    // Profile management validates explicit old/new ids in viewer::retire_viewer.
    // The currently selected screen (which may be Guest) owns neither operation.
    for table in ["print_pins", "print_choices", "print_pin_bindings"] {
        if let Some(new) = new {
            let mut existing = conn
                .query(
                    format!("SELECT 1 FROM {table} WHERE viewer_id = ?1 LIMIT 1"),
                    (new,),
                )
                .await?;
            ensure!(
                existing.next().await?.is_none(),
                "profile already has print data"
            );
            drop(existing);
            conn.execute(
                format!("UPDATE {table} SET viewer_id = ?2 WHERE viewer_id = ?1"),
                (old, new),
            )
            .await?;
        } else {
            conn.execute(format!("DELETE FROM {table} WHERE viewer_id = ?1"), (old,))
                .await?;
        }
    }
    Ok(())
}

fn read_pin(row: &Row) -> Result<PrintPin> {
    Ok(PrintPin {
        revision: PinRevision {
            pin_id: row.get(0)?,
            revision: row.get(1)?,
        },
        work_id: row.get(2)?,
        spec: PinSpec {
            cut: WatchCut::parse(&row.get::<String>(3)?).context("invalid stored cut")?,
            scope: serde_json::from_value(Value::String(row.get(4)?))?,
            info_hash: row.get(5)?,
            provider_id: row.get(6)?,
            release_group: row.get(7)?,
            curation_tier: serde_json::from_value(Value::String(row.get(8)?))?,
            numbering_scheme: serde_json::from_value(Value::String(row.get(9)?))?,
        },
        pinned_at: DateTime::parse_from_rfc3339(&row.get::<String>(10)?)?.to_utc(),
        last_used_at: DateTime::parse_from_rfc3339(&row.get::<String>(11)?)?.to_utc(),
    })
}

fn read_file(row: &Row, offset: usize) -> Result<PinFile> {
    let unit_start = u32::try_from(row.get::<i64>(offset + 6)?)?;
    Ok(PinFile {
        file_idx: u32::try_from(row.get::<i64>(offset)?)?,
        path_only: row.get::<i64>(offset + 10)? != 0,
        file_path: row.get(offset + 1)?,
        byte_length: u64::try_from(row.get::<i64>(offset + 2)?)?,
        provider_file_id: row.get(offset + 3)?,
        span: if unit_start == 0 {
            None
        } else {
            Some(UnitSpan {
                unit_kind: UnitKind::parse(&row.get::<String>(offset + 4)?)
                    .context("invalid stored unit kind")?,
                season_num: row
                    .get::<Option<i64>>(offset + 5)?
                    .map(u16::try_from)
                    .transpose()?,
                unit_start,
                unit_end: u32::try_from(row.get::<i64>(offset + 7)?)?,
            })
        },
        confidence: row.get(offset + 8)?,
        state: serde_json::from_value(Value::String(row.get(offset + 9)?))?,
    })
}

async fn active(
    conn: &Connection,
    viewer: &str,
    work_id: i64,
    cut: WatchCut,
) -> Result<Option<PrintPin>> {
    let mut rows = conn
        .prepare_cached(ACTIVE)
        .await?
        .query(params![work_id, cut.as_str(), viewer])
        .await?;
    rows.next().await?.as_ref().map(read_pin).transpose()
}

async fn exact_file(conn: &Connection, pin_id: i64, idx: u32) -> Result<PinFile> {
    let mut rows = conn
        .prepare_cached(EXACT_FILE)
        .await?
        .query(params![pin_id, i64::from(idx)])
        .await?;
    read_file(&rows.next().await?.ok_or(PinFault::Missing)?, 0)
}

fn season_key(season: Option<u16>) -> i64 {
    season.map_or(-1, i64::from)
}

async fn unit_run(conn: &Connection, pin_id: i64, unit: PinUnit) -> Result<(u32, u32)> {
    let mut rows = conn
        .prepare_cached(UNIT_RUN)
        .await?
        .query(params![
            pin_id,
            unit.unit_kind.as_str(),
            season_key(unit.season_num),
            i64::from(unit.unit)
        ])
        .await?;
    let row = rows.next().await?.ok_or(PinFault::Missing)?;
    let end = u32::try_from(row.get::<i64>(0)?)?;
    ensure!(end >= unit.unit, PinFault::Missing);
    let idx = row.get::<Option<i64>>(1)?.ok_or(PinFault::Quarantined)?;
    Ok((end, u32::try_from(idx)?))
}

async fn lookup(conn: &Connection, pin: PrintPin, unit: PinUnit) -> Result<PinHit> {
    let pin_id = pin.revision.pin_id;
    let (_, idx) = unit_run(conn, pin_id, unit).await?;
    let file = exact_file(conn, pin_id, idx).await?;
    ensure!(file.state == PinFileState::Verified, PinFault::Quarantined);
    let hit = PinHit { pin, file, unit };
    validate_hit(conn, &hit).await?;
    Ok(hit)
}

async fn validate_hit(conn: &Connection, hit: &PinHit) -> Result<()> {
    let mut rows = conn
        .prepare_cached(FAILURE)
        .await?
        .query(params![
            hit.pin.work_id,
            hit.pin.spec.info_hash.as_str(),
            hit.file.file_path.as_str(),
            hit.file.byte_length as i64
        ])
        .await?;
    ensure!(rows.next().await?.is_none(), PinFault::Quarantined);
    Ok(())
}

async fn file_failures(
    conn: &Connection,
    work_id: i64,
    hash: &str,
) -> Result<HashSet<(String, i64)>> {
    let mut rows = conn
        .prepare_cached(FAILURES)
        .await?
        .query(params![work_id, hash])
        .await?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().await? {
        out.insert((row.get(0)?, row.get(1)?));
    }
    Ok(out)
}

async fn binding(conn: &Connection, viewer: &str, playback_id: &str) -> Result<Option<PinHit>> {
    let mut rows = conn
        .prepare_cached(BINDING)
        .await?
        .query(params![playback_id, viewer])
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let pin = read_pin(&row)?;
    let file = read_file(&row, 12)?;
    let span = file.span.context("bound file is missing a unit span")?;
    let unit = PinUnit {
        unit_kind: span.unit_kind,
        season_num: span.season_num,
        unit: u32::try_from(row.get::<i64>(23)?)?,
    };
    let cutoff = Utc::now() - chrono::Duration::days(BINDING_RETENTION_DAYS);
    ensure!(pin.last_used_at >= cutoff, PinFault::Missing);
    Ok(Some(PinHit { pin, file, unit }))
}

async fn save_binding(
    conn: &Connection,
    viewer: &str,
    playback_id: &str,
    hit: &PinHit,
) -> Result<()> {
    let cutoff = (Utc::now() - chrono::Duration::days(BINDING_RETENTION_DAYS))
        .to_rfc3339_opts(SecondsFormat::Nanos, true);
    conn.prepare_cached(PRUNE_BINDINGS)
        .await?
        .execute(params![hit.pin.work_id, cutoff, viewer])
        .await?;
    // Persist the immutable selection in DB columns rather than the mutable
    // HTTP wire representation. This statement runs inside the binding tx.
    let inserted = conn
        .prepare_cached(
            "INSERT INTO print_pin_bindings (
        playback_id, work_id, pin_id, revision, cut, scope, info_hash, provider_id,
        release_group, curation_tier, numbering_scheme, pinned_at, last_used_at,
        file_idx, file_path, byte_length, provider_file_id, unit_kind, season_num,
        unit_start, unit_end, confidence, path_only, requested_unit, viewer_id, learned)
        SELECT ?1, p.work_id, p.pin_id, p.revision, p.cut, p.scope, p.info_hash, p.provider_id,
            p.release_group, p.curation_tier, p.numbering_scheme, p.pinned_at, ?2,
            f.file_idx, f.file_path, f.byte_length, f.provider_file_id, f.unit_kind, f.season_num,
            f.unit_start, f.unit_end, f.confidence, f.path_only, ?3, p.viewer_id, COALESCE(c.learned, 0)
        FROM print_pins AS p CROSS JOIN print_pin_files AS f INDEXED BY print_pin_files_key
        LEFT JOIN print_choices AS c ON c.work_id = p.work_id AND c.cut = p.cut AND c.viewer_id = p.viewer_id
        WHERE p.pin_id = ?4 AND f.pin_id = ?4 AND f.file_idx = ?5 AND p.viewer_id = ?6
        ON CONFLICT (playback_id) DO NOTHING",
        )
        .await?
        .execute(params![
            playback_id,
            timestamp(),
            i64::from(hit.unit.unit),
            hit.pin.revision.pin_id,
            i64::from(hit.file.file_idx),
            viewer
        ])
        .await?;
    // A playback ID already owned by another viewer cannot be rebound.
    ensure!(inserted == 1, PinFault::Conflict);
    Ok(())
}

struct Run {
    span: UnitSpan,
    idx: Option<u32>,
}

/// Derive disjoint runs before taking the connection lock. Ambiguous members
/// remain in the inventory with their original coordinates for inspection.
fn build_runs(files: &mut [PinFile]) -> Vec<Run> {
    let mut groups = BTreeMap::<_, Vec<usize>>::new();
    for (index, file) in files.iter().enumerate() {
        if let Some(span) = file.span {
            groups
                .entry((span.unit_kind, span.season_num))
                .or_default()
                .push(index);
        }
    }
    for (kind, group) in groups.iter().filter(|((_, season), _)| season.is_none()) {
        let mut seasonal: Vec<_> = groups
            .iter()
            .filter(|((other, season), _)| *other == kind.0 && season.is_some())
            .flat_map(|(_, entries)| entries.iter().copied())
            .collect();
        if seasonal.is_empty() {
            continue;
        }
        // Each side gets a sorted prefix maximum of ends, so cross-numbering
        // overlap detection is independent of pack size and nesting depth.
        let mut unseasoned = group.clone();
        let seasonal_targets = seasonal.clone();
        for (source, targets) in [(&mut seasonal, group), (&mut unseasoned, &seasonal_targets)] {
            source.sort_unstable_by_key(|idx| files[*idx].span.unwrap().unit_start);
            let mut end = 0;
            let ranges: Vec<_> = source
                .iter()
                .map(|idx| {
                    let span = files[*idx].span.unwrap();
                    end = end.max(span.unit_end);
                    (span.unit_start, end)
                })
                .collect();
            for idx in targets {
                let span = files[*idx].span.unwrap();
                let bound = ranges.partition_point(|(start, _)| *start <= span.unit_end);
                if bound > 0 && ranges[bound - 1].1 >= span.unit_start {
                    files[*idx].state = PinFileState::Quarantined;
                }
            }
        }
    }
    let mut runs = Vec::new();
    for (_, mut group) in groups {
        group.sort_unstable_by_key(|idx| files[*idx].span.unwrap().unit_start);
        let mut remaining = group.as_slice();
        while let Some((&first, tail)) = remaining.split_first() {
            let mut span = files[first].span.unwrap();
            let mut count = 1;
            for idx in tail {
                let candidate = files[*idx].span.unwrap();
                if candidate.unit_start > span.unit_end {
                    break;
                }
                span.unit_end = span.unit_end.max(candidate.unit_end);
                count += 1;
            }
            let idx = if count == 1 && files[first].state == PinFileState::Verified {
                Some(files[first].file_idx)
            } else {
                for idx in &remaining[..count] {
                    files[*idx].state = PinFileState::Quarantined;
                }
                None
            };
            runs.push(Run { span, idx });
            remaining = &remaining[count..];
        }
    }
    runs
}

fn file_params(pin_id: i64, file: &PinFile) -> Vec<SqlValue> {
    let span = file.span;
    vec![
        pin_id.into(),
        span.map_or("episode", |span| span.unit_kind.as_str())
            .to_owned()
            .into(),
        span.and_then(|span| span.season_num)
            .map(i64::from)
            .map_or(SqlValue::Null, SqlValue::Integer),
        i64::from(span.map_or(0, |span| span.unit_start)).into(),
        i64::from(span.map_or(0, |span| span.unit_end)).into(),
        i64::from(file.file_idx).into(),
        file.file_path.clone().into(),
        (file.byte_length as i64).into(),
        file.provider_file_id
            .clone()
            .map_or(SqlValue::Null, SqlValue::Text),
        SqlValue::Real(file.confidence),
        match file.state {
            PinFileState::Verified => "verified",
            PinFileState::Quarantined => "quarantined",
        }
        .to_owned()
        .into(),
        i64::from(file.path_only).into(),
    ]
}

async fn write_inventory(
    conn: &Connection,
    pin_id: i64,
    files: &[PinFile],
    runs: &[Run],
) -> Result<()> {
    // Keep the write transaction short for large season or franchise packs.
    const BATCH: usize = 32;
    for chunk in files.chunks(BATCH) {
        let values = std::iter::repeat_n("(?,?,?,?,?,?,?,?,?,?,?,?)", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "INSERT INTO print_pin_files
            (pin_id, unit_kind, season_num, unit_start, unit_end, file_idx, file_path,
             byte_length, provider_file_id, confidence, state, path_only) VALUES {values}"
        );
        let params: Vec<_> = chunk
            .iter()
            .flat_map(|file| file_params(pin_id, file))
            .collect();
        conn.prepare_cached(&sql).await?.execute(params).await?;
    }
    for chunk in runs.chunks(BATCH) {
        let values = std::iter::repeat_n("(?,?,?,?,?,?)", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "INSERT INTO print_pin_units
            (pin_id, unit_kind, season_key, unit_start, unit_end, file_idx) VALUES {values}"
        );
        let params: Vec<SqlValue> = chunk
            .iter()
            .flat_map(|Run { span, idx }| {
                [
                    pin_id.into(),
                    span.unit_kind.as_str().to_owned().into(),
                    season_key(span.season_num).into(),
                    i64::from(span.unit_start).into(),
                    i64::from(span.unit_end).into(),
                    idx.map_or(SqlValue::Null, |value| i64::from(value).into()),
                ]
            })
            .collect();
        conn.prepare_cached(&sql).await?.execute(params).await?;
    }
    Ok(())
}

impl VelvetDb {
    // Serialize the retirement check with every write, including an outcome
    // that observed an empty slot before its viewer was deleted or imported.
    async fn pin_tx<T>(
        &self,
        write: impl AsyncFnOnce(&Connection, &str) -> Result<T>,
    ) -> Result<T> {
        let id = pin_viewer()?;
        self.write_tx("commit print pin transaction", async |conn| {
            viewer::writable(conn, &id).await?;
            write(conn, &id).await
        })
        .await
    }

    pub async fn install_print_pin(
        &self,
        work_id: i64,
        expected: Option<PinRevision>,
        spec: PinSpec,
        files: Vec<PinFile>,
    ) -> Result<PinInventory> {
        self.install_pin(work_id, expected, spec, files, None).await
    }

    /// Learning can only fill the exact slot the user started playing from.
    /// A clear leaves an epoch even when the slot is empty again.
    pub async fn learn_print_pin(
        &self,
        work_id: i64,
        observed: ChoiceEpoch,
        spec: PinSpec,
        files: Vec<PinFile>,
    ) -> Result<PinInventory> {
        ensure!(!observed.disabled && files.len() >= 2, PinFault::Conflict);
        self.install_pin(work_id, observed.active, spec, files, Some(observed))
            .await
    }

    async fn install_pin(
        &self,
        work_id: i64,
        expected: Option<PinRevision>,
        spec: PinSpec,
        mut files: Vec<PinFile>,
        learned: Option<ChoiceEpoch>,
    ) -> Result<PinInventory> {
        ensure!(
            (1..=MAX_PIN_FILES).contains(&files.len()),
            "invalid inventory size"
        );
        for file in &files {
            ensure!(
                (1..=MAX_FILE_BYTES).contains(&file.byte_length),
                "invalid inventory byte length"
            );
            ensure!((0.0..=1.0).contains(&file.confidence), "invalid confidence");
            if let Some(span) = file.span {
                ensure!(
                    span.unit_start > 0 && span.unit_end >= span.unit_start,
                    "invalid unit span"
                );
            } else {
                ensure!(
                    file.state == PinFileState::Quarantined,
                    "unmapped file must be quarantined"
                );
            }
        }
        files.sort_unstable_by_key(|file| file.file_idx);
        let runs = build_runs(&mut files);
        self.pin_tx(async |conn, viewer| {
            let current = active(conn, viewer, work_id, spec.cut).await?;
            ensure!(
                expected == current.as_ref().map(|p| p.revision),
                PinFault::Conflict
            );
            if let Some(observed) = learned {
                let epoch = choices::epoch(conn, viewer, work_id, spec.cut, expected).await?;
                ensure!(epoch == observed && !epoch.disabled, PinFault::Conflict);
            }
            let mut work = conn
                .prepare_cached("SELECT 1 FROM works WHERE work_id = ?1")
                .await?
                .query(params![work_id])
                .await?;
            ensure!(work.next().await?.is_some(), PinFault::Missing);
            drop(work);
            let mut allocation = conn
                .prepare_cached(
                    "UPDATE print_pin_sequence
                SET next_id = next_id + 1 WHERE singleton = 1 AND next_id < 9223372036854775807
                RETURNING next_id - 1",
                )
                .await?
                .query(())
                .await?;
            let pin_id: i64 = allocation
                .next()
                .await?
                .context("print pin ids exhausted")?
                .get(0)?;
            ensure!(
                allocation.next().await?.is_none(),
                "invalid print pin allocator"
            );
            drop(allocation);
            if let Some(current) = current {
                conn.prepare_cached(DELETE_PIN)
                    .await?
                    .execute(params![current.revision.pin_id, viewer])
                    .await?;
            }
            let now = timestamp();
            conn.prepare_cached(
                "INSERT INTO print_pins
                (pin_id, work_id, cut, scope, info_hash, provider_id, release_group, curation_tier,
                 numbering_scheme, pinned_at, last_used_at, viewer_id)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11)",
            )
            .await?
            .execute(params![
                pin_id,
                work_id,
                spec.cut.as_str(),
                wire(spec.scope)?,
                spec.info_hash.as_str(),
                spec.provider_id.as_str(),
                spec.release_group.clone(),
                wire(spec.curation_tier)?,
                wire(spec.numbering_scheme)?,
                now,
                viewer
            ])
            .await?;
            let failures = file_failures(conn, work_id, &spec.info_hash).await?;
            for file in &mut files {
                if failures.contains(&(file.file_path.clone(), file.byte_length as i64)) {
                    file.state = PinFileState::Quarantined;
                }
            }
            if learned.is_some() {
                ensure!(
                    files.iter().all(|file| file.state == PinFileState::Verified
                        && file
                            .span
                            .is_some_and(|span| span.unit_start == span.unit_end)),
                    PinFault::Quarantined
                );
            }
            write_inventory(conn, pin_id, &files, &runs).await?;
            choices::advance(conn, viewer, work_id, spec.cut, false, learned.is_some()).await?;
            let pin = active(conn, viewer, work_id, spec.cut)
                .await?
                .context("new print pin missing")?;
            Ok(PinInventory { pin, files })
        })
        .await
    }

    pub async fn print_pin(&self, work_id: i64, cut: WatchCut) -> Result<PinInventory> {
        let viewer = pin_viewer()?;
        let conn = self.lock_conn().await?;
        let pin = active(&conn, &viewer, work_id, cut)
            .await?
            .ok_or(PinFault::Missing)?;
        let mut rows = conn
            .prepare_cached(FILES)
            .await?
            .query(params![pin.revision.pin_id])
            .await?;
        let mut files = Vec::new();
        while let Some(row) = rows.next().await? {
            files.push(read_file(&row, 0)?);
        }
        Ok(PinInventory { pin, files })
    }

    pub async fn clear_print_pin(
        &self,
        work_id: i64,
        cut: WatchCut,
        expected: PinRevision,
    ) -> Result<()> {
        self.pin_tx(async |conn, viewer| {
            let pin = active(conn, viewer, work_id, cut)
                .await?
                .ok_or(PinFault::Missing)?;
            ensure!(pin.revision == expected, PinFault::Conflict);
            conn.prepare_cached(DELETE_PIN)
                .await?
                .execute(params![expected.pin_id, viewer])
                .await?;
            choices::advance(conn, viewer, work_id, cut, true, false).await
        })
        .await
    }

    pub async fn lookup_print_pin(
        &self,
        work_id: i64,
        cut: WatchCut,
        unit: PinUnit,
    ) -> Result<PinHit> {
        let viewer = pin_viewer()?;
        let conn = self.lock_conn().await?;
        lookup(
            &conn,
            active(&conn, &viewer, work_id, cut)
                .await?
                .ok_or(PinFault::Missing)?,
            unit,
        )
        .await
    }

    pub async fn next_print_pin(
        &self,
        work_id: i64,
        cut: WatchCut,
        from: PinNextFrom,
    ) -> Result<PinHit> {
        let viewer = pin_viewer()?;
        let conn = self.lock_conn().await?;
        let pin = active(&conn, &viewer, work_id, cut)
            .await?
            .ok_or(PinFault::Missing)?;
        let (current, end) = match from {
            PinNextFrom::Target { target } => return lookup(&conn, pin, target).await,
            PinNextFrom::Unit { current } => {
                let (end, _) = unit_run(&conn, pin.revision.pin_id, current).await?;
                (current, end)
            }
            PinNextFrom::Binding { pin_playback_id } => {
                let hit = binding(&conn, &viewer, &pin_playback_id)
                    .await?
                    .ok_or(PinFault::Missing)?;
                ensure!(hit.pin.work_id == work_id, PinFault::Missing);
                ensure!(hit.pin.spec.cut == cut, PinFault::Conflict);
                (
                    hit.unit,
                    hit.file.span.context("bound span missing")?.unit_end,
                )
            }
        };
        ensure!(current.unit_kind == UnitKind::Episode, PinFault::Missing);
        let unit = end.checked_add(1).ok_or(PinFault::Missing)?;
        lookup(&conn, pin, PinUnit { unit, ..current }).await
    }

    pub async fn bind_print_pin(
        &self,
        work_id: i64,
        cut: WatchCut,
        unit: PinUnit,
        expected: PinRevision,
        playback_id: &str,
        mode: PinBindMode<'_>,
    ) -> Result<PinHit> {
        self.pin_tx(async |conn, viewer| {
            if let Some(hit) = binding(conn, viewer, playback_id).await? {
                ensure!(
                    hit.pin.work_id == work_id
                        && hit.pin.spec.cut == cut
                        && hit.unit == unit
                        && hit.pin.revision == expected,
                    PinFault::Conflict
                );
                mode.validate(&hit)?;
                validate_hit(conn, &hit).await?;
                return Ok(hit);
            }
            let pin = active(conn, viewer, work_id, cut)
                .await?
                .ok_or(PinFault::Missing)?;
            ensure!(pin.revision == expected, PinFault::Conflict);
            let hit = lookup(conn, pin, unit).await?;
            mode.validate(&hit)?;
            save_binding(conn, viewer, playback_id, &hit).await?;
            // Return the bound timestamps so retries observe a stable snapshot.
            let hit = binding(conn, viewer, playback_id)
                .await?
                .context("binding write did not persist")?;
            Ok(hit)
        })
        .await
    }

    pub async fn print_pin_binding(&self, work_id: i64, playback_id: &str) -> Result<PinHit> {
        let viewer = pin_viewer()?;
        let conn = self.lock_conn().await?;
        let hit = binding(&conn, &viewer, playback_id)
            .await?
            .ok_or(PinFault::Missing)?;
        ensure!(hit.pin.work_id == work_id, PinFault::Missing);
        validate_hit(&conn, &hit).await?;
        Ok(hit)
    }

    /// A pin ID belongs to one installation for its entire lifetime. An
    /// old binding must keep its own provenance after a replacement or clear.
    pub async fn print_was_learned(&self, pin_id: i64) -> Result<bool> {
        let viewer = pin_viewer()?;
        let conn = self.lock_conn().await?;
        let mut rows = conn.prepare_cached(
            "SELECT COALESCE(c.learned, 0) FROM print_pins p
             LEFT JOIN print_choices c ON c.work_id = p.work_id AND c.cut = p.cut AND c.viewer_id = p.viewer_id
             WHERE p.pin_id = ?1 AND p.viewer_id = ?2
             UNION ALL
             SELECT learned FROM print_pin_bindings WHERE pin_id = ?1 AND viewer_id = ?2 LIMIT 1"
        ).await?.query(params![pin_id, viewer]).await?;
        Ok(rows.next().await?.ok_or(PinFault::Missing)?.get::<i64>(0)? != 0)
    }

    pub async fn finish_print_pin_play(&self, work_id: i64, playback_id: &str) -> Result<()> {
        self.pin_tx(async |conn, viewer| {
            let hit = binding(conn, viewer, playback_id)
                .await?
                .ok_or(PinFault::Missing)?;
            ensure!(hit.pin.work_id == work_id, PinFault::Missing);
            validate_hit(conn, &hit).await?;
            let now = timestamp();
            conn.prepare_cached(TOUCH_BINDING)
                .await?
                .execute(params![playback_id, now.as_str(), viewer])
                .await?;
            conn.prepare_cached(TOUCH)
                .await?
                .execute(params![hit.pin.revision.pin_id, now, viewer])
                .await?;
            Ok(())
        })
        .await
    }

    pub async fn quarantine_print_file(
        &self,
        work_id: i64,
        report: PinFileReport<'_>,
        reason: FileDefect,
    ) -> Result<()> {
        self.pin_tx(async |conn, viewer| {
            let identity = match report {
                PinFileReport::Binding(playback_id) => {
                    let hit = binding(conn, viewer, playback_id)
                        .await?
                        .ok_or(PinFault::Missing)?;
                    ensure!(hit.pin.work_id == work_id, PinFault::Missing);
                    hit.identity()
                }
                PinFileReport::Active {
                    cut,
                    expected,
                    file_idx,
                } => {
                    let pin = active(conn, viewer, work_id, cut)
                        .await?
                        .ok_or(PinFault::Missing)?;
                    ensure!(pin.revision == expected, PinFault::Conflict);
                    let file = exact_file(conn, expected.pin_id, file_idx).await?;
                    FileIdentity {
                        info_hash: pin.spec.info_hash,
                        file_path: file.file_path,
                        byte_length: file.byte_length,
                    }
                }
            };
            let inserted = conn
                .prepare_cached(
                    "INSERT INTO print_pin_failures
                (work_id, info_hash, file_path, byte_length, reason, reported_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT (work_id, info_hash, file_path, byte_length) DO NOTHING",
                )
                .await?
                .execute(params![
                    work_id,
                    identity.info_hash.as_str(),
                    identity.file_path.as_str(),
                    identity.byte_length as i64,
                    wire(reason)?,
                    timestamp()
                ])
                .await?;
            if inserted != 0 {
                stamp_copies(conn, work_id, &identity, false).await?;
            }
            Ok(())
        })
        .await
    }

    pub async fn forgive_print_file(&self, work_id: i64, identity: &FileIdentity) -> Result<()> {
        self.pin_tx(async |conn, _| {
            let deleted = conn
                .prepare_cached(DELETE_FAILURE)
                .await?
                .execute(params![
                    work_id,
                    identity.info_hash.as_str(),
                    identity.file_path.as_str(),
                    identity.byte_length as i64
                ])
                .await?;
            if deleted != 0 {
                stamp_copies(conn, work_id, identity, true).await?;
            }
            Ok(())
        })
        .await
    }
}

/// Check the intended proof route in the same transaction that binds the file.
pub enum PinBindMode<'a> {
    Provider(&'a str),
    Providers(&'a [String]),
    Selection(&'a PinSelection),
}

impl PinBindMode<'_> {
    fn validate(&self, hit: &PinHit) -> Result<()> {
        match self {
            Self::Provider(provider) => ensure!(
                hit.pin.spec.provider_id == *provider,
                PinFault::ProviderUnavailable
            ),
            Self::Providers(providers) => ensure!(
                providers.contains(&hit.pin.spec.provider_id),
                PinFault::ProviderUnavailable
            ),
            Self::Selection(selection) => {
                ensure!(hit.selection() == **selection, PinFault::Conflict)
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub enum PinFileReport<'a> {
    Binding(&'a str),
    Active {
        cut: WatchCut,
        expected: PinRevision,
        file_idx: u32,
    },
}

// Only byte-level evidence crosses viewer and cut boundaries. Match the
// same work, hash, full path and length before changing any active copy.
async fn stamp_copies(
    conn: &Connection,
    work_id: i64,
    identity: &FileIdentity,
    forgive: bool,
) -> Result<()> {
    let mut rows = conn
        .prepare_cached(ACTIVE_COPIES)
        .await?
        .query(params![work_id, identity.info_hash.as_str()])
        .await?;
    let mut active_ids = Vec::new();
    while let Some(row) = rows.next().await? {
        active_ids.push(row.get::<i64>(0)?);
    }
    drop(rows);
    for pin_id in active_ids {
        let mut rows = conn
            .prepare_cached(MATCHING_FILE)
            .await?
            .query(params![
                pin_id,
                identity.file_path.as_str(),
                identity.byte_length as i64
            ])
            .await?;
        let Some(row) = rows.next().await? else {
            continue;
        };
        let idx: i64 = row.get(0)?;
        drop(rows);
        if forgive {
            let mut mapped = conn
                .prepare_cached(MAPPED_FILE)
                .await?
                .query(params![pin_id, idx])
                .await?;
            if mapped.next().await?.is_none() {
                continue;
            }
        }
        let state = if forgive { "verified" } else { "quarantined" };
        let changed = conn
            .prepare_cached(SET_FILE_STATE)
            .await?
            .execute(params![pin_id, idx, state])
            .await?;
        if changed > 0 {
            conn.prepare_cached(BUMP_REVISION)
                .await?
                .execute(params![pin_id])
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use velvet_proto::{EntityKind, WorkDomain, WorkRecord};

    mod profiles;

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    async fn work(db: &VelvetDb) -> i64 {
        db.create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "The Example Cour",
        ))
        .await
        .unwrap()
    }

    fn spec(hash: &str) -> PinSpec {
        PinSpec {
            cut: WatchCut::Default,
            scope: Default::default(),
            info_hash: hash.into(),
            provider_id: "premiumize".into(),
            release_group: None,
            curation_tier: Default::default(),
            numbering_scheme: velvet_proto::pins::NumberingScheme::CourRelative,
        }
    }

    fn unit(unit: u32) -> PinUnit {
        PinUnit {
            unit_kind: UnitKind::Episode,
            season_num: None,
            unit,
        }
    }

    fn file(idx: u32, start: u32, end: u32) -> PinFile {
        PinFile {
            file_idx: idx,
            path_only: false,
            file_path: format!("Pack/Video {idx}.mkv"),
            byte_length: 1234,
            provider_file_id: Some(format!("{}", idx + 1)),
            span: Some(UnitSpan {
                unit_kind: UnitKind::Episode,
                season_num: None,
                unit_start: start,
                unit_end: end,
            }),
            confidence: 0.9,
            state: PinFileState::Verified,
        }
    }

    fn assert_fault<T: std::fmt::Debug>(result: Result<T>, fault: PinFault) {
        assert_eq!(result.unwrap_err().downcast_ref::<PinFault>(), Some(&fault));
    }

    #[tokio::test]
    async fn stamped_pre_season_database_upgrades_indexed_pin_and_binding() {
        use crate::{migration_rows_present, read_integer_pragma, schema_stamp};
        use std::fs;

        let dir = std::env::temp_dir().join(format!("velvet-5605-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let id = work(&db).await;
        let cut = WatchCut::Default;
        let pin = db
            .install_print_pin(id, None, spec(HASH_A), vec![file(7, 1, 1)])
            .await
            .unwrap()
            .pin;
        let bound = db
            .bind_print_pin(
                id,
                cut,
                unit(1),
                pin.revision,
                "before",
                PinBindMode::Provider("premiumize"),
            )
            .await
            .unwrap();
        // Reconstruct 0x5605 with data. Stamp *after* the DDL so neither an
        // invalid cookie nor missing sentinel rows can force a repair pass.
        {
            let conn = db.lock_conn().await.unwrap();
            conn.execute_batch(
                "DROP TABLE print_choices;
                 ALTER TABLE print_pin_files DROP COLUMN path_only;
                 ALTER TABLE print_pin_bindings DROP COLUMN learned;
                 ALTER TABLE print_pin_bindings DROP COLUMN path_only;",
            )
            .await
            .unwrap();
            let cookie = read_integer_pragma(&conn, "PRAGMA schema_version")
                .await
                .unwrap();
            let stamp = (0x5605_i64 << 16) | i64::from(u16::try_from(cookie).unwrap());
            conn.execute(format!("PRAGMA user_version = {stamp}"), ())
                .await
                .unwrap();
            assert_eq!(
                read_integer_pragma(&conn, "PRAGMA user_version")
                    .await
                    .unwrap(),
                stamp
            );
            assert!(migration_rows_present(&conn).await.unwrap());
        }
        drop(db);
        let original = fs::read(&path).unwrap();
        let wal = fs::read(dir.join("velvet.db-wal")).ok();
        let snapshot = dir.join("velvet.db.pre-5605");
        assert!(!snapshot.exists());
        let db = VelvetDb::open(&path).await.unwrap();
        let choice = db.print_choice(id, cut).await.unwrap();
        assert_eq!(
            choice.epoch,
            ChoiceEpoch {
                active: Some(pin.revision),
                ..Default::default()
            }
        );
        assert_eq!(choice.pin, Some(pin.clone()));
        let hit = db.lookup_print_pin(id, cut, unit(1)).await.unwrap();
        assert_eq!(hit.file, bound.file);
        assert_eq!(hit.file.torrent_index(), Some(7));
        assert_eq!(db.print_pin_binding(id, "before").await.unwrap(), bound);
        assert_eq!(fs::read(&snapshot).unwrap(), original);
        assert_eq!(fs::read(dir.join("velvet.db.pre-5605-wal")).ok(), wal);
        {
            let conn = db.lock_conn().await.unwrap();
            let stamp = read_integer_pragma(&conn, "PRAGMA user_version")
                .await
                .unwrap();
            assert_eq!(stamp >> 16, crate::SCHEMA_EPOCH);
            assert_eq!(schema_stamp(&conn).await.unwrap(), Some(stamp));
        }
        db.clear_print_pin(id, cut, pin.revision).await.unwrap();
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        let cleared = db.print_choice(id, cut).await.unwrap();
        assert!(cleared.pin.is_none() && cleared.epoch.disabled);
        assert_eq!(db.print_pin_binding(id, "before").await.unwrap(), bound);
        assert_eq!(fs::read(snapshot).unwrap(), original);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn learned_choice_compares_empty_slots_and_preserves_path_only_bindings() {
        let path = std::env::temp_dir().join(format!("velvet-choice-{}.db", uuid::Uuid::new_v4()));
        let db = VelvetDb::open(&path).await.unwrap();
        let id = work(&db).await;
        let cut = WatchCut::Default;
        let pack = || {
            vec![
                PinFile {
                    path_only: true,
                    ..file(0, 1, 1)
                },
                file(9, 2, 2),
            ]
        };
        let empty = db.print_choice(id, cut).await.unwrap().epoch;
        let (a, b) = tokio::join!(
            db.learn_print_pin(id, empty, spec(HASH_A), pack()),
            db.learn_print_pin(id, empty, spec(HASH_B), pack()),
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let winner = a.or(b).unwrap().pin;
        let choice = db.print_choice(id, cut).await.unwrap();
        assert!(choice.epoch.learned);
        assert_eq!(choice.pin.as_ref(), Some(&winner));
        let hit = db
            .bind_print_pin(
                id,
                cut,
                unit(1),
                winner.revision,
                "archive",
                PinBindMode::Provider("premiumize"),
            )
            .await
            .unwrap();
        assert_eq!(hit.file.torrent_index(), None);
        assert_eq!(
            db.lookup_print_pin(id, cut, unit(2))
                .await
                .unwrap()
                .file
                .torrent_index(),
            Some(9)
        );
        db.clear_print_pin(id, cut, winner.revision).await.unwrap();
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        let cleared = db.print_choice(id, cut).await.unwrap().epoch;
        assert!(cleared.active.is_none() && cleared.disabled);
        assert!(cleared.generation > empty.generation);
        assert!(db.print_was_learned(winner.revision.pin_id).await.unwrap());
        assert_eq!(
            db.print_pin_binding(id, "archive").await.unwrap().file,
            hit.file
        );
        for stale in [empty, choice.epoch, cleared] {
            assert_fault(
                db.learn_print_pin(id, stale, spec(HASH_A), pack()).await,
                PinFault::Conflict,
            );
        }
        assert!(db.recent_print_choices(cut).await.unwrap().is_empty());
        let manual = db
            .install_print_pin(id, None, spec(HASH_B), pack())
            .await
            .unwrap();
        let slot = db.print_choice(id, cut).await.unwrap();
        assert!(!slot.epoch.disabled && !slot.epoch.learned);
        assert_eq!(
            db.recent_print_choices(cut).await.unwrap(),
            [(id, manual.pin.revision)]
        );
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn conflicting_spans_have_disjoint_blocked_runs_and_season_zero_is_distinct() {
        let db = VelvetDb::open(":memory:").await.unwrap();
        let id = work(&db).await;
        let mut special = file(5, 1, 1);
        special.span.as_mut().unwrap().season_num = Some(0);
        special.span.as_mut().unwrap().unit_kind = UnitKind::Special;
        let mut cross_numbering = file(6, 20, 20);
        cross_numbering.span.as_mut().unwrap().season_num = Some(1);
        db.install_print_pin(
            id,
            None,
            spec(HASH_A),
            vec![
                file(0, 1, 10),
                file(1, 5, 5),
                file(2, 12, 13),
                special,
                file(7, 20, 20),
                cross_numbering,
            ],
        )
        .await
        .unwrap();
        for episode in [1, 5, 7, 10, 20] {
            assert_fault(
                db.lookup_print_pin(id, WatchCut::Default, unit(episode))
                    .await,
                PinFault::Quarantined,
            );
        }
        assert_fault(
            db.lookup_print_pin(
                id,
                WatchCut::Default,
                PinUnit {
                    season_num: Some(1),
                    ..unit(20)
                },
            )
            .await,
            PinFault::Quarantined,
        );
        for episode in [0, 11, 14, 21] {
            assert_fault(
                db.lookup_print_pin(id, WatchCut::Default, unit(episode))
                    .await,
                PinFault::Missing,
            );
        }
        for episode in [12, 13] {
            let hit = db
                .lookup_print_pin(id, WatchCut::Default, unit(episode))
                .await
                .unwrap();
            assert_eq!(hit.file.file_idx, 2);
            assert!(hit.file.span.unwrap().contains(hit.unit));
        }
        let special = PinUnit {
            unit_kind: UnitKind::Special,
            unit: 1,
            season_num: Some(0),
        };
        assert_eq!(
            db.lookup_print_pin(id, WatchCut::Default, special)
                .await
                .unwrap()
                .file
                .file_idx,
            5
        );
    }

    #[tokio::test]
    async fn bindings_survive_replace_clear_restart_and_never_cross_works() {
        let path = std::env::temp_dir().join(format!("velvet-pin-{}.db", uuid::Uuid::new_v4()));
        let db = VelvetDb::open(&path).await.unwrap();
        let id = work(&db).await;
        let other = work(&db).await;
        let old = db
            .install_print_pin(id, None, spec(HASH_A), vec![file(3, 1, 2)])
            .await
            .unwrap()
            .pin;
        let lock = db
            .bind_print_pin(
                id,
                WatchCut::Default,
                unit(2),
                old.revision,
                "original",
                PinBindMode::Provider("premiumize"),
            )
            .await
            .unwrap();
        let next = db
            .install_print_pin(id, Some(old.revision), spec(HASH_B), vec![file(9, 2, 2)])
            .await
            .unwrap()
            .pin;
        assert!(next.revision.pin_id > old.revision.pin_id);
        assert_eq!(
            db.lookup_print_pin(id, WatchCut::Default, unit(2))
                .await
                .unwrap()
                .file
                .file_idx,
            9
        );
        assert_eq!(
            db.bind_print_pin(
                id,
                WatchCut::Default,
                unit(2),
                old.revision,
                "original",
                PinBindMode::Provider("premiumize")
            )
            .await
            .unwrap(),
            lock
        );
        let wrong = db
            .bind_print_pin(
                id,
                WatchCut::Default,
                unit(2),
                next.revision,
                "original",
                PinBindMode::Provider("premiumize"),
            )
            .await;
        assert_fault(wrong, PinFault::Conflict);
        assert_eq!(
            db.bind_print_pin(
                id,
                WatchCut::Default,
                unit(2),
                next.revision,
                "explicit-switch",
                PinBindMode::Provider("premiumize")
            )
            .await
            .unwrap()
            .file
            .file_idx,
            9
        );
        db.clear_print_pin(id, WatchCut::Default, next.revision)
            .await
            .unwrap();
        drop(db);

        let db = VelvetDb::open(&path).await.unwrap();
        assert_eq!(db.print_pin_binding(id, "original").await.unwrap(), lock);
        assert_eq!(
            db.print_pin_binding(id, "explicit-switch")
                .await
                .unwrap()
                .pin
                .spec
                .info_hash,
            HASH_B
        );
        assert_fault(
            db.print_pin_binding(other, "original").await,
            PinFault::Missing,
        );
        assert_fault(
            db.quarantine_print_file(
                other,
                PinFileReport::Binding("original"),
                FileDefect::CorruptContainer,
            )
            .await,
            PinFault::Missing,
        );
        let replacement = db
            .install_print_pin(id, None, spec(HASH_A), vec![file(3, 1, 2)])
            .await
            .unwrap()
            .pin;
        assert!(replacement.revision.pin_id > next.revision.pin_id);
        assert!(db.delete_work(id).await.unwrap());
        assert_fault(
            db.print_pin_binding(id, "original").await,
            PinFault::Missing,
        );
        let conn = db.lock_conn().await.unwrap();
        for table in [
            "print_pins",
            "print_pin_files",
            "print_pin_units",
            "print_pin_bindings",
        ] {
            let mut rows = conn
                .query(&format!("SELECT COUNT(*) FROM {table}"), ())
                .await
                .unwrap();
            assert_eq!(
                rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
                0
            );
        }
        drop(conn);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn both_bound_reports_land_and_a_replacement_cannot_revive_bad_bytes() {
        let db = VelvetDb::open(":memory:").await.unwrap();
        let id = work(&db).await;
        let files = vec![file(1, 1, 1), file(2, 2, 2)];
        let old = db
            .install_print_pin(id, None, spec(HASH_A), files.clone())
            .await
            .unwrap()
            .pin;
        let first = db
            .bind_print_pin(
                id,
                WatchCut::Default,
                unit(1),
                old.revision,
                "first",
                PinBindMode::Provider("premiumize"),
            )
            .await
            .unwrap();
        db.bind_print_pin(
            id,
            WatchCut::Default,
            unit(2),
            old.revision,
            "second",
            PinBindMode::Provider("premiumize"),
        )
        .await
        .unwrap();
        let (a, b) = tokio::join!(
            db.quarantine_print_file(
                id,
                PinFileReport::Binding("first"),
                FileDefect::CorruptContainer
            ),
            db.quarantine_print_file(
                id,
                PinFileReport::Binding("second"),
                FileDefect::WrongContent
            ),
        );
        a.unwrap();
        b.unwrap();
        assert_fault(
            db.finish_print_pin_play(id, "first").await,
            PinFault::Quarantined,
        );
        assert_fault(
            db.install_print_pin(id, Some(old.revision), spec(HASH_A), files.clone())
                .await,
            PinFault::Conflict,
        );
        let current = db.print_pin(id, WatchCut::Default).await.unwrap();
        assert_eq!(current.pin.revision.revision, 2);
        let mut crossed = spec(HASH_A);
        crossed.cut = WatchCut::Bd;
        let installed = db
            .install_print_pin(id, None, crossed, files)
            .await
            .unwrap();
        assert!(
            installed
                .files
                .iter()
                .all(|file| file.state == PinFileState::Quarantined)
        );
        assert_fault(
            db.lookup_print_pin(id, WatchCut::Bd, unit(1)).await,
            PinFault::Quarantined,
        );
        db.forgive_print_file(id, &first.identity()).await.unwrap();
        db.forgive_print_file(id, &first.identity()).await.unwrap();
        assert_eq!(
            db.lookup_print_pin(id, WatchCut::Bd, unit(1))
                .await
                .unwrap()
                .file
                .file_idx,
            1
        );
        assert_eq!(db.print_pin_binding(id, "first").await.unwrap(), first);
        assert_fault(
            db.print_pin_binding(id, "second").await,
            PinFault::Quarantined,
        );
        assert!(db.delete_work(id).await.unwrap());
        let conn = db.lock_conn().await.unwrap();
        let mut rows = conn
            .query("SELECT COUNT(*) FROM print_pin_failures", ())
            .await
            .unwrap();
        assert_eq!(
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn both_next_paths_advance_past_a_known_quarantined_current_file() {
        let db = VelvetDb::open(":memory:").await.unwrap();
        let id = work(&db).await;
        let current = db
            .install_print_pin(id, None, spec(HASH_A), vec![file(1, 1, 2), file(2, 3, 3)])
            .await
            .unwrap()
            .pin;
        db.bind_print_pin(
            id,
            WatchCut::Default,
            unit(1),
            current.revision,
            "binding",
            PinBindMode::Provider("premiumize"),
        )
        .await
        .unwrap();
        db.quarantine_print_file(
            id,
            PinFileReport::Binding("binding"),
            FileDefect::CorruptContainer,
        )
        .await
        .unwrap();
        for source in [
            PinNextFrom::Unit { current: unit(1) },
            PinNextFrom::Binding {
                pin_playback_id: "binding".into(),
            },
        ] {
            let next = db
                .next_print_pin(id, WatchCut::Default, source)
                .await
                .unwrap();
            assert_eq!((next.unit.unit, next.file.file_idx), (3, 2));
        }
        assert_fault(
            db.print_pin_binding(id, "binding").await,
            PinFault::Quarantined,
        );
    }

    #[tokio::test]
    async fn expired_bindings_fail_closed_and_are_pruned_on_new_start() {
        let db = VelvetDb::open(":memory:").await.unwrap();
        let id = work(&db).await;
        let current = db
            .install_print_pin(id, None, spec(HASH_A), vec![file(1, 1, 1)])
            .await
            .unwrap()
            .pin;
        db.bind_print_pin(
            id,
            WatchCut::Default,
            unit(1),
            current.revision,
            "old",
            PinBindMode::Provider("premiumize"),
        )
        .await
        .unwrap();
        {
            let conn = db.lock_conn().await.unwrap();
            conn.execute(
                "UPDATE print_pin_bindings SET last_used_at = '2000-01-01T00:00:00Z'
                WHERE playback_id = 'old'",
                (),
            )
            .await
            .unwrap();
        }
        assert_fault(db.print_pin_binding(id, "old").await, PinFault::Missing);
        db.bind_print_pin(
            id,
            WatchCut::Default,
            unit(1),
            current.revision,
            "new",
            PinBindMode::Provider("premiumize"),
        )
        .await
        .unwrap();
        let conn = db.lock_conn().await.unwrap();
        assert!(binding(&conn, "household", "old").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn cancellation_and_late_constraint_errors_roll_back_inventory_replacement() {
        let db = VelvetDb::open(":memory:").await.unwrap();
        let id = work(&db).await;
        let old = db
            .install_print_pin(id, None, spec(HASH_A), vec![file(0, 1, 1), file(1, 2, 2)])
            .await
            .unwrap();
        let owner = db.clone();
        let pin_id = old.pin.revision.pin_id;
        let (started, interrupted) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            owner
                .pin_tx(async |conn, viewer| {
                    conn.prepare_cached(DELETE_PIN)
                        .await?
                        .execute(params![pin_id, viewer])
                        .await?;
                    conn.execute(
                        "UPDATE print_pin_sequence SET next_id = 100 WHERE singleton = 1",
                        (),
                    )
                    .await?;
                    started.send(()).unwrap();
                    std::future::pending::<Result<()>>().await
                })
                .await
        });
        interrupted.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(db.print_pin(id, WatchCut::Default).await.unwrap(), old);
        let duplicate = vec![file(8, 3, 3), file(8, 4, 4)];
        assert!(
            db.install_print_pin(id, Some(old.pin.revision), spec(HASH_B), duplicate)
                .await
                .is_err()
        );
        assert_eq!(db.print_pin(id, WatchCut::Default).await.unwrap(), old);
        let fresh = db
            .install_print_pin(
                id,
                Some(old.pin.revision),
                spec(HASH_B),
                vec![file(8, 3, 3)],
            )
            .await
            .unwrap()
            .pin;
        assert_eq!(fresh.revision.pin_id, pin_id + 1);
    }

    #[tokio::test]
    async fn prepared_hot_paths_seek_exact_prefixes() {
        let db = VelvetDb::open(":memory:").await.unwrap();
        let conn = db.lock_conn().await.unwrap();
        let cases = [
            (
                PRUNE_BINDINGS,
                vec![
                    SqlValue::Integer(1),
                    SqlValue::Text("now".into()),
                    SqlValue::Text("household".into()),
                ],
                "(work_id=? AND viewer_id=? AND last_used_at<?)",
            ),
            (
                TOUCH_BINDING,
                vec![
                    SqlValue::Text("id".into()),
                    SqlValue::Text("now".into()),
                    SqlValue::Text("household".into()),
                ],
                "(playback_id=?)",
            ),
            (
                "SELECT 1 FROM print_pin_units WHERE pin_id = ?1",
                vec![SqlValue::Integer(1)],
                "(pin_id=?)",
            ),
            (
                "SELECT 1 FROM print_pin_bindings WHERE work_id = ?1",
                vec![SqlValue::Integer(1)],
                "(work_id=?)",
            ),
            (
                "SELECT 1 FROM print_pin_failures WHERE work_id = ?1",
                vec![SqlValue::Integer(1)],
                "(work_id=?)",
            ),
            (
                ACTIVE,
                params![1, "default", "household"]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(work_id=? AND cut=? AND viewer_id=?)",
            ),
            (
                choices::EPOCH,
                params![1, "default", "household"]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(viewer_id=? AND work_id=? AND cut=?)",
            ),
            (
                choices::RECENT,
                params!["household", "default"]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(viewer_id=? AND cut=?)",
            ),
            (
                UNIT_RUN,
                params![1, "episode", -1, 2]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(pin_id=? AND unit_kind=? AND season_key=? AND unit_start<?)",
            ),
            (
                EXACT_FILE,
                params![1, 1]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(pin_id=? AND file_idx=?)",
            ),
            (
                FILES,
                params![1]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(pin_id=?)",
            ),
            (
                FAILURE,
                params![1, HASH_A, "file", 100]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(work_id=? AND info_hash=? AND file_path=? AND byte_length=?)",
            ),
            (
                FAILURES,
                params![1, HASH_A]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(work_id=? AND info_hash=?)",
            ),
            (
                BINDING,
                params!["test", "household"]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(playback_id=?)",
            ),
            (
                DELETE_PIN,
                params![1, "household"]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(rowid=?)",
            ),
            (
                DELETE_FAILURE,
                params![1, HASH_A, "file", 100]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(work_id=? AND info_hash=? AND file_path=? AND byte_length=?)",
            ),
            (
                ACTIVE_COPIES,
                params![1, HASH_A]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(work_id=?)",
            ),
            (
                MATCHING_FILE,
                params![1, "file", 100]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(pin_id=? AND file_path=?)",
            ),
            (
                MAPPED_FILE,
                params![1, 1]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(pin_id=? AND file_idx=?)",
            ),
            (
                SET_FILE_STATE,
                params![1, 1, "quarantined"]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(pin_id=? AND file_idx=?)",
            ),
            (
                BUMP_REVISION,
                params![1]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(rowid=?)",
            ),
            (
                TOUCH,
                params![1, "now", "household"]
                    .into_iter()
                    .map(|p| p.into_value())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap(),
                "(rowid=?)",
            ),
        ];
        for (sql, values, prefix) in cases {
            let mut rows = conn
                .prepare_cached(&format!("EXPLAIN QUERY PLAN {sql}"))
                .await
                .unwrap()
                .query(values)
                .await
                .unwrap();
            let mut seen = false;
            while let Some(row) = rows.next().await.unwrap() {
                let detail: String = row.get(3).unwrap();
                assert!(
                    !detail.contains("SCAN")
                        && !detail.contains("SORTER")
                        && !detail.contains("TEMP B-TREE"),
                    "{sql}: {detail}"
                );
                seen |= detail.contains(prefix);
            }
            assert!(seen, "missing expected seek {prefix} for {sql}");
        }
    }

    #[tokio::test]
    async fn release_print_pin_lookup_latency() {
        if cfg!(debug_assertions) {
            return;
        }
        let path =
            std::env::temp_dir().join(format!("velvet-pin-perf-{}.db", uuid::Uuid::new_v4()));
        let db = VelvetDb::open(&path).await.unwrap();
        {
            let conn = db.lock_conn().await.unwrap();
            conn.execute_batch(
                "BEGIN;
                 WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM ids WHERE id<502)
                 INSERT INTO works (work_id,entity_kind,domain,canonical_title,sort_title,updated_at)
                   SELECT id,'cour','anime','Lookup fixture','lookup fixture','2025-01-01T00:00:00Z' FROM ids;
                 INSERT INTO print_pins (pin_id, work_id, info_hash, provider_id, pinned_at, last_used_at)
                   SELECT work_id, work_id, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'premiumize',
                     '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z' FROM works;
                 WITH RECURSIVE offsets(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM offsets WHERE i<20000)
                 INSERT INTO print_pin_units (pin_id, unit_kind, season_key, unit_start, unit_end, file_idx)
                   SELECT pin_id,'episode',-1,i*2-1,i*2-1,i
                   FROM print_pins CROSS JOIN offsets
                   WHERE i <= CASE pin_id WHEN 501 THEN 10 WHEN 502 THEN 20000 ELSE 100 END;
                 INSERT INTO print_pin_files (pin_id, unit_kind, unit_start, unit_end, file_idx, file_path, byte_length)
                   SELECT pin_id, unit_kind, unit_start, unit_end, file_idx, 'Pack/Video ' || file_idx || '.mkv', 1000000
                   FROM print_pin_units;
                 COMMIT;"
            ).await.unwrap();
        }

        async fn sample(
            db: &VelvetDb,
            pin: i64,
            length: u32,
            iterations: u32,
        ) -> (Duration, Duration) {
            let mut out = Vec::with_capacity(iterations as usize);
            for n in 0..iterations {
                let file = length - (n.wrapping_mul(17) % length);
                let start = Instant::now();
                let result = db
                    .lookup_print_pin(pin, WatchCut::Default, unit(file * 2 - (n % 2)))
                    .await;
                out.push(start.elapsed());
                if n % 2 == 1 {
                    assert_eq!(result.unwrap().file.file_idx, file);
                } else {
                    assert_fault(result, PinFault::Missing);
                }
            }
            out.sort_unstable();
            (out[out.len() / 2], out[(out.len() * 95).div_ceil(100) - 1])
        }

        sample(&db, 501, 10, 500).await;
        sample(&db, 502, 20_000, 500).await;
        let mut small = Vec::new();
        let mut large = Vec::new();
        for _ in 0..5 {
            small.push(sample(&db, 501, 10, 2_000).await);
            large.push(sample(&db, 502, 20_000, 2_000).await);
        }
        let mut p50: Vec<_> = large.iter().map(|(p50, _)| *p50).collect();
        p50.sort_unstable();
        let worst_p95 = large.iter().map(|(_, p95)| *p95).max().unwrap();
        println!(
            "print pin lookup, 50k unrelated files, 5 x 2000 mixed requests: large p50 {:?}, worst p95 {:?}; small {small:?}; large {large:?}",
            p50[2], worst_p95
        );
        assert!(p50[2] < Duration::from_millis(1) && worst_p95 < Duration::from_millis(1));
        let mut small_medians: Vec<_> = small.iter().map(|(p50, _)| *p50).collect();
        small_medians.sort_unstable();
        assert!(
            p50[2] <= 3 * small_medians[2],
            "lookup cost grew with season width"
        );
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn open_prunes_legacy_introdb_kv_rows_and_keeps_aniskip_and_crosswalk() {
        let dir = std::env::temp_dir().join(format!("velvet-introdb-kv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("velvet.db");
        let db = VelvetDb::open(&path).await.unwrap();
        db.kv_set("segments:v1:introdb:tt1234567:1:1", r#"{"old":1}"#)
            .await
            .unwrap();
        db.kv_set("segments:v2:slots:introdb:42", r#"{"old":2}"#)
            .await
            .unwrap();
        db.kv_set("segments:v2:slots:aniskip:42", r#"{"keep":"aniskip"}"#)
            .await
            .unwrap();
        db.kv_set("segments:v1:external-id:tmdb:42", "tt1234567")
            .await
            .unwrap();
        drop(db);

        let reopened = VelvetDb::open(&path).await.unwrap();
        assert_eq!(
            reopened
                .kv_get("segments:v1:introdb:tt1234567:1:1")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            reopened
                .kv_get("segments:v2:slots:introdb:42")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            reopened
                .kv_get("segments:v2:slots:aniskip:42")
                .await
                .unwrap()
                .as_deref(),
            Some(r#"{"keep":"aniskip"}"#)
        );
        assert_eq!(
            reopened
                .kv_get("segments:v1:external-id:tmdb:42")
                .await
                .unwrap()
                .as_deref(),
            Some("tt1234567")
        );
        drop(reopened);
        let _ = std::fs::remove_dir_all(dir);
    }
}
