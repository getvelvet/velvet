//! Bounded, cached title/year identity lookup via TMDb for local library files
//! that lack filename tags, NFO provider IDs, and local DB work matches.
//!
//! Design guardrails:
//! - Silent no-op when TMDb is not configured (`!state.has_secret("tmdb")`) and
//!   never populates the negative cache while unconfigured, so adding a TMDb key
//!   later lets the next scan match immediately.
//! - Deduplicates by `(entity, normalize_title(title), year)` so multi-episode
//!   series issue one query per show, not one per file.
//! - High-precision uniqueness rule: requires an exact normalized title match
//!   against `title`/`original_title` (movie) or `name`/`original_name` (tv).
//!   Ambiguous results (2+ distinct TMDb IDs matching) stay unmatched.
//! - Bounded concurrency (`LOOKUP_CONCURRENCY`), per-scan cap
//!   (`MAX_LOOKUPS_PER_SCAN`), immediate circuit-breaker on HTTP 429/401/403,
//!   and TTL caching for both positive hits and negative misses so periodic
//!   rescans do not hammer TMDb.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::stream::{self, StreamExt};
use serde::Deserialize;
use velvet_db::adapters::normalize_title;

use crate::{BrainState, TmdbFetchError};

const HIT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MISS_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_CACHE_ENTRIES: usize = 4096;
const MAX_LOOKUPS_PER_SCAN: usize = 100;
const LOOKUP_CONCURRENCY: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TmdbLookupKey {
    pub entity: &'static str,
    pub norm_title: String,
    pub year: Option<i64>,
}

impl TmdbLookupKey {
    pub(crate) fn new(entity: &'static str, title: &str, year: Option<i64>) -> Option<Self> {
        let norm_title = normalize_title(title);
        if norm_title.is_empty() {
            return None;
        }
        Some(Self {
            entity,
            norm_title,
            year,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheOutcome {
    Found(i64),
    NotFound,
    Retryable,
}

#[derive(Debug, Clone, Copy)]
struct CacheEntry {
    outcome: CacheOutcome,
    expires_at: Instant,
}

#[derive(Default)]
pub(crate) struct TmdbLookupCache {
    entries: HashMap<TmdbLookupKey, CacheEntry>,
    generation: u64,
    circuit_open_until: Option<Instant>,
}

impl TmdbLookupCache {
    fn get(
        &mut self,
        key: &TmdbLookupKey,
        now: Instant,
        retry_transient: bool,
    ) -> Option<CacheOutcome> {
        let entry = *self.entries.get(key)?;
        if entry.expires_at <= now {
            self.entries.remove(key);
            return None;
        }
        if retry_transient && entry.outcome == CacheOutcome::Retryable {
            self.entries.remove(key);
            return None;
        }
        Some(entry.outcome)
    }

    fn insert(&mut self, key: TmdbLookupKey, outcome: CacheOutcome, now: Instant) {
        if self.entries.len() >= MAX_CACHE_ENTRIES {
            self.entries.retain(|_, v| v.expires_at > now);
            if self.entries.len() >= MAX_CACHE_ENTRIES {
                self.entries.clear();
            }
        }
        let ttl = match outcome {
            CacheOutcome::Found(_) => HIT_TTL,
            CacheOutcome::NotFound => MISS_TTL,
            CacheOutcome::Retryable => RETRY_TTL,
        };
        self.entries.insert(
            key,
            CacheEntry {
                outcome,
                expires_at: now + ttl,
            },
        );
    }

    pub(crate) fn entries_clear(&mut self) {
        self.entries.clear();
        self.circuit_open_until = None;
        self.generation = self.generation.saturating_add(1);
    }
}

#[derive(Deserialize)]
struct TmdbMovieSearch {
    #[serde(default)]
    results: Vec<TmdbMovieHit>,
    #[serde(default)]
    total_pages: u32,
}

#[derive(Deserialize)]
struct TmdbMovieHit {
    id: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
}

#[derive(Deserialize)]
struct TmdbTvSearch {
    #[serde(default)]
    results: Vec<TmdbTvHit>,
    #[serde(default)]
    total_pages: u32,
}

#[derive(Deserialize)]
struct TmdbTvHit {
    id: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
}

struct SearchCandidate<'a> {
    id: i64,
    primary: Option<&'a str>,
    original: Option<&'a str>,
    date: Option<&'a str>,
}

fn parse_year(date: Option<&str>) -> Option<i64> {
    let prefix = date?.trim().get(..4)?;
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    prefix
        .parse::<i64>()
        .ok()
        .filter(|&y| (1800..=2100).contains(&y))
}

fn title_matches(norm_query: &str, primary: Option<&str>, original: Option<&str>) -> bool {
    primary.is_some_and(|t| normalize_title(t) == norm_query)
        || original.is_some_and(|t| normalize_title(t) == norm_query)
}

fn select_unique_hit<'a>(
    norm_query: &str,
    wanted_year: Option<i64>,
    total_pages: u32,
    hits: impl Iterator<Item = SearchCandidate<'a>>,
) -> Option<i64> {
    let mut exact_title_all: Vec<(i64, Option<i64>)> = Vec::new();
    let mut seen_ids: HashSet<i64> = HashSet::new();
    for hit in hits {
        if hit.id <= 0 || !seen_ids.insert(hit.id) {
            continue;
        }
        if title_matches(norm_query, hit.primary, hit.original) {
            exact_title_all.push((hit.id, parse_year(hit.date)));
        }
    }
    if exact_title_all.is_empty() {
        return None;
    }
    match wanted_year {
        Some(y) => {
            let exact_year: Vec<i64> = exact_title_all
                .iter()
                .filter(|(_, hy)| *hy == Some(y))
                .map(|(id, _)| *id)
                .collect();
            if exact_year.len() == 1 {
                return Some(exact_year[0]);
            }
            if exact_year.len() > 1 {
                return None;
            }
            let near_year: Vec<i64> = exact_title_all
                .iter()
                .filter(|(_, hy)| hy.is_some_and(|yr| (yr - y).abs() <= 1))
                .map(|(id, _)| *id)
                .collect();
            match near_year.as_slice() {
                [id] => Some(*id),
                _ => None,
            }
        }
        None => {
            // Without a year, refuse multi-page result sets where remakes with
            // the same title could appear on later pages.
            if total_pages > 1 {
                return None;
            }
            (exact_title_all.len() == 1).then_some(exact_title_all[0].0)
        }
    }
}

enum DecodeSearchResult {
    Matched(i64),
    NoExactTitleHits,
    AmbiguousOrMiss,
    Malformed,
}

fn decode_search_response(
    entity: &str,
    norm_title: &str,
    wanted_year: Option<i64>,
    text: &str,
) -> DecodeSearchResult {
    match entity {
        "movie" => match serde_json::from_str::<TmdbMovieSearch>(text) {
            Ok(parsed) => {
                let any_exact_title = parsed.results.iter().any(|h| {
                    h.id > 0
                        && title_matches(
                            norm_title,
                            h.title.as_deref(),
                            h.original_title.as_deref(),
                        )
                });
                if !any_exact_title {
                    return DecodeSearchResult::NoExactTitleHits;
                }
                match select_unique_hit(
                    norm_title,
                    wanted_year,
                    parsed.total_pages,
                    parsed.results.iter().map(|h| SearchCandidate {
                        id: h.id,
                        primary: h.title.as_deref(),
                        original: h.original_title.as_deref(),
                        date: h.release_date.as_deref(),
                    }),
                ) {
                    Some(id) => DecodeSearchResult::Matched(id),
                    None => DecodeSearchResult::AmbiguousOrMiss,
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "failed to decode TMDb movie search response");
                DecodeSearchResult::Malformed
            }
        },
        "tv" => match serde_json::from_str::<TmdbTvSearch>(text) {
            Ok(parsed) => {
                let any_exact_title = parsed.results.iter().any(|h| {
                    h.id > 0
                        && title_matches(norm_title, h.name.as_deref(), h.original_name.as_deref())
                });
                if !any_exact_title {
                    return DecodeSearchResult::NoExactTitleHits;
                }
                match select_unique_hit(
                    norm_title,
                    wanted_year,
                    parsed.total_pages,
                    parsed.results.iter().map(|h| SearchCandidate {
                        id: h.id,
                        primary: h.name.as_deref(),
                        original: h.original_name.as_deref(),
                        date: h.first_air_date.as_deref(),
                    }),
                ) {
                    Some(id) => DecodeSearchResult::Matched(id),
                    None => DecodeSearchResult::AmbiguousOrMiss,
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "failed to decode TMDb tv search response");
                DecodeSearchResult::Malformed
            }
        },
        _ => DecodeSearchResult::AmbiguousOrMiss,
    }
}

async fn fetch_search(
    state: &BrainState,
    entity: &str,
    raw_title: &str,
    year_filter: Option<i64>,
) -> std::result::Result<String, (CacheOutcome, bool)> {
    let year_str = year_filter.map(|y| y.to_string());
    let (path, params): (&str, Vec<(&str, &str)>) = match entity {
        "movie" => {
            let mut p = vec![
                ("query", raw_title),
                ("include_adult", "false"),
                ("language", "en-US"),
            ];
            if let Some(y) = year_str.as_deref() {
                p.push(("year", y));
            }
            ("/search/movie", p)
        }
        "tv" => {
            let mut p = vec![
                ("query", raw_title),
                ("include_adult", "false"),
                ("language", "en-US"),
            ];
            if let Some(y) = year_str.as_deref() {
                p.push(("first_air_date_year", y));
            }
            ("/search/tv", p)
        }
        _ => return Err((CacheOutcome::NotFound, false)),
    };

    state
        .tmdb_get_text_checked(path, &params)
        .await
        .map_err(|err| match err {
            TmdbFetchError::RateLimited => {
                tracing::warn!(
                    entity,
                    "TMDb rate-limited local library lookup; pausing remaining lookups for this scan"
                );
                (CacheOutcome::Retryable, true)
            }
            TmdbFetchError::AuthFailed => {
                tracing::warn!(
                    entity,
                    "TMDb rejected credentials during local library lookup; skipping remaining lookups for this scan"
                );
                (CacheOutcome::Retryable, true)
            }
            TmdbFetchError::Transient(msg) => {
                tracing::debug!(
                    entity,
                    error = %msg,
                    "TMDb local library lookup failed transiently"
                );
                (CacheOutcome::Retryable, false)
            }
        })
}

async fn query_tmdb_once(
    state: &BrainState,
    key: &TmdbLookupKey,
    raw_title: &str,
) -> (CacheOutcome, bool) {
    let text = match fetch_search(state, key.entity, raw_title, key.year).await {
        Ok(text) => text,
        Err(err) => return err,
    };

    match decode_search_response(key.entity, &key.norm_title, key.year, &text) {
        DecodeSearchResult::Matched(id) => (CacheOutcome::Found(id), false),
        DecodeSearchResult::Malformed => (CacheOutcome::Retryable, false),
        DecodeSearchResult::AmbiguousOrMiss => (CacheOutcome::NotFound, false),
        DecodeSearchResult::NoExactTitleHits => {
            // If a year-filtered query found zero exact-title hits (e.g. festival
            // vs theatrical year off by 1, or TV first_air_date_year strict filter),
            // retry once without the server-side year filter so `select_unique_hit`'s
            // ±1 year fallback can resolve it cleanly.
            if key.year.is_some() {
                let fallback_text = match fetch_search(state, key.entity, raw_title, None).await {
                    Ok(text) => text,
                    Err(err) => return err,
                };
                match decode_search_response(key.entity, &key.norm_title, key.year, &fallback_text)
                {
                    DecodeSearchResult::Matched(id) => (CacheOutcome::Found(id), false),
                    DecodeSearchResult::Malformed => (CacheOutcome::Retryable, false),
                    DecodeSearchResult::NoExactTitleHits | DecodeSearchResult::AmbiguousOrMiss => {
                        (CacheOutcome::NotFound, false)
                    }
                }
            } else {
                (CacheOutcome::NotFound, false)
            }
        }
    }
}

/// Resolve unmatched `(entity, title, year)` tuples against TMDb with
/// deduplication, TTL positive/negative caching, bounded concurrency, and
/// circuit-breaking on 429/401/403.
pub(crate) async fn resolve_unmatched(
    state: &BrainState,
    requests: &[(TmdbLookupKey, String)],
    force: bool,
) -> HashMap<TmdbLookupKey, i64> {
    let mut resolved = HashMap::new();
    if requests.is_empty() || !state.has_secret("tmdb") {
        return resolved;
    }

    let now = Instant::now();
    let mut pending: Vec<(TmdbLookupKey, String)> = Vec::new();
    let mut seen_keys: HashSet<TmdbLookupKey> = HashSet::new();
    let captured_gen: u64;
    let circuit_open: bool;
    {
        let mut cache = state
            .local
            .tmdb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        captured_gen = cache.generation;
        if force {
            cache.circuit_open_until = None;
        }
        circuit_open = cache.circuit_open_until.is_some_and(|until| until > now);
        for (key, raw_title) in requests {
            if !seen_keys.insert(key.clone()) {
                continue;
            }
            match cache.get(key, now, force) {
                Some(CacheOutcome::Found(id)) => {
                    resolved.insert(key.clone(), id);
                }
                Some(CacheOutcome::NotFound | CacheOutcome::Retryable) => {}
                None => {
                    if !circuit_open && pending.len() < MAX_LOOKUPS_PER_SCAN {
                        pending.push((key.clone(), raw_title.clone()));
                    }
                }
            }
        }
    }

    if pending.is_empty() {
        return resolved;
    }

    let tripped = AtomicBool::new(false);
    let results: Vec<(TmdbLookupKey, Option<CacheOutcome>)> = stream::iter(pending)
        .map(|(key, raw_title)| {
            let tripped = &tripped;
            async move {
                if tripped.load(Ordering::Acquire) {
                    return (key, None);
                }
                let (outcome, should_trip) = query_tmdb_once(state, &key, &raw_title).await;
                if should_trip {
                    tripped.store(true, Ordering::Release);
                }
                (key, Some(outcome))
            }
        })
        .buffer_unordered(LOOKUP_CONCURRENCY)
        .collect()
        .await;

    let finished_at = Instant::now();
    let mut cache = state
        .local
        .tmdb_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cache.generation != captured_gen {
        // Credentials rotated while lookups were in flight; discard stale outcomes.
        return resolved;
    }
    if tripped.load(Ordering::Acquire) {
        cache.circuit_open_until = Some(finished_at + RETRY_TTL);
    }
    for (key, outcome) in results {
        let Some(outcome) = outcome else {
            continue;
        };
        cache.insert(key.clone(), outcome, finished_at);
        if let CacheOutcome::Found(id) = outcome {
            resolved.insert(key, id);
        }
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movie_and_tv_year_fallback_requires_one_dated_hit() {
        for (entity, title, date) in [
            ("movie", "title", "release_date"),
            ("tv", "name", "first_air_date"),
        ] {
            for (years, expected) in [
                (vec![Some(1990)], None),
                (vec![None], None),
                (vec![Some(2023)], Some(1)),
                (vec![Some(2025), Some(2024)], Some(2)),
                (vec![Some(2023), Some(2025)], None),
                (vec![Some(2024), Some(2024)], None),
            ] {
                let results: Vec<_> = years
                    .iter()
                    .enumerate()
                    .map(|(i, year)| {
                        let mut hit = serde_json::json!({"id": i + 1, (title): "Example"});
                        if let Some(y) = year {
                            hit[date] = format!("{y}-01-01").into();
                        }
                        hit
                    })
                    .collect();
                let body = serde_json::json!({"results":results}).to_string();
                let actual = match decode_search_response(entity, "example", Some(2024), &body) {
                    DecodeSearchResult::Matched(id) => Some(id),
                    DecodeSearchResult::AmbiguousOrMiss => None,
                    _ => panic!("unexpected response for {body}"),
                };
                assert_eq!(actual, expected, "{entity} {years:?}");
            }
        }
    }

    fn hit<'a>(
        id: i64,
        primary: &'a str,
        original: Option<&'a str>,
        date: Option<&'a str>,
    ) -> SearchCandidate<'a> {
        SearchCandidate {
            id,
            primary: Some(primary),
            original,
            date,
        }
    }

    #[test]
    fn unique_exact_title_and_year_matches() {
        let hits = [
            hit(101, "Plain Example", None, Some("2026-05-01")),
            hit(102, "Plain Example 2", None, Some("2026-09-01")),
        ];
        assert_eq!(
            select_unique_hit("plain example", Some(2026), 1, hits.into_iter()),
            Some(101)
        );
    }

    #[test]
    fn exact_year_disambiguates_remakes_and_no_year_refuses_ambiguity() {
        let hits = [
            hit(841, "Dune", None, Some("1984-12-14")),
            hit(438631, "Dune", None, Some("2021-10-22")),
        ];
        assert_eq!(
            select_unique_hit(
                "dune",
                Some(2021),
                1,
                hits.iter().map(|h| SearchCandidate { ..*h })
            ),
            Some(438631)
        );
        assert_eq!(
            select_unique_hit("dune", None, 1, hits.into_iter()),
            None,
            "ambiguous without year must not guess"
        );
        // Yearless match must also refuse multi-page result sets.
        let single = [hit(438631, "Home", None, Some("2015-03-27"))];
        assert_eq!(select_unique_hit("home", None, 3, single.into_iter()), None);
    }

    #[test]
    fn duplicate_title_same_year_is_rejected_as_ambiguous() {
        let hits = [
            hit(1, "Twin", None, Some("2024-01-10")),
            hit(2, "Twin", None, Some("2024-08-20")),
        ];
        assert_eq!(
            select_unique_hit("twin", Some(2024), 1, hits.into_iter()),
            None
        );
    }

    #[test]
    fn festival_vs_theatrical_year_off_by_one_matches_only_when_unique() {
        let hits = [hit(555, "Festival Hit", None, Some("2023-11-01"))];
        assert_eq!(
            select_unique_hit("festival hit", Some(2024), 1, hits.into_iter()),
            Some(555)
        );
        let two_near = [
            hit(555, "Festival Hit", None, Some("2023-11-01")),
            hit(556, "Festival Hit", None, Some("2025-02-01")),
        ];
        assert_eq!(
            select_unique_hit("festival hit", Some(2024), 1, two_near.into_iter()),
            None
        );
    }

    #[test]
    fn matches_original_title_too() {
        let hits = [hit(
            129,
            "Spirited Away",
            Some("Sen to Chihiro no Kamikakushi"),
            Some("2001-07-20"),
        )];
        assert_eq!(
            select_unique_hit(
                "sen to chihiro no kamikakushi",
                Some(2001),
                1,
                hits.into_iter()
            ),
            Some(129)
        );
    }
}
