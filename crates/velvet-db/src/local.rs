//! Inventory and identity for host-configured media. Missing and offline rows retain their IDs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::sqlite::{Connection, Row, params};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use velvet_proto::{MediaItem, MediaKind};

use crate::{
    InventoryWrite, ReleaseFactsRow, VelvetDb, check_failpoint,
    releases::{facts_upsert, write_facts},
};

/// Exact normalized title recall on a held connection (at most two ids).
/// The receipt work of a local-only show never claims an unrelated file.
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
               AND NOT EXISTS (SELECT 1 FROM entity_aliases a WHERE a.work_id=w.work_id
                   AND a.namespace='legacy' AND a.entity_kind='work'
                   AND a.external_id GLOB 'show:lshow_*')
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
            certification TEXT, local_show_id TEXT,
            nfo_locked INTEGER NOT NULL DEFAULT 0, nfo_title TEXT, nfo_sort_title TEXT,
            nfo_overview TEXT, nfo_aired TEXT, nfo_runtime_mins INTEGER, nfo_set_name TEXT,
            nfo_year INTEGER, poster_path TEXT, backdrop_path TEXT, still_path TEXT, clearlogo_path TEXT,
            head_hash TEXT, nfo_tags_json TEXT, nfo_genres_json TEXT, nfo_countries_json TEXT,
            duration_secs INTEGER,
            UNIQUE(library_id, rel_path)
        );
        CREATE TABLE IF NOT EXISTS local_extras (
            file_id TEXT PRIMARY KEY, uid TEXT NOT NULL UNIQUE, library_id TEXT NOT NULL,
            rel_path TEXT NOT NULL, dev INTEGER NOT NULL, ino INTEGER NOT NULL,
            size_bytes INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, head_hash TEXT, os_hash TEXT,
            parent_dir TEXT NOT NULL, parent_file_id TEXT, kind TEXT NOT NULL, title TEXT NOT NULL,
            duration_secs INTEGER, still_path TEXT, missing_since TEXT, indexed_at TEXT NOT NULL,
            UNIQUE(library_id, rel_path)
        );
        CREATE INDEX IF NOT EXISTS local_extras_parent ON local_extras(library_id, parent_dir);
        CREATE TABLE IF NOT EXISTS local_shows (
            show_id TEXT PRIMARY KEY, library_id TEXT NOT NULL, rel_dir TEXT NOT NULL,
            media_kind TEXT NOT NULL, title TEXT NOT NULL, sort_title TEXT, year INTEGER,
            overview TEXT, premiered TEXT, certification TEXT, tmdb_id INTEGER, imdb_id TEXT,
            nfo_locked INTEGER NOT NULL DEFAULT 0, poster_path TEXT, backdrop_path TEXT,
            clearlogo_path TEXT, palette_json TEXT, nfo_fp INTEGER NOT NULL,
            nfo_tags_json TEXT, nfo_genres_json TEXT, nfo_countries_json TEXT,
            UNIQUE(library_id, rel_dir)
        );
        CREATE INDEX IF NOT EXISTS local_shows_tmdb ON local_shows(tmdb_id);
        CREATE INDEX IF NOT EXISTS local_shows_imdb ON local_shows(imdb_id);
        CREATE INDEX IF NOT EXISTS local_files_tmdb ON local_files(tmdb_id);
        CREATE INDEX IF NOT EXISTS local_files_imdb ON local_files(imdb_id);
        CREATE INDEX IF NOT EXISTS local_files_work ON local_files(work_id);
        CREATE INDEX IF NOT EXISTS local_files_inode ON local_files(dev, ino);
        CREATE INDEX IF NOT EXISTS local_files_hash ON local_files(os_hash, size_bytes);
        CREATE TABLE IF NOT EXISTS local_file_units (
            file_id TEXT NOT NULL REFERENCES local_files(file_id),
            season INTEGER NOT NULL, episode INTEGER NOT NULL, abs_episode INTEGER,
            airs_before_season INTEGER, airs_before_episode INTEGER, airs_after_season INTEGER,
            unit_title TEXT, unit_overview TEXT, unit_aired TEXT, unit_runtime_mins INTEGER,
            from_nfo INTEGER NOT NULL DEFAULT 0, unit_locked INTEGER NOT NULL DEFAULT 0,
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
    for (table, column, ty) in [
        ("local_files", "head_hash", "TEXT"),
        ("local_files", "certification", "TEXT"),
        ("local_files", "local_show_id", "TEXT"),
        ("local_files", "nfo_locked", "INTEGER NOT NULL DEFAULT 0"),
        ("local_files", "nfo_title", "TEXT"),
        ("local_files", "nfo_sort_title", "TEXT"),
        ("local_files", "nfo_overview", "TEXT"),
        ("local_files", "nfo_aired", "TEXT"),
        ("local_files", "nfo_runtime_mins", "INTEGER"),
        ("local_files", "nfo_set_name", "TEXT"),
        ("local_files", "nfo_year", "INTEGER"),
        ("local_files", "poster_path", "TEXT"),
        ("local_files", "backdrop_path", "TEXT"),
        ("local_files", "still_path", "TEXT"),
        ("local_files", "clearlogo_path", "TEXT"),
        ("local_files", "nfo_tags_json", "TEXT"),
        ("local_files", "nfo_genres_json", "TEXT"),
        ("local_files", "nfo_countries_json", "TEXT"),
        ("local_files", "duration_secs", "INTEGER"),
        ("local_shows", "nfo_tags_json", "TEXT"),
        ("local_shows", "nfo_genres_json", "TEXT"),
        ("local_shows", "nfo_countries_json", "TEXT"),
        ("local_file_units", "airs_before_season", "INTEGER"),
        ("local_file_units", "airs_before_episode", "INTEGER"),
        ("local_file_units", "airs_after_season", "INTEGER"),
        ("local_file_units", "unit_title", "TEXT"),
        ("local_file_units", "unit_overview", "TEXT"),
        ("local_file_units", "unit_aired", "TEXT"),
        ("local_file_units", "unit_runtime_mins", "INTEGER"),
        ("local_file_units", "from_nfo", "INTEGER NOT NULL DEFAULT 0"),
        (
            "local_file_units",
            "unit_locked",
            "INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        crate::ensure_column(conn, table, column, ty).await?;
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS local_files_show ON local_files(local_show_id);",
    )
    .await?;
    Ok(())
}

/// `lshow_` plus 16 lowercase hex digits: a show that only a local
/// `tvshow.nfo` describes.
pub fn valid_local_show_id(raw: &str) -> bool {
    raw.strip_prefix("lshow_").is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Add `label` unless the list holds it already, in any case. The spelling that
/// came first stays. Every list of labels (tags, genres, countries) goes
/// through here, so they compare the same way everywhere.
pub fn push_label(labels: &mut Vec<String>, label: &str) {
    if !label.is_empty() && !labels.iter().any(|have| same_label(have, label)) {
        labels.push(label.to_owned());
    }
}

/// Whether two labels differ at most in case.
pub fn same_label(a: &str, b: &str) -> bool {
    a == b
        || a.eq_ignore_ascii_case(b)
        || (!(a.is_ascii() && b.is_ascii()) && a.to_lowercase() == b.to_lowercase())
}

/// `NULL` for none: most files have no labels.
fn labels_json(labels: &[String]) -> Option<String> {
    (!labels.is_empty()).then(|| serde_json::to_string(labels).expect("strings serialize"))
}

/// A damaged list counts as none. The next scan writes it again.
fn labels_at(r: &Row, at: usize) -> Result<Vec<String>> {
    Ok(r.get::<Option<String>>(at)?
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default())
}

/// The show id of a `series:lshow_…` media id (any show spelling).
pub fn parse_local_show_id(media_id: &str) -> Option<&str> {
    let (prefix, raw) = media_id.split_once(':')?;
    (matches!(prefix, "series" | "anime" | "tv" | "show") && valid_local_show_id(raw))
        .then_some(raw)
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

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct FileRevision {
    pub dev: i64,
    pub ino: i64,
    pub size_bytes: i64,
    pub mtime_ns: i64,
}

/// Display metadata of one file's own `.nfo`, stored as written. Whether it
/// wins over a provider is decided when a title is read.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalNfo {
    /// The lock of a film, or of the show folder an episode sits in (that is
    /// what the labels below come from). Episodes carry theirs on the unit.
    pub locked: bool,
    pub title: Option<String>,
    pub sort_title: Option<String>,
    pub overview: Option<String>,
    pub aired: Option<String>,
    pub runtime_mins: Option<i64>,
    pub set_name: Option<String>,
    /// A film's own `<year>`, apart from the one in its filename.
    pub year: Option<i64>,
    /// `<tag>`, `<genre>` and `<country>` of the film, or of the show folder an
    /// episode sits in. Tags are the user's own: no provider may replace them.
    pub tags: Vec<String>,
    pub genres: Vec<String>,
    pub countries: Vec<String>,
}

/// Brain artwork paths of images found next to a file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalArt {
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub still: Option<String>,
    pub clearlogo: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct LocalFile {
    pub file_id: String,
    pub uid: String,
    pub library_id: String,
    pub rel_path: String,
    pub revision: FileRevision,
    /// SHA-256 of the first 64 KiB. Older inventories have only the movie hash.
    pub head_hash: Option<String>,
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
    /// The local-only show this file belongs to. Never set with a provider match.
    pub local_show_id: Option<String>,
    pub nfo: LocalNfo,
    pub art: LocalArt,
    /// As the scan read it from the container. Older inventories don't have it.
    pub duration_secs: Option<i64>,
}

/// The `media_kind` of a file that is neither a film nor an episode and is
/// never looked up anywhere: what a `videos` library holds, and extras.
pub const VIDEO_KIND: &str = "video";

/// A bonus video in an extras folder (`Film/Featurettes/…`) of a film or show.
/// It never is a title of its own. Whose it is follows from the files next to
/// the folder, so a new match of theirs moves their extras along.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalExtra {
    pub file_id: String,
    pub uid: String,
    pub library_id: String,
    pub rel_path: String,
    pub revision: FileRevision,
    pub head_hash: Option<String>,
    pub os_hash: Option<String>,
    /// The film's or show's folder, relative to the library.
    pub parent_dir: String,
    /// A live file of the one title in `parent_dir`, kept by the inventory
    /// writers. `None` while there is no such title, or while any file there may
    /// be of another one. Nothing vouches for the extra then, so it can't be
    /// played either.
    pub parent_file_id: Option<String>,
    pub kind: String,
    pub title: String,
    pub duration_secs: Option<i64>,
    pub still_path: Option<String>,
    pub missing_since: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LocalExtraUpdate {
    pub extra: LocalExtra,
    pub facts: Option<ReleaseFactsRow>,
}

/// Extras one scan adds, changes or no longer finds.
#[derive(Clone, Debug, Default)]
pub struct LocalExtraChanges {
    pub updates: Vec<LocalExtraUpdate>,
    pub missing: Vec<String>,
}

impl LocalExtraChanges {
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.missing.is_empty()
    }
}

/// The title whose extras are wanted, by everything it is known as.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalTitleKey<'a> {
    pub movie: bool,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<&'a str>,
    pub work_id: Option<i64>,
    pub local_show_id: Option<&'a str>,
    pub file_id: Option<&'a str>,
}

/// What one folder's `tvshow.nfo` says. With provider ids the row only supplies
/// display metadata for that title; without any it is a show of its own.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalShow {
    pub show_id: String,
    pub library_id: String,
    /// `.` for the library root.
    pub rel_dir: String,
    pub media_kind: String,
    pub title: String,
    pub sort_title: Option<String>,
    pub year: Option<i64>,
    pub overview: Option<String>,
    pub premiered: Option<String>,
    pub certification: Option<String>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub nfo_locked: bool,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub clearlogo_path: Option<String>,
    pub palette_json: Option<String>,
    pub nfo_fp: i64,
    /// As in [`LocalNfo`]. Kept off [`Self::media_item`]: a card's genres also
    /// say what it is (`Anime`, `Wrestling`), which is not a label's to decide.
    pub tags: Vec<String>,
    pub genres: Vec<String>,
    pub countries: Vec<String>,
}

impl LocalShow {
    pub fn is_local_only(&self) -> bool {
        self.tmdb_id.is_none() && self.imdb_id.is_none()
    }

    pub fn media_id(&self) -> String {
        format!("{}:{}", self.media_kind, self.show_id)
    }

    /// The card of a local-only show.
    pub fn media_item(&self) -> MediaItem {
        MediaItem {
            id: self.media_id(),
            kind: MediaKind::parse(&self.media_kind).unwrap_or(MediaKind::Series),
            ids: Default::default(),
            title: self.title.clone(),
            year: self.year.and_then(|y| u16::try_from(y).ok()),
            work_id: None,
            certification: self.certification.clone(),
            overview: self.overview.clone().unwrap_or_default(),
            genres: vec![],
            palette: self
                .palette_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default(),
            premiered: self.premiered.clone(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            director: None,
            poster_path: self.poster_path.clone(),
            landscape_path: None,
            backdrop_path: self.backdrop_path.clone(),
            clearlogo_path: self.clearlogo_path.clone(),
            trailer_youtube_key: None,
            original_language: None,
            progress: None,
            up_next: None,
            airing: None,
            poster_has_title: true,
            backdrop_is_composed: false,
            connections: vec![],
            run: None,
            print_ready: None,
            owned: None,
            ended: None,
            saved: false,
            watched: false,
        }
    }
}

/// Show rows one scan adds, changes or drops.
#[derive(Clone, Debug, Default)]
pub struct LocalShowChanges {
    pub upserts: Vec<LocalShow>,
    pub removed: Vec<String>,
}

impl LocalShowChanges {
    pub fn is_empty(&self) -> bool {
        self.upserts.is_empty() && self.removed.is_empty()
    }
}

/// A local-only show whose library is online, with its playable episodes in
/// order. Mirrored in memory for Continue Watching and watched badges.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalShowView {
    pub show: LocalShow,
    pub episodes: Vec<LocalShowEpisode>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalShowEpisode {
    pub season: u16,
    pub episode: u16,
    pub aired: Option<String>,
    pub placement: Option<SpecialPlacement>,
    pub has_nfo: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpecialPlacement {
    pub season: u16,
    /// Zero opens the season, None follows its last episode.
    pub before: Option<u16>,
}

impl SpecialPlacement {
    fn new(before: Option<i64>, episode: Option<i64>, after: Option<i64>) -> Option<Self> {
        let season = u16::try_from(before.or(after)?).ok().filter(|s| *s > 0)?;
        Some(Self {
            season,
            before: before.and_then(|_| u16::try_from(episode.unwrap_or(0)).ok()),
        })
    }
}

/// Sort by host, insertion point, then canonical coordinate (specials before regulars).
pub fn display_order(
    season: u16,
    episode: u16,
    positions: &BTreeMap<u16, SpecialPlacement>,
) -> (u16, u32, u16, u16) {
    if season == 0
        && let Some(pos) = positions.get(&episode)
    {
        return (
            pos.season,
            pos.before.map_or(u32::MAX, u32::from),
            0,
            episode,
        );
    }
    (season, u32::from(episode), season, episode)
}

#[derive(Default)]
pub(crate) struct LocalShowViews {
    local: HashMap<String, Arc<LocalShowView>>,
    tmdb: HashMap<u64, Arc<Vec<(String, LocalShowEpisode)>>>,
    imdb: HashMap<String, Arc<Vec<(String, LocalShowEpisode)>>>,
}

/// The show whose local episodes are wanted.
#[derive(Clone, Copy, Debug)]
pub enum LocalShowKey<'a> {
    Tmdb(i64),
    Local(&'a str),
    Imdb(&'a str),
    Work(i64),
}

#[derive(Clone, Debug)]
pub struct LocalBrowseRow {
    pub file: LocalFile,
    pub indexed_at: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalUnit {
    pub season: i64,
    pub episode: i64,
    pub abs_episode: Option<i64>,
    /// Where a special belongs in the regular run.
    pub airs_before_season: Option<i64>,
    pub airs_before_episode: Option<i64>,
    pub airs_after_season: Option<i64>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub aired: Option<String>,
    pub runtime_mins: Option<i64>,
    /// The coordinates come from an `.nfo`, not from the filename.
    pub from_nfo: bool,
    pub locked: bool,
}

impl LocalUnit {
    pub fn placement(&self) -> Option<SpecialPlacement> {
        if self.season != 0 || self.abs_episode.is_some() {
            return None;
        }
        SpecialPlacement::new(
            self.airs_before_season,
            self.airs_before_episode,
            self.airs_after_season,
        )
    }

    /// An `.nfo` describes this episode.
    pub fn has_nfo(&self) -> bool {
        self.from_nfo
            || self.title.is_some()
            || self.overview.is_some()
            || self.aired.is_some()
            || self.runtime_mins.is_some()
    }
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

pub struct LocalProbeStatus {
    pub os_hash: Option<String>,
    pub container: Option<String>,
    pub has_cues: Option<i64>,
    pub evidence: Option<i64>,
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
    pub local_show_id: Option<&'a str>,
}

const COLS: &str = "f.file_id, f.uid, f.library_id, f.rel_path, f.dev, f.ino, f.size_bytes,
    f.mtime_ns, f.os_hash, f.probed_fp, f.media_kind, f.title, f.year, f.tmdb_id, f.imdb_id,
    f.work_id, f.match_state, f.missing_since, f.certification, f.local_show_id, f.nfo_locked,
    f.nfo_title, f.nfo_sort_title, f.nfo_overview, f.nfo_aired, f.nfo_runtime_mins, f.nfo_set_name,
    f.poster_path, f.backdrop_path, f.still_path, f.clearlogo_path, f.nfo_year, f.head_hash,
    f.nfo_tags_json, f.nfo_genres_json, f.nfo_countries_json, f.duration_secs";
/// Number of columns in [`COLS`]: where a joined query's own columns start.
const COL_COUNT: usize = 37;
/// An extra as the file that plays it, in the order of [`COLS`].
const EXTRA_AS_FILE: &str =
    "e.file_id, e.uid, e.library_id, e.rel_path, e.dev, e.ino, e.size_bytes,
    e.mtime_ns, e.os_hash, 0, 'video', e.title, NULL, NULL, NULL,
    NULL, 0, e.missing_since, NULL, NULL, 0,
    NULL, NULL, NULL, NULL, NULL, NULL,
    NULL, NULL, e.still_path, NULL, NULL, e.head_hash,
    NULL, NULL, NULL, e.duration_secs";
const EXTRA_COLS: &str = "e.file_id, e.uid, e.library_id, e.rel_path, e.dev, e.ino, e.size_bytes,
    e.mtime_ns, e.head_hash, e.os_hash, e.parent_dir, e.parent_file_id, e.kind, e.title,
    e.duration_secs, e.still_path, e.missing_since";
/// Extras that can be played: those of a title that is still there.
const LIVE_EXTRA: &str = "FROM local_extras e JOIN local_libraries l USING(library_id)
    JOIN local_files p ON p.file_id = e.parent_file_id AND p.missing_since IS NULL
    WHERE l.status = 'online' AND e.missing_since IS NULL";
/// Where a file with an id and a uid of its own can be, and what else has to be
/// true of it there.
const PLAYABLE_TABLES: [(&str, &str); 2] = [
    ("local_files", "1"),
    (
        "local_extras",
        "EXISTS (SELECT 1 FROM local_files parent
            WHERE parent.file_id=parent_file_id AND parent.missing_since IS NULL)",
    ),
];
const UNIT_COLS: &str = "u.season, u.episode, u.abs_episode, u.airs_before_season,
    u.airs_before_episode, u.airs_after_season, u.unit_title, u.unit_overview, u.unit_aired,
    u.from_nfo, u.unit_locked, u.unit_runtime_mins";
const SHOW_COLS: &str = "s.show_id, s.library_id, s.rel_dir, s.media_kind, s.title, s.sort_title,
    s.year, s.overview, s.premiered, s.certification, s.tmdb_id, s.imdb_id, s.nfo_locked,
    s.poster_path, s.backdrop_path, s.clearlogo_path, s.palette_json, s.nfo_fp,
    s.nfo_tags_json, s.nfo_genres_json, s.nfo_countries_json";
/// Number of columns in [`SHOW_COLS`].
const SHOW_COL_COUNT: usize = 21;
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
        head_hash: r.get(32)?,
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
        local_show_id: r.get(19)?,
        nfo: LocalNfo {
            locked: r.get::<i64>(20)? != 0,
            title: r.get(21)?,
            sort_title: r.get(22)?,
            overview: r.get(23)?,
            aired: r.get(24)?,
            runtime_mins: r.get(25)?,
            set_name: r.get(26)?,
            year: r.get(31)?,
            tags: labels_at(r, 33)?,
            genres: labels_at(r, 34)?,
            countries: labels_at(r, 35)?,
        },
        art: LocalArt {
            poster: r.get(27)?,
            backdrop: r.get(28)?,
            still: r.get(29)?,
            clearlogo: r.get(30)?,
        },
        duration_secs: r.get(36)?,
    })
}

fn extra_row(r: &Row) -> Result<LocalExtra> {
    Ok(LocalExtra {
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
        head_hash: r.get(8)?,
        os_hash: r.get(9)?,
        parent_dir: r.get(10)?,
        parent_file_id: r.get(11)?,
        kind: r.get(12)?,
        title: r.get(13)?,
        duration_secs: r.get(14)?,
        still_path: r.get(15)?,
        missing_since: r.get(16)?,
    })
}

/// A unit from [`UNIT_COLS`] starting at column `at`.
fn unit_row(r: &Row, at: usize) -> Result<LocalUnit> {
    Ok(LocalUnit {
        season: r.get(at)?,
        episode: r.get(at + 1)?,
        abs_episode: r.get(at + 2)?,
        airs_before_season: r.get(at + 3)?,
        airs_before_episode: r.get(at + 4)?,
        airs_after_season: r.get(at + 5)?,
        title: r.get(at + 6)?,
        overview: r.get(at + 7)?,
        aired: r.get(at + 8)?,
        from_nfo: r.get::<i64>(at + 9)? != 0,
        locked: r.get::<i64>(at + 10)? != 0,
        runtime_mins: r.get(at + 11)?,
    })
}

fn show_row(r: &Row) -> Result<LocalShow> {
    Ok(LocalShow {
        show_id: r.get(0)?,
        library_id: r.get(1)?,
        rel_dir: r.get(2)?,
        media_kind: r.get(3)?,
        title: r.get(4)?,
        sort_title: r.get(5)?,
        year: r.get(6)?,
        overview: r.get(7)?,
        premiered: r.get(8)?,
        certification: r.get(9)?,
        tmdb_id: r.get(10)?,
        imdb_id: r.get(11)?,
        nfo_locked: r.get::<i64>(12)? != 0,
        poster_path: r.get(13)?,
        backdrop_path: r.get(14)?,
        clearlogo_path: r.get(15)?,
        palette_json: r.get(16)?,
        nfo_fp: r.get(17)?,
        tags: labels_at(r, 18)?,
        genres: labels_at(r, 19)?,
        countries: labels_at(r, 20)?,
    })
}

// The final expression mirrors LocalUnit::has_nfo, including metadata on
// episodes whose coordinates came from the filename.
const VIEW_EPISODE_COLS: &str = "u.season, u.episode, u.unit_aired, u.airs_before_season,
    u.airs_before_episode, u.airs_after_season, (u.from_nfo OR u.unit_title IS NOT NULL
    OR u.unit_overview IS NOT NULL OR u.unit_aired IS NOT NULL OR u.unit_runtime_mins IS NOT NULL)";

/// Every local-only show of an online library with at least one live episode.
pub(crate) async fn load_show_views(conn: &Connection) -> Result<LocalShowViews> {
    let mut rows = conn
        .query(
            &format!(
                "SELECT {SHOW_COLS}, {VIEW_EPISODE_COLS}
                 FROM local_shows s
                 JOIN local_libraries l ON l.library_id=s.library_id AND l.status='online'
                 JOIN local_files f ON f.local_show_id=s.show_id AND f.missing_since IS NULL
                 JOIN local_file_units u ON u.file_id=f.file_id
                 WHERE s.tmdb_id IS NULL AND s.imdb_id IS NULL
                 ORDER BY s.show_id, u.season, u.episode, u.airs_before_season IS NULL AND u.airs_after_season IS NULL, CASE WHEN u.season=0 THEN f.mtime_ns END DESC, u.unit_aired IS NULL, f.file_id"
            ),
            (),
        )
        .await?;
    let mut views: HashMap<String, LocalShowView> = HashMap::new();
    while let Some(r) = rows.next().await? {
        let (Ok(season), Ok(episode)) = (
            u16::try_from(r.get::<i64>(SHOW_COL_COUNT)?),
            u16::try_from(r.get::<i64>(SHOW_COL_COUNT + 1)?),
        ) else {
            continue;
        };
        let view = match views.entry(r.get(0)?) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e.insert(LocalShowView {
                show: show_row(&r)?,
                episodes: Vec::new(),
            }),
        };
        if view
            .episodes
            .last()
            .is_none_or(|e| (e.season, e.episode) != (season, episode))
        {
            view.episodes.push(LocalShowEpisode {
                season,
                episode,
                aired: r.get(SHOW_COL_COUNT + 2)?,
                has_nfo: r.get::<i64>(SHOW_COL_COUNT + 6)? != 0,
                placement: SpecialPlacement::new(
                    r.get(SHOW_COL_COUNT + 3)?,
                    r.get(SHOW_COL_COUNT + 4)?,
                    r.get(SHOW_COL_COUNT + 5)?,
                ),
            });
        }
    }
    let mut tmdb = HashMap::<u64, Vec<_>>::new();
    let mut imdb = HashMap::<String, Vec<_>>::new();
    let mut rows = conn
        .query(
            &format!(
                "SELECT f.tmdb_id, f.library_id, {VIEW_EPISODE_COLS}, f.imdb_id
                 FROM local_files f JOIN local_libraries l USING(library_id)
                 JOIN local_file_units u ON u.file_id=f.file_id
                 WHERE l.status='online' AND f.missing_since IS NULL AND f.media_kind != 'movie'
                   AND u.abs_episode IS NULL AND (f.tmdb_id IS NOT NULL OR f.imdb_id IS NOT NULL)
                 ORDER BY f.mtime_ns DESC, f.file_id"
            ),
            (),
        )
        .await?;
    while let Some(r) = rows.next().await? {
        let (Ok(season), Ok(episode)) = (
            u16::try_from(r.get::<i64>(2)?),
            u16::try_from(r.get::<i64>(3)?),
        ) else {
            continue;
        };
        let row = (
            r.get::<String>(1)?,
            LocalShowEpisode {
                season,
                episode,
                aired: r.get(4)?,
                placement: SpecialPlacement::new(r.get(5)?, r.get(6)?, r.get(7)?),
                has_nfo: r.get::<i64>(8)? != 0,
            },
        );
        if let Some(id) = r.get::<Option<String>>(9)? {
            imdb.entry(id).or_default().push(row.clone());
        }
        if let Some(id) = r
            .get::<Option<i64>>(0)?
            .and_then(|id| u64::try_from(id).ok())
        {
            tmdb.entry(id).or_default().push(row);
        }
    }
    Ok(LocalShowViews {
        local: views.into_iter().map(|(id, v)| (id, Arc::new(v))).collect(),
        imdb: imdb.into_iter().map(|(id, v)| (id, Arc::new(v))).collect(),
        tmdb: tmdb.into_iter().map(|(id, v)| (id, Arc::new(v))).collect(),
    })
}

/// Drop local-only shows nothing plays any more, then their catalog cards.
async fn prune_shows(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM local_shows WHERE tmdb_id IS NULL AND imdb_id IS NULL AND NOT EXISTS (
             SELECT 1 FROM local_files f
             WHERE f.local_show_id=local_shows.show_id AND f.missing_since IS NULL)",
        (),
    )
    .await?;
    for kind in ["series", "anime"] {
        conn.execute(
            "DELETE FROM catalog_items WHERE id >= ?1 AND id < ?2 AND NOT EXISTS (
                 SELECT 1 FROM local_shows s
                 WHERE s.show_id=substr(catalog_items.id, length(?3)+2) AND s.media_kind=?3
                   AND s.tmdb_id IS NULL AND s.imdb_id IS NULL)",
            params![
                format!("{kind}:lshow_").as_str(),
                format!("{kind}:lshow`").as_str(),
                kind
            ],
        )
        .await?;
    }
    Ok(())
}

/// Publish the card of a local-only show. It replaces the stored one: the
/// folder is the only authority.
async fn write_show_card(conn: &Connection, show: &LocalShow, now: &str) -> Result<()> {
    if !show.is_local_only() {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO catalog_items(id, kind, payload, updated_at) VALUES (?1,?2,?3,?4)
         ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, payload=excluded.payload,
             updated_at=excluded.updated_at",
    )
    .await?
    .execute((
        show.media_id(),
        show.media_kind.as_str(),
        serde_json::to_string(&show.media_item())?,
        now,
    ))
    .await?;
    Ok(())
}

async fn write_shows(conn: &Connection, changes: &LocalShowChanges, now: &str) -> Result<()> {
    for id in &changes.removed {
        conn.prepare_cached("DELETE FROM local_shows WHERE show_id=?1")
            .await?
            .execute((id.as_str(),))
            .await?;
    }
    // Two folders can swap names in one scan.
    for s in &changes.upserts {
        conn.prepare_cached(
            "UPDATE local_shows SET rel_dir='/' || show_id
             WHERE library_id=?1 AND rel_dir=?2 AND show_id!=?3",
        )
        .await?
        .execute((
            s.library_id.as_str(),
            s.rel_dir.as_str(),
            s.show_id.as_str(),
        ))
        .await?;
    }
    for s in &changes.upserts {
        conn.prepare_cached(
            "INSERT INTO local_shows (show_id, library_id, rel_dir, media_kind, title, sort_title,
                 year, overview, premiered, certification, tmdb_id, imdb_id, nfo_locked, poster_path,
                 backdrop_path, clearlogo_path, palette_json, nfo_fp,
                 nfo_tags_json, nfo_genres_json, nfo_countries_json)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)
             ON CONFLICT(show_id) DO UPDATE SET library_id=excluded.library_id,
                 rel_dir=excluded.rel_dir, media_kind=excluded.media_kind, title=excluded.title,
                 sort_title=excluded.sort_title, year=excluded.year, overview=excluded.overview,
                 premiered=excluded.premiered, certification=excluded.certification,
                 tmdb_id=excluded.tmdb_id, imdb_id=excluded.imdb_id,
                 nfo_locked=excluded.nfo_locked, poster_path=excluded.poster_path,
                 backdrop_path=excluded.backdrop_path, clearlogo_path=excluded.clearlogo_path,
                 palette_json=excluded.palette_json, nfo_fp=excluded.nfo_fp,
                 nfo_tags_json=excluded.nfo_tags_json, nfo_genres_json=excluded.nfo_genres_json,
                 nfo_countries_json=excluded.nfo_countries_json",
        )
        .await?
        .execute(params![
            s.show_id.as_str(),
            s.library_id.as_str(),
            s.rel_dir.as_str(),
            s.media_kind.as_str(),
            s.title.as_str(),
            s.sort_title.as_deref(),
            s.year,
            s.overview.as_deref(),
            s.premiered.as_deref(),
            s.certification.as_deref(),
            s.tmdb_id,
            s.imdb_id.as_deref(),
            i64::from(s.nfo_locked),
            s.poster_path.as_deref(),
            s.backdrop_path.as_deref(),
            s.clearlogo_path.as_deref(),
            s.palette_json.as_deref(),
            s.nfo_fp,
            labels_json(&s.tags),
            labels_json(&s.genres),
            labels_json(&s.countries)
        ])
        .await?;
        write_show_card(conn, s, now).await?;
    }
    Ok(())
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
            let indexed_at: String = r.get(COL_COUNT)?;
            out.push(LocalBrowseRow { file, indexed_at });
        }
        Ok(out)
    }

    /// How long files play, in seconds, as far as a probe has told.
    pub async fn local_durations(&self, file_ids: &[&str]) -> Result<HashMap<String, i64>> {
        let conn = self.lock_conn().await?;
        let mut out = HashMap::new();
        for chunk in file_ids.chunks(500) {
            let sql = format!(
                "SELECT f.file_id, COALESCE(f.duration_secs, p.duration_ms/1000) FROM local_files f
                 LEFT JOIN release_facts p ON p.info_hash=f.uid AND p.file_idx=0
                 WHERE f.file_id IN ({})",
                placeholders(chunk.len())
            );
            let ids: Vec<crate::sqlite::Value> = chunk
                .iter()
                .map(|id| crate::sqlite::Value::Text((*id).to_owned()))
                .collect();
            let mut rows = conn.prepare_cached(&sql).await?.query(ids).await?;
            while let Some(r) = rows.next().await? {
                if let Some(secs) = r.get::<Option<i64>>(1)?.filter(|secs| *secs > 0) {
                    out.insert(r.get(0)?, secs);
                }
            }
        }
        Ok(out)
    }

    /// Live files that are neither a film nor a numbered episode. No show can
    /// list them.
    pub async fn local_unnumbered_files(&self) -> Result<HashSet<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                &format!(
                    "SELECT f.file_id {LIVE} AND f.media_kind != 'movie' AND NOT EXISTS (
                         SELECT 1 FROM local_file_units u WHERE u.file_id = f.file_id
                           AND u.season BETWEEN 0 AND 65535 AND u.episode BETWEEN 1 AND 65535)"
                ),
                (),
            )
            .await?;
        let mut out = HashSet::new();
        while let Some(r) = rows.next().await? {
            out.insert(r.get(0)?);
        }
        Ok(out)
    }

    /// The `(season, episode)` numbers of every live file, by file id.
    pub async fn local_episode_numbers(&self) -> Result<HashMap<String, Vec<(u16, u16)>>> {
        let conn = self.lock_conn().await?;
        let rows = conn
            .query(
                "SELECT u.file_id, u.season, u.episode FROM local_file_units u
                 JOIN local_files f ON f.file_id = u.file_id
                 JOIN local_libraries l USING(library_id)
                 WHERE l.status = 'online' AND f.missing_since IS NULL",
                (),
            )
            .await?;
        episode_numbers(rows).await
    }

    /// Live indexed episode units of one show across online local libraries.
    pub async fn local_series_units(
        &self,
        show: LocalShowKey<'_>,
        season: Option<u16>,
    ) -> Result<Vec<(LocalFile, LocalUnit)>> {
        let conn = self.lock_conn().await?;
        let (column, id) = match show {
            LocalShowKey::Tmdb(id) => ("f.tmdb_id", crate::sqlite::Value::Integer(id)),
            LocalShowKey::Imdb(id) => ("f.imdb_id", crate::sqlite::Value::Text(id.to_owned())),
            LocalShowKey::Work(id) => ("f.work_id", crate::sqlite::Value::Integer(id)),
            LocalShowKey::Local(id) => {
                ("f.local_show_id", crate::sqlite::Value::Text(id.to_owned()))
            }
        };
        let sql = format!(
            "SELECT {COLS}, {UNIT_COLS}
             FROM local_files f
             JOIN local_libraries l USING(library_id)
             JOIN local_file_units u ON u.file_id = f.file_id
             WHERE l.status = 'online' AND f.missing_since IS NULL AND f.media_kind != 'movie'
               AND {column} = ?1
               AND (?2 IS NULL OR u.season = ?2)
             ORDER BY u.season ASC, u.episode ASC, f.mtime_ns DESC, f.file_id ASC"
        );
        let mut rows = conn.query(&sql, params![id, season.map(i64::from)]).await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            out.push((file_row(&r)?, unit_row(&r, COL_COUNT)?));
        }
        Ok(out)
    }

    /// Every stored show folder, including those of offline libraries.
    pub async fn local_shows(&self) -> Result<Vec<LocalShow>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                &format!("SELECT {SHOW_COLS} FROM local_shows s ORDER BY s.show_id"),
                (),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            out.push(show_row(&r)?);
        }
        Ok(out)
    }

    pub fn local_imdb_episodes(&self, id: &str) -> Option<Arc<Vec<(String, LocalShowEpisode)>>> {
        crate::read(&self.cache.local_shows).imdb.get(id).cloned()
    }

    pub fn local_tmdb_episodes(&self, id: u64) -> Option<Arc<Vec<(String, LocalShowEpisode)>>> {
        crate::read(&self.cache.local_shows).tmdb.get(&id).cloned()
    }

    /// A playable local-only show, from memory.
    pub fn local_show_view(&self, show_id: &str) -> Option<Arc<LocalShowView>> {
        crate::read(&self.cache.local_shows)
            .local
            .get(show_id)
            .cloned()
    }

    /// Every playable local-only show, from memory.
    pub fn local_show_views(&self) -> Vec<Arc<LocalShowView>> {
        crate::read(&self.cache.local_shows)
            .local
            .values()
            .cloned()
            .collect()
    }

    /// `tvshow.nfo` metadata of provider-matched shows that still have a live
    /// file under the same id.
    pub async fn local_show_overlays(
        &self,
        tmdb_ids: &[i64],
        imdb_ids: &[&str],
    ) -> Result<Vec<LocalShow>> {
        let conn = self.lock_conn().await?;
        let mut out = Vec::new();
        for (column, values) in overlay_keys(tmdb_ids, imdb_ids) {
            for chunk in values.chunks(500) {
                let sql = format!(
                    "SELECT {SHOW_COLS} FROM local_shows s
                     JOIN local_libraries l ON l.library_id=s.library_id AND l.status='online'
                     WHERE s.{column} IN ({}) AND EXISTS (SELECT 1 FROM local_files f
                         WHERE f.{column}=s.{column} AND f.library_id=s.library_id
                           AND f.missing_since IS NULL AND f.media_kind != 'movie')
                     ORDER BY s.nfo_locked DESC, s.show_id",
                    placeholders(chunk.len())
                );
                let mut rows = conn
                    .prepare_cached(&sql)
                    .await?
                    .query(chunk.to_vec())
                    .await?;
                while let Some(r) = rows.next().await? {
                    out.push(show_row(&r)?);
                }
            }
        }
        Ok(out)
    }

    /// Forget artwork paths whose image can't be shown, and keep the colors of
    /// new show posters.
    pub async fn settle_local_artwork(
        &self,
        unusable: &[String],
        palettes: &[(String, String)],
    ) -> Result<()> {
        self.local_write_tx("failed to settle local artwork", async move |conn| {
            let mut changed: HashSet<String> = HashSet::new();
            for (id, palette) in palettes {
                conn.execute(
                    "UPDATE local_shows SET palette_json=?2 WHERE show_id=?1",
                    (id.as_str(), palette.as_str()),
                )
                .await?;
                changed.insert(id.clone());
            }
            for path in unusable {
                for column in [
                    "poster_path",
                    "backdrop_path",
                    "still_path",
                    "clearlogo_path",
                ] {
                    conn.execute(
                        &format!("UPDATE local_files SET {column}=NULL WHERE {column}=?1"),
                        (path.as_str(),),
                    )
                    .await?;
                    if column == "still_path" {
                        conn.execute(
                            "UPDATE local_extras SET still_path=NULL WHERE still_path=?1",
                            (path.as_str(),),
                        )
                        .await?;
                        continue;
                    }
                    let mut rows = conn
                        .query(
                            &format!("SELECT show_id FROM local_shows WHERE {column}=?1"),
                            (path.as_str(),),
                        )
                        .await?;
                    while let Some(r) = rows.next().await? {
                        changed.insert(r.get(0)?);
                    }
                    drop(rows);
                    conn.execute(
                        &format!("UPDATE local_shows SET {column}=NULL WHERE {column}=?1"),
                        (path.as_str(),),
                    )
                    .await?;
                }
            }
            let now = chrono::Utc::now().to_rfc3339();
            for id in changed {
                let mut rows = conn
                    .query(
                        &format!("SELECT {SHOW_COLS} FROM local_shows s WHERE s.show_id=?1"),
                        (id.as_str(),),
                    )
                    .await?;
                let show = match rows.next().await? {
                    Some(r) => show_row(&r)?,
                    None => continue,
                };
                drop(rows);
                write_show_card(conn, &show, &now).await?;
            }
            Ok(())
        })
        .await
    }

    /// Live movie files that carry their own metadata or artwork.
    pub async fn local_movie_overlays(
        &self,
        tmdb_ids: &[i64],
        imdb_ids: &[&str],
    ) -> Result<Vec<LocalFile>> {
        let conn = self.lock_conn().await?;
        let mut out = Vec::new();
        for (column, values) in overlay_keys(tmdb_ids, imdb_ids) {
            for chunk in values.chunks(500) {
                let sql = format!(
                    "SELECT {COLS} {LIVE} AND f.media_kind='movie' AND f.{column} IN ({})
                       AND COALESCE(f.nfo_title,f.nfo_overview,f.nfo_aired,f.nfo_runtime_mins,f.nfo_year,
                           f.poster_path,f.backdrop_path,f.clearlogo_path) IS NOT NULL
                     ORDER BY f.nfo_locked DESC, f.file_id",
                    placeholders(chunk.len())
                );
                let mut rows = conn
                    .prepare_cached(&sql)
                    .await?
                    .query(chunk.to_vec())
                    .await?;
                while let Some(r) = rows.next().await? {
                    out.push(file_row(&r)?);
                }
            }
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

    /// One live file that can be played, extras included.
    pub async fn local_file(&self, file_id: &str) -> Result<Option<LocalFile>> {
        self.playable_file("file_id", file_id).await
    }

    pub async fn local_file_by_uid(&self, uid: &str) -> Result<Option<LocalFile>> {
        self.playable_file("uid", uid).await
    }

    async fn playable_file(&self, column: &str, value: &str) -> Result<Option<LocalFile>> {
        let sql = format!(
            "SELECT {COLS} {LIVE} AND f.{column} = ?1
             UNION ALL SELECT {EXTRA_AS_FILE} {LIVE_EXTRA} AND e.{column} = ?1"
        );
        Ok(self.query_local(&sql, (value,)).await?.pop())
    }

    /// Whether an extra is there and so is the title it belongs to. `None` for
    /// what is no extra.
    pub async fn local_extra_linked(&self, file_id: &str) -> Result<Option<bool>> {
        let conn = self.lock_conn().await?;
        let (table, linked) = PLAYABLE_TABLES[1];
        let sql =
            format!("SELECT missing_since IS NULL AND {linked} FROM {table} WHERE file_id=?1");
        let mut stmt = conn.prepare_cached(&sql).await?;
        let mut rows = stmt.query((file_id,)).await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        Ok(Some(row.get::<i64>(0)? != 0))
    }

    /// Every known extra of the selected libraries, missing ones included.
    pub async fn local_extra_inventory(
        &self,
        targets: Option<&HashSet<String>>,
    ) -> Result<Vec<LocalExtra>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(&format!("SELECT {EXTRA_COLS} FROM local_extras e"), ())
            .await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            let extra = extra_row(&r)?;
            if targets.is_none_or(|ids| ids.contains(&extra.library_id)) {
                out.push(extra);
            }
        }
        Ok(out)
    }

    /// Live extras in the folders of one title, by kind and name. A folder that
    /// holds other titles as well has none.
    pub async fn local_title_extras(&self, title: LocalTitleKey<'_>) -> Result<Vec<LocalExtra>> {
        let conn = self.lock_conn().await?;
        let mut any = conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM local_extras)")
            .await?;
        if any.query_row(()).await?.get::<i64>(0)? == 0 {
            return Ok(Vec::new());
        }
        let mut folders: HashSet<(String, String)> = HashSet::new();
        let mut rows = conn
            .query(
                &format!(
                    "SELECT f.library_id, f.rel_path {LIVE} AND (
                         (f.tmdb_id=?1 AND (f.media_kind='movie')=?2) OR f.imdb_id=?3
                         OR f.work_id=?4 OR f.local_show_id=?5 OR f.file_id=?6)"
                ),
                params![
                    title.tmdb_id,
                    i64::from(title.movie),
                    title.imdb_id,
                    title.work_id,
                    title.local_show_id,
                    title.file_id
                ],
            )
            .await?;
        while let Some(r) = rows.next().await? {
            let (library, path): (String, String) = (r.get(0)?, r.get(1)?);
            let mut dir = path.as_str();
            while let Some((above, _)) = dir.rsplit_once('/') {
                if !folders.insert((library.clone(), above.to_owned())) {
                    break;
                }
                dir = above;
            }
        }
        drop(rows);
        let mut out = Vec::new();
        let sql =
            format!("SELECT {EXTRA_COLS} {LIVE_EXTRA} AND e.library_id=?1 AND e.parent_dir=?2");
        for (library, dir) in &folders {
            let mut rows = conn
                .prepare_cached(&sql)
                .await?
                .query((library.as_str(), dir.as_str()))
                .await?;
            while let Some(r) = rows.next().await? {
                out.push(extra_row(&r)?);
            }
        }
        out.sort_by(|a, b| (&a.kind, &a.title, &a.file_id).cmp(&(&b.kind, &b.title, &b.file_id)));
        Ok(out)
    }

    /// Direct playback can issue many range requests. Check the pinned
    /// revision and its probe in one indexed lookup without loading tracks,
    /// artwork or NFO data. Expired or mismatched facts leave the hash usable.
    pub async fn local_probe_status(&self, file: &LocalFile) -> Result<Option<LocalProbeStatus>> {
        let r = file.revision;
        let conn = self.lock_conn().await?;
        let sql = PLAYABLE_TABLES.map(|(table, playable)| format!(
            "SELECT f.os_hash, p.container, p.has_cues, p.evidence
             FROM {table} f JOIN local_libraries l USING(library_id)
             LEFT JOIN release_facts p ON p.info_hash=f.uid AND p.file_idx=0 AND p.os_file_hash=f.os_hash
             WHERE f.file_id=?1 AND f.uid=?2 AND f.library_id=?3 AND f.rel_path=?4
               AND f.dev=?5 AND f.ino=?6 AND f.size_bytes=?7 AND f.mtime_ns=?8
               AND f.missing_since IS NULL AND l.status='online' AND {playable}"
        )).join(" UNION ALL ");
        let mut stmt = conn.prepare_cached(&sql).await?;
        let mut rows = stmt
            .query(params![
                file.file_id.as_str(),
                file.uid.as_str(),
                file.library_id.as_str(),
                file.rel_path.as_str(),
                r.dev,
                r.ino,
                r.size_bytes,
                r.mtime_ns
            ])
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        Ok(Some(LocalProbeStatus {
            os_hash: row.get(0)?,
            container: row.get(1)?,
            has_cues: row.get(2)?,
            evidence: row.get(3)?,
        }))
    }

    /// A playback probe can finish after a rescan, removal or remount. Only
    /// publish both copies of the hash for the exact live revision we opened.
    pub async fn store_local_probe(
        &self,
        file: &LocalFile,
        facts: &ReleaseFactsRow,
    ) -> Result<bool> {
        anyhow::ensure!(facts.info_hash == file.uid && facts.file_idx == 0);
        let r = file.revision;
        self.write_tx("failed to store local probe", async |conn| {
            let mut updated = 0;
            for (table, playable) in PLAYABLE_TABLES {
                updated += conn
                    .execute(
                        &format!(
                            "UPDATE {table} SET os_hash=?1, duration_secs=COALESCE(?10,duration_secs)
                 WHERE file_id=?2 AND uid=?3 AND library_id=?4 AND rel_path=?5
                   AND dev=?6 AND ino=?7 AND size_bytes=?8 AND mtime_ns=?9
                   AND missing_since IS NULL AND library_id IN
                       (SELECT library_id FROM local_libraries WHERE status='online')
                   AND {playable}"
                        ),
                        params![
                            facts.os_file_hash.as_deref(),
                            file.file_id.as_str(),
                            file.uid.as_str(),
                            file.library_id.as_str(),
                            file.rel_path.as_str(),
                            r.dev,
                            r.ino,
                            r.size_bytes,
                            r.mtime_ns,
                            facts.duration_ms.map(|ms| ms / 1000).filter(|secs| *secs > 0)
                        ],
                    )
                    .await?;
            }
            if updated == 0 {
                return Ok(false);
            }
            anyhow::ensure!(
                write_facts(&mut facts_upsert(conn), facts).await?,
                "newer local probe already stored"
            );
            Ok(true)
        })
        .await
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
        } else if let Some(id) = parse_local_show_id(media_id) {
            self.query_local(
                &format!("SELECT {COLS} {LIVE} AND f.local_show_id=?1 ORDER BY f.file_id"),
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
             AND f.match_state != 0 AND ((f.work_id = ?1) OR (f.tmdb_id = ?2) OR (f.imdb_id = ?3)
                  OR (f.local_show_id = ?8))
             AND (f.media_kind = ?4 OR (f.media_kind IN ('series','anime') AND ?4 IN ('series','anime')))
             AND ((?5 IS NULL AND ?6 IS NULL AND f.media_kind = 'movie')
                  OR EXISTS (SELECT 1 FROM local_file_units u WHERE u.file_id = f.file_id
                     AND ((u.season = ?5 AND u.episode = ?6) OR u.abs_episode = ?7)))
             ORDER BY f.file_id"
        ), params![lookup.work_id, lookup.tmdb_id, lookup.imdb_id, lookup.media_kind,
            lookup.season, lookup.episode, lookup.abs_episode, lookup.local_show_id]).await
    }

    pub async fn local_unmatched(
        &self,
        after: &str,
        limit: i64,
        library_id: Option<&str>,
    ) -> Result<Vec<LocalFile>> {
        self.query_local(
            &format!(
                "SELECT {COLS} {LIVE} AND f.match_state = 0 AND f.media_kind != 'video' AND f.file_id > ?1 \
                 AND (?2 IS NULL OR f.library_id = ?2) ORDER BY f.file_id LIMIT ?3"
            ),
            params![after, library_id, limit],
        )
        .await
    }

    /// Persist a manual match (or reset back to unmatched when `match_state == 0`)
    /// for a live indexed local file. Returns `Ok(None)` if the file is missing or unknown.
    /// Either way the file leaves its local-only show; a rescan puts a cleared one back.
    pub async fn local_set_match(
        &self,
        file_id: &str,
        tmdb_id: Option<i64>,
        imdb_id: Option<&str>,
        work_id: Option<i64>,
        match_state: i64,
    ) -> Result<Option<LocalFile>> {
        let updated = self
            .local_write_tx("failed to update local file match", async move |conn| {
                let changed = conn
                    .execute(
                        "UPDATE local_files
                         SET tmdb_id = ?2, imdb_id = ?3, work_id = ?4, match_state = ?5,
                             local_show_id = NULL
                         WHERE file_id = ?1 AND missing_since IS NULL
                           AND EXISTS (
                             SELECT 1 FROM local_libraries l
                             WHERE l.library_id = local_files.library_id AND l.status = 'online'
                           )",
                        params![file_id, tmdb_id, imdb_id, work_id, match_state],
                    )
                    .await?;
                prune_shows(conn).await?;
                let mut library = conn
                    .query(
                        "SELECT library_id FROM local_files WHERE file_id=?1",
                        (file_id,),
                    )
                    .await?;
                if let Some(row) = library.next().await? {
                    let id: String = row.get(0)?;
                    drop(library);
                    link_extras(conn, &id).await?;
                }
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
            &format!("SELECT {UNIT_COLS} FROM local_file_units u WHERE u.file_id = ?1 ORDER BY u.season, u.episode"),
            (file_id,),
        ).await?;
        let mut units = Vec::new();
        while let Some(r) = rows.next().await? {
            units.push(unit_row(&r, 0)?);
        }
        Ok(units)
    }

    /// The live file, while it still holds this episode. Its identity and its
    /// episode numbers come from one snapshot, never from two sides of a scan.
    pub async fn local_episode_file(
        &self,
        file_id: &str,
        season: i64,
        episode: i64,
    ) -> Result<Option<LocalFile>> {
        let mut files = self
            .query_local(
                &format!(
                    "SELECT {COLS} {LIVE} AND f.file_id=?1 AND EXISTS (
                         SELECT 1 FROM local_file_units u
                         WHERE u.file_id=f.file_id AND u.season=?2 AND u.episode=?3)"
                ),
                (file_id, season, episode),
            )
            .await?;
        Ok(files.pop())
    }

    /// Files with an episode that an `.nfo` described when they were scanned.
    pub async fn local_described_files(&self) -> Result<HashSet<String>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT DISTINCT file_id FROM local_file_units
                 WHERE from_nfo != 0 OR unit_locked != 0
                    OR COALESCE(airs_before_season, airs_before_episode, airs_after_season,
                        unit_title, unit_overview, unit_aired, unit_runtime_mins) IS NOT NULL",
                (),
            )
            .await?;
        let mut out = HashSet::new();
        while let Some(r) = rows.next().await? {
            out.insert(r.get(0)?);
        }
        Ok(out)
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
            let sql = format!(
                "SELECT u.file_id, {UNIT_COLS} FROM local_file_units u
                 WHERE u.file_id IN ({}) ORDER BY u.file_id, u.season, u.episode",
                placeholders(chunk.len())
            );
            let params: Vec<crate::sqlite::Value> = chunk
                .iter()
                .map(|id| crate::sqlite::Value::Text((*id).to_owned()))
                .collect();
            let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
            while let Some(r) = rows.next().await? {
                let fid: String = r.get(0)?;
                out.entry(fid).or_default().push(unit_row(&r, 1)?);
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
        self.local_write_tx("failed to reconcile local libraries", async move |conn| {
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
                        forget_library_folders(conn, library_id).await?;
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
                        forget_library_folders(conn, library_id).await?;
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
        self.local_write_tx("failed to mark local library pending", async move |conn| {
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
        self.local_write_tx("failed to disable local library", async move |conn| {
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
        self.local_write_tx("failed to reset local library inventory", async move |conn| {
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
            forget_library_folders(conn, library_id).await?;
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
        self.local_write_tx("failed to delete local library", async move |conn| {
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
            forget_library_folders(conn, library_id).await?;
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
        self.publish_local_scan(
            libraries,
            updates,
            missing,
            &LocalShowChanges::default(),
            &LocalExtraChanges::default(),
        )
        .await
    }

    /// [`Self::apply_local_scan`] together with the show folders and extras it
    /// found. Files, shows and their catalog cards become visible in one commit.
    pub async fn publish_local_scan(
        &self,
        libraries: &[LocalLibrary],
        updates: &[LocalFileUpdate],
        missing: &[String],
        shows: &LocalShowChanges,
        extras: &LocalExtraChanges,
    ) -> Result<()> {
        let fail_after = self.local_scan_fail_limit();
        self.bulk_write_tx_then(
            "failed to commit local inventory",
            async |conn: &Connection| {
                write_scan(conn, fail_after, libraries, updates, missing, shows, extras).await?;
                load_show_views(conn).await
            },
            |views| *crate::write(&self.cache.local_shows) = views,
        )
        .await
    }

    /// [`VelvetDb::write_tx`] for a change to the local inventory: the in-memory
    /// shows follow the commit before another writer can start.
    async fn local_write_tx<T>(
        &self,
        context: &'static str,
        write: impl AsyncFnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let conn = self.lock_write_conn().await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        let written = async {
            let out = write(&conn).await?;
            anyhow::Ok((out, load_show_views(&conn).await?))
        };
        match written.await {
            Ok((out, views)) => {
                self.commit_and_publish(&conn, context, || {
                    *crate::write(&self.cache.local_shows) = views;
                })
                .await?;
                Ok(out)
            }
            Err(err) => {
                let _ = conn.rollback_sync();
                Err(err)
            }
        }
    }
}

fn placeholders(n: usize) -> String {
    let list: Vec<String> = (1..=n).map(|n| format!("?{n}")).collect();
    list.join(",")
}

/// `(source id, season, episode)` rows, without numbers no episode can have.
pub(crate) async fn episode_numbers(
    mut rows: crate::sqlite::Rows,
) -> Result<HashMap<String, Vec<(u16, u16)>>> {
    let mut out: HashMap<String, Vec<(u16, u16)>> = HashMap::new();
    while let Some(r) = rows.next().await? {
        if let (Ok(season), Ok(episode @ 1..)) = (
            u16::try_from(r.get::<i64>(1)?),
            u16::try_from(r.get::<i64>(2)?),
        ) {
            out.entry(r.get(0)?).or_default().push((season, episode));
        }
    }
    Ok(out)
}

fn overlay_keys(
    tmdb_ids: &[i64],
    imdb_ids: &[&str],
) -> [(&'static str, Vec<crate::sqlite::Value>); 2] {
    [
        (
            "tmdb_id",
            tmdb_ids
                .iter()
                .map(|id| crate::sqlite::Value::Integer(*id))
                .collect(),
        ),
        (
            "imdb_id",
            imdb_ids
                .iter()
                .map(|id| crate::sqlite::Value::Text((*id).to_owned()))
                .collect(),
        ),
    ]
}

/// What is left to forget of a library once its files are. Its extras stay, as
/// missing ones: progress outlives the library, and nothing else tells that of an
/// extra from that of a film.
async fn forget_library_folders(conn: &Connection, library_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE local_extras SET rel_path='/' || file_id, parent_dir='', parent_file_id=NULL,
             still_path=NULL, missing_since=COALESCE(missing_since,?2)
         WHERE library_id = ?1",
        (library_id, chrono::Utc::now().to_rfc3339().as_str()),
    )
    .await?;
    conn.execute(
        "DELETE FROM local_shows WHERE library_id = ?1",
        (library_id,),
    )
    .await?;
    prune_shows(conn).await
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
    media_kind, title, year, tmdb_id, imdb_id, work_id, match_state, missing_since, indexed_at, certification,
    local_show_id, nfo_locked, nfo_title, nfo_sort_title, nfo_overview, nfo_aired, nfo_runtime_mins,
    nfo_set_name, poster_path, backdrop_path, still_path, clearlogo_path, nfo_year, head_hash,
    nfo_tags_json, nfo_genres_json, nfo_countries_json, duration_secs)
    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,NULL,?18,?19,
        ?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36,?37)
     ON CONFLICT(file_id) DO UPDATE SET library_id=excluded.library_id, rel_path=excluded.rel_path,
     dev=excluded.dev, ino=excluded.ino, size_bytes=excluded.size_bytes, mtime_ns=excluded.mtime_ns,
     head_hash=excluded.head_hash,
     os_hash=CASE WHEN (local_files.dev,local_files.ino,local_files.size_bytes,local_files.mtime_ns)
                     = (excluded.dev,excluded.ino,excluded.size_bytes,excluded.mtime_ns)
                  THEN COALESCE(excluded.os_hash,local_files.os_hash) ELSE excluded.os_hash END,
     duration_secs=CASE WHEN (local_files.size_bytes,local_files.mtime_ns)
                           = (excluded.size_bytes,excluded.mtime_ns)
                        THEN COALESCE(excluded.duration_secs,local_files.duration_secs)
                        ELSE excluded.duration_secs END,
     probed_fp=excluded.probed_fp, media_kind=excluded.media_kind, title=excluded.title,
     year=excluded.year, certification=excluded.certification,
     tmdb_id=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.tmdb_id ELSE excluded.tmdb_id END,
     imdb_id=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.imdb_id ELSE excluded.imdb_id END,
     work_id=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.work_id ELSE excluded.work_id END,
     match_state=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN local_files.match_state ELSE excluded.match_state END,
     local_show_id=CASE WHEN local_files.match_state=2 AND local_files.media_kind=excluded.media_kind THEN NULL ELSE excluded.local_show_id END,
     nfo_locked=excluded.nfo_locked, nfo_title=excluded.nfo_title, nfo_sort_title=excluded.nfo_sort_title,
     nfo_overview=excluded.nfo_overview, nfo_aired=excluded.nfo_aired, nfo_runtime_mins=excluded.nfo_runtime_mins,
     nfo_set_name=excluded.nfo_set_name, poster_path=excluded.poster_path, backdrop_path=excluded.backdrop_path,
     still_path=excluded.still_path, clearlogo_path=excluded.clearlogo_path, nfo_year=excluded.nfo_year,
     nfo_tags_json=excluded.nfo_tags_json, nfo_genres_json=excluded.nfo_genres_json,
     nfo_countries_json=excluded.nfo_countries_json,
     missing_since=NULL, indexed_at=excluded.indexed_at";
const DELETE_FILE_UNITS: &str = "DELETE FROM local_file_units WHERE file_id=?1";
const INSERT_FILE_UNIT: &str = "INSERT INTO local_file_units
    (file_id, season, episode, abs_episode, airs_before_season, airs_before_episode, airs_after_season,
     unit_title, unit_overview, unit_aired, from_nfo, unit_locked, unit_runtime_mins)
    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)";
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
    shows: &LocalShowChanges,
    extras: &LocalExtraChanges,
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
    let mut facts_stmt = crate::releases::scan_facts_upsert(conn);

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
                f.certification.as_deref(),
                f.local_show_id.as_deref(),
                i64::from(f.nfo.locked),
                f.nfo.title.as_deref(),
                f.nfo.sort_title.as_deref(),
                f.nfo.overview.as_deref(),
                f.nfo.aired.as_deref(),
                f.nfo.runtime_mins,
                f.nfo.set_name.as_deref(),
                f.art.poster.as_deref(),
                f.art.backdrop.as_deref(),
                f.art.still.as_deref(),
                f.art.clearlogo.as_deref(),
                f.nfo.year,
                f.head_hash.as_deref(),
                labels_json(&f.nfo.tags),
                labels_json(&f.nfo.genres),
                labels_json(&f.nfo.countries),
                f.duration_secs
            ])
            .await?;
        delete_file_units.execute((f.file_id.as_str(),)).await?;
        for u in &update.units {
            insert_file_unit
                .execute(params![
                    f.file_id.as_str(),
                    u.season,
                    u.episode,
                    u.abs_episode,
                    u.airs_before_season,
                    u.airs_before_episode,
                    u.airs_after_season,
                    u.title.as_deref(),
                    u.overview.as_deref(),
                    u.aired.as_deref(),
                    i64::from(u.from_nfo),
                    i64::from(u.locked),
                    u.runtime_mins
                ])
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
    write_extras(conn, extras, &now).await?;
    write_shows(conn, shows, &now).await?;
    prune_shows(conn).await?;
    let mut changed: BTreeSet<String> = libraries
        .iter()
        .map(|l| &l.library_id)
        .chain(updates.iter().map(|u| &u.file.library_id))
        .chain(extras.updates.iter().map(|u| &u.extra.library_id))
        .cloned()
        .collect();
    // A scan that only loses files may name no library.
    if libraries.is_empty() && !missing.is_empty() {
        let mut rows = conn
            .query(
                "SELECT DISTINCT library_id FROM local_files
                 WHERE file_id IN (SELECT value FROM json_each(?1))",
                (serde_json::to_string(missing)?,),
            )
            .await?;
        while let Some(r) = rows.next().await? {
            changed.insert(r.get(0)?);
        }
    }
    for library_id in &changed {
        link_extras(conn, library_id).await?;
    }
    Ok(())
}

const UPSERT_EXTRA: &str = "INSERT INTO local_extras
    (file_id, uid, library_id, rel_path, dev, ino, size_bytes, mtime_ns, head_hash, os_hash,
     parent_dir, kind, title, duration_secs, still_path, missing_since, indexed_at)
    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,NULL,?16)
    ON CONFLICT(file_id) DO UPDATE SET library_id=excluded.library_id, rel_path=excluded.rel_path,
     dev=excluded.dev, ino=excluded.ino, size_bytes=excluded.size_bytes, mtime_ns=excluded.mtime_ns,
     head_hash=excluded.head_hash,
     os_hash=CASE WHEN (local_extras.dev,local_extras.ino,local_extras.size_bytes,local_extras.mtime_ns)
                     = (excluded.dev,excluded.ino,excluded.size_bytes,excluded.mtime_ns)
                  THEN COALESCE(excluded.os_hash,local_extras.os_hash) ELSE excluded.os_hash END,
     parent_dir=excluded.parent_dir, kind=excluded.kind, title=excluded.title,
     duration_secs=excluded.duration_secs, still_path=excluded.still_path, missing_since=NULL,
     indexed_at=excluded.indexed_at";

async fn write_extras(conn: &Connection, extras: &LocalExtraChanges, now: &str) -> Result<()> {
    for id in &extras.missing {
        conn.prepare_cached(
            "UPDATE local_extras SET missing_since=COALESCE(missing_since,?2) WHERE file_id=?1",
        )
        .await?
        .execute((id.as_str(), now))
        .await?;
    }
    // Two files can swap names in one scan.
    for update in &extras.updates {
        let e = &update.extra;
        conn.prepare_cached(
            "UPDATE local_extras SET rel_path='/' || file_id, missing_since=COALESCE(missing_since,?4)
             WHERE (file_id=?1 AND (library_id!=?2 OR rel_path!=?3))
                OR (library_id=?2 AND rel_path=?3 AND file_id!=?1)",
        )
        .await?
        .execute((
            e.file_id.as_str(),
            e.library_id.as_str(),
            e.rel_path.as_str(),
            now,
        ))
        .await?;
    }
    let mut facts_stmt = crate::releases::scan_facts_upsert(conn);
    for update in &extras.updates {
        let e = &update.extra;
        conn.prepare_cached(UPSERT_EXTRA)
            .await?
            .execute(params![
                e.file_id.as_str(),
                e.uid.as_str(),
                e.library_id.as_str(),
                e.rel_path.as_str(),
                e.revision.dev,
                e.revision.ino,
                e.revision.size_bytes,
                e.revision.mtime_ns,
                e.head_hash.as_deref(),
                e.os_hash.as_deref(),
                e.parent_dir.as_str(),
                e.kind.as_str(),
                e.title.as_str(),
                e.duration_secs,
                e.still_path.as_deref(),
                now
            ])
            .await?;
        if let Some(facts) = &update.facts {
            let _ = write_facts(&mut facts_stmt, facts).await?;
        }
    }
    Ok(())
}

/// What a file is, as far as its extras go: two files of one title agree. A
/// match is no word about a file that has none, whatever that one is called.
#[derive(PartialEq, Eq)]
enum Identity {
    Film(i64),
    Show(i64),
    LocalShow(String),
    Imdb(String),
    Work(i64),
    /// Nobody knows it. Its name, year and rating are all there is to go by.
    Unmatched {
        film: bool,
        title: String,
        year: Option<i64>,
        certification: Option<String>,
    },
}

/// Point every extra of a library at a live file of the title it belongs to.
/// Runs with each change of the inventory, so the parent's rating and matches
/// always are the current ones.
async fn link_extras(conn: &Connection, library_id: &str) -> Result<()> {
    let mut rows = conn
        .prepare_cached(
            "SELECT DISTINCT parent_dir FROM local_extras WHERE library_id=?1 AND missing_since IS NULL",
        )
        .await?
        .query((library_id,))
        .await?;
    let mut folders: Vec<String> = Vec::new();
    while let Some(r) = rows.next().await? {
        folders.push(r.get(0)?);
    }
    drop(rows);
    if folders.is_empty() {
        return Ok(());
    }
    let mut rows = conn
        .query(
            "SELECT rel_path, file_id, media_kind, title, year, certification, tmdb_id, imdb_id,
                    work_id, local_show_id
             FROM local_files WHERE library_id=?1 AND missing_since IS NULL",
            (library_id,),
        )
        .await?;
    let mut files: BTreeMap<String, (String, Identity)> = BTreeMap::new();
    while let Some(r) = rows.next().await? {
        let film = r.get::<String>(2)? == "movie";
        let identity = if let Some(id) = r.get::<Option<i64>>(6)? {
            if film {
                Identity::Film(id)
            } else {
                Identity::Show(id)
            }
        } else if let Some(id) = r.get::<Option<String>>(9)? {
            Identity::LocalShow(id)
        } else if let Some(id) = r.get::<Option<String>>(7)? {
            Identity::Imdb(id)
        } else if let Some(id) = r.get::<Option<i64>>(8)? {
            Identity::Work(id)
        } else {
            Identity::Unmatched {
                film,
                title: r.get::<String>(3)?.to_lowercase(),
                year: r.get(4)?,
                certification: r.get(5)?,
            }
        };
        files.insert(r.get(0)?, (r.get(1)?, identity));
    }
    drop(rows);
    for folder in folders {
        // '0' is the character after '/'.
        let mut inside = files
            .range(format!("{folder}/")..format!("{folder}0"))
            .map(|(_, file)| file);
        // One file that may be of another film could be the one these are from,
        // and lend them a rating that is not theirs.
        let parent = inside
            .next()
            .filter(|(_, identity)| inside.all(|(_, other)| other == identity))
            .map(|(file_id, _)| file_id.as_str());
        conn.prepare_cached(
            "UPDATE local_extras SET parent_file_id=?3
             WHERE library_id=?1 AND parent_dir=?2 AND parent_file_id IS NOT ?3",
        )
        .await?
        .execute((library_id, folder.as_str(), parent))
        .await?;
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
                ..LocalFile::default()
            },
            units: vec![LocalUnit {
                season: 1,
                episode: n,
                ..LocalUnit::default()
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

    const SHOW: &str = "lshow_00000000000000aa";

    fn show(id: &str, rel_dir: &str) -> LocalShow {
        LocalShow {
            show_id: id.into(),
            library_id: "lib".into(),
            rel_dir: rel_dir.into(),
            media_kind: "series".into(),
            title: "Reels".into(),
            sort_title: None,
            year: Some(1930),
            overview: None,
            premiered: None,
            certification: Some("TV-G".into()),
            tmdb_id: None,
            imdb_id: None,
            nfo_locked: false,
            poster_path: Some(format!("/api/v1/artwork/poster/{}.webp", "b".repeat(64))),
            backdrop_path: None,
            clearlogo_path: None,
            palette_json: None,
            nfo_fp: 1,
            tags: vec![],
            genres: vec![],
            countries: vec![],
        }
    }

    fn episode(n: i64, show_id: &str) -> LocalFileUpdate {
        let mut update = file(n, "Reels", &[]);
        update.file.tmdb_id = None;
        update.file.local_show_id = Some(show_id.into());
        update.units[0].airs_before_season = Some(2);
        update
    }

    async fn scan(db: &VelvetDb, files: &[LocalFileUpdate], upserts: Vec<LocalShow>) {
        let shows = LocalShowChanges {
            upserts,
            removed: vec![],
        };
        db.publish_local_scan(
            &[library()],
            files,
            &[],
            &shows,
            &LocalExtraChanges::default(),
        )
        .await
        .unwrap();
    }

    #[test]
    fn local_show_ids_have_one_spelling() {
        assert!(valid_local_show_id(SHOW));
        for bad in [
            "lshow_",
            "lshow_00000000000000AA",
            "lshow_00000000000000a",
            "lshow_00000000000000aaa",
            "lshow_00000000000000ag",
            "LSHOW_00000000000000aa",
        ] {
            assert!(!valid_local_show_id(bad), "{bad}");
        }
        for media in [
            "series:lshow_00000000000000aa",
            "anime:lshow_00000000000000aa",
        ] {
            assert_eq!(parse_local_show_id(media), Some(SHOW), "{media}");
        }
        for media in [
            SHOW,
            "movie:lshow_00000000000000aa",
            "series:lshow_00000000000000aa:1:2",
            "series:5",
        ] {
            assert_eq!(parse_local_show_id(media), None, "{media}");
        }
    }

    #[tokio::test]
    async fn a_local_show_lives_as_long_as_its_files() {
        let (db, _dir) = test_db("local-shows").await;
        let files = [episode(1, SHOW), episode(2, SHOW)];
        scan(&db, &files, vec![show(SHOW, "Show")]).await;
        let id = format!("series:{SHOW}");
        let gone = async || {
            assert!(db.local_shows().await.unwrap().is_empty());
            assert!(db.local_show_view(SHOW).is_none());
            assert!(db.get_catalog_item(&id).await.unwrap().is_none());
        };

        let view = db.local_show_view(SHOW).unwrap();
        assert_eq!(view.episodes.len(), 2);
        let card = db.get_catalog_item(&id).await.unwrap().unwrap();
        assert_eq!((card.title.as_str(), card.year), ("Reels", Some(1930)));
        let poster = view.show.poster_path.clone().unwrap();
        assert!(db.active_artwork_paths().await.unwrap().contains(&poster));
        let unit = db.local_units("f001").await.unwrap().remove(0);
        assert_eq!(unit.airs_before_season, Some(2));

        // What the parental check sees: the folder's rating, and only live files.
        let evidence = db.resolve_title_parental_evidence(&id, None).await.unwrap();
        assert_eq!(evidence.local_libraries, ["lib"]);
        assert_eq!(evidence.certification.as_deref(), Some("TV-G"));
        let none = db
            .resolve_title_parental_evidence(&format!("{id}:1:9"), None)
            .await
            .unwrap();
        assert!(none.local_libraries.is_empty());

        // Files that vanish, an emptied library and a deleted one.
        scan(&db, &files, vec![show(SHOW, "Show")]).await;
        db.apply_local_scan(&[library()], &[], &["f001".into()])
            .await
            .unwrap();
        assert_eq!(db.local_show_view(SHOW).unwrap().episodes.len(), 1);
        db.apply_local_scan(&[library()], &[], &["f002".into()])
            .await
            .unwrap();
        gone().await;
        assert!(!db.active_artwork_paths().await.unwrap().contains(&poster));
        scan(&db, &files, vec![show(SHOW, "Show")]).await;
        db.local_library_delete("lib").await.unwrap();
        gone().await;

        scan(&db, &files, vec![show(SHOW, "Show")]).await;
        // A file matched by hand leaves the show. The last one takes it along.
        for n in ["f001", "f002"] {
            assert!(db.local_show_view(SHOW).is_some());
            db.local_set_match(n, Some(7), None, None, 2).await.unwrap();
            let file = db.local_file(n).await.unwrap().unwrap();
            assert_eq!((file.tmdb_id, file.local_show_id), (Some(7), None));
        }
        gone().await;
        // Another scan of the same files respects the choice.
        scan(&db, &files, vec![show(SHOW, "Show")]).await;
        gone().await;
    }

    #[tokio::test]
    async fn two_shows_can_trade_folders_in_one_scan() {
        let (db, dir) = test_db("local-shows-swap").await;
        let other = "lshow_00000000000000bb";
        let files = [episode(1, SHOW), episode(2, other)];
        scan(&db, &files, vec![show(SHOW, "A"), show(other, "B")]).await;
        scan(&db, &[], vec![show(SHOW, "B"), show(other, "A")]).await;
        let dirs = async |db: &VelvetDb| {
            let mut dirs: Vec<_> = db
                .local_shows()
                .await
                .unwrap()
                .into_iter()
                .map(|s| (s.show_id, s.rel_dir))
                .collect();
            dirs.sort();
            dirs
        };
        let swapped = [
            (SHOW.to_owned(), "B".to_owned()),
            (other.to_owned(), "A".to_owned()),
        ];
        assert_eq!(dirs(&db).await, swapped);

        // An offline library hides its shows without forgetting them.
        let mut offline = library();
        offline.status = "offline".into();
        db.apply_local_scan(&[offline], &[], &[]).await.unwrap();
        assert!(db.local_show_view(SHOW).is_none());
        assert_eq!(dirs(&db).await, swapped);
        db.apply_local_scan(&[library()], &[], &[]).await.unwrap();
        assert!(db.local_show_view(SHOW).is_some());

        // They are in memory again after a restart.
        drop(db);
        let db = VelvetDb::open(dir.0.join("velvet.db")).await.unwrap();
        assert_eq!(db.local_show_views().len(), 2);
    }

    /// The local tables as schema 0x560C had them.
    const OLD_TABLES: &str = "
        DROP TABLE local_shows;
        DROP TABLE local_file_units;
        DROP TABLE local_sidecars;
        DROP TABLE local_files;
        CREATE TABLE local_files (
            file_id TEXT PRIMARY KEY, uid TEXT NOT NULL UNIQUE, library_id TEXT NOT NULL,
            rel_path TEXT NOT NULL, dev INTEGER NOT NULL, ino INTEGER NOT NULL,
            size_bytes INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, os_hash TEXT,
            probed_fp INTEGER NOT NULL, media_kind TEXT NOT NULL, title TEXT NOT NULL,
            year INTEGER, tmdb_id INTEGER, imdb_id TEXT, work_id INTEGER,
            match_state INTEGER NOT NULL, missing_since TEXT, indexed_at TEXT NOT NULL,
            certification TEXT,
            UNIQUE(library_id, rel_path)
        );
        CREATE TABLE local_file_units (
            file_id TEXT NOT NULL REFERENCES local_files(file_id),
            season INTEGER NOT NULL, episode INTEGER NOT NULL, abs_episode INTEGER,
            PRIMARY KEY(file_id, season, episode)
        );
        INSERT INTO local_libraries (library_id, root_path, kind, status)
            VALUES ('lib', '/media', 'series', 'online');
        INSERT INTO local_files VALUES ('f001', 'loc:001', 'lib', 'Show/S01E01.mkv', 1, 11,
            1048576, 7, 'hash', 1, 'series', 'Show', 1999, 5, 'tt5', NULL, 2, NULL,
            '2026-01-01T00:00:00Z', 'TV-PG');
        INSERT INTO local_file_units VALUES ('f001', 1, 1, 12);";

    #[tokio::test]
    async fn head_hash_upgrade_preserves_movie_hash() {
        let (db, dir) = test_db("local-head-hash").await;
        let path = dir.0.join("velvet.db");
        let mut old = file(1, "Movie", &[]);
        db.apply_local_scan(&[library()], std::slice::from_ref(&old), &[])
            .await
            .unwrap();
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute_batch("ALTER TABLE local_files DROP COLUMN head_hash")
                .await
                .unwrap();
            conn.execute(format!("PRAGMA user_version = {}", 0x560D_i64 << 16), ())
                .await
                .unwrap();
        }
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        let migrated = db.local_file(&old.file.file_id).await.unwrap().unwrap();
        assert_eq!(migrated.head_hash, None);
        assert_eq!(migrated.os_hash, old.file.os_hash);
        assert!(dir.0.join("velvet.db.pre-560d").exists());
        old.file.head_hash = Some("a".repeat(64));
        db.apply_local_scan(&[], std::slice::from_ref(&old), &[])
            .await
            .unwrap();
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        let saved = db.local_file(&old.file.file_id).await.unwrap().unwrap();
        assert_eq!(saved.head_hash, old.file.head_hash);
        assert_eq!(saved.os_hash, old.file.os_hash);
        let conn = db.lock_write_conn().await.unwrap();
        let stamp = crate::read_integer_pragma(&conn, "PRAGMA user_version")
            .await
            .unwrap();
        assert_eq!(stamp >> 16, crate::SCHEMA_EPOCH);
    }

    #[tokio::test]
    async fn the_previous_schema_gains_labels_that_the_next_scan_fills_in() {
        let (db, dir) = test_db("local-labels-upgrade").await;
        let path = dir.0.join("velvet.db");
        let mut old = episode(1, SHOW);
        old.file.nfo.title = Some("Pilot".into());
        old.file.certification = Some("TV-PG".into());
        scan(&db, std::slice::from_ref(&old), vec![show(SHOW, "Show")]).await;
        {
            // The local tables as schema 0x560F had them.
            let conn = db.lock_write_conn().await.unwrap();
            for table in ["local_files", "local_shows"] {
                for column in ["nfo_tags_json", "nfo_genres_json", "nfo_countries_json"] {
                    conn.execute(format!("ALTER TABLE {table} DROP COLUMN {column}"), ())
                        .await
                        .unwrap();
                }
            }
            let cookie = crate::read_integer_pragma(&conn, "PRAGMA schema_version")
                .await
                .unwrap();
            let stamp = (0x560F_i64 << 16) | (cookie & 0xFFFF);
            conn.execute(format!("PRAGMA user_version = {stamp}"), ())
                .await
                .unwrap();
        }
        drop(db);

        let db = VelvetDb::open(&path).await.unwrap();
        assert!(dir.0.join("velvet.db.pre-560f").exists());
        {
            let conn = db.lock_conn().await.unwrap();
            let stamp = crate::read_integer_pragma(&conn, "PRAGMA user_version")
                .await
                .unwrap();
            assert_eq!(stamp >> 16, crate::SCHEMA_EPOCH);
        }
        let migrated = db.local_file("f001").await.unwrap().unwrap();
        assert_eq!(migrated.nfo, old.file.nfo);
        assert_eq!(migrated.certification, old.file.certification);
        assert_eq!(db.local_shows().await.unwrap(), [show(SHOW, "Show")]);

        let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        old.file.nfo.tags = words(&["Movie Night", "\"4K\""]);
        old.file.nfo.genres = words(&["Comédie"]);
        old.file.nfo.countries = words(&["France"]);
        let mut labelled = show(SHOW, "Show");
        labelled.tags.clone_from(&old.file.nfo.tags);
        labelled.genres.clone_from(&old.file.nfo.genres);
        labelled.countries.clone_from(&old.file.nfo.countries);
        scan(&db, std::slice::from_ref(&old), vec![labelled.clone()]).await;
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        let rows = db.local_browse_rows().await.unwrap();
        assert_eq!(rows[0].file.nfo, old.file.nfo);
        assert_eq!(db.local_shows().await.unwrap(), [labelled.clone()]);
        // The episodes a show is joined with still sit behind its own columns.
        let view = db.local_show_view(SHOW).unwrap();
        assert_eq!(view.show, labelled);
        assert_eq!((view.episodes[0].season, view.episodes[0].episode), (1, 1));
        assert!(view.show.media_item().genres.is_empty());

        // Taking the labels out of the file takes them off the row.
        scan(&db, &[episode(1, SHOW)], vec![show(SHOW, "Show")]).await;
        let file = db.local_file("f001").await.unwrap().unwrap();
        assert_eq!(file.nfo, LocalNfo::default());
        assert_eq!(db.local_shows().await.unwrap(), [show(SHOW, "Show")]);
    }

    #[test]
    fn labels_differ_by_more_than_case() {
        let mut labels = Vec::new();
        for label in ["Été", "été", "", "ÉTÉ", "ete", "Ete"] {
            push_label(&mut labels, label);
        }
        assert_eq!(labels, ["Été", "ete"]);
    }

    #[tokio::test]
    async fn the_previous_schema_gains_local_shows_and_loses_nothing() {
        let (db, dir) = test_db("local-shows-upgrade").await;
        let path = dir.0.join("velvet.db");
        // 0x560C is the schema that brought the Speech-Clock verdicts.
        let (heard, now) = ("a".repeat(64), 1_800_000_000);
        let verdict = crate::speech::SpeechVerdict::Timed {
            ratio: 1.0,
            offset_ms: -1_240.0,
        };
        db.put_speech_verdict(&heard, verdict, now).await.unwrap();
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute_batch(OLD_TABLES).await.unwrap();
            conn.execute(format!("PRAGMA user_version = {}", 0x560C_i64 << 16), ())
                .await
                .unwrap();
        }
        drop(db);
        for _ in 0..2 {
            let db = VelvetDb::open(&path).await.unwrap();
            let file = db.local_file("f001").await.unwrap().unwrap();
            assert_eq!((file.tmdb_id, file.match_state), (Some(5), 2));
            assert_eq!(file.certification.as_deref(), Some("TV-PG"));
            assert_eq!(
                (file.local_show_id, file.nfo, file.art),
                (None, LocalNfo::default(), LocalArt::default())
            );
            let unit = LocalUnit {
                season: 1,
                episode: 1,
                abs_episode: Some(12),
                ..Default::default()
            };
            assert_eq!(db.local_units("f001").await.unwrap(), [unit]);
            assert!(db.local_shows().await.unwrap().is_empty());
            let kept = db.speech_verdict(&heard, now).await.unwrap();
            assert_eq!(kept, Some(verdict));
            let conn = db.lock_conn().await.unwrap();
            let stamp = crate::read_integer_pragma(&conn, "PRAGMA user_version")
                .await
                .unwrap();
            assert_eq!(stamp >> 16, crate::SCHEMA_EPOCH);
        }
        // The copy to go back to is the old schema.
        let backup = rusqlite::Connection::open(dir.0.join("velvet.db.pre-560c")).unwrap();
        let columns: i64 = backup
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('local_files')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(columns, 20);
        let verdicts: i64 = backup
            .query_row("SELECT COUNT(*) FROM speech_verdicts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(verdicts, 1);

        // The new tables work.
        let db = VelvetDb::open(&path).await.unwrap();
        scan(&db, &[episode(2, SHOW)], vec![show(SHOW, "Show")]).await;
        assert!(db.local_show_view(SHOW).is_some());

        // A build that is one schema behind refuses the file and leaves it alone.
        let newer = (crate::SCHEMA_EPOCH + 1) << 16;
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute(format!("PRAGMA user_version = {newer}"), ())
                .await
                .unwrap();
        }
        drop(db);
        let refused = VelvetDb::open(&path).await.err().expect("a newer schema");
        assert!(refused.to_string().contains("newer than this Velvet build"));
        let raw = rusqlite::Connection::open(&path).unwrap();
        let stamp: i64 = raw
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(stamp, newer);
        assert!(
            !dir.0
                .join(format!("velvet.db.pre-{:04x}", newer >> 16))
                .exists()
        );
    }

    #[tokio::test]
    async fn unusable_artwork_is_forgotten_everywhere() {
        let (db, _dir) = test_db("local-shows-art").await;
        scan(&db, &[episode(1, SHOW)], vec![show(SHOW, "Show")]).await;
        let id = format!("series:{SHOW}");
        let poster = db.local_show_view(SHOW).unwrap().show.poster_path.clone();
        let palette = serde_json::to_string(&velvet_proto::AdaptivePalette {
            focus_rgb: [1, 2, 3],
            ..Default::default()
        })
        .unwrap();
        db.settle_local_artwork(&[], &[(SHOW.into(), palette)])
            .await
            .unwrap();
        let card = db.get_catalog_item(&id).await.unwrap().unwrap();
        assert_eq!(card.palette.focus_rgb, [1, 2, 3]);
        assert_eq!(card.poster_path, poster);
        db.settle_local_artwork(&[poster.unwrap()], &[])
            .await
            .unwrap();
        assert_eq!(db.local_show_view(SHOW).unwrap().show.poster_path, None);
        let card = db.get_catalog_item(&id).await.unwrap().unwrap();
        assert_eq!(card.poster_path, None);
        assert_eq!(card.palette.focus_rgb, [1, 2, 3]);
    }
    #[tokio::test]
    async fn what_a_scan_publishes_is_in_memory_before_the_next_write() {
        let (db, _dir) = test_db("local-publish-order").await;
        let gate = db.write_gate.clone();
        let held = db
            .bulk_write_tx_then("test", async |_| Ok(()), |()| gate.try_lock().is_err())
            .await
            .unwrap();
        assert!(held, "the writer gate is still held");
        // Scans and single edits race. Memory ends up as the database does.
        let files = [episode(1, SHOW), episode(2, SHOW)];
        for _ in 0..20 {
            scan(&db, &files, vec![show(SHOW, "Show")]).await;
            let gone = [String::from("f002")];
            let libraries = [library()];
            let (a, b) = tokio::join!(
                db.local_set_match("f001", None, None, None, 0),
                db.apply_local_scan(&libraries, &[], &gone),
            );
            a.unwrap();
            b.unwrap();
            assert!(db.local_shows().await.unwrap().is_empty());
            assert!(db.local_show_view(SHOW).is_none());
        }
        assert!(
            !db.cache
                .publishing
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    #[tokio::test]
    async fn an_episode_file_answers_only_while_it_is_live_and_holds_the_episode() {
        let (db, _dir) = test_db("local-episode-file").await;
        scan(&db, &[episode(1, SHOW)], vec![show(SHOW, "Show")]).await;
        let at = async |season, episode| {
            let file = db
                .local_episode_file("f001", season, episode)
                .await
                .unwrap();
            file.map(|f| f.local_show_id)
        };
        assert_eq!(at(1, 1).await, Some(Some(SHOW.to_owned())));
        assert_eq!(at(1, 2).await, None);
        db.apply_local_scan(&[library()], &[], &["f001".into()])
            .await
            .unwrap();
        assert_eq!(at(1, 1).await, None);
    }

    fn film(n: i64, path: &str, tmdb: Option<i64>, rating: Option<&str>) -> LocalFileUpdate {
        let mut update = file(n, path, &[]);
        update.file.rel_path = path.into();
        update.file.media_kind = "movie".into();
        update.file.tmdb_id = tmdb;
        update.file.match_state = i64::from(tmdb.is_some());
        update.file.certification = rating.map(Into::into);
        update.units.clear();
        update
    }

    fn extra(n: i64, path: &str, parent_dir: &str) -> LocalExtraUpdate {
        LocalExtraUpdate {
            extra: LocalExtra {
                file_id: format!("x{n:03}"),
                uid: format!("loc:x{n:03}"),
                library_id: "lib".into(),
                rel_path: path.into(),
                revision: FileRevision {
                    dev: 1,
                    ino: n + 900,
                    size_bytes: 1 << 20,
                    mtime_ns: 7,
                },
                head_hash: None,
                os_hash: Some(format!("{n:016}")),
                parent_dir: parent_dir.into(),
                parent_file_id: None,
                kind: "extra".into(),
                title: format!("Extra {n}"),
                duration_secs: Some(90),
                still_path: None,
                missing_since: None,
            },
            facts: None,
        }
    }

    async fn scan_extras(
        db: &VelvetDb,
        files: &[LocalFileUpdate],
        gone: &[&str],
        extras: Vec<LocalExtraUpdate>,
        extras_gone: &[&str],
    ) {
        let owned = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        db.publish_local_scan(
            &[library()],
            files,
            &owned(gone),
            &LocalShowChanges::default(),
            &LocalExtraChanges {
                updates: extras,
                missing: owned(extras_gone),
            },
        )
        .await
        .unwrap();
    }

    fn movie_key(tmdb: i64) -> LocalTitleKey<'static> {
        LocalTitleKey {
            movie: true,
            tmdb_id: Some(tmdb),
            ..Default::default()
        }
    }

    async fn extras_of(db: &VelvetDb, key: LocalTitleKey<'_>) -> Vec<String> {
        db.local_title_extras(key)
            .await
            .unwrap()
            .into_iter()
            .map(|extra| extra.file_id)
            .collect()
    }

    #[tokio::test]
    async fn extras_belong_to_the_one_title_of_their_folder() {
        let (db, _dir) = test_db("extras-parent").await;
        scan_extras(
            &db,
            &[
                film(1, "Dune/Dune.mkv", Some(5), None),
                film(2, "Dune/Dune 4K.mkv", Some(5), None),
                film(3, "Duneland/Duneland.mkv", Some(6), None),
            ],
            &[],
            vec![extra(1, "Dune/Extras/a.mkv", "Dune")],
            &[],
        )
        .await;
        assert_eq!(extras_of(&db, movie_key(5)).await, ["x001"]);
        // The same number is another title for a show, and a folder whose name
        // only starts alike is another folder.
        let show = LocalTitleKey {
            movie: false,
            ..movie_key(5)
        };
        assert!(extras_of(&db, show).await.is_empty());
        assert!(extras_of(&db, movie_key(6)).await.is_empty());
        let by_file = LocalTitleKey {
            file_id: Some("f002"),
            ..Default::default()
        };
        assert_eq!(extras_of(&db, by_file).await, ["x001"]);

        // Correcting one of the two files leaves a folder of two films: whose
        // extra this is can't be known any more.
        db.local_set_match("f002", Some(9), None, None, 2)
            .await
            .unwrap();
        assert!(extras_of(&db, movie_key(5)).await.is_empty());
        assert!(extras_of(&db, movie_key(9)).await.is_empty());
        db.local_set_match("f002", Some(5), None, None, 2)
            .await
            .unwrap();
        assert_eq!(extras_of(&db, movie_key(5)).await, ["x001"]);

        // It follows the live files, and ends with the last of them.
        scan_extras(&db, &[], &["f001"], vec![], &[]).await;
        assert_eq!(extras_of(&db, movie_key(5)).await, ["x001"]);
        scan_extras(&db, &[], &["f002"], vec![], &[]).await;
        assert!(extras_of(&db, movie_key(5)).await.is_empty());
        assert_eq!(
            db.local_extra_inventory(None).await.unwrap()[0].parent_file_id,
            None
        );
    }

    /// An extra plays like any file, but no list of files has it.
    #[tokio::test]
    async fn an_extra_plays_by_its_own_id_and_is_in_no_inventory() {
        let (db, _dir) = test_db("extras-play").await;
        scan_extras(
            &db,
            &[film(1, "Dune/Dune.mkv", Some(5), None)],
            &[],
            vec![extra(1, "Dune/Extras/a.mkv", "Dune")],
            &[],
        )
        .await;
        let file = db.local_file("x001").await.unwrap().unwrap();
        assert_eq!(file.media_kind, VIDEO_KIND);
        assert_eq!(file.rel_path, "Dune/Extras/a.mkv");
        assert_eq!(file.duration_secs, Some(90));
        let by_uid = db.local_file_by_uid("loc:x001").await.unwrap().unwrap();
        assert_eq!(by_uid.file_id, "x001");
        assert_eq!(db.local_inventory().await.unwrap().len(), 1);
        assert!(db.local_unmatched("", 9, None).await.unwrap().is_empty());
        // A match is for titles.
        let matched = db.local_set_match("x001", Some(5), None, None, 2).await;
        assert!(matched.unwrap().is_none());

        let facts = ReleaseFactsRow {
            info_hash: file.uid.clone(),
            file_idx: 0,
            container: "matroska".into(),
            duration_ms: Some(95_000),
            vcodec: None,
            width: None,
            height: None,
            bit_depth: None,
            fps_num: None,
            fps_den: None,
            hdr: None,
            dv_profile: None,
            dv_bl_compat: None,
            dv_has_el: false,
            has_cues: -1,
            has_font_attachments: false,
            attachment_bytes: 0,
            has_ordered_chapters: false,
            os_file_hash: Some("00000000000000ff".into()),
            size_bytes: None,
            audio_tracks_json: "[]".into(),
            sub_tracks_json: "[]".into(),
            evidence: 0,
            probed_at: chrono::Utc::now(),
        };
        assert!(db.store_local_probe(&file, &facts).await.unwrap());
        let status = db.local_probe_status(&file).await.unwrap().unwrap();
        assert_eq!(status.os_hash.as_deref(), Some("00000000000000ff"));
        // A scan only reads the start of a file, which may not say how long it is.
        let played = db.local_file("x001").await.unwrap().unwrap();
        assert_eq!(played.duration_secs, Some(95));
        // A probe of an earlier revision says nothing about this one.
        let mut stale = file.clone();
        stale.revision.mtime_ns += 1;
        assert!(!db.store_local_probe(&stale, &facts).await.unwrap());
        assert!(db.local_probe_status(&stale).await.unwrap().is_none());

        scan_extras(&db, &[], &[], vec![], &["x001"]).await;
        assert!(db.local_file("x001").await.unwrap().is_none());
        assert!(extras_of(&db, movie_key(5)).await.is_empty());
        // Found again, it is the same extra. Two can also swap names.
        scan_extras(
            &db,
            &[],
            &[],
            vec![
                extra(1, "Dune/Extras/b.mkv", "Dune"),
                extra(2, "Dune/Extras/a.mkv", "Dune"),
            ],
            &[],
        )
        .await;
        scan_extras(
            &db,
            &[],
            &[],
            vec![
                extra(1, "Dune/Extras/a.mkv", "Dune"),
                extra(2, "Dune/Extras/b.mkv", "Dune"),
            ],
            &[],
        )
        .await;
        assert_eq!(extras_of(&db, movie_key(5)).await, ["x001", "x002"]);
        let first = db.local_file("x001").await.unwrap().unwrap();
        assert_eq!(first.rel_path, "Dune/Extras/a.mkv");

        db.local_library_delete("lib").await.unwrap();
        assert!(db.local_file("x001").await.unwrap().is_none());
        for extra in db.local_extra_inventory(None).await.unwrap() {
            assert!(extra.missing_since.is_some() && extra.parent_file_id.is_none());
            assert_eq!(extra.rel_path, format!("/{}", extra.file_id));
        }
    }

    #[tokio::test]
    async fn an_extra_is_rated_like_its_title() {
        let (db, _dir) = test_db("extras-parental").await;
        scan_extras(
            &db,
            &[
                film(1, "Dune/Dune.mkv", Some(5), Some("R")),
                film(2, "Mixed/One.mkv", Some(6), Some("G")),
                film(3, "Mixed/Two.mkv", Some(7), Some("R")),
            ],
            &[],
            vec![
                extra(1, "Dune/Extras/a.mkv", "Dune"),
                extra(2, "Mixed/Extras/b.mkv", "Mixed"),
            ],
            &[],
        )
        .await;
        let evidence = db
            .resolve_titles_parental_evidence_batch(&[("local:x001", None), ("local:x002", None)])
            .await
            .unwrap();
        assert_eq!(evidence[0].certification.as_deref(), Some("R"));
        assert_eq!(evidence[0].local_libraries, ["lib"]);
        // Nobody knows which film this is from, so nothing vouches for it. A
        // viewer who may watch unrated titles must not get it for that.
        assert_eq!(evidence[1], crate::TitleParentalEvidence::default());
        assert!(db.local_file("x002").await.unwrap().is_none());
    }

    /// The unmatched file can be the R-rated film the extra is from.
    #[tokio::test]
    async fn a_matched_film_lends_its_rating_to_no_extra_of_a_shared_folder() {
        let (db, _dir) = test_db("extras-shared").await;
        let parents = async || {
            let mut extras = db.local_extra_inventory(None).await.unwrap();
            extras.sort_by(|a, b| a.file_id.cmp(&b.file_id));
            let parents: Vec<_> = extras.into_iter().map(|e| e.parent_file_id).collect();
            parents
        };
        scan_extras(
            &db,
            &[
                film(1, "Mixed/Bambi.mkv", Some(6), Some("G")),
                film(2, "Mixed/Saw.mkv", None, Some("R")),
                // Both are called the same. Only one is rated.
                film(3, "Twins/Heat.mkv", None, None),
                film(4, "Twins/Cut/Heat.mkv", None, Some("R")),
            ],
            &[],
            vec![
                extra(1, "Mixed/Extras/a.mkv", "Mixed"),
                extra(2, "Twins/Extras/b.mkv", "Twins"),
            ],
            &[],
        )
        .await;
        assert_eq!(parents().await, [None, None]);
        assert!(extras_of(&db, movie_key(6)).await.is_empty());
        for (id, uid) in [("x001", "loc:x001"), ("x002", "loc:x002")] {
            assert!(db.local_file(id).await.unwrap().is_none(), "{id}");
            assert!(db.local_file_by_uid(uid).await.unwrap().is_none(), "{id}");
        }

        // With the other film gone it can only be from this one.
        scan_extras(&db, &[], &["f002"], vec![], &[]).await;
        assert_eq!(parents().await, [Some("f001".into()), None]);
        let pinned = db.local_file("x001").await.unwrap().unwrap();
        assert!(db.local_probe_status(&pinned).await.unwrap().is_some());

        // What is already playing ends with its title, before any scan links anew.
        db.lock_write_conn()
            .await
            .unwrap()
            .execute(
                "UPDATE local_files SET missing_since='2026' WHERE file_id='f001'",
                (),
            )
            .await
            .unwrap();
        assert!(db.local_probe_status(&pinned).await.unwrap().is_none());
        assert!(db.local_file("x001").await.unwrap().is_none());
    }

    /// Not every scan names the libraries it changes.
    #[tokio::test]
    async fn extras_are_linked_by_scans_of_extras_or_lost_files_alone() {
        let (db, _dir) = test_db("extras-alone").await;
        db.apply_local_scan(
            &[library()],
            &[
                film(1, "Dune/Dune.mkv", Some(5), None),
                film(2, "Dune/Other.mkv", Some(6), None),
            ],
            &[],
        )
        .await
        .unwrap();
        let publish = async |gone: &[String], updates: Vec<LocalExtraUpdate>| {
            let extras = LocalExtraChanges {
                updates,
                missing: vec![],
            };
            db.publish_local_scan(&[], &[], gone, &LocalShowChanges::default(), &extras)
                .await
                .unwrap();
        };
        publish(&[], vec![extra(1, "Dune/Extras/a.mkv", "Dune")]).await;
        assert!(extras_of(&db, movie_key(5)).await.is_empty());
        publish(&["f002".into()], vec![]).await;
        assert_eq!(extras_of(&db, movie_key(5)).await, ["x001"]);
        publish(&[], vec![extra(2, "Dune/Extras/b.mkv", "Dune")]).await;
        assert_eq!(extras_of(&db, movie_key(5)).await, ["x001", "x002"]);
    }

    /// A featurette is watched from its film. It is no film of the viewer's.
    #[tokio::test]
    async fn extras_keep_their_progress_and_stay_out_of_continue_watching_and_history() {
        use velvet_proto::{MediaItem, MediaKind, WatchProgress};
        let (db, _dir) = test_db("extras-progress").await;
        scan_extras(
            &db,
            &[
                film(1, "Dune/Dune.mkv", Some(5), None),
                film(2, "Clip.mkv", None, None),
            ],
            &[],
            vec![extra(1, "Dune/Extras/a.mkv", "Dune")],
            &[],
        )
        .await;
        for (media_id, percent) in [
            ("local:x001", 40.0),
            ("local:f002", 30.0),
            ("movie:5", 20.0),
        ] {
            db.upsert_watch_progress(&WatchProgress {
                media_id: media_id.into(),
                kind: MediaKind::Movie,
                title: media_id.into(),
                season: None,
                episode: None,
                position_secs: f64::from(percent) * 60.0,
                duration_secs: Some(6000.0),
                percent,
                watched: false,
                last_played: chrono::Utc::now(),
            })
            .await
            .unwrap();
        }
        let check = async || {
            let ids = |items: Vec<MediaItem>| {
                let mut ids: Vec<String> = items
                    .into_iter()
                    .map(|item| item.progress.map_or(item.id, |row| row.media_id))
                    .collect();
                ids.sort();
                ids
            };
            let titles = ["local:f002", "movie:5"];
            let home = db.build_home_snapshot("test").await.unwrap();
            let rail = home.rails.into_iter().find(|r| r.id == "continue-movies");
            assert_eq!(ids(rail.unwrap().items), titles);
            let (page, more) = db.history_items("movies", 1, 2).await.unwrap();
            assert_eq!(ids(page), titles);
            assert!(!more);
            let mixed = db
                .history_items_by_batch("mixed", 1, 9, async |batch| Ok(batch))
                .await
                .unwrap();
            assert_eq!(ids(mixed.0), titles);
        };
        check().await;
        let titles = [("local:x001", MediaKind::Movie)];
        let rows = db.watch_progress_for_titles(&titles).await.unwrap();
        assert_eq!(rows[0][0].percent, 40.0);
        // One whose file is away for now is no film either.
        scan_extras(&db, &[], &[], vec![], &["x001"]).await;
        check().await;
        // Nor is one whose library moved or is gone. Progress outlives both.
        db.local_library_reset_inventory("lib", "/elsewhere", "movies", "pending")
            .await
            .unwrap();
        check().await;
        db.local_library_delete("lib").await.unwrap();
        check().await;
        let rows = db.watch_progress_for_titles(&titles).await.unwrap();
        assert_eq!(rows[0][0].percent, 40.0);
    }

    /// 0x5610 had neither extras nor the columns folder cards are made of.
    #[tokio::test]
    async fn upgrade_from_0x5610_adds_extras_behind_a_snapshot() {
        let (db, dir) = test_db("extras-upgrade").await;
        let path = dir.0.join("velvet.db");
        scan_extras(
            &db,
            &[film(1, "Dune/Dune.mkv", Some(5), Some("R"))],
            &[],
            vec![],
            &[],
        )
        .await;
        let before = format!("{:?}", db.local_inventory().await.unwrap());
        {
            let conn = db.lock_write_conn().await.unwrap();
            conn.execute_batch(
                "DROP TABLE local_extras;
                 ALTER TABLE local_files DROP COLUMN duration_secs;
                 ALTER TABLE adapter_items DROP COLUMN videos_json;",
            )
            .await
            .unwrap();
            conn.execute(format!("PRAGMA user_version = {}", 0x5610_i64 << 16), ())
                .await
                .unwrap();
        }
        drop(db);
        for _ in 0..2 {
            let db = VelvetDb::open(&path).await.unwrap();
            assert!(dir.0.join("velvet.db.pre-5610").is_file());
            assert_eq!(format!("{:?}", db.local_inventory().await.unwrap()), before);
            assert!(db.adapter_video_files("any").await.unwrap().is_empty());
            scan_extras(
                &db,
                &[],
                &[],
                vec![extra(1, "Dune/Extras/a.mkv", "Dune")],
                &[],
            )
            .await;
            assert_eq!(extras_of(&db, movie_key(5)).await, ["x001"]);
        }
    }

    /// The build before this one must do the same with a database of this one.
    #[tokio::test]
    async fn a_database_of_a_later_epoch_is_refused_untouched() {
        let (db, dir) = test_db("epoch-refusal").await;
        let path = dir.0.join("velvet.db");
        db.kv_set("kept", "yes").await.unwrap();
        db.lock_write_conn()
            .await
            .unwrap()
            .execute(
                format!("PRAGMA user_version = {}", (crate::SCHEMA_EPOCH + 1) << 16),
                (),
            )
            .await
            .unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let error = format!("{:#}", VelvetDb::open(&path).await.err().unwrap());
        assert!(error.contains("is newer than"), "{error}");
        assert!(error.contains("0x5612"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}
