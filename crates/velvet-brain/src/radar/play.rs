//! Radar never supplies a playable URL or bypasses a fresh interactive
//! resolve. Reuse its choice only when that exact file is eligible again.
//! Manual choices remain in the ordinary list, in the ordinary order.
use std::collections::{HashMap, HashSet};

use crate::{
    BrainState, pins, preflight,
    season::{Context, InspectedFile, Quality, radar::Hint},
};
use velvet_db::viewer;
use velvet_proto::{
    MediaKind, StreamCandidate, StreamResolveRequest, StreamResolveResponse, UnitKind, WatchCut,
    pins::{PinFile, PinFileState, PinInventory},
    profiles::{GUEST, Profile, SourceMatching},
};
use velvet_ranker::Why;

#[cfg(test)]
pub(crate) mod tests;

/// Resolve before looking in the prefetch cache. This also applies when a
/// player omits its preferences, for example while queuing Play Next.
pub(crate) async fn prepare(
    state: &BrainState,
    request: &mut StreamResolveRequest,
) -> anyhow::Result<Option<Profile>> {
    let id = viewer::current();
    if id == GUEST || id.starts_with("viewer:") {
        return Ok(None);
    }
    let p = super::preferences(state, &id).await?;
    if request.preferred_audio_lang.is_none() {
        request.preferred_audio_lang = p.audio_language.clone()
    }
    if request.preferred_subtitle_lang.is_none() {
        request.preferred_subtitle_lang = p.subtitle_language.clone()
    }
    // Anime modes are applied after canonical franchise resolution.
    // Movies and live-action television only use the explicit languages.
    Ok(Some(p))
}

fn eligible(c: &StreamCandidate) -> bool {
    c.cached && c.score > 0 && c.veto == 0 && !c.parsed.is_cam && c.veto_line.is_none()
}

fn owned(c: &StreamCandidate) -> bool {
    crate::local::is_candidate(c) || crate::adapters::is_candidate(c)
}

/// The ordinary movie filter deliberately retains plausible results if no
/// name matches. Exact requires a positive match for this particular file.
pub(crate) fn movie_identity(
    request: &StreamResolveRequest,
    c: &StreamCandidate,
    alternate_titles: &[String],
) -> bool {
    if request.season.is_some()
        || request.episode.is_some()
        || request.unit.is_some()
        || crate::parse_tmdb_id(&request.media_id).is_some_and(|id| {
            !request.media_id.starts_with("movie:") || request.ids.tmdb.is_some_and(|t| t != id)
        })
        || c.direct_url.is_some()
        || velvet_plugins::PluginHost::is_playback_stream(&c.id)
        || crate::is_legacy_release(&c.raw_title, c.filename.as_deref())
        || !crate::episode_markers(c.raw_title.lines().next().unwrap_or_default()).is_empty()
    {
        return false;
    }
    let Some(path) = c.filename.as_deref().and_then(pins::normalize_path) else {
        return false;
    };
    if pins::is_noise(&path)
        || pins::episode_span(&path).is_some()
        || !crate::episode_markers(&path).is_empty()
    {
        return false;
    }
    if owned(c) {
        // The library index identifies the movie even for unlabelled files.
        return c.debrid_provider.is_none();
    }
    c.debrid_provider.is_some()
        && c.info_hash
            .as_deref()
            .and_then(velvet_plugins::canonical_info_hash)
            .is_some()
        && std::iter::once(&request.title)
            .chain(alternate_titles)
            .any(|name| {
                let wanted = crate::significant_title_tokens(name);
                crate::season::radar::movie_file_matches(&wanted, request.year, &path)
                    && crate::movie_candidate_matches_tokens(
                        &wanted,
                        request.year,
                        &c.raw_title,
                        Some(&path),
                    )
            })
}

/// A scope containing every *aired* unit can still be a weekly publication.
/// Require independent evidence of closure without hydrating any metadata.
async fn closed(
    state: &BrainState,
    request: &StreamResolveRequest,
    r: &StreamResolveResponse,
) -> bool {
    let Some(plan) = &r.season_plan else {
        return false;
    };
    let Some(count) = plan.aired.filter(|&n| n > 0) else {
        return false;
    };
    if plan.schedule_unknown || plan.future != 0 || !(1..=count).contains(&plan.episode) {
        return false;
    }
    let Some(season) = plan.season else {
        // Target::load only admits a complete native run for a finished cour.
        let Some(work) = plan.work_id else {
            return false;
        };
        return state.db.work_schedule(work).await.is_ok_and(|s| {
            s.and_then(|s| s.next_airing_at)
                .is_none_or(|t| t <= chrono::Utc::now().timestamp())
        });
    };
    let Some(id) = crate::parse_tmdb_id(&request.media_id) else {
        return false;
    };
    let Ok(Some(raw)) = state.db.kv_get(&format!("tmdb:tv:{id}")).await else {
        return false;
    };
    let Ok(show) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let last = &show["last_episode_to_air"];
    let this = |ep: &serde_json::Value| ep["season_number"].as_u64() == Some(u64::from(season));
    if this(&show["next_episode_to_air"])
        || (this(last)
            && (last["episode_number"].as_u64() != Some(u64::from(count))
                || last["air_date"].as_str().is_some_and(|day| {
                    !chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
                        .is_ok_and(|d| d <= chrono::Utc::now().date_naive())
                })))
    {
        return false;
    }
    (show["status"].as_str() == Some("Ended")
        && show["in_production"].as_bool() != Some(true)
        && show["next_episode_to_air"].is_null())
        || (this(last) && last["episode_type"].as_str() == Some("finale"))
}

fn remembered(r: &StreamResolveResponse) -> Option<usize> {
    r.season_plan
        .as_ref()?
        .sources
        .iter()
        .find(|s| s.remembered && r.candidates.get(s.index).is_some_and(eligible))
        .map(|s| s.index)
}

fn tier(c: &StreamCandidate) -> Option<Quality> {
    let q = Quality::from(Why(c.why));
    (q.height != 0).then_some(q)
}

async fn confirmed_movies(
    state: &BrainState,
    request: &StreamResolveRequest,
    work: Option<i64>,
    ctx: &Context,
    candidates: &[StreamCandidate],
    hint: Option<&Hint>,
) -> Vec<usize> {
    if let Some(work) = work
        && !state.db.get_work(work).await.is_ok_and(|row| {
            row.is_some_and(|w| {
                w.entity_kind == velvet_proto::EntityKind::Movie && w.domain.is_core()
            })
        })
    {
        return Vec::new();
    }
    let mut indices = ctx.confirmed_movies.clone();
    if let Some(hint) = hint {
        // A TV hint alone cannot certify this browser's decoder or required
        // tracks. Keep the proof attached to the exact ranked candidate.
        indices.retain(|&i| candidates.get(i).is_some_and(|c| hint.matches(c)));
    }
    if indices
        .iter()
        .any(|&i| candidates.get(i).is_some_and(owned))
    {
        let current = Hint::owned_movies(state, request, work)
            .await
            .unwrap_or_default();
        indices.retain(|&i| {
            candidates
                .get(i)
                .is_some_and(|c| !owned(c) || current.iter().any(|h| h.matches(c)))
        });
    }
    indices
}

/// If the current offer is gone, anchor gap filling to the nearest verified
/// unit of this season/cour. A pin for a different season carries no tier.
fn saved_file<'a>(
    request: &StreamResolveRequest,
    saved: &'a PinInventory,
) -> Option<(&'a PinFile, Option<i64>)> {
    let unit = request.episode.map(u32::from).or(request.unit)?;
    let season = if velvet_db::is_native_media_id(&request.media_id) {
        None
    } else {
        request.season
    };
    let (file, episode) = saved
        .files
        .iter()
        .filter_map(|file| {
            let span = file.span?;
            (file.state == PinFileState::Verified
                && span.unit_kind == UnitKind::Episode
                && span.season_num == season)
                .then_some((file, span.unit_start))
        })
        .min_by_key(|(_, n)| (n.abs_diff(unit), *n))?;
    let unique = saved
        .files
        .iter()
        .filter(|f| f.byte_length == file.byte_length)
        .count()
        == 1;
    let alternate = unique
        .then(|| {
            preflight::file_key(
                request.kind,
                None,
                season.or(Some(1)),
                u16::try_from(episode).ok(),
            )
        })
        .filter(|&k| preflight::is_episode_key(k));
    Some((file, alternate))
}

#[derive(Default)]
pub(super) struct Proof {
    active: bool,
    gap: Option<Quality>,
    confirmed: Vec<usize>,
    blocked: HashSet<usize>,
}

fn manual(response: &mut StreamResolveResponse) {
    response.auto_play = None;
    // None means the legacy browser/TV may build its own queue.
    response.auto_fallback_indices = Some(Vec::new());
}

pub(super) fn choose(
    response: &mut StreamResolveResponse,
    mode: SourceMatching,
    hint: Option<&Hint>,
    proof: Option<&Proof>,
) {
    let empty = Proof::default();
    let proof = proof.unwrap_or(&empty);
    if response.auto_play.is_none() {
        if mode == SourceMatching::Exact
            || !proof.blocked.is_empty()
            || proof.gap.is_some()
            || (mode == SourceMatching::Balanced && hint.is_some())
        {
            manual(response);
        }
        return;
    }
    let candidates = &response.candidates;
    let allowed = |i: usize| {
        !proof.blocked.contains(&i)
            && candidates
                .get(i)
                .is_some_and(|c| eligible(c) && !response.continuations.contains(&c.id))
    };
    let first = (0..candidates.len()).find(|&i| allowed(i));
    let pinned = remembered(response).filter(|&i| allowed(i));
    let matched =
        hint.and_then(|h| (0..candidates.len()).find(|&i| allowed(i) && h.matches(&candidates[i])));
    // Radar plans one file per episode and may have picked a later part of a
    // split one. Part 1 of that very copy stands in for it, in the same tier.
    // Exact asks for the planned file itself, and that can't start.
    let matched = matched.or_else(|| {
        let hint = hint.filter(|_| mode != SourceMatching::Exact)?;
        let planned = candidates.iter().find(|c| hint.matches(c))?;
        let first = crate::parts::start_of(response, &planned.id)?;
        (0..candidates.len()).find(|&i| {
            candidates[i].id == first
                && allowed(i)
                && tier(&candidates[i]) == hint.quality.or_else(|| tier(planned))
        })
    });
    // A fresh scraper can omit the torrent index that keyed the probe used
    // by Radar. For that file keep the assessed tier through every retry.
    let quality_at = |i: usize| {
        if Some(i) == matched
            && let Some(q) = hint.and_then(|h| h.quality)
        {
            Some(q)
        } else {
            tier(&candidates[i])
        }
    };
    // The planner already moved a proven pin to the front when the quality
    // floor and owned-source ordering allowed it. A remembered flag alone
    // must never promote a learned release that lost that comparison.
    let preferred = pinned.filter(|&i| first == Some(i));
    if mode == SourceMatching::Balanced
        && let Some(q) = pinned.and_then(quality_at)
        && first
            .and_then(quality_at)
            .is_none_or(|top| top.height < q.height)
    {
        // The ordinary floor can also favor a lower-resolution owned copy.
        // Neither silently demote the edition nor override that ordering.
        return manual(response);
    }
    let active = proof.active
        || response
            .season_plan
            .as_ref()
            .is_some_and(|s| s.remembered.is_some());
    let selected = match mode {
        SourceMatching::Exact if active || pinned.is_some() => preferred,
        SourceMatching::Exact if hint.is_some() => matched,
        SourceMatching::Exact => proof.confirmed.iter().copied().find(|&i| allowed(i)),
        _ if preferred.is_some() => preferred,
        // A present pin below the floor yields to the higher-ranked source.
        _ if pinned.is_some() => first,
        SourceMatching::Balanced if proof.gap.is_some() => {
            let fits = |&i: &usize| quality_at(i) == proof.gap;
            matched
                .filter(fits)
                .or_else(|| (0..candidates.len()).filter(|&i| allowed(i)).find(fits))
        }
        SourceMatching::Balanced if hint.is_some() => matched,
        _ => matched.or(first),
    };
    let Some(index) = selected else {
        manual(response);
        return;
    };
    let primary = &candidates[index];
    let quality = quality_at(index);
    response.auto_play = Some(primary.clone());
    response.auto_fallback_indices = match mode {
        SourceMatching::Exact => Some(Vec::new()),
        SourceMatching::Flexible if proof.blocked.is_empty() => None,
        _ => Some(
            candidates
                .iter()
                .enumerate()
                .filter_map(|(i, c)| {
                    (allowed(i)
                        && c.id != primary.id
                        && (mode == SourceMatching::Flexible
                            || (quality.is_some() && quality_at(i) == quality)))
                        .then_some(i)
                })
                .collect(),
        ),
    };
}

/// The ledger is shared across cuts, viewers and suppliers. Never let a
/// cached rank, a stale Radar hint or a missing planner bypass it. For a pack
/// with a known defect, an unidentified file isn't safe to choose silently.
async fn blocked_files(
    state: &BrainState,
    work: i64,
    candidates: &[StreamCandidate],
    inspected: &[InspectedFile],
) -> HashSet<usize> {
    let mut ledger = HashMap::new();
    let mut blocked = HashSet::new();
    for (i, c) in candidates.iter().enumerate().filter(|(_, c)| c.cached) {
        let Some(hash) = c.info_hash.as_deref().and_then(pins::normalize_hash) else {
            continue;
        };
        let entry = match ledger.entry(hash) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let defects = state
                    .db
                    .print_defects(work, entry.key(), velvet_db::pins::MAX_PIN_FILES)
                    .await
                    .ok();
                entry.insert(defects)
            }
        };
        let Some(defects) = entry else {
            blocked.insert(i);
            continue;
        };
        if defects.is_empty() {
            continue;
        }
        let affected = if let Some(file) = inspected.iter().find(|f| f.index == i) {
            defects.contains(&(file.path.clone(), file.bytes))
        } else if let Some(name) = c.filename.as_deref().and_then(pins::normalize_path) {
            defects.iter().any(|(path, size)| {
                (path == &name || (!name.contains('/') && path.rsplit('/').next() == Some(&name)))
                    && (c.size_bytes == 0 || c.file_idx.is_none() || c.size_bytes == *size)
            })
        } else {
            true
        };
        if affected {
            blocked.insert(i);
        }
    }
    blocked
}

/// Return the private Radar identity only for the Exact primary it corroborated.
/// The plan can change between resolve and play, so never look it up a second time.
pub(crate) async fn apply(
    state: &BrainState,
    profile: Option<&Profile>,
    request: &StreamResolveRequest,
    response: &mut StreamResolveResponse,
    context: Option<&Context>,
    inspected: &[InspectedFile],
    required: (bool, bool),
) -> Option<Hint> {
    let mode = profile.map_or(SourceMatching::Flexible, |p| p.source_matching);
    if mode == SourceMatching::Exact {
        response.auto_fallback_indices = Some(Vec::new());
        let Some(ctx) = context else {
            manual(response);
            return None;
        };
        if response.auto_play.is_none() || !ctx.valid_for_exact(state, request, required).await {
            manual(response);
            return None;
        }
    }
    if response.candidates.is_empty() {
        return None;
    }
    let mut proof = Proof::default();
    let work = if let Some(work) = response.season_plan.as_ref().and_then(|s| s.work_id) {
        Some(work)
    } else {
        let Ok(work) = state.db.resolve_legacy_media_id(&request.media_id).await else {
            manual(response);
            return None;
        };
        if mode == SourceMatching::Exact && request.work_id.is_some() && request.work_id != work {
            manual(response);
            return None;
        }
        work.or(request.work_id)
    };
    if let Some(work) = work {
        proof.blocked = blocked_files(state, work, &response.candidates, inspected).await;
    }
    let Some(p) = profile else {
        if !proof.blocked.is_empty() {
            choose(response, mode, None, Some(&proof));
        }
        return None;
    };
    let room = request
        .screen
        .as_ref()
        .and_then(|_| crate::profiles::current_device());
    let screen = request.device_id.as_deref().or(room.as_deref());
    let key = state.db.saved_key(&request.media_id, request.work_id);
    let mut hint = if let Some(screen) = screen
        && let Some(key) = key.as_deref()
        && let Ok(prefs) = crate::household::load_playback_prefs(state).await
        && let Some((hint, revision, generation)) = state.radar.hint(
            &p.id,
            key,
            screen,
            &super::policy(
                state,
                p,
                screen,
                !preflight::wants_dialogue_subtitles(&prefs),
            ),
            request,
        )
        && state
            .db
            .radar_plan_current(screen, key, &revision, generation)
            .await
            .unwrap_or(false)
    {
        Some(hint)
    } else {
        None
    };
    if request.kind == MediaKind::Movie && mode != SourceMatching::Exact && hint.is_none() {
        // A standalone movie without a planned edition keeps the ordinary
        // retry queue, except for known defective files.
        if !proof.blocked.is_empty() {
            choose(response, SourceMatching::Flexible, None, Some(&proof));
        }
        return None;
    }
    if let Some(ctx) = context {
        if request.kind != MediaKind::Movie
            && let Some(work) = work
            && mode != SourceMatching::Flexible
        {
            let Ok(choice) = state.db.print_choice(work, WatchCut::Default).await else {
                manual(response);
                return None;
            };
            proof.active = choice.pin.is_some();
            if response
                .season_plan
                .as_ref()
                .is_some_and(|s| s.remembered != choice.epoch.active)
            {
                manual(response);
                return None;
            }
            if mode == SourceMatching::Balanced
                && proof.active
                && remembered(response).is_none_or(|i| proof.blocked.contains(&i))
            {
                let Ok(saved) = state.db.print_pin(work, WatchCut::Default).await else {
                    manual(response);
                    return None;
                };
                if Some(saved.pin.revision) != choice.epoch.active {
                    manual(response);
                    return None;
                }
                if let Some((file, alternate)) = saved_file(request, &saved) {
                    proof.gap = ctx
                        .file_quality(
                            state,
                            &saved.pin.spec.info_hash,
                            file.torrent_index(),
                            &file.file_path,
                            file.byte_length,
                            alternate,
                        )
                        .await
                        .map(|(tier, _)| tier);
                    if proof.gap.is_none() {
                        manual(response);
                        return None;
                    }
                }
            }
        }
        if mode == SourceMatching::Balanced
            && let Some(h) = &mut hint
        {
            h.refresh_quality(state, ctx, request).await;
        }
        if mode == SourceMatching::Balanced
            && proof.gap.is_none()
            && let Some(h) = &hint
            && !response
                .candidates
                .iter()
                .enumerate()
                .any(|(i, c)| !proof.blocked.contains(&i) && h.matches(c))
        {
            proof.gap = h.quality;
        }
        if mode == SourceMatching::Exact {
            if request.kind == MediaKind::Movie {
                proof.confirmed = confirmed_movies(
                    state,
                    request,
                    work,
                    ctx,
                    &response.candidates,
                    hint.as_ref(),
                )
                .await;
            } else if hint.is_none()
                && !proof.active
                && inspected.iter().any(|f| f.consistent)
                && closed(state, request, response).await
            {
                proof.confirmed = inspected
                    .iter()
                    .filter(|f| f.consistent)
                    .map(|f| f.index)
                    .collect();
                proof.confirmed.sort_unstable();
            }
        }
    }
    // Exact movies still require the browser's own confirmation above.
    let for_choice = hint
        .as_ref()
        .filter(|_| mode != SourceMatching::Exact || request.kind != MediaKind::Movie);
    choose(response, mode, for_choice, Some(&proof));
    let selected = response.auto_play.as_ref()?;
    hint.filter(|h| mode == SourceMatching::Exact && h.matches(selected))
}
