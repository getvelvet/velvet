//! Debrid cache truth and shared play resolves.
//!
//! `debrid_cache_state` remembers definitive per-provider cache answers:
//! `ready` for 6 hours, `unavailable` for 30 minutes. Today's plugin interface
//! answers with plain booleans, and plugins fold rate limits, timeouts and
//! disabled endpoints into "not cached" (even per chunk inside one batch), so a
//! `false` proves nothing: only positives are stored. `unavailable` rows are
//! honoured when present, ready for a typed (WIT v2) answer.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use velvet_db::{CacheState, CacheStateRow, VelvetDb};
use velvet_plugins::{DebridCacheCheck, ResolvedPlayback};

use super::budget::Priority;
use crate::BrainState;

pub const READY_TTL: Duration = Duration::from_secs(6 * 3600);
pub const UNAVAILABLE_TTL: Duration = Duration::from_secs(30 * 60);
/// How long a cache check may wait for the debrid budget.
const CHECK_BUDGET_WAIT: Duration = Duration::from_secs(4);

/// What fresh rows already settle, and which hashes still need asking.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CachePlan {
    /// Normalized hash -> provider with a fresh `ready` row (load order wins).
    pub cached: HashMap<String, String>,
    /// Normalized hashes that every provider recently reported unavailable.
    pub known_uncached: HashSet<String>,
    pub ask: Vec<String>,
}

/// Decide from fresh rows alone. `providers` is the configured debrid list in
/// load order; rows for providers no longer configured are ignored.
pub fn plan(hashes: &[String], providers: &[String], fresh: &[CacheStateRow]) -> CachePlan {
    let mut ready: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut unavailable: HashMap<&str, HashSet<&str>> = HashMap::new();
    for row in fresh {
        let bucket = match row.state {
            CacheState::Ready => &mut ready,
            CacheState::Unavailable => &mut unavailable,
            CacheState::Pending | CacheState::Unknown => continue,
        };
        bucket
            .entry(row.info_hash.as_str())
            .or_default()
            .insert(row.provider_id.as_str());
    }
    let mut out = CachePlan::default();
    for hash in hashes {
        let hit = ready.get(hash.as_str()).and_then(|set| {
            providers
                .iter()
                .find(|provider| set.contains(provider.as_str()))
        });
        if let Some(provider) = hit {
            out.cached.insert(hash.clone(), provider.clone());
        } else if !providers.is_empty()
            && unavailable
                .get(hash.as_str())
                .is_some_and(|set| providers.iter().all(|p| set.contains(p.as_str())))
        {
            out.known_uncached.insert(hash.clone());
        } else {
            out.ask.push(hash.clone());
        }
    }
    out
}

/// Fold one live check into found hashes and the rows worth persisting.
pub fn absorb(
    check: &DebridCacheCheck,
    now: DateTime<Utc>,
) -> (HashMap<String, String>, Vec<CacheStateRow>) {
    let mut found: HashMap<String, String> = HashMap::new();
    let mut rows = Vec::new();
    let ready_until = now + chrono::Duration::from_std(READY_TTL).unwrap_or_default();
    for (provider, outcome) in &check.outcomes {
        let Ok(flags) = outcome else { continue };
        for (hash, _) in check
            .hashes
            .iter()
            .zip(flags)
            .filter(|(_, cached)| **cached)
        {
            found
                .entry(hash.clone())
                .or_insert_with(|| provider.clone());
            rows.push(CacheStateRow {
                provider_id: provider.clone(),
                info_hash: hash.clone(),
                state: CacheState::Ready,
                observed_at: now,
                expires_at: ready_until,
            });
        }
    }
    (found, rows)
}

/// Budget tokens for one cache check: plugins batch roughly 40 hashes per
/// upstream request.
pub fn check_cost(hashes: usize) -> f64 {
    (1 + hashes / 40).min(10) as f64
}

/// `info_hash -> debrid provider` for every cached hash, consulting fresh
/// `debrid_cache_state` rows first and asking the plugins only about the rest
/// (through the interactive debrid budget). Keys keep the caller's spelling.
pub async fn check_cached(state: &BrainState, hashes: &[String]) -> HashMap<String, String> {
    let providers = state.plugins.debrid_provider_ids();
    let mut originals: HashMap<String, String> = HashMap::new();
    let mut normalized = Vec::new();
    for hash in hashes {
        let n = super::normalize_hash(hash);
        if velvet_plugins::is_valid_info_hash(&n) && !originals.contains_key(&n) {
            originals.insert(n.clone(), hash.clone());
            normalized.push(n);
        }
    }
    if providers.is_empty() || normalized.is_empty() {
        return HashMap::new();
    }
    let now = Utc::now();
    let fresh = state
        .db
        .fresh_debrid_cache_states(&normalized, now)
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "debrid cache state lookup failed; asking providers");
            Vec::new()
        });
    let plan = plan(&normalized, &providers, &fresh);
    let mut cached = plan.cached;
    if !plan.ask.is_empty() {
        let names: Vec<&str> = providers.iter().map(String::as_str).collect();
        let deadline = tokio::time::Instant::now() + CHECK_BUDGET_WAIT;
        match state
            .preflight
            .budget
            .acquire(
                &names,
                Priority::Interactive,
                check_cost(plan.ask.len()),
                deadline,
            )
            .await
        {
            Ok(permit) => {
                let check = state
                    .plugins
                    .check_debrid_cache_by_provider(&plan.ask)
                    .await;
                drop(permit);
                for (provider, outcome) in &check.outcomes {
                    if let Err(err) = outcome {
                        tracing::warn!(plugin = %provider, error = %err, "debrid cache check failed");
                    }
                }
                let (found, rows) = absorb(&check, now);
                for (hash, provider) in found {
                    cached.entry(hash).or_insert(provider);
                }
                let prune = state.preflight.take_prune_slot();
                if !rows.is_empty() || prune {
                    let db = state.db.clone();
                    tokio::spawn(async move {
                        if !rows.is_empty()
                            && let Err(err) = db.upsert_debrid_cache_states(&rows).await
                        {
                            tracing::warn!(error = %err, "failed to store debrid cache state");
                        }
                        if prune && let Err(err) = db.prune_debrid_cache_states(Utc::now()).await {
                            tracing::debug!(error = %err, "failed to prune debrid cache state");
                        }
                    });
                }
            }
            Err(err) => tracing::warn!(error = %err, "debrid cache check skipped"),
        }
    }
    cached
        .into_iter()
        .filter_map(|(hash, provider)| Some((originals.get(&hash)?.clone(), provider)))
        .collect()
}

/// A successful resolve proves the hash is cached on that provider.
pub async fn mark_ready(db: &VelvetDb, provider: &str, info_hash: &str) {
    let now = Utc::now();
    let row = CacheStateRow {
        provider_id: provider.to_string(),
        info_hash: super::normalize_hash(info_hash),
        state: CacheState::Ready,
        observed_at: now,
        expires_at: now + chrono::Duration::from_std(READY_TTL).unwrap_or_default(),
    };
    if let Err(err) = db
        .upsert_debrid_cache_states(std::slice::from_ref(&row))
        .await
    {
        tracing::debug!(error = %err, "failed to refresh debrid cache state");
    }
}

/// A failed resolve drops `ready` rows observed before the attempt started, so
/// the next resolve asks the provider again. Newer observations survive.
pub async fn invalidate_ready(
    db: &VelvetDb,
    providers: &[String],
    info_hash: &str,
    started: DateTime<Utc>,
) {
    let hash = super::normalize_hash(info_hash);
    for provider in providers {
        // One guarded statement: a newer `ready` written meanwhile survives.
        if let Err(err) = db
            .delete_ready_debrid_cache_state_before(provider, &hash, started)
            .await
        {
            tracing::debug!(error = %err, "failed to clear debrid cache state");
        }
    }
}

// ---------------------------------------------------------------------------
// Shared play resolves
// ---------------------------------------------------------------------------

/// `(debrid id, hash, file index, season, episode)` exactly as the play request
/// resolves it.
pub type ResolveKey = (
    Option<String>,
    String,
    Option<u32>,
    Option<u16>,
    Option<u16>,
);

type Flight = Shared<BoxFuture<'static, Result<ResolvedPlayback, String>>>;

enum Slot {
    InFlight(u64, Flight),
    Done(ResolvedPlayback, std::time::Instant),
}

/// Single-flight memo for debrid play resolves. A second play of the same file
/// (a double press, an automatic retry) joins the resolve already running or
/// reuses its result for a couple of minutes. Errors are never memoized.
#[derive(Default)]
pub struct ResolveMemo {
    slots: Mutex<HashMap<ResolveKey, Slot>>,
    next_flight: Mutex<u64>,
}

pub const RESOLVE_REUSE: Duration = Duration::from_secs(120);
const MEMO_CAPACITY: usize = 256;

impl ResolveMemo {
    /// Resolve once per key. The flight runs on its own task, so a play whose
    /// caller disconnects still finishes (and releases its debrid permit)
    /// instead of sitting suspended in the memo.
    pub async fn resolve<F, Fut>(
        &self,
        key: ResolveKey,
        start: F,
    ) -> Result<ResolvedPlayback, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ResolvedPlayback, String>> + Send + 'static,
    {
        let (id, flight) = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            match slots.get(&key) {
                Some(Slot::Done(playback, at)) if at.elapsed() < RESOLVE_REUSE => {
                    return Ok(playback.clone());
                }
                Some(Slot::InFlight(id, flight)) if flight.peek().is_none_or(Result::is_ok) => {
                    (*id, flight.clone())
                }
                _ => {
                    if slots.len() >= MEMO_CAPACITY {
                        slots.retain(|_, slot| match slot {
                            Slot::Done(_, at) => at.elapsed() < RESOLVE_REUSE,
                            // A finished flight nobody collected is stale too.
                            Slot::InFlight(_, flight) => flight.peek().is_none(),
                        });
                    }
                    let id = {
                        let mut next = self.next_flight.lock().unwrap_or_else(|e| e.into_inner());
                        *next += 1;
                        *next
                    };
                    let task = tokio::spawn(start());
                    let flight = async move {
                        task.await
                            .unwrap_or_else(|err| Err(format!("resolve task failed: {err}")))
                    }
                    .boxed()
                    .shared();
                    slots.insert(key.clone(), Slot::InFlight(id, flight.clone()));
                    (id, flight)
                }
            }
        };
        let result = flight.await;
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(slots.get(&key), Some(Slot::InFlight(current, _)) if *current == id) {
            match &result {
                Ok(playback) => {
                    slots.insert(key, Slot::Done(playback.clone(), std::time::Instant::now()));
                }
                Err(_) => {
                    slots.remove(&key);
                }
            }
        }
        result
    }

    /// Forget every memoized resolve (credentials changed).
    pub fn clear(&self) {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}
