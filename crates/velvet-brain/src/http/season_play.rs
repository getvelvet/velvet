//! The small adapter between season decisions and the existing play paths.
//! Staged confirmations already have a checked link and never resolve again.

use super::*;
use crate::season::{Intent, Measurement, Selection};
use velvet_proto::pins::PinHit;

/// The ordinary resolve wire type predates cut-aware print selection.
/// Unknown and non-default cuts keep ordinary ranking and cannot claim
/// the default cut's files. No change to legacy clients is required.
#[derive(Deserialize)]
pub(super) struct Input {
    #[serde(flatten)]
    pub request: StreamResolveRequest,
    pub cut: Option<String>,
}

pub(super) fn mode(cut: Option<&str>, headers: &HeaderMap) -> crate::season::Mode {
    match cut {
        Some(c) if c != "default" => crate::season::Mode::Off,
        _ if headers.get("x-velvet-picker").is_some_and(|v| v == "1") => {
            crate::season::Mode::Picker
        }
        _ => crate::season::Mode::Interactive,
    }
}

pub(super) fn changed() -> ApiError {
    coded_error(
        StatusCode::CONFLICT,
        "PIN_CONFLICT",
        "This print has changed. Choose a source again.",
        None,
    )
}

pub(super) fn selection<'a>(r: &'a StreamPlayRequest, device: Option<&'a str>) -> Selection<'a> {
    Selection {
        token: r.season_choice.as_deref(),
        manual: r.manual_choice,
        device,
        media: r.media_id.as_deref(),
        stream: r.stream_id.as_deref(),
        season: r.season,
        episode: r.episode.or_else(|| u16::try_from(r.unit?).ok()),
        unit: r.unit,
        hash: r.info_hash.as_deref(),
        index: r.file_idx,
        direct: r.direct_url.is_some(),
        providers: [r.debrid_id.as_deref(), r.debrid_provider.as_deref()],
        candidate: r.candidate.as_ref(),
    }
}

pub(super) async fn begin(
    state: &BrainState,
    r: &StreamPlayRequest,
    device: Option<&str>,
) -> Result<Option<Intent>, ApiError> {
    let token = r.season_choice.as_deref();
    if token.is_some() && r.cut.as_deref().is_some_and(|c| c != "default") {
        return Err(changed());
    }
    let intent = state
        .seasons
        .begin(state, selection(r, device))
        .await
        .map_err(|()| changed())?;
    // The existing handoff commits its own binding. A newer client can
    // additionally prove which revision the TV selected before credits.
    if let (Some(stage), Some(original)) = (&r.confirm_pre_resolved, &intent) {
        let hit = original.hit().ok_or_else(changed)?;
        if hit.pin.work_id != stage.work_id
            || hit.unit != stage.target
            || hit.selection() != stage.selection
        {
            return Err(changed());
        }
        return Ok(None);
    }
    Ok(intent)
}

pub(super) async fn exact(
    state: &Arc<BrainState>,
    hit: &PinHit,
    origin: crate::debrid_play::RouteOrigin,
) -> Result<
    (
        PlayResolveResult,
        Option<velvet_plugins::CreatedTorrentGuard>,
    ),
    ApiError,
> {
    // The heuristic memo has no path/length in its key. Never publish an
    // exact play there or consume its link for a bound selection.
    let provider = hit.pin.spec.provider_id.clone();
    let reservation =
        if state.config.debrid_ip_policy(&provider) == crate::config::DebridIpPolicy::SingleIp {
            Some(
                state
                    .preflight
                    .debrid_routes
                    .reserve(&provider, origin)
                    .map_err(crate::pins::upstream_error)?,
            )
        } else {
            None
        };
    let route = reservation.clone();
    let brain = state.clone();
    let hit = hit.clone();
    let (playback, cleanup) = tokio::spawn(async move {
        let _route = route;
        crate::pins::exact_playback(&brain, &hit, crate::pins::ExactMode::Season).await
    })
    .await
    .map_err(|_| crate::pins::upstream_error("provider resolution interrupted"))??;
    Ok(((playback, provider, reservation, None), cleanup))
}

pub(super) async fn resolved(
    state: &BrainState,
    intent: Option<Intent>,
    id: Option<&str>,
    provider: &str,
    playback: &ResolvedPlayback,
) -> Result<Option<String>, ApiError> {
    let Some(intent) = intent else {
        return Ok(None);
    };
    if intent.hit().is_some() {
        let binding = uuid::Uuid::parse_str(id.ok_or_else(changed)?)
            .map_err(|_| changed())?
            .to_string();
        intent
            .bind(state, playback, &binding)
            .await
            .ok_or_else(changed)?;
        return Ok(Some(binding));
    }
    if let Some(id) = id {
        state.seasons.resolved(intent, id, provider, playback);
    }
    Ok(None)
}

pub(super) fn measurement(r: &PlaybackOutcomeRequest) -> Measurement {
    // The handler already checked the scaled sustained-viewing threshold.
    // Older clients without measurements still participate in legacy scoring.
    Measurement {
        clean: r.watched_secs.is_some_and(|s| s >= 15.)
            && r.drops_per_min.is_none_or(|d| d <= 30.)
            && r.error_code.as_deref().is_none_or(str::is_empty),
        hash: r.info_hash.clone(),
        index: r.file_idx,
        media: r.media_id.clone(),
        season: r.season,
        episode: r.episode,
        device: r.device_id.clone(),
    }
}
