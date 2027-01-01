//! Videos that are no film and no episode, from the scan to every surface:
//! `videos` libraries, folders of clips, and the extras of a title.

use std::fs;

use reqwest::Method;
use serde_json::{Value, json};
use velvet_db::viewer;
use velvet_proto::profiles::{MaturityCeiling, UnratedPolicy};
use velvet_proto::{MediaItem, MediaKind, WatchProgress};

use super::nfo_tests::{Client, Library, file_at, kid, png};
use super::tests::unscanned_libraries;
use super::*;

/// Another library on the same Brain.
fn beside(lib: &Library, id: &str, kind: LocalLibraryKind) -> Library {
    let mut other = Library::new(kind);
    other.cfg.id = id.into();
    other.cfg.name = id.to_uppercase();
    assert_ne!(other.cfg.path, lib.cfg.path);
    other
}

async fn open_all(libraries: &[&Library]) -> Arc<BrainState> {
    let configs = libraries.iter().map(|lib| lib.cfg.clone()).collect();
    let brain = unscanned_libraries(&libraries[0].dir, configs, false).await;
    brain.scan_local_libraries().await.unwrap();
    brain
}

async fn library(brain: &BrainState) -> Value {
    let profile = brain.content_profile().await.unwrap_or_else(|_| panic!());
    let summary = crate::library::discovery_summary(brain, &profile).await;
    serde_json::to_value(summary.unwrap()).unwrap()
}

async fn titles(tv: &Client, feed: &str) -> Vec<String> {
    let page = tv.cards(&format!("feed/library:{feed}:az")).await;
    page.into_iter().map(|card| card.title).collect()
}

async fn card(tv: &Client, feed: &str, title: &str) -> MediaItem {
    let page = tv.cards(&format!("feed/library:{feed}:az")).await;
    page.into_iter()
        .find(|card| card.title == title)
        .unwrap_or_else(|| panic!("{title} is not in {feed}"))
}

fn names(list: &Value) -> Vec<&str> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|item| item["title"].as_str().unwrap())
        .collect()
}

fn progress(media_id: &str, percent: f32, minutes_ago: i64) -> WatchProgress {
    WatchProgress {
        media_id: media_id.into(),
        kind: MediaKind::Movie,
        title: "Clip".into(),
        season: None,
        episode: None,
        position_secs: f64::from(percent),
        duration_secs: Some(100.0),
        percent,
        watched: percent >= 100.0,
        last_played: chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
    }
}

/// Two folders and a loose file, next to a library with one film.
fn holidays() -> (Library, Library) {
    let films = Library::new(LocalLibraryKind::Movies);
    films.video("Dune (2021) {tmdb-5}/Dune (2021).mp4");
    let clips = beside(&films, "clips", LocalLibraryKind::Videos);
    for path in [
        "Italy 2024/Clip 2.mp4",
        "Italy 2024/Clip 10.mp4",
        // Numbers and ids in a home video mean nothing.
        "Italy 2024/Day 3/Dune S01E02 {tmdb-5}.mp4",
        "Birthdays/2019.07.14_cake.mp4",
        "Loose ends.mp4",
    ] {
        clips.video(path);
    }
    clips.write("Italy 2024/folder.png", png(90));
    clips.write("Italy 2024/Clip 2.png", png(30));
    clips.write(
        "Birthdays/2019.07.14_cake.nfo",
        "<movie><title>Cake day</title><tmdbid>5</tmdbid></movie>",
    );
    (films, clips)
}

#[tokio::test]
async fn home_videos_are_folders_in_collections_and_nowhere_else() {
    let (films, clips) = holidays();
    let brain = open_all(&[&films, &clips]).await;
    let tv = Client::new(&brain).await;

    let summary = library(&brain).await;
    assert_eq!(summary["sections"], json!(["movies"]));
    assert_eq!(summary["has_collections"], true);
    assert!(summary.get("custom_tabs").is_none());
    for feed in ["all", "movies"] {
        assert_eq!(titles(&tv, feed).await, ["Dune"], "{feed}");
    }
    for feed in ["tv", "anime"] {
        assert!(titles(&tv, feed).await.is_empty(), "{feed}");
    }
    let shelf = titles(&tv, "collections").await;
    assert_eq!(shelf, ["Birthdays", "Italy 2024", "Loose ends"]);

    let italy = card(&tv, "collections", "Italy 2024").await;
    assert!(
        italy.id.starts_with("collection:local:clips:"),
        "{}",
        italy.id
    );
    assert_eq!(italy.ids.tmdb, None);
    assert_eq!(italy.overview, "3 videos");
    assert!(italy.poster_path.is_some());
    let loose = card(&tv, "collections", "Loose ends").await;
    assert!(loose.id.starts_with("local:"));

    let sheet = tv.get(&format!("library/collection/{}", italy.id)).await;
    assert_eq!(sheet["title"], "Italy 2024");
    assert_eq!(sheet["count"], 3);
    assert_eq!(
        names(&sheet["items"]),
        ["Clip 2", "Clip 10", "Dune S01E02 {tmdb-5}"]
    );
    assert_eq!(sheet["items"][0]["filename"], "Clip 2.mp4");
    assert!(sheet["items"][0]["still_path"].is_string());
    assert!(sheet["items"][0].get("progress").is_none());

    // The name its `.nfo` gives a video counts. The film in it does not.
    let party = card(&tv, "collections", "Birthdays").await;
    let sheet = tv.get(&format!("library/collection/{}", party.id)).await;
    assert_eq!(names(&sheet["items"]), ["Cake day"]);
    let cake = file_at_in(&brain, "clips", "Birthdays/2019.07.14_cake.mp4").await;
    assert_eq!((cake.tmdb_id, cake.match_state), (None, 0));
    assert_eq!(cake.media_kind, velvet_db::local::VIDEO_KIND);

    // Nobody is asked to match them, and nobody can.
    let unmatched = tv.get("local/unmatched").await;
    assert_eq!(unmatched["items"], json!([]));
    let path = format!("setup/local-libraries/files/{}/match", cake.file_id);
    let body = json!({ "tmdb_id": 5 });
    let (status, answer) = tv.call(Method::POST, &path, Some(body)).await;
    assert_eq!(
        (status, &answer["code"]),
        (422, &json!("VIDEO_NOT_MATCHED"))
    );
}

async fn file_at_in(brain: &BrainState, library: &str, path: &str) -> velvet_db::local::LocalFile {
    let file = file_at(brain, path).await;
    assert_eq!(file.library_id, library);
    file
}

#[tokio::test]
async fn a_folder_sheet_sorts_resumes_and_is_never_cached() {
    let (films, clips) = holidays();
    let brain = open_all(&[&films, &clips]).await;
    let tv = Client::new(&brain).await;
    let id = card(&tv, "collections", "Italy 2024").await.id;
    let first = file_at(&brain, "Italy 2024/Clip 2.mp4").await;
    let second = file_at(&brain, "Italy 2024/Clip 10.mp4").await;
    for (file, percent, ago) in [(&first, 100.0, 2), (&second, 40.0, 1)] {
        let media = format!("local:{}", file.file_id);
        let row = progress(&media, percent, ago);
        brain.db.upsert_watch_progress(&row).await.unwrap();
    }
    let sheet = tv.get(&format!("library/collection/{id}")).await;
    assert_eq!(sheet["items"][0]["progress"]["watched"], true);
    assert_eq!(sheet["items"][1]["progress"]["percent"], 40.0);
    // A folder with something started is the one to go on with.
    let italy = card(&tv, "collections", "Italy 2024").await;
    assert!(!italy.watched);
    let started = tv
        .cards("feed/library:collections:az?watch=in_progress")
        .await;
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].id, id);

    // Newest first, by when a file came to be.
    let newer = fs::File::open(clips.cfg.path.join("Italy 2024/Clip 10.mp4")).unwrap();
    newer
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    brain.scan_local_libraries().await.unwrap();
    let sheet = tv
        .get(&format!("library/collection/{id}?sort=recent"))
        .await;
    assert_eq!(sheet["items"][0]["title"], "Clip 10");
    assert_eq!(
        sheet["items"][0]["progress"]["percent"], 40.0,
        "an edited file keeps its place"
    );

    let url = |id: &str| format!("{}/api/v1/library/collection/{id}", tv.base);
    let reply = tv.http.get(url(&id)).send().await.unwrap();
    let cache = reply.headers()["cache-control"].to_str().unwrap();
    assert_eq!(cache, "private, no-store");
    for (path, status) in [
        (format!("library/collection/{id}?sort=size"), 400),
        (
            "library/collection/collection:local:clips:0000000000000000".into(),
            404,
        ),
        (
            "library/collection/collection:local:nowhere:0000000000000000".into(),
            404,
        ),
        ("library/collection/movie:5".into(), 404),
        ("library/collection/collection:".into(), 404),
    ] {
        assert_eq!(tv.call(Method::GET, &path, None).await.0, status, "{path}");
    }
}

#[tokio::test]
async fn a_library_with_its_own_tab_is_only_there() {
    let (films, mut clips) = holidays();
    clips.cfg.own_tab = true;
    clips.cfg.name = "Our videos".into();
    let mut kids = beside(&films, "kids", LocalLibraryKind::Movies);
    kids.cfg.own_tab = true;
    // The same film is in an ordinary library as well.
    kids.video("Dune (2021) {tmdb-5}.mp4");
    kids.video("Bambi (1942) {tmdb-7}.mp4");
    let mut hidden = beside(&films, "off", LocalLibraryKind::Movies);
    hidden.cfg.own_tab = true;
    let brain = open_all(&[&films, &clips, &kids, &hidden]).await;
    let tv = Client::new(&brain).await;

    let summary = library(&brain).await;
    // The empty one is left out, and nothing is left for Collections.
    assert_eq!(
        summary["custom_tabs"],
        json!([
            { "id": "clips", "label": "Our videos", "feed": "library:custom:clips" },
            { "id": "kids", "label": "KIDS", "feed": "library:custom:kids" },
        ])
    );
    assert!(summary.get("has_collections").is_none());
    assert_eq!(titles(&tv, "all").await, ["Dune"]);
    assert!(titles(&tv, "collections").await.is_empty());
    assert_eq!(titles(&tv, "custom:kids").await, ["Bambi", "Dune"]);
    assert_eq!(
        titles(&tv, "custom:clips").await,
        ["Birthdays", "Italy 2024", "Loose ends"]
    );
    assert!(titles(&tv, "custom:nowhere").await.is_empty());

    // Another copy in a tab is no source of the one in Movies.
    let facets = tv.get("library/facets?section=movies").await;
    assert_eq!(facets["sources"].as_array().unwrap().len(), 1);
    let facets = tv.get("library/facets?section=custom:kids").await;
    assert_eq!(facets["section"], "custom:kids");
    assert_eq!(facets["sources"][0]["id"], "local:kids");
    for section in ["custom", "custom:", "videos"] {
        let path = format!("library/facets?section={section}");
        assert_eq!(tv.call(Method::GET, &path, None).await.0, 400, "{section}");
    }
}

#[tokio::test]
async fn a_folder_shows_a_viewer_only_what_they_may_watch() {
    let (films, mut clips) = holidays();
    clips.write("Italy 2024/Clip 2.nfo", "<movie><mpaa>G</mpaa></movie>");
    clips.write("Italy 2024/Clip 10.nfo", "<movie><mpaa>R</mpaa></movie>");
    clips.cfg.own_tab = true;
    let brain = open_all(&[&films, &clips]).await;
    let tv = Client::new(&brain).await;
    let id = card(&tv, "custom:clips", "Italy 2024").await.id;
    let party = card(&tv, "custom:clips", "Birthdays").await.id;
    let seen = async |libraries: &[&str], unrated: UnratedPolicy| {
        let libraries = libraries.iter().map(|id| (*id).to_owned()).collect();
        let mut stored = kid(Some(libraries), Some(MaturityCeiling::Pg));
        stored.profile.unrated_policy = unrated;
        brain.db.store_profile(&stored).await.unwrap();
        viewer::scope("profile:kid".into(), async {
            let sheet = |id: String| {
                let (brain, profile) = (&brain, &stored.profile);
                async move {
                    let sort = crate::library::LibrarySort::Az;
                    let sheet = crate::library::collection(brain, profile, &id, sort).await;
                    sheet.unwrap().map_or(0, |sheet| sheet.items.len())
                }
            };
            let tabs = library(&brain).await["custom_tabs"].clone();
            (
                sheet(id.clone()).await,
                sheet(party.clone()).await,
                !tabs.is_null(),
            )
        })
        .await
    };
    assert_eq!(seen(&["clips"], UnratedPolicy::Block).await, (1, 0, true));
    assert_eq!(seen(&["clips"], UnratedPolicy::Allow).await, (2, 1, true));
    // Not one of their libraries: the same answer as for no folder at all.
    assert_eq!(seen(&["test"], UnratedPolicy::Allow).await, (0, 0, false));
}

/// #141: a folder of clips in a TV library was one card per file.
#[tokio::test]
async fn a_folder_of_unnumbered_files_in_a_series_library_is_one_card() {
    let lib = Library::new(LocalLibraryKind::Series);
    for path in [
        "Workshop/Sharpening.mp4",
        "Workshop/Dovetails.mp4",
        "Workshop/Glue up.mp4",
        "Alone/Only one.mp4",
        "Show/Show S01E01.mp4",
    ] {
        lib.video(path);
    }
    lib.write("Workshop/cover.png", png(70));
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let listed = titles(&tv, "tv").await;
    assert_eq!(listed.iter().filter(|t| *t == "Workshop").count(), 1);
    assert_eq!(listed.len(), 3, "{listed:?}");
    for clip in ["Sharpening", "Dovetails", "Glue up"] {
        assert!(!listed.iter().any(|title| title == clip), "{listed:?}");
    }
    let folder = card(&tv, "tv", "Workshop").await;
    assert_eq!(folder.kind, MediaKind::Series);
    assert!(folder.poster_path.is_some());
    let sheet = tv.get(&format!("library/collection/{}", folder.id)).await;
    assert_eq!(
        names(&sheet["items"]),
        ["Dovetails", "Glue up", "Sharpening"]
    );
    // It is one of TV Shows, and so no collection as well.
    assert!(titles(&tv, "all").await.contains(&"Workshop".to_owned()));
    assert!(titles(&tv, "collections").await.is_empty());
    assert!(library(&brain).await.get("has_collections").is_none());

    // Clips are played and marked as films, whatever library they are in.
    let clip = |at: usize| sheet["items"][at]["media_id"].as_str().unwrap();
    let row = progress(clip(0), 30.0, 1);
    brain.db.upsert_watch_progress(&row).await.unwrap();
    let body = json!({ "media_id": clip(1), "kind": "movie", "title": "Glue up", "watched": true, "scope": "title" });
    tv.post("watched", body).await;
    let again = tv.get(&format!("library/collection/{}", folder.id)).await;
    assert_eq!(again["items"][0]["progress"]["percent"], 30.0);
    assert_eq!(again["items"][1]["progress"]["watched"], true);
    let started = tv.cards("feed/library:tv:az?watch=in_progress").await;
    assert!(started.iter().any(|card| card.id == folder.id));

    // Once a file has a number it belongs to a show again.
    fs::rename(
        lib.cfg.path.join("Workshop/Glue up.mp4"),
        lib.cfg.path.join("Workshop/Workshop S01E01.mp4"),
    )
    .unwrap();
    brain.scan_local_libraries().await.unwrap();
    let sheet = tv.get(&format!("library/collection/{}", folder.id)).await;
    assert_eq!(names(&sheet["items"]), ["Dovetails", "Sharpening"]);
}

#[tokio::test]
async fn extras_of_a_film_are_on_its_page_and_play() {
    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    lib.video(&format!("{film}/Dune (2021).mp4"));
    for path in [
        "Extras/Making of.mp4",
        "Extras/Interviews/The cast.mp4",
        "Deleted Scenes/Scene 2.mp4",
        "Deleted Scenes/Scene 10.mp4",
        "Behind The Scenes/Sets.mp4",
    ] {
        lib.video(&format!("{film}/{path}"));
    }
    lib.write(&format!("{film}/Extras/Making of.png"), png(44));
    // Still no title of its own, and nobody's extra.
    lib.video(&format!("{film}/Sample/sample.mp4"));
    lib.video("Extras/Whose.mp4");
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    assert_eq!(titles(&tv, "all").await, ["Dune"]);
    assert!(titles(&tv, "collections").await.is_empty());
    assert_eq!(tv.get("local/unmatched").await["items"], json!([]));

    let page = tv.get("media/movie:5").await;
    assert_eq!(page["id"], "movie:5");
    let extras = page["extras"].as_array().unwrap();
    let listed: Vec<_> = extras
        .iter()
        .map(|extra| {
            (
                extra["kind"].as_str().unwrap(),
                extra["title"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("behind_the_scenes", "Sets"),
            ("deleted_scene", "Scene 2"),
            ("deleted_scene", "Scene 10"),
            ("extra", "Making of"),
            ("interview", "The cast"),
        ]
    );
    assert!(extras[3]["still_path"].is_string());

    let id = extras[3]["id"].as_str().unwrap().to_owned();
    for media_id in [id.clone(), id.replace("local:", "extra:")] {
        let body =
            json!({ "media_id": media_id, "kind": "movie", "title": "Making of", "ids": {} });
        let found = tv.post("streams/resolve", body).await;
        assert_eq!(found["auto_play"]["provider"], "local", "{found}");
        assert_eq!(found["candidates"].as_array().unwrap().len(), 1);
        let body = json!({
            "media_id": media_id,
            "info_hash": found["auto_play"]["info_hash"],
        });
        let play = tv.post("streams/play", body).await;
        let url = play["direct_url"].as_str().unwrap();
        let bytes = tv
            .http
            .get(url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(&bytes[4..8], b"ftyp");
    }
    let row = progress(&id, 40.0, 1);
    brain.db.upsert_watch_progress(&row).await.unwrap();
    let page = tv.get("media/movie:5").await;
    assert_eq!(page["extras"][3]["progress"]["percent"], 40.0);
    assert!(page["extras"][0].get("progress").is_none());
    // Its own page names it. It has no extras itself.
    let own = tv.get(&format!("media/{id}")).await;
    assert_eq!(own["title"], "Making of");
    assert!(own.get("extras").is_none());
}

/// A client may name an extra `extra:<file id>`. It is the same file wherever it
/// is played or marked, for its rating as much as for its progress.
#[tokio::test]
async fn an_extra_has_one_identity_on_every_route() {
    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    lib.video(&format!("{film}/Dune (2021).mp4"));
    lib.write(
        &format!("{film}/Dune (2021).nfo"),
        "<movie><title>Dune</title><mpaa>R</mpaa><tmdbid>5</tmdbid></movie>",
    );
    lib.video(&format!("{film}/Extras/Making of.mp4"));
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let extra = async || tv.get("media/movie:5").await["extras"][0].clone();
    let id = extra().await["id"].as_str().unwrap().to_owned();
    // Space around it makes no other id of it.
    let alias = format!(" {}\n", id.replace("local:", "extra:"));

    let report = |percent: f32| serde_json::to_value(progress(&alias, percent, 0)).unwrap();
    tv.post("progress", report(30.0)).await;
    assert_eq!(extra().await["progress"]["percent"], 30.0);
    tv.post("progress/batch", json!([report(40.0)])).await;
    assert_eq!(extra().await["progress"]["percent"], 40.0);
    let body = json!({ "media_id": alias, "kind": "movie", "title": "Making of", "watched": true, "scope": "title" });
    let marked = tv.post("watched", body).await;
    assert_eq!(marked["updated"], 1);
    assert_eq!(extra().await["progress"]["watched"], true);

    // Unrated titles are fine for this viewer, so an id nobody knows would pass.
    let mut stored = kid(Some(vec!["test".into()]), Some(MaturityCeiling::Pg));
    stored.profile.id = format!("profile:{}", uuid::Uuid::new_v4());
    stored.profile.unrated_policy = UnratedPolicy::Allow;
    brain.db.store_profile(&stored).await.unwrap();
    let (connection, _rx) = brain.hub.connect().unwrap();
    let screen = velvet_proto::DeviceProfile::fire_tv_aftdct31("den");
    assert!(brain.hub.register_device(connection, screen));
    assert!(brain.hub.set_audience("den", stored.profile.audience()));
    let watch = async |media_id: &str, stream_id: Option<&str>| {
        let body = json!({
            "media": {
                "media_id": media_id, "stream_id": stream_id, "kind": "movie", "title": "Making of",
            },
            "screen": { "audio_decode": ["aac"], "containers": ["mp4"], "max_height": 1080 },
        });
        let request = tv.http.post(format!("{}/api/v1/watch", tv.base));
        let reply = request
            .header("X-Velvet-Device", "den")
            .header("X-Velvet-Profile", &stored.profile.id)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = reply.status().as_u16();
        (status, reply.json::<Value>().await.unwrap())
    };
    let refused = watch(&id, None).await;
    assert_eq!(refused.0, 403, "{refused:?}");
    assert_eq!(watch(&alias, None).await, refused);
    assert_eq!(watch("movie:9", Some(&alias)).await, refused);
}

/// The scan of a library in which nothing but the extras changed.
#[tokio::test]
async fn a_scan_that_only_finds_or_loses_extras_is_committed() {
    use velvet_db::local::LocalExtraChanges;
    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    lib.video(&format!("{film}/Dune (2021).mp4"));
    lib.video(&format!("{film}/Extras/Making of.mp4"));
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let extras = async || names(&tv.get("media/movie:5").await["extras"]).len();
    assert_eq!(extras().await, 1);
    let known = brain.db.local_extra_inventory(None).await.unwrap();
    let mut prepared = scanner::prepare_scoped_scan(
        &brain,
        vec![lib.cfg.clone()],
        None,
        Default::default(),
        false,
        brain.local_generation(),
        &mut Duration::default(),
    )
    .await
    .unwrap();
    assert!(prepared.updates.is_empty() && prepared.missing.is_empty());
    prepared.libraries.clear();
    prepared.extras = LocalExtraChanges {
        updates: vec![],
        missing: vec![known[0].file_id.clone()],
    };
    scanner::commit_prepared_scan(&brain.db, &prepared)
        .await
        .unwrap();
    assert_eq!(extras().await, 0);
    prepared.extras = LocalExtraChanges {
        updates: vec![velvet_db::local::LocalExtraUpdate {
            extra: known[0].clone(),
            facts: None,
        }],
        missing: vec![],
    };
    scanner::commit_prepared_scan(&brain.db, &prepared)
        .await
        .unwrap();
    assert_eq!(extras().await, 1);
}

/// Whatever plays an extra ends when nothing says any more which title it is of.
#[tokio::test]
async fn what_plays_an_extra_ends_with_its_link_to_a_title() {
    use crate::watch::proxy::ByteRange;
    use axum::http::StatusCode;
    use futures::StreamExt;

    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    let at = format!("{film}/Dune (2021).mp4");
    lib.video(&at);
    // Too long for a relay to have read it all at once.
    let mut long = crate::preflight::mp4::local_fixture();
    long.resize(5 << 20, 0);
    lib.write(&format!("{film}/Extras/Making of.mp4"), long);
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let id = tv.get("media/movie:5").await["extras"][0]["id"].clone();
    let id = id.as_str().unwrap().to_owned();
    let extra = file_id(&id).unwrap();
    let main = file_at(&brain, &at).await.file_id;
    let source = async |id: &str| brain.local_source(Some(id), None).await.unwrap();
    let range = async |source: &Arc<stream::LocalSource>| {
        let range = ByteRange::Span(0, 9);
        let reply = stream::relay(source.clone(), range, false, None, |_| {});
        reply.await.status()
    };

    // A Watch Here session keeps its source for as long as it lasts.
    let body = json!({
        "media": { "media_id": id, "kind": "movie", "title": "Making of" },
        "screen": {
            "audio_decode": ["aac"], "video_decode": ["h264"], "containers": ["mp4"],
            "max_height": 1080,
        },
    });
    let session = tv.post("watch", body).await;
    let url = format!("{}{}", tv.base, session["url"].as_str().unwrap());
    let watch = async || {
        let request = tv.http.get(&url).header("Range", "bytes=0-9");
        request.send().await.unwrap().status().as_u16()
    };
    assert_eq!(watch().await, 206);
    let held = source(extra).await.unwrap();
    let beside = source(&main).await.unwrap();

    // Another film in the folder could be the one it is from.
    let other = format!("{film}/Arrival (2016) {{tmdb-6}}.mp4");
    lib.video(&other);
    brain.scan_local_libraries().await.unwrap();
    assert!(source(extra).await.is_none());
    assert_eq!(watch().await, 410);
    let handoff = format!("watch/{}/handoff", session["sid"].as_str().unwrap());
    assert_eq!(tv.call(Method::POST, &handoff, None).await.0, 410);
    assert_eq!(range(&held).await, StatusCode::GONE);
    assert_eq!(range(&beside).await, StatusCode::PARTIAL_CONTENT);

    // With that one gone it plays again, for whoever starts it again.
    fs::remove_file(lib.cfg.path.join(&other)).unwrap();
    brain.scan_local_libraries().await.unwrap();
    let again = source(extra).await.unwrap();
    assert_eq!(range(&again).await, StatusCode::PARTIAL_CONTENT);
    assert_eq!(range(&held).await, StatusCode::GONE);

    // A match by hand links anew as well, without a scan. What is being read
    // stops there.
    lib.video(&format!("{film}/Dune (2021) - 4K.mp4"));
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(range(&again).await, StatusCode::PARTIAL_CONTENT);
    let whole = stream::relay(again.clone(), ByteRange::Full, false, None, |_| {}).await;
    let mut body = whole.into_body().into_data_stream();
    assert!(body.next().await.unwrap().is_ok());
    let matched = format!("setup/local-libraries/files/{main}/match");
    tv.post(&matched, json!({ "tmdb_id": 7 })).await;
    assert!(body.next().await.is_none());
    assert_eq!(range(&again).await, StatusCode::GONE);

    // And it ends with its library, like everything in it.
    tv.post(&matched, json!({ "tmdb_id": 5 })).await;
    let last = source(extra).await.unwrap();
    assert_eq!(range(&last).await, StatusCode::PARTIAL_CONTENT);
    brain
        .local_config_with_lease(&lib.cfg.id)
        .unwrap()
        .1
        .revoke();
    assert_eq!(range(&last).await, StatusCode::GONE);
}

/// Nor may Watch Here serve what `ffmpeg` already made of it, or go on making more.
#[cfg(unix)]
#[tokio::test]
async fn a_remux_ends_with_the_lease_of_its_file() {
    use crate::watch::lanes::{AudioPlan, Lane, LanePlan, PlaylistKind, VideoCopy};
    use crate::watch::{NewSession, SessionMeta, SourceOrigin, SourceRecord, supervisor};
    use std::os::unix::fs::PermissionsExt;

    // Starts an event playlist or a fragmented MP4, whichever is asked for, and idles.
    const FFMPEG: &str = r#"#!/bin/sh
for last; do :; done
if [ "$last" = pipe:1 ]; then
    for name in ftyp moov moof mdat; do printf "\\000\\000\\000\\014${name}\\000\\000\\000\\000"; done
else
    d=$(dirname "$last")
    printf i > "$d/init.mp4"
    printf s > "$d/0.m4s"
    printf '#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="init.mp4"\n#EXTINF:4.0,\n0.m4s\n' > "$last"
fi
exec sleep 30
"#;

    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    lib.video(&format!("{film}/Dune (2021).mp4"));
    lib.video(&format!("{film}/Extras/Making of.mp4"));
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let ffmpeg = lib.dir.path().join("ffmpeg");
    fs::write(&ffmpeg, FFMPEG).unwrap();
    fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o755)).unwrap();
    brain
        .watch
        .set_ffmpeg_for_tests(Some(supervisor::FfmpegInfo {
            path: ffmpeg,
            version: "fake".into(),
            supports_readrate_initial_burst: true,
        }));

    let extras = tv.get("media/movie:5").await["extras"].clone();
    let id = extras[0]["id"].as_str().unwrap().to_owned();
    let extra = brain.local_source(Some(file_id(&id).unwrap()), None).await;
    let extra = extra.unwrap().unwrap();
    let start = |playback_id: &str| {
        let source = SourceRecord::from_origin(
            playback_id.into(),
            SourceOrigin::Local(extra.clone()),
            Some("Making of.mp4".into()),
            None,
            None,
            None,
            (Some(id.clone()), None, None),
        );
        let new = NewSession {
            source,
            plan: LanePlan {
                lane: Lane::Remux {
                    video: VideoCopy {
                        tag_hvc1: false,
                        strip_dv: false,
                    },
                    audio: AudioPlan::Aac { night: false },
                    playlist: PlaylistKind::Event,
                },
                handoff_reason: None,
                truth: String::new(),
                print: String::new(),
                mime: None,
            },
            keyframes_ms: None,
            cue_index: None,
            start_secs: 0.0,
            meta: SessionMeta::default(),
            owner_principal: "test".into(),
            playback_id: playback_id.into(),
            audio_channels: None,
            debrid_lease: None,
            addon_hold: None,
        };
        brain.watch.create_session(new).unwrap()
    };
    let (hls, mp4) = (start("hls"), start("mp4"));
    let get = async |session: &crate::watch::Session, file: &str, capability: &str| {
        let url = format!(
            "{}/api/v1/watch/{}/{file}?c={capability}",
            tv.base, session.sid
        );
        tv.http.get(url).send().await.unwrap()
    };
    let status = async |session: &crate::watch::Session, file: &str| {
        let reply = get(session, file, session.capability()).await;
        reply.status().as_u16()
    };
    let buffered = ["index.m3u8", "master.m3u8", "ev/1/init.mp4", "ev/1/0.m4s"];
    for file in buffered {
        assert_eq!(status(&hls, file).await, 200, "{file}");
    }
    let mut stream = get(&mp4, "stream.mp4", mp4.capability()).await;
    assert_eq!(stream.status(), 200);
    assert!(stream.chunk().await.unwrap().is_some());
    assert_eq!(brain.watch.running_children().await, 2);

    extra.lease.revoke();
    for file in buffered {
        assert_eq!(status(&hls, file).await, 410, "{file}");
    }
    for file in ["stream.mp4", "subs/0.vtt", "file"] {
        assert_eq!(status(&mp4, file).await, 410, "{file}");
    }
    // Only for who could watch it: to others the session does not exist.
    assert_eq!(get(&hls, "index.m3u8", "wrong").await.status(), 404);
    // The open body fails, and does not end like a title that is over.
    let wait = Duration::from_secs(5);
    let rest = async {
        while stream.chunk().await?.is_some() {}
        Ok::<_, reqwest::Error>(())
    };
    let rest = tokio::time::timeout(wait, rest).await;
    assert!(rest.expect("the stream must stop").is_err());
    let stopped = async {
        for session in [&hls, &mp4] {
            while session.generation_for_tests().await.1.is_some()
                || brain.watch.running_children().await > 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    let stopped = tokio::time::timeout(wait, stopped).await;
    stopped.expect("ffmpeg and its output must go");
}

/// Watch Here of one local file, caught from the TV `tv` while that played `tv-play`.
fn caught(
    brain: &BrainState,
    source: &Arc<stream::LocalSource>,
    playback_id: &str,
) -> Arc<crate::watch::Session> {
    use crate::watch::lanes::{DirectVia, Lane, LanePlan};
    use crate::watch::{NewSession, SessionMeta, SourceOrigin, SourceRecord};

    let new = NewSession {
        source: SourceRecord::from_origin(
            playback_id.into(),
            SourceOrigin::Local(source.clone()),
            Some("Dune (2021).mp4".into()),
            None,
            None,
            None,
            (Some("movie:5".into()), None, None),
        ),
        plan: LanePlan {
            lane: Lane::Direct {
                via: DirectVia::Brain,
            },
            handoff_reason: None,
            truth: String::new(),
            print: String::new(),
            mime: None,
        },
        keyframes_ms: None,
        cue_index: None,
        start_secs: 0.0,
        meta: SessionMeta {
            media_id: "movie:5".into(),
            from_device: Some("tv".into()),
            from_playback_id: Some("tv-play".into()),
            ..Default::default()
        },
        owner_principal: "lan:127.0.0.1".into(),
        playback_id: playback_id.into(),
        audio_channels: None,
        debrid_lease: None,
        addon_hold: None,
    };
    brain.watch.create_session(new).unwrap()
}

/// A file that was being opened when its lease ended is not served.
#[test]
fn a_file_opened_while_its_lease_ends_is_gone() {
    // With one blocking thread, the test decides when the file is opened.
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for method in [Method::GET, Method::HEAD] {
                lease_ends_while_the_file_is_opened(method).await;
            }
        });
}

async fn lease_ends_while_the_file_is_opened(method: Method) {
    use crate::watch::routes::original_file;
    use axum::extract::{Path, RawQuery, State};
    use axum::http::{HeaderMap, StatusCode};

    let lib = Library::new(LocalLibraryKind::Movies);
    let at = "Dune (2021) {tmdb-5}/Dune (2021).mp4";
    lib.video(at);
    let brain = lib.open().await;
    let id = file_at(&brain, at).await.file_id;
    let source = brain.local_source(Some(&id), None).await.unwrap().unwrap();
    let session = caught(&brain, &source, "phone");
    let held = Arc::strong_count(&source);

    // Keep the blocking thread busy, so that the open has to queue. A failed
    // assertion drops `release`, which frees the thread too.
    let (entered, busy) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let blocker = tokio::task::spawn_blocking(move || {
        entered.send(()).unwrap();
        let _ = gate.recv();
    });
    busy.await.unwrap();

    let mut reply = Box::pin(original_file(
        State(brain.clone()),
        method.clone(),
        Path(session.sid.clone()),
        RawQuery(Some(format!("c={}", session.capability()))),
        HeaderMap::new(),
    ));
    assert!(futures::poll!(reply.as_mut()).is_pending());
    assert!(Arc::strong_count(&source) > held, "the open must be queued");
    drop(release);
    blocker.await.unwrap();
    // The blocking open lets go of the source once it has the file.
    let opened = async {
        while Arc::strong_count(&source) > held {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let opened = tokio::time::timeout(Duration::from_secs(5), opened).await;
    opened.expect("the file must open");
    source.lease.revoke();
    assert_eq!(reply.await.status(), StatusCode::GONE, "{method}");
}

/// Nor does a claim that was under way, or an undo, move the playhead or touch the TV.
#[tokio::test]
async fn a_revoked_session_neither_claims_nor_undoes() {
    use crate::playhead::{Principal, claim_for_session};
    use velvet_proto::{DeviceProfile, NowPlayingState, RemoteEvent};

    let lib = Library::new(LocalLibraryKind::Movies);
    let at = "Dune (2021) {tmdb-5}/Dune (2021).mp4";
    lib.video(at);
    let brain = lib.open().await;
    let client = Client::new(&brain).await;
    let id = file_at(&brain, at).await.file_id;
    let source = brain.local_source(Some(&id), None).await.unwrap().unwrap();

    let (connection, mut tv) = brain.hub.connect().unwrap();
    let profile = DeviceProfile::fire_tv_aftdct31("tv");
    assert!(brain.hub.register_device(connection, profile));
    brain.hub.handle_event(
        connection,
        RemoteEvent::DeviceState {
            device_id: "tv".into(),
            device_name: "TV".into(),
            screen: "player".into(),
            now_playing: Some(NowPlayingState {
                display_season: None,
                media_id: "movie:5".into(),
                title: "Dune".into(),
                subtitle: None,
                position_secs: 60.0,
                duration_secs: 100.0,
                paused: false,
                stream_badge: String::new(),
                playback_id: Some("tv-play".into()),
                next_episode: None,
                skip_offer: None,
                audio_track: None,
                subtitle_track: None,
                season: None,
                episode: None,
            }),
            telemetry: None,
        },
    );
    let mut controls = || {
        let mut actions = vec![];
        while let Ok(raw) = tv.try_recv() {
            let event: Value = serde_json::from_str(&raw).unwrap();
            if event["type"] == "playback_control" {
                actions.push(event["action"].as_str().unwrap().to_owned());
            }
        }
        actions
    };
    let principal = |tv: Option<&str>| Principal {
        id: "lan:127.0.0.1".into(),
        tv: tv.map(str::to_owned),
        peer: None,
        name: "Screen".into(),
    };
    let unit = brain
        .db
        .playhead_key(velvet_db::HOUSEHOLD_VIEWER, "movie:5", None, None);
    let owner = principal(Some("tv")).owner();
    let acquired = brain
        .db
        .acquire_playhead(&unit, &owner, "tv-play", Some(60.0));
    acquired.await.unwrap();
    let holder = async || {
        let playhead = brain.db.playhead(&unit).await.unwrap().unwrap();
        playhead.playback_id
    };

    let phone = principal(None);
    let first = caught(&brain, &source, "first");
    let claimed = claim_for_session(&brain, &first, &phone, 60.0).await;
    assert!(claimed.is_ok());
    assert_eq!(holder().await, "first");
    assert_eq!(controls(), ["pause"]);

    // Past the route's own check, this one waits at the gate.
    let late = caught(&brain, &source, "late");
    let gate = late.claim_gate.lock().await;
    let mut claim = Box::pin(claim_for_session(&brain, &late, &phone, 60.0));
    assert!(futures::poll!(claim.as_mut()).is_pending());
    source.lease.revoke();
    drop(gate);
    assert_eq!(claim.await.unwrap_err().status().as_u16(), 410);
    assert_eq!(holder().await, "first");
    assert!(controls().is_empty());

    // An undo still ends the session, and that is all it does.
    for session in [&first, &late] {
        let url = format!("{}/api/v1/watch/{}/release", client.base, session.sid);
        let request = client.http.post(url).json(&json!({ "undo": true }));
        let reply = request.send().await.unwrap();
        assert_eq!(reply.status().as_u16(), 200);
        let reply: Value = reply.json().await.unwrap();
        assert_eq!(reply, json!({ "ok": true, "lease": null }));
        assert!(brain.watch.session(&session.sid).is_none());
    }
    assert_eq!(holder().await, "first");
    assert!(controls().is_empty());
}

/// A client that hangs up does not keep what its match unlinked playing.
#[tokio::test]
async fn a_match_by_hand_completes_without_its_client() {
    use crate::http::setup_libraries::{SetFileMatchRequest, set_file_match};
    use axum::{Json, extract};

    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    let at = format!("{film}/Dune (2021).mp4");
    lib.video(&at);
    lib.video(&format!("{film}/Dune (2021) - 4K.mp4"));
    lib.video(&format!("{film}/Extras/Making of.mp4"));
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let extras = tv.get("media/movie:5").await["extras"].clone();
    let extra = file_id(extras[0]["id"].as_str().unwrap()).unwrap();
    let extra = brain.local_source(Some(extra), None).await;
    let extra = extra.unwrap().unwrap();
    let main = file_at(&brain, &at).await.file_id;

    let gate = brain.local.publish_gate.lock().await;
    let request = SetFileMatchRequest {
        tmdb_id: Some(7),
        imdb_id: None,
        clear: false,
    };
    let mut request = Box::pin(set_file_match(
        extract::State(brain.clone()),
        extract::Path(main),
        Ok(Json(request)),
    ));
    assert!(futures::poll!(request.as_mut()).is_pending());
    // Now it waits for the gate, and its client is gone.
    tokio::task::yield_now().await;
    drop(request);
    assert!(!extra.lease.is_revoked());
    drop(gate);

    // The gate is fair, and not free again before both are done.
    let _gate = brain.local.publish_gate.lock().await;
    assert_eq!(file_at(&brain, &at).await.tmdb_id, Some(7));
    assert!(extra.lease.is_revoked());
}

/// Renamed it is the same extra. Gone it is gone, and back it is back.
#[tokio::test]
async fn an_extra_keeps_its_place_through_scans() {
    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    lib.video(&format!("{film}/Dune (2021).mp4"));
    lib.video(&format!("{film}/Extras/Making of.mp4"));
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let extras = async || tv.get("media/movie:5").await["extras"].clone();
    let before = extras().await;
    assert_eq!(names(&before), ["Making of"]);
    let at = |name: &str| lib.cfg.path.join(film).join("Extras").join(name);
    fs::rename(at("Making of.mp4"), at("The making.mp4")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    let after = extras().await;
    assert_eq!(names(&after), ["The making"]);
    assert_eq!(after[0]["id"], before[0]["id"]);

    fs::rename(at("The making.mp4"), lib.cfg.path.join("aside.txt")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert!(extras().await.is_null());
    let id = before[0]["id"].as_str().unwrap();
    assert_eq!(
        tv.call(Method::GET, &format!("media/{id}"), None).await.0,
        404
    );
    fs::rename(lib.cfg.path.join("aside.txt"), at("The making.mp4")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(extras().await[0]["id"], before[0]["id"]);
}

#[tokio::test]
async fn extras_of_a_season_belong_to_the_show() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Reels/tvshow.nfo",
        "<tvshow><title>Reels</title><mpaa>TV-G</mpaa></tvshow>",
    );
    lib.video("Reels/Season 1/Reels S01E01.mp4");
    lib.video("Reels/Season 1/Featurettes/On set.mp4");
    lib.video("Reels/Trailers/Teaser.mp4");
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    assert_eq!(titles(&tv, "tv").await, ["Reels"]);
    let show = card(&tv, "tv", "Reels").await;
    let id = show.id.strip_prefix("series:").unwrap();
    let page = tv.get(&format!("series/{id}")).await;
    assert_eq!(names(&page["extras"]), ["On set", "Teaser"]);
    assert_eq!(page["extras"][0]["kind"], "featurette");
}

#[tokio::test]
async fn a_work_page_has_the_extras_of_its_files() {
    use velvet_proto::works::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    lib.video(&format!("{film}/Dune (2021).mp4"));
    lib.video(&format!("{film}/Extras/Making of.mp4"));
    let brain = lib.open().await;
    let work = WorkRecord::new(EntityKind::Movie, WorkDomain::Movie, "Dune");
    let work = brain.db.create_work(&work).await.unwrap();
    let alias = EntityAlias::new("tmdb", "movie", "5", work);
    brain.db.upsert_alias(&alias).await.unwrap();
    let tv = Client::new(&brain).await;
    for path in [format!("works/{work}"), "works/by-media/movie:5".into()] {
        let page = tv.get(&path).await;
        assert_eq!(names(&page["extras"]), ["Making of"], "{path}");
    }
}

/// What is in a film's extras folder is as mature as the film.
#[tokio::test]
async fn extras_are_guarded_like_their_title() {
    let lib = Library::new(LocalLibraryKind::Movies);
    let film = "Dune (2021) {tmdb-5}";
    lib.video(&format!("{film}/Dune (2021).mp4"));
    lib.write(
        &format!("{film}/Dune (2021).nfo"),
        "<movie><title>Dune</title><mpaa>R</mpaa><tmdbid>5</tmdbid></movie>",
    );
    lib.video(&format!("{film}/Extras/Making of.mp4"));
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let page = tv.get("media/movie:5").await;
    let id = page["extras"][0]["id"].as_str().unwrap().to_owned();
    let allowed = async |libraries: &str, ceiling| {
        let mut stored = kid(Some(vec![libraries.into()]), Some(ceiling));
        // Unrated is fine here, so a lost rating would show.
        stored.profile.unrated_policy = UnratedPolicy::Allow;
        brain.db.store_profile(&stored).await.unwrap();
        let profile = &stored.profile;
        viewer::scope("profile:kid".into(), async {
            let opens = brain.check_media(&id).await.is_ok();
            // Nor may a request name a milder title to play it under.
            let plays = brain.source_allowed(profile, &id, "movie:9").await.unwrap();
            assert_eq!(opens, plays);
            opens
        })
        .await
    };
    assert!(allowed("test", MaturityCeiling::R).await);
    assert!(!allowed("test", MaturityCeiling::Pg).await);
    assert!(!allowed("another", MaturityCeiling::R).await);
}

#[test]
fn own_tab_is_written_to_velvet_toml_only_while_it_is_on() {
    use config_edit::{LibraryPatch, TomlOp, commit_toml_edit};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("velvet.toml");
    let mut cfg = super::tests::config(&dir);
    cfg.kind = LocalLibraryKind::Videos;
    drop(commit_toml_edit(&path, &[], TomlOp::Add(cfg.clone())).unwrap());
    let text = || fs::read_to_string(&path).unwrap();
    assert!(text().contains("kind = \"videos\""));
    assert!(!text().contains("own_tab"));
    assert!(!toml::to_string(&cfg).unwrap().contains("own_tab"));
    let set = |own_tab| {
        let patch = LibraryPatch {
            name: None,
            path: None,
            kind: None,
            enabled: None,
            removable: None,
            sentinel: None,
            nfo_precedence: None,
            own_tab,
        };
        let op = TomlOp::Patch {
            id: cfg.id.clone(),
            patch,
        };
        let edit = commit_toml_edit(&path, &[], op).unwrap();
        edit.1.affected.unwrap().own_tab
    };
    assert!(set(Some(true)));
    assert!(text().contains("own_tab = true"));
    assert!(set(None), "a change to something else leaves it alone");
    assert!(!set(Some(false)));
    assert!(!text().contains("own_tab"));
}
