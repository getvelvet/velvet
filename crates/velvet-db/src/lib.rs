use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use rusqlite::types::Value as SqliteValue;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use turso::{Builder, Connection, Value as TursoValue};
use velvet_proto::{
    CardStyle, DeviceProfile, ExternalIds, HomeRail, HomeSnapshot, MediaItem, MediaKind,
    TrailerResponse, WatchProgress,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportStats {
    pub watched_rows: u64,
    pub progress_rows: u64,
    pub merged_rows: u64,
    pub upserted_rows: u64,
    pub skipped_rows: u64,
}

#[derive(Clone)]
pub struct VelvetDb {
    conn: Arc<Mutex<Connection>>,
}

impl VelvetDb {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create database directory {}", parent.display())
            })?;
        }
        let db = Builder::new_local(&path.to_string_lossy())
            .build()
            .await
            .with_context(|| format!("failed to open Turso database {}", path.display()))?;
        let conn = db
            .connect()
            .context("failed to connect to Turso database")?;
        let this = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        this.migrate().await?;
        Ok(this)
    }

    pub async fn open_memory() -> Result<Self> {
        let db = Builder::new_local(":memory:")
            .build()
            .await
            .context("failed to open in-memory Turso database")?;
        let conn = db
            .connect()
            .context("failed to connect to in-memory Turso database")?;
        let this = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        this.migrate().await?;
        Ok(this)
    }

    async fn migrate(&self) -> Result<()> {
        let conn = self.conn.lock().await;
        conn
            .execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS watch_progress (
                    media_id TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    title TEXT NOT NULL,
                    season INTEGER NOT NULL DEFAULT -1,
                    episode INTEGER NOT NULL DEFAULT -1,
                    position_secs REAL NOT NULL DEFAULT 0,
                    duration_secs REAL,
                    percent REAL NOT NULL DEFAULT 0,
                    watched INTEGER NOT NULL DEFAULT 0,
                    last_played TEXT NOT NULL,
                    PRIMARY KEY (media_id, season, episode)
                );
                CREATE INDEX IF NOT EXISTS idx_watch_progress_continue
                    ON watch_progress(watched, percent, last_played DESC);

                CREATE TABLE IF NOT EXISTS catalog_items (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_catalog_items_kind ON catalog_items(kind);

                CREATE TABLE IF NOT EXISTS catalog_rails (
                    id TEXT PRIMARY KEY,
                    section TEXT NOT NULL,
                    title TEXT NOT NULL,
                    card_style TEXT NOT NULL,
                    position INTEGER NOT NULL DEFAULT 0,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_catalog_rails_position ON catalog_rails(position);

                CREATE TABLE IF NOT EXISTS devices (
                    device_id TEXT PRIMARY KEY,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS trailer_cache (
                    cache_key TEXT PRIMARY KEY,
                    payload TEXT NOT NULL,
                    fetched_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS brain_kv (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS enrolled_devices (
                    token_hash TEXT PRIMARY KEY,
                    device_name TEXT NOT NULL,
                    iroh_node_id TEXT,
                    created_at TEXT NOT NULL
                );
                "#,
            )
            .await
            .context("failed to migrate Turso schema")?;
        Ok(())
    }

    pub async fn upsert_watch_progress(&self, progress: &WatchProgress) -> Result<u64> {
        let season = progress.season.map(i64::from).unwrap_or(-1);
        let episode = progress.episode.map(i64::from).unwrap_or(-1);
        let kind = kind_str(progress.kind).to_string();
        let last_played = progress.last_played.to_rfc3339();
        let conn = self.conn.lock().await;
        let inserted = conn
            .execute(
                r#"
                INSERT OR IGNORE INTO watch_progress (
                    media_id, kind, title, season, episode, position_secs, duration_secs,
                    percent, watched, last_played
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                "#,
                (
                    progress.media_id.clone(),
                    kind.clone(),
                    progress.title.clone(),
                    season,
                    episode,
                    progress.position_secs,
                    progress.duration_secs,
                    f64::from(progress.percent),
                    if progress.watched { 1i64 } else { 0i64 },
                    last_played.clone(),
                ),
            )
            .await
            .context("failed to insert watch progress")?;
        if inserted != 0 {
            return Ok(inserted);
        }

        let updated = conn
            .execute(
                r#"
                UPDATE watch_progress SET
                    kind = ?2,
                    title = ?3,
                    position_secs = ?6,
                    duration_secs = ?7,
                    percent = ?8,
                    watched = ?9,
                    last_played = ?10
                WHERE media_id = ?1 AND season = ?4 AND episode = ?5
                  AND last_played <= ?10
                  AND (
                    kind != ?2 OR title != ?3 OR position_secs != ?6 OR
                    duration_secs IS NOT ?7 OR percent != ?8 OR watched != ?9 OR last_played != ?10
                  )
                "#,
                (
                    progress.media_id.clone(),
                    kind,
                    progress.title.clone(),
                    season,
                    episode,
                    progress.position_secs,
                    progress.duration_secs,
                    f64::from(progress.percent),
                    if progress.watched { 1i64 } else { 0i64 },
                    last_played,
                ),
            )
            .await
            .context("failed to update watch progress")?;
        Ok(updated)
    }

    pub async fn watch_progress(
        &self,
        media_id: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Result<Option<WatchProgress>> {
        let season_key = season.map(i64::from).unwrap_or(-1);
        let episode_key = episode.map(i64::from).unwrap_or(-1);
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                r#"
                SELECT media_id, kind, title, season, episode, position_secs, duration_secs,
                       percent, watched, last_played
                FROM watch_progress
                WHERE media_id = ?1 AND season = ?2 AND episode = ?3
                "#,
                (media_id.to_string(), season_key, episode_key),
            )
            .await
            .context("failed to query watch progress")?;
        if let Some(row) = rows.next().await? {
            Ok(Some(row_to_progress(&row)?))
        } else {
            Ok(None)
        }
    }

    /// Returns all per-episode progress rows for a TV/Anime show by TMDb ID
    /// (matching both `series:<id>` and `anime:<id>` so anime shows keep history).
    pub async fn series_watch_progress(&self, tmdb_id: u64) -> Result<Vec<WatchProgress>> {
        let series_id = format!("series:{tmdb_id}");
        let anime_id = format!("anime:{tmdb_id}");
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                r#"
                SELECT media_id, kind, title, season, episode, position_secs, duration_secs,
                       percent, watched, last_played
                FROM watch_progress
                WHERE (media_id = ?1 OR media_id = ?2) AND season >= 0 AND episode >= 0
                ORDER BY season ASC, episode ASC
                "#,
                (series_id, anime_id),
            )
            .await
            .context("failed to query series watch progress")?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(row_to_progress(&row)?);
        }
        Ok(out)
    }

    /// Latest progress for any media kind. Movies use their single
    /// `season = -1` row; TV/Anime return the most recently played episode row
    /// across both the `series:<id>` and `anime:<id>` spellings (the old
    /// `watch_progress(id, None, None)` lookup always returned `None` for shows).
    pub async fn latest_media_progress(
        &self,
        media_id: &str,
        kind: MediaKind,
    ) -> Result<Option<WatchProgress>> {
        if kind == MediaKind::Movie {
            return self.watch_progress(media_id, None, None).await;
        }
        let raw = media_id
            .split_once(':')
            .map(|(_, raw)| raw)
            .unwrap_or(media_id)
            .to_string();
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                r#"
                SELECT media_id, kind, title, season, episode, position_secs, duration_secs,
                       percent, watched, last_played
                FROM watch_progress
                WHERE media_id = ?1 OR media_id = ?2 OR media_id = ?3
                ORDER BY last_played DESC
                LIMIT 1
                "#,
                (
                    media_id.to_string(),
                    format!("series:{raw}"),
                    format!("anime:{raw}"),
                ),
            )
            .await
            .context("failed to query latest media progress")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let mut progress = row_to_progress(&row)?;
        normalize_watched(&mut progress, Some(kind));
        Ok(Some(progress))
    }

    /// Batched [`Self::latest_media_progress`]: one DB lock and one `IN (...)`
    /// query per ~900 bound ids instead of one locked query per item. Keyed by
    /// the requested media id; items without progress are absent. Semantics
    /// match the single-item lookup (movies: their `season = -1` row; shows:
    /// the most recently played row across the id/`series:`/`anime:` spellings).
    pub async fn latest_progress_for_ids(
        &self,
        items: &[(String, MediaKind)],
    ) -> Result<HashMap<String, WatchProgress>> {
        const MAX_BOUND: usize = 900;
        let mut wanted: Vec<String> = Vec::with_capacity(items.len() * 3);
        let mut seen = std::collections::HashSet::new();
        for (id, kind) in items {
            for candidate in progress_id_spellings(id, *kind) {
                if seen.insert(candidate.clone()) {
                    wanted.push(candidate);
                }
            }
        }
        if wanted.is_empty() {
            return Ok(HashMap::new());
        }
        let mut by_id: HashMap<String, Vec<WatchProgress>> = HashMap::new();
        {
            let conn = self.conn.lock().await;
            for chunk in wanted.chunks(MAX_BOUND) {
                let placeholders = (1..=chunk.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "SELECT media_id, kind, title, season, episode, position_secs, duration_secs, \
                     percent, watched, last_played FROM watch_progress \
                     WHERE media_id IN ({placeholders}) ORDER BY last_played DESC"
                );
                let mut rows = conn
                    .query(&sql, chunk.to_vec())
                    .await
                    .context("failed to query batched media progress")?;
                while let Some(row) = rows.next().await? {
                    let progress = row_to_progress(&row)?;
                    by_id.entry(progress.media_id.clone()).or_default().push(progress);
                }
            }
        }
        let mut out = HashMap::with_capacity(items.len());
        for (id, kind) in items {
            let best = if *kind == MediaKind::Movie {
                by_id.get(id).and_then(|rows| {
                    rows.iter()
                        .find(|p| p.season.is_none() && p.episode.is_none())
                        .cloned()
                })
            } else {
                progress_id_spellings(id, *kind)
                    .iter()
                    .filter_map(|spelling| by_id.get(spelling))
                    .flatten()
                    .max_by_key(|p| p.last_played)
                    .cloned()
                    .map(|mut p| {
                        normalize_watched(&mut p, Some(*kind));
                        p
                    })
            };
            if let Some(progress) = best {
                out.insert(id.clone(), progress);
            }
        }
        Ok(out)
    }

    pub async fn upsert_catalog_item(&self, item: &MediaItem) -> Result<()> {
        let conn = self.conn.lock().await;
        conn
            .execute(
                r#"
                INSERT INTO catalog_items(id, kind, payload, updated_at)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(id) DO UPDATE SET
                    kind = excluded.kind,
                    payload = excluded.payload,
                    updated_at = excluded.updated_at
                "#,
                (
                    item.id.clone(),
                    kind_str(item.kind).to_string(),
                    serde_json::to_string(item).context("failed to encode catalog item")?,
                    Utc::now().to_rfc3339(),
                ),
            )
            .await
            .context("failed to upsert catalog item")?;
        Ok(())
    }

    /// Upsert a page of items under one lock and one transaction (feed pages
    /// write 20-100 rows per request).
    pub async fn upsert_catalog_items(&self, items: &[MediaItem]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        let mut encoded = Vec::with_capacity(items.len());
        for item in items {
            encoded.push((
                item.id.clone(),
                kind_str(item.kind).to_string(),
                serde_json::to_string(item).context("failed to encode catalog item")?,
            ));
        }
        let conn = self.conn.lock().await;
        conn.execute("BEGIN", ())
            .await
            .context("failed to begin catalog upsert")?;
        let result: Result<()> = async {
            for (id, kind, payload) in encoded {
                conn.execute(
                    r#"
                    INSERT INTO catalog_items(id, kind, payload, updated_at)
                    VALUES (?1, ?2, ?3, ?4)
                    ON CONFLICT(id) DO UPDATE SET
                        kind = excluded.kind,
                        payload = excluded.payload,
                        updated_at = excluded.updated_at
                    "#,
                    (id, kind, payload, now.clone()),
                )
                .await
                .context("failed to upsert catalog item")?;
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                conn.execute("COMMIT", ())
                    .await
                    .context("failed to commit catalog upsert")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    pub async fn get_catalog_item(&self, id: &str) -> Result<Option<MediaItem>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT payload FROM catalog_items WHERE id = ?1",
                (id.to_string(),),
            )
            .await
            .context("failed to fetch catalog item")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let payload: String = row.get(0)?;
        serde_json::from_str(&payload)
            .with_context(|| format!("catalog item {id} contains invalid JSON"))
            .map(Some)
    }

    pub async fn all_catalog_items(&self) -> Result<Vec<MediaItem>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT payload FROM catalog_items ORDER BY updated_at DESC",
                (),
            )
            .await
            .context("failed to list catalog items")?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let payload: String = row.get(0)?;
            out.push(serde_json::from_str(&payload).context("catalog item contains invalid JSON")?);
        }
        Ok(out)
    }

    pub async fn search_catalog(
        &self,
        query: &str,
        kind: Option<MediaKind>,
        limit: usize,
    ) -> Result<Vec<MediaItem>> {
        let needle = format!("%{}%", query.to_lowercase());
        let conn = self.conn.lock().await;
        let mut rows = if let Some(kind) = kind {
            conn
                .query(
                    r#"
                    SELECT payload FROM catalog_items
                    WHERE lower(json_extract(payload, '$.title')) LIKE ?1 AND kind = ?2
                    ORDER BY updated_at DESC LIMIT ?3
                    "#,
                    (needle, kind_str(kind).to_string(), limit as i64),
                )
                .await?
        } else {
            conn
                .query(
                    r#"
                    SELECT payload FROM catalog_items
                    WHERE lower(json_extract(payload, '$.title')) LIKE ?1
                    ORDER BY updated_at DESC LIMIT ?2
                    "#,
                    (needle, limit as i64),
                )
                .await?
        };
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let payload: String = row.get(0)?;
            out.push(serde_json::from_str(&payload).context("catalog item contains invalid JSON")?);
        }
        Ok(out)
    }

    pub async fn upsert_home_rail(&self, rail: &HomeRail, position: i64) -> Result<()> {
        self.upsert_catalog_items(&rail.items).await?;
        let conn = self.conn.lock().await;
        conn
            .execute(
                r#"
                INSERT INTO catalog_rails(id, section, title, card_style, position, payload, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(id) DO UPDATE SET
                    section = excluded.section,
                    title = excluded.title,
                    card_style = excluded.card_style,
                    position = excluded.position,
                    payload = excluded.payload,
                    updated_at = excluded.updated_at
                "#,
                (
                    rail.id.clone(),
                    rail.section.clone(),
                    rail.title.clone(),
                    card_style_str(rail.card_style).to_string(),
                    position,
                    serde_json::to_string(rail).context("failed to encode home rail")?,
                    Utc::now().to_rfc3339(),
                ),
            )
            .await
            .context("failed to upsert catalog rail")?;
        Ok(())
    }

    pub async fn catalog_rail_count(&self) -> Result<u64> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query("SELECT COUNT(*) FROM catalog_rails", ())
            .await
            .context("failed to count catalog rails")?;
        let row = rows
            .next()
            .await?
            .ok_or_else(|| anyhow!("count query returned no rows"))?;
        let count: i64 = row.get(0)?;
        Ok(count as u64)
    }

    pub async fn register_device(&self, profile: &DeviceProfile) -> Result<()> {
        let conn = self.conn.lock().await;
        conn
            .execute(
                r#"
                INSERT INTO devices(device_id, payload, updated_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(device_id) DO UPDATE SET
                    payload = excluded.payload,
                    updated_at = excluded.updated_at
                "#,
                (
                    profile.device_id.clone(),
                    serde_json::to_string(profile).context("failed to encode device profile")?,
                    Utc::now().to_rfc3339(),
                ),
            )
            .await
            .context("failed to register device")?;
        Ok(())
    }

    pub async fn get_device(&self, device_id: &str) -> Result<Option<DeviceProfile>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT payload FROM devices WHERE device_id = ?1",
                (device_id.to_string(),),
            )
            .await
            .context("failed to fetch device")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let payload: String = row.get(0)?;
        serde_json::from_str(&payload)
            .with_context(|| format!("device {device_id} contains invalid JSON"))
            .map(Some)
    }

    pub async fn devices(&self) -> Result<Vec<DeviceProfile>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query("SELECT payload FROM devices ORDER BY updated_at DESC", ())
            .await
            .context("failed to list devices")?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let payload: String = row.get(0)?;
            out.push(serde_json::from_str(&payload).context("device contains invalid JSON")?);
        }
        Ok(out)
    }

    pub async fn cache_trailer(&self, cache_key: &str, response: &TrailerResponse) -> Result<()> {
        let conn = self.conn.lock().await;
        conn
            .execute(
                r#"
                INSERT INTO trailer_cache(cache_key, payload, fetched_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(cache_key) DO UPDATE SET
                    payload = excluded.payload,
                    fetched_at = excluded.fetched_at
                "#,
                (
                    cache_key.to_string(),
                    serde_json::to_string(response).context("failed to encode trailer response")?,
                    Utc::now().to_rfc3339(),
                ),
            )
            .await
            .context("failed to cache trailer")?;
        Ok(())
    }

    pub async fn cached_trailer(&self, cache_key: &str) -> Result<Option<TrailerResponse>> {
        Ok(self
            .cached_trailer_entry(cache_key)
            .await?
            .map(|(response, _)| response))
    }

    /// Cached trailer plus the time it was fetched, so callers can apply TTLs
    /// (YouTube `expire=` stream URLs, short-lived failure entries).
    pub async fn cached_trailer_entry(
        &self,
        cache_key: &str,
    ) -> Result<Option<(TrailerResponse, DateTime<Utc>)>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT payload, fetched_at FROM trailer_cache WHERE cache_key = ?1",
                (cache_key.to_string(),),
            )
            .await
            .context("failed to fetch cached trailer")?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let payload: String = row.get(0)?;
        let fetched_at: String = row.get(1)?;
        let response = serde_json::from_str(&payload)
            .with_context(|| format!("trailer cache {cache_key} contains invalid JSON"))?;
        let fetched_at = parse_timestamp(&fetched_at);
        Ok(Some((response, fetched_at)))
    }

    /// Like [`VelvetDb::kv_get`] but classifies the entry by its `updated_at`
    /// age so callers can refresh stale copies yet still fall back to them.
    pub async fn kv_get_fresh(&self, key: &str, max_age_secs: u64) -> Result<KvFreshness> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT value, updated_at FROM brain_kv WHERE key = ?1",
                (key.to_string(),),
            )
            .await
            .context("failed to read brain key/value entry")?;
        let Some(row) = rows.next().await? else {
            return Ok(KvFreshness::Missing);
        };
        let value: String = row.get(0)?;
        let updated_at = parse_timestamp(&row.get::<String>(1)?);
        Ok(classify_freshness(value, updated_at, Utc::now(), max_age_secs))
    }

    /// Store a device enrolled through the one-time pairing exchange. Only the
    /// SHA-256 of the bearer token is persisted.
    pub async fn enroll_device(
        &self,
        token_hash: &str,
        device_name: &str,
        iroh_node_id: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().await;
        conn.execute(
            r#"
            INSERT INTO enrolled_devices(token_hash, device_name, iroh_node_id, created_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(token_hash) DO UPDATE SET
                device_name = excluded.device_name,
                iroh_node_id = excluded.iroh_node_id
            "#,
            (
                token_hash.to_string(),
                device_name.to_string(),
                iroh_node_id.map(str::to_string),
                Utc::now().to_rfc3339(),
            ),
        )
        .await
        .context("failed to enroll device")?;
        Ok(())
    }

    pub async fn is_token_enrolled(&self, token_hash: &str) -> Result<bool> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT 1 FROM enrolled_devices WHERE token_hash = ?1",
                (token_hash.to_string(),),
            )
            .await
            .context("failed to look up enrolled device")?;
        Ok(rows.next().await?.is_some())
    }

    pub async fn enrolled_iroh_peers(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT iroh_node_id FROM enrolled_devices WHERE iroh_node_id IS NOT NULL",
                (),
            )
            .await
            .context("failed to list enrolled iroh peers")?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            if let Some(id) = nullable_text(row.get_value(0)?) {
                out.push(id);
            }
        }
        Ok(out)
    }

    pub async fn kv_set(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().await;
        conn
            .execute(
                r#"
                INSERT INTO brain_kv(key, value, updated_at) VALUES (?1, ?2, ?3)
                ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
                "#,
                (key.to_string(), value.to_string(), Utc::now().to_rfc3339()),
            )
            .await
            .context("failed to write brain key/value entry")?;
        Ok(())
    }

    pub async fn kv_get(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT value FROM brain_kv WHERE key = ?1",
                (key.to_string(),),
            )
            .await
            .context("failed to read brain key/value entry")?;
        Ok(match rows.next().await? {
            Some(row) => Some(row.get(0)?),
            None => None,
        })
    }

    pub async fn build_home_snapshot(&self, brain_name: &str) -> Result<HomeSnapshot> {
        let mut rails = Vec::new();
        let continue_items = self.continue_watching_items().await?;

        let cw_movies: Vec<MediaItem> = continue_items
            .iter()
            .filter(|it| it.kind == MediaKind::Movie)
            .cloned()
            .collect();
        // Anime lives only in `continue-anime`; `continue-tv` stays live-action.
        let cw_tv: Vec<MediaItem> = continue_items
            .iter()
            .filter(|it| it.kind == MediaKind::Series && !item_is_anime(it))
            .cloned()
            .collect();
        let cw_anime: Vec<MediaItem> = continue_items
            .iter()
            .filter(|it| it.kind != MediaKind::Movie && item_is_anime(it))
            .cloned()
            .collect();

        rails.push(HomeRail {
            id: "continue-movies".into(),
            section: "movies".into(),
            title: "Continue Watching".into(),
            card_style: CardStyle::Landscape,
            items: cw_movies,
        });
        rails.push(HomeRail {
            id: "continue-tv".into(),
            section: "tv".into(),
            title: "Continue Watching".into(),
            card_style: CardStyle::Landscape,
            items: cw_tv,
        });
        rails.push(HomeRail {
            id: "continue-anime".into(),
            section: "anime".into(),
            title: "Continue Watching".into(),
            card_style: CardStyle::Landscape,
            items: cw_anime,
        });

        let mut warm_rails = Vec::new();
        {
            let conn = self.conn.lock().await;
            let mut rows = conn
                .query(
                    "SELECT payload FROM catalog_rails ORDER BY position ASC, id ASC",
                    (),
                )
                .await
                .context("failed to read warm catalog rails")?;
            while let Some(row) = rows.next().await? {
                let payload: String = row.get(0)?;
                warm_rails.push(
                    serde_json::from_str::<HomeRail>(&payload)
                        .context("catalog rail contains invalid JSON")?,
                );
            }
        }

        for section in ["movies", "tv", "anime"] {
            if let Some(mut section_rails) = warm_rails
                .iter()
                .filter(|rail| rail.section == section)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .reduce(|mut a, b| {
                    a.items.extend(b.items);
                    a
                })
            {
                section_rails.items = attach_progress_to_items(self, section_rails.items).await?;
                rails.push(section_rails);
            } else {
                rails.push(empty_warm_rail(section));
            }
        }

        Ok(HomeSnapshot {
            generated_at: Utc::now(),
            brain_name: brain_name.to_string(),
            rails,
        })
    }

    async fn continue_watching_items(&self) -> Result<Vec<MediaItem>> {
        let conn = self.conn.lock().await;
        let mut rows = conn
            .query(
                r#"
                SELECT w.media_id, w.kind, w.title, w.season, w.episode, w.position_secs,
                       w.duration_secs, w.percent, w.watched, w.last_played, c.payload
                FROM watch_progress w
                LEFT JOIN catalog_items c ON c.id = w.media_id
                WHERE w.watched = 0 AND w.percent > 1.0 AND w.percent < 95.0
                  AND NOT EXISTS (
                    SELECT 1 FROM watch_progress w2
                    WHERE w2.media_id = w.media_id AND w2.last_played > w.last_played
                  )
                ORDER BY w.last_played DESC
                LIMIT 48
                "#,
                (),
            )
            .await
            .context("failed to read continue watching rows")?;
        let mut out = Vec::new();
        let mut seen_media = std::collections::HashSet::new();
        while let Some(row) = rows.next().await? {
            let mut progress = row_to_progress_prefix(&row)?;
            if !seen_media.insert(progress.media_id.clone()) {
                continue;
            }
            let payload = nullable_text(row.get_value(10)?);
            let mut item = if let Some(payload) = payload {
                serde_json::from_str::<MediaItem>(&payload).with_context(|| {
                    format!("catalog item {} contains invalid JSON", progress.media_id)
                })?
            } else {
                fallback_item_for_progress(&progress)
            };
            // End credits / next-episode previews: treat as finished (anime 88%,
            // everything else 90%) so completed titles drop out of the rail.
            let hint = if item_is_anime(&item) {
                MediaKind::Anime
            } else {
                item.kind
            };
            normalize_watched(&mut progress, Some(hint));
            if progress.watched {
                continue;
            }
            item.progress = Some(progress);
            out.push(item);
            if out.len() >= 24 {
                break;
            }
        }
        Ok(out)
    }

    pub async fn import_redlight_watched_db(&self, sqlite_path: &Path) -> Result<ImportStats> {
        // rusqlite is blocking: read and merge the source DB off the async runtime.
        let path = sqlite_path.to_path_buf();
        let (mut stats, merged) = tokio::task::spawn_blocking(move || read_redlight_rows(&path))
            .await
            .context("Red Light import task panicked")??;
        stats.merged_rows = merged.len() as u64;
        for progress in merged.into_values() {
            stats.upserted_rows += self.upsert_watch_progress(&progress).await?;
        }
        Ok(stats)
    }
}

fn read_redlight_rows(
    sqlite_path: &Path,
) -> Result<(ImportStats, HashMap<ProgressKey, WatchProgress>)> {
    if !sqlite_path.exists() {
        return Err(anyhow!(
            "Red Light watched.db does not exist: {}",
            sqlite_path.display()
        ));
    }
    let source = rusqlite::Connection::open_with_flags(
        sqlite_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| {
        format!(
            "failed to open Red Light database {}",
            sqlite_path.display()
        )
    })?;

    let mut stats = ImportStats::default();
    let mut merged: HashMap<ProgressKey, WatchProgress> = HashMap::new();

    {
        let mut stmt = source.prepare(
            "SELECT db_type, media_id, season, episode, last_played, title FROM watched",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, SqliteValue>(0)?,
                row.get::<_, SqliteValue>(1)?,
                row.get::<_, SqliteValue>(2)?,
                row.get::<_, SqliteValue>(3)?,
                row.get::<_, SqliteValue>(4)?,
                row.get::<_, SqliteValue>(5)?,
            ))
        })?;
        for row in rows {
            let (db_type, media_id, season, episode, last_played, title) = row?;
            stats.watched_rows += 1;
            match redlight_progress(
                &db_type,
                &media_id,
                &season,
                &episode,
                &last_played,
                &title,
                100.0,
                0.0,
                true,
            ) {
                Ok(progress) => merge_progress(&mut merged, progress),
                Err(err) => {
                    stats.skipped_rows += 1;
                    tracing::warn!(error = %err, "skipping invalid Red Light watched row");
                }
            }
        }
    }

    {
        let mut stmt = source.prepare(
            "SELECT db_type, media_id, season, episode, resume_point, curr_time, last_played, resume_id, title FROM progress",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, SqliteValue>(0)?,
                row.get::<_, SqliteValue>(1)?,
                row.get::<_, SqliteValue>(2)?,
                row.get::<_, SqliteValue>(3)?,
                row.get::<_, SqliteValue>(4)?,
                row.get::<_, SqliteValue>(5)?,
                row.get::<_, SqliteValue>(6)?,
                row.get::<_, SqliteValue>(7)?,
                row.get::<_, SqliteValue>(8)?,
            ))
        })?;
        for row in rows {
            let (
                db_type,
                media_id,
                season,
                episode,
                resume_point,
                curr_time,
                last_played,
                _resume_id,
                title,
            ) = row?;
            stats.progress_rows += 1;
            let percent = sqlite_number(&resume_point)
                .map(normalize_percent)
                .unwrap_or(0.0);
            let position = sqlite_number(&curr_time).unwrap_or(0.0);
            match redlight_progress(
                &db_type,
                &media_id,
                &season,
                &episode,
                &last_played,
                &title,
                percent,
                position,
                percent >= 95.0,
            ) {
                Ok(progress) => merge_progress(&mut merged, progress),
                Err(err) => {
                    stats.skipped_rows += 1;
                    tracing::warn!(error = %err, "skipping invalid Red Light progress row");
                }
            }
        }
    }

    Ok((stats, merged))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProgressKey {
    media_id: String,
    season: Option<u16>,
    episode: Option<u16>,
}

fn merge_progress(map: &mut HashMap<ProgressKey, WatchProgress>, progress: WatchProgress) {
    let key = ProgressKey {
        media_id: progress.media_id.clone(),
        season: progress.season,
        episode: progress.episode,
    };
    match map.get(&key) {
        Some(existing)
            if existing.watched
                && !progress.watched
                && existing.last_played >= progress.last_played => {}
        Some(existing) if existing.last_played > progress.last_played => {}
        _ => {
            map.insert(key, progress);
        }
    }
}

fn redlight_progress(
    db_type: &SqliteValue,
    media_id: &SqliteValue,
    season: &SqliteValue,
    episode: &SqliteValue,
    last_played: &SqliteValue,
    title: &SqliteValue,
    percent: f64,
    position_secs: f64,
    watched: bool,
) -> Result<WatchProgress> {
    let db_type = sqlite_text(db_type).ok_or_else(|| anyhow!("missing db_type"))?;
    let raw_media_id = sqlite_text(media_id).ok_or_else(|| anyhow!("missing media_id"))?;
    if raw_media_id.trim().is_empty() {
        return Err(anyhow!("empty media_id"));
    }
    let kind = match db_type.as_str() {
        "movie" => MediaKind::Movie,
        "episode" | "tvshow" => MediaKind::Series,
        other => return Err(anyhow!("unsupported Red Light db_type {other:?}")),
    };
    let canonical_media_id = canonical_media_id(kind, &raw_media_id);
    let title = sqlite_text(title)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| raw_media_id.clone());
    let season = sqlite_integerish(season).and_then(|n| u16::try_from(n).ok());
    let episode = sqlite_integerish(episode).and_then(|n| u16::try_from(n).ok());
    let (season, episode) = match kind {
        MediaKind::Movie => (None, None),
        _ => (season, episode),
    };
    let last_played =
        parse_redlight_datetime(sqlite_text(last_played).as_deref().unwrap_or_default());
    Ok(WatchProgress {
        media_id: canonical_media_id,
        kind,
        title,
        season,
        episode,
        position_secs,
        duration_secs: None,
        percent: percent.clamp(0.0, 100.0) as f32,
        watched,
        last_played,
    })
}

fn canonical_media_id(kind: MediaKind, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains(':') {
        return trimmed.to_string();
    }
    let prefix = match kind {
        MediaKind::Movie => "movie",
        MediaKind::Series | MediaKind::Anime => "series",
    };
    format!("{prefix}:{trimmed}")
}

fn normalize_percent(value: f64) -> f64 {
    if (0.0..=1.0).contains(&value) && value != 0.0 {
        value * 100.0
    } else {
        value
    }
}

fn sqlite_text(value: &SqliteValue) -> Option<String> {
    match value {
        SqliteValue::Text(s) => Some(s.clone()),
        SqliteValue::Integer(i) => Some(i.to_string()),
        SqliteValue::Real(f) => Some(f.to_string()),
        SqliteValue::Null | SqliteValue::Blob(_) => None,
    }
}

fn sqlite_number(value: &SqliteValue) -> Option<f64> {
    match value {
        SqliteValue::Integer(i) => Some(*i as f64),
        SqliteValue::Real(f) => Some(*f),
        SqliteValue::Text(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn sqlite_integerish(value: &SqliteValue) -> Option<i64> {
    match value {
        SqliteValue::Integer(i) if *i >= 0 => Some(*i),
        SqliteValue::Real(f) if *f >= 0.0 => Some(f.round() as i64),
        SqliteValue::Text(s) if !s.trim().is_empty() => {
            s.trim().parse::<i64>().ok().filter(|n| *n >= 0)
        }
        _ => None,
    }
}

fn parse_redlight_datetime(raw: &str) -> DateTime<Utc> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DateTime::<Utc>::UNIX_EPOCH;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return dt.with_timezone(&Utc);
    }
    for format in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, format) {
            return Utc.from_utc_datetime(&naive);
        }
    }
    if let Ok(ts) = trimmed.parse::<i64>() {
        if let Some(dt) = Utc.timestamp_opt(ts, 0).single() {
            return dt;
        }
    }
    DateTime::<Utc>::UNIX_EPOCH
}

fn row_to_progress(row: &turso::Row) -> Result<WatchProgress> {
    let mut progress = raw_row_to_progress(row)?;
    normalize_watched(&mut progress, None);
    Ok(progress)
}

fn raw_row_to_progress(row: &turso::Row) -> Result<WatchProgress> {
    Ok(WatchProgress {
        media_id: row.get(0)?,
        kind: parse_kind(&row.get::<String>(1)?)?,
        title: row.get(2)?,
        season: non_negative_u16(row.get::<i64>(3)?),
        episode: non_negative_u16(row.get::<i64>(4)?),
        position_secs: row.get(5)?,
        duration_secs: row.get(6)?,
        percent: row.get::<f64>(7)? as f32,
        watched: row.get::<i64>(8)? != 0,
        last_played: DateTime::parse_from_rfc3339(&row.get::<String>(9)?)
            .map(|dt| dt.with_timezone(&Utc))
            .context("invalid watch progress timestamp")?,
    })
}

fn row_to_progress_prefix(row: &turso::Row) -> Result<WatchProgress> {
    row_to_progress(row)
}

fn non_negative_u16(value: i64) -> Option<u16> {
    if value < 0 {
        None
    } else {
        u16::try_from(value).ok()
    }
}

fn nullable_text(value: TursoValue) -> Option<String> {
    match value {
        TursoValue::Text(s) => Some(s),
        _ => None,
    }
}

fn fallback_item_for_progress(progress: &WatchProgress) -> MediaItem {
    let tmdb = progress
        .media_id
        .split_once(':')
        .and_then(|(_, id)| id.parse::<u64>().ok());
    MediaItem {
        id: progress.media_id.clone(),
        ids: ExternalIds {
            tmdb,
            imdb: None,
            trakt: None,
        },
        kind: progress.kind,
        title: progress.title.clone(),
        year: None,
        premiered: None,
        overview: String::new(),
        rating: None,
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
        palette: Default::default(),
        progress: Some(progress.clone()),
    }
}

/// Every `watch_progress.media_id` spelling the latest-progress lookup reads
/// for one item (movies: just their id; shows: id + `series:`/`anime:`).
fn progress_id_spellings(media_id: &str, kind: MediaKind) -> Vec<String> {
    if kind == MediaKind::Movie {
        return vec![media_id.to_string()];
    }
    let raw = media_id
        .split_once(':')
        .map(|(_, raw)| raw)
        .unwrap_or(media_id);
    let mut out = vec![media_id.to_string()];
    for spelling in [format!("series:{raw}"), format!("anime:{raw}")] {
        if !out.contains(&spelling) {
            out.push(spelling);
        }
    }
    out
}

async fn attach_progress_to_items(db: &VelvetDb, items: Vec<MediaItem>) -> Result<Vec<MediaItem>> {
    let mut seen = std::collections::HashSet::new();
    // Warm rails merge several feeds; never emit the same id twice.
    let mut out: Vec<MediaItem> = items
        .into_iter()
        .filter(|item| seen.insert(item.id.clone()))
        .collect();
    db.attach_latest_progress(&mut out).await?;
    Ok(out)
}

impl VelvetDb {
    /// Set `progress` on every item from one batched lookup.
    pub async fn attach_latest_progress(&self, items: &mut [MediaItem]) -> Result<()> {
        let keys: Vec<(String, MediaKind)> =
            items.iter().map(|item| (item.id.clone(), item.kind)).collect();
        let progress = self.latest_progress_for_ids(&keys).await?;
        for item in items.iter_mut() {
            if let Some(p) = progress.get(&item.id) {
                item.progress = Some(p.clone());
            }
        }
        Ok(())
    }
}

/// Result of [`VelvetDb::kv_get_fresh`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KvFreshness {
    Fresh(String),
    Stale(String),
    Missing,
}

impl KvFreshness {
    pub fn value(&self) -> Option<&str> {
        match self {
            Self::Fresh(v) | Self::Stale(v) => Some(v),
            Self::Missing => None,
        }
    }
}

fn classify_freshness(
    value: String,
    updated_at: DateTime<Utc>,
    now: DateTime<Utc>,
    max_age_secs: u64,
) -> KvFreshness {
    let age = now.signed_duration_since(updated_at).num_seconds();
    if age >= 0 && (age as u64) < max_age_secs {
        KvFreshness::Fresh(value)
    } else {
        KvFreshness::Stale(value)
    }
}

/// Unparseable timestamps are treated as ancient so the entry counts as stale.
fn parse_timestamp(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

/// Percent at which a title counts as watched: anime episodes end with
/// credits plus a next-episode preview, so 88%; everything else 90%.
pub fn watched_threshold(kind: MediaKind) -> f32 {
    match kind {
        MediaKind::Anime => 88.0,
        MediaKind::Movie | MediaKind::Series => 90.0,
    }
}

/// Mark `progress` watched when it crossed the completion threshold. The
/// `kind_hint` (e.g. the catalog item's kind) wins over the progress row's
/// own kind, since imported anime rows are often stored as `series`.
pub fn normalize_watched(progress: &mut WatchProgress, kind_hint: Option<MediaKind>) {
    let kind = if progress.media_id.starts_with("anime:") {
        MediaKind::Anime
    } else {
        kind_hint.unwrap_or(progress.kind)
    };
    if !progress.watched && progress.percent >= watched_threshold(kind) {
        progress.watched = true;
    }
}

fn item_is_anime(item: &MediaItem) -> bool {
    item.kind == MediaKind::Anime
        || item.id.starts_with("anime:")
        || item.genres.iter().any(|g| g.eq_ignore_ascii_case("anime"))
        || item
            .progress
            .as_ref()
            .is_some_and(|p| p.kind == MediaKind::Anime || p.media_id.starts_with("anime:"))
}

fn empty_warm_rail(section: &str) -> HomeRail {
    let (id, title) = match section {
        "movies" => ("movies-warm", "Movies"),
        "tv" => ("tv-warm", "TV Shows"),
        _ => ("anime-warm", "Anime"),
    };
    HomeRail {
        id: id.into(),
        section: section.into(),
        title: title.into(),
        card_style: CardStyle::Poster,
        items: Vec::new(),
    }
}

fn kind_str(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "movie",
        MediaKind::Series => "series",
        MediaKind::Anime => "anime",
    }
}

fn parse_kind(raw: &str) -> Result<MediaKind> {
    match raw {
        "movie" => Ok(MediaKind::Movie),
        "series" => Ok(MediaKind::Series),
        "anime" => Ok(MediaKind::Anime),
        other => Err(anyhow!("unknown media kind {other:?}")),
    }
}

fn card_style_str(style: CardStyle) -> &'static str {
    match style {
        CardStyle::Poster => "poster",
        CardStyle::Landscape => "landscape",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use velvet_proto::AdaptivePalette;

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_path(name: &str) -> std::path::PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "velvet-db-test-{name}-{}-{nanos}-{n}",
            std::process::id()
        ))
    }

    async fn test_db(name: &str) -> (VelvetDb, std::path::PathBuf) {
        let path = temp_path(name);
        let db = VelvetDb::open(&path).await.unwrap();
        (db, path)
    }

    fn sample_progress(percent: f32, watched: bool) -> WatchProgress {
        WatchProgress {
            media_id: "movie:693134".into(),
            kind: MediaKind::Movie,
            title: "Dune: Part Two".into(),
            season: None,
            episode: None,
            position_secs: 2400.0,
            duration_secs: Some(9960.0),
            percent,
            watched,
            last_played: Utc.with_ymd_and_hms(2025, 2, 3, 4, 5, 6).unwrap(),
        }
    }

    #[tokio::test]
    async fn watch_progress_upsert_is_idempotent_and_read_back() {
        let (db, path) = test_db("progress").await;
        let progress = sample_progress(42.0, false);
        assert_eq!(db.upsert_watch_progress(&progress).await.unwrap(), 1);
        assert_eq!(db.upsert_watch_progress(&progress).await.unwrap(), 0);
        let loaded = db
            .watch_progress("movie:693134", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.percent, 42.0);
        assert!(!loaded.watched);
        assert_eq!(loaded.position_secs, 2400.0);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn catalog_devices_trailer_and_kv_round_trip() {
        let (db, path) = test_db("roundtrip").await;
        let item = MediaItem {
            id: "movie:1".into(),
            ids: ExternalIds {
                tmdb: Some(1),
                imdb: None,
                trakt: None,
            },
            kind: MediaKind::Movie,
            title: "Test Film".into(),
            year: Some(2024),
            premiered: None,
            overview: "overview".into(),
            rating: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: vec!["Drama".into()],
            poster_path: None,
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            palette: AdaptivePalette::default(),
            progress: None,
        };
        db.upsert_catalog_item(&item).await.unwrap();
        assert_eq!(
            db.get_catalog_item("movie:1").await.unwrap().unwrap().title,
            "Test Film"
        );
        assert_eq!(
            db.search_catalog("test", Some(MediaKind::Movie), 10)
                .await
                .unwrap()
                .len(),
            1
        );

        let device = DeviceProfile::fire_tv_aftdct31("tv-1");
        db.register_device(&device).await.unwrap();
        assert_eq!(
            db.get_device("tv-1").await.unwrap().unwrap().model,
            "AFTDCT31"
        );

        let trailer = TrailerResponse {
            youtube_key: "abc".into(),
            stream_url: Some("https://example.invalid/video.mp4".into()),
            mime_type: Some("video/mp4".into()),
            width: Some(1920),
            height: Some(1080),
            title: Some("Trailer".into()),
        };
        db.cache_trailer("movie:1", &trailer).await.unwrap();
        assert_eq!(
            db.cached_trailer("movie:1")
                .await
                .unwrap()
                .unwrap()
                .youtube_key,
            "abc"
        );

        db.kv_set("hello", "world").await.unwrap();
        assert_eq!(db.kv_get("hello").await.unwrap().as_deref(), Some("world"));
        let _ = std::fs::remove_file(path);
    }

    fn create_redlight_fixture(path: &Path) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE watched (
                db_type text,
                media_id text,
                season integer,
                episode integer,
                last_played text,
                title text
            );
            CREATE TABLE progress (
                db_type text,
                media_id text,
                season integer,
                episode integer,
                resume_point text,
                curr_time text,
                last_played text,
                resume_id integer,
                title text
            );
            INSERT INTO watched VALUES
                ('movie', '693134', '', '', '2025-02-03 04:05:06', 'Dune: Part Two'),
                ('episode', '83867', 1, 12, '2025-02-04 04:05:06', 'Andor');
            INSERT INTO progress VALUES
                ('episode', '83867', 1, 3, '42.5', '1530', '2025-02-05 04:05:06', 17, 'Andor'),
                ('tvshow', '95396', '', '', '0.51', '1224', '2025-02-06 04:05:06', 18, 'Severance'),
                ('movie', '414906', '', '', '97.0', '9000', '2025-02-07 04:05:06', 19, 'The Batman');
            "#,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn redlight_importer_merges_exact_schema_idempotently() {
        let redlight_path = temp_path("redlight-watched.db");
        create_redlight_fixture(&redlight_path);
        let (db, db_path) = test_db("import").await;

        let stats = db.import_redlight_watched_db(&redlight_path).await.unwrap();
        assert_eq!(stats.watched_rows, 2);
        assert_eq!(stats.progress_rows, 3);
        assert_eq!(stats.merged_rows, 5);
        assert_eq!(stats.upserted_rows, 5);
        assert_eq!(stats.skipped_rows, 0);

        let movie = db
            .watch_progress("movie:693134", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(movie.kind, MediaKind::Movie);
        assert!(movie.watched);
        assert_eq!(movie.percent, 100.0);

        let episode = db
            .watch_progress("series:83867", Some(1), Some(3))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(episode.kind, MediaKind::Series);
        assert_eq!(episode.position_secs, 1530.0);
        assert_eq!(episode.percent, 42.5);
        assert!(!episode.watched);

        let show = db
            .watch_progress("series:95396", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(show.percent, 51.0);

        let batman = db
            .watch_progress("movie:414906", None, None)
            .await
            .unwrap()
            .unwrap();
        assert!(batman.watched);

        let second = db.import_redlight_watched_db(&redlight_path).await.unwrap();
        assert_eq!(second.merged_rows, 5);
        assert_eq!(second.upserted_rows, 0);

        let _ = std::fs::remove_file(redlight_path);
        let _ = std::fs::remove_file(db_path);
    }

    #[tokio::test]
    async fn home_snapshot_has_landscape_continue_and_warm_rails_quickly() {
        let (db, path) = test_db("home").await;
        db.upsert_watch_progress(&sample_progress(42.0, false))
            .await
            .unwrap();
        let mut watched = sample_progress(100.0, true);
        watched.media_id = "movie:watched".into();
        db.upsert_watch_progress(&watched).await.unwrap();
        let mut done = sample_progress(96.0, false);
        done.media_id = "movie:done".into();
        db.upsert_watch_progress(&done).await.unwrap();

        let item = fallback_item_for_progress(&sample_progress(42.0, false));
        let rail = HomeRail {
            id: "movies-warm".into(),
            section: "movies".into(),
            title: "Movies".into(),
            card_style: CardStyle::Poster,
            items: vec![item],
        };
        db.upsert_home_rail(&rail, 0).await.unwrap();

        let snapshot = db.build_home_snapshot("Test Brain").await.unwrap();
        assert_eq!(snapshot.rails.len(), 6);
        assert_eq!(snapshot.rails[0].id, "continue-movies");
        assert_eq!(snapshot.rails[0].card_style, CardStyle::Landscape);
        assert_eq!(snapshot.rails[0].items.len(), 1);
        assert_eq!(snapshot.rails[0].items[0].id, "movie:693134");
        assert_eq!(snapshot.rails[3].section, "movies");
        assert_eq!(snapshot.rails[3].items.len(), 1);
        assert_eq!(snapshot.rails[4].title, "TV Shows");
        assert_eq!(snapshot.rails[5].title, "Anime");

        for _ in 0..3 {
            let _ = db.build_home_snapshot("Test Brain").await.unwrap();
        }
        let start = std::time::Instant::now();
        let _ = db.build_home_snapshot("Test Brain").await.unwrap();
        assert!(
            start.elapsed().as_millis() < 5,
            "home snapshot took {:?}",
            start.elapsed()
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn concurrent_queries_and_writes_do_not_panic_under_load() {
        let (db, path) = test_db("concurrent-load").await;
        db.upsert_watch_progress(&sample_progress(45.0, false))
            .await
            .unwrap();
        let mut tasks = Vec::new();
        for i in 0..16 {
            let db = db.clone();
            tasks.push(tokio::spawn(async move {
                let profile = DeviceProfile::fire_tv_aftdct31(format!("tv-{i}"));
                db.register_device(&profile).await.unwrap();
                let snap = db.build_home_snapshot("Concurrent Brain").await.unwrap();
                assert!(!snap.rails.is_empty());
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let _ = std::fs::remove_file(path);
    }

    fn episode_progress(
        media_id: &str,
        kind: MediaKind,
        season: u16,
        episode: u16,
        percent: f32,
        watched: bool,
        day: u32,
    ) -> WatchProgress {
        WatchProgress {
            media_id: media_id.into(),
            kind,
            title: "Show".into(),
            season: Some(season),
            episode: Some(episode),
            position_secs: 600.0,
            duration_secs: Some(1440.0),
            percent,
            watched,
            last_played: Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0).unwrap(),
        }
    }

    #[tokio::test]
    async fn continue_watching_skips_stale_rows_superseded_by_newer_episodes() {
        let (db, path) = test_db("cw-stale").await;
        // Edgerunners-style history: S2E1 abandoned at 60%, then later episodes watched.
        db.upsert_watch_progress(&episode_progress("series:105248", MediaKind::Series, 2, 1, 60.0, false, 1))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress("series:105248", MediaKind::Series, 1, 10, 100.0, true, 20))
            .await
            .unwrap();
        // A different show whose newest row is genuinely in progress stays.
        db.upsert_watch_progress(&episode_progress("series:1", MediaKind::Series, 1, 1, 100.0, true, 2))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress("series:1", MediaKind::Series, 1, 2, 40.0, false, 3))
            .await
            .unwrap();
        let snapshot = db.build_home_snapshot("Test").await.unwrap();
        let tv = snapshot.rails.iter().find(|r| r.id == "continue-tv").unwrap();
        let ids: Vec<&str> = tv.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["series:1"]);
        assert_eq!(tv.items[0].progress.as_ref().unwrap().episode, Some(2));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn anime_counts_as_watched_at_88_percent_and_stays_out_of_continue_tv() {
        let (db, path) = test_db("cw-anime").await;
        db.upsert_watch_progress(&episode_progress("anime:260463", MediaKind::Anime, 1, 3, 88.6, false, 5))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress("anime:30", MediaKind::Anime, 1, 4, 60.0, false, 6))
            .await
            .unwrap();
        // Live-action at 89% is still in progress (90% threshold).
        db.upsert_watch_progress(&episode_progress("series:7", MediaKind::Series, 1, 1, 89.0, false, 7))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress("series:8", MediaKind::Series, 1, 1, 91.0, false, 8))
            .await
            .unwrap();
        let snapshot = db.build_home_snapshot("Test").await.unwrap();
        let rail = |id: &str| -> Vec<String> {
            snapshot
                .rails
                .iter()
                .find(|r| r.id == id)
                .unwrap()
                .items
                .iter()
                .map(|i| i.id.clone())
                .collect()
        };
        assert_eq!(rail("continue-anime"), ["anime:30"]);
        assert_eq!(rail("continue-tv"), ["series:7"]);

        let done = db
            .watch_progress("anime:260463", Some(1), Some(3))
            .await
            .unwrap()
            .unwrap();
        assert!(done.watched, "anime episode at 88.6% must count as watched");
        let mut imported = episode_progress("series:9", MediaKind::Series, 1, 1, 88.5, false, 9);
        normalize_watched(&mut imported, None);
        assert!(!imported.watched);
        normalize_watched(&mut imported, Some(MediaKind::Anime));
        assert!(imported.watched);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn latest_media_progress_is_series_aware() {
        let (db, path) = test_db("latest-progress").await;
        db.upsert_watch_progress(&episode_progress("series:42", MediaKind::Series, 1, 1, 100.0, true, 1))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress("series:42", MediaKind::Series, 1, 2, 30.0, false, 4))
            .await
            .unwrap();
        assert!(db.watch_progress("series:42", None, None).await.unwrap().is_none());
        let latest = db
            .latest_media_progress("series:42", MediaKind::Series)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((latest.season, latest.episode), (Some(1), Some(2)));
        // An anime-kind catalog id still finds history stored under series:<id>.
        let via_anime = db
            .latest_media_progress("anime:42", MediaKind::Anime)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(via_anime.episode, Some(2));
        db.upsert_watch_progress(&sample_progress(42.0, false)).await.unwrap();
        assert!(db
            .latest_media_progress("movie:693134", MediaKind::Movie)
            .await
            .unwrap()
            .is_some());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn batched_progress_matches_single_lookups_in_one_query() {
        let (db, path) = test_db("batched-progress").await;
        db.upsert_watch_progress(&episode_progress("series:42", MediaKind::Series, 1, 1, 100.0, true, 1))
            .await
            .unwrap();
        db.upsert_watch_progress(&episode_progress("series:42", MediaKind::Series, 1, 2, 30.0, false, 4))
            .await
            .unwrap();
        // Anime finished at 88.6% stored as series: must normalize to watched.
        db.upsert_watch_progress(&episode_progress("series:77", MediaKind::Series, 1, 3, 88.6, false, 6))
            .await
            .unwrap();
        db.upsert_watch_progress(&sample_progress(42.0, false)).await.unwrap();
        // 120 items with no history: batch must still answer in one call.
        let mut keys: Vec<(String, MediaKind)> = (0..120)
            .map(|i| (format!("movie:{}", 900_000 + i), MediaKind::Movie))
            .collect();
        keys.push(("series:42".into(), MediaKind::Series));
        keys.push(("anime:42".into(), MediaKind::Anime));
        keys.push(("anime:77".into(), MediaKind::Anime));
        keys.push(("movie:693134".into(), MediaKind::Movie));
        let batch = db.latest_progress_for_ids(&keys).await.unwrap();
        assert_eq!(batch.len(), 4);
        for (id, kind) in &keys {
            let single = db.latest_media_progress(id, *kind).await.unwrap();
            let key = |p: &WatchProgress| {
                (p.media_id.clone(), p.season, p.episode, p.watched, p.percent.to_bits(), p.last_played)
            };
            assert_eq!(batch.get(id).map(key), single.as_ref().map(key), "{id} batch/single mismatch");
        }
        assert_eq!(batch["anime:42"].episode, Some(2));
        assert!(batch["anime:77"].watched);
        assert!(db.latest_progress_for_ids(&[]).await.unwrap().is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn kv_get_fresh_classifies_by_age() {
        let (db, path) = test_db("kv-fresh").await;
        assert_eq!(db.kv_get_fresh("missing", 60).await.unwrap(), KvFreshness::Missing);
        db.kv_set("k", "v").await.unwrap();
        assert_eq!(db.kv_get_fresh("k", 3600).await.unwrap(), KvFreshness::Fresh("v".into()));
        assert_eq!(db.kv_get_fresh("k", 0).await.unwrap(), KvFreshness::Stale("v".into()));
        let now = Utc::now();
        let old = now - chrono::Duration::hours(13);
        assert_eq!(
            classify_freshness("x".into(), old, now, 12 * 3600),
            KvFreshness::Stale("x".into())
        );
        assert_eq!(
            classify_freshness("x".into(), old, now, 30 * 24 * 3600).value(),
            Some("x")
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn trailer_entry_and_enrollment_round_trip() {
        let (db, path) = test_db("trailer-enroll").await;
        let trailer = TrailerResponse {
            youtube_key: "abc".into(),
            stream_url: None,
            mime_type: None,
            width: None,
            height: None,
            title: None,
        };
        db.cache_trailer("movie:1", &trailer).await.unwrap();
        let (cached, fetched_at) = db.cached_trailer_entry("movie:1").await.unwrap().unwrap();
        assert_eq!(cached.youtube_key, "abc");
        assert!(Utc::now().signed_duration_since(fetched_at).num_seconds() < 60);

        assert!(!db.is_token_enrolled("hash").await.unwrap());
        db.enroll_device("hash", "Living Room", Some("node123")).await.unwrap();
        assert!(db.is_token_enrolled("hash").await.unwrap());
        assert_eq!(db.enrolled_iroh_peers().await.unwrap(), ["node123"]);
        let _ = std::fs::remove_file(path);
    }
}
