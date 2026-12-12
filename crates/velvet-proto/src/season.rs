//! Optional, redacted season evidence. No provider links, titles or file paths.

use crate::pins::PinRevision;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonPlan {
    pub work_id: Option<i64>,
    /// Null for a work-relative anime cour.
    pub season: Option<u16>,
    pub episode: u16,
    /// Known aired episodes in the entire season and from this episode (inclusive).
    /// Neither is a planned episode count.
    pub aired: Option<u16>,
    pub remaining: Option<u16>,
    pub future: u16,
    pub schedule_unknown: bool,
    pub remembered: Option<PinRevision>,
    pub forgotten: bool,
    pub sources: Vec<SeasonSource>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryStatus {
    #[default]
    Unknown,
    Unavailable,
    Partial,
    Inspected,
    Saved,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonSource {
    /// Position in this response's candidates. No persistent stream identifier.
    pub index: usize,
    pub inventory: InventoryStatus,
    /// Unambiguously mapped files among all known aired units.
    pub files: u16,
    /// Consecutive aired files, starting here, stopping before any known veto.
    /// A run can include files with unverified tracks.
    pub run: u16,
    /// Of files, how many have compatible byte and track evidence for this screen.
    pub likely: u16,
    /// Files with a successful outcome for this device model.
    pub played: u16,
    pub gaps: Vec<u16>,
    pub unknown: Vec<u16>,
    pub blocked: Vec<u16>,
    pub missing_tracks: Vec<u16>,
    pub remembered: bool,
    /// Short text for a ten-foot picker. The counts above are authoritative.
    pub line: String,
    /// Short-lived server reference for this particular source and room.
    /// Omitted from diagnostics and never a URL or a playback binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    /// Opaque manual-choice identity across the phone and TV's separate
    /// resolves. It never authorizes a play or replaces the supplier id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick_id: Option<String>,
}
