//! Anime libraries as people number them: TVDB's seasons, another episode
//! order than TMDb's, extras, and parts that are several TMDb shows.

use reqwest::Method;
use serde_json::{Value, json};
use velvet_proto::{
    AliasSpan, EdgeKind, EntityAlias, EntityEdge, EntityKind, MediaKind, WatchProgress, WorkDomain,
    WorkRecord, WorkStatus,
};

use super::nfo_tests::{Client, Library, kid};
use super::*;

fn show(lib: &Library, folder: &str, tmdb: u64) {
    lib.write(
        &format!("{folder}/tvshow.nfo"),
        format!("<tvshow><title>{folder}</title><tmdbid>{tmdb}</tmdbid></tvshow>"),
    );
}

/// `folder/Season 02/folder S02E01.mp4`, without an `.nfo`.
fn episodes(lib: &Library, folder: &str, seasons: &[(u16, u16)]) {
    for &(season, count) in seasons {
        for episode in 1..=count {
            lib.video(&path(folder, season, episode));
        }
    }
}

fn path(folder: &str, season: u16, episode: u16) -> String {
    format!("{folder}/Season {season:02}/{folder} S{season:02}E{episode:02}.mp4")
}

async fn part(
    brain: &BrainState,
    title: &str,
    episodes: u32,
    status: WorkStatus,
    anilist: u64,
) -> i64 {
    let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, title);
    work.episode_count = Some(episodes);
    work.status = Some(status);
    let id = brain.db.create_work(&work).await.unwrap();
    brain
        .db
        .upsert_alias(&EntityAlias::new(
            "anilist",
            "anime",
            anilist.to_string(),
            id,
        ))
        .await
        .unwrap();
    id
}

async fn sequel(brain: &BrainState, later: i64, earlier: i64) {
    brain
        .db
        .upsert_edge(&EntityEdge::between_works(
            later,
            EdgeKind::SequelTo,
            earlier,
        ))
        .await
        .unwrap();
}

/// TMDb `season` `first..=last` is the work from its unit `unit` on.
async fn span(
    brain: &BrainState,
    tmdb: u64,
    work: i64,
    season: u16,
    first: u32,
    last: u32,
    unit: u32,
) {
    let mut alias = EntityAlias::new("tmdb", "tv", tmdb.to_string(), work);
    alias.provenance = "crosswalk".into();
    alias.span = Some(AliasSpan {
        season: Some(season),
        ep_start: Some(first),
        ep_end: Some(last),
        work_ep_start: Some(unit),
    });
    brain.db.upsert_alias(&alias).await.unwrap();
}

async fn tmdb_seasons(brain: &BrainState, tmdb: u64, status: &str, seasons: &[(u16, u32)]) {
    let seasons: Vec<_> = seasons
        .iter()
        .map(|(s, n)| json!({"season_number": s, "episode_count": n}))
        .collect();
    brain
        .db
        .kv_set(
            &format!("tmdb:tv:{tmdb}"),
            &json!({"id": tmdb, "status": status, "seasons": seasons}).to_string(),
        )
        .await
        .unwrap();
}

fn rows(body: &Value) -> Vec<(u64, String)> {
    body["units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["unit"].as_u64().unwrap(),
                u["title"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// Resolve and play one unit. The name of the file that opened.
async fn plays(tv: &Client, media: &str, season: u16, unit: u64) -> String {
    let mut request = json!({"media_id": media, "kind": "anime", "title": "Story",
        "season": season, "episode": unit, "unit": unit, "ids": {}});
    let found = tv.post("streams/resolve", request.clone()).await;
    let queued = found["auto_play"].clone();
    let file = queued["filename"]
        .as_str()
        .unwrap_or_else(|| panic!("{media} {unit}: {found}"));
    let file = file.to_owned();
    request["stream_id"] = queued["id"].clone();
    request["info_hash"] = queued["info_hash"].clone();
    request["candidate"] = queued;
    let (status, body) = tv.call(Method::POST, "streams/play", Some(request)).await;
    assert_eq!(status, 200, "{media} {unit}: {body}");
    file
}

/// *Dragon Ball Super*: one season on TMDb and AniList, five on TVDB.
#[tokio::test]
async fn tvdb_seasons_are_one_anime_run_and_play_the_right_files() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Super", 62715);
    episodes(&lib, "Super", &[(1, 4), (2, 3), (3, 5)]);
    let brain = lib.open().await;
    let work = part(&brain, "Super", 12, WorkStatus::Finished, 21175).await;
    span(&brain, 62715, work, 1, 1, 12, 1).await;
    tmdb_seasons(&brain, 62715, "Ended", &[(1, 12)]).await;
    let tv = Client::new(&brain).await;
    let detail = tv.get(&format!("works/{work}")).await;
    assert_eq!(detail["total_units"], 12, "{detail}");
    assert_eq!(
        rows(&detail).iter().map(|r| r.0).collect::<Vec<_>>(),
        (1..=12).collect::<Vec<_>>()
    );
    for (unit, season, episode) in [(4, 1, 4), (5, 2, 1), (7, 2, 3), (8, 3, 1), (12, 3, 5)] {
        assert_eq!(
            plays(&tv, "al:21175", 1, unit).await,
            format!("Super S{season:02}E{episode:02}.mp4")
        );
    }
}

/// *Dragon Ball Z Kai*: TVDB has one more episode than TMDb, and AniList's
/// second part has another length altogether.
#[tokio::test]
async fn files_that_cannot_be_lined_up_are_all_listed_and_never_cross_wired() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Kai", 61709);
    // The seventh is the special that TMDb doesn't count.
    episodes(&lib, "Kai", &[(1, 7), (2, 3)]);
    let brain = lib.open().await;
    let first = part(&brain, "Kai", 6, WorkStatus::Finished, 6033).await;
    let second = part(
        &brain,
        "Kai: The Final Chapters",
        5,
        WorkStatus::Finished,
        20635,
    )
    .await;
    sequel(&brain, second, first).await;
    for (season, unit) in [(1, 1), (2, 3), (3, 5)] {
        span(&brain, 61709, first, season, 1, 2, unit).await;
    }
    tmdb_seasons(
        &brain,
        61709,
        "Ended",
        &[(1, 2), (2, 2), (3, 2), (4, 2), (5, 1)],
    )
    .await;
    let tv = Client::new(&brain).await;
    let path = format!("works/{first}");
    let detail = tv.get(&path).await;
    assert_eq!(detail["total_units"], 10, "{detail}");
    let listed = rows(&detail);
    assert_eq!(
        listed[6..],
        [
            (1007, "S01E07".to_owned()),
            (2001, "S02E01".to_owned()),
            (2002, "S02E02".to_owned()),
            (2003, "S02E03".to_owned()),
        ]
    );
    // TMDb's S02E01, and not the file of that name.
    assert_eq!(plays(&tv, "al:6033", 1, 3).await, "Kai S01E03.mp4");
    assert_eq!(plays(&tv, "al:6033", 1, 1007).await, "Kai S01E07.mp4");
    assert_eq!(plays(&tv, "al:6033", 1, 2001).await, "Kai S02E01.mp4");
    let other = tv.get(&format!("works/{second}/units")).await;
    assert_eq!(other["total"], 0, "{other}");

    // With a streaming source the catalog stays whole, and the files follow.
    Library::stream(&brain);
    let all = tv.get(&path).await;
    assert_eq!(all["total_units"], 10);
    assert_eq!(all["spine"][0]["episode_count"], 6);
    for from in 1..=10 {
        let page = tv.get(&format!("{path}/units?from={from}&limit=3")).await;
        assert_eq!(page["total"], 10);
        assert_eq!(rows(&page), listed[from - 1..(from + 2).min(10)], "{from}");
    }
    let (status, _) = tv
        .call(Method::GET, &format!("{path}/units/2001/timeline"), None)
        .await;
    assert_eq!(status, 200);

    // Playing one is remembered under its number, and the next file follows.
    let progress = |episode: u16, percent: f32, watched: bool| WatchProgress {
        media_id: "al:6033".into(),
        kind: MediaKind::Anime,
        title: "Kai".into(),
        season: Some(1),
        episode: Some(episode),
        position_secs: 14. * f64::from(percent),
        duration_secs: Some(1400.),
        percent,
        watched,
        last_played: chrono::Utc::now(),
    };
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    brain
        .db
        .upsert_watch_progress(&progress(2001, 100., true))
        .await
        .unwrap();
    let detail = tv.get(&path).await;
    assert_eq!(detail["units"][7]["progress"]["watched"], true, "{detail}");
    assert_eq!(detail["next_up"]["unit"], 2002);
    assert_eq!(detail["next_up"]["title"], "S02E02");

    // None of it counts as an episode of the part, watched or started.
    let mut row = progress(2002, 40., false);
    brain.db.upsert_watch_progress(&row).await.unwrap();
    row = progress(2, 100., true);
    brain.db.upsert_watch_progress(&row).await.unwrap();
    Library::stream(&brain);
    let detail = tv.get(&path).await;
    assert_eq!(detail["units"][8]["progress"]["percent"], 40., "{detail}");
    assert_eq!(detail["spine"][0]["watched_count"], 1, "{detail}");
    assert!(detail["spine"][0]["in_progress_unit"].is_null(), "{detail}");
}

/// *Hajime no Ippo: Rising* is the third season of one TMDb show, and a show of
/// its own. Files can be matched to either.
#[tokio::test]
async fn a_part_in_two_tmdb_shows_has_the_files_of_both() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Ippo", 42705);
    episodes(&lib, "Ippo", &[(1, 3), (2, 2), (3, 2)]);
    show(&lib, "Rising", 315288);
    lib.video(&path("Rising", 1, 3));
    let brain = lib.open().await;
    let first = part(&brain, "Ippo", 3, WorkStatus::Finished, 263).await;
    let second = part(
        &brain,
        "Ippo: New Challenger",
        2,
        WorkStatus::Finished,
        5258,
    )
    .await;
    let third = part(&brain, "Ippo: Rising", 3, WorkStatus::Finished, 19647).await;
    sequel(&brain, second, first).await;
    sequel(&brain, third, second).await;
    span(&brain, 42705, first, 1, 1, 3, 1).await;
    span(&brain, 42705, second, 2, 1, 2, 1).await;
    span(&brain, 42705, third, 3, 1, 3, 1).await;
    span(&brain, 315288, third, 1, 1, 3, 1).await;
    tmdb_seasons(&brain, 42705, "Ended", &[(1, 3), (2, 2), (3, 3)]).await;
    tmdb_seasons(&brain, 315288, "Ended", &[(1, 3)]).await;
    let tv = Client::new(&brain).await;
    let detail = tv.get(&format!("works/{first}")).await;
    let counts: Vec<_> = detail["spine"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["episode_count"].as_u64().unwrap())
        .collect();
    assert_eq!(counts, [3, 2, 3], "{detail}");
    assert_eq!(plays(&tv, "al:5258", 1, 2).await, "Ippo S02E02.mp4");
    assert_eq!(plays(&tv, "al:19647", 1, 1).await, "Ippo S03E01.mp4");
    assert_eq!(plays(&tv, "al:19647", 1, 3).await, "Rising S01E03.mp4");
}

fn unit_called(body: &Value, title: &str) -> u64 {
    let rows = rows(body);
    let found: Vec<_> = rows.iter().filter(|r| r.1.starts_with(title)).collect();
    assert_eq!(found.len(), 1, "{title}: {rows:?}");
    found[0].0
}

/// Whether the library has anything to play for a unit.
async fn owns(tv: &Client, media: &str, season: u16, unit: u64) -> bool {
    let request = json!({"media_id": media, "kind": "anime", "title": "Story",
        "season": season, "episode": unit, "unit": unit, "ids": {}});
    let found = tv.post("streams/resolve", request).await;
    found.to_string().contains(".mp4")
}

/// Both shows of one work have an `S00E01`, and a second season nobody lists.
#[tokio::test]
async fn files_of_two_linked_shows_keep_their_own_rows_and_bookmarks() {
    let lib = Library::new(LocalLibraryKind::Anime);
    for (folder, tmdb) in [("Main", 100), ("Spin", 200)] {
        // Each names its own IMDb title.
        lib.write(
            &format!("{folder}/tvshow.nfo"),
            format!(
                "<tvshow><title>{folder}</title><tmdbid>{tmdb}</tmdbid>\
                 <imdbid>tt0000{tmdb}</imdbid></tvshow>"
            ),
        );
        lib.video(&path(folder, 2, 1));
        lib.episode(
            &path(folder, 0, 1),
            &format!("<title>{folder} extra</title><season>0</season><episode>1</episode>"),
        );
    }
    lib.video(&path("Main", 1, 1));
    lib.video(&path("Spin", 1, 2));
    let brain = lib.open().await;
    let work = part(&brain, "Main", 3, WorkStatus::Finished, 7).await;
    brain
        .db
        .upsert_alias(&EntityAlias::new("imdb", "tv", "tt0000100", work))
        .await
        .unwrap();
    span(&brain, 100, work, 1, 1, 3, 1).await;
    span(&brain, 200, work, 1, 1, 3, 1).await;
    for tmdb in [100, 200] {
        tmdb_seasons(&brain, tmdb, "Ended", &[(1, 3)]).await;
    }
    let tv = Client::new(&brain).await;
    let specials = tv.get(&format!("works/{work}/units?scope=specials")).await;
    assert_eq!(
        rows(&specials),
        [
            (1, "Main extra".to_owned()),
            (10_001, "Spin extra".to_owned())
        ]
    );
    assert_eq!(plays(&tv, "al:7", 0, 1).await, "Main S00E01.mp4");
    assert_eq!(plays(&tv, "al:7", 0, 10_001).await, "Spin S00E01.mp4");
    brain
        .db
        .upsert_watch_progress(&WatchProgress {
            media_id: "al:7".into(),
            kind: MediaKind::Anime,
            title: "Main".into(),
            season: Some(0),
            episode: Some(10_001),
            position_secs: 1400.,
            duration_secs: Some(1400.),
            percent: 100.,
            watched: true,
            last_played: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let specials = tv.get(&format!("works/{work}/units?scope=specials")).await;
    assert!(specials["units"][0]["progress"].is_null(), "{specials}");
    assert_eq!(specials["units"][1]["progress"]["watched"], true);

    let page = tv.get(&format!("works/{work}/units")).await;
    let numbers: Vec<_> = rows(&page).iter().map(|r| r.0).collect();
    assert_eq!(numbers, [1, 2, 2001, 64_233], "{page}");
    assert_eq!(plays(&tv, "al:7", 1, 2001).await, "Main S02E01.mp4");
    assert_eq!(plays(&tv, "al:7", 1, 64_233).await, "Spin S02E01.mp4");
}

/// Resolving and playing a special asks for its host as the page does.
#[tokio::test]
async fn a_special_only_plays_from_the_part_that_lists_it() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Story", 4321);
    episodes(&lib, "Story", &[(1, 2), (2, 2)]);
    lib.episode(
        &path("Story", 0, 1),
        "<title>Bridge</title><season>0</season><episode>1</episode>\
         <airsbefore_season>2</airsbefore_season><airsbefore_episode>2</airsbefore_episode>",
    );
    lib.video(&path("Story", 0, 2));
    let brain = lib.open().await;
    let first = part(&brain, "Story", 2, WorkStatus::Finished, 1).await;
    let second = part(&brain, "Story 2", 2, WorkStatus::Finished, 2).await;
    sequel(&brain, second, first).await;
    span(&brain, 4321, first, 1, 1, 2, 1).await;
    span(&brain, 4321, second, 2, 1, 2, 1).await;
    tmdb_seasons(&brain, 4321, "Ended", &[(1, 2), (2, 2)]).await;
    let tv = Client::new(&brain).await;
    let specials = tv.get(&format!("works/{first}/units?scope=specials")).await;
    for (row, host) in [(0, first), (1, second)] {
        assert_eq!(specials["units"][row]["work_id"], host, "{specials}");
    }
    assert_eq!(plays(&tv, "al:2", 0, 1).await, "Story S00E01.mp4");
    assert_eq!(plays(&tv, "al:1", 0, 2).await, "Story S00E02.mp4");
    assert!(!owns(&tv, "al:1", 0, 1).await);
    assert!(!owns(&tv, "al:2", 0, 2).await);
    for (media, work, unit, ok) in [("al:1", first, 1, false), ("al:2", second, 1, true)] {
        let found =
            OwnedLookup::for_play(&brain, media, Some(work), Some(0), Some(unit), None).await;
        assert_eq!(found.is_ok(), ok, "{media}");
    }
}

/// `Story - 15` and `Story S01E15` are indexed under the same numbers.
#[tokio::test]
async fn a_bare_number_and_a_numbered_file_never_play_as_each_other() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Story", 4321);
    lib.video(&path("Story", 1, 1));
    lib.video("Story/Story - 15.mp4");
    lib.video(&path("Story", 1, 15));
    let brain = lib.open().await;
    let first = part(&brain, "Story", 12, WorkStatus::Finished, 1).await;
    let second = part(&brain, "Story 2", 12, WorkStatus::Finished, 2).await;
    sequel(&brain, second, first).await;
    span(&brain, 4321, first, 1, 1, 12, 1).await;
    span(&brain, 4321, second, 1, 13, 24, 1).await;
    tmdb_seasons(&brain, 4321, "Ended", &[(1, 24)]).await;
    let tv = Client::new(&brain).await;
    let page = tv.get(&format!("works/{first}/units")).await;
    assert_eq!(
        rows(&page),
        [(1, "Episode 1".to_owned()), (60_015, "E15".to_owned())]
    );
    let work = brain.db.get_work(first).await.unwrap().unwrap();
    for (work, unit, name) in [
        (work.clone(), 60_015, "Story - 15.mp4"),
        (
            brain.db.get_work(second).await.unwrap().unwrap(),
            3,
            "Story S01E15.mp4",
        ),
    ] {
        let media = format!("work:{}", work.work_id);
        let found = OwnedLookup::for_play(&brain, &media, None, Some(1), None, Some(unit))
            .await
            .unwrap()
            .unwrap();
        let files = found.local_files(&brain, MediaKind::Anime).await.unwrap();
        let names: Vec<_> = files.iter().map(super::filename).collect();
        assert_eq!(names, [name], "{unit}");
        assert_eq!(plays(&tv, &media, 1, unit.into()).await, name);
    }
}

/// A server cuts one season into two, and has a third episode under a bare
/// number as well. That one counts through, whatever the server's seasons.
#[tokio::test]
async fn a_server_s_bare_number_is_found_next_to_its_renumbered_seasons() {
    use velvet_db::adapters::{
        AdapterItem, AdapterItemUpdate, AdapterScope, AdapterUnit, AdapterVariant,
        AdapterVariantUpdate,
    };
    let brain = Library::new(LocalLibraryKind::Anime).open().await;
    let item = |name: &str, kind: &str, season, episode, abs_episode| AdapterItemUpdate {
        item: AdapterItem {
            videos: Vec::new(),
            item_uid: format!("adp:den:{name}"),
            adapter_id: "den".into(),
            upstream_id: name.into(),
            parent_upstream_id: None,
            media_kind: kind.into(),
            title: "Story".into(),
            norm_title: "story".into(),
            year: None,
            overview: String::new(),
            genres: vec![],
            runtime_mins: None,
            tmdb_id: Some(4321),
            imdb_id: None,
            tvdb_id: None,
            work_id: None,
            match_state: 1,
            poster_path: None,
            backdrop_path: None,
            landscape_path: None,
            clearlogo_path: None,
            poster_has_title: true,
            art_tag: None,
            date_added: None,
            missing_since: None,
            certification: None,
            library_keys: vec![],
        },
        units: vec![AdapterUnit {
            season,
            episode,
            abs_episode,
        }],
        variants: vec![AdapterVariantUpdate {
            variant: AdapterVariant {
                variant_uid: format!("adp:den:{name}:v"),
                item_uid: format!("adp:den:{name}"),
                adapter_id: "den".into(),
                locator_kind: "video".into(),
                locator_value: name.into(),
                filename: format!("{name}.mkv"),
                container: Some("mkv".into()),
                size_bytes: 1,
                duration_ms: None,
                bitrate_bps: None,
                revision: "1".into(),
                facts_hash: name.into(),
                missing_since: None,
            },
            sidecars: vec![],
            facts: None,
        }],
    };
    let updates = [
        item("Story S01E01", "anime", 1, 1, None),
        item("Story S01E02", "anime", 1, 2, None),
        item("Story S02E01", "anime", 2, 1, None),
        item("Story S02E02", "anime", 2, 2, None),
        item("Story - 03", "anime", 1, 3, Some(3)),
        // A film is never an episode, whatever the server says.
        item("Story S01E09", "movie", 1, 9, None),
    ];
    let scope = AdapterScope {
        adapter_id: "den".into(),
        kind: "jellyfin".into(),
        server_id: None,
        server_name: None,
        server_version: None,
        status: "ok".into(),
        last_sync_at: None,
        sync_ms: None,
        item_count: 0,
        matched_count: 0,
        unmatched_count: 0,
        libraries: vec![],
        library_entries: vec![],
        last_error: None,
        scope_key: String::new(),
    };
    let secret = velvet_plugins::AdapterSecret {
        url: "https://fixture.invalid".into(),
        enabled: true,
        ..Default::default()
    };
    brain
        .adapters
        .replace_configs(&[("den".to_owned(), secret)].into());
    let items = updates.iter().map(|u| u.item.item_uid.clone()).collect();
    let variants = updates
        .iter()
        .map(|u| u.variants[0].variant.variant_uid.clone())
        .collect();
    brain
        .db
        .publish_adapter_sync(&scope, &updates, &items, &variants, true)
        .await
        .unwrap();
    let work = part(&brain, "Story", 4, WorkStatus::Finished, 1).await;
    span(&brain, 4321, work, 1, 1, 4, 1).await;
    tmdb_seasons(&brain, 4321, "Ended", &[(1, 4)]).await;
    let work = brain.db.get_work(work).await.unwrap().unwrap();
    let numbering = crate::anime_numbering::WorkNumbering::load(&brain, &work)
        .await
        .unwrap();
    for (unit, names) in [
        (2, &["Story S01E02.mkv"][..]),
        (3, &["Story - 03.mkv", "Story S02E01.mkv"]),
        (4, &["Story S02E02.mkv"]),
    ] {
        let found = OwnedLookup::for_unit(Some(work.work_id), &numbering, unit).unwrap();
        let rows = found.adapter_rows(&brain, MediaKind::Anime).await.unwrap();
        let mut found: Vec<_> = rows.iter().map(|r| r.variant.filename.as_str()).collect();
        found.sort_unstable();
        assert_eq!(found, names, "{unit}");
    }
}

/// A file neither numbering reaches, and one whose own number is too long for
/// the usual scheme.
#[tokio::test]
async fn an_unmatched_episode_past_a_thousand_is_listed_and_plays() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Long", 37854);
    lib.video(&path("Long", 1, 1));
    lib.video(&path("Long", 1, 1015));
    let brain = lib.open().await;
    let work = part(&brain, "Long", 12, WorkStatus::Finished, 21).await;
    span(&brain, 37854, work, 1, 1, 12, 1).await;
    tmdb_seasons(&brain, 37854, "Ended", &[(1, 12)]).await;
    let tv = Client::new(&brain).await;
    let page = tv.get(&format!("works/{work}/units")).await;
    let unit = unit_called(&page, "S01E1015");
    assert!(unit >= 60_000, "{page}");
    assert_eq!(plays(&tv, "al:21", 1, unit).await, "Long S01E1015.mp4");
}

/// The schedule still says twelve, and a thirteenth is on disk. Another show
/// with the same IMDb id has more, and says nothing about this one.
#[tokio::test]
async fn an_owned_episode_past_the_schedule_is_listed_next_to_a_stream() {
    let lib = Library::new(LocalLibraryKind::Anime);
    for (folder, tmdb) in [("Airing", 77), ("Rival", 78)] {
        lib.write(
            &format!("{folder}/tvshow.nfo"),
            format!(
                "<tvshow><title>{folder}</title><tmdbid>{tmdb}</tmdbid>\
                 <imdbid>tt0000077</imdbid></tvshow>"
            ),
        );
    }
    lib.video(&path("Airing", 1, 13));
    lib.episode(
        &path("Airing", 0, 1),
        "<title>Closing</title><season>0</season><episode>1</episode>\
         <airsbefore_season>1</airsbefore_season><airsbefore_episode>99</airsbefore_episode>",
    );
    lib.video(&path("Rival", 1, 20));
    let brain = lib.open().await;
    Library::stream(&brain);
    let work = part(&brain, "Airing", 12, WorkStatus::Releasing, 3).await;
    brain
        .db
        .upsert_alias(&EntityAlias::new("imdb", "tv", "tt0000077", work))
        .await
        .unwrap();
    span(&brain, 77, work, 1, 1, 40, 1).await;
    tmdb_seasons(&brain, 77, "Returning Series", &[(1, 12)]).await;
    let tv = Client::new(&brain).await;
    let detail = tv.get(&format!("works/{work}?inline_specials=1")).await;
    assert_eq!(detail["total_units"], 14, "{detail}");
    let listed = rows(&detail);
    assert_eq!(listed[12].0, 13);
    assert_eq!(listed[13], (1, "Closing".to_owned()));
    assert_eq!(detail["units"][12]["is_aired"], true);
    let page = tv
        .get(&format!(
            "works/{work}/units?inline_specials=1&from=13&limit=5"
        ))
        .await;
    assert_eq!(rows(&page), listed[12..]);

    // Nor can the other show's file be looked up as an episode of this one.
    let record = brain.db.get_work(work).await.unwrap().unwrap();
    let numbering = crate::anime_numbering::WorkNumbering::load(&brain, &record)
        .await
        .unwrap();
    assert_eq!(numbering.listed(13).len(), 1);
    assert!(numbering.listed(20).is_empty());

    // Someone who may not use the library doesn't learn how far it goes.
    brain
        .db
        .store_profile(&kid(Some(vec![]), None))
        .await
        .unwrap();
    let hidden = velvet_db::viewer::scope(
        "profile:kid".into(),
        crate::anime::work_units_with_specials(&brain, work, 1, 100, true),
    );
    assert_eq!(hidden.await.unwrap().total, 12);
}

/// Files of a library that is no longer configured stay in the index, and are
/// no more on a page than in any player.
#[tokio::test]
async fn a_removed_library_says_nothing_about_a_work_s_length() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Airing", 77);
    lib.video(&path("Airing", 1, 13));
    let brain = lib.open().await;
    let work = part(&brain, "Airing", 12, WorkStatus::Releasing, 3).await;
    span(&brain, 77, work, 1, 1, 40, 1).await;
    let of = async |brain: &BrainState| {
        let work = brain.db.get_work(work).await.unwrap().unwrap();
        let numbering = crate::anime_numbering::WorkNumbering::load(brain, &work)
            .await
            .unwrap();
        (
            numbering.special(77, 1).unwrap().before,
            numbering.listed(13).len(),
        )
    };
    assert_eq!(of(&brain).await, (14, 1));
    // Removed while running. The index is cleaned up later.
    brain.local.libraries.write().unwrap().configs[0].id = "other".into();
    assert_eq!(of(&brain).await, (13, 0));
}

/// Nothing is known about TMDb's seasons until somebody asks.
#[tokio::test]
async fn seasons_tmdb_was_never_asked_about_are_loaded_or_left_unmatched() {
    for known in [true, false] {
        let app = axum::Router::new().route(
            "/tv/62715",
            axum::routing::get(move || async move {
                if known {
                    Ok(axum::Json(json!({"id": 62715, "status": "Ended",
                        "seasons": [{"season_number": 1, "episode_count": 7}]})))
                } else {
                    Err(axum::http::StatusCode::SERVICE_UNAVAILABLE)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let lib = Library::new(LocalLibraryKind::Anime);
        show(&lib, "Super", 62715);
        episodes(&lib, "Super", &[(1, 4), (2, 3)]);
        let brain = lib.restart(vec![lib.cfg.clone()], Some(&origin)).await;
        brain.scan_local_libraries().await.unwrap();
        brain
            .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
            .unwrap();
        let first = part(&brain, "Super", 7, WorkStatus::Finished, 1).await;
        span(&brain, 62715, first, 1, 1, 7, 1).await;
        // Without the seasons, this would take the file S02E01.
        let second = part(&brain, "Super 2", 3, WorkStatus::Finished, 2).await;
        span(&brain, 62715, second, 2, 1, 3, 1).await;
        let work = brain.db.get_work(first).await.unwrap().unwrap();
        let other = brain.db.get_work(second).await.unwrap().unwrap();
        let places = async |work| {
            let numbering = crate::anime_numbering::WorkNumbering::load(&brain, work)
                .await
                .unwrap();
            let names = async |unit| {
                let found = OwnedLookup::for_unit(None, &numbering, unit)?;
                let files = found.local_files(&brain, MediaKind::Anime).await.unwrap();
                files.first().map(|f| super::filename(f).to_owned())
            };
            (names(1).await, names(5).await)
        };
        let fifth = known.then(|| "Super S02E01.mp4".to_owned());
        assert_eq!(
            places(&work).await,
            (Some("Super S01E01.mp4".to_owned()), fifth)
        );
        assert_eq!(places(&other).await, (None, None), "{known}");
    }
}

/// *Cowboy Bebop*: 26 episodes, a film between two of them, and DVD extras.
#[tokio::test]
async fn split_specials_keep_only_placed_ones_between_the_episodes() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Bebop", 30991);
    episodes(&lib, "Bebop", &[(1, 4)]);
    lib.episode(
        &path("Bebop", 0, 1),
        "<title>The Movie</title><season>0</season><episode>1</episode>\
         <displayseason>1</displayseason><displayepisode>3</displayepisode>",
    );
    for n in 2..=5 {
        lib.episode(
            &path("Bebop", 0, n),
            &format!("<title>Trailer {n}</title><season>0</season><episode>{n}</episode>"),
        );
    }
    // Hosted by a season that doesn't exist.
    lib.episode(
        &path("Bebop", 0, 6),
        "<title>Lost</title><season>0</season><episode>6</episode>\
         <airsbefore_season>7</airsbefore_season>",
    );
    lib.video(&path("Bebop", 0, 9));
    let brain = lib.open().await;
    let work = part(&brain, "Bebop", 4, WorkStatus::Finished, 1).await;
    let later = part(&brain, "Bebop 2", 4, WorkStatus::Finished, 2).await;
    sequel(&brain, later, work).await;
    span(&brain, 30991, work, 1, 1, 4, 1).await;
    let tv = Client::new(&brain).await;
    let base = format!("works/{work}");
    for stream in [false, true] {
        if stream {
            Library::stream(&brain);
        }
        // What older clients get: everything in one list. Without an `.nfo`
        // the last one adds nothing to the full catalog.
        let all = tv.get(&format!("{base}?inline_specials=1")).await;
        assert_eq!(all["total_units"], if stream { 10 } else { 11 }, "{all}");
        assert_eq!(all["specials_count"], 7);

        let split = tv
            .get(&format!("{base}?inline_specials=1&split_specials=1"))
            .await;
        assert_eq!(split["total_units"], 5, "{split}");
        assert_eq!(split["specials_count"], 7);
        assert_eq!(rows(&split)[2], (1, "The Movie".to_owned()));
        assert_eq!(split["units"][2]["unit_kind"], "special");
        assert_eq!(rows(&split)[3].0, 3);
        let page = tv
            .get(&format!(
                "{base}/units?inline_specials=1&split_specials=1&from=3&limit=2"
            ))
            .await;
        assert_eq!(page["total"], 5);
        assert_eq!(rows(&page), rows(&split)[2..4]);
        let none = tv.get(&format!("{base}?split_specials=1")).await;
        assert_eq!(none["total_units"], 4);
        assert_eq!(none["specials_count"], 7);

        for query in ["scope=specials", "season=0", "scope=specials&season=0"] {
            let specials = tv.get(&format!("{base}/units?{query}&limit=100")).await;
            assert_eq!(specials["total"], 7, "{query}");
            let numbers: Vec<_> = rows(&specials).iter().map(|r| r.0).collect();
            assert_eq!(numbers, [1, 2, 3, 4, 5, 6, 9]);
        }
        // The same list from any part, and each says whose it is.
        let page = tv
            .get(&format!(
                "works/{later}/units?scope=specials&from=6&limit=5"
            ))
            .await;
        assert_eq!(page["total"], 7);
        assert_eq!(rows(&page).len(), 2);
        assert_eq!(page["units"][0]["work_id"], work);
        for bad in ["scope=extras", "season=1", "scope=specials&season=1"] {
            let (status, _) = tv
                .call(Method::GET, &format!("{base}/units?{bad}"), None)
                .await;
            assert_eq!(status, 400, "{bad}");
        }
    }
    assert_eq!(plays(&tv, "al:1", 0, 9).await, "Bebop S00E09.mp4");
}

/// A part only its extras are owned of still has a page to list them from.
#[tokio::test]
async fn split_specials_alone_keep_their_part() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Bebop", 30991);
    lib.video(&path("Bebop", 0, 2));
    let brain = lib.open().await;
    let work = part(&brain, "Bebop", 4, WorkStatus::Finished, 1).await;
    span(&brain, 30991, work, 1, 1, 4, 1).await;
    let tv = Client::new(&brain).await;
    let split = tv
        .get(&format!("works/{work}?inline_specials=1&split_specials=1"))
        .await;
    assert_eq!(split["total_units"], 0, "{split}");
    assert_eq!(split["specials_count"], 1);
    assert_eq!(split["spine"][0]["work_id"], work);
    let older = tv.get(&format!("works/{work}?inline_specials=1")).await;
    assert_eq!(older["total_units"], 1);
}

/// Session 1 is "Asteroid Blues", which TMDb has as episode 3.
async fn bebop(precedence: NfoPrecedence, lock: &str) -> (Library, Arc<BrainState>, i64) {
    let mut lib = Library::new(LocalLibraryKind::Anime);
    lib.cfg.nfo_precedence = precedence;
    show(&lib, "Bebop", 30991);
    for (n, title, aired) in [
        (1, "Asteroid Blues", "1998-10-24"),
        (2, "Stray Dog Strut", "1998-04-03"),
        // Listed nowhere, and without a date to go by.
        (3, "Session Zero", ""),
        // A translation, aired on the right day.
        (4, "La Valse", "1998-04-24"),
    ] {
        lib.episode(
            &path("Bebop", 1, n),
            &format!(
                "<season>1</season><episode>{n}</episode><title>{title}</title>\
                 <aired>{aired}</aired>{lock}"
            ),
        );
    }
    let brain = lib.open().await;
    brain
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    let work = part(&brain, "Bebop", 4, WorkStatus::Finished, 1).await;
    span(&brain, 30991, work, 1, 1, 4, 1).await;
    tmdb_seasons(&brain, 30991, "Ended", &[(1, 4)]).await;
    let episode = |n: u32, name: &str, day: &str| {
        json!({"season_number": 1, "episode_number": n, "name": name, "air_date": day,
            "overview": format!("About {name}."), "runtime": 24, "vote_average": 7.0 + f64::from(n) / 10.,
            "still_path": format!("/still{n}.jpg")})
    };
    brain
        .db
        .kv_set(
            "tmdb:tv:30991:s:1",
            &json!({"name": "Season 1", "episodes": [
                episode(1, "Stray Dog Strut", "1998-04-03"),
                episode(2, "Honky Tonk Women", "1998-04-10"),
                episode(3, "Asteroid Blues", "1998-10-23"),
                episode(4, "Waltz for Venus", "1998-04-24"),
            ]})
            .to_string(),
        )
        .await
        .unwrap();
    let mut card: velvet_proto::MediaItem = serde_json::from_value(json!({
        "id": "series:30991", "kind": "series", "title": "Bebop", "overview": "x", "genres": [],
        "palette": velvet_proto::AdaptivePalette::default(),
        "ids": {"tmdb": 30991, "imdb": "tt0213338"}
    }))
    .unwrap();
    card.poster_path = Some(format!("/api/v1/artwork/poster/{}.webp", "a".repeat(64)));
    brain.db.upsert_catalog_item(&card).await.unwrap();
    brain
        .db
        .kv_set("hydrated:series:30991", "v2:imdb")
        .await
        .unwrap();
    (lib, brain, work)
}

fn still(brain: &BrainState, n: u32) -> Option<String> {
    let url = format!("https://image.tmdb.org/t/p/w780/still{n}.jpg");
    brain
        .deferred_artwork_record(velvet_artwork::ArtworkVariant::Landscape, &url)
        .map(|(path, _)| path)
}

#[tokio::test]
async fn an_nfo_that_renumbers_episodes_brings_their_own_still_and_rating() {
    for (precedence, lock) in [
        (NfoPrecedence::Fallback, "<lockdata>true</lockdata>"),
        (NfoPrecedence::PreferNfo, ""),
    ] {
        let (_lib, brain, work) = bebop(precedence, lock).await;
        let tv = Client::new(&brain).await;
        let page = tv.get(&format!("works/{work}")).await;
        let want = [
            ("Asteroid Blues", "About Asteroid Blues.", Some(7.3)),
            ("Stray Dog Strut", "About Stray Dog Strut.", Some(7.1)),
            ("Session Zero", "", None),
            ("La Valse", "About Waltz for Venus.", Some(7.4)),
        ];
        let check = |ep: &Value, (title, overview, rating): (&str, &str, Option<f64>)| {
            assert_eq!(ep["title"], title, "{ep}");
            assert_eq!(ep["overview"], overview, "{ep}");
            let found = ep["rating"].as_f64().map(|r| (r * 10.).round() / 10.);
            assert_eq!(found, rating, "{ep}");
        };
        for (i, want) in want.into_iter().enumerate() {
            check(&page["units"][i], want);
        }
        assert_eq!(page["units"][0]["still_path"], json!(still(&brain, 3)));
        assert_eq!(page["units"][1]["still_path"], json!(still(&brain, 1)));
        assert!(page["units"][2]["still_path"].is_null());
        assert!(page["units"][2]["air_date"].is_null(), "{page}");
        assert_eq!(page["units"][3]["still_path"], json!(still(&brain, 4)));
        // Library only, then with every TMDb episode listed.
        for stream in [false, true] {
            if stream {
                Library::stream(&brain);
            }
            for path in ["series/30991", "series/30991/season/1"] {
                let page = tv.get(path).await;
                assert_eq!(page["episodes"].as_array().unwrap().len(), 4, "{page}");
                for (i, want) in want.into_iter().enumerate() {
                    check(&page["episodes"][i], want);
                }
                // Another episode's date and length, which the `.nfo` leaves out.
                let unknown = &page["episodes"][2];
                assert!(unknown["air_date"].is_null(), "{unknown}");
                assert!(unknown["runtime_mins"].is_null(), "{unknown}");
            }
        }
    }
    // TMDb's titles win: its numbers are right about its own episodes.
    let (_lib, brain, work) = bebop(NfoPrecedence::Fallback, "").await;
    let tv = Client::new(&brain).await;
    let page = tv.get(&format!("works/{work}")).await;
    assert_eq!(page["units"][0]["title"], "Stray Dog Strut");
    assert_eq!(page["units"][0]["still_path"], json!(still(&brain, 1)));
}

/// In IMDb's order, which is the sessions'.
const INTROS: &str = concat!(
    "imdb_id,is_movie,season,episode,segment,start_ms,end_ms,confidence,submission_count,updated_at\n",
    "tt0213338,f,1,1,intro,48000,138000,0.980,5,2026-12-20T00:00:00Z\n",
    "tt0213338,f,1,2,intro,0,91000,0.980,5,2026-12-20T00:00:00Z\n",
    "tt0213338,f,1,3,intro,57000,145000,0.980,5,2026-12-20T00:00:00Z\n",
    "tt0213338,f,1,4,intro,60000,150000,0.980,5,2026-12-20T00:00:00Z\n",
);

#[tokio::test]
async fn skip_intro_follows_the_nfo_or_stays_away() {
    let (lib, brain, work) = bebop(NfoPrecedence::Fallback, "<lockdata>true</lockdata>").await;
    drop(brain);
    let data = lib.dir.path().join("data");
    crate::segments::seed_introdb_snapshot_for_test(&data, INTROS, chrono::Utc::now());
    // IMDb counts sessions, as the files do.
    let brain = lib.open().await;
    brain
        .db
        .kv_set(
            "cinemeta:series:tt0213338",
            &json!([
                {"s": 1, "e": 1, "d": "1998-10-24", "n": "Asteroid Blues"},
                {"s": 1, "e": 2, "d": "1998-04-03", "n": "Stray Dog Strut"},
                {"s": 1, "e": 3, "d": "1998-04-10", "n": "Honky Tonk Women"},
                {"s": 1, "e": 4, "d": "1998-04-24", "n": "Waltz for Venus"},
            ])
            .to_string(),
        )
        .await
        .unwrap();
    let at = async |episode: u16| {
        let identity = crate::segments::local_identity(&brain, 30991, 1, episode).await;
        assert!(identity.is_some());
        crate::episode_map::resolve_episode_for_segments(
            &brain,
            "tt0213338",
            &crate::segments::TmdbEpisode {
                tmdb_id: 30991,
                season: 1,
                episode,
                identity,
            },
        )
        .await
        .map(|mapped| (mapped.season, mapped.episode))
    };
    assert_eq!(at(1).await, Some((1, 1)));
    assert_eq!(at(2).await, Some((1, 2)));
    assert_eq!(at(3).await, None);
    assert_eq!(at(4).await, Some((1, 4)));
    // TMDb's own first episode, without an `.nfo` to say otherwise.
    let plain = crate::segments::TmdbEpisode {
        tmdb_id: 30991,
        season: 1,
        episode: 1,
        identity: None,
    };
    let mapped = crate::episode_map::resolve_episode_for_segments(&brain, "tt0213338", &plain)
        .await
        .unwrap();
    assert_eq!((mapped.season, mapped.episode), (1, 2));

    let tv = Client::new(&brain).await;
    for path in ["series/30991/season/1/episode/", "works/"] {
        for (n, intro) in [
            (1, Some(48_000)),
            (2, Some(0)),
            (3, None),
            (4, Some(60_000)),
        ] {
            let path = if path == "works/" {
                format!("works/{work}/units/{n}/timeline")
            } else {
                format!("{path}{n}/segments")
            };
            let found = tv.get(&path).await;
            let start = found["segments"][0]["start_ms"].as_u64();
            assert_eq!(start, intro, "{path}: {found}");
        }
    }
}

/// Release Radar is hidden for what a viewer owns and has ended, on Details
/// opened from Continue Watching too.
#[tokio::test]
async fn media_details_say_what_is_owned_and_ended_like_their_pages() {
    let lib = Library::new(LocalLibraryKind::Mixed);
    show(&lib, "Bebop", 30991);
    lib.video(&path("Bebop", 1, 1));
    show(&lib, "Zone", 1918);
    lib.video(&path("Zone", 1, 1));
    show(&lib, "Airing", 77);
    lib.video(&path("Airing", 1, 1));
    let brain = lib.open().await;
    brain
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    for (tmdb, status) in [(1918, "Ended"), (77, "Returning Series"), (78, "Ended")] {
        tmdb_seasons(&brain, tmdb, status, &[(1, 1)]).await;
        brain
            .db
            .kv_set(
                &format!("tmdb:tv:{tmdb}:s:1"),
                r#"{"episodes":[{"season_number":1,"episode_number":1,"name":"One"}]}"#,
            )
            .await
            .unwrap();
        let mut card: velvet_proto::MediaItem = serde_json::from_value(json!({
            "id": format!("series:{tmdb}"), "kind": "series", "title": "Show", "overview": "x",
            "genres": [], "palette": velvet_proto::AdaptivePalette::default(),
            "ids": {"tmdb": tmdb, "imdb": format!("tt{tmdb:07}")}
        }))
        .unwrap();
        card.poster_path = Some(format!("/api/v1/artwork/poster/{}.webp", "a".repeat(64)));
        brain.db.upsert_catalog_item(&card).await.unwrap();
        brain
            .db
            .kv_set(&format!("hydrated:series:{tmdb}"), "v2:imdb")
            .await
            .unwrap();
    }
    let ended = part(&brain, "Bebop", 1, WorkStatus::Finished, 1).await;
    span(&brain, 30991, ended, 1, 1, 1, 1).await;
    // Owned, but a sequel is on its way.
    let going = part(&brain, "Airing", 1, WorkStatus::Finished, 2).await;
    span(&brain, 77, going, 1, 1, 1, 1).await;
    let next = part(&brain, "Airing 2", 1, WorkStatus::Upcoming, 3).await;
    sequel(&brain, next, going).await;
    part(&brain, "Unowned", 1, WorkStatus::Finished, 4).await;
    for media in ["al:1", "al:2", "al:4"] {
        crate::anime::hydrate_native_media_item(&brain, media)
            .await
            .unwrap();
    }
    let tv = Client::new(&brain).await;
    let of = |body: &Value| (body["owned"].clone(), body["ended"].clone());
    for (media, page, owned, over) in [
        ("al:1", "works/by-media/al:1", true, true),
        ("al:2", "works/by-media/al:2", true, false),
        ("al:4", "works/by-media/al:4", false, true),
        ("series:1918", "series/1918", true, true),
        ("series:77", "series/77", true, false),
        ("series:78", "series/78", false, true),
    ] {
        let card = tv.get(&format!("media/{media}")).await;
        assert_eq!(of(&card), (json!(owned), json!(over)), "{media}: {card}");
        let page = tv.get(page).await;
        assert_eq!(of(&page["item"]), of(&card), "{media}");
    }

    // A library this viewer can't use doesn't count, and gives nothing away.
    brain
        .db
        .store_profile(&kid(Some(vec![]), None))
        .await
        .unwrap();
    velvet_db::viewer::scope("profile:kid".into(), async {
        let (owned, over) = crate::anime::work_ownership(&brain, ended).await.unwrap();
        assert_eq!((owned, over), (false, Some(true)));
        let zone = crate::series::ShowId::Tmdb(1918);
        let (owned, over) = crate::series::show_ownership(&brain, &zone, &zone)
            .await
            .unwrap();
        assert_eq!((owned, over), (false, Some(true)));
    })
    .await;
}

/// The work was linked to the show of its third season first.
#[tokio::test]
async fn another_linked_show_never_moves_the_specials_already_there() {
    let lib = Library::new(LocalLibraryKind::Anime);
    for (folder, tmdb) in [("Third", 300), ("First", 100)] {
        show(&lib, folder, tmdb);
        lib.episode(
            &path(folder, 0, 1),
            &format!("<title>{folder} extra</title><season>0</season><episode>1</episode>"),
        );
    }
    let brain = lib.open().await;
    let work = part(&brain, "Third", 3, WorkStatus::Finished, 7).await;
    let specials = async |brain: &Arc<BrainState>| {
        let tv = Client::new(brain).await;
        rows(&tv.get(&format!("works/{work}/units?scope=specials")).await)
    };
    let unlink = async |brain: &Arc<BrainState>, tmdb: &str| {
        for alias in brain.db.get_aliases_for_work(work).await.unwrap() {
            if alias.external_id == tmdb {
                brain.db.delete_alias(alias.alias_id).await.unwrap();
            }
        }
    };
    let third = (1, "Third extra".to_owned());
    let first = (10_001, "First extra".to_owned());
    span(&brain, 300, work, 3, 1, 3, 1).await;
    assert_eq!(specials(&brain).await, std::slice::from_ref(&third));
    span(&brain, 100, work, 1, 1, 3, 1).await;
    let both = [third.clone(), first.clone()];
    assert_eq!(specials(&brain).await, both);
    // New spans replace the rows, and the older show has the newer one.
    unlink(&brain, "300").await;
    assert_eq!(specials(&brain).await, std::slice::from_ref(&first));
    span(&brain, 300, work, 3, 1, 2, 1).await;
    assert_eq!(specials(&brain).await, both);
    unlink(&brain, "100").await;
    assert_eq!(specials(&brain).await, [third]);
    let tv = Client::new(&brain).await;
    assert_eq!(plays(&tv, "al:7", 0, 1).await, "Third S00E01.mp4");
    assert!(!owns(&tv, "al:7", 0, 10_001).await);
}

/// The show has no card, and only the work knows its IMDb id.
#[tokio::test]
async fn a_work_s_imdb_id_finds_the_listing_its_files_follow() {
    let lib = Library::new(LocalLibraryKind::Anime);
    show(&lib, "Super", 62715);
    episodes(&lib, "Super", &[(1, 4), (2, 2)]);
    let brain = lib.open().await;
    let first = part(&brain, "Super", 6, WorkStatus::Finished, 1).await;
    let second = part(&brain, "Super 2", 6, WorkStatus::Finished, 2).await;
    sequel(&brain, second, first).await;
    span(&brain, 62715, first, 1, 1, 6, 1).await;
    span(&brain, 62715, second, 1, 7, 12, 1).await;
    tmdb_seasons(&brain, 62715, "Ended", &[(1, 12)]).await;
    brain
        .db
        .upsert_alias(&EntityAlias::new("imdb", "tv", "tt0062715", first))
        .await
        .unwrap();
    let tv = Client::new(&brain).await;
    let units = async |work: i64| -> Vec<u64> {
        let page = tv.get(&format!("works/{work}/units")).await;
        rows(&page).iter().map(|r| r.0).collect()
    };
    // Nothing says where the second season starts.
    assert_eq!(units(first).await, [1, 2, 3, 4, 2001, 2002]);
    let listed: Vec<_> = [(1, 4), (2, 3), (3, 5)]
        .iter()
        .flat_map(|&(s, n)| (1..=n).map(move |e| json!({"s": s, "e": e})))
        .collect();
    brain
        .db
        .kv_set("cinemeta:series:tt0062715", &json!(listed).to_string())
        .await
        .unwrap();
    assert_eq!(units(first).await, [1, 2, 3, 4, 5, 6]);
    assert_eq!(plays(&tv, "al:1", 1, 5).await, "Super S02E01.mp4");
    // Every part of the show numbers the files alike.
    lib.video(&path("Super", 2, 3));
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(units(first).await, [1, 2, 3, 4, 5, 6]);
    assert_eq!(units(second).await, [1]);
}

fn seen(media: &str, episode: u16, percent: f32) -> WatchProgress {
    WatchProgress {
        media_id: media.into(),
        kind: MediaKind::Anime,
        title: "Story".into(),
        season: Some(1),
        episode: Some(episode),
        position_secs: 14. * f64::from(percent),
        duration_secs: Some(1400.),
        percent,
        watched: percent > 90.,
        last_played: chrono::Utc::now(),
    }
}

/// What was watched is remembered under a number that is no episode's.
#[tokio::test]
async fn a_removed_extra_counts_for_nothing_airing_or_finished() {
    for status in [WorkStatus::Releasing, WorkStatus::Finished] {
        let lib = Library::new(LocalLibraryKind::Anime);
        show(&lib, "Story", 4321);
        episodes(&lib, "Story", &[(1, 2), (7, 2)]);
        lib.video("Story/Story - 15.mp4");
        let brain = lib.open().await;
        Library::stream(&brain);
        let work = part(&brain, "Story", 12, status, 1).await;
        span(&brain, 4321, work, 1, 1, 12, 1).await;
        tmdb_seasons(&brain, 4321, "Returning Series", &[(1, 12)]).await;
        if status == WorkStatus::Releasing {
            let next = velvet_proto::lenses::WorkSchedule {
                work_id: work,
                season: None,
                season_year: None,
                next_airing_at: None,
                next_episode: Some(12),
            };
            brain.db.upsert_work_schedules(&[next]).await.unwrap();
        }
        let counts = async |brain: &Arc<BrainState>| {
            let detail = Client::new(brain).await.get(&format!("works/{work}")).await;
            let part = &detail["spine"][0];
            (
                part["watched_count"].as_u64().unwrap(),
                part["in_progress_unit"].as_u64(),
                detail["next_up"]["unit"].as_u64(),
                detail["total_units"].as_u64().unwrap(),
            )
        };
        for (unit, percent) in [(7001, 100.), (7002, 40.), (1, 100.)] {
            brain
                .db
                .upsert_watch_progress(&seen("al:1", unit, percent))
                .await
                .unwrap();
        }
        let owned = counts(&brain).await;
        assert_eq!(owned.0, 1, "{status:?}");
        assert_eq!(owned.1, None, "{status:?}");
        // The files go, and the library stays.
        std::fs::remove_dir_all(lib.cfg.path.join("Story/Season 07")).unwrap();
        brain.scan_local_libraries().await.unwrap();
        assert_eq!(counts(&brain).await, (1, None, Some(2), 13), "{status:?}");
        drop(brain);
        // No library at all.
        let brain = lib.restart(vec![], None).await;
        Library::stream(&brain);
        assert!(!brain.has_local_libraries());
        assert_eq!(counts(&brain).await, (1, None, Some(2), 12), "{status:?}");
        // An episode past the schedule is still one.
        brain
            .db
            .upsert_watch_progress(&seen("al:1", 13, 100.))
            .await
            .unwrap();
        let more = if status == WorkStatus::Releasing {
            2
        } else {
            1
        };
        assert_eq!(counts(&brain).await.0, more, "{status:?}");
    }
}

/// On a break, a long run has no count and no next date.
#[tokio::test]
async fn a_long_run_without_a_known_length_keeps_its_count() {
    let brain = Library::new(LocalLibraryKind::Anime).open().await;
    Library::stream(&brain);
    let mut record = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Long");
    record.status = Some(WorkStatus::Releasing);
    let work = brain.db.create_work(&record).await.unwrap();
    span(&brain, 37854, work, 1, 1, 61, 1).await;
    span(&brain, 37854, work, 2, 1, 1100, 62).await;
    let media = format!("work:{work}");
    for unit in [1100, 5001] {
        brain
            .db
            .upsert_watch_progress(&seen(&media, unit, 100.))
            .await
            .unwrap();
    }
    let detail = Client::new(&brain)
        .await
        .get(&format!("works/{work}"))
        .await;
    assert_eq!(detail["spine"][0]["watched_count"], 1, "{detail}");
}

/// An addon that has one release of every episode it is asked for, and one of
/// a regular episode.
#[derive(Default)]
struct Releases(std::sync::Mutex<Vec<String>>);

impl velvet_plugins::HttpTransport for Releases {
    fn send(
        &self,
        req: velvet_plugins::OutboundRequest,
    ) -> futures::future::BoxFuture<'static, Result<velvet_plugins::OutboundResponse, String>> {
        let path = req.url.path().to_owned();
        let body = if path.ends_with("/manifest.json") {
            json!({"id": "test.releases", "name": "Releases", "version": "1.0.0",
                "resources": ["stream"], "types": ["series"], "idPrefixes": ["tt"], "catalogs": []})
        } else {
            let asked = path.rsplit('/').next().unwrap().replace("%3A", ":");
            let asked = asked.trim_end_matches(".json").to_owned();
            let mut parts = asked.split(':').skip(1).map(|n| n.parse::<u32>().unwrap());
            let (season, episode) = (parts.next().unwrap(), parts.next().unwrap());
            self.0.lock().unwrap().push(asked);
            let release = |name: String, digit: &str| {
                json!({"name": "1080p", "title": name, "infoHash": digit.repeat(40),
                    "behaviorHints": {"filename": format!("{name}.mkv")}})
            };
            json!({"streams": [
                release(format!("Spin.S{season:02}E{episode:02}.1080p.WEB-DL"), "a"),
                release("Spin.S01E01.1080p.WEB-DL".into(), "b"),
            ]})
        };
        Box::pin(async move {
            Ok(velvet_plugins::OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }
}

/// `SP01` of the second show is unit 10001, and `S00E01` to everyone else.
#[tokio::test]
async fn a_second_show_s_special_is_scraped_by_its_own_number_and_ids() {
    let lib = Library::new(LocalLibraryKind::Anime);
    let releases = Arc::new(Releases::default());
    let config = crate::BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: lib.dir.path().join("data"),
        plugins_dir: lib.dir.path().join("plugins"),
        secrets_path: lib.dir.path().join("secrets.toml"),
        builtin_scrapers: false,
        require_auth: false,
        ..Default::default()
    };
    let addon = velvet_plugins::AddonSecret {
        url: "https://releases.velvet.test/manifest.json".into(),
        ..Default::default()
    };
    let secrets = velvet_plugins::SecretConfig {
        addons: [("releases".to_owned(), addon)].into(),
        ..Default::default()
    };
    let brain = BrainState::new_with_plugin_transport(config, secrets, releases.clone())
        .await
        .unwrap();
    brain.initialize().await.unwrap();
    let brain = Arc::new(brain);
    let work = part(&brain, "Main", 3, WorkStatus::Finished, 7).await;
    let later = part(&brain, "Main 2", 3, WorkStatus::Finished, 8).await;
    sequel(&brain, later, work).await;
    for tmdb in [100, 200] {
        span(&brain, tmdb, work, 1, 1, 3, 1).await;
        let card = serde_json::from_value(json!({
            "id": format!("anime:{tmdb}"), "kind": "anime", "title": "Show", "overview": "x",
            "genres": [], "palette": velvet_proto::AdaptivePalette::default(),
            "ids": {"tmdb": tmdb, "imdb": format!("tt0000{tmdb}")}
        }))
        .unwrap();
        brain.db.upsert_catalog_item(&card).await.unwrap();
    }
    span(&brain, 200, later, 2, 1, 3, 1).await;
    let tv = Client::new(&brain).await;
    let scraped = async |media: &str, unit: u16| {
        releases.0.lock().unwrap().clear();
        let request = json!({"media_id": media, "kind": "anime", "title": "Main",
            "season": 0, "episode": unit, "unit": unit, "ids": {}});
        let found = tv.post("streams/resolve", request).await;
        let names: Vec<_> = found["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["filename"].as_str().unwrap().to_owned())
            .collect();
        (releases.0.lock().unwrap().clone(), names)
    };
    let release = |n: u16| vec![format!("Spin.S00E{n:02}.1080p.WEB-DL.mkv")];
    for (unit, asked, number) in [
        (1, "tt0000100:0:1", 1),
        (10_001, "tt0000200:0:1", 1),
        (10_012, "tt0000200:0:12", 12),
    ] {
        let found = scraped("al:7", unit).await;
        assert_eq!(found, (vec![asked.to_owned()], release(number)), "{unit}");
        // A torrent's files are picked by the same number.
        assert_eq!(
            brain.native_special_coords("al:7", unit).await,
            Some((0, number))
        );
    }
    // Listed by the other part, or for a show that isn't there.
    for (media, unit) in [("al:8", 1), ("al:7", 20_001)] {
        assert_eq!(scraped(media, unit).await, (vec![], vec![]), "{media}");
    }
}
