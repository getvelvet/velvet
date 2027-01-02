use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use velvet_proto::{MediaKind, TrailerResponse};

use crate::BrainState;

/// Bump when the cached trailer shape/selection changes so entries produced
/// by older logic (e.g. video-only AV1 itag 401) are never served again.
pub const TRAILER_CACHE_VERSION: &str = "v2";
/// Cached YouTube stream URLs are considered dead this long before `expire`.
const TRAILER_EXPIRY_MARGIN_SECS: i64 = 15 * 60;
/// Successful trailer entries are refreshed at least this often.
const TRAILER_SUCCESS_TTL_SECS: i64 = 3 * 3600;
/// Failed lookups (age-restricted, transient YouTube errors) retry after this.
const TRAILER_FAILURE_TTL_SECS: i64 = 30 * 60;
const YT_DLP_TIMEOUT: Duration = Duration::from_secs(15);
/// TMDb trailer/teaser keys tried before giving up.
const MAX_TRAILER_KEYS: usize = 4;
const HLS_MIME: &str = "application/x-mpegURL";

const PIPED_INSTANCES: &[&str] = &[
    "https://pipedapi.kavin.rocks",
    "https://pipedapi.adminforge.de",
];
const INVIDIOUS_INSTANCES: &[&str] = &["https://yewtu.be", "https://inv.nadeko.net"];
/// Trailer-proxy stream URLs stay valid this long (the underlying YouTube URL
/// has its own, shorter expiry; a stale one is re-resolved on the first 403).
const TRAILER_PROXY_TOKEN_TTL_SECS: i64 = 6 * 3600;

/// `?t=` capability for `/api/v1/trailer/{kind}/{tmdb_id}/stream`: `<expiry>.<sig>`.
/// Stateless HMAC-style tag keyed by the Brain's own admin secret, so the route
/// works for players that cannot attach a bearer header (like an ExoPlayer URL)
/// even when `require_auth = true`.
pub(crate) fn mint_proxy_token(state: &BrainState, kind: MediaKind, tmdb_id: u64) -> String {
    let expires = chrono::Utc::now().timestamp() + TRAILER_PROXY_TOKEN_TTL_SECS;
    format!("{expires}.{}", proxy_token_sig(state, kind, tmdb_id, expires))
}

pub(crate) fn proxy_token_valid(
    state: &BrainState,
    kind: MediaKind,
    tmdb_id: u64,
    token: &str,
) -> bool {
    let Some((expires, sig)) = token.split_once('.') else {
        return false;
    };
    let Ok(expires) = expires.parse::<i64>() else {
        return false;
    };
    if expires < chrono::Utc::now().timestamp() {
        return false;
    }
    let expected = proxy_token_sig(state, kind, tmdb_id, expires);
    bool::from(sig.as_bytes().ct_eq(expected.as_bytes()))
}

fn proxy_token_sig(state: &BrainState, kind: MediaKind, tmdb_id: u64, expires: i64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"velvet-trailer-proxy-v1\0");
    hasher.update(state.capability_signing_key());
    hasher.update(b"\0");
    hasher.update(kind.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(tmdb_id.to_le_bytes());
    hasher.update(b"\0");
    hasher.update(expires.to_le_bytes());
    hex::encode(&hasher.finalize()[..16])
}

/// Forget the cached stream URL for one trailer so the next resolve runs
/// yt-dlp/TMDb again (e.g. after YouTube answers 403 for an expired URL).
pub async fn invalidate_trailer(state: &Arc<BrainState>, kind: MediaKind, tmdb_id: u64) {
    let cache_key = format!(
        "{TRAILER_CACHE_VERSION}:{}:{tmdb_id}",
        kind.as_str()
    );
    if let Err(err) = state.db.delete_cached_trailer(&cache_key).await {
        tracing::warn!(error = %err, "failed to drop cached trailer");
    }
}

pub async fn resolve_trailer(
    state: &Arc<BrainState>,
    kind: MediaKind,
    tmdb_id: u64,
) -> Result<TrailerResponse> {
    let kind_str = kind.as_str();
    let cache_key = format!("{TRAILER_CACHE_VERSION}:{kind_str}:{tmdb_id}");
    if let Some((cached, fetched_at)) = state.db.cached_trailer_entry(&cache_key).await?
        && trailer_cache_valid(&cached, fetched_at, chrono::Utc::now())
    {
        return Ok(cached);
    }

    // Check if the catalog item already has a hydrated YouTube trailer key; if
    // yt-dlp resolves it cleanly, we skip the extra TMDb `/videos` round-trip.
    let cached_key = state
        .db
        .get_catalog_item(&format!("{kind_str}:{tmdb_id}"))
        .await
        .ok()
        .flatten()
        .and_then(|item| item.trailer_youtube_key)
        .filter(|key| valid_youtube_key(key));

    let mut failed_cached: Option<String> = None;
    let mut attempts_used: usize = 0;
    if let Some(key) = cached_key {
        attempts_used = 1;
        match resolve_with_yt_dlp(&key).await {
            Ok(response) => {
                state.db.cache_trailer(&cache_key, &response).await?;
                return Ok(response);
            }
            Err(err) => {
                tracing::debug!(key, error = %err, "yt-dlp failed for cached trailer key");
                failed_cached = Some(key);
            }
        }
    }

    let mut keys = fetch_tmdb_youtube_keys(state, kind, tmdb_id)
        .await
        .unwrap_or_default();
    if keys.is_empty()
        && let Some(key) = search_youtube_key(state, kind, tmdb_id).await?
    {
        keys.push(key);
    }

    // Prefer TMDb / search's top key for fallback; fall back to the failed
    // cached key only if upstream lookup produced nothing at all.
    let first_key = keys
        .first()
        .cloned()
        .or_else(|| failed_cached.clone())
        .ok_or_else(|| anyhow!("no trailer found for {kind_str} TMDb id {tmdb_id}"))?;

    // yt-dlp first (≈2s); age-restricted or broken keys fall through to the
    // next TMDb trailer/teaser key, staying within MAX_TRAILER_KEYS attempts.
    let mut resolved = None;
    for key in keys
        .iter()
        .filter(|k| failed_cached.as_deref() != Some(k.as_str()))
        .take(MAX_TRAILER_KEYS.saturating_sub(attempts_used))
    {
        match resolve_with_yt_dlp(key).await {
            Ok(response) => {
                resolved = Some(response);
                break;
            }
            Err(err) => tracing::debug!(key, error = %err, "yt-dlp trailer resolve failed"),
        }
    }

    // Piped/Invidious only as a bounded last resort.
    if resolved.is_none() {
        resolved = tokio::time::timeout(
            Duration::from_secs(10),
            resolve_youtube_stream_fallback(state, &first_key),
        )
        .await
        .ok()
        .and_then(Result::ok);
    }

    let response = resolved.unwrap_or(TrailerResponse {
        youtube_key: first_key,
        stream_url: None,
        mime_type: None,
        width: None,
        height: None,
        title: None,
    });
    state.db.cache_trailer(&cache_key, &response).await?;
    Ok(response)
}

/// Cache policy: a stream URL is valid until 15 min before its YouTube
/// `expire` (query `expire=` or path `/expire/<secs>/`) and for at most 3h;
/// a failed lookup (`stream_url: None`) is retried after 30 min.
pub fn trailer_cache_valid(
    cached: &TrailerResponse,
    fetched_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let age = now.signed_duration_since(fetched_at).num_seconds();
    if age < 0 {
        return false;
    }
    match cached.stream_url.as_deref() {
        Some(url) => {
            if age >= TRAILER_SUCCESS_TTL_SECS {
                return false;
            }
            match youtube_expiry(url) {
                Some(expire) => now.timestamp() + TRAILER_EXPIRY_MARGIN_SECS < expire,
                None => true,
            }
        }
        None => age < TRAILER_FAILURE_TTL_SECS,
    }
}

/// Unix expiry of a googlevideo URL, from `?expire=` or `/expire/<secs>/`.
fn youtube_expiry(raw: &str) -> Option<i64> {
    let url = reqwest::Url::parse(raw).ok()?;
    if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "expire") {
        return v.parse().ok();
    }
    let mut segments = url.path_segments()?;
    while let Some(seg) = segments.next() {
        if seg == "expire" {
            return segments.next()?.parse().ok();
        }
    }
    None
}

async fn fetch_tmdb_youtube_keys(
    state: &Arc<BrainState>,
    kind: MediaKind,
    tmdb_id: u64,
) -> Result<Vec<String>> {
    if !state.has_secret("tmdb") {
        return Ok(Vec::new());
    }
    let path = format!("/{}/{tmdb_id}/videos", kind.tmdb_path());
    let text = state.tmdb_get_text(&path, &[]).await?;
    let value: serde_json::Value =
        serde_json::from_str(&text).context("TMDb videos response invalid")?;
    Ok(extract_tmdb_youtube_keys(&value))
}

/// YouTube keys ordered by preference: official trailers, trailers, official
/// teasers, teasers, then anything else; deduped and capped.
fn extract_tmdb_youtube_keys(value: &serde_json::Value) -> Vec<String> {
    let Some(results) = value.get("results").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut ranked: Vec<(u8, usize, String)> = Vec::new();
    for (index, video) in results.iter().enumerate() {
        if video.get("site").and_then(|v| v.as_str()) != Some("YouTube") {
            continue;
        }
        let key = video
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if key.is_empty() || key.len() > 32 {
            continue;
        }
        let official = video.get("official").and_then(|v| v.as_bool()) == Some(true);
        let rank = match (video.get("type").and_then(|v| v.as_str()), official) {
            (Some("Trailer"), true) => 0,
            (Some("Trailer"), false) => 1,
            (Some("Teaser"), true) => 2,
            (Some("Teaser"), false) => 3,
            _ => 4,
        };
        ranked.push((rank, index, key.to_string()));
    }
    ranked.sort();
    let mut out: Vec<String> = Vec::new();
    for (_, _, key) in ranked {
        if !out.contains(&key) {
            out.push(key);
        }
        if out.len() >= MAX_TRAILER_KEYS {
            break;
        }
    }
    out
}

async fn fetch_json(state: &Arc<BrainState>, url: &str) -> Result<serde_json::Value> {
    state
        .http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json::<serde_json::Value>()
        .await
        .context("failed to decode JSON response")
}

async fn trailer_search_query(state: &Arc<BrainState>, kind: MediaKind, tmdb_id: u64) -> String {
    let media_id = format!("{}:{tmdb_id}", kind.as_str());
    if let Ok(Some(item)) = state.db.get_catalog_item(&media_id).await {
        return match item.year {
            Some(year) => format!("{} {year} official trailer", item.title),
            None => format!("{} official trailer", item.title),
        };
    }
    format!("{} {tmdb_id} official trailer", kind.as_str())
}

async fn search_youtube_key(
    state: &Arc<BrainState>,
    kind: MediaKind,
    tmdb_id: u64,
) -> Result<Option<String>> {
    let query = trailer_search_query(state, kind, tmdb_id).await;
    let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    let urls = PIPED_INSTANCES
        .iter()
        .map(|base| format!("{base}/api/v1/search?q={encoded}&filter=videos"))
        .chain(
            INVIDIOUS_INSTANCES
                .iter()
                .map(|base| format!("{base}/api/v1/search?q={encoded}&type=video")),
        );
    for url in urls {
        if let Ok(value) = fetch_json(state, &url).await
            && let Some(key) = extract_video_key_recursive(&value)
        {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

async fn resolve_youtube_stream_fallback(
    state: &Arc<BrainState>,
    youtube_key: &str,
) -> Result<TrailerResponse> {
    let urls = PIPED_INSTANCES
        .iter()
        .map(|base| format!("{base}/streams/{youtube_key}"))
        .chain(
            INVIDIOUS_INSTANCES
                .iter()
                .map(|base| format!("{base}/api/v1/videos/{youtube_key}")),
        );
    for url in urls {
        if let Ok(value) = fetch_json(state, &url).await
            && let Some(response) = parse_stream_response(youtube_key, &value)
        {
            return Ok(response);
        }
    }
    Err(anyhow!(
        "no Piped/Invidious stream with audio for {youtube_key}"
    ))
}

fn valid_youtube_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 32
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn resolve_with_yt_dlp(youtube_key: &str) -> Result<TrailerResponse> {
    if !valid_youtube_key(youtube_key) {
        return Err(anyhow!("invalid YouTube key"));
    }
    let watch_url = format!("https://www.youtube.com/watch?v={youtube_key}");
    let command = crate::process::tokio_command("yt-dlp")
        .args(["--no-playlist", "--no-warnings", "-j", "--", &watch_url])
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(YT_DLP_TIMEOUT, command)
        .await
        .map_err(|_| anyhow!("yt-dlp timed out"))?
        .map_err(|err| anyhow!("yt-dlp unavailable: {err}"))?;
    if !output.status.success() {
        return Err(anyhow!("yt-dlp failed for {youtube_key}"));
    }
    let info: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("yt-dlp returned invalid JSON")?;
    let pick = select_trailer_format(&info)
        .ok_or_else(|| anyhow!("no playable audio+video format for {youtube_key}"))?;
    Ok(TrailerResponse {
        youtube_key: youtube_key.into(),
        stream_url: Some(pick.url),
        mime_type: Some(pick.mime.into()),
        width: pick.width,
        height: pick.height,
        title: info
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

#[derive(Debug, Clone, PartialEq)]
struct TrailerPick {
    url: String,
    mime: &'static str,
    width: Option<u16>,
    height: Option<u16>,
}

fn codec_present(format: &serde_json::Value, key: &str) -> bool {
    format
        .get(key)
        .and_then(|v| v.as_str())
        .is_some_and(|c| !c.is_empty() && c != "none")
}

/// True when a `yt-dlp -j` format entry carries audio. YouTube's HLS audio
/// renditions (itags 233/234) omit `acodec` and instead set `audio_ext: "mp4"`
/// and `resolution: "audio only"`.
fn has_audio_track(format: &serde_json::Value) -> bool {
    codec_present(format, "acodec")
        || format
            .get("audio_ext")
            .and_then(|v| v.as_str())
            .is_some_and(|e| !e.is_empty() && e != "none")
        || format
            .get("resolution")
            .and_then(|v| v.as_str())
            .is_some_and(|r| r.eq_ignore_ascii_case("audio only"))
}

fn is_av1(format: &serde_json::Value) -> bool {
    format
        .get("vcodec")
        .and_then(|v| v.as_str())
        .is_some_and(|c| c.starts_with("av01"))
}

fn is_hls(format: &serde_json::Value) -> bool {
    format
        .get("protocol")
        .and_then(|v| v.as_str())
        .is_some_and(|p| p.starts_with("m3u8"))
        || format.get("url").and_then(|v| v.as_str()).is_some_and(|u| {
            u.contains(".m3u8") || u.contains("/hls_playlist/") || u.contains("/hls_variant/")
        })
}

fn dim(format: &serde_json::Value, key: &str) -> Option<u16> {
    format
        .get(key)
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok())
}

/// Pick a trailer stream from `yt-dlp -j` output that always has audio and
/// avoids AV1 (no hardware decode on Chromecast `sabrina`):
/// 1. an HLS master manifest that carries both non-AV1 video variants and an
///    audio rendition, or a muxed HLS variant — returned as `application/x-mpegURL`;
/// 2. else the highest progressive format with both audio and video (e.g.
///    itag 18 H.264+AAC) as `video/mp4`.
///
/// Never returns a video-only stream, and never labels HLS as MP4.
fn select_trailer_format(info: &serde_json::Value) -> Option<TrailerPick> {
    let formats: Vec<&serde_json::Value> = info
        .get("formats")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    // 1a. HLS master manifests with video + audio renditions.
    let mut best_master: Option<(u16, TrailerPick)> = None;
    let mut manifests: Vec<&str> = formats
        .iter()
        .filter(|f| is_hls(f))
        .filter_map(|f| f.get("manifest_url").and_then(|v| v.as_str()))
        .collect();
    manifests.sort();
    manifests.dedup();
    for manifest in manifests {
        let members: Vec<&&serde_json::Value> = formats
            .iter()
            .filter(|f| f.get("manifest_url").and_then(|v| v.as_str()) == Some(manifest))
            .collect();
        let has_audio = members.iter().any(|f| has_audio_track(f));
        let best_video = members
            .iter()
            .filter(|f| codec_present(f, "vcodec") && !is_av1(f))
            .max_by_key(|f| dim(f, "height").unwrap_or(0));
        if let (true, Some(video)) = (has_audio, best_video) {
            let height = dim(video, "height").unwrap_or(0);
            if best_master.as_ref().is_none_or(|(h, _)| height > *h) {
                best_master = Some((
                    height,
                    TrailerPick {
                        url: manifest.to_string(),
                        mime: HLS_MIME,
                        width: dim(video, "width"),
                        height: dim(video, "height"),
                    },
                ));
            }
        }
    }
    if let Some((_, pick)) = best_master {
        return Some(pick);
    }

    // 1b. Muxed HLS variants (audio + video in one playlist).
    if let Some(f) = formats
        .iter()
        .filter(|f| {
            is_hls(f) && codec_present(f, "vcodec") && codec_present(f, "acodec") && !is_av1(f)
        })
        .max_by_key(|f| dim(f, "height").unwrap_or(0))
        && let Some(url) = f
            .get("manifest_url")
            .or_else(|| f.get("url"))
            .and_then(|v| v.as_str())
    {
        return Some(TrailerPick {
            url: url.to_string(),
            mime: HLS_MIME,
            width: dim(f, "width"),
            height: dim(f, "height"),
        });
    }

    // 2. Progressive audio+video (itag 18 and friends).
    let f = formats
        .iter()
        .filter(|f| !is_hls(f))
        .filter(|f| codec_present(f, "vcodec") && codec_present(f, "acodec") && !is_av1(f))
        .filter(|f| {
            f.get("url")
                .and_then(|v| v.as_str())
                .is_some_and(|u| u.starts_with("https://"))
        })
        .max_by_key(|f| {
            (
                dim(f, "height").unwrap_or(0),
                f.get("ext").and_then(|v| v.as_str()) == Some("mp4"),
            )
        })?;
    let mime = match f.get("ext").and_then(|v| v.as_str()) {
        Some("webm") => "video/webm",
        _ => "video/mp4",
    };
    Some(TrailerPick {
        url: f.get("url")?.as_str()?.to_string(),
        mime,
        width: dim(f, "width"),
        height: dim(f, "height"),
    })
}

fn stream_mime(map: &serde_json::Map<String, serde_json::Value>) -> Option<&str> {
    map.get("mimeType")
        .or_else(|| map.get("mime_type"))
        .or_else(|| map.get("type"))
        .and_then(|v| v.as_str())
}

fn parse_stream_response(youtube_key: &str, value: &serde_json::Value) -> Option<TrailerResponse> {
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let mut best: Option<(u64, &serde_json::Map<String, serde_json::Value>)> = None;
    find_best_stream(value, &mut best);
    let (_, stream) = best?;
    Some(TrailerResponse {
        youtube_key: youtube_key.into(),
        stream_url: stream
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        mime_type: stream_mime(stream).map(|m| m.split(';').next().unwrap_or(m).trim().to_string()),
        width: stream
            .get("width")
            .and_then(|v| v.as_u64())
            .map(|v| v as u16),
        height: stream
            .get("height")
            .and_then(|v| v.as_u64())
            .map(|v| v as u16),
        title,
    })
}

/// Best Piped/Invidious stream that is explicitly audio+video (never
/// `videoOnly`), not AV1, and not an HLS URL mislabelled as MP4. Single
/// borrowed traversal replacing on `>=` width to preserve stable-sort ties.
fn find_best_stream<'a>(
    value: &'a serde_json::Value,
    best: &mut Option<(u64, &'a serde_json::Map<String, serde_json::Value>)>,
) {
    match value {
        serde_json::Value::Object(map) => {
            if let (Some(url), Some(mime)) =
                (map.get("url").and_then(|v| v.as_str()), stream_mime(map))
                && url.starts_with("http")
                && mime.starts_with("video/")
            {
                let explicit_av = map.get("videoOnly").and_then(|v| v.as_bool()) == Some(false);
                let mime_lower = mime.to_ascii_lowercase();
                let audio_in_mime = ["mp4a", "opus", "vorbis", "ac-3", "ec-3"]
                    .iter()
                    .any(|codec| mime_lower.contains(codec));
                let codec = map
                    .get("codec")
                    .or_else(|| map.get("encoding"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if (explicit_av || audio_in_mime)
                    && !codec.starts_with("av01")
                    && !mime_lower.contains("av01")
                    && !url.contains(".m3u8")
                {
                    let width = map.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
                    if best.as_ref().is_none_or(|(w, _)| width >= *w) {
                        *best = Some((width, map));
                    }
                }
            }
            for child in map.values() {
                find_best_stream(child, best);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items {
                find_best_stream(child, best);
            }
        }
        _ => {}
    }
}

fn extract_video_key_recursive(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => {
            for key_name in ["videoId", "video_id", "id"] {
                if let Some(id) = map.get(key_name).and_then(|v| v.as_str())
                    && id.len() == 11
                {
                    return Some(id.to_string());
                }
            }
            if let Some(url) = map.get("url").and_then(|v| v.as_str())
                && let Some(id) = url.split("watch?v=").nth(1).and_then(|rest| rest.get(..11))
            {
                return Some(id.to_string());
            }
            map.values().find_map(extract_video_key_recursive)
        }
        serde_json::Value::Array(items) => items.iter().find_map(extract_video_key_recursive),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    #[test]
    fn tmdb_and_stream_json_extractors_work() {
        let tmdb = json!({"results":[{"site":"YouTube","type":"Trailer","key":"abc123def45"}]});
        assert_eq!(
            extract_tmdb_youtube_keys(&tmdb).first().map(String::as_str),
            Some("abc123def45")
        );
        let piped = json!({
            "title": "Trailer",
            "videoStreams": [
                {"url":"https://example.test/low.mp4","mimeType":"video/mp4","width":640,"height":360,"videoOnly":false},
                {"url":"https://example.test/high.mp4","mimeType":"video/mp4","width":1920,"height":1080,"videoOnly":false}
            ]
        });
        let parsed = parse_stream_response("abc123def45", &piped).unwrap();
        assert_eq!(
            parsed.stream_url.as_deref(),
            Some("https://example.test/high.mp4")
        );
        assert_eq!(parsed.width, Some(1920));
    }

    #[allow(clippy::too_many_arguments)]
    fn yt_format(
        id: &str,
        protocol: &str,
        vcodec: &str,
        acodec: &str,
        height: u64,
        manifest: Option<&str>,
        url: &str,
        ext: &str,
    ) -> serde_json::Value {
        let mut f = json!({
            "format_id": id, "protocol": protocol, "vcodec": vcodec, "acodec": acodec,
            "height": height, "width": height * 16 / 9, "url": url, "ext": ext,
        });
        if let Some(m) = manifest {
            f["manifest_url"] = json!(m);
        }
        f
    }

    #[test]
    fn yt_dlp_selection_prefers_hls_master_with_audio_and_rejects_video_only_av1() {
        let master = "https://manifest.googlevideo.com/api/manifest/hls_variant/expire/1795905855/id/x/file/index.m3u8";
        let info = json!({"title": "Trailer", "formats": [
            yt_format("233", "m3u8_native", "none", "mp4a.40.5", 0, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/233/index.m3u8", "mp4"),
            yt_format("270", "m3u8_native", "avc1.640028", "none", 1080, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/270/index.m3u8", "mp4"),
            yt_format("616", "m3u8_native", "vp09.00.40.08", "none", 1080, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/616/index.m3u8", "mp4"),
            yt_format("401", "https", "av01.0.12M.08", "none", 2160, None, "https://rr.googlevideo.com/videoplayback?itag=401", "mp4"),
            yt_format("18", "https", "avc1.42001E", "mp4a.40.2", 360, None, "https://rr.googlevideo.com/videoplayback?itag=18", "mp4"),
        ]});
        let pick = select_trailer_format(&info).unwrap();
        assert_eq!(pick.url, master);
        assert_eq!(pick.mime, "application/x-mpegURL");
        assert_eq!(pick.height, Some(1080));

        let real_yt = json!({"formats": [
            {
                "format_id": "234",
                "protocol": "m3u8_native",
                "vcodec": "none",
                "audio_ext": "mp4",
                "video_ext": "none",
                "resolution": "audio only",
                "manifest_url": master,
                "url": "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/234/index.m3u8"
            },
            yt_format("270", "m3u8_native", "avc1.640028", "none", 1080, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/270/index.m3u8", "mp4"),
        ]});
        let pick2 = select_trailer_format(&real_yt).unwrap();
        assert_eq!(pick2.url, master);
        assert_eq!(pick2.mime, "application/x-mpegURL");
    }

    #[test]
    fn yt_dlp_selection_falls_back_to_progressive_av_and_never_video_only() {
        let master = "https://manifest.googlevideo.com/api/manifest/hls_variant/m.m3u8";
        let info = json!({"formats": [
            yt_format("616", "m3u8_native", "vp09.00.40.08", "none", 1080, Some(master), "https://x/616.m3u8", "mp4"),
            yt_format("401", "https", "av01.0.12M.08", "none", 2160, None, "https://rr.googlevideo.com/videoplayback?itag=401", "mp4"),
            yt_format("399", "https", "av01.0.08M.08", "mp4a.40.2", 1080, None, "https://rr.googlevideo.com/videoplayback?itag=399", "mp4"),
            yt_format("137", "https", "avc1.640028", "none", 1080, None, "https://rr.googlevideo.com/videoplayback?itag=137", "mp4"),
            yt_format("18", "https", "avc1.42001E", "mp4a.40.2", 360, None, "https://rr.googlevideo.com/videoplayback?itag=18", "mp4"),
        ]});
        let pick = select_trailer_format(&info).unwrap();
        assert!(pick.url.ends_with("itag=18"), "{pick:?}");
        assert_eq!(pick.mime, "video/mp4");

        let muxed = json!({"formats": [
            yt_format("96", "m3u8_native", "avc1.640028", "mp4a.40.2", 1080, None, "https://x/96/index.m3u8", "mp4"),
        ]});
        let pick = select_trailer_format(&muxed).unwrap();
        assert_eq!(pick.mime, "application/x-mpegURL");
        assert!(pick.url.contains(".m3u8"));

        let none = json!({"formats": [
            yt_format("401", "https", "av01.0.12M.08", "none", 2160, None, "https://rr/401", "mp4"),
            yt_format("137", "https", "avc1.640028", "none", 1080, None, "https://rr/137", "mp4"),
        ]});
        assert!(select_trailer_format(&none).is_none());
    }

    #[test]
    fn piped_fallback_skips_video_only_and_hls_mislabelled_as_mp4() {
        let piped = json!({"videoStreams": [
            {"url":"https://example.test/av1.mp4","mimeType":"video/mp4","codec":"av01.0.08M.08","width":3840,"videoOnly":false},
            {"url":"https://example.test/vo.mp4","mimeType":"video/mp4","width":1920,"videoOnly":true},
            {"url":"https://example.test/x.m3u8","mimeType":"video/mp4","width":1920,"videoOnly":false},
            {"url":"https://example.test/ok.mp4","mimeType":"video/mp4","width":640,"videoOnly":false}
        ]});
        let parsed = parse_stream_response("abc123def45", &piped).unwrap();
        assert_eq!(
            parsed.stream_url.as_deref(),
            Some("https://example.test/ok.mp4")
        );
        let invidious = json!({
            "adaptiveFormats": [{"url":"https://example.test/adaptive.mp4","type":"video/mp4; codecs=\"avc1.640028\"","width":1920}],
            "formatStreams": [{"url":"https://example.test/muxed.mp4","type":"video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"","width":640}]
        });
        let parsed = parse_stream_response("abc123def45", &invidious).unwrap();
        assert_eq!(
            parsed.stream_url.as_deref(),
            Some("https://example.test/muxed.mp4")
        );
        assert_eq!(parsed.mime_type.as_deref(), Some("video/mp4"));
    }

    #[test]
    fn tmdb_trailer_keys_are_ordered_with_alternates() {
        let tmdb = json!({"results":[
            {"site":"YouTube","type":"Teaser","key":"teaser00001","official":true},
            {"site":"Vimeo","type":"Trailer","key":"vimeo"},
            {"site":"YouTube","type":"Trailer","key":"unofficial1","official":false},
            {"site":"YouTube","type":"Trailer","key":"NYFJqJGvUHE","official":true},
            {"site":"YouTube","type":"Featurette","key":"featurette1"},
            {"site":"YouTube","type":"Trailer","key":"NYFJqJGvUHE","official":true}
        ]});
        assert_eq!(
            extract_tmdb_youtube_keys(&tmdb),
            ["NYFJqJGvUHE", "unofficial1", "teaser00001", "featurette1"]
        );
        assert!(valid_youtube_key("NYFJqJGvUHE"));
        assert!(!valid_youtube_key("--exec=rm"));
    }

    #[test]
    fn trailer_cache_ttl_honours_expiry_age_and_failures() {
        let now = Utc::now();
        let expire_in = |secs: i64| (now.timestamp() + secs).to_string();
        let ok = |url: String| TrailerResponse {
            youtube_key: "k".into(),
            stream_url: Some(url),
            mime_type: Some("video/mp4".into()),
            width: None,
            height: None,
            title: None,
        };
        let fresh = now - chrono::Duration::minutes(5);
        assert!(trailer_cache_valid(
            &ok(format!(
                "https://rr.googlevideo.com/videoplayback?expire={}&itag=18",
                expire_in(7200)
            )),
            fresh,
            now
        ));
        assert!(!trailer_cache_valid(
            &ok(format!(
                "https://rr.googlevideo.com/videoplayback?expire={}",
                expire_in(600)
            )),
            fresh,
            now
        ));
        assert!(!trailer_cache_valid(
            &ok(format!(
                "https://manifest.googlevideo.com/api/manifest/hls_variant/expire/{}/id/x",
                expire_in(300)
            )),
            fresh,
            now
        ));
        assert!(trailer_cache_valid(
            &ok(format!(
                "https://manifest.googlevideo.com/api/manifest/hls_variant/expire/{}/id/x",
                expire_in(9000)
            )),
            fresh,
            now
        ));
        let old = now - chrono::Duration::hours(4);
        assert!(!trailer_cache_valid(
            &ok(format!(
                "https://rr.googlevideo.com/videoplayback?expire={}",
                expire_in(20000)
            )),
            old,
            now
        ));
        let failed = TrailerResponse {
            stream_url: None,
            ..ok(String::new())
        };
        assert!(trailer_cache_valid(
            &failed,
            now - chrono::Duration::minutes(10),
            now
        ));
        assert!(!trailer_cache_valid(
            &failed,
            now - chrono::Duration::minutes(31),
            now
        ));
    }
}
