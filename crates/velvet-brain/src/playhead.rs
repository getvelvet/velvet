//! The household playhead lease on the brain side (`docs/HANDOFF.md`):
//!
//! * every `/streams/play` mints a `playback_id` and takes the lease for its unit
//!   (even for a TV model the brain has never seen);
//! * `POST /api/v1/progress` is fenced: a report under a retired id (another screen holds
//!   the unit) is answered `200 {"applied": false, "reason": "superseded"}`, and one from
//!   the owner that is out of sequence or unsequenced after a sequenced one with
//!   `"reason": "stale"`; neither changes anything;
//! * a catching phone takes the lease only once its first frame is up, and Undo gives it
//!   straight back;
//! * every change of hands is broadcast as `playhead_moved`.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use velvet_db::{
    EnrolledRole, FenceOutcome, FencedProgress, HOUSEHOLD_VIEWER, LeaseOwner, Playhead,
    PlayheadKey, ProgressFence, RetiredPlay,
    viewer::{GuestMarker, LegacyPlay},
};
use velvet_proto::{Audience, PlaybackAction, RemoteEvent, WatchLeaseState, WatchProgress};

use crate::watch::{Session, SourceOrigin, SourceRecord};
use crate::{BrainState, ClientAccess};

/// Lease owners that are not TVs carry this prefix on `owner_device`.
const SCREEN_PREFIX: &str = "screen:";

/// Who is calling: a TV, an enrolled remote, or an open-LAN peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// `tv:<device>`, `remote:<token digest>` or `lan:<ip>`: plan and session ownership.
    pub id: String,
    /// The TV this caller is, when it is one.
    pub tv: Option<String>,
    pub peer: Option<IpAddr>,
    /// A plain name for other screens ("Living Room", "iPhone").
    pub name: String,
}

impl Principal {
    /// Did this caller present a credential (a TV's or an enrolled remote's)? Only an
    /// open-LAN peer, which has nothing else, may name the device it speaks for.
    pub fn enrolled(&self) -> bool {
        self.tv.is_some() || self.id.starts_with("remote:")
    }

    /// The lease owner this caller writes as.
    pub fn owner(&self) -> LeaseOwner {
        LeaseOwner {
            device: Some(match &self.tv {
                Some(tv) => tv.clone(),
                None => format!("{SCREEN_PREFIX}{}", self.id),
            }),
            peer: self.peer.map(|p| p.to_string()),
            name: self.name.clone(),
        }
    }
}

/// A plain screen name from the browser's user agent (never shown to anyone but the
/// household's own screens).
fn screen_name(headers: &HeaderMap) -> String {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let name = if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android phone"
    } else if ua.contains("Macintosh") {
        "Mac"
    } else if ua.contains("Windows") {
        "PC"
    } else {
        "Phone"
    };
    name.to_string()
}

pub(crate) fn principal(
    state: &BrainState,
    access: Option<&ClientAccess>,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
) -> Principal {
    match access {
        Some(ClientAccess::Enrolled(EnrolledRole::Tv(device))) => Principal {
            id: format!("tv:{device}"),
            tv: Some(device.clone()),
            peer,
            name: state
                .hub
                .device(device)
                .map(|d| d.name)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "TV".into()),
        },
        Some(ClientAccess::Enrolled(EnrolledRole::Remote)) => {
            let token = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split_once(' '))
                .map(|(_, t)| t.trim())
                .unwrap_or_default();
            let digest = velvet_artwork::sha256_hex(token.as_bytes());
            Principal {
                id: format!("remote:{}", &digest[..16]),
                tv: None,
                peer,
                name: screen_name(headers),
            }
        }
        _ => Principal {
            id: format!(
                "lan:{}",
                peer.map(|p| p.to_string())
                    .unwrap_or_else(|| "unknown".into())
            ),
            tv: None,
            peer,
            name: screen_name(headers),
        },
    }
}

/// The TV a request speaks for, strictly from its credential: a device-bound TV bearer is
/// that TV, and any other credential (an enrolled remote) speaks for no TV, whatever
/// `device_id` it claims — so a phone can never write as, or take a lease as, a TV. Only an
/// open-LAN peer (no credential at all) is taken at its word.
pub(crate) fn speaking_tv(principal: &Principal, claimed: Option<&str>) -> Option<String> {
    if principal.enrolled() {
        return principal.tv.clone();
    }
    claimed
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .map(str::to_owned)
}

/// The viewer a TV writes under tonight (`None`: Guest night, nothing is saved).
pub(crate) fn tv_viewer(state: &BrainState, tv: Option<&str>) -> Option<String> {
    match tv {
        Some(tv) => state.hub.audience(tv).viewer_id(),
        None => {
            let id = velvet_db::viewer::current();
            (id != velvet_proto::profiles::GUEST).then_some(id)
        }
    }
}

fn owner_device(playhead: &Playhead) -> Option<String> {
    playhead
        .owner_device
        .clone()
        .filter(|d| !d.starts_with(SCREEN_PREFIX))
}

/// The id the displaced play knows its title by. It may have started under the title's
/// IMDb id and been displaced under its TMDb id, and a TV only yields a title it knows.
fn displaced_media_id(state: &BrainState, media_id: &str, previous: &Playhead) -> Option<String> {
    let title = state.db.title_key(media_id);
    let playing = owner_device(previous)
        .and_then(|tv| state.hub.device(&tv)?.now_playing)
        .map(|now| now.media_id);
    let started = || state.watch.source(&previous.playback_id)?.media_id;
    playing
        .filter(|id| state.db.title_key(id) == title)
        .or_else(started)
        .filter(|id| state.db.title_key(id) == title)
}

/// Tell the screens that care that the playhead for `media_id` changed hands. The
/// household's playhead goes to every screen. A named viewer's is theirs alone: it never
/// reaches the household's TVs, only the TVs whose lease it was (`previous`) or is now,
/// and those only while they are playing for that viewer or under one of the two ids.
pub(crate) fn broadcast_moved(
    state: &BrainState,
    media_id: &str,
    playhead: &Playhead,
    previous: Option<&Playhead>,
) {
    let season = u16::try_from(playhead.key.season_num).ok();
    let episode = u16::try_from(playhead.key.unit_num).ok();
    let viewer = playhead.key.viewer_id.clone();
    let prev_playback_id = previous
        .map(|p| p.playback_id.clone())
        .or_else(|| playhead.prev_playback_id.clone());
    let event = RemoteEvent::PlayheadMoved {
        media_id: previous
            .and_then(|previous| displaced_media_id(state, media_id, previous))
            .unwrap_or_else(|| media_id.to_string()),
        season,
        episode,
        position_secs: playhead.position_secs.unwrap_or(0.0),
        owner_name: playhead.owner_name.clone(),
        playback_id: playhead.playback_id.clone(),
        epoch: playhead.epoch,
        owner_device: owner_device(playhead),
        prev_playback_id: prev_playback_id.clone(),
        viewer_id: Some(viewer.clone()),
    };
    if viewer == HOUSEHOLD_VIEWER {
        state.hub.broadcast_playhead_moved(&event);
        return;
    }
    let ids: Vec<&str> = [
        Some(playhead.playback_id.as_str()),
        prev_playback_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut targets: Vec<String> = [previous.and_then(owner_device), owner_device(playhead)]
        .into_iter()
        .flatten()
        .collect();
    targets.dedup();
    for tv in targets {
        let Some(np) = state.hub.device(&tv).and_then(|d| d.now_playing) else {
            continue;
        };
        let for_viewer = state.hub.audience(&tv).viewer_id().as_deref() == Some(viewer.as_str());
        let under_lease = np
            .playback_id
            .as_deref()
            .is_some_and(|id| ids.contains(&id));
        if for_viewer || under_lease {
            state.hub.send_to_device(&tv, &event);
        }
    }
}

fn lease_state(playhead: &Playhead) -> WatchLeaseState {
    WatchLeaseState {
        playback_id: playhead.playback_id.clone(),
        epoch: playhead.epoch,
        owner_name: playhead.owner_name.clone(),
        owner_device: owner_device(playhead),
        position_secs: playhead.position_secs.unwrap_or(0.0),
    }
}

/// A source the brain resolved itself (never a client-supplied URL).
pub(crate) struct ResolvedSource {
    pub origin: SourceOrigin,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub info_hash: Option<String>,
    pub file_key: Option<i64>,
}

/// What a play resolved, for the lease and (when the brain resolved it itself) the
/// source registry a later catch reads from.
pub(crate) struct PlayStarted<'a> {
    pub media_id: Option<&'a str>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub claimed_device: Option<&'a str>,
    /// The preflight attempt id, when one was registered (it doubles as the lease id).
    pub attempt_id: Option<String>,
    pub source: Option<ResolvedSource>,
    /// When set, this is an automatic outage-recovery play for a previously held
    /// session: refuse with `Superseded` instead of stealing the playhead if
    /// another screen took over while this TV was offline.
    pub expected_playback_id: Option<&'a str>,
    /// With `expected_playback_id`: only that exact lease, still held by this device, may be
    /// replaced, so a slow source switch or rollback never retires a newer play on the same TV.
    pub strict_expected: bool,
    /// With `expected_playback_id`: this play's place among its TV's switches. It is refused
    /// once a later one has the unit. A strict one may also replace an earlier switch from the
    /// same play that has not reported.
    pub switch_seq: Option<u64>,
}

#[derive(Debug)]
pub(crate) enum AfterPlayError {
    Superseded { owner_name: Option<String> },
    Db(anyhow::Error),
}

impl From<anyhow::Error> for AfterPlayError {
    fn from(err: anyhow::Error) -> Self {
        Self::Db(err)
    }
}

/// Who a play takes the lease as: the TV it speaks for (under its room name), else the caller.
fn play_owner(state: &BrainState, principal: &Principal, tv: Option<&str>) -> LeaseOwner {
    let mut owner = principal.owner();
    if let Some(tv) = tv {
        owner.device = Some(tv.to_owned());
        if let Some(name) = state
            .hub
            .device(tv)
            .map(|d| d.name)
            .filter(|n| !n.is_empty())
        {
            owner.name = name;
        }
    }
    owner
}

/// What a source switch or its rollback may take the lease from (`PlayStarted::strict_expected`).
fn strict_expectation(
    play: &PlayStarted<'_>,
    expected: &str,
    owner: &LeaseOwner,
) -> velvet_db::LeaseExpectation {
    velvet_db::LeaseExpectation {
        playback_id: Some(expected.to_owned()),
        exact_owner: owner.device.clone(),
        playing: Some(expected.to_owned()),
        switch_seq: play.switch_seq,
        ..Default::default()
    }
}

/// What an outage recovery may take the lease from: any lease this TV holds, or the one it names.
/// `None` when another screen has it.
fn recovery_expectation(
    play: &PlayStarted<'_>,
    expected: &str,
    tv: Option<&str>,
    current: Option<&Playhead>,
) -> Option<velvet_db::LeaseExpectation> {
    let Some(current) = current else {
        return Some(velvet_db::LeaseExpectation {
            playback_id: Some(expected.to_owned()),
            switch_seq: play.switch_seq,
            ..Default::default()
        });
    };
    let same_tv = tv.is_some() && current.owner_device.as_deref() == tv;
    (current.playback_id == expected || same_tv).then(|| velvet_db::LeaseExpectation {
        playback_id: Some(current.playback_id.clone()),
        epoch: Some(current.epoch),
        playing: Some(expected.to_owned()),
        switch_seq: play.switch_seq,
        ..Default::default()
    })
}

/// Cheap pre-resolve guard for automatic recovery plays so a superseded TV spends
/// zero debrid or addon quota when another screen already took over the unit.
pub(crate) async fn check_recovery_playhead(
    state: &Arc<BrainState>,
    principal: &Principal,
    play: &PlayStarted<'_>,
) -> Result<(), AfterPlayError> {
    let Some(expected) = play
        .expected_playback_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let Some(media_id) = play.media_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let tv = speaking_tv(principal, play.claimed_device);
    let viewer = if crate::profiles::current_device().is_some() {
        let id = velvet_db::viewer::current();
        (id != velvet_proto::profiles::GUEST).then_some(id)
    } else {
        tv_viewer(state, tv.as_deref())
    };
    let Some(viewer) = viewer else {
        return Ok(());
    };
    let key = state
        .db
        .playhead_key(&viewer, media_id, play.season, play.episode);
    let current = state.db.playhead(&key).await?;
    let expectation = if play.strict_expected {
        let owner = play_owner(state, principal, tv.as_deref());
        Some(strict_expectation(play, expected, &owner))
    } else {
        recovery_expectation(play, expected, tv.as_deref(), current.as_ref())
    };
    let seq = current.as_ref().and_then(|cur| state.db.switch_seq(cur));
    if expectation.is_some_and(|expect| expect.holds(current.as_ref(), seq)) {
        Ok(())
    } else {
        Err(AfterPlayError::Superseded {
            owner_name: current.map(|cur| cur.owner_name),
        })
    }
}

fn legacy_unit(peer: IpAddr, media: &str, season: Option<u16>, episode: Option<u16>) -> String {
    let title = velvet_db::canonical_history_key(media.trim());
    velvet_artwork::sha256_hex(format!("{peer}/{season:?}/{episode:?}/{title}").as_bytes())
}

/// Keep the title/unit digest above in RAM only. A TV can report with just
/// its device ID or, on open LAN, with nothing but its transport peer.
fn guest_markers(state: &BrainState, tv: &str, lan_peer: Option<IpAddr>) -> Vec<GuestMarker> {
    let brain = state.identity_fingerprint();
    let mut markers = vec![GuestMarker::device(&brain, tv)];
    if let Some(peer) = lan_peer {
        markers.push(GuestMarker::peer(&brain, peer));
    }
    markers
}

/// A pre-profile remote can mute an already-playing TV without a new
/// /streams/play. Only the TV's own lease can identify its LAN peer, never
/// the phone that changed the audience.
pub(crate) async fn guard_guest_switch(
    state: &BrainState,
    tv: &str,
    playing: &velvet_proto::NowPlayingState,
) -> anyhow::Result<()> {
    let unit = if let Some(id) = playing
        .playback_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        && let Some(lease) = state.db.playhead_by_playback(id).await?
        && lease.owner_device.as_deref() == Some(tv)
    {
        lease.key
    } else {
        // During Catch the TV's play is retired. Look it up by unit so
        // Undo cannot bypass the switch by restoring its original ID.
        state.db.playhead_key(
            HOUSEHOLD_VIEWER,
            &playing.media_id,
            playing.season,
            playing.episode,
        )
    };
    state
        .db
        .guard_guest_unit(&state.identity_fingerprint(), tv, &unit, None, None)
        .await
}

/// The pre-profile Android direct player sent a local UUID over the
/// socket, up to 15 seconds before its first device-only progress report.
/// Handle the transition once, never on a playback position tick.
pub(crate) async fn observe_tv_start(
    state: &BrainState,
    start: crate::remote::TvStart,
    peer: Option<IpAddr>,
) -> anyhow::Result<()> {
    let now = start.playing;
    let tv = &start.device;
    let unit = state.db.playhead_key(
        start.viewer.as_deref().unwrap_or(velvet_db::viewer::GUEST),
        &now.media_id,
        now.season,
        now.episode,
    );
    // Android UUID.randomUUID().toString() is hyphenated. Brain-issued
    // playback IDs are compact and have already gone through after_play.
    let Some(id) = now.playback_id.as_deref().filter(|s| {
        s.len() == 36 && uuid::Uuid::parse_str(s).is_ok_and(|v| v.get_version_num() == 4)
    }) else {
        // Never persist an arbitrary now-playing string for Guest. A play
        // already registered by Brain has its own guard.
        if start.viewer.is_none()
            && !now
                .playback_id
                .as_deref()
                .is_some_and(|id| state.watch.guest_play(id))
        {
            state
                .db
                .guard_guest_unit(&state.identity_fingerprint(), tv, &unit, peer, None)
                .await?;
        }
        return Ok(());
    };
    if start.viewer.is_some() && now.media_id.trim().is_empty() {
        return Ok(());
    }
    let owner = LeaseOwner {
        device: Some(tv.clone()),
        peer: peer.map(|ip| ip.to_string()),
        name: state.hub.device(tv).map(|d| d.name).unwrap_or_default(),
    };
    state
        .db
        .observe_direct_tv_play(
            &unit,
            &owner,
            id,
            &GuestMarker::device(&state.identity_fingerprint(), tv),
        )
        .await
}

/// Older Android clients can open a URL without ever calling /streams/play.
/// The first report may be the only evidence of Guest before a restart. Only
/// the reporting TV (never the remote that selected it) can supply its peer.
async fn guard_guest_report(
    state: &BrainState,
    principal: &Principal,
    device: Option<&str>,
    unit: Option<&PlayheadKey>,
) -> Result<bool, crate::http::ApiError> {
    if principal.enrolled() && principal.tv.is_none() {
        return Ok(false);
    }
    let tv = speaking_tv(principal, device);
    let room = crate::profiles::current_device();
    let Some(tv) = tv.as_deref().or(room.as_deref()) else {
        return Ok(false);
    };
    let guest_at_start = room.is_some() && velvet_db::viewer::current() == velvet_db::viewer::GUEST;
    if room.as_deref().is_some_and(|room| room != tv)
        || (!guest_at_start && tv_viewer(state, Some(tv)).is_some())
    {
        return Ok(false);
    }
    let peer = principal.peer.filter(|_| !principal.enrolled());
    let result = match unit {
        Some(unit) => {
            state
                .db
                .guard_guest_unit(&state.identity_fingerprint(), tv, unit, peer, None)
                .await
        }
        None => {
            state
                .db
                .guard_guest_playback(None, &guest_markers(state, tv, peer))
                .await
        }
    };
    result.map_err(|err| crate::http::api_error(StatusCode::SERVICE_UNAVAILABLE, err))?;
    Ok(true)
}

/// Mint the play's `playback_id` and bind ownership before returning it.
pub(crate) async fn after_play(
    state: &Arc<BrainState>,
    principal: &Principal,
    play: PlayStarted<'_>,
) -> std::result::Result<String, AfterPlayError> {
    let playback_id = play
        .attempt_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let tv = speaking_tv(principal, play.claimed_device);
    let viewer = if crate::profiles::current_device().is_some() {
        let id = velvet_db::viewer::current();
        (id != velvet_proto::profiles::GUEST).then_some(id)
    } else {
        tv_viewer(state, tv.as_deref())
    };
    // For automatic recovery plays (`expected_playback_id`), acquire the fenced
    // playhead BEFORE mutating attempt/watch state so a superseded recovery
    // leaves zero stale bindings or reservations behind.
    let expected_recovery = play
        .expected_playback_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut recovery_acquired = false;
    if let Some(expected) = expected_recovery
        && let Some(media_id) = play.media_id.map(str::trim).filter(|m| !m.is_empty())
        && let Some(viewer_id) = viewer.as_deref()
    {
        let key = state
            .db
            .playhead_key(viewer_id, media_id, play.season, play.episode);
        let owner = play_owner(state, principal, tv.as_deref());
        let expectation = if play.strict_expected {
            // The transaction decides: the lease can still move between here and there.
            strict_expectation(&play, expected, &owner)
        } else {
            let current = state.db.playhead(&key).await?;
            match recovery_expectation(&play, expected, tv.as_deref(), current.as_ref()) {
                Some(expectation) => expectation,
                None => {
                    state.preflight.debrid_routes.release_failed_attempt_for(
                        &playback_id,
                        principal.enrolled().then_some(principal.id.as_str()),
                    );
                    return Err(AfterPlayError::Superseded {
                        owner_name: current.map(|cur| cur.owner_name),
                    });
                }
            }
        };
        match state
            .db
            .acquire_playhead_expecting(&key, &owner, &playback_id, None, Some(&expectation))
            .await
        {
            Ok(Some(acquired)) => {
                supersede_previous(state, &acquired);
                if acquired.moved {
                    broadcast_moved(
                        state,
                        media_id,
                        &acquired.playhead,
                        acquired.previous.as_ref(),
                    );
                }
                recovery_acquired = true;
            }
            Ok(None) => {
                state.preflight.debrid_routes.release_failed_attempt_for(
                    &playback_id,
                    principal.enrolled().then_some(principal.id.as_str()),
                );
                let owner_name = state
                    .db
                    .playhead(&key)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.owner_name);
                return Err(AfterPlayError::Superseded { owner_name });
            }
            Err(err) => {
                state.preflight.debrid_routes.release_failed_attempt_for(
                    &playback_id,
                    principal.enrolled().then_some(principal.id.as_str()),
                );
                return Err(AfterPlayError::Db(err));
            }
        }
    }
    // A direct stream can outlive the Brain. Also protect TVs that drop
    // both IDs, without persisting anything derived from the title.
    if viewer.is_none() {
        let room = crate::profiles::current_device();
        let caller_tv = tv
            .as_deref()
            .or(room.as_deref())
            .filter(|_| !principal.enrolled() || principal.tv.is_some());
        let peer = principal.peer.filter(|_| !principal.enrolled());
        let guarded = if let Some(tv) = caller_tv
            && let Some(media) = play.media_id.map(str::trim).filter(|m| !m.is_empty())
        {
            // An anonymous stop can match an earlier TV on this peer,
            // even if a Catch temporarily displaced it. Mute those IDs
            // alongside this start before returning a playable link.
            let unit =
                state
                    .db
                    .playhead_key(velvet_db::viewer::GUEST, media, play.season, play.episode);
            state
                .db
                .guard_guest_unit(
                    &state.identity_fingerprint(),
                    tv,
                    &unit,
                    peer,
                    Some(&playback_id),
                )
                .await
        } else {
            let markers = caller_tv
                .map(|tv| guest_markers(state, tv, peer))
                .unwrap_or_default();
            state
                .db
                .guard_guest_playback(Some(&playback_id), &markers)
                .await
        };
        if let Err(error) = guarded {
            state.preflight.debrid_routes.release_failed_attempt_for(
                &playback_id,
                principal.enrolled().then_some(principal.id.as_str()),
            );
            return Err(AfterPlayError::Db(error));
        }
    }
    if play.attempt_id.is_some() {
        state.preflight.bind_attempt_origin(
            &playback_id,
            crate::preflight::AttemptOrigin {
                viewer: viewer
                    .clone()
                    .unwrap_or_else(|| velvet_proto::profiles::GUEST.into()),
                device: tv.clone().or_else(crate::profiles::current_device),
                lan_peer: if principal.enrolled() {
                    None
                } else {
                    principal.peer
                },
            },
        );
    }
    let legacy_tv = match (&tv, principal.peer, play.media_id) {
        (Some(device), Some(peer), Some(media)) if !principal.enrolled() => Some((
            legacy_unit(peer, media, play.season, play.episode),
            device.clone(),
            velvet_artwork::sha256_hex(viewer.as_deref().unwrap_or("guest").as_bytes()),
        )),
        _ => None,
    };
    state
        .watch
        .remember_play(&playback_id, viewer.is_none(), legacy_tv);
    if let Some(source) = play.source {
        let mut record = SourceRecord::from_origin(
            playback_id.clone(),
            source.origin,
            source.filename,
            source.size_bytes,
            source.info_hash,
            source.file_key,
            (play.media_id.map(str::to_owned), play.season, play.episode),
        )
        .with_owner_device(tv.clone());
        record.viewer = viewer
            .clone()
            .unwrap_or_else(|| velvet_proto::profiles::GUEST.into());
        state.watch.remember_source(record);
    }
    let unit = viewer.as_deref().and_then(|viewer| {
        let media = play.media_id.map(str::trim).filter(|m| !m.is_empty())?;
        Some(
            state
                .db
                .playhead_key(viewer, media, play.season, play.episode),
        )
    });
    match &tv {
        Some(device) => state.watch.speech.begin_on(&playback_id, device, unit),
        None => state.watch.speech.begin(&playback_id),
    }
    if recovery_acquired {
        return Ok(playback_id);
    }
    let Some(media_id) = play.media_id.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(playback_id);
    };
    let Some(viewer) = viewer else {
        return Ok(playback_id);
    };
    let key = state
        .db
        .playhead_key(&viewer, media_id, play.season, play.episode);
    let owner = play_owner(state, principal, tv.as_deref());
    match state
        .db
        .acquire_playhead(&key, &owner, &playback_id, None)
        .await
    {
        Ok(acquired) => {
            supersede_previous(state, &acquired);
            if acquired.moved {
                broadcast_moved(
                    state,
                    media_id,
                    &acquired.playhead,
                    acquired.previous.as_ref(),
                );
            }
        }
        Err(err) => tracing::warn!(error = %err, "failed to take the playhead lease"),
    }
    Ok(playback_id)
}

/// The play that held the unit has lost it, and with it the right to be sampled.
fn supersede_previous(state: &BrainState, acquired: &velvet_db::Acquired) {
    if let Some(previous) = &acquired.previous {
        state
            .watch
            .speech
            .supersede(&previous.playback_id, &acquired.playhead.playback_id);
    }
}

/// A source switch was dropped before its source started. The TV never stopped playing what it
/// had, so that play takes the unit back (see `restore_abandoned_switch`).
pub(crate) async fn abandon_switch(
    state: &BrainState,
    principal: &Principal,
    claimed_device: Option<&str>,
    abandoned: &str,
) -> anyhow::Result<()> {
    let abandoned = abandoned.trim();
    let room = crate::profiles::current_device();
    let tv = speaking_tv(principal, claimed_device.or(room.as_deref()));
    if let Some(device) = play_owner(state, principal, tv.as_deref()).device
        && !abandoned.is_empty()
        && abandoned.len() <= 64
    {
        let restored = state
            .db
            .restore_abandoned_switch(abandoned, &device)
            .await?
            .map(|lease| lease.playback_id);
        let mine = |id: &str| {
            let source = state.watch.source(id);
            source.filter(|s| s.owner_device.as_deref() == Some(&device))
        };
        // A Guest's switch has no lease to give back, but its screen still says whose it was.
        if restored.is_some() || mine(abandoned).is_some() {
            let guest =
                |id: &str| mine(id).is_some_and(|s| s.viewer == velvet_proto::profiles::GUEST);
            let speech = &state.watch.speech;
            speech.abandon(abandoned, restored.as_deref(), guest);
        }
    }
    Ok(())
}

/// `POST /api/v1/progress` body: the legacy report plus optional fence fields.
#[derive(Debug, Deserialize)]
pub(crate) struct ProgressReport {
    #[serde(flatten)]
    pub progress: WatchProgress,
    #[serde(default)]
    pub part_bookmark: Option<velvet_proto::PartBookmark>,
    #[serde(default)]
    pub playback_id: Option<String>,
    #[serde(default)]
    pub event_seq: Option<i64>,
    /// Viewer at the start of playback. Older clients omit this field.
    #[serde(default)]
    pub viewer_id: Option<String>,
    /// Position when a sleep timer stopped playback ("From when you set the timer").
    #[serde(default)]
    pub timer_bookmark_secs: Option<f64>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub playback_stopped: bool,
    /// Cumulative active viewing for this playback, excluding seeks and pauses.
    #[serde(default)]
    pub watched_secs: Option<f64>,
    #[serde(default)]
    pub lease_id: Option<uuid::Uuid>,
}

/// `None` = guest (nothing saved); `Err` = malformed.
fn parse_viewer(raw: &str) -> Result<Option<String>, ()> {
    let raw = raw.trim();
    if raw == "guest" {
        return Ok(None);
    }
    if raw == HOUSEHOLD_VIEWER {
        return Ok(Some(raw.into()));
    }
    if let Some(id) = raw.strip_prefix("profile:") {
        let uuid = uuid::Uuid::parse_str(id).map_err(|_| ())?;
        return Ok(Some(format!("profile:{uuid}")));
    }
    let name = raw.strip_prefix("viewer:").ok_or(())?;
    Audience::legacy_viewer_id(name).map(Some).ok_or(())
}

pub(crate) enum ReportViewer {
    Save(String),
    Ignore(&'static str),
}

/// A marker can only reject a fallback. Prefer a device whenever one
/// distinguishes TVs sharing a peer.
fn legacy_marker(
    state: &BrainState,
    principal: &Principal,
    tv: Option<&str>,
    headers: &HeaderMap,
    declared: Option<&str>,
) -> Option<GuestMarker> {
    if declared.is_some()
        || headers.contains_key("x-velvet-profile")
        || (principal.enrolled() && principal.tv.is_none())
    {
        return None;
    }
    let brain = state.identity_fingerprint();
    let room = crate::profiles::current_device();
    match tv.or(room.as_deref()) {
        Some(tv) => Some(GuestMarker::device(&brain, tv)),
        None => principal.peer.map(|peer| GuestMarker::peer(&brain, peer)),
    }
}

/// An id-less outcome has no lease proof. Progress can additionally check
/// for a fresh personal lease on the exact unit in its write transaction.
pub(crate) async fn report_viewer(
    state: &BrainState,
    principal: &Principal,
    headers: &HeaderMap,
    device: Option<&str>,
    declared: Option<&str>,
    playback_id: Option<&str>,
    unit: Option<&PlayheadKey>,
) -> Result<ReportViewer, crate::http::ApiError> {
    let playback_id = playback_id.map(str::trim).filter(|id| !id.is_empty());
    if playback_id.is_none() && guard_guest_report(state, principal, device, unit).await? {
        return Ok(ReportViewer::Ignore("guest"));
    }
    let attempt = playback_id
        .filter(|id| id.len() <= 64)
        .and_then(|id| state.preflight.attempt_origin(id));
    let viewer = resolve_report_viewer(
        state,
        principal,
        headers,
        device,
        declared,
        playback_id,
        attempt,
    )
    .await?;
    if matches!(viewer, ReportViewer::Save(_))
        && playback_id.is_none()
        && let Some(marker) = legacy_marker(
            state,
            principal,
            speaking_tv(principal, device).as_deref(),
            headers,
            declared,
        )
        && state
            .db
            .legacy_guest_active(&marker)
            .await
            .map_err(|err| crate::http::api_error(StatusCode::SERVICE_UNAVAILABLE, err))?
    {
        return Ok(ReportViewer::Ignore("guest"));
    }
    Ok(viewer)
}

/// A report may arrive after the screen has switched profiles. Only an owned
/// session or lease may override the active room. Both the body and the header
/// are claims, including an explicit "household".
async fn resolve_report_viewer(
    state: &BrainState,
    principal: &Principal,
    headers: &HeaderMap,
    device: Option<&str>,
    declared: Option<&str>,
    playback_id: Option<&str>,
    attempt: Option<Arc<crate::preflight::AttemptOrigin>>,
) -> Result<ReportViewer, crate::http::ApiError> {
    use ReportViewer::{Ignore, Save};
    use velvet_proto::profiles::GUEST;
    let stale = || Ignore("profile_changed");
    let invalid = || crate::http::api_error(StatusCode::BAD_REQUEST, "unknown viewer");
    let parse = |raw: &str| {
        parse_viewer(raw)
            .map(|id| id.unwrap_or_else(|| GUEST.into()))
            .map_err(|_| invalid())
    };
    let body = declared.map(parse).transpose()?;
    let header = crate::profiles::profile_header(headers)?
        .as_deref()
        .map(parse)
        .transpose()?;
    let tv = speaking_tv(principal, device);
    let room = crate::profiles::current_device();
    if let (Some(tv), Some(room)) = (&tv, &room)
        && tv != room
    {
        return Ok(stale());
    }
    // Older LAN players report outcomes using only the attempt id. They
    // have no authority to move progress, but the same screen can finish
    // reporting its attempt even if its playhead has since been replaced.
    if let Some(origin) = &attempt
        && (origin
            .lan_peer
            .is_some_and(|peer| principal.peer != Some(peer))
            || origin.device.as_ref().is_some_and(|d| {
                tv.as_ref().is_some_and(|id| id != d) || room.as_ref().is_some_and(|id| id != d)
            }))
    {
        return Ok(Ignore("wrong_owner"));
    }
    let screen = tv
        .as_deref()
        .or_else(|| attempt.as_ref()?.device.as_deref());
    let active = tv_viewer(state, screen).unwrap_or_else(|| GUEST.into());
    let pid = playback_id.map(str::trim).filter(|p| !p.is_empty());
    if pid.is_some_and(|id| id.len() > 64) {
        return Ok(stale());
    }
    let unavailable = |err| crate::http::api_error(StatusCode::SERVICE_UNAVAILABLE, err);
    let mut original = attempt.as_ref().map(|origin| origin.viewer.clone());
    if active == GUEST
        && body.is_none()
        && header.is_none()
        && matches!((screen,pid), (Some(tv),Some(id)) if state.hub.muted_by_guest(tv,id))
    {
        return Ok(Ignore("guest"));
    }
    if original.is_none()
        && let Some(id) = pid
    {
        if state.watch.guest_play(id) {
            return Ok(Ignore("guest"));
        }
        if let Some(s) = state.watch.session_by_playback_id(id) {
            if s.owner_principal != principal.id {
                return Ok(Ignore("wrong_owner"));
            }
            original = Some(crate::profiles::viewer_for(&s.meta.audience));
        } else if let Some(lease) = state
            .db
            .playhead_by_playback(id)
            .await
            .map_err(unavailable)?
        {
            let mut writer = principal.owner();
            if let Some(tv) = &tv {
                writer.device = Some(tv.clone());
            }
            if !lease
                .owner()
                .same_as(writer.device.as_deref(), writer.peer.as_deref())
            {
                return Ok(Ignore("superseded"));
            }
            original = Some(lease.key.viewer_id);
        } else if let Some(source) = state.watch.source(id)
            && source.viewer != active
        {
            // A remembered source does not confer ownership of a retired play.
            return Ok(stale());
        }
    }
    // Older standalone phones could supply a local name without a room.
    // A named profile id, by contrast, always needs a selected room or a lease.
    let unleased = original.is_none();
    let standalone = tv.is_none() && room.is_none() && header.is_none();
    let viewer = original.unwrap_or_else(|| {
        body.as_ref()
            .filter(|id| standalone && id.starts_with("viewer:"))
            .cloned()
            .unwrap_or_else(|| active.clone())
    });
    if viewer == GUEST || body.as_deref() == Some(GUEST) {
        return Ok(Ignore("guest"));
    }
    if body.is_some_and(|id| id != viewer)
        || header.is_some_and(|id| id != viewer && id != active)
        || (viewer.starts_with("profile:")
            && state
                .db
                .stored_profile(&viewer)
                .await
                .map_err(unavailable)?
                .is_none())
        || (viewer.starts_with("viewer:")
            && state
                .db
                .viewer_retired(&viewer)
                .await
                .map_err(unavailable)?)
    {
        return Ok(stale());
    }
    if unleased && let Some(id) = pid {
        let writer = play_owner(state, principal, tv.as_deref());
        match state
            .db
            .retired_play(id, &viewer, &writer, chrono::Utc::now())
            .await
            .map_err(unavailable)?
        {
            // Reclaimable: the switch away from this play never reported, so the write
            // transaction gives the unit back to it.
            RetiredPlay::No | RetiredPlay::Reclaimable => {}
            // The TV is switching away from this play, and the new source has not reported:
            // the unit is still this screen's, so the report is late and the TV must not yield.
            RetiredPlay::Switching => return Ok(Ignore("stale")),
            RetiredPlay::Superseded => return Ok(Ignore("superseded")),
        }
    }
    Ok(Save(viewer))
}

fn ok_reply(applied: bool, reason: Option<&str>, extra: Option<(&str, Value)>) -> Json<Value> {
    let mut body = json!({"ok": true, "applied": applied});
    if let Some(reason) = reason {
        body["reason"] = json!(reason);
    }
    if let Some((k, v)) = extra {
        body[k] = v;
    }
    Json(body)
}

/// A live hit can distinguish a known play from a different Guest title
/// at the same address. With no live evidence (including after restart),
/// require an unambiguous owner across all viewers of this unit.
async fn legacy_fence(
    state: &BrainState,
    writer: &LeaseOwner,
    peer: Option<IpAddr>,
    progress: &WatchProgress,
    unit: &PlayheadKey,
    mut marker: GuestMarker,
) -> Result<(ProgressFence, Option<String>), Box<Response>> {
    let ignored =
        |reason: &'static str| Box::new(ok_reply(false, Some(reason), None).into_response());
    let unavailable = |err| {
        Box::new(crate::http::api_error(StatusCode::SERVICE_UNAVAILABLE, err).into_response())
    };
    let cached = if writer.device.is_none()
        && let Some(peer) = peer
    {
        let key = legacy_unit(peer, &progress.media_id, progress.season, progress.episode);
        state.watch.legacy_tv_play(&key).map_err(ignored)?
    } else {
        None
    };
    let origin = if let Some((id, tv)) = cached {
        marker = GuestMarker::muted_play(&state.identity_fingerprint(), &id);
        LegacyPlay::Current {
            playback_id: id,
            device: Some(tv),
        }
    } else {
        state
            .db
            .legacy_play(unit, writer)
            .await
            .map_err(unavailable)?
    };
    let (recovered_id, device) = match origin {
        LegacyPlay::Unknown => (None, None),
        LegacyPlay::Ambiguous => return Err(ignored("profile_changed")),
        LegacyPlay::Superseded => return Err(ignored("superseded")),
        LegacyPlay::Current {
            playback_id,
            device,
        } => {
            let tv = device.filter(|id| !id.starts_with(SCREEN_PREFIX));
            // A device-only packet cannot resolve a conflict with an
            // active, differently identified play on this exact unit.
            if let Some(playing) = tv
                .as_deref()
                .and_then(|id| state.hub.device(id)?.now_playing)
                && playing
                    .playback_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty() && id != playback_id)
                && state.db.playhead_key(
                    HOUSEHOLD_VIEWER,
                    &playing.media_id,
                    playing.season,
                    playing.episode,
                ) == *unit
            {
                return Err(ignored("profile_changed"));
            }
            if writer.device.is_none()
                && let Some(tv) = &tv
                && state.db.tv_enrolled(tv).await.map_err(unavailable)?
            {
                return Err(ignored("superseded"));
            }
            (Some(playback_id), tv)
        }
    };
    Ok((
        ProgressFence::UnscopedLegacy {
            marker,
            recovered_id,
        },
        device,
    ))
}

/// Fenced progress: never a 4xx for a superseded writer.
pub(crate) async fn progress(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    Json(report): Json<ProgressReport>,
) -> Response {
    let peer = connect.map(|Extension(ConnectInfo(addr))| addr.ip());
    let principal = principal(
        &state,
        access.as_ref().map(|Extension(a)| a),
        &headers,
        peer,
    );
    let mut progress = report.progress;
    progress.media_id = progress.media_id.trim().to_string();
    crate::local::canonical_id(&mut progress.media_id);
    if progress.media_id.is_empty()
        || !progress.position_secs.is_finite()
        || progress.position_secs < 0.0
    {
        return crate::http::api_error(
            StatusCode::BAD_REQUEST,
            "progress needs a media_id and a position",
        )
        .into_response();
    }
    if report
        .part_bookmark
        .as_ref()
        .is_some_and(|part| !part.is_valid())
    {
        return crate::http::api_error(StatusCode::BAD_REQUEST, "invalid part_bookmark")
            .into_response();
    }
    progress.percent = progress.percent.clamp(0.0, 100.0);
    let playback_id = report
        .playback_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    // A screen's word that its own play ended is final whatever becomes of the progress in it
    // (a Guest's is never applied).
    if report.playback_stopped
        && let Some(id) = playback_id
        && let Some(tv) = speaking_tv(&principal, report.device_id.as_deref())
        && let Some(source) = state.watch.source(id)
        && source.owner_device == Some(tv)
    {
        state.watch.speech.stop(id);
    }
    let unit = playback_id.is_none().then(|| {
        state
            .db
            .unit_key(&PlayheadKey::of_progress(HOUSEHOLD_VIEWER, &progress))
    });
    // Capture Guest before any asynchronous route cleanup. Even an
    // ignored stop must release its stream reservation below.
    let direct_guest = if let Some(unit) = &unit {
        guard_guest_report(&state, &principal, report.device_id.as_deref(), Some(unit)).await
    } else {
        Ok(false)
    };
    if let Some(id) = report.lease_id {
        let caller_owner = principal.enrolled().then_some(principal.id.as_str());
        if report.playback_stopped {
            state.preflight.debrid_routes.release_for(id, caller_owner);
            // The same stop ends a play of a stream relayed for an addon.
            state.release_addon_play(id, caller_owner);
        } else {
            state.preflight.debrid_routes.renew_for(id, caller_owner);
        }
    } else {
        let stopped = report.playback_stopped || progress.percent >= 100.0;
        let lan = crate::http::direct_lan_peer(&state, connect.as_ref(), &headers);
        let direct_peer =
            crate::http::peer_ip(connect.as_ref()).filter(|_| !crate::http::forwarded(&headers));
        let origin = crate::debrid_play::RouteOrigin::from_peer(lan, direct_peer);
        let viewer = crate::debrid_play::Viewer {
            peer: direct_peer,
            media_id: Some(&progress.media_id),
            season: progress.season,
            episode: progress.episode,
        };
        let cleared = state
            .preflight
            .debrid_routes
            .progress(origin, &viewer, stopped);
        if stopped
            && !cleared
            && crate::parse_anilist_id(&progress.media_id).is_some()
            && let Ok(ids) = state
                .db
                .native_work_ids_for_media(&[&progress.media_id])
                .await
            && let Some(work) = ids.get(&progress.media_id)
        {
            // Print Pins can be registered under their internal work id.
            let _ = state.preflight.debrid_routes.progress(
                origin,
                &crate::debrid_play::Viewer {
                    media_id: Some(&format!("work:{work}")),
                    ..viewer
                },
                true,
            );
        }
    }
    // A sleep timer stopped this: it never marks anything watched.
    if report.timer_bookmark_secs.is_some() {
        progress.watched = false;
    }
    match direct_guest {
        Ok(true) => return ok_reply(false, Some("guest"), None).into_response(),
        Err(err) => return err.into_response(),
        Ok(false) => {}
    }
    let tv = speaking_tv(&principal, report.device_id.as_deref());
    let mut writer = principal.owner();
    if let Some(tv) = &tv {
        writer.device = Some(tv.clone());
    } else if playback_id.is_none() && !principal.enrolled() {
        // Keep the actual writer, including a peer-only LAN writer, for
        // the transactional check. A recovered ID is not a credential.
        writer.device = crate::profiles::current_device();
    }
    let (fence, recovered_device) = if let Some(id) = playback_id {
        (
            ProgressFence::Lease {
                playback_id: id.to_owned(),
                event_seq: report.event_seq,
            },
            None,
        )
    } else if let Some(unit) = &unit
        && let Some(marker) = legacy_marker(
            &state,
            &principal,
            tv.as_deref(),
            &headers,
            report.viewer_id.as_deref(),
        )
    {
        match legacy_fence(&state, &writer, principal.peer, &progress, unit, marker).await {
            Ok(legacy) => legacy,
            Err(reply) => return *reply,
        }
    } else {
        (ProgressFence::Legacy, None)
    };
    let original = match &fence {
        ProgressFence::UnscopedLegacy { recovered_id, .. } => recovered_id.as_deref(),
        _ => playback_id,
    };
    let viewer_id = match resolve_report_viewer(
        &state,
        &principal,
        &headers,
        recovered_device.as_deref().or(report.device_id.as_deref()),
        report.viewer_id.as_deref(),
        original,
        None,
    )
    .await
    {
        Ok(ReportViewer::Save(id)) => id,
        Ok(ReportViewer::Ignore(reason)) => {
            // A Guest's report is never saved, but it still shows that their browser is playing.
            if let Some(session) = playback_id.and_then(|id| state.watch.session_by_playback_id(id))
                && session.owner_principal == principal.id
                && crate::profiles::viewer_for(&session.meta.audience)
                    == velvet_proto::profiles::GUEST
            {
                session.report_activity(report.playback_stopped);
            }
            return ok_reply(false, Some(reason), None).into_response();
        }
        Err(error) => return error.into_response(),
    };
    let (origin_adapter, skip_adapter_scrobble) = match playback_id.and_then(|pid| {
        state
            .watch
            .source(pid)
            .or_else(|| state.watch.session_source_by_playback_id(pid))
    }) {
        Some(src) => match src.origin() {
            SourceOrigin::Adapter { source, .. } => (
                Some((source.adapter_id.clone(), source.item_uid.clone())),
                false,
            ),
            SourceOrigin::Http { .. } | SourceOrigin::Local(_) | SourceOrigin::Addon { .. } => {
                (None, true)
            }
        },
        None => (None, false),
    };
    let probe_playback = report.playback_id;
    // Played from an IMDb-only card. The checks above match a play by the id
    // it started under; what is stored and announced is the title's own.
    if let Some(id) = crate::imdb::known_media_id(&state, &progress.media_id).await {
        progress.media_id = id;
    }
    let target = crate::series::progress_series_season(&state, &progress);
    // An unscoped report still has to pass the Guest check in the write
    // transaction. Don't persist a show-specific air ledger on rejection.
    let defer_ledger = matches!(fence, ProgressFence::UnscopedLegacy { .. });
    if !defer_ledger
        && let Some((tmdb_id, season)) = target
        && !state.air_ledger_covers(tmdb_id, season)
    {
        crate::series::ensure_air_ledger_from_cache(&state, tmdb_id, season).await;
    }
    let household = viewer_id == HOUSEHOLD_VIEWER;
    let write = FencedProgress {
        part_bookmark: report.part_bookmark,
        viewer_id: viewer_id.clone(),
        progress,
        fence,
        writer,
        timer_bookmark_secs: report
            .timer_bookmark_secs
            .filter(|t| t.is_finite() && *t >= 0.0),
        stopped: report.playback_stopped,
        received_at: chrono::Utc::now(),
    };
    let outcome =
        match velvet_db::viewer::scope(viewer_id.clone(), state.db.apply_fenced_progress(write))
            .await
        {
            Ok(outcome) => outcome,
            Err(err) => {
                if !household && state.db.viewer_retired(&viewer_id).await.unwrap_or(false) {
                    return ok_reply(false, Some("profile_changed"), None).into_response();
                }
                return crate::http::api_error(StatusCode::INTERNAL_SERVER_ERROR, err)
                    .into_response();
            }
        };
    match outcome {
        FenceOutcome::Applied {
            changed,
            progress,
            playhead,
        } => {
            if defer_ledger
                && let Some((tmdb_id, season)) = target
                && !state.air_ledger_covers(tmdb_id, season)
            {
                crate::series::ensure_air_ledger_from_cache(&state, tmdb_id, season).await;
            }
            if let Some(id) = probe_playback
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                if let Some(session) = state.watch.session_by_playback_id(id) {
                    session.report_activity(report.playback_stopped);
                }
                if report.playback_stopped {
                    state.watch.release_direct_playback(id);
                } else {
                    let sequenced = report.event_seq.is_some();
                    let unit = playhead.as_ref().map(|lease| state.db.unit_key(&lease.key));
                    state.watch.speech.continued(id, sequenced, unit.as_ref());
                }
                if report.playback_stopped || progress.position_secs > 0.0 {
                    state
                        .preflight
                        .playback_probe_signal(id, report.playback_stopped);
                }
            }
            if changed > 0 {
                state.hub.broadcast_viewer_progress(&progress, &viewer_id);
            }
            if (changed > 0 || report.playback_stopped)
                && let Some(pid) = probe_playback.as_deref().map(str::trim)
                && let Err(error) = velvet_db::viewer::scope(
                    viewer_id.clone(),
                    state.radar_progress(
                        pid,
                        &viewer_id,
                        &progress,
                        report.playback_stopped,
                        report.watched_secs,
                    ),
                )
                .await
            {
                tracing::debug!(%error, "could not acknowledge Radar arrival");
            }
            if changed > 0 && household {
                // Non-blocking opt-in outbound scrobble to Jellyfin/Plex adapters.
                // Only fired for household progress after Turso commits, never for debrid/local plays.
                if !skip_adapter_scrobble {
                    state
                        .adapters
                        .enqueue_scrobble(crate::adapters::ScrobbleEvent::Progress {
                            media_id: progress.media_id.clone(),
                            kind: progress.kind,
                            season: progress.season,
                            episode: progress.episode,
                            position_secs: progress.position_secs,
                            duration_secs: progress.duration_secs,
                            watched: progress.watched,
                            stopped: report.playback_stopped,
                            origin_adapter,
                        });
                }
            }
            if let Some((tmdb_id, season)) = target
                && !state.air_ledger_covers(tmdb_id, season)
                && state.has_secret("tmdb")
            {
                let state = state.clone();
                tokio::spawn(async move {
                    crate::series::rebuild_air_ledger(&state, tmdb_id, season).await;
                });
            }
            // The transaction can advance the lease clock past a stored
            // bookmark. Return that exact receipt, never the device clock.
            let receipt = playhead
                .and_then(|lease| lease.receipt_at)
                .map(|at| ("receipt_at", json!(at)));
            ok_reply(true, None, receipt).into_response()
        }
        FenceOutcome::Superseded { current } => ok_reply(
            false,
            Some("superseded"),
            current.map(|c| ("owner_name", json!(c.owner_name))),
        )
        .into_response(),
        // The lease is still this writer's; this one report is late or replayed. Never
        // "superseded": that tells a TV it lost the playhead and makes it yield.
        FenceOutcome::OutOfOrder => ok_reply(false, Some("stale"), None).into_response(),
        FenceOutcome::Guest => ok_reply(false, Some("guest"), None).into_response(),
    }
}

/// Is `tv` still playing what the session caught (its exact `playback_id`, or the same
/// unit when the TV reports none)? A TV that moved on to another title is left alone.
fn tv_still_on(state: &BrainState, tv: &str, meta: &crate::watch::SessionMeta) -> bool {
    if crate::profiles::viewer_for(&state.hub.audience(tv))
        != crate::profiles::viewer_for(&meta.audience)
    {
        return false;
    }
    let Some(np) = state.hub.device(tv).and_then(|d| d.now_playing) else {
        return false;
    };
    match (np.playback_id.as_deref(), meta.from_playback_id.as_deref()) {
        (Some(now), Some(caught)) => now == caught,
        _ => {
            state.db.title_key(&np.media_id) == state.db.title_key(&meta.media_id)
                && (np.season.is_none() || np.season == meta.season)
                && (np.episode.is_none() || np.episode == meta.episode)
        }
    }
}

/// A repeated claim never takes the playhead again; it reports where the lease stands.
fn superseded_claim(owner: Option<&str>) -> Response {
    let mut body = json!({"error": "the playhead moved to another screen", "code": "SUPERSEDED", "reason": "superseded"});
    if let Some(owner) = owner {
        body["owner_name"] = json!(owner);
    }
    (StatusCode::CONFLICT, Json(body)).into_response()
}

fn internal(err: impl std::fmt::Display) -> Response {
    crate::http::api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response()
}

/// The catching screen's first frame is up: take the lease and pause the TV it came from.
/// Only the first claim of a session acts; `claimed` flips only once the lease is taken,
/// and a later claim never takes back a lease another screen has since acquired.
pub(crate) async fn claim_for_session(
    state: &Arc<BrainState>,
    session: &Arc<Session>,
    principal: &Principal,
    position: f64,
) -> Result<WatchLeaseState, Box<Response>> {
    let meta = &session.meta;
    let _gate = session.claim_gate.lock().await;
    if session.is_closed() {
        return Err(Box::new(
            crate::http::api_error(StatusCode::NOT_FOUND, "watch session not found")
                .into_response(),
        ));
    }
    // The request may have waited, for its body or the gate, since the route checked.
    if session.lease_revoked() {
        return Err(Box::new(crate::watch::routes::gone()));
    }
    let viewer = meta.audience.viewer_id();
    if session.claimed.load(Ordering::SeqCst) {
        return match viewer {
            Some(_) => match state.db.playhead_by_playback(&session.playback_id).await {
                Ok(Some(current)) => Ok(lease_state(&current)),
                Ok(None) => {
                    let key = state.db.playhead_key(
                        viewer.as_deref().unwrap_or(HOUSEHOLD_VIEWER),
                        &meta.media_id,
                        meta.season,
                        meta.episode,
                    );
                    let owner = state
                        .db
                        .playhead(&key)
                        .await
                        .ok()
                        .flatten()
                        .map(|p| p.owner_name);
                    Err(Box::new(superseded_claim(owner.as_deref())))
                }
                Err(err) => Err(Box::new(internal(err))),
            },
            None => Ok(guest_lease(session, principal, position)),
        };
    }
    let lease = match viewer {
        Some(viewer) => {
            let key = state
                .db
                .playhead_key(&viewer, &meta.media_id, meta.season, meta.episode);
            // Conditional on the lease the catch was planned against: a TV that restarted
            // (or another screen that took the unit) since keeps it — `409 superseded`, no
            // write, no broadcast, no pause.
            let acquired = state
                .db
                .acquire_playhead_expecting(
                    &key,
                    &principal.owner(),
                    &session.playback_id,
                    Some(position),
                    meta.expected_lease.as_ref(),
                )
                .await
                .map_err(|err| Box::new(internal(err)))?;
            if let Some(acquired) = &acquired {
                supersede_previous(state, acquired);
            }
            let Some(acquired) = acquired else {
                let owner = state
                    .db
                    .playhead(&key)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.owner_name);
                return Err(Box::new(superseded_claim(owner.as_deref())));
            };
            if acquired.moved {
                broadcast_moved(
                    state,
                    &meta.media_id,
                    &acquired.playhead,
                    acquired.previous.as_ref(),
                );
            }
            lease_state(&acquired.playhead)
        }
        // Guest night: the TV still pauses, nothing is leased or saved.
        None => guest_lease(session, principal, position),
    };
    session.claimed.store(true, Ordering::SeqCst);
    if let Some(tv) = meta.from_device.as_deref()
        && tv_still_on(state, tv, meta)
    {
        state.hub.send_to_device(
            tv,
            &RemoteEvent::PlaybackControl {
                target_device_id: tv.to_string(),
                action: PlaybackAction::Pause,
                seek_secs: None,
            },
        );
    }
    Ok(lease)
}

fn guest_lease(session: &Session, principal: &Principal, position: f64) -> WatchLeaseState {
    WatchLeaseState {
        playback_id: session.playback_id.clone(),
        epoch: 0,
        owner_name: principal.name.clone(),
        owner_device: None,
        position_secs: position,
    }
}

/// Undo a catch: the lease goes back to the screen it came from, which resumes (only if
/// it is still on the title it was caught from). A TV-less Play Here session has no
/// source screen to undo back to, and a session whose local lease is revoked only closes:
/// its file is off limits, so nothing is restored and no TV resumes.
pub(crate) async fn undo_catch(
    state: &Arc<BrainState>,
    session: &Arc<Session>,
) -> Result<Option<WatchLeaseState>, crate::http::ApiError> {
    if session.meta.from_device.is_none() {
        return Ok(None);
    }
    let _gate = session.claim_gate.lock().await;
    session.mark_closed_locked();
    if session.lease_revoked() {
        return Ok(None);
    }
    let is_saved_viewer = session.meta.audience.viewer_id().is_some();
    let restored = if is_saved_viewer {
        state
            .db
            .restore_previous_playhead(&session.playback_id)
            .await
            .map_err(|err| crate::http::api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
    } else {
        None
    };
    if let Some(playhead) = &restored {
        // The lease it replaced was this session's: the TV it returns to hears that its own
        // id holds the unit again.
        let phone = Playhead {
            playback_id: session.playback_id.clone(),
            owner_device: None,
            ..playhead.clone()
        };
        broadcast_moved(state, &session.meta.media_id, playhead, Some(&phone));
    }
    let may_resume_tv = !is_saved_viewer || restored.is_some();
    if may_resume_tv
        && session.claimed.load(Ordering::SeqCst)
        && let Some(tv) = session.meta.from_device.as_deref()
        && tv_still_on(state, tv, &session.meta)
    {
        state.hub.send_to_device(
            tv,
            &RemoteEvent::PlaybackControl {
                target_device_id: tv.to_string(),
                action: PlaybackAction::Play,
                seek_secs: None,
            },
        );
    }
    Ok(restored.as_ref().map(lease_state))
}

/// Subtitles for a session's title: one search, with Cue-Clock leases against the
/// session's own server-owned source when it is Matroska. Returns `None` on a transient
/// provider error so the session does not cache an empty list permanently.
pub(crate) async fn session_subtitles(
    state: &Arc<BrainState>,
    session: &Session,
) -> Option<Vec<velvet_proto::ExternalSubtitle>> {
    // Watch Here searches the preferred language separately for online
    // sources so a provider's per-search cap cannot crowd out English.
    // Sidecars use a single lookup covering both languages.
    let language = match session.source.origin() {
        SourceOrigin::Http { .. } | SourceOrigin::Addon { .. } => Some("en"),
        SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } => {
            session.meta.preferred_subtitle_lang.as_deref()
        }
    };
    source_subtitles(
        state,
        &session.source,
        &session.meta.media_id,
        session.meta.season,
        session.meta.episode,
        language,
        session.sync_peer(),
    )
    .await
}

/// Shared external/local-sidecar subtitle search for any server-owned `SourceRecord`.
pub(crate) async fn source_subtitles(
    state: &Arc<BrainState>,
    source: &SourceRecord,
    media_id: &str,
    season: Option<u16>,
    episode: Option<u16>,
    preferred_subtitle_lang: Option<&str>,
    peer: Option<std::net::IpAddr>,
) -> Option<Vec<velvet_proto::ExternalSubtitle>> {
    match source.origin() {
        SourceOrigin::Local(local) => {
            let sidecars = state
                .db
                .local_sidecars(&local.file.file_id)
                .await
                .unwrap_or_default();
            let langs = [
                preferred_subtitle_lang.unwrap_or("en").to_string(),
                "en".into(),
            ];
            return Some(crate::local::stream::subtitles_for(
                &state.local.tickets,
                local,
                &sidecars,
                &langs,
            ));
        }
        SourceOrigin::Adapter {
            source: adapter,
            adapters,
        } => {
            let langs = [
                preferred_subtitle_lang.unwrap_or("en").to_string(),
                "en".into(),
            ];
            if let Ok(tracks) = adapters
                .subtitle_tracks(&state.db, &adapter.variant_uid, &langs)
                .await
                && !tracks.is_empty()
            {
                return Some(tracks);
            }
        }
        // The ordinary search by title. A relayed addon stream has no
        // sidecar files, and no hash or URL for a Cue-Clock lease below.
        SourceOrigin::Http { .. } | SourceOrigin::Addon { .. } => {}
    }
    let (kind, imdb, tmdb, season, episode) = state
        .subtitle_coordinates_for_media(media_id, season, episode)
        .await;
    if imdb.is_none() && tmdb.is_none() {
        return Some(Vec::new());
    }
    let lang = preferred_subtitle_lang
        .and_then(crate::subtitles::normalize_lang_code)
        .unwrap_or_else(|| "en".into());
    let request = velvet_proto::SubtitleSearchRequest {
        playback_id: None,
        audio_index: None,
        kind,
        imdb_id: imdb,
        tmdb_id: tmdb,
        season,
        episode,
        languages: vec![lang],
        filename: source.filename.clone(),
        info_hash: source.info_hash.clone(),
        file_idx: None,
    };
    let Ok(response) = state.search_subtitles_for_peer(request, peer).await else {
        return None;
    };
    // Issue async timing only after track ids and the selected audio are known.
    Some(response.subtitles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn progress_reply_uses_the_committed_lease_receipt() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let report: ProgressReport = serde_json::from_value(json!({
            "media_id": "movie:42", "kind": "movie", "title": "Rewatch",
            "position_secs": 315.0, "duration_secs": 1200.0, "percent": 26.25,
            "watched": false, "last_played": "2000-01-01T00:00:00Z",
            "playback_id": "rewatch", "event_seq": 1, "playback_stopped": true
        }))
        .unwrap();
        // A skewed older bookmark forces the transaction to move the
        // receipt past both the incoming device time and the wall clock.
        let mut previous = report.progress.clone();
        previous.last_played = chrono::Utc::now() + chrono::Duration::days(1);
        previous.watched = true;
        state.db.upsert_watch_progress(&previous).await.unwrap();
        let response = progress(
            State(state.clone()),
            None,
            None,
            HeaderMap::new(),
            Json(report),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&body).unwrap();
        let stored = state
            .db
            .watch_progress("movie:42", None, None)
            .await
            .unwrap()
            .unwrap();
        let lease = state
            .db
            .playhead_by_playback("rewatch")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["applied"], true);
        assert!(stored.last_played > previous.last_played);
        assert_eq!(reply["receipt_at"], json!(stored.last_played));
        assert_eq!(lease.receipt_at, Some(stored.last_played));
        assert_ne!(lease.receipt_at, lease.client_played_at);
    }

    #[tokio::test]
    async fn guest_progress_marks_its_own_session_playing_and_saves_nothing() {
        use crate::watch::lanes::{DirectVia, Lane, LanePlan};
        use crate::watch::{NewSession, SessionMeta};
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let session = |playback_id: &str, owner: &str| {
            state
                .watch
                .create_session(NewSession {
                    source: SourceRecord::new(
                        playback_id.into(),
                        "http://127.0.0.1:9/unused".into(),
                        vec![],
                        None,
                        None,
                        None,
                        None,
                        (Some("movie:42".into()), None, None),
                    ),
                    plan: LanePlan {
                        lane: Lane::Direct {
                            via: DirectVia::Brain,
                        },
                        handoff_reason: None,
                        truth: String::new(),
                        print: String::new(),
                        mime: None,
                    },
                    keyframes_ms: None,
                    cue_index: None,
                    start_secs: 0.0,
                    meta: SessionMeta {
                        media_id: "movie:42".into(),
                        audience: velvet_proto::profiles::Profile::guest().audience(),
                        ..SessionMeta::default()
                    },
                    owner_principal: owner.into(),
                    playback_id: playback_id.into(),
                    audio_channels: None,
                    debrid_lease: None,
                    addon_hold: None,
                })
                .unwrap()
        };
        let report = async |playback_id: &str, event_seq: u64, stopped: bool| {
            let report = serde_json::from_value(json!({
                "media_id": "movie:42", "kind": "movie", "title": "Guest night",
                "position_secs": 315.0, "duration_secs": 1200.0, "percent": 26.25,
                "watched": false, "last_played": "2027-01-01T00:00:00Z",
                "playback_id": playback_id, "event_seq": event_seq,
                "viewer_id": "guest", "playback_stopped": stopped
            }))
            .unwrap();
            let response = progress(
                State(state.clone()),
                None,
                None,
                HeaderMap::new(),
                Json(report),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let reply: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(reply["applied"], false, "{reply}");
        };

        let own = session("guest-own", "lan:unknown");
        let other = session("guest-other", "lan:192.0.2.1");
        // A catch or a direct start marks its play as a Guest's. Either way of knowing counts.
        for marked in [false, true] {
            if marked {
                state.watch.remember_play("guest-own", true, None);
                state.watch.remember_play("guest-other", true, None);
            }
            report("guest-own", 1, false).await;
            assert!(own.reported_playing(), "marked: {marked}");
            report("guest-own", 2, true).await;
            assert!(!own.reported_playing(), "a pause ends it");
            report("guest-other", 1, false).await;
            assert!(!other.reported_playing(), "another screen's session");
        }

        let stored = state.db.watch_progress("movie:42", None, None).await;
        assert!(stored.unwrap().is_none());
        for id in ["guest-own", "guest-other"] {
            assert!(state.db.playhead_by_playback(id).await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn a_restarted_brain_wont_adopt_headerless_guest_progress_into_the_default() {
        use velvet_proto::profiles::Profile;
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let profile = Profile {
            id: format!("profile:{}", uuid::Uuid::new_v4()),
            name: "Sam".into(),
            ..Profile::everyone()
        };
        state
            .db
            .store_profile(&velvet_db::profiles::StoredProfile {
                profile: profile.clone(),
                playback: Default::default(),
            })
            .await
            .unwrap();
        state
            .db
            .set_profile_default("fire", &profile.id)
            .await
            .unwrap();
        let (conn, _rx) = state.hub.connect().unwrap();
        state
            .hub
            .register_device(conn, velvet_proto::DeviceProfile::fire_tv_aftdct31("fire"));
        assert!(state.hub.set_audience("fire", Profile::guest().audience()));
        let principal = Principal {
            id: "lan:127.0.0.1".into(),
            tv: None,
            peer: Some("127.0.0.1".parse().unwrap()),
            name: "TV".into(),
        };
        let pid = after_play(
            &state,
            &principal,
            PlayStarted {
                media_id: Some("movie:42"),
                season: None,
                episode: None,
                claimed_device: Some("fire"),
                attempt_id: None,
                source: None,
                expected_playback_id: None,
                strict_expected: false,
                switch_seq: None,
            },
        )
        .await
        .unwrap();
        let config = state.config.clone();
        drop(state);
        let fresh = BrainState::new(config, velvet_plugins::SecretConfig::default())
            .await
            .unwrap();
        fresh.initialize().await.unwrap();
        assert!(!fresh.watch.guest_play(&pid));
        assert_eq!(tv_viewer(&fresh, Some("fire")), Some(profile.id));
        assert!(matches!(
            report_viewer(
                &fresh,
                &principal,
                &HeaderMap::new(),
                Some("fire"),
                None,
                Some(&pid),
                None
            )
            .await,
            Ok(ReportViewer::Ignore("superseded"))
        ));
        for device in [Some("fire"), None] {
            assert!(matches!(
                report_viewer(
                    &fresh,
                    &principal,
                    &HeaderMap::new(),
                    device,
                    None,
                    None,
                    None
                )
                .await,
                Ok(ReportViewer::Ignore("guest"))
            ));
        }
        assert!(matches!(
            report_viewer(&fresh, &principal, &HeaderMap::new(), Some("cast"), None, None, None).await,
            Ok(ReportViewer::Save(id)) if id == HOUSEHOLD_VIEWER
        ));
    }

    #[test]
    fn viewers_parse_strictly() {
        assert_eq!(parse_viewer("guest"), Ok(None));
        assert_eq!(parse_viewer("household"), Ok(Some("household".into())));
        assert_eq!(parse_viewer("viewer:Sam"), Ok(Some("viewer:sam".into())));
        assert_eq!(parse_viewer("viewer:"), Err(()));
        assert_eq!(parse_viewer("admin"), Err(()));
    }

    #[test]
    fn screen_owners_never_look_like_tvs() {
        let phone = Principal {
            id: "remote:abcd".into(),
            tv: None,
            peer: None,
            name: "iPhone".into(),
        };
        assert_eq!(phone.owner().device.as_deref(), Some("screen:remote:abcd"));
        let tv = Principal {
            id: "tv:lr".into(),
            tv: Some("lr".into()),
            peer: None,
            name: "Living Room".into(),
        };
        assert_eq!(tv.owner().device.as_deref(), Some("lr"));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0)".parse().unwrap(),
        );
        assert_eq!(screen_name(&headers), "iPhone");
    }
}
