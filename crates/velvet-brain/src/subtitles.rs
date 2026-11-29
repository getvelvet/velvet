use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use flate2::read::GzDecoder;
use serde::Deserialize;
use velvet_artwork::{public_artwork_client, sha256_hex};
use velvet_proto::{ExternalSubtitle, MediaKind, SubtitleSearchRequest, SubtitleSearchResponse};

const DEFAULT_OPENSUBTITLES_BASE: &str = "https://opensubtitles-v3.strem.fun";
const SEARCH_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const SEARCH_CACHE_CAPACITY: usize = 128;
const TOKEN_REGISTRY_CAPACITY: usize = 512;
const FILE_CACHE_CAPACITY: usize = 64;
const MAX_SUBTITLE_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESULTS_PER_SEARCH: usize = 8;

#[derive(Clone)]
struct RegisteredSubtitle {
    upstream_url: String,
    mime_type: String,
}

#[derive(Clone)]
struct CachedSearch {
    fetched_at: Instant,
    subtitles: Vec<ExternalSubtitle>,
}

#[derive(Clone)]
struct CachedFile {
    mime_type: String,
    bytes: Vec<u8>,
}

/// External subtitle search + UTF-8 normalizing proxy for the Velvet Brain.
///
/// The TV client never calls third-party subtitle hosts directly (respecting
/// Android's `PlaybackHttp` SSRF guard). Instead, Brain queries OpenSubtitles v3,
/// registers each validated upstream URL under an opaque SHA-256 token, and
/// serves clean UTF-8 `.srt`/`.vtt`/`.ass` files from `/api/v1/subtitles/file/{token}.{ext}`.
pub struct SubtitleService {
    http: reqwest::Client,
    opensubtitles_base: String,
    allow_local_upstream: bool,
    search_cache: Mutex<HashMap<String, CachedSearch>>,
    tokens: Mutex<HashMap<String, RegisteredSubtitle>>,
    file_cache: Mutex<HashMap<String, CachedFile>>,
}

impl SubtitleService {
    pub fn new() -> Result<Self> {
        // Reuse the public-IP-only client with per-hop redirect validation.
        let http = public_artwork_client().context("failed to build subtitle HTTP client")?;
        Ok(Self {
            http,
            opensubtitles_base: DEFAULT_OPENSUBTITLES_BASE.to_string(),
            allow_local_upstream: false,
            search_cache: Mutex::new(HashMap::new()),
            tokens: Mutex::new(HashMap::new()),
            file_cache: Mutex::new(HashMap::new()),
        })
    }

    #[cfg(test)]
    pub fn for_test(base_url: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            http,
            opensubtitles_base: base_url.trim_end_matches('/').to_string(),
            allow_local_upstream: true,
            search_cache: Mutex::new(HashMap::new()),
            tokens: Mutex::new(HashMap::new()),
            file_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Search external subtitles for an IMDb title (and optional episode).
    pub async fn search(
        &self,
        request: &SubtitleSearchRequest,
        imdb_id: &str,
    ) -> Result<SubtitleSearchResponse> {
        let started = Instant::now();
        let imdb = imdb_id.trim();
        if !imdb.starts_with("tt") || imdb.len() < 4 {
            return Err(anyhow!("valid IMDb id is required to search subtitles"));
        }

        let wanted = normalize_wanted_languages(&request.languages);
        let stremio_type = match request.kind {
            MediaKind::Movie => "movie",
            MediaKind::Series | MediaKind::Anime => "series",
        };
        let resource_id = match (request.kind, request.season, request.episode) {
            (MediaKind::Series | MediaKind::Anime, Some(s), Some(e)) => {
                format!("{imdb}:{s}:{e}")
            }
            _ => imdb.to_string(),
        };

        let cache_key = format!(
            "{stremio_type}:{resource_id}:{}",
            wanted.join(",")
        );
        if let Some(hit) = self.cached_search(&cache_key) {
            return Ok(SubtitleSearchResponse {
                elapsed_ms: started.elapsed().as_millis() as u64,
                subtitles: hit,
            });
        }

        let url = format!(
            "{}/subtitles/{stremio_type}/{resource_id}.json",
            self.opensubtitles_base
        );
        let resp = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .with_context(|| format!("subtitle search request failed for {resource_id}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "subtitle provider returned HTTP {}",
                resp.status()
            ));
        }
        let body = resp
            .bytes()
            .await
            .context("failed to read subtitle search response")?;
        if body.len() > MAX_SUBTITLE_BYTES {
            return Err(anyhow!("subtitle search payload too large"));
        }

        let parsed: StremioSubtitlesEnvelope = serde_json::from_slice(&body)
            .context("invalid subtitle search JSON")?;
        let raw_subs = parsed.subtitles.unwrap_or_default();
        let ranked = self.rank_and_register(raw_subs, &wanted, request.filename.as_deref());

        {
            let mut cache = self.search_cache.lock().unwrap();
            if cache.len() >= SEARCH_CACHE_CAPACITY {
                cache.clear();
            }
            cache.insert(
                cache_key,
                CachedSearch {
                    fetched_at: Instant::now(),
                    subtitles: ranked.clone(),
                },
            );
        }

        Ok(SubtitleSearchResponse {
            elapsed_ms: started.elapsed().as_millis() as u64,
            subtitles: ranked,
        })
    }

    /// Fetch, normalize to UTF-8, and serve a previously registered subtitle file.
    pub async fn fetch_file(&self, filename: &str) -> Result<Option<(String, Vec<u8>)>> {
        let Some((token, ext)) = parse_token_filename(filename) else {
            return Ok(None);
        };
        let key = format!("{token}.{ext}");

        if let Some(cached) = self.file_cache.lock().unwrap().get(&key).cloned() {
            return Ok(Some((cached.mime_type, cached.bytes)));
        }

        let Some(registered) = self.tokens.lock().unwrap().get(&key).cloned() else {
            return Ok(None);
        };

        let resp = self
            .http
            .get(&registered.upstream_url)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .context("upstream subtitle download failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "upstream subtitle returned HTTP {}",
                resp.status()
            ));
        }

        let mut raw = Vec::new();
        let mut resp = resp;
        while let Some(chunk) = resp.chunk().await.context("failed reading subtitle bytes")? {
            if raw.len().saturating_add(chunk.len()) > MAX_SUBTITLE_BYTES {
                return Err(anyhow!("subtitle file exceeds 2 MiB limit"));
            }
            raw.extend_from_slice(&chunk);
        }

        let normalized = normalize_subtitle_bytes(&raw)?;
        {
            let mut cache = self.file_cache.lock().unwrap();
            if cache.len() >= FILE_CACHE_CAPACITY {
                cache.clear();
            }
            cache.insert(
                key,
                CachedFile {
                    mime_type: registered.mime_type.clone(),
                    bytes: normalized.clone(),
                },
            );
        }

        Ok(Some((registered.mime_type, normalized)))
    }

    fn cached_search(&self, key: &str) -> Option<Vec<ExternalSubtitle>> {
        let cache = self.search_cache.lock().unwrap();
        let entry = cache.get(key)?;
        if entry.fetched_at.elapsed() < SEARCH_CACHE_TTL {
            Some(entry.subtitles.clone())
        } else {
            None
        }
    }

    fn rank_and_register(
        &self,
        raw: Vec<StremioSubtitleEntry>,
        wanted: &[String],
        filename: Option<&str>,
    ) -> Vec<ExternalSubtitle> {
        let file_tokens: HashSet<String> = filename
            .map(|f| {
                f.split(|c: char| !c.is_alphanumeric())
                    .filter(|t| t.len() >= 2)
                    .map(|t| t.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();

        struct Scored {
            entry: StremioSubtitleEntry,
            lang: String,
            lang_name: String,
            format: &'static str,
            mime_type: &'static str,
            hearing_impaired: bool,
            forced: bool,
            score: i32,
        }

        let mut seen_urls = HashSet::new();
        let mut scored = Vec::new();

        for entry in raw {
            let upstream = entry.url.trim();
            if !self.is_allowed_upstream_url(upstream) || !seen_urls.insert(upstream.to_string()) {
                continue;
            }
            let Some(lang) = normalize_lang_code(&entry.lang) else {
                continue;
            };
            let wanted_rank = wanted.iter().position(|w| w == &lang);
            let Some(lang_idx) = wanted_rank else {
                continue;
            };

            let (format, mime_type) = detect_subtitle_format(upstream);
            let meta_lower = format!(
                "{} {}",
                entry.id.as_deref().unwrap_or_default(),
                upstream
            )
            .to_ascii_lowercase();
            let hearing_impaired = meta_lower.contains("sdh")
                || meta_lower.contains(".hi.")
                || meta_lower.contains("_hi_")
                || meta_lower.contains("hearing");
            let forced = meta_lower.contains("forced");

            let mut score = 1000 - (lang_idx as i32 * 200);
            if format == "srt" {
                score += 40;
            } else if format == "vtt" {
                score += 25;
            }
            if !hearing_impaired {
                score += 30;
            }
            if forced {
                score -= 20;
            }
            if !file_tokens.is_empty() {
                let overlap = meta_lower
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|t| t.len() >= 2 && file_tokens.contains(*t))
                    .count();
                score += (overlap.min(8) as i32) * 15;
            }

            let lang_name = language_display_name(&lang).to_string();
            scored.push(Scored {
                entry,
                lang,
                lang_name,
                format,
                mime_type,
                hearing_impaired,
                forced,
                score,
            });
        }

        scored.sort_by(|a, b| b.score.cmp(&a.score));
        scored.truncate(MAX_RESULTS_PER_SEARCH);

        let mut per_lang_counts: HashMap<String, usize> = HashMap::new();
        let mut registry = self.tokens.lock().unwrap();
        if registry.len() + scored.len() > TOKEN_REGISTRY_CAPACITY {
            registry.clear();
        }

        let mut out = Vec::with_capacity(scored.len());
        for item in scored {
            let count = per_lang_counts.entry(item.lang.clone()).or_insert(0);
            *count += 1;
            let num = *count;

            let token = sha256_hex(item.entry.url.trim().as_bytes());
            let file_key = format!("{token}.{}", item.format);
            registry.insert(
                file_key.clone(),
                RegisteredSubtitle {
                    upstream_url: item.entry.url.trim().to_string(),
                    mime_type: item.mime_type.to_string(),
                },
            );

            let mut label = format!("OpenSubtitles #{num}");
            if item.forced {
                label.push_str(" · Forced");
            } else if item.hearing_impaired {
                label.push_str(" · SDH");
            }

            out.push(ExternalSubtitle {
                id: format!("osv3-{}", &token[..12]),
                provider: "OpenSubtitles".to_string(),
                language: item.lang,
                language_name: item.lang_name,
                label,
                format: item.format.to_string(),
                mime_type: item.mime_type.to_string(),
                url: format!("/api/v1/subtitles/file/{file_key}"),
                hearing_impaired: item.hearing_impaired,
                forced: item.forced,
            });
        }
        out
    }

    fn is_allowed_upstream_url(&self, raw: &str) -> bool {
        let Ok(url) = reqwest::Url::parse(raw) else {
            return false;
        };
        if !matches!(url.scheme(), "https" | "http") || !url.username().is_empty() {
            return false;
        }
        if self.allow_local_upstream {
            return url.host_str().is_some();
        }
        if url.scheme() != "https" {
            return false;
        }
        match url.host() {
            Some(url::Host::Domain(host)) => {
                let h = host.trim_end_matches('.').to_ascii_lowercase();
                !h.is_empty()
                    && h != "localhost"
                    && !h.ends_with(".localhost")
                    && !h.ends_with(".local")
                    && h.contains('.')
            }
            _ => false,
        }
    }
}

#[derive(Debug, Deserialize)]
struct StremioSubtitlesEnvelope {
    subtitles: Option<Vec<StremioSubtitleEntry>>,
}

#[derive(Debug, Deserialize)]
struct StremioSubtitleEntry {
    id: Option<String>,
    url: String,
    lang: String,
}

fn parse_token_filename(filename: &str) -> Option<(&str, &str)> {
    let (token, ext) = filename.rsplit_once('.')?;
    if token.len() != 64 || !token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    if !matches!(ext, "srt" | "vtt" | "ass") {
        return None;
    }
    Some((token, ext))
}

fn detect_subtitle_format(url: &str) -> (&'static str, &'static str) {
    let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".vtt") || path.ends_with(".vtt.gz") {
        ("vtt", "text/vtt")
    } else if path.ends_with(".ass")
        || path.ends_with(".ssa")
        || path.ends_with(".ass.gz")
        || path.ends_with(".ssa.gz")
    {
        ("ass", "text/x-ssa")
    } else {
        ("srt", "application/x-subrip")
    }
}

/// Decompress gzip if present, transcode UTF-16LE/BE or Windows-1252/Latin-1 to
/// clean UTF-8 (stripping any BOM and normalizing CRLF to LF).
pub fn normalize_subtitle_bytes(raw: &[u8]) -> Result<Vec<u8>> {
    let decompressed: Vec<u8>;
    let payload: &[u8] = if raw.len() >= 2 && raw[0] == 0x1F && raw[1] == 0x8B {
        let mut decoder = GzDecoder::new(raw);
        let mut out = Vec::new();
        let mut limited = decoder.by_ref().take((MAX_SUBTITLE_BYTES + 1) as u64);
        limited
            .read_to_end(&mut out)
            .context("failed to decompress gzipped subtitle")?;
        if out.len() > MAX_SUBTITLE_BYTES {
            return Err(anyhow!("decompressed subtitle exceeds 2 MiB limit"));
        }
        decompressed = out;
        &decompressed
    } else {
        raw
    };

    let decoded = if payload.len() >= 2 && payload[0] == 0xFF && payload[1] == 0xFE {
        decode_utf16(&payload[2..], false)
    } else if payload.len() >= 2 && payload[0] == 0xFE && payload[1] == 0xFF {
        decode_utf16(&payload[2..], true)
    } else if let Ok(s) = std::str::from_utf8(payload) {
        s.strip_prefix('\u{FEFF}').unwrap_or(s).to_string()
    } else {
        decode_windows_1252(payload)
    };

    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
    Ok(normalized.into_bytes())
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if big_endian {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    let s = String::from_utf16_lossy(&units);
    s.strip_prefix('\u{FEFF}').unwrap_or(&s).to_string()
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    // Windows-1252 C1 printable extensions (0x80..=0x9F).
    const CP1252_80_9F: [char; 32] = [
        '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}',
        '\u{017D}', '\u{008F}', '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x80..=0x9F).contains(&b) {
            out.push(CP1252_80_9F[(b - 0x80) as usize]);
        } else {
            out.push(b as char);
        }
    }
    out
}

pub fn normalize_wanted_languages(langs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in langs {
        if let Some(code) = normalize_lang_code(raw)
            && !out.contains(&code)
        {
            out.push(code);
        }
    }
    if out.is_empty() {
        out.push("en".to_string());
    }
    out
}

/// Normalize ISO 639-1, ISO 639-2 (T & B), and OpenSubtitles custom codes to
/// canonical 2-letter BCP-47 primary tags.
pub fn normalize_lang_code(raw: &str) -> Option<String> {
    let cleaned = raw.trim().to_ascii_lowercase().replace('_', "-");
    if cleaned.is_empty() || matches!(cleaned.as_str(), "und" | "unknown" | "zxx" | "mis" | "mul" | "device_default" | "original") {
        return None;
    }
    let primary = cleaned.split('-').next().unwrap_or("");
    let mapped = match primary {
        "en" | "eng" | "english" => "en",
        "zh" | "chi" | "zho" | "zhs" | "zht" | "zhc" | "chinese" => "zh",
        "ja" | "jpn" | "japanese" => "ja",
        "es" | "spa" | "spanish" => "es",
        "fr" | "fre" | "fra" | "french" => "fr",
        "de" | "ger" | "deu" | "german" => "de",
        "pt" | "por" | "pob" | "portuguese" => "pt",
        "it" | "ita" | "italian" => "it",
        "ko" | "kor" | "korean" => "ko",
        "ru" | "rus" | "russian" => "ru",
        "ar" | "ara" | "arabic" => "ar",
        "nl" | "dut" | "nld" | "dutch" => "nl",
        "pl" | "pol" | "polish" => "pl",
        "tr" | "tur" | "turkish" => "tr",
        "vi" | "vie" | "vietnamese" => "vi",
        "th" | "tha" | "thai" => "th",
        "he" | "heb" | "iw" | "hebrew" => "he",
        "el" | "gre" | "ell" | "greek" => "el",
        "sv" | "swe" | "swedish" => "sv",
        "no" | "nor" | "nob" | "nno" | "norwegian" => "no",
        "da" | "dan" | "danish" => "da",
        "fi" | "fin" | "finnish" => "fi",
        "cs" | "cze" | "ces" | "czech" => "cs",
        "ro" | "rum" | "ron" | "romanian" => "ro",
        "hu" | "hun" | "hungarian" => "hu",
        "uk" | "ukr" | "ukrainian" => "uk",
        "id" | "ind" | "indonesian" => "id",
        "hi" | "hin" | "hindi" => "hi",
        "sk" | "slo" | "slk" | "slovak" => "sk",
        "bg" | "bul" | "bulgarian" => "bg",
        "hr" | "hrv" | "croatian" => "hr",
        "sr" | "srp" | "serbian" => "sr",
        other if other.len() == 2 && other.bytes().all(|b| b.is_ascii_alphabetic()) => other,
        _ => return None,
    };
    Some(mapped.to_string())
}

pub fn language_display_name(code: &str) -> &'static str {
    match code {
        "en" => "English",
        "zh" => "Chinese",
        "ja" => "Japanese",
        "es" => "Spanish",
        "fr" => "French",
        "de" => "German",
        "pt" => "Portuguese",
        "it" => "Italian",
        "ko" => "Korean",
        "ru" => "Russian",
        "ar" => "Arabic",
        "nl" => "Dutch",
        "pl" => "Polish",
        "tr" => "Turkish",
        "vi" => "Vietnamese",
        "th" => "Thai",
        "he" => "Hebrew",
        "el" => "Greek",
        "sv" => "Swedish",
        "no" => "Norwegian",
        "da" => "Danish",
        "fi" => "Finnish",
        "cs" => "Czech",
        "ro" => "Romanian",
        "hu" => "Hungarian",
        "uk" => "Ukrainian",
        "id" => "Indonesian",
        "hi" => "Hindi",
        "sk" => "Slovak",
        "bg" => "Bulgarian",
        "hr" => "Croatian",
        "sr" => "Serbian",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use tokio::net::TcpListener;

    #[test]
    fn normalizes_iso639_and_opensubtitles_codes() {
        assert_eq!(normalize_lang_code("eng").as_deref(), Some("en"));
        assert_eq!(normalize_lang_code("en-US").as_deref(), Some("en"));
        assert_eq!(normalize_lang_code("chi").as_deref(), Some("zh"));
        assert_eq!(normalize_lang_code("zht").as_deref(), Some("zh"));
        assert_eq!(normalize_lang_code("fre").as_deref(), Some("fr"));
        assert_eq!(normalize_lang_code("pob").as_deref(), Some("pt"));
        assert_eq!(normalize_lang_code("und"), None);
        assert_eq!(normalize_lang_code("device_default"), None);
    }

    #[test]
    fn transcodes_gzip_utf16_and_cp1252_to_clean_utf8() {
        // UTF-16LE with BOM + CRLF
        let text = "1\r\n00:00:01,000 --> 00:00:03,000\r\nIt’s fine — really.\r\n";
        let mut utf16 = vec![0xFF, 0xFE];
        for u in text.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let out = normalize_subtitle_bytes(&utf16).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "1\n00:00:01,000 --> 00:00:03,000\nIt’s fine — really.\n"
        );

        // Gzipped Windows-1252 (0x92 = right single quote, 0x97 = em dash)
        let cp1252 = b"1\r\n00:00:01,000 --> 00:00:02,000\r\nDon\x92t blink \x97 now.\r\n";
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(cp1252).unwrap();
        let gz_bytes = gz.finish().unwrap();
        let out_gz = normalize_subtitle_bytes(&gz_bytes).unwrap();
        assert_eq!(
            String::from_utf8(out_gz).unwrap(),
            "1\n00:00:01,000 --> 00:00:02,000\nDon\u{2019}t blink \u{2014} now.\n"
        );
    }

    #[tokio::test]
    async fn search_ranks_registers_and_proxies_subtitles_safely() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let base_for_route = base.clone();

        let app = Router::new()
            .route(
                "/subtitles/movie/tt0360486.json",
                get(move || {
                    let b = base_for_route.clone();
                    async move {
                        axum::Json(serde_json::json!({
                            "subtitles": [
                                {"id": "sub-zh", "lang": "chi", "url": format!("{b}/dl/zh.srt")},
                                {"id": "sub-hi", "lang": "eng", "url": format!("{b}/dl/constantine.sdh.srt")},
                                {"id": "sub-clean", "lang": "eng", "url": format!("{b}/dl/Constantine.2005.2160p.srt")}
                            ]
                        }))
                    }
                }),
            )
            .route(
                "/dl/Constantine.2005.2160p.srt",
                get(|| async { "1\r\n00:00:01,000 --> 00:00:03,000\r\nHello John.\r\n" }),
            );

        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let svc = SubtitleService::for_test(base);
        let res = svc
            .search(
                &SubtitleSearchRequest {
                    kind: MediaKind::Movie,
                    imdb_id: Some("tt0360486".into()),
                    tmdb_id: None,
                    season: None,
                    episode: None,
                    languages: vec!["en".into()],
                    filename: Some("Constantine.2005.2160p.BluRay.mkv".into()),
                },
                "tt0360486",
            )
            .await
            .unwrap();

        assert_eq!(res.subtitles.len(), 2, "only English subs match wanted=[en]");
        assert_eq!(res.subtitles[0].label, "OpenSubtitles #1");
        assert!(!res.subtitles[0].hearing_impaired);
        assert!(res.subtitles[1].hearing_impaired);

        let filename = res.subtitles[0]
            .url
            .strip_prefix("/api/v1/subtitles/file/")
            .unwrap();
        let (mime, bytes) = svc.fetch_file(filename).await.unwrap().unwrap();
        assert_eq!(mime, "application/x-subrip");
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "1\n00:00:01,000 --> 00:00:03,000\nHello John.\n"
        );

        // Unknown / forged token returns None (404), never proxies arbitrary URLs.
        assert!(
            svc.fetch_file(&format!("{}.srt", "0".repeat(64)))
                .await
                .unwrap()
                .is_none()
        );
        assert!(svc.fetch_file("../etc/passwd").await.unwrap().is_none());

        server.abort();
    }
}
