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
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    brain
        .db
        .upsert_watch_progress(&WatchProgress {
            media_id: "al:6033".into(),
            kind: MediaKind::Anime,
            title: "Kai".into(),
            season: Some(1),
            episode: Some(2001),
            position_secs: 1400.,
            duration_secs: Some(1400.),
            percent: 100.,
            watched: true,
            last_played: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let detail = tv.get(&path).await;
    assert_eq!(detail["units"][7]["progress"]["watched"], true, "{detail}");
    assert_eq!(detail["next_up"]["unit"], 2002);
    assert_eq!(detail["next_up"]["title"], "S02E02");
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
            "overview": format!("About {name}."), "vote_average": 7.0 + f64::from(n) / 10.,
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
