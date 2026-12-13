//! Assess the inventory on this screen with the same track reducer and
//! feasibility kernel as ordinary playback. A network failure is not a veto.
use std::collections::{HashMap, HashSet};

use velvet_db::{ReleaseFactsRow, ReleaseOutcomeRow};
use velvet_proto::pins::{PinFile, PinFileState};
use velvet_proto::season::{InventoryStatus, SeasonSource};
use velvet_ranker::{
    CandidateSignals, OutcomeSignal, VETO_NO_TARGET_SUB_OR_AUDIO, VETO_OUTCOME_FAILED, Why,
};

use super::{Context, Quality, inventory::Pack, mapping::Mapping, scope::Target};
use crate::{BrainState, preflight};

/// Inventories use hexadecimal BTIHs. Historical probes keep the scraper's
/// spelling, including lowercase base32. Fetch both spellings in one batch,
/// resolving duplicates by the same timestamp as the database upsert.
pub(super) async fn file_facts(
    state: &BrainState,
    keys: &[(String, i64)],
) -> anyhow::Result<HashMap<(String, i64), ReleaseFactsRow>> {
    let mut aliases = HashMap::new();
    let mut expanded = Vec::new();
    for (hash, index) in keys {
        if hash.len() != 40 {
            continue;
        }
        let alias = aliases.entry(hash.as_str()).or_insert_with(|| {
            let mut bytes = [0; 20];
            hex::decode_to_slice(hash, &mut bytes).ok()?;
            Some(
                data_encoding::BASE32_NOPAD
                    .encode(&bytes)
                    .to_ascii_lowercase(),
            )
        });
        if let Some(alias) = alias {
            expanded.push((alias.clone(), *index));
        }
    }
    if expanded.is_empty() {
        return state.db.release_facts(keys).await;
    }
    expanded.extend_from_slice(keys);
    let mut facts = state.db.release_facts(&expanded).await?;
    for key in keys {
        let Some(Some(alias)) = aliases.get(key.0.as_str()) else {
            continue;
        };
        if let Some(row) = facts.remove(&(alias.clone(), key.1))
            && facts
                .get(key)
                .is_none_or(|prev| row.probed_at > prev.probed_at)
        {
            facts.insert(key.clone(), row);
        }
    }
    Ok(facts)
}

#[derive(Default, Debug)]
struct Fit {
    veto: u32,
    quality: Option<Quality>,
    reported: bool,
}

fn fit(
    ctx: &Context,
    file: &PinFile,
    facts: Option<&ReleaseFactsRow>,
    outcome: Option<&ReleaseOutcomeRow>,
) -> Fit {
    let mut signals = CandidateSignals {
        outcome: outcome.map_or_else(OutcomeSignal::default, |o| OutcomeSignal {
            plays_ok: o.plays_ok.try_into().unwrap_or(0),
            decoder_fails: o.decoder_fails.try_into().unwrap_or(0),
            heavy_drops: o.avg_drops_pmin.is_some_and(|n| n > 30.),
        }),
        // Only measured file bitrate can veto future units. Do not use
        // this episode's runtime as a proxy for another episode's length.
        size_trusted: false,
        ..Default::default()
    };
    let mut likely = false;
    if let Some(row) = facts {
        let (mut truth, tracks) =
            preflight::truth_and_language_from_facts(row, &ctx.langs, ctx.kind, true);
        let suitable = tracks.satisfies(&ctx.langs, ctx.room.audio_mode, &truth, ctx.required);
        signals.lang_unfit = tracks.conflicts(
            &ctx.langs,
            ctx.room.audio_mode,
            truth.has_target_audio,
            ctx.required,
            true,
        );
        likely = suitable
            && tracks.complete
            && truth.audio_codec_mask != 0
            && super::measured_picture(&truth);
        if truth.verified_duration_secs != 0 {
            truth.verified_size_bytes = file.byte_length;
        }
        signals.truth = Some(truth);
    }
    let scored = velvet_ranker::score_release_v2(
        "",
        facts.map(|_| file.file_path.as_str()),
        file.byte_length,
        0,
        true,
        &ctx.caps,
        &ctx.room,
        &signals,
    );
    let mut veto = scored.veto;
    if signals.lang_unfit {
        veto |= VETO_NO_TARGET_SUB_OR_AUDIO;
    }
    Fit {
        veto,
        quality: (likely && veto == 0).then(|| Quality::from(Why(scored.why))),
        reported: signals.outcome.plays_ok > 0,
    }
}

#[derive(Debug, Default)]
pub(super) struct Report {
    pub row: SeasonSource,
    pub veto: u32,
    // Private evidence, never reconstructed from the picker's coverage counts.
    pub consistent: bool,
}

pub(super) async fn assess(
    state: &BrainState,
    target: &Target,
    ctx: &Context,
    pack: &Pack,
    mapping: &Mapping,
    bound: bool,
) -> anyhow::Result<Report> {
    let keys = |unit: u16, file: &PinFile| {
        let episode =
            preflight::file_key(ctx.kind, None, Some(target.season.unwrap_or(1)), Some(unit));
        [file.torrent_index().map(i64::from), Some(episode)]
            .into_iter()
            .flatten()
            .map(|k| (pack.hash.clone(), k))
    };
    // Check the same defects, tracks and device evidence on an explicitly
    // bound file outside the aired run. It must not increase any play counts.
    let extra = mapping
        .requested(target)
        .filter(|_| bound && !mapping.files.contains_key(&target.episode));
    let all: Vec<_> = mapping
        .files
        .iter()
        .chain(extra.map(|file| (&target.episode, file)))
        .flat_map(|(&unit, file)| keys(unit, file))
        .collect();
    let defects = if let Some(id) = target.work
        && !all.is_empty()
    {
        state
            .db
            .print_defects(id, &pack.hash, super::inventory::MAX_FILES)
            .await?
    } else {
        HashSet::new()
    };
    let facts = file_facts(state, &all).await?;
    let outcomes = if ctx.model.is_empty() {
        Default::default()
    } else {
        state.db.release_outcomes(&ctx.model, &all).await?
    };
    let mut report = Report {
        consistent: mapping.status == InventoryStatus::Inspected
            && !target.uncertain
            && target.future == 0
            && target.aired.contains(&target.episode)
            && target
                .aired
                .iter()
                .copied()
                .eq(1..=target.aired.len() as u16),
        ..Default::default()
    };
    let mut quality = None;
    let row = &mut report.row;
    row.inventory = mapping.status;
    let aired = target
        .aired
        .iter()
        .map(|&unit| (unit, mapping.files.get(&unit)));
    for (unit, file) in aired.chain(extra.map(|file| (target.episode, Some(file)))) {
        let Some(file) = file else {
            report.consistent = false;
            if mapping.status == InventoryStatus::Inspected {
                row.gaps.push(unit);
            } else {
                row.unknown.push(unit);
            }
            continue;
        };
        let counted = unit != target.episode || extra.is_none();
        row.files += u16::from(counted);
        if let Some(index) = file.torrent_index()
            && let Some(direct) = facts.get(&(pack.hash.clone(), i64::from(index)))
            && direct
                .size_bytes
                .is_some_and(|n| u64::try_from(n).ok() != Some(file.byte_length))
        {
            // A matching synthetic episode key cannot repair an indexed
            // probe that identifies different bytes.
            report.consistent = false;
        }
        let mut matching = keys(unit, file).filter_map(|key| {
            let f = facts.get(&key)?;
            let length = f.size_bytes.and_then(|n| u64::try_from(n).ok());
            if preflight::is_episode_key(key.1) {
                if mapping.status != InventoryStatus::Inspected
                    || length != Some(file.byte_length)
                    || mapping.repeated_lengths.contains(&file.byte_length)
                {
                    return None;
                }
            } else if length.is_some_and(|n| n != file.byte_length) {
                return None;
            }
            Some(f)
        });
        let fact = matching.next();
        let outcome = keys(unit, file).find_map(|key| {
            if preflight::is_episode_key(key.1) && fact.is_none_or(|f| f.file_idx != key.1) {
                return None;
            }
            outcomes.get(&key)
        });
        let mut fit = fit(ctx, file, fact, outcome);
        if file.state != PinFileState::Verified
            || defects.contains(&(file.file_path.clone(), file.byte_length))
        {
            fit.veto |= VETO_OUTCOME_FAILED;
        }
        // Exact requires an identifiable, measured file for every unit.
        // A second, uniquely attributed probe must not contradict the first.
        if report.consistent {
            report.consistent = fit.veto == 0
                && fit.quality.is_some_and(|q| {
                    q.height != 0 && quality.replace(q).is_none_or(|prev| prev == q)
                })
                && ctx.matches_title(&file.file_path)
                && !crate::is_legacy_release("", Some(&file.file_path))
                && matching.all(|other| {
                    let also = self::fit(
                        ctx,
                        file,
                        Some(other),
                        outcomes.get(&(pack.hash.clone(), other.file_idx)),
                    );
                    also.veto == 0
                        && also.quality == fit.quality
                        && fact.is_some_and(|f| f.vcodec == other.vcodec)
                });
        }
        if counted && fit.reported {
            row.played += 1;
        }
        if fit.veto != 0 {
            row.blocked.push(unit);
            if fit.veto & VETO_NO_TARGET_SUB_OR_AUDIO != 0 {
                row.missing_tracks.push(unit);
            }
            if unit == target.episode {
                report.veto = fit.veto;
            }
        } else if counted {
            if fit.quality.is_some() {
                row.likely += 1;
            }
            if unit.checked_sub(target.episode) == Some(row.run) {
                row.run += 1;
            }
        }
    }
    Ok(report)
}

pub(super) fn describe(target: &Target, row: &SeasonSource) -> String {
    match row.inventory {
        InventoryStatus::Unavailable => return "Print unavailable".into(),
        InventoryStatus::Unknown => return "Season files unknown".into(),
        _ => {}
    }
    if row.remembered && !target.aired.contains(&target.episode) {
        return format!("Remembered · E{} · Air date unconfirmed", target.episode);
    }
    if target.aired.is_empty() {
        return if target.future > 0 && !target.uncertain {
            "No aired episodes yet"
        } else {
            "Airing dates unknown"
        }
        .into();
    }
    let mut parts = Vec::new();
    if row.remembered {
        parts.push("Remembered".into());
    }
    if row.inventory == InventoryStatus::Saved {
        parts.push("Saved files".into());
    }
    if row.run > 1 {
        parts.push(format!(
            "E{}–E{}",
            target.episode,
            target.episode + (row.run - 1)
        ));
    } else if row.run == 1 {
        parts.push(format!("E{}", target.episode));
    }
    // With a missing denominator even "1/1" reads as a promise. A
    // partial list or an uncertain schedule only supports a lower bound.
    if target.uncertain || row.inventory == InventoryStatus::Partial || target.aired.len() < 2 {
        let noun = if row.files == 1 { "file" } else { "files" };
        parts.push(format!("{} known aired {noun}", row.files));
    } else {
        parts.push(format!("{}/{} aired files", row.files, target.aired.len()));
    }
    let next = |episodes: &[u16]| episodes.iter().copied().find(|e| *e >= target.episode);
    let boundary = target.episode.saturating_add(row.run);
    if row.missing_tracks.contains(&boundary) {
        parts.push(format!("E{boundary} missing tracks"));
    } else if row.blocked.contains(&boundary) {
        parts.push(format!("E{boundary} blocked"));
    } else if let Some(gap) = next(&row.gaps).or_else(|| row.gaps.first().copied()) {
        parts.push(format!("E{gap} missing"));
    } else if let Some(unknown) = next(&row.unknown) {
        parts.push(format!("E{unknown} unknown"));
    } else if target.uncertain || row.inventory == InventoryStatus::Partial {
        parts.push("Partial data".into());
    } else if target.future > 0 {
        parts.push(format!("{} unaired", target.future));
    }
    if row.files > row.likely + row.blocked.len() as u16 {
        parts.push("Tracks unverified".into());
    } else if row.likely > 0 {
        parts.push(format!("{} likely to play", row.likely));
    }
    parts.join(" · ")
}
