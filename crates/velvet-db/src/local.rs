//! Inventory and identity for host-configured media. Missing and offline rows retain their IDs.

use std::collections::{HashMap, HashSet};

use crate::sqlite::{Connection, Row, params};
use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    InventoryWrite, ReleaseFactsRow, VelvetDb, check_failpoint,
    releases::{facts_upsert, write_facts},
};

/// Exact normalized title recall on a held connection (at most two ids).
pub(crate) async fn title_works_conn(
    conn: &Connection,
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
    let mut rows = conn
        .prepare_cached(
            "SELECT w.work_id, w.canonical_title,
                    EXISTS (SELECT 1 FROM work_titles n WHERE n.work_id=w.work_id AND n.norm_title=?2)
             FROM work_title_tokens t JOIN works w USING(work_id)
             WHERE t.token=?1 AND w.domain=?3 AND (?4 IS NULL OR w.year=?4)
               AND w.entity_kind NOT IN ('franchise','extra')
             ORDER BY w.work_id",
        )
        .await?
        .query(params![token, norm.as_str(), domain, year])
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        if row.get::<i64>(2)? != 0 || crate::works::normalize_title(&row.get::<String>(1)?) == norm
        {
            ids.push(row.get(0)?);
            if ids.len() == 2 {
                break;
            }
        }
    }
    Ok(ids)
}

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
            certification TEXT, UNIQUE(library_id, rel_path)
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
    crate::ensure_column(conn, "local_libraries", "sentinel_stamp", "TEXT").await?;
    crate::ensure_column(conn, "local_files", "certification", "TEXT").await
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
    pub certification: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LocalBrowseRow {
    pub file: LocalFile,
    pub indexed_at: String,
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
    f.work_id, f.match_state, f.missing_since, f.certification";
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
        certification: r.get(18)?,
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
        let conn = self.lock_conn().await?;
        title_works_conn(&conn, title, domain, year).await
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

    /// Live files across online local libraries, including `indexed_at` for browse sorting.
    pub async fn local_browse_rows(&self) -> Result<Vec<LocalBrowseRow>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(&format!("SELECT {COLS}, f.indexed_at {LIVE}"), ())
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let file = file_row(&r)?;
            let indexed_at: String = r.get(19)?;
            out.push(LocalBrowseRow { file, indexed_at });
        }
        Ok(out)
    }

    /// List live indexed episode units for a show `tmdb_id` across online local libraries
    /// (used for TMDb-free series and season detail fallback alongside enabled adapters).
    pub async fn local_series_units_by_tmdb(
        &self,
        tmdb_id: i64,
        season: Option<u16>,
    ) -> Result<Vec<(LocalFile, LocalUnit)>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {COLS}, u.season, u.episode, u.abs_episode
             FROM local_files f
             JOIN local_libraries l USING(library_id)
             JOIN local_file_units u ON u.file_id = f.file_id
             WHERE l.status = 'online' AND f.missing_since IS NULL
               AND f.tmdb_id = ?1
               AND (?2 IS NULL OR u.season = ?2)
             ORDER BY u.season ASC, u.episode ASC, f.mtime_ns DESC, f.file_id ASC"
        );
        let mut rows = conn
            .query(&sql, params![tmdb_id, season.map(i64::from)])
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let file = file_row(&r)?;
            let unit = LocalUnit {
                season: r.get(19)?,
                episode: r.get(20)?,
                abs_episode: r.get(21)?,
            };
            out.push((file, unit));
        }
        Ok(out)
    }

    /// Read only the selected roots' files and subtitles, including missing rows
    /// needed for move detection. Full walks use the two unfiltered queries.
    pub async fn local_scan_inventory(
        &self,
        targets: Option<&std::collections::HashSet<String>>,
    ) -> Result<(Vec<LocalFile>, HashMap<String, Vec<LocalSidecar>>)> {
        let Some(targets) = targets else {
            return Ok((
                self.local_inventory().await?,
                self.local_sidecar_inventory().await?,
            ));
        };
        let mut files = Vec::new();
        let mut sidecars = HashMap::new();
        for id in targets {
            files.extend(
                self.query_local(
                    &format!("SELECT {COLS} FROM local_files f WHERE f.library_id = ?1"),
                    (id.as_str(),),
                )
                .await?,
            );
            sidecars.extend(
                self.query_sidecars(
                    "WHERE file_id IN (SELECT file_id FROM local_files WHERE library_id = ?1)",
                    (id.as_str(),),
                )
                .await?,
            );
        }
        Ok((files, sidecars))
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

    /// Live inventory for title details, including shows without a selected episode.
    pub async fn local_title_files(&self, media_id: &str) -> Result<Vec<LocalFile>> {
        if let Some(id) = crate::parse_tmdb_media_id(media_id).and_then(|id| i64::try_from(id).ok())
        {
            self.query_local(&format!("SELECT {COLS} {LIVE} AND f.tmdb_id=?1 AND (f.media_kind='movie')=?2 ORDER BY f.file_id"),
                (id,media_id.starts_with("movie:"))).await
        } else if let Some(id) = media_id.strip_prefix("imdb:").filter(|id| !id.is_empty()) {
            self.query_local(
                &format!("SELECT {COLS} {LIVE} AND f.imdb_id=?1 ORDER BY f.file_id"),
                [id],
            )
            .await
        } else {
            Ok(Vec::new())
        }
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

    pub async fn local_unmatched(
        &self,
        after: &str,
        limit: i64,
        library_id: Option<&str>,
    ) -> Result<Vec<LocalFile>> {
        self.query_local(
            &format!(
                "SELECT {COLS} {LIVE} AND f.match_state = 0 AND f.file_id > ?1 \
                 AND (?2 IS NULL OR f.library_id = ?2) ORDER BY f.file_id LIMIT ?3"
            ),
            params![after, library_id, limit],
        )
        .await
    }

    /// Persist a manual match (or reset back to unmatched when `match_state == 0`)
    /// for a live indexed local file. Returns `Ok(None)` if the file is missing or unknown.
    pub async fn local_set_match(
        &self,
        file_id: &str,
        tmdb_id: Option<i64>,
        imdb_id: Option<&str>,
        work_id: Option<i64>,
        match_state: i64,
    ) -> Result<Option<LocalFile>> {
        let updated = self
            .write_tx("failed to update local file match", async move |conn| {
                let changed = conn
                    .execute(
                        "UPDATE local_files
                         SET tmdb_id = ?2, imdb_id = ?3, work_id = ?4, match_state = ?5
                         WHERE file_id = ?1 AND missing_since IS NULL
                           AND EXISTS (
                             SELECT 1 FROM local_libraries l
                             WHERE l.library_id = local_files.library_id AND l.status = 'online'
                           )",
                        params![file_id, tmdb_id, imdb_id, work_id, match_state],
                    )
                    .await?;
                Ok(changed > 0)
            })
            .await?;
        if !updated {
            return Ok(None);
        }
        self.local_file(file_id).await
    }

    async fn query_local(
        &self,
        sql: &str,
        params: impl crate::sqlite::IntoParams,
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

    /// Matched series/anime rows without an episode unit. No show card can reach
    /// them, so the scanner re-evaluates them instead of skipping them as
    /// unchanged (#142).
    pub async fn local_unitless_episode_matches(&self) -> Result<HashSet<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT f.file_id FROM local_files f
                 WHERE f.media_kind IN ('series','anime') AND f.match_state != 0
                   AND NOT EXISTS (SELECT 1 FROM local_file_units u WHERE u.file_id = f.file_id)",
                (),
            )
            .await?;
        let mut out = HashSet::new();
        while let Some(r) = rows.next().await? {
            out.insert(r.get(0)?);
        }
        Ok(out)
    }

    pub async fn local_units_for_files(
        &self,
        file_ids: &[&str],
    ) -> Result<HashMap<String, Vec<LocalUnit>>> {
        let mut out: HashMap<String, Vec<LocalUnit>> = HashMap::new();
        if file_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.lock_conn().await?;
        for chunk in file_ids.chunks(500) {
            let placeholders: Vec<String> = (1..=chunk.len()).map(|n| format!("?{n}")).collect();
            let sql = format!(
                "SELECT file_id, season, episode, abs_episode FROM local_file_units
                 WHERE file_id IN ({}) ORDER BY file_id, season, episode",
                placeholders.join(",")
            );
            let params: Vec<crate::sqlite::Value> = chunk
                .iter()
                .map(|id| crate::sqlite::Value::Text((*id).to_owned()))
                .collect();
            let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
            while let Some(r) = rows.next().await? {
                let fid: String = r.get(0)?;
                out.entry(fid).or_default().push(LocalUnit {
                    season: r.get(1)?,
                    episode: r.get(2)?,
                    abs_episode: r.get(3)?,
                });
            }
        }
        Ok(out)
    }

    pub async fn local_sidecars(&self, file_id: &str) -> Result<Vec<LocalSidecar>> {
        let mut grouped = self
            .query_sidecars("WHERE file_id = ?1", (file_id,))
            .await?;
        Ok(grouped.remove(file_id).unwrap_or_default())
    }

    pub async fn local_sidecar_inventory(&self) -> Result<HashMap<String, Vec<LocalSidecar>>> {
        self.query_sidecars("", ()).await
    }

    async fn query_sidecars(
        &self,
        filter: &str,
        params: impl crate::sqlite::IntoParams,
    ) -> Result<HashMap<String, Vec<LocalSidecar>>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT file_id, rel_path, format, lang, forced, sdh,
                              is_default, size_bytes, mtime_ns FROM local_sidecars
                              {filter} ORDER BY file_id, rel_path"
        );
        let mut rows = conn.query(&sql, params).await?;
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
        self.write_tx("failed to reconcile local libraries", async move |conn| {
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
            Ok(())
        })
        .await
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
        self.write_tx("failed to mark local library pending", async move |conn| {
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
            conn.execute(sql, params![library_id, root_path, kind]).await?;
            Ok(())
        })
        .await
    }

    /// Mark a library `disabled` while preserving its indexed inventory and
    /// root identity for clean re-enable later.
    pub async fn local_library_set_disabled(
        &self,
        library_id: &str,
        root_path: &str,
        kind: &str,
    ) -> Result<()> {
        self.write_tx("failed to disable local library", async move |conn| {
            conn.execute(
                "INSERT INTO local_libraries
                 (library_id, root_path, kind, root_dev, root_ino, status, last_scan_at, scan_ms, sentinel_stamp)
                 VALUES (?1, ?2, ?3, NULL, NULL, 'disabled', NULL, NULL, NULL)
                 ON CONFLICT(library_id) DO UPDATE SET
                   root_path = excluded.root_path,
                   kind = excluded.kind,
                   status = 'disabled'",
                params![library_id, root_path, kind],
            )
            .await?;
            Ok(())
        })
        .await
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
        self.write_tx("failed to reset local library inventory", async move |conn| {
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
            Ok(())
        })
        .await
    }

    /// Remove a local library row and its child inventory in one transaction.
    /// Watch progress, history, pins, and release facts are intentionally preserved.
    pub async fn local_library_delete(&self, library_id: &str) -> Result<()> {
        self.write_tx("failed to delete local library", async move |conn| {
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
            Ok(())
        })
        .await
    }

    /// The scanner publishes only verified snapshots. Empty/offline roots contribute
    /// a status update and no missing IDs. Facts and inventory commit together.
    pub async fn apply_local_scan(
        &self,
        libraries: &[LocalLibrary],
        updates: &[LocalFileUpdate],
        missing: &[String],
    ) -> Result<()> {
        let fail_after = self.local_scan_fail_limit();
        self.bulk_write_tx(
            "failed to commit local inventory",
            async |conn: &Connection| {
                write_scan(conn, fail_after, libraries, updates, missing).await
            },
        )
        .await
    }
}

const UPSERT_LIBRARY: &str = "INSERT INTO local_libraries
     (library_id,root_path,kind,root_dev,root_ino,status,last_scan_at,scan_ms,sentinel_stamp)
     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
     ON CONFLICT(library_id) DO UPDATE SET root_path=excluded.root_path, kind=excluded.kind,
     root_dev=excluded.root_dev, root_ino=excluded.root_ino, status=excluded.status,
     last_scan_at=excluded.last_scan_at, scan_ms=excluded.scan_ms,
     sentinel_stamp=excluded.sentinel_stamp";
const VACATE_PATH: &str =
    "UPDATE local_files SET rel_path='/' || file_id, missing_since=COALESCE(missing_since,?4)
     WHERE (file_id=?1 AND (library_id!=?2 OR rel_path!=?3))
        OR (library_id=?2 AND rel_path=?3 AND file_id!=?1)";
const UPSERT_FILE: &str = "INSERT INTO local_files
    (file_id, uid, library_id, rel_path, dev, ino, size_bytes, mtime_ns, os_hash, probed_fp,
    media_kind, title, year, tmdb_id, imdb_id, work_id, match_state, missing_since, indexed_at, certification)
    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,NULL,?18,?19)
     ON CONFLICT(file_id) DO UPDATE SET library_id=excluded.library_id, rel_path=excluded.rel_path,
     dev=excluded.dev, ino=excluded.ino, size_bytes=excluded.size_bytes, mtime_ns=excluded.mtime_ns,
     os_hash=excluded.os_hash, probed_fp=excluded.probed_fp, media_kind=excluded.media_kind, title=excluded.title,
     year=excluded.year, certification=excluded.certification,
     tmdb_id=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.tmdb_id ELSE excluded.tmdb_id END,
     imdb_id=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.imdb_id ELSE excluded.imdb_id END,
     work_id=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.work_id ELSE excluded.work_id END,
     match_state=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.match_state ELSE excluded.match_state END,
     missing_since=NULL, indexed_at=excluded.indexed_at";
const DELETE_FILE_UNITS: &str = "DELETE FROM local_file_units WHERE file_id=?1";
const INSERT_FILE_UNIT: &str = "INSERT INTO local_file_units VALUES (?1,?2,?3,?4)";
const DELETE_FILE_SIDECARS: &str = "DELETE FROM local_sidecars WHERE file_id=?1";
const INSERT_FILE_SIDECAR: &str = "INSERT INTO local_sidecars VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)";
/// Ids per `IN (...)` statement when marking files missing.
const MISSING_CHUNK: usize = 500;

async fn write_scan(
    conn: &Connection,
    fail_after: usize,
    libraries: &[LocalLibrary],
    updates: &[LocalFileUpdate],
    missing: &[String],
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    for l in libraries {
        conn.prepare_cached(UPSERT_LIBRARY)
            .await?
            .execute(params![
                l.library_id.as_str(),
                l.root_path.as_str(),
                l.kind.as_str(),
                l.root.map(|r| r.0),
                l.root.map(|r| r.1),
                l.status.as_str(),
                l.last_scan_at.as_deref(),
                l.scan_ms,
                l.sentinel_stamp.as_deref(),
            ])
            .await?;
    }
    for chunk in missing.chunks(MISSING_CHUNK) {
        let list: Vec<String> = (0..chunk.len()).map(|n| format!("?{}", n + 2)).collect();
        let sql = format!(
            "UPDATE local_files SET missing_since=COALESCE(missing_since,?1) WHERE file_id IN ({})",
            list.join(",")
        );
        let mut values: Vec<crate::sqlite::Value> = Vec::with_capacity(chunk.len() + 1);
        values.push(crate::sqlite::Value::Text(now.clone()));
        values.extend(
            chunk
                .iter()
                .map(|id| crate::sqlite::Value::Text(id.clone())),
        );
        conn.prepare_cached(&sql).await?.execute(values).await?;
    }

    let mut vacate_path = InventoryWrite::new(conn, VACATE_PATH);
    let mut upsert_file = InventoryWrite::new(conn, UPSERT_FILE);
    let mut delete_file_units = InventoryWrite::new(conn, DELETE_FILE_UNITS);
    let mut insert_file_unit = InventoryWrite::new(conn, INSERT_FILE_UNIT);
    let mut delete_file_sidecars = InventoryWrite::new(conn, DELETE_FILE_SIDECARS);
    let mut insert_file_sidecar = InventoryWrite::new(conn, INSERT_FILE_SIDECAR);
    let mut facts_stmt = facts_upsert(conn);

    // Vacate paths before filling them, including both sides of filename swaps.
    for update in updates {
        let f = &update.file;
        vacate_path
            .execute((
                f.file_id.as_str(),
                f.library_id.as_str(),
                f.rel_path.as_str(),
                now.as_str(),
            ))
            .await?;
    }
    for (written, update) in updates.iter().enumerate() {
        check_failpoint(fail_after, written)?;
        let f = &update.file;
        let r = f.revision;
        upsert_file
            .execute(params![
                f.file_id.as_str(),
                f.uid.as_str(),
                f.library_id.as_str(),
                f.rel_path.as_str(),
                r.dev,
                r.ino,
                r.size_bytes,
                r.mtime_ns,
                f.os_hash.as_deref(),
                f.probed_fp,
                f.media_kind.as_str(),
                f.title.as_str(),
                f.year,
                f.tmdb_id,
                f.imdb_id.as_deref(),
                f.work_id,
                f.match_state,
                now.as_str(),
                f.certification.as_deref()
            ])
            .await?;
        delete_file_units.execute((f.file_id.as_str(),)).await?;
        for u in &update.units {
            insert_file_unit
                .execute((f.file_id.as_str(), u.season, u.episode, u.abs_episode))
                .await?;
        }
        delete_file_sidecars.execute((f.file_id.as_str(),)).await?;
        for s in &update.sidecars {
            insert_file_sidecar
                .execute(params![
                    f.file_id.as_str(),
                    s.rel_path.as_str(),
                    s.format.as_str(),
                    s.lang.as_deref(),
                    i64::from(s.forced),
                    i64::from(s.sdh),
                    i64::from(s.is_default),
                    s.size_bytes,
                    s.mtime_ns
                ])
                .await?;
        }
        if let Some(facts) = &update.facts {
            let _ = write_facts(&mut facts_stmt, facts).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDb(std::path::PathBuf);

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn test_db(name: &str) -> (VelvetDb, TempDb) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("velvet-db-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = VelvetDb::open(dir.join("velvet.db")).await.unwrap();
        (db, TempDb(dir))
    }

    fn library() -> LocalLibrary {
        LocalLibrary {
            library_id: "lib".into(),
            root_path: "/media".into(),
            kind: "series".into(),
            root: Some((1, 1)),
            sentinel_stamp: None,
            status: "online".into(),
            last_scan_at: None,
            scan_ms: None,
        }
    }

    fn file(n: i64, label: &str, sidecars: &[&str]) -> LocalFileUpdate {
        LocalFileUpdate {
            file: LocalFile {
                file_id: format!("f{n:03}"),
                uid: format!("loc:{n:03}"),
                library_id: "lib".into(),
                rel_path: format!("Show/{label}.S01E{n:02}.mkv"),
                revision: FileRevision {
                    dev: 1,
                    ino: n + 10,
                    size_bytes: 1 << 20,
                    mtime_ns: 7,
                },
                os_hash: Some(format!("{label}{n:012}")),
                probed_fp: 1,
                media_kind: "series".into(),
                title: label.into(),
                year: None,
                tmdb_id: Some(5),
                imdb_id: None,
                work_id: None,
                match_state: 1,
                missing_since: None,
                certification: None,
            },
            units: vec![LocalUnit {
                season: 1,
                episode: n,
                abs_episode: None,
            }],
            sidecars: sidecars
                .iter()
                .map(|p| LocalSidecar {
                    rel_path: (*p).into(),
                    format: "srt".into(),
                    lang: None,
                    forced: false,
                    sdh: false,
                    is_default: false,
                    size_bytes: 1,
                    mtime_ns: 1,
                })
                .collect(),
            facts: None,
        }
    }

    async fn snapshot(
        db: &VelvetDb,
    ) -> Vec<(String, String, Option<String>, Option<String>, usize)> {
        let sidecars = db.local_sidecar_inventory().await.unwrap();
        let mut out: Vec<_> = db
            .local_inventory()
            .await
            .unwrap()
            .into_iter()
            .map(|f| {
                let n = sidecars.get(&f.file_id).map_or(0, Vec::len);
                (f.file_id, f.rel_path, f.os_hash, f.missing_since, n)
            })
            .collect();
        out.sort();
        out
    }

    #[tokio::test]
    async fn parental_evidence_uses_only_live_matching_files_and_units() -> Result<()> {
        let (db, _dir) = test_db("local-parental").await;
        let mut update = file(1, "Show", &[]);
        update.file.certification = Some("TV-Y7".into());
        update.file.imdb_id = Some("tt500".into());
        update.file.work_id = Some(123);
        db.apply_local_scan(&[library()], &[update], &[]).await?;
        assert_eq!(
            db.local_inventory().await?[0].certification.as_deref(),
            Some("TV-Y7")
        );
        assert_eq!(
            db.local_backing_for_media_or_work("local:f001", None)
                .await?,
            (vec!["lib".to_owned()], Some("TV-Y7".into()))
        );
        let mut ids = vec![
            ("movie:5", None),
            ("series:5:1:2", None),
            ("series:5:1:1", None),
            ("anime:5", None),
            ("imdb:tt500", None),
            ("local:f001", None),
            ("local:001", None),
            ("local:loc:001", None),
            ("work:123", None),
            ("unknown", Some(123)),
        ];
        ids.extend([("series:5", None); 105]);
        let evidence = db.resolve_titles_parental_evidence_batch(&ids).await?;
        assert_eq!(evidence.len(), ids.len());
        for item in &evidence[..2] {
            assert_eq!(*item, crate::TitleParentalEvidence::default());
        }
        for item in &evidence[2..] {
            assert_eq!(item.local_libraries, ["lib"]);
            assert_eq!(item.certification.as_deref(), Some("TV-Y7"));
        }
        db.apply_local_scan(&[library()], &[], &["f001".into()])
            .await?;
        assert!(
            db.resolve_title_parental_evidence("series:5", None)
                .await?
                .local_libraries
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn local_scan_inventory_limits_files_and_sidecars_to_selected_roots() {
        let (db, _dir) = test_db("local-scope").await;
        let mut other = library();
        other.library_id = "other".into();
        let mut unrelated = file(2, "Other", &["other.srt"]);
        unrelated.file.library_id.clone_from(&other.library_id);
        db.apply_local_scan(
            &[library(), other],
            &[file(1, "Here", &["z.srt", "a.srt"]), unrelated],
            &[],
        )
        .await
        .unwrap();
        let targets = std::collections::HashSet::from(["lib".to_owned()]);
        let (files, subs) = db.local_scan_inventory(Some(&targets)).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_id, "f001");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs["f001"][0].rel_path, "a.srt");
        let (all, all_subs) = db.local_scan_inventory(None).await.unwrap();
        assert_eq!((all.len(), all_subs.len()), (2, 2));
    }

    #[tokio::test]
    async fn local_scan_rolls_back_and_replaces_children() {
        let (db, _dir) = test_db("local-scan").await;
        let seed: Vec<_> = (1..=40).map(|n| file(n, "Old", &["Show/a.srt"])).collect();
        db.apply_local_scan(&[library()], &seed, &[]).await.unwrap();
        let before = snapshot(&db).await;

        let next: Vec<_> = (20..=60).map(|n| file(n, "New", &[])).collect();
        let missing: Vec<String> = (1..=5).map(|n| format!("f{n:03}")).collect();
        for fail_after in [0, 1, 32] {
            db.set_local_scan_failpoint(Some(fail_after));
            assert!(
                db.apply_local_scan(&[library()], &next, &missing)
                    .await
                    .is_err()
            );
            db.set_local_scan_failpoint(None);
            assert_eq!(snapshot(&db).await, before);
        }

        db.apply_local_scan(&[library()], &next, &missing)
            .await
            .unwrap();
        let after = snapshot(&db).await;
        assert_eq!(after.iter().filter(|f| f.3.is_none()).count(), 55);
        let renamed = after.iter().find(|f| f.0 == "f020").unwrap();
        assert_eq!(renamed.1, "Show/New.S01E20.mkv");
        assert_eq!(renamed.4, 0, "sidecars replaced");
        assert_eq!(db.local_units("f020").await.unwrap().len(), 1);

        // A scan with no new or changed files must still record removals.
        db.apply_local_scan(&[library()], &[], &["f060".into()])
            .await
            .unwrap();
        let final_rows = snapshot(&db).await;
        assert!(final_rows.iter().any(|f| f.0 == "f060" && f.3.is_some()));
    }
}
