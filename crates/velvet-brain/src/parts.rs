//! Episodes the household stores as several files. The ranker reads the names
//! and orders the parts; this decides which files belong together and keeps
//! every automatic choice at part 1.

use std::collections::HashMap;

use velvet_proto::{MediaKind, StreamCandidate, StreamResolveResponse};
use velvet_ranker::parts::{order_episode_parts, parse_part};

use crate::{BrainState, adapters, local};

/// A file whose name says it continues an episode. Only meaningful once the
/// response lists a split copy, since a title can end in a number as well.
fn continues(c: &StreamCandidate) -> bool {
    (local::is_candidate(c) || adapters::is_candidate(c))
        && parse_part(c.filename.as_deref().unwrap_or(&c.raw_title)).is_some_and(|p| p.number > 1)
}

/// What an automatic play may start with.
pub(crate) fn can_start(response: &StreamResolveResponse, c: &StreamCandidate) -> bool {
    response.episode_parts.is_empty() || !continues(c)
}

/// Group the parts of a ranked episode. Local files have to share a folder,
/// media-server files a server.
pub(crate) async fn arrange(
    state: &BrainState,
    kind: MediaKind,
    candidates: &mut Vec<StreamCandidate>,
) -> Vec<velvet_proto::EpisodeParts> {
    if kind == MediaKind::Movie || !candidates.iter().any(continues) {
        return Vec::new();
    }
    let mut scopes = HashMap::new();
    for c in candidates.iter() {
        let scope = if let Some(id) = local::file_id(&c.id) {
            let Ok(Some(file)) = state.db.local_file(id).await else {
                continue;
            };
            let folder = file.rel_path.rsplit_once('/').map_or("", |(dir, _)| dir);
            format!("local:{}:{folder}", file.library_id)
        } else if let Some(id) =
            adapters::variant_uid_from_candidate_id(&c.id).and_then(adapters::adapter_id_from_uid)
        {
            format!("adapter:{id}")
        } else {
            continue;
        };
        scopes.insert(c.id.clone(), scope);
    }
    order_episode_parts(candidates, |c| scopes.get(&c.id).cloned())
}

/// A saved pin, a planned file or a retry can name any candidate. Once the
/// planners are done, move a pick of a later part to the start of its copy and
/// take the later parts out of the retries: when part 1 fails to open, part 2
/// is no substitute.
pub(crate) fn start_at_part_one(response: &mut StreamResolveResponse) {
    let Some(pick) = response
        .auto_play
        .as_ref()
        .filter(|_| !response.episode_parts.is_empty())
    else {
        return;
    };
    let starts: Vec<usize> = (0..response.candidates.len())
        .filter(|&i| can_start(response, &response.candidates[i]))
        .collect();
    let retries: Vec<usize> = match &response.auto_fallback_indices {
        Some(allowed) => allowed
            .iter()
            .copied()
            .filter(|i| starts.contains(i))
            .collect(),
        None => starts,
    };
    if !can_start(response, pick) {
        let playable = |c: &&StreamCandidate| {
            c.cached && c.score > 0 && c.veto == 0 && c.veto_line.is_none() && !c.parsed.is_cam
        };
        let first = response
            .episode_parts
            .iter()
            .find(|copy| copy.parts.iter().any(|p| p.candidate_id == pick.id))
            .and_then(|copy| copy.parts.first());
        response.auto_play = response
            .candidates
            .iter()
            .find(|c| first.is_some_and(|p| p.candidate_id == c.id))
            .filter(playable)
            .or_else(|| {
                retries
                    .iter()
                    .map(|&i| &response.candidates[i])
                    .find(playable)
            })
            .cloned();
    }
    response.auto_fallback_indices = Some(retries);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::season::radar::tests::{brain, disk, publish, request};
    use velvet_db::local::LocalFileUpdate;
    use velvet_proto::ScreenCaps;

    /// A file of S01E08, `gb` large. `n` tells the files apart.
    fn file(n: u16, path: &str, gb: i64) -> LocalFileUpdate {
        let mut f = disk(n);
        f.file.rel_path = path.into();
        f.file.revision.size_bytes = gb * 1_000_000_000;
        f.units[0].episode = 8;
        // Ranked by name and size, as before the first probe.
        f.facts = None;
        f
    }

    fn id(f: &LocalFileUpdate) -> String {
        format!("local:{}", f.file.file_id)
    }

    fn ids(r: &StreamResolveResponse) -> Vec<String> {
        r.candidates.iter().map(|c| c.id.clone()).collect()
    }

    #[tokio::test]
    async fn a_split_episode_starts_at_part_one_and_lists_the_rest_in_order() {
        let (_dir, state) = brain().await;
        let parts = [
            file(1, "Story/Story s01e08 Part 1 Title One.mkv", 1),
            file(2, "Story/Story s01e08 Part 2 Title Two.mkv", 2),
            file(3, "Story/Story s01e08 Part 3 Title Three.mkv", 6),
        ];
        publish(&state, &parts).await;
        // The second resolve comes from the cache.
        for _ in 0..2 {
            let r = state.resolve_streams(request(8)).await.unwrap();
            assert_eq!(ids(&r), parts.each_ref().map(id));
            assert_eq!(r.auto_play.as_ref().unwrap().id, id(&parts[0]));
            // If part 1 fails to open, nothing else is this episode's start.
            assert_eq!(r.auto_fallback_indices, Some(vec![]));
            assert_eq!((r.episode_parts.len(), r.episode_parts[0].total), (1, 3));
            let listed: Vec<_> = r.episode_parts[0]
                .parts
                .iter()
                .map(|p| (p.part, p.candidate_id.clone(), p.title.clone().unwrap()))
                .collect();
            assert_eq!(
                listed,
                [
                    (1, id(&parts[0]), "Title One".into()),
                    (2, id(&parts[1]), "Title Two".into()),
                    (3, id(&parts[2]), "Title Three".into()),
                ]
            );
            for (c, n) in r.candidates.iter().zip(1..) {
                let line = c.provenance.as_deref().unwrap();
                assert!(line.starts_with(&format!("Part {n} of 3 · ")), "{line}");
            }
        }
    }

    #[tokio::test]
    async fn whole_files_and_other_folders_are_not_parts() {
        for [low, high] in [
            [
                "Story/Story S01E08 720p.mkv",
                "Story/Story S01E08 1080p BluRay.mkv",
            ],
            [
                "A/Story S01E08 Part 1 720p.mkv",
                "B/Story S01E08 Part 2 1080p BluRay.mkv",
            ],
        ] {
            let (_dir, state) = brain().await;
            let files = [file(1, low, 1), file(2, high, 4)];
            publish(&state, &files).await;
            let r = state.resolve_streams(request(8)).await.unwrap();
            assert_eq!(ids(&r), [id(&files[1]), id(&files[0])]);
            assert_eq!(r.auto_play.as_ref().unwrap().id, id(&files[1]));
            assert!(r.episode_parts.is_empty());
            // Older clients see the response they always did.
            let wire = serde_json::to_value(&r).unwrap();
            assert!(wire.get("episode_parts").is_none());
        }
    }

    #[tokio::test]
    async fn no_planner_or_browser_starts_a_later_part() {
        let (_dir, state) = brain().await;
        let files = [
            file(1, "Story/Story - S01E08 - pt1.mkv", 1),
            file(2, "Story/Story - S01E08 - pt2.mkv", 4),
            file(3, "Whole/Story S01E08.mkv", 1),
        ];
        publish(&state, &files).await;
        let ranked = state.resolve_streams(request(8)).await.unwrap();
        let [one, two, whole] = files.each_ref().map(|f| {
            let at = ids(&ranked).iter().position(|i| *i == id(f)).unwrap();
            assert!(ranked.candidates[at].score > 0);
            at
        });

        // A plan that chose part 2, free to retry or limited to some files.
        for allowed in [None, Some(vec![two, whole]), Some(vec![])] {
            let mut r = ranked.clone();
            r.auto_play = Some(r.candidates[two].clone());
            r.auto_fallback_indices.clone_from(&allowed);
            start_at_part_one(&mut r);
            assert_eq!(r.auto_play.unwrap().id, id(&files[0]));
            let retries = r.auto_fallback_indices.unwrap();
            assert!(!retries.contains(&two));
            assert_eq!(
                retries.contains(&whole),
                allowed.is_none_or(|a| a.contains(&whole))
            );
        }
        // Part 1 can't play here, so only a whole copy is left.
        let mut r = ranked.clone();
        r.candidates[one].veto = 1;
        r.auto_play = Some(r.candidates[two].clone());
        r.auto_fallback_indices = None;
        start_at_part_one(&mut r);
        assert_eq!(r.auto_play.unwrap().id, id(&files[2]));
        let mut r = ranked.clone();
        r.candidates[one].veto = 1;
        r.auto_play = Some(r.candidates[two].clone());
        r.auto_fallback_indices = Some(vec![two]);
        start_at_part_one(&mut r);
        assert!(r.auto_play.is_none());
        assert_eq!(r.auto_fallback_indices, Some(vec![]));

        // A screen with no automatic pick of its own.
        let screen = ScreenCaps {
            mse: true,
            ..Default::default()
        };
        let mut r = ranked;
        r.auto_play = None;
        r.auto_fallback_indices = None;
        for c in &mut r.candidates {
            c.veto = velvet_ranker::VETO_OVER_LINK;
            c.parsed.codec = "AVC".into();
        }
        let picks = crate::watch::routes::automatic_shortlist(&r, &screen, true);
        assert!(!picks.is_empty());
        assert!(picks.iter().all(|c| c.id != id(&files[1])));
    }

    #[tokio::test]
    async fn the_lookup_finds_every_way_to_write_a_part() {
        let (_dir, state) = brain().await;
        for names in [
            ["Story - S01E08 - pt1.mkv", "Story - S01E08 - pt2.mkv"],
            ["Story.S01E08.Part.1.mkv", "Story.S01E08.Part.2.mkv"],
            ["Story S01E08 Part-1.mkv", "Story S01E08 Part-2.mkv"],
            ["Story_S01E08_Part_1.mkv", "Story_S01E08_Part_2.mkv"],
            ["Story S01E08 part1.mkv", "Story S01E08 part2.mkv"],
            ["Story S01E08-pt1.mkv", "Story S01E08-pt2.mkv"],
            ["Story 1x08 Part 1.mkv", "Story 1x08 Part 2.mkv"],
            [
                "Story S01E08 Title Part 1.mkv",
                "Story S01E08 Title Part 2.mkv",
            ],
        ] {
            let mut files = [
                file(1, &format!("Story/{}", names[0]), 1),
                file(2, &format!("Story/{}", names[1]), 3),
            ];
            for f in &mut files {
                f.file.revision.mtime_ns += 1;
            }
            publish(&state, &files).await;
            state.prefetch.clear_resolve_cache();
            let r = state.resolve_streams(request(8)).await.unwrap();
            assert_eq!(ids(&r), files.each_ref().map(id), "{names:?}");
            assert_eq!(r.episode_parts.len(), 1, "{names:?}");
        }
    }
}
