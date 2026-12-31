//! Passive observations and bounded, credential-free account snapshots.
//! Only the configured inventory can allocate entries. No network I/O under a lock.
use crate::{
    BrainState,
    preflight::budget::Priority,
    providers::{self, Outcome},
};
use chrono::Utc;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::time::Instant;
use velvet_plugins::{
    DebridFailure as D, FetchFailure as F, KNOWN_SLOTS, MeterSnapshot, SecretConfig,
    secret_for_slot,
};
use velvet_proto::{
    HealthState as H, ProviderStatus, RuntimeHealth, ServiceStatus, Subscription, SystemStatus,
};

const WINDOW: Duration = Duration::from_secs(300);
const TTL: Duration = Duration::from_secs(8 * 3600);
const DEBOUNCE: Duration = Duration::from_secs(900);

pub(crate) fn public_id(id: &str) -> &str {
    match id {
        "realdebrid" | "premiumize" | "torbox" | "alldebrid" | "trakt" | "tmdb" | "mdblist"
        | "anilist" | "nyaa" | "seadex" => id,
        _ => "provider",
    }
}

pub(crate) fn failure_reason(m: MeterSnapshot, err: Option<&D>) -> Option<&'static str> {
    if m.monthly_limit || matches!(m.failure, Some(F::Http(402))) {
        return Some("quota_exceeded");
    }
    if m.rate_limited || matches!(err, Some(D::RateLimited { .. })) {
        return Some("rate_limited");
    }
    if matches!(err, Some(D::AuthFailed)) {
        return Some("auth_failed");
    }
    Some(match m.failure {
        Some(F::Http(401)) => "auth_failed",
        Some(F::Timeout) => "timeout",
        Some(F::Transport) => "unreachable",
        Some(F::Busy | F::Policy) => "check_incomplete",
        Some(_) => "degraded",
        None if m.refused > 0 || err.is_some() => "check_incomplete",
        None => return None,
    })
}

#[derive(Default)]
struct Entry {
    revision: u64,
    samples: VecDeque<(Instant, H)>,
    observed: Option<chrono::DateTime<Utc>>,
    cooldown: Option<Instant>,
    account: Option<Subscription>,
    // An explicit account rejection survives idle time between long-TTL polls.
    rejection: Option<(Instant, H)>,
    next: Option<Instant>,
    reactive: Option<Instant>,
    pending: bool,
    inflight: bool,
    // A cancelled claim must not hand an older success to its waiters.
    claim_status: Option<ProviderStatus>,
    last_probe: Option<ProviderStatus>,
}
impl Entry {
    fn record(&mut self, now: Instant, h: H, wait: Option<Duration>) {
        self.observed = Some(Utc::now());
        if self.samples.len() == 32 {
            self.samples.pop_front();
        }
        if h == H::Healthy
            && let Some((at, _)) = self.rejection
            && self.samples.back().is_some_and(|&(last, prev)| {
                last >= at && prev == H::Healthy && now.duration_since(last) < WINDOW
            })
        {
            self.rejection = None;
            self.last_probe = None;
        }
        self.samples.push_back((now, h));
        if h == H::RateLimited {
            self.cooldown = self
                .cooldown
                .max(Some(now + wait.unwrap_or(Duration::from_secs(30))));
        }
        if matches!(
            h,
            H::AuthFailed | H::QuotaExceeded | H::Unreachable | H::Degraded
        ) && !self.inflight
            && self.reactive.is_none_or(|at| now >= at)
        {
            self.pending = true;
        }
    }
    fn schedule(&mut self, now: Instant, utc: chrono::DateTime<Utc>, interval: Duration) {
        let mut next =
            now + interval + Duration::from_secs(utc.timestamp_subsec_millis() as u64 % 901);
        if let Some(s) = self.account.as_ref().filter(|s| !s.stale) {
            for boundary in [s.expires_at, s.quota_reset_at].into_iter().flatten() {
                if boundary > utc {
                    next = next.min(now + (boundary - utc).to_std().unwrap_or(interval));
                }
            }
        }
        self.next = Some(next);
    }
    fn snapshot(&self, now: Instant) -> (RuntimeHealth, Option<Subscription>) {
        let utc = Utc::now();
        let mut sub = self
            .account
            .clone()
            .filter(|s| utc.signed_duration_since(s.checked_at).num_hours() < 24);
        if let Some(s) = &mut sub {
            s.stale |= utc.signed_duration_since(s.checked_at).num_hours() >= 9;
            if let Some(end) = s.expires_at {
                s.days_remaining =
                    Some(((end - utc).num_seconds().max(0) as u64).div_ceil(86400) as u32);
                if !s.stale && end <= utc {
                    s.state = "expired".into();
                }
            }
            if s.quota_reset_at.is_some_and(|at| at <= utc) {
                s.quota_used_pct = None;
            }
        }
        let retry = self
            .cooldown
            .filter(|at| *at > now)
            .map(|at| (at - now).as_millis().div_ceil(1000) as u64);
        let mut state = H::Unknown;
        let mut recent = VecDeque::new();
        for &(t, h) in self
            .samples
            .iter()
            .filter(|(t, _)| now.duration_since(*t) < WINDOW)
        {
            if h == H::RateLimited {
                continue;
            }
            recent.push_front((t, h));
            recent.truncate(5);
            let normal = recent.iter().take_while(|(_, s)| *s == H::Healthy).count();
            state = if matches!(h, H::AuthFailed | H::QuotaExceeded) {
                h
            } else if normal >= 2 {
                H::Healthy
            } else if h == H::Unreachable
                && recent.get(1).is_some_and(|(at, s)| {
                    *s == h && t.duration_since(*at) <= Duration::from_secs(60)
                })
            {
                H::Unreachable
            } else if recent
                .iter()
                .filter(|(_, s)| matches!(s, H::Unreachable | H::Degraded))
                .count()
                >= 2
            {
                H::Degraded
            } else if recent.iter().filter(|(_, s)| *s == H::Slow).count() >= 3 {
                H::Slow
            } else if state == H::Unknown && matches!(h, H::Healthy | H::Slow) {
                H::Healthy
            } else {
                state
            };
        }
        if let Some((at, rejection)) = self.rejection
            && now.duration_since(at) < TTL + DEBOUNCE
        {
            state = rejection;
        }
        if retry.is_some() {
            state = H::RateLimited;
        }
        if let Some(s) = &sub
            && !s.stale
        {
            if s.quota_used_pct == Some(100.) {
                state = H::QuotaExceeded;
            }
            if s.state == "expired" {
                state = H::Expired;
            }
        }
        (
            RuntimeHealth {
                state,
                retry_after_secs: retry,
                observed_at: self.observed,
            },
            sub,
        )
    }
}

#[derive(Default)]
pub(crate) struct ProviderHealthTracker {
    entries: Mutex<HashMap<String, Entry>>,
    failures: Mutex<HashMap<String, Instant>>,
    wake: tokio::sync::Notify,
    published: tokio::sync::Notify,
}

impl ProviderHealthTracker {
    pub fn changed(&self, old: &SecretConfig, new: &SecretConfig) {
        let mut entries = self.entries.lock().unwrap();
        for slot in KNOWN_SLOTS {
            let id = slot.name;
            if secret_for_slot(id, old) != secret_for_slot(id, new)
                || (id == "trakt"
                    && crate::setup::trakt_fingerprint_from_secrets(old)
                        != crate::setup::trakt_fingerprint_from_secrets(new))
            {
                let entry = entries.entry(id.into()).or_default();
                *entry = Entry {
                    revision: entry.revision + 1,
                    ..Default::default()
                };
            }
        }
        entries.retain(|k, _| {
            if let Some(id) = k.strip_prefix("server:") {
                old.adapters.get(id) == new.adapters.get(id)
            } else {
                old.addons.get(k) == new.addons.get(k)
            }
        });
        self.wake.notify_one();
    }
    pub fn snapshot(&self, id: &str) -> (RuntimeHealth, Option<Subscription>) {
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .map(|e| e.snapshot(Instant::now()))
            .unwrap_or_default()
    }
    pub fn record(&self, id: &str, h: H, wait: Option<Duration>) {
        self.record_current(id, None, h, wait);
    }
    fn record_current(&self, id: &str, revision: Option<u64>, h: H, wait: Option<Duration>) {
        let mut entries = self.entries.lock().unwrap();
        let e = entries.entry(id.into()).or_default();
        if revision.is_some_and(|r| r != e.revision) {
            return;
        }
        e.record(Instant::now(), h, wait);
        if e.pending
            && KNOWN_SLOTS
                .iter()
                .any(|slot| slot.name == id && slot.role == "debrid")
        {
            self.wake.notify_one();
        }
    }
    fn suspect(&self, id: &str, wan: &Arc<crate::wan::WanMonitor>) {
        // Unknown plugins and aliases cannot establish independent public origins.
        if public_id(id) == "provider" {
            return;
        }
        let mut failures = self.failures.lock().unwrap();
        failures.retain(|_, t| t.elapsed() < Duration::from_secs(30));
        failures.insert(id.into(), Instant::now());
        if failures.len() >= 2 {
            failures.clear();
            wan.suspect();
        }
    }
}

#[derive(Debug)]
pub(crate) struct Observer(pub Weak<BrainState>);
impl velvet_plugins::HealthObserver for Observer {
    fn revision(&self, id: &str) -> u64 {
        self.0
            .upgrade()
            .and_then(|b| b.health.entries.lock().unwrap().get(id).map(|e| e.revision))
            .unwrap_or_default()
    }
    fn public_response(&self) {
        if let Some(b) = self.0.upgrade() {
            b.health.failures.lock().unwrap().clear();
            b.wan.note_ok();
        }
    }
    fn completed(
        &self,
        id: &str,
        health_generation: u64,
        revision: u64,
        m: MeterSnapshot,
        elapsed: Duration,
        public: bool,
    ) {
        let Some(b) = self.0.upgrade() else { return };
        // Credential publishers hold the write side through health.changed(),
        // including OAuth rotation which preserves the provider generation.
        let credentials = b.secrets.read().unwrap();
        // Component reloads take the host context write lock independently.
        // Keep its read side through both WAN and health publication.
        let Some(_generation) = b.plugins.guard_health_generation(health_generation) else {
            return;
        };
        if m.unavailable
            || m.requests == 0
            || (m.refused > 0 && m.failure.is_none() && !m.rate_limited && !m.monthly_limit)
            || !public
            || matches!(m.failure, Some(F::Busy | F::Policy))
        {
            return;
        }
        let threshold = if m.op("cache-check") > 0 {
            1500
        } else if m.requests > 1 {
            8000
        } else {
            3000
        };
        let h = match failure_reason(m, None) {
            Some("auth_failed") => {
                // Defer passive AuthFailed for recoverable Real-Debrid OAuth
                // sessions until the call site's single-flight refresh fails or
                // the retry itself is rejected (when post-rotation cooldown is active).
                if id == "realdebrid" && b.can_attempt_realdebrid_forced_refresh(&credentials) {
                    return;
                }
                H::AuthFailed
            }
            Some("quota_exceeded") => H::QuotaExceeded,
            Some("rate_limited") => H::RateLimited,
            Some("timeout" | "unreachable") => {
                if m.status == 0 {
                    b.health.suspect(id, &b.wan);
                }
                H::Unreachable
            }
            Some(_) => H::Degraded,
            None if elapsed.as_millis() >= threshold => H::Slow,
            None => H::Healthy,
        };
        b.health
            .record_current(id, Some(revision), h, m.retry_after);
    }
}

impl BrainState {
    pub(crate) fn system_status(&self, restricted: bool, locked: bool) -> SystemStatus {
        let mut rows = Vec::new();
        let mut add = |id: &str, name: &str, kind: &str| {
            if restricted && matches!(kind, "debrid" | "addon" | "scraper") {
                return;
            }
            let (mut runtime_health, sub) = self.health.snapshot(id);
            if (locked || restricted)
                && matches!(runtime_health.state, H::Expired | H::QuotaExceeded)
            {
                runtime_health.state = H::Degraded;
            }
            rows.push(ServiceStatus {
                provider: name.into(),
                kind: kind.into(),
                runtime_health,
                subscription: sub.filter(|_| !locked && !restricted),
            });
        };
        let secrets = self.secrets.read().unwrap();
        for slot in KNOWN_SLOTS {
            if secret_for_slot(slot.name, &secrets).is_some() {
                add(slot.name, slot.name, slot.role);
            }
        }
        for plugin in self.plugins.loaded_plugins() {
            if KNOWN_SLOTS.iter().any(|s| s.name == plugin.id) {
                continue;
            }
            if let Some(role) = plugin
                .roles
                .iter()
                .find(|r| matches!(r.as_str(), "catalog" | "metadata" | "scraper" | "debrid"))
            {
                if role == "scraper" && !self.plugins.builtin_scrapers_enabled() {
                    continue;
                }
                add(&plugin.id, public_id(&plugin.id), role);
            }
        }
        for (i, id) in secrets.addons.keys().enumerate() {
            add(id, &format!("addon_{}", i + 1), "addon");
        }
        for (i, id) in self.adapters.enabled_adapter_ids().iter().enumerate() {
            add(
                &format!("server:{id}"),
                &format!("server_{}", i + 1),
                "media_server",
            );
        }
        let severity = |r: &ServiceStatus| {
            if !matches!(r.runtime_health.state, H::Unknown | H::Healthy) {
                3
            } else if r
                .subscription
                .as_ref()
                .is_some_and(|s| !s.stale && s.days_remaining.is_some_and(|n| n <= 7))
            {
                2
            } else if r.runtime_health.state == H::Healthy {
                1
            } else {
                0
            }
        };
        rows.sort_by_key(|r| std::cmp::Reverse(severity(r)));
        let summary = if self.wan.is_offline() {
            "offline"
        } else {
            match rows.first().map(severity) {
                Some(3) => "degraded",
                Some(2) => "attention",
                Some(1) => "healthy",
                _ => "unknown",
            }
        };
        SystemStatus {
            summary: summary.into(),
            internet: self.wan.state().as_str().into(),
            providers: rows,
        }
    }

    pub fn spawn_account_health(self: &Arc<Self>) -> tokio::task::AbortHandle {
        let b = self.clone();
        tokio::spawn(async move {
            use futures::StreamExt;
            tokio::time::sleep(Duration::from_secs(15)).await;
            loop {
                if !b.wan.is_offline() {
                    futures::stream::iter(KNOWN_SLOTS)
                        .for_each_concurrent(2, |slot| async {
                            if slot.name != "tmdb" {
                                b.poll_account(slot.name, slot.role == "debrid", false)
                                    .await;
                            }
                        })
                        .await;
                }
                tokio::select! {
                    _ = b.health.wake.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            }
        })
        .abort_handle()
    }

    pub(crate) async fn manual_probe_status(
        self: &Arc<Self>,
        id: &str,
        debrid: bool,
    ) -> ProviderStatus {
        tokio::time::timeout(Duration::from_secs(7), self.poll_account(id, debrid, true))
            .await
            .ok()
            .flatten()
            .unwrap_or(ProviderStatus::Unreachable)
    }

    // Manual diagnostics and the quiet poller share claims, budgets and publication.
    async fn poll_account(
        self: &Arc<Self>,
        id: &str,
        debrid: bool,
        manual: bool,
    ) -> Option<ProviderStatus> {
        let mut joined = false;
        let (revision, key, token, fp) = loop {
            // Register before checking the claim to avoid missing its release.
            let done = self.health.published.notified();
            tokio::pin!(done);
            {
                let now = Instant::now();
                let secrets = self.secrets.read().unwrap();
                let key = secret_for_slot(id, &secrets)?;
                let mut entries = self.health.entries.lock().unwrap();
                let e = entries.entry(id.into()).or_default();
                if !e.inflight {
                    let reactive = debrid && e.pending && e.reactive.is_none_or(|t| t <= now);
                    if debrid && let Some(wait) = self.preflight.budget.cooldown(id) {
                        e.cooldown = e.cooldown.max(Some(now + wait));
                    }
                    if joined && (e.claim_status.is_some() || id != "realdebrid" || !manual) {
                        return e.claim_status;
                    }
                    if e.cooldown.is_some_and(|t| t > now) {
                        return e.last_probe;
                    }
                    if !manual && !reactive && e.next.is_some_and(|t| t > now) {
                        return None;
                    }
                    e.inflight = true;
                    e.claim_status = None;
                    e.pending = false;
                    if reactive {
                        e.reactive = Some(now + DEBOUNCE);
                    }
                    e.next = Some(now + Duration::from_secs(60));
                    break (
                        e.revision,
                        key.to_owned(),
                        (id == "trakt")
                            .then(|| {
                                secret_for_slot("trakt_access_token", &secrets).map(str::to_owned)
                            })
                            .flatten(),
                        (id == "trakt")
                            .then(|| crate::setup::trakt_fingerprint_from_secrets(&secrets))
                            .flatten(),
                    );
                }
                if !manual {
                    return None;
                }
                done.as_mut().enable();
            }
            joined = true;
            done.await;
        };
        let _claim = Claim(&self.health, id, revision);
        if let Some(previous) = token.as_deref() {
            let (_, current) = self.refresh_trakt_token_if_needed(None).await?;
            if previous != current {
                // Rotation publishes a new revision. Reclaim that slot.
                return self.probe_rotated_trakt(&current, manual).await;
            }
        }
        if id == "realdebrid"
            && let Some(current) = self
                .refresh_realdebrid_token_if_needed(if manual {
                    crate::setup::RealDebridRefreshTrigger::OnDemand
                } else {
                    crate::setup::RealDebridRefreshTrigger::Background
                })
                .await
            && current != key
        {
            // Rotation publishes a new revision. Reclaim that slot.
            return self.probe_rotated_realdebrid(&current, manual).await;
        }
        let mut permit = if debrid {
            let Ok(p) = self
                .preflight
                .budget
                .acquire(
                    &[id],
                    if manual {
                        Priority::Interactive
                    } else {
                        Priority::Background
                    },
                    1.,
                    Instant::now()
                        + if manual {
                            Duration::from_secs(2)
                        } else {
                            Duration::ZERO
                        },
                )
                .await
            else {
                return None;
            };
            Some(p)
        } else {
            None
        };
        let base = match id {
            "trakt" => Some(self.trakt_api_base()),
            "realdebrid" => Some(self.realdebrid_api_base()),
            _ => None,
        };
        let r = providers::probe(
            &self.provider_http,
            id,
            &key,
            token.as_deref(),
            base.as_deref(),
            Some(&self.wan),
        )
        .await;
        if let Some(prev) = token.as_deref()
            && r.status == velvet_proto::ProviderStatus::Invalid
            && let Some((_, current)) = self.refresh_trakt_token_if_needed(Some(prev)).await
            && current != prev
        {
            return self.probe_rotated_trakt(&current, manual).await;
        }
        if id == "realdebrid" && r.outcome == Outcome::Auth {
            // Release the debrid permit before awaiting network/disk token refresh.
            if let Some(p) = permit.take() {
                p.settle(1.);
            }
            if let Some(current) = self
                .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::Forced(
                    &key,
                ))
                .await
                && current != key
            {
                return self.probe_rotated_realdebrid(&current, manual).await;
            }
        }
        if manual && let Some(acct) = &r.account {
            self.set_trakt_account_for_session(fp.as_deref(), Some(acct.clone()))
                .await;
        }
        let result = self.publish_probe(id, revision, fp.as_deref(), r);
        if let Some(p) = permit {
            if let Some(Outcome::RateLimited(s)) = result.as_ref().map(|r| r.outcome) {
                self.preflight.budget.penalize(id, Duration::from_secs(s));
            }
            p.settle(1.);
        }
        result.map(|r| r.status)
    }

    async fn probe_rotated_trakt(
        self: &Arc<Self>,
        token: &str,
        manual: bool,
    ) -> Option<ProviderStatus> {
        let id = "trakt";
        let (key, revision) = {
            let secrets = self.secrets.read().unwrap();
            if secret_for_slot("trakt_access_token", &secrets) != Some(token) {
                return None;
            }
            let key = secret_for_slot(id, &secrets)?.to_owned();
            let mut entries = self.health.entries.lock().unwrap();
            let e = entries.entry(id.into()).or_default();
            if e.inflight {
                return None;
            }
            e.inflight = true;
            e.claim_status = None;
            (key, e.revision)
        };
        let _claim = Claim(&self.health, id, revision);
        let fp = crate::setup::trakt_session_fingerprint(&key, token);
        let r = providers::probe(
            &self.provider_http,
            id,
            &key,
            Some(token),
            Some(&self.trakt_api_base()),
            Some(&self.wan),
        )
        .await;
        if manual && let Some(acct) = &r.account {
            self.set_trakt_account_for_session(Some(&fp), Some(acct.clone()))
                .await;
        }
        self.publish_probe(id, revision, Some(&fp), r)
            .map(|r| r.status)
    }

    async fn probe_rotated_realdebrid(
        self: &Arc<Self>,
        token: &str,
        manual: bool,
    ) -> Option<ProviderStatus> {
        let id = "realdebrid";
        let mut joined = false;
        let revision = loop {
            let done = self.health.published.notified();
            tokio::pin!(done);
            {
                let secrets = self.secrets.read().unwrap();
                if secret_for_slot(id, &secrets) != Some(token) {
                    return None;
                }
                let mut entries = self.health.entries.lock().unwrap();
                let e = entries.entry(id.into()).or_default();
                if !e.inflight {
                    if joined && let Some(status) = e.claim_status {
                        return Some(status);
                    }
                    e.inflight = true;
                    e.claim_status = None;
                    break e.revision;
                }
                if !manual {
                    return None;
                }
                done.as_mut().enable();
            }
            joined = true;
            done.await;
        };
        let _claim = Claim(&self.health, id, revision);
        let Ok(permit) = self
            .preflight
            .budget
            .acquire(
                &[id],
                if manual {
                    Priority::Interactive
                } else {
                    Priority::Background
                },
                1.,
                Instant::now()
                    + if manual {
                        Duration::from_secs(2)
                    } else {
                        Duration::ZERO
                    },
            )
            .await
        else {
            return None;
        };
        let base = self.realdebrid_api_base();
        let r = providers::probe(
            &self.provider_http,
            id,
            token,
            None,
            Some(&base),
            Some(&self.wan),
        )
        .await;
        let result = self.publish_probe(id, revision, None, r);
        if let Some(Outcome::RateLimited(s)) = result.as_ref().map(|r| r.outcome) {
            self.preflight.budget.penalize(id, Duration::from_secs(s));
        }
        permit.settle(1.);
        result.map(|r| r.status)
    }

    fn publish_probe(
        &self,
        id: &str,
        revision: u64,
        fp: Option<&str>,
        r: providers::Probe,
    ) -> Option<providers::Probe> {
        let secrets = self.secrets.read().unwrap();
        if id == "trakt" && crate::setup::trakt_fingerprint_from_secrets(&secrets).as_deref() != fp
        {
            return None;
        }
        let mut entries = self.health.entries.lock().unwrap();
        let e = entries.get_mut(id)?;
        if e.revision != revision {
            return None;
        }
        let now = Instant::now();
        let mut delay = None;
        e.claim_status = Some(r.status);
        if !matches!(r.outcome, Outcome::RateLimited(_)) || e.last_probe.is_none() {
            e.last_probe = Some(r.status);
        }
        let h = match r.outcome {
            Outcome::Ok => {
                e.account = r.subscription.clone();
                H::Healthy
            }
            Outcome::Auth => H::AuthFailed,
            Outcome::Quota => H::QuotaExceeded,
            Outcome::RateLimited(s) => {
                delay = Some(Duration::from_secs(s));
                H::RateLimited
            }
            Outcome::Transport => {
                self.health.suspect(id, &self.wan);
                H::Unreachable
            }
            _ => H::Degraded,
        };
        match h {
            H::Healthy => e.rejection = None,
            H::AuthFailed | H::QuotaExceeded => e.rejection = Some((now, h)),
            _ => {}
        }
        if h != H::Healthy
            && let Some(s) = e.account.as_mut()
        {
            s.stale = true;
        }
        let interval = if matches!(h, H::Degraded | H::Unreachable | H::RateLimited) {
            DEBOUNCE
        } else {
            TTL
        };
        e.schedule(now, Utc::now(), interval);
        e.record(now, h, delay);
        Some(r)
    }
}

struct Claim<'a>(&'a ProviderHealthTracker, &'a str, u64);
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if let Some(e) = self.0.entries.lock().unwrap().get_mut(self.1)
            && e.revision == self.2
        {
            e.inflight = false;
        }
        self.0.published.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn manual_probe_joins_the_active_claim_then_reuses_status_during_cooldown() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let id = "premiumize";
        state.secrets.write().unwrap().premiumize_api_key = Some("test".into());
        state.health.entries.lock().unwrap().insert(
            id.into(),
            Entry {
                inflight: true,
                ..Default::default()
            },
        );
        let claim = Claim(&state.health, id, 0);
        let mut manual = std::pin::pin!(state.manual_probe_status(id, true));
        assert!(futures::poll!(&mut manual).is_pending());
        state
            .publish_probe(
                id,
                0,
                None,
                providers::Probe {
                    status: ProviderStatus::Invalid,
                    outcome: Outcome::Auth,
                    account: None,
                    subscription: None,
                },
            )
            .unwrap();
        drop(claim);
        assert_eq!(manual.await, ProviderStatus::Invalid);
        state.preflight.budget.penalize(id, Duration::from_secs(30));
        assert_eq!(
            state.manual_probe_status(id, true).await,
            ProviderStatus::Invalid
        );
        let (snapshot, _) = state.health.snapshot(id);
        assert_eq!(snapshot.state, H::RateLimited);
        assert!(snapshot.retry_after_secs.is_some());
    }

    #[tokio::test]
    async fn live_probe_timeout_never_reports_cached_success() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let id = "premiumize";
        state.secrets.write().unwrap().premiumize_api_key = Some("test".into());
        state.health.entries.lock().unwrap().insert(
            id.into(),
            Entry {
                inflight: true,
                last_probe: Some(ProviderStatus::Ok),
                ..Default::default()
            },
        );
        let claim = Claim(&state.health, id, 0);
        tokio::time::pause();
        let mut manual = std::pin::pin!(state.manual_probe_status(id, true));
        assert!(futures::poll!(&mut manual).is_pending());
        tokio::time::advance(Duration::from_secs(7)).await;
        assert_eq!(manual.await, ProviderStatus::Unreachable);
        drop(claim);
        state.preflight.budget.penalize(id, Duration::from_secs(30));
        assert_eq!(
            state.manual_probe_status(id, true).await,
            ProviderStatus::Ok
        );
    }

    #[test]
    fn two_normal_samples_recover_both_passive_and_polled_rejections() {
        let now = Instant::now();
        for state in [H::AuthFailed, H::QuotaExceeded, H::Degraded, H::Unreachable] {
            let mut e = Entry::default();
            e.record(now, state, None);
            e.record(now, state, None);
            e.record(now, H::Healthy, None);
            assert_ne!(e.snapshot(now).0.state, H::Healthy);
            e.record(now, H::Slow, None);
            assert_ne!(e.snapshot(now).0.state, H::Healthy);
            e.record(now, H::Healthy, None);
            assert_ne!(e.snapshot(now).0.state, H::Healthy);
            e.record(now, H::Healthy, None);
            assert_eq!(e.snapshot(now).0.state, H::Healthy);
        }
        let mut e = Entry {
            rejection: Some((now, H::AuthFailed)),
            ..Default::default()
        };
        e.record(now, H::AuthFailed, None);
        let later = now + WINDOW;
        e.record(later, H::Healthy, None);
        assert_eq!(e.snapshot(later).0.state, H::AuthFailed);
        e.record(later, H::Healthy, None);
        assert_eq!(e.snapshot(later).0.state, H::Healthy);
        assert!(e.rejection.is_none());
    }

    #[test]
    fn account_boundaries_preempt_jitter_and_token_rotation_rejects_passive_results() {
        let now = Instant::now();
        let utc = Utc::now();
        let mut e = Entry {
            account: Some(Subscription {
                expires_at: Some(utc + chrono::Duration::minutes(1)),
                quota_reset_at: Some(utc + chrono::Duration::minutes(2)),
                ..Default::default()
            }),
            ..Default::default()
        };
        e.schedule(now, utc, TTL);
        assert_eq!(e.next, Some(now + Duration::from_secs(60)));
        e.account.as_mut().unwrap().expires_at = None;
        e.schedule(now, utc, TTL);
        assert_eq!(e.next, Some(now + Duration::from_secs(120)));

        let tracker = ProviderHealthTracker::default();
        let mut old = SecretConfig {
            trakt_client_id: Some("client".into()),
            ..Default::default()
        };
        old.extra_slots
            .insert("trakt_access_token".into(), "previous".into());
        let mut new = old.clone();
        new.extra_slots
            .insert("trakt_access_token".into(), "next".into());
        tracker.changed(&old, &new);
        tracker.record_current("trakt", Some(0), H::AuthFailed, None);
        assert_eq!(tracker.snapshot("trakt").0.state, H::Unknown);
        tracker.record_current("trakt", Some(1), H::Healthy, None);
        assert_eq!(tracker.snapshot("trakt").0.state, H::Healthy);
    }

    #[test]
    fn monthly_limit_wins_over_backoff() {
        for m in [
            MeterSnapshot {
                rate_limited: true,
                monthly_limit: true,
                ..Default::default()
            },
            MeterSnapshot {
                failure: Some(F::Http(402)),
                ..Default::default()
            },
        ] {
            assert_eq!(failure_reason(m, None), Some("quota_exceeded"));
        }
    }

    #[test]
    fn window_recovery_backoff_and_expiry() {
        let mut e = Entry::default();
        let now = Instant::now();
        assert_eq!(e.snapshot(now).0.state, H::Unknown);
        for _ in 0..3 {
            e.record(now, H::Slow, None);
        }
        assert_eq!(e.snapshot(now).0.state, H::Slow);
        for _ in 0..2 {
            e.record(now, H::Unreachable, None);
        }
        assert_eq!(e.snapshot(now).0.state, H::Unreachable);
        assert!(e.pending);
        e.record(now, H::RateLimited, Some(Duration::from_secs(10)));
        for _ in 0..2 {
            e.record(now, H::Healthy, None);
        }
        assert_eq!(e.snapshot(now).0.retry_after_secs, Some(10));
        e.account = Some(Subscription {
            checked_at: Utc::now(),
            expires_at: Some(Utc::now() - chrono::Duration::seconds(1)),
            ..Default::default()
        });
        assert_eq!(e.snapshot(now).0.state, H::Expired);
        e.account.as_mut().unwrap().stale = true;
        assert_eq!(e.snapshot(now).0.state, H::RateLimited);
        assert_eq!(
            e.snapshot(now + Duration::from_secs(10)).0.state,
            H::Healthy
        );
        assert_eq!(e.snapshot(now + WINDOW).0.state, H::Unknown);
    }

    #[test]
    fn rotating_one_slot_keeps_other_accounts_and_fences_old_claims() {
        let tracker = ProviderHealthTracker::default();
        let mut entries = tracker.entries.lock().unwrap();
        entries.entry("torbox".into()).or_default().inflight = true;
        entries.entry("tmdb".into()).or_default().inflight = true;
        drop(entries);
        let old = SecretConfig::default();
        let mut new = old.clone();
        new.tmdb_api_key = Some("test".into());
        tracker.changed(&old, &new);
        let entries = tracker.entries.lock().unwrap();
        assert_eq!(entries["tmdb"].revision, 1);
        assert!(!entries["tmdb"].inflight);
        assert!(entries["torbox"].inflight);
        assert_eq!(entries["torbox"].revision, 0);
    }

    #[test]
    fn user_labels_never_become_public_ids() {
        assert_eq!(public_id("my-personal-addon"), "provider");
        assert_eq!(public_id("torbox"), "torbox");
    }

    #[tokio::test]
    async fn realdebrid_manual_probe_rotates_on_401_and_fails_closed_on_revoked_and_static_tokens()
    {
        use axum::{
            Json, Router,
            extract::Request,
            http::StatusCode,
            routing::{get, post},
        };
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let user_hits = Arc::new(AtomicUsize::new(0));
        let token_hits = Arc::new(AtomicUsize::new(0));
        let revoke_refresh = Arc::new(AtomicBool::new(false));
        let reject_all_user = Arc::new(AtomicBool::new(false));
        let uh = user_hits.clone();
        let th = token_hits.clone();
        let rr = revoke_refresh.clone();
        let rau = reject_all_user.clone();

        let app = Router::new()
            .route(
                "/rest/1.0/user",
                get(move |req: Request| {
                    let uh = uh.clone();
                    let rau = rau.clone();
                    async move {
                        uh.fetch_add(1, Ordering::Relaxed);
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok());
                        if !rau.load(Ordering::Relaxed) && auth == Some("Bearer rd-fresh-token") {
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({
                                    "id": 42,
                                    "type": "premium",
                                    "expiration": "2099-01-01T00:00:00Z"
                                })),
                            )
                        } else {
                            (
                                StatusCode::UNAUTHORIZED,
                                Json(serde_json::json!({"error": "bad_token", "error_code": 8})),
                            )
                        }
                    }
                }),
            )
            .route(
                "/oauth/v2/token",
                post(move || {
                    let th = th.clone();
                    let rr = rr.clone();
                    async move {
                        th.fetch_add(1, Ordering::Relaxed);
                        if rr.load(Ordering::Relaxed) {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({"error": "invalid_grant"})),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({
                                    "access_token": "rd-fresh-token",
                                    "refresh_token": "rd-refresh-2",
                                    "expires_in": 86400
                                })),
                            )
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("velvet-rd-health-{}", uuid::Uuid::new_v4()));
        let cfg = crate::config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut secrets = SecretConfig {
            realdebrid_api_key: Some("rd-expired-token".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("realdebrid_refresh_token".into(), "rd-refresh-1".into());
        secrets
            .extra_slots
            .insert("realdebrid_client_id".into(), "rd-cid".into());
        secrets
            .extra_slots
            .insert("realdebrid_client_secret".into(), "rd-csec".into());
        secrets.extra_slots.insert(
            "realdebrid_expires_at".into(),
            (Utc::now() + chrono::Duration::hours(12)).to_rfc3339(),
        );
        crate::config::write_secrets_atomic(&cfg.secrets_path, &secrets).unwrap();
        let mut state = BrainState::new(cfg, secrets).await.unwrap();
        state
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let state = Arc::new(state);

        // 1) Reactive 401 rotation recovers probe & updates runtime health + subscription.
        let status = state.manual_probe_status("realdebrid", true).await;
        assert_eq!(status, ProviderStatus::Ok);
        assert_eq!(token_hits.load(Ordering::Relaxed), 1);
        assert_eq!(user_hits.load(Ordering::Relaxed), 2);
        let (health, sub) = state.health.snapshot("realdebrid");
        assert_eq!(health.state, H::Healthy);
        assert_eq!(sub.as_ref().map(|s| s.state.as_str()), Some("active"));

        // 1b) Account-level refusal after successful rotation: post-rotation cooldown
        // suppresses further /oauth/v2/token exchanges on subsequent probes.
        reject_all_user.store(true, Ordering::Relaxed);
        user_hits.store(0, Ordering::Relaxed);
        token_hits.store(0, Ordering::Relaxed);
        let refused_status = state.manual_probe_status("realdebrid", true).await;
        assert_eq!(refused_status, ProviderStatus::Invalid);
        assert_eq!(user_hits.load(Ordering::Relaxed), 1);
        assert_eq!(token_hits.load(Ordering::Relaxed), 0);
        assert_eq!(state.health.snapshot("realdebrid").0.state, H::AuthFailed);
        reject_all_user.store(false, Ordering::Relaxed);

        // 2) Revoked refresh token fails closed with Invalid + AuthFailed and no retry loop.
        revoke_refresh.store(true, Ordering::Relaxed);
        {
            let mut s = state.secrets.write().unwrap();
            s.realdebrid_api_key = Some("rd-revoked-access".into());
            s.extra_slots.insert(
                "realdebrid_refresh_token".into(),
                "rd-revoked-refresh".into(),
            );
            s.extra_slots.insert(
                "realdebrid_expires_at".into(),
                (Utc::now() + chrono::Duration::hours(12)).to_rfc3339(),
            );
            crate::config::write_secrets_atomic(&state.config.secrets_path, &s).unwrap();
        }
        state.health.entries.lock().unwrap().clear();
        user_hits.store(0, Ordering::Relaxed);
        token_hits.store(0, Ordering::Relaxed);
        let revoked_status = state.manual_probe_status("realdebrid", true).await;
        assert_eq!(revoked_status, ProviderStatus::Invalid);
        assert_eq!(user_hits.load(Ordering::Relaxed), 1);
        assert_eq!(token_hits.load(Ordering::Relaxed), 1);
        assert_eq!(state.health.snapshot("realdebrid").0.state, H::AuthFailed);

        // 3) Permanent `/apitoken` 401 never hits /oauth/v2/token.
        state
            .update_secret_slot("realdebrid", Some("rd-bad-static-key".into()), false)
            .unwrap();
        user_hits.store(0, Ordering::Relaxed);
        token_hits.store(0, Ordering::Relaxed);
        let static_status = state.manual_probe_status("realdebrid", true).await;
        assert_eq!(static_status, ProviderStatus::Invalid);
        assert_eq!(user_hits.load(Ordering::Relaxed), 1);
        assert_eq!(token_hits.load(Ordering::Relaxed), 0);
        assert_eq!(state.health.snapshot("realdebrid").0.state, H::AuthFailed);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
