use std::collections::VecDeque;
use std::io::Write;
use std::sync::Mutex;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use flate2::{Compression, write::GzEncoder};
use serde::Serialize;

/// Marks a response whose available encodings were already negotiated.
#[derive(Clone)]
pub(crate) struct Negotiated;

#[derive(Clone)]
pub(crate) struct Payload {
    pub raw: Bytes,
    pub gzip: Option<Bytes>,
}

pub(crate) const CACHE_BYTES: usize = 2 * 1024 * 1024;

impl Payload {
    pub fn size(&self) -> usize {
        self.raw.len() + self.gzip.as_ref().map_or(0, Bytes::len)
    }

    pub fn json(value: &impl Serialize) -> serde_json::Result<Self> {
        Ok(Self::new(serde_json::to_vec(value)?.into(), true))
    }

    pub fn json_response(&self, request: &HeaderMap) -> Response {
        self.response(request, "application/json")
    }

    pub fn new(raw: Bytes, compressible: bool) -> Self {
        let gzip = if compressible && raw.len() >= 32 {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::new(4));
            encoder
                .write_all(&raw)
                .and_then(|()| encoder.finish())
                .ok()
                .map(Bytes::from)
        } else {
            None
        };
        Self { raw, gzip }
    }

    pub fn response(&self, request: &HeaderMap, content_type: &'static str) -> Response {
        let mut response = Response::new(Body::empty());
        self.vary(&mut response);
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        let bytes = if let Some(gzip) = &self.gzip
            && accepts_gzip(request)
        {
            response
                .headers_mut()
                .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            gzip
        } else {
            &self.raw
        };
        *response.body_mut() = Body::from(bytes.clone());
        response
    }

    pub fn vary(&self, response: &mut Response) {
        response.extensions_mut().insert(Negotiated);
        if self.gzip.is_some() {
            response
                .headers_mut()
                .append(header::VARY, HeaderValue::from_static("accept-encoding"));
        }
    }
}

/// Small, byte-bounded LRU of already-materialized responses. Cache keys
/// must include all inputs to the response, not just the request path.
pub(crate) struct PayloadCache<K>(Mutex<CacheEntries<K>>);

struct CacheEntries<K> {
    entries: VecDeque<(K, Payload)>,
    bytes: usize,
}

impl<K> Default for PayloadCache<K> {
    fn default() -> Self {
        Self(Mutex::new(CacheEntries {
            entries: VecDeque::new(),
            bytes: 0,
        }))
    }
}

impl<K: PartialEq> PayloadCache<K> {
    pub fn get(&self, key: &K) -> Option<Payload> {
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let idx = cache.entries.iter().position(|(k, _)| k == key)?;
        let entry = cache.entries.remove(idx)?;
        let payload = entry.1.clone();
        cache.entries.push_back(entry);
        Some(payload)
    }

    pub fn put(&self, key: K, payload: Payload) {
        const MAX_ENTRIES: usize = 32;
        let bytes = payload.size();
        if bytes > CACHE_BYTES {
            return;
        }
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = cache.entries.iter().position(|(k, _)| k == &key)
            && let Some((_, old)) = cache.entries.remove(idx)
        {
            cache.bytes -= old.size();
        }
        while cache.entries.len() >= MAX_ENTRIES || cache.bytes + bytes > CACHE_BYTES {
            let (_, old) = cache.entries.pop_front().expect("cache byte accounting");
            cache.bytes -= old.size();
        }
        cache.entries.push_back((key, payload));
        cache.bytes += bytes;
    }
}

fn quality(param: &str) -> Option<u16> {
    let (q, value) = param.trim().split_once('=')?;
    if !q.eq_ignore_ascii_case("q") {
        return None;
    }
    let (whole, frac) = value.split_once('.').unwrap_or((value, ""));
    let mut score = match whole {
        "0" => 0,
        "1" => 1000,
        _ => return None,
    };
    if frac.len() > 3 {
        return None;
    }
    for (digit, scale) in frac.bytes().zip([100, 10, 1]) {
        if !digit.is_ascii_digit() {
            return None;
        }
        score += u16::from(digit - b'0') * scale;
    }
    (score <= 1000).then_some(score)
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    let (mut gzip, mut identity, mut wildcard) = (None, None, None);
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else { continue };
        for coding in value.split(',').map(str::trim) {
            let (name, param) = coding.split_once(';').unwrap_or((coding, ""));
            let name = name.trim();
            let slot = if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
                &mut gzip
            } else if name.eq_ignore_ascii_case("identity") {
                &mut identity
            } else if name == "*" {
                &mut wildcard
            } else {
                continue;
            };
            let Some(q) = (if param.is_empty() {
                Some(1000)
            } else {
                quality(param)
            }) else {
                continue;
            };
            *slot = Some(slot.unwrap_or(0).max(q));
        }
    }
    let gzip = gzip.or(wildcard).unwrap_or(0);
    gzip > 0 && gzip >= identity.unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiates_gzip_without_overriding_explicit_rejection() {
        for (encoding, expected) in [
            ("", false),
            ("br", false),
            ("gzip", true),
            ("GZip , deflate, br, zstd", true),
            ("gzip; q=0.001", true),
            ("gzip;q=0, *;q=1", false),
            ("br, *;q=0.5", true),
            ("gzip;q=0.2, identity;q=0.8", false),
            ("gzip;q=1.001", false),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(encoding));
            assert_eq!(accepts_gzip(&headers), expected, "{encoding}");
        }
    }
}
