//! What Speech-Clock decided about one subtitle on one soundtrack of one file, so that hearing
//! it once is enough across restarts.
//!
//! A row is keyed by an opaque digest the brain makes from the file's content identity, its
//! audio track and its subtitle's own timing. No URL, path, title or credential is stored, and
//! losing a row only costs listening again.

use crate::sqlite::Connection;
use anyhow::{Context, Result, ensure};

use crate::VelvetDb;

/// The oldest verdicts go past this many. A row is about 150 bytes.
const MAX_VERDICTS: i64 = 16_384;
/// "Cannot be timed" is only as good as the listener that said so: ask again some day.
const REFUSAL_TTL_SECS: i64 = 30 * 86_400;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS speech_verdicts (
        fingerprint TEXT PRIMARY KEY,
        ratio       REAL,
        offset_ms   REAL,
        decided_at  INTEGER NOT NULL,
        CHECK ((ratio IS NULL) = (offset_ms IS NULL))
    );
    CREATE INDEX IF NOT EXISTS idx_speech_verdicts_decided_at
        ON speech_verdicts(decided_at);
";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpeechVerdict {
    /// The subtitle's times, times `ratio`, plus `offset_ms`. `(1, 0)` is already in sync.
    Timed { ratio: f64, offset_ms: f64 },
    /// Heard in full, and nothing could be said with confidence.
    Refused,
}

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)
        .await
        .context("failed to migrate speech_verdicts schema")
}

impl VelvetDb {
    pub async fn speech_verdict(
        &self,
        fingerprint: &str,
        now_unix: i64,
    ) -> Result<Option<SpeechVerdict>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT ratio, offset_ms FROM speech_verdicts
                 WHERE fingerprint = ?1 AND (ratio IS NOT NULL OR decided_at > ?2)",
                (fingerprint, now_unix.saturating_sub(REFUSAL_TTL_SECS)),
            )
            .await
            .context("failed to read speech_verdicts")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let (ratio, offset_ms): (Option<f64>, Option<f64>) = (row.get(0)?, row.get(1)?);
        Ok(Some(match (ratio, offset_ms) {
            (Some(ratio), Some(offset_ms)) => SpeechVerdict::Timed { ratio, offset_ms },
            _ => SpeechVerdict::Refused,
        }))
    }

    pub async fn put_speech_verdict(
        &self,
        fingerprint: &str,
        verdict: SpeechVerdict,
        now_unix: i64,
    ) -> Result<()> {
        ensure!(
            fingerprint.len() == 64 && fingerprint.bytes().all(|b| b.is_ascii_hexdigit()),
            "a speech verdict is keyed by a digest"
        );
        let (ratio, offset_ms) = match verdict {
            SpeechVerdict::Timed { ratio, offset_ms } => (Some(ratio), Some(offset_ms)),
            SpeechVerdict::Refused => (None, None),
        };
        self.write_tx("failed to commit speech verdict", async move |conn| {
            conn.execute(
                "INSERT INTO speech_verdicts (fingerprint, ratio, offset_ms, decided_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(fingerprint) DO UPDATE SET
                   ratio = excluded.ratio,
                   offset_ms = excluded.offset_ms,
                   decided_at = excluded.decided_at",
                (fingerprint, ratio, offset_ms, now_unix),
            )
            .await
            .context("failed to store speech verdict")?;
            conn.execute(
                "DELETE FROM speech_verdicts WHERE rowid IN (
                   SELECT rowid FROM speech_verdicts
                   ORDER BY decided_at DESC, rowid DESC LIMIT -1 OFFSET ?1)",
                (MAX_VERDICTS,),
            )
            .await
            .context("failed to trim speech_verdicts")?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[tokio::test]
    async fn verdicts_outlive_a_restart_and_only_refusals_expire() {
        let dir = tempfile_dir("speech-verdicts");
        let path = dir.join("velvet.db");
        let (synced, off, refused) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let timed = |ratio, offset_ms| SpeechVerdict::Timed { ratio, offset_ms };
        {
            let db = VelvetDb::open(&path).await.unwrap();
            assert_eq!(db.speech_verdict(&synced, NOW).await.unwrap(), None);
            for (key, verdict) in [
                (&synced, SpeechVerdict::Refused),
                (&synced, timed(1., 0.)),
                (&off, timed(24_000. / 23_976., -1_240.)),
                (&refused, SpeechVerdict::Refused),
            ] {
                db.put_speech_verdict(key, verdict, NOW).await.unwrap();
            }
            let url = "https://cdn.invalid/film?token=secret";
            let kept = db.put_speech_verdict(url, SpeechVerdict::Refused, NOW);
            assert!(kept.await.is_err(), "only a digest can be a key");
        }
        let db = VelvetDb::open(&path).await.unwrap();
        for later in [0, REFUSAL_TTL_SECS + 1] {
            let get = async |key: &str| db.speech_verdict(key, NOW + later).await.unwrap();
            assert_eq!(get(&synced).await, Some(timed(1., 0.)));
            assert_eq!(get(&off).await, Some(timed(24_000. / 23_976., -1_240.)));
            let known = (later == 0).then_some(SpeechVerdict::Refused);
            assert_eq!(get(&refused).await, known);
        }
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The table arrives with its epoch: an older database gains it and keeps its rows, and the
    /// build that wrote that database refuses the new one.
    #[tokio::test]
    async fn upgrade_from_0x560b_adds_the_table_behind_a_snapshot() {
        let dir = tempfile_dir("speech-upgrade");
        let path = dir.join("velvet.db");
        {
            let db = VelvetDb::open(&path).await.unwrap();
            db.kv_set("kept", "yes").await.unwrap();
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute_batch("DROP TABLE speech_verdicts;")
                .await
                .unwrap();
            conn.execute(format!("PRAGMA user_version = {}", 0x560B_i64 << 16), ())
                .await
                .unwrap();
        }
        let db = VelvetDb::open(&path).await.unwrap();
        assert!(dir.join("velvet.db.pre-560b").is_file());
        assert_eq!(db.kv_get("kept").await.unwrap().as_deref(), Some("yes"));
        let key = "d".repeat(64);
        let verdict = SpeechVerdict::Refused;
        db.put_speech_verdict(&key, verdict, NOW).await.unwrap();
        assert_eq!(db.speech_verdict(&key, NOW).await.unwrap(), Some(verdict));
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("velvet-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
