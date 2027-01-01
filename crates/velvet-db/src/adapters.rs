//! Persisted inventory, variant locators, canonical identity mapping, and sync
//! scopes for Jellyfin, Plex, and WebDAV media-server adapters.
//!
//! Complete syncs publish atomically into Turso; failed or partial syncs leave
//! the previously published view untouched.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use crate::sqlite::{Connection, Row, params};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use velvet_proto::profiles::AdapterLibraryEntry;

use crate::{
    InventoryWrite, ReleaseFactsRow, VelvetDb, check_failpoint,
    releases::{facts_upsert, write_facts},
};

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
            scope_key TEXT NOT NULL DEFAULT '',
            library_entries_json TEXT NOT NULL DEFAULT '[]'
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
            sync_digest TEXT, certification TEXT, library_keys_json TEXT NOT NULL DEFAULT '[]',
            videos_json TEXT,
            UNIQUE(adapter_id, upstream_id)
        );
        CREATE INDEX IF NOT EXISTS adapter_items_adapter ON adapter_items(adapter_id);
        CREATE INDEX IF NOT EXISTS adapter_items_work ON adapter_items(work_id);
        CREATE INDEX IF NOT EXISTS adapter_items_tmdb ON adapter_items(tmdb_id);
        CREATE INDEX IF NOT EXISTS adapter_items_imdb ON adapter_items(imdb_id);
        CREATE INDEX IF NOT EXISTS adapter_items_tvdb ON adapter_items(tvdb_id);
        CREATE INDEX IF NOT EXISTS adapter_items_norm_title ON adapter_items(norm_title);
        -- Display order, with what a search filters by. `migration_rows_present`
        -- looks for the name.
        CREATE INDEX IF NOT EXISTS adapter_items_newest ON adapter_items(
            COALESCE(date_added, indexed_at) DESC, item_uid, norm_title, media_kind
        ) WHERE missing_since IS NULL;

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
    crate::ensure_column(
        conn,
        "adapter_scopes",
        "scope_key",
        "TEXT NOT NULL DEFAULT ''",
    )
    .await?;
    crate::ensure_column(
        conn,
        "adapter_scopes",
        "library_entries_json",
        "TEXT NOT NULL DEFAULT '[]'",
    )
    .await?;
    crate::ensure_column(conn, "adapter_items", "sync_digest", "TEXT").await?;
    crate::ensure_column(conn, "adapter_items", "certification", "TEXT").await?;
    crate::ensure_column(
        conn,
        "adapter_items",
        "library_keys_json",
        "TEXT NOT NULL DEFAULT '[]'",
    )
    .await?;
    crate::ensure_column(conn, "adapter_items", "videos_json", "TEXT").await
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
    #[serde(default)]
    pub library_entries: Vec<AdapterLibraryEntry>,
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
    pub certification: Option<String>,
    pub library_keys: Vec<String>,
    /// What it is in each of those libraries that holds home videos. The other
    /// libraries have it as what `media_kind` says.
    pub videos: Vec<AdapterVideo>,
}

/// An item as one library of home videos has it. The same file can be a film in
/// another library, or be filed elsewhere in another one of these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterVideo {
    pub library: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<AdapterFolder>,
}

/// A folder directly below a library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterFolder {
    /// Tells it from every other folder of the library, unlike its name.
    pub id: String,
    /// For display.
    pub name: String,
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

/// The show whose media-server episodes are wanted.
#[derive(Clone, Copy, Debug)]
pub enum AdapterShowKey<'a> {
    Tmdb(i64),
    Imdb(&'a str),
    Work(i64),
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

/// The fields used to match a file and decide whether it can be played.
/// Both a fresh publish and the first comparison after restart use the same
/// projection. Leave locators, artwork, timestamps and watch state out.
#[derive(Hash)]
pub struct AdapterFileIdentity<'a> {
    pub item_uid: &'a str,
    parent_upstream_id: Option<&'a str>,
    pub media_kind: &'a str,
    pub work_id: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<&'a str>,
    pub match_state: i64,
    variant_uid: &'a str,
    revision: &'a str,
    filename: &'a str,
    size_bytes: i64,
    units: Vec<(i64, i64, Option<i64>)>,
    subtitles: Vec<(Option<String>, i64, String)>,
    facts: Option<PlaybackFacts>,
}

impl AdapterFileIdentity<'_> {
    fn ordered(mut self) -> Self {
        self.units.sort_unstable();
        self.subtitles.sort_unstable();
        self
    }
}

/// Evidence consumed by the ranker and Radar. A server can correct these
/// independently of the file revision. Track JSON lives for one row only.
#[derive(Hash)]
struct PlaybackFacts {
    container: String,
    duration_ms: Option<i64>,
    size_bytes: Option<i64>,
    vcodec: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    bit_depth: Option<i64>,
    hdr: Option<String>,
    dv_profile: Option<i64>,
    dv_bl_compat: Option<i64>,
    dv_has_el: i64,
    has_cues: i64,
    has_ordered_chapters: i64,
    audio_tracks_json: String,
    sub_tracks_json: String,
    evidence: i64,
}

fn parse_playback_facts(r: &rusqlite::Row<'_>, offset: usize) -> Result<Option<PlaybackFacts>> {
    // The non-null container distinguishes a missing left join from a probe
    // with an empty track list.
    let Some(container) = r.get::<_, Option<String>>(offset)? else {
        return Ok(None);
    };
    Ok(Some(PlaybackFacts {
        container,
        duration_ms: r.get(offset + 1)?,
        size_bytes: r.get(offset + 2)?,
        vcodec: r.get(offset + 3)?,
        width: r.get(offset + 4)?,
        height: r.get(offset + 5)?,
        bit_depth: r.get(offset + 6)?,
        hdr: r.get(offset + 7)?,
        dv_profile: r.get(offset + 8)?,
        dv_bl_compat: r.get(offset + 9)?,
        dv_has_el: r.get(offset + 10)?,
        has_cues: r.get(offset + 11)?,
        has_ordered_chapters: r.get(offset + 12)?,
        audio_tracks_json: r.get(offset + 13)?,
        sub_tracks_json: r.get(offset + 14)?,
        evidence: r.get(offset + 15)?,
    }))
}

const ITEM_COLS: &str = "i.item_uid, i.adapter_id, i.upstream_id, i.parent_upstream_id,
    i.media_kind, i.title, i.norm_title, i.year, i.overview, i.genres_json, i.runtime_mins,
    i.tmdb_id, i.imdb_id, i.tvdb_id, i.work_id, i.match_state, i.poster_path, i.backdrop_path,
    i.landscape_path, i.clearlogo_path, i.poster_has_title, i.art_tag, i.date_added, i.missing_since,
    i.certification, i.library_keys_json, i.videos_json";
const ITEM_WIDTH: usize = 27;

const VARIANT_COLS: &str = "v.variant_uid, v.item_uid, v.adapter_id, v.locator_kind,
    v.locator_value, v.filename, v.container, v.size_bytes, v.duration_ms, v.bitrate_bps,
    v.revision, v.facts_hash, v.missing_since";

/// The two passes of [`VelvetDb::visit_adapter_search`]: exact titles, then
/// the others that contain `?1`. Each walks an index that is in display order
/// already. One query for both would have to sort every match, and hold them
/// all in memory, before it returned the first.
fn adapter_search_sql() -> [String; 2] {
    [
        "i.norm_title = ?1",
        "i.norm_title <> ?1 AND i.norm_title LIKE '%' || ?1 || '%'",
    ]
    .map(|title_matches| {
        format!(
            "SELECT {ITEM_COLS}
             FROM adapter_items i INDEXED BY adapter_items_newest
             WHERE i.missing_since IS NULL
               AND {title_matches}
               AND (?2 IS NULL OR i.media_kind = ?2)
             ORDER BY COALESCE(i.date_added, i.indexed_at) DESC, i.item_uid ASC"
        )
    })
}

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
        certification: r.get(offset + 24)?,
        library_keys: serde_json::from_str(&r.get::<String>(offset + 25)?)?,
        videos: match r.get::<Option<String>>(offset + 26)? {
            Some(videos) => serde_json::from_str(&videos)?,
            None => Vec::new(),
        },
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
                        libraries_json, last_error, scope_key, library_entries_json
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
                library_entries: serde_json::from_str(&r.get::<String>(14)?)?,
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

    /// Stream the last committed scan when there is no in-memory snapshot.
    pub async fn visit_adapter_inventory(
        &self,
        adapter_id: &str,
        visit: impl FnMut(AdapterFileIdentity<'_>),
    ) -> Result<()> {
        let conn = self.lock_conn().await?;
        Self::read_adapter_inventory(&conn, adapter_id, visit).await
    }

    /// Adapter releases always use file zero. The indexed left join preserves
    /// variants without probes, and the two aggregates avoid multiplying
    /// sidecars by episode count or making a round trip for each file.
    async fn read_adapter_inventory(
        conn: &Connection,
        adapter_id: &str,
        mut visit: impl FnMut(AdapterFileIdentity<'_>),
    ) -> Result<()> {
        conn.for_each(
            "SELECT i.item_uid, i.media_kind, i.work_id, i.tmdb_id, i.imdb_id, i.match_state,
                v.variant_uid, v.revision, v.filename, v.size_bytes,
                (SELECT json_group_array(json_array(u.season, u.episode, u.abs_episode))
                   FROM adapter_item_units u WHERE u.item_uid=i.item_uid),
                (SELECT json_group_array(json_array(s.lang, s.forced, s.revision))
                   FROM adapter_sidecars s WHERE s.variant_uid=v.variant_uid),
                i.parent_upstream_id, f.container, f.duration_ms, f.size_bytes,
                f.vcodec, f.width, f.height, f.bit_depth, f.hdr, f.dv_profile,
                f.dv_bl_compat, f.dv_has_el, f.has_cues, f.has_ordered_chapters,
                f.audio_tracks_json, f.sub_tracks_json, f.evidence
         FROM adapter_variants v JOIN adapter_items i ON i.item_uid=v.item_uid
         LEFT JOIN release_facts f ON f.info_hash=v.facts_hash AND f.file_idx=0
         WHERE v.adapter_id=?1 AND i.missing_since IS NULL AND v.missing_since IS NULL",
            (adapter_id,),
            |r| {
                let item_uid: String = r.get(0)?;
                let media_kind: String = r.get(1)?;
                let imdb_id: Option<String> = r.get(4)?;
                let variant_uid: String = r.get(6)?;
                let revision: String = r.get(7)?;
                let filename: String = r.get(8)?;
                let units_json: String = r.get(10)?;
                let subs_json: String = r.get(11)?;
                let parent_upstream_id: Option<String> = r.get(12)?;
                visit(
                    AdapterFileIdentity {
                        item_uid: &item_uid,
                        media_kind: &media_kind,
                        work_id: r.get(2)?,
                        tmdb_id: r.get(3)?,
                        imdb_id: imdb_id.as_deref(),
                        match_state: r.get(5)?,
                        variant_uid: &variant_uid,
                        revision: &revision,
                        filename: &filename,
                        size_bytes: r.get(9)?,
                        units: serde_json::from_str(&units_json)?,
                        subtitles: serde_json::from_str(&subs_json)?,
                        parent_upstream_id: parent_upstream_id.as_deref(),
                        facts: parse_playback_facts(r, 13)?,
                    }
                    .ordered(),
                );
                Ok(())
            },
        )
        .await
    }

    /// Map existing `(locator_kind, locator_value) -> revision` for delta skipping.
    pub async fn adapter_variant_revisions(
        &self,
        adapter_id: &str,
    ) -> Result<HashMap<(String, String), String>> {
        let conn = self.lock_conn().await?;
        let mut out = HashMap::new();
        conn.for_each(
            "SELECT locator_kind, locator_value, revision
             FROM adapter_variants
             WHERE adapter_id = ?1 AND missing_since IS NULL",
            (adapter_id,),
            |r| {
                out.insert((r.get(0)?, r.get(1)?), r.get(2)?);
                Ok(())
            },
        )
        .await?;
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
        let fail_after = self.adapter_sync_fail_limit();
        self.bulk_write_tx(
            "failed to commit adapter sync",
            async |conn: &Connection| {
                write_adapter_sync(
                    conn,
                    fail_after,
                    scope,
                    updates,
                    seen_item_uids,
                    seen_variant_uids,
                    complete,
                )
                .await?;
                Ok(())
            },
        )
        .await
    }

    /// Publish a complete crawl and stream its effective inventory before
    /// committing. A duplicate UID, an omitted probe, or a stale probe rejected
    /// by the database can make the final rows differ from the crawl.
    ///
    /// Returns false when the caller can reuse its previous live snapshot.
    /// Discard any visited rows on error, including a failed commit.
    pub async fn publish_adapter_inventory(
        &self,
        scope: &AdapterScope,
        updates: &[AdapterItemUpdate],
        seen_item_uids: &HashSet<String>,
        seen_variant_uids: &HashSet<String>,
        can_reuse: bool,
        visit: impl FnMut(AdapterFileIdentity<'_>),
    ) -> Result<bool> {
        let fail_after = self.adapter_sync_fail_limit();
        self.bulk_write_tx(
            "failed to commit adapter sync",
            async |conn: &Connection| {
                let changed = write_adapter_sync(
                    conn,
                    fail_after,
                    scope,
                    updates,
                    seen_item_uids,
                    seen_variant_uids,
                    true,
                )
                .await?;
                if can_reuse && !changed {
                    return Ok(false);
                }
                Self::read_adapter_inventory(conn, &scope.adapter_id, visit).await?;
                Ok(true)
            },
        )
        .await
    }

    /// Record a failed sync attempt on `adapter_scopes` without touching any
    /// previously published items or variants.
    pub async fn record_adapter_sync_error(
        &self,
        adapter_id: &str,
        kind: &str,
        error: &str,
    ) -> Result<()> {
        self.record_adapter_sync_failure(adapter_id, kind, "error", error)
            .await
    }

    /// Record a classified failed sync attempt (`"invalid"` or `"unreachable"`)
    /// on `adapter_scopes` without touching previously published inventory.
    pub async fn record_adapter_sync_failure(
        &self,
        adapter_id: &str,
        kind: &str,
        status: &str,
        error: &str,
    ) -> Result<()> {
        let conn = self.lock_write_conn().await?;
        conn.execute(
            "INSERT INTO adapter_scopes (adapter_id, kind, status, last_error)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(adapter_id) DO UPDATE SET status = excluded.status, last_error = excluded.last_error",
            params![adapter_id, kind, status, error],
        )
        .await?;
        Ok(())
    }

    /// Delete all inventory rows for an adapter (e.g. on `adapter remove`).
    /// Never touches Velvet watch history or canonical works.
    pub async fn delete_adapter_inventory(&self, adapter_id: &str) -> Result<()> {
        let adapter_id = adapter_id.to_owned();
        self.bulk_write_tx(
            "failed to delete adapter inventory",
            async move |conn: &Connection| {
                conn.execute(
                    "DELETE FROM adapter_sidecars WHERE variant_uid IN (
                        SELECT variant_uid FROM adapter_variants WHERE adapter_id = ?1
                    )",
                    (adapter_id.as_str(),),
                )
                .await?;
                conn.execute(
                    "DELETE FROM adapter_variants WHERE adapter_id = ?1",
                    (adapter_id.as_str(),),
                )
                .await?;
                conn.execute(
                    "DELETE FROM adapter_item_units WHERE item_uid IN (
                        SELECT item_uid FROM adapter_items WHERE adapter_id = ?1
                    )",
                    (adapter_id.as_str(),),
                )
                .await?;
                conn.execute(
                    "DELETE FROM adapter_items WHERE adapter_id = ?1",
                    (adapter_id.as_str(),),
                )
                .await?;
                conn.execute(
                    "DELETE FROM adapter_scopes WHERE adapter_id = ?1",
                    (adapter_id.as_str(),),
                )
                .await?;
                Ok(())
            },
        )
        .await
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
            let variant = parse_variant_row(&r, ITEM_WIDTH)?;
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
            let variant = parse_variant_row(&r, ITEM_WIDTH)?;
            out.push(AdapterCandidateRow { item, variant });
        }
        Ok(out)
    }

    pub async fn adapter_variant(&self, variant_uid: &str) -> Result<Option<AdapterCandidateRow>> {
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
                variant: parse_variant_row(&r, ITEM_WIDTH)?,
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
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.visit_adapter_search(query, media_kind, Vec::new(), move |out, row| {
            out.push(row);
            if out.len() < limit {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        })
        .await
    }

    /// Fold matches in display order into `found`. The caller can break on a
    /// *card* budget even when an entire season precedes the next title in the
    /// index; no row after that is read or decoded.
    ///
    /// The title filter cannot seek, so the scan runs on the blocking pool.
    /// If the caller is cancelled, it stops at the next row.
    pub async fn visit_adapter_search<T: Send + 'static>(
        &self,
        query: &str,
        media_kind: Option<&str>,
        mut found: T,
        mut visit: impl FnMut(&mut T, AdapterItem) -> ControlFlow<()> + Send + 'static,
    ) -> Result<T> {
        let norm = crate::works::normalize_title(query);
        if norm.is_empty() {
            return Ok(found);
        }
        let media_kind = media_kind.map(str::to_owned);
        let conn = self.lock_conn_owned().await?;
        // Closed as soon as this future is dropped.
        let (abandoned, _caller) = tokio::sync::oneshot::channel::<()>();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let scan = async {
                // Both passes see one snapshot, whatever a sync commits.
                conn.execute("BEGIN", ()).await?;
                let mut flow = ControlFlow::Continue(());
                for sql in adapter_search_sql() {
                    if flow.is_break() || abandoned.is_closed() {
                        break;
                    }
                    conn.try_for_each(&sql, params![&norm, media_kind.as_deref()], |row| {
                        flow = if abandoned.is_closed() {
                            ControlFlow::Break(())
                        } else {
                            let row = Row::from_rusqlite(row, ITEM_WIDTH)?;
                            visit(&mut found, parse_item_row(&row, 0)?)
                        };
                        Ok(flow)
                    })
                    .await?;
                }
                anyhow::Ok(())
            };
            let scanned = runtime.block_on(scan);
            // It only read. The snapshot has to end after an error as well.
            let ended = conn.rollback_sync();
            scanned?;
            ended?;
            Ok(found)
        })
        .await
        .context("adapter search did not finish")?
    }

    /// Live indexed items across enabled adapters, including `indexed_at` for unified library browsing.
    pub async fn adapter_browse_rows(
        &self,
        enabled_adapters: &[String],
    ) -> Result<Vec<(AdapterItem, String)>> {
        if enabled_adapters.is_empty() {
            return Ok(Vec::new());
        }
        let allowed: HashSet<&str> = enabled_adapters.iter().map(String::as_str).collect();
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}, i.indexed_at
             FROM adapter_items i
             WHERE i.missing_since IS NULL"
        );
        let mut rows = conn.query(&sql, ()).await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let item = parse_item_row(&r, 0)?;
            if !allowed.contains(item.adapter_id.as_str()) {
                continue;
            }
            let indexed_at: String = r.get(ITEM_WIDTH)?;
            out.push((item, indexed_at));
        }
        Ok(out)
    }

    /// Live items that are neither a film nor a numbered episode. No show can
    /// list them.
    pub async fn adapter_unnumbered_items(&self) -> Result<HashSet<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT i.item_uid FROM adapter_items i
                 WHERE i.missing_since IS NULL AND i.media_kind != 'movie' AND NOT EXISTS (
                     SELECT 1 FROM adapter_item_units u WHERE u.item_uid = i.item_uid
                       AND u.season BETWEEN 0 AND 65535 AND u.episode BETWEEN 1 AND 65535)",
                (),
            )
            .await?;
        let mut out = HashSet::new();
        while let Some(r) = rows.next().await? {
            out.insert(r.get(0)?);
        }
        Ok(out)
    }

    /// The `(season, episode)` numbers of every live item, by item uid.
    pub async fn adapter_episode_numbers(&self) -> Result<HashMap<String, Vec<(u16, u16)>>> {
        let conn = self.lock_conn().await?;
        let rows = conn
            .query(
                "SELECT u.item_uid, u.season, u.episode FROM adapter_item_units u
                 JOIN adapter_items i ON i.item_uid = u.item_uid
                 WHERE i.missing_since IS NULL",
                (),
            )
            .await?;
        crate::local::episode_numbers(rows).await
    }

    /// Name and length of the file behind each live item of a library of home videos.
    pub async fn adapter_video_files(
        &self,
        adapter_id: &str,
    ) -> Result<HashMap<String, (String, Option<i64>)>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT i.item_uid, v.filename, v.duration_ms FROM adapter_items i
                 JOIN adapter_variants v ON v.item_uid = i.item_uid AND v.missing_since IS NULL
                 WHERE i.adapter_id = ?1 AND i.videos_json IS NOT NULL AND i.missing_since IS NULL
                 ORDER BY v.variant_uid",
                (adapter_id,),
            )
            .await?;
        let mut out = HashMap::new();
        while let Some(r) = rows.next().await? {
            out.entry(r.get(0)?).or_insert((r.get(1)?, r.get(2)?));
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

    /// List live indexed episode units of one show across the given adapters
    /// (used for TMDb-free series and season detail fallback).
    pub async fn adapter_series_units(
        &self,
        show: AdapterShowKey<'_>,
        enabled_adapters: &[String],
        season: Option<u16>,
    ) -> Result<Vec<(AdapterItem, AdapterUnit)>> {
        if enabled_adapters.is_empty() {
            return Ok(Vec::new());
        }
        let allowed: HashSet<&str> = enabled_adapters.iter().map(String::as_str).collect();
        let (column, id) = match show {
            AdapterShowKey::Tmdb(id) => ("i.tmdb_id", crate::sqlite::Value::Integer(id)),
            AdapterShowKey::Imdb(id) => ("i.imdb_id", crate::sqlite::Value::Text(id.to_owned())),
            AdapterShowKey::Work(id) => ("i.work_id", crate::sqlite::Value::Integer(id)),
        };
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT {ITEM_COLS}, u.season, u.episode, u.abs_episode
             FROM adapter_items i
             JOIN adapter_item_units u ON u.item_uid = i.item_uid
             WHERE {column} = ?1 AND i.missing_since IS NULL
               AND (?2 IS NULL OR u.season = ?2)
             ORDER BY u.season ASC, u.episode ASC, i.indexed_at DESC, i.item_uid ASC"
        );
        let mut rows = conn.query(&sql, params![id, season.map(i64::from)]).await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let item = parse_item_row(&r, 0)?;
            if !allowed.contains(item.adapter_id.as_str()) {
                continue;
            }
            let unit = AdapterUnit {
                season: r.get(ITEM_WIDTH)?,
                episode: r.get(ITEM_WIDTH + 1)?,
                abs_episode: r.get(ITEM_WIDTH + 2)?,
            };
            out.push((item, unit));
        }
        Ok(out)
    }
}

const UPSERT_SCOPE: &str = "INSERT INTO adapter_scopes
     (adapter_id, kind, server_id, server_name, server_version, status,
      last_sync_at, sync_ms, item_count, matched_count, unmatched_count,
      libraries_json, last_error, scope_key, library_entries_json)
     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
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
       scope_key=excluded.scope_key, library_entries_json=excluded.library_entries_json";

// Never `INSERT OR REPLACE`: replacing a row would cascade-delete its
// variants/units/sidecars. Art paths COALESCE so a skipped fetch keeps the
// cached path.
const UPSERT_ITEM: &str = "INSERT INTO adapter_items
     (item_uid, adapter_id, upstream_id, parent_upstream_id, media_kind, title, norm_title,
      year, overview, genres_json, runtime_mins, tmdb_id, imdb_id, tvdb_id, work_id,
      match_state, poster_path, backdrop_path, landscape_path, clearlogo_path,
      poster_has_title, art_tag, date_added, missing_since, indexed_at, sync_digest, certification, library_keys_json, videos_json)
     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,NULL,?24,?25,?26,?27,?28)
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
       indexed_at=excluded.indexed_at,
       sync_digest=excluded.sync_digest, certification=excluded.certification,
       library_keys_json=excluded.library_keys_json, videos_json=excluded.videos_json";

const DELETE_UNITS: &str = "DELETE FROM adapter_item_units WHERE item_uid = ?1";
const INSERT_UNIT: &str = "INSERT INTO adapter_item_units (item_uid, season, episode, abs_episode)
     VALUES (?1, ?2, ?3, ?4)";

const UPSERT_VARIANT: &str = "INSERT INTO adapter_variants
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
       indexed_at=excluded.indexed_at";

const DELETE_SIDECARS: &str = "DELETE FROM adapter_sidecars WHERE variant_uid = ?1";
const INSERT_SIDECAR: &str = "INSERT INTO adapter_sidecars
     (variant_uid, idx, locator_value, format, lang, forced, sdh, is_default, revision)
     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)";

const ITEM_DIGESTS: &str = "SELECT item_uid, sync_digest, missing_since IS NULL FROM adapter_items
     WHERE adapter_id = ?1";
const VARIANT_STATES: &str =
    "SELECT variant_uid, item_uid, missing_since IS NULL FROM adapter_variants
     WHERE adapter_id = ?1";
const CLEAR_ITEM_DIGEST: &str = "UPDATE adapter_items SET sync_digest = NULL WHERE item_uid = ?1";
const REFRESH_LIVE_INDEXED_AT: &str =
    "UPDATE adapter_items SET indexed_at = ?1 WHERE adapter_id = ?2 AND missing_since IS NULL";

/// Rows per `IN (...)` statement when marking unseen rows missing.
const MISSING_CHUNK: usize = 500;

/// Length-prefixed SHA-256 over everything a publish would write for one item
/// (item, units, variants, sidecars, release facts minus `probed_at`). Equal
/// digests mean rewriting the item would change nothing but timestamps.
pub(crate) fn update_digest(update: &AdapterItemUpdate) -> String {
    use sha2::{Digest, Sha256};

    struct W(Sha256);
    impl W {
        fn s(&mut self, v: &str) {
            self.0.update((v.len() as u64).to_le_bytes());
            self.0.update(v.as_bytes());
        }
        fn os(&mut self, v: Option<&str>) {
            match v {
                Some(v) => {
                    self.0.update([1]);
                    self.s(v);
                }
                None => self.0.update([0]),
            }
        }
        fn i(&mut self, v: i64) {
            self.0.update(v.to_le_bytes());
        }
        fn oi(&mut self, v: Option<i64>) {
            match v {
                Some(v) => {
                    self.0.update([1]);
                    self.i(v);
                }
                None => self.0.update([0]),
            }
        }
        fn b(&mut self, v: bool) {
            self.0.update([u8::from(v)]);
        }
    }

    let mut w = W(Sha256::new());
    w.s("velvet adapter item v2");
    let i = &update.item;
    for v in [
        &i.item_uid,
        &i.adapter_id,
        &i.upstream_id,
        &i.media_kind,
        &i.title,
        &i.norm_title,
        &i.overview,
    ] {
        w.s(v);
    }
    w.os(i.parent_upstream_id.as_deref());
    w.os(i.certification.as_deref());
    w.i(i.library_keys.len() as i64);
    for key in &i.library_keys {
        w.s(key);
    }
    w.i(i.genres.len() as i64);
    for g in &i.genres {
        w.s(g);
    }
    for v in [i.year, i.runtime_mins, i.tmdb_id, i.tvdb_id, i.work_id] {
        w.oi(v);
    }
    w.i(i.match_state);
    for v in [
        &i.imdb_id,
        &i.poster_path,
        &i.backdrop_path,
        &i.landscape_path,
        &i.clearlogo_path,
        &i.art_tag,
        &i.date_added,
    ] {
        w.os(v.as_deref());
    }
    w.b(i.poster_has_title);
    // Only home videos have any. Everything else keeps the digest it had.
    for video in &i.videos {
        w.s(&video.library);
        w.s(&video.title);
        w.os(video.folder.as_ref().map(|folder| folder.id.as_str()));
        w.os(video.folder.as_ref().map(|folder| folder.name.as_str()));
    }
    let mut unit_keys: Vec<(i64, i64, Option<i64>)> = update
        .units
        .iter()
        .map(|u| (u.season, u.episode, u.abs_episode))
        .collect();
    unit_keys.sort_unstable();
    w.i(unit_keys.len() as i64);
    for (season, episode, abs_episode) in unit_keys {
        w.i(season);
        w.i(episode);
        w.oi(abs_episode);
    }
    let mut variant_order: Vec<usize> = (0..update.variants.len()).collect();
    variant_order.sort_by(|&a, &b| {
        update.variants[a]
            .variant
            .variant_uid
            .cmp(&update.variants[b].variant.variant_uid)
    });
    w.i(variant_order.len() as i64);
    for idx in variant_order {
        let vu = &update.variants[idx];
        let v = &vu.variant;
        for s in [
            &v.variant_uid,
            &v.item_uid,
            &v.adapter_id,
            &v.locator_kind,
            &v.locator_value,
            &v.filename,
            &v.revision,
            &v.facts_hash,
        ] {
            w.s(s);
        }
        w.os(v.container.as_deref());
        w.i(v.size_bytes);
        w.oi(v.duration_ms);
        w.oi(v.bitrate_bps);
        let mut sc_order: Vec<usize> = (0..vu.sidecars.len()).collect();
        sc_order.sort_by_key(|&k| vu.sidecars[k].idx);
        w.i(sc_order.len() as i64);
        for sc_idx in sc_order {
            let sc = &vu.sidecars[sc_idx];
            w.i(sc.idx);
            w.s(&sc.locator_value);
            w.s(&sc.format);
            w.os(sc.lang.as_deref());
            w.b(sc.forced);
            w.b(sc.sdh);
            w.b(sc.is_default);
            w.s(&sc.revision);
        }
        match &vu.facts {
            None => w.b(false),
            Some(f) => {
                w.b(true);
                w.s(&f.info_hash);
                w.i(f.file_idx);
                w.s(&f.container);
                for v in [
                    f.duration_ms,
                    f.width,
                    f.height,
                    f.bit_depth,
                    f.fps_num,
                    f.fps_den,
                    f.dv_profile,
                    f.dv_bl_compat,
                    f.size_bytes,
                ] {
                    w.oi(v);
                }
                for v in [&f.vcodec, &f.hdr, &f.os_file_hash] {
                    w.os(v.as_deref());
                }
                w.b(f.dv_has_el);
                w.i(f.has_cues);
                w.b(f.has_font_attachments);
                w.i(f.attachment_bytes);
                w.b(f.has_ordered_chapters);
                w.s(&f.audio_tracks_json);
                w.s(&f.sub_tracks_json);
                w.i(f.evidence);
            }
        }
    }
    let out = w.0.finalize();
    let mut hex = String::with_capacity(32);
    for b in &out[..16] {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Mark `uids` missing in `IN` chunks (one cached statement shape per chunk size).
async fn mark_missing(
    conn: &Connection,
    table: &str,
    key: &str,
    uids: &[&str],
    now: &str,
) -> Result<()> {
    for chunk in uids.chunks(MISSING_CHUNK) {
        let list: Vec<String> = (0..chunk.len()).map(|n| format!("?{}", n + 2)).collect();
        let sql = format!(
            "UPDATE {table} SET missing_since = ?1 WHERE missing_since IS NULL AND {key} IN ({})",
            list.join(",")
        );
        let mut params: Vec<crate::sqlite::Value> = Vec::with_capacity(chunk.len() + 1);
        params.push(crate::sqlite::Value::Text(now.to_owned()));
        params.extend(
            chunk
                .iter()
                .map(|u| crate::sqlite::Value::Text((*u).to_owned())),
        );
        conn.prepare_cached(&sql).await?.execute(params).await?;
    }
    Ok(())
}

/// Returns whether any item or variant was rewritten or marked missing.
async fn write_adapter_sync(
    conn: &Connection,
    fail_after: usize,
    scope: &AdapterScope,
    updates: &[AdapterItemUpdate],
    seen_item_uids: &HashSet<String>,
    seen_variant_uids: &HashSet<String>,
    complete: bool,
) -> Result<bool> {
    let now = chrono::Utc::now().to_rfc3339();
    let libs_json = serde_json::to_string(&scope.libraries).unwrap_or_else(|_| "[]".into());
    conn.prepare_cached(UPSERT_SCOPE)
        .await?
        .execute(params![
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
            serde_json::to_string(&scope.library_entries)?,
        ])
        .await?;

    // Rows as of this transaction: digests let unchanged live items skip
    // per-row writes; live uid + owner maps drive variant-reassignment safety
    // and set-based missing marking below.
    // Children (units, sidecars) are FK-bound to an existing row, so a uid
    // with no row at all (live, missing, or written earlier in this same tx)
    // has none and skips the DELETEs.
    let mut live_items: HashMap<String, Option<String>> = HashMap::new();
    let mut missing_items: HashSet<String> = HashSet::new();
    {
        let mut rows = conn
            .prepare_cached(ITEM_DIGESTS)
            .await?
            .query((scope.adapter_id.as_str(),))
            .await?;
        while let Some(r) = rows.next().await? {
            if r.get::<i64>(2)? != 0 {
                live_items.insert(r.get(0)?, r.get(1)?);
            } else {
                missing_items.insert(r.get(0)?);
            }
        }
    }
    let mut live_variants: HashMap<String, String> = HashMap::new();
    let mut missing_variants: HashSet<String> = HashSet::new();
    {
        let mut rows = conn
            .prepare_cached(VARIANT_STATES)
            .await?
            .query((scope.adapter_id.as_str(),))
            .await?;
        while let Some(r) = rows.next().await? {
            let uid: String = r.get(0)?;
            let owner: String = r.get(1)?;
            if r.get::<i64>(2)? != 0 {
                live_variants.insert(uid, owner);
            } else {
                missing_variants.insert(uid);
            }
        }
    }

    let mut written_items: HashSet<&str> = HashSet::new();
    let mut stolen_from_items: HashSet<String> = HashSet::new();
    let mut skipped_items: Vec<&str> = Vec::new();

    let mut upsert_item = InventoryWrite::new(conn, UPSERT_ITEM);
    let mut delete_units = InventoryWrite::new(conn, DELETE_UNITS);
    let mut insert_unit = InventoryWrite::new(conn, INSERT_UNIT);
    let mut upsert_variant = InventoryWrite::new(conn, UPSERT_VARIANT);
    let mut delete_sidecars = InventoryWrite::new(conn, DELETE_SIDECARS);
    let mut insert_sidecar = InventoryWrite::new(conn, INSERT_SIDECAR);
    let mut facts_stmt = facts_upsert(conn);

    for (written, update) in updates.iter().enumerate() {
        check_failpoint(fail_after, written)?;
        let i = &update.item;
        let digest = update_digest(update);
        let unchanged = live_items
            .get(&i.item_uid)
            .is_some_and(|d| d.as_deref() == Some(digest.as_str()))
            && update.variants.iter().all(|v| {
                live_variants
                    .get(&v.variant.variant_uid)
                    .is_some_and(|owner| owner == &i.item_uid)
            });
        if unchanged {
            skipped_items.push(i.item_uid.as_str());
            continue;
        }
        let genres_json = serde_json::to_string(&i.genres).unwrap_or_else(|_| "[]".into());
        upsert_item
            .execute(params![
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
                digest.as_str(),
                i.certification.as_deref(),
                serde_json::to_string(&i.library_keys)?,
                (!i.videos.is_empty())
                    .then(|| serde_json::to_string(&i.videos))
                    .transpose()?,
            ])
            .await?;

        if live_items.contains_key(&i.item_uid) || missing_items.contains(&i.item_uid) {
            delete_units.execute((i.item_uid.as_str(),)).await?;
        }
        for u in &update.units {
            insert_unit
                .execute(params![
                    i.item_uid.as_str(),
                    u.season,
                    u.episode,
                    u.abs_episode
                ])
                .await?;
        }
        written_items.insert(&i.item_uid);

        let mut facts_stale = false;
        for vu in &update.variants {
            let v = &vu.variant;
            if let Some(prev_owner) = live_variants.get(&v.variant_uid)
                && prev_owner != &v.item_uid
            {
                stolen_from_items.insert(prev_owner.clone());
            }
            upsert_variant
                .execute(params![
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
                ])
                .await?;

            if live_variants.contains_key(&v.variant_uid)
                || missing_variants.contains(&v.variant_uid)
            {
                delete_sidecars.execute((v.variant_uid.as_str(),)).await?;
            }
            for s in &vu.sidecars {
                insert_sidecar
                    .execute(params![
                        v.variant_uid.as_str(),
                        s.idx,
                        s.locator_value.as_str(),
                        s.format.as_str(),
                        s.lang.as_deref(),
                        i64::from(s.forced),
                        i64::from(s.sdh),
                        i64::from(s.is_default),
                        s.revision.as_str(),
                    ])
                    .await?;
            }
            live_variants.insert(v.variant_uid.clone(), v.item_uid.clone());
            missing_variants.remove(&v.variant_uid);

            if let Some(facts) = &vu.facts
                && !write_facts(&mut facts_stmt, facts).await?
            {
                facts_stale = true;
            }
        }

        if facts_stale {
            // Do not cache the digest when a newer `release_facts.probed_at`
            // rejected our upsert: a subsequent publish with identical facts
            // and a newer `probed_at` must not skip `write_facts`.
            conn.prepare_cached(CLEAR_ITEM_DIGEST)
                .await?
                .execute((i.item_uid.as_str(),))
                .await?;
            live_items.insert(i.item_uid.clone(), None);
        } else {
            live_items.insert(i.item_uid.clone(), Some(digest));
        }
        missing_items.remove(&i.item_uid);
    }

    // Invalidate digests for any prior owner whose variant moved to another
    // item in this transaction and was not itself rewritten.
    for prev_owner in &stolen_from_items {
        if !written_items.contains(prev_owner.as_str()) {
            conn.prepare_cached(CLEAR_ITEM_DIGEST)
                .await?
                .execute((prev_owner.as_str(),))
                .await?;
        }
    }

    let mut changed = !written_items.is_empty();
    if complete {
        let unseen_items: Vec<&str> = live_items
            .keys()
            .filter(|uid| !seen_item_uids.contains(*uid))
            .map(String::as_str)
            .collect();
        mark_missing(conn, "adapter_items", "item_uid", &unseen_items, &now).await?;
        let unseen_variants: Vec<&str> = live_variants
            .keys()
            .filter(|uid| !seen_variant_uids.contains(*uid))
            .map(String::as_str)
            .collect();
        changed |= !unseen_items.is_empty() || !unseen_variants.is_empty();
        mark_missing(
            conn,
            "adapter_variants",
            "variant_uid",
            &unseen_variants,
            &now,
        )
        .await?;
        if !skipped_items.is_empty() {
            conn.prepare_cached(REFRESH_LIVE_INDEXED_AT)
                .await?
                .execute((now.as_str(), scope.adapter_id.as_str()))
                .await?;
        }
    } else if !skipped_items.is_empty() {
        for chunk in skipped_items.chunks(MISSING_CHUNK) {
            let list: Vec<String> = (0..chunk.len()).map(|n| format!("?{}", n + 2)).collect();
            let sql = format!(
                "UPDATE adapter_items SET indexed_at = ?1 WHERE item_uid IN ({})",
                list.join(",")
            );
            let mut params: Vec<crate::sqlite::Value> = Vec::with_capacity(chunk.len() + 1);
            params.push(crate::sqlite::Value::Text(now.clone()));
            params.extend(
                chunk
                    .iter()
                    .map(|u| crate::sqlite::Value::Text((*u).to_owned())),
            );
            conn.prepare_cached(&sql).await?.execute(params).await?;
        }
    }

    Ok(changed)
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

    fn scope(count: i64) -> AdapterScope {
        AdapterScope {
            adapter_id: "jf".into(),
            kind: "jellyfin".into(),
            server_id: Some("srv".into()),
            server_name: None,
            server_version: None,
            status: "ok".into(),
            last_sync_at: None,
            sync_ms: None,
            item_count: count,
            matched_count: count,
            unmatched_count: 0,
            libraries: vec!["Shows".into()],
            library_entries: vec![],
            last_error: None,
            scope_key: "k".into(),
        }
    }

    fn sidecar(idx: i64, path: &str) -> AdapterSidecar {
        AdapterSidecar {
            idx,
            locator_value: path.into(),
            format: "srt".into(),
            lang: Some("en".into()),
            forced: false,
            sdh: false,
            is_default: false,
            revision: "r".into(),
        }
    }

    fn update(
        n: u32,
        title: &str,
        poster: Option<&str>,
        units: &[(i64, i64)],
        sidecars: &[&str],
    ) -> AdapterItemUpdate {
        let uid = format!("item{n}");
        AdapterItemUpdate {
            item: AdapterItem {
                videos: Vec::new(),
                item_uid: uid.clone(),
                adapter_id: "jf".into(),
                upstream_id: format!("up{n}"),
                parent_upstream_id: None,
                media_kind: "series".into(),
                title: title.into(),
                norm_title: normalize_title(title),
                year: Some(2020),
                overview: String::new(),
                genres: vec!["Drama".into()],
                runtime_mins: None,
                tmdb_id: Some(1000 + i64::from(n)),
                imdb_id: None,
                tvdb_id: None,
                work_id: None,
                match_state: 1,
                poster_path: poster.map(str::to_owned),
                backdrop_path: None,
                landscape_path: None,
                clearlogo_path: None,
                poster_has_title: true,
                art_tag: Some("t".into()),
                date_added: None,
                certification: None,
                library_keys: vec![],
                missing_since: None,
            },
            units: units
                .iter()
                .map(|&(season, episode)| AdapterUnit {
                    season,
                    episode,
                    abs_episode: None,
                })
                .collect(),
            variants: vec![AdapterVariantUpdate {
                variant: AdapterVariant {
                    variant_uid: format!("var{n}"),
                    item_uid: uid,
                    adapter_id: "jf".into(),
                    locator_kind: "jellyfin_source".into(),
                    locator_value: format!("up{n}:src"),
                    filename: format!("{n}.mkv"),
                    container: Some("mkv".into()),
                    size_bytes: 10,
                    duration_ms: None,
                    bitrate_bps: None,
                    revision: format!("rev-{title}"),
                    facts_hash: format!("fh{n}"),
                    missing_since: None,
                },
                sidecars: sidecars
                    .iter()
                    .enumerate()
                    .map(|(i, p)| sidecar(i as i64, p))
                    .collect(),
                facts: None,
            }],
        }
    }

    async fn publish(db: &VelvetDb, updates: &[AdapterItemUpdate], complete: bool) -> Result<()> {
        let items = updates.iter().map(|u| u.item.item_uid.clone()).collect();
        let variants = updates
            .iter()
            .flat_map(|u| u.variants.iter().map(|v| v.variant.variant_uid.clone()))
            .collect();
        db.publish_adapter_sync(
            &scope(updates.len() as i64),
            updates,
            &items,
            &variants,
            complete,
        )
        .await
    }

    async fn units(db: &VelvetDb, tmdb: i64) -> Vec<(i64, i64)> {
        db.adapter_series_units(AdapterShowKey::Tmdb(tmdb), &["jf".into()], None)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, u)| (u.season, u.episode))
            .collect()
    }

    async fn sidecar_paths(db: &VelvetDb, variant: &str) -> Vec<String> {
        db.adapter_sidecars(variant)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.locator_value)
            .collect()
    }

    fn uid_sets(updates: &[AdapterItemUpdate]) -> (HashSet<String>, HashSet<String>) {
        let items = updates.iter().map(|u| u.item.item_uid.clone()).collect();
        let variants = updates
            .iter()
            .flat_map(|u| u.variants.iter().map(|v| v.variant.variant_uid.clone()))
            .collect();
        (items, variants)
    }

    /// Hold a bulk publish transaction open after writing `next`, signalling
    /// `written` and then waiting for `release` (or forever).
    fn spawn_open_publish(
        db: &VelvetDb,
        next: Vec<AdapterItemUpdate>,
        written: tokio::sync::oneshot::Sender<()>,
        release: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> tokio::task::JoinHandle<Result<()>> {
        let db = db.clone();
        tokio::spawn(async move {
            let (items, variants) = uid_sets(&next);
            db.bulk_write_tx("test publish", async |conn: &Connection| {
                write_adapter_sync(
                    conn,
                    usize::MAX,
                    &scope(next.len() as i64),
                    &next,
                    &items,
                    &variants,
                    true,
                )
                .await?;
                let _ = written.send(());
                match release {
                    Some(rx) => {
                        let _ = rx.await;
                    }
                    None => std::future::pending::<()>().await,
                }
                Ok(())
            })
            .await
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bulk_publish_keeps_foreground_reads_on_the_last_snapshot() {
        use std::time::Duration;
        let (db, _dir) = test_db("bulk-snapshot").await;
        assert!(
            db.bulk.conn.lock().await.is_some(),
            "file-backed databases get a bulk connection"
        );
        publish(
            &db,
            &[update(1, "Show One", Some("/p1"), &[(1, 1)], &[])],
            true,
        )
        .await
        .unwrap();

        let (written_tx, written_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let next = vec![
            update(1, "Show One Renamed", None, &[(1, 2)], &[]),
            update(2, "Show Two", None, &[], &[]),
        ];
        let writer = spawn_open_publish(&db, next, written_tx, Some(release_rx));
        written_rx.await.unwrap();

        // Mid-publish, foreground reads neither block nor see partial rows.
        let item = tokio::time::timeout(Duration::from_secs(2), db.adapter_item("item1"))
            .await
            .expect("foreground read must not wait for the bulk transaction")
            .unwrap()
            .unwrap();
        assert_eq!(item.title, "Show One");
        assert_eq!(units(&db, 1001).await, [(1, 1)]);
        assert!(db.adapter_item("item2").await.unwrap().is_none());

        // A foreground write waits for the bulk commit instead of failing.
        let fg_db = db.clone();
        let fg = tokio::spawn(async move {
            fg_db
                .record_adapter_sync_error("plex", "plex", "boom")
                .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !fg.is_finished(),
            "foreground write is serialized behind the bulk writer"
        );
        release_tx.send(()).unwrap();
        writer.await.unwrap().unwrap();
        fg.await.unwrap().unwrap();

        let item = db.adapter_item("item1").await.unwrap().unwrap();
        assert_eq!(item.title, "Show One Renamed");
        assert_eq!(item.poster_path.as_deref(), Some("/p1"));
        assert_eq!(units(&db, 1001).await, [(1, 2)]);
        assert!(db.adapter_item("item2").await.unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_bulk_publish_rolls_back_and_releases_the_write_lock() {
        use std::time::Duration;
        let (db, _dir) = test_db("bulk-cancel").await;
        publish(
            &db,
            &[update(1, "Show One", Some("/p1"), &[(1, 1)], &[])],
            true,
        )
        .await
        .unwrap();

        let (written_tx, written_rx) = tokio::sync::oneshot::channel();
        let next = vec![update(1, "Half Written", None, &[(9, 9)], &[])];
        let writer = spawn_open_publish(&db, next, written_tx, None);
        written_rx.await.unwrap();
        writer.abort();
        assert!(writer.await.unwrap_err().is_cancelled());

        // Well inside the foreground busy timeout: the lock was released.
        tokio::time::timeout(
            Duration::from_secs(3),
            db.record_adapter_sync_error("plex", "plex", "x"),
        )
        .await
        .expect("write lock released after cancellation")
        .unwrap();
        let item = db.adapter_item("item1").await.unwrap().unwrap();
        assert_eq!(item.title, "Show One", "abandoned publish rolled back");
        assert_eq!(units(&db, 1001).await, [(1, 1)]);

        // The bulk connection is reusable afterwards.
        publish(
            &db,
            &[update(1, "Show One Again", None, &[(1, 1)], &[])],
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            db.adapter_item("item1").await.unwrap().unwrap().title,
            "Show One Again"
        );
    }

    #[tokio::test]
    async fn parental_episode_includes_series_metadata_but_only_its_own_backing() -> Result<()> {
        let (db, _dir) = test_db("adapter-parental-series").await;
        let mut show = update(1, "Show", None, &[], &[]);
        show.item.certification = Some("TV-PG".into());
        show.item.library_keys = vec!["series".into()];
        let mut first = update(2, "First", None, &[(1, 1)], &[]);
        first.item.tmdb_id = show.item.tmdb_id;
        first.item.certification = Some("G".into());
        first.item.library_keys = vec!["children".into()];
        let mut sibling = update(3, "Sibling", None, &[(1, 2)], &[]);
        sibling.item.tmdb_id = show.item.tmdb_id;
        sibling.item.certification = Some("TV-14".into());
        sibling.item.library_keys = vec!["adults".into()];
        publish(&db, &[show, first, sibling], true).await?;
        let episode = db
            .resolve_title_parental_evidence("series:1001:1:1", None)
            .await?;
        assert_eq!(episode.certifications, ["G", "TV-PG"]);
        assert_eq!(episode.adapter_libraries, ["jf", "jf/children"]);
        let missing = db
            .resolve_title_parental_evidence("series:1001:2:1", None)
            .await?;
        assert_eq!(missing.certifications, ["TV-PG"]);
        assert!(missing.adapter_libraries.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn parental_evidence_tracks_membership_and_certification_only_changes() -> Result<()> {
        let (db, _dir) = test_db("adapter-parental").await;
        let mut item = update(4, "Show", None, &[(1, 2)], &[]);
        publish(&db, std::slice::from_ref(&item), true).await?;
        item.item.library_keys = vec!["kids".into(), "shared".into()];
        item.item.certification = Some("PG".into());
        let mut adapter = scope(1);
        adapter.library_entries.push(AdapterLibraryEntry {
            key: "kids".into(),
            name: "Family".into(),
        });
        db.publish_adapter_sync(
            &adapter,
            std::slice::from_ref(&item),
            &HashSet::from(["item4".to_owned()]),
            &HashSet::from([item.variants[0].variant.variant_uid.clone()]),
            true,
        )
        .await?;
        assert_eq!(
            db.adapter_scopes().await?[0].library_entries,
            adapter.library_entries
        );
        assert_eq!(
            db.adapter_item("item4").await?.unwrap().library_keys,
            item.item.library_keys
        );
        let (keys, rating) = db
            .adapter_backing_for_media_or_work("adapter:item4", None)
            .await?;
        assert_eq!(keys, ["jf", "jf/kids", "jf/shared"]);
        assert_eq!(rating.as_deref(), Some("PG"));
        for id in ["adapter:item4", "series:1004", "anime:1004:1:2"] {
            let evidence = db.resolve_title_parental_evidence(id, None).await?;
            assert_eq!(evidence.certification.as_deref(), Some("PG"));
            assert_eq!(evidence.adapter_libraries, ["jf", "jf/kids", "jf/shared"]);
        }
        item.item.certification = Some("TV-MA".into());
        publish(&db, std::slice::from_ref(&item), true).await?;
        assert_eq!(
            db.adapter_item("item4")
                .await?
                .unwrap()
                .certification
                .as_deref(),
            Some("TV-MA")
        );
        item.item.library_keys.clear();
        publish(&db, &[item], true).await?;
        assert_eq!(
            db.resolve_title_parental_evidence("series:1004", None)
                .await?
                .adapter_libraries,
            ["jf"]
        );
        publish(&db, &[], true).await?;
        assert!(
            db.resolve_title_parental_evidence("adapter:item4", None)
                .await?
                .adapter_libraries
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn publish_preserves_art_replaces_children_and_marks_missing() {
        let (db, _dir) = test_db("adapter-publish").await;
        publish(
            &db,
            &[
                update(
                    1,
                    "Show One",
                    Some("/p1"),
                    &[(1, 1), (1, 2)],
                    &["a.srt", "b.srt"],
                ),
                update(2, "Show Two", Some("/p2"), &[(1, 1)], &["old2.srt"]),
            ],
            true,
        )
        .await
        .unwrap();
        assert_eq!(units(&db, 1001).await, [(1, 1), (1, 2)]);
        assert_eq!(sidecar_paths(&db, "var1").await, ["a.srt", "b.srt"]);

        let mut one = update(1, "Show One Renamed", None, &[(1, 3)], &["c.srt"]);
        one.item.backdrop_path = Some("/b1".into());
        publish(&db, &[one, update(3, "Show Three", None, &[], &[])], true)
            .await
            .unwrap();

        let item = db.adapter_item("item1").await.unwrap().unwrap();
        assert_eq!(item.title, "Show One Renamed");
        assert_eq!(
            item.poster_path.as_deref(),
            Some("/p1"),
            "missing art keeps cached path"
        );
        assert_eq!(item.backdrop_path.as_deref(), Some("/b1"));
        assert_eq!(
            units(&db, 1001).await,
            [(1, 3)],
            "units are replaced, not merged"
        );
        assert_eq!(
            sidecar_paths(&db, "var1").await,
            ["c.srt"],
            "sidecars are replaced"
        );
        assert!(
            db.adapter_item("item2").await.unwrap().is_none(),
            "unseen item marked missing"
        );
        assert!(
            db.adapter_variant("var2").await.unwrap().is_none(),
            "unseen variant marked missing"
        );
        assert!(db.adapter_item("item3").await.unwrap().is_some());
        let revs = db.adapter_variant_revisions("jf").await.unwrap();
        assert_eq!(revs.len(), 2);
        assert!(!revs.contains_key(&("jellyfin_source".into(), "up2:src".into())));

        // Incomplete publishes never mark anything missing.
        publish(&db, &[update(3, "Show Three", None, &[], &[])], false)
            .await
            .unwrap();
        assert!(db.adapter_item("item1").await.unwrap().is_some());

        // A previously missing item reappears with its art still cached and
        // the children it had while missing replaced, not merged.
        publish(
            &db,
            &[update(2, "Show Two", None, &[(2, 5)], &["new2.srt"])],
            true,
        )
        .await
        .unwrap();
        let back = db.adapter_item("item2").await.unwrap().unwrap();
        assert_eq!(back.poster_path.as_deref(), Some("/p2"));
        assert!(back.missing_since.is_none());
        assert!(db.adapter_variant("var2").await.unwrap().is_some());
        assert_eq!(units(&db, 1002).await, [(2, 5)]);
        assert_eq!(sidecar_paths(&db, "var2").await, ["new2.srt"]);
        assert!(db.adapter_item("item1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn publish_rolls_back_on_mid_write_failure() {
        let (db, _dir) = test_db("adapter-rollback").await;
        let seed: Vec<_> = (0..40)
            .map(|n| {
                update(
                    n,
                    &format!("Old {n}"),
                    Some("/old"),
                    &[(1, 1)],
                    &["old.srt"],
                )
            })
            .collect();
        publish(&db, &seed, true).await.unwrap();
        let before = db.adapter_feed(None, 100, 0).await.unwrap();

        let next: Vec<_> = (20..70)
            .map(|n| {
                update(
                    n,
                    &format!("New {n}"),
                    Some("/new"),
                    &[(2, 2)],
                    &["new.srt"],
                )
            })
            .collect();
        for fail_after in [0, 1, 32] {
            db.set_adapter_sync_failpoint(Some(fail_after));
            assert!(publish(&db, &next, true).await.is_err());
            db.set_adapter_sync_failpoint(None);
            let after = db.adapter_feed(None, 100, 0).await.unwrap();
            assert_eq!(
                after
                    .iter()
                    .map(|i| (&i.item_uid, &i.title, &i.poster_path))
                    .collect::<Vec<_>>(),
                before
                    .iter()
                    .map(|i| (&i.item_uid, &i.title, &i.poster_path))
                    .collect::<Vec<_>>(),
            );
            assert_eq!(
                db.adapter_scope("jf").await.unwrap().unwrap().item_count,
                40
            );
            assert_eq!(units(&db, 1021).await, [(1, 1)]);
            assert_eq!(sidecar_paths(&db, "var21").await, ["old.srt"]);
        }
        publish(&db, &next, true).await.unwrap();
        assert_eq!(db.adapter_feed(None, 100, 0).await.unwrap().len(), 50);
        assert_eq!(units(&db, 1021).await, [(2, 2)]);
    }

    #[tokio::test]
    async fn unchanged_items_skip_writes_but_missing_rows_revive() {
        let (db, _dir) = test_db("adapter-digest").await;
        let one = update(1, "Show One", Some("/p1"), &[(1, 1)], &["a.srt"]);
        let two = update(2, "Show Two", None, &[(1, 2)], &[]);
        publish(&db, &[one.clone(), two.clone()], true)
            .await
            .unwrap();
        let indexed = |db: &VelvetDb, uid: &'static str| {
            let db = db.clone();
            async move {
                let conn = db.lock_conn().await.unwrap();
                let mut rows = conn
                    .query(
                        "SELECT indexed_at, sync_digest FROM adapter_items WHERE item_uid = ?1",
                        (uid,),
                    )
                    .await
                    .unwrap();
                let row = rows.next().await.unwrap().unwrap();
                (
                    row.get::<String>(0).unwrap(),
                    row.get::<Option<String>>(1).unwrap(),
                )
            }
        };
        let var_indexed = |db: &VelvetDb, uid: &'static str| {
            let db = db.clone();
            async move {
                let conn = db.lock_conn().await.unwrap();
                let mut rows = conn
                    .query(
                        "SELECT indexed_at FROM adapter_variants WHERE variant_uid = ?1",
                        (uid,),
                    )
                    .await
                    .unwrap();
                rows.next()
                    .await
                    .unwrap()
                    .unwrap()
                    .get::<String>(0)
                    .unwrap()
            }
        };
        let (first_seen, digest) = indexed(&db, "item1").await;
        let first_var_seen = var_indexed(&db, "var1").await;
        assert_eq!(digest.as_deref(), Some(update_digest(&one).as_str()));
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        let mut two_changed = two.clone();
        two_changed.item.title = "Show Two Renamed".into();
        publish(&db, &[one.clone(), two_changed], true)
            .await
            .unwrap();
        // Variant timestamp proves unchanged item skipped per-row child rewrites,
        // while item `indexed_at` stays aligned with edited peers in the snapshot.
        assert_eq!(
            var_indexed(&db, "var1").await,
            first_var_seen,
            "unchanged variant is not rewritten"
        );
        assert_eq!(indexed(&db, "item1").await.0, indexed(&db, "item2").await.0);
        assert_ne!(indexed(&db, "item2").await.0, first_seen);
        assert_eq!(sidecar_paths(&db, "var1").await, ["a.srt"]);
        assert_eq!(units(&db, 1001).await, [(1, 1)]);

        // Unseen -> missing; the identical content later revives it.
        publish(&db, std::slice::from_ref(&two), true)
            .await
            .unwrap();
        assert!(db.adapter_item("item1").await.unwrap().is_none());
        assert!(db.adapter_variant("var1").await.unwrap().is_none());
        publish(&db, &[one, two], true).await.unwrap();
        assert!(db.adapter_item("item1").await.unwrap().is_some());
        assert!(db.adapter_variant("var1").await.unwrap().is_some());
        assert_eq!(sidecar_paths(&db, "var1").await, ["a.srt"]);
    }

    #[tokio::test]
    async fn first_sync_duplicate_uid_replaces_children_without_pk_conflict() {
        let (db, _dir) = test_db("adapter-dup-first-sync").await;
        let first = update(1, "Movie First", None, &[(1, 1)], &["first.srt"]);
        let second = update(1, "Movie Second", None, &[(1, 1)], &["second.srt"]);
        publish(&db, &[first, second], true).await.unwrap();
        assert_eq!(
            db.adapter_item("item1").await.unwrap().unwrap().title,
            "Movie Second"
        );
        assert_eq!(units(&db, 1001).await, [(1, 1)]);
        assert_eq!(sidecar_paths(&db, "var1").await, ["second.srt"]);
    }

    #[tokio::test]
    async fn variant_ownership_transfer_and_reclaim_bypasses_stale_digest() {
        let (db, _dir) = test_db("adapter-variant-reclaim").await;
        let a = update(1, "Item A", None, &[(1, 1)], &["a.srt"]);
        publish(&db, std::slice::from_ref(&a), true).await.unwrap();
        assert_eq!(
            db.adapter_variant("var1")
                .await
                .unwrap()
                .unwrap()
                .variant
                .item_uid,
            "item1"
        );

        // Incremental publish moves var1 to item2 while item1 stays live.
        let mut b = update(2, "Item B", None, &[(1, 2)], &["b.srt"]);
        b.variants[0].variant.variant_uid = "var1".into();
        publish(&db, std::slice::from_ref(&b), false).await.unwrap();
        assert_eq!(
            db.adapter_variant("var1")
                .await
                .unwrap()
                .unwrap()
                .variant
                .item_uid,
            "item2"
        );

        // Publishing A's original payload again must NOT skip via stale digest.
        publish(&db, std::slice::from_ref(&a), false).await.unwrap();
        assert_eq!(
            db.adapter_variant("var1")
                .await
                .unwrap()
                .unwrap()
                .variant
                .item_uid,
            "item1"
        );
        assert_eq!(sidecar_paths(&db, "var1").await, ["a.srt"]);
    }

    #[tokio::test]
    async fn stale_release_facts_does_not_freeze_sync_digest() {
        let (db, _dir) = test_db("adapter-facts-stale-digest").await;
        let t_old = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let t_mid = chrono::DateTime::parse_from_rfc3339("2026-06-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let t_new = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        let make_facts = |vcodec: &str, probed_at| crate::ReleaseFactsRow {
            info_hash: "a".repeat(40),
            file_idx: 0,
            container: "mkv".into(),
            duration_ms: Some(120_000),
            vcodec: Some(vcodec.into()),
            width: Some(1920),
            height: Some(1080),
            bit_depth: Some(8),
            fps_num: None,
            fps_den: None,
            hdr: None,
            dv_profile: None,
            dv_bl_compat: None,
            dv_has_el: false,
            has_cues: 1,
            has_font_attachments: false,
            attachment_bytes: 0,
            has_ordered_chapters: false,
            os_file_hash: None,
            size_bytes: Some(1000),
            audio_tracks_json: "[]".into(),
            sub_tracks_json: "[]".into(),
            evidence: 1,
            probed_at,
        };

        // Pre-seed newer release_facts with vcodec = "h264" at t_mid.
        db.upsert_release_facts(&make_facts("h264", t_mid))
            .await
            .unwrap();

        // Reuse the same statement for a successful write and then a stale
        // probe of the same file. Only the stale item's digest must be cleared.
        let mut current = update(2, "Current", None, &[], &[]);
        current.variants[0].facts = Some(make_facts("h264", t_mid));
        let mut u_old = update(1, "Facts Item", None, &[(1, 1)], &[]);
        u_old.variants[0].facts = Some(make_facts("hevc", t_old));
        publish(&db, &[current, u_old.clone()], true).await.unwrap();
        let got = db.release_facts(&[("a".repeat(40), 0)]).await.unwrap();
        assert_eq!(got[&("a".repeat(40), 0)].vcodec.as_deref(), Some("h264"));

        // Publish again with identical facts fields but newer t_new: MUST NOT skip!
        let mut u_new = u_old.clone();
        u_new.variants[0].facts = Some(make_facts("hevc", t_new));
        publish(&db, std::slice::from_ref(&u_new), true)
            .await
            .unwrap();
        let got = db.release_facts(&[("a".repeat(40), 0)]).await.unwrap();
        assert_eq!(got[&("a".repeat(40), 0)].vcodec.as_deref(), Some("hevc"));
    }

    #[tokio::test]
    async fn foreground_writer_waiting_on_bulk_publish_does_not_block_reads() {
        let (db, _dir) = test_db("adapter-write-gate-reads").await;
        db.kv_set("probe_key", "initial").await.unwrap();

        // Hold the bulk write transaction open on the bulk connection.
        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let bulk_db = db.clone();
        let e2 = entered.clone();
        let r2 = release.clone();
        let bulk_task = tokio::spawn(async move {
            bulk_db
                .bulk_write_tx("hold bulk tx", async move |_conn| {
                    e2.notify_one();
                    r2.notified().await;
                    Ok(())
                })
                .await
                .unwrap();
        });
        entered.notified().await;

        // Start a foreground writer; it must queue on `write_gate`, NOT hold `conn`.
        let w_db = db.clone();
        let writer_task = tokio::spawn(async move {
            w_db.kv_set("probe_key", "updated").await.unwrap();
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        // Foreground read must complete immediately while bulk + queued writer wait.
        let val = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            db.kv_get("probe_key"),
        )
        .await
        .expect("foreground read must not stall behind queued writer")
        .unwrap();
        assert_eq!(val.as_deref(), Some("initial"));

        release.notify_one();
        bulk_task.await.unwrap();
        writer_task.await.unwrap();
        assert_eq!(
            db.kv_get("probe_key").await.unwrap().as_deref(),
            Some("updated")
        );
    }

    /// The checkpoint after a publish holds the bulk connection for a while.
    /// The next publish waits for that, and must not hold up others meanwhile.
    #[tokio::test]
    async fn a_publish_behind_a_checkpoint_does_not_block_foreground_writes() {
        let (db, _dir) = test_db("adapter-checkpoint-gate").await;
        let checkpoint = db.bulk.conn.clone().lock_owned().await;
        let updates = [update(1, "Story", None, &[], &[])];
        let mut publish = std::pin::pin!(publish(&db, &updates, true));
        // One poll takes it to the first lock that it has to wait for.
        let waits = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(publish.as_mut().poll(cx).is_pending())
        });
        assert!(waits.await);

        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            db.kv_set("probe_key", "written"),
        )
        .await
        .expect("a foreground write waited for the checkpoint")
        .unwrap();

        drop(checkpoint);
        publish.await.unwrap();
        assert_eq!(db.adapter_search("Story", None, 9).await.unwrap().len(), 1);
    }

    /// Enough rows to notice when a search decodes all of them. Every one but
    /// the first in display order has a title that is not UTF-8, and fails.
    async fn undecodable_after_the_first(db: &VelvetDb) {
        let updates: Vec<_> = (1000..1500)
            .map(|n| update(n, "Story", None, &[], &[]))
            .collect();
        publish(db, &updates, true).await.unwrap();
        db.write_tx("test", async |conn: &Connection| {
            let sql = "UPDATE adapter_items SET title = CAST(X'FF' AS TEXT)
                       WHERE item_uid <> 'item1000'";
            assert_eq!(conn.execute(sql, ()).await?, 499);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_search_reads_no_row_after_its_visitor_breaks() {
        let (db, _dir) = test_db("adapter-search-break").await;
        undecodable_after_the_first(&db).await;

        let worker = std::thread::current().id();
        let (visits, first) = db
            .visit_adapter_search("story", None, (0, None), move |(visits, first), item| {
                assert_ne!(
                    std::thread::current().id(),
                    worker,
                    "scan on a Tokio worker"
                );
                *visits += 1;
                *first = Some(item.item_uid);
                ControlFlow::Break(())
            })
            .await
            .unwrap();
        assert_eq!((visits, first.as_deref()), (1, Some("item1000")));
        assert_eq!(db.adapter_search("story", None, 1).await.unwrap().len(), 1);

        // The second row does fail, for whoever asks for it.
        assert!(db.adapter_search("story", None, 2).await.is_err());
        // Neither way of stopping leaves a statement or a lock behind.
        db.kv_set("probe_key", "written").await.unwrap();
    }

    /// A sort would hold every match in memory before the first one is visited.
    #[tokio::test]
    async fn a_search_never_sorts() {
        async fn assert_no_sort(db: &VelvetDb) {
            let conn = db.lock_conn().await.unwrap();
            for sql in adapter_search_sql() {
                for (explain, column, expected) in [
                    ("EXPLAIN QUERY PLAN", 3, "USING INDEX adapter_items_newest"),
                    ("EXPLAIN", 1, "ResultRow"),
                ] {
                    let mut rows = conn
                        .query(format!("{explain} {sql}"), params!["story", None::<&str>])
                        .await
                        .unwrap();
                    let mut steps = Vec::new();
                    while let Some(row) = rows.next().await.unwrap() {
                        steps.push(row.get::<String>(column).unwrap());
                    }
                    let steps = steps.join("\n");
                    assert!(steps.contains(expected), "{sql}\n{steps}");
                    for sort in ["TEMP B-TREE", "Sorter", "OpenEphemeral"] {
                        assert!(!steps.contains(sort), "{sql}\n{steps}");
                    }
                }
            }
        }

        let (db, dir) = test_db("adapter-search-plan").await;
        assert_no_sort(&db).await;
        publish(&db, &[update(1, "Story", None, &[], &[])], true)
            .await
            .unwrap();

        // A database of the same epoch from before the index, with a stamp that
        // is otherwise current.
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute("DROP INDEX adapter_items_newest", ())
                .await
                .unwrap();
            let stamp = crate::schema_stamp(&conn).await.unwrap().unwrap();
            conn.execute(format!("PRAGMA user_version = {stamp}"), ())
                .await
                .unwrap();
        }
        drop(db);
        let db = VelvetDb::open(dir.0.join("velvet.db")).await.unwrap();
        assert_no_sort(&db).await;
        assert_eq!(db.adapter_search("story", None, 9).await.unwrap().len(), 1);
    }

    /// Exact titles first, then the others; each newest first, then by id.
    #[tokio::test]
    async fn a_search_keeps_display_order_across_both_passes() {
        let (db, _dir) = test_db("adapter-search-order").await;
        let updates: Vec<_> = [
            (1, "Story Time", Some("2026-03-01"), "movie"),
            (2, "Story", Some("2026-01-01"), "series"),
            (3, "Story", Some("2026-02-01"), "movie"),
            (4, "A Story", Some("2026-04-01"), "series"),
            (5, "Story", Some("2026-01-01"), "movie"),
            // Falls back to when it was indexed, which is now.
            (6, "Toy Story", None, "movie"),
            (7, "Other", Some("2026-05-01"), "movie"),
        ]
        .into_iter()
        .map(|(n, title, date_added, kind)| {
            let mut update = update(n, title, None, &[], &[]);
            update.item.date_added = date_added.map(str::to_owned);
            update.item.media_kind = kind.into();
            update
        })
        .collect();
        publish(&db, &updates, true).await.unwrap();

        for (kind, limit, expected) in [
            (None, 9, &[3, 2, 5, 6, 4, 1][..]),
            (None, 3, &[3, 2, 5]),
            (None, 4, &[3, 2, 5, 6]),
            (Some("movie"), 9, &[3, 5, 6, 1]),
        ] {
            let found = db.adapter_search("story", kind, limit).await.unwrap();
            let found: Vec<_> = found.into_iter().map(|item| item.item_uid).collect();
            let expected: Vec<_> = expected.iter().map(|n| format!("item{n}")).collect();
            assert_eq!(found, expected, "{kind:?}, {limit}");
        }
    }

    #[tokio::test]
    async fn a_cancelled_search_stops_at_the_next_row() {
        let (db, _dir) = test_db("adapter-search-cancel").await;
        let updates: Vec<_> = (1..=50)
            .map(|n| update(n, "Story", None, &[], &[]))
            .collect();
        publish(&db, &updates, true).await.unwrap();

        let visits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (entered, mut inside) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let search = tokio::spawn({
            let (db, visits) = (db.clone(), visits.clone());
            async move {
                db.visit_adapter_search("story", None, (), move |(), _| {
                    visits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = entered.send(());
                    let _ = released.recv();
                    ControlFlow::Continue(())
                })
                .await
            }
        });
        inside.recv().await.unwrap();
        search.abort();
        assert!(search.await.unwrap_err().is_cancelled());
        drop(release);
        // Waits for the connection, which the scan has until it ends.
        assert_eq!(db.kv_get("probe_key").await.unwrap(), None);
        assert_eq!(visits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
