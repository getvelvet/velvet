//! Each viewer's explicit choice survives clearing the last inventory.
//! All changes share the pin transaction, including the compare on learning.

use super::*;
use sha2::{Digest, Sha256};

pub(super) const EPOCH: &str =
    "SELECT generation, disabled, learned FROM print_choices INDEXED BY print_choices_viewer
    WHERE work_id = ?1 AND cut = ?2 AND viewer_id = ?3";
pub(super) const RECENT: &str = "SELECT work_id, pin_id, revision FROM print_pins
    WHERE viewer_id = ?1 AND cut = ?2 ORDER BY pin_id DESC LIMIT 16";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChoiceEpoch {
    pub generation: i64,
    pub active: Option<PinRevision>,
    pub disabled: bool,
    pub learned: bool,
    // Empty slots otherwise have identical epochs on every profile. Keep a
    // copyable owner tag so a delayed outcome cannot learn on another viewer.
    pub(super) owner: Option<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub struct PrintChoice {
    pub epoch: ChoiceEpoch,
    pub pin: Option<PrintPin>,
}

pub(super) async fn epoch(
    conn: &Connection,
    viewer: &str,
    work_id: i64,
    cut: WatchCut,
    active: Option<PinRevision>,
) -> Result<ChoiceEpoch> {
    let owner = (viewer != crate::HOUSEHOLD_VIEWER).then(|| Sha256::digest(viewer).into());
    let mut rows = conn
        .prepare_cached(EPOCH)
        .await?
        .query(params![work_id, cut.as_str(), viewer])
        .await?;
    Ok(match rows.next().await? {
        Some(row) => ChoiceEpoch {
            generation: row.get(0)?,
            disabled: row.get::<i64>(1)? != 0,
            learned: row.get::<i64>(2)? != 0,
            active,
            owner,
        },
        None => ChoiceEpoch {
            active,
            owner,
            ..Default::default()
        },
    })
}

pub(super) async fn advance(
    conn: &Connection,
    viewer: &str,
    work_id: i64,
    cut: WatchCut,
    disabled: bool,
    learned: bool,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO print_choices (work_id, cut, generation, disabled, learned, viewer_id)
         VALUES (?1, ?2, 1, ?3, ?4, ?5)
         ON CONFLICT (work_id, cut, viewer_id) DO UPDATE SET generation = generation + 1,
         disabled = excluded.disabled, learned = excluded.learned",
    )
    .await?
    .execute(params![
        work_id,
        cut.as_str(),
        i64::from(disabled),
        i64::from(learned),
        viewer
    ])
    .await?;
    Ok(())
}

impl VelvetDb {
    /// One consistent snapshot without materializing a potentially large pack.
    pub async fn print_choice(&self, work: i64, cut: WatchCut) -> Result<PrintChoice> {
        let Ok(viewer) = pin_viewer() else {
            return Ok(PrintChoice {
                epoch: ChoiceEpoch {
                    disabled: true,
                    ..Default::default()
                },
                pin: None,
            });
        };
        let conn = self.lock_conn().await?;
        let pin = active(&conn, &viewer, work, cut).await?;
        let epoch = epoch(&conn, &viewer, work, cut, pin.as_ref().map(|p| p.revision)).await?;
        Ok(PrintChoice { epoch, pin })
    }

    /// Diagnostics needs only opaque revisions, never paths or supplier data.
    pub async fn recent_print_choices(&self, cut: WatchCut) -> Result<Vec<(i64, PinRevision)>> {
        let Ok(viewer) = pin_viewer() else {
            return Ok(Vec::new());
        };
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .prepare_cached(RECENT)
            .await?
            .query(params![viewer, cut.as_str()])
            .await?;
        let mut result = Vec::new();
        while let Some(row) = rows.next().await? {
            result.push((
                row.get(0)?,
                PinRevision {
                    pin_id: row.get(1)?,
                    revision: row.get(2)?,
                },
            ));
        }
        Ok(result)
    }

    /// A defect survives a source switch or clear. Bound the read and fail closed
    /// if a large manual inventory exceeds the caller's evidence budget.
    pub async fn print_defects(
        &self,
        work: i64,
        hash: &str,
        limit: usize,
    ) -> Result<HashSet<(String, u64)>> {
        let conn = self.lock_conn().await?;
        let limit = limit.min(MAX_PIN_FILES);
        let mut rows = conn.prepare_cached(
            "SELECT file_path, byte_length FROM print_pin_failures WHERE work_id = ?1 AND info_hash = ?2 LIMIT ?3"
        ).await?.query(params![work, hash, (limit + 1) as i64]).await?;
        let mut result = HashSet::new();
        while let Some(row) = rows.next().await? {
            ensure!(result.len() < limit, "too many file defects");
            result.insert((row.get(0)?, u64::try_from(row.get::<i64>(1)?)?));
        }
        Ok(result)
    }
}
