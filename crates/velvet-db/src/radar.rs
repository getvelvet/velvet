//! Opt-in requests belong to a viewer. Their results and notification state
//! are also keyed by the target screen. No playback credentials are persisted.
use anyhow::Result;
use turso::Connection;

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS radar_requests (
            viewer_id TEXT NOT NULL, title_key TEXT NOT NULL, revision TEXT NOT NULL, request TEXT NOT NULL,
            next_at INTEGER NOT NULL DEFAULT 0, misses INTEGER NOT NULL DEFAULT 0,
            acknowledged INTEGER NOT NULL DEFAULT 0, generation INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(viewer_id, title_key)
        );
        CREATE TABLE IF NOT EXISTS radar_results (
            viewer_id TEXT NOT NULL, title_key TEXT NOT NULL, device_id TEXT NOT NULL, revision TEXT NOT NULL,
            result TEXT NOT NULL, policy TEXT NOT NULL, generation INTEGER NOT NULL,
            PRIMARY KEY(viewer_id, title_key, device_id)
        );"
    ).await?;
    Ok(())
}

use crate::{VelvetDb, viewer};
use velvet_proto::radar::{Assessment, Confidence, Entry, Request, State};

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
}

pub struct RadarSample {
    pub whole_season: bool,
    pub movie: bool,
    pub checked_at: i64,
    pub matching: [Confidence; 3],
    pub complete: bool,
}

pub const MAX_PER_VIEWER: u32 = 256;
#[derive(Clone, Debug)]
pub struct Monitor {
    pub viewer: String,
    pub key: String,
    pub revision: String,
    pub request: Request,
    pub misses: u32,
    pub generation: i64,
}

pub(crate) async fn stop(conn: &Connection, id: &str, key: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM radar_requests WHERE viewer_id=?1 AND title_key=?2",
        (id, key),
    )
    .await?;
    conn.execute(
        "DELETE FROM radar_results WHERE viewer_id=?1 AND title_key=?2",
        (id, key),
    )
    .await?;
    Ok(())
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
              request=excluded.request,revision=excluded.revision,next_at=0,misses=0,acknowledged=0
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

    pub async fn stop_monitor(&self, key: &str) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        stop(&conn, &viewer::current(), key).await
    }

    pub async fn radar_entries(&self, screen: &str, policy: &str) -> Result<Vec<Entry>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT r.request,s.result,r.acknowledged FROM radar_requests r
             LEFT JOIN radar_results s ON r.viewer_id=s.viewer_id AND r.title_key=s.title_key
                AND r.revision=s.revision AND r.generation=s.generation AND s.device_id=?2 AND s.policy=?3
             WHERE r.viewer_id=?1 ORDER BY r.rowid DESC",
                (viewer::current(), screen, policy),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let request: Request = serde_json::from_str(&row.get::<String>(0)?)?;
            let assessment = match row.get::<Option<String>>(1)? {
                None => Assessment {
                    summary: if screen.is_empty() {
                        "Choose a TV to check compatibility"
                    } else {
                        "Waiting for a source check"
                    }
                    .into(),
                    ..Default::default()
                },
                Some(s) => serde_json::from_str(&s)?,
            };
            let newly_ready = assessment.state == State::Ready
                && assessment.confidence == Confidence::Confirmed
                && row.get::<Option<i64>>(2)? == Some(0);
            out.push(Entry {
                request,
                assessment,
                newly_ready,
            });
        }
        Ok(out)
    }

    /// Validate the private playback hint at the point of use. A publication
    /// can race with stop, un-save, retargeting or a capability change.
    pub async fn radar_plan_current(
        &self,
        key: &str,
        revision: &str,
        generation: i64,
    ) -> Result<bool> {
        let conn = self.lock_conn().await?;
        let mut rows = conn.query(
            "SELECT 1 FROM radar_requests WHERE viewer_id=?1 AND title_key=?2 AND revision=?3 AND generation=?4",
            (viewer::current(), key, revision, generation),
        ).await?;
        Ok(rows.next().await?.is_some())
    }

    pub async fn radar_due(&self, now: i64, limit: u32) -> Result<Vec<Monitor>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT viewer_id,title_key,revision,request,misses,generation FROM radar_requests
            WHERE next_at<=?1 ORDER BY next_at,rowid LIMIT ?2",
                (now, i64::from(limit)),
            )
            .await?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next().await? {
            batch.push(Monitor {
                viewer: row.get(0)?,
                key: row.get(1)?,
                revision: row.get(2)?,
                request: serde_json::from_str(&row.get::<String>(3)?)?,
                misses: row.get::<i64>(4)? as u32,
                generation: row.get(5)?,
            });
        }
        Ok(batch)
    }

    pub async fn radar_schedule(&self, watch: &Monitor, next_at: i64, misses: u32) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            "UPDATE radar_requests SET next_at=?1,misses=?2 WHERE revision=?3 AND generation=?4",
            (
                next_at,
                i64::from(misses),
                watch.revision.as_str(),
                watch.generation,
            ),
        )
        .await?;
        Ok(())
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
        self.radar_publish_with_sources(watch, screen, policy, result, matching, Vec::new()).await
    }

    pub async fn radar_publish_with_sources(
        &self,
        watch: &Monitor,
        screen: &str,
        policy: &str,
        result: &Assessment,
        matching: Option<[Confidence; 3]>,
        source_tags: Vec<String>,
    ) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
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
                    serde_json::to_string(&StoredAssessment{result:result.clone(),matching,source_tags})?,
                    watch.generation,
                ),
            )
            .await?;
        Ok(count == 1)
    }

    /// A definitive provider loss is scoped to the requests that selected
    /// that source. Never reset other titles' discovery deadlines or dismissals.
    pub async fn radar_withdraw_source(&self, tag: &str) -> Result<Vec<String>> {
        let conn = self.lock_write_conn().await?;
        let mut rows = conn.query(
            "UPDATE radar_requests SET next_at=0,generation=generation+1
             WHERE EXISTS (SELECT 1 FROM radar_results s
                WHERE s.viewer_id=radar_requests.viewer_id AND s.title_key=radar_requests.title_key
                AND s.revision=radar_requests.revision AND s.generation=radar_requests.generation
                AND instr(json_extract(s.result,'$.source_tags'),?1)>0)
             RETURNING viewer_id", (tag,),
        ).await?;
        let mut viewers = Vec::new();
        while let Some(row) = rows.next().await? {
            viewers.push(row.get::<String>(0)?);
        }
        viewers.sort_unstable();
        viewers.dedup();
        Ok(viewers)
    }

    pub async fn radar_acknowledge(
        &self,
        id: &str,
        key: &str,
        season: Option<u16>,
        episode: Option<u16>,
        manual: bool,
    ) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let mut rows = conn
            .query(
                "SELECT revision,request FROM radar_requests WHERE viewer_id=?1 AND title_key=?2",
                (id, key),
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(false);
        };
        let req: Request = serde_json::from_str(&row.get::<String>(1)?)?;
        if !manual
            && (req.season.is_some_and(|s| Some(s) != season)
                || req.episode.is_some_and(|e| Some(e) != episode))
        {
            return Ok(false);
        }
        let revision = row.get::<String>(0)?;
        drop(rows);
        let changed = conn.execute("UPDATE radar_requests SET acknowledged=1 WHERE viewer_id=?1 AND title_key=?2 AND revision=?3 AND acknowledged=0 AND EXISTS (SELECT 1 FROM radar_results WHERE revision=?3 AND generation=radar_requests.generation AND json_extract(result,'$.state')='ready')",(id,key,revision)).await?;
        Ok(changed != 0)
    }

    /// Private file hints and provider generations do not survive restart.
    /// Check only titles that had an actionable result. Preserve backoff
    /// for misses and preserve dismissals even when an edition changes.
    pub async fn recheck_ready_after_restart(&self) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            "UPDATE radar_requests SET next_at=0, generation=generation+1
             WHERE EXISTS (SELECT 1 FROM radar_results s
                 WHERE s.viewer_id=radar_requests.viewer_id AND s.title_key=radar_requests.title_key
                 AND s.revision=radar_requests.revision AND s.generation=radar_requests.generation
                 AND json_extract(s.result,'$.state')='ready')",
            (),
        )
        .await?;
        Ok(())
    }

    pub async fn wake_radar(&self, viewer: Option<&str>) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute("UPDATE radar_requests SET next_at=0,generation=generation+1 WHERE (?1 IS NULL OR viewer_id=?1)", (viewer.map(str::to_owned),)).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::{
        MediaKind,
        radar::{Confidence, Mode},
    };
    #[tokio::test]
    async fn supplier_loss_clears_only_the_monitors_using_that_copy() {
        let dir = std::env::temp_dir().join(format!("velvet-loss-{}", uuid::Uuid::new_v4()));
        let db = VelvetDb::open(&dir.join("test.db")).await.unwrap();
        let result = Assessment {
            state: State::Ready, confidence: Confidence::Confirmed,
            summary: "Available".into(), checked_at: 500, ..Default::default()
        };
        let lost = "a".repeat(64);
        for (n, tag) in [(1, Some(lost.clone())), (2, Some("b".repeat(64))), (3, None)] {
            let request = Request {media_id:format!("movie:{n}"), title:format!("Film {n}"), kind: MediaKind::Movie,
                season: None, episode:None, mode: Mode::Copy, work_id:None};
            let (key, _) = db.set_saved(&request.media_id, request.kind, &request.title, None, true).await.unwrap();
            assert!(db.monitor_title(&key,&request).await.unwrap());
            let job = db.radar_due(500,10).await.unwrap().pop().unwrap();
            assert_eq!(job.key, key);
            assert!(db.radar_publish_with_sources(&job, "tv", "en", &result, None, tag.into_iter().collect()).await.unwrap());
            db.radar_schedule(&job, 3600, 0).await.unwrap();
        }
        assert!(db.radar_withdraw_source(&"c".repeat(64)).await.unwrap().is_empty());
        assert!(db.radar_due(500, 10).await.unwrap().is_empty());
        let entries = db.radar_entries("tv","en").await.unwrap();
        assert!(entries.iter().all(|e| e.newly_ready));
        assert!(!serde_json::to_string(&entries).unwrap().contains(&lost));
        assert_eq!(db.radar_withdraw_source(&lost).await.unwrap(), vec![viewer::current()]);
        assert!(db.radar_withdraw_source(&lost).await.unwrap().is_empty());
        let jobs = db.radar_due(500,10).await.unwrap();
        assert_eq!(jobs.len(),1);
        assert_eq!(jobs[0].request.media_id,"movie:1");
        let entries = db.radar_entries("tv","en").await.unwrap();
        for e in entries {
            assert_eq!(e.newly_ready,e.request.media_id!="movie:1");
        }
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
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
            db.radar_plan_current(&key, &job.revision, job.generation)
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
        db.radar_acknowledge(&job.viewer, &key, Some(2), Some(4), false)
            .await
            .unwrap();
        assert!(db.radar_entries("living", "en").await.unwrap()[0].newly_ready);
        db.radar_acknowledge(&job.viewer, &key, Some(2), Some(3), false)
            .await
            .unwrap();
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
            !db.radar_plan_current(&key, &job.revision, job.generation)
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
}
