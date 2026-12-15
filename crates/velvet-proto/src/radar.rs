//! Public, redacted descriptions only. File identifiers and provider data
//! remain in Brain and never travel with Saved or a Home card.
use crate::MediaKind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Copy,
    Season,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Waiting,
    Found,
    Ready,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    #[default]
    Unknown,
    Likely,
    Confirmed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub media_id: String,
    pub kind: MediaKind,
    pub title: String,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u16>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Assessment {
    pub state: State,
    pub summary: String,
    pub confidence: Confidence,
    pub found: u16,
    pub total: u16,
    /// Last successful observation (Unix seconds), not a playback guarantee.
    pub checked_at: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    /// Highest automatic verification tier this household's sources support:
    /// `"confirm"`, `"detect"`, or `"remind"`.
    pub tier: String,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub request: Request,
    /// Opaque identifier for this opt-in. Echo it when dismissing an arrival.
    pub revision: String,
    #[serde(flatten)]
    pub assessment: Assessment,
    pub newly_ready: bool,
    /// Actionable "Source found" or "Out now" arrival not yet acknowledged at
    /// the found milestone. Always false when `newly_ready` is true.
    #[serde(default)]
    pub newly_found: bool,
    /// Durable flag: true once this monitor has ever reached an arrival (`Ready`
    /// or actionable `Found`). Keeps titles from bouncing back out of Saved on
    /// transient staleness, disconnected TVs, or preference changes.
    #[serde(default)]
    pub arrived: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Radar {
    pub items: Vec<Entry>,
    /// Optional mutation outcome (e.g. `"already_available"` when Copy-mode
    /// enrollment short-circuits and saves without monitoring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Household-wide Release Radar capability summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
}
