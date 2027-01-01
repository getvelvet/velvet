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
//!   A lone candidate can also be confirmed by an exact alternative title or translation.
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

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(super) struct Suggestion {
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CacheOutcome {
    Found(i64),
    NotFound(Vec<Suggestion>),
    Retryable,
}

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
        let entry = self.entries.get(key)?;
        if entry.expires_at <= now {
            self.entries.remove(key);
            return None;
        }
        if retry_transient && entry.outcome == CacheOutcome::Retryable {
            self.entries.remove(key);
            return None;
        }
        Some(entry.outcome.clone())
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
            CacheOutcome::NotFound(_) => MISS_TTL,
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

/// Read the scanner's negative cache only. Opening the unmatched list never
/// starts a search or extends a miss's lifetime.
pub(super) fn unmatched_guidance(
    state: &BrainState,
    file: &velvet_db::local::LocalFile,
) -> (&'static str, Vec<Suggestion>) {
    let entity = if file.media_kind == "movie" {
        "movie"
    } else {
        "tv"
    };
    let candidates = TmdbLookupKey::new(entity, &file.title, file.year)
        .and_then(|key| {
            state
                .local
                .tmdb_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key, Instant::now(), false)
        })
        .and_then(|outcome| match outcome {
            CacheOutcome::NotFound(candidates) => Some(candidates),
            _ => None,
        })
        .unwrap_or_default();
    let hint = if file.year.is_none() && candidates.len() > 1 {
        "Multiple TMDb matches. Add the release year to the folder name or pick a match."
    } else if file.year.is_none() {
        "Add the release year to the folder name or pick a match."
    } else {
        "Check the title and release year or pick a match."
    };
    (hint, candidates)
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    results: Vec<SearchHit>,
    #[serde(default)]
    total_pages: u32,
}

#[derive(Deserialize)]
struct SearchHit {
    id: i64,
    name: Option<String>,
    title: Option<String>,
    original_name: Option<String>,
    original_title: Option<String>,
    first_air_date: Option<String>,
    release_date: Option<String>,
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
    CheckTranslation(i64),
    NoExactTitleHits,
    AmbiguousOrMiss(Vec<Suggestion>),
    Malformed,
}

fn decode_search_response(
    entity: &str,
    norm_title: &str,
    wanted_year: Option<i64>,
    text: &str,
) -> DecodeSearchResult {
    let Ok(parsed) = serde_json::from_str::<SearchResponse>(text) else {
        return DecodeSearchResult::Malformed;
    };
    let movie = entity == "movie";
    let hits = parsed
        .results
        .iter()
        .filter(|h| h.id > 0)
        .map(|h| SearchCandidate {
            id: h.id,
            primary: if movie {
                h.title.as_deref()
            } else {
                h.name.as_deref()
            },
            original: if movie {
                h.original_title.as_deref()
            } else {
                h.original_name.as_deref()
            },
            date: if movie {
                h.release_date.as_deref()
            } else {
                h.first_air_date.as_deref()
            },
        });
    if let Some(id) = select_unique_hit(norm_title, wanted_year, parsed.total_pages, hits.clone()) {
        return DecodeSearchResult::Matched(id);
    }
    let mut seen = HashSet::new();
    let suggestions: Vec<_> = hits
        .clone()
        .filter(|h| title_matches(norm_title, h.primary, h.original) && seen.insert(h.id))
        .take(3)
        .map(|h| Suggestion {
            tmdb_id: h.id,
            title: h
                .primary
                .or(h.original)
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect(),
            year: parse_year(h.date),
        })
        .collect();
    if !suggestions.is_empty() {
        return DecodeSearchResult::AmbiguousOrMiss(suggestions);
    }
    // A fuzzy result alone is never evidence. Verify only one distinct
    // candidate on a complete page, requiring the requested year exactly.
    let mut eligible = hits.filter(|h| wanted_year.is_none() || parse_year(h.date) == wanted_year);
    if parsed.total_pages <= 1
        && let Some(first) = eligible.next()
        && eligible.all(|h| h.id == first.id)
    {
        return DecodeSearchResult::CheckTranslation(first.id);
    }
    DecodeSearchResult::NoExactTitleHits
}

fn translation_matches(text: &str, id: i64, query: &str) -> Option<bool> {
    let detail: serde_json::Value = serde_json::from_str(text).ok()?;
    if detail["id"].as_i64()? != id {
        return None;
    }
    let alt = &detail["alternative_titles"];
    let titles = [&alt["titles"], &alt["results"]]
        .into_iter()
        .filter_map(|v| v.as_array())
        .flatten()
        .map(|v| &v["title"]);
    let translations = detail["translations"]["translations"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|v| [&v["data"]["title"], &v["data"]["name"]]);
    Some(
        titles
            .chain(translations)
            .filter_map(|v| v.as_str())
            .any(|title| normalize_title(title) == query),
    )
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
        _ => return Err((CacheOutcome::NotFound(Vec::new()), false)),
    };

    fetch_checked(state, entity, path, &params).await
}

async fn fetch_checked(
    state: &BrainState,
    entity: &str,
    path: &str,
    params: &[(&str, &str)],
) -> std::result::Result<String, (CacheOutcome, bool)> {
    state
        .tmdb_get_text_checked(path, params)
        .await
        .map_err(|err| match err {
            TmdbFetchError::RateLimited(_) => {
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
    tripped: &AtomicBool,
) -> (CacheOutcome, bool) {
    // At most two searches (filtered, then unfiltered for festival
    // dates), each with at most one distinct alias verification.
    let mut year_filter = key.year;
    let mut rejected_alias = None;
    loop {
        let text = match fetch_search(state, key.entity, raw_title, year_filter).await {
            Ok(text) => text,
            Err(err) => return err,
        };
        match decode_search_response(key.entity, &key.norm_title, key.year, &text) {
            DecodeSearchResult::Matched(id) => return (CacheOutcome::Found(id), false),
            DecodeSearchResult::Malformed => return (CacheOutcome::Retryable, false),
            DecodeSearchResult::AmbiguousOrMiss(candidates) => {
                return (CacheOutcome::NotFound(candidates), false);
            }
            DecodeSearchResult::CheckTranslation(id) if rejected_alias != Some(id) => {
                if tripped.load(Ordering::Acquire) {
                    return (CacheOutcome::Retryable, false);
                }
                let path = format!("/{}/{id}", key.entity);
                let params = [("append_to_response", "alternative_titles,translations")];
                let detail = match fetch_checked(state, key.entity, &path, &params).await {
                    Ok(text) => text,
                    Err(err) => return err,
                };
                match translation_matches(&detail, id, &key.norm_title) {
                    Some(true) => return (CacheOutcome::Found(id), false),
                    Some(false) => rejected_alias = Some(id),
                    None => return (CacheOutcome::Retryable, false),
                }
            }
            DecodeSearchResult::NoExactTitleHits | DecodeSearchResult::CheckTranslation(_) => {}
        }
        if year_filter.take().is_none() {
            return (CacheOutcome::NotFound(Vec::new()), false);
        }
        if tripped.load(Ordering::Acquire) {
            return (CacheOutcome::Retryable, false);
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
                Some(CacheOutcome::NotFound(_) | CacheOutcome::Retryable) => {}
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
                let (outcome, should_trip) =
                    query_tmdb_once(state, &key, &raw_title, tripped).await;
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
        if let CacheOutcome::Found(id) = outcome {
            resolved.insert(key.clone(), id);
        }
        cache.insert(key, outcome, finished_at);
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn year_retry_and_translation_checks_can_follow_each_other() {
        use axum::{Json, Router, extract::Query, routing::get};
        use serde_json::json;
        let app = Router::new().route("/search/movie", get(|Query(q): Query<HashMap<String,String>>| async move {
            let hits = match (q["query"].as_str(), q.contains_key("year")) {
                ("Festival Example",true) => json!([{"id":1,"title":"Other","release_date":"2024-01-01"}]),
                ("Festival Example",false) => json!([{"id":2,"title":"Festival Example","release_date":"2023-12-01"}]),
                ("Seven Sisters",false) => json!([{"id":3,"title":"What Happened to Monday","release_date":"2017-08-18"}]),
                _ => json!([]),
            };
            Json(json!({"results":hits}))
        })).route("/movie/1",get(|| async { Json(json!({"id":1,"alternative_titles":{"titles":[]}})) }))
           .route("/movie/3",get(|| async { Json(json!({"id":3,"alternative_titles":{"titles":[{"title":"Seven Sisters"}]}})) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let state = BrainState::new(
            crate::config::BrainConfig {
                data_dir: root.path().join("data"),
                plugins_dir: root.path().join("plugins"),
                tmdb_api_base: Some(format!("http://{addr}")),
                ..Default::default()
            },
            velvet_plugins::SecretConfig {
                tmdb_api_key: Some("fixture".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for (name, year, id) in [("Festival Example", 2024, 2), ("Seven Sisters", 2017, 3)] {
            let key = TmdbLookupKey::new("movie", name, Some(year)).unwrap();
            assert_eq!(
                query_tmdb_once(&state, &key, name, &AtomicBool::new(false)).await,
                (CacheOutcome::Found(id), false)
            );
        }
        // A concurrent 429 should prevent additional I/O, not invalidate
        // the complete result of an already in-flight yearless search.
        let key = TmdbLookupKey::new("movie", "Missing", None).unwrap();
        assert_eq!(
            query_tmdb_once(&state, &key, "Missing", &AtomicBool::new(true)).await,
            (CacheOutcome::NotFound(vec![]), false)
        );
        server.abort();
    }

    #[test]
    fn localized_tv_titles_require_one_plausible_hit_and_exact_evidence() {
        let candidate =
            serde_json::json!({"id":12,"name":"The Returned","first_air_date":"2012-10-01"});
        for (pages, hits, year, eligible) in [
            (1, vec![candidate.clone()], None, true),
            (1, vec![candidate.clone()], Some(2012), true),
            (2, vec![candidate.clone()], None, false),
            (1, vec![candidate.clone()], Some(2013), false),
            (
                1,
                vec![candidate, serde_json::json!({"id":13,"name":"Another"})],
                None,
                false,
            ),
        ] {
            let body = serde_json::json!({"results":hits,"total_pages":pages}).to_string();
            assert_eq!(
                matches!(
                    decode_search_response("tv", "les revenants", year, &body),
                    DecodeSearchResult::CheckTranslation(12)
                ),
                eligible
            );
        }
        let details =
            r#"{"id":12,"translations":{"translations":[{"data":{"name":"Les Revenants"}}]}}"#;
        assert_eq!(
            translation_matches(details, 12, "les revenants"),
            Some(true)
        );
        assert_eq!(translation_matches(details, 12, "revenants"), Some(false));
        assert_eq!(translation_matches(details, 13, "les revenants"), None);
    }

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
                    DecodeSearchResult::AmbiguousOrMiss(_) => None,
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
