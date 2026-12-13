//! A provider's complete file list can still have *incomplete* episode
//! evidence. Never let two competing interpretations collapse into one hit.
use std::collections::{BTreeMap, HashSet};

use velvet_db::pins::MAX_FILE_BYTES;
use velvet_plugins::{CacheAnswer, TorrentInventory};
use velvet_proto::UnitKind;
use velvet_proto::pins::{PinFile, PinFileState, PinInventory, PinUnit};
use velvet_proto::season::InventoryStatus;

use super::scope::Target;
use crate::pins;

#[derive(Default, Debug)]
pub(super) struct Mapping {
    pub status: InventoryStatus,
    // Only aired, individually mapped files count towards a run or a new pin.
    pub files: BTreeMap<u16, PinFile>,
    // An existing pin can still identify the requested file when the
    // schedule is missing or it spans episodes. Never learn from this slot.
    outside_run: Option<PinFile>,
    // Episode keys are shared by unconfirmed files. Only a unique length
    // allows us to use an episode-keyed probe as supporting evidence.
    pub repeated_lengths: HashSet<u64>,
}

impl Mapping {
    pub fn from_inspect(target: &Target, inv: &TorrentInventory) -> Self {
        let mut result = Self::default();
        match inv.cache {
            CacheAnswer::Unavailable | CacheAnswer::Pending => {
                result.status = InventoryStatus::Unavailable;
                return result;
            }
            CacheAnswer::Unknown => return result,
            CacheAnswer::Ready => {}
        }
        // Ready-but-corrupt evidence conflicts with any previously saved
        // mapping. Do not treat it as an outage and silently use that copy.
        let invalid = || Self {
            status: InventoryStatus::Partial,
            ..Self::default()
        };
        let mut used = HashSet::new();
        let mut paths = HashSet::new();
        let mut provider_ids = HashSet::new();
        let mut lengths = HashSet::new();
        for f in &inv.files {
            // Reject a corrupt inventory as a whole, including aliasing an
            // index via a second path or a second copy of a provider id.
            if f.file_idx.is_some_and(|n| !used.insert(n))
                || f.provider_file_id.as_ref().is_some_and(|id| {
                    id.is_empty()
                        || id.len() > 256
                        || id.chars().any(char::is_control)
                        || !provider_ids.insert(id)
                })
            {
                return invalid();
            }
            if !lengths.insert(f.byte_length) {
                result.repeated_lengths.insert(f.byte_length);
            }
        }
        let mut local_key = u32::MAX;
        let mut ambiguous = HashSet::new();
        let mut requested = 0;
        let mut complete = inv.complete && !inv.files.is_empty();
        for f in &inv.files {
            let Some(path) = pins::normalize_path(&f.file_path) else {
                return invalid();
            };
            if !paths.insert(path.clone()) {
                return invalid();
            }
            if pins::is_noise(&path) {
                continue;
            }
            if !(1..=MAX_FILE_BYTES).contains(&f.byte_length) {
                return invalid();
            }
            let Some((raw, confidence)) = pins::episode_span(&path) else {
                complete = false;
                continue;
            };
            if raw.unit_kind == UnitKind::Special {
                continue;
            }
            if let (Some(s), Some(other)) = (target.season, raw.season_num)
                && s != other
            {
                continue;
            }
            let Some(span) = target.map_span(raw) else {
                complete = false;
                continue;
            };
            let covers_request = span.contains(target.unit());
            if covers_request {
                requested += 1;
            }
            let combined = span.unit_start != span.unit_end;
            if combined {
                // A combined file has no safe per-episode seek boundary.
                complete = false;
                ambiguous.extend(target.aired.iter().copied().filter(|&u| {
                    span.contains(PinUnit {
                        unit: u32::from(u),
                        ..target.unit()
                    })
                }));
            }
            let Ok(unit) = u16::try_from(span.unit_start) else {
                complete = false;
                continue;
            };
            let outside = combined || !target.aired.contains(&unit);
            if outside && !covers_request {
                continue;
            }
            let file_idx = f.file_idx.unwrap_or_else(|| {
                // A stable local key for this persisted inventory, never a
                // selector, fact key or claimed torrent-list position.
                while !used.insert(local_key) {
                    local_key -= 1;
                }
                local_key
            });
            let file = PinFile {
                file_idx,
                path_only: f.file_idx.is_none(),
                file_path: path,
                byte_length: f.byte_length,
                provider_file_id: f.provider_file_id.clone(),
                span: Some(span),
                confidence,
                state: PinFileState::Verified,
            };
            if outside {
                result.outside_run = Some(file);
            } else if result.files.insert(unit, file).is_some() {
                ambiguous.insert(unit);
                complete = false;
            }
        }
        for unit in ambiguous {
            result.files.remove(&unit);
        }
        if requested != 1 {
            result.outside_run = None;
        }
        result.status = if complete {
            InventoryStatus::Inspected
        } else {
            InventoryStatus::Partial
        };
        result
    }

    /// Existing pins can also carry manually validated mappings. These give
    /// useful historical coverage even when inspect is unsupported or down.
    pub fn from_saved(target: &Target, saved: &PinInventory, learned: bool) -> Self {
        let mut result = Self {
            status: InventoryStatus::Saved,
            ..Default::default()
        };
        let mut lengths = HashSet::new();
        for f in &saved.files {
            if !lengths.insert(f.byte_length) {
                result.repeated_lengths.insert(f.byte_length);
            }
            let Some(span) = f.span else { continue };
            if learned && !target.matches_learned_file(f) {
                continue;
            }
            if span.contains(target.unit())
                && (span.unit_start != span.unit_end || !target.aired.contains(&target.episode))
                && result.outside_run.replace(f.clone()).is_some()
            {
                return Self::default();
            }
            if span.unit_start != span.unit_end {
                continue;
            }
            if let Ok(unit) = u16::try_from(span.unit_start)
                && target.aired.contains(&unit)
                && span.contains(PinUnit {
                    unit: span.unit_start,
                    ..target.unit()
                })
                && result.files.insert(unit, f.clone()).is_some()
            {
                return Self::default();
            }
        }
        result
    }

    pub fn requested(&self, target: &Target) -> Option<&PinFile> {
        self.files
            .get(&target.episode)
            .or(self.outside_run.as_ref())
    }

    pub fn confirms(&self, target: &Target, saved: &PinFile, provider: &str) -> bool {
        self.requested(target)
            .is_some_and(|file| file.span == saved.span && same_file(file, saved, provider))
    }

    pub fn pack(&self) -> bool {
        self.status == InventoryStatus::Inspected && self.files.len() > 1
    }
}

// Older Premiumize components use the raw path as their ID. Only accept
// slash variants of the same independently verified full path.
pub(super) fn same_id(provider: Option<&str>, path: &str, a: &str, b: &str) -> bool {
    a == b
        || (provider == Some("premiumize")
            && a.trim_start_matches('/') == path
            && b.trim_start_matches('/') == path)
}

pub(super) fn same_file(a: &PinFile, b: &PinFile, provider: &str) -> bool {
    a.file_path == b.file_path
        && a.byte_length == b.byte_length
        && !matches!((a.torrent_index(), b.torrent_index()), (Some(i), Some(j)) if i != j)
        && !matches!((&a.provider_file_id, &b.provider_file_id), (Some(i), Some(j)) if !same_id(Some(provider), &a.file_path, i, j))
}

/// A scraper hint may rule a candidate out but can never prove a selection.
/// For a new observation leave the ordinary selector (including any index)
/// intact and check the actual served path and length after play. For a
/// binding, never replace an explicit index based on just a basename.
pub(super) fn candidate_agrees(
    name: Option<&str>,
    index: Option<u32>,
    file: &PinFile,
    binding: bool,
) -> bool {
    if matches!((index, file.torrent_index()), (Some(a), Some(b)) if a != b) {
        return false;
    }
    let needs_full_path = binding && index.is_some() && file.path_only;
    let Some(raw) = name else {
        return !needs_full_path;
    };
    let Some(path) = pins::normalize_path(raw) else {
        return false;
    };
    path == file.file_path
        || (!needs_full_path
            && !path.contains('/')
            && file.file_path.rsplit('/').next() == Some(path.as_str()))
}
