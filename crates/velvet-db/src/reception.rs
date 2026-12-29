//! Disposable, bounded Turso cache for title reception (MDBList scores and
//! community reviews). Kept separate from `brain_kv` so review blobs stay
//! hard-bounded by LRU cap and TTL and never bloat durable user state.

use crate::sqlite::Connection;
use anyhow::{Context, Result};

use crate::VelvetDb;

/// Maximum cached entries per kind (`scores` or `reviews`).
pub const MAX_ENTRIES_PER_KIND: usize = 1_500;
/// Expired entries remain readable for stale-on-error fallback up to this long
/// before pruning removes them.
pub const STALE_GRACE_SECS: i64 = 30 * 86_400;

pub const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS reception_cache (
        cache_key   TEXT PRIMARY KEY,
        kind        TEXT NOT NULL,
        payload     TEXT NOT NULL,
        observed_at INTEGER NOT NULL,
        expires_at  INTEGER NOT NULL,
        accessed_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_reception_cache_prune
        ON reception_cache(kind, accessed_at ASC);
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceptionCacheRow {
    pub payload: String,
    pub observed_at: i64,
    pub expires_at: i64,
    pub is_fresh: bool,
}

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)
        .await
        .context("failed to migrate reception_cache schema")
}

impl VelvetDb {
    /// Read a cached reception payload and classify whether it is still fresh.
    pub async fn get_reception_cache(
        &self,
        cache_key: &str,
        now_unix: i64,
    ) -> Result<Option<ReceptionCacheRow>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT payload, observed_at, expires_at FROM reception_cache WHERE cache_key = ?1",
                [cache_key],
            )
            .await
            .context("failed to read reception_cache")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let payload: String = row.get(0)?;
        let observed_at: i64 = row.get(1)?;
        let expires_at: i64 = row.get(2)?;
        drop(rows);
        // Touch accessed_at only when it drifts by at least an hour so hot
        // reads stay read-only most of the time.
        let _ = conn
            .execute(
                "UPDATE reception_cache SET accessed_at = ?1 WHERE cache_key = ?2 AND accessed_at < ?3",
                (now_unix, cache_key, now_unix.saturating_sub(3600)),
            )
            .await;
        Ok(Some(ReceptionCacheRow {
            payload,
            observed_at,
            expires_at,
            is_fresh: now_unix < expires_at,
        }))
    }

    /// Store a reception cache entry and enforce the per-kind LRU bound.
    pub async fn put_reception_cache(
        &self,
        cache_key: &str,
        kind: &str,
        payload: &str,
        observed_at: i64,
        expires_at: i64,
    ) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            "INSERT INTO reception_cache (cache_key, kind, payload, observed_at, expires_at, accessed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(cache_key) DO UPDATE SET
               kind = excluded.kind,
               payload = excluded.payload,
               observed_at = excluded.observed_at,
               expires_at = excluded.expires_at,
               accessed_at = excluded.accessed_at",
            (cache_key, kind, payload, observed_at, expires_at, observed_at),
        )
        .await
        .context("failed to upsert reception_cache")?;
        prune_kind_locked(&conn, kind, observed_at, MAX_ENTRIES_PER_KIND).await?;
        Ok(())
    }

    /// Prune expired entries past the stale fallback grace window and enforce
    /// `max_per_kind` LRU cap across both `scores` and `reviews`.
    pub async fn prune_reception_cache(&self, now_unix: i64, max_per_kind: usize) -> Result<u64> {
        let conn = self.lock_write_conn().await?;
        let mut removed = 0u64;
        for kind in ["scores", "reviews"] {
            removed += prune_kind_locked(&conn, kind, now_unix, max_per_kind).await?;
        }
        Ok(removed)
    }
}

async fn prune_kind_locked(
    conn: &Connection,
    kind: &str,
    now_unix: i64,
    max_per_kind: usize,
) -> Result<u64> {
    let stale_cutoff = now_unix.saturating_sub(STALE_GRACE_SECS);
    let expired = conn
        .execute(
            "DELETE FROM reception_cache WHERE kind = ?1 AND expires_at < ?2",
            (kind, stale_cutoff),
        )
        .await
        .context("failed to prune expired reception_cache rows")?;
    let limit = i64::try_from(max_per_kind).unwrap_or(i64::MAX);
    let overflow = conn
        .execute(
            "DELETE FROM reception_cache
             WHERE cache_key IN (
               SELECT cache_key FROM reception_cache
               WHERE kind = ?1
               ORDER BY accessed_at DESC, observed_at DESC, cache_key DESC
               LIMIT -1 OFFSET ?2
             )",
            (kind, limit),
        )
        .await
        .context("failed to trim reception_cache LRU overflow")?;
    Ok(expired + overflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reception_cache_tracks_freshness_and_enforces_lru_cap() {
        let db = VelvetDb::open(":memory:").await.unwrap();
        let t0 = 1_700_000_000i64;
        db.put_reception_cache("scores:movie:1", "scores", r#"{"a":1}"#, t0, t0 + 100)
            .await
            .unwrap();
        let fresh = db
            .get_reception_cache("scores:movie:1", t0 + 50)
            .await
            .unwrap()
            .unwrap();
        assert!(fresh.is_fresh);
        assert_eq!(fresh.payload, r#"{"a":1}"#);

        let stale = db
            .get_reception_cache("scores:movie:1", t0 + 150)
            .await
            .unwrap()
            .unwrap();
        assert!(!stale.is_fresh);

        // Insert two more reviews and verify explicit prune enforces max_per_kind=2.
        db.put_reception_cache("reviews:1", "reviews", "{}", t0, t0 + 1000)
            .await
            .unwrap();
        db.put_reception_cache("reviews:2", "reviews", "{}", t0 + 10, t0 + 1000)
            .await
            .unwrap();
        db.put_reception_cache("reviews:3", "reviews", "{}", t0 + 20, t0 + 1000)
            .await
            .unwrap();
        let removed = db.prune_reception_cache(t0 + 25, 2).await.unwrap();
        assert_eq!(removed, 1);
        assert!(
            db.get_reception_cache("reviews:1", t0 + 25)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.get_reception_cache("reviews:2", t0 + 25)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.get_reception_cache("reviews:3", t0 + 25)
                .await
                .unwrap()
                .is_some()
        );
    }
}
