//! WebDAV (RFC 4918) media-server adapter implementation.
//!
//! - Breadth-first `PROPFIND Depth: 1` crawl with strict depth/directory/item/body caps
//!   and canonical-path cycle detection (protects against symlink loops).
//! - Parses `207 Multi-Status` with Velvet's zero-dependency, non-recursive, XXE-proof
//!   namespace-aware XML parser (`xml.rs`), matching `DAV:` by URI rather than prefix.
//! - Strictly validates every `<D:href>` against the configured adapter origin and root
//!   prefix (rejects `..`, `%2e%2e`, `%2F`/`%5C`, query/fragment, cross-origin hrefs).
//! - Reuses `local::matcher::parse` for movie/series/season/episode/anime filename parsing
//!   and discovers sibling `.srt`/`.ass`/`.ssa`/`.vtt` sidecar subtitles.
//! - Supports HTTP Basic (`username` + `password`) and Bearer (`token`) authentication
//!   and Range-capable direct-play streaming through Brain's authenticated proxy.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::Duration;

use axum::http::Method;
use futures::StreamExt;
use futures::stream::FuturesOrdered;
use tokio::sync::Semaphore;
use velvet_db::adapters::{AdapterSidecar, AdapterUnit};
use velvet_plugins::{AdapterSecret, adapter_timeout_ms, sanitize_label};
use velvet_proto::{AdapterKind, profiles::AdapterLibraryEntry};

use super::proxy::{
    AdapterError, AdapterHttp, AdapterRequest, AdapterSource, AdapterUrl, path_within_root,
};
use super::sync::CatalogIdentity;
use super::xml::parse_xml;
use super::{
    AdapterProbeResult, RawAdapterItem, RawAdapterVariant, clamp_str, normalize_container,
};
use crate::local::LocalLibraryKind;

/// `locator_value` is the path below the root.
pub(crate) const LOCATOR_KIND: &str = "webdav_path";
const DAV_NS: &str = "DAV:";
const MAX_PROPFIND_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 12;
const MAX_DIRS: usize = 2_000;
const MAX_ITEMS: usize = 50_000;
const MAX_RESPONSES_PER_PAGE: usize = 10_000;
const MAX_DECODED_PATH_BYTES: usize = 4096;
/// PROPFIND listings requested ahead of the in-order BFS consumer.
const PROPFIND_CONCURRENCY: usize = 8;

const PROPFIND_BODY: &[u8] = br#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:resourcetype/>
    <d:getetag/>
    <d:getlastmodified/>
    <d:getcontentlength/>
  </d:prop>
</d:propfind>"#;

const VIDEO_EXTS: &[&str] = &["mkv", "mp4", "m4v", "avi", "ts", "m2ts", "webm", "mov"];
const SUB_EXTS: &[&str] = &["srt", "ass", "ssa", "vtt"];

fn dav_auth_headers(secret: &AdapterSecret) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if let Some(token) = secret
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        headers.push(("Authorization".into(), format!("Bearer {token}")));
    } else if secret.username.is_some() || secret.password.is_some() {
        let user = secret.username.as_deref().unwrap_or("");
        let pass = secret.password.as_deref().unwrap_or("");
        let encoded = base64_encode(format!("{user}:{pass}").as_bytes());
        headers.push(("Authorization".into(), format!("Basic {encoded}")));
    }
    headers
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn percent_decode_segment(raw: &str) -> Result<String, AdapterError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(AdapterError::InvalidResponse);
            }
            let hi = hex_nibble(bytes[i + 1]).ok_or(AdapterError::InvalidResponse)?;
            let lo = hex_nibble(bytes[i + 2]).ok_or(AdapterError::InvalidResponse)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| AdapterError::InvalidResponse)?;
    if decoded.is_empty()
        || decoded == "."
        || decoded == ".."
        || decoded.contains('/')
        || decoded.contains('\\')
        || decoded.chars().any(char::is_control)
    {
        return Err(AdapterError::InvalidResponse);
    }
    Ok(decoded)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Validate and normalize a `<D:href>` returned in a `207 Multi-Status` relative to
/// the adapter's origin and root prefix. Returns normalized relative path segments
/// below the root (e.g. `["Movies", "Dune (2021).mkv"]`).
pub(crate) fn validate_dav_href(
    base: &AdapterUrl,
    request_url: &url::Url,
    raw_href: &str,
) -> Result<Vec<String>, AdapterError> {
    let resolved = request_url
        .join(raw_href.trim())
        .map_err(|_| AdapterError::InvalidResponse)?;
    if resolved.origin() != base.as_url().origin() {
        return Err(AdapterError::InvalidResponse);
    }
    if resolved.query().is_some()
        || resolved.fragment().is_some()
        || !resolved.username().is_empty()
        || resolved.password().is_some()
    {
        return Err(AdapterError::InvalidResponse);
    }

    let root_segs: Vec<String> = base
        .root_prefix()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode_segment)
        .collect::<Result<_, _>>()?;

    let trimmed_path = resolved.path().trim_end_matches('/');
    let mut full_segs = Vec::new();
    for seg in trimmed_path.split('/').skip(1) {
        if seg.is_empty() {
            // Reject empty segments in the middle (e.g. `/a//b`).
            if !trimmed_path.is_empty() {
                return Err(AdapterError::InvalidResponse);
            }
            continue;
        }
        full_segs.push(percent_decode_segment(seg)?);
    }

    if full_segs.len() < root_segs.len() || full_segs[..root_segs.len()] != root_segs[..] {
        return Err(AdapterError::InvalidResponse);
    }
    let rel = full_segs[root_segs.len()..].to_vec();
    let total_bytes: usize = rel.iter().map(|s| s.len() + 1).sum();
    if total_bytes > MAX_DECODED_PATH_BYTES {
        return Err(AdapterError::InvalidResponse);
    }
    Ok(rel)
}

#[derive(Debug)]
struct DavEntry {
    rel_segments: Vec<String>,
    is_collection: bool,
    size_bytes: u64,
    etag: Option<String>,
    last_modified: Option<String>,
}

fn dav_status_is_2xx(status_text: &str) -> bool {
    status_text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code))
}

fn parse_multistatus(
    base: &AdapterUrl,
    request_url: &url::Url,
    requested_rel: &[String],
    body: &[u8],
) -> Result<(Vec<DavEntry>, bool), AdapterError> {
    let root = parse_xml(body).map_err(|_| AdapterError::NotAServer(AdapterKind::Webdav))?;
    if root.namespace.as_deref() != Some(DAV_NS) || root.local_name != "multistatus" {
        return Err(AdapterError::NotAServer(AdapterKind::Webdav));
    }
    let mut entries = Vec::new();
    let mut saw_requested_collection = false;
    let mut listing_complete = true;

    for (idx, resp) in root.children_named(Some(DAV_NS), "response").enumerate() {
        if idx >= MAX_RESPONSES_PER_PAGE {
            return Err(AdapterError::Limit("webdav responses"));
        }
        let Some(href_node) = resp.child(Some(DAV_NS), "href") else {
            continue;
        };
        let Ok(rel_segments) = validate_dav_href(base, request_url, href_node.trimmed_text())
        else {
            continue;
        };
        if let Some(resp_status) = resp.child(Some(DAV_NS), "status")
            && !dav_status_is_2xx(resp_status.trimmed_text())
        {
            if rel_segments == requested_rel {
                return Err(AdapterError::InvalidResponse);
            }
            listing_complete = false;
            continue;
        }

        let mut is_collection = false;
        let mut saw_resourcetype = false;
        let mut size_bytes = 0u64;
        let mut etag = None;
        let mut last_modified = None;

        for propstat in resp.children_named(Some(DAV_NS), "propstat") {
            let status_ok = propstat
                .child(Some(DAV_NS), "status")
                .is_none_or(|s| dav_status_is_2xx(s.trimmed_text()));
            if !status_ok {
                continue;
            }
            let Some(prop) = propstat.child(Some(DAV_NS), "prop") else {
                continue;
            };
            if let Some(rt) = prop.child(Some(DAV_NS), "resourcetype") {
                saw_resourcetype = true;
                if rt.child(Some(DAV_NS), "collection").is_some() {
                    is_collection = true;
                }
            }
            if let Some(len) = prop.child(Some(DAV_NS), "getcontentlength")
                && let Ok(n) = len.trimmed_text().parse::<u64>()
            {
                size_bytes = n;
            }
            if let Some(et) = prop.child(Some(DAV_NS), "getetag") {
                let t = et.trimmed_text();
                if !t.is_empty() {
                    etag = Some(clamp_str(t, 256));
                }
            }
            if let Some(lm) = prop.child(Some(DAV_NS), "getlastmodified") {
                let t = lm.trimmed_text();
                if !t.is_empty() {
                    last_modified = Some(clamp_str(t, 128));
                }
            }
        }
        // A successful optional property (such as ETag) does not tell us
        // whether to recurse. Never publish a crawl that might have skipped a folder.
        if !saw_resourcetype {
            if rel_segments == requested_rel {
                return Err(AdapterError::InvalidResponse);
            }
            listing_complete = false;
            continue;
        }
        if rel_segments == requested_rel && is_collection {
            saw_requested_collection = true;
        }
        entries.push(DavEntry {
            rel_segments,
            is_collection,
            size_bytes,
            etag,
            last_modified,
        });
    }
    if !saw_requested_collection {
        return Err(AdapterError::InvalidResponse);
    }
    Ok((entries, listing_complete))
}

async fn propfind(
    http: &AdapterHttp,
    base: &AdapterUrl,
    secret: &AdapterSecret,
    rel_segments: &[String],
    depth: &str,
    timeout: Duration,
) -> Result<(Vec<DavEntry>, bool), AdapterError> {
    let seg_refs: Vec<&str> = rel_segments.iter().map(String::as_str).collect();
    let mut url = if seg_refs.is_empty() {
        base.as_url().clone()
    } else {
        base.join_segments(&seg_refs, &[])?
    };
    if !url.path().ends_with('/') {
        let p = format!("{}/", url.path());
        url.set_path(&p);
    }
    let mut headers = dav_auth_headers(secret);
    headers.push(("Depth".into(), depth.to_owned()));
    headers.push((
        "Content-Type".into(),
        "application/xml; charset=utf-8".into(),
    ));
    let method = Method::from_bytes(b"PROPFIND").expect("valid PROPFIND method");
    let resp = http
        .execute_capped(
            secret.scope(),
            AdapterRequest {
                method,
                url: url.clone(),
                headers,
                body: Some(PROPFIND_BODY.to_vec()),
                timeout,
                allow_public_media_redirect: false,
                webdav_root_prefix: Some(base.root_prefix().to_owned()),
            },
            MAX_PROPFIND_BYTES,
        )
        .await?;
    if resp.status == 401 || resp.status == 403 {
        return Err(AdapterError::Unauthorized);
    }
    if resp.status != 207 {
        return Err(if (200..300).contains(&resp.status) {
            AdapterError::NotAServer(AdapterKind::Webdav)
        } else {
            AdapterError::Status(resp.status)
        });
    }
    parse_multistatus(base, &resp.final_url, rel_segments, &resp.body)
}

pub async fn probe(
    http: &AdapterHttp,
    secret: &AdapterSecret,
) -> Result<AdapterProbeResult, AdapterError> {
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let timeout = Duration::from_millis(adapter_timeout_ms(secret.timeout_ms));
    let (entries, _) = propfind(http, &base, secret, &[], "1", timeout).await?;
    let mut libraries = Vec::new();
    let mut library_entries = Vec::new();
    let mut seen_keys = HashSet::new();
    for entry in entries {
        if entry.is_collection && entry.rel_segments.len() == 1 {
            let folder = entry.rel_segments[0].clone();
            libraries.push(folder.clone());
            if seen_keys.insert(folder.clone()) {
                let name = sanitize_label(&folder).unwrap_or_else(|| folder.clone());
                library_entries.push(AdapterLibraryEntry { key: folder, name });
            }
        }
    }
    Ok(AdapterProbeResult {
        video_libraries: Vec::new(),
        server_id: None,
        server_name: None,
        server_version: None,
        resolved_user_id: None,
        libraries,
        library_entries,
        lan: base.is_lan_host(),
    })
}

pub async fn sync_inventory(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    slots: &Semaphore,
    existing_revisions: &HashMap<(String, String), String>,
) -> Result<(AdapterProbeResult, Vec<RawAdapterItem>, bool), AdapterError> {
    crawl(http, secret, slots, existing_revisions, &mut None).await
}

pub(super) async fn crawl(
    http: &AdapterHttp,
    secret: &AdapterSecret,
    slots: &Semaphore,
    _existing_revisions: &HashMap<(String, String), String>,
    catalog: &mut Option<CatalogIdentity>,
) -> Result<(AdapterProbeResult, Vec<RawAdapterItem>, bool), AdapterError> {
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let timeout = Duration::from_millis(adapter_timeout_ms(secret.timeout_ms));

    let mut queue: VecDeque<(Vec<String>, usize)> = VecDeque::new();
    let mut visited_dirs: HashSet<String> = HashSet::new();
    let mut top_libraries = Vec::new();
    let mut top_library_entries = Vec::new();
    let mut seen_top_keys = HashSet::new();
    let mut raw_items = Vec::new();
    let mut complete = true;

    let filter: HashSet<String> = secret
        .libraries
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .collect();

    queue.push_back((Vec::new(), 0));
    visited_dirs.insert(String::new());

    // Up to `PROPFIND_CONCURRENCY` listings are requested ahead in queue
    // order, but each result is consumed strictly in that same BFS order, so
    // caps, cycle detection, item order and error precedence match a
    // sequential crawl exactly. Listings requested past a stop are discarded.
    let base_ref = &base;
    let list = |dir_segs: Vec<String>, depth: usize| async move {
        let _slot = slots.acquire().await;
        let listing = propfind(http, base_ref, secret, &dir_segs, "1", timeout).await;
        (dir_segs, depth, listing)
    };
    let mut in_flight = FuturesOrdered::new();
    let mut dirs_scanned = 0usize;
    loop {
        while in_flight.len() < PROPFIND_CONCURRENCY && dirs_scanned + in_flight.len() < MAX_DIRS {
            let Some((dir_segs, depth)) = queue.pop_front() else {
                break;
            };
            in_flight.push_back(list(dir_segs, depth));
        }
        let Some((dir_segs, depth, listing)) = in_flight.next().await else {
            if !queue.is_empty() {
                // MAX_DIRS reached with directories still pending.
                complete = false;
            }
            break;
        };
        dirs_scanned += 1;

        let (entries, listing_ok) = listing?;
        // The first PROPFIND doubles as the probe. Only a subsequent
        // directory listing can fail after the root has been verified.
        if depth == 0 && listing_ok {
            *catalog = Some(CatalogIdentity::Webdav);
        }
        if !listing_ok {
            complete = false;
        }
        let mut video_files: Vec<DavEntry> = Vec::new();
        let mut sub_files: Vec<DavEntry> = Vec::new();

        for entry in entries {
            // Skip self entry for the directory being listed.
            if entry.rel_segments == dir_segs {
                continue;
            }
            // Enforce immediate-child membership.
            if entry.rel_segments.len() != dir_segs.len() + 1
                || entry.rel_segments[..dir_segs.len()] != dir_segs[..]
            {
                continue;
            }
            if depth == 0 && entry.is_collection {
                let folder = entry.rel_segments[0].clone();
                top_libraries.push(folder.clone());
                if seen_top_keys.insert(folder.clone()) {
                    let name = sanitize_label(&folder).unwrap_or_else(|| folder.clone());
                    top_library_entries.push(AdapterLibraryEntry { key: folder, name });
                }
                if !filter.is_empty()
                    && !filter.contains(&entry.rel_segments[0].to_ascii_lowercase())
                {
                    continue;
                }
            }
            if entry.is_collection {
                if depth < MAX_DEPTH {
                    let key = entry.rel_segments.join("/");
                    if visited_dirs.insert(key) {
                        queue.push_back((entry.rel_segments, depth + 1));
                    }
                } else {
                    complete = false;
                }
                continue;
            }
            let Some(name) = entry.rel_segments.last() else {
                continue;
            };
            let ext = name
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default();
            if VIDEO_EXTS.contains(&ext.as_str()) {
                video_files.push(entry);
            } else if SUB_EXTS.contains(&ext.as_str()) {
                sub_files.push(entry);
            }
        }

        let sidecars_by_stem = index_sidecars(&video_files, sub_files);
        for video in video_files {
            if raw_items.len() >= MAX_ITEMS {
                complete = false;
                break;
            }
            let rel_path = video.rel_segments.join("/");
            let filename = video.rel_segments.last().cloned().unwrap_or_default();
            let sidecars = if sidecars_by_stem.is_empty() {
                Vec::new()
            } else {
                sidecars_by_stem
                    .get(&video.stem())
                    .cloned()
                    .unwrap_or_default()
            };

            let kind_hint = infer_library_kind(&video.rel_segments);
            let parsed = crate::local::matcher::parse(Path::new(&rel_path), kind_hint);
            let container = normalize_container(None, &filename);
            let revision = format!(
                "dav:{}:{}:{}",
                video.etag.as_deref().unwrap_or(""),
                video.last_modified.as_deref().unwrap_or(""),
                video.size_bytes
            );
            let units: Vec<AdapterUnit> = parsed
                .units
                .into_iter()
                .map(|u| AdapterUnit {
                    season: u.season,
                    episode: u.episode,
                    abs_episode: u.abs_episode,
                })
                .collect();

            let library_keys = if video.rel_segments.len() > 1 {
                vec![video.rel_segments[0].clone()]
            } else {
                Vec::new()
            };

            raw_items.push(RawAdapterItem {
                video: false,
                videos: Vec::new(),
                upstream_id: rel_path.clone(),
                parent_upstream_id: None,
                media_kind: parsed.kind,
                title: clamp_str(&parsed.title, 512),
                year: parsed.year,
                overview: String::new(),
                genres: Vec::new(),
                runtime_mins: None,
                tmdb_id: parsed.tmdb,
                imdb_id: parsed.imdb,
                tvdb_id: None,
                units,
                variants: vec![RawAdapterVariant {
                    locator_kind: LOCATOR_KIND.into(),
                    locator_value: rel_path,
                    filename: clamp_str(&filename, 512),
                    container: Some(container),
                    size_bytes: video.size_bytes,
                    duration_ms: None,
                    bitrate_bps: None,
                    revision,
                    facts: None,
                    sidecars,
                }],
                has_poster: false,
                has_backdrop: false,
                has_logo: false,
                poster_has_title: false,
                art_tag: None,
                date_added: video.last_modified,
                watch: None,
                certification: None,
                library_keys,
            });
        }
        if !complete {
            break;
        }
    }

    let probe_res = AdapterProbeResult {
        video_libraries: Vec::new(),
        server_id: None,
        server_name: None,
        server_version: None,
        resolved_user_id: None,
        libraries: top_libraries,
        library_entries: top_library_entries,
        lan: base.is_lan_host(),
    };
    Ok((probe_res, raw_items, complete))
}

fn infer_library_kind(segments: &[String]) -> LocalLibraryKind {
    for seg in segments.iter().take(2) {
        let lower = seg.to_ascii_lowercase();
        if lower.contains("anime") {
            return LocalLibraryKind::Anime;
        }
    }
    LocalLibraryKind::Mixed
}

impl DavEntry {
    fn stem(&self) -> String {
        self.rel_segments
            .last()
            .and_then(|name| Path::new(name).file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    }
}

/// Each subtitle belongs to the longest video stem at a dot boundary. Two
/// containers with the same stem still share their subtitles.
fn index_sidecars(
    videos: &[DavEntry],
    subtitles: Vec<DavEntry>,
) -> HashMap<String, Vec<AdapterSidecar>> {
    if subtitles.is_empty() || videos.is_empty() {
        return HashMap::new();
    }
    let mut by_stem: HashMap<_, Vec<AdapterSidecar>> = videos
        .iter()
        .map(|video| (video.stem(), Vec::new()))
        .collect();
    for sub in subtitles {
        let Some(name) = sub.rel_segments.last() else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        let Some((_, format)) = name.rsplit_once('.') else {
            continue;
        };
        for (dot, _) in name.rmatch_indices('.') {
            let Some(matches) = by_stem.get_mut(&name[..dot]) else {
                continue;
            };
            let (lang, forced, sdh, is_default) = parse_sidecar_tags(&name[dot..]);
            matches.push(AdapterSidecar {
                idx: matches.len() as i64,
                locator_value: sub.rel_segments.join("/"),
                format: format.to_owned(),
                lang,
                forced,
                sdh,
                is_default,
                revision: format!(
                    "davsub:{}:{}:{}",
                    sub.etag.as_deref().unwrap_or(""),
                    sub.last_modified.as_deref().unwrap_or(""),
                    sub.size_bytes
                ),
            });
            break;
        }
    }
    by_stem
}

fn parse_sidecar_tags(suffix: &str) -> (Option<String>, bool, bool, bool) {
    let mut lang = None;
    let mut forced = false;
    let mut sdh = false;
    let mut is_default = false;
    let tokens: Vec<&str> = suffix.split('.').filter(|s| !s.is_empty()).collect();
    // Skip the final extension token.
    for tok in tokens.iter().take(tokens.len().saturating_sub(1)) {
        match *tok {
            "forced" => forced = true,
            "sdh" | "cc" | "hi" => sdh = true,
            "default" => is_default = true,
            other => {
                if lang.is_none() {
                    lang = crate::subtitles::normalize_lang_code(other);
                }
            }
        }
    }
    (lang, forced, sdh, is_default)
}

pub fn build_media_request(
    secret: &AdapterSecret,
    source: &AdapterSource,
    range_header: Option<String>,
) -> Result<AdapterRequest, AdapterError> {
    build_path_request(secret, &source.locator_value, range_header, true)
}

pub fn build_subtitle_request(
    secret: &AdapterSecret,
    rel_path: &str,
) -> Result<AdapterRequest, AdapterError> {
    build_path_request(secret, rel_path, None, false)
}

fn build_path_request(
    secret: &AdapterSecret,
    rel_path: &str,
    range_header: Option<String>,
    allow_public_media_redirect: bool,
) -> Result<AdapterRequest, AdapterError> {
    let base = AdapterUrl::parse(&secret.url, secret.scope())?;
    let segs: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return Err(AdapterError::InvalidResponse);
    }
    let url = base.join_segments(&segs, &[])?;
    if !path_within_root(url.path(), base.root_prefix()) {
        return Err(AdapterError::InvalidResponse);
    }
    let mut headers = dav_auth_headers(secret);
    headers.push(("Accept".into(), "*/*".into()));
    headers.push(("Accept-Encoding".into(), "identity".into()));
    if let Some(range) = range_header {
        headers.push(("Range".into(), range));
    }
    Ok(AdapterRequest {
        method: Method::GET,
        url,
        headers,
        body: None,
        timeout: Duration::from_millis(adapter_timeout_ms(secret.timeout_ms)),
        allow_public_media_redirect,
        webdav_root_prefix: Some(base.root_prefix().to_owned()),
    })
}

/// Byte-truth probes for one sync of an ordinary (LAN) WebDAV server.
pub(super) const MAX_WEBDAV_PROBES_PER_SYNC: usize = 24;
/// Debrid-backed or public WebDAV: every Range read costs a metered upstream fetch.
pub(super) const MAX_DEBRID_WEBDAV_PROBES_PER_SYNC: usize = 4;
const DEBRID_HOST_MARKERS: &[&str] = &["debrid", "torbox", "premiumize", "zurg"];

/// Sync-time Range probing budget for `secret`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProbeBudget {
    pub probes: usize,
    pub concurrency: usize,
}

/// Ordinary LAN WebDAV gets the full budget; debrid-backed hosts (Real-Debrid,
/// AllDebrid, TorBox, Premiumize, zurg) and non-LAN endpoints get a token one.
/// An unparseable URL probes nothing.
pub(super) fn probe_budget(secret: &AdapterSecret) -> ProbeBudget {
    let Ok(base) = AdapterUrl::parse(&secret.url, secret.scope()) else {
        return ProbeBudget {
            probes: 0,
            concurrency: 1,
        };
    };
    let debrid = url::Url::parse(&secret.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| DEBRID_HOST_MARKERS.iter().any(|m| host.contains(m)));
    if debrid || !base.is_lan_host() {
        ProbeBudget {
            probes: MAX_DEBRID_WEBDAV_PROBES_PER_SYNC,
            concurrency: 1,
        }
    } else {
        ProbeBudget {
            probes: MAX_WEBDAV_PROBES_PER_SYNC,
            concurrency: 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecars_follow_the_longest_stem_at_a_dot_boundary() {
        fn entry(name: &str) -> DavEntry {
            DavEntry {
                rel_segments: vec![name.into()],
                is_collection: false,
                size_bytes: 1,
                etag: None,
                last_modified: None,
            }
        }

        let videos = ["Film.mkv", "Film.Extended.mp4", "Film.Extended.mkv"].map(entry);
        let subs = vec![
            entry("Film.srt"),
            entry("Film.EXTENDED.en.forced.SRT"),
            entry("Filmography.srt"),
        ];
        let index = index_sidecars(&videos, subs);
        let standard = &index["film"];
        assert_eq!(standard.len(), 1);
        assert_eq!(standard[0].locator_value, "Film.srt");
        let extended = &index["film.extended"];
        assert_eq!(extended.len(), 1);
        assert_eq!(extended[0].idx, 0);
        assert_eq!(extended[0].locator_value, "Film.EXTENDED.en.forced.SRT");
        assert_eq!(extended[0].format, "srt");
        assert_eq!(extended[0].lang.as_deref(), Some("en"));
        assert!(extended[0].forced);
    }

    #[test]
    fn debrid_and_public_webdav_get_the_strict_probe_budget() {
        let budget = |url: &str, lan: bool| {
            probe_budget(&AdapterSecret {
                kind: AdapterKind::Webdav,
                url: url.into(),
                allow_private_network: lan,
                enabled: true,
                ..Default::default()
            })
        };
        let strict = ProbeBudget {
            probes: MAX_DEBRID_WEBDAV_PROBES_PER_SYNC,
            concurrency: 1,
        };
        let full = ProbeBudget {
            probes: MAX_WEBDAV_PROBES_PER_SYNC,
            concurrency: 2,
        };
        const { assert!(MAX_DEBRID_WEBDAV_PROBES_PER_SYNC < MAX_WEBDAV_PROBES_PER_SYNC) };
        assert_eq!(budget("http://192.168.1.20:8080/dav/", true), full);
        assert_eq!(budget("http://nas.local/media/", true), full);
        for debrid in [
            "https://dav.real-debrid.com/",
            "https://webdav.torbox.app/",
            "https://webdav.alldebrid.com/",
            "https://webdav.premiumize.me/",
            "http://zurg:9999/dav/",
            "http://ZURG.lan:9999/dav/",
        ] {
            assert_eq!(budget(debrid, true), strict, "{debrid}");
        }
        assert_eq!(budget("https://files.example.com/dav/", false), strict);
    }
}
