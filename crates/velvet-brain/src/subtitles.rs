use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use flate2::read::GzDecoder;
use serde::Deserialize;
use velvet_artwork::{public_artwork_client, sha256_hex};
use velvet_plugins::{AddonSubtitleSource, PluginHost, ScrapeTarget, Validation};
use velvet_proto::{ExternalSubtitle, MediaKind, SubtitleSearchRequest, SubtitleSearchResponse};

const DEFAULT_OPENSUBTITLES_BASE: &str = "https://opensubtitles-v3.strem.io";
const SEARCH_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const SEARCH_CACHE_CAPACITY: usize = 128;
const TOKEN_REGISTRY_CAPACITY: usize = 512;
const FILE_CACHE_CAPACITY: usize = 64;
const MAX_SUBTITLE_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESULTS_PER_SEARCH: usize = 8;
const MAX_FILENAME_CHARS: usize = 200;

/// Byte truth about the playing file, from `release_facts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoHint {
    /// OpenSubtitles 64-bit file hash, 16 lowercase hex characters.
    pub os_hash: Option<String>,
    pub size_bytes: Option<u64>,
    /// Frame rate in thousandths (23976, 25000, ...).
    pub fps_milli: Option<u32>,
}

impl VideoHint {
    fn hash_and_size(&self) -> Option<(&str, u64)> {
        let hash = self.os_hash.as_deref()?;
        let size = self.size_bytes.filter(|&s| s > 0)?;
        (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some((hash, size))
    }
}

#[derive(Clone)]
struct RegisteredSubtitle {
    upstream_url: String,
    mime_type: String,
}

/// A subtitle from a custom Stremio addon: only the plugin host's opaque
/// ticket, never the addon's URL (which can carry its secret config).
#[derive(Clone)]
struct AddonRegistration {
    ticket: String,
    mime_type: &'static str,
}

/// What a file token stands for.
#[derive(Clone)]
enum RegistryEntry {
    /// An OpenSubtitles URL.
    Upstream(RegisteredSubtitle),
    Addon(AddonRegistration),
}

impl From<RegisteredSubtitle> for RegistryEntry {
    fn from(value: RegisteredSubtitle) -> Self {
        Self::Upstream(value)
    }
}

#[derive(Default)]
struct TokenRegistry {
    entries: HashMap<String, RegistryEntry>,
    order: VecDeque<String>,
}

impl TokenRegistry {
    fn get(&self, key: &str) -> Option<&RegistryEntry> {
        self.entries.get(key)
    }

    fn insert(&mut self, key: String, value: impl Into<RegistryEntry>, capacity: usize) {
        let value = value.into();
        if self.entries.contains_key(&key) {
            self.order.retain(|existing| existing != &key);
        }
        self.entries.insert(key.clone(), value);
        self.order.push_back(key);
        while self.entries.len() > capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// Keep only the entries `keep` accepts (order records included).
    fn retain(&mut self, mut keep: impl FnMut(&RegistryEntry) -> bool) {
        self.entries.retain(|_, entry| keep(entry));
        let entries = &self.entries;
        self.order.retain(|key| entries.contains_key(key));
    }
}

#[derive(Debug, Clone)]
pub struct CompanionCandidate {
    pub file_key: String,
    pub provider_forced: bool,
    pub label_forced: bool,
    pub hash_match: bool,
}

#[derive(Clone)]
struct CachedSearch {
    fetched_at: Instant,
    subtitles: Vec<ExternalSubtitle>,
    registrations: Vec<(String, RegisteredSubtitle)>,
    companions: Vec<(String, Vec<CompanionCandidate>)>,
}

#[derive(Clone)]
struct CachedFile {
    mime_type: String,
    bytes: Vec<u8>,
    /// Set for addon subtitles: the cached bytes are only served while the
    /// ticket still resolves (its addon unchanged).
    addon_ticket: Option<String>,
    /// The credential generation the bytes were last checked for secrets
    /// under (addon subtitles only).
    checked_generation: u64,
    /// Identifies this entry (a replacement gets a new one), so a re-check
    /// only ever re-stamps the bytes it checked.
    serial: u64,
}

/// External subtitle search + UTF-8 normalizing proxy for the Velvet Brain.
///
/// The TV client never calls third-party subtitle hosts directly (respecting
/// Android's `PlaybackHttp` SSRF guard). Instead, Brain queries OpenSubtitles v3
/// and the custom Stremio addons that offer subtitles, registers each result
/// under an opaque SHA-256 token (an OpenSubtitles URL, or an addon's plugin
/// host ticket: addon URLs never leave the plugin host), and serves clean
/// UTF-8 `.srt`/`.vtt`/`.ass` files from `/api/v1/subtitles/file/{token}.{ext}`.
pub struct SubtitleService {
    http: reqwest::Client,
    opensubtitles_base: String,
    allow_local_upstream: bool,
    search_cache: Mutex<HashMap<String, CachedSearch>>,
    tokens: Mutex<TokenRegistry>,
    companion_pool: Mutex<HashMap<String, Vec<CompanionCandidate>>>,
    file_cache: Mutex<HashMap<String, CachedFile>>,
    file_serial: AtomicU64,
    /// Fetches addon subtitles by ticket; set by the first addon search.
    addons: OnceLock<AddonSubtitleSource>,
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
            tokens: Mutex::new(TokenRegistry::default()),
            companion_pool: Mutex::new(HashMap::new()),
            file_cache: Mutex::new(HashMap::new()),
            file_serial: AtomicU64::new(0),
            addons: OnceLock::new(),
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
            tokens: Mutex::new(TokenRegistry::default()),
            companion_pool: Mutex::new(HashMap::new()),
            file_cache: Mutex::new(HashMap::new()),
            file_serial: AtomicU64::new(0),
            addons: OnceLock::new(),
        }
    }

    /// Put a served file straight into the cache (route tests).
    #[cfg(test)]
    pub(crate) fn seed_file_for_test(&self, key: &str, mime: &str, bytes: Vec<u8>) {
        self.file_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                key.to_string(),
                CachedFile {
                    mime_type: mime.to_string(),
                    bytes,
                    addon_ticket: None,
                    checked_generation: 0,
                    serial: 0,
                },
            );
    }

    /// Search external subtitles for an IMDb title (and optional episode).
    pub async fn search(
        &self,
        request: &SubtitleSearchRequest,
        imdb_id: &str,
    ) -> Result<SubtitleSearchResponse> {
        self.search_with_hint(request, imdb_id, &VideoHint::default())
            .await
    }

    /// Search with byte truth about the playing file: a known OpenSubtitles
    /// hash scopes the query (`videoHash`/`videoSize`), hash matches (`m == "h"`)
    /// rank first, and subtitles timed for another frame rate rank lower.
    pub async fn search_with_hint(
        &self,
        request: &SubtitleSearchRequest,
        imdb_id: &str,
        hint: &VideoHint,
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

        let local = request
            .info_hash
            .as_deref()
            .is_some_and(crate::local::is_local_identity);
        let normalized_filename = request
            .filename
            .as_deref()
            .filter(|_| !local)
            .and_then(normalize_release_filename);
        let empty_hint = VideoHint::default();
        let hint = if local { &empty_hint } else { hint };
        let hashed = hint.hash_and_size();
        let mut cache_key = build_cache_key(
            stremio_type,
            &resource_id,
            &wanted,
            normalized_filename.as_deref(),
        );
        if let Some((hash, size)) = hashed {
            cache_key.push_str(&format!(":h={hash}:{size}"));
        }
        // The frame rate reorders results, so it scopes the cache too.
        if let Some(fps) = hint.fps_milli {
            cache_key.push_str(&format!(":fps={fps}"));
        }
        if let Some(hit) = self.cached_search(&cache_key) {
            return Ok(SubtitleSearchResponse {
                elapsed_ms: started.elapsed().as_millis() as u64,
                subtitles: hit,
            });
        }

        let filename = normalized_filename.as_deref();
        let hash_url = hashed.map(|(hash, size)| {
            build_hashed_search_url(
                &self.opensubtitles_base,
                stremio_type,
                &resource_id,
                hash,
                size,
                filename,
            )
        });
        let filename_url = filename.map(|name| {
            build_search_url(
                &self.opensubtitles_base,
                stremio_type,
                &resource_id,
                Some(name),
            )
        });
        let fetch = |url| self.fetch_search(url, &resource_id);
        // Rank in priority order, not arrival order. An unused hedge must never
        // register tokens, a slow filename hedge must never delay a usable hash
        // hit, and a tier with only filtered entries is still a miss.
        let rank = |raw| self.rank_and_register(raw, &wanted, filename, hint);
        let try_rank = |scope: &str, result: Result<Vec<StremioSubtitleEntry>>| match result
            .map(rank)
        {
            Ok(hit) => (!hit.0.is_empty()).then_some(hit),
            Err(err) => {
                tracing::debug!(%resource_id, scope, error = %err, "scoped subtitle query failed");
                None
            }
        };
        let scoped_hit = match (hash_url.as_deref(), filename_url.as_deref()) {
            (Some(hash), Some(name)) => {
                let mut hash_fut = std::pin::pin!(fetch(hash));
                let mut name_fut = std::pin::pin!(fetch(name));
                tokio::select! {
                    biased;
                    hash_res = &mut hash_fut => {
                        if let Some(hit) = try_rank("hash", hash_res) {
                            // Drop the in-flight filename hedge immediately on a usable hash hit.
                            Some(hit)
                        } else {
                            try_rank("filename", name_fut.await)
                        }
                    }
                    name_res = &mut name_fut => {
                        // Hold filename raw entries until the higher-priority hash query finishes.
                        if let Some(hit) = try_rank("hash", hash_fut.await) {
                            Some(hit)
                        } else {
                            try_rank("filename", name_res)
                        }
                    }
                }
            }
            (Some(hash), None) => try_rank("hash", fetch(hash).await),
            (None, Some(name)) => try_rank("filename", fetch(name).await),
            (None, None) => None,
        };
        let (ranked, registrations, companions) = if let Some(hit) = scoped_hit {
            hit
        } else {
            let bare_url =
                build_search_url(&self.opensubtitles_base, stremio_type, &resource_id, None);
            rank(self.fetch_search(&bare_url, &resource_id).await?)
        };

        {
            let mut cache = self.search_cache.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= SEARCH_CACHE_CAPACITY {
                cache.clear();
            }
            cache.insert(
                cache_key,
                CachedSearch {
                    fetched_at: Instant::now(),
                    subtitles: ranked.clone(),
                    registrations,
                    companions,
                },
            );
        }

        Ok(SubtitleSearchResponse {
            elapsed_ms: started.elapsed().as_millis() as u64,
            subtitles: ranked,
        })
    }

    async fn fetch_search(
        &self,
        url: &str,
        resource_id: &str,
    ) -> Result<Vec<StremioSubtitleEntry>> {
        let mut resp = self
            .http
            .get(url)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .with_context(|| format!("subtitle search request failed for {resource_id}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("subtitle provider returned HTTP {}", resp.status()));
        }
        if resp
            .content_length()
            .is_some_and(|n| n > MAX_SUBTITLE_BYTES as u64)
        {
            return Err(anyhow!("subtitle search payload too large"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .context("failed to read subtitle search response")?
        {
            if body.len().saturating_add(chunk.len()) > MAX_SUBTITLE_BYTES {
                return Err(anyhow!("subtitle search payload too large"));
            }
            body.extend_from_slice(&chunk);
        }

        let parsed: StremioSubtitlesEnvelope =
            serde_json::from_slice(&body).context("invalid subtitle search JSON")?;
        Ok(parsed.subtitles.unwrap_or_default())
    }

    /// Fetch, normalize to UTF-8, and serve a previously registered subtitle file.
    ///
    /// `Ok(None)` (a 404) for an unknown token or an addon subtitle whose
    /// ticket no longer resolves (expired, or its addon changed or was
    /// removed); `Err` (a 502) when the upstream fetch itself failed.
    pub async fn fetch_file(&self, filename: &str) -> Result<Option<(String, Vec<u8>)>> {
        let Some((token, ext)) = parse_token_filename(filename) else {
            return Ok(None);
        };
        let key = format!("{token}.{ext}");

        let cached = self
            .file_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if let Some(cached) = cached {
            match &cached.addon_ticket {
                Some(ticket) if !self.addon_ticket_live(ticket) => {
                    self.file_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key);
                    return Ok(None);
                }
                Some(_) => return self.serve_cached_addon_file(&key, cached),
                None => return Ok(Some((cached.mime_type, cached.bytes))),
            }
        }

        let Some(entry) = self
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        else {
            return Ok(None);
        };
        let registered = match entry {
            RegistryEntry::Upstream(registered) => registered,
            RegistryEntry::Addon(addon) => return self.fetch_addon_file(key, addon).await,
        };

        let resp = self
            .http
            .get(&registered.upstream_url)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .context("upstream subtitle download failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("upstream subtitle returned HTTP {}", resp.status()));
        }

        let mut raw = Vec::new();
        let mut resp = resp;
        while let Some(chunk) = resp
            .chunk()
            .await
            .context("failed reading subtitle bytes")?
        {
            if raw.len().saturating_add(chunk.len()) > MAX_SUBTITLE_BYTES {
                return Err(anyhow!("subtitle file exceeds 2 MiB limit"));
            }
            raw.extend_from_slice(&chunk);
        }

        let normalized = normalize_subtitle_bytes_for_format(&raw, &registered.mime_type)?;
        {
            let mut cache = self.file_cache.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= FILE_CACHE_CAPACITY {
                cache.clear();
            }
            cache.insert(
                key,
                CachedFile {
                    mime_type: registered.mime_type.clone(),
                    bytes: normalized.clone(),
                    addon_ticket: None,
                    checked_generation: 0,
                    serial: self.file_serial.fetch_add(1, AtomicOrdering::Relaxed),
                },
            );
        }

        Ok(Some((registered.mime_type, normalized)))
    }

    fn addon_ticket_live(&self, ticket: &str) -> bool {
        self.addons
            .get()
            .is_some_and(|source| source.is_live(ticket))
    }

    /// Serve an addon subtitle through the plugin host (2 MiB cap, the
    /// addon's network rules) and the same UTF-8 normalizer.
    async fn fetch_addon_file(
        &self,
        key: String,
        addon: AddonRegistration,
    ) -> Result<Option<(String, Vec<u8>)>> {
        let Some(source) = self.addons.get() else {
            return Ok(None);
        };
        let fetched = match source.fetch(&addon.ticket).await {
            Ok(Some(fetched)) => fetched,
            Ok(None) => return Ok(None),
            // Fixed text: never the addon URL or an upstream body.
            Err(err) => return Err(anyhow!("addon subtitle download failed: {err}")),
        };
        // Checked on the decoded bytes (a gzip or UTF-16 body hides nothing).
        let normalized = normalize_subtitle_bytes_for_format(&fetched.bytes, addon.mime_type)?;
        self.publish_addon_file(
            source,
            &key,
            &addon.ticket,
            addon.mime_type,
            Some(&fetched),
            normalized,
            None,
        )
    }

    /// A cached addon subtitle (its ticket still live). Bytes checked under
    /// the current credentials are served as they are; otherwise they are
    /// checked again first, and a file that reveals a secret configured since
    /// is dropped, never served.
    fn serve_cached_addon_file(
        &self,
        key: &str,
        cached: CachedFile,
    ) -> Result<Option<(String, Vec<u8>)>> {
        let Some(source) = self.addons.get() else {
            return Ok(None);
        };
        if cached.checked_generation == source.generation() {
            return Ok(Some((cached.mime_type, cached.bytes)));
        }
        let ticket = cached.addon_ticket.clone().unwrap_or_default();
        self.publish_addon_file(
            source,
            key,
            &ticket,
            &cached.mime_type,
            None,
            cached.bytes,
            Some(cached.serial),
        )
    }

    /// Validate `bytes` (exactly what is served) against one credential
    /// snapshot (plus, for a fresh download, the secrets in force when it was
    /// requested), publish them to the cache stamped with that snapshot's
    /// generation, and serve them only when no rotation happened meanwhile;
    /// otherwise validate again. A re-check of a cached entry (`serial`)
    /// re-stamps that very entry only, never a replacement. Credentials that
    /// keep changing get a refusal, never unchecked bytes.
    #[allow(clippy::too_many_arguments)]
    fn publish_addon_file(
        &self,
        source: &AddonSubtitleSource,
        key: &str,
        ticket: &str,
        mime_type: &str,
        fetched: Option<&velvet_plugins::FetchedSubtitle>,
        bytes: Vec<u8>,
        serial: Option<u64>,
    ) -> Result<Option<(String, Vec<u8>)>> {
        // Once this call has published its own entry, later rounds update or
        // evict exactly that entry.
        let mut serial = serial;
        for _ in 0..3 {
            let generation = match source.validate(fetched, &bytes, ticket) {
                Validation::RevealsSecret => {
                    self.drop_cached(key, serial);
                    tracing::warn!(
                        "addon subtitle refused: its content echoes a configured secret"
                    );
                    return Err(anyhow!(
                        "addon subtitle refused: content echoes a configured secret"
                    ));
                }
                Validation::Gone => {
                    self.drop_cached(key, serial);
                    return Ok(None);
                }
                Validation::Clean { generation } => generation,
            };
            {
                let mut cache = self.file_cache.lock().unwrap_or_else(|e| e.into_inner());
                match serial {
                    // Re-stamp the entry that was checked, if it is still there.
                    Some(serial) => {
                        if let Some(entry) = cache.get_mut(key).filter(|e| e.serial == serial) {
                            entry.checked_generation = generation;
                        }
                    }
                    None => {
                        if cache.len() >= FILE_CACHE_CAPACITY {
                            cache.clear();
                        }
                        let id = self.file_serial.fetch_add(1, AtomicOrdering::Relaxed);
                        cache.insert(
                            key.to_string(),
                            CachedFile {
                                mime_type: mime_type.to_string(),
                                bytes: bytes.clone(),
                                addon_ticket: Some(ticket.to_string()),
                                checked_generation: generation,
                                serial: id,
                            },
                        );
                        serial = Some(id);
                    }
                }
            }
            if source.generation() == generation {
                return Ok(Some((mime_type.to_string(), bytes)));
            }
        }
        self.drop_cached(key, serial);
        Err(anyhow!(
            "addon subtitle refused: credentials changed while it was checked"
        ))
    }

    /// Drop the cached entry for `key` that was checked (`serial`); a fresh
    /// download (`None`) never evicts what another fetch published.
    fn drop_cached(&self, key: &str, serial: Option<u64>) {
        let Some(serial) = serial else { return };
        let mut cache = self.file_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.get(key).is_some_and(|e| e.serial == serial) {
            cache.remove(key);
        }
    }

    /// Search the custom Stremio addons that offer subtitles for `target`
    /// (fails soft: an addon problem only drops that addon's results).
    /// Results rank by the viewer's language order, then addon order, then
    /// non-SDH before SDH, capped like an OpenSubtitles search; each gets a
    /// file token that holds the plugin host's ticket, never a URL.
    pub async fn search_addons(
        &self,
        plugins: &PluginHost,
        target: &ScrapeTarget,
        languages: &[String],
    ) -> Vec<ExternalSubtitle> {
        let wanted = normalize_wanted_languages(languages);
        let mut found = plugins.addon_subtitles(target, &wanted).await;
        if found.is_empty() {
            return Vec::new();
        }
        self.addons.get_or_init(|| plugins.addon_subtitle_source());
        let names: HashMap<String, String> = plugins
            .custom_addons()
            .into_iter()
            .map(|a| (a.id, a.name))
            .collect();
        let rank = |lang: &str| wanted.iter().position(|w| w == lang).unwrap_or(usize::MAX);
        found.sort_by_key(|s| (rank(&s.lang), s.hearing_impaired, s.forced));
        found.truncate(MAX_RESULTS_PER_SEARCH);

        let mut per_label: HashMap<(String, String), usize> = HashMap::new();
        let mut registry = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(found.len());
        for sub in found {
            let token =
                sha256_hex(format!("addon\u{0}{}\u{0}{}", sub.addon_id, sub.ticket).as_bytes());
            let mime_type = mime_for_format(sub.format);
            let file_key = format!("{token}.{}", sub.format);
            registry.insert(
                file_key.clone(),
                RegistryEntry::Addon(AddonRegistration {
                    ticket: sub.ticket.clone(),
                    mime_type,
                }),
                TOKEN_REGISTRY_CAPACITY,
            );
            let name = names
                .get(&sub.addon_id)
                .cloned()
                .unwrap_or_else(|| sub.addon_id.clone());
            let count = per_label
                .entry((sub.addon_id.clone(), sub.lang.clone()))
                .or_insert(0);
            *count += 1;
            let mut label = format!("{name} #{count}");
            if sub.forced {
                label.push_str(" · Forced");
            } else if sub.hearing_impaired {
                label.push_str(" · SDH");
            }
            out.push(ExternalSubtitle {
                id: format!("addon-{}", &token[..12]),
                provider: name,
                language_name: language_display_name(&sub.lang).to_string(),
                language: sub.lang,
                label,
                format: sub.format.to_string(),
                mime_type: mime_type.to_string(),
                url: format!("/api/v1/subtitles/file/{file_key}"),
                hearing_impaired: sub.hearing_impaired,
                forced: sub.forced,
                hash_match: false,
                sync_id: None,
            });
        }
        out
    }

    /// Drop addon subtitle tokens and cached files whose tickets no longer
    /// resolve (call after the configured addons change).
    pub fn forget_dead_addon_subtitles(&self) {
        let Some(source) = self.addons.get() else {
            return;
        };
        self.tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|entry| match entry {
                RegistryEntry::Addon(addon) => source.is_live(&addon.ticket),
                RegistryEntry::Upstream(_) => true,
            });
        self.file_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, file| {
                file.addon_ticket
                    .as_deref()
                    .is_none_or(|ticket| source.is_live(ticket))
            });
    }

    fn cached_search(&self, key: &str) -> Option<Vec<ExternalSubtitle>> {
        let hit = {
            let cache = self.search_cache.lock().unwrap_or_else(|e| e.into_inner());
            let entry = cache.get(key)?;
            if entry.fetched_at.elapsed() >= SEARCH_CACHE_TTL {
                return None;
            }
            (
                entry.subtitles.clone(),
                entry.registrations.clone(),
                entry.companions.clone(),
            )
        };
        // Refresh cached token registrations so a cached search never hands back URLs evicted
        // from the bounded FIFO token registry.
        {
            let mut registry = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
            for (file_key, reg) in hit.1 {
                registry.insert(file_key, reg, TOKEN_REGISTRY_CAPACITY);
            }
        }
        {
            let mut pool = self
                .companion_pool
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if pool.len() > 256 {
                pool.clear();
            }
            for (file_key, cands) in hit.2 {
                pool.insert(file_key, cands);
            }
        }
        Some(hit.0)
    }

    #[allow(clippy::type_complexity)]
    fn rank_and_register(
        &self,
        raw: Vec<StremioSubtitleEntry>,
        wanted: &[String],
        filename: Option<&str>,
        hint: &VideoHint,
    ) -> (
        Vec<ExternalSubtitle>,
        Vec<(String, RegisteredSubtitle)>,
        Vec<(String, Vec<CompanionCandidate>)>,
    ) {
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
            hash_match: bool,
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
            let meta_lower = entry.metadata_text().to_ascii_lowercase();
            let hearing_impaired = is_hearing_impaired_meta(&meta_lower);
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
            // OpenSubtitles marks hash matches `m: "h"`: timed to this exact file.
            let hash_match = entry.m.as_deref() == Some("h") && hint.hash_and_size().is_some();
            if hash_match {
                score += HASH_MATCH_BONUS;
            }
            if let (Some(video), Some(sub)) = (hint.fps_milli, entry.fps_milli()) {
                score += fps_adjustment(video, sub);
            }
            if !file_tokens.is_empty() {
                let mut matched_tokens: HashSet<&str> = HashSet::new();
                for token in meta_lower
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|t| t.len() >= 2 && !is_generic_subtitle_token(t))
                {
                    if file_tokens.contains(token) {
                        matched_tokens.insert(token);
                    }
                }
                score += (matched_tokens.len().min(8) as i32) * 15;
                if let Some(group) = entry.release_group.as_deref() {
                    let group_lower = group.to_ascii_lowercase();
                    if group_lower
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|t| t.len() >= 2 && file_tokens.contains(t))
                    {
                        score += 45;
                    }
                }
                if matched_tokens.iter().any(|t| is_release_source_token(t)) {
                    score += 25;
                }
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
                hash_match,
                score,
            });
        }

        scored.sort_by_key(|a| std::cmp::Reverse(a.score));

        // Capture a pre-truncation per-language companion pool (up to 6 SRT/VTT candidates per
        // language, labeled-forced first, then by score) so mis-flagged Forced tracks survive
        // the 8-item global truncation at MAX_RESULTS_PER_SEARCH.
        let mut per_lang_pool: HashMap<String, Vec<(CompanionCandidate, RegisteredSubtitle)>> =
            HashMap::new();
        {
            let mut by_lang: HashMap<&str, Vec<&Scored>> = HashMap::new();
            for item in &scored {
                if matches!(item.format, "srt" | "vtt") {
                    by_lang.entry(item.lang.as_str()).or_default().push(item);
                }
            }
            for (lang, mut list) in by_lang {
                list.sort_by_key(|a| (std::cmp::Reverse(a.forced), std::cmp::Reverse(a.score)));
                let entries = list
                    .into_iter()
                    .take(6)
                    .map(|item| {
                        let upstream = item.entry.url.trim();
                        let token = sha256_hex(upstream.as_bytes());
                        let file_key = format!("{token}.{}", item.format);
                        let cand = CompanionCandidate {
                            file_key,
                            provider_forced: item.forced,
                            label_forced: item.forced,
                            hash_match: item.hash_match,
                        };
                        let reg = RegisteredSubtitle {
                            upstream_url: upstream.to_string(),
                            mime_type: item.mime_type.to_string(),
                        };
                        (cand, reg)
                    })
                    .collect();
                per_lang_pool.insert(lang.to_string(), entries);
            }
        }

        scored.truncate(MAX_RESULTS_PER_SEARCH);

        let mut per_lang_counts: HashMap<String, usize> = HashMap::new();
        let mut registry = self.tokens.lock().unwrap_or_else(|e| e.into_inner());

        let mut out = Vec::with_capacity(scored.len());
        let mut registrations = Vec::with_capacity(scored.len() + 12);
        let mut registered_keys = HashSet::new();
        let mut companions: Vec<(String, Vec<CompanionCandidate>)> = Vec::new();
        for item in scored {
            let count = per_lang_counts.entry(item.lang.clone()).or_insert(0);
            *count += 1;
            let num = *count;

            let token = sha256_hex(item.entry.url.trim().as_bytes());
            let file_key = format!("{token}.{}", item.format);
            let reg = RegisteredSubtitle {
                upstream_url: item.entry.url.trim().to_string(),
                mime_type: item.mime_type.to_string(),
            };
            if registered_keys.insert(file_key.clone()) {
                registry.insert(file_key.clone(), reg.clone(), TOKEN_REGISTRY_CAPACITY);
                registrations.push((file_key.clone(), reg));
            }

            if !item.forced
                && matches!(item.format, "srt" | "vtt")
                && let Some(lang_pool) = per_lang_pool.get(&item.lang)
            {
                let mut sibs = Vec::new();
                for (cand, cand_reg) in lang_pool {
                    if cand.file_key == file_key {
                        continue;
                    }
                    if registered_keys.insert(cand.file_key.clone()) {
                        registry.insert(
                            cand.file_key.clone(),
                            cand_reg.clone(),
                            TOKEN_REGISTRY_CAPACITY,
                        );
                        registrations.push((cand.file_key.clone(), cand_reg.clone()));
                    }
                    sibs.push(cand.clone());
                }
                if !sibs.is_empty() {
                    companions.push((file_key.clone(), sibs));
                }
            }

            let mut label = format!("OpenSubtitles #{num}");
            if let Some(tag) = item.entry.display_release_tag() {
                label.push_str(" · ");
                label.push_str(&tag);
            }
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
                hash_match: item.hash_match,
                sync_id: None,
            });
        }
        drop(registry);
        {
            let mut pool = self
                .companion_pool
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if pool.len() > 256 {
                pool.clear();
            }
            for (k, v) in &companions {
                pool.insert(k.clone(), v.clone());
            }
        }
        (out, registrations, companions)
    }

    /// Resolves and merges a verified Forced companion onto `full_bytes` in the published time base,
    /// returning merged bytes in the same format (SRT or WebVTT) so callers never hit MIME mismatches.
    pub async fn merge_with_forced_companion(
        &self,
        full_file_key: &str,
        full_mime: &str,
        full_bytes: &[u8],
        extra_candidates: &[CompanionCandidate],
        full_hash_match: bool,
    ) -> Option<(String, Vec<u8>)> {
        let full_vtt = crate::watch::hls::to_webvtt(full_bytes, full_mime)?;
        let full_cues = crate::subtitle_merge::parse_webvtt(&full_vtt);
        if full_cues.is_empty() {
            return None;
        }

        let mut candidates: Vec<CompanionCandidate> = {
            let pool = self
                .companion_pool
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            pool.get(full_file_key).cloned().unwrap_or_default()
        };
        candidates.extend_from_slice(extra_candidates);

        let mut seen = HashSet::new();
        seen.insert(full_file_key.to_string());
        candidates.retain(|c| seen.insert(c.file_key.clone()));
        candidates.sort_by_key(|c| {
            (
                std::cmp::Reverse(c.provider_forced || c.label_forced),
                std::cmp::Reverse(c.hash_match),
            )
        });
        candidates.truncate(6);
        if candidates.is_empty() {
            return None;
        }

        let best = tokio::time::timeout(Duration::from_millis(2500), async {
            let mut best_match: Option<(i64, Vec<crate::subtitle_merge::TimedCue>, i64)> = None;
            for cand in candidates {
                let Ok(Some((cmime, cbytes))) = self.fetch_file(&cand.file_key).await else {
                    continue;
                };
                let Some(cvtt) = crate::watch::hls::to_webvtt(&cbytes, &cmime) else {
                    continue;
                };
                let ccues = crate::subtitle_merge::parse_webvtt(&cvtt);
                if ccues.is_empty() {
                    continue;
                }
                let eval = crate::subtitle_merge::classify_forced_companion(
                    &full_cues,
                    &ccues,
                    cand.provider_forced,
                    cand.label_forced,
                    cand.hash_match && full_hash_match,
                );
                if !eval.accepted {
                    continue;
                }
                let score = (eval.placeholder_hits as i64) * 3
                    + (eval.novel_count as i64)
                    + if cand.provider_forced || cand.label_forced {
                        50
                    } else {
                        0
                    };
                if best_match.as_ref().is_none_or(|(bs, _, _)| score > *bs) {
                    best_match = Some((score, ccues, eval.best_offset_ms));
                }
            }
            best_match
        })
        .await
        .ok()
        .flatten()?;

        let (_, forced_cues, offset_ms) = best;
        let merged =
            crate::subtitle_merge::merge_full_and_forced(&full_cues, &forced_cues, offset_ms);
        if full_mime.contains("subrip") || full_file_key.ends_with(".srt") {
            let srt = crate::subtitle_merge::format_srt(&merged, 0);
            Some(("application/x-subrip".to_string(), srt.into_bytes()))
        } else {
            let vtt = crate::subtitle_merge::format_webvtt(&merged, 0);
            Some(("text/vtt".to_string(), vtt.into_bytes()))
        }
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
                !h.is_empty() && !velvet_proto::net::is_local_hostname(&h)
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
    /// `h` for a file-hash match, `i` for an IMDb-only match.
    #[serde(default)]
    m: Option<String>,
    /// Frame rate the subtitle was timed for, in thousandths (0 = unknown).
    #[serde(default, rename = "fpsMilli")]
    fps_milli: Option<serde_json::Value>,
    /// Original uploaded subtitle filename (e.g. `Wildwood.2026.2160p.IT.WEB-DL...-BYNDR.en.srt`).
    #[serde(default, rename = "subtitleFileName")]
    subtitle_file_name: Option<String>,
    /// Matched release name reported by OpenSubtitles v3.
    #[serde(default, rename = "movieReleaseName")]
    movie_release_name: Option<String>,
    /// Release group tag (e.g. `BYNDR`, `cinepth`).
    #[serde(default, rename = "releaseGroup")]
    release_group: Option<String>,
    /// Extra release flags (e.g. `SDH`, `Forced`, `Dolby Vision, HDR10`).
    #[serde(default, rename = "releaseOther")]
    release_other: Option<String>,
}

impl StremioSubtitleEntry {
    fn fps_milli(&self) -> Option<u32> {
        let raw = match self.fps_milli.as_ref()? {
            serde_json::Value::Number(n) => n.as_u64()?,
            serde_json::Value::String(s) => s.trim().parse::<u64>().ok()?,
            _ => return None,
        };
        u32::try_from(raw).ok().filter(|&v| v > 0)
    }

    fn metadata_text(&self) -> String {
        let mut out = String::new();
        for part in [
            self.id.as_deref(),
            Some(self.url.as_str()),
            self.subtitle_file_name.as_deref(),
            self.movie_release_name.as_deref(),
            self.release_group.as_deref(),
            self.release_other.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !part.trim().is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(part);
            }
        }
        out
    }

    /// Short, clean release group or source hint for picker disambiguation.
    fn display_release_tag(&self) -> Option<String> {
        if let Some(group) = self.release_group.as_deref() {
            let cleaned = group
                .trim()
                .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | '-' | ' '));
            if !cleaned.is_empty() && cleaned.len() <= 24 {
                return Some(cleaned.to_string());
            }
        }
        let name = self
            .subtitle_file_name
            .as_deref()
            .or(self.movie_release_name.as_deref())?;
        for tok in name.split(|c: char| !c.is_alphanumeric()) {
            let lower = tok.to_ascii_lowercase();
            if is_release_source_token(&lower) {
                return Some(tok.to_ascii_uppercase());
            }
        }
        None
    }
}

fn is_hearing_impaired_meta(meta_lower: &str) -> bool {
    if meta_lower.contains("sdh")
        || meta_lower.contains("hearing")
        || meta_lower.contains(".hi.")
        || meta_lower.contains("_hi_")
        || meta_lower.contains("-hi.")
        || meta_lower.contains("_hi.")
        || meta_lower.contains("(hi)")
    {
        return true;
    }
    meta_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| tok == "cc")
}

fn is_generic_subtitle_token(tok: &str) -> bool {
    matches!(
        tok,
        "srt"
            | "vtt"
            | "ass"
            | "ssa"
            | "sub"
            | "mkv"
            | "mp4"
            | "en"
            | "eng"
            | "english"
            | "http"
            | "https"
            | "com"
            | "io"
            | "strem"
            | "subs"
            | "download"
            | "file"
            | "src"
            | "api"
            | "utf8"
            | "subencoding"
    )
}

fn is_release_source_token(tok: &str) -> bool {
    matches!(
        tok,
        "amzn"
            | "it"
            | "itunes"
            | "atvp"
            | "nf"
            | "dsnp"
            | "hmax"
            | "max"
            | "pcok"
            | "pmtp"
            | "bluray"
            | "bdrip"
            | "remux"
            | "webrip"
            | "webdl"
            | "hdtv"
            | "ma"
    )
}

/// Below one language-preference step (200), so a hash match never outranks
/// a subtitle in a language the viewer prefers more.
const HASH_MATCH_BONUS: i32 = 180;

/// A subtitle timed for another frame rate drifts:
/// - Within 0.02% (`23.976` vs `23.98`) counts as the exact same rate (`+40`).
/// - Around 0.1% (`23.976` vs `24.000`, ~7.8 s drift over 2 h) gets a clear penalty (`-40`)
///   so exact-FPS subtitles outrank it.
/// - Larger mismatches (e.g. `25 fps` PAL speed-up, 4% drift) get `-150`.
fn fps_adjustment(video_milli: u32, sub_milli: u32) -> i32 {
    let (video, sub) = (i64::from(video_milli), i64::from(sub_milli));
    let diff = (video - sub).abs();
    if diff * 5_000 <= video {
        40
    } else if diff * 500 <= video {
        -40
    } else {
        -150
    }
}

/// `/subtitles/{type}/{id}/videoHash=..&videoSize=..[&filename=..].json`
fn build_hashed_search_url(
    base: &str,
    stremio_type: &str,
    resource_id: &str,
    hash: &str,
    size: u64,
    normalized_filename: Option<&str>,
) -> String {
    let mut extra = format!("videoHash={hash}&videoSize={size}");
    if let Some(name) = normalized_filename {
        extra.push_str("&filename=");
        extra.push_str(&percent_encode_path_value(name));
    }
    format!("{base}/subtitles/{stremio_type}/{resource_id}/{extra}.json")
}

/// Sanitize a release filename before placing it in a Stremio OpenSubtitles v3
/// extra-args segment (`/filename=<encoded>.json`) or cache key:
/// - strip control characters
/// - strip any Unix/Windows directory prefixes (keep only the final component)
/// - strip URL query/fragment/extra-arg metacharacters (`?`, `#`, `&`, `=`)
/// - trim whitespace and cap length; empty or dot-segments become `None`.
pub fn normalize_release_filename(raw: &str) -> Option<String> {
    let no_ctrl: String = raw.chars().filter(|c| !c.is_control()).collect();
    let basename = no_ctrl.trim().rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = basename
        .chars()
        .filter(|c| !matches!(c, '?' | '#' | '&' | '=' | '/' | '\\'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || matches!(trimmed, "." | "..") {
        return None;
    }
    let capped: String = trimmed.chars().take(MAX_FILENAME_CHARS).collect();
    let capped = capped.trim().to_string();
    if capped.is_empty() || matches!(capped.as_str(), "." | "..") {
        None
    } else {
        Some(capped)
    }
}

fn percent_encode_path_value(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

fn build_search_url(
    base: &str,
    stremio_type: &str,
    resource_id: &str,
    normalized_filename: Option<&str>,
) -> String {
    match normalized_filename {
        Some(name) => format!(
            "{base}/subtitles/{stremio_type}/{resource_id}/filename={}.json",
            percent_encode_path_value(name),
        ),
        None => format!("{base}/subtitles/{stremio_type}/{resource_id}.json"),
    }
}

fn build_cache_key(
    stremio_type: &str,
    resource_id: &str,
    wanted: &[String],
    normalized_filename: Option<&str>,
) -> String {
    match normalized_filename {
        Some(name) => format!("{stremio_type}:{resource_id}:{}:{name}", wanted.join(",")),
        None => format!("{stremio_type}:{resource_id}:{}", wanted.join(",")),
    }
}

fn parse_token_filename(filename: &str) -> Option<(&str, &str)> {
    let (token, ext) = filename.rsplit_once('.')?;
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    if !matches!(ext, "srt" | "vtt" | "ass") {
        return None;
    }
    Some((token, ext))
}

/// MIME type for a subtitle format (`srt`, `vtt`, `ass`).
pub(crate) fn mime_for_format(format: &str) -> &'static str {
    match format {
        "vtt" => "text/vtt",
        "ass" | "ssa" => "text/x-ssa",
        _ => "application/x-subrip",
    }
}

pub(crate) fn merge_local_sidecars(
    full_mime: &str,
    full: &[u8],
    forced_mime: &str,
    forced: &[u8],
) -> Option<(String, Vec<u8>)> {
    use crate::subtitle_merge::{format_srt, format_webvtt, merge_full_and_forced, parse_webvtt};
    use crate::watch::hls::to_webvtt;

    let full = parse_webvtt(&to_webvtt(full, full_mime)?);
    let forced = parse_webvtt(&to_webvtt(forced, forced_mime)?);
    if full.is_empty() || forced.is_empty() {
        return None;
    }
    let merged = merge_full_and_forced(&full, &forced, 0);
    match full_mime {
        "application/x-subrip" => Some((full_mime.into(), format_srt(&merged, 0).into_bytes())),
        "text/vtt" => Some((full_mime.into(), format_webvtt(&merged, 0).into_bytes())),
        // Keep the original styled ASS/SSA track. Watch Here can request
        // a WebVTT rendition and apply the same overlay there.
        _ => None,
    }
}

/// Combine an OpenSubtitles search and an addon search that ran
/// independently: OpenSubtitles results first in each wanted language, then
/// addon results, languages in the viewer's order (both lists are already
/// ranked). A failed OpenSubtitles search never drops addon results; it is
/// only an error when there is nothing else to show.
pub fn combine_results(
    opensubtitles: Result<Vec<ExternalSubtitle>>,
    addons: Vec<ExternalSubtitle>,
    languages: &[String],
) -> Result<Vec<ExternalSubtitle>> {
    let opensubtitles = match opensubtitles {
        Ok(found) => found,
        Err(err) if addons.is_empty() => return Err(err),
        Err(err) => {
            tracing::warn!(error = %err, "OpenSubtitles search failed; serving addon subtitles only");
            Vec::new()
        }
    };
    let wanted = normalize_wanted_languages(languages);
    let mut merged: Vec<ExternalSubtitle> = opensubtitles.into_iter().chain(addons).collect();
    merged.sort_by_key(|s| {
        wanted
            .iter()
            .position(|w| *w == s.language)
            .unwrap_or(usize::MAX)
    });
    Ok(merged)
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

/// Same as [`normalize_subtitle_bytes`], plus normalizes SRT/WebVTT `-->` cue
/// timing lines to 3-digit fractional milliseconds (with `,` for SRT and `.`
/// for WebVTT) so strict parsers such as Media3 1.6+ (#1997) never drop cues.
/// ASS/SSA payloads are left untouched.
pub fn normalize_subtitle_bytes_for_format(raw: &[u8], mime_type: &str) -> Result<Vec<u8>> {
    let bytes = normalize_subtitle_bytes(raw)?;
    let target_sep = match mime_type {
        "application/x-subrip" => Some(','),
        "text/vtt" => Some('.'),
        _ => None,
    };
    let Some(sep) = target_sep else {
        return Ok(bytes);
    };
    let text = String::from_utf8(bytes).context("normalized subtitle is not UTF-8")?;
    Ok(normalize_cue_timestamps(&text, sep).into_bytes())
}

fn normalize_cue_timestamps(text: &str, target_sep: char) -> String {
    if !text.contains("-->") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 16);
    // Track whether we are inside a cue body (between a timing header and the next blank line)
    // so caption text like `12:30.5 --> 12:31.5 local time` is never rewritten.
    let mut in_cue_body = false;
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if line.trim().is_empty() {
            in_cue_body = false;
            out.push_str(line);
            continue;
        }
        if !in_cue_body
            && let Some(header_result) = inspect_and_normalize_timing_header(line, target_sep)
        {
            in_cue_body = true;
            match header_result {
                Some(rewritten) => out.push_str(&rewritten),
                None => out.push_str(line),
            }
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Returns `Some(Some(rewritten))` when `line` is a cue timing header that needed normalization,
/// `Some(None)` when `line` is already a canonical cue timing header, or `None` if not a header.
fn inspect_and_normalize_timing_header(line: &str, target_sep: char) -> Option<Option<String>> {
    let arrow = line.find("-->")?;
    let before = &line[..arrow];
    let after_lead_ws = before.trim_start_matches([' ', '\t']);
    let lead_before = before.len() - after_lead_ws.len();
    let start_token = after_lead_ws.trim_end_matches([' ', '\t']);
    if start_token.is_empty() {
        return None;
    }
    let trail_before = lead_before + start_token.len();

    let after = &line[arrow + 3..];
    let after_trimmed = after.trim_start_matches([' ', '\t']);
    let lead_after = after.len() - after_trimmed.len();
    let token_end = after_trimmed
        .find([' ', '\t'])
        .unwrap_or(after_trimmed.len());
    let end_token = &after_trimmed[..token_end];
    if end_token.is_empty() {
        return None;
    }
    let trailing = &after_trimmed[token_end..];

    let norm_start = parse_and_normalize_timestamp(start_token, target_sep)?;
    let norm_end = parse_and_normalize_timestamp(end_token, target_sep)?;
    if norm_start == start_token && norm_end == end_token {
        return Some(None);
    }

    let mut out = String::with_capacity(line.len() + 4);
    out.push_str(&before[..lead_before]);
    out.push_str(&norm_start);
    out.push_str(&before[trail_before..]);
    out.push_str("-->");
    out.push_str(&after[..lead_after]);
    out.push_str(&norm_end);
    out.push_str(trailing);
    Some(Some(out))
}

/// Validates a full timestamp token (`H:MM:SS[.,]frac` or `MM:SS[.,]frac`, accepting 1-2 digit
/// components) and returns its normalized form with 3-digit fractional milliseconds (right-padded
/// for 1-2 digits, truncated for 4+ digits) using `target_sep`. Returns `None` if not a timestamp.
fn parse_and_normalize_timestamp(token: &str, target_sep: char) -> Option<String> {
    let bytes = token.as_bytes();
    let sep_pos = bytes.iter().position(|&b| b == b'.' || b == b',');
    let (hms, sep_and_frac) = match sep_pos {
        Some(pos) => (&token[..pos], Some((bytes[pos] as char, &token[pos + 1..]))),
        None => (token, None),
    };

    let mut parts = hms.split(':');
    let mut part_count = 0usize;
    for part in parts.by_ref() {
        if !(1..=2).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part_count += 1;
    }
    if !(2..=3).contains(&part_count) {
        return None;
    }

    let Some((sep, frac)) = sep_and_frac else {
        return Some(token.to_string());
    };
    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if sep == target_sep && frac.len() == 3 {
        return Some(token.to_string());
    }

    let mut fixed = String::with_capacity(hms.len() + 4);
    fixed.push_str(hms);
    fixed.push(target_sep);
    if frac.len() >= 3 {
        fixed.push_str(&frac[..3]);
    } else {
        fixed.push_str(frac);
        for _ in frac.len()..3 {
            fixed.push('0');
        }
    }
    Some(fixed)
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[a, b]| {
            if big_endian {
                u16::from_be_bytes([a, b])
            } else {
                u16::from_le_bytes([a, b])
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
/// canonical 2-letter BCP-47 primary tags. One table, shared with the plugin
/// host's addon subtitle filter.
pub fn normalize_lang_code(raw: &str) -> Option<String> {
    velvet_plugins::normalize_subtitle_lang(raw)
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
    async fn local_subtitle_fallback_sends_only_title_and_episode_identity() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let service =
            SubtitleService::for_test(format!("http://{}", listener.local_addr().unwrap()));
        let (seen, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().fallback(get(move |uri: axum::http::Uri| {
            let seen = seen.clone();
            async move {
                seen.send(uri.to_string()).unwrap();
                axum::Json(serde_json::json!({"subtitles": []}))
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        service
            .search_with_hint(
                &SubtitleSearchRequest {
                    playback_id: None,
                    audio_index: None,
                    kind: MediaKind::Series,
                    imdb_id: Some("tt0360486".into()),
                    tmdb_id: None,
                    season: Some(2),
                    episode: Some(4),
                    languages: vec!["en".into()],
                    info_hash: Some("loc:0123456789abcdef".into()),
                    file_idx: Some(0),
                    filename: Some("private-file.mkv".into()),
                },
                "tt0360486",
                &VideoHint {
                    os_hash: Some("1111222233334444".into()),
                    size_bytes: Some(9000),
                    fps_milli: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            requests.try_recv().unwrap(),
            "/subtitles/series/tt0360486:2:4.json"
        );
        assert!(requests.try_recv().is_err());
        server.abort();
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
                    playback_id: None,
                    audio_index: None,
                    kind: MediaKind::Movie,
                    imdb_id: Some("tt0360486".into()),
                    tmdb_id: None,
                    season: None,
                    episode: None,
                    languages: vec!["en".into()],
                    info_hash: None,
                    file_idx: None,
                    filename: Some("Constantine.2005.2160p.BluRay.mkv".into()),
                },
                "tt0360486",
            )
            .await
            .unwrap();

        assert_eq!(
            res.subtitles.len(),
            2,
            "only English subs match wanted=[en]"
        );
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

    #[test]
    fn sanitizes_release_filenames_and_formats_stremio_extra_arg_url() {
        assert_eq!(
            normalize_release_filename("  /mnt/media/Movies/Dune.Part.Two.2024.2160p.mkv  ")
                .as_deref(),
            Some("Dune.Part.Two.2024.2160p.mkv")
        );
        assert_eq!(
            normalize_release_filename("C:\\Shows\\S01\\Show.S01E02 [1080p].mkv").as_deref(),
            Some("Show.S01E02 [1080p].mkv")
        );
        assert_eq!(
            normalize_release_filename("Movie\r\n.2024\x00?foo=bar&x=1#frag.mkv").as_deref(),
            Some("Movie.2024foobarx1frag.mkv")
        );
        assert_eq!(normalize_release_filename("   \r\n\t "), None);
        assert_eq!(normalize_release_filename("../../"), None);
        assert_eq!(normalize_release_filename(".."), None);
        assert_eq!(normalize_release_filename("dir/sub/.."), None);
        assert_eq!(normalize_release_filename("?#&="), None);

        let long = "a".repeat(300);
        assert_eq!(
            normalize_release_filename(&long).map(|s| s.len()),
            Some(MAX_FILENAME_CHARS)
        );

        assert_eq!(
            build_search_url(
                DEFAULT_OPENSUBTITLES_BASE,
                "movie",
                "tt0360486",
                Some("Dune Part Two [2024] (2160p).mkv"),
            ),
            "https://opensubtitles-v3.strem.io/subtitles/movie/tt0360486/filename=Dune%20Part%20Two%20%5B2024%5D%20%282160p%29.mkv.json"
        );
        assert_eq!(
            build_search_url(DEFAULT_OPENSUBTITLES_BASE, "series", "tt1234567:1:2", None,),
            "https://opensubtitles-v3.strem.io/subtitles/series/tt1234567:1:2.json"
        );

        let wanted = vec!["en".to_string()];
        let k_a = build_cache_key("movie", "tt0360486", &wanted, Some("Release.A.2160p.mkv"));
        let k_b = build_cache_key("movie", "tt0360486", &wanted, Some("Release.B.1080p.mkv"));
        let k_none = build_cache_key("movie", "tt0360486", &wanted, None);
        assert_ne!(k_a, k_b);
        assert_ne!(k_a, k_none);
        assert_ne!(k_b, k_none);
    }

    #[tokio::test]
    async fn search_sends_encoded_filename_and_isolates_cache_per_release() {
        use axum::http::{StatusCode, Uri};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let base_for_handler = base.clone();
        let paths_for_handler = seen_paths.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            let b = base_for_handler.clone();
            let paths = paths_for_handler.clone();
            async move {
                let path = uri.path().to_string();
                paths.lock().unwrap().push(path.clone());
                match path.as_str() {
                    "/subtitles/movie/tt0133093/filename=The%20Matrix%20%5B2160p%5D.mkv.json" => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "subtitles": [
                                {"id": "sub-2160p", "lang": "eng", "url": format!("{b}/dl/matrix-2160p.srt")}
                            ]
                        })),
                    ),
                    "/subtitles/movie/tt0133093/filename=The.Matrix.1080p.REMUX.mkv.json" => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "subtitles": [
                                {"id": "sub-1080p", "lang": "eng", "url": format!("{b}/dl/matrix-1080p.srt")}
                            ]
                        })),
                    ),
                    _ => (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({}))),
                }
            }
        });

        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let svc = SubtitleService::for_test(base);
        let req_a = SubtitleSearchRequest {
            playback_id: None,
            audio_index: None,
            kind: MediaKind::Movie,
            imdb_id: Some("tt0133093".into()),
            tmdb_id: None,
            season: None,
            episode: None,
            languages: vec!["en".into()],
            filename: Some("/movies/The Matrix [2160p].mkv".into()),
            info_hash: None,
            file_idx: None,
        };
        let req_b = SubtitleSearchRequest {
            filename: Some("The.Matrix.1080p.REMUX.mkv".into()),
            info_hash: None,
            file_idx: None,
            ..req_a.clone()
        };

        let res_a = svc.search(&req_a, "tt0133093").await.unwrap();
        let res_b = svc.search(&req_b, "tt0133093").await.unwrap();
        // Repeat req_a to confirm cache hit (no extra HTTP request).
        let res_a_cached = svc.search(&req_a, "tt0133093").await.unwrap();

        assert_eq!(res_a.subtitles.len(), 1);
        assert_eq!(res_b.subtitles.len(), 1);
        assert_ne!(
            res_a.subtitles[0].id, res_b.subtitles[0].id,
            "distinct releases must not collide in the search cache"
        );
        assert_eq!(res_a.subtitles[0].id, res_a_cached.subtitles[0].id);

        let recorded = seen_paths.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                "/subtitles/movie/tt0133093/filename=The%20Matrix%20%5B2160p%5D.mkv.json",
                "/subtitles/movie/tt0133093/filename=The.Matrix.1080p.REMUX.mkv.json",
            ],
            "scoped queries succeed without touching the bare endpoint, and cache hits skip HTTP"
        );

        server.abort();
    }

    #[tokio::test]
    async fn search_falls_back_to_bare_url_on_empty_or_http_error() {
        use axum::http::{StatusCode, Uri};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let base_for_handler = base.clone();
        let paths_for_handler = seen_paths.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            let b = base_for_handler.clone();
            let paths = paths_for_handler.clone();
            async move {
                let path = uri.path().to_string();
                paths.lock().unwrap().push(path.clone());
                match path.as_str() {
                    // Empty subtitle list triggers fallback.
                    "/subtitles/movie/tt1111111/filename=Rare.Release.mkv.json" => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({ "subtitles": [] })),
                    ),
                    "/subtitles/movie/tt1111111.json" => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "subtitles": [
                                {"id": "sub-bare-1", "lang": "eng", "url": format!("{b}/dl/bare-1.srt")}
                            ]
                        })),
                    ),
                    // Non-2xx error triggers fallback.
                    "/subtitles/series/tt2222222:1:3/filename=Show.S01E03.mkv.json" => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(serde_json::json!({ "error": "upstream boom" })),
                    ),
                    "/subtitles/series/tt2222222:1:3.json" => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "subtitles": [
                                {"id": "sub-bare-2", "lang": "eng", "url": format!("{b}/dl/bare-2.srt")}
                            ]
                        })),
                    ),
                    // Absent filename goes straight to bare URL.
                    "/subtitles/movie/tt3333333.json" => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "subtitles": [
                                {"id": "sub-bare-3", "lang": "eng", "url": format!("{b}/dl/bare-3.srt")}
                            ]
                        })),
                    ),
                    _ => (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({}))),
                }
            }
        });

        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let svc = SubtitleService::for_test(base);

        // 1. Filename query returns empty -> falls back to bare URL.
        let empty_res = svc
            .search(
                &SubtitleSearchRequest {
                    playback_id: None,
                    audio_index: None,
                    kind: MediaKind::Movie,
                    imdb_id: Some("tt1111111".into()),
                    tmdb_id: None,
                    season: None,
                    episode: None,
                    languages: vec!["en".into()],
                    info_hash: None,
                    file_idx: None,
                    filename: Some("Rare.Release.mkv".into()),
                },
                "tt1111111",
            )
            .await
            .unwrap();
        assert_eq!(empty_res.subtitles.len(), 1);

        // 2. Filename query returns HTTP 500 -> falls back to bare URL.
        let err_res = svc
            .search(
                &SubtitleSearchRequest {
                    playback_id: None,
                    audio_index: None,
                    kind: MediaKind::Series,
                    imdb_id: Some("tt2222222".into()),
                    tmdb_id: None,
                    season: Some(1),
                    episode: Some(3),
                    languages: vec!["en".into()],
                    info_hash: None,
                    file_idx: None,
                    filename: Some("Show.S01E03.mkv".into()),
                },
                "tt2222222",
            )
            .await
            .unwrap();
        assert_eq!(err_res.subtitles.len(), 1);

        // 3. No filename -> bare URL directly.
        let bare_res = svc
            .search(
                &SubtitleSearchRequest {
                    playback_id: None,
                    audio_index: None,
                    kind: MediaKind::Movie,
                    imdb_id: Some("tt3333333".into()),
                    tmdb_id: None,
                    season: None,
                    episode: None,
                    languages: vec!["en".into()],
                    filename: None,
                    info_hash: None,
                    file_idx: None,
                },
                "tt3333333",
            )
            .await
            .unwrap();
        assert_eq!(bare_res.subtitles.len(), 1);

        let recorded = seen_paths.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                "/subtitles/movie/tt1111111/filename=Rare.Release.mkv.json",
                "/subtitles/movie/tt1111111.json",
                "/subtitles/series/tt2222222:1:3/filename=Show.S01E03.mkv.json",
                "/subtitles/series/tt2222222:1:3.json",
                "/subtitles/movie/tt3333333.json",
            ]
        );

        server.abort();
    }

    #[test]
    fn normalizes_srt_and_vtt_non_three_digit_timestamps_without_touching_ass_or_prose() {
        let srt = "1\r\n00:00:1,5 --> 00:00:02.50\r\nMeet at 12:30.5 --> café\r\ncafé --> musée\r\n12:30.5 --> 12:31.5 local time\r\n\r\n2\r\n00:00:03,1234 --> 00:00:04,05\r\nSecond cue\r\n".as_bytes();
        let fixed_srt = String::from_utf8(
            normalize_subtitle_bytes_for_format(srt, "application/x-subrip").unwrap(),
        )
        .unwrap();
        assert!(fixed_srt.contains(
            "00:00:1,500 --> 00:00:02,500\nMeet at 12:30.5 --> café\ncafé --> musée\n12:30.5 --> 12:31.5 local time"
        ));
        assert!(fixed_srt.contains("00:00:03,123 --> 00:00:04,050\nSecond cue"));

        let vtt = b"WEBVTT\n\n00:01.5 --> 00:02,50 align:start position:10%\nHello\n";
        let fixed_vtt =
            String::from_utf8(normalize_subtitle_bytes_for_format(vtt, "text/vtt").unwrap())
                .unwrap();
        assert!(fixed_vtt.contains("00:01.500 --> 00:02.500 align:start position:10%\nHello"));

        let ass = b"Dialogue: 0,0:00:01.50,0:00:03.25,Default,,0,0,0,,Keep centiseconds\n";
        let fixed_ass =
            String::from_utf8(normalize_subtitle_bytes_for_format(ass, "text/x-ssa").unwrap())
                .unwrap();
        assert_eq!(
            fixed_ass,
            "Dialogue: 0,0:00:01.50,0:00:03.25,Default,,0,0,0,,Keep centiseconds\n"
        );
    }

    #[test]
    fn token_registry_evicts_oldest_fifo_and_cached_search_reregisters_evicted_tokens() {
        let mut reg = TokenRegistry::default();
        for i in 0..5 {
            reg.insert(
                format!("tok-{i}.srt"),
                RegisteredSubtitle {
                    upstream_url: format!("https://example.com/{i}.srt"),
                    mime_type: "application/x-subrip".into(),
                },
                3,
            );
        }
        assert!(reg.get("tok-0.srt").is_none());
        assert!(reg.get("tok-1.srt").is_none());
        assert!(reg.get("tok-2.srt").is_some());
        assert!(reg.get("tok-3.srt").is_some());
        assert!(reg.get("tok-4.srt").is_some());

        // Cached search hits must re-register their tokens even if FIFO evicted them earlier.
        let svc = SubtitleService::for_test("http://127.0.0.1:9".into());
        let file_key = format!("{}.srt", "a".repeat(64));
        svc.search_cache.lock().unwrap().insert(
            "movie|tt9999999|en|".into(),
            CachedSearch {
                fetched_at: Instant::now(),
                subtitles: vec![ExternalSubtitle {
                    id: "osv3-aaaaaaaaaaaa".into(),
                    provider: "OpenSubtitles".into(),
                    language: "en".into(),
                    language_name: "English".into(),
                    label: "OpenSubtitles #1".into(),
                    format: "srt".into(),
                    mime_type: "application/x-subrip".into(),
                    url: format!("/api/v1/subtitles/file/{file_key}"),
                    hearing_impaired: false,
                    forced: false,
                    hash_match: false,
                    sync_id: None,
                }],
                registrations: vec![(
                    file_key.clone(),
                    RegisteredSubtitle {
                        upstream_url: "https://example.com/cached.srt".into(),
                        mime_type: "application/x-subrip".into(),
                    },
                )],
                companions: Vec::new(),
            },
        );
        assert!(svc.tokens.lock().unwrap().get(&file_key).is_none());
        let hit = svc.cached_search("movie|tt9999999|en|").unwrap();
        assert_eq!(hit.len(), 1);
        assert!(svc.tokens.lock().unwrap().get(&file_key).is_some());
    }

    fn sub(provider: &str, language: &str) -> ExternalSubtitle {
        ExternalSubtitle {
            id: format!("{provider}-{language}"),
            provider: provider.into(),
            language: language.into(),
            language_name: language_display_name(language).into(),
            label: provider.into(),
            format: "srt".into(),
            mime_type: "application/x-subrip".into(),
            url: format!("/api/v1/subtitles/file/{}.srt", "a".repeat(64)),
            hearing_impaired: false,
            forced: false,
            hash_match: false,
            sync_id: None,
        }
    }

    #[test]
    fn opensubtitles_and_addon_searches_fail_independently_and_merge_by_language() {
        let langs = vec!["ja".to_string(), "en".to_string()];
        let merged = combine_results(
            Ok(vec![sub("OpenSubtitles", "en"), sub("OpenSubtitles", "ja")]),
            vec![sub("Addon", "en"), sub("Addon", "ja")],
            &langs,
        )
        .unwrap();
        let order: Vec<String> = merged
            .iter()
            .map(|s| format!("{}:{}", s.provider, s.language))
            .collect();
        assert_eq!(
            order,
            [
                "OpenSubtitles:ja",
                "Addon:ja",
                "OpenSubtitles:en",
                "Addon:en"
            ]
        );
        // An OpenSubtitles failure never drops addon results...
        let addon_only = combine_results(
            Err(anyhow!("subtitle provider returned HTTP 503")),
            vec![sub("Addon", "en")],
            &langs,
        );
        assert_eq!(addon_only.unwrap().len(), 1);
        // ...and with nothing else to show it is still the caller's 502.
        assert!(
            combine_results(
                Err(anyhow!("subtitle provider returned HTTP 503")),
                Vec::new(),
                &langs
            )
            .is_err()
        );
        // No addon results never hides OpenSubtitles ones.
        assert_eq!(
            combine_results(Ok(vec![sub("OpenSubtitles", "en")]), Vec::new(), &langs)
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn merge_with_forced_companion_merges_unflagged_dune_sibling_as_srt() {
        let svc = SubtitleService::for_test("http://127.0.0.1:9".into());
        let full_key = format!("{}.srt", "1".repeat(64));
        let forced_key = format!("{}.srt", "2".repeat(64));

        // Build a 360-cue Dune-like Full SRT (gaps at i%30==15, SDH placeholder at i%30==5)
        let mut full_cues = Vec::new();
        let mut forced_cues = Vec::new();
        for i in 0..360i64 {
            let base = i * 20_000;
            if i % 30 == 5 {
                full_cues.push(crate::subtitle_merge::TimedCue {
                    start_ms: base,
                    end_ms: base + 2_500,
                    settings: String::new(),
                    lines: vec!["- [speaks Harkonnen]".into()],
                });
                forced_cues.push(crate::subtitle_merge::TimedCue {
                    start_ms: base,
                    end_ms: base + 2_400,
                    settings: String::new(),
                    lines: vec!["Bring me the Baron.".into()],
                });
            } else if i % 30 == 15 {
                forced_cues.push(crate::subtitle_merge::TimedCue {
                    start_ms: base,
                    end_ms: base + 2_400,
                    settings: String::new(),
                    lines: vec!["Lisan al Gaib!".into()],
                });
            } else {
                full_cues.push(crate::subtitle_merge::TimedCue {
                    start_ms: base,
                    end_ms: base + 2_500,
                    settings: String::new(),
                    lines: vec![format!("English line {i}.")],
                });
            }
        }
        let full_srt = crate::subtitle_merge::format_srt(&full_cues, 0);
        let forced_srt = crate::subtitle_merge::format_srt(&forced_cues, 0);
        svc.seed_file_for_test(
            &full_key,
            "application/x-subrip",
            full_srt.as_bytes().to_vec(),
        );
        svc.seed_file_for_test(
            &forced_key,
            "application/x-subrip",
            forced_srt.as_bytes().to_vec(),
        );
        svc.companion_pool.lock().unwrap().insert(
            full_key.clone(),
            vec![CompanionCandidate {
                file_key: forced_key.clone(),
                provider_forced: false,
                label_forced: false,
                hash_match: false,
            }],
        );

        let merged = svc
            .merge_with_forced_companion(
                &full_key,
                "application/x-subrip",
                full_srt.as_bytes(),
                &[],
                false,
            )
            .await
            .expect("unflagged Dune forced companion should merge");
        assert_eq!(merged.0, "application/x-subrip");
        let text = String::from_utf8(merged.1).unwrap();
        assert!(text.contains("Lisan al Gaib!"));
        assert!(text.contains("Bring me the Baron."));
        assert!(!text.contains("[speaks Harkonnen]"));
        assert!(text.contains("English line 0."));
    }

    #[test]
    fn opensubtitles_v3_release_metadata_ranks_matching_cut_and_detects_sdh() {
        let svc = SubtitleService::new().unwrap();
        let raw: StremioSubtitlesEnvelope = serde_json::from_str(
            r#"{
                "subtitles": [
                    {
                        "id": "14233818",
                        "url": "https://subs5.strem.io/en/download/subencoding-stremio-utf8/src-api/file/1001",
                        "lang": "eng",
                        "m": "i",
                        "fpsMilli": 23976,
                        "subtitleFileName": "Wildwood.2026.1080p.AMZN.WEB-DL.DDP5.1.Atmos.H.264.srt"
                    },
                    {
                        "id": "14233819",
                        "url": "https://subs5.strem.io/en/download/subencoding-stremio-utf8/src-api/file/1002",
                        "lang": "eng",
                        "m": "i",
                        "fpsMilli": 23976,
                        "releaseOther": "SDH",
                        "subtitleFileName": "Wildwood.2026.1080p.AMZN.WEB-DL.DDP5.1.Atmos.H.264 (SDH).srt"
                    },
                    {
                        "id": "14243741",
                        "url": "https://subs5.strem.io/en/download/subencoding-stremio-utf8/src-api/file/1003",
                        "lang": "eng",
                        "m": "i",
                        "fpsMilli": 24000,
                        "releaseGroup": "BYNDR",
                        "releaseOther": "Dolby Vision, HDR10",
                        "subtitleFileName": "Wildwood.2026.2160p.IT.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-BYNDR.en.srt"
                    }
                ]
            }"#,
        )
        .unwrap();

        let hint = VideoHint {
            os_hash: None,
            size_bytes: None,
            fps_milli: Some(24_000),
        };
        let (ranked, _, _) = svc.rank_and_register(
            raw.subtitles.unwrap(),
            &["en".to_string()],
            Some("Wildwood.2026.2160p.IT.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-BYNDR.mkv"),
            &hint,
        );
        assert_eq!(ranked.len(), 3);
        assert!(
            ranked[0].label.contains("BYNDR"),
            "matching BYNDR 24.000 fps track must rank first, got {:?}",
            ranked.iter().map(|s| &s.label).collect::<Vec<_>>()
        );
        assert!(!ranked[0].hearing_impaired);
        let sdh = ranked
            .iter()
            .find(|s| s.hearing_impaired)
            .expect("SDH flag detected from releaseOther/filename");
        assert!(sdh.label.contains("SDH"));
    }

    #[test]
    fn fps_adjustment_distinguishes_24000_from_23976() {
        assert_eq!(fps_adjustment(23_976, 23_976), 40);
        assert_eq!(fps_adjustment(24_000, 24_000), 40);
        assert_eq!(fps_adjustment(24_000, 23_976), -40);
        assert_eq!(fps_adjustment(23_976, 24_000), -40);
        assert_eq!(fps_adjustment(23_976, 25_000), -150);
    }
}
