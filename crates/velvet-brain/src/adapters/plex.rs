//! Plex Media Server adapter implementation.
//!
//! - Auth via `X-Plex-Token` + `X-Plex-Client-Identifier` headers ONLY (never in query strings).
//! - Requests `Accept: application/json`, with bounded XXE-proof XML fallback (`xml.rs`) for
//!   older or proxy-rewritten PMS responses.
//! - Enumerates `/library/sections` -> movies (`/all?includeGuids=1`) & episodes
//!   (`/allLeaves?includeGuids=1` with per-show fallback), normalizes modern + legacy Plex GUIDs
//!   (`tmdb://`, `imdb://`, `tvdb://`, `com.plexapp.agents.*`), extracts `Media`/`Part`/`Stream`
//!   facts for Goose v2, relays original `/library/parts/{id}/file` byte ranges, and supports
//!   opt-in `/:/timeline` + `/:/scrobble` / `/:/unscrobble`.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::http::Method;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use serde::Deserialize;
use velvet_artwork::ArtworkVariant;
use velvet_db::ReleaseFactsRow;
use velvet_plugins::{AdapterSecret, adapter_timeout_ms, sanitize_label};
use velvet_proto::{AdapterKind, MediaKind, profiles::AdapterLibraryEntry};

use super::proxy::{AdapterError, AdapterHttp, AdapterRequest, AdapterSource, AdapterUrl};
use super::xml::{XmlNode, parse_xml};
use super::{
    AdapterProbeResult, AdaptivePageSizer, MAX_PAGE_REQUESTS, RawAdapterItem, RawAdapterVariant,
    RawWatchObservation, clamp_str, normalize_audio_codec, normalize_container,
    normalize_sub_codec, normalize_video_codec, parse_positive_i64, sanitize_certification,
};
use crate::preflight::{AudioTrackJson, EVIDENCE_HDR, EVIDENCE_TRACKS_COMPLETE, SubTrackJson};

const MAX_API_BYTES: usize = 8 * 1024 * 1024;
const PAGE_SIZE: usize = 500;
const MAX_ITEMS: usize = 50_000;

fn plex_headers(
    secret: &AdapterSecret,
    device_id: &str,
) -> Result<Vec<(String, String)>, AdapterError> {
    let token = secret
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or(AdapterError::Unauthorized)?;
    Ok(vec![
        ("X-Plex-Token".into(), token.to_owned()),
        ("X-Plex-Client-Identifier".into(), device_id.to_owned()),
        ("X-Plex-Product".into(), "Velvet".into()),
        ("X-Plex-Version".into(), env!("VELVET_VERSION").into()),
        ("Accept".into(), "application/json".into()),
    ])
}

pub(crate) fn valid_plex_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 20 && key.bytes().all(|b| b.is_ascii_digit())
}

/// Validate a Plex part locator strictly as `/library/parts/<digits>/...` (no traversal,
/// no query/fragment, no cross-endpoint paths).
pub(crate) fn valid_plex_part_key(key: &str) -> Option<Vec<&str>> {
    let stripped = key.strip_prefix('/')?;
    if stripped.contains('?') || stripped.contains('#') || stripped.contains('\\') {
        return None;
    }
    let segs: Vec<&str> = stripped.split('/').collect();
    if segs.len() < 4 || segs[0] != "library" || segs[1] != "parts" || !valid_plex_key(segs[2]) {
        return None;
    }
    if segs.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return None;
    }
    Some(segs)
}

fn de_opt_i64_or_str<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrStr {
        Int(i64),
        Uint(u64),
        Str(String),
    }
    Ok(match Option::<NumOrStr>::deserialize(deserializer)? {
        Some(NumOrStr::Int(v)) => Some(v),
        Some(NumOrStr::Uint(v)) => i64::try_from(v).ok(),
        Some(NumOrStr::Str(s)) => s.trim().parse::<i64>().ok(),
        None => None,
    })
}

fn de_opt_usize_or_str<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(de_opt_i64_or_str(deserializer)?.and_then(|v| usize::try_from(v).ok()))
}

fn de_opt_u32_or_str<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(de_opt_i64_or_str(deserializer)?.and_then(|v| u32::try_from(v).ok()))
}

fn de_opt_u8_or_str<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(de_opt_i64_or_str(deserializer)?.and_then(|v| u8::try_from(v).ok()))
}

fn de_opt_bool_or_int<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BoolOrInt {
        Bool(bool),
        Int(i64),
        Str(String),
    }
    Ok(match Option::<BoolOrInt>::deserialize(deserializer)? {
        Some(BoolOrInt::Bool(b)) => Some(b),
        Some(BoolOrInt::Int(v)) => Some(v != 0),
        Some(BoolOrInt::Str(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => Some(true),
            "0" | "false" | "no" => Some(false),
            _ => None,
        },
        None => None,
    })
}

#[derive(Deserialize)]
struct PlexEnvelope {
    #[serde(rename = "MediaContainer")]
    media_container: PlexContainer,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PlexContainer {
    #[serde(default)]
    friendly_name: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    machine_identifier: Option<String>,
    #[serde(default, deserialize_with = "de_opt_usize_or_str")]
    total_size: Option<usize>,
    #[serde(default, deserialize_with = "de_opt_usize_or_str")]
    offset: Option<usize>,
    #[serde(rename = "Directory", default)]
    directory: Vec<PlexDirectory>,
    #[serde(rename = "Metadata", default)]
    metadata: Vec<PlexMetadata>,
}

#[derive(Deserialize, Default)]
struct PlexDirectory {
    #[serde(default)]
    key: String,
    #[serde(default)]
    title: String,
    #[serde(rename = "type", default)]
    section_type: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(rename = "Location", default)]
    locations: Vec<PlexLocation>,
}

#[derive(Deserialize)]
struct PlexLocation {
    #[serde(default)]
    path: String,
}

/// Library types the crawl reads, `other` being what some servers call home videos.
fn is_video_section(section_type: &str) -> bool {
    matches!(section_type, "movie" | "show" | "other")
}

impl PlexDirectory {
    /// An "Other Videos" library: Plex has it as a movie library without a
    /// metadata agent.
    fn home_videos(&self) -> bool {
        self.section_type == "other"
            || (self.section_type == "movie"
                && self
                    .agent
                    .as_deref()
                    .is_some_and(|agent| agent.ends_with(".agents.none")))
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PlexMetadata {
    #[serde(default)]
    rating_key: String,
    #[serde(default)]
    grandparent_rating_key: Option<String>,
    #[serde(default)]
    grandparent_title: Option<String>,
    #[serde(rename = "type", default)]
    item_type: String,
    #[serde(default)]
    title: String,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    year: Option<i64>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    content_rating: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    duration: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    parent_index: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    index: Option<i64>,
    #[serde(default)]
    guid: Option<String>,
    #[serde(default)]
    thumb: Option<String>,
    #[serde(default)]
    art: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    added_at: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    view_offset: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    view_count: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    last_viewed_at: Option<i64>,
    #[serde(rename = "Genre", default)]
    genres: Vec<PlexTag>,
    #[serde(rename = "Guid", default)]
    guids: Vec<PlexGuid>,
    #[serde(rename = "Media", default)]
    media: Vec<PlexMedia>,
}

#[derive(Deserialize, Default)]
struct PlexTag {
    #[serde(default)]
    tag: String,
}

#[derive(Deserialize, Default)]
pub(crate) struct PlexGuid {
    #[serde(default)]
    pub(crate) id: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PlexMedia {
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    id: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    duration: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    bitrate: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    width: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    height: Option<i64>,
    #[serde(default)]
    video_codec: Option<String>,
    #[serde(default)]
    audio_codec: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u8_or_str")]
    audio_channels: Option<u8>,
    #[serde(default)]
    container: Option<String>,
    #[serde(rename = "Part", default)]
    parts: Vec<PlexPart>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PlexPart {
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    id: Option<i64>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    size: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    duration: Option<i64>,
    #[serde(default)]
    container: Option<String>,
    #[serde(rename = "Stream", default)]
    streams: Vec<PlexStream>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PlexStream {
    #[serde(default, deserialize_with = "de_opt_u32_or_str")]
    id: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_u8_or_str")]
    stream_type: Option<u8>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    width: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    height: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64_or_str")]
    bit_depth: Option<i64>,
    #[serde(default)]
    color_trc: Option<String>,
    #[serde(
        rename = "DOVIPresent",
        default,
        deserialize_with = "de_opt_bool_or_int"
    )]
    dovi_present: Option<bool>,
    #[serde(
        rename = "DOVIProfile",
        default,
        deserialize_with = "de_opt_i64_or_str"
    )]
    dovi_profile: Option<i64>,
    #[serde(
        rename = "DOVIBLCompatID",
        default,
        deserialize_with = "de_opt_i64_or_str"
    )]
    dovi_bl_compat_id: Option<i64>,
    #[serde(
        rename = "DOVIELPresent",
        default,
        deserialize_with = "de_opt_bool_or_int"
    )]
    dovi_el_present: Option<bool>,
    #[serde(default, deserialize_with = "de_opt_u8_or_str")]
    channels: Option<u8>,
    #[serde(default)]
    language_code: Option<String>,
    #[serde(default)]
    display_title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bool_or_int")]
    default: Option<bool>,
    #[serde(default, deserialize_with = "de_opt_bool_or_int")]
    forced: Option<bool>,
    #[serde(default, deserialize_with = "de_opt_bool_or_int")]
    hearing_impaired: Option<bool>,
}

fn parse_plex_container(body: &[u8]) -> Result<PlexContainer, AdapterError> {
    if let Ok(env) = serde_json::from_slice::<PlexEnvelope>(body) {
        return Ok(env.media_container);
    }
    // Bounded XML fallback for PMS instances returning XML despite Accept: application/json.
    let root = parse_xml(body).map_err(|_| AdapterError::NotAServer(AdapterKind::Plex))?;
    if root.local_name != "MediaContainer" {
        return Err(AdapterError::NotAServer(AdapterKind::Plex));
    }
    Ok(container_from_xml(&root))
}

fn container_from_xml(root: &XmlNode) -> PlexContainer {
    let mut c = PlexContainer {
        friendly_name: root.attr("friendlyName").map(str::to_owned),
        version: root.attr("version").map(str::to_owned),
        machine_identifier: root.attr("machineIdentifier").map(str::to_owned),
        total_size: root.attr("totalSize").and_then(|s| s.parse().ok()),
        offset: root.attr("offset").and_then(|s| s.parse().ok()),
        directory: Vec::new(),
        metadata: Vec::new(),
    };
    for child in &root.children {
        match child.local_name.as_str() {
            "Directory" => {
                if let (Some(key), Some(title), Some(ty)) =
                    (child.attr("key"), child.attr("title"), child.attr("type"))
                {
                    if is_video_section(ty) && child.attr("ratingKey").is_none() {
                        c.directory.push(PlexDirectory {
                            agent: child.attr("agent").map(str::to_owned),
                            locations: child
                                .children_named(None, "Location")
                                .filter_map(|l| l.attr("path"))
                                .map(|path| PlexLocation {
                                    path: path.to_owned(),
                                })
                                .collect(),
                            key: key.to_owned(),
                            title: title.to_owned(),
                            section_type: ty.to_owned(),
                        });
                    } else {
                        c.metadata.push(metadata_from_xml(child));
                    }
                }
            }
            "Video" => c.metadata.push(metadata_from_xml(child)),
            _ => {}
        }
    }
    c
}

fn metadata_from_xml(node: &XmlNode) -> PlexMetadata {
    let mut m = PlexMetadata {
        rating_key: node.attr("ratingKey").unwrap_or("").to_owned(),
        grandparent_rating_key: node.attr("grandparentRatingKey").map(str::to_owned),
        grandparent_title: node.attr("grandparentTitle").map(str::to_owned),
        item_type: node.attr("type").unwrap_or("").to_owned(),
        title: node.attr("title").unwrap_or("").to_owned(),
        year: node.attr("year").and_then(|s| s.parse().ok()),
        summary: node.attr("summary").map(str::to_owned),
        content_rating: node.attr("contentRating").map(str::to_owned),
        duration: node.attr("duration").and_then(|s| s.parse().ok()),
        parent_index: node.attr("parentIndex").and_then(|s| s.parse().ok()),
        index: node.attr("index").and_then(|s| s.parse().ok()),
        guid: node.attr("guid").map(str::to_owned),
        thumb: node.attr("thumb").map(str::to_owned),
        art: node.attr("art").map(str::to_owned),
        added_at: node.attr("addedAt").and_then(|s| s.parse().ok()),
        view_offset: node.attr("viewOffset").and_then(|s| s.parse().ok()),
        view_count: node.attr("viewCount").and_then(|s| s.parse().ok()),
        last_viewed_at: node.attr("lastViewedAt").and_then(|s| s.parse().ok()),
        ..Default::default()
    };
    for child in &node.children {
        match child.local_name.as_str() {
            "Genre" => {
                if let Some(t) = child.attr("tag") {
                    m.genres.push(PlexTag { tag: t.to_owned() });
                }
            }
            "Guid" => {
                if let Some(id) = child.attr("id") {
                    m.guids.push(PlexGuid { id: id.to_owned() });
                }
            }
            "Media" => {
                let mut media = PlexMedia {
                    id: child.attr("id").and_then(|s| s.parse().ok()),
                    duration: child.attr("duration").and_then(|s| s.parse().ok()),
                    bitrate: child.attr("bitrate").and_then(|s| s.parse().ok()),
                    width: child.attr("width").and_then(|s| s.parse().ok()),
                    height: child.attr("height").and_then(|s| s.parse().ok()),
                    video_codec: child.attr("videoCodec").map(str::to_owned),
                    audio_codec: child.attr("audioCodec").map(str::to_owned),
                    audio_channels: child.attr("audioChannels").and_then(|s| s.parse().ok()),
                    container: child.attr("container").map(str::to_owned),
                    parts: Vec::new(),
                };
                for part_node in child.children_named(None, "Part") {
                    let mut part = PlexPart {
                        id: part_node.attr("id").and_then(|s| s.parse().ok()),
                        key: part_node.attr("key").map(str::to_owned),
                        file: part_node.attr("file").map(str::to_owned),
                        size: part_node.attr("size").and_then(|s| s.parse().ok()),
                        duration: part_node.attr("duration").and_then(|s| s.parse().ok()),
                        container: part_node.attr("container").map(str::to_owned),
                        streams: Vec::new(),
                    };
                    for sn in part_node.children_named(None, "Stream") {
                        part.streams.push(PlexStream {
                            id: sn.attr("id").and_then(|s| s.parse().ok()),
                            stream_type: sn.attr("streamType").and_then(|s| s.parse().ok()),
                            codec: sn.attr("codec").map(str::to_owned),
                            profile: sn.attr("profile").map(str::to_owned),
                            width: sn.attr("width").and_then(|s| s.parse().ok()),
                            height: sn.attr("height").and_then(|s| s.parse().ok()),
                            bit_depth: sn.attr("bitDepth").and_then(|s| s.parse().ok()),
                            color_trc: sn.attr("colorTrc").map(str::to_owned),
                            dovi_present: sn
                                .attr("DOVIPresent")
                                .map(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                            dovi_profile: sn.attr("DOVIProfile").and_then(|s| s.parse().ok()),
                            dovi_bl_compat_id: sn
                                .attr("DOVIBLCompatID")
                                .and_then(|s| s.parse().ok()),
                            dovi_el_present: sn
                                .attr("DOVIELPresent")
                                .map(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                            channels: sn.attr("channels").and_then(|s| s.parse().ok()),
                            language_code: sn.attr("languageCode").map(str::to_owned),
                            display_title: sn.attr("displayTitle").map(str::to_owned),
                            default: sn
                                .attr("default")
                                .map(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                            forced: sn
                                .attr("forced")
                                .map(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                            hearing_impaired: sn
                                .attr("hearingImpaired")
                                .map(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                        });
                    }
                    media.parts.push(part);
                }
                m.media.push(media);
            }
            _ => {}
        }
    }
    m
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
    let headers = plex_headers(secret, device_id)?;

    let root_resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::GET,
                url: base.as_url().clone(),
                headers: headers.clone(),
                body: None,
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            MAX_API_BYTES,
        )
        .await?;
    if root_resp.status == 401 || root_resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if !(200..300).contains(&root_resp.status) {
        return Err(AdapterError::Status(root_resp.status));
    }
    let root = parse_plex_container(&root_resp.body)?;
    observe(root.machine_identifier.as_deref(), None);
    if let Some(pinned) = secret.server_id.as_deref().filter(|s| !s.is_empty())
        && root.machine_identifier.as_deref() != Some(pinned)
    {
        return Err(AdapterError::ServerMismatch);
    }

    let sec_url = base.join_segments(&["library", "sections"], &[])?;
    let sec_resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::GET,
                url: sec_url,
                headers,
                body: None,
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            MAX_API_BYTES,
        )
        .await?;
    if sec_resp.status == 401 || sec_resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    let mut libraries = Vec::new();
    let mut library_entries = Vec::new();
    let mut video_libraries = Vec::new();
    if (200..300).contains(&sec_resp.status)
        && let Ok(sec) = parse_plex_container(&sec_resp.body)
    {
        (libraries, library_entries) = build_section_entries(&sec.directory);
        video_libraries.extend(
            sec.directory
                .into_iter()
                .filter(PlexDirectory::home_videos)
                .map(|section| section.key),
        );
    }

    Ok(AdapterProbeResult {
        server_id: root.machine_identifier,
        server_name: root.friendly_name.as_deref().and_then(sanitize_label),
        server_version: root.version.as_deref().and_then(sanitize_label),
        resolved_user_id: None,
        libraries,
        library_entries,
        video_libraries,
        lan: base.is_lan_host(),
    })
}

fn build_section_entries(dirs: &[PlexDirectory]) -> (Vec<String>, Vec<AdapterLibraryEntry>) {
    let mut libraries = Vec::new();
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        if is_video_section(&dir.section_type)
            && let Some(label) = sanitize_label(&dir.title)
        {
            libraries.push(label.clone());
            if valid_plex_key(&dir.key) && seen.insert(dir.key.clone()) {
                entries.push(AdapterLibraryEntry {
                    key: dir.key.clone(),
                    name: label,
                });
            }
        }
    }
    (libraries, entries)
}

struct ShowMeta {
    tmdb: Option<i64>,
    imdb: Option<String>,
    tvdb: Option<i64>,
    genres: Vec<String>,
    content_rating: Option<String>,
}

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
    let headers = plex_headers(secret, device_id)?;

    let sec_url = base.join_segments(&["library", "sections"], &[])?;
    let sec_resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::GET,
                url: sec_url,
                headers: headers.clone(),
                body: None,
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            MAX_API_BYTES,
        )
        .await?;
    if sec_resp.status == 401 || sec_resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if !(200..300).contains(&sec_resp.status) {
        return Err(AdapterError::Status(sec_resp.status));
    }
    let sections = parse_plex_container(&sec_resp.body)?.directory;
    let (libraries, library_entries) = build_section_entries(&sections);
    probe_res.libraries = libraries;
    probe_res.library_entries = library_entries;

    let filter: HashSet<String> = secret
        .libraries
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .collect();

    let wanted: Vec<_> = sections
        .into_iter()
        .filter(|section| {
            is_video_section(&section.section_type)
                && valid_plex_key(&section.key)
                && (filter.is_empty()
                    || filter.contains(&section.title.trim().to_ascii_lowercase())
                    || filter.contains(&section.key))
        })
        .collect();

    // Sections download concurrently but are consumed in server order, so
    // dedupe, MAX_ITEMS capping and the first error win exactly as before.
    let ctx = SectionCtx {
        http,
        base: &base,
        scope: secret.scope(),
        headers: &headers,
        timeout,
        slots,
    };
    let ctx = &ctx;
    let mut fetched = futures::stream::iter(wanted)
        .map(|section| async move { fetch_section(ctx, section).await })
        .buffered(SECTION_CONCURRENCY);

    let mut raw_items: Vec<RawAdapterItem> = Vec::new();
    let mut seen_indices: HashMap<String, usize> = HashMap::new();
    let mut complete = true;

    while let Some(section) = fetched.next().await {
        match section? {
            SectionFetch::Movies {
                section_key,
                videos,
                movies,
                complete: sec_complete,
            } => {
                complete &= sec_complete;
                for item in movies {
                    if !valid_plex_key(&item.rating_key) {
                        continue;
                    }
                    if let Some(&existing_idx) = seen_indices.get(&item.rating_key) {
                        if !raw_items[existing_idx]
                            .library_keys
                            .iter()
                            .any(|existing| existing == &section_key)
                        {
                            raw_items[existing_idx]
                                .library_keys
                                .push(section_key.clone());
                        }
                        super::merge_certification(
                            &mut raw_items[existing_idx].certification,
                            item.content_rating
                                .as_deref()
                                .and_then(sanitize_certification),
                        );
                        continue;
                    }
                    if let Some(raw) = convert_plex_item(
                        item,
                        None,
                        videos.as_deref(),
                        &section_key,
                        secret.import_watch_state,
                    ) {
                        if raw_items.len() >= MAX_ITEMS {
                            complete = false;
                            break;
                        }
                        seen_indices.insert(raw.upstream_id.clone(), raw_items.len());
                        raw_items.push(raw);
                    }
                }
            }
            SectionFetch::Shows {
                section_key,
                show_map,
                episodes,
                complete: sec_complete,
            } => {
                complete &= sec_complete;
                for ep in episodes {
                    if !valid_plex_key(&ep.rating_key) {
                        continue;
                    }
                    let parent = ep
                        .grandparent_rating_key
                        .as_deref()
                        .and_then(|k| show_map.get(k));
                    if let Some(&existing_idx) = seen_indices.get(&ep.rating_key) {
                        if !raw_items[existing_idx]
                            .library_keys
                            .iter()
                            .any(|existing| existing == &section_key)
                        {
                            raw_items[existing_idx]
                                .library_keys
                                .push(section_key.clone());
                        }
                        super::merge_certification(
                            &mut raw_items[existing_idx].certification,
                            ep.content_rating
                                .as_deref()
                                .and_then(sanitize_certification)
                                .or_else(|| parent.and_then(|s| s.content_rating.clone())),
                        );
                        continue;
                    }
                    if let Some(raw) =
                        convert_plex_item(ep, parent, None, &section_key, secret.import_watch_state)
                    {
                        if raw_items.len() >= MAX_ITEMS {
                            complete = false;
                            break;
                        }
                        seen_indices.insert(raw.upstream_id.clone(), raw_items.len());
                        raw_items.push(raw);
                    }
                }
            }
        }
        if !complete {
            break;
        }
    }

    Ok((probe_res, raw_items, complete))
}

/// Library sections downloaded concurrently (consumed in order).
const SECTION_CONCURRENCY: usize = 2;
/// Concurrent per-show `allLeaves` requests when a section-level listing fails.
const SHOW_FALLBACK_CONCURRENCY: usize = 6;

struct SectionCtx<'a> {
    http: &'a AdapterHttp,
    base: &'a AdapterUrl,
    scope: velvet_plugins::NetworkScope,
    headers: &'a [(String, String)],
    timeout: Duration,
    slots: &'a tokio::sync::Semaphore,
}

impl SectionCtx<'_> {
    async fn paged(&self, segments: &[&str]) -> Result<(Vec<PlexMetadata>, bool), AdapterError> {
        let _slot = self.slots.acquire().await;
        fetch_paged_metadata(
            self.http,
            self.base,
            self.scope,
            self.headers,
            segments,
            self.timeout,
        )
        .await
    }
}

enum SectionFetch {
    Movies {
        section_key: String,
        /// The folders of a home video library.
        videos: Option<Vec<PlexLocation>>,
        movies: Vec<PlexMetadata>,
        complete: bool,
    },
    Shows {
        section_key: String,
        show_map: HashMap<String, ShowMeta>,
        episodes: Vec<PlexMetadata>,
        complete: bool,
    },
}

async fn fetch_section(
    ctx: &SectionCtx<'_>,
    section: PlexDirectory,
) -> Result<SectionFetch, AdapterError> {
    if section.section_type != "show" {
        let (movies, complete) = ctx
            .paged(&["library", "sections", &section.key, "all"])
            .await?;
        return Ok(SectionFetch::Movies {
            videos: section.home_videos().then_some(section.locations),
            section_key: section.key,
            movies,
            complete,
        });
    }
    // Show section: show metadata (show-level GUIDs + genres + contentRating) and the
    // section-level allLeaves listing (1 round trip instead of N per-show
    // calls) are independent requests.
    let all = ["library", "sections", section.key.as_str(), "all"];
    let all_leaves = ["library", "sections", section.key.as_str(), "allLeaves"];
    let (shows, leaves) = tokio::join!(ctx.paged(&all), ctx.paged(&all_leaves));
    let (shows, shows_complete) = shows?;

    let mut show_map: HashMap<String, ShowMeta> = HashMap::new();
    let mut show_keys = Vec::new();
    for show in shows {
        if !valid_plex_key(&show.rating_key) {
            continue;
        }
        let ids = parse_plex_guids(show.guid.as_deref(), &show.guids);
        let genres: Vec<String> = show
            .genres
            .into_iter()
            .filter_map(|g| sanitize_label(&g.tag))
            .collect();
        let content_rating = show
            .content_rating
            .as_deref()
            .and_then(sanitize_certification);
        show_keys.push(show.rating_key.clone());
        show_map.insert(
            show.rating_key,
            ShowMeta {
                tmdb: ids.0,
                imdb: ids.1,
                tvdb: ids.2,
                genres,
                content_rating,
            },
        );
    }

    let (episodes, ep_complete) = match leaves {
        Ok((eps, c)) if !eps.is_empty() || show_keys.is_empty() => (eps, c),
        leaves_err => {
            let section_too_large = matches!(leaves_err, Err(AdapterError::TooLarge));
            // Fallback: bounded concurrent per-show allLeaves, kept in show order.
            // Index-based so the stream closure takes no borrowed argument
            // (keeps the sync future provably `Send`).
            let show_keys = &show_keys;
            let per_show: Vec<_> = futures::stream::iter(0..show_keys.len())
                .map(|i| async move {
                    ctx.paged(&["library", "metadata", show_keys[i].as_str(), "allLeaves"])
                        .await
                })
                .buffered(SHOW_FALLBACK_CONCURRENCY)
                .collect()
                .await;
            let mut all_eps = Vec::new();
            let mut all_ok = true;
            for res in per_show {
                match res {
                    Ok((eps, c)) => {
                        all_eps.extend(eps);
                        all_ok &= c;
                    }
                    Err(AdapterError::TooLarge) => return Err(AdapterError::TooLarge),
                    Err(AdapterError::Unauthorized) => return Err(AdapterError::Unauthorized),
                    Err(_) => all_ok = false,
                }
            }
            if !all_ok && section_too_large {
                return Err(AdapterError::TooLarge);
            }
            (all_eps, all_ok)
        }
    };
    Ok(SectionFetch::Shows {
        section_key: section.key,
        show_map,
        episodes,
        complete: shows_complete && ep_complete,
    })
}

async fn fetch_paged_metadata(
    http: &AdapterHttp,
    base: &AdapterUrl,
    scope: velvet_plugins::NetworkScope,
    headers: &[(String, String)],
    segments: &[&str],
    timeout: Duration,
) -> Result<(Vec<PlexMetadata>, bool), AdapterError> {
    let mut out = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut sizer = AdaptivePageSizer::new(PAGE_SIZE, MAX_API_BYTES);
    let mut start = 0usize;
    let mut requests_sent = 0usize;
    let mut total = None;
    let mut complete = true;

    loop {
        let (resp, requested_limit) = loop {
            if requests_sent >= MAX_PAGE_REQUESTS {
                complete = false;
                return Ok((out, complete));
            }
            requests_sent += 1;
            let limit = sizer.limit();
            let start_s = start.to_string();
            let size_s = limit.to_string();
            let url = base.join_segments(
                segments,
                &[
                    ("includeGuids", "1"),
                    ("X-Plex-Container-Start", &start_s),
                    ("X-Plex-Container-Size", &size_s),
                ],
            )?;
            match http
                .execute_capped(
                    scope,
                    AdapterRequest {
                        method: Method::GET,
                        url,
                        headers: headers.to_vec(),
                        body: None,
                        timeout,
                        allow_public_media_redirect: false,
                        webdav_root_prefix: None,
                    },
                    MAX_API_BYTES,
                )
                .await
            {
                Ok(resp) => break (resp, limit),
                Err(AdapterError::TooLarge) => {
                    if sizer.on_too_large().is_none() {
                        return Err(AdapterError::TooLarge);
                    }
                    continue;
                }
                Err(err) => return Err(err),
            }
        };
        if resp.status == 401 || resp.status == 403 {
            return Err(AdapterError::Unauthorized);
        }
        if !(200..300).contains(&resp.status) {
            return Err(AdapterError::Status(resp.status));
        }
        let header_total = resp
            .headers
            .get("x-plex-container-total-size")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok());
        let header_start = resp
            .headers
            .get("x-plex-container-start")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok());
        if let Some(hs) = header_start
            && hs != start
        {
            // Server ignored our offset and returned a different page.
            complete = false;
            break;
        }
        let body_bytes = resp.body.len();
        let container = parse_plex_container(&resp.body)?;
        let got = container.metadata.len();
        if container.offset.is_some_and(|offset| offset != start) {
            complete = false;
            break;
        }
        // Some servers only send the total on page one. A moving total or a
        // repeated key means this crawl isn't a reliable replacement snapshot.
        for advertised in [container.total_size, header_total].into_iter().flatten() {
            if total.is_some_and(|previous| previous != advertised) {
                return Ok((out, false));
            }
            total = Some(advertised);
        }
        if got == 0 {
            complete = total.is_none_or(|t| out.len() == t);
            break;
        }
        for m in container.metadata {
            if out.len() >= MAX_ITEMS || !seen_keys.insert(m.rating_key.clone()) {
                return Ok((out, false));
            }
            out.push(m);
        }
        if let Some(t) = total {
            if out.len() >= t {
                complete = out.len() == t;
                break;
            }
        } else if got < requested_limit {
            // No total header/body field, but server returned a short final page.
            break;
        }
        start += got;
        sizer.on_success(got, body_bytes);
    }
    Ok((out, complete))
}

/// Normalize modern (`tmdb://123`, `imdb://tt123`, `tvdb://456`) and legacy
/// (`com.plexapp.agents.imdb://tt123?lang=en`, `com.plexapp.agents.themoviedb://123`) Plex GUIDs.
pub(crate) fn parse_plex_guids(
    primary: Option<&str>,
    guids: &[PlexGuid],
) -> (Option<i64>, Option<String>, Option<i64>) {
    let mut tmdb = None;
    let mut imdb = None;
    let mut tvdb = None;
    let all = guids.iter().map(|g| g.id.as_str()).chain(primary);
    for raw in all {
        let trimmed = raw.trim();
        let without_q = trimmed.split('?').next().unwrap_or(trimmed);
        let Some((scheme, rest)) = without_q.split_once("://") else {
            continue;
        };
        let head = rest.split('/').next().unwrap_or(rest).trim();
        match scheme.to_ascii_lowercase().as_str() {
            "tmdb" | "com.plexapp.agents.themoviedb" => {
                if tmdb.is_none() {
                    tmdb = parse_positive_i64(head);
                }
            }
            "imdb" | "com.plexapp.agents.imdb" => {
                let lower = head.to_ascii_lowercase();
                if imdb.is_none()
                    && lower.starts_with("tt")
                    && lower[2..].bytes().all(|b| b.is_ascii_digit())
                {
                    imdb = Some(lower);
                }
            }
            "tvdb" | "com.plexapp.agents.thetvdb" => {
                if tvdb.is_none() {
                    tvdb = parse_positive_i64(head);
                }
            }
            "com.plexapp.agents.hama" => {
                if let Some(id) = head.strip_prefix("tvdb-").and_then(parse_positive_i64) {
                    tvdb = tvdb.or(Some(id));
                } else if let Some(id) = head.strip_prefix("tmdb-").and_then(parse_positive_i64) {
                    tmdb = tmdb.or(Some(id));
                }
            }
            _ => {}
        }
    }
    (tmdb, imdb, tvdb)
}

fn convert_plex_item(
    item: PlexMetadata,
    parent_show: Option<&ShowMeta>,
    videos: Option<&[PlexLocation]>,
    section_key: &str,
    import_watch: bool,
) -> Option<RawAdapterItem> {
    let is_episode = item.item_type.eq_ignore_ascii_case("episode");
    let video = videos.is_some();
    let is_movie = item.item_type.eq_ignore_ascii_case("movie")
        || (video && item.item_type.eq_ignore_ascii_case("clip"));
    if !is_episode && !is_movie {
        return None;
    }

    let (mut tmdb_id, mut imdb_id, mut tvdb_id) = if is_movie && !video {
        parse_plex_guids(item.guid.as_deref(), &item.guids)
    } else {
        // Episode GUIDs identify the episode, NOT the parent show.
        (None, None, None)
    };
    let mut genres: Vec<String> = item
        .genres
        .into_iter()
        .filter_map(|g| sanitize_label(&g.tag))
        .take(8)
        .collect();
    let mut display_title = item.title.as_str();
    let mut certification = item
        .content_rating
        .as_deref()
        .and_then(sanitize_certification);

    if is_episode {
        if let Some(gp) = item
            .grandparent_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            display_title = gp;
        }
        if let Some(show) = parent_show {
            tmdb_id = show.tmdb;
            imdb_id.clone_from(&show.imdb);
            tvdb_id = show.tvdb;
            if genres.is_empty() {
                genres.clone_from(&show.genres);
            }
            if certification.is_none() {
                certification.clone_from(&show.content_rating);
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

    let folder = videos.and_then(|locations| {
        let file = item
            .media
            .iter()
            .flat_map(|media| &media.parts)
            .find_map(|part| part.file.as_deref())?;
        locations
            .iter()
            .find_map(|root| super::top_folder(&root.path, file))
            .map(|name| clamp_str(name, 512))
    });
    // Most items have a single playable edition.
    let mut variants = Vec::with_capacity(1);
    for media in item.media {
        // Expose independent single-part editions cleanly; skip multi-part stacked files.
        if media.parts.len() != 1 {
            continue;
        }
        let part = &media.parts[0];
        let Some(part_key) = part.key.as_deref() else {
            continue;
        };
        if valid_plex_part_key(part_key).is_none() {
            continue;
        }
        let raw_name = part
            .file
            .as_deref()
            .and_then(|p| p.rsplit(['/', '\\']).next())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&item.title);
        let filename = clamp_str(raw_name, 512);
        let size_bytes = part.size.unwrap_or(0).max(0) as u64;
        let duration_ms = part
            .duration
            .or(media.duration)
            .or(item.duration)
            .filter(|&d| d > 0);
        let bitrate_bps = media
            .bitrate
            .filter(|&b| b > 0)
            .map(|kbps| kbps.saturating_mul(1000));
        let container = normalize_container(
            part.container.as_deref().or(media.container.as_deref()),
            &filename,
        );
        let revision = format!(
            "plex:{}:{}:{}:{}",
            part.id.or(media.id).unwrap_or(0),
            part_key,
            size_bytes,
            duration_ms.unwrap_or(0)
        );
        let facts = build_plex_facts(&media, part, &container, size_bytes, duration_ms);
        variants.push(RawAdapterVariant {
            locator_kind: "plex_part".into(),
            locator_value: part_key.to_owned(),
            filename,
            container: Some(container),
            size_bytes,
            duration_ms,
            bitrate_bps,
            revision,
            facts,
            sidecars: Vec::new(),
        });
    }

    if variants.is_empty() {
        return None;
    }

    let units = if is_episode {
        match (item.parent_index, item.index) {
            (Some(s), Some(e)) if s >= 0 && e > 0 => vec![velvet_db::adapters::AdapterUnit {
                season: s,
                episode: e,
                abs_episode: None,
            }],
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let watch = if import_watch {
        let pos = (item.view_offset.unwrap_or(0).max(0) as f64) / 1000.0;
        let dur = item
            .duration
            .filter(|&d| d > 0)
            .map(|d| (d as f64) / 1000.0);
        let watched = item.view_count.unwrap_or(0) > 0;
        if watched || pos > 0.0 {
            let updated_at = item
                .last_viewed_at
                .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0));
            Some(RawWatchObservation {
                position_secs: pos,
                duration_secs: dur,
                watched,
                updated_at,
            })
        } else {
            None
        }
    } else {
        None
    };

    let date_added = item
        .added_at
        .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
        .map(|dt| dt.to_rfc3339());
    let art_tag = item
        .thumb
        .as_deref()
        .or(item.art.as_deref())
        .map(str::to_owned);

    Some(RawAdapterItem {
        upstream_id: item.rating_key,
        parent_upstream_id: item.grandparent_rating_key,
        media_kind,
        title: clamp_str(display_title, 512),
        year: item.year.filter(|&y| (1880..=2100).contains(&y)),
        overview: clamp_str(item.summary.as_deref().unwrap_or(""), 8192),
        genres,
        runtime_mins: item.duration.filter(|&d| d > 0).map(|ms| ms / 60_000),
        tmdb_id,
        imdb_id,
        tvdb_id,
        units,
        variants,
        has_poster: item.thumb.is_some(),
        has_backdrop: item.art.is_some(),
        has_logo: false,
        poster_has_title: true,
        art_tag,
        date_added,
        watch,
        certification,
        library_keys: vec![section_key.to_owned()],
        video,
        folder,
    })
}

fn build_plex_facts(
    media: &PlexMedia,
    part: &PlexPart,
    container: &str,
    size_bytes: u64,
    duration_ms: Option<i64>,
) -> Option<ReleaseFactsRow> {
    let mut vcodec = media.video_codec.as_deref().and_then(normalize_video_codec);
    let mut width = media.width.filter(|&w| w > 0);
    let mut height = media.height.filter(|&h| h > 0);
    let mut bit_depth = None;
    let mut hdr = None;
    let mut dv_profile = None;
    let mut dv_bl_compat = None;
    let mut dv_has_el = false;
    let mut audio_tracks = Vec::new();
    let mut sub_tracks = Vec::new();

    for (i, st) in part.streams.iter().enumerate() {
        let idx = st.id.unwrap_or(i as u32);
        match st.stream_type {
            Some(1) => {
                vcodec = st
                    .codec
                    .as_deref()
                    .and_then(normalize_video_codec)
                    .or(vcodec);
                width = st.width.filter(|&w| w > 0).or(width);
                height = st.height.filter(|&h| h > 0).or(height);
                bit_depth = st.bit_depth.filter(|&b| b > 0).or(bit_depth);
                dv_profile = st.dovi_profile.filter(|&p| p > 0).or(dv_profile);
                dv_bl_compat = st.dovi_bl_compat_id.filter(|&b| b >= 0).or(dv_bl_compat);
                dv_has_el |= st.dovi_el_present.unwrap_or(false);
                if hdr.is_none() {
                    hdr = classify_plex_hdr(
                        st.dovi_present.unwrap_or(false),
                        dv_profile,
                        dv_bl_compat,
                        st.color_trc.as_deref(),
                    );
                }
            }
            Some(2) => {
                let codec = normalize_audio_codec(st.codec.as_deref(), st.profile.as_deref());
                audio_tracks.push(AudioTrackJson {
                    track_idx: idx,
                    codec: codec.into(),
                    channels: st.channels,
                    lang: st
                        .language_code
                        .as_deref()
                        .and_then(crate::subtitles::normalize_lang_code),
                    title: st.display_title.as_deref().and_then(sanitize_label),
                    is_default: st.default.unwrap_or(false),
                    is_commentary: st
                        .display_title
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains("commentary")),
                });
            }
            Some(3) => {
                let codec = normalize_sub_codec(st.codec.as_deref());
                sub_tracks.push(SubTrackJson {
                    track_idx: idx,
                    codec: codec.into(),
                    lang: st
                        .language_code
                        .as_deref()
                        .and_then(crate::subtitles::normalize_lang_code),
                    title: st.display_title.as_deref().and_then(sanitize_label),
                    is_default: st.default.unwrap_or(false),
                    is_forced: st.forced.unwrap_or(false),
                    is_sdh: st.hearing_impaired.unwrap_or(false),
                });
            }
            _ => {}
        }
    }

    if audio_tracks.is_empty()
        && let Some(ac) = media.audio_codec.as_deref()
    {
        audio_tracks.push(AudioTrackJson {
            track_idx: 0,
            codec: normalize_audio_codec(Some(ac), None).into(),
            channels: media.audio_channels,
            lang: None,
            title: None,
            is_default: true,
            is_commentary: false,
        });
    }

    if vcodec.is_none() && audio_tracks.is_empty() && height.is_none() {
        return None;
    }

    let mut evidence = if !part.streams.is_empty() {
        EVIDENCE_TRACKS_COMPLETE
    } else {
        0
    };
    if hdr.is_some() {
        evidence |= EVIDENCE_HDR;
    }

    Some(ReleaseFactsRow {
        info_hash: String::new(),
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
        has_cues: -1,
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

fn classify_plex_hdr(
    dovi_present: bool,
    dv_profile: Option<i64>,
    dv_bl_compat: Option<i64>,
    color_trc: Option<&str>,
) -> Option<&'static str> {
    if dovi_present || dv_profile.is_some() {
        return if matches!(dv_bl_compat, Some(1 | 6)) {
            Some("dv_hdr10")
        } else {
            Some("dv")
        };
    }
    match color_trc.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "smpte2084" => Some("hdr10"),
        "arib-std-b67" => Some("hlg"),
        "bt709" => Some("sdr"),
        _ => None,
    }
}

pub fn build_media_request(
    secret: &AdapterSecret,
    device_id: &str,
    source: &AdapterSource,
    range_header: Option<String>,
) -> Result<AdapterRequest, AdapterError> {
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let mut headers = plex_headers(secret, device_id)?;
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("accept"));
    headers.push(("Accept".into(), "*/*".into()));
    headers.push(("Accept-Encoding".into(), "identity".into()));
    if let Some(range) = range_header {
        headers.push(("Range".into(), range));
    }
    let segs = valid_plex_part_key(&source.locator_value).ok_or(AdapterError::InvalidResponse)?;
    let url = base.join_segments(&segs, &[])?;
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
    if !valid_plex_key(upstream_id) {
        return Err(AdapterError::InvalidResponse);
    }
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let mut headers = plex_headers(secret, device_id)?;
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("accept"));
    headers.push(("Accept".into(), "image/*".into()));
    let kind_seg = match variant {
        ArtworkVariant::Poster => "thumb",
        ArtworkVariant::Backdrop | ArtworkVariant::Landscape => "art",
        ArtworkVariant::Clearlogo => return Err(AdapterError::Unsupported("plex clearlogo")),
    };
    let url = base.join_segments(&["library", "metadata", upstream_id, kind_seg], &[])?;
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
    duration_secs: Option<f64>,
    stopped: bool,
) -> Result<(), AdapterError> {
    if !valid_plex_key(upstream_id) {
        return Err(AdapterError::InvalidResponse);
    }
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let headers = plex_headers(secret, device_id)?;
    let time_ms = ((position_secs.max(0.0) * 1000.0).round() as u64).to_string();
    let dur_ms = ((duration_secs.unwrap_or(0.0).max(0.0) * 1000.0).round() as u64).to_string();
    let key = format!("/library/metadata/{upstream_id}");
    let state = if stopped { "stopped" } else { "playing" };
    let url = base.join_segments(
        &[":", "timeline"],
        &[
            ("ratingKey", upstream_id),
            ("key", &key),
            ("identifier", "com.plexapp.plugins.library"),
            ("state", state),
            ("time", &time_ms),
            ("duration", &dur_ms),
        ],
    )?;
    let resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::POST,
                url,
                headers,
                body: None,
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
    Ok(())
}

pub async fn set_watched(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    device_id: &str,
    upstream_id: &str,
    watched: bool,
) -> Result<(), AdapterError> {
    if !valid_plex_key(upstream_id) {
        return Err(AdapterError::InvalidResponse);
    }
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let headers = plex_headers(secret, device_id)?;
    let action = if watched { "scrobble" } else { "unscrobble" };
    let url = base.join_segments(
        &[":", action],
        &[
            ("key", upstream_id),
            ("identifier", "com.plexapp.plugins.library"),
        ],
    )?;
    let resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method: Method::GET,
                url,
                headers,
                body: None,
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_rating_from_json_and_xml_and_inherits_show_rating() {
        let json_body = br#"{
            "MediaContainer": {
                "Metadata": [
                    {
                        "ratingKey": "10",
                        "type": "movie",
                        "title": "Sample Movie",
                        "contentRating": " PG-13 ",
                        "Media": [{"id": 1, "Part": [{"id": 2, "key": "/library/parts/2/file.mkv", "file": "/m/sample.mkv", "size": 100}]}]
                    },
                    {
                        "ratingKey": "20",
                        "type": "show",
                        "title": "Sample Show",
                        "contentRating": "TV-14"
                    },
                    {
                        "ratingKey": "21",
                        "grandparentRatingKey": "20",
                        "grandparentTitle": "Sample Show",
                        "type": "episode",
                        "title": "Ep 1",
                        "parentIndex": 1,
                        "index": 1,
                        "contentRating": "   ",
                        "Media": [{"id": 3, "Part": [{"id": 4, "key": "/library/parts/4/file.mkv", "file": "/s/e1.mkv", "size": 100}]}]
                    },
                    {
                        "ratingKey": "22",
                        "grandparentRatingKey": "20",
                        "grandparentTitle": "Sample Show",
                        "type": "episode",
                        "title": "Ep 2",
                        "parentIndex": 1,
                        "index": 2,
                        "contentRating": "TV-MA",
                        "Media": [{"id": 5, "Part": [{"id": 6, "key": "/library/parts/6/file.mkv", "file": "/s/e2.mkv", "size": 100}]}]
                    }
                ]
            }
        }"#;
        let container = parse_plex_container(json_body).unwrap();
        let mut items = container.metadata.into_iter();
        let movie = convert_plex_item(items.next().unwrap(), None, None, "1", false).unwrap();
        assert_eq!(movie.certification.as_deref(), Some("PG-13"));
        assert_eq!(movie.library_keys, vec!["1"]);

        let show = items.next().unwrap();
        let show_meta = ShowMeta {
            tmdb: None,
            imdb: None,
            tvdb: None,
            genres: vec![],
            content_rating: show
                .content_rating
                .as_deref()
                .and_then(sanitize_certification),
        };
        assert_eq!(show_meta.content_rating.as_deref(), Some("TV-14"));

        let ep1 =
            convert_plex_item(items.next().unwrap(), Some(&show_meta), None, "2", false).unwrap();
        assert_eq!(ep1.certification.as_deref(), Some("TV-14"));
        assert_eq!(ep1.library_keys, vec!["2"]);

        let ep2 =
            convert_plex_item(items.next().unwrap(), Some(&show_meta), None, "2", false).unwrap();
        assert_eq!(ep2.certification.as_deref(), Some("TV-MA"));

        // XML response parsing for show Directory and movie/episode Video elements.
        let xml_body = br#"<?xml version="1.0" encoding="UTF-8"?>
<MediaContainer size="3">
  <Directory ratingKey="30" key="/library/metadata/30/children" type="show" title="XML Show" contentRating="TV-Y7" />
  <Video ratingKey="31" grandparentRatingKey="30" grandparentTitle="XML Show" type="episode" title="Pilot" parentIndex="1" index="1">
    <Media id="7"><Part id="8" key="/library/parts/8/file.mkv" file="/x/e1.mkv" size="100" /></Media>
  </Video>
  <Video ratingKey="32" type="movie" title="XML Movie" contentRating="G">
    <Media id="9"><Part id="10" key="/library/parts/10/file.mkv" file="/x/m.mkv" size="100" /></Media>
  </Video>
</MediaContainer>"#;
        let xml_container = parse_plex_container(xml_body).unwrap();
        assert_eq!(xml_container.metadata.len(), 3);
        let mut xml_items = xml_container.metadata.into_iter();
        let xml_show = xml_items.next().unwrap();
        assert_eq!(xml_show.content_rating.as_deref(), Some("TV-Y7"));
        let xml_show_meta = ShowMeta {
            tmdb: None,
            imdb: None,
            tvdb: None,
            genres: vec![],
            content_rating: xml_show
                .content_rating
                .as_deref()
                .and_then(sanitize_certification),
        };
        let xml_ep = convert_plex_item(
            xml_items.next().unwrap(),
            Some(&xml_show_meta),
            None,
            "3",
            false,
        );
        assert_eq!(xml_ep.unwrap().certification.as_deref(), Some("TV-Y7"));
        let xml_movie = convert_plex_item(xml_items.next().unwrap(), None, None, "4", false);
        assert_eq!(xml_movie.unwrap().certification.as_deref(), Some("G"));
    }
}
