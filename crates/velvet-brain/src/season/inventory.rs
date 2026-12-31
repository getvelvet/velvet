//! A small, independent cache of read-only WIT observations. No account
//! listing, link resolution, probing, or writes to the debrid cache here.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Semaphore, watch};
use tokio::time::{Instant, timeout};
use velvet_plugins::{CacheAnswer, DebridFailure, PluginHost, TorrentInventory};

use crate::BrainState;
use crate::preflight::budget::DebridBudgetPool;

const MAX_ENTRIES: usize = 48;
const WORKERS: usize = 3;
const DEADLINE: Duration = Duration::from_secs(2);
const PERMIT_WAIT: Duration = Duration::from_millis(600);
const POSITIVE_TTL: Duration = Duration::from_secs(5 * 60);
const RETRY: Duration = Duration::from_secs(20);
pub(super) const MAX_FILES: usize = 256;

pub(super) enum Caller {
    Interactive,
    Discovery,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Pack {
    pub provider: String,
    pub hash: String,
    pub generation: u64,
}

#[derive(Clone)]
pub(super) struct Observation {
    pub inventory: Option<Arc<TorrentInventory>>,
    until: Instant,
}

impl Observation {
    fn new(inventory: Option<TorrentInventory>) -> Self {
        let positive = inventory
            .as_ref()
            .is_some_and(|i| i.cache == CacheAnswer::Ready && i.complete && !i.files.is_empty());
        Self {
            inventory: inventory.map(Arc::new),
            until: Instant::now() + if positive { POSITIVE_TTL } else { RETRY },
        }
    }
}

type Read = watch::Receiver<Option<Observation>>;
struct Entry {
    id: uuid::Uuid,
    pack: Pack,
    read: Read,
    task: tokio::task::AbortHandle,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if self.read.borrow().is_none() {
            self.task.abort();
        }
    }
}

impl Entry {
    fn valid(&self) -> bool {
        match self.read.borrow().as_ref() {
            Some(value) => Instant::now() < value.until,
            None => !self.task.is_finished(),
        }
    }
}

pub(super) struct Cache {
    entries: Mutex<VecDeque<Entry>>,
    workers: Arc<Semaphore>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            workers: Arc::new(Semaphore::new(WORKERS)),
        }
    }
}

impl Cache {
    pub fn clear(&self) {
        self.entries.lock().unwrap().clear();
    }

    pub fn forget(&self, generation: u64, lost: &HashSet<(&str, &str)>) {
        self.entries.lock().unwrap().retain(|e| {
            e.pack.generation != generation
                || !lost.contains(&(e.pack.provider.as_str(), e.pack.hash.as_str()))
                // Keep the short-lived rejection so a saved mapping cannot
                // fill the gap as if inspection had merely timed out.
                || e.read.borrow().as_ref().and_then(|o| o.inventory.as_ref())
                    .is_some_and(|i| i.cache == CacheAnswer::Unavailable)
        });
    }

    /// Exactly one flight per supplier/hash/generation. Busy callers never
    /// enqueue an unbounded backlog behind interactive plays.
    pub fn request(&self, state: &Arc<BrainState>, pack: &Pack, caller: Caller) -> Option<Read> {
        if !state.plugins.debrid_capabilities(&pack.provider)?.inspect {
            return None;
        }
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|e| e.valid() && e.pack.generation == state.plugins.provider_generation());
        if let Some(entry) = entries.iter().find(|e| &e.pack == pack) {
            return Some(entry.read.clone());
        }
        if pack.generation != state.plugins.provider_generation() {
            return None;
        }
        let slot = self.workers.clone().try_acquire_owned().ok()?;
        let budget = state.preflight.budget.clone();
        let host = state.plugins.clone();
        let key = pack.clone();
        let refresher = (pack.provider == "realdebrid").then(|| state.realdebrid_refresher());
        let interactive = matches!(caller, Caller::Interactive).then(|| Arc::downgrade(state));
        let (publish, read) = watch::channel(None);
        let task = tokio::spawn(async move {
            let answer = timeout(DEADLINE, inspect(&host, &budget, &key, refresher.as_ref()))
                .await
                .ok()
                .flatten();
            drop(slot);
            let lost = answer
                .as_ref()
                .is_some_and(|i| i.cache == CacheAnswer::Unavailable);
            let _ = publish.send(Some(Observation::new(answer)));
            // A picker can stop waiting long before this flight finishes.
            // The worker instead collects its own losses in the scan, so
            // they don't cancel the rest of that observation.
            if lost && let Some(state) = interactive.and_then(|weak| weak.upgrade()) {
                state
                    .radar_sources_lost(key.generation, [(key.provider, key.hash)].into())
                    .await;
            }
        });
        if entries.len() == MAX_ENTRIES {
            entries.pop_front();
        }
        entries.push_back(Entry {
            id: uuid::Uuid::new_v4(),
            pack: pack.clone(),
            read: read.clone(),
            task: task.abort_handle(),
        });
        Some(read)
    }

    /// A new observation of the same hash cannot revive a superseded offer.
    /// Issue provisional offers only while this inspection is still pending.
    pub fn flight(&self, pack: &Pack) -> Option<uuid::Uuid> {
        let entries = self.entries.lock().unwrap();
        let entry = entries.iter().find(|e| &e.pack == pack && e.valid())?;
        if let Some(observed) = entry.read.borrow().as_ref()
            && observed
                .inventory
                .as_ref()
                .is_none_or(|i| i.cache == CacheAnswer::Unavailable)
        {
            return None;
        }
        Some(entry.id)
    }

    pub fn current(&self, pack: &Pack) -> Option<Arc<TorrentInventory>> {
        let entries = self.entries.lock().unwrap();
        let entry = entries.iter().find(|e| &e.pack == pack && e.valid())?;
        entry.read.borrow().as_ref()?.inventory.clone()
    }
}

async fn inspect(
    host: &PluginHost,
    budget: &DebridBudgetPool,
    pack: &Pack,
    refresher: Option<&crate::setup::RealDebridRefresher>,
) -> Option<TorrentInventory> {
    let provider = pack.provider.as_str();
    if let Some(r) = refresher {
        let _ = r
            .refresh_if_needed(crate::setup::RealDebridRefreshTrigger::OnDemand)
            .await;
    }
    let permit = budget
        .inspect(
            provider,
            host.resolve_allowance(provider),
            Instant::now() + PERMIT_WAIT,
        )
        .await
        .ok()?;
    if host.provider_generation() != pack.generation {
        permit.settle(0.);
        return None;
    }
    let rd_token_before = refresher.and_then(|r| r.oauth_access_token());
    // The host also enforces ReadOnly mode and the per-call allowance.
    let (mut result, mut meter) = host.inspect_debrid(provider, &pack.hash).await;
    permit.settle(f64::from(meter.requests));
    if host.provider_generation() != pack.generation {
        return None;
    }
    if crate::setup::is_realdebrid_auth_failure(provider, result.as_ref().err(), &meter)
        && let (Some(r), Some(failed_token)) = (refresher, rd_token_before)
        && let Some(new_token) = r
            .refresh_if_needed(crate::setup::RealDebridRefreshTrigger::Forced(
                &failed_token,
            ))
            .await
        && new_token != failed_token
        && host.provider_generation() == pack.generation
    {
        let retry_permit = budget
            .inspect(
                provider,
                host.resolve_allowance(provider),
                Instant::now() + PERMIT_WAIT,
            )
            .await
            .ok()?;
        if host.provider_generation() != pack.generation {
            retry_permit.settle(0.);
            return None;
        }
        (result, meter) = host.inspect_debrid(provider, &pack.hash).await;
        retry_permit.settle(f64::from(meter.requests));
        if host.provider_generation() != pack.generation {
            return None;
        }
    }
    let limited = match result.as_ref() {
        Err(DebridFailure::RateLimited { retry_after }) => Some(*retry_after),
        _ => None,
    };
    if meter.rate_limited || limited.is_some() {
        budget.penalize(
            provider,
            meter
                .retry_after
                .or(limited.flatten())
                .unwrap_or(Duration::from_secs(30)),
        );
        return None;
    }
    if meter.monthly_limit || meter.mutation_blocked || meter.refused != 0 {
        return None;
    }
    let inv = match result {
        Ok(inv) => inv,
        Err(DebridFailure::NotCached) => TorrentInventory {
            cache: CacheAnswer::Unavailable,
            files: Vec::new(),
            complete: true,
        },
        Err(_) => return None,
    };
    // Reject, don't truncate. A duplicate outside a truncated view could
    // invalidate the one file we would otherwise have learned.
    (inv.files.len() <= MAX_FILES && inv.files.iter().all(|f| f.file_path.len() <= 1024))
        .then_some(inv)
}
