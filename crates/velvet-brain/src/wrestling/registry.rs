//! The curated wrestling registry.
//!
//! Every id was checked on 2026-12-03 against IMDb's own lookup and TMDb
//! (cross-checked with Wikidata where it carries both). Note three IMDb ids
//! that are commonly mis-cited: AEW Dynamite is `tt10691888` (not
//! `tt10742068`), AEW Collision `tt27776045` (not `tt27789268`) and TNA
//! iMPACT! `tt0421463` (not `tt0410997`).
//!
//! TMDb lists premium live events as movies and splits two-night events
//! into separate Night 1 / Night 2 entries; IMDb usually has one entry for
//! the whole event, so both nights share it (TMDb ids disambiguate). Only
//! main cards are listed: never Kickoff / Countdown / pre- or post-shows.

use chrono::Weekday;

use super::{LiveEvent, Promotion, WeeklyShow};

pub const WEEKLY_SHOWS: &[WeeklyShow] = &[
    WeeklyShow {
        slug: "raw",
        title: "WWE Raw",
        short: "Raw",
        promotion: Promotion::Wwe,
        imdb: "tt0185103",
        tmdb: 4656,
        weekday: Weekday::Mon,
        premiered: 1993,
    },
    WeeklyShow {
        slug: "smackdown",
        title: "WWE SmackDown",
        short: "SmackDown",
        promotion: Promotion::Wwe,
        imdb: "tt0227972",
        tmdb: 1549,
        weekday: Weekday::Fri,
        premiered: 1999,
    },
    WeeklyShow {
        slug: "nxt",
        title: "WWE NXT",
        short: "NXT",
        promotion: Promotion::Wwe,
        imdb: "tt1601141",
        tmdb: 31991,
        weekday: Weekday::Tue,
        premiered: 2010,
    },
    WeeklyShow {
        slug: "dynamite",
        title: "AEW Dynamite",
        short: "Dynamite",
        promotion: Promotion::Aew,
        imdb: "tt10691888",
        tmdb: 91555,
        weekday: Weekday::Wed,
        premiered: 2019,
    },
    WeeklyShow {
        slug: "collision",
        title: "AEW Collision",
        short: "Collision",
        promotion: Promotion::Aew,
        imdb: "tt27776045",
        tmdb: 226687,
        weekday: Weekday::Sat,
        premiered: 2023,
    },
    WeeklyShow {
        slug: "impact",
        title: "TNA iMPACT!",
        short: "iMPACT!",
        promotion: Promotion::Tna,
        imdb: "tt0421463",
        tmdb: 4638,
        weekday: Weekday::Thu,
        premiered: 2004,
    },
];

const fn wwe(
    slug: &'static str,
    title: &'static str,
    imdb: Option<&'static str>,
    tmdb: u64,
    ymd: (i32, u32, u32),
    night: Option<u8>,
) -> LiveEvent {
    LiveEvent {
        slug,
        title,
        promotion: Promotion::Wwe,
        imdb,
        tmdb,
        ymd,
        night,
    }
}

const fn aew(
    slug: &'static str,
    title: &'static str,
    imdb: &'static str,
    tmdb: u64,
    ymd: (i32, u32, u32),
) -> LiveEvent {
    LiveEvent {
        slug,
        title,
        promotion: Promotion::Aew,
        imdb: Some(imdb),
        tmdb,
        ymd,
        night: None,
    }
}

const fn njpw(
    slug: &'static str,
    title: &'static str,
    imdb: &'static str,
    tmdb: u64,
    ymd: (i32, u32, u32),
) -> LiveEvent {
    LiveEvent {
        slug,
        title,
        promotion: Promotion::Njpw,
        imdb: Some(imdb),
        tmdb,
        ymd,
        night: None,
    }
}

pub const EVENTS: &[LiveEvent] = &[
    wwe(
        "wrestlemania-39-n1",
        "WrestleMania 39 Night 1",
        Some("tt13865156"),
        1005575,
        (2023, 4, 1),
        Some(1),
    ),
    wwe(
        "wrestlemania-39-n2",
        "WrestleMania 39 Night 2",
        Some("tt13865156"),
        852606,
        (2023, 4, 2),
        Some(2),
    ),
    wwe(
        "royal-rumble-2024",
        "Royal Rumble 2024",
        Some("tt29044947"),
        1175229,
        (2024, 1, 27),
        None,
    ),
    wwe(
        "wrestlemania-40-n1",
        "WrestleMania XL Night 1",
        Some("tt21386522"),
        1005576,
        (2024, 4, 6),
        Some(1),
    ),
    wwe(
        "wrestlemania-40-n2",
        "WrestleMania XL Night 2",
        Some("tt21386522"),
        1005578,
        (2024, 4, 7),
        Some(2),
    ),
    wwe(
        "summerslam-2024",
        "SummerSlam 2024",
        Some("tt31789049"),
        1259944,
        (2024, 8, 3),
        None,
    ),
    wwe(
        "survivor-series-2024",
        "Survivor Series: WarGames 2024",
        Some("tt33008432"),
        1319091,
        (2024, 11, 30),
        None,
    ),
    wwe(
        "royal-rumble-2025",
        "Royal Rumble 2025",
        Some("tt32755928"),
        1309070,
        (2025, 2, 1),
        None,
    ),
    wwe(
        "wrestlemania-41-n1",
        "WrestleMania 41 Night 1",
        Some("tt32283598"),
        1285198,
        (2025, 4, 19),
        Some(1),
    ),
    wwe(
        "wrestlemania-41-n2",
        "WrestleMania 41 Night 2",
        Some("tt32283598"),
        1285199,
        (2025, 4, 20),
        Some(2),
    ),
    // IMDb has no clean SummerSlam 2025 entry: TMDb identifies both nights.
    wwe(
        "summerslam-2025-n1",
        "SummerSlam 2025 Night 1",
        None,
        1298507,
        (2025, 8, 2),
        Some(1),
    ),
    wwe(
        "summerslam-2025-n2",
        "SummerSlam 2025 Night 2",
        None,
        1362504,
        (2025, 8, 3),
        Some(2),
    ),
    wwe(
        "survivor-series-2025",
        "Survivor Series: WarGames 2025",
        Some("tt36615948"),
        1575796,
        (2025, 11, 29),
        None,
    ),
    wwe(
        "royal-rumble-2026",
        "Royal Rumble 2026",
        Some("tt35305315"),
        1622706,
        (2026, 1, 31),
        None,
    ),
    aew(
        "double-or-nothing-2024",
        "AEW Double or Nothing 2024",
        "tt32095634",
        1265700,
        (2024, 5, 26),
    ),
    aew(
        "all-in-2024",
        "AEW All In 2024",
        "tt28603484",
        1231168,
        (2024, 8, 25),
    ),
    aew(
        "double-or-nothing-2025",
        "AEW Double or Nothing 2025",
        "tt35868802",
        1443281,
        (2025, 5, 25),
    ),
    aew(
        "all-in-2025",
        "AEW All In 2025",
        "tt33130828",
        1330496,
        (2025, 7, 12),
    ),
    njpw(
        "wrestle-kingdom-18",
        "NJPW Wrestle Kingdom 18",
        "tt30797596",
        1225516,
        (2024, 1, 4),
    ),
    njpw(
        "wrestle-kingdom-19",
        "NJPW Wrestle Kingdom 19",
        "tt35287343",
        1314995,
        (2025, 1, 4),
    ),
    njpw(
        "wrestle-kingdom-20",
        "NJPW Wrestle Kingdom 20",
        "tt39304703",
        1517970,
        (2026, 1, 4),
    ),
];
