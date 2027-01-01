//! Episodes the household stores as several files. The ranker reads the names
//! and orders the parts; this decides which files belong together and keeps
//! every automatic choice at part 1.

use std::collections::HashMap;

use velvet_db::adapters::AdapterCandidateRow;
use velvet_proto::{MediaKind, StreamCandidate, StreamResolveResponse};
use velvet_ranker::parts::{SplitEpisodes, order_episode_parts, parse_part};

use crate::{BrainState, adapters, local};

fn part_number(c: &StreamCandidate) -> Option<u16> {
    (local::is_candidate(c) || adapters::is_candidate(c))
        .then(|| parse_part(c.filename.as_deref().unwrap_or(&c.raw_title)))
        .flatten()
        .map(|p| p.number)
}

fn folder(path: &str) -> &str {
    path.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir)
}

/// Jellyfin and Plex don't tell the folder, only the show and the library.
fn server_scope(row: &AdapterCandidateRow) -> String {
    let (item, file) = (&row.item, &row.variant);
    if file.locator_kind == adapters::webdav::LOCATOR_KIND {
        format!(
            "adapter:{}:{}",
            item.adapter_id,
            folder(&file.locator_value)
        )
    } else {
        format!(
            "adapter:{}:{:?}:{:?}",
            item.adapter_id, item.parent_upstream_id, item.library_keys
        )
    }
}

async fn scope(state: &BrainState, c: &StreamCandidate) -> Option<String> {
    if let Some(id) = local::file_id(&c.id) {
        let file = state.db.local_file(id).await.ok()??;
        return Some(format!(
            "local:{}:{}",
            file.library_id,
            folder(&file.rel_path)
        ));
    }
    let uid = adapters::variant_uid_from_candidate_id(&c.id)?;
    let row = state.db.adapter_variant(uid).await.ok()??;
    Some(server_scope(&row))
}

/// Group the parts of a ranked episode that are in one place.
pub(crate) async fn arrange(
    state: &BrainState,
    kind: MediaKind,
    candidates: &mut Vec<StreamCandidate>,
) -> SplitEpisodes {
    if kind == MediaKind::Movie {
        return SplitEpisodes::default();
    }
    let numbered: Vec<_> = candidates
        .iter()
        .filter_map(|c| Some((c, part_number(c)?)))
        .collect();
    // Almost no episode is split. Don't look anything up for the others.
    if !numbered.iter().any(|(_, n)| *n == 1) || !numbered.iter().any(|(_, n)| *n > 1) {
        return SplitEpisodes::default();
    }
    let mut scopes = HashMap::new();
    for (c, _) in numbered {
        if let Some(scope) = scope(state, c).await {
            scopes.insert(c.id.clone(), scope);
        }
    }
    order_episode_parts(candidates, |c| scopes.get(&c.id).cloned())
}

/// Attach personal progress only after the shared ranking has been filtered for this room.
/// Even a whole-file-only result needs to know when the old position belonged to a missing file.
pub(crate) async fn for_viewer(
    state: &BrainState,
    media_id: &str,
    season: Option<u16>,
    episode: Option<u16>,
    streams: StreamResolveResponse,
) -> anyhow::Result<velvet_proto::ViewerStreamResolveResponse> {
    let mut response = velvet_proto::ViewerStreamResolveResponse {
        streams,
        resume_part: None,
        resume_from_start: false,
    };
    let season = season.or_else(|| velvet_db::is_native_media_id(media_id).then_some(1));
    if let Some(episode) = episode
        && let Some(saved) = state.db.resume_part(media_id, season, episode).await?
    {
        let listed = response
            .streams
            .episode_parts
            .iter()
            .flat_map(|copy| &copy.parts)
            .any(|part| part.candidate_id == saved.candidate_id);
        if listed
            && response
                .streams
                .candidates
                .iter()
                .any(|c| c.id == saved.candidate_id)
        {
            response.resume_part = Some(saved);
        } else {
            response.resume_from_start = true;
        }
    }
    Ok(response)
}

/// Part 1 of the copy that this later part belongs to.
pub(crate) fn start_of<'a>(response: &'a StreamResolveResponse, id: &str) -> Option<&'a str> {
    response
        .episode_parts
        .iter()
        .find(|copy| copy.parts.iter().skip(1).any(|p| p.candidate_id == id))
        .and_then(|copy| copy.parts.first())
        .map(|p| p.candidate_id.as_str())
}

fn playable(c: &StreamCandidate) -> bool {
    c.cached && c.score > 0 && c.veto == 0 && c.veto_line.is_none() && !c.parsed.is_cam
}

/// The season planner can veto what ranked above a later part. Correct its
/// pick before the source-matching rules judge it.
pub(crate) fn start_at_part_one(response: &mut StreamResolveResponse) {
    let later = &response.continuations;
    if response
        .auto_play
        .as_ref()
        .is_some_and(|pick| later.contains(&pick.id))
    {
        response.auto_play = response
            .candidates
            .iter()
            .find(|c| playable(c) && !later.contains(&c.id))
            .cloned();
        if response.auto_play.is_none() {
            response.auto_fallback_indices = Some(Vec::new());
        }
    }
}

/// When part 1 fails to open, part 2 is no substitute. Spell the retries out
/// for clients that would otherwise go through the whole list.
///
/// Without a pick there is nothing to retry. If nobody limited the list, it
/// stays that way: a browser may then look for a file over its bitrate cap,
/// and an empty list would tell it that the profile allows none.
pub(crate) fn limit_retries(response: &mut StreamResolveResponse) {
    if response.continuations.is_empty() {
        return;
    }
    let Some(pick) = &response.auto_play else {
        if response.auto_fallback_indices.is_some() {
            response.auto_fallback_indices = Some(Vec::new());
        }
        return;
    };
    let may_retry = |i: &usize| {
        response.candidates.get(*i).is_some_and(|c| {
            playable(c) && c.id != pick.id && !response.continuations.contains(&c.id)
        })
    };
    let retries = match &response.auto_fallback_indices {
        Some(allowed) => allowed.iter().copied().filter(may_retry).collect(),
        None => (0..response.candidates.len()).filter(may_retry).collect(),
    };
    response.auto_fallback_indices = Some(retries);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::season::radar::tests::{brain, disk, publish, request};
    use velvet_db::local::LocalFileUpdate;
    use velvet_proto::ScreenCaps;

    /// A file `gb` large, indexed as the scanner reads its name, which has to
    /// be S01E08. `n` tells the files apart.
    fn file(n: u16, path: &str, gb: i64) -> LocalFileUpdate {
        let mut f = disk(n);
        f.file.rel_path = path.into();
        f.file.revision.size_bytes = gb * 1_000_000_000;
        f.units = crate::local::matcher::parse(path.as_ref(), local::LocalLibraryKind::Mixed).units;
        let found: Vec<_> = f.units.iter().map(|u| (u.season, u.episode)).collect();
        assert_eq!(found, [(1, 8)], "{path}");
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
    async fn split_resume_is_personal_even_on_a_cached_resolve() -> anyhow::Result<()> {
        use serde_json::{Value, json};
        use velvet_db::viewer;

        let (_dir, state) = brain().await;
        let files = [
            file(1, "Story/Story s01e08 Part 1.mkv", 1),
            file(2, "Story/Story s01e08 Part 2.mkv", 2),
        ];
        publish(&state, &files).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/api/v1", listener.local_addr()?);
        let server = tokio::spawn(crate::http::serve(listener, state.clone()));
        let client = reqwest::Client::new();
        let resolve = || {
            client
                .post(format!("{base}/streams/resolve"))
                .json(&request(8))
        };
        let report = |candidate: &str| {
            client.post(format!("{base}/progress")).json(&json!({
                "viewer_id": "household", "media_id": "series:4321", "kind": "series", "title": "Story",
                "season": 1, "episode": 8, "position_secs": 115.0, "duration_secs": 120.0, "percent": 85,
                "watched": false, "last_played": chrono::Utc::now(),
                "part_bookmark": {"candidate_id": candidate, "start_secs": 0}
            }))
        };
        let initial: Value = resolve().send().await?.error_for_status()?.json().await?;
        assert!(initial.get("resume_part").is_none());
        for invalid in [" ".to_string(), "x".repeat(257)] {
            assert_eq!(
                report(&invalid).send().await?.status(),
                reqwest::StatusCode::BAD_REQUEST
            );
        }
        let ack: Value = report(&id(&files[1]))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(ack["applied"], true);
        let resumed: Value = resolve().send().await?.error_for_status()?.json().await?;
        assert_eq!(
            resumed["resume_part"],
            json!({"candidate_id":id(&files[1]),"start_secs":0.0,"bookmark_secs":115.0})
        );
        assert_eq!(resumed["auto_play"]["id"], id(&files[0]));
        for other in [viewer::GUEST, "viewer:sam"] {
            let cached = state.resolve_streams(request(8)).await?;
            let response = viewer::scope(
                other.into(),
                for_viewer(&state, "series:4321", Some(1), Some(8), cached),
            )
            .await?;
            assert!(response.resume_part.is_none() && !response.resume_from_start);
        }
        report("local:removed").send().await?.error_for_status()?;
        let missing: Value = resolve().send().await?.error_for_status()?.json().await?;
        assert!(missing.get("resume_part").is_none());
        assert_eq!(missing["resume_from_start"], true);
        assert!(!missing.to_string().contains("local:removed"));
        server.abort();
        Ok(())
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
            let wire = serde_json::to_value(&r).unwrap();
            assert!(
                wire.get("continuations").is_none(),
                "only the Brain needs it"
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
    async fn a_whole_episode_titled_part_two_plays_next_to_a_split_copy() {
        let (_dir, state) = brain().await;
        let files = [
            file(1, "A/Story S01E08 pt1 1080p.mkv", 1),
            file(2, "A/Story S01E08 pt2 1080p.mkv", 1),
            file(3, "B/Story S01E08 - Finale Part 2 2160p.mkv", 9),
            file(4, "C/Story S01E08 - Finale Part 2 1080p.mkv", 1),
        ];
        publish(&state, &files).await;
        let r = state.resolve_streams(request(8)).await.unwrap();
        assert_eq!(r.episode_parts.len(), 1);
        assert_eq!(r.continuations, [id(&files[1])]);
        assert_eq!(r.auto_play.as_ref().unwrap().id, id(&files[2]));

        // The other one stays a retry, unlike part 2 of the split copy.
        let at = |f| ids(&r).iter().position(|i| *i == id(f)).unwrap();
        let mut free = r.clone();
        free.auto_fallback_indices = None;
        limit_retries(&mut free);
        let mut expected = vec![at(&files[0]), at(&files[3])];
        expected.sort_unstable();
        assert_eq!(free.auto_fallback_indices, Some(expected));
    }

    #[tokio::test]
    async fn a_lone_later_part_starts_nothing() {
        let (_dir, state) = brain().await;
        let files = [
            file(1, "Story/Story.S01E08.pt1.720p.x264-GRP1.mkv", 1),
            file(2, "Story/Story.S01E08.pt2.1080p.BluRay.x264-GRP2.mkv", 6),
        ];
        publish(&state, &files).await;
        let r = state.resolve_streams(request(8)).await.unwrap();
        assert!(r.episode_parts.is_empty(), "two releases");
        assert_eq!(r.auto_play.unwrap().id, id(&files[0]));
        assert_eq!(r.auto_fallback_indices, Some(vec![]));
    }

    #[tokio::test]
    async fn no_pick_or_retry_is_a_later_part() {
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
        let settle = |pick: Option<usize>, allowed: Option<Vec<usize>>, vetoed: &[usize]| {
            let mut r = ranked.clone();
            for &i in vetoed {
                r.candidates[i].veto = 1;
            }
            r.auto_play = pick.map(|i| r.candidates[i].clone());
            r.auto_fallback_indices = allowed;
            start_at_part_one(&mut r);
            limit_retries(&mut r);
            let pick = r.auto_play.map(|c| c.id);
            (pick, r.auto_fallback_indices)
        };
        let start = Some(id(&files[0]));

        // The pick itself is never a retry, nor is a file that can't play.
        assert_eq!(
            settle(Some(one), None, &[]),
            (start.clone(), Some(vec![whole]))
        );
        assert_eq!(
            settle(Some(one), None, &[whole]),
            (start.clone(), Some(vec![]))
        );
        let all = Some(vec![one, two, whole]);
        assert_eq!(
            settle(Some(one), all, &[]),
            (start.clone(), Some(vec![whole]))
        );
        assert_eq!(
            settle(Some(one), Some(vec![]), &[]),
            (start.clone(), Some(vec![]))
        );

        // The season planner vetoed what was in front of part 2.
        assert_eq!(settle(Some(two), None, &[]).0, start);
        let fallback = (Some(id(&files[2])), Some(vec![]));
        assert_eq!(settle(Some(two), None, &[one]), fallback);
        assert_eq!(settle(Some(two), None, &[one, whole]), (None, Some(vec![])));

        // Without a pick a limited list is empty, and no list stays no list.
        assert_eq!(settle(None, Some(vec![whole]), &[]), (None, Some(vec![])));
        assert_eq!(settle(None, None, &[]), (None, None));

        // So a screen without a pick can still look for a file over its cap.
        let screen = ScreenCaps {
            mse: true,
            ..Default::default()
        };
        let mut r = ranked.clone();
        r.auto_play = None;
        r.auto_fallback_indices = None;
        for c in &mut r.candidates {
            c.veto = velvet_ranker::VETO_OVER_LINK;
            c.parsed.codec = "AVC".into();
        }
        limit_retries(&mut r);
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
