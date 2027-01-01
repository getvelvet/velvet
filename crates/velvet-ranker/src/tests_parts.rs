use super::parts::{SplitEpisodes, order_episode_parts, parse_part};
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
        "Show S01E08 Part 1-3.mkv",
        "Show S01E08 Part 1 - 3 1080p.mkv",
        "Show S01E08 pt1-pt3.mkv",
        "Show.S01E08.Part.1-3.1080p.WEB-DL.x264-GRP.mkv",
        "Show.S01E08.pt1-pt4-GRP1.mkv",
        "Show S01E08 Part 1 & 3.mkv",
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
    let split = order_episode_parts(&mut rows, |_| Some("folder".into()));
    for copy in &split.copies {
        assert!(copy.parts.len() > 1 && copy.parts[0].part == 1);
        let later = &copy.parts[1..];
        assert!(
            later
                .iter()
                .all(|p| split.continuations.contains(&p.candidate_id))
        );
    }
    (rows, split.copies)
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
    let none = SplitEpisodes::default();
    assert_eq!(
        order_episode_parts(&mut rows, |c| Some(c.raw_title.clone())),
        none
    );
    assert_eq!(order_episode_parts(&mut rows, |_| None), none);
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

/// The file names of every copy, and of all files that can't start an episode.
fn split(rows: &mut Vec<StreamCandidate>) -> (Vec<Vec<String>>, Vec<String>) {
    let split = order_episode_parts(rows, |_| Some("folder".into()));
    let name = |id: &String| id.strip_prefix("local:").unwrap().to_owned();
    (
        split
            .copies
            .iter()
            .map(|c| c.parts.iter().map(|p| name(&p.candidate_id)).collect())
            .collect(),
        split.continuations.iter().map(name).collect(),
    )
}

/// Already ranked, the best first.
fn scored(names: &[&str]) -> Vec<StreamCandidate> {
    names
        .iter()
        .zip((1..).step_by(10))
        .map(|(name, below)| {
            let mut c = row(name, GB);
            c.score = 1000 - below;
            c
        })
        .collect()
}

#[test]
fn release_groups_are_read_but_titles_and_tags_are_not() {
    for (name, group, title) in [
        ("Show.S01E08.Part.1.1080p.WEB-DL.x264-GRP1.mkv", "grp1", ""),
        ("Show.S01E08.pt1.1080p.WEB-DL.x264-Ntb.mkv", "ntb", ""),
        ("Show.S01E08.Part.1.Title.One-NTb.mkv", "ntb", "Title One"),
        (
            "Show S01E08 Part 1 Title One 1080p x264-GRP.mkv",
            "grp",
            "Title One",
        ),
        ("Show S01E08 Part 1 Title One [GRP].mkv", "grp", "Title One"),
        (
            "[Some Subs] Show - 08 - Part 1 [1080p][ABCD1234].mkv",
            "some subs",
            "",
        ),
        ("Show.S01E08.Part.1-Opening.mkv", "", "Opening"),
        ("Show S01E08 Part 1 - Spider-Man.mkv", "", "Spider-Man"),
        ("Show S01E08 Part 1 1080p WEB-DL.mkv", "", ""),
        ("Show.S01E08.Part.1.1080p.BluRay.DTS-HD.mkv", "", ""),
        ("Show S01E08 Part 1 [1080p].mkv", "", ""),
    ] {
        let label = parse_part(name).unwrap_or_else(|| panic!("no part in {name}"));
        assert_eq!(
            (label.group.as_deref(), label.title.as_deref()),
            (
                Some(group).filter(|g| !g.is_empty()),
                Some(title).filter(|t| !t.is_empty())
            ),
            "{name}"
        );
    }
}

#[test]
fn parts_of_two_release_groups_are_never_cross_wired() {
    let [a1, a2, b1, b2] = [
        "Show.S01E08.pt1.1080p.WEB-DL.x264-GRP1.mkv",
        "Show.S01E08.pt2.1080p.WEB-DL.x264-GRP1.mkv",
        "Show.S01E08.pt1.1080p.WEB-DL.x264-GRP2.mkv",
        "Show.S01E08.pt2.1080p.WEB-DL.x264-GRP2.mkv",
    ];
    for order in [
        [a1, a2, b1, b2],
        [b2, a1, b1, a2],
        [a2, b2, a1, b1],
        [b2, a2, b1, a1],
    ] {
        let mut rows = scored(&order);
        let (mut copies, _) = split(&mut rows);
        // Whole copies, one after the other.
        assert_eq!(names(&rows), copies.concat(), "{order:?}");
        copies.sort();
        assert_eq!(copies, [[a1, a2], [b1, b2]], "{order:?}");
    }

    // Each copy counts its own parts and keeps its own rank.
    let b3 = "Show.S01E08.pt3.1080p.WEB-DL.x264-GRP2.mkv";
    let whole = "Show.S01E08.1080p.WEB-DL.x264-GRP3.mkv";
    let mut rows = scored(&[b3, whole, a1, a2, b1, b2]);
    let copies = order_episode_parts(&mut rows, |_| Some("folder".into())).copies;
    assert_eq!(names(&rows), [b1, b2, b3, whole, a1, a2]);
    assert_eq!([copies[0].total, copies[1].total], [3, 2]);
    assert_eq!([rows[0].score, rows[4].score], [999, 979]);
    assert!(
        rows[4]
            .provenance
            .as_deref()
            .unwrap()
            .starts_with("Part 1 of 2")
    );
}

#[test]
fn a_part_without_its_own_start_joins_nothing_and_starts_nothing() {
    let [one, two, other] = [
        "Show.S01E08.pt1.1080p.WEB-DL.x264-GRP1.mkv",
        "Show.S01E08.pt2.1080p.WEB-DL.x264-GRP1.mkv",
        "Show.S01E08.pt2.1080p.WEB-DL.x264-GRP2.mkv",
    ];
    let whole = "Show.S01E08.720p.mkv";
    // A complete copy. The stray neither lifts nor scores it.
    let mut rows = scored(&[other, whole, one, two]);
    let (copies, later) = split(&mut rows);
    assert_eq!(copies, [[one, two]]);
    assert_eq!(later, [two, other]);
    assert_eq!(names(&rows), [whole, one, two, other]);
    assert_eq!(
        rows.iter().map(|c| c.score).collect::<Vec<_>>(),
        [989, 979, 979, 979]
    );

    // No complete copy at all.
    let mut rows = scored(&[other, whole, one]);
    let (copies, later) = split(&mut rows);
    assert!(copies.is_empty());
    assert_eq!(later, [other]);
    assert_eq!(names(&rows), [whole, one, other]);
}

#[test]
fn a_later_part_belongs_to_one_copy_and_the_closest_one() {
    let [plain1, plain2, hd1, hd2] = [
        "Show S01E08 pt1.mkv",
        "Show S01E08 pt2.mkv",
        "Show S01E08 pt1 1080p BluRay.mkv",
        "Show S01E08 pt2 1080p BluRay.mkv",
    ];
    for order in [[plain1, hd2, plain2, hd1], [hd1, plain2, hd2, plain1]] {
        let (mut copies, _) = split(&mut scored(&order));
        copies.sort();
        assert_eq!(copies, [[hd1, hd2], [plain1, plain2]]);
    }
    // One part 2 can't continue both.
    let (copies, later) = split(&mut scored(&[plain1, hd1, hd2]));
    assert_eq!(copies, [[hd1, hd2]]);
    assert_eq!(later, [hd2]);
    // What part 2 says about the release holds for part 3.
    let group = |n, g| format!("Show.S01E08.pt{n}.1080p.x264-{g}.mkv");
    let (two, three) = (group(2, "GRP1"), group(3, "GRP2"));
    let (copies, later) = split(&mut scored(&["Show.S01E08.pt1.mkv", &two, &three]));
    assert_eq!(copies, [["Show.S01E08.pt1.mkv", &two]]);
    assert_eq!(later, [two, three]);
}

#[test]
fn an_episode_titled_part_two_survives_next_to_a_split_copy() {
    let whole = "Show S01E08 - Finale Part 2 2160p.mkv";
    let (one, two) = ("Show S01E08 pt1.mkv", "Show S01E08 pt2.mkv");
    let mut rows = scored(&[whole, two, one]);
    let (copies, later) = split(&mut rows);
    assert_eq!(copies, [[one, two]]);
    assert_eq!(later, [two]);
    assert_eq!(names(&rows), [whole, one, two]);
    assert!(!labelled(&rows[0]));
}

#[test]
fn another_title_in_front_of_the_number_is_another_episode() {
    let (one, two) = (
        "Show S01E08 Pilot Part 1 1080p.mkv",
        "Show S01E08 Pilot Part 2 1080p.mkv",
    );
    let whole = "Show S01E08 Finale Part 2 2160p.mkv";
    for order in [[whole, one, two], [two, whole, one], [one, two, whole]] {
        let mut rows = scored(&order);
        let (copies, later) = split(&mut rows);
        assert_eq!(copies, [[one, two]], "{order:?}");
        assert_eq!(later, [two], "{order:?}");
        assert!(!rows.iter().any(|c| c.raw_title == whole && labelled(c)));
        // It keeps its place among the others.
        let first = if order[0] == whole { whole } else { one };
        assert_eq!(names(&rows)[0], first, "{order:?}");
    }
    let (copies, later) = split(&mut scored(&[whole, one]));
    assert!(copies.is_empty() && later.is_empty());

    // The same title from another group is still no beginning.
    let [a1, a2, b2] = [
        "Show.S01E08.Pilot.Part.1.1080p.x264-GRP1.mkv",
        "Show.S01E08.Pilot.Part.2.1080p.x264-GRP1.mkv",
        "Show.S01E08.Pilot.Part.2.1080p.x264-GRP2.mkv",
    ];
    let mut rows = scored(&[b2, a2, a1]);
    let (copies, later) = split(&mut rows);
    assert_eq!(copies, [[a1, a2]]);
    assert_eq!(later, [a2, b2]);
    assert_eq!(names(&rows), [a1, a2, b2]);
}

#[test]
fn a_group_in_front_of_the_part_number_counts() {
    for (name, group, title, heading) in [
        ("Show.S01E08.1080p.x264-GRP1.pt1.mkv", "grp1", "", ""),
        (
            "Show.S01E08.1080p.WEB-DL.DDP5.1.H.264-Ntb.pt1.mkv",
            "ntb",
            "",
            "",
        ),
        (
            "Show.S01E08.1080p.WEB-GRP1.Part.1.Title.One.mkv",
            "grp1",
            "Title One",
            "",
        ),
        ("Show S01E08 1080p x264-GRP1 - Part 1.mkv", "grp1", "", ""),
        ("Show S01E08 [GRP1] Part 1.mkv", "grp1", "", ""),
        ("Show.S01E08-GRP1.pt1.mkv", "grp1", "", ""),
        (
            "Show.S01E08.Pilot.1080p.BluRay.x264-GRP1.pt1.mkv",
            "grp1",
            "",
            "pilot",
        ),
        // Not groups.
        ("Show.S01E08.1080p.WEB-DL.H.264.pt1.mkv", "", "", ""),
        ("Show S01E08 Spider-Man Part 1.mkv", "", "", "spider man"),
        ("Show.S01E08.1080p.Spider-Man.pt1.mkv", "", "", "spider man"),
    ] {
        let label = parse_part(name).unwrap_or_else(|| panic!("no part in {name}"));
        let text = |s: Option<String>| s.unwrap_or_default();
        assert_eq!(
            (label.base.as_str(), label.number),
            ("show s01e08", 1),
            "{name}"
        );
        assert_eq!(
            (text(label.group), text(label.title), label.heading),
            (group.to_owned(), title.to_owned(), heading.to_owned()),
            "{name}"
        );
    }

    let name = |n, group| format!("Show.S01E08.1080p.x264-{group}.pt{n}.mkv");
    let (a1, a2) = (name(1, "GRP1"), name(2, "GRP1"));
    let (b1, b2) = (name(1, "GRP2"), name(2, "GRP2"));
    // Two releases, each without its other half.
    let mut rows = scored(&[&b2, &a1]);
    let (copies, later) = split(&mut rows);
    assert!(copies.is_empty());
    assert_eq!(later, [b2.as_str()]);
    assert_eq!(names(&rows), [&a1, &b2]);
    // Both of them whole.
    let (mut copies, _) = split(&mut scored(&[&b2, &a1, &a2, &b1]));
    copies.sort();
    assert_eq!(copies, [[a1.as_str(), &a2], [&b1, &b2]]);
    // The same group on either side of the number is one release.
    let behind = "Show.S01E08.pt2.1080p.x264-GRP1.mkv";
    let (copies, _) = split(&mut scored(&[&a1, behind]));
    assert_eq!(copies, [[a1.as_str(), behind]]);
}
