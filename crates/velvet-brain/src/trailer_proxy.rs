//! Opt-in trailer byte proxy (`[trailer] proxy = true`).
//!
//! Some TVs cannot play a trailer straight from YouTube's `googlevideo` URL
//! (Fire OS 6's old ExoPlayer gets `403` while the Brain's own request
//! succeeds). When the setting is on, `/api/v1/trailer/{kind}/{id}` hands the
//! player a Brain-local URL instead, and this module pipes the upstream
//! response through — Range headers in, status/headers/chunks out, nothing
//! stored or cached. Streamed bytes stop when the player disconnects.
//!
//! Two googlevideo quirks shape the implementation: it refuses open-ended
//! `Range: bytes=N-` requests (what ExoPlayer sends when it does not know the
//! file length) and it refuses ranges larger than about 2 MiB. So the proxy
//! learns the total size with a one-byte probe, then streams the requested
//! span itself in bounded chunks, one at a time, as the player consumes them.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::{Stream, StreamExt};
use velvet_proto::MediaKind;

use crate::BrainState;

const CONNECT_WAIT: Duration = Duration::from_secs(20);
/// Largest single upstream Range request googlevideo accepts (verified: 2 MiB
/// works, 4 MiB is 403). Kept at 2 MiB; chunks are fetched lazily.
const CHUNK_BYTES: u64 = 2 * 1024 * 1024;

/// Answer `/api/v1/trailer/{kind}/{tmdb_id}/stream`.
///
/// `token` is the `?t=` capability minted by [`crate::trailer::mint_proxy_token`];
/// `range` is the player's `Range` header.
pub(crate) async fn stream(
    state: &Arc<BrainState>,
    kind: MediaKind,
    tmdb_id: u64,
    token: Option<&str>,
    range: Option<&str>,
    head: bool,
) -> Response {
    if !state.config.trailer_proxy {
        return (StatusCode::NOT_FOUND, "trailer proxy is off").into_response();
    }
    let Some(token) = token else {
        return (StatusCode::UNAUTHORIZED, "missing trailer token").into_response();
    };
    if !crate::trailer::proxy_token_valid(state, kind, tmdb_id, token) {
        return (StatusCode::UNAUTHORIZED, "invalid trailer token").into_response();
    }

    let requested = parse_range(range);
    let mut refreshed = false;
    loop {
        let trailer = match crate::trailer::resolve_trailer(state, kind, tmdb_id).await {
            Ok(trailer) => trailer,
            Err(err) => {
                tracing::debug!(error = %err, "trailer proxy: resolve failed");
                return (StatusCode::BAD_GATEWAY, "trailer unavailable").into_response();
            }
        };
        let Some(url) = trailer.stream_url.as_deref() else {
            return (StatusCode::NOT_FOUND, "trailer unavailable").into_response();
        };

        // A one-byte range request is the cheapest way to learn the total size
        // (and confirm the URL still works) without ever asking for an
        // open-ended range.
        let probe = state
            .http
            .get(url)
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send();
        let probe = match tokio::time::timeout(CONNECT_WAIT, probe).await {
            Ok(Ok(response)) => response,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "trailer proxy: upstream request failed");
                return (StatusCode::BAD_GATEWAY, "trailer unavailable").into_response();
            }
            Err(_) => {
                return (StatusCode::GATEWAY_TIMEOUT, "trailer upstream timed out").into_response();
            }
        };

        let status = probe.status();
        // An expired googlevideo URL answers 403/410. Drop the cached entry and
        // re-resolve once so the player's retry (or this same request) gets a
        // fresh URL. Only ever one retry.
        if matches!(
            status,
            StatusCode::FORBIDDEN | StatusCode::GONE | StatusCode::NOT_FOUND
        ) && !refreshed
        {
            refreshed = true;
            crate::trailer::invalidate_trailer(state, kind, tmdb_id).await;
            continue;
        }
        if !status.is_success() {
            tracing::debug!(status = status.as_u16(), "trailer proxy: upstream refused");
            return (StatusCode::BAD_GATEWAY, "trailer unavailable").into_response();
        }

        let total = probe
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.rsplit_once('/'))
            .and_then(|(_, total)| total.trim().parse::<u64>().ok())
            .filter(|total| *total > 0);
        let content_type = probe
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("video/mp4"));

        let Some(total) = total else {
            // No usable Content-Range: relay the probe response as-is so a
            // plain upstream (e.g. tests or a direct file) still works.
            let status = probe.status();
            let headers = proxy_headers(probe.headers());
            let mut response = if head {
                Response::new(Body::empty())
            } else {
                let stream = probe
                    .bytes_stream()
                    .map(|chunk| chunk.map_err(std::io::Error::other));
                Response::new(Body::from_stream(stream))
            };
            *response.status_mut() = status;
            *response.headers_mut() = headers;
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return response;
        };

        let start = requested.map_or(0, |(start, _)| start);
        let end = requested
            .and_then(|(_, end)| end)
            .unwrap_or(total.saturating_sub(1))
            .min(total.saturating_sub(1));
        if start >= total || end < start {
            return range_not_satisfiable(total);
        }
        let length = end - start + 1;

        let mut response = if head {
            Response::new(Body::empty())
        } else {
            Response::new(Body::from_stream(chunk_stream(
                state.http.clone(),
                url.to_string(),
                start,
                end,
            )))
        };
        *response.status_mut() = if requested.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, content_type);
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&length.to_string()).expect("length header"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if requested.is_some() {
            headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
                    .expect("content-range header"),
            );
        }
        return response;
    }
}

/// `Range` header → `(start, Some(end))` for `bytes=A-B`, `(start, None)` for
/// `bytes=A-`. Multi-range or malformed requests are treated as a full fetch.
fn parse_range(value: Option<&str>) -> Option<(u64, Option<u64>)> {
    let value = value?.trim();
    let spec = value.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = match end.trim() {
        "" => None,
        end => Some(end.parse::<u64>().ok()?),
    };
    if end.is_some_and(|end| end < start) {
        return None;
    }
    Some((start, end))
}

fn range_not_satisfiable(total: u64) -> Response {
    let mut response = (StatusCode::RANGE_NOT_SATISFIABLE, "").into_response();
    if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
        response.headers_mut().insert(header::CONTENT_RANGE, value);
    }
    response
}

/// Stream `start..=end` out of the upstream URL in bounded, sequential chunks.
/// Each chunk is only requested when the previous one has been handed to the
/// player, so dropping the response cancels any further fetching.
fn chunk_stream(
    client: reqwest::Client,
    url: String,
    start: u64,
    end: u64,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    struct ChunkState {
        client: reqwest::Client,
        url: String,
        next: u64,
        end: u64,
    }
    futures::stream::unfold(
        Some(ChunkState {
            client,
            url,
            next: start,
            end,
        }),
        |state| async move {
            let mut state = state?;
            if state.next > state.end {
                return None;
            }
            let chunk_end = state
                .next
                .saturating_add(CHUNK_BYTES - 1)
                .min(state.end);
            let response = state
                .client
                .get(&state.url)
                .header(
                    reqwest::header::RANGE,
                    format!("bytes={}-{}", state.next, chunk_end),
                )
                .send()
                .await;
            let response = match response {
                Ok(response) if response.status().is_success() => response,
                Ok(response) => {
                    let err = std::io::Error::other(format!(
                        "trailer upstream refused chunk with {}",
                        response.status()
                    ));
                    return Some((Err(err), None));
                }
                Err(err) => {
                    return Some((Err(std::io::Error::other(err)), None));
                }
            };
            match response.bytes().await {
                Ok(bytes) if !bytes.is_empty() => {
                    let len = bytes.len() as u64;
                    state.next = state.next.saturating_add(len);
                    let more = state.next <= state.end;
                    Some((Ok(bytes), more.then_some(state)))
                }
                Ok(_) => None,
                Err(err) => Some((Err(std::io::Error::other(err)), None)),
            }
        },
    )
}

/// Upstream headers a player needs when relaying a whole response untouched.
fn proxy_headers(upstream: &reqwest::header::HeaderMap) -> HeaderMap {
    const KEEP: [header::HeaderName; 6] = [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
    ];
    let mut headers = HeaderMap::new();
    for name in KEEP {
        if let Some(value) = upstream.get(&name)
            && let Ok(value) = HeaderValue::from_bytes(value.as_bytes())
        {
            headers.insert(name, value);
        }
    }
    headers
}
