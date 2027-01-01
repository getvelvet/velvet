use super::parts::{order_episode_parts, parse_part};
use super::*;
use velvet_proto::EpisodeParts;

const GB: u64 = 1_000_000_000;

#[test]
fn part_numbers_are_read_after_the_episode_or_at_the_end() {
    for (name, base, number, title) in [
        (
            "Show s01e08 Part 1 Title One.mkv",
            "show s01e08",
            1,
            "Title One",
        ),
        (
            "Show s01e08 Part 3 Title Three.mkv",
            "show s01e08",
            3,
            "Title Three",
        ),
        ("Show - S01E08 - pt1.mkv", "show s01e08", 1, ""),
        ("Show - S01E08 - part2.mkv", "show s01e08", 2, ""),
        ("Show - S01E08 - Part 3.mkv", "show s01e08", 3, ""),
        ("Show.S01E08.Part.2.mkv", "show s01e08", 2, ""),
        ("Show_S01E08_Part_2.mkv", "show s01e08", 2, ""),
        ("Show S01E08 Part-2.mkv", "show s01e08", 2, ""),
        ("Show.S01E08.pt.2.mkv", "show s01e08", 2, ""),
        ("Show S01E08 PT02.mkv", "show s01e08", 2, ""),
        ("Show S01E08pt1.mkv", "show s01e08", 1, ""),
        ("Show S01E08v2 pt1.mkv", "show s01e08v2", 1, ""),
        ("Show 1x08 Part 1.mkv", "show 1x08", 1, ""),
        ("Show - 1x08pt2.mkv", "show 1x08", 2, ""),
        ("Show Episode 8 Part 1.mkv", "show episode 8", 1, ""),
        ("Show - 08 - Part 2.mkv", "show 08", 2, ""),
        ("Show S01E08-E09 Part 2.mkv", "show s01e08 e09", 2, ""),
        // The end of the name, with or without release tags behind it.
        ("Show S01E08 Long Title Part 2.mkv", "show s01e08", 2, ""),
        (
            "Show.S01E08.Title.Part.2.1080p.WEB-DL.H.264-GRP.mkv",
            "show s01e08",
            2,
            "",
        ),
        ("Show.S01E08.Long.Title.pt2-GRP.mkv", "show s01e08", 2, ""),
        ("Pilot Part 1.mkv", "pilot", 1, ""),
        // Tags never turn into a title, and a dotted name is made readable.
        (
            "Show.S01E08.Part.1.1080p.BluRay.x265-GRP.mkv",
            "show s01e08",
            1,
            "",
        ),
        (
            "Show.S01E08.Part.1.Title.One.1080p.WEB-DL-GRP.mkv",
            "show s01e08",
            1,
            "Title One",
        ),
        (
            "Show.S01E08.Part.1.Title.One-GRP.mkv",
            "show s01e08",
            1,
            "Title One",
        ),
        ("Show.S01E08.Part.1-GRP.mkv", "show s01e08", 1, ""),
        (
            "Show.S01E08.1080p.Part.1.Title.mkv",
            "show s01e08",
            1,
            "Title",
        ),
        (
            "Show (2019) - S01E08 (Part 1) - Who's There? [1080p].mkv",
            "show 2019 s01e08",
            1,
            "Who's There?",
        ),
        (
            "Show S01E08 Part 1 - 12 Hours.mkv",
            "show s01e08",
            1,
            "12 Hours",
        ),
        ("Série S01E08 Part 1 Été.mkv", "série s01e08", 1, "Été"),
    ] {
        let label = parse_part(name).unwrap_or_else(|| panic!("no part in {name}"));
        assert_eq!(
            (
                label.base.as_str(),
                label.number,
                label.title.as_deref().unwrap_or("")
            ),
            (base, number, title),
            "{name}"
        );
    }
    let three = parse_part("Show S01E08 Part 1 of 3 Title.mkv").unwrap();
    assert_eq!(
        (three.total, three.title.as_deref()),
        (Some(3), Some("Title"))
    );
}

#[test]
fn lookalikes_have_no_part_number() {
    for name in [
        "Show S01E08.mkv",
        "Show S01E08 1080p WEB-DL.mkv",
        "Show S01E08 Part 1080p.mkv",
        "Show S01E08 Part 2019.mkv",
        "Show S01E08 Part 0.mkv",
        "Show S01E08 Part 99.mkv",
        "Show S01E08 Apartment 2.mkv",
        "Show S01E08 Counterpart 2.mkv",
        "Show S01E08 Apt 2.mkv",
        "Show S01E08 Partner 2.mkv",
        "Show S01E08 Departed2.mkv",
        "Show S01E08 Part of the Plan.mkv",
        "Show S01E08 The Part 2 Problem.mkv",
        "Show S01E08 x264 DTS 5.1.mkv",
        // The show's own name.
        "Dune Part 2 S01E08.mkv",
        "Dune Part Two (2024) 2160p.mkv",
        // One file with both parts.
        "Show S01E08 Part 1-2.mkv",
        "Show S01E08 Part 1 & 2.mkv",
        "Show S01E08 Part 1 and 2 1080p.mkv",
        "Show S01E08 pt1-pt2.mkv",
        "Show S01E08 Part 1 & Part 2.mkv",
        "Show S01E08 Part 3 of 2.mkv",
        "Part 1.mkv",
        "part.mkv",
        "é.mkv",
        "",
    ] {
        assert_eq!(parse_part(name), None, "{name}");
    }
}

fn row(name: &str, size_bytes: u64) -> StreamCandidate {
    StreamCandidate {
        id: format!("local:{name}"),
        provider: "local".into(),
        debrid_provider: None,
        raw_title: name.into(),
        filename: Some(name.into()),
        info_hash: None,
        file_idx: Some(0),
        direct_url: None,
        size_bytes,
        seeders: 0,
        cached: true,
        parsed: ParsedRelease::default(),
        score: 0,
        optical_badge: OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        release_group: None,
        print: None,
    }
}

/// Rank as the Brain does, then order the parts of everything in one folder.
fn rank(rows: &[StreamCandidate]) -> (Vec<StreamCandidate>, Vec<EpisodeParts>) {
    let mut rows = rows.to_vec();
    let signals: Vec<_> = rows
        .iter()
        .map(|_| CandidateSignals {
            is_local: true,
            prefer_tie: true,
            identity: IdentityTier::Exact,
            size_trusted: true,
            ..Default::default()
        })
        .collect();
    let room = RoomPrefs {
        domain: Domain::Tv,
        duration_secs: 2700,
        ..Default::default()
    };
    let device = DeviceProfile::fire_tv_aftdct31("tv");
    rank_candidates_v2_for_profile(&mut rows, &device, &room, &signals);
    let parts = order_episode_parts(&mut rows, |_| Some("folder".into()));
    (rows, parts)
}

fn names(rows: &[StreamCandidate]) -> Vec<&str> {
    rows.iter().map(|c| c.raw_title.as_str()).collect()
}

fn labelled(c: &StreamCandidate) -> bool {
    c.provenance
        .as_deref()
        .is_some_and(|p| p.starts_with("Part "))
}

#[test]
fn part_one_leads_even_when_the_last_part_is_the_largest() {
    let one = row("Show s01e08 Part 1 Title One.mkv", GB / 2);
    let two = row("Show s01e08 Part 2 Title Two.mkv", GB);
    let three = row("Show s01e08 Part 3 Title Three 1080p BluRay.mkv", 8 * GB);
    let all = [&one, &two, &three];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let (rows, parts) = rank(&order.map(|i| all[i].clone()));
        assert_eq!(names(&rows), all.map(|c| c.raw_title.as_str()));
        // A client that sorts by score must not undo it.
        assert!(rows.iter().all(|c| c.score == rows[0].score && c.score > 0));
        for (c, line) in rows
            .iter()
            .zip(["Part 1 of 3", "Part 2 of 3", "Part 3 of 3"])
        {
            assert!(c.provenance.as_deref().unwrap().starts_with(line));
        }
        assert_eq!((parts.len(), parts[0].total), (1, 3));
        let listed: Vec<_> = parts[0]
            .parts
            .iter()
            .map(|p| (p.part, p.candidate_id.as_str(), p.title.as_deref().unwrap()))
            .collect();
        assert_eq!(
            listed,
            [
                (1, one.id.as_str(), "Title One"),
                (2, two.id.as_str(), "Title Two"),
                (3, three.id.as_str(), "Title Three"),
            ]
        );
    }
}

#[test]
fn a_split_copy_stands_where_its_best_part_ranked() {
    let (rows, parts) = rank(&[
        row("Show S01E08 2160p BluRay.mkv", 9 * GB),
        row("Show - S01E08 - pt1.mkv", GB / 4),
        row("Show S01E08 480p.mkv", GB / 4),
        row("Show - S01E08 - pt2 1080p BluRay.mkv", 4 * GB),
    ]);
    assert_eq!(
        names(&rows),
        [
            "Show S01E08 2160p BluRay.mkv",
            "Show - S01E08 - pt1.mkv",
            "Show - S01E08 - pt2 1080p BluRay.mkv",
            "Show S01E08 480p.mkv",
        ]
    );
    assert_eq!(parts[0].total, 2);
    assert_eq!(
        rows.iter().map(labelled).collect::<Vec<_>>(),
        [false, true, true, false]
    );
}

#[test]
fn files_that_are_no_split_keep_their_rank() {
    for [low, high] in [
        // Two encodes, neither with a part.
        ["Show S01E08 720p.mkv", "Show S01E08 1080p BluRay.mkv"],
        // Two encodes of an episode whose title ends in a part number.
        [
            "Show S01E08 Pilot Part 2 720p.mkv",
            "Show S01E08 Pilot Part 2 1080p BluRay.mkv",
        ],
        [
            "Show S01E08 Pilot Part 1 720p.mkv",
            "Show S01E08 Pilot Part 1 1080p BluRay.mkv",
        ],
        // No part 1 to start with.
        [
            "Show S01E08 pt2 720p.mkv",
            "Show S01E08 pt3 1080p BluRay.mkv",
        ],
        // Another episode, and another show.
        [
            "Show S01E08 pt1 720p.mkv",
            "Show S01E09 pt2 1080p BluRay.mkv",
        ],
        [
            "Show S01E08 pt1 720p.mkv",
            "Other S01E08 pt2 1080p BluRay.mkv",
        ],
        [
            "Dune Part Two (2024) 720p.mkv",
            "Dune (2021) 1080p BluRay.mkv",
        ],
        ["Show S01E08 pt1 720p.mkv", "Show S01E08 1080p BluRay.mkv"],
    ] {
        let (rows, parts) = rank(&[row(low, GB), row(high, 4 * GB)]);
        assert!(parts.is_empty(), "{low}");
        assert_eq!(names(&rows), [high, low]);
        assert!(!rows.iter().any(labelled));
    }
}

#[test]
fn parts_from_different_places_are_never_joined() {
    let mut rows = vec![
        row("Show S01E08 pt2.mkv", GB),
        row("Show S01E08 pt1.mkv", GB),
    ];
    assert!(order_episode_parts(&mut rows, |c| Some(c.raw_title.clone())).is_empty());
    assert!(order_episode_parts(&mut rows, |_| None).is_empty());
    assert_eq!(names(&rows), ["Show S01E08 pt2.mkv", "Show S01E08 pt1.mkv"]);
}

#[test]
fn each_resolution_of_a_split_episode_is_its_own_copy() {
    let (rows, parts) = rank(&[
        row("Show S01E08 pt2 720p.mkv", GB),
        row("Show S01E08 pt1 720p.mkv", GB),
        row("Show S01E08 pt2 1080p BluRay.mkv", 4 * GB),
        row("Show S01E08 pt1 1080p BluRay.mkv", 4 * GB),
    ]);
    let order = [
        "Show S01E08 pt1 1080p BluRay.mkv",
        "Show S01E08 pt2 1080p BluRay.mkv",
        "Show S01E08 pt1 720p.mkv",
        "Show S01E08 pt2 720p.mkv",
    ];
    assert_eq!(names(&rows), order);
    assert_eq!(parts.len(), 2);
    let ids: Vec<_> = parts
        .iter()
        .flat_map(|copy| &copy.parts)
        .map(|p| p.candidate_id.strip_prefix("local:").unwrap())
        .collect();
    assert_eq!(ids, order);
}

#[test]
fn a_missing_part_still_counts() {
    let (rows, parts) = rank(&[
        row("Show S01E08 pt3 1080p BluRay.mkv", 4 * GB),
        row("Show S01E08 pt1.mkv", GB),
    ]);
    assert_eq!(rows[0].raw_title, "Show S01E08 pt1.mkv");
    assert_eq!((parts[0].total, parts[0].parts.len()), (3, 2));
}

#[test]
fn a_copy_whose_start_cannot_play_drops_behind_one_that_can() {
    let mut rows = vec![
        row("Show S01E08 pt2.mkv", GB),
        row("Show S01E08 480p.mkv", GB),
        row("Show S01E08 pt1.mkv", GB),
    ];
    for (c, score) in rows.iter_mut().zip([20, 10, i32::MIN]) {
        c.score = score;
    }
    rows[2].veto = 1;
    order_episode_parts(&mut rows, |_| Some("folder".into()));
    assert_eq!(
        names(&rows),
        [
            "Show S01E08 480p.mkv",
            "Show S01E08 pt1.mkv",
            "Show S01E08 pt2.mkv"
        ]
    );
}
