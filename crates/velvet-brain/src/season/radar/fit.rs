//! Reduce file evidence per viewer. Every path to "likely" passes the same
//! hard vetoes as the measured path. Missing data never clears a veto.
use std::collections::{HashMap, HashSet};

use anyhow::Result;
use velvet_db::{ReleaseFactsRow, ReleaseOutcomeRow};
use velvet_proto::{
    MediaKind, StreamResolveRequest,
    profiles::SourceMatching,
    radar::{Assessment, Confidence},
};
use velvet_ranker::{
    AudioMode, CandidateSignals, ContainerTruth, CurationTier, DeviceCaps, IdentityTier,
    OutcomeSignal, RoomPrefs, TruthCodec, TruthContainer, Why,
};

use super::{BrainState, File, Hint, Observation, Origin, inventory, preflight, select};
use crate::subtitles::normalize_lang_code;

#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) struct Quality {
    pub height: u16,
    pub hdr: u32,
    pub channels: Option<&'static str>,
}

pub(super) struct Fit<'a> {
    pub file: &'a File,
    pub score: u64,
    pub quality: Quality,
    pub confidence: Confidence,
    codec: Option<TruthCodec>,
    // Only measured, complete tracks can corroborate other files in the
    // same edition. A sidecar is local to its own unit.
    corroborates: bool,
    can_infer: bool,
}

#[derive(Default)]
pub(super) struct Blocked {
    pub tracks: bool,
    pub playback: bool,
}

struct Viewer {
    caps: DeviceCaps,
    room: RoomPrefs,
    langs: preflight::TrackLanguages,
    explicit_sub: bool,
    title_tokens: HashSet<String>,
}

impl Viewer {
    fn accepts(&self, truth: &ContainerTruth, tracks: preflight::VerifiedLanguage) -> bool {
        let native = self.langs.original.as_deref();
        let original = native.is_none() || tracks.has_original_audio;
        if self.explicit_sub && !tracks.has_target_sub {
            return false;
        }
        match self.room.audio_mode {
            AudioMode::Dub => truth.has_target_audio,
            AudioMode::Sub => original && tracks.has_target_sub,
            AudioMode::DualPreferred => {
                truth.has_target_audio || (tracks.has_original_audio && tracks.has_target_sub)
            }
            AudioMode::Original if self.langs.audio.is_some() => tracks.has_preferred_audio,
            AudioMode::Original if native.is_some() => {
                original && (native == Some(&self.langs.subtitle) || tracks.has_target_sub)
            }
            AudioMode::Original => tracks.has_understood_audio || tracks.has_target_sub,
        }
    }
}

type Rows<T> = HashMap<(String, i64), T>;

/// The episode key (or -1 movie key) can describe a different file from
/// the same hash. Require a *unique* matching measured length before using
/// either its facts or its outcome. Never look up a path-only synthetic index.
fn evidence<'a>(
    file: &File,
    request: &StreamResolveRequest,
    facts: &'a Rows<ReleaseFactsRow>,
    outcomes: &'a Rows<ReleaseOutcomeRow>,
) -> Option<([Option<&'a ReleaseFactsRow>; 2], OutcomeSignal)> {
    let mut rows = [None; 2];
    let mut signal = OutcomeSignal::default();
    for (slot, key) in rows.iter_mut().zip(file.keys(request)) {
        let row = facts.get(&key);
        let size = row.and_then(|f| f.size_bytes);
        if key.1 < 0 && size != Some(file.hint.bytes as i64) {
            continue;
        }
        if size.is_some_and(|n| n != file.hint.bytes as i64) {
            return None;
        }
        *slot = row;
        if let Some(o) = outcomes.get(&key) {
            signal.plays_ok = signal.plays_ok.max(o.plays_ok.try_into().unwrap_or(0));
            signal.decoder_fails = signal
                .decoder_fails
                .max(o.decoder_fails.try_into().unwrap_or(0));
            signal.heavy_drops |= o.avg_drops_pmin.is_some_and(|d| d > 30.);
        }
    }
    Some((rows, signal))
}

fn score<'a>(
    file: &'a File,
    request: &StreamResolveRequest,
    viewer: &Viewer,
    fact: Option<&ReleaseFactsRow>,
    outcome: OutcomeSignal,
    matching: SourceMatching,
    blocked: &mut Blocked,
) -> Option<Fit<'a>> {
    let name = &file.hint.path;
    let hint = file.hints.as_deref();
    let mut signals = CandidateSignals {
        identity: IdentityTier::Exact,
        is_local: matches!(&file.hint.origin, Origin::Owned { id } if crate::local::file_id(id).is_some()),
        legacy_container: crate::is_legacy_release(&file.label, Some(name)),
        curation: match hint.and_then(|h| h.curation.as_deref()) {
            Some("best") => CurationTier::Best,
            Some("alt") => CurationTier::Alt,
            _ => CurationTier::None,
        },
        outcome,
        ..Default::default()
    };
    let mut confirmed_tracks = false;
    let mut tracks_fit = false;
    let mut hinted_sub = false;
    let mut measured = false;
    let mut corroborates = false;
    let mut can_infer = fact.is_none();
    if let Some(row) = fact {
        let (mut truth, mut tracks) =
            preflight::truth_and_language_from_facts(row, &viewer.langs, request.kind, true);
        let has_sidecar = !tracks.has_target_sub
            && file
                .sidecars
                .iter()
                .any(|lang| normalize_lang_code(lang).as_deref() == Some(&viewer.langs.subtitle));
        if has_sidecar {
            truth.has_target_sub = true;
            tracks.has_target_sub = true;
        }
        tracks_fit = viewer.accepts(&truth, tracks) && truth.audio_codec_mask != 0;
        confirmed_tracks = tracks.complete && tracks_fit;
        corroborates = confirmed_tracks && !has_sidecar;
        measured = truth.height > 0
            && truth.vcodec.is_some()
            && matches!(truth.container, TruthContainer::Mkv | TruthContainer::Mp4);
        signals.lang_unfit = tracks.complete && !tracks_fit;
        if truth.verified_duration_secs != 0 {
            truth.verified_size_bytes = file.hint.bytes;
        }
        // Incomplete, explicitly identified audio plus a provider-reported
        // subtitle language is weaker than reading that subtitle from bytes.
        if row.evidence & preflight::EVIDENCE_TRACKS_COMPLETE == 0
            && truth.audio_codec_mask != 0
            && !tracks.has_target_sub
            && hint.is_some_and(|h| {
                h.sub_langs
                    .iter()
                    .any(|s| normalize_lang_code(s).as_deref() == Some(&viewer.langs.subtitle))
            })
        {
            tracks.has_target_sub = true;
            hinted_sub = viewer.accepts(&truth, tracks);
        }
        can_infer = row.evidence & preflight::EVIDENCE_TRACKS_COMPLETE == 0
            && row.audio_tracks_json == "[]"
            && row.sub_tracks_json == "[]";
        signals.lang_fit = if tracks_fit { 3 } else { 2 };
        signals.truth = Some(truth);
    }
    let scored = velvet_ranker::score_release_v2(
        &file.label,
        Some(name),
        file.hint.bytes,
        file.seeders,
        true,
        &viewer.caps,
        &viewer.room,
        &signals,
    );
    if !scored.feasible() {
        if scored.veto & velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO != 0 {
            blocked.tracks = true;
        } else {
            blocked.playback = true;
        }
        return None;
    }
    let why = Why(scored.why);
    let quality = Quality {
        height: why.height(),
        hdr: why.hdr_class(),
        channels: why.channels(),
    };
    let codec =
        signals.truth.as_ref().and_then(|t| t.vcodec).or_else(
            || match velvet_ranker::parse_release(&file.label, Some(name))
                .codec
                .as_str()
            {
                "AVC" => Some(TruthCodec::Avc),
                "HEVC" => Some(TruthCodec::Hevc),
                "AV1" => Some(TruthCodec::Av1),
                "VP9" => Some(TruthCodec::Vp9),
                _ => None,
            },
        );
    let foreign = !confirmed_tracks
        && crate::is_foreign_only_release(
            &file.label,
            Some(name),
            request.kind,
            &viewer.langs.subtitle,
            viewer.langs.audio.as_deref(),
            viewer.langs.original.as_deref(),
            &viewer.title_tokens,
        );
    let confidence = if confirmed_tracks && measured {
        Confidence::Confirmed
    } else if !foreign
        && matching != SourceMatching::Exact
        && ((measured
            && tracks_fit
            && fact.is_some_and(|f| f.evidence & preflight::EVIDENCE_TRACKS_COMPLETE == 0))
            || (matching == SourceMatching::Flexible
                && codec.is_some()
                && quality.height != 0
                && (confirmed_tracks || (measured && hinted_sub))))
    {
        Confidence::Likely
    } else {
        Confidence::Unknown
    };
    Some(Fit {
        file,
        score: scored.key,
        quality,
        confidence,
        codec,
        corroborates: corroborates && measured,
        can_infer: can_infer && !foreign,
    })
}

fn corroborate(
    rows: &mut [Fit<'_>],
    matching: SourceMatching,
    disputed: &HashSet<&super::Edition>,
) {
    let required = match matching {
        SourceMatching::Exact => return,
        SourceMatching::Balanced => 2,
        SourceMatching::Flexible => 1,
    };
    // A likely result never serves as a witness. Require independently
    // identified units with a consistent picture and known codec.
    let mut witnesses = HashMap::<_, Vec<_>>::new();
    for row in rows
        .iter()
        .filter(|r| r.corroborates && !disputed.contains(&r.file.edition))
    {
        witnesses.entry(&row.file.edition).or_default().push((
            row.file.hint.unit,
            row.quality,
            row.codec,
        ));
    }
    for row in rows
        .iter_mut()
        .filter(|r| r.can_infer && r.codec.is_some() && r.quality.height > 0)
    {
        let Some(peers) = witnesses.get(&row.file.edition) else {
            continue;
        };
        let Some(&(_, quality, codec)) = peers.first() else {
            continue;
        };
        if row.codec != codec
            || row.quality.height != quality.height
            || row.quality.hdr != quality.hdr
            || row
                .quality
                .channels
                .is_some_and(|c| Some(c) != quality.channels)
            || peers.iter().any(|&(_, q, c)| q != quality || c != codec)
        {
            continue;
        }
        let n = peers
            .iter()
            .map(|&(u, _, _)| u)
            .filter(|&u| u != row.file.hint.unit)
            .collect::<HashSet<_>>()
            .len();
        if n >= required {
            row.quality = quality;
            row.confidence = Confidence::Likely;
        }
    }
}

pub(super) async fn assess(
    state: &BrainState,
    obs: &Observation,
    request: &StreamResolveRequest,
    matching: SourceMatching,
) -> Result<(Assessment, Vec<Hint>)> {
    let device = match request.device_id.as_deref().filter(|s| !s.is_empty()) {
        Some(id) => state.db.get_device(id).await?,
        None => None,
    };
    let Some(device) = device.filter(|d| d.device_class.is_tv()) else {
        return Ok(select::no_tv(obs));
    };
    let device = state.effective_device_profile(device).await?;
    let duration = if request.kind == MediaKind::Movie {
        state
            .db
            .get_catalog_item(&request.media_id)
            .await?
            .and_then(|i| i.runtime_mins)
            .filter(|&m| m > 0)
            .map_or((0, false), |m| (u32::from(m) * 60, true))
    } else {
        (0, false)
    };
    let original = request
        .original_language
        .as_deref()
        .or((request.kind == MediaKind::Anime).then_some("ja"));
    let (room, mut langs) = BrainState::room_preferences(request, original, duration);
    if matches!(room.audio_mode, AudioMode::Dub | AudioMode::DualPreferred) && langs.audio.is_none()
    {
        langs.audio = Some(langs.subtitle.clone());
    }
    let viewer = Viewer {
        caps: DeviceCaps::from(&device),
        room,
        langs,
        explicit_sub: request.preferred_subtitle_lang.is_some(),
        title_tokens: crate::release_tokens(&request.title).collect(),
    };
    let keys: Vec<_> = obs.files.iter().flat_map(|f| f.keys(request)).collect();
    let facts = state.db.release_facts(&keys).await?;
    let outcomes = if device.model.trim().is_empty() {
        HashMap::new()
    } else {
        state.db.release_outcomes(&device.model, &keys).await?
    };
    let mut defects = HashMap::new();
    let mut disputed = HashSet::new();
    let mut rows = Vec::new();
    let mut blocked = Blocked::default();
    for f in &obs.files {
        if let Some(work) = obs.work
            && matches!(f.hint.origin, Origin::Torrent { .. })
        {
            let hash = &f.hint.hash;
            if !defects.contains_key(hash) {
                defects.insert(
                    hash,
                    state
                        .db
                        .print_defects(work, hash, inventory::MAX_FILES)
                        .await?,
                );
            }
            if defects[hash].contains(&(f.hint.path.clone(), f.hint.bytes)) {
                blocked.playback = true;
                disputed.insert(&f.edition);
                continue;
            }
        }
        let Some(([direct, alternate], outcome)) = evidence(f, request, &facts, &outcomes) else {
            blocked.playback = true;
            disputed.insert(&f.edition);
            continue;
        };
        // An explicitly indexed probe and a uniquely sized episode probe
        // can both refer to this file. A veto from either must survive.
        let mut rate = |row| score(f, request, &viewer, row, outcome, matching, &mut blocked);
        let Some(mut fit) = rate(direct.or(alternate)) else {
            disputed.insert(&f.edition);
            continue;
        };
        if direct.is_some() && alternate.is_some() {
            let Some(other) = rate(alternate) else {
                disputed.insert(&f.edition);
                continue;
            };
            if fit.confidence == Confidence::Confirmed
                && other.confidence == Confidence::Confirmed
                && (fit.codec != other.codec || fit.quality != other.quality)
            {
                blocked.playback = true;
                disputed.insert(&f.edition);
                continue;
            }
            if other.confidence > fit.confidence {
                fit = other;
            } else {
                fit.can_infer &= other.can_infer;
            }
        }
        rows.push(fit);
    }
    corroborate(&mut rows, matching, &disputed);
    Ok(select::choose(obs, &rows, matching, blocked))
}
