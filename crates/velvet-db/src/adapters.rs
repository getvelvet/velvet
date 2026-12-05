//! Persisted inventory, variant locators, canonical identity mapping, and sync
//! scopes for Jellyfin, Plex, and WebDAV media-server adapters.
//!
//! Complete syncs publish atomically into Turso; failed or partial syncs leave
//! the previously published view untouched.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde::Serialize;
use turso::{Connection, Row, params};

use crate::{ReleaseFactsRow, VelvetDb, commit_or_rollback, releases::write_facts};

pub fn normalize_title(title: &str) -> String {
    crate::works::normalize_title(title)
}

pub(crate) async fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS adapter_scopes (
            adapter_id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            server_id TEXT,
            server_name TEXT,
            server_version TEXT,
            status TEXT NOT NULL,
            last_sync_at TEXT,
            sync_ms INTEGER,
            item_count INTEGER NOT NULL DEFAULT 0,
            matched_count INTEGER NOT NULL DEFAULT 0,
            unmatched_count INTEGER NOT NULL DEFAULT 0,
            libraries_json TEXT NOT NULL DEFAULT '[]',
            last_error TEXT,
            scope_key TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS adapter_items (
            item_uid TEXT PRIMARY KEY,
            adapter_id TEXT NOT NULL,
            upstream_id TEXT NOT NULL,
            parent_upstream_id TEXT,
            media_kind TEXT NOT NULL,
            title TEXT NOT NULL,
            norm_title TEXT NOT NULL,
            year INTEGER,
            overview TEXT NOT NULL,
            genres_json TEXT NOT NULL,
            runtime_mins INTEGER,
            tmdb_id INTEGER,
            imdb_id TEXT,
            tvdb_id INTEGER,
            work_id INTEGER,
            match_state INTEGER NOT NULL,
            poster_path TEXT,
            backdrop_path TEXT,
            landscape_path TEXT,
            clearlogo_path TEXT,
            poster_has_title INTEGER NOT NULL DEFAULT 1,
            art_tag TEXT,
            date_added TEXT,
            missing_since TEXT,
            indexed_at TEXT NOT NULL,
            UNIQUE(adapter_id, upstream_id)
        );
        CREATE INDEX IF NOT EXISTS adapter_items_adapter ON adapter_items(adapter_id);
        CREATE INDEX IF NOT EXISTS adapter_items_work ON adapter_items(work_id);
        CREATE INDEX IF NOT EXISTS adapter_items_tmdb ON adapter_items(tmdb_id);
        CREATE INDEX IF NOT EXISTS adapter_items_imdb ON adapter_items(imdb_id);
        CREATE INDEX IF NOT EXISTS adapter_items_tvdb ON adapter_items(tvdb_id);
        CREATE INDEX IF NOT EXISTS adapter_items_norm_title ON adapter_items(norm_title);

        CREATE TABLE IF NOT EXISTS adapter_variants (
            variant_uid TEXT PRIMARY KEY,
            item_uid TEXT NOT NULL REFERENCES adapter_items(item_uid) ON DELETE CASCADE,
            adapter_id TEXT NOT NULL,
            locator_kind TEXT NOT NULL,
            locator_value TEXT NOT NULL,
            filename TEXT NOT NULL,
            container TEXT,
            size_bytes INTEGER NOT NULL,
            duration_ms INTEGER,
            bitrate_bps INTEGER,
            revision TEXT NOT NULL,
            facts_hash TEXT NOT NULL,
            missing_since TEXT,
            indexed_at TEXT NOT NULL,
            UNIQUE(adapter_id, locator_kind, locator_value)
        );
        CREATE INDEX IF NOT EXISTS adapter_variants_item ON adapter_variants(item_uid);
        CREATE INDEX IF NOT EXISTS adapter_variants_adapter ON adapter_variants(adapter_id);

        CREATE TABLE IF NOT EXISTS adapter_item_units (
            item_uid TEXT NOT NULL REFERENCES adapter_items(item_uid) ON DELETE CASCADE,
            season INTEGER NOT NULL,
            episode INTEGER NOT NULL,
            abs_episode INTEGER,
            PRIMARY KEY(item_uid, season, episode)
        );
        CREATE INDEX IF NOT EXISTS adapter_units_episode ON adapter_item_units(season, episode);
        CREATE INDEX IF NOT EXISTS adapter_units_abs ON adapter_item_units(abs_episode);

        CREATE TABLE IF NOT EXISTS adapter_sidecars (
            variant_uid TEXT NOT NULL REFERENCES adapter_variants(variant_uid) ON DELETE CASCADE,
            idx INTEGER NOT NULL,
            locator_value TEXT NOT NULL,
            format TEXT NOT NULL,
            lang TEXT,
            forced INTEGER NOT NULL,
            sdh INTEGER NOT NULL,
            is_default INTEGER NOT NULL,
            revision TEXT NOT NULL,
            PRIMARY KEY(variant_uid, idx)
        );",
    )
    .await?;
    let _ = conn
        .execute(
            "ALTER TABLE adapter_scopes ADD COLUMN scope_key TEXT NOT NULL DEFAULT ''",
            (),
        )
        .await;
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
pub struct AdapterScope {
    pub adapter_id: String,
    pub kind: String,
    pub server_id: Option<String>,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub status: String,
    pub last_sync_at: Option<String>,
    pub sync_ms: Option<i64>,
    pub item_count: i64,
    pub matched_count: i64,
    pub unmatched_count: i64,
    pub libraries: Vec<String>,
    pub last_error: Option<String>,
    pub scope_key: String,
}

#[derive(Clone, Debug)]
pub struct AdapterItem {
    pub item_uid: String,
    pub adapter_id: String,
    pub upstream_id: String,
    pub parent_upstream_id: Option<String>,
    pub media_kind: String,
    pub title: String,
    pub norm_title: String,
    pub year: Option<i64>,
    pub overview: String,
    pub genres: Vec<String>,
    pub runtime_mins: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i64>,
    pub work_id: Option<i64>,
    pub match_state: i64,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub landscape_path: Option<String>,
    pub clearlogo_path: Option<String>,
    pub poster_has_title: bool,
    pub art_tag: Option<String>,
    pub date_added: Option<String>,
    pub missing_since: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AdapterVariant {
    pub variant_uid: String,
    pub item_uid: String,
    pub adapter_id: String,
    pub locator_kind: String,
    pub locator_value: String,
    pub filename: String,
    pub container: Option<String>,
    pub size_bytes: i64,
    pub duration_ms: Option<i64>,
    pub bitrate_bps: Option<i64>,
    pub revision: String,
    pub facts_hash: String,
    pub missing_since: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AdapterUnit {
    pub season: i64,
    pub episode: i64,
    pub abs_episode: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdapterSidecar {
    pub idx: i64,
    pub locator_value: String,
    pub format: String,
    pub lang: Option<String>,
    pub forced: bool,
    pub sdh: bool,
    pub is_default: bool,
    pub revision: String,
}

#[derive(Clone, Debug)]
pub struct AdapterVariantUpdate {
    pub variant: AdapterVariant,
    pub sidecars: Vec<AdapterSidecar>,
    pub facts: Option<ReleaseFactsRow>,
}

#[derive(Clone, Debug)]
pub struct AdapterItemUpdate {
    pub item: AdapterItem,
    pub units: Vec<AdapterUnit>,
    pub variants: Vec<AdapterVariantUpdate>,
}

#[derive(Clone, Debug)]
pub struct AdapterCandidateRow {
    pub item: AdapterItem,
    pub variant: AdapterVariant,
}

#[derive(Clone, Debug)]
pub struct AdapterScrobbleTarget {
    pub adapter_id: String,
    pub item_uid: String,
    pub upstream_id: String,
    pub media_kind: String,
}

#[derive(Default)]
pub struct AdapterLookup<'a> {
    pub media_kind: &'a str,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<&'a str>,
    pub work_id: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub abs_episode: Option<i64>,
}

const ITEM_COLS: &str = "i.item_uid, i.adapter_id, i.upstream_id, i.parent_upstream_id,
    i.media_kind, i.title, i.norm_title, i.year, i.overview, i.genres_json, i.runtime_mins,
    i.tmdb_id, i.imdb_id, i.tvdb_id, i.work_id, i.match_state, i.poster_path, i.backdrop_path,
    i.landscape_path, i.clearlogo_path, i.poster_has_title, i.art_tag, i.date_added, i.missing_since";

const VARIANT_COLS: &str = "v.variant_uid, v.item_uid, v.adapter_id, v.locator_kind,
    v.locator_value, v.filename, v.container, v.size_bytes, v.duration_ms, v.bitrate_bps,
    v.revision, v.facts_hash, v.missing_since";

fn parse_item_row(r: &Row, offset: usize) -> Result<AdapterItem> {
    let genres_json: String = r.get(offset + 9)?;
    let genres: Vec<String> = serde_json::from_str(&genres_json).unwrap_or_default();
    Ok(AdapterItem {
        item_uid: r.get(offset)?,
        adapter_id: r.get(offset + 1)?,
        upstream_id: r.get(offset + 2)?,
        parent_upstream_id: r.get(offset + 3)?,
        media_kind: r.get(offset + 4)?,
        title: r.get(offset + 5)?,
        norm_title: r.get(offset + 6)?,
        year: r.get(offset + 7)?,
        overview: r.get(offset + 8)?,
        genres,
        runtime_mins: r.get(offset + 10)?,
        tmdb_id: r.get(offset + 11)?,
        imdb_id: r.get(offset + 12)?,
        tvdb_id: r.get(offset + 13)?,
        work_id: r.get(offset + 14)?,
        match_state: r.get(offset + 15)?,
        poster_path: r.get(offset + 16)?,
        backdrop_path: r.get(offset + 17)?,
        landscape_path: r.get(offset + 18)?,
        clearlogo_path: r.get(offset + 19)?,
        poster_has_title: r.get::<i64>(offset + 20)? != 0,
        art_tag: r.get(offset + 21)?,
        date_added: r.get(offset + 22)?,
        missing_since: r.get(offset + 23)?,
    })
}

fn parse_variant_row(r: &Row, offset: usize) -> Result<AdapterVariant> {
    Ok(AdapterVariant {
        variant_uid: r.get(offset)?,
        item_uid: r.get(offset + 1)?,
        adapter_id: r.get(offset + 2)?,
        locator_kind: r.get(offset + 3)?,
        locator_value: r.get(offset + 4)?,
        filename: r.get(offset + 5)?,
        container: r.get(offset + 6)?,
        size_bytes: r.get(offset + 7)?,
        duration_ms: r.get(offset + 8)?,
        bitrate_bps: r.get(offset + 9)?,
        revision: r.get(offset + 10)?,
        facts_hash: r.get(offset + 11)?,
        missing_since: r.get(offset + 12)?,
    })
}

impl VelvetDb {
    pub async fn adapter_scopes(&self) -> Result<Vec<AdapterScope>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT adapter_id, kind, server_id, server_name, server_version, status,
                        last_sync_at, sync_ms, item_count, matched_count, unmatched_count,
                        libraries_json, last_error, scope_key
                 FROM adapter_scopes ORDER BY adapter_id",
                (),
            )
            .await?;
        let mut scopes = Vec::new();
        while let Some(r) = rows.next().await? {
            let libs_json: String = r.get(11)?;
            let libraries: Vec<String> = serde_json::from_str(&libs_json).unwrap_or_default();
            scopes.push(AdapterScope {
                adapter_id: r.get(0)?,
                kind: r.get(1)?,
                server_id: r.get(2)?,
                server_name: r.get(3)?,
                server_version: r.get(4)?,
                status: r.get(5)?,
                last_sync_at: r.get(6)?,
                sync_ms: r.get(7)?,
                item_count: r.get(8)?,
                matched_count: r.get(9)?,
                unmatched_count: r.get(10)?,
                libraries,
                last_error: r.get(12)?,
                scope_key: r.get::<String>(13).unwrap_or_default(),
            });
        }
        Ok(scopes)
    }

    pub async fn adapter_scope(&self, adapter_id: &str) -> Result<Option<AdapterScope>> {
        Ok(self
            .adapter_scopes()
            .await?
            .into_iter()
            .find(|s| s.adapter_id == adapter_id))
    }

    /// Map existing `(locator_kind, locator_value) -> revision` for delta skipping.
    pub async fn adapter_variant_revisions(
        &self,
        adapter_id: &str,
    ) -> Result<HashMap<(String, String), String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT locator_kind, locator_value, revision
                 FROM adapter_variants
                 WHERE adapter_id = ?1 AND missing_since IS NULL",
                (adapter_id,),
            )
            .await?;
        let mut out = HashMap::new();
        while let Some(r) = rows.next().await? {
            out.insert((r.get(0)?, r.get(1)?), r.get(2)?);
        }
        Ok(out)
    }

    /// Atomically publish a complete adapter sync snapshot.
    ///
    /// When `complete` is `true`, items/variants not present in `seen_item_uids` /
    /// `seen_variant_uids` for this `adapter_id` are marked missing. When `false`
    /// (delta or capped), existing rows stay visible.
    pub async fn publish_adapter_sync(
        &self,
        scope: &AdapterScope,
        updates: &[AdapterItemUpdate],
        seen_item_uids: &HashSet<String>,
        seen_variant_uids: &HashSet<String>,
        complete: bool,
    ) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let write = write_adapter_sync(
            &conn,
            scope,
            updates,
            seen_item_uids,
            seen_variant_uids,
            complete,
        )
        .await;
        if write.is_err() {
            let _ = conn.execute("ROLLBACK", ()).await;
            return write;
        }
        commit_or_rollback(&conn, "failed to commit adapter sync").await
    }

    /// Record a failed sync attempt on `adapter_scopes` without touching any
    /// previously published items or variants.
    pub async fn record_adapter_sync_error(
        &self,
        adapter_id: &str,
        kind: &str,
        error: &str,
    ) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute(
            "INSERT INTO adapter_scopes (adapter_id, kind, status, last_error)
             VALUES (?1, ?2, 'error', ?3)
             ON CONFLICT(adapter_id) DO UPDATE SET status = 'error', last_error = excluded.last_error",
            params![adapter_id, kind, error],
        )
        .await?;
        Ok(())
    }

    /// Delete all inventory rows for an adapter (e.g. on `adapter remove`).
    /// Never touches Velvet watch history or canonical works.
    pub async fn delete_adapter_inventory(&self, adapter_id: &str) -> Result<()> {
        let conn = self.lock_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let res: Result<()> = async {
            conn.execute(
                "DELETE FROM adapter_sidecars WHERE variant_uid IN (
                    SELECT variant_uid FROM adapter_variants WHERE adapter_id = ?1
                )",
                (adapter_id,),
            )
            .await?;
            conn.execute(
                "DELETE FROM adapter_variants WHERE adapter_id = ?1",
                (adapter_id,),
            )
            .await?;
            conn.execute(
                "DELETE FROM adapter_item_units WHERE item_uid IN (
                    SELECT item_uid FROM adapter_items WHERE adapter_id = ?1
                )",
                (adapter_id,),
            )
            .await?;
            conn.execute(
                "DELETE FROM adapter_items WHERE adapter_id = ?1",
                (adapter_id,),
            )
            .await?;
            conn.execute(
                "DELETE FROM adapter_scopes WHERE adapter_id = ?1",
                (adapter_id,),
            )
            .await?;
            Ok(())
        }
        .await;
        if res.is_err() {
            let _ = conn.execute("ROLLBACK", ()).await;
            return res;
        }
        commit_or_rollback(&conn, "failed to delete adapter inventory").await
    }

    pub async fn adapter_lookup(
        &self,
        lookup: AdapterLookup<'_>,
    ) -> Result<Vec<AdapterCandidateRow>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}, {VARIANT_COLS}
             FROM adapter_items i
             JOIN adapter_variants v ON v.item_uid = i.item_uid
             WHERE i.missing_since IS NULL AND v.missing_since IS NULL
               AND i.match_state != 0
               AND ((i.work_id = ?1) OR (i.tmdb_id = ?2) OR (i.imdb_id = ?3))
               AND (i.media_kind = ?4 OR (i.media_kind IN ('series','anime') AND ?4 IN ('series','anime')))
               AND ((?5 IS NULL AND ?6 IS NULL AND i.media_kind = 'movie')
                    OR EXISTS (SELECT 1 FROM adapter_item_units u WHERE u.item_uid = i.item_uid
                       AND ((u.season = ?5 AND u.episode = ?6) OR u.abs_episode = ?7)))
             ORDER BY v.variant_uid"
        );
        let mut rows = conn
            .query(
                &sql,
                params![
                    lookup.work_id,
                    lookup.tmdb_id,
                    lookup.imdb_id,
                    lookup.media_kind,
                    lookup.season,
                    lookup.episode,
                    lookup.abs_episode
                ],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let item = parse_item_row(&r, 0)?;
            let variant = parse_variant_row(&r, 24)?;
            out.push(AdapterCandidateRow { item, variant });
        }
        Ok(out)
    }

    pub async fn adapter_candidates_for_item(
        &self,
        item_uid: &str,
    ) -> Result<Vec<AdapterCandidateRow>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}, {VARIANT_COLS}
             FROM adapter_items i
             JOIN adapter_variants v ON v.item_uid = i.item_uid
             WHERE i.item_uid = ?1 AND i.missing_since IS NULL AND v.missing_since IS NULL
             ORDER BY v.variant_uid"
        );
        let mut rows = conn.query(&sql, (item_uid,)).await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let item = parse_item_row(&r, 0)?;
            let variant = parse_variant_row(&r, 24)?;
            out.push(AdapterCandidateRow { item, variant });
        }
        Ok(out)
    }

    pub async fn adapter_variant(
        &self,
        variant_uid: &str,
    ) -> Result<Option<AdapterCandidateRow>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}, {VARIANT_COLS}
             FROM adapter_items i
             JOIN adapter_variants v ON v.item_uid = i.item_uid
             WHERE v.variant_uid = ?1 AND i.missing_since IS NULL AND v.missing_since IS NULL
             LIMIT 1"
        );
        let mut rows = conn.query(&sql, (variant_uid,)).await?;
        if let Some(r) = rows.next().await? {
            return Ok(Some(AdapterCandidateRow {
                item: parse_item_row(&r, 0)?,
                variant: parse_variant_row(&r, 24)?,
            }));
        }
        Ok(None)
    }

    pub async fn adapter_item(&self, item_uid: &str) -> Result<Option<AdapterItem>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS} FROM adapter_items i
             WHERE i.item_uid = ?1 AND i.missing_since IS NULL LIMIT 1"
        );
        let mut rows = conn.query(&sql, (item_uid,)).await?;
        if let Some(r) = rows.next().await? {
            return Ok(Some(parse_item_row(&r, 0)?));
        }
        Ok(None)
    }

    pub async fn adapter_sidecars(&self, variant_uid: &str) -> Result<Vec<AdapterSidecar>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT idx, locator_value, format, lang, forced, sdh, is_default, revision
                 FROM adapter_sidecars WHERE variant_uid = ?1 ORDER BY idx",
                (variant_uid,),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            out.push(AdapterSidecar {
                idx: r.get(0)?,
                locator_value: r.get(1)?,
                format: r.get(2)?,
                lang: r.get(3)?,
                forced: r.get::<i64>(4)? != 0,
                sdh: r.get::<i64>(5)? != 0,
                is_default: r.get::<i64>(6)? != 0,
                revision: r.get(7)?,
            });
        }
        Ok(out)
    }

    pub async fn adapter_search(
        &self,
        query: &str,
        media_kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<AdapterItem>> {
        let norm = crate::works::normalize_title(query);
        if norm.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = format!("%{norm}%");
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}
             FROM adapter_items i
             WHERE i.missing_since IS NULL
               AND i.norm_title LIKE ?1
               AND (?2 IS NULL OR i.media_kind = ?2)
             ORDER BY CASE WHEN i.norm_title = ?3 THEN 0 ELSE 1 END,
                      COALESCE(i.date_added, i.indexed_at) DESC,
                      i.item_uid ASC
             LIMIT ?4"
        );
        let mut rows = conn
            .query(&sql, params![pattern, media_kind, norm, limit as i64])
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            out.push(parse_item_row(&r, 0)?);
        }
        Ok(out)
    }

    pub async fn adapter_feed(
        &self,
        media_kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<AdapterItem>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}
             FROM adapter_items i
             WHERE i.missing_since IS NULL
               AND (?1 IS NULL OR i.media_kind = ?1)
             ORDER BY COALESCE(i.date_added, i.indexed_at) DESC, i.item_uid ASC
             LIMIT ?2 OFFSET ?3"
        );
        let mut rows = conn
            .query(&sql, params![media_kind, limit as i64, offset as i64])
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            out.push(parse_item_row(&r, 0)?);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn adapter_scrobble_targets(
        &self,
        item_uid: Option<&str>,
        work_id: Option<i64>,
        tmdb_id: Option<i64>,
        imdb_id: Option<&str>,
        media_kind: &str,
        season: Option<i64>,
        episode: Option<i64>,
    ) -> Result<Vec<AdapterScrobbleTarget>> {
        let conn = self.lock_conn().await?;
        let mut rows = if let Some(uid) = item_uid {
            conn.query(
                "SELECT adapter_id, item_uid, upstream_id, media_kind
                 FROM adapter_items
                 WHERE item_uid = ?1 AND missing_since IS NULL",
                (uid,),
            )
            .await?
        } else {
            conn.query(
                "SELECT i.adapter_id, i.item_uid, i.upstream_id, i.media_kind
                 FROM adapter_items i
                 WHERE i.missing_since IS NULL
                   AND i.match_state != 0
                   AND ((i.work_id = ?1) OR (i.tmdb_id = ?2) OR (i.imdb_id = ?3))
                   AND (i.media_kind = ?4 OR (i.media_kind IN ('series','anime') AND ?4 IN ('series','anime')))
                   AND ((?5 IS NULL AND ?6 IS NULL AND i.media_kind = 'movie')
                        OR EXISTS (SELECT 1 FROM adapter_item_units u WHERE u.item_uid = i.item_uid
                           AND u.season = ?5 AND u.episode = ?6))
                 ORDER BY i.adapter_id, i.item_uid",
                params![work_id, tmdb_id, imdb_id, media_kind, season, episode],
            )
            .await?
        };
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            out.push(AdapterScrobbleTarget {
                adapter_id: r.get(0)?,
                item_uid: r.get(1)?,
                upstream_id: r.get(2)?,
                media_kind: r.get(3)?,
            });
        }
        Ok(out)
    }

    /// Delete inventory for any persisted adapter scope that is no longer present in
    /// `expected_scopes` or whose persisted `scope_key` differs from the active config.
    pub async fn prune_adapter_scopes_not_matching(
        &self,
        expected_scopes: &HashMap<String, String>,
    ) -> Result<Vec<String>> {
        let scopes = self.adapter_scopes().await?;
        let mut stale = Vec::new();
        for scope in scopes {
            let matches = expected_scopes
                .get(&scope.adapter_id)
                .is_some_and(|expected| scope.scope_key.is_empty() || scope.scope_key == *expected);
            if !matches {
                stale.push(scope.adapter_id);
            }
        }
        for id in &stale {
            self.delete_adapter_inventory(id).await?;
        }
        Ok(stale)
    }

    /// Look up one live indexed adapter item by canonical `(media_kind, tmdb_id)` across
    /// the given enabled adapter IDs (used for adapter-only detail pages without TMDb).
    pub async fn adapter_item_by_canonical(
        &self,
        media_kind: &str,
        tmdb_id: i64,
        enabled_adapters: &[String],
    ) -> Result<Option<AdapterItem>> {
        if enabled_adapters.is_empty() {
            return Ok(None);
        }
        let allowed: HashSet<&str> = enabled_adapters.iter().map(String::as_str).collect();
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}
             FROM adapter_items i
             WHERE i.tmdb_id = ?1 AND i.missing_since IS NULL
             ORDER BY CASE WHEN i.media_kind = ?2 THEN 0 ELSE 1 END,
                      i.poster_path IS NULL, i.indexed_at DESC
             LIMIT 16"
        );
        let mut rows = conn.query(&sql, params![tmdb_id, media_kind]).await?;
        while let Some(r) = rows.next().await? {
            let item = parse_item_row(&r, 0)?;
            if allowed.contains(item.adapter_id.as_str()) {
                return Ok(Some(item));
            }
        }
        Ok(None)
    }

    /// List live indexed episode units for a show `tmdb_id` across enabled adapters
    /// (used for TMDb-free series and season detail fallback).
    pub async fn adapter_series_units_by_tmdb(
        &self,
        tmdb_id: i64,
        enabled_adapters: &[String],
    ) -> Result<Vec<(AdapterItem, AdapterUnit)>> {
        if enabled_adapters.is_empty() {
            return Ok(Vec::new());
        }
        let allowed: HashSet<&str> = enabled_adapters.iter().map(String::as_str).collect();
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}, u.season, u.episode, u.abs_episode
             FROM adapter_items i
             JOIN adapter_item_units u ON u.item_uid = i.item_uid
             WHERE i.tmdb_id = ?1 AND i.missing_since IS NULL
             ORDER BY u.season ASC, u.episode ASC, i.indexed_at DESC"
        );
        let mut rows = conn.query(&sql, (tmdb_id,)).await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let item = parse_item_row(&r, 0)?;
            if !allowed.contains(item.adapter_id.as_str()) {
                continue;
            }
            let unit = AdapterUnit {
                season: r.get(24)?,
                episode: r.get(25)?,
                abs_episode: r.get(26)?,
            };
            out.push((item, unit));
        }
        Ok(out)
    }
}

async fn write_adapter_sync(
    conn: &Connection,
    scope: &AdapterScope,
    updates: &[AdapterItemUpdate],
    seen_item_uids: &HashSet<String>,
    seen_variant_uids: &HashSet<String>,
    complete: bool,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    let libs_json = serde_json::to_string(&scope.libraries).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO adapter_scopes
         (adapter_id, kind, server_id, server_name, server_version, status,
          last_sync_at, sync_ms, item_count, matched_count, unmatched_count,
          libraries_json, last_error, scope_key)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
         ON CONFLICT(adapter_id) DO UPDATE SET
           kind=excluded.kind,
           server_id=excluded.server_id,
           server_name=excluded.server_name,
           server_version=excluded.server_version,
           status=excluded.status,
           last_sync_at=excluded.last_sync_at,
           sync_ms=excluded.sync_ms,
           item_count=excluded.item_count,
           matched_count=excluded.matched_count,
           unmatched_count=excluded.unmatched_count,
           libraries_json=excluded.libraries_json,
           last_error=excluded.last_error,
           scope_key=excluded.scope_key",
        params![
            scope.adapter_id.as_str(),
            scope.kind.as_str(),
            scope.server_id.as_deref(),
            scope.server_name.as_deref(),
            scope.server_version.as_deref(),
            scope.status.as_str(),
            scope.last_sync_at.as_deref(),
            scope.sync_ms,
            scope.item_count,
            scope.matched_count,
            scope.unmatched_count,
            libs_json.as_str(),
            scope.last_error.as_deref(),
            scope.scope_key.as_str(),
        ],
    )
    .await?;

    for update in updates {
        let i = &update.item;
        let genres_json = serde_json::to_string(&i.genres).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "INSERT INTO adapter_items
             (item_uid, adapter_id, upstream_id, parent_upstream_id, media_kind, title, norm_title,
              year, overview, genres_json, runtime_mins, tmdb_id, imdb_id, tvdb_id, work_id,
              match_state, poster_path, backdrop_path, landscape_path, clearlogo_path,
              poster_has_title, art_tag, date_added, missing_since, indexed_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,NULL,?24)
             ON CONFLICT(item_uid) DO UPDATE SET
               upstream_id=excluded.upstream_id,
               parent_upstream_id=excluded.parent_upstream_id,
               media_kind=excluded.media_kind,
               title=excluded.title,
               norm_title=excluded.norm_title,
               year=excluded.year,
               overview=excluded.overview,
               genres_json=excluded.genres_json,
               runtime_mins=excluded.runtime_mins,
               tmdb_id=excluded.tmdb_id,
               imdb_id=excluded.imdb_id,
               tvdb_id=excluded.tvdb_id,
               work_id=excluded.work_id,
               match_state=excluded.match_state,
               poster_path=COALESCE(excluded.poster_path, adapter_items.poster_path),
               backdrop_path=COALESCE(excluded.backdrop_path, adapter_items.backdrop_path),
               landscape_path=COALESCE(excluded.landscape_path, adapter_items.landscape_path),
               clearlogo_path=COALESCE(excluded.clearlogo_path, adapter_items.clearlogo_path),
               poster_has_title=excluded.poster_has_title,
               art_tag=excluded.art_tag,
               date_added=excluded.date_added,
               missing_since=NULL,
               indexed_at=excluded.indexed_at",
            params![
                i.item_uid.as_str(),
                i.adapter_id.as_str(),
                i.upstream_id.as_str(),
                i.parent_upstream_id.as_deref(),
                i.media_kind.as_str(),
                i.title.as_str(),
                i.norm_title.as_str(),
                i.year,
                i.overview.as_str(),
                genres_json.as_str(),
                i.runtime_mins,
                i.tmdb_id,
                i.imdb_id.as_deref(),
                i.tvdb_id,
                i.work_id,
                i.match_state,
                i.poster_path.as_deref(),
                i.backdrop_path.as_deref(),
                i.landscape_path.as_deref(),
                i.clearlogo_path.as_deref(),
                i64::from(i.poster_has_title),
                i.art_tag.as_deref(),
                i.date_added.as_deref(),
                now.as_str(),
            ],
        )
        .await?;

        conn.execute(
            "DELETE FROM adapter_item_units WHERE item_uid = ?1",
            (i.item_uid.as_str(),),
        )
        .await?;
        for u in &update.units {
            conn.execute(
                "INSERT INTO adapter_item_units (item_uid, season, episode, abs_episode)
                 VALUES (?1, ?2, ?3, ?4)",
                params![i.item_uid.as_str(), u.season, u.episode, u.abs_episode],
            )
            .await?;
        }

        for vu in &update.variants {
            let v = &vu.variant;
            conn.execute(
                "INSERT INTO adapter_variants
                 (variant_uid, item_uid, adapter_id, locator_kind, locator_value, filename,
                  container, size_bytes, duration_ms, bitrate_bps, revision, facts_hash,
                  missing_since, indexed_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,NULL,?13)
                 ON CONFLICT(variant_uid) DO UPDATE SET
                   item_uid=excluded.item_uid,
                   locator_kind=excluded.locator_kind,
                   locator_value=excluded.locator_value,
                   filename=excluded.filename,
                   container=excluded.container,
                   size_bytes=excluded.size_bytes,
                   duration_ms=excluded.duration_ms,
                   bitrate_bps=excluded.bitrate_bps,
                   revision=excluded.revision,
                   facts_hash=excluded.facts_hash,
                   missing_since=NULL,
                   indexed_at=excluded.indexed_at",
                params![
                    v.variant_uid.as_str(),
                    v.item_uid.as_str(),
                    v.adapter_id.as_str(),
                    v.locator_kind.as_str(),
                    v.locator_value.as_str(),
                    v.filename.as_str(),
                    v.container.as_deref(),
                    v.size_bytes,
                    v.duration_ms,
                    v.bitrate_bps,
                    v.revision.as_str(),
                    v.facts_hash.as_str(),
                    now.as_str(),
                ],
            )
            .await?;

            conn.execute(
                "DELETE FROM adapter_sidecars WHERE variant_uid = ?1",
                (v.variant_uid.as_str(),),
            )
            .await?;
            for s in &vu.sidecars {
                conn.execute(
                    "INSERT INTO adapter_sidecars
                     (variant_uid, idx, locator_value, format, lang, forced, sdh, is_default, revision)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    params![
                        v.variant_uid.as_str(),
                        s.idx,
                        s.locator_value.as_str(),
                        s.format.as_str(),
                        s.lang.as_deref(),
                        i64::from(s.forced),
                        i64::from(s.sdh),
                        i64::from(s.is_default),
                        s.revision.as_str(),
                    ],
                )
                .await?;
            }

            if let Some(facts) = &vu.facts {
                write_facts(conn, facts).await?;
            }
        }
    }

    if complete {
        let mut existing_items = Vec::new();
        {
            let mut rows = conn
                .query(
                    "SELECT item_uid FROM adapter_items WHERE adapter_id = ?1 AND missing_since IS NULL",
                    (scope.adapter_id.as_str(),),
                )
                .await?;
            while let Some(r) = rows.next().await? {
                existing_items.push(r.get::<String>(0)?);
            }
        }
        for uid in existing_items {
            if !seen_item_uids.contains(&uid) {
                conn.execute(
                    "UPDATE adapter_items SET missing_since = COALESCE(missing_since, ?2) WHERE item_uid = ?1",
                    (uid.as_str(), now.as_str()),
                )
                .await?;
            }
        }

        let mut existing_variants = Vec::new();
        {
            let mut rows = conn
                .query(
                    "SELECT variant_uid FROM adapter_variants WHERE adapter_id = ?1 AND missing_since IS NULL",
                    (scope.adapter_id.as_str(),),
                )
                .await?;
            while let Some(r) = rows.next().await? {
                existing_variants.push(r.get::<String>(0)?);
            }
        }
        for uid in existing_variants {
            if !seen_variant_uids.contains(&uid) {
                conn.execute(
                    "UPDATE adapter_variants SET missing_since = COALESCE(missing_since, ?2) WHERE variant_uid = ?1",
                    (uid.as_str(), now.as_str()),
                )
                .await?;
            }
        }
    }

    Ok(())
}
