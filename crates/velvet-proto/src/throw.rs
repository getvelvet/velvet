//! Wire types for **The Throw**: `POST /api/v1/throw/resolve` turns a pasted
//! or shared link (IMDb, TMDb, AniList, MyAnimeList, Letterboxd) or a bare
//! IMDb id into a playable Velvet title the phone can send to a TV with the
//! existing `RemoteEvent::PlayMedia`.
//!
//! The brain parses links locally and never fetches the URL it was given.

use serde::{Deserialize, Serialize};

use crate::MediaKind;

/// Upper bound on `ThrowResolveRequest::input`, in characters.
pub const THROW_INPUT_MAX_CHARS: usize = 2048;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThrowResolveRequest {
    /// A pasted URL, a bare `tt…` id, or shared text that contains a link.
    pub input: String,
}

/// Which site the recognized link came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThrowSource {
    Imdb,
    Tmdb,
    Anilist,
    Mal,
    Letterboxd,
}

/// A compact title card for the phone's Throw Card and pick list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThrowMediaSummary {
    /// Same id `RemoteEvent::PlayMedia::media_id` takes (`movie:…`, `series:…`,
    /// `anime:…`, `al:…`, `work:…`).
    pub media_id: String,
    pub title: String,
    pub kind: MediaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    /// Brain-relative artwork path (same as `MediaItem::poster_path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_url: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub overview: String,
    /// Canonical Foundation 1 work id for anime that maps onto a franchise spine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThrowResolveResponse {
    /// `true` when the input held a link or id Velvet knows how to read,
    /// even if the lookup then came up empty (see `note`).
    pub recognized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ThrowSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<ThrowMediaSummary>,
    /// Season/episode carried by the link (TMDb episode URLs, IMDb episode ids).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u16>,
    /// Other likely matches when the link was ambiguous (Letterboxd slugs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<ThrowMediaSummary>,
    /// One calm sentence for the viewer when something needs their attention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throw_response_round_trips_and_omits_empty_fields() {
        let response = ThrowResolveResponse {
            recognized: true,
            source: Some(ThrowSource::Letterboxd),
            primary: Some(ThrowMediaSummary {
                media_id: "movie:693134".into(),
                title: "Dune: Part Two".into(),
                kind: MediaKind::Movie,
                year: Some(2024),
                poster_url: None,
                backdrop_url: None,
                overview: String::new(),
                work_id: None,
            }),
            ..Default::default()
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["source"], "letterboxd");
        assert_eq!(json["primary"]["kind"], "movie");
        assert!(json.get("candidates").is_none());
        assert!(json.get("note").is_none());
        assert!(json["primary"].get("overview").is_none());
        let back: ThrowResolveResponse = serde_json::from_value(json).unwrap();
        assert_eq!(back.primary.unwrap().media_id, "movie:693134");
    }
}
