//! Radar never supplies a playable URL or bypasses a fresh interactive
//! resolve. Reuse its choice only when that exact file is eligible again.
//! Manual choices remain in the ordinary list, in the ordinary order.
use crate::{BrainState, preflight, season::radar::Hint};
use velvet_db::viewer;
use velvet_proto::{
    MediaKind, StreamCandidate, StreamResolveRequest, StreamResolveResponse,
    profiles::{GUEST, Profile, SourceMatching},
};
use velvet_ranker::TruthContainer;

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

fn remembered(r: &StreamResolveResponse) -> Option<&StreamCandidate> {
    r.season_plan
        .as_ref()?
        .sources
        .iter()
        .filter(|s| s.remembered)
        .filter_map(|s| r.candidates.get(s.index))
        .find(|c| eligible(c))
}

/// A non-monitored Exact resolve may use the ordinary season planner's
/// own verified run, or a measured movie file. It never launches a scan.
async fn confirmed(
    state: &BrainState,
    request: &StreamResolveRequest,
    response: &StreamResolveResponse,
    required: (bool, bool),
) -> Option<StreamCandidate> {
    if request.kind != MediaKind::Movie {
        let plan = response.season_plan.as_ref()?;
        let aired = plan.aired.filter(|n| *n > 0)?;
        return plan
            .sources
            .iter()
            .filter(|s| {
                !plan.schedule_unknown
                    && s.files == aired
                    && s.likely == aired
                    && s.gaps.is_empty()
                    && s.blocked.is_empty()
                    && s.unknown.is_empty()
                    && s.missing_tracks.is_empty()
                    && (plan.remembered.is_none() || s.remembered)
            })
            .filter_map(|s| response.candidates.get(s.index))
            .find(|c| eligible(c))
            .cloned();
    }
    let top = response.candidates.iter().filter(|c| eligible(c)).take(32);
    let keys = |c: &StreamCandidate| {
        let hash = c.info_hash.as_deref().map(preflight::normalize_hash);
        let index = if crate::local::is_candidate(c) || crate::adapters::is_candidate(c) {
            Some(0)
        } else {
            c.file_idx.map(i64::from)
        };
        [index, Some(-1)]
            .into_iter()
            .flatten()
            .filter_map(move |idx| Some((hash.clone()?, idx)))
    };
    let facts = state
        .db
        .release_facts(&top.clone().flat_map(keys).collect::<Vec<_>>())
        .await
        .ok()?;
    let (room, langs) =
        BrainState::room_preferences(request, response.original_language.as_deref(), (0, false));
    top.filter(|c| c.direct_url.is_none() && c.size_bytes > 0)
        .find(|c| {
            let Some(row) = keys(c).find_map(|k| facts.get(&k)) else {
                return false;
            };
            if row.size_bytes != i64::try_from(c.size_bytes).ok() {
                return false;
            }
            let (truth, tracks) =
                preflight::truth_and_language_from_facts(row, &langs, request.kind, true);
            let language = tracks.satisfies(&langs, room.audio_mode, &truth, required);
            tracks.complete
                && language
                && truth.audio_codec_mask != 0
                && truth.height > 0
                && truth.vcodec.is_some()
                && matches!(truth.container, TruthContainer::Mkv | TruthContainer::Mp4)
        })
        .cloned()
}

pub(super) fn choose(
    response: &mut StreamResolveResponse,
    mode: SourceMatching,
    hint: Option<&Hint>,
    verified: Option<StreamCandidate>,
) {
    // A manual picker or a failed rank cannot be promoted into an autoplay.
    if response.auto_play.is_none() {
        return;
    }
    let pinned = remembered(response);
    let existing = response
        .season_plan
        .as_ref()
        .is_some_and(|s| s.remembered.is_some());
    let matched = hint.and_then(|h| response.candidates.iter().find(|c| h.matches(c)));
    let primary = if let Some(pin) = pinned {
        Some(pin.clone())
    } else if mode == SourceMatching::Exact {
        if existing {
            None
        } else if hint.is_some() {
            matched.cloned()
        } else {
            verified
        }
    } else {
        matched.cloned().or_else(|| response.auto_play.clone())
    };
    response.auto_play = primary.filter(eligible);
    response.auto_fallback_indices = match mode {
        SourceMatching::Exact => Some(Vec::new()),
        SourceMatching::Balanced => response.auto_play.as_ref().map(|p| {
            response
                .candidates
                .iter()
                .enumerate()
                .filter_map(|(i, c)| {
                    (eligible(c) && c.id != p.id && velvet_ranker::same_quality(p.score, c.score))
                        .then_some(i)
                })
                .collect()
        }),
        SourceMatching::Flexible => None,
    };
}

pub(crate) async fn apply(
    state: &BrainState,
    p: &Profile,
    request: &StreamResolveRequest,
    response: &mut StreamResolveResponse,
    required: (bool, bool),
) {
    let browser = request.screen.is_some();
    let room = browser.then(crate::profiles::current_device).flatten();
    let screen = request.device_id.as_deref().or(room.as_deref());
    // A phone can use its selected room's edition as a preference only.
    // Each file must still rank as playable on the requesting browser.
    if p.source_matching == SourceMatching::Exact {
        response.auto_fallback_indices = Some(Vec::new());
        if !browser
            && !matches!(screen, Some(id) if state.db.get_device(id).await.ok().flatten().is_some())
        {
            response.auto_play = None;
        }
    }
    if response.auto_play.is_none() {
        return;
    }
    let key = state.db.saved_key(&request.media_id, request.work_id);
    let hint = if let Some(screen) = screen
        && let Some(key) = key.as_deref()
        && let Some((hint, revision, generation)) = state.radar.hint(
            &p.id,
            key,
            screen,
            &super::policy(state, p, screen),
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
    // Preserve the normal standalone movie queue without a planned edition.
    if p.source_matching != SourceMatching::Exact
        && hint.is_none()
        && response.season_plan.is_none()
        && request.kind == MediaKind::Movie
    {
        return;
    }
    let proof = if p.source_matching == SourceMatching::Exact
        && hint.is_none()
        && remembered(response).is_none()
    {
        confirmed(state, request, response, required).await
    } else {
        None
    };
    choose(response, p.source_matching, hint.as_ref(), proof);
}
