//! One brain-wide budget for debrid API work.
//!
//! Every brain-side debrid operation (cache checks, resolves, and any future
//! background cache probes) takes a [`BudgetPermit`] first. A permit is one
//! in-flight operation; it also charges tokens to each provider's bucket, so a
//! slow or rate-limited provider never starves the others.
//!
//! Priority is strict: a background request is never granted while an
//! interactive request waits, and background work may not take the last
//! `reserve_permits` permits or dip a bucket below `reserve_tokens`. Within a
//! class, waiters are served first come, first served. Permits and tokens are
//! granted together under one lock, so nobody holds a permit while waiting for
//! tokens. A waiter whose future is dropped leaves the queue immediately.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// A viewer is waiting on this (resolve, play).
    Interactive,
    /// Best effort (prefetch, cache refresh). May be starved by interactive work.
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BudgetConfig {
    /// Debrid operations in flight across the brain.
    pub permits: usize,
    /// Permits only interactive work may take.
    pub reserve_permits: usize,
    /// Token refill per provider, per second.
    pub rate_per_sec: f64,
    /// Bucket capacity per provider.
    pub burst: f64,
    /// Tokens per bucket only interactive work may spend.
    pub reserve_tokens: f64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        // Real-Debrid allows 250 requests/minute; a resolve is ~5 calls.
        Self {
            permits: 6,
            reserve_permits: 2,
            rate_per_sec: 4.0,
            burst: 12.0,
            reserve_tokens: 4.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetError {
    /// The deadline passed before a permit was granted.
    TimedOut,
    /// The cost can never fit in a bucket.
    TooExpensive,
}

impl std::fmt::Display for BudgetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut => f.write_str("debrid budget wait timed out"),
            Self::TooExpensive => f.write_str("debrid operation exceeds the bucket size"),
        }
    }
}

impl std::error::Error for BudgetError {}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    refilled: Instant,
    cooldown_until: Option<Instant>,
}

#[derive(Debug, Default)]
struct State {
    available: usize,
    buckets: HashMap<String, Bucket>,
    interactive: VecDeque<Waiter>,
    background: VecDeque<Waiter>,
    next_ticket: u64,
}

/// A queued request: who it is and what it needs.
#[derive(Debug, Clone)]
struct Waiter {
    id: u64,
    providers: Vec<String>,
    cost: f64,
    token_floor: f64,
}

struct Inner {
    config: BudgetConfig,
    state: Mutex<State>,
    released: Notify,
}

/// Brain-wide debrid budget. Cheap to clone.
#[derive(Clone)]
pub struct DebridBudgetPool {
    inner: Arc<Inner>,
}

/// One granted operation. Dropping it returns the permit and wakes waiters.
pub struct BudgetPermit {
    inner: Arc<Inner>,
    /// The buckets this permit charged, and how much each.
    providers: Vec<String>,
    charged: f64,
}

impl BudgetPermit {
    /// End the operation, returning the tokens it prepaid but did not use
    /// (`used` upstream requests) to the buckets it charged. Consumes the
    /// permit, so a refund can never happen twice, and a bucket never exceeds
    /// its capacity.
    pub fn settle(self, used: f64) {
        let delta = self.charged - used;
        if delta.is_finite() && delta != 0.0 {
            let burst = self.inner.config.burst;
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            for provider in &self.providers {
                if let Some(bucket) = state.buckets.get_mut(provider) {
                    if delta > 0.0 {
                        bucket.tokens = (bucket.tokens + delta.min(self.charged)).min(burst);
                    } else {
                        // Any upstream calls beyond the prepaid charge still debit
                        // remaining tokens in the bucket down to empty.
                        bucket.tokens = (bucket.tokens + delta).max(0.0);
                    }
                }
            }
        }
        // Dropping the permit returns it and wakes waiters.
    }
}

impl Drop for BudgetPermit {
    fn drop(&mut self) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .available += 1;
        self.inner.released.notify_waiters();
    }
}

/// Removes a waiter's ticket if its future is dropped before it is granted.
struct Ticket<'a> {
    inner: &'a Inner,
    id: u64,
    priority: Priority,
    granted: bool,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if self.granted {
            return;
        }
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let queue = match self.priority {
            Priority::Interactive => &mut state.interactive,
            Priority::Background => &mut state.background,
        };
        queue.retain(|waiter| waiter.id != self.id);
        drop(state);
        // The next waiter in line may now be at the head of its queue.
        self.inner.released.notify_waiters();
    }
}

enum Grant {
    Granted,
    /// Retry no later than this instant (a bucket refills or a cooldown ends).
    WaitUntil(Option<Instant>),
}

impl DebridBudgetPool {
    pub fn new(config: BudgetConfig) -> Self {
        assert!(
            config.permits > config.reserve_permits,
            "background work needs a permit"
        );
        assert!(
            config.burst > config.reserve_tokens,
            "background work needs tokens"
        );
        Self {
            inner: Arc::new(Inner {
                config,
                state: Mutex::new(State {
                    available: config.permits,
                    ..State::default()
                }),
                released: Notify::new(),
            }),
        }
    }

    pub fn config(&self) -> BudgetConfig {
        self.inner.config
    }

    /// Wait for one permit and `cost` tokens on every listed provider.
    pub async fn acquire(
        &self,
        providers: &[&str],
        priority: Priority,
        cost: f64,
        deadline: Instant,
    ) -> Result<BudgetPermit, BudgetError> {
        let token_floor = match priority {
            Priority::Interactive => 0.,
            Priority::Background => self.inner.config.reserve_tokens,
        };
        self.acquire_with_floor(providers, priority, cost, token_floor, deadline)
            .await
    }

    /// Read-only inspections run alongside first play. A typed provider may
    /// prepay more requests per resolve than the general background reserve.
    pub(crate) async fn inspect(
        &self,
        provider: &str,
        resolve_allowance: u32,
        deadline: Instant,
    ) -> Result<BudgetPermit, BudgetError> {
        self.acquire_with_floor(
            &[provider],
            Priority::Background,
            f64::from(velvet_plugins::INSPECT_ALLOWANCE),
            self.inner
                .config
                .reserve_tokens
                .max(f64::from(resolve_allowance)),
            deadline,
        )
        .await
    }

    async fn acquire_with_floor(
        &self,
        providers: &[&str],
        priority: Priority,
        cost: f64,
        token_floor: f64,
        deadline: Instant,
    ) -> Result<BudgetPermit, BudgetError> {
        let ceiling = self.inner.config.burst - token_floor;
        if cost > ceiling {
            return Err(BudgetError::TooExpensive);
        }
        let mut ticket = {
            let mut state = self.lock();
            let id = state.next_ticket;
            state.next_ticket += 1;
            let waiter = Waiter {
                id,
                providers: providers.iter().map(|p| (*p).to_string()).collect(),
                cost,
                token_floor,
            };
            match priority {
                Priority::Interactive => state.interactive.push_back(waiter),
                Priority::Background => state.background.push_back(waiter),
            }
            Ticket {
                inner: &self.inner,
                id,
                priority,
                granted: false,
            }
        };
        loop {
            // Register for wakeups before checking, so a release between the
            // check and the await is never missed.
            let released = self.inner.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            let retry = match self.try_grant(ticket.id, priority, providers, cost) {
                Grant::Granted => {
                    ticket.granted = true;
                    // The next waiter in this class (or background, once the
                    // interactive queue empties) is now at the head.
                    self.inner.released.notify_waiters();
                    return Ok(BudgetPermit {
                        inner: self.inner.clone(),
                        providers: providers.iter().map(|p| (*p).to_string()).collect(),
                        charged: cost,
                    });
                }
                Grant::WaitUntil(at) => at,
            };
            if Instant::now() >= deadline {
                return Err(BudgetError::TimedOut);
            }
            let wake = retry.map_or(deadline, |at| at.min(deadline));
            tokio::select! {
                _ = &mut released => {}
                _ = tokio::time::sleep_until(wake) => {}
            }
        }
    }

    /// Pause a provider (HTTP 429 / `Retry-After`) for every class.
    pub fn penalize(&self, provider: &str, retry_after: Duration) {
        let now = Instant::now();
        let mut state = self.lock();
        let bucket = Self::bucket(&mut state, &self.inner.config, provider, now);
        let until = now + retry_after;
        bucket.cooldown_until = Some(bucket.cooldown_until.map_or(until, |at| at.max(until)));
    }

    pub(crate) fn cooldown(&self, provider: &str) -> Option<Duration> {
        self.lock()
            .buckets
            .get(provider)?
            .cooldown_until?
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
    }

    /// Permits not currently granted.
    pub fn available(&self) -> usize {
        self.lock().available
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bucket<'s>(
        state: &'s mut State,
        config: &BudgetConfig,
        provider: &str,
        now: Instant,
    ) -> &'s mut Bucket {
        let bucket = state.buckets.entry(provider.to_string()).or_insert(Bucket {
            tokens: config.burst,
            refilled: now,
            cooldown_until: None,
        });
        let elapsed = now.saturating_duration_since(bucket.refilled).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * config.rate_per_sec).min(config.burst);
        bucket.refilled = now;
        if bucket.cooldown_until.is_some_and(|at| at <= now) {
            bucket.cooldown_until = None;
        }
        bucket
    }

    /// When `waiter`'s own buckets can serve it, `None`; otherwise the instant
    /// they could (a refill or a cooldown ending).
    fn blocked_until(
        state: &mut State,
        config: &BudgetConfig,
        providers: &[String],
        cost: f64,
        token_floor: f64,
        now: Instant,
    ) -> Option<Instant> {
        let mut retry: Option<Instant> = None;
        for provider in providers {
            let bucket = Self::bucket(state, config, provider, now);
            if let Some(until) = bucket.cooldown_until {
                retry = Some(retry.map_or(until, |at| at.max(until)));
                continue;
            }
            let short = cost + token_floor - bucket.tokens;
            if short > 0.0 {
                let at = now + Duration::from_secs_f64(short / config.rate_per_sec);
                retry = Some(retry.map_or(at, |r| r.max(at)));
            }
        }
        retry
    }

    fn try_grant(&self, id: u64, priority: Priority, providers: &[&str], cost: f64) -> Grant {
        let config = &self.inner.config;
        let now = Instant::now();
        let mut state = self.lock();
        let permit_floor = match priority {
            Priority::Interactive => 0,
            Priority::Background => config.reserve_permits,
        };
        // Everyone ahead of this waiter: earlier waiters in its class, and for
        // background work every interactive waiter. One of them holds this
        // waiter back unless it is stuck on its own providers' tokens or
        // cooldown and shares no provider with this waiter, so a rate-limited
        // provider never stalls the others.
        let mine: Vec<String> = providers.iter().map(|p| (*p).to_string()).collect();
        let mut ahead = Vec::new();
        if priority == Priority::Background {
            ahead.extend(state.interactive.iter().cloned());
        }
        let own = match priority {
            Priority::Interactive => &state.interactive,
            Priority::Background => &state.background,
        };
        let Some(position) = own.iter().position(|w| w.id == id) else {
            return Grant::WaitUntil(None);
        };
        let token_floor = own[position].token_floor;
        ahead.extend(own.iter().take(position).cloned());
        // A waiter stuck behind a stuck waiter on a shared provider is stuck
        // too, so blocked providers accumulate as the queue is walked.
        let mut blocked: Vec<String> = Vec::new();
        for waiter in &ahead {
            let shares = waiter.providers.iter().any(|p| mine.contains(p));
            let stuck = waiter.providers.iter().any(|p| blocked.contains(p))
                || Self::blocked_until(
                    &mut state,
                    config,
                    &waiter.providers,
                    waiter.cost,
                    waiter.token_floor,
                    now,
                )
                .is_some();
            if shares || !stuck {
                return Grant::WaitUntil(None);
            }
            blocked.extend(waiter.providers.iter().cloned());
        }
        if state.available <= permit_floor {
            return Grant::WaitUntil(None);
        }
        if let Some(retry) = Self::blocked_until(&mut state, config, &mine, cost, token_floor, now)
        {
            return Grant::WaitUntil(Some(retry));
        }
        for provider in &mine {
            Self::bucket(&mut state, config, provider, now).tokens -= cost;
        }
        state.available -= 1;
        match priority {
            Priority::Interactive => state.interactive.retain(|w| w.id != id),
            Priority::Background => state.background.retain(|w| w.id != id),
        };
        Grant::Granted
    }
}

impl Default for DebridBudgetPool {
    fn default() -> Self {
        Self::new(BudgetConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn pool(permits: usize, reserve_permits: usize) -> DebridBudgetPool {
        DebridBudgetPool::new(BudgetConfig {
            permits,
            reserve_permits,
            rate_per_sec: 2.0,
            burst: 10.0,
            reserve_tokens: 4.0,
        })
    }

    fn soon(secs: u64) -> Instant {
        Instant::now() + Duration::from_secs(secs)
    }

    #[tokio::test(start_paused = true)]
    async fn inventory_leaves_enough_for_a_full_typed_play() {
        let pool = DebridBudgetPool::new(BudgetConfig::default());
        let _checking = pool.inspect("rd", 7, soon(1)).await.unwrap();
        // 8 tokens remain, enough for another ordinary background read but
        // doing so would make the viewer wait for a refill.
        assert!(matches!(
            pool.inspect("rd", 7, Instant::now()).await,
            Err(BudgetError::TimedOut)
        ));
        let now = Instant::now();
        let _play = pool
            .acquire(&["rd"], Priority::Interactive, 7., now)
            .await
            .unwrap();
        assert_eq!(now.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn settle_refunds_unused_tokens_once_to_the_charged_bucket() {
        let pool = pool(4, 1);
        // Burst 10: prepay 7, use 2 -> 5 come back (3 + 5 = 8 available).
        let permit = pool
            .acquire(&["rd"], Priority::Interactive, 7.0, soon(5))
            .await
            .unwrap();
        permit.settle(2.0);
        let started = Instant::now();
        let p = pool
            .acquire(&["rd"], Priority::Interactive, 8.0, soon(5))
            .await
            .unwrap();
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "the refund is immediately usable"
        );
        // Using more than was prepaid refunds nothing (never mints tokens).
        p.settle(100.0);
        let started = Instant::now();
        let _p = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(400),
            "the bucket was empty"
        );
        // Another provider's bucket is untouched by rd's settlement.
        let other = pool
            .acquire(&["pm"], Priority::Interactive, 10.0, soon(5))
            .await
            .unwrap();
        other.settle(0.0);
        let full = pool
            .acquire(&["pm"], Priority::Interactive, 10.0, soon(5))
            .await
            .unwrap();
        drop(full);
    }

    #[tokio::test(start_paused = true)]
    async fn interactive_never_waits_behind_background() {
        let pool = pool(2, 1);
        // Background holds the only non-reserved permit.
        let held = pool
            .acquire(&["rd"], Priority::Background, 1.0, soon(5))
            .await
            .unwrap();
        // A second background request must wait (only the reserve is left)...
        let bg = {
            let pool = pool.clone();
            tokio::spawn(async move {
                pool.acquire(&["rd"], Priority::Background, 1.0, soon(30))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!bg.is_finished());
        // ...while interactive takes the reserve immediately.
        let started = Instant::now();
        let interactive = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        assert_eq!(started.elapsed(), Duration::ZERO);
        drop(interactive);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(
            !bg.is_finished(),
            "the freed permit is the interactive reserve"
        );
        drop(held);
        let granted = bg.await.unwrap();
        assert!(granted.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn queued_interactive_blocks_new_background_grants() {
        let pool = pool(3, 1);
        let a = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        let b = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        let c = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let spawn = |priority, label: &'static str| {
            let pool = pool.clone();
            let order = order.clone();
            tokio::spawn(async move {
                let permit = pool
                    .acquire(&["rd"], priority, 1.0, soon(30))
                    .await
                    .unwrap();
                order.lock().unwrap().push(label);
                tokio::time::sleep(Duration::from_millis(50)).await;
                drop(permit);
            })
        };
        let bg = spawn(Priority::Background, "background");
        tokio::time::sleep(Duration::from_millis(1)).await;
        let it = spawn(Priority::Interactive, "interactive");
        tokio::time::sleep(Duration::from_millis(1)).await;
        drop((a, b, c));
        it.await.unwrap();
        bg.await.unwrap();
        assert_eq!(*order.lock().unwrap(), ["interactive", "background"]);
    }

    #[tokio::test(start_paused = true)]
    async fn waiters_in_one_class_are_served_in_order() {
        let pool = pool(2, 1);
        let gate = pool
            .acquire(&["pm"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        let gate2 = pool
            .acquire(&["pm"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for n in 0..4 {
            let pool = pool.clone();
            let order = order.clone();
            tasks.push(tokio::spawn(async move {
                let permit = pool
                    .acquire(&["pm"], Priority::Interactive, 1.0, soon(60))
                    .await
                    .unwrap();
                order.lock().unwrap().push(n);
                tokio::time::sleep(Duration::from_millis(5)).await;
                drop(permit);
            }));
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop((gate, gate2));
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), [0, 1, 2, 3]);
    }

    #[tokio::test(start_paused = true)]
    async fn tokens_rate_limit_each_provider_independently() {
        let pool = pool(8, 1);
        // Burst 10: two cost-5 operations drain Real-Debrid.
        for _ in 0..2 {
            drop(
                pool.acquire(&["rd"], Priority::Interactive, 5.0, soon(5))
                    .await
                    .unwrap(),
            );
        }
        let started = Instant::now();
        drop(
            pool.acquire(&["rd"], Priority::Interactive, 5.0, soon(30))
                .await
                .unwrap(),
        );
        // 5 tokens at 2/s.
        assert!(
            started.elapsed() >= Duration::from_millis(2_400),
            "{:?}",
            started.elapsed()
        );
        // Premiumize was never charged.
        let started = Instant::now();
        drop(
            pool.acquire(&["pm"], Priority::Interactive, 5.0, soon(5))
                .await
                .unwrap(),
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn background_keeps_the_token_reserve_for_interactive() {
        let pool = pool(8, 1);
        // 10 tokens, reserve 4: background can spend 6.
        drop(
            pool.acquire(&["rd"], Priority::Background, 6.0, soon(5))
                .await
                .unwrap(),
        );
        let err = pool
            .acquire(&["rd"], Priority::Background, 1.0, Instant::now())
            .await;
        assert_eq!(err.err(), Some(BudgetError::TimedOut));
        // Interactive can still spend the reserve right away.
        let started = Instant::now();
        drop(
            pool.acquire(&["rd"], Priority::Interactive, 4.0, soon(5))
                .await
                .unwrap(),
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(
            pool.acquire(&["rd"], Priority::Background, 7.0, soon(5))
                .await
                .err(),
            Some(BudgetError::TooExpensive)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn deadlines_and_cancellation_release_the_queue() {
        let pool = pool(2, 1);
        let a = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        let b = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(5))
            .await
            .unwrap();
        let timed_out = pool
            .acquire(&["rd"], Priority::Interactive, 1.0, soon(1))
            .await;
        assert_eq!(timed_out.err(), Some(BudgetError::TimedOut));
        // A cancelled waiter at the head must not block the one behind it.
        let cancelled = {
            let pool = pool.clone();
            tokio::spawn(async move {
                pool.acquire(&["rd"], Priority::Interactive, 1.0, soon(60))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(1)).await;
        let next = {
            let pool = pool.clone();
            tokio::spawn(async move {
                pool.acquire(&["rd"], Priority::Interactive, 1.0, soon(60))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(1)).await;
        cancelled.abort();
        let _ = cancelled.await;
        drop(a);
        let permit = tokio::time::timeout(Duration::from_secs(1), next)
            .await
            .unwrap()
            .unwrap();
        assert!(permit.is_ok());
        drop(b);
        drop(permit);
        assert_eq!(pool.available(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn penalized_provider_cools_down_without_blocking_others() {
        let pool = pool(4, 1);
        pool.penalize("rd", Duration::from_secs(3));
        let started = Instant::now();
        drop(
            pool.acquire(&["pm"], Priority::Interactive, 1.0, soon(5))
                .await
                .unwrap(),
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
        drop(
            pool.acquire(&["rd"], Priority::Interactive, 1.0, soon(10))
                .await
                .unwrap(),
        );
        assert!(started.elapsed() >= Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cooling_provider_never_stalls_waiters_for_other_providers() {
        let pool = pool(4, 1);
        pool.penalize("rd", Duration::from_secs(30));
        // Real-Debrid is first in line but cooling down...
        let rd = {
            let pool = pool.clone();
            tokio::spawn(async move {
                pool.acquire(&["rd"], Priority::Interactive, 1.0, soon(60))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(1)).await;
        // ...so a Premiumize request behind it, interactive or background, proceeds.
        let started = Instant::now();
        drop(
            pool.acquire(&["pm"], Priority::Interactive, 1.0, soon(5))
                .await
                .unwrap(),
        );
        drop(
            pool.acquire(&["pm"], Priority::Background, 1.0, soon(5))
                .await
                .unwrap(),
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
        // A request that shares the cooling provider still waits its turn.
        let shared = pool
            .acquire(&["pm", "rd"], Priority::Interactive, 1.0, Instant::now())
            .await;
        assert_eq!(shared.err(), Some(BudgetError::TimedOut));
        assert!(!rd.is_finished());
        assert!(rd.await.unwrap().is_ok());
        assert!(started.elapsed() >= Duration::from_secs(29));
    }

    #[tokio::test(start_paused = true)]
    async fn blocking_never_spreads_to_disjoint_providers_through_a_chain() {
        let pool = pool(6, 1);
        pool.penalize("rd", Duration::from_secs(30));
        let spawn = |providers: &'static [&'static str]| {
            let pool = pool.clone();
            tokio::spawn(async move {
                pool.acquire(providers, Priority::Interactive, 1.0, soon(60))
                    .await
            })
        };
        // rd+pm is stuck on rd; pm alone queues behind it (shared pm)...
        let first = spawn(&["rd", "pm"]);
        tokio::time::sleep(Duration::from_millis(1)).await;
        let second = spawn(&["pm"]);
        tokio::time::sleep(Duration::from_millis(1)).await;
        // ...but AllDebrid shares nothing with either and proceeds at once.
        let started = Instant::now();
        drop(
            pool.acquire(&["ad"], Priority::Interactive, 1.0, soon(5))
                .await
                .unwrap(),
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(!second.is_finished());
        assert!(first.await.unwrap().is_ok());
        assert!(second.await.unwrap().is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn permits_bound_concurrency_under_contention() {
        let pool = DebridBudgetPool::new(BudgetConfig {
            permits: 3,
            reserve_permits: 1,
            rate_per_sec: 1_000.0,
            burst: 1_000.0,
            reserve_tokens: 10.0,
        });
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for n in 0..40 {
            let pool = pool.clone();
            let live = live.clone();
            let peak = peak.clone();
            tasks.push(tokio::spawn(async move {
                let priority = if n % 3 == 0 {
                    Priority::Interactive
                } else {
                    Priority::Background
                };
                let deadline = Instant::now() + Duration::from_secs(10);
                let _permit = pool
                    .acquire(&["rd", "pm"], priority, 1.0, deadline)
                    .await
                    .unwrap();
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(2)).await;
                live.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= 3);
        assert_eq!(pool.available(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn settle_overrun_debits_excess_tokens() {
        let pool = DebridBudgetPool::new(BudgetConfig {
            permits: 2,
            reserve_permits: 0,
            rate_per_sec: 1.0,
            burst: 8.0,
            reserve_tokens: 0.0,
        });
        let permit = pool
            .acquire(&["rd"], Priority::Interactive, 5.0, soon(1))
            .await
            .unwrap();
        // Bucket had 8.0 - 5.0 = 3.0; overspending by 3.0 (used 8.0) drains the remaining 3.0.
        permit.settle(8.0);
        // Immediate acquire for 1.0 must fail before refill.
        assert_eq!(
            pool.acquire(&["rd"], Priority::Interactive, 1.0, Instant::now())
                .await
                .err(),
            Some(BudgetError::TimedOut)
        );
        // After 1s of refill at 1.0/s, 1.0 token is available again.
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(
            pool.acquire(&["rd"], Priority::Interactive, 1.0, Instant::now())
                .await
                .is_ok()
        );
    }
}
