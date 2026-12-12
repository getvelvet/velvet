//! A small, independent cache of read-only WIT observations. No account
//! listing, link resolution, probing, or writes to the debrid cache here.

use std::collections::VecDeque;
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
        self.task.abort();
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

    pub fn forget(&self, provider: &str, hash: &str, generation: u64) {
        self.entries.lock().unwrap().retain(|e| {
            e.pack.provider != provider || e.pack.hash != hash || e.pack.generation != generation
        });
    }

    /// Exactly one flight per supplier/hash/generation. Busy callers never
    /// enqueue an unbounded backlog behind interactive plays.
    pub fn request(&self, state: &BrainState, pack: &Pack) -> Option<Read> {
        if !state.plugins.debrid_capabilities(&pack.provider)?.inspect {
            return None;
        }
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|e| e.valid() && e.pack.generation == state.plugins.credential_generation());
        if let Some(entry) = entries.iter().find(|e| &e.pack == pack) {
            return Some(entry.read.clone());
        }
        if pack.generation != state.plugins.credential_generation() {
            return None;
        }
        let slot = self.workers.clone().try_acquire_owned().ok()?;
        let budget = state.preflight.budget.clone();
        let host = state.plugins.clone();
        let key = pack.clone();
        let (publish, read) = watch::channel(None);
        let task = tokio::spawn(async move {
            let _slot = slot;
            let answer = timeout(DEADLINE, inspect(&host, &budget, &key))
                .await
                .ok()
                .flatten();
            let _ = publish.send(Some(Observation::new(answer)));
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
            && observed.inventory.is_none()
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
) -> Option<TorrentInventory> {
    let provider = pack.provider.as_str();
    let permit = budget
        .inspect(
            provider,
            host.resolve_allowance(provider),
            Instant::now() + PERMIT_WAIT,
        )
        .await
        .ok()?;
    if host.credential_generation() != pack.generation {
        permit.settle(0.);
        return None;
    }
    // The host also enforces ReadOnly mode and the per-call allowance.
    let (result, meter) = host.inspect_debrid(provider, &pack.hash).await;
    permit.settle(f64::from(meter.requests));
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
    if meter.monthly_limit || meter.refused != 0 || host.credential_generation() != pack.generation
    {
        return None;
    }
    let inv = result.ok()?;
    // Reject, don't truncate. A duplicate outside a truncated view could
    // invalidate the one file we would otherwise have learned.
    (inv.files.len() <= MAX_FILES && inv.files.iter().all(|f| f.file_path.len() <= 1024))
        .then_some(inv)
}
