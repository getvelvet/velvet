//! Reduce file evidence per viewer. Every path to "likely" passes the same
//! hard vetoes as the measured path. Missing data never clears a veto.
use std::collections::{HashMap, HashSet};

use anyhow::Result;
use velvet_db::{ReleaseFactsRow, ReleaseOutcomeRow, radar::Sources};
use velvet_proto::{MediaKind, StreamResolveRequest, profiles::SourceMatching, radar::Confidence};
use velvet_ranker::{
    AudioMode, CandidateSignals, ContainerTruth, CurationTier, DeviceCaps, IdentityTier,
    OutcomeSignal, RoomPrefs, TruthCodec, Why,
};

use super::{
    BrainState, Evaluation, File, Hint, Observation, Origin, inventory, preflight, select,
};
use crate::{
    season::{Quality, TrackFit},
    subtitles::normalize_lang_code,
};

const POLICIES: [SourceMatching; 3] = [
    SourceMatching::Exact,
    SourceMatching::Balanced,
    SourceMatching::Flexible,
];

impl Hint {
    /// Revalidate owned movies against the same active roots, scoped adapter
    /// revisions and nonconflicting work/IMDb/TMDb IDs as a Radar scan.
    /// The index lookup is local and cannot issue playback tickets.
    pub(crate) async fn owned_movies(
        state: &BrainState,
        request: &StreamResolveRequest,
        work: Option<i64>,
    ) -> Result<Vec<Self>> {
        let mut obs = Observation {
            request: request.into(),
            mode: velvet_proto::radar::Mode::Copy,
            units: vec![0],
            work,
            generation: state.plugins.provider_generation(),
            checked_at: 0,
            files: Vec::new(),
            cache_only_hits: Vec::new(),
            release_detected: false,
            release_detected_hits: Vec::new(),
            can_verify_sources: true,
            digital_released: true,
            unknown: false,
            deferred: false,
            lost: Default::default(),
        };
        let profile = state
            .content_profile()
            .await
            .map_err(|_| anyhow::anyhow!("profile unavailable"))?;
        super::library::gather(state, &mut obs, None, Some(&profile)).await?;
        Ok(obs.files.into_iter().map(|f| f.hint).collect())
    }

    /// An interactive inspection must prove the same selector that a Radar
    /// result would require. A bare hash or plausible basename can't do that.
    pub(in crate::season) fn inspected(
        unit: u16,
        pack: &inventory::Pack,
        file: &velvet_proto::pins::PinFile,
        candidate: &velvet_proto::StreamCandidate,
    ) -> bool {
        Self {
            unit,
            quality: None,
            unique_length: false,
            origin: Origin::Torrent {
                provider: pack.provider.clone(),
                index: file.torrent_index(),
            },
            hash: pack.hash.clone(),
            path: file.file_path.clone(),
            bytes: file.byte_length,
        }
        .matches(candidate)
    }
}

pub(super) struct Fit<'a> {
    pub file: &'a File,
    pub score: u64,
    pub quality: Quality,
    pub confidence: Confidence,
    /// True when the row is a plausible unmeasured (or partially measured with
    /// fitting tracks) candidate that can honestly be confirmed by playing once —
    /// explicitly excludes foreign-only releases and measured track mismatches.
    pub unmeasured_plausible: bool,
    codec: Option<TruthCodec>,
    measured_picture: bool,
    // Only measured, complete tracks that suit the viewer on their own can
    // corroborate other files in the same edition. A sidecar is local to its
    // own unit, so it neither makes a witness nor disqualifies one.
    corroborates: bool,
    can_infer: bool,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Blocked {
    pub tracks: bool,
    pub playback: bool,
}

pub(super) struct Viewer {
    caps: DeviceCaps,
    room: RoomPrefs,
    langs: preflight::TrackLanguages,
    required: (bool, bool),
    dialogue_optional: bool,
    title_tokens: HashSet<String>,
    duration_secs: u32,
    obs_mode: velvet_proto::radar::Mode,
    digital_released: bool,
}

/// Guardrail for metadata-only `Likely` graduation on single-unit inspected/owned
/// files: requires a recognized digital/disc release tag and rejects CAM/TS/TC/HC.
fn has_clean_digital_source(label: &str, path: &str) -> bool {
    let mut saw_digital = false;
    for raw in [label, path] {
        let lower_raw = raw.to_ascii_lowercase();
        if lower_raw.contains("web-dl")
            || lower_raw.contains("web-rip")
            || lower_raw.contains("blu-ray")
        {
            saw_digital = true;
        }
        for tok in lower_raw.split(|c: char| !c.is_ascii_alphanumeric()) {
            match tok {
                "cam" | "hdcam" | "camrip" | "hdcamrip" | "hqcam" | "ts" | "hdts" | "tsrip"
                | "telesync" | "tc" | "hdtc" | "telecine" | "scr" | "screener" | "dvdscr"
                | "hc" | "hardcoded" | "korsub" => return false,
                "webdl" | "webrip" | "bluray" | "bdrip" | "brrip" | "remux" | "bdremux"
                | "hdtv" | "dvdrip" => {
                    saw_digital = true;
                }
                _ => {}
            }
        }
    }
    saw_digital
}

/// Reject fake short clips and ultra-low-bitrate cam re-encodes before allowing
/// metadata-only `Likely` graduation.
fn passes_bitrate_floor(kind: MediaKind, bytes: u64, height: u16, duration_secs: u32) -> bool {
    if duration_secs > 0 {
        let bytes_per_sec = bytes / u64::from(duration_secs);
        if height >= 2160 {
            bytes_per_sec >= 900_000
        } else if height >= 1080 {
            bytes_per_sec >= 200_000
        } else if height >= 720 {
            bytes_per_sec >= 140_000
        } else {
            false
        }
    } else {
        match kind {
            MediaKind::Movie => bytes >= 500 * 1024 * 1024,
            MediaKind::Series | MediaKind::Anime => bytes >= 80 * 1024 * 1024,
        }
    }
}

impl Viewer {
    fn suits(&self, truth: &ContainerTruth, tracks: preflight::VerifiedLanguage) -> TrackFit {
        TrackFit::new(
            tracks,
            &self.langs,
            self.room.audio_mode,
            truth,
            self.required,
            self.dialogue_optional,
        )
    }

    pub(super) fn is_foreign_only(
        &self,
        kind: MediaKind,
        label: &str,
        filename: Option<&str>,
    ) -> bool {
        !label.is_empty()
            && crate::is_foreign_only_release(
                label,
                filename,
                kind,
                &self.langs.subtitle,
                self.langs.audio.as_deref(),
                self.langs.original.as_deref(),
                &self.title_tokens,
            )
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
    for (slot, key) in rows.iter_mut().zip(file.hint.keys(request)) {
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
    blocked: &mut Blocked,
) -> Option<[Fit<'a>; 3]> {
    let name = &file.hint.path;
    let hint = file.hints.as_deref();
    let mut signals = CandidateSignals {
        identity: IdentityTier::Exact,
        is_local: matches!(&file.hint.origin, Origin::Owned { id } if crate::local::file_id(id).is_some()),
        legacy_container: crate::is_legacy_release(&file.label, Some(name)),
        avi_container: crate::is_avi_release(&file.label, Some(name)),
        curation: match hint.and_then(|h| h.curation.as_deref()) {
            Some("best") => CurationTier::Best,
            Some("alt") => CurationTier::Alt,
            _ => CurationTier::None,
        },
        dialogue_optional: viewer.dialogue_optional,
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
        let mut suited = viewer.suits(&truth, tracks);
        corroborates = suited.fits && suited.complete && truth.audio_codec_mask != 0;
        if !tracks.has_target_sub
            && file
                .sidecars
                .iter()
                .any(|lang| normalize_lang_code(lang).as_deref() == Some(&viewer.langs.subtitle))
        {
            truth.has_target_sub = true;
            tracks.has_target_sub = true;
            suited = viewer.suits(&truth, tracks);
        }
        tracks_fit = suited.fits && truth.audio_codec_mask != 0;
        confirmed_tracks = suited.complete && tracks_fit;
        measured = crate::season::measured_picture(&truth);
        signals.lang_unfit = suited.conflicts;
        signals.dialogue_optional = suited.dialogue_optional;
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
            hinted_sub = viewer.suits(&truth, tracks).fits;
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
    let quality = Quality::from(Why(scored.why));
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
    // Rank and decode each measured row once. Only the confidence permitted
    // by each policy varies. No later play or other policy is evidence.
    let partial_tracks = measured
        && tracks_fit
        && fact.is_some_and(|f| f.evidence & preflight::EVIDENCE_TRACKS_COMPLETE == 0);
    let partial_picture_or_sub =
        codec.is_some() && quality.height != 0 && (confirmed_tracks || (measured && hinted_sub));
    // Guarded metadata-only `Likely` for single-unit Copy-mode files whose
    // identity is already proven (inspected TorBox/RD-account pack or owned
    // file without facts). Preserves Exact=Confirmed and Season corroboration.
    let implicit_sub_needed = !viewer.dialogue_optional
        && viewer.room.audio_mode == AudioMode::Original
        && viewer
            .langs
            .original
            .as_deref()
            .is_some_and(|orig| orig != viewer.langs.subtitle.as_str());
    let explicit_unverified_lang = viewer.required.1
        || implicit_sub_needed
        || (viewer.required.0 && viewer.langs.audio.as_deref() != viewer.langs.original.as_deref())
        || (request.kind == MediaKind::Anime
            && matches!(viewer.room.audio_mode, AudioMode::Sub | AudioMode::Dub));
    let unmeasured_plausible = !foreign && (fact.is_none() || (!confirmed_tracks && tracks_fit));
    let metadata_likely = fact.is_none()
        && viewer.obs_mode == velvet_proto::radar::Mode::Copy
        && viewer.digital_released
        && !foreign
        && !explicit_unverified_lang
        && codec.is_some()
        && quality.height >= 720
        && has_clean_digital_source(&file.label, name)
        && passes_bitrate_floor(
            request.kind,
            file.hint.bytes,
            quality.height,
            viewer.duration_secs,
        );
    Some(POLICIES.map(|policy| Fit {
        file,
        score: scored.key,
        quality,
        confidence: if confirmed_tracks && measured {
            Confidence::Confirmed
        } else if foreign || policy == SourceMatching::Exact {
            Confidence::Unknown
        } else if partial_tracks
            || metadata_likely
            || (policy == SourceMatching::Flexible && partial_picture_or_sub)
        {
            Confidence::Likely
        } else {
            Confidence::Unknown
        },
        unmeasured_plausible,
        codec,
        measured_picture: measured,
        corroborates: corroborates && measured,
        can_infer: can_infer && !foreign,
    }))
}

/// Rate one file under each key that may describe it. A veto from either
/// key, or two measured pictures which disagree, rejects the file.
fn rate<'a>(
    file: &'a File,
    request: &StreamResolveRequest,
    viewer: &Viewer,
    [direct, alternate]: [Option<&ReleaseFactsRow>; 2],
    outcome: OutcomeSignal,
    blocked: &mut Blocked,
) -> Option<[Fit<'a>; 3]> {
    let row = direct.or(alternate);
    let mut fit = score(file, request, viewer, row, outcome, blocked)?;
    if direct.is_some() && alternate.is_some() {
        let other = score(file, request, viewer, alternate, outcome, blocked)?;
        // A partial track scan is still hard evidence about a measured
        // picture. Neither file key can overrule a conflicting probe.
        let (a, b) = (&fit[0], &other[0]);
        if a.measured_picture
            && b.measured_picture
            && (a.codec != b.codec
                || a.quality.height != b.quality.height
                || (a.confidence == Confidence::Confirmed
                    && b.confidence == Confidence::Confirmed
                    && a.quality != b.quality))
        {
            blocked.playback = true;
            return None;
        }
        for (fit, other) in fit.iter_mut().zip(other) {
            if other.confidence > fit.confidence {
                *fit = other;
            } else {
                fit.can_infer &= other.can_infer;
            }
        }
    }
    Some(fit)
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
    let mut witnesses = HashMap::new();
    for row in rows
        .iter()
        .filter(|r| r.corroborates && !disputed.contains(&r.file.edition))
    {
        let picture = Some((row.quality, row.codec));
        let (agreed, units) = witnesses
            .entry(&row.file.edition)
            .or_insert_with(|| (picture, HashSet::new()));
        if *agreed != picture {
            *agreed = None;
        }
        units.insert(row.file.hint.unit);
    }
    for row in rows
        .iter_mut()
        .filter(|r| r.can_infer && r.codec.is_some() && r.quality.height > 0)
    {
        let Some((Some((quality, codec)), units)) = witnesses.get(&row.file.edition) else {
            continue;
        };
        if units.len() >= required + usize::from(units.contains(&row.file.hint.unit))
            && row.codec == *codec
            && row.quality.height == quality.height
            && row.quality.hdr == quality.hdr
            && row
                .quality
                .channels
                .is_none_or(|c| Some(c) == quality.channels)
        {
            row.quality = *quality;
            row.confidence = Confidence::Likely;
        }
    }
}

pub(super) async fn assess(
    state: &BrainState,
    obs: &Observation,
    request: &StreamResolveRequest,
    matching: SourceMatching,
    dialogue_optional: bool,
) -> Result<Evaluation> {
    let device = match request.device_id.as_deref().filter(|s| !s.is_empty()) {
        Some(id) => state.db.get_device(id).await?,
        None => None,
    };
    let Some(device) = device.filter(|d| d.device_class.is_tv()) else {
        let (active, hints, tags, actionable_found) = select::no_tv(obs);
        return Ok(Evaluation {
            policies: POLICIES.map(|_| active.clone()),
            active,
            hints,
            sources: Sources {
                active: tags,
                actionable_found,
                ..Default::default()
            },
        });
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
        required: (
            request.preferred_audio_lang.is_some(),
            !dialogue_optional && request.preferred_subtitle_lang.is_some(),
        ),
        dialogue_optional,
        title_tokens: crate::release_tokens(&request.title).collect(),
        duration_secs: duration.0,
        obs_mode: obs.mode,
        digital_released: obs.digital_released,
    };
    let keys: Vec<_> = obs
        .files
        .iter()
        .flat_map(|f| f.hint.keys(request))
        .collect();
    let facts = state.db.release_facts(&keys).await?;
    let outcomes = if device.model.trim().is_empty() {
        HashMap::new()
    } else {
        state.db.release_outcomes(&device.model, &keys).await?
    };
    let mut defects = HashMap::new();
    let mut disputed = HashSet::new();
    let mut rows = POLICIES.map(|_| Vec::with_capacity(obs.files.len()));
    let mut blocked = Blocked::default();
    // Files which a decoder veto or recovery on this TV could change:
    // every admitted file, since it counts or can witness an inference,
    // and every file rejected only by its decoder streak.
    let mut depends = Vec::new();
    for f in &obs.files {
        if let Some(work) = obs.work
            && (matches!(f.hint.origin, Origin::Torrent { .. })
                || crate::local::is_local_identity(&f.hint.hash))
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
            if defects[hash].contains(&(f.hint.path.clone(), f.hint.bytes))
                || (crate::local::is_local_identity(hash)
                    && defects[hash].iter().any(|(path, bytes)| {
                        *bytes == f.hint.bytes
                            && path.rsplit('/').next() == Some(f.hint.path.as_str())
                    }))
            {
                blocked.playback = true;
                disputed.insert(&f.edition);
                continue;
            }
        }
        let Some((probes, outcome)) = evidence(f, request, &facts, &outcomes) else {
            blocked.playback = true;
            disputed.insert(&f.edition);
            continue;
        };
        if let Some(fit) = rate(f, request, &viewer, probes, outcome, &mut blocked) {
            depends.push(&f.hint);
            for (rows, fit) in rows.iter_mut().zip(fit) {
                rows.push(fit);
            }
            continue;
        }
        disputed.insert(&f.edition);
        // A rejected file matters only when its decoder streak alone keeps
        // it out. Recovery could then add coverage or settle its edition.
        // Another veto, such as a wrong language, survives either report.
        let cleared = OutcomeSignal {
            decoder_fails: 0,
            ..outcome
        };
        let mut scratch = Blocked::default();
        if outcome.decoder_fails > 0
            && rate(f, request, &viewer, probes, cleared, &mut scratch).is_some()
        {
            depends.push(&f.hint);
        }
    }
    let mut hints = Vec::new();
    let selected = match matching {
        SourceMatching::Exact => 0,
        SourceMatching::Balanced => 1,
        SourceMatching::Flexible => 2,
    };
    let mut sources = Sources::default();
    let policies = std::array::from_fn(|i| {
        // Corroboration mutates its own rows. Inferences from Flexible must
        // never be mistaken for independent observations by Balanced.
        corroborate(&mut rows[i], POLICIES[i], &disputed);
        let (assessment, plan, tags, actionable_found) =
            select::choose(obs, &viewer, &rows[i], POLICIES[i], blocked, i == selected);
        if i == selected {
            hints = plan;
            sources.active = tags;
            sources.actionable_found = actionable_found;
        } else {
            sources.comparison.extend(tags);
        }
        assessment
    });
    if !device.model.trim().is_empty() {
        // A confirmed run stands on its own files. Inferences can depend
        // on other episodes and an incomplete result needs to hear about
        // recovery of a file it could not select. A file rejected for
        // another reason can't change either. Keep both possible file
        // keys: a play can add a uniquely sized probe after this assessment.
        let relevant = depends
            .into_iter()
            .flat_map(|hint| hint.decoder_tags(request, &device.model));
        if policies[selected].confidence == Confidence::Confirmed {
            sources.decoder = hints
                .iter()
                .flat_map(|hint| hint.decoder_tags(request, &device.model))
                .collect();
            // A stricter policy may still depend on another edition. Its
            // comparison can expire without withdrawing the active plan.
            if policies[0].confidence != Confidence::Confirmed {
                sources.comparison.extend(relevant);
            }
        } else {
            sources.decoder = relevant.collect();
        }
        sources.decoder.sort_unstable();
        sources.decoder.dedup();
    }
    sources.comparison.sort_unstable();
    sources.comparison.dedup();
    sources
        .comparison
        .retain(|tag| !sources.active.contains(tag) && sources.decoder.binary_search(tag).is_err());
    Ok(Evaluation {
        active: policies[selected].clone(),
        hints,
        policies,
        sources,
    })
}
