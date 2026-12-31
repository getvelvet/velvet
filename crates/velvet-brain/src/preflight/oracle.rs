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

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use velvet_db::{CacheState, CacheStateRow, VelvetDb};
use velvet_plugins::{
    CacheAnswer, DebridCacheCheck, DebridFailure, PluginHost, ResolvedPlayback, canonical_info_hash,
};

use super::budget::Priority;
use crate::BrainState;

pub const READY_TTL: Duration = Duration::from_secs(6 * 3600);
pub const UNAVAILABLE_TTL: Duration = Duration::from_secs(30 * 60);
/// How long a cache check may wait for the debrid budget.
const CHECK_BUDGET_WAIT: Duration = Duration::from_millis(250);
const CHECK_PHASE: Duration = Duration::from_secs(5);
const SLOW: Duration = Duration::from_millis(1500);

/// Rows have no account identity. Give the whole table one owner and
/// serialize its handoff with every read and detached write. The provider
/// counter is process-local, so even generation zero starts cold. Never
/// hold this gate while asking a provider or waiting for Radar publication.
#[derive(Clone)]
pub(crate) struct CacheStore {
    db: VelvetDb,
    plugins: PluginHost,
    owner: Arc<tokio::sync::Mutex<Option<u64>>>,
}

impl CacheStore {
    pub(crate) async fn open(db: &VelvetDb, plugins: &PluginHost) -> Self {
        let store = Self {
            db: db.clone(),
            plugins: plugins.clone(),
            owner: Arc::default(),
        };
        if let Err(err) = store.enter(plugins.provider_generation()).await {
            tracing::warn!(error = %err, "debrid cache reset deferred");
        }
        store
    }

    async fn enter(
        &self,
        generation: u64,
    ) -> anyhow::Result<tokio::sync::MutexGuard<'_, Option<u64>>> {
        let mut owner = self.owner.lock().await;
        anyhow::ensure!(
            generation == self.plugins.provider_generation(),
            "supplier set changed"
        );
        if *owner != Some(generation) {
            self.db.clear_debrid_cache_states().await?;
            *owner = Some(generation);
            anyhow::ensure!(
                generation == self.plugins.provider_generation(),
                "supplier set changed"
            );
        }
        Ok(owner)
    }

    pub(crate) async fn fresh(
        &self,
        generation: u64,
        hashes: &[String],
        now: DateTime<Utc>,
    ) -> anyhow::Result<Vec<CacheStateRow>> {
        let _owner = self.enter(generation).await?;
        let fresh = self.db.fresh_debrid_cache_states(hashes, now).await?;
        anyhow::ensure!(
            generation == self.plugins.provider_generation(),
            "supplier set changed"
        );
        Ok(fresh)
    }

    fn store(&self, generation: u64, rows: Vec<CacheStateRow>, prune: bool) {
        if rows.is_empty() && !prune {
            return;
        }
        let cache = self.clone();
        tokio::spawn(async move {
            let Ok(_owner) = cache.enter(generation).await else {
                return;
            };
            if !rows.is_empty()
                && let Err(err) = cache.db.upsert_debrid_cache_states(&rows).await
            {
                tracing::warn!(error = %err, "failed to store debrid cache state");
            }
            if prune && let Err(err) = cache.db.prune_debrid_cache_states(Utc::now()).await {
                tracing::debug!(error = %err, "failed to prune debrid cache state");
            }
        });
    }

    pub(crate) fn note_play(
        &self,
        generation: u64,
        provider: &str,
        hash: &str,
        failed_at: Option<DateTime<Utc>>,
    ) {
        self.store(generation, vec![play_row(provider, hash, failed_at)], false);
    }
}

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
    if hashes.is_empty() || providers.is_empty() || fresh.is_empty() {
        return CachePlan {
            ask: hashes.to_vec(),
            ..CachePlan::default()
        };
    }
    if providers.len() > u64::BITS as usize {
        return plan_many_providers(hashes, providers, fresh);
    }
    let positions: HashMap<&str, u64> = if providers.len() > 8 {
        let mut positions = HashMap::with_capacity(providers.len());
        for (i, provider) in providers.iter().enumerate() {
            *positions.entry(provider.as_str()).or_insert(0) |= 1u64 << i;
        }
        positions
    } else {
        HashMap::new()
    };
    let all = u64::MAX >> (u64::BITS as usize - providers.len());
    let mut known: HashMap<&str, (u64, u64)> = HashMap::with_capacity(hashes.len());
    for row in fresh {
        if !matches!(row.state, CacheState::Ready | CacheState::Unavailable) {
            continue;
        }
        let bits = if positions.is_empty() {
            providers.iter().zip(0..).fold(0, |bits, (p, i)| {
                bits | (u64::from(p == &row.provider_id) << i)
            })
        } else {
            positions
                .get(row.provider_id.as_str())
                .copied()
                .unwrap_or(0)
        };
        if bits != 0 {
            let (ready, unavailable) = known.entry(row.info_hash.as_str()).or_default();
            match row.state {
                CacheState::Ready => *ready |= bits,
                CacheState::Unavailable => *unavailable |= bits,
                _ => unreachable!(),
            }
        }
    }
    let mut out = CachePlan {
        cached: HashMap::with_capacity(known.len().min(hashes.len())),
        ..CachePlan::default()
    };
    for hash in hashes {
        match known.get(hash.as_str()).copied() {
            Some((ready, _)) if ready != 0 => {
                out.cached.insert(
                    hash.clone(),
                    providers[ready.trailing_zeros() as usize].clone(),
                );
            }
            Some((_, unavailable)) if unavailable == all => {
                out.known_uncached.insert(hash.clone());
            }
            _ => out.ask.push(hash.clone()),
        }
    }
    out
}

fn plan_many_providers(
    hashes: &[String],
    providers: &[String],
    fresh: &[CacheStateRow],
) -> CachePlan {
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
/// and `unknown` prove nothing and are not stored. After a partial rate
/// limit only positives can be trusted, never a loss.
pub fn absorb(
    check: &DebridCacheCheck,
    now: DateTime<Utc>,
) -> (HashMap<String, String>, Vec<CacheStateRow>) {
    let mut found = HashMap::<&str, &str>::with_capacity(check.hashes.len());
    let mut rows = Vec::with_capacity(check.hashes.len());
    let ready_until = now + chrono::Duration::from_std(READY_TTL).unwrap_or_default();
    let unavailable_until = now + chrono::Duration::from_std(UNAVAILABLE_TTL).unwrap_or_default();
    for (provider, outcome) in &check.outcomes {
        let Ok(answers) = outcome else { continue };
        let meter = check
            .meters
            .iter()
            .find(|(id, _)| id == provider)
            .map(|(_, meter)| *meter)
            .unwrap_or_default();
        // A later 429/503 can leave earlier chunks answered. The host also
        // counts any subsequent attempts it blocks as refusals. A limit on
        // the first request leaves no earlier answers to keep.
        if answers.len() != check.hashes.len()
            || (meter.failure.is_some() && !meter.rate_limited)
            || meter.monthly_limit
            || meter.mutation_blocked
            || (meter.rate_limited && meter.requests < 2)
            || (!meter.rate_limited && meter.refused != 0)
        {
            continue;
        }
        for (hash, answer) in check.hashes.iter().zip(answers) {
            let (state, expires_at) = match answer {
                CacheAnswer::Ready => {
                    found.entry(hash).or_insert(provider);
                    (CacheState::Ready, ready_until)
                }
                CacheAnswer::Unavailable if !meter.rate_limited => {
                    (CacheState::Unavailable, unavailable_until)
                }
                CacheAnswer::Unavailable | CacheAnswer::Pending | CacheAnswer::Unknown => continue,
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
    (
        found
            .into_iter()
            .map(|(hash, provider)| (hash.to_owned(), provider.to_owned()))
            .collect(),
        rows,
    )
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
    if ask.is_empty() {
        return Vec::new();
    }
    let answered: HashSet<&str> = fresh
        .iter()
        .filter(|row| {
            row.provider_id == provider
                && matches!(row.state, CacheState::Ready | CacheState::Unavailable)
        })
        .map(|row| row.info_hash.as_str())
        .collect();
    ask.iter()
        .filter(|hash| !answered.contains(hash.as_str()))
        .cloned()
        .collect()
}

/// Index the newest failure marker per provider and hash. Account positives
/// observed at or before a marker are stale.
fn tombstones(fresh: &[CacheStateRow]) -> HashMap<(&str, &str), DateTime<Utc>> {
    let mut tombstones = HashMap::new();
    for row in fresh.iter().filter(|row| row.state == CacheState::Unknown) {
        let latest = tombstones
            .entry((row.provider_id.as_str(), row.info_hash.as_str()))
            .or_insert(row.observed_at);
        *latest = (*latest).max(row.observed_at);
    }
    tombstones
}

/// Speculative work is shed when it cannot use the unreserved budget.
#[derive(Debug)]
pub(crate) struct SpeculativeDebridDenied;

impl std::fmt::Display for SpeculativeDebridDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("speculative debrid budget unavailable")
    }
}

impl std::error::Error for SpeculativeDebridDenied {}

/// `info_hash -> debrid provider` for every cached hash, consulting fresh
/// `debrid_cache_state` rows first and asking the plugins only about the rest
/// (through the interactive debrid budget). Keys keep the caller's spelling.
pub async fn check_cached(state: &BrainState, hashes: &[String]) -> HashMap<String, String> {
    check_cached_for(state, hashes, Priority::Interactive, &HashSet::new())
        .await
        .unwrap_or_default()
        .cached
}

#[derive(Default)]
pub(crate) struct CacheCheckReport {
    pub cached: HashMap<String, String>,
    pub failures: Vec<velvet_proto::ProviderIssue>,
}
#[derive(Default)]
struct BatchResult {
    found: HashMap<String, String>,
    rows: Vec<CacheStateRow>,
    failure: Option<&'static str>,
    denied: bool,
    retry: Option<u64>,
}

pub(crate) async fn check_cached_for(
    state: &BrainState,
    hashes: &[String],
    priority: Priority,
    eligible: &HashSet<String>,
) -> Result<CacheCheckReport, SpeculativeDebridDenied> {
    let generation = state.plugins.provider_generation();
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
        return Ok(CacheCheckReport::default());
    }
    let now = Utc::now();
    let fresh = state
        .debrid_cache
        .fresh(generation, &normalized, now)
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "debrid cache state lookup failed; asking providers");
            Vec::new()
        });
    if generation != state.plugins.provider_generation() {
        return Ok(CacheCheckReport::default());
    }
    let mut plan = plan(&normalized, &providers, &fresh);
    // Hashes already in the user's own clouds (fresh, generation-fenced,
    // positive-only snapshots) are cached on that provider for this check.
    let accounts = &state.preflight.accounts;
    let tombstones = tombstones(&fresh);
    plan.ask.retain(|hash| {
        // Snapshots are keyed by canonical hex; rows keep the caller's spelling.
        let canonical = velvet_plugins::canonical_info_hash(hash).unwrap_or_else(|| hash.clone());
        for provider in &providers {
            let Some(since) = accounts.ready_since(provider, &canonical, generation, now) else {
                continue;
            };
            if tombstones
                .get(&(provider.as_str(), hash.as_str()))
                .is_some_and(|at| *at >= since)
            {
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
    let mut failures = Vec::new();
    let mut denied = false;
    let deadline = tokio::time::Instant::now() + CHECK_PHASE;
    if !plan.ask.is_empty() {
        // Each provider is asked under its own budget, in bounded batches,
        // only for hashes it has no fresh answer for, so a rate-limited
        // provider only delays its own answers.
        let checks = providers.iter().map(|provider| {
            let ask = asks_for(provider, &plan.ask, &fresh);
            async move {
                check_provider(
                    state, provider, &ask, priority, generation, deadline, eligible,
                )
                .await
            }
        });
        let mut rows = Vec::new();
        // A shed speculative call must not discard its healthy siblings.
        for (id, out) in providers
            .iter()
            .zip(futures::future::join_all(checks).await)
        {
            denied |= out.denied;
            if let Some(reason) = out.failure {
                failures.push(velvet_proto::ProviderIssue {
                    provider: crate::provider_health::public_id(id).into(),
                    reason: reason.into(),
                    retry_after_secs: out.retry,
                });
            }
            rows.extend(out.rows);
            for (hash, provider) in out.found {
                cached.entry(hash).or_insert(provider);
            }
        }
        if generation != state.plugins.provider_generation() {
            return Ok(CacheCheckReport::default());
        }
        let losses = unavailable_sources(&rows);
        if !losses.is_empty() {
            state.radar_sources_lost(generation, losses).await;
        }
        state
            .debrid_cache
            .store(generation, rows, state.preflight.take_prune_slot());
    }
    if generation != state.plugins.provider_generation() {
        return Ok(CacheCheckReport::default());
    }
    finish_checks(cached, failures, denied, &originals)
}

fn finish_checks(
    cached: HashMap<String, String>,
    failures: Vec<velvet_proto::ProviderIssue>,
    denied: bool,
    originals: &HashMap<String, String>,
) -> Result<CacheCheckReport, SpeculativeDebridDenied> {
    if denied && cached.is_empty() {
        return Err(SpeculativeDebridDenied);
    }
    Ok(CacheCheckReport {
        failures,
        cached: cached
            .into_iter()
            .filter_map(|(hash, provider)| Some((originals.get(&hash)?.clone(), provider)))
            .collect(),
    })
}

#[test]
fn a_shed_background_check_preserves_usable_sibling_hits() {
    let failures = vec![velvet_proto::ProviderIssue {
        provider: "torbox".into(),
        reason: "check_incomplete".into(),
        retry_after_secs: None,
    }];
    let originals = HashMap::from([("abc".into(), "ABC".into())]);
    assert!(finish_checks(HashMap::new(), failures.clone(), true, &originals).is_err());
    let report = finish_checks(
        HashMap::from([("abc".into(), "premiumize".into())]),
        failures,
        true,
        &originals,
    )
    .unwrap();
    assert_eq!(report.cached["ABC"], "premiumize");
    assert_eq!(report.failures[0].reason, "check_incomplete");
}

/// Start a detached account refresh tick for every provider that offers
/// account hashes and whose snapshot is stale. Never awaited.
fn refresh_accounts(state: &BrainState, providers: &[String], generation: u64, now: DateTime<Utc>) {
    for provider in providers {
        if !state
            .plugins
            .debrid_capabilities(provider)
            .is_some_and(|caps| caps.account_hashes)
        {
            continue;
        }
        let Some(tick) = state.preflight.accounts.claim(provider, generation, now) else {
            continue;
        };
        let refresher = (provider == "realdebrid").then(|| state.realdebrid_refresher());
        tokio::spawn(super::accounts::refresh(
            state.plugins.clone(),
            state.preflight.budget.clone(),
            state.preflight.accounts.clone(),
            provider.clone(),
            generation,
            tick,
            refresher,
        ));
    }
}

#[test]
fn a_check_batch_matches_one_provider_request() {
    assert_eq!(batch_size("realdebrid"), 40);
    assert_eq!(batch_size("premiumize"), 100);
    assert_eq!(batch_size("torbox"), 80);
    assert_eq!(batch_size("future"), 39);
}

fn batch_size(provider: &str) -> usize {
    match provider {
        "realdebrid" => 40,
        "torbox" => 80,
        "premiumize" => 100,
        _ => 39,
    }
}

async fn check_provider(
    state: &BrainState,
    provider: &str,
    hashes: &[String],
    priority: Priority,
    generation: u64,
    deadline: tokio::time::Instant,
    eligible: &HashSet<String>,
) -> BatchResult {
    use tokio::time::Instant;
    let mut result = BatchResult::default();
    let scope = [provider.to_owned()];
    if provider == "realdebrid" {
        let _ = tokio::time::timeout_at(
            deadline,
            state.refresh_realdebrid_token_if_needed(
                crate::setup::RealDebridRefreshTrigger::OnDemand,
            ),
        )
        .await;
    }
    let mut auth_retried = false;
    let mut batches = hashes.chunks(batch_size(provider)).peekable();
    while let Some(batch) = batches.next() {
        let now = Instant::now();
        if deadline.saturating_duration_since(now) < Duration::from_millis(500) {
            result.failure = Some("check_incomplete");
            break;
        }
        let acquire_by = match priority {
            Priority::Interactive => (now + CHECK_BUDGET_WAIT).min(deadline),
            Priority::Background => now,
        };
        let Ok(permit) = state
            .preflight
            .budget
            .acquire(&[provider], priority, check_cost(batch.len()), acquire_by)
            .await
        else {
            result.denied = priority == Priority::Background;
            result.failure = Some("check_incomplete");
            break;
        };
        let mut permit = Some(permit);
        let started = Instant::now();
        if generation != state.plugins.provider_generation() || started >= deadline {
            if let Some(p) = permit.take() {
                p.settle(0.);
            }
            result.failure = Some("check_incomplete");
            break;
        }
        let rd_token_before = (provider == "realdebrid" && !auth_retried)
            .then(|| state.realdebrid_oauth_access_token())
            .flatten();
        let mut check = state
            .plugins
            .check_debrid_cache_until(Some(&scope), batch, deadline)
            .await;
        let mut used = check.meters.iter().map(|(_, m)| m.requests).sum::<u32>();
        if generation != state.plugins.provider_generation() {
            if let Some(p) = permit.take() {
                p.settle(f64::from(used));
            }
            break;
        }
        let rd_auth_failed = provider == "realdebrid"
            && check.outcomes.iter().any(|(id, outcome)| {
                let meter = check
                    .meters
                    .iter()
                    .find(|(m, _)| m == id)
                    .map(|(_, m)| *m)
                    .unwrap_or_default();
                crate::setup::is_realdebrid_auth_failure(id, outcome.as_ref().err(), &meter)
            });
        if rd_auth_failed && let Some(failed_token) = rd_token_before {
            auth_retried = true;
            if let Some(p) = permit.take() {
                p.settle(f64::from(used));
            }
            let refreshed = tokio::time::timeout_at(
                deadline,
                state.refresh_realdebrid_token_if_needed(
                    crate::setup::RealDebridRefreshTrigger::Forced(&failed_token),
                ),
            )
            .await;
            if generation != state.plugins.provider_generation() {
                break;
            }
            match refreshed {
                Err(_) => {
                    // Waiter timed out while the detached rotation continues;
                    // do not report the stale pre-rotation 401 as auth_failed.
                    result.failure = Some("check_incomplete");
                    break;
                }
                Ok(Some(new_token)) if new_token != failed_token => {
                    let retry_now = Instant::now();
                    if deadline.saturating_duration_since(retry_now) < Duration::from_millis(500) {
                        result.failure = Some("check_incomplete");
                        break;
                    }
                    let retry_by = match priority {
                        Priority::Interactive => (retry_now + CHECK_BUDGET_WAIT).min(deadline),
                        Priority::Background => retry_now,
                    };
                    let Ok(retry_permit) = state
                        .preflight
                        .budget
                        .acquire(&[provider], priority, check_cost(batch.len()), retry_by)
                        .await
                    else {
                        result.denied = priority == Priority::Background;
                        result.failure = Some("check_incomplete");
                        break;
                    };
                    permit = Some(retry_permit);
                    if generation != state.plugins.provider_generation()
                        || Instant::now() >= deadline
                    {
                        if let Some(p) = permit.take() {
                            p.settle(0.);
                        }
                        result.failure = Some("check_incomplete");
                        break;
                    }
                    check = state
                        .plugins
                        .check_debrid_cache_until(Some(&scope), batch, deadline)
                        .await;
                    used = check.meters.iter().map(|(_, m)| m.requests).sum::<u32>();
                    if generation != state.plugins.provider_generation() {
                        if let Some(p) = permit.take() {
                            p.settle(f64::from(used));
                        }
                        break;
                    }
                }
                Ok(_) => {}
            }
        }
        // One cooldown per provider, installed before the permit refunds and
        // wakes waiters: the upstream's own Retry-After (a 429, or a 503 with
        // a wait), else the plugin's typed delay, else the default; a v1
        // plugin that only words its limit gets the default.
        for (id, outcome) in &check.outcomes {
            let meter = check
                .meters
                .iter()
                .find(|(m, _)| m == id)
                .map(|(_, m)| *m)
                .unwrap_or_default();
            let typed = match outcome {
                Err(DebridFailure::RateLimited { retry_after }) => Some(*retry_after),
                _ => None,
            };
            let worded = matches!(outcome, Err(DebridFailure::Upstream(text) | DebridFailure::Host(text)) if {
                let lower = text.to_ascii_lowercase();
                lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests")
            });
            result.failure = crate::provider_health::failure_reason(meter, outcome.as_ref().err());
            if matches!(
                result.failure,
                Some("auth_failed" | "degraded" | "check_incomplete")
            ) && !matches!(
                meter.failure,
                Some(velvet_plugins::FetchFailure::Busy | velvet_plugins::FetchFailure::Policy)
            ) && meter.requests > 0
            {
                result.failure = match state.health.snapshot(id).0.state {
                    velvet_proto::HealthState::Expired => Some("expired"),
                    velvet_proto::HealthState::QuotaExceeded => Some("quota_exceeded"),
                    _ => result.failure,
                };
            }
            if let Some(reason) = result.failure {
                tracing::warn!(
                    provider = crate::provider_health::public_id(id),
                    reason,
                    "debrid cache check incomplete"
                );
            }
            if meter.rate_limited || typed.is_some() || worded {
                let said = match outcome {
                    Err(DebridFailure::Upstream(text) | DebridFailure::Host(text)) => {
                        velvet_plugins::retry_after_from_message(text)
                    }
                    _ => None,
                };
                let wait = meter
                    .retry_after
                    .or(typed.flatten())
                    .or(said)
                    .unwrap_or(Duration::from_secs(30));
                state.preflight.budget.penalize(id, wait);
                result.retry = Some(wait.as_secs());
                if !meter.monthly_limit {
                    result.failure = Some("rate_limited");
                }
            }
        }
        // Unused prepaid requests go back to this provider's bucket.
        if let Some(p) = permit.take() {
            p.settle(f64::from(used));
        }
        if check.outcomes.is_empty() {
            result.failure = Some("check_incomplete");
        }
        let (found, rows) = absorb(&check, Utc::now());
        let playable = found.keys().any(|h| eligible.contains(h));
        result.found.extend(found);
        result.rows.extend(rows);
        if result.failure.is_some() {
            break;
        }
        if check.meters.iter().any(|(_, meter)| meter.unavailable) {
            break;
        }
        if batches.peek().is_some() {
            if started.elapsed() >= SLOW && playable {
                result.failure = Some("slow");
                break;
            }
            if provider != "realdebrid"
                && check.outcomes.iter().all(|(_, answers)| {
                    answers
                        .as_ref()
                        .is_ok_and(|a| a.iter().all(|v| matches!(v, CacheAnswer::Unknown)))
                })
            {
                result.failure = Some("check_incomplete");
                break;
            }
        }
    }
    result
}

/// Cache-state keys retain the caller's spelling. Source identities, account
/// references and file selections use one canonical hash across all spellings.
pub(crate) fn unavailable_sources(rows: &[CacheStateRow]) -> BTreeSet<(String, String)> {
    rows.iter()
        .filter(|row| row.state == CacheState::Unavailable)
        .filter_map(|row| {
            Some((
                row.provider_id.clone(),
                canonical_info_hash(&row.info_hash)?,
            ))
        })
        .collect()
}

/// Retire only the affected evidence. Both the worker and concurrent playback
/// call this before their single batched Radar withdrawal. Keep manual pins,
/// active plays and other suppliers of the same hash intact.
pub(crate) fn forget_sources(
    state: &BrainState,
    generation: u64,
    losses: &BTreeSet<(String, String)>,
) {
    if losses.is_empty() || generation != state.plugins.provider_generation() {
        return;
    }
    let now = Utc::now();
    let lost: HashSet<_> = losses
        .iter()
        .map(|(p, h)| (p.as_str(), h.as_str()))
        .collect();
    for &(provider, hash) in &lost {
        state
            .preflight
            .accounts
            .invalidate(provider, hash, generation, now);
        state.plugins.forget_account_ref(provider, hash, generation);
    }
    state.seasons.lost(generation, &lost);
    let matches = |provider: &str, hash: &str| {
        lost.contains(&(provider, hash))
            || ((hash.len() != 40 || hash.bytes().any(|b| b.is_ascii_uppercase()))
                && canonical_info_hash(hash)
                    .is_some_and(|h| lost.contains(&(provider, h.as_str()))))
    };
    state.preflight.memo.forget_sources(generation, matches);
    state.prefetch.forget_sources(matches);
}

/// A failed play writes an unknown marker at the start of the attempt. It
/// rejects a late, older positive but allows a newer observation to survive.
pub(super) fn play_row(
    provider: &str,
    info_hash: &str,
    failed_at: Option<DateTime<Utc>>,
) -> CacheStateRow {
    let observed_at = failed_at.unwrap_or_else(Utc::now);
    CacheStateRow {
        provider_id: provider.to_owned(),
        info_hash: super::normalize_hash(info_hash),
        state: if failed_at.is_some() {
            CacheState::Unknown
        } else {
            CacheState::Ready
        },
        observed_at,
        expires_at: observed_at + chrono::Duration::from_std(READY_TTL).unwrap_or_default(),
    }
}

// ---------------------------------------------------------------------------
// Shared play resolves
// ---------------------------------------------------------------------------

/// Key the flight and its result by the selector actually sent. An index
/// hint cannot provide a link for an exact request, or vice versa.
pub type ResolveKey = (
    Option<String>,
    String,
    velvet_plugins::FileSelector,
    bool,
    u64,
);

#[derive(Clone, Debug)]
pub(crate) enum PlayFailure {
    RouteConflict(&'static str),
    Local(&'static str),
    Provider(DebridFailure, Box<velvet_plugins::MeterSnapshot>),
}
impl From<&'static str> for PlayFailure {
    fn from(s: &'static str) -> Self {
        Self::Local(s)
    }
}

type Flight = Shared<
    BoxFuture<
        'static,
        Result<
            (
                ResolvedPlayback,
                Option<velvet_plugins::CreatedTorrentGuard>,
            ),
            PlayFailure,
        >,
    >,
>;

enum Slot {
    InFlight(u64, std::sync::Arc<std::sync::atomic::AtomicUsize>, Flight),
    /// A TorBox resolve completed and handed its armed guard to the caller(s)
    /// for post-resolve bookkeeping. Concurrent callers for the same key share
    /// the guard while it is alive; if every holder disconnects without calling
    /// `keep()`, later callers wait for `settled` so they never race the delete.
    Pending(
        ResolvedPlayback,
        std::time::Instant,
        velvet_plugins::WeakCreatedTorrentGuard,
        tokio::sync::watch::Receiver<bool>,
    ),
    /// Every waiter disconnected before completion; wait for cleanup to finish
    /// before starting a fresh resolve for the same key.
    Cleaning(tokio::sync::watch::Receiver<bool>),
    Done(ResolvedPlayback, std::time::Instant),
}

struct WaiterGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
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

/// Live flights and pending cleanup retain their slots. At capacity, an
/// unrelated new resolve may evict a settled result or receive backpressure.
fn make_memo_room(slots: &mut HashMap<ResolveKey, Slot>, key: &ResolveKey) -> bool {
    if slots.len() < MEMO_CAPACITY || slots.contains_key(key) {
        return true;
    }
    slots.retain(|_, slot| match slot {
        Slot::Done(_, at) => at.elapsed() < RESOLVE_REUSE,
        Slot::Pending(_, _, weak, settled) => weak.upgrade().is_some() || !*settled.borrow(),
        Slot::Cleaning(settled) => !*settled.borrow(),
        Slot::InFlight(..) => true,
    });
    if slots.len() >= MEMO_CAPACITY
        && let Some(oldest) = slots
            .iter()
            .filter_map(|(k, slot)| match slot {
                Slot::Done(_, at) if k != key => Some((k, at)),
                _ => None,
            })
            .min_by_key(|(_, at)| **at)
            .map(|(k, _)| k.clone())
    {
        slots.remove(&oldest);
    }
    slots.len() < MEMO_CAPACITY
}

enum ResolveStep {
    Busy,
    Ready(
        Box<ResolvedPlayback>,
        Option<velvet_plugins::CreatedTorrentGuard>,
    ),
    WaitCleanup(tokio::sync::watch::Receiver<bool>),
    AwaitFlight(Flight, WaiterGuard),
}

impl ResolveMemo {
    fn spawn_flight<F, Fut>(
        &self,
        slots: &mut HashMap<ResolveKey, Slot>,
        key: &ResolveKey,
        start: F,
    ) -> ResolveStep
    where
        F: FnOnce() -> Fut,
        Fut: Future<
                Output = Result<
                    (
                        ResolvedPlayback,
                        Option<velvet_plugins::CreatedTorrentGuard>,
                    ),
                    PlayFailure,
                >,
            > + Send
            + 'static,
    {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        if !make_memo_room(slots, key) {
            return ResolveStep::Busy;
        }
        let id = {
            let mut next = self.next_flight.lock().unwrap_or_else(|e| e.into_inner());
            *next += 1;
            *next
        };
        let waiters = Arc::new(AtomicUsize::new(1));
        let waiters_for_task = waiters.clone();
        let work = start();
        let owner = self.slots.clone();
        let owner_key = key.clone();
        let task = tokio::spawn(async move {
            let outcome = work.await;
            let mut slots = owner.lock().unwrap_or_else(|e| e.into_inner());
            let is_current = matches!(
                slots.get(&owner_key),
                Some(Slot::InFlight(current, _, _)) if *current == id
            );
            match outcome {
                Ok((_playback, Some(guard))) if waiters_for_task.load(Ordering::Acquire) == 0 => {
                    let settled = guard.settled_rx();
                    drop(guard);
                    if is_current {
                        slots.insert(owner_key, Slot::Cleaning(settled));
                    }
                    Err("caller disconnected before resolve completed".into())
                }
                Ok((playback, Some(guard))) => {
                    // Keep the slot occupied with a weak handle until every
                    // caller either keeps the guard or finishes cleanup.
                    if is_current {
                        slots.insert(
                            owner_key,
                            Slot::Pending(
                                playback.clone(),
                                std::time::Instant::now(),
                                guard.downgrade(),
                                guard.settled_rx(),
                            ),
                        );
                    }
                    Ok((playback, Some(guard)))
                }
                Ok((playback, None)) => {
                    if is_current {
                        slots.insert(
                            owner_key,
                            Slot::Done(playback.clone(), std::time::Instant::now()),
                        );
                    }
                    Ok((playback, None))
                }
                Err(err) => {
                    if is_current {
                        slots.remove(&owner_key);
                    }
                    Err(err)
                }
            }
        });
        let flight = async move {
            task.await
                .unwrap_or_else(|_| Err("resolve task failed".into()))
        }
        .boxed()
        .shared();
        slots.insert(
            key.clone(),
            Slot::InFlight(id, waiters.clone(), flight.clone()),
        );
        ResolveStep::AwaitFlight(flight, WaiterGuard(waiters))
    }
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
        self.resolve_guarded(key, move || {
            let fut = start();
            async move {
                fut.await
                    .map(|playback| (playback, None))
                    .map_err(|_| PlayFailure::Local("resolve failed"))
            }
        })
        .await
        .map(|(playback, _)| playback)
        .map_err(|_| "resolve failed".to_string())
    }

    /// A delivery may finish after withdrawal or a new flight for this key.
    /// Keep the caller's torrent, but only promote its own live memo slot.
    pub(crate) fn accept_created(
        &self,
        key: ResolveKey,
        guard: velvet_plugins::CreatedTorrentGuard,
    ) {
        let receipt = guard.settled_rx();
        guard.keep();
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Slot::Pending(playback, _, _, settled)) = slots.get(&key)
            && settled.same_channel(&receipt)
        {
            let playback = playback.clone();
            slots.insert(key, Slot::Done(playback, std::time::Instant::now()));
        }
    }

    /// Seed a settled link for offline playback tests.
    pub fn publish(&self, key: ResolveKey, playback: ResolvedPlayback) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(slots.get(&key), Some(Slot::InFlight(..))) {
            return;
        }
        if make_memo_room(&mut slots, &key) {
            slots.insert(key, Slot::Done(playback, std::time::Instant::now()));
        }
    }

    /// Like [`Self::resolve`], but returns any newly created TorBox torrent guard
    /// still armed so the caller keeps it only once the response is ready to
    /// deliver. If every caller disconnects before completion, the guard drops
    /// immediately and deletes the torrent.
    pub(crate) async fn resolve_guarded<F, Fut>(
        &self,
        key: ResolveKey,
        start: F,
    ) -> Result<
        (
            ResolvedPlayback,
            Option<velvet_plugins::CreatedTorrentGuard>,
        ),
        PlayFailure,
    >
    where
        F: FnOnce() -> Fut,
        Fut: Future<
                Output = Result<
                    (
                        ResolvedPlayback,
                        Option<velvet_plugins::CreatedTorrentGuard>,
                    ),
                    PlayFailure,
                >,
            > + Send
            + 'static,
    {
        self.resolve_guarded_live(key, |_| true, start).await
    }

    /// Like [`Self::resolve_guarded`], additionally requiring cached entries
    /// (such as relayed debrid handles) to satisfy `is_live` before reuse.
    pub(crate) async fn resolve_guarded_live<L, F, Fut>(
        &self,
        key: ResolveKey,
        is_live: L,
        start: F,
    ) -> Result<
        (
            ResolvedPlayback,
            Option<velvet_plugins::CreatedTorrentGuard>,
        ),
        PlayFailure,
    >
    where
        L: Fn(&ResolvedPlayback) -> bool,
        F: FnOnce() -> Fut,
        Fut: Future<
                Output = Result<
                    (
                        ResolvedPlayback,
                        Option<velvet_plugins::CreatedTorrentGuard>,
                    ),
                    PlayFailure,
                >,
            > + Send
            + 'static,
    {
        use std::sync::atomic::Ordering;
        let mut start = Some(start);
        let (flight, _waiter) = loop {
            let step = {
                let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                match slots.get(&key) {
                    Some(Slot::Done(playback, at))
                        if at.elapsed() < RESOLVE_REUSE
                            && !link_expiring(playback)
                            && is_live(playback) =>
                    {
                        ResolveStep::Ready(Box::new(playback.clone()), None)
                    }
                    Some(Slot::Pending(playback, at, weak, settled)) => {
                        if at.elapsed() < RESOLVE_REUSE
                            && !link_expiring(playback)
                            && is_live(playback)
                            && let Some(guard) = weak.upgrade()
                        {
                            ResolveStep::Ready(Box::new(playback.clone()), Some(guard))
                        } else if !*settled.borrow() {
                            ResolveStep::WaitCleanup(settled.clone())
                        } else {
                            slots.remove(&key);
                            self.spawn_flight(
                                &mut slots,
                                &key,
                                start.take().expect("resolve flight started once"),
                            )
                        }
                    }
                    Some(Slot::Cleaning(settled)) => {
                        if !*settled.borrow() {
                            ResolveStep::WaitCleanup(settled.clone())
                        } else {
                            slots.remove(&key);
                            self.spawn_flight(
                                &mut slots,
                                &key,
                                start.take().expect("resolve flight started once"),
                            )
                        }
                    }
                    Some(Slot::InFlight(_, waiters, flight)) => {
                        waiters.fetch_add(1, Ordering::AcqRel);
                        ResolveStep::AwaitFlight(flight.clone(), WaiterGuard(waiters.clone()))
                    }
                    _ => self.spawn_flight(
                        &mut slots,
                        &key,
                        start.take().expect("resolve flight started once"),
                    ),
                }
            };
            match step {
                ResolveStep::Busy => return Err("debrid resolve queue is full".into()),
                ResolveStep::Ready(playback, guard) => return Ok((*playback, guard)),
                ResolveStep::WaitCleanup(mut rx) => {
                    let _ = rx.wait_for(|&done| done).await;
                }
                ResolveStep::AwaitFlight(flight, waiter) => break (flight, waiter),
            }
        };
        let result = flight.await;
        if result.is_err() {
            // A panicked task never reached its own cleanup.
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(Slot::InFlight(_, _, current)) = slots.get(&key)
                && current.peek().is_some_and(Result::is_err)
            {
                slots.remove(&key);
            }
        }
        result
    }

    fn forget_sources(&self, generation: u64, lost: impl Fn(&str, &str) -> bool) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|(provider, hash, _, _, g), slot| {
            if *g != generation || !provider.as_deref().is_some_and(|p| lost(p, hash)) {
                return true;
            }
            // Current callers keep their handles. A superseded flight cannot
            // install its result, and a guarded delivery still gates cleanup.
            if let Slot::Pending(_, _, _, settled) = slot {
                *slot = Slot::Cleaning(settled.clone());
            }
            matches!(slot, Slot::Cleaning(_))
        });
    }

    /// Forget every memoized resolve (credentials changed).
    pub fn clear(&self) {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[tokio::test]
async fn a_cache_handoff_waits_for_the_old_write_and_rejects_queued_stale_writers() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let old = state.plugins.provider_generation();
    let cache = &state.debrid_cache;
    let hashes = ["a".repeat(40)];
    let row = play_row("torbox", &hashes[0], None);
    let owner = cache.enter(old).await.unwrap();
    state.plugins.update_secrets(Default::default());
    let current = state.plugins.provider_generation();
    let mut reading = std::pin::pin!(cache.fresh(current, &hashes, Utc::now()));
    tokio::select! {
        biased;
        _ = &mut reading => panic!("the old writer still owns the table"),
        _ = std::future::ready(()) => {}
    }
    state
        .db
        .upsert_debrid_cache_states(std::slice::from_ref(&row))
        .await
        .unwrap();
    drop(owner);
    assert!(reading.await.unwrap().is_empty());
    state.db.upsert_debrid_cache_states(&[row]).await.unwrap();
    assert!(cache.enter(old).await.is_err());
    assert_eq!(
        cache
            .fresh(current, &hashes, Utc::now())
            .await
            .unwrap()
            .len(),
        1
    );
    // After restarting, even an equal process-local generation proves nothing.
    let reopened = CacheStore::open(&state.db, &state.plugins).await;
    assert!(
        reopened
            .fresh(current, &hashes, Utc::now())
            .await
            .unwrap()
            .is_empty()
    );
}
