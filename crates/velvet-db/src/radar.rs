//! Opt-in requests belong to a viewer. Their results and notification state
//! are also keyed by the target screen. No playback credentials are persisted.
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::sqlite::{Connection, Row, Value};
use anyhow::Result;

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS radar_requests (
            viewer_id TEXT NOT NULL, title_key TEXT NOT NULL, revision TEXT NOT NULL, request TEXT NOT NULL,
            next_at INTEGER NOT NULL DEFAULT 0, misses INTEGER NOT NULL DEFAULT 0,
            acknowledged INTEGER NOT NULL DEFAULT 0, generation INTEGER NOT NULL DEFAULT 0,
            found_acknowledged INTEGER NOT NULL DEFAULT 0,
            arrived_at INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(viewer_id, title_key)
        );
        CREATE TABLE IF NOT EXISTS radar_results (
            viewer_id TEXT NOT NULL, title_key TEXT NOT NULL, device_id TEXT NOT NULL, revision TEXT NOT NULL,
            result TEXT NOT NULL, policy TEXT NOT NULL, generation INTEGER NOT NULL,
            PRIMARY KEY(viewer_id, title_key, device_id)
        );"
    ).await?;
    let mut columns = conn.query("PRAGMA table_info(radar_requests)", ()).await?;
    let mut has_found_ack = false;
    let mut has_arrived_at = false;
    while let Some(row) = columns.next().await? {
        let name: String = row.get(1)?;
        if name == "found_acknowledged" {
            has_found_ack = true;
        } else if name == "arrived_at" {
            has_arrived_at = true;
        }
    }
    drop(columns);
    if !has_found_ack {
        conn.execute(
            "ALTER TABLE radar_requests ADD COLUMN found_acknowledged INTEGER NOT NULL DEFAULT 0",
            (),
        )
        .await?;
    }
    if !has_arrived_at {
        conn.execute(
            "ALTER TABLE radar_requests ADD COLUMN arrived_at INTEGER NOT NULL DEFAULT 0",
            (),
        )
        .await?;
        conn.execute(
            "UPDATE radar_requests SET arrived_at = COALESCE(
                (SELECT MAX(CAST(json_extract(s.result, '$.checked_at') AS INTEGER))
                 FROM radar_results s
                 WHERE s.viewer_id = radar_requests.viewer_id
                   AND s.title_key = radar_requests.title_key
                   AND s.revision = radar_requests.revision
                   AND json_extract(s.result, '$.state') = 'ready'),
                0
             ) WHERE arrived_at = 0",
            (),
        )
        .await?;
    }
    Ok(())
}

use crate::{VelvetDb, canonical_history_key, in_clause, read, viewer};
use velvet_proto::{
    AliasState, MediaKind, WatchProgress,
    radar::{Assessment, Confidence, Entry, Mode, Request, State},
};

/// This stays in Brain. Capture all three policies against the same facts.
/// Older result JSON still decodes and never counts as a measured miss.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredAssessment {
    #[serde(flatten)]
    result: Assessment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    matching: Option<[Confidence; 3]>,
    /// Private equality tokens used to withdraw vanished provider files even
    /// after Brain evicts the corresponding in-memory playback hints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_tags: Vec<String>,
    /// A decoder decision is per file and TV model, independent of the
    /// provider. Keep these separate from supplier tags across restarts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decoder_tags: Vec<String>,
    // The alternatives can use other files or packs. Losing one of those
    // should retire the comparison without removing a playable selection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    comparison_tags: Vec<String>,
    /// True when a `State::Found` result is an actionable milestone arrival
    /// (e.g. Premiumize cache hit, unprobed TorBox file, or release-date
    /// reminder) rather than an incomplete/stale check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    actionable_found: bool,
}

#[derive(Default)]
pub struct Sources {
    pub active: Vec<String>,
    pub comparison: Vec<String>,
    pub decoder: Vec<String>,
    /// Marks a `State::Found` result as an actionable arrival milestone.
    pub actionable_found: bool,
}

/// Match the exact key read by release_outcomes, without putting a hardware
/// model or a library/torrent identifier in the persisted assessment.
/// Index-free probes identify a file only by a unique measured length.
/// Include that length so a late probe for a sibling can't withdraw this file.
pub fn decoder_tag(model: &str, hash: &str, file: i64, bytes: u64) -> String {
    use sha2::{Digest, Sha256};
    let model = crate::releases::normalize_device_model(model);
    let mut hash = crate::releases::normalize_info_hash(hash);
    if hash.len() == 32
        && let Some(hex) = crate::alternate_btih(&hash)
    {
        hash = hex;
    }
    let mut key = format!("radar-decoder-v1\0{model}\0{hash}\0{file}");
    if file < 0 {
        key.push('\0');
        key.push_str(&bytes.to_string());
    }
    data_encoding::HEXLOWER.encode(&Sha256::digest(key.as_bytes()))
}

/// The exact plan to evict after a committed withdrawal.
pub struct Withdrawal {
    pub viewer: String,
    pub key: String,
    pub screen: String,
}

pub(crate) async fn withdraw_decoder(conn: &Connection, tag: &str) -> Result<Vec<Withdrawal>> {
    let lost = serde_json::to_string(&[tag])?;
    withdraw(conn, "$.decoder_tags", &lost).await
}

/// Missing assessments enter the local queue. Leave the request revision,
/// acknowledgement, provider deadline and miss count alone.
async fn withdraw(conn: &Connection, field: &str, lost: &str) -> Result<Vec<Withdrawal>> {
    let mut rows = conn
        .query(
            "DELETE FROM radar_results WHERE rowid IN (
               SELECT r.rowid FROM radar_results r, json_each(r.result,?2) AS t
               WHERE t.value IN (SELECT value FROM json_each(?1))
             ) RETURNING viewer_id,title_key,device_id",
            (lost, field),
        )
        .await?;
    let mut withdrawn = Vec::new();
    while let Some(row) = rows.next().await? {
        withdrawn.push(Withdrawal {
            viewer: row.get(0)?,
            key: row.get(1)?,
            screen: row.get(2)?,
        });
    }
    drop(rows);
    conn.execute(
        "UPDATE radar_results SET result=json_remove(result,'$.matching','$.comparison_tags')
         WHERE rowid IN (
           SELECT r.rowid FROM radar_results r, json_each(r.result,'$.comparison_tags') AS t
           WHERE t.value IN (SELECT value FROM json_each(?1))
         )",
        (lost,),
    )
    .await?;
    Ok(withdrawn)
}

pub struct RadarSample {
    pub whole_season: bool,
    pub movie: bool,
    pub checked_at: i64,
    pub matching: [Confidence; 3],
    pub complete: bool,
}

pub const MAX_PER_VIEWER: u32 = 256;
/// Ready results get one hour of grace beyond the normal six-hour check.
pub const FRESH_SECS: i64 = 7 * 3600;
#[derive(Clone, Debug)]
pub struct Monitor {
    /// Local sweep cursor only. Revision and generation fence publications.
    pub rowid: i64,
    pub viewer: String,
    pub key: String,
    pub revision: String,
    pub request: Request,
    pub misses: u32,
    pub generation: i64,
}

impl Monitor {
    fn from_row(row: &Row) -> Result<Self> {
        Ok(Self {
            rowid: row.get(0)?,
            viewer: row.get(1)?,
            key: row.get(2)?,
            revision: row.get(3)?,
            request: serde_json::from_str(&row.get::<String>(4)?)?,
            misses: row.get::<i64>(5)? as u32,
            generation: row.get(6)?,
        })
    }
}

/// The same identity test applies to the durable requests and the small
/// in-memory observation cache, including aliases linked after enrollment.
pub struct InventoryChanges {
    keys: HashSet<String>,
    works: HashSet<i64>,
}

impl InventoryChanges {
    pub fn contains(&self, media_id: &str, work_id: Option<i64>) -> bool {
        self.keys.contains(&canonical_history_key(media_id))
            || work_id.is_some_and(|id| self.works.contains(&id))
    }
}

/// Which arrival milestone a client observed when sending a dismiss request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DismissMilestone {
    /// Legacy clients omit the milestone; tries Ready first, then Found.
    Any,
    /// Client observed a `Ready` arrival.
    Ready,
    /// Client observed an actionable `Found` arrival; never consumes a concurrent `Ready`.
    Found,
}

/// A confirmed or actionable arrival observed when this play started.
/// Refreshes may hide or replace the evidence while playback has the worker paused.
#[derive(Clone, Eq, PartialEq)]
pub struct Arrival {
    viewer: String,
    key: String,
    revision: String,
}

pub(crate) async fn stop(conn: &Connection, id: &str, key: &str) -> Result<bool> {
    let deleted = conn
        .execute(
            "DELETE FROM radar_requests WHERE viewer_id=?1 AND title_key=?2",
            (id, key),
        )
        .await?;
    conn.execute(
        "DELETE FROM radar_results WHERE viewer_id=?1 AND title_key=?2",
        (id, key),
    )
    .await?;
    Ok(deleted > 0)
}

impl VelvetDb {
    pub async fn has_monitors(&self) -> Result<bool> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT 1 FROM radar_requests WHERE viewer_id=?1 LIMIT 1",
                [viewer::current()],
            )
            .await?;
        Ok(rows.next().await?.is_some())
    }

    /// A matching request is idempotent, including when its arrival was
    /// dismissed. Changing the target creates a new generation. An old job
    /// cannot publish over it even if it outlives a stop followed by a restart.
    pub async fn monitor_title(&self, key: &str, req: &Request) -> Result<bool> {
        let id = viewer::current();
        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &id).await?;
        let changed=conn.execute(
            "INSERT INTO radar_requests(viewer_id,title_key,revision,request)
             SELECT ?1,?2,?3,?4 WHERE EXISTS (SELECT 1 FROM saved_items WHERE viewer_id=?1 AND canonical_key=?2)
             AND (EXISTS (SELECT 1 FROM radar_requests WHERE viewer_id=?1 AND title_key=?2) OR
                (SELECT count(*) FROM radar_requests WHERE viewer_id=?1) < ?5)
             ON CONFLICT(viewer_id,title_key) DO UPDATE SET
              request=excluded.request,revision=excluded.revision,next_at=0,misses=0,
              acknowledged=0,found_acknowledged=0,arrived_at=0
              WHERE radar_requests.request != excluded.request",
             (id.as_str(),key,uuid::Uuid::new_v4().to_string(),serde_json::to_string(req)?,i64::from(MAX_PER_VIEWER))).await?;
        if changed != 0 {
            return Ok(true);
        }
        let mut rows = conn
            .query(
                "SELECT 1 FROM radar_requests WHERE viewer_id=?1 AND title_key=?2",
                (id, key),
            )
            .await?;
        Ok(rows.next().await?.is_some())
    }

    pub async fn stop_monitor(&self, key: &str) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        stop(&conn, &viewer::current(), key).await
    }

    pub async fn radar_entries(&self, screen: &str, policy: &str) -> Result<Vec<Entry>> {
        self.radar_entries_with_confidence(screen, policy, Confidence::Confirmed)
            .await
    }

    pub async fn radar_entries_with_confidence(
        &self,
        screen: &str,
        policy: &str,
        min_confidence: Confidence,
    ) -> Result<Vec<Entry>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT r.request,s.result,r.acknowledged,r.revision,r.found_acknowledged,r.arrived_at
              FROM radar_requests r
              LEFT JOIN radar_results s ON r.viewer_id=s.viewer_id AND r.title_key=s.title_key
                 AND r.revision=s.revision AND r.generation=s.generation AND s.device_id=?2 AND s.policy=?3
              WHERE r.viewer_id=?1 ORDER BY r.rowid DESC",
                (viewer::current(), screen, policy),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let request: Request = serde_json::from_str(&row.get::<String>(0)?)?;
            let (assessment, actionable_found) = match row.get::<Option<String>>(1)? {
                None => (
                    Assessment {
                        summary: if screen.is_empty() {
                            "Choose a TV to check compatibility"
                        } else {
                            "Waiting for a source check"
                        }
                        .into(),
                        ..Default::default()
                    },
                    false,
                ),
                Some(s) => {
                    let stored: StoredAssessment = serde_json::from_str(&s)?;
                    (stored.result, stored.actionable_found)
                }
            };
            let acknowledged = row.get::<Option<i64>>(2)? == Some(1);
            let found_acknowledged = row.get::<Option<i64>>(4)? == Some(1);
            let arrived = row.get::<Option<i64>>(5)?.unwrap_or(0) > 0;
            let newly_ready = assessment.state == State::Ready
                && assessment.confidence >= min_confidence
                && !acknowledged;
            let newly_found = !newly_ready
                && !acknowledged
                && !found_acknowledged
                && assessment.state == State::Found
                && actionable_found;
            out.push(Entry {
                request,
                revision: row.get(3)?,
                assessment,
                newly_ready,
                newly_found,
                arrived,
            });
        }
        Ok(out)
    }

    /// Validate the private playback hint at the point of use. A publication
    /// can race with stop, un-save, retargeting or a capability change.
    pub async fn radar_plan_current(
        &self,
        screen: &str,
        key: &str,
        revision: &str,
        generation: i64,
    ) -> Result<bool> {
        let conn = self.lock_conn().await?;
        let mut rows = conn.query(
            "SELECT 1 FROM radar_requests r JOIN radar_results s
             ON r.viewer_id=s.viewer_id AND r.title_key=s.title_key
                AND r.revision=s.revision AND r.generation=s.generation
             WHERE r.viewer_id=?1 AND r.title_key=?2 AND r.revision=?3 AND r.generation=?4 AND s.device_id=?5",
            (viewer::current(), key, revision, generation, screen),
        ).await?;
        Ok(rows.next().await?.is_some())
    }

    pub async fn radar_due(&self, now: i64, limit: u32) -> Result<Vec<Monitor>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT rowid,viewer_id,title_key,revision,request,misses,generation FROM radar_requests
            WHERE next_at<=?1 ORDER BY next_at,rowid LIMIT ?2",
                (now, i64::from(limit)),
            )
            .await?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next().await? {
            batch.push(Monitor::from_row(&row)?);
        }
        Ok(batch)
    }

    /// Missing results are the durable local queue. A changed title lacks a
    /// current generation on every screen. A new or changed TV lacks just its
    /// own result. Rotate past the last job even when a scan keeps touching it.
    pub async fn radar_missing(
        &self,
        screens: &[String],
        now: i64,
        after: i64,
        limit: u32,
    ) -> Result<Vec<Monitor>> {
        if screens.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn().await?;
        let n = screens.len();
        let sql = format!(
            "SELECT r.rowid,r.viewer_id,r.title_key,r.revision,r.request,r.misses,r.generation
             FROM radar_requests r WHERE r.next_at > ?{} AND (
                SELECT count(*) FROM radar_results s
                WHERE s.viewer_id=r.viewer_id AND s.title_key=r.title_key AND s.revision=r.revision
                  AND s.generation=r.generation AND s.device_id {}
             ) < {n}
             ORDER BY CASE WHEN r.rowid > ?{} THEN 0 ELSE 1 END,r.rowid LIMIT ?{}",
            n + 1,
            in_clause(n),
            n + 2,
            n + 3
        );
        let mut params: Vec<_> = screens.iter().cloned().map(Value::Text).collect();
        params.extend([now, after, i64::from(limit)].map(Value::Integer));
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next().await? {
            batch.push(Monitor::from_row(&row)?);
        }
        Ok(batch)
    }

    pub async fn radar_checked_screens(&self, watch: &Monitor) -> Result<HashSet<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT device_id FROM radar_results
             WHERE viewer_id=?1 AND title_key=?2 AND revision=?3 AND generation=?4",
                (
                    watch.viewer.as_str(),
                    watch.key.as_str(),
                    watch.revision.as_str(),
                    watch.generation,
                ),
            )
            .await?;
        let mut checked = HashSet::new();
        while let Some(row) = rows.next().await? {
            checked.insert(row.get(0)?);
        }
        Ok(checked)
    }

    pub async fn radar_schedule(&self, watch: &Monitor, next_at: i64, misses: u32) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let count = conn
            .execute(
                "UPDATE radar_requests SET next_at=?1,misses=?2 WHERE revision=?3 AND generation=?4
             AND viewer_id=?5 AND title_key=?6",
                (
                    next_at,
                    i64::from(misses),
                    watch.revision.as_str(),
                    watch.generation,
                    watch.viewer.as_str(),
                    watch.key.as_str(),
                ),
            )
            .await?;
        Ok(count == 1)
    }

    /// Statistics cover one current observation per title for this viewer
    /// and TV. Neither file IDs nor viewing history enter the comparison.
    pub async fn radar_samples(&self, screen: &str, policy: &str) -> Result<Vec<RadarSample>> {
        let conn = self.lock_conn().await?;
        let mut rows=conn.query(
            "SELECT r.request,s.result FROM radar_requests r
             JOIN radar_results s ON r.viewer_id=s.viewer_id AND r.title_key=s.title_key
                AND r.revision=s.revision AND r.generation=s.generation AND s.device_id=?2 AND s.policy=?3
             WHERE r.viewer_id=?1",(viewer::current(),screen,policy)).await?;
        let mut samples = Vec::new();
        while let Some(row) = rows.next().await? {
            let req: Request = serde_json::from_str(&row.get::<String>(0)?)?;
            let stored: StoredAssessment = serde_json::from_str(&row.get::<String>(1)?)?;
            let Some(matching) = stored.matching else {
                continue;
            };
            samples.push(RadarSample {
                whole_season: req.mode == velvet_proto::radar::Mode::Season,
                movie: req.kind == velvet_proto::MediaKind::Movie,
                checked_at: stored.result.checked_at,
                matching,
                complete: stored.result.total > 0 && stored.result.total == stored.result.found,
            });
        }
        Ok(samples)
    }

    /// Keep acknowledgements on refresh, even if a provider briefly goes away.
    pub async fn radar_publish(
        &self,
        watch: &Monitor,
        screen: &str,
        policy: &str,
        result: &Assessment,
        matching: Option<[Confidence; 3]>,
    ) -> Result<bool> {
        self.radar_publish_with_sources(watch, screen, policy, result, matching, Sources::default())
            .await
    }

    pub async fn radar_publish_with_sources(
        &self,
        watch: &Monitor,
        screen: &str,
        policy: &str,
        result: &Assessment,
        matching: Option<[Confidence; 3]>,
        sources: Sources,
    ) -> Result<bool> {
        let actionable_found = sources.actionable_found && result.state == State::Found;
        let mark_arrived = result.state == State::Ready || actionable_found;
        let arrived_ts = if result.checked_at > 0 {
            result.checked_at
        } else {
            chrono::Utc::now().timestamp()
        };
        let payload = serde_json::to_string(&StoredAssessment {
            result: result.clone(),
            matching,
            source_tags: sources.active,
            comparison_tags: sources.comparison,
            decoder_tags: sources.decoder,
            actionable_found,
        })?;
        self.write_tx("publish Radar assessment", async |conn| {
            let count = conn
                .execute(
                    "INSERT INTO radar_results(viewer_id,title_key,revision,device_id,policy,result,generation)
                SELECT viewer_id,title_key,revision,?4,?5,?6,generation FROM radar_requests
                WHERE viewer_id=?1 AND title_key=?2 AND revision=?3 AND generation=?7
                ON CONFLICT(viewer_id,title_key,device_id) DO UPDATE SET
                    revision=excluded.revision,policy=excluded.policy,result=excluded.result,generation=excluded.generation",
                    (
                        watch.viewer.as_str(),
                        watch.key.as_str(),
                        watch.revision.as_str(),
                        screen,
                        policy,
                        payload.as_str(),
                        watch.generation,
                    ),
                )
                .await?;
            if count == 1 && mark_arrived {
                conn.execute(
                    "UPDATE radar_requests SET arrived_at=?1
                     WHERE viewer_id=?2 AND title_key=?3 AND revision=?4 AND arrived_at=0",
                    (
                        arrived_ts,
                        watch.viewer.as_str(),
                        watch.key.as_str(),
                        watch.revision.as_str(),
                    ),
                )
                .await?;
            }
            Ok(count == 1)
        })
        .await
    }

    /// Withdraw only the matching screen decisions. Missing decisions go
    /// through the local queue without advancing a provider's retry deadline.
    pub async fn radar_withdraw_sources(
        &self,
        tags: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        if tags.is_empty() {
            return Ok(BTreeSet::new());
        }
        anyhow::ensure!(
            tags.iter()
                .all(|tag| tag.len() == 64 && tag.bytes().all(|c| c.is_ascii_hexdigit())),
            "invalid Radar source tag"
        );
        // A single cache check may reject dozens of hashes. Batch them, and
        // examine each stored decision once instead of once for each miss.
        let lost = serde_json::to_string(tags)?;
        self.write_tx("withdraw Radar sources", async |conn| {
            Ok(withdraw(conn, "$.source_tags", &lost)
                .await?
                .into_iter()
                .map(|row| row.viewer)
                .collect())
        })
        .await
    }

    #[cfg(test)]
    async fn radar_withdraw_source(&self, tag: &str) -> Result<BTreeSet<String>> {
        self.radar_withdraw_sources(&BTreeSet::from([tag.to_owned()]))
            .await
    }

    /// A dismiss belongs to the exact request the client saw. Do not read
    /// the latest revision on its behalf, even if its title is unchanged.
    pub async fn radar_dismiss(
        &self,
        id: &str,
        key: &str,
        revision: &str,
        screen: &str,
        policy: &str,
    ) -> Result<bool> {
        self.radar_dismiss_with_confidence(id, key, revision, screen, policy, Confidence::Confirmed)
            .await
    }

    pub async fn radar_dismiss_with_confidence(
        &self,
        id: &str,
        key: &str,
        revision: &str,
        screen: &str,
        policy: &str,
        min_confidence: Confidence,
    ) -> Result<bool> {
        self.radar_dismiss_milestone(
            id,
            key,
            revision,
            screen,
            policy,
            min_confidence,
            DismissMilestone::Any,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn radar_dismiss_milestone(
        &self,
        id: &str,
        key: &str,
        revision: &str,
        screen: &str,
        policy: &str,
        min_confidence: Confidence,
        milestone: DismissMilestone,
    ) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let now = chrono::Utc::now().timestamp();
        let allow_likely = min_confidence <= Confidence::Likely;
        if milestone != DismissMilestone::Found {
            let ready_sql = if allow_likely {
                "UPDATE radar_requests SET acknowledged=1, found_acknowledged=1
                 WHERE viewer_id=?1 AND title_key=?2 AND revision=?3 AND acknowledged=0
                 AND EXISTS (SELECT 1 FROM radar_results s
                     WHERE s.viewer_id=?1 AND s.title_key=?2 AND s.revision=?3
                       AND s.generation=radar_requests.generation
                       AND s.device_id=?4 AND s.policy=?5
                       AND json_extract(s.result,'$.checked_at') BETWEEN ?6 AND ?7
                       AND json_extract(s.result,'$.state')='ready'
                       AND json_extract(s.result,'$.confidence') IN ('confirmed','likely'))"
            } else {
                "UPDATE radar_requests SET acknowledged=1, found_acknowledged=1
                 WHERE viewer_id=?1 AND title_key=?2 AND revision=?3 AND acknowledged=0
                 AND EXISTS (SELECT 1 FROM radar_results s
                     WHERE s.viewer_id=?1 AND s.title_key=?2 AND s.revision=?3
                       AND s.generation=radar_requests.generation
                       AND s.device_id=?4 AND s.policy=?5
                       AND json_extract(s.result,'$.checked_at') BETWEEN ?6 AND ?7
                       AND json_extract(s.result,'$.state')='ready'
                       AND json_extract(s.result,'$.confidence')='confirmed')"
            };
            let changed = conn
                .execute(
                    ready_sql,
                    (id, key, revision, screen, policy, now - FRESH_SECS, now),
                )
                .await?;
            if changed == 1 || milestone == DismissMilestone::Ready {
                return Ok(changed == 1);
            }
        }
        // Milestone dismiss for actionable "Source found" arrivals: sets only
        // `found_acknowledged = 1`, leaving `acknowledged = 0` so a concurrent or
        // later Ready upgrade still surfaces as a fresh `newly_ready` arrival.
        // An explicit `Found` dismiss also succeeds if the same revision upgraded
        // to a fresh `Ready` while the dismiss was in flight, without touching
        // `acknowledged`. Legacy (`Any`) dismisses must never match an expired
        // `Ready` row via this fallback.
        let found_sql = if milestone == DismissMilestone::Found {
            "UPDATE radar_requests SET found_acknowledged=1
             WHERE viewer_id=?1 AND title_key=?2 AND revision=?3
               AND acknowledged=0 AND found_acknowledged=0
             AND EXISTS (SELECT 1 FROM radar_results s
                 WHERE s.viewer_id=?1 AND s.title_key=?2 AND s.revision=?3
                   AND s.generation=radar_requests.generation
                   AND s.device_id=?4 AND s.policy=?5
                   AND ((json_extract(s.result,'$.state')='found'
                         AND json_extract(s.result,'$.actionable_found')=1)
                        OR (json_extract(s.result,'$.state')='ready'
                            AND json_extract(s.result,'$.checked_at') BETWEEN ?6 AND ?7)))"
        } else {
            "UPDATE radar_requests SET found_acknowledged=1
             WHERE viewer_id=?1 AND title_key=?2 AND revision=?3
               AND acknowledged=0 AND found_acknowledged=0
             AND EXISTS (SELECT 1 FROM radar_results s
                 WHERE s.viewer_id=?1 AND s.title_key=?2 AND s.revision=?3
                   AND s.generation=radar_requests.generation
                   AND s.device_id=?4 AND s.policy=?5
                   AND json_extract(s.result,'$.state')='found'
                   AND json_extract(s.result,'$.actionable_found')=1
                   AND (?6 <= ?7))"
        };
        let found_changed = conn
            .execute(
                found_sql,
                (id, key, revision, screen, policy, now - FRESH_SECS, now),
            )
            .await?;
        Ok(found_changed == 1)
    }

    /// Capture a play's eligibility on its first accepted progress. A
    /// concurrent refresh can already have retired the generation, but
    /// never use evidence from a different opt-in or a different unit.
    pub async fn radar_play_arrival(
        &self,
        progress: &WatchProgress,
        fresh_after: i64,
    ) -> Result<Option<Arrival>> {
        self.radar_play_arrival_with_confidence(progress, fresh_after, Confidence::Confirmed)
            .await
    }

    pub async fn radar_play_arrival_with_confidence(
        &self,
        progress: &WatchProgress,
        fresh_after: i64,
        min_confidence: Confidence,
    ) -> Result<Option<Arrival>> {
        let id = viewer::current();
        let Some(key) = self.saved_key(&progress.media_id, None) else {
            return Ok(None);
        };
        let conn = self.lock_conn().await?;
        let allow_likely = min_confidence <= Confidence::Likely;
        let sql = if allow_likely {
            "SELECT r.revision,r.request,s.result,0 AS found_only FROM radar_requests r
             JOIN radar_results s ON s.viewer_id=r.viewer_id AND s.title_key=r.title_key
                AND s.revision=r.revision
             WHERE r.viewer_id=?1 AND r.title_key=?2 AND r.acknowledged=0
               AND json_extract(s.result,'$.state')='ready'
               AND json_extract(s.result,'$.confidence') IN ('confirmed','likely')
               AND json_extract(s.result,'$.checked_at')>=?3
             ORDER BY s.generation DESC LIMIT 1"
        } else {
            "SELECT r.revision,r.request,s.result,0 AS found_only FROM radar_requests r
             JOIN radar_results s ON s.viewer_id=r.viewer_id AND s.title_key=r.title_key
                AND s.revision=r.revision
             WHERE r.viewer_id=?1 AND r.title_key=?2 AND r.acknowledged=0
               AND json_extract(s.result,'$.state')='ready'
               AND json_extract(s.result,'$.confidence')='confirmed'
               AND json_extract(s.result,'$.checked_at')>=?3
             ORDER BY s.generation DESC LIMIT 1"
        };
        let mut rows = conn
            .query(sql, (id.as_str(), key.as_str(), fresh_after))
            .await?;
        let row = match rows.next().await? {
            Some(row) => Some((row, false)),
            None => {
                drop(rows);
                // Found arrivals are not gated on the 7h Ready freshness window
                // (non-Ready monitors recheck every 6h-24h, and `newly_found` /
                // Found dismiss do not expire after 7h either). Allow matching
                // even after `found_acknowledged=1` (e.g. silent dismiss on
                // opening Detail) so sustained playback still sets
                // `acknowledged=1` and prevents a later Ready re-announcement.
                let mut found_rows = conn
                    .query(
                        "SELECT r.revision,r.request,s.result FROM radar_requests r
                         JOIN radar_results s ON s.viewer_id=r.viewer_id AND s.title_key=r.title_key
                            AND s.revision=r.revision AND s.generation=r.generation
                         WHERE r.viewer_id=?1 AND r.title_key=?2
                           AND r.acknowledged=0
                           AND json_extract(s.result,'$.state')='found'
                           AND json_extract(s.result,'$.actionable_found')=1
                         ORDER BY s.generation DESC LIMIT 1",
                        (id.as_str(), key.as_str()),
                    )
                    .await?;
                found_rows.next().await?.map(|r| (r, true))
            }
        };
        let Some((row, _found_only)) = row else {
            return Ok(None);
        };
        let req: Request = serde_json::from_str(&row.get::<String>(1)?)?;
        let result: Assessment = serde_json::from_str(&row.get::<String>(2)?)?;
        let matches = match (req.kind, req.mode) {
            (MediaKind::Movie, Mode::Copy) => {
                progress.season.is_none() && progress.episode.is_none()
            }
            (MediaKind::Movie, Mode::Season) => false,
            (_, Mode::Copy) => {
                req.season.is_some()
                    && req.season == progress.season
                    && req.episode.is_some()
                    && req.episode == progress.episode
            }
            (_, Mode::Season) => {
                req.season.is_some()
                    && req.season == progress.season
                    && progress
                        .episode
                        .is_some_and(|unit| (1..=result.total).contains(&unit))
            }
        };
        if !matches || req.kind != progress.kind {
            return Ok(None);
        }
        Ok(Some(Arrival {
            viewer: id,
            key,
            revision: row.get(0)?,
        }))
    }

    pub async fn radar_acknowledge_play(&self, arrival: &Arrival) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let changed = conn
            .execute(
                "UPDATE radar_requests SET acknowledged=1, found_acknowledged=1
                 WHERE viewer_id=?1 AND title_key=?2 AND revision=?3
                   AND (acknowledged=0 OR found_acknowledged=0)",
                (
                    arrival.viewer.as_str(),
                    arrival.key.as_str(),
                    arrival.revision.as_str(),
                ),
            )
            .await?;
        Ok(changed == 1)
    }

    /// Private hints are gone and a new process can reuse the old provider
    /// generation. Recheck Ready, provider-backed counts and comparisons.
    /// Keep genuine miss deadlines, miss counts and dismissals intact.
    pub async fn recheck_ready_after_restart(&self) -> Result<()> {
        self.write_tx("recheck Radar after restart", async |conn| {
            let mut rows = conn.query(
                "UPDATE radar_requests SET next_at=0, generation=generation+1
                 WHERE EXISTS (SELECT 1 FROM radar_results s
                     WHERE s.viewer_id=radar_requests.viewer_id AND s.title_key=radar_requests.title_key
                     AND s.revision=radar_requests.revision AND s.generation=radar_requests.generation
                     AND (json_extract(s.result,'$.state')='ready'
                          OR json_extract(s.result,'$.source_tags[0]') IS NOT NULL
                          OR json_extract(s.result,'$.comparison_tags[0]') IS NOT NULL))
                 RETURNING viewer_id,title_key,revision,generation",
                (),
            ).await?;
            let mut changed = Vec::new();
            while let Some(row) = rows.next().await? {
                changed.push((
                    row.get::<String>(0)?,
                    row.get::<String>(1)?,
                    row.get::<String>(2)?,
                    row.get::<i64>(3)?,
                ));
            }
            drop(rows);
            // Another room can still have a valid local count. Carry only
            // current local evidence forward, dropping an alternative that
            // relied on the old supplier even when the active count did not.
            let mut keep = conn.prepare_cached(
                "UPDATE radar_results SET generation=?4,
                     result=CASE WHEN json_extract(result,'$.comparison_tags[0]') IS NOT NULL
                                 THEN json_remove(result,'$.matching','$.comparison_tags') ELSE result END
                 WHERE viewer_id=?1 AND title_key=?2 AND revision=?3 AND generation=?4 - 1
                   AND json_extract(result,'$.state')!='ready'
                   AND json_extract(result,'$.source_tags[0]') IS NULL",
            ).await?;
            for request in changed {
                keep.execute(request).await?;
            }
            Ok(())
        }).await
    }

    pub async fn radar_viewers(&self) -> Result<Vec<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query("SELECT DISTINCT viewer_id FROM radar_requests", ())
            .await?;
        let mut viewers = Vec::new();
        while let Some(row) = rows.next().await? {
            viewers.push(row.get(0)?);
        }
        Ok(viewers)
    }

    /// Retire this screen's results made under any other policy, and check
    /// their titles now. Keep miss counts, dismissals and every result that
    /// still matches.
    pub async fn radar_retire_policies(
        &self,
        viewer: &str,
        screen: &str,
        current: &str,
    ) -> Result<()> {
        self.write_tx("retire outdated Radar policies", async |conn| {
            conn.execute(
                "UPDATE radar_requests SET next_at=0 WHERE viewer_id=?1 AND EXISTS (
                    SELECT 1 FROM radar_results s
                    WHERE s.viewer_id=radar_requests.viewer_id AND s.title_key=radar_requests.title_key
                      AND s.revision=radar_requests.revision AND s.generation=radar_requests.generation
                      AND s.device_id=?2 AND s.policy<>?3)",
                (viewer, screen, current),
            )
            .await?;
            conn.execute(
                "UPDATE radar_results SET generation=-1
                 WHERE viewer_id=?1 AND device_id=?2 AND policy<>?3 AND generation>=0",
                (viewer, screen, current),
            )
            .await?;
            Ok(())
        })
        .await
    }

    pub async fn wake_radar(&self, viewer: Option<&str>) -> Result<BTreeSet<String>> {
        let conn = self.lock_write_conn().await?;
        let mut rows = conn
            .query(
                "UPDATE radar_requests SET next_at=0,generation=generation+1
             WHERE (?1 IS NULL OR viewer_id=?1) RETURNING viewer_id",
                (viewer.map(str::to_owned),),
            )
            .await?;
        let mut viewers = BTreeSet::new();
        while let Some(row) = rows.next().await? {
            viewers.insert(row.get(0)?);
        }
        Ok(viewers)
    }

    /// A capability update retires just this screen's assessments. Keep
    /// their evidence available to an already-started play of this revision.
    pub async fn wake_radar_screen(&self, screen: &str) -> Result<BTreeSet<String>> {
        let conn = self.lock_write_conn().await?;
        let mut rows = conn
            .query(
                "UPDATE radar_results SET generation=-1 WHERE device_id=?1 AND generation>=0
             RETURNING viewer_id",
                [screen],
            )
            .await?;
        let mut viewers = BTreeSet::new();
        while let Some(row) = rows.next().await? {
            viewers.insert(row.get(0)?);
        }
        Ok(viewers)
    }

    /// A show can supply several cours. Invalidation needs every confirmed
    /// owner, even when resolving that show without an episode is ambiguous.
    /// Probe distinct IDs in batches, never once per file in a large scan.
    pub async fn radar_inventory_changes(&self, media_ids: &[String]) -> Result<InventoryChanges> {
        let mut keys: HashSet<_> = media_ids
            .iter()
            .flat_map(|id| self.cache.title_keys(id.trim()))
            .collect();
        let mut works = HashSet::new();
        let mut probes = HashMap::<_, Vec<&str>>::new();
        {
            let index = read(&self.cache.works);
            for key in &keys {
                if let Some(work) = index.get(key) {
                    works.insert(work.work_id);
                }
                match key.split_once(':') {
                    Some(("work", raw)) => works.extend(raw.parse::<i64>().ok().filter(|&n| n > 0)),
                    Some(("show", raw)) => probes.entry(("tmdb", "tv")).or_default().push(raw),
                    Some(("movie", raw)) => probes.entry(("tmdb", "movie")).or_default().push(raw),
                    Some(("al" | "anilist", raw)) => {
                        probes.entry(("anilist", "anime")).or_default().push(raw)
                    }
                    None if key.starts_with("tt") => {
                        for kind in ["movie", "tv"] {
                            probes.entry(("imdb", kind)).or_default().push(key);
                        }
                    }
                    _ => {}
                }
            }
        }
        for ((namespace, kind), ids) in probes {
            for chunk in ids.chunks(256) {
                let links = self.aliases_for_externals(namespace, kind, chunk).await?;
                works.extend(
                    links
                        .into_values()
                        .flatten()
                        .filter(|a| a.state == AliasState::Confirmed)
                        .map(|a| a.work_id),
                );
            }
        }
        // The request (and the in-memory cache) may predate the alias and
        // have no work ID. Include the actual spellings in both directions.
        for chunk in works.iter().copied().collect::<Vec<_>>().chunks(256) {
            keys.extend(chunk.iter().map(|id| format!("work:{id}")));
            let aliases = self.get_aliases_for_works(chunk).await?;
            for a in aliases
                .into_values()
                .flatten()
                .filter(|a| a.state == AliasState::Confirmed)
            {
                let id = a.external_id;
                match (a.namespace.as_str(), a.entity_kind.as_str()) {
                    ("legacy", "work") => keys.insert(canonical_history_key(&id)),
                    ("tmdb", "movie") => keys.insert(format!("movie:{id}")),
                    ("tmdb", "tv") => keys.insert(format!("show:{id}")),
                    ("imdb", "movie" | "tv") => keys.insert(id),
                    ("anilist", "anime") => {
                        keys.insert(format!("anilist:{id}"));
                        keys.insert(format!("al:{id}"))
                    }
                    _ => continue,
                };
            }
        }
        Ok(InventoryChanges { keys, works })
    }

    /// Invalidate exactly the affected Saved titles for all viewers. Never
    /// move their provider deadlines or reset misses on an inventory event.
    /// Return affected viewers grouped by the actual Saved key.
    pub async fn wake_radar_inventory(
        &self,
        changes: &InventoryChanges,
    ) -> Result<HashMap<String, HashSet<String>>> {
        self.write_tx("invalidate changed Radar inventory", async |conn| {
            let mut rows = conn.query(
                "SELECT r.viewer_id,r.title_key,r.request,s.work_id FROM radar_requests r
                 JOIN saved_items s ON s.viewer_id=r.viewer_id AND s.canonical_key=r.title_key",
                (),
            ).await?;
            let mut affected = HashMap::<String, HashSet<String>>::new();
            while let Some(row) = rows.next().await? {
                let key: String = row.get(1)?;
                let request: Request = serde_json::from_str(&row.get::<String>(2)?)?;
                if changes.contains(&key, row.get(3)?)
                    || changes.contains(&request.media_id, request.work_id)
                {
                    affected.entry(key).or_default().insert(row.get(0)?);
                }
            }
            drop(rows);
            let mut update = conn.prepare_cached(
                "UPDATE radar_requests SET generation=generation+1 WHERE viewer_id=?1 AND title_key=?2",
            ).await?;
            for (key, viewers) in &affected {
                for viewer in viewers {
                    update.execute((viewer.as_str(), key.as_str())).await?;
                }
            }
            Ok(affected)
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(request: &Request) -> WatchProgress {
        WatchProgress {
            media_id: request.media_id.clone(),
            title: request.title.clone(),
            kind: request.kind,
            season: request.season,
            episode: request.episode,
            position_secs: 30.,
            duration_secs: None,
            percent: 0.,
            watched: false,
            last_played: chrono::Utc::now(),
        }
    }

    #[tokio::test]
    async fn supplier_loss_clears_only_the_monitors_using_that_copy() {
        let dir = std::env::temp_dir().join(format!("velvet-loss-{}", uuid::Uuid::new_v4()));
        let db = VelvetDb::open(&dir.join("test.db")).await.unwrap();
        let result = Assessment {
            state: State::Ready,
            confidence: Confidence::Confirmed,
            summary: "Available".into(),
            checked_at: 500,
            ..Default::default()
        };
        let lost = "a".repeat(64);
        for (n, tag) in [
            (1, Some(lost.clone())),
            (2, Some("b".repeat(64))),
            (3, None),
        ] {
            let request = Request {
                media_id: format!("movie:{n}"),
                title: format!("Film {n}"),
                kind: MediaKind::Movie,
                season: None,
                episode: None,
                mode: Mode::Copy,
                work_id: None,
            };
            let (key, _) = db
                .set_saved(&request.media_id, request.kind, &request.title, None, true)
                .await
                .unwrap();
            assert!(db.monitor_title(&key, &request).await.unwrap());
            let job = db.radar_due(500, 10).await.unwrap().pop().unwrap();
            assert_eq!(job.key, key);
            assert!(
                db.radar_publish_with_sources(
                    &job,
                    "tv",
                    "en",
                    &result,
                    None,
                    Sources {
                        active: tag.into_iter().collect(),
                        ..Default::default()
                    }
                )
                .await
                .unwrap()
            );
            assert!(
                db.radar_publish_with_sources(
                    &job,
                    "other",
                    "en",
                    &result,
                    Some([Confidence::Confirmed; 3]),
                    Sources {
                        comparison: if n == 1 {
                            vec![lost.clone()]
                        } else {
                            Vec::new()
                        },
                        ..Default::default()
                    }
                )
                .await
                .unwrap()
            );
            db.radar_schedule(&job, 3600, 0).await.unwrap();
        }
        assert!(
            db.radar_withdraw_source(&"c".repeat(64))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(db.radar_due(500, 10).await.unwrap().is_empty());
        let entries = db.radar_entries("tv", "en").await.unwrap();
        assert!(entries.iter().all(|e| e.newly_ready));
        assert!(!serde_json::to_string(&entries).unwrap().contains(&lost));
        assert_eq!(db.radar_samples("other", "en").await.unwrap().len(), 3);
        assert_eq!(
            db.radar_withdraw_sources(&BTreeSet::from([lost.clone(), "c".repeat(64)]))
                .await
                .unwrap(),
            BTreeSet::from([viewer::current()])
        );
        assert!(db.radar_withdraw_source(&lost).await.unwrap().is_empty());
        assert_eq!(db.radar_samples("other", "en").await.unwrap().len(), 2);
        assert!(db.radar_due(500, 10).await.unwrap().is_empty());
        assert!(
            db.radar_entries("other", "en")
                .await
                .unwrap()
                .iter()
                .all(|e| e.newly_ready)
        );
        let jobs = db.radar_missing(&["tv".into()], 500, 0, 10).await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].request.media_id, "movie:1");
        let job = &jobs[0];
        assert!(
            !db.radar_plan_current("tv", &job.key, &job.revision, job.generation)
                .await
                .unwrap()
        );
        assert!(
            db.radar_plan_current("other", &job.key, &job.revision, job.generation)
                .await
                .unwrap()
        );
        let entries = db.radar_entries("tv", "en").await.unwrap();
        for e in entries {
            assert_eq!(e.newly_ready, e.request.media_id != "movie:1");
        }
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn restart_rechecks_only_ready_and_provider_dependent_results() {
        use Confidence::{Confirmed, Unknown};
        let root = std::env::temp_dir().join(format!("velvet-restart-{}", uuid::Uuid::new_v4()));
        let path = root.join("test.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let partial = Assessment {
            state: State::Found,
            found: 1,
            total: 2,
            checked_at: chrono::Utc::now().timestamp(),
            ..Default::default()
        };
        let ready = Assessment {
            state: State::Ready,
            confidence: Confirmed,
            found: 2,
            ..partial.clone()
        };
        let tag = "a".repeat(64);
        let missed = Some([Unknown; 3]);
        for n in 1..=4 {
            let request = Request {
                media_id: format!("series:{n}"),
                title: format!("Series {n}"),
                kind: MediaKind::Series,
                season: Some(1),
                episode: None,
                mode: Mode::Season,
                work_id: None,
            };
            let (key, _) = db
                .set_saved(&request.media_id, request.kind, &request.title, None, true)
                .await
                .unwrap();
            assert!(db.monitor_title(&key, &request).await.unwrap());
            let job = db.radar_due(0, 1).await.unwrap().remove(0);
            let mut result = partial.clone();
            let mut matching = missed;
            let mut sources = Sources::default();
            match n {
                1 => {
                    assert!(
                        db.radar_publish(&job, "tv", "en", &ready, None)
                            .await
                            .unwrap()
                    );
                    assert!(
                        db.radar_dismiss(&job.viewer, &key, &job.revision, "tv", "en")
                            .await
                            .unwrap()
                    );
                    assert!(
                        db.radar_publish(&job, "other", "en", &partial, missed)
                            .await
                            .unwrap()
                    );
                    sources.active.push(tag.clone());
                }
                2 => {
                    result.found = 2;
                    matching = Some([Unknown, Confirmed, Confirmed]);
                    sources.comparison.push(tag.clone());
                }
                3 => {} // A local partial with no provider-dependent comparison.
                _ => {
                    result = Assessment {
                        total: 2,
                        ..Default::default()
                    }
                }
            }
            assert!(
                db.radar_publish_with_sources(&job, "tv", "en", &result, matching, sources)
                    .await
                    .unwrap()
            );
            assert!(db.radar_schedule(&job, 86400, 4).await.unwrap());
        }
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        db.recheck_ready_after_restart().await.unwrap();
        db.recheck_ready_after_restart().await.unwrap();
        let due = db.radar_due(0, 10).await.unwrap();
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].request.media_id, "series:1");
        assert_eq!(due[1].request.media_id, "series:2");
        assert!(due.iter().all(|job| job.generation == 1 && job.misses == 4));
        assert_eq!(db.radar_due(86399, 10).await.unwrap().len(), 2);
        assert_eq!(db.radar_due(86400, 10).await.unwrap().len(), 4);
        let entries = db.radar_entries("tv", "en").await.unwrap();
        let result = |id: &str| {
            &entries
                .iter()
                .find(|e| e.request.media_id == id)
                .unwrap()
                .assessment
        };
        assert_eq!(result("series:1").state, State::Waiting);
        assert_eq!(result("series:2").found, 2);
        assert_eq!(result("series:3"), &partial);
        let samples = db.radar_samples("tv", "en").await.unwrap();
        assert_eq!(samples.len(), 2);
        assert!(samples.iter().all(|s| s.matching == [Unknown; 3]));
        assert_eq!(db.radar_samples("other", "en").await.unwrap().len(), 1);
        assert!(
            db.radar_publish(&due[0], "tv", "en", &ready, None)
                .await
                .unwrap()
        );
        assert!(
            db.radar_entries("tv", "en")
                .await
                .unwrap()
                .iter()
                .all(|e| !e.newly_ready)
        );
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn acknowledgement_is_durable_and_late_checks_cannot_revive_a_stop() {
        let root = std::env::temp_dir().join(format!("velvet-radar-{}", uuid::Uuid::new_v4()));
        let path = root.join("test.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let request = Request {
            media_id: "series:9".into(),
            kind: MediaKind::Series,
            title: "Example".into(),
            mode: Mode::Copy,
            work_id: None,
            season: Some(2),
            episode: Some(3),
        };
        let (key, _) = db
            .set_saved(&request.media_id, request.kind, &request.title, None, true)
            .await
            .unwrap();
        assert!(db.monitor_title(&key, &request).await.unwrap());
        let job = db.radar_due(0, 1).await.unwrap().remove(0);
        let result = Assessment {
            state: State::Ready,
            confidence: Confidence::Confirmed,
            found: 1,
            total: 1,
            checked_at: 1,
            summary: "Ready".into(),
        };
        assert!(
            db.radar_publish(&job, "living", "en", &result, None)
                .await
                .unwrap()
        );
        assert!(
            db.radar_plan_current("living", &key, &job.revision, job.generation)
                .await
                .unwrap()
        );
        let likely = Assessment {
            confidence: Confidence::Likely,
            ..result.clone()
        };
        assert!(
            db.radar_publish(&job, "other", "en", &likely, None)
                .await
                .unwrap()
        );
        assert!(!db.radar_entries("other", "en").await.unwrap()[0].newly_ready);
        assert!(!db.radar_entries("living", "ja").await.unwrap()[0].newly_ready);
        assert!(
            viewer::scope("profile:2".into(), db.radar_entries("living", "en"))
                .await
                .unwrap()
                .is_empty()
        );
        let mut progress = play(&request);
        progress.episode = Some(4);
        assert!(db.radar_play_arrival(&progress, 0).await.unwrap().is_none());
        progress.episode = Some(3);
        progress.season = Some(3);
        assert!(db.radar_play_arrival(&progress, 0).await.unwrap().is_none());
        assert!(db.radar_entries("living", "en").await.unwrap()[0].newly_ready);
        progress.season = Some(2);
        let arrival = db.radar_play_arrival(&progress, 0).await.unwrap().unwrap();
        assert!(db.radar_acknowledge_play(&arrival).await.unwrap());
        assert!(!db.radar_acknowledge_play(&arrival).await.unwrap());
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        db.recheck_ready_after_restart().await.unwrap();
        let renewed = db.radar_due(0, 1).await.unwrap().remove(0);
        assert_eq!(renewed.revision, job.revision);
        assert_eq!(renewed.generation, job.generation + 1);
        let job = renewed;
        assert!(db.monitor_title(&key, &request).await.unwrap());
        assert!(
            db.radar_publish(&job, "living", "en", &result, None)
                .await
                .unwrap()
        );
        assert!(!db.radar_entries("living", "en").await.unwrap()[0].newly_ready);
        assert!(
            db.radar_publish(&job, "bedroom", "en", &result, None)
                .await
                .unwrap()
        );
        assert!(!db.radar_entries("bedroom", "en").await.unwrap()[0].newly_ready);
        db.wake_radar(None).await.unwrap();
        assert!(
            !db.radar_plan_current("living", &key, &job.revision, job.generation)
                .await
                .unwrap()
        );
        assert!(
            !db.radar_publish(&job, "bedroom", "en", &result, None)
                .await
                .unwrap()
        );
        db.radar_schedule(&job, 500, 2).await.unwrap();
        assert_eq!(db.radar_due(0, 1).await.unwrap().len(), 1);
        db.stop_monitor(&key).await.unwrap();
        assert!(db.is_saved(&request.media_id, None));
        assert!(db.monitor_title(&key, &request).await.unwrap());
        assert!(
            !db.radar_publish(&job, "living", "en", &result, None)
                .await
                .unwrap()
        );
        let fresh = db.radar_due(0, 1).await.unwrap().remove(0);
        assert!(
            db.radar_publish(&fresh, "living", "en", &result, None)
                .await
                .unwrap()
        );
        assert!(!db.radar_acknowledge_play(&arrival).await.unwrap());
        assert!(
            !db.radar_dismiss(&fresh.viewer, &key, &job.revision, "living", "en")
                .await
                .unwrap()
        );
        assert!(db.radar_entries("living", "en").await.unwrap()[0].newly_ready);
        let replacement = Request {
            episode: Some(4),
            ..request.clone()
        };
        assert!(db.monitor_title(&key, &replacement).await.unwrap());
        let replaced = db.radar_due(0, 1).await.unwrap().remove(0);
        assert_ne!(replaced.revision, fresh.revision);
        assert!(
            db.radar_publish(&replaced, "living", "en", &result, None)
                .await
                .unwrap()
        );
        assert!(
            !db.radar_dismiss(&fresh.viewer, &key, &fresh.revision, "living", "en")
                .await
                .unwrap()
        );
        let dismiss = |screen: &'static str, policy: &'static str| {
            db.radar_dismiss(&replaced.viewer, &key, &replaced.revision, screen, policy)
        };
        assert!(!dismiss("living", "en").await.unwrap(), "expired result");
        let current = Assessment {
            checked_at: chrono::Utc::now().timestamp(),
            ..result.clone()
        };
        assert!(
            db.radar_publish(&replaced, "bedroom", "en", &current, None)
                .await
                .unwrap()
        );
        assert!(
            !dismiss("living", "en").await.unwrap(),
            "another room's fresh result"
        );
        assert!(
            db.radar_publish(&replaced, "living", "en", &current, None)
                .await
                .unwrap()
        );
        assert!(!dismiss("living", "ja").await.unwrap(), "changed policy");
        assert!(dismiss("living", "en").await.unwrap());
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        db.recheck_ready_after_restart().await.unwrap();
        let fresh = db.radar_due(0, 1).await.unwrap().remove(0);
        assert!(
            db.radar_publish(&fresh, "living", "en", &result, None)
                .await
                .unwrap()
        );
        assert!(!db.radar_entries("living", "en").await.unwrap()[0].newly_ready);
        db.set_saved(&request.media_id, request.kind, &request.title, None, false)
            .await
            .unwrap();
        assert!(
            !db.radar_publish(&fresh, "living", "en", &result, None)
                .await
                .unwrap()
        );
        assert!(db.radar_entries("living", "en").await.unwrap().is_empty());
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn source_found_milestone_dismissal_preserves_later_ready_arrival_and_durable_arrived() {
        let root = std::env::temp_dir().join(format!("velvet-found-{}", uuid::Uuid::new_v4()));
        let path = root.join("test.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let request = Request {
            media_id: "movie:777".into(),
            kind: MediaKind::Movie,
            title: "Signal".into(),
            mode: Mode::Copy,
            work_id: None,
            season: None,
            episode: None,
        };
        let (key, _) = db
            .set_saved(&request.media_id, request.kind, &request.title, None, true)
            .await
            .unwrap();
        assert!(db.monitor_title(&key, &request).await.unwrap());
        let job = db.radar_due(0, 1).await.unwrap().remove(0);

        let now = chrono::Utc::now().timestamp();
        let found = Assessment {
            state: State::Found,
            confidence: Confidence::Unknown,
            found: 1,
            total: 1,
            checked_at: now,
            summary: "Copy found on Premiumize · Choose Source to play".into(),
        };
        assert!(
            db.radar_publish_with_sources(
                &job,
                "tv",
                "en",
                &found,
                None,
                Sources {
                    actionable_found: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        );
        let entry = &db.radar_entries("tv", "en").await.unwrap()[0];
        assert!(entry.newly_found);
        assert!(!entry.newly_ready);
        assert!(entry.arrived);
        // Even on an unrelated screen (or empty screen), `arrived` stays durable.
        let no_screen = &db.radar_entries("", "en").await.unwrap()[0];
        assert!(no_screen.arrived);
        assert!(!no_screen.newly_found);

        // Dismissing the Found milestone clears `newly_found` without suppressing a later Ready.
        assert!(
            db.radar_dismiss_with_confidence(
                &job.viewer,
                &key,
                &job.revision,
                "tv",
                "en",
                Confidence::Likely,
            )
            .await
            .unwrap()
        );
        let after_dismiss = &db.radar_entries("tv", "en").await.unwrap()[0];
        assert!(!after_dismiss.newly_found);
        assert!(!after_dismiss.newly_ready);
        assert!(after_dismiss.arrived);

        // A later Ready upgrade still surfaces as `newly_ready`.
        let ready = Assessment {
            state: State::Ready,
            confidence: Confidence::Confirmed,
            found: 1,
            total: 1,
            checked_at: now,
            summary: "1080p copy · Confirmed for this TV.".into(),
        };
        assert!(
            db.radar_publish(&job, "tv", "en", &ready, None)
                .await
                .unwrap()
        );
        let upgraded = &db.radar_entries("tv", "en").await.unwrap()[0];
        assert!(upgraded.newly_ready);
        assert!(!upgraded.newly_found);
        assert!(upgraded.arrived);

        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn found_dismiss_racing_ready_upgrade_on_same_revision_preserves_newly_ready() {
        let root = std::env::temp_dir().join(format!("velvet-race-{}", uuid::Uuid::new_v4()));
        let path = root.join("test.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let request = Request {
            media_id: "movie:888".into(),
            kind: MediaKind::Movie,
            title: "Race".into(),
            mode: Mode::Copy,
            work_id: None,
            season: None,
            episode: None,
        };
        let (key, _) = db
            .set_saved(&request.media_id, request.kind, &request.title, None, true)
            .await
            .unwrap();
        assert!(db.monitor_title(&key, &request).await.unwrap());
        let job = db.radar_due(0, 1).await.unwrap().remove(0);
        let now = chrono::Utc::now().timestamp();
        let found = Assessment {
            state: State::Found,
            confidence: Confidence::Unknown,
            found: 1,
            total: 1,
            checked_at: now,
            summary: "Copy found on Premiumize".into(),
        };
        assert!(
            db.radar_publish_with_sources(
                &job,
                "tv",
                "en",
                &found,
                None,
                Sources {
                    actionable_found: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        );
        // Worker upgrades the SAME revision to Ready before the client's Found dismiss arrives.
        let ready = Assessment {
            state: State::Ready,
            confidence: Confidence::Confirmed,
            found: 1,
            total: 1,
            checked_at: now,
            summary: "1080p copy · Confirmed for this TV.".into(),
        };
        assert!(
            db.radar_publish(&job, "tv", "en", &ready, None)
                .await
                .unwrap()
        );
        // Client sends Found milestone dismiss for that exact revision.
        assert!(
            db.radar_dismiss_milestone(
                &job.viewer,
                &key,
                &job.revision,
                "tv",
                "en",
                Confidence::Likely,
                DismissMilestone::Found,
            )
            .await
            .unwrap()
        );
        // Ready arrival MUST still be unread (`newly_ready == true`).
        let entry = &db.radar_entries("tv", "en").await.unwrap()[0];
        assert!(entry.newly_ready);
        assert!(!entry.newly_found);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn migrate_backfills_arrived_at_for_pre_existing_ready_monitors() {
        let root = std::env::temp_dir().join(format!("velvet-mig-{}", uuid::Uuid::new_v4()));
        let path = root.join("test.db");
        let db = VelvetDb::open(&path).await.unwrap();
        let request = Request {
            media_id: "movie:999".into(),
            kind: MediaKind::Movie,
            title: "Legacy Ready".into(),
            mode: Mode::Copy,
            work_id: None,
            season: None,
            episode: None,
        };
        let (key, _) = db
            .set_saved(&request.media_id, request.kind, &request.title, None, true)
            .await
            .unwrap();
        assert!(db.monitor_title(&key, &request).await.unwrap());
        let job = db.radar_due(0, 1).await.unwrap().remove(0);
        let ready = Assessment {
            state: State::Ready,
            confidence: Confidence::Confirmed,
            found: 1,
            total: 1,
            checked_at: 1_700_000_000,
            summary: "Ready".into(),
        };
        assert!(
            db.radar_publish(&job, "tv", "en", &ready, None)
                .await
                .unwrap()
        );
        // Simulate an intact pre-upgrade 0x5609 database: drop the two new
        // columns and stamp user_version with 0x5609 plus the live schema cookie
        // so the fast path would skip migration unless SCHEMA_EPOCH bumped.
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute_batch(
                "ALTER TABLE radar_requests DROP COLUMN found_acknowledged;
                 ALTER TABLE radar_requests DROP COLUMN arrived_at;",
            )
            .await
            .unwrap();
            let mut cookie_rows = conn.query("PRAGMA schema_version", ()).await.unwrap();
            let cookie: i64 = cookie_rows.next().await.unwrap().unwrap().get(0).unwrap();
            drop(cookie_rows);
            let old_stamp = (0x5609_i64 << 16) | (cookie & 0xFFFF);
            conn.execute(format!("PRAGMA user_version = {old_stamp}"), ())
                .await
                .unwrap();
        }
        drop(db);
        let reopened = VelvetDb::open(&path).await.unwrap();
        let entry = &reopened.radar_entries("tv", "en").await.unwrap()[0];
        assert!(
            entry.arrived,
            "0x5609 -> 0x560A migration must backfill arrived_at from existing Ready results"
        );
        // Verify a Found arrival checked more than 7 hours ago is still captured
        // on play so sustained playback clears it reliably.
        let found_req = Request {
            media_id: "movie:998".into(),
            kind: MediaKind::Movie,
            title: "Older Found".into(),
            mode: Mode::Copy,
            work_id: None,
            season: None,
            episode: None,
        };
        let (fkey, _) = reopened
            .set_saved(
                &found_req.media_id,
                found_req.kind,
                &found_req.title,
                None,
                true,
            )
            .await
            .unwrap();
        assert!(reopened.monitor_title(&fkey, &found_req).await.unwrap());
        let fjob = reopened
            .radar_due(0, 16)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.key == fkey)
            .unwrap();
        let now = chrono::Utc::now().timestamp();
        let old_found = Assessment {
            state: State::Found,
            confidence: Confidence::Unknown,
            found: 1,
            total: 1,
            checked_at: now - 10 * 3600,
            summary: "Copy found on Premiumize · Audio and picture checked when you play.".into(),
        };
        assert!(
            reopened
                .radar_publish_with_sources(
                    &fjob,
                    "tv",
                    "en",
                    &old_found,
                    None,
                    Sources {
                        actionable_found: true,
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
        );
        // Even after opening Detail silently dismisses `found_acknowledged`,
        // sustained playback must still capture the arrival and set `acknowledged=1`
        // so a later Ready upgrade never re-announces an already-watched title.
        assert!(
            reopened
                .radar_dismiss_milestone(
                    &fjob.viewer,
                    &fkey,
                    &fjob.revision,
                    "tv",
                    "en",
                    Confidence::Confirmed,
                    DismissMilestone::Found,
                )
                .await
                .unwrap()
        );
        let progress = WatchProgress {
            media_id: "movie:998".into(),
            kind: MediaKind::Movie,
            title: "Older Found".into(),
            season: None,
            episode: None,
            position_secs: 45.0,
            duration_secs: Some(3600.0),
            percent: 1.2,
            watched: false,
            last_played: chrono::Utc::now(),
        };
        let arrival = reopened
            .radar_play_arrival_with_confidence(&progress, now - 7 * 3600, Confidence::Confirmed)
            .await
            .unwrap();
        assert!(
            arrival.is_some(),
            "Found arrival older than 7h must still be acknowledged on play"
        );
        assert!(
            reopened
                .radar_acknowledge_play(&arrival.unwrap())
                .await
                .unwrap()
        );
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }
}
