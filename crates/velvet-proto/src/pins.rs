//! Print inventory, work-unit coordinates and exact playback selection.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{UnitKind, WatchCut};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinScope {
    #[default]
    Work,
    Franchise,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurationTier {
    #[default]
    None,
    Alt,
    Best,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumberingScheme {
    #[default]
    SeasonEp,
    CourRelative,
    Absolute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinFileState {
    Verified,
    Quarantined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileDefect {
    WrongContent,
    InventoryMismatch,
    CorruptContainer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinRevision {
    pub pin_id: i64,
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinSpec {
    #[serde(default)]
    pub cut: WatchCut,
    #[serde(default)]
    pub scope: PinScope,
    pub info_hash: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
    #[serde(default)]
    pub curation_tier: CurationTier,
    #[serde(default)]
    pub numbering_scheme: NumberingScheme,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintPin {
    #[serde(flatten)]
    pub revision: PinRevision,
    pub work_id: i64,
    #[serde(flatten)]
    pub spec: PinSpec,
    pub pinned_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitSpan {
    pub unit_kind: UnitKind,
    #[serde(default)]
    pub season_num: Option<u16>,
    pub unit_start: u32,
    pub unit_end: u32,
}

impl UnitSpan {
    pub fn contains(self, unit: PinUnit) -> bool {
        self.unit_kind == unit.unit_kind
            && self.season_num == unit.season_num
            && (self.unit_start..=self.unit_end).contains(&unit.unit)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinUnit {
    pub unit_kind: UnitKind,
    #[serde(default)]
    pub season_num: Option<u16>,
    pub unit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryFile {
    pub file_idx: u32,
    pub file_path: String,
    pub byte_length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<UnitSpan>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinFile {
    /// Inventory key. With path_only it is local to this pin and must never
    /// be passed as a torrent index, e.g. to a provider or the facts ledger.
    pub file_idx: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub path_only: bool,
    pub file_path: String,
    pub byte_length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<UnitSpan>,
    pub confidence: f64,
    pub state: PinFileState,
}

impl PinFile {
    pub fn torrent_index(&self) -> Option<u32> {
        (!self.path_only).then_some(self.file_idx)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinInventory {
    pub pin: PrintPin,
    pub files: Vec<PinFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinHit {
    pub pin: PrintPin,
    pub file: PinFile,
    pub unit: PinUnit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub info_hash: String,
    pub file_path: String,
    pub byte_length: u64,
}

impl PinHit {
    pub fn identity(&self) -> FileIdentity {
        FileIdentity {
            info_hash: self.pin.spec.info_hash.clone(),
            file_path: self.file.file_path.clone(),
            byte_length: self.file.byte_length,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinSelection {
    #[serde(flatten)]
    pub revision: PinRevision,
    pub file_idx: u32,
    #[serde(flatten)]
    pub identity: FileIdentity,
}

impl PinHit {
    pub fn selection(&self) -> PinSelection {
        PinSelection {
            revision: self.pin.revision,
            file_idx: self.file.file_idx,
            identity: self.identity(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPinUrl {
    pub direct_url: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinResolveResponse {
    /// One-use Brain handle for an opt-in credits-window play confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    pub pin_hit: PinHit,
    pub resolved_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<ResolvedPinUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_url: Option<ResolvedPinUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinUpsertRequest {
    #[serde(flatten)]
    pub spec: PinSpec,
    #[serde(default)]
    pub expected: Option<PinRevision>,
    #[serde(default)]
    pub season_num: Option<u16>,
    pub files: Vec<InventoryFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinUpsertResponse {
    #[serde(flatten)]
    pub inventory: PinInventory,
    pub ignored_file_indices: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinLookupRequest {
    #[serde(default)]
    pub cut: WatchCut,
    #[serde(flatten)]
    pub unit: PinUnit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinNextRequest {
    #[serde(default)]
    pub cut: WatchCut,
    #[serde(flatten)]
    pub from: PinNextFrom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum PinNextFrom {
    Unit { current: PinUnit },
    Binding { pin_playback_id: String },
    Target { target: PinUnit },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinClearRequest {
    #[serde(default)]
    pub cut: WatchCut,
    pub expected: PinRevision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinQuarantineRequest {
    pub reason: FileDefect,
    #[serde(flatten)]
    pub report: PinQuarantineReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum PinQuarantineReport {
    Binding {
        pin_playback_id: String,
    },
    Active {
        #[serde(default)]
        cut: WatchCut,
        expected: PinRevision,
        file_idx: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum PinResolveRequest {
    CreditsWindow {
        #[serde(default)]
        cut: WatchCut,
        target: PinUnit,
    },
    Start {
        #[serde(default)]
        cut: WatchCut,
        target: PinUnit,
        expected: PinRevision,
        pin_playback_id: String,
        #[serde(default)]
        confirm_pre_resolved: Option<PinSelection>,
    },
    Resume {
        pin_playback_id: String,
    },
}
