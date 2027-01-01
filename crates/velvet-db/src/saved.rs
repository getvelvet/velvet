//! Per-viewer Saved ("save for later") titles: durable storage, in-memory
//! O(1) lookup cache, canonical key + work_id deduplication, and paginated
//! feed materialization.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::sqlite::{Connection, params};
use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use velvet_proto::{ExternalIds, MediaItem, MediaKind, WatchProgress};

use crate::{
    VelvetDb, item_is_anime, parse_tmdb_media_id, progress_recency_cmp, read, viewer, write,
};

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS saved_items (
    viewer_id     TEXT NOT NULL DEFAULT 'household',
    canonical_key TEXT NOT NULL,
    media_id      TEXT NOT NULL,
    kind          TEXT NOT NULL,
    title         TEXT NOT NULL,
    work_id       INTEGER,
    saved_at      TEXT NOT NULL,
    PRIMARY KEY (viewer_id, canonical_key)
);
CREATE INDEX IF NOT EXISTS idx_saved_items_saved_at
    ON saved_items(saved_at DESC);
CREATE INDEX IF NOT EXISTS idx_saved_items_kind_saved_at
    ON saved_items(kind, saved_at DESC);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedEntry {
    pub canonical_key: String,
    pub media_id: String,
    pub kind: MediaKind,
    pub title: String,
    pub work_id: Option<i64>,
    pub saved_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SavedCache {
    pub(crate) by_key: HashMap<String, SavedEntry>,
    pub(crate) by_work_id: HashMap<i64, String>,
}

impl SavedCache {
    // Legacy works may first become known after a title was saved. Keep the
    // original catalog spelling (and its history) when folding a work alias.
    pub(crate) fn link_work(&mut self, key: &str, work_id: i64) {
        let Some(mut entry) = self.by_key.get(key).cloned() else {
            return;
        };
        if entry.work_id.is_some() {
            return;
        }
        if let Some(alias) = self.by_work_id.get(&work_id).cloned()
            && let Some(other) = self.remove_key(&alias)
        {
            entry.saved_at = entry.saved_at.min(other.saved_at);
        }
        entry.work_id = Some(work_id);
        self.insert(entry);
    }

    pub(crate) fn insert(&mut self, entry: SavedEntry) {
        if let Some(old) = self
            .by_key
            .insert(entry.canonical_key.clone(), entry.clone())
            && let Some(old_wid) = old.work_id
            && self.by_work_id.get(&old_wid).map(String::as_str) == Some(old.canonical_key.as_str())
        {
            self.by_work_id.remove(&old_wid);
        }
        if let Some(wid) = entry.work_id {
            self.by_work_id.insert(wid, entry.canonical_key);
        }
    }

    pub(crate) fn remove_key(&mut self, canonical_key: &str) -> Option<SavedEntry> {
        let removed = self.by_key.remove(canonical_key)?;
        if let Some(wid) = removed.work_id
            && self.by_work_id.get(&wid).map(String::as_str) == Some(canonical_key)
        {
            self.by_work_id.remove(&wid);
        }
        Some(removed)
    }

    pub(crate) fn find_key(&self, canonical_key: &str, work_id: Option<i64>) -> Option<String> {
        if self.by_key.contains_key(canonical_key) {
            return Some(canonical_key.to_string());
        }
        work_id.and_then(|wid| self.by_work_id.get(&wid).cloned())
    }
}

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)
        .await
        .context("failed to migrate saved_items schema")?;
    Ok(())
}

pub(crate) async fn load_cache(conn: &Connection) -> Result<viewer::ByViewer<SavedCache>> {
    let mut rows = conn
        .query(
            "SELECT s.canonical_key, s.media_id, s.kind, s.title, s.work_id, s.saved_at, a.work_id, s.viewer_id
             FROM saved_items s LEFT JOIN entity_aliases a ON a.namespace = 'legacy'
             AND a.entity_kind = 'work' AND a.external_id = s.canonical_key",
            (),
        )
        .await
        .context("failed to load saved_items")?;
    let mut caches = viewer::ByViewer::<SavedCache>::default();
    let mut links = Vec::new();
    while let Some(row) = rows.next().await? {
        let canonical_key: String = row.get(0)?;
        let media_id: String = row.get(1)?;
        let raw_kind: String = row.get(2)?;
        let title: String = row.get(3)?;
        let work_id: Option<i64> = row.get(4)?;
        let raw_ts: String = row.get(5)?;
        let Some(kind) = MediaKind::parse(&raw_kind) else {
            tracing::warn!(%canonical_key, %raw_kind, "skipping saved_items row with invalid kind");
            continue;
        };
        let saved_at = match DateTime::parse_from_rfc3339(&raw_ts) {
            Ok(dt) => dt.with_timezone(&Utc),
            Err(err) => {
                tracing::warn!(%canonical_key, error = %err, "skipping malformed saved_items row");
                continue;
            }
        };
        if let Some(id) = row.get::<Option<i64>>(6)? {
            links.push((row.get::<String>(7)?, canonical_key.clone(), id));
        }
        caches.for_id(row.get(7)?).insert(SavedEntry {
            canonical_key,
            media_id,
            kind,
            title,
            work_id,
            saved_at,
        });
    }
    for (viewer, key, id) in links {
        caches.for_id(viewer).link_work(&key, id);
    }
    Ok(caches)
}

fn fallback_item_for_saved(entry: &SavedEntry, progress: Option<WatchProgress>) -> MediaItem {
    let tmdb = parse_tmdb_media_id(&entry.media_id);
    MediaItem {
        id: entry.media_id.clone(),
        ids: ExternalIds {
            tmdb,
            imdb: None,
            trakt: None,
        },
        kind: entry.kind,
        title: entry.title.clone(),
        year: None,
        premiered: None,
        overview: String::new(),
        rating: None,
        rating_source: None,
        mdblist_score: None,
        runtime_mins: None,
        certification: None,
        director: None,
        genres: Vec::new(),
        poster_path: None,
        landscape_path: None,
        backdrop_path: None,
        clearlogo_path: None,
        trailer_youtube_key: None,
        original_language: None,
        palette: Default::default(),
        progress,
        up_next: None,
        work_id: entry.work_id,
        airing: None,
        poster_has_title: true,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: true,
        watched: false,
    }
}

impl VelvetDb {
    /// Resolve `work_id` from caller input, `work:<id>` media IDs, or the committed work index for `canonical_key`.
    fn effective_work_id(&self, canonical_key: &str, work_id: Option<i64>) -> Option<i64> {
        work_id
            .filter(|&id| id > 0)
            .or_else(|| {
                canonical_key
                    .strip_prefix("work:")
                    .and_then(|raw| raw.parse::<i64>().ok())
                    .filter(|&id| id > 0)
            })
            .or_else(|| {
                read(&self.cache.works)
                    .get(canonical_key)
                    .map(|w| w.work_id)
            })
    }

    /// O(1) memory check whether `media_id` (or its canonical alias / `work_id`) is saved.
    pub fn is_saved(&self, media_id: &str, work_id: Option<i64>) -> bool {
        self.saved_key(media_id, work_id).is_some()
    }

    /// Resolve an alias to the viewer’s actual Saved row without a second write.
    pub fn saved_key(&self, media_id: &str, work_id: Option<i64>) -> Option<String> {
        self.find_saved_key(&read(&self.cache.saved), media_id, work_id)
    }

    /// The row of a title in `saved`, under any of its keys or their works.
    fn find_saved_key(
        &self,
        saved: &SavedCache,
        media_id: &str,
        work_id: Option<i64>,
    ) -> Option<String> {
        self.cache
            .title_keys(media_id)
            .iter()
            .find_map(|key| saved.find_key(key, self.effective_work_id(key, work_id)))
    }

    /// Stamp `item.saved` in-place from the in-memory Saved cache.
    pub fn stamp_saved_item(&self, item: &mut MediaItem) {
        item.saved = self.is_saved(&item.id, item.work_id);
    }

    /// Stamp `item.saved` across a slice of items using a single read lock.
    pub fn stamp_saved_items(&self, items: &mut [MediaItem]) {
        if items.is_empty() {
            return;
        }
        let saved = read(&self.cache.saved);
        if saved.by_key.is_empty() {
            for item in items {
                item.saved = false;
            }
            return;
        }
        for item in items {
            item.saved = self
                .find_saved_key(&saved, &item.id, item.work_id)
                .is_some();
        }
    }

    /// Add or remove a title from the viewer's Saved list.
    ///
    /// Idempotent: re-saving an already-saved title preserves its original
    /// `saved_at` timestamp while filling in any richer metadata (`title` or
    /// `work_id`). Unsaving removes any alias matching `canonical_key` or
    /// `work_id`.
    pub async fn set_saved(
        &self,
        media_id: &str,
        kind: MediaKind,
        title: &str,
        work_id: Option<i64>,
        saved: bool,
    ) -> Result<(String, Option<DateTime<Utc>>)> {
        let media_id = media_id.trim();
        self.know_title(media_id).await?;
        let title_keys = self.cache.title_keys(media_id);
        let canonical_key = title_keys[0].clone();
        let conn = self.lock_write_conn().await?;
        let viewer = viewer::current();
        viewer::writable(&conn, &viewer).await?;
        let eff_wid = self.effective_work_id(&canonical_key, work_id);

        if saved {
            // If already saved under this key or its work_id alias, preserve original saved_at.
            let existing = {
                let cache = read(&self.cache.saved);
                self.find_saved_key(&cache, media_id, work_id)
                    .and_then(|k| cache.by_key.get(&k).cloned())
            };
            let target_key = existing
                .as_ref()
                .map(|e| e.canonical_key.clone())
                .unwrap_or_else(|| canonical_key.clone());
            let saved_at = existing
                .as_ref()
                .map(|e| e.saved_at)
                .unwrap_or_else(Utc::now);
            let saved_at_str = saved_at.to_rfc3339_opts(SecondsFormat::Nanos, true);
            let final_title = if !title.trim().is_empty() {
                title.trim().to_string()
            } else if let Some(ref e) = existing {
                e.title.clone()
            } else {
                media_id.to_string()
            };
            let final_work_id = eff_wid.or_else(|| existing.as_ref().and_then(|e| e.work_id));
            let final_media_id = existing
                .as_ref()
                .map(|e| e.media_id.clone())
                .unwrap_or_else(|| media_id.to_string());
            let final_kind = existing.as_ref().map(|e| e.kind).unwrap_or(kind);

            let entry = SavedEntry {
                canonical_key: target_key.clone(),
                media_id: final_media_id.clone(),
                kind: final_kind,
                title: final_title.clone(),
                work_id: final_work_id,
                saved_at,
            };

            conn.execute("BEGIN IMMEDIATE", ()).await?;
            let write_res: Result<()> = async {
                // Retire a duplicate alias left on disk by older builds.
                if let Some(id) = entry.work_id {
                    conn.execute("DELETE FROM saved_items WHERE work_id = ?1 AND canonical_key != ?2 AND viewer_id = ?3",
                        (id, entry.canonical_key.as_str(), viewer.as_str())).await?;
                }
                conn.prepare_cached(
                    "INSERT INTO saved_items (canonical_key, media_id, kind, title, work_id, saved_at, viewer_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(viewer_id, canonical_key) DO UPDATE SET
                         media_id = excluded.media_id,
                         kind = excluded.kind,
                         title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE saved_items.title END,
                         work_id = COALESCE(excluded.work_id, saved_items.work_id)",
                )
                .await
                .context("prepare upsert saved_items")?
                .execute(params![
                    entry.canonical_key.as_str(),
                    entry.media_id.as_str(),
                    entry.kind.as_str(),
                    entry.title.as_str(),
                    entry.work_id,
                    saved_at_str, viewer.as_str()
                ])
                .await
                .context("upsert saved_items")?;
                Ok(())
            }
            .await;

            if let Err(err) = write_res {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(err);
            }
            self.commit_and_publish(&conn, "commit saved_items upsert", || {
                write(&self.cache.saved).insert(entry);
            })
            .await?;
            Ok((target_key, Some(saved_at)))
        } else {
            // Delete the title under every key it goes by, and every row of
            // the works behind those keys.
            let work_ids: BTreeSet<i64> = title_keys
                .iter()
                .filter_map(|key| self.effective_work_id(key, work_id))
                .collect();
            let (removed_key, keys) = {
                let cache = read(&self.cache.saved);
                let mut keys = title_keys;
                for id in &work_ids {
                    if let Some(alias) = cache.by_work_id.get(id)
                        && !keys.contains(alias)
                    {
                        keys.push(alias.clone());
                    }
                }
                // Screens may still show the title by the key it was saved under.
                let removed = keys[1..]
                    .iter()
                    .find(|key| cache.by_key.contains_key(*key))
                    .unwrap_or(&canonical_key)
                    .clone();
                (removed, keys)
            };
            conn.execute("BEGIN IMMEDIATE", ()).await?;
            let del_res = async {
                for key in &keys {
                    crate::radar::stop(&conn, &viewer, key).await?;
                    conn.prepare_cached(
                        "DELETE FROM saved_items WHERE canonical_key = ?1 AND viewer_id = ?2",
                    )
                    .await?
                    .execute(params![key.as_str(), viewer.as_str()])
                    .await?;
                }
                for id in &work_ids {
                    conn.prepare_cached(
                        "DELETE FROM saved_items WHERE work_id = ?1 AND viewer_id = ?2",
                    )
                    .await?
                    .execute(params![id, viewer.as_str()])
                    .await?;
                }
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(err) = del_res {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(err);
            }
            self.commit_and_publish(&conn, "commit saved_items delete", || {
                let mut cache = write(&self.cache.saved);
                for key in &keys {
                    cache.remove_key(key);
                }
                for id in &work_ids {
                    if let Some(k) = cache.by_work_id.remove(id) {
                        cache.by_key.remove(&k);
                    }
                }
            })
            .await?;
            Ok((removed_key, None))
        }
    }

    /// Return the latest qualifying watch progress row for `canonical_key` from the in-memory progress cache.
    fn latest_progress_for_key(&self, canonical_key: &str) -> (Option<WatchProgress>, bool) {
        let map = read(&self.cache.progress);
        let mut winning: Option<WatchProgress> = None;
        let mut any_anime = false;
        for id in self.cache.spellings(canonical_key) {
            if let Some(rows) = map.get(&id) {
                for row in rows {
                    if row.kind == MediaKind::Anime || row.media_id.starts_with("anime:") {
                        any_anime = true;
                    }
                    if row.watched || row.percent >= 1.0 || crate::position_only(row) {
                        let replace = winning
                            .as_ref()
                            .is_none_or(|cur| progress_recency_cmp(row, cur).is_gt());
                        if replace {
                            winning = Some(row.clone());
                        }
                    }
                }
            }
        }
        (winning, any_anime)
    }

    /// Paginated Saved titles for `section` (`"all"`, `"movies"`, `"tv"`, or `"anime"`),
    /// ordered by `saved_at DESC, canonical_key ASC`.
    pub async fn saved_items(
        &self,
        section: &str,
        page: u32,
        page_size: usize,
    ) -> Result<(Vec<MediaItem>, bool)> {
        self.saved_items_filtered(section, page, page_size, |_| true)
            .await
    }

    /// Paginated Saved titles filtered by `keep_item` *before* slicing the page window,
    /// so excluded rows never produce short/empty pages or inaccurate `has_more` flags.
    pub async fn saved_items_filtered<F>(
        &self,
        section: &str,
        page: u32,
        page_size: usize,
        mut keep_item: F,
    ) -> Result<(Vec<MediaItem>, bool)>
    where
        F: FnMut(&MediaItem) -> bool,
    {
        self.saved_items_by_batch(section, page, page_size, |mut batch| {
            batch.retain(&mut keep_item);
            std::future::ready(Ok(batch))
        })
        .await
    }

    /// Run the caller's eligibility check on each catalog batch, before
    /// counting either the page offset or the lookahead item.
    pub async fn saved_items_by_batch<Fut: Future<Output = Result<Vec<MediaItem>>>>(
        &self,
        section: &str,
        page: u32,
        page_size: usize,
        mut filter: impl FnMut(Vec<MediaItem>) -> Fut,
    ) -> Result<(Vec<MediaItem>, bool)> {
        if page_size == 0 || !matches!(section, "all" | "movies" | "tv" | "anime") {
            return Ok((Vec::new(), false));
        }
        // Refresh cache if a cancelled commit left `publishing` set.
        if self
            .cache
            .publishing
            .load(std::sync::atomic::Ordering::Acquire)
        {
            let _conn = self.lock_conn().await?;
        }
        let mut entries: Vec<SavedEntry> = {
            let cache = read(&self.cache.saved);
            cache
                .by_key
                .values()
                .cloned()
                .map(|mut entry| {
                    // Saved by IMDb id: listed as the TMDb title it is.
                    entry.canonical_key = self.cache.title_key(&entry.canonical_key);
                    // Anime catalogs list films too, and a film belongs to Movies.
                    if entry.canonical_key.starts_with("movie:") {
                        entry.kind = MediaKind::Movie;
                    }
                    entry
                })
                .filter(|entry| match section {
                    "movies" => {
                        entry.kind == MediaKind::Movie && !entry.canonical_key.starts_with("show:")
                    }
                    "tv" | "anime" => {
                        entry.kind != MediaKind::Movie || entry.canonical_key.starts_with("show:")
                    }
                    _ => true,
                })
                .collect()
        };
        if entries.is_empty() {
            return Ok((Vec::new(), false));
        }
        entries.sort_by(|a, b| {
            b.saved_at
                .cmp(&a.saved_at)
                .then_with(|| a.canonical_key.cmp(&b.canonical_key))
        });
        // Saved under both ids before anyone knew they are one title.
        let mut seen = HashSet::new();
        entries.retain(|entry| seen.insert(entry.canonical_key.clone()));

        let offset = (page.saturating_sub(1) as usize).saturating_mul(page_size);
        let needed = offset.saturating_add(page_size).saturating_add(1);

        const BATCH: usize = 64;
        let mut matched: Vec<MediaItem> = Vec::with_capacity(needed.min(entries.len()));
        let mut idx = 0;
        while idx < entries.len() {
            let end = (idx + BATCH).min(entries.len());
            let chunk = &entries[idx..end];
            let keys: Vec<&str> = chunk.iter().map(|e| e.canonical_key.as_str()).collect();
            let payloads = self.fetch_catalog_payloads_for_keys(&keys).await?;
            let mut batch = Vec::with_capacity(chunk.len());
            for entry in chunk {
                let prefer_anime = entry.kind == MediaKind::Anime;
                let catalog_item = Self::catalog_item_for_history_key(
                    &entry.canonical_key,
                    prefer_anime,
                    &payloads,
                );
                let (mut prog, any_anime_row) = self.latest_progress_for_key(&entry.canonical_key);
                let is_anime_hint = prefer_anime || any_anime_row;
                let mut item = match catalog_item {
                    Some(mut item) => {
                        if item.kind != MediaKind::Movie && is_anime_hint {
                            item.kind = MediaKind::Anime;
                        }
                        if item.work_id.is_none() {
                            item.work_id = entry.work_id;
                        }
                        item
                    }
                    None => fallback_item_for_saved(entry, None),
                };
                if let Some(ref mut p) = prog {
                    let kind_hint = if item.kind != MediaKind::Movie
                        && (item_is_anime(&item) || is_anime_hint)
                    {
                        MediaKind::Anime
                    } else {
                        item.kind
                    };
                    self.normalize_watched(p, Some(kind_hint));
                }
                item.progress = prog;
                item.watched = false;
                item.saved = true;

                let keep = match section {
                    "all" => true,
                    "movies" => item.kind == MediaKind::Movie,
                    "anime" => {
                        item.kind != MediaKind::Movie && (item_is_anime(&item) || prefer_anime)
                    }
                    "tv" => {
                        item.kind != MediaKind::Movie && !(item_is_anime(&item) || prefer_anime)
                    }
                    _ => false,
                };
                if keep {
                    batch.push(item);
                }
            }
            matched.extend(filter(batch).await?);
            idx = end;
            if matched.len() >= needed {
                break;
            }
        }
        let total = matched.len();
        if offset >= total {
            return Ok((Vec::new(), false));
        }
        let end = offset.saturating_add(page_size).min(total);
        let has_more = end < total;
        Ok((matched.drain(offset..end).collect(), has_more))
    }

    /// Return up to `limit` most recently saved entries missing both poster and backdrop in `catalog_items`.
    pub async fn unhydrated_saved_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, MediaKind, Option<u64>)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (items, _) = self
            .saved_items("all", 1, limit.saturating_mul(2).max(32))
            .await?;
        let mut out = Vec::new();
        for item in items {
            if item.poster_path.is_some() || item.backdrop_path.is_some() {
                continue;
            }
            let tmdb = if crate::is_native_media_id(&item.id) {
                None
            } else {
                item.ids.tmdb
            };
            out.push((item.id, item.kind, tmdb));
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::WatchProgress;

    struct TempPath(std::path::PathBuf);
    impl Drop for TempPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn test_db() -> (VelvetDb, TempPath) {
        let dir = std::env::temp_dir().join(format!(
            "velvet-saved-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = VelvetDb::open(&dir.join("velvet.db")).await.unwrap();
        (db, TempPath(dir))
    }

    #[tokio::test]
    async fn saved_items_round_trip_order_pagination_and_aliases() {
        let (db, _dir) = test_db().await;

        let (k1, ts1) = db
            .set_saved("movie:603", MediaKind::Movie, "The Matrix", None, true)
            .await
            .unwrap();
        assert_eq!(k1, "movie:603");
        assert!(ts1.is_some());
        assert!(db.is_saved("movie:603", None));

        // Idempotent re-save preserves the original saved_at timestamp.
        let (k1_again, ts1_again) = db
            .set_saved("movie:603", MediaKind::Movie, "The Matrix", None, true)
            .await
            .unwrap();
        assert_eq!(k1_again, "movie:603");
        assert_eq!(ts1_again, ts1);

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let (k2, _) = db
            .set_saved(
                "series:1399",
                MediaKind::Series,
                "Game of Thrones",
                None,
                true,
            )
            .await
            .unwrap();
        assert_eq!(k2, "show:1399");
        // Alias spellings resolve to the same saved title.
        assert!(db.is_saved("series:1399", None));
        assert!(db.is_saved("tv:1399", None));
        assert!(db.is_saved("anime:1399", None));

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let (k3, _) = db
            .set_saved("al:154587", MediaKind::Anime, "Frieren", Some(77), true)
            .await
            .unwrap();
        assert_eq!(k3, "al:154587");
        assert!(db.is_saved("al:154587", None));
        // Matching by work_id works even under a different media_id spelling.
        assert!(db.is_saved("series:209867", Some(77)));

        // All section returns newest-saved first.
        let (all_p1, has_more) = db.saved_items("all", 1, 2).await.unwrap();
        assert_eq!(all_p1.len(), 2);
        assert!(has_more);
        assert_eq!(all_p1[0].id, "al:154587");
        assert!(all_p1[0].saved);
        assert_eq!(all_p1[1].id, "series:1399");

        let (all_p2, has_more2) = db.saved_items("all", 2, 2).await.unwrap();
        assert_eq!(all_p2.len(), 1);
        assert!(!has_more2);
        assert_eq!(all_p2[0].id, "movie:603");

        // Section filters isolate movies / tv / anime cleanly.
        let (movies, _) = db.saved_items("movies", 1, 10).await.unwrap();
        assert_eq!(movies.len(), 1);
        assert_eq!(movies[0].id, "movie:603");

        let (tv, _) = db.saved_items("tv", 1, 10).await.unwrap();
        assert_eq!(tv.len(), 1);
        assert_eq!(tv[0].id, "series:1399");

        let (anime, _) = db.saved_items("anime", 1, 10).await.unwrap();
        assert_eq!(anime.len(), 1);
        assert_eq!(anime[0].id, "al:154587");

        // Watch progress merges onto saved cards without removing them.
        db.upsert_watch_progress(&WatchProgress {
            media_id: "movie:603".into(),
            kind: MediaKind::Movie,
            title: "The Matrix".into(),
            season: None,
            episode: None,
            position_secs: 1800.0,
            duration_secs: Some(8160.0),
            percent: 22.0,
            watched: false,
            last_played: Utc::now(),
        })
        .await
        .unwrap();
        let (movies_with_prog, _) = db.saved_items("movies", 1, 10).await.unwrap();
        assert!(movies_with_prog[0].saved);
        assert!(movies_with_prog[0].progress.is_some());

        // Unsaving via an alias removes the saved entry cleanly.
        let (_, cleared_ts) = db
            .set_saved("tv:1399", MediaKind::Series, "", None, false)
            .await
            .unwrap();
        assert!(cleared_ts.is_none());
        assert!(!db.is_saved("series:1399", None));

        // Unsaving via work_id alias removes the anime entry cleanly.
        let (_, cleared_anime) = db
            .set_saved("series:209867", MediaKind::Anime, "", Some(77), false)
            .await
            .unwrap();
        assert!(cleared_anime.is_none());
        assert!(!db.is_saved("al:154587", Some(77)));
    }

    #[tokio::test]
    async fn set_saved_rolls_back_cleanly_when_prepare_fails() {
        let (db, _dir) = test_db().await;
        // Drop `saved_items` so `prepare_cached` fails inside the active BEGIN IMMEDIATE.
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute("DROP TABLE saved_items", ()).await.unwrap();
        }
        assert!(
            db.set_saved("movie:603", MediaKind::Movie, "The Matrix", None, true)
                .await
                .is_err()
        );
        // Rollback must have executed before returning so the raw connection is
        // back in autocommit mode without relying on next-holder recovery.
        assert!(db.conn.lock().await.is_autocommit());

        assert!(
            db.set_saved("movie:603", MediaKind::Movie, "", None, false)
                .await
                .is_err()
        );
        assert!(db.conn.lock().await.is_autocommit());
    }

    fn saved_episode_progress() -> WatchProgress {
        WatchProgress {
            media_id: "series:782".into(),
            kind: MediaKind::Series,
            title: "Series".into(),
            season: Some(1),
            episode: Some(2),
            position_secs: 960.0,
            duration_secs: Some(2400.0),
            percent: 40.0,
            watched: false,
            last_played: Utc::now(),
        }
    }

    #[tokio::test]
    async fn saved_before_first_play_dedupes_after_work_is_known() {
        let (db, dir) = test_db().await;
        let p = saved_episode_progress();
        db.set_saved(&p.media_id, p.kind, &p.title, None, true)
            .await
            .unwrap();
        assert_eq!(db.effective_work_id("show:782", None), None);
        db.upsert_watch_progress(&p).await.unwrap();
        let wid = db
            .effective_work_id("show:782", None)
            .expect("work created by playback");
        let work = format!("work:{wid}");
        assert!(db.is_saved(&work, None));
        // A previous build could already have saved the work alias separately.
        db.lock_write_conn().await.unwrap().execute(
            "INSERT INTO saved_items SELECT viewer_id, ?1, ?1, kind, title, ?2, saved_at FROM saved_items WHERE canonical_key = 'show:782'",
            (work.clone(), wid),
        ).await.unwrap();
        drop(db);
        let db = VelvetDb::open(dir.0.join("velvet.db")).await.unwrap();
        assert!(db.is_saved(&work, None));
        assert_eq!(db.saved_items("all", 1, 10).await.unwrap().0.len(), 1);
        db.set_saved(&work, p.kind, &p.title, Some(wid), true)
            .await
            .unwrap();
        let (items, _) = db.saved_items("all", 1, 10).await.unwrap();
        drop(db);
        let reopened = VelvetDb::open(dir.0.join("velvet.db")).await.unwrap();
        let (again, _) = reopened.saved_items("all", 1, 10).await.unwrap();
        assert_eq!((items.len(), again.len()), (1, 1));
        assert_eq!(again[0].progress.as_ref().unwrap().position_secs, 960.0);
        reopened
            .set_saved(&work, p.kind, &p.title, None, false)
            .await
            .unwrap();
        assert!(!reopened.is_saved(&p.media_id, None));
        drop(reopened);
        let db = VelvetDb::open(dir.0.join("velvet.db")).await.unwrap();
        assert!(db.saved_items("all", 1, 10).await.unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn saved_catalog_drops_deleted_progress() {
        let (db, dir) = test_db().await;
        let p = saved_episode_progress();
        db.upsert_watch_progress(&p).await.unwrap();
        db.set_saved(&p.media_id, p.kind, &p.title, None, true)
            .await
            .unwrap();
        let (cards, _) = db.saved_items("all", 1, 2).await.unwrap();
        assert!(cards[0].progress.is_some());
        db.upsert_catalog_item(&cards[0]).await.unwrap();
        assert!(
            db.get_catalog_item(&p.media_id)
                .await
                .unwrap()
                .unwrap()
                .progress
                .is_none()
        );
        {
            let conn = db.lock_conn().await.unwrap();
            let mut rows = conn
                .query(
                    "SELECT payload FROM catalog_items WHERE id = ?1",
                    (p.media_id.clone(),),
                )
                .await
                .unwrap();
            let payload: String = rows.next().await.unwrap().unwrap().get(0).unwrap();
            let stored: MediaItem = serde_json::from_str(&payload).unwrap();
            assert!(stored.progress.is_none());
        }
        // Simulate a payload written by an older build.
        db.lock_write_conn()
            .await
            .unwrap()
            .execute(
                "UPDATE catalog_items SET payload = ?1 WHERE id = ?2",
                (
                    serde_json::to_string(&cards[0]).unwrap(),
                    p.media_id.clone(),
                ),
            )
            .await
            .unwrap();
        db.remove_history(&p.media_id).await.unwrap();
        drop(db);
        let db = VelvetDb::open(dir.0.join("velvet.db")).await.unwrap();
        assert!(
            db.latest_media_progress(&p.media_id, p.kind)
                .await
                .unwrap()
                .is_none()
        );
        let (cards, _) = db.saved_items("all", 1, 2).await.unwrap();
        assert!(cards[0].progress.is_none());
        assert!(
            db.get_catalog_item(&p.media_id)
                .await
                .unwrap()
                .unwrap()
                .progress
                .is_none()
        );
    }
}
