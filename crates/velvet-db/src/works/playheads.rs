//! The household **playhead lease** (Wave 3B, `docs/HANDOFF.md`).
//!
//! One row per `(viewer, title, season, unit)` names the screen that currently owns the
//! playhead and the `playback_id` it plays under. Every progress write is *fenced*: it
//! lands only while its `playback_id` is the current one (or, for legacy writers that send
//! none, while the writer owns the lease or no lease exists). A screen that lost the
//! playhead overnight can never clobber the newer position of the screen that took it.
//!
//! * Ownership change bumps `epoch`; every play mints a fresh `playback_id`, and the one it
//!   replaces is *retired* so its late reports are recognised as superseded rather than
//!   unknown (unknown ids — a TV from before this brain — fall back to the legacy rule).
//! * Accepted live writes are ordered by the brain's **receive clock**, never the device
//!   clock; the client's `last_played` is kept on the row for display only.
//! * The legacy `watch_progress` row (and its receipt projection) is written one way from an
//!   accepted receipt, inside the same `BEGIN IMMEDIATE` transaction.

mod bookmarks;

use crate::sqlite::{Connection, Value as TursoValue};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use velvet_proto::WatchProgress;

use super::super::{
    DbCache, VelvetDb, canonical_history_key, nullable_text, parse_timestamp, read,
    viewer::{self, GuestMarker, GuestScope, LegacyPlay},
    works, write as write_lock,
};

/// The shared household audience.
pub const HOUSEHOLD_VIEWER: &str = "household";
/// Retired ids older than this are forgotten (a report that late is a legacy writer).
pub(crate) const RETIRED_TTL_DAYS: i64 = 30;
/// How long a source switch may hold the unit without a report before the play it was to
/// replace, still reporting from the same screen, takes the unit back. A lost reply or an
/// older client that never drops its switch loses at most this much progress.
const SWITCH_GRACE_SECS: i64 = 60;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS part_bookmarks (
    viewer_id TEXT NOT NULL,
    title_key TEXT NOT NULL,
    season_num INTEGER NOT NULL,
    unit_num INTEGER NOT NULL,
    media_id TEXT NOT NULL,
    candidate_id TEXT NOT NULL CHECK(length(candidate_id) BETWEEN 1 AND 256),
    start_secs REAL NOT NULL CHECK(start_secs >= 0),
    bookmark_secs REAL NOT NULL CHECK(bookmark_secs >= 0),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (viewer_id, title_key, season_num, unit_num)
);
CREATE TABLE IF NOT EXISTS playheads (
    viewer_id           TEXT NOT NULL DEFAULT 'household',
    title_key           TEXT NOT NULL,
    season_num          INTEGER NOT NULL DEFAULT -1,
    unit_num            INTEGER NOT NULL DEFAULT -1,
    epoch               INTEGER NOT NULL,
    owner_device        TEXT,
    playback_id         TEXT NOT NULL,
    owner_peer          TEXT,
    owner_name          TEXT NOT NULL DEFAULT '',
    acquired_at         TEXT NOT NULL,
    last_event_seq      INTEGER,
    timer_bookmark_secs REAL,
    position_secs       REAL,
    receipt_at          TEXT,
    client_played_at    TEXT,
    prev_playback_id    TEXT,
    PRIMARY KEY (viewer_id, title_key, season_num, unit_num)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_playheads_playback ON playheads(playback_id);
CREATE TABLE IF NOT EXISTS playhead_retired (
    playback_id TEXT PRIMARY KEY,
    viewer_id   TEXT NOT NULL,
    title_key   TEXT NOT NULL,
    season_num  INTEGER NOT NULL,
    unit_num    INTEGER NOT NULL,
    owner_device TEXT,
    owner_peer  TEXT,
    owner_name  TEXT NOT NULL DEFAULT '',
    retired_at  TEXT NOT NULL,
    last_event_seq INTEGER
);
"#;

/// Create the lease tables, adding columns a store from before them lacks.
pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)
        .await
        .context("failed to migrate the playhead lease schema")?;
    let mut columns = conn
        .query("PRAGMA table_info(playhead_retired)", ())
        .await?;
    let mut has_seq = false;
    while let Some(row) = columns.next().await? {
        if row.get::<String>(1)? == "last_event_seq" {
            has_seq = true;
        }
    }
    drop(columns);
    if !has_seq {
        conn.execute(
            "ALTER TABLE playhead_retired ADD COLUMN last_event_seq INTEGER",
            (),
        )
        .await
        .context("failed to add the retired event_seq floor")?;
    }
    Ok(())
}

const PLAYHEAD_COLS: &str = "viewer_id, title_key, season_num, unit_num, epoch, owner_device, playback_id, \
    owner_peer, owner_name, acquired_at, last_event_seq, timer_bookmark_secs, position_secs, receipt_at, \
    client_played_at, prev_playback_id";

/// One unit's lease coordinate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlayheadKey {
    pub viewer_id: String,
    pub title_key: String,
    pub season_num: i64,
    pub unit_num: i64,
}

impl PlayheadKey {
    /// The key a progress row or play request for `media_id` lands on. `series:` /
    /// `anime:` / `tv:` spellings share one title (the history key).
    pub fn for_media(
        viewer_id: &str,
        media_id: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Self {
        let viewer = viewer_id.trim();
        Self {
            viewer_id: if viewer.is_empty() {
                HOUSEHOLD_VIEWER.into()
            } else {
                viewer.into()
            },
            title_key: canonical_history_key(media_id.trim()),
            season_num: season.map_or(-1, i64::from),
            unit_num: episode.map_or(-1, i64::from),
        }
    }

    pub fn of_progress(viewer_id: &str, progress: &WatchProgress) -> Self {
        Self::for_media(
            viewer_id,
            &progress.media_id,
            progress.season,
            progress.episode,
        )
    }
}

/// Who holds (or asks for) a lease.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaseOwner {
    /// The TV device id, for a device-bound TV.
    pub device: Option<String>,
    /// The writer's network peer (open LAN and phones), as text.
    pub peer: Option<String>,
    /// What other screens call it ("Living Room", "this phone").
    pub name: String,
}

impl LeaseOwner {
    /// Same writer: device ids decide when both sides have one, otherwise peers do.
    pub fn same_as(&self, device: Option<&str>, peer: Option<&str>) -> bool {
        match (self.device.as_deref(), device) {
            (Some(a), Some(b)) => a == b,
            _ => matches!((self.peer.as_deref(), peer), (Some(a), Some(b)) if a == b),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playhead {
    pub key: PlayheadKey,
    pub epoch: i64,
    pub owner_device: Option<String>,
    pub playback_id: String,
    pub owner_peer: Option<String>,
    pub owner_name: String,
    pub acquired_at: DateTime<Utc>,
    pub last_event_seq: Option<i64>,
    /// Where a sleep timer was set (Doze Rewind), when one was.
    pub timer_bookmark_secs: Option<f64>,
    pub position_secs: Option<f64>,
    /// Brain receive time of the last accepted write.
    pub receipt_at: Option<DateTime<Utc>>,
    /// The writer's own `last_played` (display only).
    pub client_played_at: Option<DateTime<Utc>>,
    /// The lease this one replaced (undo of a handoff restores it).
    pub prev_playback_id: Option<String>,
}

impl Playhead {
    pub fn owner(&self) -> LeaseOwner {
        LeaseOwner {
            device: self.owner_device.clone(),
            peer: self.owner_peer.clone(),
            name: self.owner_name.clone(),
        }
    }

    /// Nothing has been written under this lease yet: its source was resolved but may never
    /// have started.
    fn unreported(&self) -> bool {
        self.last_event_seq.unwrap_or(0) <= 0 && self.receipt_at.is_none()
    }

    /// `writer` still plays `playback_id` while this lease, minted to replace it on the same
    /// screen, has not reported.
    fn awaits_switch_from(&self, playback_id: &str, writer: &LeaseOwner) -> bool {
        self.replaces_unreported(playback_id)
            && self
                .owner()
                .same_as(writer.device.as_deref(), writer.peer.as_deref())
    }

    fn replaces_unreported(&self, playback_id: &str) -> bool {
        self.prev_playback_id.as_deref() == Some(playback_id) && self.unreported()
    }

    /// The switch has had long enough to report: it never started, or its reply was lost.
    fn switch_lapsed(&self, now: DateTime<Utc>) -> bool {
        now - self.acquired_at >= Duration::seconds(SWITCH_GRACE_SECS)
    }
}

/// The lease a deferred acquisition was planned against (a catch's first-frame claim):
/// it acts only while the unit's lease is still that one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaseExpectation {
    /// The `playback_id` that held the unit when the plan was made.
    pub playback_id: Option<String>,
    /// Its epoch (checked again when the plan was committed).
    pub epoch: Option<i64>,
    /// A strict fence (a source switch or its rollback): the lease must still exist, under
    /// exactly `playback_id`, and belong to this device. A newer play on the same TV fails it.
    pub exact_owner: Option<String>,
    /// The play the acquiring screen is still on. It may differ from the lease while an
    /// earlier switch of the same screen is still resolving.
    pub playing: Option<String>,
    /// Where the acquiring play falls among its TV's switches. It never replaces a later one.
    /// Under a strict fence it may replace an earlier one that has not reported, but never a
    /// play that has no place among them (a fresh pick, a phone's cast).
    pub switch_seq: Option<u64>,
}

impl LeaseExpectation {
    /// Does `current` (the unit's lease now) still match? A plan made with no lease holds
    /// only while there is still none; a lease that has since vanished leaves nobody to
    /// take it from. `current_seq` is the `switch_seq` that `current` was minted under.
    pub fn holds(&self, current: Option<&Playhead>, current_seq: Option<u64>) -> bool {
        if matches!((self.switch_seq, current_seq), (Some(seq), Some(last)) if seq <= last) {
            return false;
        }
        if let Some(owner) = &self.exact_owner {
            return current.is_some_and(|current| {
                current.owner_device.as_ref() == Some(owner)
                    && self.playback_id.as_deref().is_some_and(|expected| {
                        current.playback_id == expected
                            || (self.switch_seq.is_some()
                                && current_seq.is_some()
                                && current.replaces_unreported(expected))
                    })
            });
        }
        let Some(current) = current else { return true };
        (self.playback_id.is_some() || self.epoch.is_some())
            && self
                .playback_id
                .as_deref()
                .is_none_or(|id| id == current.playback_id)
            && self.epoch.is_none_or(|epoch| epoch == current.epoch)
    }
}

/// The `switch_seq` of recent plays, by the `playback_id` each minted. In memory only: a switch
/// can arrive out of order only while its request is in flight to this very process. An entry is
/// noted before its lease commits, which is harmless if the commit fails (nothing holds that id).
#[derive(Default)]
pub(crate) struct SwitchOrder(std::collections::VecDeque<(String, u64)>);

impl SwitchOrder {
    const CAP: usize = 256;

    fn of(&self, playback_id: &str) -> Option<u64> {
        self.0
            .iter()
            .rev()
            .find(|(id, _)| id == playback_id)
            .map(|(_, seq)| *seq)
    }

    fn note(&mut self, playback_id: &str, seq: u64) {
        if self.0.len() == Self::CAP {
            self.0.pop_front();
        }
        self.0.push_back((playback_id.to_owned(), seq));
    }
}

/// What a report's `playback_id` means once it no longer leads its unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetiredPlay {
    /// Never replaced, or given its unit back.
    No,
    /// Its own screen is switching away and the new source has not reported: late, not lost.
    Switching,
    /// As [`Self::Switching`], but the new source had long enough. A report takes the unit back.
    Reclaimable,
    Superseded,
}

/// How a progress write identifies itself.
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressFence {
    /// A write under a minted `playback_id` (optionally sequenced).
    Lease {
        playback_id: String,
        event_seq: Option<i64>,
    },
    /// An older writer that sends no `playback_id`.
    Legacy,
    /// The client supplied neither ID. A recovered ID may validate an
    /// existing lease, never create one or move it to another unit.
    UnscopedLegacy {
        marker: viewer::GuestMarker,
        recovered_id: Option<String>,
    },
}

/// One live progress write to fence.
#[derive(Debug, Clone)]
pub struct FencedProgress {
    pub viewer_id: String,
    pub progress: WatchProgress,
    pub part_bookmark: Option<velvet_proto::PartBookmark>,
    pub fence: ProgressFence,
    pub writer: LeaseOwner,
    pub timer_bookmark_secs: Option<f64>,
    /// The writer's last report: it plays no more, so it takes no unit back.
    pub stopped: bool,
    /// Brain receive clock.
    pub received_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub enum FenceOutcome {
    /// Accepted. `changed` legacy rows were written (0 for an identical repeat).
    Applied {
        changed: u64,
        playhead: Option<Playhead>,
        progress: WatchProgress,
    },
    /// Another screen owns the playhead (or this id was replaced).
    Superseded { current: Option<Playhead> },
    /// `event_seq` was not newer than the last accepted one.
    OutOfOrder,
    /// A replay without proof of a personal play after Guest night or viewer deletion.
    Guest,
}

/// A completed acquisition.
#[derive(Debug, Clone, PartialEq)]
pub struct Acquired {
    pub playhead: Playhead,
    /// The lease this acquisition replaced, when there was one.
    pub previous: Option<Playhead>,
    /// The owner changed (so `epoch` moved).
    pub moved: bool,
}

fn opt_text(value: Option<&str>) -> TursoValue {
    value.map_or(TursoValue::Null, |v| TursoValue::Text(v.to_string()))
}

fn opt_real(value: Option<f64>) -> TursoValue {
    value.map_or(TursoValue::Null, TursoValue::Real)
}

fn opt_int(value: Option<i64>) -> TursoValue {
    value.map_or(TursoValue::Null, TursoValue::Integer)
}

fn col_opt_i64(row: &crate::sqlite::Row, idx: usize) -> Result<Option<i64>> {
    Ok(match row.get_value(idx)? {
        TursoValue::Integer(i) => Some(i),
        TursoValue::Real(f) => Some(f as i64),
        _ => None,
    })
}

fn col_opt_f64(row: &crate::sqlite::Row, idx: usize) -> Result<Option<f64>> {
    Ok(match row.get_value(idx)? {
        TursoValue::Real(f) => Some(f),
        TursoValue::Integer(i) => Some(i as f64),
        _ => None,
    })
}

fn decode(row: &crate::sqlite::Row) -> Result<Playhead> {
    let opt_ts = |idx: usize| -> Result<Option<DateTime<Utc>>> {
        Ok(nullable_text(row.get_value(idx)?).map(|raw| parse_timestamp(&raw)))
    };
    Ok(Playhead {
        key: PlayheadKey {
            viewer_id: row.get(0)?,
            title_key: row.get(1)?,
            season_num: row.get(2)?,
            unit_num: row.get(3)?,
        },
        epoch: row.get(4)?,
        owner_device: nullable_text(row.get_value(5)?),
        playback_id: row.get(6)?,
        owner_peer: nullable_text(row.get_value(7)?),
        owner_name: row.get(8)?,
        acquired_at: parse_timestamp(&row.get::<String>(9)?),
        last_event_seq: col_opt_i64(row, 10)?,
        timer_bookmark_secs: col_opt_f64(row, 11)?,
        position_secs: col_opt_f64(row, 12)?,
        receipt_at: opt_ts(13)?,
        client_played_at: opt_ts(14)?,
        prev_playback_id: nullable_text(row.get_value(15)?),
    })
}

/// The lease of a unit under whichever key of its title it is stored: a play
/// that began under an IMDb id keeps its row, fence and undo when the TMDb id
/// becomes known. Leases taken under both before that: the newest counts.
pub(crate) async fn select_by_key(
    conn: &Connection,
    cache: &DbCache,
    key: &PlayheadKey,
) -> Result<Option<Playhead>> {
    let mut newest: Option<Playhead> = None;
    for title_key in cache.title_keys(&key.title_key) {
        let stored = PlayheadKey {
            title_key,
            ..key.clone()
        };
        if let Some(found) = select_stored(conn, &stored).await?
            && newest
                .as_ref()
                .is_none_or(|old| found.acquired_at > old.acquired_at)
        {
            newest = Some(found);
        }
    }
    Ok(newest)
}

async fn select_stored(conn: &Connection, key: &PlayheadKey) -> Result<Option<Playhead>> {
    let mut rows = conn
        .prepare_cached(&format!(
            "SELECT {PLAYHEAD_COLS} FROM playheads WHERE viewer_id = ?1 AND title_key = ?2 \
             AND season_num = ?3 AND unit_num = ?4"
        ))
        .await?
        .query((
            key.viewer_id.clone(),
            key.title_key.clone(),
            key.season_num,
            key.unit_num,
        ))
        .await
        .context("failed to read playhead")?;
    match rows.next().await? {
        Some(row) => Ok(Some(decode(&row)?)),
        None => Ok(None),
    }
}

async fn select_by_playback(conn: &Connection, playback_id: &str) -> Result<Option<Playhead>> {
    let mut rows = conn
        .prepare_cached(&format!(
            "SELECT {PLAYHEAD_COLS} FROM playheads WHERE playback_id = ?1"
        ))
        .await?
        .query((playback_id.to_string(),))
        .await
        .context("failed to read playhead by playback id")?;
    match rows.next().await? {
        Some(row) => Ok(Some(decode(&row)?)),
        None => Ok(None),
    }
}

async fn retired_viewer(conn: &Connection, playback_id: &str) -> Result<Option<String>> {
    let mut rows = conn
        .prepare_cached("SELECT viewer_id FROM playhead_retired WHERE playback_id = ?1")
        .await?
        .query((playback_id.to_string(),))
        .await
        .context("failed to read retired playheads")?;
    match rows.next().await? {
        Some(row) => Ok(Some(row.get(0)?)),
        None => Ok(None),
    }
}

/// A replaced lease, as the retired table keeps it.
struct RetiredLease {
    key: PlayheadKey,
    owner: LeaseOwner,
    last_event_seq: Option<i64>,
}

async fn select_retired(conn: &Connection, playback_id: &str) -> Result<Option<RetiredLease>> {
    let mut rows = conn
        .prepare_cached(
            "SELECT viewer_id, title_key, season_num, unit_num, owner_device, owner_peer, \
             owner_name, last_event_seq FROM playhead_retired WHERE playback_id = ?1",
        )
        .await?
        .query((playback_id.to_string(),))
        .await
        .context("failed to read a retired playhead")?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some(RetiredLease {
        key: PlayheadKey {
            viewer_id: row.get(0)?,
            title_key: row.get(1)?,
            season_num: row.get(2)?,
            unit_num: row.get(3)?,
        },
        owner: LeaseOwner {
            device: nullable_text(row.get_value(4)?),
            peer: nullable_text(row.get_value(5)?),
            name: row.get(6)?,
        },
        last_event_seq: col_opt_i64(&row, 7)?,
    }))
}

/// Put a retired lease back in `current`'s place, retiring `current`. The restored id keeps
/// the sequence floor it had, so a packet it sent before can never replay over the position.
async fn reinstate(
    conn: &Connection,
    current: Playhead,
    id: String,
    lease: RetiredLease,
    epoch: i64,
) -> Result<Playhead> {
    conn.prepare_cached("DELETE FROM playhead_retired WHERE playback_id = ?1")
        .await?
        .execute((id.clone(),))
        .await?;
    let now = Utc::now();
    retire(conn, &current, now).await?;
    let restored = Playhead {
        epoch,
        owner_device: lease.owner.device,
        playback_id: id,
        owner_peer: lease.owner.peer,
        owner_name: lease.owner.name,
        acquired_at: now,
        last_event_seq: lease.last_event_seq,
        timer_bookmark_secs: None,
        prev_playback_id: None,
        ..current
    };
    write_row(conn, &restored).await?;
    Ok(restored)
}

struct LegacyClaim {
    viewer: String,
    device: Option<String>,
    peer: Option<String>,
    playback_id: String,
    retired: bool,
}

/// The room's current viewer is deliberately absent from this lookup.
/// Read existing lease evidence only, including owners displaced by a
/// handoff. The title-free Guest and deletion markers have neither owner.
async fn legacy_claims(
    conn: &Connection,
    cache: &DbCache,
    unit: &PlayheadKey,
    device: Option<&str>,
    peer: Option<&str>,
) -> Result<Vec<LegacyClaim>> {
    let mut claims = Vec::new();
    for title_key in cache.title_keys(&unit.title_key) {
        stored_claims(conn, &title_key, unit, device, peer, &mut claims).await?;
    }
    Ok(claims)
}

async fn stored_claims(
    conn: &Connection,
    title_key: &str,
    unit: &PlayheadKey,
    device: Option<&str>,
    peer: Option<&str>,
    claims: &mut Vec<LegacyClaim>,
) -> Result<()> {
    let mut rows = conn
        .prepare_cached(
            "SELECT viewer_id, owner_device, owner_peer, playback_id, 0 FROM playheads
             WHERE title_key = ?1 AND season_num = ?2 AND unit_num = ?3
               AND (owner_device = ?4 OR owner_peer = ?5)
             UNION ALL
             SELECT viewer_id, owner_device, owner_peer, playback_id, 1 FROM playhead_retired
             WHERE title_key = ?1 AND season_num = ?2 AND unit_num = ?3
               AND (owner_device = ?4 OR owner_peer = ?5)",
        )
        .await?
        .query((
            title_key,
            unit.season_num,
            unit.unit_num,
            opt_text(device),
            opt_text(peer),
        ))
        .await?;
    while let Some(row) = rows.next().await? {
        claims.push(LegacyClaim {
            viewer: row.get(0)?,
            device: nullable_text(row.get_value(1)?),
            peer: nullable_text(row.get_value(2)?),
            playback_id: row.get(3)?,
            retired: row.get::<i64>(4)? != 0,
        });
    }
    Ok(())
}

async fn legacy_play(
    conn: &Connection,
    cache: &DbCache,
    unit: &PlayheadKey,
    writer: &LeaseOwner,
) -> Result<LegacyPlay> {
    // A named device distinguishes TVs behind one address. Only an
    // anonymous writer may use a peer to identify a potential lease.
    let device = writer.device.as_deref();
    let peer = writer.peer.as_deref().filter(|_| device.is_none());
    let claims = legacy_claims(conn, cache, unit, device, peer).await?;
    let current = claims.iter().find(|c| !c.retired);
    let Some(first) = current.or_else(|| claims.first()) else {
        return Ok(LegacyPlay::Unknown);
    };
    // An open-LAN play with no device uses the peer itself as a synthetic
    // screen. A replay naming a TV on that peer can refine that identity,
    // but never collapse two TVs, two viewers or an enrolled remote.
    let named_tv = current
        .and_then(|c| c.device.as_deref())
        .is_some_and(|d| !d.starts_with("screen:"));
    if claims.iter().any(|c| {
        let prior_lan = named_tv
            && c.retired
            && peer.is_some_and(|ip| {
                c.device
                    .as_deref()
                    .and_then(|d| d.strip_prefix("screen:lan:"))
                    == Some(ip)
            });
        c.viewer != first.viewer || (c.device != first.device && !prior_lan)
    }) {
        return Ok(LegacyPlay::Ambiguous);
    }
    Ok(match current {
        Some(c) => LegacyPlay::Current {
            playback_id: c.playback_id.clone(),
            device: c.device.clone(),
        },
        None => LegacyPlay::Superseded,
    })
}

/// Match the Brain's 12-hour legacy play window. The normal retired-ID
/// sweep collects the opaque rows even if this TV never connects again.
async fn guest_since(conn: &Connection, marker: &GuestMarker) -> Result<Option<DateTime<Utc>>> {
    let mut rows = conn
        .prepare_cached("SELECT retired_at FROM playhead_retired WHERE playback_id = ?1")
        .await?
        .query((marker.key.as_str(),))
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let at = parse_timestamp(&row.get::<String>(0)?);
    Ok((at > Utc::now() - Duration::hours(12)).then_some(at))
}

async fn guard_markers(conn: &Connection, markers: &[GuestMarker]) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    for marker in markers {
        conn.execute(
            "INSERT OR REPLACE INTO playhead_retired
             (playback_id, viewer_id, title_key, season_num, unit_num, retired_at)
             VALUES (?1, '', '', -1, -1, ?2)",
            (marker.key.as_str(), now.as_str()),
        )
        .await?;
    }
    Ok(())
}

/// A cached peer hit already carries the specific playback marker. Without
/// the cache, check the same mute for the recovered peer or TV play. Undo
/// advances acquired_at but restores the old ID, so only a *new* ID can
/// establish a fresh personal play during the guard window.
async fn guarded_legacy_play(
    conn: &Connection,
    marker: &GuestMarker,
    current: Option<&Playhead>,
) -> Result<bool> {
    let Some(at) = guest_since(conn, marker).await? else {
        return Ok(false);
    };
    let Some(play) = current.filter(|p| p.acquired_at > at) else {
        return Ok(true);
    };
    let specific = match &marker.scope {
        GuestScope::Playback => return Ok(true),
        GuestScope::Device(brain) => GuestMarker::muted_device_play(brain, &play.playback_id),
        GuestScope::Peer(brain) => GuestMarker::muted_play(brain, &play.playback_id),
    };
    Ok(guest_since(conn, &specific).await?.is_some())
}

async fn retire_guest_id(conn: &Connection, id: &str) -> Result<()> {
    anyhow::ensure!(!id.trim().is_empty(), "missing playback id");
    conn.execute(
        "INSERT OR IGNORE INTO playhead_retired
         (playback_id, viewer_id, title_key, season_num, unit_num, retired_at)
         SELECT ?1, '', '', -1, -1, ?2
         WHERE NOT EXISTS (SELECT 1 FROM playheads WHERE playback_id = ?1)",
        (id, Utc::now().to_rfc3339()),
    )
    .await?;
    Ok(())
}

async fn retire(conn: &Connection, old: &Playhead, now: DateTime<Utc>) -> Result<()> {
    retire_claim(
        conn,
        &old.key,
        &old.owner(),
        &old.playback_id,
        old.last_event_seq,
        now,
    )
    .await
}

async fn retire_claim(
    conn: &Connection,
    key: &PlayheadKey,
    owner: &LeaseOwner,
    id: &str,
    seq: Option<i64>,
    now: DateTime<Utc>,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT OR REPLACE INTO playhead_retired (playback_id, viewer_id, title_key, season_num, unit_num, \
         owner_device, owner_peer, owner_name, retired_at, last_event_seq) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .await?
    .execute(vec![
        TursoValue::Text(id.to_owned()),
        TursoValue::Text(key.viewer_id.clone()),
        TursoValue::Text(key.title_key.clone()),
        TursoValue::Integer(key.season_num),
        TursoValue::Integer(key.unit_num),
        opt_text(owner.device.as_deref()),
        opt_text(owner.peer.as_deref()),
        TursoValue::Text(owner.name.clone()),
        TursoValue::Text(now.to_rfc3339()),
        opt_int(seq),
    ])
    .await
    .context("failed to retire playhead")?;
    Ok(())
}

async fn write_row(conn: &Connection, p: &Playhead) -> Result<()> {
    conn.prepare_cached(&format!(
        "INSERT OR REPLACE INTO playheads ({PLAYHEAD_COLS}) VALUES \
         (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)"
    ))
    .await?
    .execute(vec![
        TursoValue::Text(p.key.viewer_id.clone()),
        TursoValue::Text(p.key.title_key.clone()),
        TursoValue::Integer(p.key.season_num),
        TursoValue::Integer(p.key.unit_num),
        TursoValue::Integer(p.epoch),
        opt_text(p.owner_device.as_deref()),
        TursoValue::Text(p.playback_id.clone()),
        opt_text(p.owner_peer.as_deref()),
        TursoValue::Text(p.owner_name.clone()),
        TursoValue::Text(p.acquired_at.to_rfc3339()),
        opt_int(p.last_event_seq),
        opt_real(p.timer_bookmark_secs),
        opt_real(p.position_secs),
        opt_text(p.receipt_at.map(|t| t.to_rfc3339()).as_deref()),
        opt_text(p.client_played_at.map(|t| t.to_rfc3339()).as_deref()),
        opt_text(p.prev_playback_id.as_deref()),
    ])
    .await
    .context("failed to write playhead")?;
    Ok(())
}

/// A play that asks for its unit's lease.
struct Claim<'a> {
    owner: &'a LeaseOwner,
    playback_id: &'a str,
    position_secs: Option<f64>,
    /// The play the screen says it is still on, when it said.
    playing: Option<&'a str>,
}

/// Acquire `key` for `claim`, inside an open transaction.
async fn acquire_conn(
    conn: &Connection,
    cache: &DbCache,
    key: &PlayheadKey,
    claim: Claim<'_>,
    now: DateTime<Utc>,
) -> Result<Acquired> {
    let Claim {
        owner,
        playback_id,
        position_secs,
        playing,
    } = claim;
    viewer::writable(conn, &key.viewer_id).await?;
    let previous = select_by_key(conn, cache, key).await?;
    // One row per unit: a lease already stored under another key of the title
    // passes that key on.
    let key = previous.as_ref().map_or(key, |old| &old.key);
    if let Some(old) = &previous
        && old.playback_id == playback_id
    {
        return Ok(Acquired {
            playhead: old.clone(),
            previous: None,
            moved: false,
        });
    }
    // Retrying an old play request can supply the same attempt id after
    // a room switched profiles. Deletion leaves a blank owner here so no
    // viewer can reclaim a just-deleted session.
    if let Some(previous_viewer) = retired_viewer(conn, playback_id).await? {
        anyhow::ensure!(
            previous_viewer == key.viewer_id,
            "playback belongs to another viewer"
        );
    }
    // An id is current for one unit only: a reused id moves, never duplicates.
    if let Some(elsewhere) = select_by_playback(conn, playback_id).await? {
        anyhow::ensure!(
            elsewhere.key.viewer_id == key.viewer_id,
            "playback belongs to another viewer"
        );
        conn.prepare_cached(
            "DELETE FROM playheads WHERE viewer_id = ?1 AND title_key = ?2 AND season_num = ?3 AND unit_num = ?4",
        )
        .await?
        .execute((
            elsewhere.key.viewer_id.clone(),
            elsewhere.key.title_key.clone(),
            elsewhere.key.season_num,
            elsewhere.key.unit_num,
        ))
        .await?;
    }
    let moved = previous.as_ref().is_none_or(|old| {
        !old.owner()
            .same_as(owner.device.as_deref(), owner.peer.as_deref())
    });
    let epoch = match &previous {
        Some(old) if moved => old.epoch + 1,
        Some(old) => old.epoch,
        None => 1,
    };
    if let Some(old) = &previous {
        retire(conn, old, now).await?;
    }
    // A switch that replaces one still resolving on the same screen goes back, if abandoned,
    // to what is really playing there, not to a source that never started.
    let prev_playback_id = previous.as_ref().map(|old| match playing {
        Some(playing) if old.awaits_switch_from(playing, owner) => playing.to_string(),
        _ => old.playback_id.clone(),
    });
    let playhead = Playhead {
        key: key.clone(),
        epoch,
        owner_device: owner.device.clone(),
        playback_id: playback_id.to_string(),
        owner_peer: owner.peer.clone(),
        owner_name: owner.name.clone(),
        acquired_at: now,
        last_event_seq: None,
        timer_bookmark_secs: None,
        position_secs: position_secs.or_else(|| previous.as_ref().and_then(|p| p.position_secs)),
        receipt_at: None,
        client_played_at: None,
        prev_playback_id,
    };
    write_row(conn, &playhead).await?;
    Ok(Acquired {
        playhead,
        previous,
        moved,
    })
}

impl VelvetDb {
    /// Mint (or move) the lease on `key` to `owner` under `playback_id`. Re-acquiring with
    /// the current id is a no-op; a new id retires the old one; a new owner bumps `epoch`.
    pub async fn acquire_playhead(
        &self,
        key: &PlayheadKey,
        owner: &LeaseOwner,
        playback_id: &str,
        position_secs: Option<f64>,
    ) -> Result<Acquired> {
        self.know_title(&key.title_key).await?;
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin playhead transaction")?;
        let result = acquire_conn(
            &conn,
            &self.cache,
            key,
            Claim {
                owner,
                playback_id,
                position_secs,
                playing: None,
            },
            Utc::now(),
        )
        .await;
        match result {
            Ok(acquired) => {
                self.commit_and_publish(&conn, "failed to commit playhead", || {})
                    .await?;
                Ok(acquired)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// [`Self::acquire_playhead`], but only while the unit's lease still matches `expect`
    /// (checked in the same transaction). `None`: it moved on, and nothing was written.
    /// Re-acquiring under the current id is always the no-op it is in `acquire_playhead`.
    pub async fn acquire_playhead_expecting(
        &self,
        key: &PlayheadKey,
        owner: &LeaseOwner,
        playback_id: &str,
        position_secs: Option<f64>,
        expect: Option<&LeaseExpectation>,
    ) -> Result<Option<Acquired>> {
        self.know_title(&key.title_key).await?;
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin playhead transaction")?;
        let result: Result<Option<Acquired>> = async {
            if let Some(expect) = expect {
                let current = select_by_key(&conn, &self.cache, key).await?;
                let ours = current
                    .as_ref()
                    .is_some_and(|c| c.playback_id == playback_id);
                let seq = current.as_ref().and_then(|c| self.switch_seq(c));
                if !ours && !expect.holds(current.as_ref(), seq) {
                    return Ok(None);
                }
                if let Some(seq) = expect.switch_seq {
                    write_lock(&self.cache.switch_order).note(playback_id, seq);
                }
            }
            acquire_conn(
                &conn,
                &self.cache,
                key,
                Claim {
                    owner,
                    playback_id,
                    position_secs,
                    playing: expect.and_then(|e| e.playing.as_deref()),
                },
                Utc::now(),
            )
            .await
            .map(Some)
        }
        .await;
        match result {
            Ok(Some(acquired)) => {
                self.commit_and_publish(&conn, "failed to commit playhead", || {})
                    .await?;
                Ok(Some(acquired))
            }
            Ok(None) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Ok(None)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// The `switch_seq` that `lease` was minted under, for [`LeaseExpectation::holds`].
    pub fn switch_seq(&self, lease: &Playhead) -> Option<u64> {
        read(&self.cache.switch_order).of(&lease.playback_id)
    }

    /// Give a handed-off unit back to the lease it replaced (undo), when `playback_id`
    /// still owns it and the previous id is known. Returns the restored lease.
    pub async fn restore_previous_playhead(&self, playback_id: &str) -> Result<Option<Playhead>> {
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin playhead restore")?;
        let result: Result<Option<Playhead>> = async {
            let Some(current) = select_by_playback(&conn, playback_id).await? else {
                return Ok(None);
            };
            let Some(prev_id) = current.prev_playback_id.clone() else {
                return Ok(None);
            };
            let Some(lease) = select_retired(&conn, &prev_id).await? else {
                return Ok(None);
            };
            let epoch = current.epoch + 1;
            let restored = reinstate(&conn, current, prev_id, lease, epoch).await?;
            Ok(Some(restored))
        }
        .await;
        match result {
            Ok(restored) => {
                self.commit_and_publish(&conn, "failed to commit playhead restore", || {})
                    .await?;
                Ok(restored)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    /// A TV dropped a source switch before the new source started: give the unit back to the
    /// play it never left. Acts only while `abandoned` is still the lease, on `device`, with
    /// nothing reported under it, and the lease it replaced was that same device's. The owner
    /// does not change, so neither does `epoch`.
    pub async fn restore_abandoned_switch(
        &self,
        abandoned: &str,
        device: &str,
    ) -> Result<Option<Playhead>> {
        self.write_tx("restoring an abandoned switch", async |conn| {
            let Some(current) = select_by_playback(conn, abandoned).await? else {
                return Ok(None);
            };
            if current.owner_device.as_deref() != Some(device) || !current.unreported() {
                return Ok(None);
            }
            let Some(prev_id) = current.prev_playback_id.clone() else {
                return Ok(None);
            };
            let Some(lease) = select_retired(conn, &prev_id).await? else {
                return Ok(None);
            };
            if lease.key != current.key || lease.owner.device.as_deref() != Some(device) {
                return Ok(None);
            }
            let epoch = current.epoch;
            reinstate(conn, current, prev_id, lease, epoch)
                .await
                .map(Some)
        })
        .await
    }

    /// Why a report by `writer` for `viewer_id` no longer finds its lease under `playback_id`.
    /// One read under the connection lock: a unit given back meanwhile is seen as given back.
    pub async fn retired_play(
        &self,
        playback_id: &str,
        viewer_id: &str,
        writer: &LeaseOwner,
        now: DateTime<Utc>,
    ) -> Result<RetiredPlay> {
        let conn = self.lock_conn().await?;
        let Some(retired) = select_retired(&conn, playback_id).await? else {
            return Ok(RetiredPlay::No);
        };
        Ok(
            match select_by_key(&conn, &self.cache, &retired.key).await? {
                Some(current) if current.awaits_switch_from(playback_id, writer) => {
                    if current.switch_lapsed(now) && retired.key.viewer_id == viewer_id {
                        RetiredPlay::Reclaimable
                    } else {
                        RetiredPlay::Switching
                    }
                }
                _ => RetiredPlay::Superseded,
            },
        )
    }

    pub async fn playhead(&self, key: &PlayheadKey) -> Result<Option<Playhead>> {
        self.know_title(&key.title_key).await?;
        let conn = self.lock_conn().await?;
        select_by_key(&conn, &self.cache, key).await
    }

    pub async fn playhead_by_playback(&self, playback_id: &str) -> Result<Option<Playhead>> {
        let conn = self.lock_conn().await?;
        select_by_playback(&conn, playback_id).await
    }

    /// Resolve the original lease, if any, before entering the viewer's
    /// scope. Fenced progress repeats the check under the writer gate.
    pub async fn legacy_play(&self, unit: &PlayheadKey, writer: &LeaseOwner) -> Result<LegacyPlay> {
        let conn = self.lock_conn().await?;
        legacy_play(&conn, &self.cache, unit, writer).await
    }

    /// For late playback outcomes without a live lease. A deleted viewer
    /// leaves only an opaque id, never a viewer that could be credited again.
    pub async fn playback_retired(&self, playback_id: &str) -> Result<bool> {
        let conn = self.lock_conn().await?;
        Ok(retired_viewer(&conn, playback_id).await?.is_some())
    }

    /// Some older TVs announce a direct URL using a local UUID, then omit
    /// that UUID from their progress reports. Reserve only a free unit.
    /// A reconnect cannot take over an existing play, revive a retired ID,
    /// erase a sequence floor or override an earlier Guest report.
    pub async fn observe_direct_tv_play(
        &self,
        key: &PlayheadKey,
        owner: &LeaseOwner,
        id: &str,
        marker: &GuestMarker,
    ) -> Result<()> {
        self.write_tx("recording a legacy TV play", async |conn| {
            let guest = key.viewer_id == viewer::GUEST;
            if !guest
                && (select_by_playback(conn, id).await?.is_some()
                    || retired_viewer(conn, id).await?.is_some())
            {
                return Ok(());
            }
            if guest || guest_since(conn, marker).await?.is_some() {
                // The restored default cannot tell a new direct play from a
                // Guest reconnect. Keep only the opaque ID, and guard even
                // leases acquired since the *previous* Guest or deletion.
                let (GuestScope::Device(brain), Some(tv)) =
                    (&marker.scope, owner.device.as_deref())
                else {
                    anyhow::bail!("expected a TV device marker");
                };
                let peer = owner.peer.as_deref().and_then(|p| p.parse().ok());
                retire_guest_id(conn, id).await?;
                return self.guard_guest_unit_conn(conn, brain, tv, key, peer).await;
            }
            if select_by_key(conn, &self.cache, key).await?.is_some() {
                // Another screen can still own this unit. Keep the rejected
                // claim so an idle update or restart cannot turn this UUID
                // or its anonymous final report into another viewer's play.
                viewer::writable(conn, &key.viewer_id).await?;
                return retire_claim(conn, key, owner, id, None, Utc::now()).await;
            }
            let claim = Claim {
                owner,
                playback_id: id,
                position_secs: None,
                playing: None,
            };
            acquire_conn(conn, &self.cache, key, claim, Utc::now()).await?;
            Ok(())
        })
        .await
    }

    /// Run inside viewer retirement, before either table loses its owners.
    /// A displaced TV can still send its last stop without a playback ID.
    pub(crate) async fn guard_deleted_viewer(
        &self,
        conn: &Connection,
        viewer: &str,
        brain: &str,
    ) -> Result<()> {
        let mut rows = conn
            .query(
                "WITH claims AS (
                     SELECT viewer_id, playback_id, owner_device, owner_peer, title_key, season_num, unit_num
                       FROM playheads
                     UNION ALL
                     SELECT viewer_id, playback_id, owner_device, owner_peer, title_key, season_num, unit_num
                       FROM playhead_retired WHERE viewer_id <> ''
                 )
                 SELECT DISTINCT l.owner_device, l.owner_peer,
                        CASE WHEN p.owner_device = l.owner_device THEN p.playback_id END,
                        CASE WHEN p.owner_peer = l.owner_peer THEN p.playback_id END
                   FROM claims l LEFT JOIN claims p
                     ON p.viewer_id <> ?1 AND (p.owner_device = l.owner_device OR p.owner_peer = l.owner_peer)
                    AND p.title_key = l.title_key AND p.season_num = l.season_num
                    AND p.unit_num = l.unit_num
                  WHERE l.viewer_id = ?1",
                [viewer],
            )
            .await?;
        let mut markers = Vec::new();
        while let Some(row) = rows.next().await? {
            // Brain uses synthetic screen IDs for phones. Only open LAN
            // writers can fall back to their network address alone.
            if let Some(device) = nullable_text(row.get_value(0)?) {
                if device.starts_with("screen:remote:") {
                    continue;
                }
                if !device.starts_with("screen:") {
                    markers.push(GuestMarker::device(brain, &device));
                    // Undo can restore an overlapping TV claim even when
                    // the currently active lease is on a different peer.
                    if let Some(other) = nullable_text(row.get_value(2)?) {
                        markers.push(GuestMarker::muted_device_play(brain, &other));
                    }
                    if self.tv_enrolled(&device).await? {
                        continue;
                    }
                }
            }
            if let Some(ip) = nullable_text(row.get_value(1)?).and_then(|p| p.parse().ok()) {
                markers.push(GuestMarker::peer(brain, ip));
                // A live peer-only lookup can recover a *different* viewer's
                // lease for the same unit after this one's ownership is scrubbed.
                // Mute just that fallback. Identified writes and unrelated
                // units on the same network retain their original leases.
                if let Some(other) = nullable_text(row.get_value(3)?) {
                    markers.push(GuestMarker::muted_play(brain, &other));
                }
            }
        }
        drop(rows);
        guard_markers(conn, &markers).await
    }

    /// Reject delayed Guest reports even across restarts. Retain the same
    /// opaque marker and expiry as a deleted viewer, without a playhead.
    pub async fn retire_guest_playback(&self, playback_id: &str) -> Result<()> {
        self.guard_guest_playback(Some(playback_id), &[]).await
    }

    /// A Guest start retires its random ID and guards id-less fallbacks in
    /// one commit. A mid-play switch only guards fallbacks, leaving the
    /// existing personal lease and its sequence floor intact.
    pub async fn guard_guest_playback(
        &self,
        playback_id: Option<&str>,
        markers: &[GuestMarker],
    ) -> Result<()> {
        self.write_tx("guarding Guest playback", async |conn| {
            if let Some(id) = playback_id {
                retire_guest_id(conn, id).await?;
            }
            guard_markers(conn, markers).await
        })
        .await
    }

    /// A legacy TV may supply no playback ID, even in now-playing. Mute
    /// every plausible cached play on this TV and unit, across viewers.
    /// The unit is only a lookup key. Never store it or its digest for Guest.
    /// On a registered start, retire the new ID in the same transaction.
    pub async fn guard_guest_unit(
        &self,
        brain: &str,
        tv: &str,
        unit: &PlayheadKey,
        lan_peer: Option<std::net::IpAddr>,
        playback_id: Option<&str>,
    ) -> Result<()> {
        self.write_tx("guarding legacy Guest playback", async |conn| {
            if let Some(id) = playback_id {
                retire_guest_id(conn, id).await?;
            }
            self.guard_guest_unit_conn(conn, brain, tv, unit, lan_peer)
                .await
        })
        .await
    }

    async fn guard_guest_unit_conn(
        &self,
        conn: &Connection,
        brain: &str,
        tv: &str,
        unit: &PlayheadKey,
        lan_peer: Option<std::net::IpAddr>,
    ) -> Result<()> {
        let enrolled = self.tv_enrolled(tv).await?;
        let mut markers = vec![GuestMarker::device(brain, tv)];
        if let Some(peer) = lan_peer {
            markers.push(GuestMarker::peer(brain, peer));
        }
        // Include displaced plays: a Catch can still be undone. A shared
        // peer can mute an anonymous recovery but never another TV's ID.
        let peer = lan_peer.map(|ip| ip.to_string());
        for claim in legacy_claims(conn, &self.cache, unit, Some(tv), peer.as_deref()).await? {
            if claim.device.as_deref() == Some(tv) {
                markers.push(GuestMarker::muted_device_play(brain, &claim.playback_id));
            }
            if !enrolled
                && let Some(ip) = claim.peer.and_then(|p| p.parse().ok())
                && Some(ip) != lan_peer
            {
                markers.push(GuestMarker::peer(brain, ip));
            }
            markers.push(GuestMarker::muted_play(brain, &claim.playback_id));
        }
        guard_markers(conn, &markers).await
    }

    pub async fn legacy_guest_active(&self, marker: &GuestMarker) -> Result<bool> {
        let conn = self.lock_conn().await?;
        Ok(guest_since(&conn, marker).await?.is_some())
    }

    /// Forget retired ids past their TTL (a report that late follows the legacy rule).
    pub async fn prune_retired_playheads(&self) -> Result<u64> {
        let conn = self.lock_write_conn().await?;
        let cutoff = (Utc::now() - Duration::days(RETIRED_TTL_DAYS)).to_rfc3339();
        conn.execute(
            "DELETE FROM playhead_retired WHERE retired_at < ?1",
            (cutoff,),
        )
        .await
        .context("failed to prune retired playheads")
    }

    /// Fence one live progress write against the lease, and (when accepted) write the
    /// legacy row and its receipt projection in the same transaction.
    pub async fn apply_fenced_progress(&self, write: FencedProgress) -> Result<FenceOutcome> {
        // A late receipt still belongs to the viewer who started playback.
        // A switch on the room must never redirect progress or its cache.
        viewer::scope(write.viewer_id.clone(), self.apply_viewer_progress(write)).await
    }

    async fn apply_viewer_progress(&self, write: FencedProgress) -> Result<FenceOutcome> {
        self.know_title(&write.progress.media_id).await?;
        let conn = self.lock_write_conn().await?;
        viewer::writable(&conn, &write.viewer_id).await?;
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .context("failed to begin fenced progress transaction")?;
        let mut bridge = works::LegacyBridge::new();
        let result = self.fenced_conn(&conn, &write, &mut bridge).await;
        match result {
            Ok((outcome, stored)) => {
                self.commit_and_publish(&conn, "failed to commit fenced progress", || {
                    if let Some(progress) = &stored {
                        self.cache.store_progress(progress, &bridge);
                    }
                    bridge.publish(&self.cache);
                })
                .await?;
                Ok(outcome)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    async fn fenced_conn(
        &self,
        conn: &Connection,
        write: &FencedProgress,
        bridge: &mut works::LegacyBridge,
    ) -> Result<(FenceOutcome, Option<WatchProgress>)> {
        let key = self.unit_key(&PlayheadKey::of_progress(&write.viewer_id, &write.progress));
        let current = select_by_key(conn, &self.cache, &key).await?;
        let writer = &write.writer;
        let same_writer = |p: &Playhead| {
            p.owner()
                .same_as(writer.device.as_deref(), writer.peer.as_deref())
        };
        // After Guest night or deletion only a fresh lease on this very
        // unit can resume anonymous writes. Still enforce ownership and
        // sequence floors below.
        if let ProgressFence::UnscopedLegacy {
            marker,
            recovered_id,
        } = &write.fence
        {
            if guarded_legacy_play(conn, marker, current.as_ref()).await? {
                return Ok((FenceOutcome::Guest, None));
            }
            // The lookup before viewer selection is only a snapshot. A
            // replay, handoff or second viewer can intervene before BEGIN.
            match (
                legacy_play(conn, &self.cache, &key, writer).await?,
                recovered_id,
            ) {
                (LegacyPlay::Unknown, None) => {}
                (LegacyPlay::Current { playback_id, .. }, Some(id))
                    if playback_id == *id
                        && current.as_ref().is_some_and(|p| p.playback_id == *id) => {}
                _ => return Ok((FenceOutcome::Superseded { current: None }, None)),
            }
        }
        // Decide ownership first; nothing is written for a superseded writer.
        let mut lease = match (&write.fence, current) {
            (
                ProgressFence::Lease {
                    playback_id,
                    event_seq,
                },
                Some(current),
            ) => {
                // The current id alone is not enough: ids are broadcast to every screen,
                // so only the screen that holds the lease may write under it.
                let ours = current.playback_id == *playback_id && same_writer(&current);
                let switching = !ours && current.awaits_switch_from(playback_id, writer);
                if !ours && !switching {
                    return Ok((
                        FenceOutcome::Superseded {
                            current: Some(current),
                        },
                        None,
                    ));
                }
                // The old source plays on while its replacement resolves: late, not lost. Once
                // the replacement has had its time, the unit goes back to what really plays. The
                // owner may not change here, as `epoch` does not.
                let reclaimed =
                    if switching && !write.stopped && current.switch_lapsed(write.received_at) {
                        select_retired(conn, playback_id).await?.filter(|lease| {
                            lease.key == current.key
                                && lease.owner.device == current.owner_device
                                && lease
                                    .owner
                                    .same_as(writer.device.as_deref(), writer.peer.as_deref())
                        })
                    } else {
                        None
                    };
                if switching && reclaimed.is_none() {
                    return Ok((FenceOutcome::OutOfOrder, None));
                }
                let floor = reclaimed
                    .as_ref()
                    .map_or(current.last_event_seq, |lease| lease.last_event_seq);
                match (event_seq, floor) {
                    (Some(seq), Some(last)) if *seq <= last => {
                        return Ok((FenceOutcome::OutOfOrder, None));
                    }
                    // Once a lease is sequenced, an unsequenced write can't land on it.
                    (None, Some(_)) => return Ok((FenceOutcome::OutOfOrder, None)),
                    _ => {}
                }
                Some(match reclaimed {
                    Some(lease) => {
                        let epoch = current.epoch;
                        reinstate(conn, current, playback_id.clone(), lease, epoch).await?
                    }
                    None => current,
                })
            }
            (ProgressFence::Lease { playback_id, .. }, None) => {
                if retired_viewer(conn, playback_id).await?.is_some() {
                    return Ok((FenceOutcome::Superseded { current: None }, None));
                }
                // An id that leads another unit (the same session moved on) may adopt this
                // free unit only for the same viewer and the same writer: a lease minted
                // under a named viewer never migrates onto the household after the
                // audience decays.
                if let Some(elsewhere) = select_by_playback(conn, playback_id).await?
                    && (elsewhere.key.viewer_id != key.viewer_id || !same_writer(&elsewhere))
                {
                    return Ok((
                        FenceOutcome::Superseded {
                            current: Some(elsewhere),
                        },
                        None,
                    ));
                }
                let acquired = acquire_conn(
                    conn,
                    &self.cache,
                    &key,
                    Claim {
                        owner: writer,
                        playback_id,
                        position_secs: Some(write.progress.position_secs),
                        playing: None,
                    },
                    write.received_at,
                )
                .await?;
                Some(acquired.playhead)
            }
            (ProgressFence::Legacy | ProgressFence::UnscopedLegacy { .. }, Some(current)) => {
                if !same_writer(&current) {
                    return Ok((
                        FenceOutcome::Superseded {
                            current: Some(current),
                        },
                        None,
                    ));
                }
                // The owner itself, unsequenced, after its lease took a sequence floor: a
                // late or replayed write from before it sequenced (or a downgraded build)
                // never lands over sequenced progress. Stale, not superseded: the lease is
                // still this writer's.
                if current.last_event_seq.is_some() {
                    return Ok((FenceOutcome::OutOfOrder, None));
                }
                Some(current)
            }
            (ProgressFence::Legacy | ProgressFence::UnscopedLegacy { .. }, None) => None,
        };
        let mut progress = write.progress.clone();
        let timed = write.timer_bookmark_secs.is_some();
        if timed {
            progress.watched = false;
        }
        if let Some(lease) = lease.as_ref() {
            // The lease and the clients coalesce series, anime and tv spellings.
            // Order a rewatch after this viewer's newest receipt for this unit,
            // even when an import under another spelling had a future clock.
            let stored = {
                let map = read(&self.cache.progress);
                self.cache
                    .spellings(&progress.media_id)
                    .iter()
                    .filter_map(|id| map.get(id))
                    .flatten()
                    .filter(|r| r.season == progress.season && r.episode == progress.episode)
                    .map(|r| r.last_played)
                    .max()
                    .max(lease.receipt_at)
            };
            let mut at = write.received_at;
            if let Some(stored) = stored
                && stored >= at
            {
                at = stored + Duration::milliseconds(1);
            }
            progress.last_played = at;
        }
        let tombstoned = self
            .cache
            .tombstone(&progress.media_id)
            .is_some_and(|cleared| progress.last_played <= cleared);
        let mut changed = 0;
        let mut stored = None;
        if !tombstoned && (timed || works::predicts_change(&self.cache, &progress)) {
            changed = super::super::upsert_watch_progress_conn(conn, &progress, timed).await?;
            if changed > 0 {
                bridge.note_progress(&progress, timed);
                bridge.flush(conn, &self.cache).await?;
                stored = Some(progress.clone());
            }
        }
        // An unsequenced player can send the same position and clock twice at
        // EOF, changing only the file. An older or tombstoned row never qualifies.
        if changed > 0
            || (!tombstoned
                && progress.episode.is_some()
                && self
                    .cache
                    .exact_progress(&progress.media_id, progress.season, progress.episode)
                    .is_some_and(|row| {
                        row.last_played == progress.last_played
                            && row.position_secs == progress.position_secs
                    }))
        {
            self.write_part_bookmark(conn, bridge, &progress, write.part_bookmark.as_ref())
                .await?;
        }
        if let Some(lease) = lease.as_mut() {
            if let ProgressFence::Lease {
                event_seq: Some(seq),
                ..
            } = &write.fence
            {
                lease.last_event_seq = Some(*seq);
            }
            if write.timer_bookmark_secs.is_some() {
                lease.timer_bookmark_secs = write.timer_bookmark_secs;
            }
            lease.position_secs = Some(progress.position_secs);
            lease.receipt_at = Some(progress.last_played);
            lease.client_played_at = Some(write.progress.last_played);
            write_row(conn, lease).await?;
        }
        Ok((
            FenceOutcome::Applied {
                changed,
                playhead: lease,
                progress,
            },
            stored,
        ))
    }
}

/// The selected viewer's fenced receipts, read inside the batch's own write transaction: a
/// history import never overwrites a unit whose fenced receipt is newer than it.
pub(crate) struct ReceiptFence {
    /// Keyed by the title key, so the legacy `series:` / `anime:` / `tv:` (and IMDb)
    /// spellings of one show all meet the same receipt.
    receipts: std::collections::HashMap<(String, i64, i64), DateTime<Utc>>,
    now: DateTime<Utc>,
}

impl ReceiptFence {
    /// Scan on the connection that holds the write transaction (no TOCTOU window).
    pub(crate) async fn scan(conn: &Connection, cache: &DbCache) -> Result<Self> {
        let mut receipts = std::collections::HashMap::new();
        let mut rows = conn
            .query(
                "SELECT title_key, season_num, unit_num, receipt_at FROM playheads \
                 WHERE viewer_id = ?1 AND receipt_at IS NOT NULL",
                (viewer::current(),),
            )
            .await
            .context("failed to scan fenced receipts")?;
        while let Some(row) = rows.next().await? {
            let title: String = row.get(0)?;
            let key = (cache.title_key(&title), row.get(1)?, row.get(2)?);
            let at = parse_timestamp(&row.get::<String>(3)?);
            receipts
                .entry(key)
                .and_modify(|seen: &mut DateTime<Utc>| *seen = (*seen).max(at))
                .or_insert(at);
        }
        drop(rows);
        Ok(Self {
            receipts,
            now: Utc::now(),
        })
    }

    /// May this history row land? Only when it is newer than the fenced receipt for its
    /// unit (a future device clock counts as now).
    pub(crate) fn admits(&self, item: &WatchProgress, cache: &DbCache) -> bool {
        let key = PlayheadKey::of_progress(&viewer::current(), item);
        let played = item.last_played.min(self.now);
        self.receipts
            .get(&(
                cache.title_key(&key.title_key),
                key.season_num,
                key.unit_num,
            ))
            .is_none_or(|receipt| *receipt < played)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use velvet_proto::MediaKind;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    async fn db(name: &str) -> VelvetDb {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "velvet-playhead-{name}-{}-{}-{n}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        VelvetDb::open(&path).await.unwrap()
    }

    fn episode(position: f64, device_clock: DateTime<Utc>) -> WatchProgress {
        WatchProgress {
            media_id: "series:1399".into(),
            kind: MediaKind::Series,
            title: "Night Show".into(),
            season: Some(2),
            episode: Some(5),
            position_secs: position,
            duration_secs: Some(3600.0 * 2.0),
            percent: (position / 72.0) as f32,
            watched: false,
            last_played: device_clock,
        }
    }

    fn tv() -> LeaseOwner {
        LeaseOwner {
            device: Some("tv-1".into()),
            peer: Some("192.168.1.20".into()),
            name: "Living Room".into(),
        }
    }

    fn phone() -> LeaseOwner {
        LeaseOwner {
            device: None,
            peer: Some("192.168.1.31".into()),
            name: "this phone".into(),
        }
    }

    fn write(progress: WatchProgress, fence: ProgressFence, writer: LeaseOwner) -> FencedProgress {
        FencedProgress {
            part_bookmark: None,
            viewer_id: HOUSEHOLD_VIEWER.into(),
            progress,
            fence,
            writer,
            timer_bookmark_secs: None,
            stopped: false,
            received_at: Utc::now(),
        }
    }

    fn lease(id: &str) -> ProgressFence {
        ProgressFence::Lease {
            playback_id: id.into(),
            event_seq: None,
        }
    }

    async fn stored(db: &VelvetDb) -> f64 {
        db.watch_progress("series:1399", Some(2), Some(5))
            .await
            .unwrap()
            .unwrap()
            .position_secs
    }

    #[tokio::test]
    async fn timer_stop_survives_lease_transfer_restart_and_history_undo() {
        let path = std::env::temp_dir().join(format!("velvet-timer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let file = path.join("velvet.db");
        let db = VelvetDb::open(&file).await.unwrap();
        let mut stopped = write(episode(7100.0, Utc::now()), lease("bedtime"), phone());
        stopped.timer_bookmark_secs = Some(4000.0);
        stopped.progress.watched = true;
        let key = PlayheadKey::of_progress(HOUSEHOLD_VIEWER, &stopped.progress);
        db.apply_fenced_progress(stopped).await.unwrap();
        assert_eq!(
            db.playhead(&key)
                .await
                .unwrap()
                .unwrap()
                .timer_bookmark_secs,
            Some(4000.0)
        );
        db.acquire_playhead(&key, &tv(), "morning", None)
            .await
            .unwrap();
        drop(db);

        let db = VelvetDb::open(&file).await.unwrap();
        let work = db
            .resolve_legacy_media_id("series:1399")
            .await
            .unwrap()
            .unwrap();
        let removed = db.remove_history("series:1399").await.unwrap();
        assert!(db.continue_watching_items().await.unwrap().is_empty());
        let restored = db
            .restore_history(&removed.removal_id)
            .await
            .unwrap()
            .unwrap();
        assert!(!restored.latest_progress.unwrap().watched);
        drop(db);

        let db = VelvetDb::open(&file).await.unwrap();
        let row = db
            .latest_media_progress("anime:1399", MediaKind::Anime)
            .await
            .unwrap()
            .unwrap();
        assert!(!row.watched);
        assert_eq!(row.position_secs, 7100.0);
        assert!(row.percent > 95.0);
        let cards = db.continue_watching_items().await.unwrap();
        assert_eq!(cards[0].progress.as_ref().unwrap().position_secs, 7100.0);
        assert!(
            !db.watch_receipts_for_work(HOUSEHOLD_VIEWER, work)
                .await
                .unwrap()[0]
                .watched
        );
        assert!(!db.recent_watch_receipts(HOUSEHOLD_VIEWER, 1).await.unwrap()[0].watched);
        assert!(
            !db.unit_watched(
                HOUSEHOLD_VIEWER,
                work,
                velvet_proto::UnitKind::Episode,
                Some(2),
                5
            )
            .await
            .unwrap()
        );
        db.apply_fenced_progress(write(episode(7110.0, Utc::now()), lease("morning"), tv()))
            .await
            .unwrap();
        assert!(
            db.watch_progress("series:1399", Some(2), Some(5))
                .await
                .unwrap()
                .unwrap()
                .watched
        );
        assert!(
            db.watch_receipts_for_work(HOUSEHOLD_VIEWER, work)
                .await
                .unwrap()[0]
                .watched
        );
        assert!(db.continue_watching_items().await.unwrap().is_empty());
        drop(db);
        std::fs::remove_dir_all(path).unwrap();
    }

    /// The P0 bug: TV 1:12 at night → phone 1:48 in bed → TV woken in the morning reports
    /// its stale 1:12 (fenced id, legacy build and a skewed clock): 1:48 survives every one.
    #[tokio::test]
    async fn overnight_tv_phone_tv_never_clobbers_the_phone_playhead() {
        let db = db("overnight").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        let night = Utc::now() - Duration::hours(8);
        // 1. TV plays to 1:12.
        let first = db
            .acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        assert_eq!(first.playhead.epoch, 1);
        let applied = db
            .apply_fenced_progress(write(episode(4320.0, night), lease("p-tv"), tv()))
            .await
            .unwrap();
        assert!(matches!(applied, FenceOutcome::Applied { changed: 1, .. }));
        assert_eq!(stored(&db).await, 4320.0);
        // 2. The phone takes it and plays to 1:48.
        let caught = db
            .acquire_playhead(&key, &phone(), "p-phone", Some(4315.0))
            .await
            .unwrap();
        assert!(caught.moved);
        assert_eq!(caught.playhead.epoch, 2);
        assert_eq!(caught.playhead.prev_playback_id.as_deref(), Some("p-tv"));
        let phone_at = night + Duration::minutes(40);
        let applied = db
            .apply_fenced_progress(write(episode(6480.0, phone_at), lease("p-phone"), phone()))
            .await
            .unwrap();
        assert!(matches!(applied, FenceOutcome::Applied { .. }));
        assert_eq!(stored(&db).await, 6480.0);
        // 3. Morning: the TV's Back flushes 1:12 under its old id, with a clock far ahead.
        let morning_skewed = Utc::now() + Duration::days(2);
        let stale = db
            .apply_fenced_progress(write(episode(4320.0, morning_skewed), lease("p-tv"), tv()))
            .await
            .unwrap();
        assert!(
            matches!(stale, FenceOutcome::Superseded { current: Some(ref p) } if p.playback_id == "p-phone")
        );
        // An older TV build sends no playback id at all.
        let legacy = db
            .apply_fenced_progress(write(
                episode(4320.0, morning_skewed),
                ProgressFence::Legacy,
                tv(),
            ))
            .await
            .unwrap();
        assert!(matches!(legacy, FenceOutcome::Superseded { .. }));
        // 4. Back on the TV: a fresh play takes the playhead back from 1:48.
        assert_eq!(stored(&db).await, 6480.0, "1:48 must never be clobbered");
        let back = db
            .acquire_playhead(&key, &tv(), "p-tv-2", None)
            .await
            .unwrap();
        assert_eq!(back.playhead.epoch, 3);
        assert_eq!(back.playhead.position_secs, Some(6480.0));
        // The phone's late report after the TV took over is fenced too.
        let late = db
            .apply_fenced_progress(write(
                episode(6490.0, Utc::now()),
                lease("p-phone"),
                phone(),
            ))
            .await
            .unwrap();
        assert!(matches!(late, FenceOutcome::Superseded { .. }));
        assert_eq!(stored(&db).await, 6480.0);
    }

    #[tokio::test]
    async fn concurrent_reports_from_two_screens_only_the_owner_lands() {
        let db = db("race").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        db.acquire_playhead(&key, &phone(), "p-phone", None)
            .await
            .unwrap();
        let mut tasks = Vec::new();
        for i in 0..24u32 {
            let db = db.clone();
            tasks.push(tokio::spawn(async move {
                let (fence, writer, pos) = if i % 2 == 0 {
                    (lease("p-tv"), tv(), 1000.0 + f64::from(i))
                } else {
                    (lease("p-phone"), phone(), 5000.0 + f64::from(i))
                };
                db.apply_fenced_progress(write(episode(pos, Utc::now()), fence, writer))
                    .await
                    .unwrap()
            }));
        }
        let mut applied = 0;
        for task in tasks {
            match task.await.unwrap() {
                FenceOutcome::Applied { progress, .. } => {
                    applied += 1;
                    assert!(
                        progress.position_secs >= 5000.0,
                        "a TV write slipped through"
                    );
                }
                FenceOutcome::Superseded { .. } => {}
                FenceOutcome::OutOfOrder => panic!("no sequence was sent"),
                FenceOutcome::Guest => panic!("an identified lease was muted"),
            }
        }
        assert_eq!(applied, 12);
        assert!(stored(&db).await >= 5000.0);
    }

    /// A deferred acquisition acts only while the lease it was planned against still holds
    /// the unit: a TV that restarted (same owner, new id) or another screen that took it
    /// since is left alone, and nothing is written.
    #[tokio::test]
    async fn an_expecting_acquisition_never_takes_a_lease_that_moved_on() {
        let db = db("expect").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        let planned = db
            .acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap()
            .playhead;
        let expect = LeaseExpectation {
            playback_id: Some("p-tv".into()),
            epoch: Some(planned.epoch),
            ..Default::default()
        };
        // The TV restarts the episode before the phone's first frame: same owner, new id.
        db.acquire_playhead(&key, &tv(), "p-tv-2", None)
            .await
            .unwrap();
        let refused = db
            .acquire_playhead_expecting(&key, &phone(), "p-phone", Some(60.0), Some(&expect))
            .await
            .unwrap();
        assert!(refused.is_none());
        let now = db.playhead(&key).await.unwrap().unwrap();
        assert_eq!(
            now.playback_id, "p-tv-2",
            "the restarted TV keeps its lease"
        );
        assert_eq!(now.epoch, planned.epoch);
        // Still the planned lease: it acts (and a repeat under its own id is a no-op).
        let key2 = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(6));
        let planned = db
            .acquire_playhead(&key2, &tv(), "p-tv-6", None)
            .await
            .unwrap()
            .playhead;
        let expect = LeaseExpectation {
            playback_id: Some("p-tv-6".into()),
            epoch: Some(planned.epoch),
            ..Default::default()
        };
        let taken = db
            .acquire_playhead_expecting(&key2, &phone(), "p-phone-6", Some(60.0), Some(&expect))
            .await
            .unwrap()
            .unwrap();
        assert!(taken.moved);
        let again = db
            .acquire_playhead_expecting(&key2, &phone(), "p-phone-6", None, Some(&expect))
            .await
            .unwrap()
            .unwrap();
        assert!(!again.moved);
        // Planned with no lease at all: a lease taken since is not the plan's to move.
        let key3 = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(7));
        db.acquire_playhead(&key3, &tv(), "p-late", None)
            .await
            .unwrap();
        let none = LeaseExpectation::default();
        assert!(
            db.acquire_playhead_expecting(&key3, &phone(), "p-phone-7", None, Some(&none))
                .await
                .unwrap()
                .is_none()
        );
    }

    /// Once the owner's lease carries a sequence floor, the owner's own unsequenced write
    /// (no playback id, no event_seq) is stale and changes nothing; before any floor, a
    /// legacy build's writes still land.
    #[tokio::test]
    async fn an_unsequenced_write_from_the_owner_cannot_land_once_the_lease_is_sequenced() {
        let db = db("legacy-floor").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        assert!(
            matches!(
                db.apply_fenced_progress(write(
                    episode(300.0, Utc::now()),
                    ProgressFence::Legacy,
                    tv()
                ))
                .await
                .unwrap(),
                FenceOutcome::Applied { .. }
            ),
            "no floor yet: a legacy build still writes"
        );
        let seq = |n| ProgressFence::Lease {
            playback_id: "p-tv".into(),
            event_seq: Some(n),
        };
        assert!(matches!(
            db.apply_fenced_progress(write(
                episode(600.0, Utc::now()),
                seq(1_700_000_000_000),
                tv()
            ))
            .await
            .unwrap(),
            FenceOutcome::Applied { .. }
        ));
        assert!(matches!(
            db.apply_fenced_progress(write(
                episode(120.0, Utc::now()),
                ProgressFence::Legacy,
                tv()
            ))
            .await
            .unwrap(),
            FenceOutcome::OutOfOrder
        ));
        assert_eq!(
            stored(&db).await,
            600.0,
            "the unsequenced write changed nothing"
        );
        let lease = db.playhead(&key).await.unwrap().unwrap();
        assert_eq!(lease.position_secs, Some(600.0));
        assert_eq!(lease.last_event_seq, Some(1_700_000_000_000));
    }

    #[tokio::test]
    async fn sequence_numbers_reject_reordered_reports() {
        let db = db("seq").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        let seq = |n| ProgressFence::Lease {
            playback_id: "p-tv".into(),
            event_seq: Some(n),
        };
        assert!(matches!(
            db.apply_fenced_progress(write(episode(600.0, Utc::now()), seq(7), tv()))
                .await
                .unwrap(),
            FenceOutcome::Applied { .. }
        ));
        assert!(matches!(
            db.apply_fenced_progress(write(episode(300.0, Utc::now()), seq(6), tv()))
                .await
                .unwrap(),
            FenceOutcome::OutOfOrder
        ));
        assert!(matches!(
            db.apply_fenced_progress(write(episode(300.0, Utc::now()), seq(7), tv()))
                .await
                .unwrap(),
            FenceOutcome::OutOfOrder
        ));
        assert_eq!(stored(&db).await, 600.0);
    }

    #[tokio::test]
    async fn an_unscoped_write_rechecks_the_unit_across_viewers_before_commit() {
        let db = db("legacy-viewer").await;
        let sam = PlayheadKey::for_media("viewer:sam", "tv:1399", Some(2), Some(5));
        let lee = PlayheadKey::for_media("viewer:lee", "anime:1399", Some(2), Some(5));
        let peer = LeaseOwner {
            peer: tv().peer,
            ..Default::default()
        };
        let mut late = write(
            episode(300.0, Utc::now()),
            ProgressFence::UnscopedLegacy {
                marker: GuestMarker::device("brain", "tv-1"),
                recovered_id: None,
            },
            tv(),
        );
        assert_eq!(
            db.legacy_play(&lee, &tv()).await.unwrap(),
            LegacyPlay::Unknown
        );
        // Another viewer acquired this unit between lookup and commit.
        db.acquire_playhead(&sam, &tv(), "sam", None).await.unwrap();
        assert!(matches!(
            db.apply_fenced_progress(late.clone()).await.unwrap(),
            FenceOutcome::Superseded { current: None }
        ));
        assert!(db.title_watch_progress("series:1399").is_empty());

        // Even a valid recovery becomes ambiguous if a second TV on
        // this peer starts the same unit before the anonymous write.
        late.viewer_id = sam.viewer_id.clone();
        late.writer = peer.clone();
        late.fence = ProgressFence::UnscopedLegacy {
            marker: GuestMarker::peer("brain", "192.168.1.20".parse().unwrap()),
            recovered_id: Some("sam".into()),
        };
        let other_tv = LeaseOwner {
            device: Some("tv-2".into()),
            ..tv()
        };
        db.acquire_playhead(&lee, &other_tv, "lee", None)
            .await
            .unwrap();
        assert_eq!(
            db.legacy_play(&sam, &peer).await.unwrap(),
            LegacyPlay::Ambiguous
        );
        assert!(matches!(
            db.apply_fenced_progress(late).await.unwrap(),
            FenceOutcome::Superseded { current: None }
        ));
        assert!(
            db.playhead(&sam)
                .await
                .unwrap()
                .unwrap()
                .position_secs
                .is_none()
        );
        assert!(matches!(db.legacy_play(&lee, &tv()).await.unwrap(),
            LegacyPlay::Current { playback_id, .. } if playback_id == "sam"));

        // A displaced TV is stale, even when the room now has no lease
        // of its own. A different episode remains available to legacy TVs.
        db.acquire_playhead(&sam, &phone(), "catch", None)
            .await
            .unwrap();
        assert_eq!(
            db.legacy_play(&lee, &tv()).await.unwrap(),
            LegacyPlay::Superseded
        );
        let next = PlayheadKey { unit_num: 6, ..sam };
        assert_eq!(
            db.legacy_play(&next, &tv()).await.unwrap(),
            LegacyPlay::Unknown
        );
    }

    #[tokio::test]
    async fn legacy_writers_only_land_without_a_lease_or_as_its_owner() {
        let db = db("legacy").await;
        // No lease: the old rule (device clock) applies unchanged.
        let t0 = Utc::now() - Duration::minutes(5);
        assert!(matches!(
            db.apply_fenced_progress(write(episode(100.0, t0), ProgressFence::Legacy, tv()))
                .await
                .unwrap(),
            FenceOutcome::Applied {
                changed: 1,
                playhead: None,
                ..
            }
        ));
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "anime:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        // Same TV by bearer device id, or the same open-LAN peer: accepted.
        let open_lan_tv = LeaseOwner {
            device: None,
            peer: Some("192.168.1.20".into()),
            name: String::new(),
        };
        assert!(matches!(
            db.apply_fenced_progress(write(
                episode(200.0, t0),
                ProgressFence::Legacy,
                open_lan_tv
            ))
            .await
            .unwrap(),
            FenceOutcome::Applied { .. }
        ));
        // A brand-new id on a free unit adopts it; an unknown id on a leased unit is refused.
        let fresh = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "movie:9", None, None);
        let mut movie = episode(50.0, Utc::now());
        movie.media_id = "movie:9".into();
        movie.kind = MediaKind::Movie;
        movie.season = None;
        movie.episode = None;
        assert!(matches!(
            db.apply_fenced_progress(write(movie.clone(), lease("p-new"), phone())).await.unwrap(),
            FenceOutcome::Applied { playhead: Some(ref p), .. } if p.playback_id == "p-new"
        ));
        assert_eq!(
            db.playhead(&fresh)
                .await
                .unwrap()
                .unwrap()
                .owner_peer
                .as_deref(),
            Some("192.168.1.31")
        );
        assert!(matches!(
            db.apply_fenced_progress(write(movie, lease("p-other"), tv()))
                .await
                .unwrap(),
            FenceOutcome::Superseded { .. }
        ));
    }

    #[tokio::test]
    async fn undo_restores_the_previous_lease_and_batch_imports_respect_receipts() {
        let db = db("undo").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        db.acquire_playhead(&key, &phone(), "p-phone", None)
            .await
            .unwrap();
        let restored = db
            .restore_previous_playhead("p-phone")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.playback_id, "p-tv");
        assert_eq!(restored.owner_device.as_deref(), Some("tv-1"));
        assert_eq!(restored.epoch, 3);
        assert!(matches!(
            db.apply_fenced_progress(write(episode(900.0, Utc::now()), lease("p-tv"), tv()))
                .await
                .unwrap(),
            FenceOutcome::Applied { .. }
        ));
        assert!(matches!(
            db.apply_fenced_progress(write(episode(901.0, Utc::now()), lease("p-phone"), phone()))
                .await
                .unwrap(),
            FenceOutcome::Superseded { .. }
        ));
        // A history import older than the fenced receipt is skipped.
        let old = episode(10.0, Utc::now() - Duration::days(3));
        assert_eq!(db.upsert_watch_progress_batch(&[old]).await.unwrap(), 0);
        assert_eq!(stored(&db).await, 900.0);
        assert!(db.prune_retired_playheads().await.is_ok());
    }

    /// Ids are broadcast to every screen: knowing one is not owning it. A sequenced lease
    /// also refuses an unsequenced write.
    #[tokio::test]
    async fn only_the_lease_owner_writes_under_its_id_and_sequencing_sticks() {
        let db = db("owner").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        let seq = |n| ProgressFence::Lease {
            playback_id: "p-tv".into(),
            event_seq: Some(n),
        };
        assert!(matches!(
            db.apply_fenced_progress(write(episode(600.0, Utc::now()), seq(1), tv()))
                .await
                .unwrap(),
            FenceOutcome::Applied { .. }
        ));
        // Another screen replaying the TV's id is refused, sequenced or not.
        let intruder = LeaseOwner {
            device: Some("screen:lan:192.168.1.66".into()),
            peer: Some("192.168.1.66".into()),
            name: "Phone".into(),
        };
        assert!(matches!(
            db.apply_fenced_progress(write(episode(10.0, Utc::now()), seq(99), intruder.clone())).await.unwrap(),
            FenceOutcome::Superseded { current: Some(ref p) } if p.playback_id == "p-tv"
        ));
        assert!(matches!(
            db.apply_fenced_progress(write(episode(10.0, Utc::now()), lease("p-tv"), intruder))
                .await
                .unwrap(),
            FenceOutcome::Superseded { .. }
        ));
        // The owner itself can't drop back to unsequenced writes once it sequenced.
        assert!(matches!(
            db.apply_fenced_progress(write(episode(20.0, Utc::now()), lease("p-tv"), tv()))
                .await
                .unwrap(),
            FenceOutcome::OutOfOrder
        ));
        assert_eq!(stored(&db).await, 600.0);
    }

    fn sequenced(id: &str, seq: i64) -> ProgressFence {
        ProgressFence::Lease {
            playback_id: id.into(),
            event_seq: Some(seq),
        }
    }

    fn exactly(id: &str, owner: &str) -> LeaseExpectation {
        LeaseExpectation {
            playback_id: Some(id.into()),
            exact_owner: Some(owner.into()),
            ..Default::default()
        }
    }

    async fn retired(db: &VelvetDb, id: &str) -> RetiredPlay {
        db.retired_play(id, HOUSEHOLD_VIEWER, &tv(), Utc::now())
            .await
            .unwrap()
    }

    /// A strict fence is checked inside the transaction: a newer play on the *same* TV, a
    /// phone's lease and no lease at all each refuse it, and nothing is written.
    #[tokio::test]
    async fn a_strict_expectation_needs_that_exact_lease_on_that_device() {
        let db = db("strict").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        let strict = exactly("b", "tv-1");
        let take = async |id: &str, expect: &LeaseExpectation| {
            db.acquire_playhead_expecting(&key, &tv(), id, None, Some(expect))
                .await
                .unwrap()
        };
        assert!(take("a2", &strict).await.is_none(), "no lease to replace");
        db.acquire_playhead(&key, &tv(), "b", None).await.unwrap();
        // Two rollbacks race for the same lease: only one can still find B.
        let (one, two) = tokio::join!(take("a2", &strict), take("a3", &strict));
        assert_eq!(one.is_some() as u8 + two.is_some() as u8, 1);
        db.acquire_playhead(&key, &tv(), "c", None).await.unwrap();
        assert!(
            take("a4", &strict).await.is_none(),
            "newer pick C keeps its lease"
        );
        assert_eq!(db.playhead(&key).await.unwrap().unwrap().playback_id, "c");
        db.acquire_playhead(&key, &phone(), "phone", None)
            .await
            .unwrap();
        assert!(take("a5", &exactly("phone", "tv-1")).await.is_none());
        assert_eq!(
            db.playhead(&key).await.unwrap().unwrap().playback_id,
            "phone"
        );
    }

    /// Two switches in a row are cancelled before they start: each time the unit goes back to
    /// the source still playing, under its own id and with its sequence floor.
    #[tokio::test]
    async fn abandoned_switches_give_the_unit_back_with_its_event_seq_floor() {
        let db = db("abandon").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "a", None).await.unwrap();
        let now = Utc::now();
        db.apply_fenced_progress(write(episode(500.0, now), sequenced("a", 7), tv()))
            .await
            .unwrap();
        for switch in ["b", "c"] {
            let taken = db
                .acquire_playhead_expecting(&key, &tv(), switch, None, Some(&exactly("a", "tv-1")))
                .await
                .unwrap()
                .expect("the restored lease is A's own again");
            assert!(!taken.moved);
            // The source on screen keeps reporting: late, never superseded, nothing written.
            assert_eq!(retired(&db, "a").await, RetiredPlay::Switching);
            let late = db
                .apply_fenced_progress(write(episode(510.0, now), sequenced("a", 8), tv()))
                .await
                .unwrap();
            assert!(matches!(late, FenceOutcome::OutOfOrder));
            let pending = db.playhead(&key).await.unwrap().unwrap();
            assert_eq!(pending.playback_id, switch);
            assert_eq!((pending.last_event_seq, pending.receipt_at), (None, None));
            assert!(
                db.restore_abandoned_switch(switch, "tv-2")
                    .await
                    .unwrap()
                    .is_none(),
                "only the TV that made the switch can drop it"
            );
            let back = db
                .restore_abandoned_switch(switch, "tv-1")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(back.playback_id, "a");
            assert_eq!(back.last_event_seq, Some(7));
            assert_eq!(back.epoch, 1, "the owner never changed");
            // Dropping it twice changes nothing.
            assert!(
                db.restore_abandoned_switch(switch, "tv-1")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        let replay = db
            .apply_fenced_progress(write(episode(400.0, now), sequenced("a", 7), tv()))
            .await
            .unwrap();
        assert!(matches!(replay, FenceOutcome::OutOfOrder));
        let next = db
            .apply_fenced_progress(write(episode(520.0, now), sequenced("a", 9), tv()))
            .await
            .unwrap();
        assert!(matches!(next, FenceOutcome::Applied { .. }));
        assert_eq!(stored(&db).await, 520.0);
    }

    /// C is picked while B still resolves. C stands in for B, so dropping C goes back to A,
    /// even when A itself had not reported yet.
    #[tokio::test]
    async fn a_switch_over_an_unstarted_switch_still_returns_to_what_plays() {
        let db = db("abandon-chain").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "yesterday", None)
            .await
            .unwrap();
        db.acquire_playhead(&key, &tv(), "a", None).await.unwrap();
        db.acquire_playhead_expecting(&key, &tv(), "b", None, Some(&exactly("a", "tv-1")))
            .await
            .unwrap()
            .unwrap();
        let playing = LeaseExpectation {
            playback_id: Some("b".into()),
            playing: Some("a".into()),
            ..Default::default()
        };
        db.acquire_playhead_expecting(&key, &tv(), "c", None, Some(&playing))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retired(&db, "a").await, RetiredPlay::Switching);
        // B's own late clean-up is no longer about the lease.
        assert!(
            db.restore_abandoned_switch("b", "tv-1")
                .await
                .unwrap()
                .is_none()
        );
        let back = db.restore_abandoned_switch("c", "tv-1").await.unwrap();
        assert_eq!(back.unwrap().playback_id, "a");
    }

    /// A plays while the viewer picks B, C, then D. The replies come back in any order, but the
    /// unit only ever goes to a later pick, and always remembers A as what really plays.
    #[tokio::test]
    async fn a_later_switch_replaces_an_unreported_one_and_an_earlier_never_does() {
        let db = db("switch-order").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "a", None).await.unwrap();
        let nth = |seq: Option<u64>, owner: &str| LeaseExpectation {
            playing: Some("a".into()),
            switch_seq: seq,
            ..exactly("a", owner)
        };
        let take = async |id: &str, expect: &LeaseExpectation| {
            db.acquire_playhead_expecting(&key, &tv(), id, None, Some(expect))
                .await
                .unwrap()
        };
        let holder = async || db.playhead(&key).await.unwrap().unwrap();
        // B's reply is lost. The next pick needs no other proof than its place in the order.
        assert!(take("b", &nth(Some(1), "tv-1")).await.is_some());
        // Cancelled C is slow. D overtakes it and starts, still unreported.
        assert!(take("d", &nth(Some(3), "tv-1")).await.is_some());
        assert_eq!(holder().await.prev_playback_id.as_deref(), Some("a"));
        for late in [
            nth(Some(2), "tv-1"),
            nth(Some(3), "tv-1"),
            // A client that keeps no order still needs the exact lease.
            nth(None, "tv-1"),
            nth(Some(9), "tv-2"),
            // Nor does an outage recovery the viewer has since picked past.
            LeaseExpectation {
                playback_id: Some("d".into()),
                playing: Some("a".into()),
                switch_seq: Some(2),
                ..Default::default()
            },
        ] {
            let d = holder().await;
            assert!(!late.holds(Some(&d), db.switch_seq(&d)));
            assert!(take("c", &late).await.is_none(), "{late:?}");
            assert_eq!(holder().await.playback_id, "d");
        }
        // C's clean-up changes nothing for D, which reports as usual.
        let dropped = db.restore_abandoned_switch("c", "tv-1").await.unwrap();
        assert!(dropped.is_none());
        let now = Utc::now();
        let live = db
            .apply_fenced_progress(write(episode(30.0, now), sequenced("d", 1), tv()))
            .await
            .unwrap();
        assert!(matches!(live, FenceOutcome::Applied { .. }));
        // From then on D is what plays: no switch from A may replace it, however late.
        assert!(take("e", &nth(Some(4), "tv-1")).await.is_none());
        assert_eq!(holder().await.playback_id, "d");
    }

    /// Only a switch gives way to a later one. A fresh play carries no `switch_seq`, so a slow
    /// switch from the play before it is refused, however high its own.
    #[tokio::test]
    async fn a_slow_switch_never_replaces_an_unreported_fresh_play() {
        let db = db("switch-fresh").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "a", None).await.unwrap();
        db.acquire_playhead(&key, &tv(), "fresh", None)
            .await
            .unwrap();
        let slow = LeaseExpectation {
            playing: Some("a".into()),
            switch_seq: Some(1),
            ..exactly("a", "tv-1")
        };
        let fresh = db.playhead(&key).await.unwrap().unwrap();
        assert!(fresh.replaces_unreported("a"));
        assert!(!slow.holds(Some(&fresh), db.switch_seq(&fresh)));
        let taken = db
            .acquire_playhead_expecting(&key, &tv(), "b", None, Some(&slow))
            .await
            .unwrap();
        assert!(taken.is_none());
        assert_eq!(
            db.playhead(&key).await.unwrap().unwrap().playback_id,
            "fresh"
        );
    }

    /// B fails while the reply to its recovery R is lost. The rollback only knows B, but comes
    /// after R. A recovery of B that arrives later still does not take the unit back from it.
    #[tokio::test]
    async fn a_sequenced_rollback_replaces_an_unreported_recovery_of_the_failed_source() {
        let db = db("rollback-recovery").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "b", None).await.unwrap();
        let recovery = |current: &str, seq: u64| LeaseExpectation {
            playback_id: Some(current.into()),
            playing: Some("b".into()),
            switch_seq: Some(seq),
            ..Default::default()
        };
        let take = async |id: &str, expect: &LeaseExpectation| {
            db.acquire_playhead_expecting(&key, &tv(), id, None, Some(expect))
                .await
                .unwrap()
        };
        let r = take("r", &recovery("b", 2)).await.unwrap().playhead;
        assert_eq!(r.prev_playback_id.as_deref(), Some("b"));
        let rollback = LeaseExpectation {
            playing: Some("b".into()),
            switch_seq: Some(4),
            ..exactly("b", "tv-1")
        };
        assert!(take("a2", &rollback).await.is_some());
        assert!(take("late", &recovery("a2", 3)).await.is_none());
        assert_eq!(db.playhead(&key).await.unwrap().unwrap().playback_id, "a2");
    }

    /// The switch never reports and nobody drops it (a lost reply, an older client). A's reports
    /// are late for a minute, then the next one takes the unit back and is saved.
    #[tokio::test]
    async fn a_switch_that_never_reports_gives_the_unit_back_after_a_minute() {
        let db = db("switch-lapse").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        let now = Utc::now();
        db.acquire_playhead(&key, &tv(), "a", None).await.unwrap();
        db.apply_fenced_progress(write(episode(500.0, now), sequenced("a", 7), tv()))
            .await
            .unwrap();
        let age = async |secs: i64| {
            let conn = db.lock_conn().await.unwrap();
            let at = (Utc::now() - Duration::seconds(secs)).to_rfc3339();
            conn.execute("UPDATE playheads SET acquired_at = ?1", (at,))
                .await
                .unwrap();
        };
        let report = async |fence: ProgressFence, writer: LeaseOwner| {
            db.apply_fenced_progress(write(episode(560.0, now), fence, writer))
                .await
                .unwrap()
        };
        db.acquire_playhead(&key, &tv(), "b", None).await.unwrap();
        age(SWITCH_GRACE_SECS - 5).await;
        assert_eq!(retired(&db, "a").await, RetiredPlay::Switching);
        let early = report(sequenced("a", 8), tv()).await;
        assert!(matches!(early, FenceOutcome::OutOfOrder));

        age(SWITCH_GRACE_SECS + 5).await;
        assert_eq!(retired(&db, "a").await, RetiredPlay::Reclaimable);
        let other_viewer = db.retired_play("a", "profile:x", &tv(), Utc::now()).await;
        assert_eq!(other_viewer.unwrap(), RetiredPlay::Switching);
        // A replayed packet and another screen reclaim nothing.
        let replay = report(sequenced("a", 7), tv()).await;
        assert!(matches!(replay, FenceOutcome::OutOfOrder));
        let phone = report(sequenced("a", 9), phone()).await;
        assert!(matches!(phone, FenceOutcome::Superseded { .. }));
        assert_eq!(db.playhead(&key).await.unwrap().unwrap().playback_id, "b");
        let FenceOutcome::Applied {
            playhead: Some(back),
            ..
        } = report(sequenced("a", 9), tv()).await
        else {
            panic!("A takes its unit back");
        };
        assert_eq!((back.playback_id.as_str(), back.epoch), ("a", 1));
        assert_eq!(back.last_event_seq, Some(9));
        assert_eq!(stored(&db).await, 560.0);
        assert_eq!(retired(&db, "a").await, RetiredPlay::No);
        assert_eq!(retired(&db, "b").await, RetiredPlay::Superseded);

        // A switch that did report keeps the unit, however old it is.
        db.acquire_playhead(&key, &tv(), "c", None).await.unwrap();
        report(sequenced("c", 10), tv()).await;
        age(SWITCH_GRACE_SECS + 5).await;
        let late = report(sequenced("a", 11), tv()).await;
        assert!(matches!(late, FenceOutcome::Superseded { .. }));
    }

    /// After the minute, neither A's last report (it plays no more) nor a report under a play
    /// that was another screen's takes the unit from the switch.
    #[tokio::test]
    async fn a_lapsed_switch_keeps_the_unit_from_a_stop_and_from_another_owners_play() {
        let db = db("switch-lapse-refused").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        let later = Utc::now() + Duration::seconds(SWITCH_GRACE_SECS + 5);
        for (owner, stopped) in [(tv(), true), (phone(), false)] {
            let (a, b) = (format!("a-{stopped}"), format!("b-{stopped}"));
            db.acquire_playhead(&key, &owner, &a, None).await.unwrap();
            db.acquire_playhead(&key, &tv(), &b, None).await.unwrap();
            let switch = db.playhead(&key).await.unwrap();
            let mut report = write(episode(560.0, later), sequenced(&a, 9), tv());
            report.received_at = later;
            report.stopped = stopped;
            let late = db.apply_fenced_progress(report).await.unwrap();
            assert!(matches!(late, FenceOutcome::OutOfOrder), "{a}: {late:?}");
            assert_eq!(db.playhead(&key).await.unwrap(), switch);
        }
    }

    #[tokio::test]
    async fn an_abandoned_switch_is_refused_once_it_reported_or_moved() {
        let db = db("abandon-late").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        let now = Utc::now();
        db.acquire_playhead(&key, &tv(), "a", None).await.unwrap();
        db.acquire_playhead(&key, &tv(), "b", None).await.unwrap();
        db.apply_fenced_progress(write(episode(30.0, now), sequenced("b", 1), tv()))
            .await
            .unwrap();
        assert_eq!(retired(&db, "a").await, RetiredPlay::Superseded);
        let late = db
            .apply_fenced_progress(write(episode(31.0, now), sequenced("a", 9), tv()))
            .await
            .unwrap();
        assert!(matches!(late, FenceOutcome::Superseded { .. }));
        assert!(
            db.restore_abandoned_switch("b", "tv-1")
                .await
                .unwrap()
                .is_none()
        );
        // Another screen takes the unit before C starts.
        db.acquire_playhead(&key, &tv(), "c", None).await.unwrap();
        db.acquire_playhead(&key, &phone(), "phone", None)
            .await
            .unwrap();
        assert_eq!(retired(&db, "b").await, RetiredPlay::Superseded);
        assert!(
            db.restore_abandoned_switch("c", "tv-1")
                .await
                .unwrap()
                .is_none()
        );
        // And a TV that took the unit from a phone does not hand it back this way.
        db.acquire_playhead(&key, &tv(), "d", None).await.unwrap();
        assert!(
            db.restore_abandoned_switch("d", "tv-1")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(db.playhead(&key).await.unwrap().unwrap().playback_id, "d");
    }

    /// Undo hands the TV its old id back with the sequence floor it had, so a packet the
    /// TV sent before the handoff can't replay over the restored position.
    #[tokio::test]
    async fn undo_keeps_the_restored_ids_event_seq_floor() {
        let db = db("undo-seq").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &tv(), "p-tv", None)
            .await
            .unwrap();
        let seq = |id: &str, n| ProgressFence::Lease {
            playback_id: id.into(),
            event_seq: Some(n),
        };
        db.apply_fenced_progress(write(episode(600.0, Utc::now()), seq("p-tv", 7), tv()))
            .await
            .unwrap();
        db.acquire_playhead(&key, &phone(), "p-phone", Some(595.0))
            .await
            .unwrap();
        db.apply_fenced_progress(write(
            episode(640.0, Utc::now()),
            seq("p-phone", 1),
            phone(),
        ))
        .await
        .unwrap();
        let restored = db
            .restore_previous_playhead("p-phone")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.playback_id, "p-tv");
        assert_eq!(
            restored.last_event_seq,
            Some(7),
            "the floor survives the round trip"
        );
        for stale in [3, 7] {
            assert!(matches!(
                db.apply_fenced_progress(write(
                    episode(100.0, Utc::now()),
                    seq("p-tv", stale),
                    tv()
                ))
                .await
                .unwrap(),
                FenceOutcome::OutOfOrder
            ));
        }
        assert!(matches!(
            db.apply_fenced_progress(write(episode(100.0, Utc::now()), lease("p-tv"), tv()))
                .await
                .unwrap(),
            FenceOutcome::OutOfOrder
        ));
        assert_eq!(stored(&db).await, 640.0);
        assert!(matches!(
            db.apply_fenced_progress(write(episode(650.0, Utc::now()), seq("p-tv", 8), tv()))
                .await
                .unwrap(),
            FenceOutcome::Applied { .. }
        ));
        assert_eq!(stored(&db).await, 650.0);
    }

    /// Sam's evening belongs to Sam: household history never moves, and the
    /// id never slides onto the household once the TV's audience decays.
    #[tokio::test]
    async fn named_viewers_never_touch_household_history_or_adopt_onto_it() {
        let db = db("viewers").await;
        // The household watched to 0:10:00 earlier.
        let household = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&household, &tv(), "p-house", None)
            .await
            .unwrap();
        db.apply_fenced_progress(write(episode(600.0, Utc::now()), lease("p-house"), tv()))
            .await
            .unwrap();
        assert_eq!(stored(&db).await, 600.0);
        // Tonight is Sam's: the TV plays under Sam's own lease.
        let sam = PlayheadKey::for_media("viewer:sam", "series:1399", Some(2), Some(5));
        db.acquire_playhead(&sam, &tv(), "p-sam", None)
            .await
            .unwrap();
        let mut sams = write(episode(2400.0, Utc::now()), lease("p-sam"), tv());
        sams.viewer_id = "viewer:sam".into();
        let outcome = db.apply_fenced_progress(sams).await.unwrap();
        assert!(
            matches!(outcome, FenceOutcome::Applied { changed: 1, playhead: Some(ref p), .. } if p.position_secs == Some(2400.0)),
            "{outcome:?}"
        );
        assert_eq!(stored(&db).await, 600.0, "household history is untouched");
        assert_eq!(
            viewer::scope("viewer:sam".into(), stored(&db)).await,
            2400.0
        );
        assert_eq!(
            db.playhead(&sam).await.unwrap().unwrap().position_secs,
            Some(2400.0)
        );
        // The TV slept (audience decayed) and flushes Sam's id as the household.
        let late = db
            .apply_fenced_progress(write(episode(2500.0, Utc::now()), lease("p-sam"), tv()))
            .await
            .unwrap();
        assert!(matches!(late, FenceOutcome::Superseded { .. }), "{late:?}");
        assert_eq!(stored(&db).await, 600.0);
        assert_eq!(
            db.playhead_by_playback("p-sam")
                .await
                .unwrap()
                .unwrap()
                .key
                .viewer_id,
            "viewer:sam"
        );
        // Same on a free household unit (the next episode): never adopted across viewers.
        let mut next = episode(30.0, Utc::now());
        next.episode = Some(6);
        let adopt = db
            .apply_fenced_progress(write(next, lease("p-sam"), tv()))
            .await
            .unwrap();
        assert!(
            matches!(adopt, FenceOutcome::Superseded { .. }),
            "{adopt:?}"
        );
        assert!(
            db.watch_progress("series:1399", Some(2), Some(6))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.playhead_by_playback("p-sam")
                .await
                .unwrap()
                .unwrap()
                .key
                .viewer_id,
            "viewer:sam"
        );
    }

    #[tokio::test]
    async fn a_leased_rewatch_follows_the_latest_clock_for_that_viewer_and_aliased_episode() {
        for (previous, current) in [
            ("anime:1399", "series:1399"),
            ("series:1399", "tv:1399"),
            ("tv:1399", "anime:1399"),
            ("anime:1399", "show:1399"),
            ("show:1399", "tv:1399"),
        ] {
            let db = db("alias-rewatch").await;
            let tomorrow = Utc::now() + Duration::days(1);
            let mut watched = episode(6408.0, tomorrow);
            watched.media_id = previous.into();
            watched.watched = true;
            db.upsert_watch_progress(&watched).await.unwrap();
            let mut later = watched.clone();
            later.last_played += Duration::days(1);
            viewer::scope("profile:other".into(), async {
                db.upsert_watch_progress(&later).await.unwrap();
            })
            .await;
            later.episode = Some(6);
            db.upsert_watch_progress(&later).await.unwrap();
            let mut rewatch = episode(315., Utc::now());
            rewatch.media_id = current.into();
            let FenceOutcome::Applied {
                playhead: Some(head),
                changed,
                progress,
            } = db
                .apply_fenced_progress(write(rewatch, lease("rewatch"), tv()))
                .await
                .unwrap()
            else {
                panic!("expected the first report on the new lease")
            };
            assert_eq!(changed, 1);
            assert_eq!(progress.last_played, tomorrow + Duration::milliseconds(1));
            assert_eq!(head.receipt_at, Some(progress.last_played));
            let latest = db
                .title_watch_progress(previous)
                .into_iter()
                .filter(|row| row.episode == Some(5))
                .max_by_key(|row| row.last_played)
                .unwrap();
            assert_eq!(latest.position_secs, 315.);
            assert!(!latest.watched);
        }
    }

    /// A history import under a legacy spelling (`tv:`, `anime:`) meets the receipt fenced
    /// under the canonical one (`series:`), checked inside the import's own transaction.
    #[tokio::test]
    async fn legacy_alias_imports_respect_newer_canonical_receipts() {
        let db = db("alias").await;
        let key = PlayheadKey::for_media(HOUSEHOLD_VIEWER, "series:1399", Some(2), Some(5));
        db.acquire_playhead(&key, &phone(), "p-phone", None)
            .await
            .unwrap();
        db.apply_fenced_progress(write(
            episode(6480.0, Utc::now()),
            lease("p-phone"),
            phone(),
        ))
        .await
        .unwrap();
        let mut alias = episode(4320.0, Utc::now() - Duration::hours(2));
        alias.media_id = "tv:1399".into();
        let mut anime = alias.clone();
        anime.media_id = "anime:1399".into();
        let mut other = episode(100.0, Utc::now() - Duration::hours(2));
        other.episode = Some(6);
        other.media_id = "tv:1399".into();
        assert_eq!(
            db.upsert_watch_progress_batch(&[alias, anime, other])
                .await
                .unwrap(),
            1,
            "only the unfenced unit lands"
        );
        assert!(
            db.watch_progress("tv:1399", Some(2), Some(5))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.watch_progress("anime:1399", Some(2), Some(5))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.watch_progress("tv:1399", Some(2), Some(6))
                .await
                .unwrap()
                .unwrap()
                .position_secs,
            100.0
        );
        assert_eq!(stored(&db).await, 6480.0);
    }
}
