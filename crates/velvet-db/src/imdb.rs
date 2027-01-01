//! Which TMDb title an IMDb id names, answered from local data only.
//!
//! Stremio catalogs mostly list bare `tt…` ids, while Velvet's detail,
//! episode and progress paths are keyed by TMDb id. Every hydrated
//! `catalog_items` row already carries both, so one scan (on first use) plus
//! every later catalog write keeps an in-memory index current. Ids looked up
//! at TMDb are stored in `brain_kv` and join the index after a restart.
//!
//! A title saved or played before its TMDb id was known keeps the rows it has.
//! Lookups go through [`DbCache::title_keys`] instead, which names every key
//! such rows can be stored under, so both ids find the same Saved entry,
//! progress, history and playhead.

use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use tokio::sync::OnceCell;
use velvet_proto::{MediaItem, MediaKind};

use crate::{
    DbCache, PlayheadKey, VelvetDb, canonical_history_key, nullable_text, parse_tmdb_media_id,
    read, title_spellings, write,
};

/// `brain_kv` prefix of looked-up ids: `imdb-tmdb:<movie|show>:<tt…>`.
const KV_PREFIX: &str = "imdb-tmdb:";

/// IMDb numbers movies and shows together, TMDb does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImdbKind {
    Movie,
    Show,
}

impl ImdbKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "show",
        }
    }
}

#[derive(Default)]
pub(crate) struct ImdbIndex {
    scanned: OnceCell<()>,
    /// Off while there is no TMDb key: an IMDb-only title then stays one.
    linked: AtomicBool,
    known: RwLock<Known>,
}

#[derive(Default)]
struct Known {
    tmdb: HashMap<(ImdbKind, String), u64>,
    imdb: HashMap<(ImdbKind, u64), Vec<String>>,
}

impl Known {
    fn insert(&mut self, kind: ImdbKind, imdb: &str, tmdb: u64) {
        if let Some(old) = self.tmdb.insert((kind, imdb.to_owned()), tmdb)
            && let Some(ids) = self.imdb.get_mut(&(kind, old))
        {
            ids.retain(|id| id != imdb);
        }
        self.imdb
            .entry((kind, tmdb))
            .or_default()
            .push(imdb.to_owned());
    }

    /// The TMDb title key of an IMDb-only one. `anime:tt…` shares its key with
    /// shows and may still be a film.
    fn tmdb_key(&self, title_key: &str) -> Option<String> {
        let (prefix, imdb) = title_key.split_once(':')?;
        if !valid_imdb_id(imdb) {
            return None;
        }
        let of = |kind| self.tmdb.get(&(kind, imdb.to_owned()));
        let show = (prefix == "show").then(|| of(ImdbKind::Show)).flatten();
        match (show, prefix) {
            (Some(tmdb), _) => Some(format!("show:{tmdb}")),
            (None, "show" | "movie") => Some(format!("movie:{}", of(ImdbKind::Movie)?)),
            _ => None,
        }
    }
}

impl ImdbIndex {
    fn learn(&self, kind: ImdbKind, imdb: &str, tmdb: u64) {
        // Catalog writes repeat what is known, so look before locking.
        if read(&self.known)
            .tmdb
            .contains_key(&(kind, imdb.to_owned()))
        {
            return;
        }
        let mut known = write(&self.known);
        if !known.tmdb.contains_key(&(kind, imdb.to_owned())) {
            known.insert(kind, imdb, tmdb);
        }
    }

    /// Remember a catalog row that carries both ids. Native (`al:`, `work:`)
    /// rows are skipped: their ids can belong to a whole franchise.
    pub(crate) fn learn_from(&self, item: &MediaItem) {
        if let Some(imdb) = item.ids.imdb.as_deref().filter(|id| valid_imdb_id(id))
            && let Some(tmdb) = parse_tmdb_media_id(&item.id)
        {
            let kind = if item.kind == MediaKind::Movie {
                ImdbKind::Movie
            } else {
                ImdbKind::Show
            };
            self.learn(kind, imdb, tmdb);
        }
    }
}

/// `tt` and digits, nothing else.
pub fn valid_imdb_id(id: &str) -> bool {
    id.strip_prefix("tt").is_some_and(|digits| {
        (1..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// `movie:tt…`, `series:tt…` and the like: nothing but an IMDb id.
pub(crate) fn is_imdb_only(media_id: &str) -> bool {
    media_id
        .split_once(':')
        .is_some_and(|(_, raw)| valid_imdb_id(raw))
}

impl DbCache {
    /// [`canonical_history_key`], by TMDb id where one is known.
    pub(crate) fn title_key(&self, media_id: &str) -> String {
        let key = canonical_history_key(media_id);
        if is_imdb_only(&key)
            && self.imdb.linked.load(Ordering::Relaxed)
            && let Some(tmdb) = read(&self.imdb.known).tmdb_key(&key)
        {
            return tmdb;
        }
        key
    }

    /// Every key rows of this title can be stored under, [`Self::title_key`]
    /// first.
    pub(crate) fn title_keys(&self, media_id: &str) -> Vec<String> {
        let mut keys = vec![self.title_key(media_id)];
        if self.imdb.linked.load(Ordering::Relaxed)
            && let Some(tmdb) = parse_tmdb_media_id(&keys[0])
        {
            let kind = if keys[0].starts_with("movie:") {
                ImdbKind::Movie
            } else {
                ImdbKind::Show
            };
            let known = read(&self.imdb.known);
            for imdb in known.imdb.get(&(kind, tmdb)).into_iter().flatten() {
                for prefix in ["movie", "show"] {
                    let key = format!("{prefix}:{imdb}");
                    if known.tmdb_key(&key).as_ref() == Some(&keys[0]) {
                        keys.push(key);
                    }
                }
            }
        }
        keys
    }

    /// Every media id rows of this title can be stored under.
    pub(crate) fn spellings(&self, media_id: &str) -> Vec<String> {
        self.title_keys(media_id)
            .iter()
            .flat_map(|key| title_spellings(key))
            .collect()
    }

    /// [`Self::spellings`] whose rows a history removal deletes. Stray rows
    /// under a bare `show:` key are only tombstoned.
    pub(crate) fn history_ids(&self, media_id: &str) -> Vec<String> {
        let mut ids = self.spellings(media_id);
        ids.retain(|id| !id.starts_with("show:"));
        ids
    }

    /// [`Self::spellings`] of a title that goes by both ids; empty otherwise.
    pub(crate) fn linked_spellings(&self, media_id: &str) -> Vec<String> {
        if !self.imdb.linked.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let keys = self.title_keys(media_id);
        if keys.len() < 2 {
            return Vec::new();
        }
        keys.iter().flat_map(|key| title_spellings(key)).collect()
    }
}

impl VelvetDb {
    /// Whether titles known by both an IMDb and a TMDb id count as one. The
    /// Brain says so while it has a TMDb key.
    pub fn link_imdb_titles(&self, linked: bool) {
        self.cache.imdb.linked.store(linked, Ordering::Relaxed);
    }

    /// The key [`canonical_history_key`] gives a title, but the same one for
    /// its IMDb and its TMDb id.
    pub fn title_key(&self, media_id: &str) -> String {
        self.cache.title_key(media_id)
    }

    /// [`PlayheadKey::for_media`] under [`Self::title_key`].
    pub fn playhead_key(
        &self,
        viewer_id: &str,
        media_id: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> PlayheadKey {
        self.unit_key(&PlayheadKey::for_media(
            viewer_id, media_id, season, episode,
        ))
    }

    /// `key` under [`Self::title_key`], to compare units that may have been
    /// named before the title's TMDb id was known.
    pub fn unit_key(&self, key: &PlayheadKey) -> PlayheadKey {
        PlayheadKey {
            title_key: self.title_key(&key.title_key),
            ..key.clone()
        }
    }

    /// Fill the index before rows of an IMDb-only title are looked up or
    /// written. Takes the connection, so never call it while holding that.
    pub(crate) async fn know_title(&self, media_id: &str) -> Result<()> {
        if is_imdb_only(media_id) {
            self.load_imdb_index().await?;
        }
        Ok(())
    }

    /// Fill the index at open when IMDb-only titles were saved or played:
    /// their TMDb cards have to find those rows from the start.
    pub(crate) async fn know_stored_titles(&self) -> Result<()> {
        let stored = {
            let conn = self.lock_conn().await?;
            let mut rows = conn
                .query(
                    "SELECT 1 FROM watch_progress WHERE media_id LIKE '%:tt%' \
                     UNION ALL SELECT 1 FROM saved_items WHERE canonical_key LIKE '%:tt%' \
                     UNION ALL SELECT 1 FROM history_tombstones WHERE title_key LIKE '%:tt%' \
                     UNION ALL SELECT 1 FROM history_removals WHERE title_key LIKE '%:tt%' \
                     UNION ALL SELECT 1 FROM playheads WHERE title_key LIKE '%:tt%' LIMIT 1",
                    (),
                )
                .await?;
            rows.next().await?.is_some()
        };
        if stored {
            self.load_imdb_index().await?;
        }
        Ok(())
    }

    pub(crate) async fn load_imdb_index(&self) -> Result<()> {
        self.cache
            .imdb
            .scanned
            .get_or_try_init(|| self.scan_imdb_ids())
            .await?;
        Ok(())
    }

    /// The TMDb id of each `(kind, imdb id)`, where this database knows it.
    pub async fn tmdb_ids_for_imdb(&self, ids: &[(ImdbKind, &str)]) -> Result<Vec<Option<u64>>> {
        self.load_imdb_index().await?;
        let known = read(&self.cache.imdb.known);
        Ok(ids
            .iter()
            .map(|(kind, imdb)| known.tmdb.get(&(*kind, (*imdb).to_owned())).copied())
            .collect())
    }

    /// The TMDb id of an IMDb show, from memory. `None` until the index was
    /// loaded.
    pub fn tmdb_id_for_show(&self, imdb: &str) -> Option<u64> {
        read(&self.cache.imdb.known)
            .tmdb
            .get(&(ImdbKind::Show, imdb.to_owned()))
            .copied()
    }

    /// The IMDb ids a TMDb show is known to go by, from memory. Empty until
    /// the index was loaded.
    pub fn imdb_ids_for_show(&self, tmdb: u64) -> Vec<String> {
        read(&self.cache.imdb.known)
            .imdb
            .get(&(ImdbKind::Show, tmdb))
            .cloned()
            .unwrap_or_default()
    }

    /// Store what a TMDb lookup of `imdb` found.
    pub async fn remember_imdb_title(&self, kind: ImdbKind, imdb: &str, tmdb: u64) -> Result<()> {
        write(&self.cache.imdb.known).insert(kind, imdb, tmdb);
        let key = format!("{KV_PREFIX}{}:{imdb}", kind.as_str());
        self.kv_set(&key, &tmdb.to_string()).await
    }

    async fn scan_imdb_ids(&self) -> Result<()> {
        // Looked-up ids first: TMDb's own answer outranks a cached row.
        for (key, value) in self.kv_scan_prefix(KV_PREFIX).await? {
            let kind = match key[KV_PREFIX.len()..].split_once(':') {
                Some(("movie", imdb)) => (ImdbKind::Movie, imdb),
                Some(("show", imdb)) => (ImdbKind::Show, imdb),
                _ => continue,
            };
            if let Ok(tmdb) = value.parse() {
                self.cache.imdb.learn(kind.0, kind.1, tmdb);
            }
        }
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT id, CASE WHEN json_valid(payload) THEN json_extract(payload, '$.ids.imdb') END \
                 FROM catalog_items WHERE payload LIKE '%\"imdb\":\"tt%'",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let id: String = row.get(0)?;
            if let Some(tmdb) = parse_tmdb_media_id(&id)
                && let Some(imdb) = nullable_text(row.get_value(1)?).filter(|id| valid_imdb_id(id))
            {
                let kind = if id.starts_with("movie:") {
                    ImdbKind::Movie
                } else {
                    ImdbKind::Show
                };
                self.cache.imdb.learn(kind, &imdb, tmdb);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::WatchProgress;

    fn card(id: &str, kind: MediaKind, imdb: Option<&str>) -> MediaItem {
        serde_json::from_value(serde_json::json!({
            "id": id, "ids": {"tmdb": null, "imdb": imdb, "trakt": null},
            "kind": kind, "title": id, "overview": "", "genres": [],
            "palette": velvet_proto::AdaptivePalette::default()
        }))
        .unwrap()
    }

    fn played(id: &str, unit: Option<(u16, u16)>, percent: f32, minute: i64) -> WatchProgress {
        WatchProgress {
            media_id: id.into(),
            kind: if unit.is_some() {
                MediaKind::Series
            } else {
                MediaKind::Movie
            },
            title: id.into(),
            season: unit.map(|u| u.0),
            episode: unit.map(|u| u.1),
            position_secs: f64::from(percent) * 60.0,
            duration_secs: Some(6000.0),
            percent,
            watched: false,
            last_played: chrono::Utc::now() - chrono::Duration::minutes(60 - minute),
        }
    }

    /// Saved and played by IMDb id, then the TMDb id turns up: one title, by
    /// either id, in every direction, and after a restart.
    #[tokio::test]
    async fn rows_of_an_imdb_only_title_are_its_tmdb_titles_too() {
        let path = std::env::temp_dir().join(format!("velvet-imdb-one-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let film = card("movie:603", MediaKind::Movie, Some("tt603"));
        let show = card("series:1399", MediaKind::Series, Some("tt1399"));
        {
            let db = VelvetDb::open(&path).await.unwrap();
            db.link_imdb_titles(true);
            db.set_saved("movie:tt603", MediaKind::Movie, "Matrix", None, true)
                .await
                .unwrap();
            for row in [
                played("movie:tt603", None, 20.0, 1),
                played("series:tt1399", Some((1, 1)), 30.0, 2),
            ] {
                assert_eq!(db.upsert_watch_progress(&row).await.unwrap(), 1);
            }
            assert!(!db.is_saved("movie:603", None));
            db.upsert_catalog_items(&[film.clone(), show])
                .await
                .unwrap();
        }
        // Reopened, nothing has asked for an IMDb id yet.
        let db = VelvetDb::open(&path).await.unwrap();
        assert!(
            !db.is_saved("movie:603", None),
            "without a TMDb key the two stay apart"
        );
        db.link_imdb_titles(true);
        for id in ["movie:603", "movie:tt603"] {
            assert!(db.is_saved(id, None), "{id}");
            assert_eq!(db.title_watch_progress(id).len(), 1, "{id}");
        }
        let mut cards = [film];
        db.attach_latest_progress(&mut cards).await.unwrap();
        assert!(cards[0].saved);
        assert_eq!(cards[0].progress.as_ref().unwrap().percent, 20.0);
        assert_eq!(db.series_watch_progress(1399).await.unwrap().len(), 1);

        // A newer play by the other id wins, and the title is listed once.
        let newer = played("movie:603", None, 40.0, 3);
        db.upsert_watch_progress(&newer).await.unwrap();
        for id in ["movie:603", "movie:tt603"] {
            let latest = db.latest_media_progress(id, MediaKind::Movie).await;
            assert_eq!(latest.unwrap().unwrap().percent, 40.0, "{id}");
        }
        for (items, _) in [
            db.saved_items("all", 1, 10).await.unwrap(),
            db.history_items("movies", 1, 10).await.unwrap(),
        ] {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].id, "movie:603");
            assert_eq!(items[0].progress.as_ref().unwrap().percent, 40.0);
        }
        let (tv, _) = db.history_items("tv", 1, 10).await.unwrap();
        assert_eq!(tv[0].id, "series:1399");
        let watching = db.continue_watching_items().await.unwrap();
        assert_eq!(watching.len(), 2, "{watching:?}");

        // Saving again keeps the one entry; removing it removes it by any id.
        let again = db.set_saved("movie:603", MediaKind::Movie, "Matrix", None, true);
        again.await.unwrap();
        assert_eq!(db.saved_items("all", 1, 10).await.unwrap().0.len(), 1);
        let off = db.set_saved("movie:603", MediaKind::Movie, "Matrix", None, false);
        off.await.unwrap();
        assert!(!db.is_saved("movie:tt603", None));

        // Removed history stays removed for late reports by the other id.
        let removed = db.remove_history("movie:603").await.unwrap();
        assert_eq!(removed.removed_rows, 2);
        let late = played("movie:tt603", None, 60.0, 4);
        assert_eq!(db.upsert_watch_progress(&late).await.unwrap(), 0);
        let restored = db.restore_history(&removed.removal_id).await.unwrap();
        assert_eq!(restored.unwrap().latest_progress.unwrap().percent, 40.0);
        assert_eq!(db.title_watch_progress("movie:tt603").len(), 2);
        let unmarked = db.delete_watch_progress_units("series:1399", &[(Some(1), Some(1))]);
        assert_eq!(unmarked.await.unwrap().len(), 1);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Removed by IMDb id, played again once the TMDb id was known, and removed
    /// by that: only the last removal can be undone.
    #[tokio::test]
    async fn an_undo_is_superseded_by_a_removal_under_the_other_id() {
        let path = std::env::temp_dir().join(format!("velvet-imdb-undo-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        const IDS: [&str; 2] = ["movie:tt603", "movie:603"];
        let (first, second) = {
            let db = VelvetDb::open(&path).await.unwrap();
            db.link_imdb_titles(true);
            let old = played(IDS[0], None, 20.0, 1);
            assert_eq!(db.upsert_watch_progress(&old).await.unwrap(), 1);
            let first = db.remove_history(IDS[0]).await.unwrap().removal_id;
            db.remember_imdb_title(ImdbKind::Movie, "tt603", 603)
                .await
                .unwrap();
            let again = played(IDS[1], None, 40.0, 61);
            assert_eq!(db.upsert_watch_progress(&again).await.unwrap(), 1);
            let second = db.remove_history(IDS[1]).await.unwrap();
            assert_eq!(second.removed_rows, 1);

            assert!(db.restore_history(&first).await.unwrap().is_none());
            for id in IDS {
                assert!(db.title_watch_progress(id).is_empty(), "{id}");
            }
            // The last one is undone, repeatably, and lifts both tombstones.
            for fresh in [true, false] {
                let undone = db.restore_history_checked(&second.removal_id).await;
                let (undone, applied) = undone.unwrap().unwrap();
                assert_eq!(undone.latest_progress.unwrap().percent, 40.0);
                assert_eq!(applied, fresh);
            }
            assert!(IDS.iter().all(|id| db.cache.tombstone(id).is_none()));
            (first, second.removal_id)
        };
        // Nothing but the removal itself still names the IMDb id by now.
        let db = VelvetDb::open(&path).await.unwrap();
        db.link_imdb_titles(true);
        assert!(db.restore_history(&first).await.unwrap().is_none());
        assert!(db.restore_history(&second).await.unwrap().is_some());
        assert_eq!(db.title_watch_progress(IDS[0]).len(), 1);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// An anime catalog's film, saved before and after TMDb said that it is one.
    #[tokio::test]
    async fn an_imdb_anime_title_that_is_a_film_is_listed_under_saved_movies() {
        let path = std::env::temp_dir().join(format!("velvet-imdb-film-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = VelvetDb::open(&path).await.unwrap();
        db.link_imdb_titles(true);
        let sections = async || {
            let mut counts = Vec::new();
            for section in ["all", "movies", "tv", "anime"] {
                let (items, _) = db.saved_items(section, 1, 10).await.unwrap();
                counts.push(items.len());
            }
            counts
        };
        db.set_saved("anime:tt129", MediaKind::Anime, "Film", None, true)
            .await
            .unwrap();
        assert_eq!(sections().await, [1, 0, 0, 1]);

        // By a lookup alone, then with the film's own card.
        db.remember_imdb_title(ImdbKind::Movie, "tt129", 129)
            .await
            .unwrap();
        assert_eq!(sections().await, [1, 1, 0, 0]);
        let film = card("movie:129", MediaKind::Movie, Some("tt129"));
        db.upsert_catalog_item(&film).await.unwrap();
        assert_eq!(sections().await, [1, 1, 0, 0]);
        let (items, _) = db.saved_items("movies", 1, 10).await.unwrap();
        assert_eq!(items[0].id, "movie:129");
        assert_eq!(items[0].kind, MediaKind::Movie);

        // Saved anew from the anime card: stored under the film's id.
        db.set_saved("anime:tt129", MediaKind::Anime, "Film", None, false)
            .await
            .unwrap();
        assert_eq!(sections().await, [0; 4]);
        db.set_saved("anime:tt129", MediaKind::Anime, "Film", None, true)
            .await
            .unwrap();
        assert_eq!(sections().await, [1, 1, 0, 0]);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn catalog_rows_and_lookups_answer_before_and_after_a_restart() {
        let path = std::env::temp_dir().join(format!("velvet-imdb-{}", std::process::id()));
        let ids = [
            (ImdbKind::Show, "tt1"),
            (ImdbKind::Movie, "tt1"),
            (ImdbKind::Movie, "tt2"),
            (ImdbKind::Show, "tt3"),
            (ImdbKind::Show, "tt4"),
        ];
        let known = [Some(11), None, Some(22), None, Some(44)];
        {
            let db = VelvetDb::open(&path).await.unwrap();
            // Stored before the index is first asked, and after.
            let show = card("anime:11", MediaKind::Anime, Some("tt1"));
            db.upsert_catalog_item(&show).await.unwrap();
            // A cour's IMDb id is its franchise's, and an IMDb-only card says
            // nothing about TMDb.
            for id in ["al:33", "series:tt3"] {
                let row = card(id, MediaKind::Anime, Some("tt3"));
                db.upsert_catalog_item(&row).await.unwrap();
            }
            assert_eq!(db.tmdb_ids_for_imdb(&ids[..1]).await.unwrap(), [Some(11)]);
            let film = card("movie:22", MediaKind::Movie, Some("tt2"));
            db.upsert_catalog_items(&[film]).await.unwrap();
            db.remember_imdb_title(ImdbKind::Show, "tt4", 44)
                .await
                .unwrap();
            assert_eq!(db.tmdb_ids_for_imdb(&ids).await.unwrap(), known);
        }
        let db = VelvetDb::open(&path).await.unwrap();
        assert_eq!(db.tmdb_ids_for_imdb(&ids).await.unwrap(), known);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
