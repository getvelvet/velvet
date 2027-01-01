//! Jellyfin / Emby media-server adapter implementation.
//!
//! - Auth via `Authorization: MediaBrowser ...` header (with `X-Emby-Token` compatibility).
//! - Never places credentials in URL query strings.
//! - Uses Jellyfin's `ItemFields` enum cleanly (`ProviderIds,MediaSources,Path,Overview,Genres,DateCreated`)
//!   while reading DTO properties (`ProductionYear`, `RunTimeTicks`, `UserData`) directly.
//!   (`MediaSources` already includes each source's `MediaStreams`, avoiding redundant top-level duplication.)
//! - Resolves episode work identity via parent series `ProviderIds` (batched lookup) and
//!   extracts real `MediaSources`/`MediaStreams` codec/HDR/DV/audio/subtitle facts for Goose v2.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use axum::http::Method;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use futures::stream::FuturesOrdered;
use serde::Deserialize;
use serde_json::json;
use velvet_artwork::ArtworkVariant;
use velvet_db::ReleaseFactsRow;
use velvet_db::adapters::{AdapterFolder, AdapterVideo};
use velvet_plugins::{AdapterSecret, adapter_timeout_ms, sanitize_label};
use velvet_proto::{AdapterKind, MediaKind, profiles::AdapterLibraryEntry};

use super::proxy::{AdapterError, AdapterHttp, AdapterRequest, AdapterSource, AdapterUrl};
use super::{
    AdapterProbeResult, AdaptivePageSizer, MAX_PAGE_REQUESTS, RawAdapterItem, RawAdapterVariant,
    RawWatchObservation, ServerPath, clamp_str, normalize_audio_codec, normalize_container,
    normalize_sub_codec, normalize_video_codec, parse_positive_i64, sanitize_certification,
};
use crate::preflight::{AudioTrackJson, EVIDENCE_HDR, EVIDENCE_TRACKS_COMPLETE, SubTrackJson};

const MAX_API_BYTES: usize = 8 * 1024 * 1024;
const PAGE_SIZE: usize = 500;
const MAX_ITEMS: usize = 50_000;
const TICKS_PER_SEC: f64 = 10_000_000.0;
const TICKS_PER_MS: i64 = 10_000;

fn auth_headers(
    secret: &AdapterSecret,
    device_id: &str,
) -> Result<Vec<(String, String)>, AdapterError> {
    let token = secret
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or(AdapterError::Unauthorized)?;
    if token
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b == b'"' || b == b'\\')
        || device_id
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b == b'"' || b == b'\\')
    {
        return Err(AdapterError::InvalidConfig(
            "Jellyfin token contains forbidden characters",
        ));
    }
    let version = env!("VELVET_VERSION");
    let header_val = format!(
        "MediaBrowser Client=\"Velvet\", Device=\"velvet-brain\", DeviceId=\"{device_id}\", Version=\"{version}\", Token=\"{token}\""
    );
    Ok(vec![
        ("Authorization".into(), header_val),
        ("X-Emby-Token".into(), token.to_owned()),
        ("Accept".into(), "application/json".into()),
    ])
}

pub(crate) fn valid_jellyfin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SystemInfo {
    id: Option<String>,
    server_name: Option<String>,
    version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JellyfinUser {
    id: String,
    #[serde(default)]
    policy: Option<UserPolicy>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserPolicy {
    #[serde(default)]
    is_disabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ItemsResponse {
    #[serde(default)]
    items: Vec<JfItem>,
    #[serde(default)]
    total_record_count: usize,
}

impl ItemsResponse {
    // An offset is meaningful only within one stable view of the library.
    fn matches_window(&self, start: usize, expected_total: &mut Option<usize>) -> bool {
        let total = *expected_total.get_or_insert(self.total_record_count);
        self.total_record_count == total
            && start + self.items.len() <= total
            && (!self.items.is_empty() || start == total)
    }
}

/// The most episodes one file is believed to hold.
const MAX_FILE_EPISODES: i64 = 20;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JfItem {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(rename = "Type", default)]
    item_type: String,
    #[serde(default)]
    production_year: Option<i64>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(default)]
    official_rating: Option<String>,
    #[serde(default)]
    run_time_ticks: Option<i64>,
    #[serde(default)]
    date_created: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    series_id: Option<String>,
    #[serde(default)]
    series_name: Option<String>,
    #[serde(default)]
    parent_index_number: Option<i64>,
    #[serde(default)]
    index_number: Option<i64>,
    /// The last episode of a file that holds several.
    #[serde(default)]
    index_number_end: Option<i64>,
    #[serde(default)]
    provider_ids: HashMap<String, Option<String>>,
    #[serde(default)]
    media_sources: Vec<JfMediaSource>,
    #[serde(default)]
    image_tags: HashMap<String, String>,
    #[serde(default)]
    backdrop_image_tags: Vec<String>,
    #[serde(default)]
    user_data: Option<JfUserData>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JfMediaSource {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    container: Option<String>,
    #[serde(default)]
    size: Option<i64>,
    #[serde(default)]
    bitrate: Option<i64>,
    #[serde(default)]
    run_time_ticks: Option<i64>,
    #[serde(default)]
    e_tag: Option<String>,
    #[serde(default)]
    supports_direct_stream: Option<bool>,
    #[serde(default)]
    is_infinite_stream: Option<bool>,
    #[serde(default)]
    media_streams: Vec<JfMediaStream>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JfMediaStream {
    #[serde(rename = "Type", default)]
    stream_type: String,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    width: Option<i64>,
    #[serde(default)]
    height: Option<i64>,
    #[serde(default)]
    bit_depth: Option<i64>,
    #[serde(default)]
    video_range: Option<String>,
    #[serde(default)]
    video_range_type: Option<String>,
    #[serde(default)]
    dv_profile: Option<i64>,
    #[serde(default)]
    dv_bl_signal_compatibility_id: Option<i64>,
    #[serde(default)]
    el_present_flag: Option<i64>,
    #[serde(default)]
    channels: Option<u8>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    display_title: Option<String>,
    #[serde(default)]
    is_default: Option<bool>,
    #[serde(default)]
    is_forced: Option<bool>,
    #[serde(default)]
    is_hearing_impaired: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JfUserData {
    #[serde(default)]
    playback_position_ticks: i64,
    #[serde(default)]
    played: bool,
    #[serde(default)]
    last_played_date: Option<String>,
}

/// Optional setup-time password exchange (`POST /Users/AuthenticateByName`).
/// Returns `(access_token, user_id, server_id)` so Velvet NEVER persists the password.
pub async fn authenticate_by_name(
    http: &AdapterHttp,
    url: &AdapterUrl,
    scope: velvet_plugins::NetworkScope,
    device_id: &str,
    username: &str,
    password: &str,
    timeout: Duration,
) -> Result<(String, String, Option<String>), AdapterError> {
    let endpoint = url.join_segments(&["Users", "AuthenticateByName"], &[])?;
    let version = env!("VELVET_VERSION");
    let auth = format!(
        "MediaBrowser Client=\"Velvet\", Device=\"velvet-brain\", DeviceId=\"{device_id}\", Version=\"{version}\""
    );
    let body = serde_json::to_vec(&json!({ "Username": username, "Pw": password }))
        .map_err(|_| AdapterError::InvalidResponse)?;
    let resp = http
        .execute_capped(
            scope,
            AdapterRequest {
                method: Method::POST,
                url: endpoint,
                headers: vec![
                    ("Authorization".into(), auth),
                    ("Content-Type".into(), "application/json".into()),
                    ("Accept".into(), "application/json".into()),
                ],
                body: Some(body),
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            MAX_API_BYTES,
        )
        .await?;
    if resp.status == 401 || resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if !(200..300).contains(&resp.status) {
        return Err(AdapterError::Status(resp.status));
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct AuthReply {
        access_token: String,
        user: JellyfinUser,
        #[serde(default)]
        server_id: Option<String>,
    }
    let reply: AuthReply = serde_json::from_slice(&resp.body)
        .map_err(|_| AdapterError::NotAServer(AdapterKind::Jellyfin))?;
    if reply.access_token.trim().is_empty() || !valid_jellyfin_id(&reply.user.id) {
        return Err(AdapterError::NotAServer(AdapterKind::Jellyfin));
    }
    Ok((reply.access_token, reply.user.id, reply.server_id))
}

async fn resolve_user_id(
    http: &AdapterHttp,
    base: &AdapterUrl,
    secret: &AdapterSecret,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<String, AdapterError> {
    if let Some(uid) = secret
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        if !valid_jellyfin_id(uid) {
            return Err(AdapterError::InvalidResponse);
        }
        return Ok(uid.to_owned());
    }
    // Try /Users/Me first (works for user access tokens).
    if let Ok(me_url) = base.join_segments(&["Users", "Me"], &[])
        && let Ok(resp) = http
            .execute_capped(
                secret.scope(),
                AdapterRequest {
                    method: Method::GET,
                    url: me_url,
                    headers: headers.to_vec(),
                    body: None,
                    timeout,
                    allow_public_media_redirect: false,
                    webdav_root_prefix: None,
                },
                MAX_API_BYTES,
            )
            .await
        && (200..300).contains(&resp.status)
        && let Ok(user) = serde_json::from_slice::<JellyfinUser>(&resp.body)
        && valid_jellyfin_id(&user.id)
    {
        return Ok(user.id);
    }

    // Fallback: /Users (works for server API keys). Pick the unique active user or first active user.
    let users_url = base.join_segments(&["Users"], &[])?;
    let resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::GET,
                url: users_url,
                headers: headers.to_vec(),
                body: None,
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            MAX_API_BYTES,
        )
        .await?;
    if resp.status == 401 || resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if !(200..300).contains(&resp.status) {
        return Err(AdapterError::Status(resp.status));
    }
    let users: Vec<JellyfinUser> = serde_json::from_slice(&resp.body)
        .map_err(|_| AdapterError::NotAServer(AdapterKind::Jellyfin))?;
    let active: Vec<JellyfinUser> = users
        .into_iter()
        .filter(|u| !u.policy.as_ref().is_some_and(|p| p.is_disabled) && valid_jellyfin_id(&u.id))
        .collect();
    if active.len() > 1 {
        return Err(AdapterError::InvalidConfig(
            "multiple active Jellyfin users exist; configure user_id explicitly",
        ));
    }
    active
        .into_iter()
        .next()
        .map(|u| u.id)
        .ok_or(AdapterError::Unauthorized)
}

pub async fn probe(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    device_id: &str,
) -> Result<AdapterProbeResult, AdapterError> {
    probe_observed(http, secret, device_id, |_, _| {}).await
}

pub(super) async fn probe_observed(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    device_id: &str,
    observe: impl Fn(Option<&str>, Option<&str>),
) -> Result<AdapterProbeResult, AdapterError> {
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let timeout = Duration::from_millis(adapter_timeout_ms(secret.timeout_ms));
    let headers = auth_headers(secret, device_id)?;

    // 1. Fetch /System/Info (authenticated) or /System/Info/Public for server identity.
    let info_url = base.join_segments(&["System", "Info"], &[])?;
    let resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::GET,
                url: info_url,
                headers: headers.clone(),
                body: None,
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            MAX_API_BYTES,
        )
        .await?;
    if resp.status == 401 || resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    let info: SystemInfo = if (200..300).contains(&resp.status) {
        serde_json::from_slice(&resp.body)
            .map_err(|_| AdapterError::NotAServer(AdapterKind::Jellyfin))?
    } else {
        let pub_url = base.join_segments(&["System", "Info", "Public"], &[])?;
        let pub_resp = http
            .execute_capped(
                secret.scope(),
                AdapterRequest {
                    method: Method::GET,
                    url: pub_url,
                    headers: headers.clone(),
                    body: None,
                    timeout,
                    allow_public_media_redirect: false,
                    webdav_root_prefix: None,
                },
                MAX_API_BYTES,
            )
            .await?;
        if !(200..300).contains(&pub_resp.status) {
            return Err(AdapterError::Status(pub_resp.status));
        }
        serde_json::from_slice(&pub_resp.body)
            .map_err(|_| AdapterError::NotAServer(AdapterKind::Jellyfin))?
    };

    observe(info.id.as_deref(), None);
    if let Some(pinned) = secret.server_id.as_deref().filter(|s| !s.is_empty())
        && info.id.as_deref() != Some(pinned)
    {
        return Err(AdapterError::ServerMismatch);
    }

    // 2. Verify authenticated user access & enumerate views/libraries.
    let user_id = resolve_user_id(http, &base, secret, &headers, timeout).await?;
    observe(info.id.as_deref(), Some(&user_id));
    let views = fetch_views(http, &base, secret, &user_id, &headers, timeout)
        .await
        .unwrap_or_default();
    let (libraries, library_entries) = build_view_entries(&views);

    Ok(AdapterProbeResult {
        video_libraries: video_views(&views),
        server_id: info.id,
        server_name: info.server_name.as_deref().and_then(sanitize_label),
        server_version: info.version.as_deref().and_then(sanitize_label),
        resolved_user_id: Some(user_id),
        libraries,
        library_entries,
        lan: base.is_lan_host(),
    })
}

struct View {
    id: String,
    name: String,
    /// Holds home videos or music videos.
    video: bool,
}

fn video_views(views: &[View]) -> Vec<String> {
    views
        .iter()
        .filter(|view| view.video)
        .map(|view| view.id.clone())
        .collect()
}

fn build_view_entries(views: &[View]) -> (Vec<String>, Vec<AdapterLibraryEntry>) {
    let mut libraries = Vec::new();
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for View { id, name, .. } in views {
        if seen.insert(id.clone()) {
            let label = sanitize_label(name).unwrap_or_else(|| id.clone());
            libraries.push(label.clone());
            entries.push(AdapterLibraryEntry {
                key: id.clone(),
                name: label,
            });
        }
    }
    (libraries, entries)
}

async fn fetch_views(
    http: &AdapterHttp,
    base: &AdapterUrl,
    secret: &AdapterSecret,
    user_id: &str,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<Vec<View>, AdapterError> {
    // Hiding a library from My Media is a display preference. Keep its
    // membership when replacing the root inventory with per-view crawls.
    let views_url =
        base.join_segments(&["Users", user_id, "Views"], &[("IncludeHidden", "true")])?;
    let views_resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::GET,
                url: views_url,
                headers: headers.to_vec(),
                body: None,
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            MAX_API_BYTES,
        )
        .await?;
    if views_resp.status == 401 || views_resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if !(200..300).contains(&views_resp.status) {
        return Err(AdapterError::Status(views_resp.status));
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Views {
        #[serde(default)]
        items: Vec<RawView>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct RawView {
        id: String,
        #[serde(default)]
        name: String,
        collection_type: Option<String>,
    }
    let parsed: Views =
        serde_json::from_slice(&views_resp.body).map_err(|_| AdapterError::InvalidResponse)?;
    Ok(parsed
        .items
        .into_iter()
        .filter(|v| valid_jellyfin_id(&v.id))
        .filter(|v| {
            // Virtual aggregations can repeat the entire video library. Keep
            // explicit choices, mixed libraries and older servers without a type.
            let Some(kind) = &v.collection_type else {
                return true;
            };
            !matches!(
                kind.to_ascii_lowercase().as_str(),
                "playlists"
                    | "boxsets"
                    | "folders"
                    | "livetv"
                    | "music"
                    | "books"
                    | "photos"
                    | "trailers"
            ) || secret
                .libraries
                .iter()
                .any(|name| matches_view(&v.id, &v.name, name))
        })
        .map(|v| View {
            video: v.collection_type.as_deref().is_some_and(|kind| {
                kind.eq_ignore_ascii_case("homevideos") || kind.eq_ignore_ascii_case("musicvideos")
            }),
            id: v.id,
            name: v.name,
        })
        .collect())
}

fn matches_view(id: &str, name: &str, wanted: &str) -> bool {
    let wanted = wanted.trim();
    id == wanted || name.eq_ignore_ascii_case(wanted)
}

struct SeriesMeta {
    tmdb: Option<i64>,
    imdb: Option<String>,
    tvdb: Option<i64>,
    genres: Vec<String>,
    official_rating: Option<String>,
}

type SeriesProviderMap = HashMap<String, SeriesMeta>;

pub async fn sync_inventory(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    device_id: &str,
    slots: &tokio::sync::Semaphore,
) -> Result<(AdapterProbeResult, Vec<RawAdapterItem>, bool), AdapterError> {
    let probe_res = probe(http, secret, device_id).await?;
    crawl(http, secret, device_id, slots, probe_res).await
}

pub(super) async fn crawl(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    device_id: &str,
    slots: &tokio::sync::Semaphore,
    mut probe_res: AdapterProbeResult,
) -> Result<(AdapterProbeResult, Vec<RawAdapterItem>, bool), AdapterError> {
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let timeout = Duration::from_millis(adapter_timeout_ms(secret.timeout_ms));
    let headers = auth_headers(secret, device_id)?;
    let user_id = probe_res
        .resolved_user_id
        .as_deref()
        .ok_or(AdapterError::Unauthorized)?;

    // Resolve view ParentIds so every crawled item carries its view membership key
    // and unselected libraries (when configured) are never crawled or indexed.
    let parent_scopes: Vec<Option<String>> = if secret.libraries.is_empty() {
        if probe_res.library_entries.is_empty() {
            vec![None]
        } else {
            probe_res
                .library_entries
                .iter()
                .map(|entry| Some(entry.key.clone()))
                .collect()
        }
    } else {
        let views = fetch_views(http, &base, secret, user_id, &headers, timeout).await?;
        let (libraries, library_entries) = build_view_entries(&views);
        probe_res.video_libraries = video_views(&views);
        if !libraries.is_empty() {
            probe_res.libraries = libraries;
        }
        if !library_entries.is_empty() {
            probe_res.library_entries = library_entries;
        }
        let mut selected = Vec::new();
        for want in &secret.libraries {
            let matched = views.iter().find(|v| matches_view(&v.id, &v.name, want));
            let Some(View { id, .. }) = matched else {
                return Err(AdapterError::InvalidConfig(
                    "configured Jellyfin library was not found on server",
                ));
            };
            if !selected
                .iter()
                .any(|existing: &Option<String>| existing.as_deref() == Some(id))
            {
                selected.push(Some(id.clone()));
            }
        }
        if selected.is_empty() {
            return Err(AdapterError::InvalidConfig(
                "configured Jellyfin library list matched no views",
            ));
        }
        selected
    };

    let mut inventory = Inventory::default();
    // The first video request can share a round trip with series lookups.
    // Always consume every series before converting the first episode.
    let views = parent_scopes.len();
    let mut offset = 0;
    while offset < 2 * views {
        // Never start two heavy video views together. Each already uses the
        // full prefetch window to read its remaining pages.
        let end = if offset < views {
            (offset + PAGE_PREFETCH).min(views + 1)
        } else {
            offset + 1
        };
        let starts = (offset..end).map(|index| {
            let query = ItemsQuery {
                http,
                base: &base,
                secret,
                user_id,
                headers: &headers,
                timeout,
                slots,
                parent_id: parent_scopes[index % views].as_deref(),
                series: index < views,
                video: parent_scopes[index % views]
                    .as_ref()
                    .is_some_and(|id| probe_res.video_libraries.contains(id)),
            };
            async move {
                let first = query.page(0, PAGE_SIZE).await;
                (query, Some(first))
            }
        });
        // Finish the batch before paging so no suspended request holds
        // a shared HTTP permit. join_all preserves the server's view order.
        let mut batch = futures::future::join_all(starts).await;
        // Never splice a first page from before a long crawl onto a later
        // window. Release any such page now and restart it at offset zero.
        let mut paged = false;
        for (_, first) in &mut batch {
            match first {
                Some(Ok((page, _)))
                    if !page.items.is_empty() && page.items.len() < page.total_record_count =>
                {
                    if paged {
                        *first = None;
                    }
                    paged = true;
                }
                Some(Err(AdapterError::TooLarge)) => paged = true,
                _ => {}
            }
        }
        for (query, first) in batch {
            if !inventory.read_view(&query, first).await? {
                return Ok((probe_res, inventory.items, false));
            }
        }
        offset = end;
    }
    Ok((probe_res, inventory.items, true))
}

#[derive(Default)]
struct Inventory {
    series: SeriesProviderMap,
    items: Vec<RawAdapterItem>,
    indices: HashMap<String, usize>,
}

impl Inventory {
    async fn read_view(
        &mut self,
        query: &ItemsQuery<'_>,
        mut first_page: Option<Result<(ItemsResponse, usize), AdapterError>>,
    ) -> Result<bool, AdapterError> {
        // Pages are requested ahead (tagged with their StartIndex and Limit)
        // and consumed strictly in order. Any cursor mismatch (short page) or
        // adaptive page-size change drops in-flight speculation and recalculates
        // offsets from the exact sequential cursor `start`.
        let mut sizer = AdaptivePageSizer::new(PAGE_SIZE, MAX_API_BYTES);
        let mut ahead = FuturesOrdered::new();
        let mut ahead_starts = VecDeque::new();
        let mut spec_next = 0usize;
        let mut start = 0usize;
        let mut requests_sent = 1usize;
        let mut scope_seen = HashSet::new();
        let mut expected_total = None;
        let folders = if query.video && !query.series {
            query.folders().await?
        } else {
            Vec::new()
        };

        loop {
            let (page, body_bytes) = loop {
                let current_limit = sizer.limit();
                let res = loop {
                    if let Some(result) = first_page.take() {
                        break result;
                    }
                    match ahead.next().await {
                        Some((s, lim, res)) => {
                            ahead_starts.pop_front();
                            if s == start && lim == current_limit {
                                break res;
                            }
                            ahead = FuturesOrdered::new();
                            ahead_starts.clear();
                        }
                        None => {
                            if requests_sent >= MAX_PAGE_REQUESTS {
                                return Ok(false);
                            }
                            requests_sent += 1;
                            break query.page(start, current_limit).await;
                        }
                    }
                };
                match res {
                    Ok(ok) => break ok,
                    Err(AdapterError::TooLarge) => {
                        ahead = FuturesOrdered::new();
                        ahead_starts.clear();
                        if sizer.on_too_large().is_none() {
                            return Err(AdapterError::TooLarge);
                        }
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            };

            let got = page.items.len();
            if !page.matches_window(start, &mut expected_total) {
                return Ok(false);
            }

            for item in page.items {
                // A duplicate within this view can hide a row at the next offset.
                // The same item in two different views is still valid.
                if !scope_seen.insert(item.id.clone()) {
                    return Ok(false);
                }
                if query.series {
                    if self.series.len() >= MAX_ITEMS && !self.series.contains_key(&item.id) {
                        return Ok(false);
                    }
                    record_series(&mut self.series, item);
                    continue;
                }
                if !valid_jellyfin_id(&item.id) {
                    return Ok(false);
                }
                if let Some(converted) = convert_item(
                    item,
                    &self.series,
                    query.parent_id,
                    query.video.then_some(folders.as_slice()),
                    query.secret.import_watch_state,
                ) {
                    if let Some(&existing) = self.indices.get(&converted.upstream_id) {
                        self.items[existing].merge(converted);
                        continue;
                    }
                    if self.items.len() >= MAX_ITEMS {
                        return Ok(false);
                    }
                    self.indices
                        .insert(converted.upstream_id.clone(), self.items.len());
                    self.items.push(converted);
                }
            }
            if start + got == page.total_record_count {
                break;
            }
            start += got;

            let limit_grew = sizer.on_success(got, body_bytes);
            let next_limit = sizer.limit();
            if limit_grew || ahead_starts.front().copied() != Some(start) {
                ahead = FuturesOrdered::new();
                ahead_starts.clear();
                spec_next = start;
            }
            let step = if limit_grew {
                next_limit
            } else {
                got.min(next_limit).max(1)
            };
            let target_prefetch = if query.series || limit_grew {
                1
            } else {
                PAGE_PREFETCH
            };
            while ahead.len() < target_prefetch
                && spec_next < page.total_record_count
                && requests_sent < MAX_PAGE_REQUESTS
            {
                let s = spec_next;
                let lim = next_limit;
                requests_sent += 1;
                ahead_starts.push_back(s);
                ahead.push_back(async move { (s, lim, query.page(s, lim).await) });
                spec_next = spec_next.saturating_add(step);
            }
        }
        Ok(true)
    }
}

fn record_series(series_providers: &mut SeriesProviderMap, s: JfItem) {
    let (tmdb, imdb, tvdb) = extract_provider_ids(&s.provider_ids);
    let official_rating = s
        .official_rating
        .as_deref()
        .and_then(sanitize_certification);
    series_providers
        .entry(s.id)
        .and_modify(|existing| {
            if existing.tmdb.is_none() {
                existing.tmdb = tmdb;
            }
            if existing.imdb.is_none() {
                existing.imdb.clone_from(&imdb);
            }
            if existing.tvdb.is_none() {
                existing.tvdb = tvdb;
            }
            if existing.genres.is_empty() {
                existing.genres.clone_from(&s.genres);
            }
            super::merge_certification(&mut existing.official_rating, official_rating.clone());
        })
        .or_insert(SeriesMeta {
            tmdb,
            imdb,
            tvdb,
            genres: s.genres,
            official_rating,
        });
}

/// Bounded lookahead for view starts and media pages.
const PAGE_PREFETCH: usize = 3;

struct ItemsQuery<'a> {
    http: &'a AdapterHttp,
    base: &'a AdapterUrl,
    secret: &'a AdapterSecret,
    user_id: &'a str,
    headers: &'a [(String, String)],
    timeout: Duration,
    parent_id: Option<&'a str>,
    slots: &'a tokio::sync::Semaphore,
    series: bool,
    video: bool,
}

/// A folder directly below a library.
struct Folder {
    path: ServerPath,
    shown: AdapterFolder,
}

impl Folder {
    fn read(item: JfItem) -> Option<Self> {
        if !item.item_type.eq_ignore_ascii_case("Folder") {
            return None;
        }
        let path = ServerPath::parse(&item.path?)?;
        Some(Self {
            shown: AdapterFolder {
                // Names are shortened for display, and two can be the same.
                id: if item.id.trim().is_empty() {
                    path.id()
                } else {
                    item.id
                },
                name: ServerPath::display_name(&[&item.name, path.name()]),
            },
            path,
        })
    }
}

/// The innermost of `folders` that `file` is in.
fn folder_of(folders: &[Folder], file: &str) -> Option<AdapterFolder> {
    let file = ServerPath::parse(file)?;
    folders
        .iter()
        .filter(|folder| folder.path.holds(&file))
        .max_by_key(|folder| folder.path.depth())
        .map(|folder| folder.shown.clone())
}

impl ItemsQuery<'_> {
    async fn page(
        &self,
        start: usize,
        limit: usize,
    ) -> Result<(ItemsResponse, usize), AdapterError> {
        let start_s = start.to_string();
        let limit_s = limit.to_string();
        const TITLE_FIELDS: &str = "ProviderIds,MediaSources,Path,Overview,Genres,DateCreated";
        let (types, fields) = if self.series {
            ("Series", "ProviderIds,Genres")
        } else if self.video {
            ("Video,MusicVideo,Movie,Episode", TITLE_FIELDS)
        } else {
            ("Movie,Episode", TITLE_FIELDS)
        };
        let mut query = vec![
            ("Recursive", "true"),
            ("IncludeItemTypes", types),
            ("Fields", fields),
            ("StartIndex", start_s.as_str()),
            ("Limit", limit_s.as_str()),
        ];
        if !self.series {
            query.push((
                "EnableUserData",
                if self.secret.import_watch_state {
                    "true"
                } else {
                    "false"
                },
            ));
        }
        if let Some(pid) = self.parent_id {
            query.push(("ParentId", pid));
        }
        self.fetch(&query).await
    }

    /// What the server shows at the top of this library. Only it knows where
    /// the library's own folders end and the user's begin.
    async fn folders(&self) -> Result<Vec<Folder>, AdapterError> {
        let mut folders = Vec::new();
        let mut start = 0;
        for _ in 0..MAX_PAGE_REQUESTS {
            let (start_s, limit_s) = (start.to_string(), PAGE_SIZE.to_string());
            let (page, _) = self
                .fetch(&[
                    ("ParentId", self.parent_id.unwrap_or_default()),
                    ("Fields", "Path"),
                    ("EnableUserData", "false"),
                    ("StartIndex", &start_s),
                    ("Limit", &limit_s),
                ])
                .await?;
            let got = page.items.len();
            folders.extend(page.items.into_iter().filter_map(Folder::read));
            start += got;
            if got == 0 || start >= page.total_record_count {
                break;
            }
        }
        Ok(folders)
    }

    async fn fetch(&self, query: &[(&str, &str)]) -> Result<(ItemsResponse, usize), AdapterError> {
        let url = self
            .base
            .join_segments(&["Users", self.user_id, "Items"], query)?;
        let _slot = self.slots.acquire().await;
        let resp = self
            .http
            .execute_capped(
                self.secret.scope(),
                AdapterRequest {
                    method: Method::GET,
                    url,
                    headers: self.headers.to_vec(),
                    body: None,
                    timeout: self.timeout,
                    allow_public_media_redirect: false,
                    webdav_root_prefix: None,
                },
                MAX_API_BYTES,
            )
            .await?;
        if resp.status == 401 || resp.status == 403 {
            return Err(AdapterError::Unauthorized);
        }
        if !(200..300).contains(&resp.status) {
            return Err(AdapterError::Status(resp.status));
        }
        let body_bytes = resp.body.len();
        let parsed =
            serde_json::from_slice(&resp.body).map_err(|_| AdapterError::InvalidResponse)?;
        Ok((parsed, body_bytes))
    }
}

fn extract_provider_ids(
    map: &HashMap<String, Option<String>>,
) -> (Option<i64>, Option<String>, Option<i64>) {
    let get = |needle: &str| -> Option<&str> {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(needle))
            .and_then(|(_, v)| v.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let tmdb = get("Tmdb").and_then(parse_positive_i64);
    let imdb = get("Imdb")
        .map(str::to_ascii_lowercase)
        .filter(|s| s.starts_with("tt") && s[2..].bytes().all(|b| b.is_ascii_digit()));
    let tvdb = get("Tvdb").and_then(parse_positive_i64);
    (tmdb, imdb, tvdb)
}

fn convert_item(
    item: JfItem,
    series_providers: &SeriesProviderMap,
    view_id: Option<&str>,
    videos: Option<&[Folder]>,
    import_watch: bool,
) -> Option<RawAdapterItem> {
    // Whatever the server takes it for, in a home video library it is a video.
    let video = videos.is_some();
    let is_episode = !video && item.item_type.eq_ignore_ascii_case("Episode");
    let is_movie = video || item.item_type.eq_ignore_ascii_case("Movie");
    if !is_episode && !is_movie {
        return None;
    }

    let (mut tmdb_id, mut imdb_id, mut tvdb_id) = if is_movie && !video {
        extract_provider_ids(&item.provider_ids)
    } else {
        // Episode-level ProviderIds identify the episode, NOT the parent show.
        // Never leak episode IDs into show-level canonical matching.
        (None, None, None)
    };
    let mut genres = item.genres;
    let mut display_title = item.name.as_str();
    let mut certification = item
        .official_rating
        .as_deref()
        .and_then(sanitize_certification);

    if is_episode {
        if let Some(series_name) = item.series_name.as_deref().filter(|s| !s.trim().is_empty()) {
            display_title = series_name;
        }
        if let Some(sid) = item.series_id.as_deref()
            && let Some(series) = series_providers.get(sid)
        {
            tmdb_id = series.tmdb;
            imdb_id.clone_from(&series.imdb);
            tvdb_id = series.tvdb;
            if genres.is_empty() {
                genres.clone_from(&series.genres);
            }
            if certification.is_none() {
                certification.clone_from(&series.official_rating);
            }
        }
    }

    let is_anime = genres.iter().any(|g| g.eq_ignore_ascii_case("Anime"));
    let media_kind = if is_movie {
        MediaKind::Movie
    } else if is_anime {
        MediaKind::Anime
    } else {
        MediaKind::Series
    };

    let title = clamp_str(display_title, 512);
    let videos = videos
        .zip(view_id)
        .map(|(folders, library)| AdapterVideo {
            library: library.to_owned(),
            title: title.clone(),
            folder: item
                .path
                .as_deref()
                .and_then(|path| folder_of(folders, path)),
        })
        .into_iter()
        .collect();
    let sources = if item.media_sources.is_empty() {
        vec![JfMediaSource {
            id: Some(item.id.clone()),
            path: item.path.clone(),
            name: Some(item.name.clone()),
            container: None,
            size: None,
            bitrate: None,
            run_time_ticks: item.run_time_ticks,
            e_tag: None,
            supports_direct_stream: Some(true),
            is_infinite_stream: Some(false),
            media_streams: Vec::new(),
        }]
    } else {
        item.media_sources
    };

    // Most items have a single playable edition.
    let mut variants = Vec::with_capacity(1);
    for src in sources {
        if src.is_infinite_stream == Some(true) || src.supports_direct_stream == Some(false) {
            continue;
        }
        let source_id = src.id.as_deref().unwrap_or(&item.id);
        if !valid_jellyfin_id(source_id) {
            continue;
        }
        let raw_name = src
            .path
            .as_deref()
            .or(item.path.as_deref())
            .and_then(|p| p.rsplit(['/', '\\']).next())
            .filter(|s| !s.trim().is_empty())
            .or(src.name.as_deref())
            .unwrap_or(&item.name);
        let filename = clamp_str(raw_name, 512);
        let size_bytes = src.size.unwrap_or(0).max(0) as u64;
        let duration_ms = src
            .run_time_ticks
            .or(item.run_time_ticks)
            .filter(|&t| t > 0)
            .map(|t| t / TICKS_PER_MS);
        let container = normalize_container(src.container.as_deref(), &filename);
        let revision = format!(
            "jf:{}:{}:{}:{}",
            source_id,
            src.e_tag.as_deref().unwrap_or(""),
            size_bytes,
            duration_ms.unwrap_or(0)
        );
        let facts = build_jellyfin_facts(&src, &container, size_bytes, duration_ms);
        let locator_value = format!("{}:{}", item.id, source_id);
        variants.push(RawAdapterVariant {
            locator_kind: "jellyfin_source".into(),
            locator_value,
            filename,
            container: Some(container),
            size_bytes,
            duration_ms,
            bitrate_bps: src.bitrate.filter(|&b| b > 0),
            revision,
            facts,
            sidecars: Vec::new(),
        });
    }

    if variants.is_empty() {
        return None;
    }

    let primary_tag = item.image_tags.get("Primary");
    let backdrop_tag = item.backdrop_image_tags.first();
    let logo_tag = item.image_tags.get("Logo");
    let art_tag = primary_tag.or(backdrop_tag).or(logo_tag).cloned();

    let units = if is_episode {
        match (item.parent_index_number, item.index_number) {
            (Some(season), Some(first)) if season >= 0 && first > 0 => {
                // A longer or backwards range is bad metadata. Its first
                // number still is what the server calls the file.
                let last = item
                    .index_number_end
                    .filter(|last| (first..first.saturating_add(MAX_FILE_EPISODES)).contains(last))
                    .unwrap_or(first);
                (first..=last)
                    .map(|episode| velvet_db::adapters::AdapterUnit {
                        season,
                        episode,
                        abs_episode: None,
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let watch = if import_watch {
        item.user_data.and_then(|ud| {
            let pos = (ud.playback_position_ticks.max(0) as f64) / TICKS_PER_SEC;
            let dur = item
                .run_time_ticks
                .filter(|&t| t > 0)
                .map(|t| (t as f64) / TICKS_PER_SEC);
            if !ud.played && pos <= 0.0 {
                return None;
            }
            let updated_at = ud
                .last_played_date
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Utc));
            Some(RawWatchObservation {
                position_secs: pos,
                duration_secs: dur,
                watched: ud.played,
                updated_at,
            })
        })
    } else {
        None
    };

    let runtime_mins = item
        .run_time_ticks
        .filter(|&t| t > 0)
        .map(|t| t / (TICKS_PER_MS * 60_000));

    Some(RawAdapterItem {
        upstream_id: item.id,
        parent_upstream_id: item.series_id.filter(|_| !video),
        media_kind,
        title,
        year: item.production_year.filter(|&y| (1880..=2100).contains(&y)),
        overview: clamp_str(item.overview.as_deref().unwrap_or(""), 8192),
        genres: genres
            .into_iter()
            .filter_map(|g| sanitize_label(&g))
            .take(8)
            .collect(),
        runtime_mins,
        tmdb_id,
        imdb_id,
        tvdb_id,
        units,
        variants,
        has_poster: primary_tag.is_some(),
        has_backdrop: backdrop_tag.is_some(),
        has_logo: logo_tag.is_some(),
        poster_has_title: true,
        art_tag,
        date_added: item.date_created,
        watch,
        certification,
        library_keys: view_id.map(|id| vec![id.to_owned()]).unwrap_or_default(),
        video,
        videos,
    })
}

fn build_jellyfin_facts(
    src: &JfMediaSource,
    container: &str,
    size_bytes: u64,
    duration_ms: Option<i64>,
) -> Option<ReleaseFactsRow> {
    if src.media_streams.is_empty() {
        return None;
    }
    let mut vcodec = None;
    let mut width = None;
    let mut height = None;
    let mut bit_depth = None;
    let mut hdr = None;
    let mut dv_profile = None;
    let mut dv_bl_compat = None;
    let mut dv_has_el = false;
    let mut audio_tracks = Vec::new();
    let mut sub_tracks = Vec::new();

    for (i, st) in src.media_streams.iter().enumerate() {
        let idx = st.index.unwrap_or(i as u32);
        if st.stream_type.eq_ignore_ascii_case("Video") && vcodec.is_none() {
            vcodec = st.codec.as_deref().and_then(normalize_video_codec);
            width = st.width.filter(|&w| w > 0);
            height = st.height.filter(|&h| h > 0);
            bit_depth = st.bit_depth.filter(|&b| b > 0);
            dv_profile = st.dv_profile.filter(|&p| p > 0);
            dv_bl_compat = st.dv_bl_signal_compatibility_id.filter(|&b| b >= 0);
            dv_has_el = st.el_present_flag.unwrap_or(0) != 0;
            hdr = classify_jellyfin_hdr(
                st.video_range_type.as_deref(),
                st.video_range.as_deref(),
                dv_profile,
                dv_bl_compat,
            );
        } else if st.stream_type.eq_ignore_ascii_case("Audio") {
            let codec = normalize_audio_codec(st.codec.as_deref(), st.profile.as_deref());
            audio_tracks.push(AudioTrackJson {
                track_idx: idx,
                codec: codec.into(),
                channels: st.channels,
                lang: st
                    .language
                    .as_deref()
                    .and_then(crate::subtitles::normalize_lang_code),
                title: st.display_title.as_deref().and_then(sanitize_label),
                is_default: st.is_default.unwrap_or(false),
                is_commentary: st
                    .display_title
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains("commentary")),
            });
        } else if st.stream_type.eq_ignore_ascii_case("Subtitle") {
            let codec = normalize_sub_codec(st.codec.as_deref());
            sub_tracks.push(SubTrackJson {
                track_idx: idx,
                codec: codec.into(),
                lang: st
                    .language
                    .as_deref()
                    .and_then(crate::subtitles::normalize_lang_code),
                title: st.display_title.as_deref().and_then(sanitize_label),
                is_default: st.is_default.unwrap_or(false),
                is_forced: st.is_forced.unwrap_or(false),
                is_sdh: st.is_hearing_impaired.unwrap_or(false),
            });
        }
    }

    let mut evidence = EVIDENCE_TRACKS_COMPLETE;
    if hdr.is_some() {
        evidence |= EVIDENCE_HDR;
    }

    Some(ReleaseFactsRow {
        info_hash: String::new(), // populated with variant.facts_hash during sync
        file_idx: 0,
        container: container.to_owned(),
        duration_ms,
        vcodec: vcodec.map(str::to_owned),
        width,
        height,
        bit_depth,
        fps_num: None,
        fps_den: None,
        hdr: hdr.map(str::to_owned),
        dv_profile,
        dv_bl_compat,
        dv_has_el,
        has_cues: -1, // unknown until byte-probed
        has_font_attachments: false,
        attachment_bytes: 0,
        has_ordered_chapters: false,
        os_file_hash: None,
        size_bytes: (size_bytes > 0).then_some(size_bytes as i64),
        audio_tracks_json: serde_json::to_string(&audio_tracks).unwrap_or_else(|_| "[]".into()),
        sub_tracks_json: serde_json::to_string(&sub_tracks).unwrap_or_else(|_| "[]".into()),
        evidence,
        probed_at: Utc::now(),
    })
}

fn classify_jellyfin_hdr(
    range_type: Option<&str>,
    range: Option<&str>,
    dv_profile: Option<i64>,
    dv_bl_compat: Option<i64>,
) -> Option<&'static str> {
    let rt = range_type.unwrap_or("").trim().to_ascii_uppercase();
    if rt.contains("DOVIWITHHDR10") || rt.contains("DOVIWITHHDR10PLUS") {
        return Some("dv_hdr10");
    }
    if rt.contains("DOVI") || dv_profile.is_some() {
        return if matches!(dv_bl_compat, Some(1 | 6)) {
            Some("dv_hdr10")
        } else {
            Some("dv")
        };
    }
    if rt.contains("HDR10PLUS") {
        return Some("hdr10_plus");
    }
    if rt.contains("HDR10") {
        return Some("hdr10");
    }
    if rt.contains("HLG") {
        return Some("hlg");
    }
    if rt == "SDR" || range.is_some_and(|r| r.eq_ignore_ascii_case("SDR")) {
        return Some("sdr");
    }
    None
}

pub fn build_media_request(
    secret: &AdapterSecret,
    device_id: &str,
    source: &AdapterSource,
    range_header: Option<String>,
) -> Result<AdapterRequest, AdapterError> {
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let mut headers = auth_headers(secret, device_id)?;
    headers.push(("Accept-Encoding".into(), "identity".into()));
    if let Some(range) = range_header {
        headers.push(("Range".into(), range));
    }
    let (item_id, media_source_id) = source
        .locator_value
        .split_once(':')
        .unwrap_or((&source.upstream_id, &source.upstream_id));
    if !valid_jellyfin_id(item_id) || !valid_jellyfin_id(media_source_id) {
        return Err(AdapterError::InvalidResponse);
    }
    let url = base.join_segments(
        &["Videos", item_id, "stream"],
        &[("static", "true"), ("MediaSourceId", media_source_id)],
    )?;
    Ok(AdapterRequest {
        method: Method::GET,
        url,
        headers,
        body: None,
        timeout: Duration::from_millis(adapter_timeout_ms(secret.timeout_ms)),
        allow_public_media_redirect: false,
        webdav_root_prefix: None,
    })
}

pub fn build_art_request(
    secret: &AdapterSecret,
    device_id: &str,
    upstream_id: &str,
    variant: ArtworkVariant,
) -> Result<AdapterRequest, AdapterError> {
    if !valid_jellyfin_id(upstream_id) {
        return Err(AdapterError::InvalidResponse);
    }
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let headers = auth_headers(secret, device_id)?;
    let image_type = match variant {
        ArtworkVariant::Poster => "Primary",
        ArtworkVariant::Backdrop | ArtworkVariant::Landscape => "Backdrop",
        ArtworkVariant::Clearlogo => "Logo",
    };
    let (w, _) = variant.target_size();
    let max_w = (w * 2).to_string();
    let url = base.join_segments(
        &["Items", upstream_id, "Images", image_type],
        &[("maxWidth", &max_w), ("quality", "90")],
    )?;
    Ok(AdapterRequest {
        method: Method::GET,
        url,
        headers,
        body: None,
        timeout: Duration::from_millis(adapter_timeout_ms(secret.timeout_ms)),
        allow_public_media_redirect: false,
        webdav_root_prefix: None,
    })
}

pub async fn report_progress(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    device_id: &str,
    upstream_id: &str,
    position_secs: f64,
    stopped: bool,
) -> Result<(), AdapterError> {
    if !valid_jellyfin_id(upstream_id) {
        return Err(AdapterError::InvalidResponse);
    }
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let mut headers = auth_headers(secret, device_id)?;
    headers.push(("Content-Type".into(), "application/json".into()));
    let ticks = (position_secs.max(0.0) * TICKS_PER_SEC).round() as i64;
    let endpoint = if stopped {
        base.join_segments(&["Sessions", "Playing", "Stopped"], &[])?
    } else {
        base.join_segments(&["Sessions", "Playing", "Progress"], &[])?
    };
    let body = serde_json::to_vec(&json!({
        "ItemId": upstream_id,
        "PositionTicks": ticks,
        "PlayMethod": "DirectPlay",
        "IsPaused": false,
        "CanSeek": true,
    }))
    .map_err(|_| AdapterError::InvalidResponse)?;
    let resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::POST,
                url: endpoint,
                headers: headers.clone(),
                body: Some(body),
                timeout: Duration::from_millis(adapter_timeout_ms(secret.timeout_ms)),
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            64 * 1024,
        )
        .await?;
    if resp.status == 401 || resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if !(200..300).contains(&resp.status) {
        return Err(AdapterError::Status(resp.status));
    }
    // Also persist user-scoped PlaybackPositionTicks directly so server API-key
    // configurations (which have no user attached to /Sessions/Playing) still save
    // resume position for the resolved Jellyfin user.
    let timeout = Duration::from_millis(adapter_timeout_ms(secret.timeout_ms));
    if let Ok(user_id) = resolve_user_id(http, &base, secret, &headers, timeout).await
        && let Ok(ud_url) =
            base.join_segments(&["Users", &user_id, "Items", upstream_id, "UserData"], &[])
        && let Ok(ud_body) = serde_json::to_vec(&json!({
            "PlaybackPositionTicks": ticks,
        }))
    {
        let _ = http
            .execute_capped(
                secret.scope(),
                AdapterRequest {
                    method: Method::POST,
                    url: ud_url,
                    headers,
                    body: Some(ud_body),
                    timeout,
                    allow_public_media_redirect: false,
                    webdav_root_prefix: None,
                },
                64 * 1024,
            )
            .await;
    }
    Ok(())
}

pub async fn set_watched(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    device_id: &str,
    upstream_id: &str,
    watched: bool,
) -> Result<(), AdapterError> {
    if !valid_jellyfin_id(upstream_id) {
        return Err(AdapterError::InvalidResponse);
    }
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let headers = auth_headers(secret, device_id)?;
    let timeout = Duration::from_millis(adapter_timeout_ms(secret.timeout_ms));
    let user_id = resolve_user_id(http, &base, secret, &headers, timeout).await?;
    let url = base.join_segments(&["Users", &user_id, "PlayedItems", upstream_id], &[])?;
    let resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: if watched {
                    Method::POST
                } else {
                    Method::DELETE
                },
                url,
                headers,
                body: None,
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            64 * 1024,
        )
        .await?;
    if resp.status == 401 || resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if !(200..300).contains(&resp.status) {
        return Err(AdapterError::Status(resp.status));
    }
    Ok(())
}
