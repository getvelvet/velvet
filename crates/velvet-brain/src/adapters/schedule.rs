//! Periodic background sync, so what is added to a Jellyfin, Plex or WebDAV
//! library shows up without a manual sync, as it does for local folders.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use velvet_proto::{AdapterSyncReceipt, AdapterSyncState};

use super::{AdapterError, sync};
use crate::BrainState;

/// Leave a cold boot to the TV that is waiting for it.
const STARTUP_GRACE: Duration = Duration::from_secs(60);
/// How soon a new, changed or overdue adapter is noticed. Only reads memory.
const TICK: Duration = Duration::from_secs(30);
/// A failed sync takes the server's titles out of the library until the next
/// good one, so the first retry after a restart or a dropped packet is early.
const FIRST_RETRY: Duration = Duration::from_secs(60);
/// The slowest retry for a failure that only a person is likely to fix.
const SLOWEST_RETRY: Duration = Duration::from_secs(6 * 60 * 60);
const LONGEST_INTERVAL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

struct Entry {
    /// A changed configuration starts over, whatever failed before.
    generation: u64,
    due: Instant,
    failures: u32,
    /// The last successful sync taken into account, by its finish time.
    synced: Option<String>,
}

struct Schedule {
    interval: Duration,
    entries: HashMap<String, Entry>,
}

/// The finish time of a successful sync, whoever asked for it.
fn finished(receipt: Option<AdapterSyncReceipt>) -> Option<String> {
    receipt
        .filter(|r| r.state == AdapterSyncState::Ok)?
        .finished_at
}

impl Schedule {
    fn new(interval: Duration) -> Self {
        Self {
            interval: interval.min(LONGEST_INTERVAL),
            entries: HashMap::new(),
        }
    }

    /// The enabled adapters whose turn it is, longest overdue first.
    fn due(&mut self, state: &BrainState, now: Instant) -> Vec<String> {
        let adapters = &state.adapters;
        let enabled: HashMap<String, u64> = adapters
            .enabled_adapter_ids()
            .into_iter()
            .filter_map(|id| Some((adapters.active_runtime(&id)?.1, id)))
            .map(|(generation, id)| (id, generation))
            .collect();
        self.entries
            .retain(|id, entry| enabled.get(id) == Some(&entry.generation));
        for (id, generation) in enabled {
            let synced = finished(adapters.sync_receipt(&id));
            let known = self.entries.get(&id);
            // Somebody just synced it by hand. Count from there.
            if synced.is_some() && known.is_some_and(|e| e.synced != synced) {
                self.entries.insert(
                    id,
                    Entry {
                        generation,
                        due: now + self.interval,
                        failures: 0,
                        synced,
                    },
                );
            } else if known.is_none() {
                self.entries.insert(
                    id,
                    Entry {
                        generation,
                        due: now,
                        failures: 0,
                        synced,
                    },
                );
            }
        }
        let mut due: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, e)| e.due <= now)
            .map(|(id, e)| (e.due, id.clone()))
            .collect();
        due.sort();
        due.into_iter().map(|(_, id)| id).collect()
    }

    fn succeeded(&mut self, id: &str, receipt: AdapterSyncReceipt, now: Instant) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.due = now + self.interval;
            entry.failures = 0;
            entry.synced = finished(Some(receipt));
        }
    }

    /// Double the wait with every failure. A server that is away returns by
    /// itself and is asked at least once per interval. Anything else, such as
    /// a revoked token, is asked less and less.
    fn failed(&mut self, id: &str, error: &AdapterError, now: Instant) -> u32 {
        let Some(entry) = self.entries.get_mut(id) else {
            return 0;
        };
        let away = matches!(
            error,
            AdapterError::Timeout | AdapterError::Network | AdapterError::Status(502..=504)
        );
        // Asking a server that counts sign-ins or requests again at once
        // could lock the account out.
        let refused = matches!(
            error,
            AdapterError::Unauthorized | AdapterError::Status(403 | 429)
        );
        let first = if refused {
            self.interval
        } else {
            FIRST_RETRY.min(self.interval)
        };
        let slowest = if away {
            self.interval
        } else {
            SLOWEST_RETRY.max(self.interval)
        };
        entry.due = now
            + first
                .saturating_mul(1 << entry.failures.min(16))
                .min(slowest);
        entry.failures = entry.failures.saturating_add(1);
        entry.failures
    }

    /// Sync what is due, one server at a time.
    async fn run(&mut self, state: &BrainState) {
        for id in self.due(state, Instant::now()) {
            match sync::try_sync_adapter(state, &id).await {
                // A manual sync is at it. Its receipt sets the next turn, and
                // if it fails the next tick tries again.
                None => tracing::debug!(adapter = %id, "adapter is already syncing"),
                Some(Ok(receipt)) => {
                    tracing::debug!(adapter = %id, scanned = receipt.scanned, "adapter synced");
                    self.succeeded(&id, receipt, Instant::now());
                }
                Some(Err(error)) => {
                    let error_text = error.to_string();
                    match self.failed(&id, &error, Instant::now()) {
                        1 => {
                            tracing::warn!(adapter = %id, error = %error_text, "adapter sync failed; retrying in the background")
                        }
                        failures => {
                            tracing::debug!(adapter = %id, error = %error_text, failures, "adapter sync failed again")
                        }
                    }
                }
            }
        }
    }
}

impl BrainState {
    /// Keep the inventory of every enabled media-server adapter current.
    /// `catalog.adapter_sync_interval_mins = 0` leaves syncing to the user.
    pub fn spawn_adapter_sync(self: &Arc<Self>) -> Option<tokio::task::AbortHandle> {
        let minutes = self.config.adapter_sync_interval_mins;
        if minutes == 0 {
            return None;
        }
        let state = Arc::clone(self);
        let mut schedule = Schedule::new(Duration::from_secs(minutes.saturating_mul(60)));
        Some(
            tokio::spawn(async move {
                tokio::time::sleep(STARTUP_GRACE).await;
                loop {
                    schedule.run(&state).await;
                    tokio::time::sleep(TICK).await;
                }
            })
            .abort_handle(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::http::StatusCode;
    use tokio::sync::Semaphore;
    use velvet_plugins::AdapterSecret;
    use velvet_proto::AdapterKind;

    use super::*;
    use crate::season::radar::tests::brain;

    const MINUTE: Duration = Duration::from_secs(60);
    const INTERVAL: Duration = Duration::from_secs(15 * 60);

    /// An empty Jellyfin library on loopback that counts its crawls.
    struct Server {
        url: String,
        crawls: Arc<AtomicUsize>,
        /// Each crawl takes a permit before it is answered.
        gate: Arc<Semaphore>,
        status: Arc<std::sync::Mutex<StatusCode>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Server {
        async fn start() -> Self {
            use axum::{Json, response::IntoResponse};
            use serde_json::json;

            let crawls = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Semaphore::new(1000));
            let status = Arc::new(std::sync::Mutex::new(StatusCode::OK));
            let shared = (crawls.clone(), gate.clone(), status.clone());
            let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
                let (crawls, gate, status) = shared.clone();
                async move {
                    let status = *status.lock().unwrap();
                    if uri.path() == "/System/Info" {
                        crawls.fetch_add(1, Ordering::SeqCst);
                        gate.acquire().await.unwrap().forget();
                    }
                    if status != StatusCode::OK {
                        return status.into_response();
                    }
                    match uri.path() {
                        "/System/Info" => Json(json!({"Id": "fixture"})),
                        "/Users/Me" => Json(json!({"Id": "viewer"})),
                        _ => Json(json!({"Items": [], "TotalRecordCount": 0})),
                    }
                    .into_response()
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self {
                url,
                crawls,
                gate,
                status,
                task,
            }
        }

        fn secret(&self) -> AdapterSecret {
            AdapterSecret {
                kind: AdapterKind::Jellyfin,
                url: self.url.clone(),
                token: Some("fixture".into()),
                allow_private_network: true,
                enabled: true,
                ..Default::default()
            }
        }

        fn crawls(&self) -> usize {
            self.crawls.load(Ordering::SeqCst)
        }

        fn answer(&self, status: StatusCode) {
            *self.status.lock().unwrap() = status;
        }
    }

    fn configure(state: &BrainState, adapters: &[(&str, AdapterSecret)]) {
        state.adapters.replace_configs(
            &adapters
                .iter()
                .map(|(id, secret)| ((*id).to_owned(), secret.clone()))
                .collect(),
        );
    }

    fn ok(finished_at: &str) -> AdapterSyncReceipt {
        AdapterSyncReceipt {
            id: "den".into(),
            state: AdapterSyncState::Ok,
            scanned: 0,
            matched: 0,
            unmatched: 0,
            started_at: String::new(),
            finished_at: Some(finished_at.into()),
            error: None,
        }
    }

    #[tokio::test]
    async fn only_enabled_adapters_are_synced() {
        let (_dir, state) = brain().await;
        let server = Server::start().await;
        let disabled = AdapterSecret {
            enabled: false,
            ..server.secret()
        };
        let broken = AdapterSecret {
            problem: Some("unknown key".into()),
            ..server.secret()
        };
        configure(&state, &[("off", disabled.clone()), ("broken", broken)]);
        let mut schedule = Schedule::new(INTERVAL);
        schedule.run(&state).await;
        assert_eq!(server.crawls(), 0);

        // Added while the Brain runs: synced at the next tick, then it waits.
        configure(&state, &[("off", disabled), ("den", server.secret())]);
        for _ in 0..3 {
            schedule.run(&state).await;
        }
        assert_eq!(server.crawls(), 1);
        let receipt = state.adapters.sync_receipt("den").unwrap();
        assert_eq!(receipt.state, AdapterSyncState::Ok);
        assert!(state.adapters.sync_receipt("off").is_none());
        let scope = state.db.adapter_scope("den").await.unwrap().unwrap();
        assert_eq!(scope.status, "ok");

        let now = Instant::now();
        assert!(schedule.due(&state, now + INTERVAL - MINUTE).is_empty());
        assert_eq!(schedule.due(&state, now + INTERVAL), ["den"]);
        // Turned off in the meantime.
        configure(&state, &[]);
        assert!(schedule.due(&state, now + INTERVAL).is_empty());
    }

    #[tokio::test]
    async fn a_running_manual_sync_is_neither_repeated_nor_waited_for() {
        let (_dir, state) = brain().await;
        let server = Server::start().await;
        configure(&state, &[("den", server.secret())]);
        server.gate.forget_permits(1000);
        let manual = tokio::spawn({
            let state = state.clone();
            async move { sync::sync_adapter(&state, "den").await }
        });
        while server.crawls() == 0 {
            tokio::task::yield_now().await;
        }

        let mut schedule = Schedule::new(INTERVAL);
        schedule.run(&state).await;
        assert!(!manual.is_finished());
        assert_eq!(server.crawls(), 1);
        assert_eq!(
            state.adapters.sync_receipt("den").unwrap().state,
            AdapterSyncState::Syncing,
            "the manual sync keeps its receipt"
        );

        server.gate.add_permits(1000);
        manual.await.unwrap().unwrap();
        schedule.run(&state).await;
        assert_eq!(server.crawls(), 1, "the manual sync counts as this turn");
        assert!(schedule.due(&state, Instant::now()).is_empty());
        assert_eq!(schedule.due(&state, Instant::now() + INTERVAL), ["den"]);
    }

    #[tokio::test]
    async fn failures_are_recorded_and_back_off() {
        let (_dir, state) = brain().await;
        let server = Server::start().await;
        server.answer(StatusCode::SERVICE_UNAVAILABLE);
        configure(&state, &[("den", server.secret())]);
        let mut schedule = Schedule::new(INTERVAL);
        for _ in 0..3 {
            schedule.run(&state).await;
        }
        assert_eq!(server.crawls(), 1, "no second try before the backoff ends");
        let scope = state.db.adapter_scope("den").await.unwrap().unwrap();
        assert_eq!(scope.status, "unreachable");
        assert!(scope.last_error.is_some());

        // The wait in minutes after each failure in a row.
        let waits = |error: AdapterError, tries: usize| {
            let mut schedule = Schedule::new(INTERVAL);
            let now = Instant::now();
            schedule.due(&state, now);
            (0..tries)
                .map(|_| {
                    schedule.failed("den", &error, now);
                    (schedule.entries["den"].due - now).as_secs() / 60
                })
                .collect::<Vec<_>>()
        };
        for error in [
            AdapterError::Network,
            AdapterError::Timeout,
            AdapterError::Status(503),
        ] {
            assert_eq!(waits(error, 6), [1, 2, 4, 8, 15, 15]);
        }
        assert_eq!(
            waits(AdapterError::InvalidResponse, 10),
            [1, 2, 4, 8, 16, 32, 64, 128, 256, 360]
        );
        assert_eq!(
            waits(AdapterError::Unauthorized, 6),
            [15, 30, 60, 120, 240, 360]
        );
        assert_eq!(*waits(AdapterError::Unauthorized, 80).last().unwrap(), 360);
    }

    #[tokio::test]
    async fn a_fix_ends_the_backoff() {
        let (_dir, state) = brain().await;
        let secret = AdapterSecret {
            kind: AdapterKind::Jellyfin,
            url: "https://fixture.invalid".into(),
            enabled: true,
            ..Default::default()
        };
        configure(&state, &[("den", secret.clone())]);
        let mut schedule = Schedule::new(INTERVAL);
        let now = Instant::now();
        let fail = |schedule: &mut Schedule| {
            for _ in 0..8 {
                schedule.failed("den", &AdapterError::Unauthorized, now);
            }
        };
        assert_eq!(schedule.due(&state, now), ["den"]);
        fail(&mut schedule);
        assert!(schedule.due(&state, now + INTERVAL).is_empty());

        // A manual sync works again.
        state.adapters.set_sync_receipt(ok("first"));
        assert!(schedule.due(&state, now).is_empty());
        assert_eq!(schedule.due(&state, now + INTERVAL), ["den"]);

        // The same receipt is old news for a later failure, but a new token isn't.
        fail(&mut schedule);
        assert!(schedule.due(&state, now + INTERVAL).is_empty());
        let rotated = AdapterSecret {
            token: Some("new".into()),
            ..secret
        };
        configure(&state, &[("den", rotated)]);
        assert_eq!(schedule.due(&state, now), ["den"]);
    }

    #[tokio::test]
    async fn zero_turns_the_periodic_sync_off() {
        let (dir, _) = brain().await;
        for (minutes, runs) in [(0, false), (15, true), (u64::MAX, true)] {
            let config = crate::BrainConfig {
                data_dir: dir.path().join(minutes.to_string()),
                plugins_dir: dir.path().join("plugins"),
                secrets_path: dir.path().join("none"),
                adapter_sync_interval_mins: minutes,
                update_check: false,
                ..Default::default()
            };
            let state = Arc::new(BrainState::new(config, Default::default()).await.unwrap());
            let handle = state.spawn_adapter_sync();
            assert_eq!(handle.is_some(), runs);
            if let Some(handle) = handle {
                handle.abort();
            }
            // The longest interval still fits the clock.
            let interval = Duration::from_secs(minutes.saturating_mul(60));
            let _ = Instant::now() + Schedule::new(interval).interval;
        }
    }
}
