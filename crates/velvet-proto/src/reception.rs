//! Reception wire contract: multi-source score ledger (MDBList) and
//! two-tier community reviews (Trakt, TMDb, AniList).
//!
//! MIT-licensed so companion remotes, clients, and Phase 2 Circle Taste
//! producers can implement the wire format cleanly.

use serde::{Deserialize, Serialize};

/// Household opt-in flag for community reviews (`GET|POST /api/v1/reception/settings`
/// and the `reception_prefs` WebSocket event).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceptionPrefs {
    pub reviews_enabled: bool,
    /// Monotonic revision bumped on every change (0 until first set).
    #[serde(default)]
    pub rev: u64,
}

/// `POST /api/v1/reception/settings` request body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceptionPrefsPatch {
    pub reviews_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreTier {
    Critics,
    Audience,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreScale {
    Percent,
    OutOf10,
    OutOf100,
    OutOf5,
    OutOf4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreSource {
    RtCritics,
    Metacritic,
    Ebert,
    Imdb,
    RtAudience,
    Letterboxd,
    Trakt,
    Mal,
}

impl ScoreSource {
    pub const fn tier(self) -> ScoreTier {
        match self {
            Self::RtCritics | Self::Metacritic | Self::Ebert => ScoreTier::Critics,
            Self::Imdb | Self::RtAudience | Self::Letterboxd | Self::Trakt | Self::Mal => {
                ScoreTier::Audience
            }
        }
    }

    pub const fn scale(self) -> ScoreScale {
        match self {
            Self::RtCritics | Self::RtAudience | Self::Trakt => ScoreScale::Percent,
            Self::Metacritic => ScoreScale::OutOf100,
            Self::Ebert => ScoreScale::OutOf4,
            Self::Imdb | Self::Mal => ScoreScale::OutOf10,
            Self::Letterboxd => ScoreScale::OutOf5,
        }
    }

    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::RtCritics => 0,
            Self::Metacritic => 1,
            Self::Ebert => 2,
            Self::Imdb => 3,
            Self::RtAudience => 4,
            Self::Letterboxd => 5,
            Self::Trakt => 6,
            Self::Mal => 7,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReceptionScore {
    pub source: ScoreSource,
    pub tier: ScoreTier,
    pub value: f32,
    pub scale: ScoreScale,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub votes: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub thin: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReceptionScoresBlock {
    pub items: Vec<ReceptionScore>,
    pub observed_at: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewTier {
    QuickTake,
    FullReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSource {
    Trakt,
    Tmdb,
    Anilist,
}

/// Structured text segment for inline spoiler spans (e.g. AniList `~!…!~`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewSegment {
    Text { text: String },
    Spoiler { text: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReceptionReview {
    pub id: String,
    pub tier: ReviewTier,
    pub source: ReviewSource,
    pub author: String,
    /// Full body text. Clients must NOT insert `body` into the DOM or
    /// accessibility tree while `spoiler` is `true` until explicitly revealed.
    pub body: String,
    /// Populated when a review contains inline spoiler spans (`~!…!~`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<ReviewSegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating_scale: Option<ScoreScale>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub likes: Option<u64>,
    /// True when the entire review is flagged as containing spoilers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spoiler: bool,
    /// False for sources that do not provide upstream spoiler flags (e.g. TMDb).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub spoiler_checked: bool,
    pub word_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Optional link from an AniList summary Quick Take to its full review body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_full_id: Option<String>,
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReceptionReviewsBlock {
    pub quick_takes: Vec<ReceptionReview>,
    pub full_reviews: Vec<ReceptionReview>,
    pub sources: Vec<ReviewSource>,
    pub observed_at: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial_error: bool,
}

/// `GET /api/v1/media/{id}/reception` response payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaReceptionResponse {
    pub media_id: String,
    pub scores_configured: bool,
    pub reviews_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scores: Option<ReceptionScoresBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<ReceptionReviewsBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scores_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reception_wire_types_round_trip() {
        let resp = MediaReceptionResponse {
            media_id: "movie:693134".into(),
            scores_configured: true,
            reviews_enabled: true,
            scores: Some(ReceptionScoresBlock {
                items: vec![
                    ReceptionScore {
                        source: ScoreSource::RtCritics,
                        tier: ScoreTier::Critics,
                        value: 92.0,
                        scale: ScoreScale::Percent,
                        votes: Some(458),
                        thin: false,
                    },
                    ReceptionScore {
                        source: ScoreSource::Letterboxd,
                        tier: ScoreTier::Audience,
                        value: 4.4,
                        scale: ScoreScale::OutOf5,
                        votes: Some(2_100_000),
                        thin: false,
                    },
                ],
                observed_at: "2026-12-20T12:00:00Z".into(),
                stale: false,
            }),
            reviews: Some(ReceptionReviewsBlock {
                quick_takes: vec![ReceptionReview {
                    id: "trakt:1".into(),
                    tier: ReviewTier::QuickTake,
                    source: ReviewSource::Trakt,
                    author: "sandwalker".into(),
                    body: "Great sound.".into(),
                    segments: vec![],
                    rating: Some(10.0),
                    rating_scale: Some(ScoreScale::OutOf10),
                    likes: Some(1284),
                    spoiler: false,
                    spoiler_checked: true,
                    word_count: 2,
                    created_at: Some("2026-12-01T00:00:00Z".into()),
                    related_full_id: None,
                }],
                full_reviews: vec![ReceptionReview {
                    id: "tmdb:abc".into(),
                    tier: ReviewTier::FullReview,
                    source: ReviewSource::Tmdb,
                    author: "cinema_notes".into(),
                    body: "Long review.".into(),
                    segments: vec![],
                    rating: Some(8.0),
                    rating_scale: Some(ScoreScale::OutOf10),
                    likes: None,
                    spoiler: false,
                    spoiler_checked: false,
                    word_count: 2,
                    created_at: None,
                    related_full_id: None,
                }],
                sources: vec![ReviewSource::Trakt, ReviewSource::Tmdb],
                observed_at: "2026-12-20T12:00:00Z".into(),
                stale: false,
                partial_error: false,
            }),
            scores_error: None,
            reviews_error: None,
        };
        let raw = serde_json::to_string(&resp).unwrap();
        let back: MediaReceptionResponse = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, resp);
        // Compact JSON omits default-false / default-true flags cleanly.
        assert!(!raw.contains("\"thin\""));
        assert!(!raw.contains("\"stale\""));
        assert!(raw.contains("\"spoiler_checked\":false"));
    }

    #[test]
    fn reception_prefs_patch_rejects_unknown_fields() {
        let ok: ReceptionPrefsPatch = serde_json::from_str(r#"{"reviews_enabled":true}"#).unwrap();
        assert!(ok.reviews_enabled);
        assert!(
            serde_json::from_str::<ReceptionPrefsPatch>(r#"{"reviews_enabled":true,"extra":1}"#)
                .is_err()
        );
    }
}
