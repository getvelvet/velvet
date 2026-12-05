//! Inventory and identity for host-configured media. Missing and offline rows retain their IDs.

use std::collections::HashMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use turso::{Connection, Row, params};

use crate::{ReleaseFactsRow, VelvetDb, commit_or_rollback, releases::write_facts};

pub(crate) async fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS local_libraries (
            library_id TEXT PRIMARY KEY, root_path TEXT NOT NULL, kind TEXT NOT NULL,
            root_dev INTEGER, root_ino INTEGER, status TEXT NOT NULL,
            last_scan_at TEXT, scan_ms INTEGER, sentinel_stamp TEXT
        );
        CREATE TABLE IF NOT EXISTS local_files (
            file_id TEXT PRIMARY KEY, uid TEXT NOT NULL UNIQUE, library_id TEXT NOT NULL,
            rel_path TEXT NOT NULL, dev INTEGER NOT NULL, ino INTEGER NOT NULL,
            size_bytes INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, os_hash TEXT,
            probed_fp INTEGER NOT NULL, media_kind TEXT NOT NULL, title TEXT NOT NULL,
            year INTEGER, tmdb_id INTEGER, imdb_id TEXT, work_id INTEGER,
            match_state INTEGER NOT NULL, missing_since TEXT, indexed_at TEXT NOT NULL,
            UNIQUE(library_id, rel_path)
        );
        CREATE INDEX IF NOT EXISTS local_files_tmdb ON local_files(tmdb_id);
        CREATE INDEX IF NOT EXISTS local_files_imdb ON local_files(imdb_id);
        CREATE INDEX IF NOT EXISTS local_files_work ON local_files(work_id);
        CREATE INDEX IF NOT EXISTS local_files_inode ON local_files(dev, ino);
        CREATE INDEX IF NOT EXISTS local_files_hash ON local_files(os_hash, size_bytes);
        CREATE TABLE IF NOT EXISTS local_file_units (
            file_id TEXT NOT NULL REFERENCES local_files(file_id),
            season INTEGER NOT NULL, episode INTEGER NOT NULL, abs_episode INTEGER,
            PRIMARY KEY(file_id, season, episode)
        );
        CREATE INDEX IF NOT EXISTS local_units_episode ON local_file_units(season, episode);
        CREATE TABLE IF NOT EXISTS local_sidecars (
            file_id TEXT NOT NULL REFERENCES local_files(file_id),
            rel_path TEXT NOT NULL, format TEXT NOT NULL, lang TEXT,
            forced INTEGER NOT NULL, sdh INTEGER NOT NULL, is_default INTEGER NOT NULL,
            size_bytes INTEGER NOT NULL, mtime_ns INTEGER NOT NULL,
            PRIMARY KEY(file_id, rel_path)
        );",
    )
    .await?;
    let mut columns = conn.query("PRAGMA table_info(local_libraries)", ()).await?;
    while let Some(row) = columns.next().await? {
        if row.get::<String>(1)? == "sentinel_stamp" {
            return Ok(());
        }
    }
    drop(columns);
    conn.execute("ALTER TABLE local_libraries ADD COLUMN sentinel_stamp TEXT", ()).await?;
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
pub struct LocalLibrary {
    pub library_id: String,
    #[serde(skip)]
    pub root_path: String,
    pub kind: String,
    #[serde(skip)]
    pub root: Option<(i64, i64)>,
    #[serde(skip)]
    pub sentinel_stamp: Option<String>,
    pub status: String,
    pub last_scan_at: Option<String>,
    pub scan_ms: Option<i64>,
}

#[derive(Clone, Debug)]
pub enum LocalLibraryReconcileOp {
    MarkPending {
        library_id: String,
        root_path: String,
        kind: String,
        clear_sentinel_stamp: bool,
    },
    SetDisabled {
        library_id: String,
        root_path: String,
        kind: String,
    },
    ResetInventory {
        library_id: String,
        new_root_path: String,
        kind: String,
        status: String,
    },
    Delete {
        library_id: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalLibraryCounts {
    pub indexed_files: i64,
    pub matched_files: i64,
    pub missing_files: i64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FileRevision {
    pub dev: i64,
    pub ino: i64,
    pub size_bytes: i64,
    pub mtime_ns: i64,
}

#[derive(Clone, Debug)]
pub struct LocalFile {
    pub file_id: String,
    pub uid: String,
    pub library_id: String,
    pub rel_path: String,
    pub revision: FileRevision,
    pub os_hash: Option<String>,
    pub probed_fp: i64,
    pub media_kind: String,
    pub title: String,
    pub year: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub work_id: Option<i64>,
    pub match_state: i64,
    pub missing_since: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LocalUnit {
    pub season: i64,
    pub episode: i64,
    pub abs_episode: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalSidecar {
    pub rel_path: String,
    pub format: String,
    pub lang: Option<String>,
    pub forced: bool,
    pub sdh: bool,
    pub is_default: bool,
    pub size_bytes: i64,
    pub mtime_ns: i64,
}

pub struct LocalFileUpdate {
    pub file: LocalFile,
    pub units: Vec<LocalUnit>,
    pub sidecars: Vec<LocalSidecar>,
    pub facts: Option<ReleaseFactsRow>,
}

#[derive(Default)]
pub struct LocalLookup<'a> {
    pub media_kind: &'a str,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<&'a str>,
    pub work_id: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub abs_episode: Option<i64>,
}

const COLS: &str = "f.file_id, f.uid, f.library_id, f.rel_path, f.dev, f.ino, f.size_bytes,
    f.mtime_ns, f.os_hash, f.probed_fp, f.media_kind, f.title, f.year, f.tmdb_id, f.imdb_id,
    f.work_id, f.match_state, f.missing_since";
const LIVE: &str = "FROM local_files f JOIN local_libraries l USING(library_id)
    WHERE l.status = 'online' AND f.missing_since IS NULL";

fn file_row(r: &Row) -> Result<LocalFile> {
    Ok(LocalFile {
        file_id: r.get(0)?,
        uid: r.get(1)?,
        library_id: r.get(2)?,
        rel_path: r.get(3)?,
        revision: FileRevision {
            dev: r.get(4)?,
            ino: r.get(5)?,
            size_bytes: r.get(6)?,
            mtime_ns: r.get(7)?,
        },
        os_hash: r.get(8)?,
        probed_fp: r.get(9)?,
        media_kind: r.get(10)?,
        title: r.get(11)?,
        year: r.get(12)?,
        tmdb_id: r.get(13)?,
        imdb_id: r.get(14)?,
        work_id: r.get(15)?,
        match_state: r.get(16)?,
        missing_since: r.get(17)?,
    })
}

impl VelvetDb {
    /// Recall an exact normalized title in the relevant domain. The token
    /// index bounds candidates, and the full title and year confirm identity.
    pub async fn local_title_works(
        &self,
        title: &str,
        domain: &str,
        year: Option<i64>,
    ) -> Result<Vec<i64>> {
        let norm = crate::works::normalize_title(title);
        let mut tokens = Vec::new();
        crate::works::title_tokens(&norm, &mut tokens);
        let Some(token) = tokens.into_iter().max_by_key(String::len) else {
            return Ok(Vec::new());
        };
        let conn = self.lock_conn().await?;
        let mut rows = conn.query(
            "SELECT w.work_id, w.canonical_title,
                    EXISTS (SELECT 1 FROM work_titles n WHERE n.work_id=w.work_id AND n.norm_title=?2)
             FROM work_title_tokens t JOIN works w USING(work_id)
             WHERE t.token=?1 AND w.domain=?3 AND (?4 IS NULL OR w.year=?4)
               AND w.entity_kind NOT IN ('franchise','extra')
             ORDER BY w.work_id",
            params![token, norm.as_str(), domain, year],
        ).await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            if row.get::<i64>(2)? != 0
                || crate::works::normalize_title(&row.get::<String>(1)?) == norm
            {
                ids.push(row.get(0)?);
                if ids.len() == 2 {
                    break;
                }
            }
        }
        Ok(ids)
    }

    pub async fn local_libraries(&self) -> Result<Vec<LocalLibrary>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn.query(
            "SELECT library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp
             FROM local_libraries ORDER BY library_id", (),
        ).await?;
        let mut libraries = Vec::new();
        while let Some(r) = rows.next().await? {
            let dev: Option<i64> = r.get(3)?;
            let ino: Option<i64> = r.get(4)?;
            libraries.push(LocalLibrary {
                library_id: r.get(0)?,
                root_path: r.get(1)?,
                kind: r.get(2)?,
                root: dev.zip(ino),
                status: r.get(5)?,
                last_scan_at: r.get(6)?,
                scan_ms: r.get(7)?,
                sentinel_stamp: r.get(8)?,
            });
        }
        Ok(libraries)
    }

    pub async fn local_inventory(&self) -> Result<Vec<LocalFile>> {
        self.query_local(&format!("SELECT {COLS} FROM local_files f"), ())
            .await
    }

    pub async fn local_file(&self, file_id: &str) -> Result<Option<LocalFile>> {
        Ok(self
            .query_local(
                &format!("SELECT {COLS} {LIVE} AND f.file_id = ?1"),
                (file_id,),
            )
            .await?
            .into_iter()
            .next())
    }

    pub async fn local_file_by_uid(&self, uid: &str) -> Result<Option<LocalFile>> {
        Ok(self
            .query_local(&format!("SELECT {COLS} {LIVE} AND f.uid = ?1"), (uid,))
            .await?
            .into_iter()
            .next())
    }

    pub async fn local_lookup(&self, lookup: LocalLookup<'_>) -> Result<Vec<LocalFile>> {
        self.query_local(&format!(
            "SELECT {COLS} {LIVE}
             AND f.match_state != 0 AND ((f.work_id = ?1) OR (f.tmdb_id = ?2) OR (f.imdb_id = ?3))
             AND (f.media_kind = ?4 OR (f.media_kind IN ('series','anime') AND ?4 IN ('series','anime')))
             AND ((?5 IS NULL AND ?6 IS NULL AND f.media_kind = 'movie')
                  OR EXISTS (SELECT 1 FROM local_file_units u WHERE u.file_id = f.file_id
                     AND ((u.season = ?5 AND u.episode = ?6) OR u.abs_episode = ?7)))
             ORDER BY f.file_id"
        ), params![lookup.work_id, lookup.tmdb_id, lookup.imdb_id, lookup.media_kind,
            lookup.season, lookup.episode, lookup.abs_episode]).await
    }

    pub async fn local_unmatched(&self, after: &str, limit: i64) -> Result<Vec<LocalFile>> {
        self.query_local(
            &format!("SELECT {COLS} {LIVE} AND f.match_state = 0 AND f.file_id > ?1 ORDER BY f.file_id LIMIT ?2"),
            (after, limit),
        ).await
    }

    async fn query_local(
        &self,
        sql: &str,
        params: impl turso::IntoParams,
    ) -> Result<Vec<LocalFile>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn.query(sql, params).await?;
        let mut files = Vec::new();
        while let Some(r) = rows.next().await? {
            files.push(file_row(&r)?);
        }
        Ok(files)
    }

    pub async fn local_units(&self, file_id: &str) -> Result<Vec<LocalUnit>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn.query(
            "SELECT season, episode, abs_episode FROM local_file_units WHERE file_id = ?1 ORDER BY season, episode",
            (file_id,),
        ).await?;
        let mut units = Vec::new();
        while let Some(r) = rows.next().await? {
            units.push(LocalUnit {
                season: r.get(0)?,
                episode: r.get(1)?,
                abs_episode: r.get(2)?,
            });
        }
        Ok(units)
    }

    pub async fn local_sidecars(&self, file_id: &str) -> Result<Vec<LocalSidecar>> {
        let mut grouped = self.query_sidecars(Some(file_id)).await?;
        Ok(grouped.remove(file_id).unwrap_or_default())
    }

    pub async fn local_sidecar_inventory(&self) -> Result<HashMap<String, Vec<LocalSidecar>>> {
        self.query_sidecars(None).await
    }

    async fn query_sidecars(
        &self,
        file_id: Option<&str>,
    ) -> Result<HashMap<String, Vec<LocalSidecar>>> {
        let conn = self.lock_conn().await?;
        let columns = "SELECT file_id, rel_path, format, lang, forced, sdh,
                              is_default, size_bytes, mtime_ns FROM local_sidecars";
        let mut rows = if let Some(id) = file_id {
            conn.query(
                &format!("{columns} WHERE file_id = ?1 ORDER BY rel_path"),
                (id,),
            )
            .await?
        } else {
            conn.query(&format!("{columns} ORDER BY file_id, rel_path"), ())
                .await?
        };
        let mut sidecars: HashMap<String, Vec<LocalSidecar>> = HashMap::new();
        while let Some(r) = rows.next().await? {
            sidecars.entry(r.get(0)?).or_default().push(LocalSidecar {
                rel_path: r.get(1)?,
                format: r.get(2)?,
                lang: r.get(3)?,
                forced: r.get::<i64>(4)? != 0,
                sdh: r.get::<i64>(5)? != 0,
                is_default: r.get::<i64>(6)? != 0,
                size_bytes: r.get(7)?,
                mtime_ns: r.get(8)?,
            });
        }
        Ok(sidecars)
    }

    pub async fn local_library_counts(&self) -> Result<HashMap<String, LocalLibraryCounts>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT library_id,
                        SUM(CASE WHEN missing_since IS NULL THEN 1 ELSE 0 END),
                        SUM(CASE WHEN missing_since IS NULL AND match_state != 0 THEN 1 ELSE 0 END),
                        SUM(CASE WHEN missing_since IS NOT NULL THEN 1 ELSE 0 END)
                 FROM local_files
                 GROUP BY library_id",
                (),
            )
            .await?;
        let mut out = HashMap::new();
        while let Some(r) = rows.next().await? {
            let id: String = r.get(0)?;
            out.insert(
                id,
                LocalLibraryCounts {
                    indexed_files: r.get::<Option<i64>>(1)?.unwrap_or(0),
                    matched_files: r.get::<Option<i64>>(2)?.unwrap_or(0),
                    missing_files: r.get::<Option<i64>>(3)?.unwrap_or(0),
                },
            );
        }
        Ok(out)
    }

    /// Apply a full batch of local library config transitions atomically in one
    /// SQLite/Turso transaction. Watch progress, history, pins, and release facts
    /// are preserved across every transition.
    pub async fn apply_local_library_reconcile(
        &self,
        ops: &[LocalLibraryReconcileOp],
    ) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let write = async {
            for op in ops {
                match op {
                    LocalLibraryReconcileOp::MarkPending {
                        library_id,
                        root_path,
                        kind,
                        clear_sentinel_stamp,
                    } => {
                        let sql = if *clear_sentinel_stamp {
                            "INSERT INTO local_libraries
                             (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
                             VALUES (?1, ?2, ?3, NULL, NULL, 'pending', NULL, NULL, NULL)
                             ON CONFLICT(library_id) DO UPDATE SET
                               root_path = excluded.root_path,
                               kind = excluded.kind,
                               status = 'pending',
                               sentinel_stamp = NULL"
                        } else {
                            "INSERT INTO local_libraries
                             (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
                             VALUES (?1, ?2, ?3, NULL, NULL, 'pending', NULL, NULL, NULL)
                             ON CONFLICT(library_id) DO UPDATE SET
                               root_path = excluded.root_path,
                               kind = excluded.kind,
                               status = 'pending'"
                        };
                        conn.execute(sql, params![library_id.as_str(), root_path.as_str(), kind.as_str()])
                            .await?;
                    }
                    LocalLibraryReconcileOp::SetDisabled {
                        library_id,
                        root_path,
                        kind,
                    } => {
                        conn.execute(
                            "INSERT INTO local_libraries
                             (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
                             VALUES (?1, ?2, ?3, NULL, NULL, 'disabled', NULL, NULL, NULL)
                             ON CONFLICT(library_id) DO UPDATE SET
                               root_path = excluded.root_path,
                               kind = excluded.kind,
                               status = 'disabled'",
                            params![library_id.as_str(), root_path.as_str(), kind.as_str()],
                        )
                        .await?;
                    }
                    LocalLibraryReconcileOp::ResetInventory {
                        library_id,
                        new_root_path,
                        kind,
                        status,
                    } => {
                        conn.execute(
                            "DELETE FROM local_file_units WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                            (library_id.as_str(),),
                        )
                        .await?;
                        conn.execute(
                            "DELETE FROM local_sidecars WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                            (library_id.as_str(),),
                        )
                        .await?;
                        conn.execute(
                            "DELETE FROM local_files WHERE library_id = ?1",
                            (library_id.as_str(),),
                        )
                        .await?;
                        conn.execute(
                            "INSERT INTO local_libraries
                             (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
                             VALUES (?1, ?2, ?3, NULL, NULL, ?4, NULL, NULL, NULL)
                             ON CONFLICT(library_id) DO UPDATE SET
                               root_path = excluded.root_path,
                               kind = excluded.kind,
                               root_dev = NULL,
                               root_ino = NULL,
                               status = excluded.status,
                               last_scan_at = NULL,
                               scan_ms = NULL,
                               sentinel_stamp = NULL",
                            params![
                                library_id.as_str(),
                                new_root_path.as_str(),
                                kind.as_str(),
                                status.as_str()
                            ],
                        )
                        .await?;
                    }
                    LocalLibraryReconcileOp::Delete { library_id } => {
                        conn.execute(
                            "DELETE FROM local_file_units WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                            (library_id.as_str(),),
                        )
                        .await?;
                        conn.execute(
                            "DELETE FROM local_sidecars WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                            (library_id.as_str(),),
                        )
                        .await?;
                        conn.execute(
                            "DELETE FROM local_files WHERE library_id = ?1",
                            (library_id.as_str(),),
                        )
                        .await?;
                        conn.execute(
                            "DELETE FROM local_libraries WHERE library_id = ?1",
                            (library_id.as_str(),),
                        )
                        .await?;
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if write.is_err() {
            let _ = conn.execute("ROLLBACK", ()).await;
            return write;
        }
        commit_or_rollback(&conn, "failed to reconcile local libraries").await
    }

    /// Upsert a library row as `pending` (keeping existing inventory and root
    /// identity when the path is unchanged; optionally clearing `sentinel_stamp`
    /// when the configured sentinel filename changed).
    pub async fn local_library_mark_pending(
        &self,
        library_id: &str,
        root_path: &str,
        kind: &str,
        clear_sentinel_stamp: bool,
    ) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let sql = if clear_sentinel_stamp {
            "INSERT INTO local_libraries
             (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
             VALUES (?1, ?2, ?3, NULL, NULL, 'pending', NULL, NULL, NULL)
             ON CONFLICT(library_id) DO UPDATE SET
               root_path = excluded.root_path,
               kind = excluded.kind,
               status = 'pending',
               sentinel_stamp = NULL"
        } else {
            "INSERT INTO local_libraries
             (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
             VALUES (?1, ?2, ?3, NULL, NULL, 'pending', NULL, NULL, NULL)
             ON CONFLICT(library_id) DO UPDATE SET
               root_path = excluded.root_path,
               kind = excluded.kind,
               status = 'pending'"
        };
        if let Err(err) = conn.execute(sql, params![library_id, root_path, kind]).await {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(err.into());
        }
        commit_or_rollback(&conn, "failed to mark local library pending").await
    }

    /// Mark a library `disabled` while preserving its indexed inventory and
    /// root identity for clean re-enable later.
    pub async fn local_library_set_disabled(
        &self,
        library_id: &str,
        root_path: &str,
        kind: &str,
    ) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let res = conn
            .execute(
                "INSERT INTO local_libraries
                 (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
                 VALUES (?1, ?2, ?3, NULL, NULL, 'disabled', NULL, NULL, NULL)
                 ON CONFLICT(library_id) DO UPDATE SET
                   root_path = excluded.root_path,
                   kind = excluded.kind,
                   status = 'disabled'",
                params![library_id, root_path, kind],
            )
            .await;
        if let Err(err) = res {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(err.into());
        }
        commit_or_rollback(&conn, "failed to disable local library").await
    }

    /// Clear a library's indexed files, units, and sidecars and reset its root
    /// identity / sentinel stamp (used when a library is repointed to a new path).
    /// Watch progress, history, pins, and release facts are intentionally preserved.
    pub async fn local_library_reset_inventory(
        &self,
        library_id: &str,
        new_root_path: &str,
        kind: &str,
        status: &str,
    ) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let write = async {
            conn.execute(
                "DELETE FROM local_file_units WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                (library_id,),
            )
            .await?;
            conn.execute(
                "DELETE FROM local_sidecars WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                (library_id,),
            )
            .await?;
            conn.execute("DELETE FROM local_files WHERE library_id = ?1", (library_id,))
                .await?;
            conn.execute(
                "INSERT INTO local_libraries
                 (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
                 VALUES (?1, ?2, ?3, NULL, NULL, ?4, NULL, NULL, NULL)
                 ON CONFLICT(library_id) DO UPDATE SET
                   root_path = excluded.root_path,
                   kind = excluded.kind,
                   root_dev = NULL,
                   root_ino = NULL,
                   status = excluded.status,
                   last_scan_at = NULL,
                   scan_ms = NULL,
                   sentinel_stamp = NULL",
                params![library_id, new_root_path, kind, status],
            )
            .await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if write.is_err() {
            let _ = conn.execute("ROLLBACK", ()).await;
            return write;
        }
        commit_or_rollback(&conn, "failed to reset local library inventory").await
    }

    /// Remove a local library row and its child inventory in one transaction.
    /// Watch progress, history, pins, and release facts are intentionally preserved.
    pub async fn local_library_delete(&self, library_id: &str) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let write = async {
            conn.execute(
                "DELETE FROM local_file_units WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                (library_id,),
            )
            .await?;
            conn.execute(
                "DELETE FROM local_sidecars WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                (library_id,),
            )
            .await?;
            conn.execute("DELETE FROM local_files WHERE library_id = ?1", (library_id,))
                .await?;
            conn.execute(
                "DELETE FROM local_libraries WHERE library_id = ?1",
                (library_id,),
            )
            .await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if write.is_err() {
            let _ = conn.execute("ROLLBACK", ()).await;
            return write;
        }
        commit_or_rollback(&conn, "failed to delete local library").await
    }

    /// The scanner publishes only verified snapshots. Empty/offline roots contribute
    /// a status update and no missing IDs. Facts and inventory commit together.
    pub async fn apply_local_scan(
        &self,
        libraries: &[LocalLibrary],
        updates: &[LocalFileUpdate],
        missing: &[String],
    ) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let write = write_scan(&conn, libraries, updates, missing).await;
        if write.is_err() {
            let _ = conn.execute("ROLLBACK", ()).await;
            return write;
        }
        commit_or_rollback(&conn, "failed to commit local inventory").await
    }
}

async fn write_scan(
    conn: &Connection,
    libraries: &[LocalLibrary],
    updates: &[LocalFileUpdate],
    missing: &[String],
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    for l in libraries {
        conn.execute(
            "INSERT INTO local_libraries
             (library_id,root_path,kind,root_dev,root_ino,status,last_scan_at,scan_ms,sentinel_stamp)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(library_id) DO UPDATE SET root_path=excluded.root_path, kind=excluded.kind,
             root_dev=excluded.root_dev, root_ino=excluded.root_ino, status=excluded.status,
             last_scan_at=excluded.last_scan_at, scan_ms=excluded.scan_ms,
             sentinel_stamp=excluded.sentinel_stamp",
            params![
                l.library_id.as_str(),
                l.root_path.as_str(),
                l.kind.as_str(),
                l.root.map(|r| r.0),
                l.root.map(|r| r.1),
                l.status.as_str(),
                l.last_scan_at.as_deref(),
                l.scan_ms,
                l.sentinel_stamp.as_deref(),
            ],
        )
        .await?;
    }
    for id in missing {
        conn.execute(
            "UPDATE local_files SET missing_since=COALESCE(missing_since,?2) WHERE file_id=?1",
            (id.as_str(), now.as_str()),
        )
        .await?;
    }
    // Vacate paths before filling them, including both sides of filename swaps.
    for update in updates {
        let f = &update.file;
        conn.execute(
            "UPDATE local_files SET rel_path='/' || file_id, missing_since=COALESCE(missing_since,?4)
             WHERE (file_id=?1 AND (library_id!=?2 OR rel_path!=?3))
                OR (library_id=?2 AND rel_path=?3 AND file_id!=?1)",
            (f.file_id.as_str(), f.library_id.as_str(), f.rel_path.as_str(), now.as_str()),
        ).await?;
    }
    for update in updates {
        let f = &update.file;
        let r = f.revision;
        conn.execute(
            "INSERT INTO local_files VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,NULL,?18)
             ON CONFLICT(file_id) DO UPDATE SET library_id=excluded.library_id, rel_path=excluded.rel_path,
             dev=excluded.dev, ino=excluded.ino, size_bytes=excluded.size_bytes, mtime_ns=excluded.mtime_ns,
             os_hash=excluded.os_hash, probed_fp=excluded.probed_fp, media_kind=excluded.media_kind, title=excluded.title,
             year=excluded.year, tmdb_id=excluded.tmdb_id, imdb_id=excluded.imdb_id, work_id=excluded.work_id,
             match_state=excluded.match_state, missing_since=NULL, indexed_at=excluded.indexed_at",
            params![f.file_id.as_str(), f.uid.as_str(), f.library_id.as_str(), f.rel_path.as_str(),
                r.dev,r.ino,r.size_bytes,r.mtime_ns,f.os_hash.as_deref(),f.probed_fp,f.media_kind.as_str(),
                f.title.as_str(),f.year,f.tmdb_id,f.imdb_id.as_deref(),f.work_id,f.match_state,now.as_str()],
        ).await?;
        conn.execute(
            "DELETE FROM local_file_units WHERE file_id=?1",
            (f.file_id.as_str(),),
        )
        .await?;
        for u in &update.units {
            conn.execute(
                "INSERT INTO local_file_units VALUES (?1,?2,?3,?4)",
                (f.file_id.as_str(), u.season, u.episode, u.abs_episode),
            )
            .await?;
        }
        conn.execute(
            "DELETE FROM local_sidecars WHERE file_id=?1",
            (f.file_id.as_str(),),
        )
        .await?;
        for s in &update.sidecars {
            conn.execute(
                "INSERT INTO local_sidecars VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    f.file_id.as_str(),
                    s.rel_path.as_str(),
                    s.format.as_str(),
                    s.lang.as_deref(),
                    i64::from(s.forced),
                    i64::from(s.sdh),
                    i64::from(s.is_default),
                    s.size_bytes,
                    s.mtime_ns
                ],
            )
            .await?;
        }
        if let Some(facts) = &update.facts {
            write_facts(conn, facts).await?;
        }
    }
    Ok(())
}
