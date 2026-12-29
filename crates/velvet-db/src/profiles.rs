//! The personal data tables use the stable viewer key, never a display name.
//! Everyone keeps the pre-profile data and playback preferences in place.
use crate::sqlite::Connection;
use anyhow::Result;

pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS household_profiles (
            id TEXT PRIMARY KEY NOT NULL, name_key TEXT NOT NULL UNIQUE, data TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS profile_pins (
            profile_id TEXT PRIMARY KEY NOT NULL, salt TEXT NOT NULL, hash TEXT NOT NULL,
            pin_len INTEGER NOT NULL, iterations INTEGER NOT NULL, updated_at TEXT NOT NULL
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
    if let Some(new) = new {
        conn.execute(
            "UPDATE profile_pins SET profile_id=?2 WHERE profile_id=?1",
            (old, new),
        )
        .await?;
    } else {
        conn.execute("DELETE FROM profile_pins WHERE profile_id=?1", [old])
            .await?;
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

/// Private brain storage only. Never embed this in a wire response or stored profile JSON.
#[derive(Clone)]
pub struct StoredPin {
    pub profile_id: String,
    pub salt: String,
    pub hash: String,
    pub pin_len: u8,
    pub iterations: u32,
    pub updated_at: String,
}

impl std::fmt::Debug for StoredPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredPin")
            .field("profile_id", &self.profile_id)
            .field("salt", &"[REDACTED]")
            .field("hash", &"[REDACTED]")
            .field("pin_len", &self.pin_len)
            .field("iterations", &self.iterations)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl VelvetDb {
    pub async fn profile_pin(&self, profile_id: &str) -> Result<Option<StoredPin>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn.query("SELECT salt,hash,pin_len,iterations,updated_at FROM profile_pins WHERE profile_id=?1", [profile_id]).await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        Ok(Some(StoredPin {
            profile_id: profile_id.into(),
            salt: row.get(0)?,
            hash: row.get(1)?,
            pin_len: row.get::<i64>(2)?.try_into()?,
            iterations: row.get::<i64>(3)?.try_into()?,
            updated_at: row.get(4)?,
        }))
    }

    pub async fn set_profile_pin(&self, pin: &StoredPin) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &pin.profile_id).await?;
        conn.execute(
            "INSERT INTO profile_pins(profile_id,salt,hash,pin_len,iterations,updated_at)
            VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(profile_id) DO UPDATE SET
            salt=excluded.salt,hash=excluded.hash,pin_len=excluded.pin_len,
            iterations=excluded.iterations,updated_at=excluded.updated_at",
            (
                pin.profile_id.as_str(),
                pin.salt.as_str(),
                pin.hash.as_str(),
                i64::from(pin.pin_len),
                i64::from(pin.iterations),
                pin.updated_at.as_str(),
            ),
        )
        .await?;
        Ok(())
    }

    pub async fn clear_profile_pin(&self, profile_id: &str) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        Ok(conn
            .execute("DELETE FROM profile_pins WHERE profile_id=?1", [profile_id])
            .await?
            != 0)
    }

    pub async fn profile_pin_summaries(&self) -> Result<Vec<(String, u8)>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT profile_id,pin_len FROM profile_pins ORDER BY profile_id",
                (),
            )
            .await?;
        let mut summaries = Vec::new();
        while let Some(row) = rows.next().await? {
            summaries.push((row.get(0)?, row.get::<i64>(1)?.try_into()?));
        }
        Ok(summaries)
    }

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
        self.write_tx("saving profile", async |conn| {
            viewer::writable(conn, &data.profile.id).await?;
            conn.execute(
                "INSERT INTO household_profiles (id,name_key,data) VALUES (?1,?2,?3)
            ON CONFLICT(id) DO UPDATE SET name_key=excluded.name_key,data=excluded.data",
                data.values()?,
            )
            .await?;
            if data.profile.is_kids {
                conn.execute(
                    "DELETE FROM profile_pins WHERE profile_id=?1",
                    [data.profile.id.as_str()],
                )
                .await?;
            }
            Ok(())
        })
        .await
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
