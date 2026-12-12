//! Assess the inventory on this screen with the same track reducer and
//! feasibility kernel as ordinary playback. A network failure is not a veto.
use std::collections::HashSet;

use velvet_db::{ReleaseFactsRow, ReleaseOutcomeRow};
use velvet_proto::pins::{PinFile, PinFileState};
use velvet_proto::season::{InventoryStatus, SeasonSource};
use velvet_ranker::{
    AudioMode, CandidateSignals, OutcomeSignal, VETO_NO_TARGET_SUB_OR_AUDIO, VETO_OUTCOME_FAILED,
};

use super::{Context, inventory::Pack, mapping::Mapping, scope::Target};
use crate::{BrainState, preflight};

#[derive(Default, Debug)]
struct Fit {
    veto: u32,
    likely: bool,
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
        let (truth, tracks) =
            preflight::truth_and_language_from_facts(row, &ctx.langs, ctx.kind, true);
        let original = ctx.langs.original.is_some();
        let needs_sub = ctx
            .langs
            .original
            .as_deref()
            .is_some_and(|s| s != ctx.langs.subtitle);
        let suitable = match ctx.room.audio_mode {
            AudioMode::Dub => truth.has_target_audio,
            AudioMode::Sub => tracks.has_target_sub && (!original || tracks.has_original_audio),
            AudioMode::DualPreferred => {
                truth.has_target_audio || (tracks.has_original_audio && tracks.has_target_sub)
            }
            AudioMode::Original if ctx.langs.audio.is_some() => tracks.has_preferred_audio,
            AudioMode::Original if original => {
                tracks.has_original_audio && (!needs_sub || tracks.has_target_sub)
            }
            AudioMode::Original => tracks.has_understood_audio || tracks.has_target_sub,
        };
        signals.lang_unfit = tracks.complete && !suitable;
        likely = suitable && tracks.complete && truth.vcodec.is_some() && truth.height > 0;
        signals.truth = Some(truth);
    }
    let mut veto = velvet_ranker::score_release_v2(
        "",
        None,
        file.byte_length,
        0,
        true,
        &ctx.caps,
        &ctx.room,
        &signals,
    )
    .veto;
    if signals.lang_unfit {
        veto |= VETO_NO_TARGET_SUB_OR_AUDIO;
    }
    Fit {
        veto,
        likely: likely && veto == 0,
        reported: signals.outcome.plays_ok > 0,
    }
}

#[derive(Debug, Default)]
pub(super) struct Report {
    pub row: SeasonSource,
    pub veto: u32,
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
    let facts = state.db.release_facts(&all).await?;
    let outcomes = if ctx.model.is_empty() {
        Default::default()
    } else {
        state.db.release_outcomes(&ctx.model, &all).await?
    };
    let mut report = Report::default();
    let row = &mut report.row;
    row.inventory = mapping.status;
    let aired = target
        .aired
        .iter()
        .map(|&unit| (unit, mapping.files.get(&unit)));
    for (unit, file) in aired.chain(extra.map(|file| (target.episode, Some(file)))) {
        let Some(file) = file else {
            if mapping.status == InventoryStatus::Inspected {
                row.gaps.push(unit);
            } else {
                row.unknown.push(unit);
            }
            continue;
        };
        let counted = unit != target.episode || extra.is_none();
        row.files += u16::from(counted);
        let fact = keys(unit, file).find_map(|key| {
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
            if fit.likely {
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
