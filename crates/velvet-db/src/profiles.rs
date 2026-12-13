//! The personal data tables use the stable viewer key, never a display name.
//! Everyone keeps the pre-profile data and playback preferences in place.
use anyhow::Result;
use turso::Connection;

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS household_profiles (
            id TEXT PRIMARY KEY NOT NULL, name_key TEXT NOT NULL UNIQUE, data TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS profile_defaults (
            device_id TEXT PRIMARY KEY NOT NULL, viewer_id TEXT NOT NULL
        );",
    )
    .await?;
    Ok(())
}

/// Called by the personal-data retirement transaction before publishing caches.
pub(crate) async fn retire(conn: &Connection, old: &str, new: Option<&str>) -> Result<()> {
    for table in ["profile_defaults", "radar_requests", "radar_results"] {
        if let Some(new) = new {
            conn.execute(
                format!("UPDATE {table} SET viewer_id=?2 WHERE viewer_id=?1"),
                (old, new),
            )
            .await?;
        } else {
            conn.execute(format!("DELETE FROM {table} WHERE viewer_id=?1"), [old])
                .await?;
        }
    }
    let prefix = viewer_key(old, "");
    if let Some(new) = new {
        conn.execute("UPDATE brain_kv SET key=?2 || substr(key,length(?1)+1) WHERE substr(key,1,length(?1))=?1", (prefix,viewer_key(new,""))).await?;
    } else {
        conn.execute(
            "DELETE FROM brain_kv WHERE substr(key,1,length(?1))=?1",
            [prefix],
        )
        .await?;
    }
    conn.execute("DELETE FROM household_profiles WHERE id=?1", [old])
        .await?;
    Ok(())
}

use crate::{VelvetDb, viewer};
use serde::{Deserialize, Serialize};
use velvet_proto::PlaybackPrefs;
use velvet_proto::profiles::{EVERYONE, Profile};

/// Language preferences live alongside the rest of the player settings.
/// Everyone continues to use the original playback key until the first edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredProfile {
    pub profile: Profile,
    pub playback: PlaybackPrefs,
}

impl StoredProfile {
    fn values(&self) -> Result<(String, String, String)> {
        Ok((
            self.profile.id.clone(),
            self.profile.name.to_lowercase(),
            serde_json::to_string(self)?,
        ))
    }

    pub fn with_playback(mut self, prefs: PlaybackPrefs) -> Self {
        self.profile.audio_language = match prefs.audio_lang.as_str() {
            "original" | "device_default" => None,
            lang => Some(lang.to_owned()),
        };
        self.profile.subtitle_language =
            (prefs.subtitle_lang != "device_default").then(|| prefs.subtitle_lang.clone());
        self.playback = prefs;
        self
    }
}

/// A legacy import must create its own row, never replace an existing profile.
/// The caller owns the personal-data retirement transaction and writer gate.
pub(crate) async fn insert_import(conn: &Connection, data: &StoredProfile) -> Result<()> {
    conn.execute(
        "INSERT INTO household_profiles (id,name_key,data) VALUES (?1,?2,?3)",
        data.values()?,
    )
    .await?;
    Ok(())
}

impl VelvetDb {
    pub async fn stored_profiles(&self) -> Result<Vec<StoredProfile>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query("SELECT data FROM household_profiles ORDER BY name_key", ())
            .await?;
        let mut profiles = Vec::new();
        while let Some(row) = rows.next().await? {
            profiles.push(serde_json::from_str(&row.get::<String>(0)?)?);
        }
        Ok(profiles)
    }

    pub async fn stored_profile(&self, id: &str) -> Result<Option<StoredProfile>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query("SELECT data FROM household_profiles WHERE id=?1", [id])
            .await?;
        if let Some(row) = rows.next().await? {
            return Ok(Some(serde_json::from_str(&row.get::<String>(0)?)?));
        }
        Ok(None)
    }

    pub async fn store_profile(&self, data: &StoredProfile) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &data.profile.id).await?;
        conn.execute(
            "INSERT INTO household_profiles (id,name_key,data) VALUES (?1,?2,?3)
            ON CONFLICT(id) DO UPDATE SET name_key=excluded.name_key,data=excluded.data",
            data.values()?,
        )
        .await?;
        Ok(())
    }

    pub async fn profile_defaults(&self) -> Result<Vec<(String, String)>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query("SELECT device_id,viewer_id FROM profile_defaults", ())
            .await?;
        let mut pairs = Vec::new();
        while let Some(row) = rows.next().await? {
            pairs.push((row.get(0)?, row.get(1)?));
        }
        Ok(pairs)
    }

    pub async fn set_profile_default(&self, device: &str, id: &str) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        if id == EVERYONE {
            conn.execute("DELETE FROM profile_defaults WHERE device_id=?1", [device])
                .await?;
        } else {
            viewer::writable(&conn, id).await?;
            anyhow::ensure!(
                conn.execute(
                    "INSERT INTO profile_defaults(device_id,viewer_id)
                SELECT ?1,id FROM household_profiles WHERE id=?2
                    AND EXISTS (SELECT 1 FROM devices WHERE device_id=?1)
                ON CONFLICT(device_id) DO UPDATE SET viewer_id=excluded.viewer_id",
                    (device, id)
                )
                .await?
                    == 1,
                "profile or TV not available"
            );
        }
        Ok(())
    }

    pub async fn set_viewer_preference(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        let id = viewer::current();
        viewer::writable(&conn, &id).await?;
        conn.execute(
            "INSERT INTO brain_kv(key,value,updated_at) VALUES (?1,?2,?3)
            ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
            (viewer_key(&id, key), value, chrono::Utc::now().to_rfc3339()),
        )
        .await?;
        Ok(())
    }
}

pub fn viewer_key(id: &str, key: &str) -> String {
    if id == EVERYONE {
        key.to_owned()
    } else {
        format!("personal:{}:{id}:{key}", id.len())
    }
}
