use std::collections::HashSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use chrono::{NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};
use velvet_plugins::SecretConfig;
use velvet_proto::{EpisodeItem, MediaKind, WatchProgress, WorkDomain};
use velvet_ranker::IdentityTier;

use super::*;
use crate::config::BrainConfig;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn toks(title: &str) -> Vec<String> {
    tokens_of(title)
}

// ---------------------------------------------------------------- parsing

#[test]
fn release_dates_parse_every_common_spelling() {
    for (text, want) in [
        ("WWE.RAW.2026.04.13.1080p.WEB.h264-HEEL", d(2026, 4, 13)),
        ("WWE Raw 2026-04-13 720p", d(2026, 4, 13)),
        ("WWE_Raw_2026_04_13_HDTV", d(2026, 4, 13)),
        ("WWE Raw 2026 04 13 WEB", d(2026, 4, 13)),
        ("WWE.Raw.20260413.WEB", d(2026, 4, 13)),
        ("AEW Dynamite 19 Apr 2026 1080p", d(2026, 4, 19)),
        ("AEW Dynamite 19th April 2026", d(2026, 4, 19)),
        ("AEW.Dynamite.Apr.19.2026.WEB", d(2026, 4, 19)),
        ("AEW Dynamite April 19, 2026", d(2026, 4, 19)),
        ("SmackDown.Sept.5.2025.WEB", d(2025, 9, 5)),
    ] {
        assert_eq!(extract_release_dates(text), vec![want], "{text}");
    }
    assert!(extract_release_dates("WWE.Raw.S33E15.1080p.WEB.x264").is_empty());
    assert!(
        extract_release_dates("Movie.2024.1080p.WEB").is_empty(),
        "a bare year is not a date"
    );
    assert!(
        extract_release_dates("WWE.Raw.2026.13.04").is_empty(),
        "YYYY.DD.MM is never guessed"
    );
    assert!(
        extract_release_dates("Mayhem 5 2026").is_empty(),
        "`mayhem` is not May"
    );
    assert!(
        extract_release_dates("Raw 2026 4 5 x").len() == 1,
        "a spaced numeric triple is a date"
    );
    assert_eq!(
        extract_release_dates("Raw 2026.04.13 / 2026.04.13 / 2026-04-20"),
        vec![d(2026, 4, 13), d(2026, 4, 20)]
    );
}

#[test]
fn traps_match_whole_tokens_and_the_requested_title_exempts_them() {
    let raw = toks("WWE Raw");
    for trap in [
        "WWE.Raw.Pre-Show.2026.04.13",
        "WWE Raw Preshow 2026 04 13",
        "WrestleMania.41.Kickoff.2025.04.19",
        "WrestleMania 41 Kick-Off",
        "WWE Countdown to WrestleMania",
        "WWE Raw Highlights 2026.04.13",
        "WWE Raw Recap",
        "WWE.Raw.Post.Show.2026",
        "WWE Raw Postshow",
        "WrestleMania 41 Press Conference",
        "WrestleMania 41 Presser",
        "WWE Raw Watch Along",
        "WWE Best Of Raw 2026",
        "WWE Top 10 Raw Moments",
        "WWE Raw Full Match Cena vs Orton",
        "WWE.Raw.Talk.2026.04.13",
        "WWE Talking Smack 2026 04 13",
        "WWEs The Bump 2026.04.15",
    ] {
        assert!(is_wrestling_trap(trap, &raw), "{trap}");
    }
    for clean in [
        "WWE.RAW.2026.04.13.1080p.WEB.h264-HEEL",
        "WWE Raw Recapped Edition", // `recapped` is not the token `recap`
        "WWE Raw Kickoffs",
        "Showtime Raw 2026",
        "WWE Raw Bump N Grind", // `bump` without `the`
    ] {
        assert!(!is_wrestling_trap(clean, &raw), "{clean}");
    }
    // The requested title names the phrase: not a trap.
    assert!(!is_wrestling_trap(
        "WWEs The Bump 2026.04.15",
        &toks("WWE's The Bump")
    ));
    assert!(!is_wrestling_trap(
        "WWE Raw Talk 2026.04.13",
        &toks("Raw Talk")
    ));
    assert!(is_wrestling_trap(
        "WWE Raw Talk 2026.04.13",
        &toks("WWE Raw")
    ));
}

#[test]
fn nights_are_read_in_every_spelling() {
    assert_eq!(night_of("WrestleMania.41.Night.1.2025.04.19"), Some(1));
    assert_eq!(night_of("WrestleMania 41 Night Two 1080p"), Some(2));
    assert_eq!(night_of("WrestleMania.XL.Night2.WEB"), Some(2));
    assert_eq!(night_of("WrestleMania 41 Saturday"), None);
    assert_eq!(night_of("Nightmare on Elm Street 1"), None);
}

// ---------------------------------------------------------------- identity

#[test]
fn date_within_one_day_is_exact_and_two_days_off_is_ambiguous() {
    let raw = WrestlingTarget::new(Some(d(2026, 4, 13)), None, "WWE Raw");
    let id = |name: &str| raw.identity(name, None);
    assert_eq!(
        id("WWE.RAW.2026.04.13.1080p.WEB"),
        Some(IdentityTier::Exact)
    );
    // US-ET Monday night is already Tuesday in UTC.
    assert_eq!(
        id("WWE.RAW.2026.04.14.1080p.WEB"),
        Some(IdentityTier::Exact)
    );
    assert_eq!(
        id("WWE.RAW.2026.04.12.1080p.WEB"),
        Some(IdentityTier::Exact)
    );
    assert_eq!(
        id("WWE.RAW.2026.04.15.1080p.WEB"),
        Some(IdentityTier::Ambiguous)
    );
    assert_eq!(
        id("WWE.RAW.2026.04.06.1080p.WEB"),
        Some(IdentityTier::Ambiguous),
        "last week's episode"
    );
    // No date: the generic rules decide.
    assert_eq!(id("WWE.Raw.1080p.WEB"), None);
    // Date wins over a disagreeing or missing SxxEyy.
    assert_eq!(
        id("WWE.Raw.S01E01.2026.04.13.WEB"),
        Some(IdentityTier::Exact)
    );
    // The filename is read too.
    assert_eq!(
        raw.identity("WWE Raw [1080p]", Some("WWE.Raw.2026.04.13.mkv")),
        Some(IdentityTier::Exact)
    );
}

#[test]
fn traps_are_vetoed_even_on_the_right_date() {
    let raw = WrestlingTarget::new(Some(d(2026, 4, 13)), None, "WWE Raw");
    assert_eq!(
        raw.identity("WWE.Raw.Pre-Show.2026.04.13.WEB", None),
        Some(IdentityTier::Ambiguous)
    );
    assert_eq!(
        raw.identity("WWE.Raw.Talk.2026.04.13.WEB", None),
        Some(IdentityTier::Ambiguous)
    );
    // Exempted by the requested title itself.
    let talk = WrestlingTarget::new(Some(d(2026, 4, 13)), None, "Raw Talk");
    assert_eq!(
        talk.identity("WWE.Raw.Talk.2026.04.13.WEB", None),
        Some(IdentityTier::Exact)
    );
}

#[test]
fn the_wrong_night_is_vetoed() {
    let n1 = WrestlingTarget::new(Some(d(2025, 4, 19)), Some(1), "WrestleMania 41 Night 1");
    assert_eq!(
        n1.identity("WWE.WrestleMania.41.Night.2.2025.04.20.WEB", None),
        Some(IdentityTier::Ambiguous)
    );
    assert_eq!(
        n1.identity("WWE.WrestleMania.41.Night.2.1080p", None),
        Some(IdentityTier::Ambiguous)
    );
    assert_eq!(
        n1.identity("WWE.WrestleMania.41.Night.1.2025.04.20.WEB", None),
        Some(IdentityTier::Exact),
        "rollover"
    );
    assert_eq!(n1.identity("WWE.WrestleMania.41.Night.1.1080p", None), None);
    // A nightless name must carry the night's exact date (the next day is the other night).
    assert_eq!(
        n1.identity("WWE.WrestleMania.41.2025.04.19.WEB", None),
        Some(IdentityTier::Exact)
    );
    assert_eq!(
        n1.identity("WWE.WrestleMania.41.2025.04.20.WEB", None),
        Some(IdentityTier::Ambiguous)
    );
}

#[test]
fn label_and_filename_are_judged_separately_and_either_can_veto() {
    let raw = WrestlingTarget::new(Some(d(2026, 4, 13)), None, "WWE Raw");
    // A matching label never masks a filename from another week.
    assert_eq!(
        raw.identity(
            "WWE.Raw.2026.04.13.1080p.WEB",
            Some("WWE.Raw.2026.04.06.1080p.WEB.mkv")
        ),
        Some(IdentityTier::Ambiguous)
    );
    // ... nor the other way round.
    assert_eq!(
        raw.identity(
            "WWE.Raw.2026.04.06.1080p.WEB",
            Some("WWE.Raw.2026.04.13.mkv")
        ),
        Some(IdentityTier::Ambiguous)
    );
    // Rollover spellings on both sides still agree.
    assert_eq!(
        raw.identity(
            "WWE.Raw.2026.04.13.1080p.WEB",
            Some("WWE.Raw.2026.04.14.mkv")
        ),
        Some(IdentityTier::Exact)
    );
    // A trap in the filename alone vetoes.
    assert_eq!(
        raw.identity(
            "WWE.Raw.2026.04.13.1080p.WEB",
            Some("WWE.Raw.Pre-Show.2026.04.13.mkv")
        ),
        Some(IdentityTier::Ambiguous)
    );

    let n1 = WrestlingTarget::new(Some(d(2025, 4, 19)), Some(1), "WrestleMania 41 Night 1");
    // Label says Night 1 on the right date, the file is Night 2.
    assert_eq!(
        n1.identity(
            "WWE.WrestleMania.41.Night.1.2025.04.19.WEB",
            Some("WWE.WrestleMania.41.Night.2.mkv")
        ),
        Some(IdentityTier::Ambiguous)
    );
    // Label is nightless and right, the file carries the other night's date.
    assert_eq!(
        n1.identity(
            "WWE.WrestleMania.41.2025.04.19.WEB",
            Some("WWE.WrestleMania.41.2025.04.20.mkv")
        ),
        Some(IdentityTier::Ambiguous)
    );
    // Label names Night 1, the file is nightless with the night's date.
    assert_eq!(
        n1.identity(
            "WWE.WrestleMania.41.Night.1.1080p",
            Some("wm41.2025.04.19.mkv")
        ),
        Some(IdentityTier::Exact)
    );
}

#[test]
fn a_two_night_event_release_with_neither_night_nor_date_is_never_autoplayed() {
    let n2 = WrestlingTarget::new(Some(d(2025, 4, 20)), Some(2), "WrestleMania 41 Night 2");
    assert_eq!(
        n2.identity("WWE.WrestleMania.41.1080p.WEB.h264", None),
        Some(IdentityTier::Ambiguous)
    );
    assert_eq!(
        n2.identity("WrestleMania 41", Some("wm41.1080p.mkv")),
        Some(IdentityTier::Ambiguous)
    );
    // An explicit matching night with no date leaves it to the generic rules.
    assert_eq!(n2.identity("WWE.WrestleMania.41.Night.2.1080p", None), None);
    // Even without an air date a nightless, dateless name stays ambiguous.
    let undated = WrestlingTarget::new(None, Some(2), "WrestleMania 41 Night 2");
    assert_eq!(
        undated.identity("WWE.WrestleMania.41.1080p", None),
        Some(IdentityTier::Ambiguous)
    );
    // A one-night event without a date is still for the generic rules.
    let one = WrestlingTarget::new(Some(d(2025, 8, 2)), None, "SummerSlam");
    assert_eq!(one.identity("WWE.SummerSlam.1080p.WEB", None), None);
}

#[test]
fn disabled_section_blocks_provider_fetches_for_registry_titles_only() {
    let show = WEEKLY_SHOWS[0].tmdb;
    let event = EVENTS[0].tmdb;
    assert!(provider_blocked(
        false,
        &format!("series:{show}"),
        MediaKind::Series,
        None
    ));
    assert!(provider_blocked(
        false,
        "work:9",
        MediaKind::Series,
        Some(show)
    ));
    assert!(provider_blocked(
        false,
        &format!("movie:{event}"),
        MediaKind::Movie,
        Some(event)
    ));
    assert!(!provider_blocked(
        true,
        &format!("series:{show}"),
        MediaKind::Series,
        Some(show)
    ));
    assert!(!provider_blocked(
        false,
        "series:1399",
        MediaKind::Series,
        Some(1399)
    ));
    assert!(show_fetch_blocked(false, show));
    assert!(!show_fetch_blocked(true, show));
    assert!(!show_fetch_blocked(false, 1399));
}

#[test]
fn wrestling_events_project_as_movies_and_shows_as_series() {
    let mut event = velvet_proto::WorkRecord::new(
        EntityKind::Special,
        WorkDomain::Wrestling,
        "WrestleMania 41 Night 1",
    );
    assert!(crate::connections::plays_as_movie(&event));
    event.domain = WorkDomain::Anime;
    assert!(
        !crate::connections::plays_as_movie(&event),
        "an anime special is not a wrestling event"
    );
    let show = velvet_proto::WorkRecord::new(EntityKind::Series, WorkDomain::Wrestling, "WWE Raw");
    assert!(!crate::connections::plays_as_movie(&show));
    let film = velvet_proto::WorkRecord::new(EntityKind::Movie, WorkDomain::Movie, "Heat");
    assert!(crate::connections::plays_as_movie(&film));
}

#[test]
fn episode_identity_branches_for_wrestling_and_leaves_tv_and_anime_untouched() {
    let target = WrestlingTarget::new(Some(d(2026, 4, 13)), None, "WWE Raw");
    let wanted = [(34, 15)];
    let with =
        |name: &str| crate::episode_identity(name, None, &wanted, MediaKind::Series, Some(&target));
    assert_eq!(with("WWE.Raw.S34E99.2026.04.13.WEB"), IdentityTier::Exact);
    assert_eq!(
        with("WWE.Raw.S34E15.2026.04.20.WEB"),
        IdentityTier::Ambiguous
    );
    assert_eq!(
        with("WWE.Raw.Recap.S34E15.2026.04.13"),
        IdentityTier::Ambiguous
    );
    assert_eq!(
        with("WWE.Raw.S34E15.WEB"),
        IdentityTier::Exact,
        "no date: SxxEyy rules"
    );
    // TV and anime ranking without a wrestling target is exactly as before.
    for (name, kind, want) in [
        ("Show.S01E03.1080p", MediaKind::Series, IdentityTier::Exact),
        (
            "Show.S01E04.1080p",
            MediaKind::Series,
            IdentityTier::Ambiguous,
        ),
        (
            "Show.2026.04.13.Pre-Show.1080p",
            MediaKind::Series,
            IdentityTier::Plausible,
        ),
        ("Show.S01E04", MediaKind::Anime, IdentityTier::Plausible),
    ] {
        assert_eq!(
            crate::episode_identity(name, None, &[(1, 3)], kind, None),
            want,
            "{name}"
        );
    }
}

// ---------------------------------------------------------------- registry

#[test]
fn registry_ids_are_unique_and_well_formed() {
    let mut tmdb_tv = HashSet::new();
    for show in WEEKLY_SHOWS {
        assert!(tmdb_tv.insert(show.tmdb), "{}", show.title);
        assert!(show.imdb.starts_with("tt") && show.imdb[2..].bytes().all(|b| b.is_ascii_digit()));
    }
    let raw = weekly_show_by_tmdb(4656).unwrap();
    assert_eq!((raw.imdb, raw.weekday), ("tt0185103", Weekday::Mon));
    assert_eq!(weekly_show_by_tmdb(1549).unwrap().imdb, "tt0227972");
    assert_eq!(weekly_show_by_tmdb(31991).unwrap().imdb, "tt1601141");
    assert_eq!(weekly_show_by_tmdb(91555).unwrap().imdb, "tt10691888");
    assert_eq!(weekly_show_by_tmdb(226687).unwrap().imdb, "tt27776045");
    assert_eq!(weekly_show_by_tmdb(4638).unwrap().imdb, "tt0421463");
    let mut tmdb_movie = HashSet::new();
    for event in EVENTS {
        assert!(tmdb_movie.insert(event.tmdb), "{}", event.title);
        let _ = event.date();
        if let Some(n) = event.night {
            let other = EVENTS.iter().find(|e| {
                e.slug != event.slug
                    && e.imdb == event.imdb
                    && e.night == Some(3 - n)
                    && e.promotion == event.promotion
            });
            assert!(
                other.is_some() || event.imdb.is_none(),
                "{} has no other night",
                event.title
            );
            assert!(
                event.title.contains(&format!("Night {n}")),
                "{}",
                event.title
            );
        }
    }
    assert!(EVENTS.iter().any(|e| e.slug.starts_with("wrestlemania")));
    assert!(EVENTS.iter().any(|e| e.slug.starts_with("royal-rumble")));
    assert!(EVENTS.iter().any(|e| e.slug.starts_with("summerslam")));
    assert!(EVENTS.iter().any(|e| e.slug.starts_with("all-in")));
    assert!(
        EVENTS
            .iter()
            .any(|e| e.slug.starts_with("double-or-nothing"))
    );
    assert!(EVENTS.iter().any(|e| e.slug.starts_with("wrestle-kingdom")));
}

#[test]
fn media_ids_and_cards_are_recognized() {
    for id in [
        "series:4656",
        "show:4656",
        "tv:4656",
        "tmdb:tv:4656",
        "movie:1285198",
        "tmdb:movie:1285198",
        "tt0185103",
        "imdb:tt0227972",
    ] {
        assert!(is_wrestling_media_id(id), "{id}");
    }
    for id in [
        "series:1399",
        "movie:4656",
        "series:1285198",
        "work:12",
        "tt0944947",
    ] {
        assert!(!is_wrestling_media_id(id), "{id}");
    }
    let mut card = show_card(&WEEKLY_SHOWS[0]);
    assert!(is_wrestling_item(&card));
    card.id = "series:999999".into();
    card.ids = Default::default();
    card.genres.clear();
    card.title = "WWE: Unreal".into();
    assert!(is_wrestling_item(&card), "promotion-branded title");
    card.title = "The Wrestler".into();
    assert!(!is_wrestling_item(&card));
    card.title = "Twenty Two".into();
    assert!(!is_wrestling_item(&card));
    // A cached `work:<id>` card of a wrestling work carries the genre marker.
    card.id = "work:77".into();
    card.genres = vec![GENRE.into()];
    assert!(is_wrestling_item(&card), "genre-marked work card");
    let hop = |name: &str| {
        EntityHop::new(
            velvet_proto::ConnectionRole::ProducedBy,
            velvet_proto::EdgeNodeKind::Studio,
            "x",
            name,
            3,
        )
    };
    assert!(is_promotion_entity(&hop("WWE")));
    assert!(is_promotion_entity(&hop("All Elite Wrestling")));
    assert!(!is_promotion_entity(&hop("A24")));
}

// ---------------------------------------------------------------- spoiler-safe lists

fn ep(season: u16, episode: u16, air: Option<&str>) -> EpisodeItem {
    EpisodeItem {
        display_season: None,
        season,
        episode,
        title: format!("Spoiler: champion crowned in episode {episode}"),
        overview: "Main event ends with a shocking title change.".into(),
        air_date: air.map(str::to_string),
        runtime_mins: Some(180),
        rating: None,
        still_path: Some("/api/v1/artwork/landscape/finish.jpg".into()),
        progress: None,
    }
}

fn progress(percent: f32, watched: bool, minute: u32) -> WatchProgress {
    WatchProgress {
        media_id: "series:4656".into(),
        kind: MediaKind::Series,
        title: "WWE Raw".into(),
        season: None,
        episode: None,
        position_secs: f64::from(percent) * 60.0,
        duration_secs: Some(10_800.0),
        percent,
        watched,
        last_played: Utc.with_ymd_and_hms(2026, 4, 20, 12, minute, 0).unwrap(),
    }
}

#[test]
fn episodes_are_newest_first_neutral_and_redacted() {
    let raw = weekly_show_by_tmdb(4656).unwrap();
    let mut episodes = vec![
        ep(34, 1, Some("2026-01-05")),
        ep(34, 15, Some("2026-04-13")),
        ep(34, 14, Some("2026-04-06")),
        ep(34, 16, Some("2026-04-20")),
        ep(34, 17, Some("2026-04-27")), // not aired yet
        ep(34, 99, None),
    ];
    present_episodes(raw, &mut episodes, d(2026, 4, 21));
    let order: Vec<u16> = episodes.iter().map(|e| e.episode).collect();
    assert_eq!(
        order,
        vec![16, 15, 14, 1, 99],
        "air_date DESC, unaired dropped, undated last"
    );
    assert_eq!(episodes[0].title, "Raw \u{00b7} Mon 20 Apr 2026");
    assert_eq!(episodes[1].title, "Raw \u{00b7} Mon 13 Apr 2026");
    assert_eq!(episodes[4].title, "Raw \u{00b7} Episode 99");
    for e in &episodes {
        assert!(e.overview.is_empty(), "overview redacted");
        assert!(e.still_path.is_none(), "still redacted");
        assert!(!e.title.to_lowercase().contains("champion"));
    }
    // Same-day ties: the higher episode first.
    let mut tie = vec![ep(34, 3, Some("2026-04-13")), ep(34, 4, Some("2026-04-13"))];
    present_episodes(raw, &mut tie, d(2026, 4, 21));
    assert_eq!(
        tie.iter().map(|e| e.episode).collect::<Vec<_>>(),
        vec![4, 3]
    );
}

#[test]
fn seasons_sort_newest_first_with_specials_last() {
    let mut seasons = vec![0u16, 1, 33, 2, 34];
    sort_seasons_newest_first(&mut seasons, |s| *s);
    assert_eq!(seasons, vec![34, 33, 2, 1, 0]);
}

#[test]
fn next_up_resumes_or_takes_the_newest_unwatched_never_the_first_ever_episode() {
    let raw = weekly_show_by_tmdb(4656).unwrap();
    let mut episodes = vec![
        ep(1, 1, Some("1993-01-11")),
        ep(34, 14, Some("2026-04-06")),
        ep(34, 15, Some("2026-04-13")),
        ep(34, 16, Some("2026-04-20")),
    ];
    present_episodes(raw, &mut episodes, d(2026, 4, 21));
    // Nothing watched: the newest aired episode, not 1993's S01E01.
    let pick = next_up(&episodes).unwrap();
    assert_eq!((pick.season, pick.episode, pick.is_resume), (34, 16, false));
    // Newest watched: the newest unwatched.
    episodes[0].progress = Some(progress(100.0, true, 0));
    let pick = next_up(&episodes).unwrap();
    assert_eq!((pick.season, pick.episode), (34, 15));
    // An in-progress episode resumes (the most recently played one).
    episodes[2].progress = Some(progress(40.0, false, 5));
    episodes[1].progress = Some(progress(20.0, false, 9));
    let pick = next_up(&episodes).unwrap();
    assert_eq!((pick.episode, pick.is_resume), (15, true));
    assert_eq!(pick.title, "Raw \u{00b7} Mon 13 Apr 2026");
    assert!(next_up(&[]).is_none());
}

#[test]
fn weekly_resume_keeps_imported_positions_without_a_runtime() {
    let mut episodes = vec![ep(34, 9, None), ep(34, 8, None)];
    episodes[1].progress = Some(WatchProgress {
        position_secs: 600.0,
        duration_secs: None,
        ..progress(0.0, false, 5)
    });
    let pick = next_up(&episodes).unwrap();
    assert_eq!(
        (pick.episode, pick.resume_secs, pick.is_resume),
        (8, 600.0, true)
    );
    episodes[1].progress = Some(progress(95.0, false, 9));
    let pick = next_up(&episodes).unwrap();
    assert_eq!((pick.episode, pick.is_resume), (9, false));
}

#[test]
fn wrestling_timelines_always_suppress_up_next() {
    let plain = velvet_proto::EpisodeSegmentsResponse {
        outro_start_ms: Some(10_000_000),
        ..Default::default()
    };
    assert!(!plain.suppress_up_next);
    let guarded = crate::segments::wrestling_guard(plain);
    assert!(guarded.suppress_up_next);
    assert_eq!(guarded.outro_start_ms, None);
}

#[test]
fn feeds_and_discovery_cover_this_week_promotions_and_events() {
    let catalog = discovery_catalog();
    assert!(
        catalog
            .categories
            .iter()
            .all(|c| c.section == SECTION && is_wrestling_feed(&c.id))
    );
    let groups: HashSet<&str> = catalog
        .categories
        .iter()
        .map(|c| c.group.as_str())
        .collect();
    assert_eq!(
        groups,
        HashSet::from(["this_week", "promotion", "show", "event"])
    );
    for p in Promotion::ALL {
        assert!(
            catalog
                .categories
                .iter()
                .any(|c| c.group == "promotion" && c.label == p.label())
        );
    }
    for c in &catalog.categories {
        assert!(feed_cards(&c.id, d(2026, 4, 21)).is_some(), "{}", c.id);
    }
    // Monday: Raw aired today and leads This Week.
    let (_, week) = feed_cards("wrestling_this_week", d(2026, 4, 20)).unwrap();
    assert_eq!(week[0].id, "series:4656");
    // WrestleMania weekend: both nights lead This Week, Night 2 first.
    let (_, wm) = feed_cards("wrestling_this_week", d(2025, 4, 21)).unwrap();
    assert_eq!(&wm[0].id, "movie:1285199");
    assert_eq!(&wm[1].id, "movie:1285198");
    let (_, events) = feed_cards("wrestling_events", d(2026, 12, 3)).unwrap();
    assert!(
        events.windows(2).all(|w| w[0].premiered >= w[1].premiered),
        "events newest first"
    );
    assert!(feed_cards("wrestling_bogus", d(2026, 4, 20)).is_none());
    assert!(is_wrestling_feed("history_wrestling") && is_wrestling_feed("trending_wrestling"));
    assert!(!is_wrestling_feed("trending_tv") && !is_wrestling_feed("history_tv"));
}

#[test]
fn registry_evidence_is_wrestling_domain_only() {
    let works = registry_evidence(d(2026, 12, 3));
    assert_eq!(works.len(), WEEKLY_SHOWS.len() + EVENTS.len());
    assert!(works.iter().all(|w| w.domain == WorkDomain::Wrestling));
    assert!(
        works
            .iter()
            .filter(|w| w.kind == EntityKind::Series)
            .count()
            == WEEKLY_SHOWS.len()
    );
    assert!(
        works
            .iter()
            .filter(|w| w.kind == EntityKind::Special)
            .count()
            == EVENTS.len()
    );
}

// ---------------------------------------------------------------- HTTP: zero leakage

fn anime_film() -> velvet_proto::lenses::WorkEvidence {
    velvet_proto::lenses::WorkEvidence {
        ids: velvet_proto::lenses::EvidenceIds {
            anilist: Some(1),
            ..Default::default()
        },
        kind: EntityKind::Movie,
        domain: WorkDomain::Anime,
        title: "Spirited Away".into(),
        titles: vec![],
        year: Some(2001),
        runtime_mins: Some(125),
        episode_count: None,
        status: None,
        season: None,
        season_year: None,
        next_airing_at: None,
        next_airing_episode: None,
        original_language: None,
        overview: None,
        rating: None,
        genres: vec![],
        tags: vec![],
        poster_url: None,
        backdrop_url: None,
        aliases: vec![],
        confidence: 1.0,
    }
}

async fn server() -> (String, Arc<BrainState>, std::path::PathBuf) {
    server_with(|_| {}).await
}

async fn server_with(
    tweak: impl FnOnce(&mut BrainConfig),
) -> (String, Arc<BrainState>, std::path::PathBuf) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "velvet-brain-wrestling-test-{}-{nanos}",
        std::process::id()
    ));
    let mut config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.clone(),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        require_auth: false,
        ..Default::default()
    };
    tweak(&mut config);
    let state = Arc::new(
        BrainState::new(config, SecretConfig::default())
            .await
            .unwrap(),
    );
    state.initialize().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = state.clone();
    tokio::spawn(async move {
        let _ = crate::http::serve(listener, served).await;
    });
    (format!("http://{addr}"), state, dir)
}

/// The home payload minus its clock.
fn home_shape(mut home: Value) -> Value {
    home.as_object_mut().unwrap().remove("generated_at");
    home
}

async fn get(client: &reqwest::Client, url: &str) -> (StatusCode, axum::body::Bytes) {
    let res = client.get(url).send().await.unwrap();
    (res.status(), res.bytes().await.unwrap())
}

async fn set(client: &reqwest::Client, base: &str, enabled: bool) -> Value {
    let res = client
        .post(format!("{base}/api/v1/wrestling/settings"))
        .json(&json!({ "enabled": enabled }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
    res.json().await.unwrap()
}

async fn wait_for_seed(state: &BrainState) {
    for _ in 0..200 {
        let probe = velvet_proto::lenses::LensParams {
            domain: Some(vec!["wrestling".into()]),
            limit: Some(50),
            ..Default::default()
        };
        if let Ok(page) = state
            .db
            .discover_params_scoped(&probe, Utc::now(), true)
            .await
            && page.items.len() == WEEKLY_SHOWS.len() + EVENTS.len()
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("registry was never seeded");
}

fn lens_titles(body: &[u8]) -> Vec<String> {
    let page: Value = serde_json::from_slice(body).unwrap();
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn zero_leakage_while_off_and_after_turning_it_back_off() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let home_url = format!("{base}/api/v1/home");
    let discovery_url = format!("{base}/api/v1/discovery");
    let prefs_url = format!("{base}/api/v1/household/prefs");

    // Never enabled: no flag stored, nothing seeded.
    assert_eq!(state.db.kv_get(WRESTLING_KV_KEY).await.unwrap(), None);
    assert!(!state.wrestling_enabled());
    let (status, body) = get(&client, &format!("{base}/api/v1/wrestling/settings")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"enabled": false, "rev": 0})
    );

    // A core anime work so an empty-domain lens has something to show.
    let film = anime_film();
    crate::lenses::import_evidence_page(&state, "anilist", &[film], &[], &[])
        .await
        .unwrap();

    let (_, home_before) = get(&client, &home_url).await;
    let (_, discovery_before) = get(&client, &discovery_url).await;
    let (_, prefs_before) = get(&client, &prefs_url).await;
    let (_, lens_before) = get(&client, &format!("{discovery_url}?limit=50")).await;
    let home_before = home_shape(serde_json::from_slice(&home_before).unwrap());
    assert!(
        home_before["rails"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["section"] != "wrestling")
    );
    assert!(!String::from_utf8_lossy(&discovery_before).contains("wrestling"));

    // Every wrestling surface but settings is hidden, exactly like an unknown route.
    let (_, unknown) = get(&client, &format!("{base}/api/v1/definitely-not-a-route")).await;
    for path in [
        "/api/v1/wrestling/discovery",
        "/api/v1/wrestling/feed/wrestling_this_week",
        "/api/v1/feed/wrestling_this_week",
        "/api/v1/feed/wrestling_events",
        "/api/v1/feed/history_wrestling",
        "/api/v1/feed/trending_wrestling",
    ] {
        let (status, body) = get(&client, &format!("{base}{path}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(body, unknown, "{path}");
    }
    let (status, body) = get(&client, &format!("{discovery_url}?domain=wrestling")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "INVALID_LENS"
    );

    // On: seeded, visible, and the household prefs stay at their default.
    let on = set(&client, &base, true).await;
    assert_eq!(on, json!({"enabled": true, "rev": 1}));
    assert!(state.wrestling_enabled());
    wait_for_seed(&state).await;
    let (status, body) = get(&client, &format!("{base}/api/v1/wrestling/discovery")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("wrestling_this_week"));
    let (status, body) = get(&client, &format!("{base}/api/v1/feed/wrestling_weekly")).await;
    assert_eq!(status, StatusCode::OK);
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page["section"], "wrestling");
    assert_eq!(page["items"].as_array().unwrap().len(), WEEKLY_SHOWS.len());
    let (status, _) = get(
        &client,
        &format!("{discovery_url}?domain=wrestling&limit=50"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, lens_on) = get(&client, &format!("{discovery_url}?limit=50")).await;
    assert!(
        lens_titles(&lens_on).iter().any(|t| t == "WWE Raw"),
        "an empty domain spans wrestling when on"
    );
    let (_, home_on) = get(&client, &home_url).await;
    let home_on: Value = serde_json::from_slice(&home_on).unwrap();
    let rails = home_on["rails"].as_array().unwrap();
    let idx = rails
        .iter()
        .position(|r| r["id"] == CONTINUE_RAIL)
        .expect("continue-wrestling when on");
    assert_eq!(rails[idx - 1]["id"], "continue-anime");
    assert_eq!(rails[idx]["section"], "wrestling");
    let recall: Value = client
        .get(format!("{base}/api/v1/recall?q=raw"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        recall["works"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["title"] == "WWE Raw"),
        "{recall}"
    );
    let (_, prefs_on) = get(&client, &prefs_url).await;
    assert_eq!(
        prefs_on, prefs_before,
        "the wrestling flag never touches household prefs"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&prefs_on).unwrap()["is_default"],
        true
    );

    // Off again: everything hides immediately, byte for byte.
    let off = set(&client, &base, false).await;
    assert_eq!(off, json!({"enabled": false, "rev": 2}));
    let (_, home_after) = get(&client, &home_url).await;
    assert_eq!(
        home_shape(serde_json::from_slice(&home_after).unwrap()),
        home_before
    );
    let (_, discovery_after) = get(&client, &discovery_url).await;
    assert_eq!(discovery_after, discovery_before);
    let (_, prefs_after) = get(&client, &prefs_url).await;
    assert_eq!(prefs_after, prefs_before);
    let (_, lens_after) = get(&client, &format!("{discovery_url}?limit=50")).await;
    assert_eq!(
        lens_after, lens_before,
        "the empty-domain lens is CORE again (cache invalidated)"
    );
    assert!(!lens_titles(&lens_after).iter().any(|t| t.contains("WWE")));
    for path in [
        "/api/v1/wrestling/discovery",
        "/api/v1/feed/wrestling_weekly",
    ] {
        assert_eq!(
            get(&client, &format!("{base}{path}")).await.0,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let (status, _) = get(&client, &format!("{discovery_url}?domain=wrestling")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let recall: Value = client
        .get(format!("{base}/api/v1/recall?q=raw"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!recall.to_string().contains("WWE"), "{recall}");
    // Works are hidden, never deleted.
    let probe = velvet_proto::lenses::LensParams {
        domain: Some(vec!["wrestling".into()]),
        ..Default::default()
    };
    assert!(
        !state
            .db
            .discover_params_scoped(&probe, Utc::now(), true)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // Setting the current value writes nothing.
    assert_eq!(
        set(&client, &base, false).await,
        json!({"enabled": false, "rev": 2})
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn continue_watching_never_leaks_wrestling_into_tv_and_disabling_keeps_progress() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let now = Utc::now();
    for (media_id, title) in [
        ("series:4656", "WWE Raw"),
        ("series:1399", "Game of Thrones"),
    ] {
        state
            .db
            .upsert_watch_progress(&WatchProgress {
                media_id: media_id.into(),
                kind: MediaKind::Series,
                title: title.into(),
                season: Some(1),
                episode: Some(2),
                position_secs: 600.0,
                duration_secs: Some(3600.0),
                percent: 16.0,
                watched: false,
                last_played: now,
            })
            .await
            .unwrap();
    }
    let rail = |home: &Value, id: &str| -> Vec<String> {
        home["rails"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .map(|r| {
                r["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["id"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let home = |client: &reqwest::Client| {
        let url = format!("{base}/api/v1/home");
        let client = client.clone();
        async move {
            client
                .get(url)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let off = home(&client).await;
    assert!(
        rail(&off, "continue-tv")
            .iter()
            .any(|id| id.ends_with(":1399")),
        "{off}"
    );
    assert!(
        !rail(&off, "continue-tv")
            .iter()
            .any(|id| id.ends_with(":4656"))
    );
    assert!(!off.to_string().contains("WWE"));
    assert!(
        !off["rails"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == CONTINUE_RAIL)
    );

    set(&client, &base, true).await;
    let on = home(&client).await;
    assert!(
        !rail(&on, "continue-tv")
            .iter()
            .any(|id| id.ends_with(":4656"))
    );
    assert_eq!(rail(&on, CONTINUE_RAIL), vec!["series:4656".to_string()]);

    set(&client, &base, false).await;
    let again = home(&client).await;
    assert!(!again.to_string().contains("WWE"));
    // Progress is kept, never deleted.
    let kept = state.db.series_watch_progress(4656).await.unwrap();
    assert!(!kept.is_empty());
    // TV history never shows wrestling.
    let history: Value = client
        .get(format!("{base}/api/v1/feed/history_tv?page=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!history.to_string().contains("4656"), "{history}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn toggles_broadcast_wrestling_prefs_and_reconnects_only_hear_a_set_flag() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (_screen, mut rx) = state.hub.connect().unwrap();
    while rx.try_recv().is_ok() {}
    let (fresh, mut fresh_rx) = state.hub.connect().unwrap();
    while rx.try_recv().is_ok() {}
    while fresh_rx.try_recv().is_ok() {}
    state
        .hub
        .send_wrestling_prefs(fresh, &load(&state).await.unwrap());
    assert!(
        fresh_rx.try_recv().is_err(),
        "a never-set flag sends nothing"
    );
    set(&client, &base, true).await;
    let message: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(
        message,
        json!({"type": "wrestling_prefs", "enabled": true, "rev": 1})
    );
    state
        .hub
        .send_wrestling_prefs(fresh, &load(&state).await.unwrap());
    while let Ok(raw) = fresh_rx.try_recv() {
        let m: Value = serde_json::from_str(&raw).unwrap();
        if m["type"] == "wrestling_prefs" {
            assert_eq!(m["enabled"], true);
        }
    }
    // A malformed body is a 400 and changes nothing.
    let bad = client
        .post(format!("{base}/api/v1/wrestling/settings"))
        .json(&json!({"enabled": true, "extra": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        load(&state).await.unwrap(),
        WrestlingPrefs {
            enabled: true,
            rev: 1
        }
    );
    // The flag survives a restart through its own KV key.
    let raw = state.db.kv_get(WRESTLING_KV_KEY).await.unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap(),
        json!({"enabled": true, "rev": 1})
    );
    assert_eq!(
        state
            .db
            .kv_get(crate::household::HOUSEHOLD_PREFS_KEY)
            .await
            .unwrap(),
        None
    );
    let _ = std::fs::remove_dir_all(dir);
}

fn tv_evidence(tmdb: u64, title: &str) -> velvet_proto::lenses::WorkEvidence {
    let mut w = anime_film();
    w.ids = velvet_proto::lenses::EvidenceIds {
        tmdb: Some(tmdb),
        ..Default::default()
    };
    w.kind = EntityKind::Series;
    w.domain = WorkDomain::Tv;
    w.title = title.into();
    w.year = Some(2000);
    w.runtime_mins = None;
    w
}

fn saved(media_id: &str, kind: MediaKind, title: &str) -> WatchProgress {
    WatchProgress {
        media_id: media_id.into(),
        kind,
        title: title.into(),
        season: (kind == MediaKind::Series).then_some(1),
        episode: (kind == MediaKind::Series).then_some(2),
        position_secs: 600.0,
        duration_secs: Some(3600.0),
        percent: 16.0,
        watched: false,
        last_played: Utc::now(),
    }
}

#[tokio::test]
async fn legacy_core_works_for_registry_titles_never_reach_core_lenses() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let raw = WEEKLY_SHOWS.iter().find(|s| s.tmdb == 4656).unwrap();
    // A legacy `tv` work for WWE Raw (imported before the registry existed)
    // and a real TV show.
    crate::lenses::import_evidence_page(
        &state,
        "tmdb",
        &[
            tv_evidence(raw.tmdb, raw.title),
            tv_evidence(1399, "Game of Thrones"),
        ],
        &[],
        &[],
    )
    .await
    .unwrap();
    let tv_lens = format!("{base}/api/v1/discovery?domain=tv&limit=50");
    let (_, leaked) = get(&client, &tv_lens).await;
    assert!(
        lens_titles(&leaked).iter().any(|t| t == "WWE Raw"),
        "precondition: an unreconciled legacy work"
    );

    // Startup reconcile moves it out of the core domains.
    assert_eq!(reconcile_legacy_domains(&state.db).await.unwrap(), 1);
    assert_eq!(
        reconcile_legacy_domains(&state.db).await.unwrap(),
        0,
        "idempotent: no writes once consistent"
    );
    let (status, body) = get(&client, &tv_lens).await;
    assert_eq!(status, StatusCode::OK);
    let titles = lens_titles(&body);
    assert!(titles.iter().any(|t| t == "Game of Thrones"));
    assert!(!titles.iter().any(|t| t == "WWE Raw"), "{titles:?}");
    let (_, empty_domain) = get(&client, &format!("{base}/api/v1/discovery?limit=50")).await;
    assert!(!lens_titles(&empty_domain).iter().any(|t| t.contains("WWE")));

    // Watch history recorded later is born in the wrestling domain.
    let event = EVENTS.iter().find(|e| e.night.is_none()).unwrap();
    state
        .db
        .upsert_watch_progress(&saved("series:1549", MediaKind::Series, "WWE SmackDown"))
        .await
        .unwrap();
    state
        .db
        .upsert_watch_progress(&saved(
            &format!("movie:{}", event.tmdb),
            MediaKind::Movie,
            event.title,
        ))
        .await
        .unwrap();
    let (_, body) = get(&client, &tv_lens).await;
    assert!(!String::from_utf8_lossy(&body).contains("SmackDown"));
    let (_, movies) = get(
        &client,
        &format!("{base}/api/v1/discovery?domain=movie&limit=50"),
    )
    .await;
    assert!(
        !lens_titles(&movies).iter().any(|t| t == event.title),
        "a legacy event never lands in movie"
    );

    // Enable (seeding matches the legacy works), then disable: domain=tv stays clean.
    set(&client, &base, true).await;
    wait_for_seed(&state).await;
    let (_, on) = get(
        &client,
        &format!("{base}/api/v1/discovery?domain=wrestling&limit=80"),
    )
    .await;
    let on = lens_titles(&on);
    assert_eq!(
        on.iter().filter(|t| *t == "WWE Raw").count(),
        1,
        "the legacy work is the seeded one: {on:?}"
    );
    set(&client, &base, false).await;
    let (_, after) = get(&client, &tv_lens).await;
    assert!(
        !lens_titles(&after).iter().any(|t| t.contains("WWE")),
        "{:?}",
        lens_titles(&after)
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn recall_projects_events_as_movies_and_cached_work_cards_never_leak_after_disable() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    set(&client, &base, true).await;
    wait_for_seed(&state).await;
    let event = EVENTS
        .iter()
        .find(|e| e.slug.starts_with("summerslam"))
        .unwrap();
    let recall: Value = client
        .get(format!("{base}/api/v1/recall?q=summerslam"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let works = recall["works"].as_array().unwrap();
    let hit = works
        .iter()
        .find(|w| w["title"] == event.title)
        .unwrap_or_else(|| panic!("{recall}"));
    assert_eq!(hit["kind"], "movie", "{hit}");
    assert_eq!(hit["id"], format!("movie:{}", event.tmdb), "{hit}");
    assert!(
        works
            .iter()
            .all(|w| !w["id"].as_str().unwrap().starts_with("work:")),
        "{recall}"
    );

    // A `work:<id>` copy cached in the catalog with no other wrestling marker.
    let probe = velvet_proto::lenses::LensParams {
        domain: Some(vec!["wrestling".into()]),
        limit: Some(80),
        ..Default::default()
    };
    let page = state
        .db
        .discover_params_scoped(&probe, Utc::now(), true)
        .await
        .unwrap();
    let work_id = page
        .items
        .iter()
        .find(|i| i.title == event.title)
        .unwrap()
        .work_id;
    let mut cached = crate::connections::bare_item(
        format!("work:{work_id}"),
        MediaKind::Movie,
        "Biggest Party Of The Summer".into(),
    );
    cached.work_id = Some(work_id);
    state
        .db
        .upsert_catalog_items_observed(&[cached], Utc::now())
        .await
        .unwrap();
    let search = |q: &'static str| {
        let client = client.clone();
        let url = format!("{base}/api/v1/search?q={q}");
        async move {
            client
                .get(url)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let on = search("biggest").await;
    assert!(
        on.to_string().contains(&format!("work:{work_id}")),
        "precondition: {on}"
    );

    set(&client, &base, false).await;
    let off = search("biggest").await;
    assert!(
        !off.to_string().contains(&format!("work:{work_id}")),
        "{off}"
    );
    let recall_off: Value = client
        .get(format!("{base}/api/v1/recall?q=summerslam"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        recall_off["works"].as_array().unwrap().is_empty(),
        "{recall_off}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A TMDb stand-in that records every path it is asked for.
async fn spawn_counting_tmdb() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let log = log.clone();
        async move {
            log.lock().unwrap().push(uri.path().to_string());
            StatusCode::NOT_FOUND
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn saved_wrestling_progress_fires_zero_provider_fetches_while_off() {
    let (tmdb, seen) = spawn_counting_tmdb().await;
    let (base, state, dir) = server_with(|c| c.tmdb_api_base = Some(tmdb.clone())).await;
    state
        .update_secret_slot("tmdb", Some("test-key".into()), false)
        .unwrap();
    let event = EVENTS.iter().find(|e| e.night.is_none()).unwrap();
    for p in [
        saved("series:4656", MediaKind::Series, "WWE Raw"),
        saved(
            &format!("movie:{}", event.tmdb),
            MediaKind::Movie,
            event.title,
        ),
    ] {
        state.db.upsert_watch_progress(&p).await.unwrap();
    }
    let wrestling_paths = |seen: &[String]| -> Vec<String> {
        seen.iter()
            .filter(|p| p.contains("/4656") || p.contains(&format!("/{}", event.tmdb)))
            .cloned()
            .collect()
    };
    crate::series::refresh_up_next_index(&state).await;
    state.hydrate_continue_watching_metadata().await;
    state.run_history_hydration().await;
    crate::series::rebuild_air_ledger(&state, 4656, 1).await;
    assert!(
        state
            .hydrate_history_item("series:4656", MediaKind::Series, Some(4656))
            .await
            .is_none()
    );
    assert!(
        state
            .hydrate_media_item(
                &format!("movie:{}", event.tmdb),
                MediaKind::Movie,
                Some(event.tmdb)
            )
            .await
            .is_none()
    );
    assert_eq!(wrestling_paths(&seen.lock().unwrap()), Vec::<String>::new());

    // Positive control: once enabled the same ledger rebuild asks TMDb.
    let client = reqwest::Client::new();
    set(&client, &base, true).await;
    crate::series::rebuild_air_ledger(&state, 4656, 1).await;
    assert!(
        !wrestling_paths(&seen.lock().unwrap()).is_empty(),
        "the mock is reachable"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn every_wrestling_route_is_private_and_history_is_spoiler_free() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let private = |res: &reqwest::Response, path: &str| {
        assert_eq!(
            res.headers()[header::CACHE_CONTROL],
            "private, no-store",
            "{path}"
        );
        assert_eq!(res.headers()["referrer-policy"], "no-referrer", "{path}");
    };
    // Off: settings, the hidden 404s and a malformed POST all stay private.
    for path in [
        "/api/v1/wrestling/settings",
        "/api/v1/wrestling/discovery",
        "/api/v1/wrestling/feed/wrestling_weekly",
    ] {
        let res = client.get(format!("{base}{path}")).send().await.unwrap();
        private(&res, path);
    }
    let bad = client
        .post(format!("{base}/api/v1/wrestling/settings"))
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    private(&bad, "bad settings");

    set(&client, &base, true).await;
    for path in [
        "/api/v1/wrestling/discovery",
        "/api/v1/wrestling/feed/wrestling_weekly",
        "/api/v1/wrestling/feed/history_wrestling",
        "/api/v1/wrestling/feed/wrestling_bogus",
    ] {
        let res = client.get(format!("{base}{path}")).send().await.unwrap();
        private(&res, path);
    }

    // History never ships an overview.
    let mut card = show_card(WEEKLY_SHOWS.iter().find(|s| s.tmdb == 4656).unwrap());
    card.genres.clear();
    card.overview = "The champion loses the title in the main event.".into();
    state
        .db
        .upsert_catalog_items_observed(&[card], Utc::now())
        .await
        .unwrap();
    state
        .db
        .upsert_watch_progress(&saved("series:4656", MediaKind::Series, "WWE Raw"))
        .await
        .unwrap();
    let history: Value = client
        .get(format!("{base}/api/v1/wrestling/feed/history_wrestling"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = history["items"].as_array().unwrap();
    assert!(!items.is_empty(), "{history}");
    assert!(
        items
            .iter()
            .all(|i| i["overview"].as_str().unwrap_or_default().is_empty()),
        "{history}"
    );
    assert!(!history.to_string().contains("champion"), "{history}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wrestling_identity_vetoes_unrelated_movies_and_wrong_years_on_ppvs() {
    use velvet_ranker::IdentityTier;
    let rr2026 = WrestlingTarget::new(
        NaiveDate::from_ymd_opt(2026, 1, 31),
        None,
        "Royal Rumble 2026",
    );
    // Mis-indexed unrelated 2026 movies under the same IMDb ID must be vetoed as Ambiguous.
    assert_eq!(
        rr2026.identity(
            "KillTonyMania 2026 1080p NF WEB-DL DD 5 1 H 264-playWEB",
            Some("KillTonyMania 2026 1080p NF WEB-DL DD 5 1 H 264-playWEB.mkv"),
        ),
        Some(IdentityTier::Ambiguous)
    );
    assert_eq!(
        rr2026.identity(
            "Mike&Nick&Nick&Alice 2026 1080p DSNP WEB-DL",
            Some("Mike&Nick&Nick&Alice 2026 1080p DSNP WEB-DL.mkv"),
        ),
        Some(IdentityTier::Ambiguous)
    );
    assert_eq!(
        rr2026.identity(
            "Сыроежки [2026 WEB-DL 1080p]",
            Some("Syroezhki_2026_WEB-DL 1080p.mkv")
        ),
        Some(IdentityTier::Ambiguous)
    );
    // Wrong-year Royal Rumble is rejected too.
    assert_eq!(
        rr2026.identity("WWE.Royal.Rumble.2024.1080p.WEB.h264-HEEL", None),
        Some(IdentityTier::Ambiguous)
    );
    // Actual Royal Rumble 2026 releases (with or without WWE prefix) pass cleanly.
    assert_eq!(
        rr2026.identity(
            "WWE.Royal.Rumble.2026.1080p.WEB.h264-HEEL.mp4",
            Some("WWE.Royal.Rumble.2026.1080p.WEB.h264-HEEL.mp4"),
        ),
        None
    );
    assert_eq!(
        rr2026.identity(
            "Royal.Rumble.2026.1080P-Dual-Lat",
            Some("Royal.Rumble.2026.1080P-Dual-Lat.mkv")
        ),
        None
    );
    // Survivor Series: WarGames still accepts torrents that omit "WarGames", and WrestleMania matches "WrestleMania41".
    let ss2025 = WrestlingTarget::new(
        NaiveDate::from_ymd_opt(2025, 11, 29),
        None,
        "Survivor Series: WarGames 2025",
    );
    assert_eq!(
        ss2025.identity("WWE.Survivor.Series.2025.1080p.WEB.h264-HEEL", None),
        None
    );
    let wm41 = WrestlingTarget::new(
        NaiveDate::from_ymd_opt(2025, 4, 19),
        Some(1),
        "WrestleMania 41 Night 1",
    );
    assert_eq!(
        wm41.identity("WWE.WrestleMania41.Night.1.2025.04.19.1080p.WEB", None),
        Some(IdentityTier::Exact)
    );
}
