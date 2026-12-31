//! Debrid account snapshots: hashes already in the user's own debrid cloud
//! (`velvet:provider@0.2.0` `account-hashes`), kept strictly apart from cache
//! truth.
//!
//! * **Positive-only.** A hash in a snapshot is "ready in this account on this
//!   provider"; a hash's absence proves nothing.
//! * **In memory, generation-fenced.** A snapshot belongs to the credential
//!   generation it was read under (`PluginHost::credential_generation`); a
//!   rotation drops it, and a refresh that started under an older generation
//!   publishes nothing. Nothing account-derived is ever written to
//!   `debrid_cache_state`.
//! * **Sweeps, not patches.** Pages accumulate into a staging set that
//!   replaces the live set only when a sweep completes, so a torrent that left
//!   the account is retired by the next completed sweep. A snapshot whose last
//!   completed sweep is older than [`MAX_SERVED_AGE`] is not served.
//! * **Fenced against failures.** An invalidation (a failed play) removes the
//!   hash and records when; a staging page observed before that moment can
//!   never republish it.
//! * **Off the foreground path.** Refreshes run detached under background
//!   budget priority, single-flight per provider, a few pages per tick, with a
//!   backoff after failures.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use velvet_plugins::{CacheAnswer, HashPage, PluginHost};

use super::budget::{DebridBudgetPool, Priority};

/// A snapshot older than this is refreshed.
pub const REFRESH_EVERY: Duration = Duration::from_secs(10 * 60);
/// A snapshot whose last completed sweep is older than this is not served.
pub const MAX_SERVED_AGE: Duration = Duration::from_secs(30 * 60);
/// Pause after a failed refresh.
pub const FAILURE_BACKOFF: Duration = Duration::from_secs(2 * 60);
/// Pages read per refresh tick (a sweep continues on later ticks).
pub const PAGES_PER_TICK: usize = 3;
/// Hashes kept per provider.
pub const MAX_HASHES_PER_PROVIDER: usize = 50_000;
/// Invalidation fences kept per provider.
const MAX_FENCES: usize = 4_096;
/// How long a refresh tick may wait for the debrid budget per page.
const PAGE_BUDGET_WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Snapshot {
    generation: u64,
    /// Ready hashes of the last completed sweep -> when that sweep began.
    live: HashMap<String, DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    /// The sweep in progress.
    staging: HashMap<String, DateTime<Utc>>,
    sweep_started: Option<DateTime<Utc>>,
    cursor: Option<String>,
    /// Hash -> when a failed play invalidated it.
    fences: HashMap<String, DateTime<Utc>>,
    refreshing: bool,
    backoff_until: Option<DateTime<Utc>>,
}

impl Snapshot {
    fn reset(&mut self, generation: u64) {
        *self = Snapshot {
            generation,
            ..Snapshot::default()
        };
    }
}

/// Every provider's account snapshot.
#[derive(Default)]
pub struct AccountSnapshots {
    inner: Mutex<HashMap<String, Snapshot>>,
}

/// A claimed refresh tick: where the sweep continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    pub cursor: Option<String>,
    pub sweep_started: DateTime<Utc>,
}

impl AccountSnapshots {
    /// Run `f` on `provider`'s snapshot for `generation`. A newer generation
    /// resets it; a caller holding an older generation gets an empty
    /// throwaway, so a stale reader can never wind a newer snapshot back.
    fn with<T>(&self, provider: &str, generation: u64, f: impl FnOnce(&mut Snapshot) -> T) -> T {
        let mut all = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let snap = all.entry(provider.to_string()).or_default();
        if generation < snap.generation {
            let mut stale = Snapshot {
                generation,
                ..Snapshot::default()
            };
            return f(&mut stale);
        }
        if snap.generation != generation {
            snap.reset(generation);
        }
        f(snap)
    }

    /// When the account listing that showed `hash` ready began, if the
    /// snapshot is current and fresh enough to serve.
    pub fn ready_since(
        &self,
        provider: &str,
        hash: &str,
        generation: u64,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        self.with(provider, generation, |snap| {
            let fresh = snap
                .completed_at
                .is_some_and(|at| age(now, at) <= MAX_SERVED_AGE);
            if fresh {
                snap.live.get(hash).copied()
            } else {
                None
            }
        })
    }

    /// A play of `hash` under `generation` failed: stop serving it, and keep
    /// any page observed before now from bringing it back. A failure under
    /// older credentials leaves a newer account's snapshot alone.
    pub fn invalidate(&self, provider: &str, hash: &str, generation: u64, now: DateTime<Utc>) {
        let mut all = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(snap) = all
            .get_mut(provider)
            .filter(|snap| snap.generation == generation)
        {
            snap.live.remove(hash);
            snap.staging.remove(hash);
            if snap.fences.len() >= MAX_FENCES {
                snap.fences.clear();
            }
            snap.fences.insert(hash.to_string(), now);
        }
    }

    /// Claim the next refresh tick when the snapshot is stale (or a sweep is
    /// half done), no tick is running, and no backoff is pending.
    pub fn claim(&self, provider: &str, generation: u64, now: DateTime<Utc>) -> Option<Tick> {
        self.with(provider, generation, |snap| {
            if snap.refreshing || snap.backoff_until.is_some_and(|until| now < until) {
                return None;
            }
            let stale = snap
                .completed_at
                .is_none_or(|at| age(now, at) >= REFRESH_EVERY);
            if !stale && snap.cursor.is_none() {
                return None;
            }
            snap.refreshing = true;
            let sweep_started = match (snap.sweep_started, &snap.cursor) {
                (Some(started), Some(_)) => started,
                _ => {
                    snap.staging.clear();
                    snap.sweep_started = Some(now);
                    now
                }
            };
            Some(Tick {
                cursor: snap.cursor.clone(),
                sweep_started,
            })
        })
    }

    /// Fold one page into the sweep that began at `sweep_started`. Returns
    /// whether the sweep should continue. A page from an older generation or
    /// another sweep is dropped.
    pub fn publish(
        &self,
        provider: &str,
        generation: u64,
        sweep_started: DateTime<Utc>,
        page: &HashPage,
        now: DateTime<Utc>,
    ) -> bool {
        let mut all = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(snap) = all.get_mut(provider) else {
            return false;
        };
        if snap.generation != generation || snap.sweep_started != Some(sweep_started) {
            return false;
        }
        for hash in page.hashes.iter().filter(|h| h.state == CacheAnswer::Ready) {
            if snap.staging.len() >= MAX_HASHES_PER_PROVIDER {
                break;
            }
            // A failed play after this sweep began wins over the listing.
            if snap
                .fences
                .get(&hash.info_hash)
                .is_some_and(|at| *at >= sweep_started)
            {
                continue;
            }
            snap.staging.insert(hash.info_hash.clone(), sweep_started);
        }
        if page.has_more {
            snap.cursor = page.next_cursor.clone();
            true
        } else {
            snap.live = std::mem::take(&mut snap.staging);
            snap.completed_at = Some(now);
            snap.sweep_started = None;
            snap.cursor = None;
            snap.fences.retain(|_, at| *at >= sweep_started);
            false
        }
    }

    /// End a tick; a failure backs off.
    pub fn release(&self, provider: &str, generation: u64, failed: bool, now: DateTime<Utc>) {
        let mut all = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(snap) = all.get_mut(provider)
            && snap.generation == generation
        {
            snap.refreshing = false;
            if failed {
                snap.backoff_until =
                    Some(now + chrono::Duration::from_std(FAILURE_BACKOFF).unwrap_or_default());
            }
        }
    }
}

fn age(now: DateTime<Utc>, at: DateTime<Utc>) -> Duration {
    (now - at).to_std().unwrap_or_default()
}

/// One refresh tick for `provider`: up to [`PAGES_PER_TICK`] pages, each
/// under background debrid budget (one prepaid request per page, the unused
/// part settled back).
pub(crate) async fn refresh(
    plugins: PluginHost,
    budget: DebridBudgetPool,
    accounts: Arc<AccountSnapshots>,
    provider: String,
    generation: u64,
    tick: Tick,
    refresher: Option<crate::setup::RealDebridRefresher>,
) {
    if let Some(ref r) = refresher {
        let _ = r
            .refresh_if_needed(crate::setup::RealDebridRefreshTrigger::OnDemand)
            .await;
    }
    let mut cursor = tick.cursor;
    let mut failed = false;
    let mut auth_retried = false;
    for _ in 0..PAGES_PER_TICK {
        // Rotated credentials: stop before spending budget on another account.
        if plugins.provider_generation() != generation {
            break;
        }
        let deadline = tokio::time::Instant::now() + PAGE_BUDGET_WAIT;
        let cost = velvet_plugins::ACCOUNT_PAGE_ALLOWANCE as f64;
        let permit = match budget
            .acquire(&[provider.as_str()], Priority::Background, cost, deadline)
            .await
        {
            Ok(permit) => permit,
            Err(err) => {
                tracing::debug!(plugin = %provider, error = %err, "account refresh deferred");
                break;
            }
        };
        let rd_token_before = refresher
            .as_ref()
            .filter(|_| !auth_retried)
            .and_then(|r| r.oauth_access_token());
        let mut outcome = plugins
            .debrid_account_hashes(&provider, cursor.as_deref(), Some(generation))
            .await;
        let mut permit = Some(permit);
        if outcome.generation == generation
            && crate::setup::is_realdebrid_auth_failure(
                &provider,
                outcome.result.as_ref().err(),
                &outcome.meter,
            )
            && let (Some(r), Some(failed_token)) = (refresher.as_ref(), rd_token_before)
        {
            auth_retried = true;
            if let Some(p) = permit.take() {
                p.settle(outcome.meter.requests as f64);
            }
            let refreshed = r
                .refresh_if_needed(crate::setup::RealDebridRefreshTrigger::Forced(
                    &failed_token,
                ))
                .await;
            if plugins.provider_generation() != generation {
                break;
            }
            if let Some(new_token) = refreshed
                && new_token != failed_token
            {
                let retry_deadline = tokio::time::Instant::now() + PAGE_BUDGET_WAIT;
                match budget
                    .acquire(
                        &[provider.as_str()],
                        Priority::Background,
                        cost,
                        retry_deadline,
                    )
                    .await
                {
                    Ok(retry_permit) => {
                        permit = Some(retry_permit);
                        outcome = plugins
                            .debrid_account_hashes(&provider, cursor.as_deref(), Some(generation))
                            .await;
                    }
                    Err(err) => {
                        tracing::debug!(plugin = %provider, error = %err, "account refresh retry deferred");
                        break;
                    }
                }
            }
        }
        // The cooldown goes in before the permit refunds and wakes waiters:
        // the upstream's own backoff, else the plugin's typed limit.
        let typed_wait = match &outcome.result {
            Err(velvet_plugins::DebridFailure::RateLimited { retry_after }) => Some(*retry_after),
            _ => None,
        };
        if outcome.meter.rate_limited || typed_wait.is_some() {
            // The upstream's header wins; else the plugin's own figure.
            let wait = outcome
                .meter
                .retry_after
                .or(typed_wait.flatten())
                .unwrap_or(Duration::from_secs(30));
            budget.penalize(&provider, wait);
        }
        if let Some(p) = permit.take() {
            p.settle(outcome.meter.requests as f64);
        }
        if outcome.generation != generation {
            // Read with rotated credentials: it describes another account.
            break;
        }
        match outcome.result {
            Ok(page) => {
                if !accounts.publish(&provider, generation, tick.sweep_started, &page, Utc::now()) {
                    break;
                }
                cursor = page.next_cursor.clone();
            }
            Err(failure) => {
                tracing::debug!(plugin = %provider, error = %failure, "account refresh failed");
                failed = true;
                break;
            }
        }
    }
    accounts.release(&provider, generation, failed, Utc::now());
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_plugins::AccountHash;

    fn page(hashes: &[(&str, CacheAnswer)], more: bool) -> HashPage {
        HashPage {
            hashes: hashes
                .iter()
                .map(|(h, s)| AccountHash {
                    info_hash: h.to_string(),
                    state: *s,
                    account_ref: None,
                })
                .collect(),
            has_more: more,
            next_cursor: more.then(|| "2".to_string()),
        }
    }

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn sweeps_replace_the_live_set_and_retire_vanished_hashes() {
        let snaps = AccountSnapshots::default();
        let t0 = Utc::now();
        let tick = snaps.claim("rd", 1, t0).unwrap();
        assert!(snaps.claim("rd", 1, t0).is_none(), "single-flight");
        assert!(snaps.publish(
            "rd",
            1,
            tick.sweep_started,
            &page(&[(A, CacheAnswer::Ready)], true),
            t0
        ));
        assert_eq!(
            snaps.ready_since("rd", A, 1, t0),
            None,
            "a half sweep is not served"
        );
        assert!(!snaps.publish(
            "rd",
            1,
            tick.sweep_started,
            &page(&[(B, CacheAnswer::Pending)], false),
            t0
        ));
        snaps.release("rd", 1, false, t0);
        assert_eq!(snaps.ready_since("rd", A, 1, t0), Some(tick.sweep_started));
        assert_eq!(
            snaps.ready_since("rd", B, 1, t0),
            None,
            "only ready hashes are positive"
        );

        // The next sweep no longer lists A: it is retired.
        let t1 = t0 + chrono::Duration::minutes(11);
        let tick = snaps.claim("rd", 1, t1).unwrap();
        snaps.publish(
            "rd",
            1,
            tick.sweep_started,
            &page(&[(B, CacheAnswer::Ready)], false),
            t1,
        );
        snaps.release("rd", 1, false, t1);
        assert_eq!(snaps.ready_since("rd", A, 1, t1), None);
        assert!(snaps.ready_since("rd", B, 1, t1).is_some());
        // Too old to serve.
        assert_eq!(
            snaps.ready_since("rd", B, 1, t1 + chrono::Duration::minutes(31)),
            None
        );
    }

    #[test]
    fn stale_generations_never_wind_a_snapshot_back() {
        let snaps = AccountSnapshots::default();
        let t0 = Utc::now();
        let tick = snaps.claim("rd", 2, t0).unwrap();
        snaps.publish(
            "rd",
            2,
            tick.sweep_started,
            &page(&[(A, CacheAnswer::Ready)], false),
            t0,
        );
        snaps.release("rd", 2, false, t0);
        // A reader, a sweep and a failed play still holding generation 1.
        assert_eq!(snaps.ready_since("rd", A, 1, t0), None);
        assert!(snaps.claim("rd", 1, t0).is_some_and(|stale| {
            !snaps.publish(
                "rd",
                1,
                stale.sweep_started,
                &page(&[(B, CacheAnswer::Ready)], false),
                t0,
            )
        }));
        snaps.invalidate("rd", A, 1, t0);
        // Generation 2 is untouched.
        assert!(snaps.ready_since("rd", A, 2, t0).is_some());
        assert_eq!(snaps.ready_since("rd", B, 2, t0), None);
    }

    #[test]
    fn invalidations_and_rotations_fence_out_stale_positives() {
        let snaps = AccountSnapshots::default();
        let t0 = Utc::now();
        let tick = snaps.claim("rd", 1, t0).unwrap();
        // A play fails while the sweep is in flight: the sweep cannot
        // republish the hash.
        snaps.invalidate("rd", A, 1, t0 + chrono::Duration::seconds(1));
        snaps.publish(
            "rd",
            1,
            tick.sweep_started,
            &page(&[(A, CacheAnswer::Ready)], false),
            t0,
        );
        snaps.release("rd", 1, false, t0);
        assert_eq!(snaps.ready_since("rd", A, 1, t0), None);

        // A credential rotation drops everything and rejects old pages.
        let t1 = t0 + chrono::Duration::minutes(11);
        let tick = snaps.claim("rd", 1, t1).unwrap();
        snaps.publish(
            "rd",
            1,
            tick.sweep_started,
            &page(&[(B, CacheAnswer::Ready)], false),
            t1,
        );
        snaps.release("rd", 1, false, t1);
        assert!(snaps.ready_since("rd", B, 1, t1).is_some());
        assert_eq!(snaps.ready_since("rd", B, 2, t1), None);
        assert!(!snaps.publish(
            "rd",
            1,
            tick.sweep_started,
            &page(&[(A, CacheAnswer::Ready)], false),
            t1
        ));

        // A failed tick backs off.
        let tick = snaps.claim("rd", 2, t1).unwrap();
        let _ = tick;
        snaps.release("rd", 2, true, t1);
        assert!(
            snaps
                .claim("rd", 2, t1 + chrono::Duration::seconds(30))
                .is_none()
        );
        assert!(
            snaps
                .claim("rd", 2, t1 + chrono::Duration::minutes(3))
                .is_some()
        );
    }
}
