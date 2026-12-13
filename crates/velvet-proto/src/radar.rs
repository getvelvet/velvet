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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub request: Request,
    /// Opaque identifier for this opt-in. Echo it when dismissing an arrival.
    pub revision: String,
    #[serde(flatten)]
    pub assessment: Assessment,
    pub newly_ready: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Radar {
    pub items: Vec<Entry>,
}
