//! Task-local viewer for personal data. A request enters this scope after Brain
//! has resolved its audience. Scope is lexical, including across await points.
//! Spawned tasks don't inherit it: carry the id and enter a new scope there.
//! Unscoped callers (old clients and household import jobs) retain Everyone.

use std::{
    collections::HashMap,
    future::Future,
    ops::{Deref, DerefMut},
};

use crate::sqlite::Connection;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::{HOUSEHOLD_VIEWER, VelvetDb, profiles::StoredProfile, saved, write};

pub const GUEST: &str = "guest";

/// Evidence for a report with no playback or viewer ID. Only a current,
/// unambiguous lease can identify a viewer. A retired owner must not fall
/// through to a new room default.
#[derive(Debug, PartialEq, Eq)]
pub enum LegacyPlay {
    Unknown,
    Current {
        playback_id: String,
        device: Option<String>,
    },
    Ambiguous,
    Superseded,
}

/// A temporary rejection key, never a source of viewer identity. Domain
/// separation keeps device names distinct from LAN addresses. The prefix
/// puts these outside the wire format's 64-byte playback ID limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestMarker {
    pub(crate) key: String,
    // Only the opaque key is stored. The fingerprint lets a broad lookup
    // check the specific play it recovered, even without Brain's RAM cache.
    pub(crate) scope: GuestScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GuestScope {
    Device(String),
    Peer(String),
    Playback,
}

impl GuestMarker {
    fn new(brain: &str, kind: &str, value: &str, scope: GuestScope) -> Self {
        let digest = Sha256::digest(format!("{brain}\0{kind}\0{value}"));
        Self {
            key: format!("guest:{digest:x}"),
            scope,
        }
    }

    pub fn device(brain: &str, device: &str) -> Self {
        Self::new(brain, "device", device, GuestScope::Device(brain.into()))
    }

    pub fn peer(brain: &str, peer: std::net::IpAddr) -> Self {
        Self::new(
            brain,
            "peer",
            &peer.to_string(),
            GuestScope::Peer(brain.into()),
        )
    }

    pub fn muted_play(brain: &str, playback_id: &str) -> Self {
        Self::new(brain, "muted", playback_id, GuestScope::Playback)
    }

    /// A second TV at the same address can still identify itself by device.
    pub(crate) fn muted_device_play(brain: &str, playback_id: &str) -> Self {
        Self::new(brain, "muted-device", playback_id, GuestScope::Playback)
    }
}

tokio::task_local! {
    static VIEWER: String;
}

pub(super) fn managed(id: &str) -> bool {
    id == HOUSEHOLD_VIEWER || id.starts_with("profile:") || id.starts_with("viewer:")
}

pub fn current() -> String {
    VIEWER
        .try_with(Clone::clone)
        .unwrap_or_else(|_| HOUSEHOLD_VIEWER.into())
}

pub fn scope<F: Future>(id: String, future: F) -> impl Future<Output = F::Output> {
    VIEWER.scope(id, future)
}

/// Partition private caches at the same boundary as the SQL primary key.
/// Ordinary read/write lock guards expose only the current viewer's records.
/// A cache miss is read-only and never allocates a partition. Startup,
/// identity changes and linking shared catalog aliases use explicit access.
#[derive(Default)]
pub(super) struct ByViewer<T> {
    entries: HashMap<String, T>,
    empty: T,
}

impl<T: Default> ByViewer<T> {
    pub(super) fn for_id(&mut self, id: String) -> &mut T {
        self.entries.entry(id).or_default()
    }

    pub(super) fn every_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.values_mut()
    }

    pub(super) fn viewers(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    fn retire(&mut self, id: &str, replacement: Option<&str>) {
        if let Some(entry) = self.entries.remove(id)
            && let Some(new) = replacement
        {
            self.entries.insert(new.to_string(), entry);
        }
    }
}

impl<T> Deref for ByViewer<T> {
    type Target = T;
    fn deref(&self) -> &T {
        VIEWER
            .try_with(|id| self.entries.get(id))
            .unwrap_or_else(|_| self.entries.get(HOUSEHOLD_VIEWER))
            .unwrap_or(&self.empty)
    }
}

impl<T: Default> DerefMut for ByViewer<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.for_id(current())
    }
}

pub(super) const PROGRESS: &str = r#"
CREATE TABLE IF NOT EXISTS watch_progress (
    viewer_id TEXT NOT NULL DEFAULT 'household',
    media_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    season INTEGER NOT NULL DEFAULT -1,
    episode INTEGER NOT NULL DEFAULT -1,
    position_secs REAL NOT NULL DEFAULT 0,
    duration_secs REAL,
    percent REAL NOT NULL DEFAULT 0,
    watched INTEGER NOT NULL DEFAULT 0,
    timer_stopped INTEGER NOT NULL DEFAULT 0,
    last_played TEXT NOT NULL,
    PRIMARY KEY (viewer_id, media_id, season, episode)
);
DROP INDEX IF EXISTS idx_watch_progress_continue;
CREATE INDEX IF NOT EXISTS idx_watch_progress_media_played
    ON watch_progress(media_id, last_played DESC);
"#;

pub(super) const TOMBSTONES: &str = r#"
CREATE TABLE IF NOT EXISTS history_tombstones (
    viewer_id TEXT NOT NULL DEFAULT 'household',
    title_key TEXT NOT NULL,
    cleared_through TEXT NOT NULL,
    removal_id TEXT,
    PRIMARY KEY (viewer_id, title_key)
);
"#;

async fn has_viewer(conn: &Connection, table: &str) -> Result<bool> {
    let mut columns = conn
        .query(format!("PRAGMA table_info({table})"), ())
        .await?;
    while let Some(row) = columns.next().await? {
        if row.get::<String>(1)? == "viewer_id" {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Upgrade primary keys in the schema transaction. Types and column order
/// have changed across old installations, so copy named columns explicitly.
async fn rebuild(conn: &Connection, table: &str, schema: &str, columns: &str) -> Result<bool> {
    if has_viewer(conn, table).await? {
        return Ok(false);
    }
    conn.execute_batch(format!(
        "ALTER TABLE {table} RENAME TO old_{table};
         {schema}
         INSERT INTO {table} ({columns}) SELECT {columns} FROM old_{table};
         DROP TABLE old_{table};"
    ))
    .await
    .with_context(|| format!("upgrading {table} to viewer ownership"))?;
    // An old index may have retained its name until DROP TABLE.
    conn.execute_batch(schema).await?;
    Ok(true)
}

pub(super) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS retired_viewers (digest BLOB PRIMARY KEY);")
        .await?;
    if !has_viewer(conn, "history_removals").await? {
        conn.execute(
            "ALTER TABLE history_removals ADD COLUMN viewer_id TEXT NOT NULL DEFAULT 'household'",
            (),
        )
        .await?;
    }
    rebuild(
        conn,
        "history_tombstones",
        TOMBSTONES,
        "title_key, cleared_through, removal_id",
    )
    .await?;
    rebuild(
        conn,
        "saved_items",
        saved::SCHEMA,
        "canonical_key, media_id, kind, title, work_id, saved_at",
    )
    .await?;
    if rebuild(
        conn,
        "watch_progress",
        PROGRESS,
        &format!("{}, timer_stopped", super::PROGRESS_COLS),
    )
    .await?
    {
        // Older named viewers only have a position on the lease. A new
        // lease carries that position but clears receipt_at until the next
        // report. Keep positive carries at the Brain's acquisition time.
        // Resolve display data from shared metadata, never Everyone's history.
        conn.execute(
            r#"INSERT INTO watch_progress (viewer_id, media_id, kind, title, season, episode,
                                           position_secs, last_played, timer_stopped)
               SELECT p.viewer_id,
                      CASE WHEN p.title_key LIKE 'show:%' THEN 'series:' || substr(p.title_key, 6)
                           ELSE p.title_key END,
                      CASE WHEN p.title_key LIKE 'movie:%' THEN 'movie'
                           WHEN a.media_kind IN ('movie','series','anime') THEN a.media_kind
                           WHEN f.media_kind IN ('movie','series','anime') THEN f.media_kind
                           WHEN w.entity_kind = 'movie' OR w.domain = 'movie' THEN 'movie'
                           WHEN w.domain = 'anime' OR p.title_key LIKE 'al:%' THEN 'anime'
                           WHEN c.kind IN ('movie','series','anime') THEN c.kind
                           WHEN w.domain = 'tv' OR p.title_key LIKE 'show:%'
                                OR p.season_num >= 0 OR p.unit_num >= 0 THEN 'series'
                           ELSE 'movie' END,
                      COALESCE(NULLIF(a.title,''), NULLIF(f.title,''),
                               CASE WHEN json_valid(c.payload) THEN NULLIF(json_extract(c.payload,'$.title'),'') END,
                               NULLIF(w.canonical_title,''), p.title_key),
                      p.season_num, p.unit_num, p.position_secs, COALESCE(p.receipt_at, p.acquired_at),
                      p.timer_bookmark_secs IS NOT NULL
               FROM playheads AS p
               LEFT JOIN adapter_items AS a ON p.title_key LIKE 'adapter:%' AND a.item_uid = substr(p.title_key, 9)
               LEFT JOIN local_files AS f ON p.title_key LIKE 'local:%' AND f.file_id = substr(p.title_key, 7)
               LEFT JOIN entity_aliases AS e ON e.namespace='legacy' AND e.entity_kind='work' AND e.external_id=p.title_key
               LEFT JOIN works AS w ON w.work_id = CASE WHEN p.title_key LIKE 'work:%'
                    THEN CAST(substr(p.title_key, 6) AS INTEGER) ELSE e.work_id END
               LEFT JOIN catalog_items AS c ON c.id = CASE WHEN p.title_key LIKE 'show:%'
                    THEN 'series:' || substr(p.title_key, 6) ELSE p.title_key END
               WHERE p.viewer_id LIKE 'viewer:%' AND p.position_secs IS NOT NULL
                 AND (p.receipt_at IS NOT NULL OR p.position_secs > 0)"#,
            (),
        )
        .await
        .context("preserving named viewer lease positions")?;
    }
    Ok(())
}

fn digest(id: &str) -> Vec<u8> {
    Sha256::digest(id.as_bytes()).to_vec()
}

/// Call under the writer gate. A request that began before a delete or
/// import must not recreate personal rows once the identity is gone.
pub(crate) async fn writable(conn: &Connection, id: &str) -> Result<()> {
    if id == HOUSEHOLD_VIEWER {
        return Ok(());
    }
    ensure!(
        !id.trim().is_empty() && id != GUEST,
        "temporary audience cannot save personal data"
    );
    let mut rows = conn
        .prepare_cached("SELECT 1 FROM retired_viewers WHERE digest = ?1")
        .await?
        .query((digest(id),))
        .await?;
    ensure!(rows.next().await?.is_none(), "viewer no longer active");
    Ok(())
}

enum Retirement<'a> {
    Delete { brain: &'a str },
    Move(&'a str),
    Import(&'a StoredProfile),
}

impl VelvetDb {
    /// A device using an old local viewer name must never re-create the
    /// identity after an explicit import.
    pub async fn viewer_retired(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .prepare_cached("SELECT 1 FROM retired_viewers WHERE digest = ?1")
            .await?
            .query((digest(id),))
            .await?;
        Ok(rows.next().await?.is_some())
    }

    /// Use the same Brain fingerprint as legacy reports so an offline TV's
    /// last update cannot fall through to the next viewer after deletion.
    pub async fn delete_viewer_data(&self, id: &str, brain: &str) -> Result<()> {
        self.retire_viewer(id, Retirement::Delete { brain }).await
    }

    /// Transfer an imported phone name to a fresh, never reused profile.
    /// An existing target fails the entire transaction rather than merging.
    pub async fn move_viewer_data(&self, old: &str, new: &str) -> Result<()> {
        self.retire_viewer(old, Retirement::Move(new)).await
    }

    /// Create a profile and transfer the legacy viewer in the same commit.
    /// A collision or failed transfer leaves the old viewer entirely intact.
    pub async fn import_viewer_profile(&self, profile: &StoredProfile, legacy: &str) -> Result<()> {
        self.retire_viewer(legacy, Retirement::Import(profile))
            .await
    }

    async fn retire_viewer(&self, id: &str, action: Retirement<'_>) -> Result<()> {
        let replacement = match action {
            Retirement::Delete { .. } => None,
            Retirement::Move(new) => Some(new),
            Retirement::Import(profile) => Some(profile.profile.id.as_str()),
        };
        ensure!(
            id.starts_with("profile:") || id.starts_with("viewer:"),
            "expected personal viewer"
        );
        let conn = self.lock_write_conn().await?;
        if let Some(new) = replacement {
            ensure!(
                id.starts_with("viewer:") && new.starts_with("profile:"),
                "expected viewer to profile import"
            );
            writable(&conn, id).await?;
            writable(&conn, new).await?;
        }
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let result: Result<()> = async {
            if let Retirement::Import(profile) = action {
                crate::profiles::insert_import(&conn, profile).await?;
            }
            conn.execute("INSERT OR IGNORE INTO retired_viewers (digest) VALUES (?1)", (digest(id),)).await?;
            if let Retirement::Delete { brain } = action {
                self.guard_deleted_viewer(&conn, id, brain).await?;
                // Retain only the opaque playback IDs for late identified reports.
                conn.execute("UPDATE playhead_retired SET viewer_id = '', title_key = '', season_num = -1, unit_num = -1,
                      owner_device = NULL, owner_peer = NULL, owner_name = '', last_event_seq = NULL
                      WHERE viewer_id = ?1", (id,)).await?;
                conn.execute("INSERT OR REPLACE INTO playhead_retired (playback_id, viewer_id, title_key, season_num, unit_num, retired_at)
                      SELECT playback_id, '', '', -1, -1, ?2 FROM playheads WHERE viewer_id = ?1",
                     (id, chrono::Utc::now().to_rfc3339())).await?;
            }
            for table in ["watch_progress", "watch_receipts", "history_tombstones",
                          "history_removals", "saved_items", "part_bookmarks", "playheads", "playhead_retired"] {
                if let Some(new) = replacement {
                    let mut present = conn.query(format!("SELECT 1 FROM {table} WHERE viewer_id = ?1 LIMIT 1"), (new,)).await?;
                    ensure!(present.next().await?.is_none(), "profile already has personal data");
                    drop(present);
                    conn.execute(format!("UPDATE {table} SET viewer_id = ?2 WHERE viewer_id = ?1"), (id, new)).await?;
                } else {
                    conn.execute(format!("DELETE FROM {table} WHERE viewer_id = ?1"), (id,)).await?;
                }
            }
            crate::profiles::retire(&conn, id, replacement).await?;
            crate::pins::retire(&conn, id, replacement).await?;
            Ok(())
        }.await;
        if let Err(err) = result {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(err);
        }
        self.commit_and_publish(&conn, "retiring viewer", || {
            let mut progress = write(&self.cache.progress);
            let mut timers = write(&self.cache.timer_stops);
            let mut tombstones = write(&self.cache.tombstones);
            let mut saved = write(&self.cache.saved);
            progress.retire(id, replacement);
            timers.retire(id, replacement);
            tombstones.retire(id, replacement);
            saved.retire(id, replacement);
        })
        .await
    }
}

#[cfg(test)]
mod tests;
