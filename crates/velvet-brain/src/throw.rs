//! **The Throw**: `POST /api/v1/throw/resolve` turns a pasted or shared link
//! into a title the phone can send to a TV with `RemoteEvent::PlayMedia`.
//!
//! Security model: the brain **never fetches the user-supplied URL** and never
//! follows a redirect for it. Links are parsed locally against a fixed host
//! allowlist (IMDb, TMDb, AniList, MyAnimeList, Letterboxd); only the extracted,
//! strictly validated ids or slug words ever leave the brain, and only through
//! the lookups it already makes (TMDb plugin feeds and `/find`, the AniList
//! evidence plugin, the local catalog). Anything else comes back unrecognized
//! with a calm note, so the phone can fall back to an ordinary title search.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Datelike;
use tokio::sync::Semaphore;
use velvet_artwork::ArtworkVariant;
use velvet_db::Resolution;
use velvet_proto::lenses::EvidenceIds;
use velvet_proto::works::AliasState;
use velvet_proto::{
    MediaItem, MediaKind, THROW_INPUT_MAX_CHARS, ThrowMediaSummary, ThrowResolveRequest,
    ThrowResolveResponse, ThrowSource,
};

use crate::BrainState;
use crate::http::{ApiError, api_error, coded_error};

/// Concurrent resolves allowed brain-wide. Each one may make a few upstream
/// metadata calls, so a burst of pastes (or a misbehaving client) is shed
/// with `429` instead of queueing.
const MAX_CONCURRENT_RESOLVES: usize = 4;
/// Whole-request budget. A slow upstream answers with a calm note, not a hang.
const RESOLVE_BUDGET: Duration = Duration::from_secs(15);
/// Most candidates returned for an ambiguous slug.
const MAX_CANDIDATES: usize = 5;
const MAX_SLUG_LEN: usize = 160;
const MAX_OVERVIEW_CHARS: usize = 600;

/// What a pasted input points at, decided without any network access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ThrowTarget {
    Imdb {
        imdb_id: String,
    },
    TmdbMovie {
        tmdb_id: u64,
    },
    TmdbTv {
        tmdb_id: u64,
        season: Option<u16>,
        episode: Option<u16>,
    },
    Anilist {
        anilist_id: u64,
    },
    Mal {
        mal_id: u64,
    },
    Letterboxd {
        title: String,
        year: Option<u16>,
    },
    /// A link from a known site that Velvet can't open (short links, list or
    /// person pages). Carries the note shown to the viewer.
    Unsupported {
        source: ThrowSource,
        note: &'static str,
    },
    /// A link from some other site.
    UnknownLink,
    /// No link or id at all: the phone runs an ordinary title search.
    NotALink,
}

const NOTE_UNKNOWN_LINK: &str = "Velvet can open IMDb, TMDb, AniList, MyAnimeList and Letterboxd links. Type the title to search instead.";
const NOTE_BOXD_SHORT: &str = "Velvet can't read Letterboxd short links without opening them, and it never follows links for you. Share the full film page, or type the title.";
const NOTE_LETTERBOXD_PAGE: &str =
    "That Letterboxd link isn't a film page. Share the film itself, or type the title.";
const NOTE_IMDB_PAGE: &str =
    "That IMDb link isn't a movie or show page. Share the title page, or type the title.";
const NOTE_TMDB_PAGE: &str =
    "That TMDb link isn't a movie or show page. Share the title page, or type the title.";
const NOTE_ANILIST_PAGE: &str =
    "That AniList link isn't an anime page. Share the anime itself, or type the title.";
const NOTE_MAL_PAGE: &str =
    "That MyAnimeList link isn't an anime page. Share the anime itself, or type the title.";
const NOTE_NEEDS_TMDB: &str =
    "Velvet needs a TMDb key to open this link. Add one in Setup, or type the title.";
const NOTE_NEEDS_ANILIST: &str = "Velvet couldn't reach AniList for this one right now. Try again in a moment, or type the title.";
const NOTE_NOT_FOUND: &str = "Velvet couldn't find that title. Type the title to search instead.";
const NOTE_SLOW: &str =
    "That lookup is taking longer than usual. Try again in a moment, or type the title.";
const NOTE_PICK_ONE: &str = "A few films share that title. Pick the right one.";

/* ---------- Parsing (pure, no I/O) ---------- */

/// Parses user input into a [`ThrowTarget`]. Links win over bare ids; the
/// first recognizable link in shared text is used.
pub(crate) fn parse_throw_input(input: &str) -> ThrowTarget {
    let mut saw_unknown_link = false;
    let mut bare_imdb = None;
    for raw in input.split_whitespace() {
        let token = trim_token(raw);
        if token.is_empty() {
            continue;
        }
        if let Some(url) = parse_link(token) {
            match classify_url(&url) {
                Some(target) => return target,
                None => saw_unknown_link = true,
            }
        } else if bare_imdb.is_none() && is_imdb_id(token) {
            bare_imdb = Some(token.to_ascii_lowercase());
        }
    }
    if let Some(imdb_id) = bare_imdb {
        return ThrowTarget::Imdb { imdb_id };
    }
    if saw_unknown_link {
        ThrowTarget::UnknownLink
    } else {
        ThrowTarget::NotALink
    }
}

/// Strips the punctuation shared text wraps around links: `(https://…)`,
/// `"https://…".`, `<https://…>`, trailing `!`/`?`/`,`.
fn trim_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            '<' | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | '`'
                | ','
                | '.'
                | ';'
                | ':'
                | '!'
                | '?'
                | '\u{201C}'
                | '\u{201D}'
                | '\u{2018}'
                | '\u{2019}'
                | '\u{00AB}'
                | '\u{00BB}'
        )
    })
}

/// Hosts we read links from, after stripping `www.` / `m.`.
const KNOWN_HOSTS: &[&str] = &[
    "imdb.com",
    "themoviedb.org",
    "anilist.co",
    "myanimelist.net",
    "letterboxd.com",
    "boxd.it",
];

/// Parses a token as an http(s) link. A scheme-less token counts only when it
/// starts with one of the known hosts (`imdb.com/title/tt…`), so plain words
/// and file names never look like links.
fn parse_link(token: &str) -> Option<url::Url> {
    let lower = token.to_ascii_lowercase();
    let candidate = if lower.starts_with("http://") || lower.starts_with("https://") {
        token.to_owned()
    } else if lower.contains("://") {
        // Some other scheme (javascript:, file:, stremio:…): a link, but never ours.
        return url::Url::parse("https://unknown.invalid/").ok();
    } else {
        let bare = lower
            .strip_prefix("www.")
            .or_else(|| lower.strip_prefix("m."))
            .unwrap_or(&lower);
        let host_matches = KNOWN_HOSTS.iter().any(|host| {
            bare.strip_prefix(host)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        if !host_matches {
            return None;
        }
        format!("https://{token}")
    };
    // Judge the authority as written: URL normalization drops an explicit
    // default port (`:443`) and empty userinfo (`@host`), which never appear
    // on real share links. Backslashes act as path separators for http(s).
    let after_scheme = candidate
        .split_once("://")
        .map_or(candidate.as_str(), |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.contains(['@', ':']) {
        return url::Url::parse("https://unknown.invalid/").ok();
    }
    let url = url::Url::parse(&candidate).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn normalized_host(url: &url::Url) -> Option<String> {
    // Credentials or an explicit port never appear on real share links; refuse
    // them rather than guessing what the sender meant.
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return None;
    }
    let host = match url.host()? {
        url::Host::Domain(domain) => domain.trim_end_matches('.').to_ascii_lowercase(),
        _ => return None,
    };
    let host = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("m."))
        .map(str::to_owned)
        .unwrap_or(host);
    Some(host)
}

fn classify_url(url: &url::Url) -> Option<ThrowTarget> {
    let host = normalized_host(url)?;
    let segments: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();
    match host.as_str() {
        "imdb.com" => Some(classify_imdb(&segments)),
        "themoviedb.org" => Some(classify_tmdb(&segments)),
        "anilist.co" => Some(match segments.as_slice() {
            ["anime", id, ..] => match parse_positive_id(id) {
                Some(anilist_id) => ThrowTarget::Anilist { anilist_id },
                None => unsupported(ThrowSource::Anilist, NOTE_ANILIST_PAGE),
            },
            _ => unsupported(ThrowSource::Anilist, NOTE_ANILIST_PAGE),
        }),
        "myanimelist.net" => Some(classify_mal(url, &segments)),
        "letterboxd.com" => Some(classify_letterboxd(&segments)),
        "boxd.it" => Some(unsupported(ThrowSource::Letterboxd, NOTE_BOXD_SHORT)),
        _ => None,
    }
}

const fn unsupported(source: ThrowSource, note: &'static str) -> ThrowTarget {
    ThrowTarget::Unsupported { source, note }
}

fn classify_imdb(segments: &[&str]) -> ThrowTarget {
    // `/title/tt…` or a locale-prefixed `/de/title/tt…`.
    let rest = match segments {
        [locale, rest @ ..] if is_locale_segment(locale) => rest,
        _ => segments,
    };
    match rest {
        ["title", id, ..] if is_imdb_id(id) => ThrowTarget::Imdb {
            imdb_id: id.to_ascii_lowercase(),
        },
        _ => unsupported(ThrowSource::Imdb, NOTE_IMDB_PAGE),
    }
}

fn is_locale_segment(segment: &str) -> bool {
    (2..=5).contains(&segment.len())
        && segment != "title"
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'-')
}

fn classify_tmdb(segments: &[&str]) -> ThrowTarget {
    match segments {
        ["movie", id, ..] => match leading_id(id) {
            Some(tmdb_id) => ThrowTarget::TmdbMovie { tmdb_id },
            None => unsupported(ThrowSource::Tmdb, NOTE_TMDB_PAGE),
        },
        ["tv", id, rest @ ..] => match leading_id(id) {
            Some(tmdb_id) => {
                let (season, episode) = match rest {
                    ["season", s, "episode", e, ..] => (parse_season(s), parse_episode(e)),
                    ["season", s, ..] => (parse_season(s), None),
                    _ => (None, None),
                };
                // An episode without its season is meaningless; drop both.
                let (season, episode) = match (season, episode) {
                    (None, Some(_)) => (None, None),
                    pair => pair,
                };
                ThrowTarget::TmdbTv {
                    tmdb_id,
                    season,
                    episode,
                }
            }
            None => unsupported(ThrowSource::Tmdb, NOTE_TMDB_PAGE),
        },
        _ => unsupported(ThrowSource::Tmdb, NOTE_TMDB_PAGE),
    }
}

fn classify_mal(url: &url::Url, segments: &[&str]) -> ThrowTarget {
    match segments {
        ["anime", id, ..] => match parse_positive_id(id) {
            Some(mal_id) => ThrowTarget::Mal { mal_id },
            None => unsupported(ThrowSource::Mal, NOTE_MAL_PAGE),
        },
        // Legacy `myanimelist.net/anime.php?id=5114`.
        ["anime.php"] => url
            .query_pairs()
            .find(|(key, _)| key == "id")
            .and_then(|(_, value)| parse_positive_id(&value))
            .map_or_else(
                || unsupported(ThrowSource::Mal, NOTE_MAL_PAGE),
                |mal_id| ThrowTarget::Mal { mal_id },
            ),
        _ => unsupported(ThrowSource::Mal, NOTE_MAL_PAGE),
    }
}

fn classify_letterboxd(segments: &[&str]) -> ThrowTarget {
    // `/film/<slug>/…` or a member's `/<user>/film/<slug>/…` review link.
    let slug = match segments {
        ["film", slug, ..] => Some(*slug),
        [_user, "film", slug, ..] => Some(*slug),
        _ => None,
    };
    match slug.and_then(parse_letterboxd_slug) {
        Some((title, year)) => ThrowTarget::Letterboxd { title, year },
        None => unsupported(ThrowSource::Letterboxd, NOTE_LETTERBOXD_PAGE),
    }
}

/// `dune-part-two` → ("dune part two", None); `the-substance-2024` →
/// ("the substance", Some(2024)). A trailing number only counts as a year when
/// it is plausible (1870 through next year), so `blade-runner-2049` stays a title.
pub(crate) fn parse_letterboxd_slug(slug: &str) -> Option<(String, Option<u16>)> {
    if slug.is_empty()
        || slug.len() > MAX_SLUG_LEN
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let parts: Vec<&str> = slug.split('-').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let max_year = u16::try_from(chrono::Utc::now().year() + 1).unwrap_or(u16::MAX);
    let year = match parts.as_slice() {
        [head @ .., last] if !head.is_empty() && last.len() == 4 => last
            .parse::<u16>()
            .ok()
            .filter(|y| (1870..=max_year).contains(y)),
        _ => None,
    };
    let words = if year.is_some() {
        &parts[..parts.len() - 1]
    } else {
        &parts[..]
    };
    Some((words.join(" "), year))
}

fn is_imdb_id(token: &str) -> bool {
    let bytes = token.as_bytes();
    (9..=12).contains(&bytes.len())
        && bytes[..2].eq_ignore_ascii_case(b"tt")
        && bytes[2..].iter().all(u8::is_ascii_digit)
}

fn parse_positive_id(raw: &str) -> Option<u64> {
    if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&id| id > 0)
}

/// TMDb path ids carry a slug: `693134-dune-part-two`.
fn leading_id(segment: &str) -> Option<u64> {
    let digits = segment.split('-').next().unwrap_or_default();
    parse_positive_id(digits)
}

fn parse_season(raw: &str) -> Option<u16> {
    if raw.is_empty() || raw.len() > 4 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u16>().ok().filter(|&s| s <= 999)
}

fn parse_episode(raw: &str) -> Option<u16> {
    parse_season(raw).filter(|&e| e > 0)
}

/* ---------- TMDb `/find` parsing ---------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FindHit {
    Movie(u64),
    Tv(u64),
    Episode {
        show_id: u64,
        season: u16,
        episode: u16,
    },
}

/// The first hit of a TMDb `/find/{imdb}?external_source=imdb_id` response.
pub(crate) fn parse_tmdb_find(body: &str) -> Option<FindHit> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    let first_id = |key: &str| {
        json.get(key)?
            .as_array()?
            .first()?
            .get("id")?
            .as_u64()
            .filter(|&id| id > 0)
    };
    if let Some(id) = first_id("movie_results") {
        return Some(FindHit::Movie(id));
    }
    if let Some(id) = first_id("tv_results") {
        return Some(FindHit::Tv(id));
    }
    let episode = json.get("tv_episode_results")?.as_array()?.first()?;
    let show_id = episode.get("show_id")?.as_u64().filter(|&id| id > 0)?;
    let season = u16::try_from(episode.get("season_number")?.as_u64()?).ok()?;
    let number = u16::try_from(episode.get("episode_number")?.as_u64()?).ok()?;
    Some(FindHit::Episode {
        show_id,
        season,
        episode: number,
    })
}

/* ---------- Resolution ---------- */

fn semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(MAX_CONCURRENT_RESOLVES))
}

#[derive(serde::Deserialize)]
pub(crate) struct ThrowInput {
    #[serde(flatten)]
    request: ThrowResolveRequest,
    device_id: Option<String>,
}

/// Every response, errors included, is `no-store`: it describes a link the
/// viewer pasted.
pub(crate) async fn resolve_route(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<ThrowInput>, JsonRejection>,
) -> Response {
    let mut response = match payload {
        Ok(Json(input)) => crate::profiles::with_room(
            &state,
            input.device_id.as_deref(),
            None,
            Box::pin(resolve_request(&state, input.request)),
        )
        .await
        .into_response(),
        Err(rejection) => rejection_error(&rejection).into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Fixed messages for malformed requests: axum's defaults can quote the body.
fn rejection_error(rejection: &JsonRejection) -> ApiError {
    let status = rejection.status();
    let message = match status {
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "send the link as JSON: {\"input\": \"…\"}",
        StatusCode::PAYLOAD_TOO_LARGE => "request body is too large",
        _ => "expected a JSON object with an \"input\" string",
    };
    api_error(status, message)
}

async fn resolve_request(
    state: &Arc<BrainState>,
    request: ThrowResolveRequest,
) -> Result<Json<ThrowResolveResponse>, ApiError> {
    if request.input.chars().count() > THROW_INPUT_MAX_CHARS {
        return Err(coded_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "INPUT_TOO_LONG",
            format!("input is longer than {THROW_INPUT_MAX_CHARS} characters"),
            Some("Paste just the link."),
        ));
    }
    let Ok(_permit) = semaphore().try_acquire() else {
        return Err(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many links resolving at once; try again in a moment",
        ));
    };
    let target = parse_throw_input(&request.input);
    let profile = state.content_profile().await?;
    if !crate::parental::catalog_search_allowed(&profile) {
        return Err(crate::profiles::blocked());
    }
    if profile.is_restricted() {
        let media = match &target {
            ThrowTarget::TmdbMovie { tmdb_id } => Some(format!("movie:{tmdb_id}")),
            ThrowTarget::TmdbTv { tmdb_id, .. } => Some(format!("series:{tmdb_id}")),
            ThrowTarget::Anilist { anilist_id } => Some(format!("al:{anilist_id}")),
            _ => None,
        };
        if let Some(id) = media {
            state.require_title(&profile, &id).await?;
        }
    }
    let mut response = match tokio::time::timeout(
        RESOLVE_BUDGET,
        Box::pin(resolve_target(state, target.clone())),
    )
    .await
    {
        Ok(response) => response,
        Err(_) => ThrowResolveResponse {
            recognized: true,
            source: source_of(&target),
            note: Some(NOTE_SLOW.into()),
            ..Default::default()
        },
    };
    if let Some(item) = response.primary.as_ref() {
        state.require_title(&profile, &item.media_id).await?;
    }
    if profile.is_restricted() {
        let ids: Vec<_> = response
            .candidates
            .iter()
            .map(|i| (i.media_id.as_str(), i.work_id))
            .collect();
        let mut mask = state
            .title_mask(&profile, &ids)
            .await
            .map_err(|_| crate::profiles::blocked())?
            .into_iter();
        response.candidates.retain(|_| mask.next() == Some(true));
    }
    Ok(Json(response))
}

const fn source_of(target: &ThrowTarget) -> Option<ThrowSource> {
    match target {
        ThrowTarget::Imdb { .. } => Some(ThrowSource::Imdb),
        ThrowTarget::TmdbMovie { .. } | ThrowTarget::TmdbTv { .. } => Some(ThrowSource::Tmdb),
        ThrowTarget::Anilist { .. } => Some(ThrowSource::Anilist),
        ThrowTarget::Mal { .. } => Some(ThrowSource::Mal),
        ThrowTarget::Letterboxd { .. } => Some(ThrowSource::Letterboxd),
        ThrowTarget::Unsupported { source, .. } => Some(*source),
        ThrowTarget::UnknownLink | ThrowTarget::NotALink => None,
    }
}

/// Outcome of one upstream lookup: a title, or the note explaining why not.
type Lookup = Result<MediaItem, &'static str>;

pub(crate) async fn resolve_target(
    state: &Arc<BrainState>,
    target: ThrowTarget,
) -> ThrowResolveResponse {
    let source = source_of(&target);
    let found = |item: MediaItem, season: Option<u16>, episode: Option<u16>| ThrowResolveResponse {
        recognized: true,
        source,
        primary: Some(summary(&item)),
        season,
        episode,
        ..Default::default()
    };
    let missed = |note: &str| ThrowResolveResponse {
        recognized: true,
        source,
        note: Some(note.to_owned()),
        ..Default::default()
    };
    match target {
        ThrowTarget::NotALink => ThrowResolveResponse::default(),
        ThrowTarget::UnknownLink => ThrowResolveResponse {
            note: Some(NOTE_UNKNOWN_LINK.into()),
            ..Default::default()
        },
        ThrowTarget::Unsupported { note, .. } => missed(note),
        ThrowTarget::TmdbMovie { tmdb_id } => match tmdb_details(state, "movie", tmdb_id).await {
            Ok(item) => found(item, None, None),
            Err(note) => missed(note),
        },
        ThrowTarget::TmdbTv {
            tmdb_id,
            season,
            episode,
        } => match tmdb_details(state, "tv", tmdb_id).await {
            Ok(item) => found(item, season, episode),
            Err(note) => missed(note),
        },
        ThrowTarget::Imdb { imdb_id } => match imdb_lookup(state, &imdb_id).await {
            Ok((item, season, episode)) => found(item, season, episode),
            Err(note) => missed(note),
        },
        ThrowTarget::Anilist { anilist_id } => match anilist_work(state, anilist_id).await {
            Ok(item) => found(item, None, None),
            Err(note) => missed(note),
        },
        ThrowTarget::Mal { mal_id } => match mal_to_anilist(state, mal_id).await {
            Some(anilist_id) => match anilist_work(state, anilist_id).await {
                Ok(item) => found(item, None, None),
                Err(note) => missed(note),
            },
            None => missed(NOTE_NEEDS_ANILIST),
        },
        ThrowTarget::Letterboxd { title, year } => letterboxd(state, &title, year).await,
    }
}

fn summary(item: &MediaItem) -> ThrowMediaSummary {
    let overview: String = item.overview.chars().take(MAX_OVERVIEW_CHARS).collect();
    ThrowMediaSummary {
        media_id: item.id.clone(),
        title: item.title.clone(),
        kind: item.kind,
        year: item.year,
        poster_url: item.poster_path.clone(),
        backdrop_url: item
            .backdrop_path
            .clone()
            .or_else(|| item.landscape_path.clone()),
        overview,
        work_id: item.work_id,
    }
}

/// Search's card pipeline, minus background work: artwork becomes deferred
/// brain paths fetched through only when the phone actually shows them (no
/// detached prewarm job per resolve), new titles are stored so `PlayMedia`
/// finds them, and anime cards get one canonical identity.
async fn finish_items(state: &Arc<BrainState>, items: Vec<MediaItem>) -> Vec<MediaItem> {
    let mut items = crate::series::dedupe_by_id(items);
    if state.config.prewarm_artwork {
        let mut deferred_sources = Vec::new();
        for item in &mut items {
            for (variant, field) in [
                (ArtworkVariant::Poster, &mut item.poster_path),
                (ArtworkVariant::Landscape, &mut item.landscape_path),
                (ArtworkVariant::Backdrop, &mut item.backdrop_path),
                (ArtworkVariant::Clearlogo, &mut item.clearlogo_path),
            ] {
                if let Some(url) = field.as_deref().filter(|u| u.starts_with("https://"))
                    && let Some((path, source)) = state.deferred_artwork_record(variant, url)
                {
                    deferred_sources.push(source);
                    *field = Some(path);
                }
            }
        }
        state.persist_artwork_sources(&deferred_sources).await;
    }
    store_for_play(state, &mut items).await;
    crate::anime_enrich::unify_anime_cards(state, &mut items, Some(state)).await;
    let _ = state.db.attach_latest_progress(&mut items).await;
    crate::series::stamp_title_watched(state, &mut items);
    items
}

/// Stores titles the catalog hasn't seen, so the TV's own `/api/v1/media/{id}`
/// lookup finds exactly what the phone showed (kind included: a thrown film
/// must never come back as a series). Known titles merge with the stored row.
async fn store_for_play(state: &BrainState, items: &mut [MediaItem]) {
    let mut fresh = Vec::new();
    for item in items.iter_mut() {
        match state.db.get_catalog_item(&item.id).await {
            Ok(Some(stored)) => *item = velvet_db::merge_catalog_item(stored, item.clone()),
            Ok(None) => fresh.push(item.clone()),
            Err(_) => {}
        }
    }
    if !fresh.is_empty() {
        let _ = state.db.upsert_catalog_items(&fresh).await;
    }
}

/// Why a TMDb-backed lookup came up empty: no key at all, or no such title.
fn tmdb_miss_note(state: &BrainState) -> &'static str {
    if state.plugins.has_catalog("tmdb") {
        NOTE_NOT_FOUND
    } else {
        NOTE_NEEDS_TMDB
    }
}

/// TMDb details through the TMDb plugin's `details:<movie|tv>:<id>` feed, which
/// also classifies Japanese animation as `anime:<id>`.
async fn tmdb_details(state: &Arc<BrainState>, media: &str, tmdb_id: u64) -> Lookup {
    let feed = format!("details:{media}:{tmdb_id}");
    let items = match state.plugins.fetch_feed(&feed, 1).await {
        Ok(items) => items,
        Err(err) => {
            tracing::debug!(feed, error = %err, "throw: TMDb details unavailable");
            return Err(tmdb_miss_note(state));
        }
    };
    finish_items(state, items.into_iter().take(1).collect())
        .await
        .into_iter()
        .next()
        .ok_or(NOTE_NOT_FOUND)
}

async fn imdb_lookup(
    state: &Arc<BrainState>,
    imdb_id: &str,
) -> Result<(MediaItem, Option<u16>, Option<u16>), &'static str> {
    // `imdb_id` is `tt` + digits (validated by the parser), so it is safe in a path.
    let body = state
        .tmdb_get_text(
            &format!("/find/{imdb_id}"),
            &[("external_source", "imdb_id")],
        )
        .await
        .map_err(|err| {
            tracing::debug!(error = %err, "throw: TMDb find unavailable");
            tmdb_miss_note(state)
        })?;
    match parse_tmdb_find(&body).ok_or(NOTE_NOT_FOUND)? {
        FindHit::Movie(id) => tmdb_details(state, "movie", id)
            .await
            .map(|item| (item, None, None)),
        FindHit::Tv(id) => tmdb_details(state, "tv", id)
            .await
            .map(|item| (item, None, None)),
        FindHit::Episode {
            show_id,
            season,
            episode,
        } => tmdb_details(state, "tv", show_id)
            .await
            .map(|item| (item, Some(season), Some(episode))),
    }
}

async fn anilist_work(state: &Arc<BrainState>, anilist_id: u64) -> Lookup {
    let media_id = format!("al:{anilist_id}");
    let work_id = crate::anime::resolve_media_to_work_id(state, &media_id)
        .await
        .map_err(|err| {
            tracing::debug!(anilist_id, error = %err, "throw: AniList work unavailable");
            NOTE_NEEDS_ANILIST
        })?;
    let detail = crate::anime::fetch_work_detail(state, work_id)
        .await
        .map_err(|_| NOTE_NOT_FOUND)?;
    let mut item = detail.item;
    item.work_id.get_or_insert(detail.work_id);
    // Work details aren't catalog rows; store this one so a cold TV lookup of
    // `al:<id>` resolves (a film stays a film, never S01E01).
    store_for_play(state, std::slice::from_mut(&mut item)).await;
    Ok(item)
}

/// MyAnimeList id → AniList id: the local works graph first, then one AniList
/// `idMal` lookup through the AniList evidence plugin.
async fn mal_to_anilist(state: &Arc<BrainState>, mal_id: u64) -> Option<u64> {
    if let Ok(Resolution::Resolved(found)) = state
        .db
        .resolve_work("mal", "anime", &mal_id.to_string(), None)
        .await
        && let Ok(aliases) = state.db.get_aliases_for_work(found.work_id).await
        && let Some(anilist_id) = aliases
            .iter()
            .filter(|a| a.namespace == "anilist" && a.state == AliasState::Confirmed)
            .find_map(|a| a.external_id.parse::<u64>().ok())
    {
        return Some(anilist_id);
    }
    if !state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist")
        || !crate::anime::acquire_anilist_slot(state)
    {
        return None;
    }
    let op = velvet_plugins::EvidenceOp::Lookup {
        ids: EvidenceIds {
            mal: Some(mal_id),
            ..Default::default()
        },
        kind: Some(MediaKind::Anime),
    };
    let (page, _) = state
        .plugins
        .evidence(
            "anilist",
            &op,
            &velvet_plugins::EvidencePageRequest::default(),
        )
        .await;
    page.ok()?.works.first()?.ids.anilist.filter(|&id| id > 0)
}

/// Lowercased letters and digits only, words single-spaced, for title matching.
fn normalize_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for word in title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(word.chars().flat_map(char::to_lowercase));
    }
    out
}

/// How well one hit agrees with a Letterboxd slug. `full` is the whole slug
/// as a title when its trailing number was read as a year (`death race 2000`).
#[derive(Clone, Copy)]
struct SlugMatch {
    title: bool,
    year: bool,
    full_title: bool,
}

impl SlugMatch {
    fn of(item: &MediaItem, title: &str, full: Option<&str>, year: Option<u16>) -> Self {
        let have = normalize_title(&item.title);
        let full_title = full.is_some_and(|full| have == normalize_title(full));
        Self {
            title: have == normalize_title(title) || full_title,
            year: year.is_some() && item.year == year,
            full_title,
        }
    }

    /// Title agreement first; a year only breaks ties between titles.
    fn score(self) -> i32 {
        i32::from(self.title) * 4 + i32::from(self.year) * 2
    }

    /// Strong enough to play without offering alternatives.
    fn strong(self, year: Option<u16>) -> bool {
        self.title && (year.is_none() || self.year || self.full_title)
    }
}

/// Orders search hits for a Letterboxd slug: exact title and year, then exact
/// title, then year alone, then the plugin's own order.
pub(crate) fn rank_letterboxd(
    items: &mut [MediaItem],
    title: &str,
    full: Option<&str>,
    year: Option<u16>,
) {
    items.sort_by_key(|item| std::cmp::Reverse(SlugMatch::of(item, title, full, year).score()));
}

/// Alternatives are offered unless exactly one hit is a strong match and it
/// ranked first.
fn letterboxd_ambiguous(
    hits: &[MediaItem],
    title: &str,
    full: Option<&str>,
    year: Option<u16>,
) -> bool {
    let strong = |item: &MediaItem| SlugMatch::of(item, title, full, year).strong(year);
    let unique = hits.iter().filter(|item| strong(item)).count() == 1;
    !(unique && hits.first().is_some_and(strong))
}

async fn letterboxd(
    state: &Arc<BrainState>,
    title: &str,
    year: Option<u16>,
) -> ThrowResolveResponse {
    // A trailing number might be the title's own (`death-race-2000`): search
    // the whole slug too. At most two catalog searches per resolve.
    let full = year.map(|year| format!("{title} {year}"));
    let mut hits = state
        .plugins
        .search(title, Some(MediaKind::Movie))
        .await
        .unwrap_or_default();
    if let Some(full) = &full {
        hits.extend(
            state
                .plugins
                .search(full, Some(MediaKind::Movie))
                .await
                .unwrap_or_default(),
        );
    }
    hits.retain(|item| item.kind == MediaKind::Movie);
    let mut seen = std::collections::HashSet::new();
    hits.retain(|item| seen.insert(item.id.clone()));
    if hits.is_empty() {
        return ThrowResolveResponse {
            recognized: true,
            source: Some(ThrowSource::Letterboxd),
            note: Some(tmdb_miss_note(state).into()),
            ..Default::default()
        };
    }
    rank_letterboxd(&mut hits, title, full.as_deref(), year);
    hits.truncate(MAX_CANDIDATES + 1);
    let ambiguous = letterboxd_ambiguous(&hits, title, full.as_deref(), year);
    let mut items = finish_items(state, hits).await.into_iter();
    let primary = items.next().map(|item| summary(&item));
    let candidates: Vec<ThrowMediaSummary> = if ambiguous {
        items.map(|item| summary(&item)).collect()
    } else {
        Vec::new()
    };
    ThrowResolveResponse {
        recognized: true,
        source: Some(ThrowSource::Letterboxd),
        note: (!candidates.is_empty()).then(|| NOTE_PICK_ONE.into()),
        primary,
        candidates,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn imdb(id: &str) -> ThrowTarget {
        ThrowTarget::Imdb { imdb_id: id.into() }
    }

    #[test]
    fn imdb_links_and_bare_ids_parse_from_shared_text() {
        for input in [
            "https://www.imdb.com/title/tt15239678/",
            "Watch this! https://www.imdb.com/title/tt15239678/",
            "http://m.imdb.com/title/tt15239678/?ref_=nv_sr_srsg_0",
            "imdb.com/title/tt15239678",
            "https://www.imdb.com/de/title/tt15239678/",
            "(https://www.imdb.com/title/tt15239678/reviews).",
            "tt15239678",
            "  TT15239678  ",
            "Dune two is tt15239678, seriously",
        ] {
            assert_eq!(parse_throw_input(input), imdb("tt15239678"), "{input}");
        }
        assert_eq!(
            parse_throw_input("https://www.imdb.com/name/nm0000123/"),
            unsupported(ThrowSource::Imdb, NOTE_IMDB_PAGE)
        );
        // Too short / too long / not digits: not an id.
        for input in ["tt123", "tt1234567890123", "tt12345abc", "att1234567"] {
            assert_eq!(parse_throw_input(input), ThrowTarget::NotALink, "{input}");
        }
    }

    #[test]
    fn tmdb_links_extract_ids_and_episode_coordinates() {
        assert_eq!(
            parse_throw_input("https://www.themoviedb.org/movie/693134-dune-part-two"),
            ThrowTarget::TmdbMovie { tmdb_id: 693_134 }
        );
        assert_eq!(
            parse_throw_input(
                "https://www.themoviedb.org/tv/1399-game-of-thrones/season/2/episode/5?language=en-US"
            ),
            ThrowTarget::TmdbTv {
                tmdb_id: 1399,
                season: Some(2),
                episode: Some(5)
            }
        );
        assert_eq!(
            parse_throw_input("themoviedb.org/tv/1399/season/0"),
            ThrowTarget::TmdbTv {
                tmdb_id: 1399,
                season: Some(0),
                episode: None
            }
        );
        assert_eq!(
            parse_throw_input("https://themoviedb.org/tv/1399/season/x/episode/5"),
            ThrowTarget::TmdbTv {
                tmdb_id: 1399,
                season: None,
                episode: None
            }
        );
        assert_eq!(
            parse_throw_input("https://www.themoviedb.org/person/287-brad-pitt"),
            unsupported(ThrowSource::Tmdb, NOTE_TMDB_PAGE)
        );
        assert_eq!(
            parse_throw_input("https://www.themoviedb.org/movie/0"),
            unsupported(ThrowSource::Tmdb, NOTE_TMDB_PAGE)
        );
        assert_eq!(
            parse_throw_input("https://www.themoviedb.org/movie/99999999999"),
            unsupported(ThrowSource::Tmdb, NOTE_TMDB_PAGE)
        );
    }

    #[test]
    fn anime_links_parse_anilist_and_mal() {
        assert_eq!(
            parse_throw_input("https://anilist.co/anime/16498/Shingeki-no-Kyojin/"),
            ThrowTarget::Anilist { anilist_id: 16498 }
        );
        assert_eq!(
            parse_throw_input(
                "https://myanimelist.net/anime/5114/Fullmetal_Alchemist__Brotherhood"
            ),
            ThrowTarget::Mal { mal_id: 5114 }
        );
        assert_eq!(
            parse_throw_input("https://myanimelist.net/anime.php?id=5114"),
            ThrowTarget::Mal { mal_id: 5114 }
        );
        assert_eq!(
            parse_throw_input("https://anilist.co/manga/30002"),
            unsupported(ThrowSource::Anilist, NOTE_ANILIST_PAGE)
        );
        assert_eq!(
            parse_throw_input("https://myanimelist.net/manga/2"),
            unsupported(ThrowSource::Mal, NOTE_MAL_PAGE)
        );
    }

    #[test]
    fn letterboxd_slugs_parse_locally_with_plausible_years() {
        assert_eq!(
            parse_throw_input("https://letterboxd.com/film/dune-part-two/"),
            ThrowTarget::Letterboxd {
                title: "dune part two".into(),
                year: None
            }
        );
        assert_eq!(
            parse_throw_input("https://letterboxd.com/film/the-substance-2024/"),
            ThrowTarget::Letterboxd {
                title: "the substance".into(),
                year: Some(2024)
            }
        );
        assert_eq!(
            parse_throw_input("https://letterboxd.com/someone/film/past-lives/1/"),
            ThrowTarget::Letterboxd {
                title: "past lives".into(),
                year: None
            }
        );
        assert_eq!(
            parse_letterboxd_slug("blade-runner-2049"),
            Some(("blade runner 2049".into(), None))
        );
        assert_eq!(parse_letterboxd_slug("1917"), Some(("1917".into(), None)));
        assert_eq!(
            parse_letterboxd_slug("2001-a-space-odyssey"),
            Some(("2001 a space odyssey".into(), None))
        );
        assert_eq!(parse_letterboxd_slug("Dune"), None, "slugs are lowercase");
        assert_eq!(parse_letterboxd_slug("dune%20two"), None);
        assert_eq!(parse_letterboxd_slug(&"a".repeat(MAX_SLUG_LEN + 1)), None);
        assert_eq!(
            parse_throw_input("https://letterboxd.com/someone/list/best-of-2024/"),
            unsupported(ThrowSource::Letterboxd, NOTE_LETTERBOXD_PAGE)
        );
        assert_eq!(
            parse_throw_input("https://boxd.it/abc1"),
            unsupported(ThrowSource::Letterboxd, NOTE_BOXD_SHORT)
        );
    }

    #[test]
    fn hostile_or_foreign_links_are_never_recognized() {
        for input in [
            "https://evil.example/title/tt15239678",
            "https://imdb.com.evil.example/title/tt15239678",
            "https://evilimdb.com/title/tt15239678",
            "https://user:pass@imdb.com/title/tt15239678",
            "https://imdb.com:8443/title/tt15239678",
            "http://127.0.0.1/title/tt15239678",
            "http://[::1]/anime/1",
            "javascript:alert(1)//imdb.com/title/tt15239678",
            "file:///etc/passwd",
            "stremio://imdb.com/title/tt15239678",
            "https://letterboxd.com@evil.example/film/dune/",
            "https://imdb.com:443/title/tt15239678",
            "http://imdb.com:80/title/tt15239678",
            "https://@imdb.com/title/tt15239678",
            "imdb.com:443/title/tt15239678",
        ] {
            let parsed = parse_throw_input(input);
            assert!(
                matches!(parsed, ThrowTarget::UnknownLink | ThrowTarget::NotALink),
                "{input} → {parsed:?}"
            );
        }
        // A foreign link next to a real one: the real one wins.
        assert_eq!(
            parse_throw_input("https://evil.example/x and https://anilist.co/anime/1"),
            ThrowTarget::Anilist { anilist_id: 1 }
        );
        assert_eq!(parse_throw_input("dune part two"), ThrowTarget::NotALink);
        assert_eq!(parse_throw_input(""), ThrowTarget::NotALink);
        assert_eq!(
            parse_throw_input("imdb.community/title/tt15239678"),
            ThrowTarget::NotALink
        );
    }

    #[test]
    fn tmdb_find_prefers_movies_then_shows_then_episodes() {
        assert_eq!(
            parse_tmdb_find(r#"{"movie_results":[{"id":693134}],"tv_results":[{"id":1}]}"#),
            Some(FindHit::Movie(693_134))
        );
        assert_eq!(
            parse_tmdb_find(r#"{"movie_results":[],"tv_results":[{"id":1399}]}"#),
            Some(FindHit::Tv(1399))
        );
        assert_eq!(
            parse_tmdb_find(
                r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[{"id":9,"show_id":1399,"season_number":2,"episode_number":5}]}"#
            ),
            Some(FindHit::Episode {
                show_id: 1399,
                season: 2,
                episode: 5
            })
        );
        assert_eq!(parse_tmdb_find(r#"{"movie_results":[]}"#), None);
        assert_eq!(parse_tmdb_find("not json"), None);
        assert_eq!(parse_tmdb_find(r#"{"movie_results":[{"id":0}]}"#), None);
    }

    fn movie(id: u64, title: &str, year: Option<u16>) -> MediaItem {
        serde_json::from_value(serde_json::json!({
            "id": format!("movie:{id}"), "ids": {"tmdb": id, "imdb": null, "trakt": null},
            "kind": "movie", "title": title, "year": year, "premiered": null, "overview": "",
            "rating": null, "mdblist_score": null, "runtime_mins": null, "certification": null,
            "director": null, "genres": [], "poster_path": null, "landscape_path": null,
            "backdrop_path": null, "clearlogo_path": null, "trailer_youtube_key": null,
            "palette": {"focus_rgb": [1,2,3], "ambient_rgb": [1,2,3], "on_focus_rgb": [1,2,3]},
            "progress": null
        }))
        .unwrap()
    }

    #[test]
    fn letterboxd_ranking_prefers_exact_title_and_year() {
        let mut hits = vec![
            movie(1, "The Substance of Things", Some(2024)),
            movie(2, "The Substance", Some(1999)),
            movie(3, "The Substance", Some(2024)),
        ];
        rank_letterboxd(
            &mut hits,
            "the substance",
            Some("the substance 2024"),
            Some(2024),
        );
        assert_eq!(hits[0].id, "movie:3");
        assert_eq!(
            hits[1].id, "movie:2",
            "title agreement outranks a year-only match"
        );
        assert!(
            letterboxd_ambiguous(&hits[1..], "the substance", None, Some(2024)),
            "title without year"
        );
        assert!(!letterboxd_ambiguous(
            &hits,
            "the substance",
            Some("the substance 2024"),
            Some(2024)
        ));
        let mut hits = vec![
            movie(1, "Dune", Some(1984)),
            movie(2, "Dune: Part Two", Some(2024)),
        ];
        rank_letterboxd(&mut hits, "dune part two", None, None);
        assert_eq!(hits[0].id, "movie:2");
        assert!(!letterboxd_ambiguous(&hits, "dune part two", None, None));
        // A same-year stranger never beats the title, and alone it is not "the" match.
        let mut hits = vec![
            movie(1, "Something Else", Some(2000)),
            movie(2, "Death Race 2000", Some(1975)),
        ];
        rank_letterboxd(&mut hits, "death race", Some("death race 2000"), Some(2000));
        assert_eq!(hits[0].id, "movie:2", "the whole slug is the title");
        assert!(!letterboxd_ambiguous(
            &hits,
            "death race",
            Some("death race 2000"),
            Some(2000)
        ));
        let hits = vec![movie(1, "Something Else", Some(2000))];
        assert!(letterboxd_ambiguous(
            &hits,
            "death race",
            Some("death race 2000"),
            Some(2000)
        ));
        // Two equally strong titles: offer both.
        let hits = vec![movie(1, "Crash", None), movie(2, "Crash", None)];
        assert!(letterboxd_ambiguous(&hits, "crash", None, None));
        assert_eq!(normalize_title("Dune: Part Two"), "dune part two");
        assert_eq!(normalize_title("Amélie!"), "amélie");
    }
}
