//! Structural playback markers and the legacy skip projection.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    Recap,
    Intro,
    Credits,
    PostCredits,
    Preview,
    Scene,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentSource {
    Chapter,
    #[serde(rename = "intro_db")]
    IntroDb,
    #[serde(rename = "ani_skip")]
    AniSkip,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipSegment {
    pub kind: SegmentKind,
    pub source: SegmentSource,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterMarker {
    pub index: u32,
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SegmentKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineMarker {
    #[serde(flatten)]
    pub interval: SkipSegment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub display_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMarker {
    pub kind: SegmentKind,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineInput {
    #[serde(default)]
    pub chapters: Vec<ChapterMarker>,
    #[serde(default)]
    pub user_markers: Vec<UserMarker>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeSegmentsResponse {
    pub segments: Vec<SkipSegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outro_start_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<ChapterMarker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline: Vec<TimelineMarker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected_sources: Vec<SegmentSource>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suppress_up_next: bool,
}
