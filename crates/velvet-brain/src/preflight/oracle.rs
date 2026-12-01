//! Debrid cache truth and shared play resolves.
//!
//! `debrid_cache_state` remembers definitive per-provider cache answers:
//! `ready` for 6 hours, `unavailable` for 30 minutes. A `velvet:provider@0.1.0`
//! plugin answers with plain booleans and folds rate limits, timeouts and
//! disabled endpoints into "not cached", so its `false` proves nothing and is
//! never stored. A `@0.2.0` plugin answers with a typed state, and only its
//! `unavailable` (which the ABI defines as definitive) is stored as a miss.
//!
//! Hashes already in the user's own debrid cloud come from the separate,
//! in-memory account snapshot ([`super::accounts`]): they answer "cached on
//! that provider" for this check but are never written here.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use velvet_db::{CacheState, CacheStateRow, VelvetDb};
use velvet_plugins::{CacheAnswer, DebridCacheCheck, DebridFailure, ResolvedPlayback};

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

/// Fold one live check into found hashes and the rows worth persisting:
/// `ready` answers (6 h) and typed `unavailable` answers (30 min). `pending`
/// and `unknown` prove nothing and are not stored.
pub fn absorb(
    check: &DebridCacheCheck,
    now: DateTime<Utc>,
) -> (HashMap<String, String>, Vec<CacheStateRow>) {
    let mut found: HashMap<String, String> = HashMap::new();
    let mut rows = Vec::new();
    let ready_until = now + chrono::Duration::from_std(READY_TTL).unwrap_or_default();
    let unavailable_until = now + chrono::Duration::from_std(UNAVAILABLE_TTL).unwrap_or_default();
    for (provider, outcome) in &check.outcomes {
        let Ok(answers) = outcome else { continue };
        for (hash, answer) in check.hashes.iter().zip(answers) {
            let (state, expires_at) = match answer {
                CacheAnswer::Ready => {
                    found.entry(hash.clone()).or_insert_with(|| provider.clone());
                    (CacheState::Ready, ready_until)
                }
                CacheAnswer::Unavailable => (CacheState::Unavailable, unavailable_until),
                CacheAnswer::Pending | CacheAnswer::Unknown => continue,
            };
            rows.push(CacheStateRow {
                provider_id: provider.clone(),
                info_hash: hash.clone(),
                state,
                observed_at: now,
                expires_at,
            });
        }
    }
    (found, rows)
}

/// Budget tokens for one cache check: exactly the upstream requests the
/// plugin host allows it (one per 40 hashes, plus one, at most ten).
pub fn check_cost(hashes: usize) -> f64 {
    velvet_plugins::check_cache_allowance(hashes) as f64
}

/// The hashes of `ask` that `provider` itself has no fresh answer for, so a
/// provider whose `unavailable` is still fresh isn't asked again because
/// another provider is unsure.
pub fn asks_for(provider: &str, ask: &[String], fresh: &[CacheStateRow]) -> Vec<String> {
    let answered: HashSet<&str> = fresh
        .iter()
        .filter(|row| row.provider_id == provider && matches!(row.state, CacheState::Ready | CacheState::Unavailable))
        .map(|row| row.info_hash.as_str())
        .collect();
    ask.iter().filter(|hash| !answered.contains(hash.as_str())).cloned().collect()
}

/// A newer `unknown` marker (what a failed play writes) for `(provider,
/// hash)` than `since`: an account positive older than it is stale.
fn tombstoned(fresh: &[CacheStateRow], provider: &str, hash: &str, since: DateTime<Utc>) -> bool {
    fresh.iter().any(|row| {
        row.provider_id == provider && row.info_hash == hash && row.state == CacheState::Unknown && row.observed_at >= since
    })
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
    let mut plan = plan(&normalized, &providers, &fresh);
    // Hashes already in the user's own clouds (fresh, generation-fenced,
    // positive-only snapshots) are cached on that provider for this check.
    let generation = state.plugins.credential_generation();
    let accounts = &state.preflight.accounts;
    plan.ask.retain(|hash| {
        // Snapshots are keyed by canonical hex; rows keep the caller's spelling.
        let canonical = velvet_plugins::canonical_info_hash(hash).unwrap_or_else(|| hash.clone());
        for provider in &providers {
            let Some(since) = accounts.ready_since(provider, &canonical, generation, now) else { continue };
            if tombstoned(&fresh, provider, hash, since) {
                accounts.invalidate(provider, &canonical, generation, now);
                continue;
            }
            plan.cached.insert(hash.clone(), provider.clone());
            return false;
        }
        true
    });
    refresh_accounts(state, &providers, generation, now);
    let mut cached = plan.cached;
    if !plan.ask.is_empty() {
        // Each provider is asked under its own budget, in bounded batches,
        // only for hashes it has no fresh answer for, so a rate-limited
        // provider only delays its own answers.
        let checks = providers.iter().map(|provider| {
            let ask = asks_for(provider, &plan.ask, &fresh);
            async move { check_provider(state, provider, &ask, now).await }
        });
        let mut rows = Vec::new();
        // `join_all` keeps provider (load) order, so the first provider wins.
        for (found, provider_rows) in futures::future::join_all(checks).await {
            rows.extend(provider_rows);
            for (hash, provider) in found {
                cached.entry(hash).or_insert(provider);
            }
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
    cached
        .into_iter()
        .filter_map(|(hash, provider)| Some((originals.get(&hash)?.clone(), provider)))
        .collect()
}

/// Start a detached account refresh tick for every provider that offers
/// account hashes and whose snapshot is stale. Never awaited.
fn refresh_accounts(state: &BrainState, providers: &[String], generation: u64, now: DateTime<Utc>) {
    for provider in providers {
        if !state.plugins.debrid_capabilities(provider).is_some_and(|caps| caps.account_hashes) {
            continue;
        }
        let Some(tick) = state.preflight.accounts.claim(provider, generation, now) else { continue };
        tokio::spawn(super::accounts::refresh(
            state.plugins.clone(),
            state.preflight.budget.clone(),
            state.preflight.accounts.clone(),
            provider.clone(),
            generation,
            tick,
        ));
    }
}

/// Hashes per cache-check call: about four upstream requests per batch.
const CHECK_BATCH: usize = 160;

/// One provider's answers for `hashes`, batch by batch, each batch under the
/// interactive budget for that provider alone.
async fn check_provider(
    state: &BrainState,
    provider: &str,
    hashes: &[String],
    now: DateTime<Utc>,
) -> (HashMap<String, String>, Vec<CacheStateRow>) {
    let mut found = HashMap::new();
    let mut rows = Vec::new();
    let scope = [provider.to_string()];
    let deadline = tokio::time::Instant::now() + CHECK_BUDGET_WAIT;
    if hashes.is_empty() {
        return (found, rows);
    }
    for batch in hashes.chunks(CHECK_BATCH) {
        let permit = match state
            .preflight
            .budget
            .acquire(
                &[provider],
                Priority::Interactive,
                check_cost(batch.len()),
                deadline,
            )
            .await
        {
            Ok(permit) => permit,
            Err(err) => {
                tracing::debug!(plugin = provider, error = %err, "debrid cache check skipped");
                break;
            }
        };
        let check = state
            .plugins
            .check_debrid_cache_with(Some(&scope), batch)
            .await;
        // One cooldown per provider, installed before the permit refunds and
        // wakes waiters: the upstream's own Retry-After (a 429, or a 503 with
        // a wait), else the plugin's typed delay, else the default; a v1
        // plugin that only words its limit gets the default.
        for (id, outcome) in &check.outcomes {
            let meter = check.meters.iter().find(|(m, _)| m == id).map(|(_, m)| *m).unwrap_or_default();
            let typed = match outcome {
                Err(DebridFailure::RateLimited { retry_after }) => Some(*retry_after),
                _ => None,
            };
            let worded = matches!(outcome, Err(DebridFailure::Upstream(text) | DebridFailure::Host(text)) if {
                let lower = text.to_ascii_lowercase();
                lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests")
            });
            if let Err(err) = outcome {
                tracing::warn!(plugin = %id, error = %err, "debrid cache check failed");
            }
            if meter.rate_limited || typed.is_some() || worded {
                let said = match outcome {
                    Err(DebridFailure::Upstream(text) | DebridFailure::Host(text)) => {
                        velvet_plugins::retry_after_from_message(text)
                    }
                    _ => None,
                };
                let wait = meter.retry_after.or(typed.flatten()).or(said).unwrap_or(Duration::from_secs(30));
                state.preflight.budget.penalize(id, wait);
            }
        }
        // Unused prepaid requests go back to this provider's bucket.
        let used = check.meters.iter().map(|(_, m)| m.requests).sum::<u32>();
        permit.settle(used as f64);
        let (batch_found, batch_rows) = absorb(&check, now);
        found.extend(batch_found);
        rows.extend(batch_rows);
    }
    (found, rows)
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
    // An `unknown` marker observed at the failed play's start replaces any
    // older `ready` row and, because writes are newest-wins, also rejects a
    // slower check's positive observed before it; a newer observation stays.
    let hash = super::normalize_hash(info_hash);
    let rows: Vec<CacheStateRow> = providers
        .iter()
        .map(|provider| CacheStateRow {
            provider_id: provider.clone(),
            info_hash: hash.clone(),
            state: CacheState::Unknown,
            observed_at: started,
            expires_at: started + chrono::Duration::from_std(READY_TTL).unwrap_or_default(),
        })
        .collect();
    if let Err(err) = db.upsert_debrid_cache_states(&rows).await {
        tracing::debug!(error = %err, "failed to mark debrid cache state unknown");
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
    slots: std::sync::Arc<Mutex<HashMap<ResolveKey, Slot>>>,
    next_flight: Mutex<u64>,
}

pub const RESOLVE_REUSE: Duration = Duration::from_secs(120);

/// A resolved link that expires within a minute is never reused.
fn link_expiring(playback: &ResolvedPlayback) -> bool {
    playback.expires_at_epoch.is_some_and(|expires| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        now + 60 >= expires
    })
}
const MEMO_CAPACITY: usize = 256;

impl ResolveMemo {
    /// Resolve once per key. The flight runs on its own task, which publishes
    /// its result (or drops its slot) as soon as it finishes: a play whose
    /// caller disconnects still completes, releases its debrid permit, and
    /// never leaves a stale link behind for a much later caller.
    pub async fn resolve<F, Fut>(
        &self,
        key: ResolveKey,
        start: F,
    ) -> Result<ResolvedPlayback, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ResolvedPlayback, String>> + Send + 'static,
    {
        let flight = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            match slots.get(&key) {
                Some(Slot::Done(playback, at)) if at.elapsed() < RESOLVE_REUSE && !link_expiring(playback) => {
                    return Ok(playback.clone());
                }
                Some(Slot::InFlight(_, flight)) => flight.clone(),
                _ => {
                    if slots.len() >= MEMO_CAPACITY {
                        slots.retain(|_, slot| match slot {
                            Slot::Done(_, at) => at.elapsed() < RESOLVE_REUSE,
                            Slot::InFlight(..) => true,
                        });
                    }
                    let id = {
                        let mut next = self.next_flight.lock().unwrap_or_else(|e| e.into_inner());
                        *next += 1;
                        *next
                    };
                    let work = start();
                    let owner = self.slots.clone();
                    let owner_key = key.clone();
                    let task = tokio::spawn(async move {
                        let result = work.await;
                        let mut slots = owner.lock().unwrap_or_else(|e| e.into_inner());
                        if matches!(slots.get(&owner_key), Some(Slot::InFlight(current, _)) if *current == id)
                        {
                            match &result {
                                Ok(playback) => {
                                    slots.insert(
                                        owner_key,
                                        Slot::Done(playback.clone(), std::time::Instant::now()),
                                    );
                                }
                                Err(_) => {
                                    slots.remove(&owner_key);
                                }
                            }
                        }
                        result
                    });
                    let flight = async move {
                        task.await
                            .unwrap_or_else(|err| Err(format!("resolve task failed: {err}")))
                    }
                    .boxed()
                    .shared();
                    slots.insert(key.clone(), Slot::InFlight(id, flight.clone()));
                    flight
                }
            }
        };
        let result = flight.await;
        if result.is_err() {
            // A panicked task never reached its own cleanup.
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(Slot::InFlight(_, current)) = slots.get(&key)
                && current.peek().is_some_and(Result::is_err)
            {
                slots.remove(&key);
            }
        }
        result
    }

    /// Forget every memoized resolve (credentials changed).
    pub fn clear(&self) {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}
