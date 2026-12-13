//! Choose a complete run as a whole. Greedily taking the best row for
//! each episode can miss a coherent release or a common quality tier.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use velvet_proto::{
    profiles::SourceMatching,
    radar::{Assessment, Confidence, Mode, State},
};

use super::{
    Hint, Observation,
    fit::{Blocked, Fit},
};

type Plan = (Assessment, Vec<Hint>, Vec<String>);

/// Record only the files which establish the count or win the plan. A
/// rejected pack sharing the same title cannot revoke a usable local copy.
fn sources<'a>(files: impl Iterator<Item = &'a Hint>) -> Vec<String> {
    let mut units = BTreeMap::new();
    for hint in files {
        let source = hint.supplier();
        units
            .entry(hint.unit)
            .and_modify(|existing| *existing = source.min(*existing))
            .or_insert(source);
    }
    units
        .into_values()
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|(provider, hash)| super::source_tag(provider, hash))
        .collect()
}

fn incomplete(obs: &Observation, found: usize, reason: &str, tags: Vec<String>) -> Plan {
    let total = obs.units.len();
    let summary = if obs.mode == Mode::Season && found > 0 && found < total {
        format!("{found} of {total} episodes found · {reason}")
    } else {
        reason.to_owned()
    };
    (
        Assessment {
            state: if found > 0 || obs.unknown {
                State::Found
            } else {
                State::Waiting
            },
            summary,
            confidence: Confidence::Unknown,
            found: found as u16,
            total: total as u16,
            checked_at: obs.checked_at,
        },
        Vec::new(),
        tags,
    )
}

pub(super) fn no_tv(obs: &Observation) -> Plan {
    let found = obs
        .files
        .iter()
        .map(|f| f.hint.unit)
        .collect::<HashSet<_>>()
        .len();
    incomplete(
        obs,
        found,
        "Choose a TV to check compatibility.",
        sources(obs.files.iter().map(|f| &f.hint)),
    )
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Run {
    Mixed,
    SameQuality,
    OneEdition,
}

pub(super) fn choose(
    obs: &Observation,
    rows: &[Fit<'_>],
    matching: SourceMatching,
    blocked: Blocked,
    include_hints: bool,
) -> Plan {
    let total = obs.units.len();
    let found = rows
        .iter()
        .map(|r| r.file.hint.unit)
        .collect::<HashSet<_>>()
        .len();
    let eligible = || rows.iter().filter(|r| r.confidence != Confidence::Unknown);
    let mut coverage = HashMap::<_, HashSet<_>>::new();
    for row in eligible() {
        coverage
            .entry((&row.file.edition, row.quality))
            .or_default()
            .insert(row.file.hint.unit);
    }
    // Deterministic tie breaks, including when two providers offer the
    // same edition with the same Goose score.
    let mut runs = BTreeMap::<_, BTreeMap<u16, &Fit<'_>>>::new();
    for row in eligible() {
        let q = Some(row.quality);
        let edition = Some(&row.file.edition);
        let mut insert = |key| {
            let rank = |r: &Fit<'_>| {
                (
                    r.confidence,
                    coverage[&(&r.file.edition, r.quality)].len(),
                    r.score,
                )
            };
            let entry = runs
                .entry(key)
                .or_default()
                .entry(row.file.hint.unit)
                .or_insert(row);
            if rank(row) > rank(entry) {
                *entry = row;
            }
        };
        insert((edition, q));
        if matching != SourceMatching::Exact {
            insert((None, q));
        }
        if matching == SourceMatching::Flexible {
            insert((None, None));
        }
    }
    let best = runs
        .into_iter()
        .filter(|(_, run)| run.len() == total)
        .map(|((edition, quality), run)| {
            let kind = if edition.is_some() {
                Run::OneEdition
            } else if quality.is_some() {
                Run::SameQuality
            } else {
                Run::Mixed
            };
            let confidence = run.values().map(|r| r.confidence).min().unwrap_or_default();
            let score: u128 = run.values().map(|r| u128::from(r.score)).sum();
            // An inferred file must not displace a fully measured match or
            // turn an existing Newly Ready arrival back into Likely. Prefer a
            // single edition among equally well-supported complete plans.
            ((confidence, kind, score), run)
        })
        .max_by_key(|(rank, _)| *rank);
    let Some(((confidence, kind, _), run)) = best else {
        let reason = if found < total && blocked.tracks {
            "Waiting for the requested audio or subtitles."
        } else if found < total && blocked.playback {
            "Waiting for a playable copy for this TV."
        } else if found < total && obs.unknown {
            "Checking availability and file details."
        } else if found < total {
            if obs.mode == Mode::Season {
                "Waiting for the complete season."
            } else {
                "Waiting for an available copy."
            }
        } else if eligible()
            .map(|r| r.file.hint.unit)
            .collect::<HashSet<_>>()
            .len()
            < total
        {
            "Checking picture, audio and subtitles."
        } else if matching == SourceMatching::Exact {
            "Waiting for one consistent release."
        } else {
            "Waiting for matching quality across episodes."
        };
        return incomplete(
            obs,
            found,
            reason,
            sources(rows.iter().map(|r| &r.file.hint)),
        );
    };
    let first = run.first_key_value().unwrap().1;
    let picture = format!("{}p", first.quality.height);
    let subject = if obs.mode == Mode::Copy {
        format!("{picture} copy")
    } else {
        match kind {
            Run::OneEdition => format!("All {total} episodes · One {picture} release"),
            Run::SameQuality => format!("All {total} episodes · Matching {picture} releases"),
            Run::Mixed => format!("All {total} episodes · Quality varies"),
        }
    };
    let summary = if confidence == Confidence::Confirmed {
        format!("{subject} · Confirmed for this TV.")
    } else {
        format!("{subject} · Likely compatible. Some details are inferred.")
    };
    let hints = if include_hints {
        run.values()
            .map(|r| Hint {
                quality: Some(r.quality),
                ..r.file.hint.clone()
            })
            .collect()
    } else {
        Vec::new()
    };
    (
        Assessment {
            state: State::Ready,
            summary,
            confidence,
            found: total as u16,
            total: total as u16,
            checked_at: obs.checked_at,
        },
        hints,
        sources(run.values().map(|r| &r.file.hint)),
    )
}
