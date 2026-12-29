//! Durable `Plan → Commit` records (Wave 3B, `docs/HANDOFF.md`).
//!
//! A plan is a read-only preview minted for one principal; committing it is the only step
//! that acts. Both run inside `BEGIN IMMEDIATE`: `plan_id` is the primary key and
//! `(principal_id, idempotency_key)` is unique, so a retried plan or commit (an agent that
//! timed out, a double tap) replays the stored outcome instead of acting twice.

use crate::sqlite::{Connection, Value as TursoValue};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};

use super::{VelvetDb, nullable_text, parse_timestamp};

/// Committed plans are kept this long for reconciliation (`GET /api/v1/plans/{id}`).
pub(crate) const PLAN_RETENTION_HOURS: i64 = 24;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS plans (
    plan_id         TEXT PRIMARY KEY,
    principal_id    TEXT NOT NULL,
    idempotency_key TEXT,
    intent          TEXT NOT NULL,
    payload_hash    TEXT NOT NULL,
    plan_json       TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    expires_at      TEXT NOT NULL,
    state           TEXT NOT NULL DEFAULT 'planned',
    command_id      TEXT,
    commit_state    TEXT,
    committed_at    TEXT,
    result_json     TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_plans_principal_key ON plans(principal_id, idempotency_key);
"#;

const PLAN_COLS: &str = "plan_id, principal_id, idempotency_key, intent, payload_hash, plan_json, created_at, \
    expires_at, state, command_id, commit_state, committed_at, result_json";

#[derive(Debug, Clone, PartialEq)]
pub struct StoredPlan {
    pub plan_id: String,
    pub principal_id: String,
    pub idempotency_key: Option<String>,
    pub intent: String,
    /// Hash of the request payload: a retry with another payload is a conflict.
    pub payload_hash: String,
    /// The full plan response (preview, preconditions) as JSON.
    pub plan_json: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// `planned` or `committed`.
    pub state: String,
    pub command_id: Option<String>,
    /// `confirmed`, `sent_unconfirmed` or `stale` once dispatch settled.
    pub commit_state: Option<String>,
    pub committed_at: Option<DateTime<Utc>>,
    pub result_json: Option<String>,
}

impl StoredPlan {
    pub fn is_committed(&self) -> bool {
        self.state == "committed"
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InsertPlan {
    Inserted(StoredPlan),
    /// The same principal already planned this idempotency key with the same payload.
    Existing(StoredPlan),
    /// Same key, different payload.
    Conflict(StoredPlan),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommitDecision {
    /// First commit: the caller dispatches now.
    Committed(StoredPlan),
    /// Already committed: replay the stored outcome (checked before expiry).
    Replay(StoredPlan),
    NotFound,
    Expired,
    /// The commit carried an idempotency key the plan was not made under (or the plan
    /// was made without one).
    KeyMismatch,
    /// A precondition moved; the diff names what changed.
    Stale(Vec<String>),
}

fn decode(row: &crate::sqlite::Row) -> Result<StoredPlan> {
    Ok(StoredPlan {
        plan_id: row.get(0)?,
        principal_id: row.get(1)?,
        idempotency_key: nullable_text(row.get_value(2)?),
        intent: row.get(3)?,
        payload_hash: row.get(4)?,
        plan_json: row.get(5)?,
        created_at: parse_timestamp(&row.get::<String>(6)?),
        expires_at: parse_timestamp(&row.get::<String>(7)?),
        state: row.get(8)?,
        command_id: nullable_text(row.get_value(9)?),
        commit_state: nullable_text(row.get_value(10)?),
        committed_at: nullable_text(row.get_value(11)?).map(|raw| parse_timestamp(&raw)),
        result_json: nullable_text(row.get_value(12)?),
    })
}

async fn select(conn: &Connection, plan_id: &str) -> Result<Option<StoredPlan>> {
    let mut rows = conn
        .prepare_cached(&format!("SELECT {PLAN_COLS} FROM plans WHERE plan_id = ?1"))
        .await?
        .query((plan_id.to_string(),))
        .await
        .context("failed to read plan")?;
    match rows.next().await? {
        Some(row) => Ok(Some(decode(&row)?)),
        None => Ok(None),
    }
}

async fn select_by_key(
    conn: &Connection,
    principal: &str,
    key: &str,
) -> Result<Option<StoredPlan>> {
    let mut rows = conn
        .prepare_cached(&format!(
            "SELECT {PLAN_COLS} FROM plans WHERE principal_id = ?1 AND idempotency_key = ?2"
        ))
        .await?
        .query((principal.to_string(), key.to_string()))
        .await
        .context("failed to read plan by idempotency key")?;
    match rows.next().await? {
        Some(row) => Ok(Some(decode(&row)?)),
        None => Ok(None),
    }
}

fn opt_text(value: Option<&str>) -> TursoValue {
    value.map_or(TursoValue::Null, |v| TursoValue::Text(v.to_string()))
}

impl VelvetDb {
    /// Store a freshly minted plan, or return the one this principal already made under
    /// the same idempotency key.
    pub async fn insert_plan(&self, plan: StoredPlan) -> Result<InsertPlan> {
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin plan transaction")?;
        let result: Result<InsertPlan> = async {
            if let Some(key) = plan.idempotency_key.as_deref()
                && let Some(existing) = select_by_key(&conn, &plan.principal_id, key).await?
            {
                return Ok(if existing.payload_hash == plan.payload_hash {
                    InsertPlan::Existing(existing)
                } else {
                    InsertPlan::Conflict(existing)
                });
            }
            conn.prepare_cached(&format!(
                "INSERT INTO plans ({PLAN_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
            ))
            .await?
            .execute(vec![
                TursoValue::Text(plan.plan_id.clone()),
                TursoValue::Text(plan.principal_id.clone()),
                opt_text(plan.idempotency_key.as_deref()),
                TursoValue::Text(plan.intent.clone()),
                TursoValue::Text(plan.payload_hash.clone()),
                TursoValue::Text(plan.plan_json.clone()),
                TursoValue::Text(plan.created_at.to_rfc3339()),
                TursoValue::Text(plan.expires_at.to_rfc3339()),
                TursoValue::Text(plan.state.clone()),
                opt_text(plan.command_id.as_deref()),
                opt_text(plan.commit_state.as_deref()),
                opt_text(plan.committed_at.map(|t| t.to_rfc3339()).as_deref()),
                opt_text(plan.result_json.as_deref()),
            ])
            .await
            .context("failed to insert plan")?;
            Ok(InsertPlan::Inserted(plan))
        }
        .await;
        match result {
            Ok(outcome) => {
                self.commit_and_publish(&conn, "failed to commit plan", || {})
                    .await?;
                Ok(outcome)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    pub async fn get_plan(&self, plan_id: &str) -> Result<Option<StoredPlan>> {
        let conn = self.lock_conn().await?;
        select(&conn, plan_id).await
    }

    /// The plan `principal` already made under `idempotency_key`, if any.
    pub async fn plan_by_key(
        &self,
        principal: &str,
        idempotency_key: &str,
    ) -> Result<Option<StoredPlan>> {
        let conn = self.lock_conn().await?;
        select_by_key(&conn, principal, idempotency_key).await
    }

    /// Commit `plan_id` for `principal` exactly once. A supplied `idempotency_key` must be
    /// the one the plan was made under (a plan made without a key takes none). A retry of a
    /// committed plan replays it (before the expiry check, so a slow agent's retry still
    /// reconciles); otherwise an expired plan, or one whose live preconditions moved
    /// (`check` returns the diff, given the plan and the current epoch of `epoch_of`, and
    /// runs inside the transaction), never acts.
    pub async fn commit_plan(
        &self,
        plan_id: &str,
        principal: &str,
        idempotency_key: Option<&str>,
        command_id: &str,
        epoch_of: Option<&crate::PlayheadKey>,
        check: impl FnOnce(&StoredPlan, Option<i64>) -> Vec<String>,
    ) -> Result<CommitDecision> {
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin plan commit")?;
        let result: Result<CommitDecision> = async {
            let Some(plan) = select(&conn, plan_id).await? else {
                return Ok(CommitDecision::NotFound);
            };
            if plan.principal_id != principal {
                return Ok(CommitDecision::NotFound);
            }
            if let Some(given) = idempotency_key
                && plan.idempotency_key.as_deref() != Some(given)
            {
                return Ok(CommitDecision::KeyMismatch);
            }
            if plan.is_committed() {
                return Ok(CommitDecision::Replay(plan));
            }
            let now = Utc::now();
            if plan.expires_at <= now {
                return Ok(CommitDecision::Expired);
            }
            let epoch = match epoch_of {
                Some(key) => {
                    let mut rows = conn
                        .prepare_cached(
                            "SELECT epoch FROM playheads WHERE viewer_id = ?1 AND title_key = ?2 \
                             AND season_num = ?3 AND unit_num = ?4",
                        )
                        .await?
                        .query((
                            key.viewer_id.clone(),
                            key.title_key.clone(),
                            key.season_num,
                            key.unit_num,
                        ))
                        .await?;
                    match rows.next().await? {
                        Some(row) => Some(row.get::<i64>(0)?),
                        None => None,
                    }
                }
                None => None,
            };
            let diff = check(&plan, epoch);
            if !diff.is_empty() {
                return Ok(CommitDecision::Stale(diff));
            }
            conn.prepare_cached(
                "UPDATE plans SET state = 'committed', command_id = ?2, committed_at = ?3 \
                 WHERE plan_id = ?1 AND state = 'planned'",
            )
            .await?
            .execute((
                plan_id.to_string(),
                command_id.to_string(),
                now.to_rfc3339(),
            ))
            .await
            .context("failed to mark plan committed")?;
            Ok(CommitDecision::Committed(StoredPlan {
                state: "committed".into(),
                command_id: Some(command_id.to_string()),
                committed_at: Some(now),
                ..plan
            }))
        }
        .await;
        match result {
            Ok(decision) => {
                self.commit_and_publish(&conn, "failed to commit plan commit", || {})
                    .await?;
                Ok(decision)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// Record how a committed plan's dispatch settled.
    pub async fn finish_plan(
        &self,
        plan_id: &str,
        commit_state: &str,
        result_json: &str,
    ) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            "UPDATE plans SET commit_state = ?2, result_json = ?3 WHERE plan_id = ?1",
            (
                plan_id.to_string(),
                commit_state.to_string(),
                result_json.to_string(),
            ),
        )
        .await
        .context("failed to record plan outcome")?;
        Ok(())
    }

    /// Drop plans older than the retention window.
    pub async fn prune_plans(&self) -> Result<u64> {
        let conn = self.lock_write_conn().await?;
        let cutoff = (Utc::now() - Duration::hours(PLAN_RETENTION_HOURS)).to_rfc3339();
        conn.execute("DELETE FROM plans WHERE created_at < ?1", (cutoff,))
            .await
            .context("failed to prune plans")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    async fn db() -> VelvetDb {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "velvet-plans-{}-{n}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        VelvetDb::open(&path).await.unwrap()
    }

    fn plan(id: &str, key: Option<&str>) -> StoredPlan {
        let now = Utc::now();
        StoredPlan {
            plan_id: id.into(),
            principal_id: "lan:1".into(),
            idempotency_key: key.map(str::to_owned),
            intent: "stop".into(),
            payload_hash: "h".into(),
            plan_json: "{}".into(),
            created_at: now,
            expires_at: now + Duration::seconds(120),
            state: "planned".into(),
            command_id: None,
            commit_state: None,
            committed_at: None,
            result_json: None,
        }
    }

    #[tokio::test]
    async fn a_commit_key_must_be_the_plans_own_key() {
        let db = db().await;
        db.insert_plan(plan("unkeyed", None)).await.unwrap();
        db.insert_plan(plan("keyed", Some("k1"))).await.unwrap();
        let commit = |id: &'static str, key: Option<&'static str>| {
            let db = db.clone();
            async move {
                db.commit_plan(id, "lan:1", key, "cmd", None, |_, _| Vec::new())
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            commit("unkeyed", Some("k1")).await,
            CommitDecision::KeyMismatch,
            "an unkeyed plan takes no key"
        );
        assert_eq!(
            commit("keyed", Some("other")).await,
            CommitDecision::KeyMismatch
        );
        assert!(matches!(
            commit("keyed", None).await,
            CommitDecision::Committed(_)
        ));
        assert!(matches!(
            commit("keyed", Some("k1")).await,
            CommitDecision::Replay(_)
        ));
        assert!(matches!(
            commit("unkeyed", None).await,
            CommitDecision::Committed(_)
        ));
        assert_eq!(
            db.plan_by_key("lan:1", "k1")
                .await
                .unwrap()
                .unwrap()
                .plan_id,
            "keyed"
        );
        assert!(db.plan_by_key("lan:2", "k1").await.unwrap().is_none());
    }
}
