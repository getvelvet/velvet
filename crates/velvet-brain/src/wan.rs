//! Event-driven WAN reachability monitor for Velvet Brain.
//!
//! Zero background polling while healthy or idle:
//! - Passive [`WanMonitor::note_ok`] stamps every public HTTP response (including
//!   4xx/5xx from upstream hosts, which still prove the household's internet works).
//! - Only genuine public DNS/connect/transport failures trigger a single-flight
//!   two-target reachability check ([`WanMonitor::confirm_offline`]).
//! - Both independent public targets must fail — and no real traffic may succeed
//!   concurrently — before Brain transitions to [`WanState::Offline`].
//! - Only while [`WanState::Offline`] and at least one TV is connected does a
//!   bounded recovery loop (5s → 10s → 15s) run to detect restoration and wake
//!   held TV playback via [`RemoteEvent::BrainConnectivity`].

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::{TcpStream, lookup_host};

use crate::remote::RemoteHub;

// One non-DoH neutral host + one public resolver so router/Pi-hole DoH blocks
// cannot false-trigger a WAN outage when general internet access is working.
const PROBE_TARGETS: [&str; 2] = ["connectivitycheck.gstatic.com:443", "one.one.one.one:443"];
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const RECENT_OK_WINDOW: Duration = Duration::from_secs(3);
const CACHE_TTL: Duration = Duration::from_secs(4);
const RECOVERY_DELAYS: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(15),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WanState {
    Unknown = 0,
    Online = 1,
    Offline = 2,
}

impl WanState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Online,
            2 => Self::Offline,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Online => "online",
            Self::Offline => "offline",
        }
    }
}

pub trait WanProbe: Send + Sync {
    fn reach(&self, target: &'static str) -> Pin<Box<dyn Future<Output = bool> + Send>>;
}

/// Real DNS + TCP:443 probe against neutral public endpoints. Zero HTTP payload.
pub struct TcpWanProbe;

impl WanProbe for TcpWanProbe {
    fn reach(&self, target: &'static str) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async move {
            // Enforce one overall PROBE_TIMEOUT budget across DNS + concurrent TCP connects
            // so cached DNS records or blackholed IPv6 addresses cannot stretch a probe to 8-10s.
            tokio::time::timeout(PROBE_TIMEOUT, async {
                let Ok(addrs) = lookup_host(target).await else {
                    return false;
                };
                let addrs: Vec<_> = addrs.take(4).collect();
                if addrs.is_empty() {
                    return false;
                }
                let mut set = tokio::task::JoinSet::new();
                for addr in addrs {
                    set.spawn(async move { TcpStream::connect(addr).await.is_ok() });
                }
                while let Some(res) = set.join_next().await {
                    if matches!(res, Ok(true)) {
                        set.abort_all();
                        return true;
                    }
                }
                false
            })
            .await
            .unwrap_or(false)
        })
    }
}

/// Deterministic test probe that always reports WAN reachable so local 502 tests
/// never depend on host internet connectivity.
pub struct AlwaysOnlineProbe;

impl WanProbe for AlwaysOnlineProbe {
    fn reach(&self, _target: &'static str) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { true })
    }
}

struct TimingState {
    last_ok: Option<tokio::time::Instant>,
    last_probe: Option<(tokio::time::Instant, bool)>,
}

pub struct WanMonitor {
    state: AtomicU8,
    ok_seq: AtomicU64,
    timing: Mutex<TimingState>,
    probe_lock: tokio::sync::Mutex<()>,
    probe: Arc<dyn WanProbe>,
    hub: RemoteHub,
    recovery_running: AtomicBool,
    recovery_delays: [Duration; 3],
}

impl WanMonitor {
    pub fn new(hub: RemoteHub) -> Arc<Self> {
        Self::with_probe(hub, Arc::new(TcpWanProbe))
    }

    pub fn with_probe(hub: RemoteHub, probe: Arc<dyn WanProbe>) -> Arc<Self> {
        Arc::new(Self {
            state: AtomicU8::new(WanState::Unknown as u8),
            ok_seq: AtomicU64::new(0),
            timing: Mutex::new(TimingState {
                last_ok: None,
                last_probe: None,
            }),
            probe_lock: tokio::sync::Mutex::new(()),
            probe,
            hub,
            recovery_running: AtomicBool::new(false),
            recovery_delays: RECOVERY_DELAYS,
        })
    }

    pub fn state(&self) -> WanState {
        WanState::from_u8(self.state.load(Ordering::Acquire))
    }

    pub fn is_offline(&self) -> bool {
        self.state() == WanState::Offline
    }

    /// Stamp any HTTP response from a public host (including 4xx/5xx): proves
    /// WAN connectivity and immediately clears an offline verdict.
    pub fn note_ok(&self) {
        let now = tokio::time::Instant::now();
        let mut timing = self.timing.lock().unwrap_or_else(|e| e.into_inner());
        self.ok_seq.fetch_add(1, Ordering::AcqRel);
        {
            timing.last_ok = Some(now);
            timing.last_probe = Some((now, true));
        }
        let prev = WanState::from_u8(self.state.swap(WanState::Online as u8, Ordering::AcqRel));
        if prev == WanState::Offline {
            tracing::info!("Velvet Brain WAN connectivity restored (observed public traffic)");
            self.hub.broadcast_wan_connectivity(true);
        }
    }

    /// Fire-and-forget suspicion hook (e.g., on upstream transport failure during
    /// read-ahead). Never blocks the caller.
    pub fn suspect(self: &Arc<Self>) {
        if self.recent_ok() {
            return;
        }
        if self.probe_lock.try_lock().is_err() {
            return;
        }
        let monitor = Arc::clone(self);
        tokio::spawn(async move {
            let _ = monitor.confirm_offline().await;
        });
    }

    /// Confirm whether Brain's public internet is currently unreachable.
    /// Returns `true` only if both independent public targets fail and no real
    /// public HTTP response arrived concurrently.
    pub async fn confirm_offline(self: &Arc<Self>) -> bool {
        self.confirm_offline_inner(false).await
    }

    /// Force a fresh check ignoring the short negative cache (used when a user
    /// explicitly presses Play right after router recovery).
    pub async fn recheck_offline(self: &Arc<Self>) -> bool {
        self.confirm_offline_inner(true).await
    }

    async fn confirm_offline_inner(self: &Arc<Self>, force: bool) -> bool {
        if !force && self.recent_ok() {
            return false;
        }
        let _guard = self.probe_lock.lock().await;
        let before_seq = self.ok_seq.load(Ordering::Acquire);
        let now = tokio::time::Instant::now();
        if !force {
            let timing = self.timing.lock().unwrap_or_else(|e| e.into_inner());
            if timing
                .last_ok
                .is_some_and(|t| now.saturating_duration_since(t) < RECENT_OK_WINDOW)
            {
                return false;
            }
            if let Some((at, online)) = timing.last_probe
                && now.saturating_duration_since(at) < CACHE_TTL
            {
                return !online;
            }
        }
        let (a, b) = tokio::join!(
            self.probe.reach(PROBE_TARGETS[0]),
            self.probe.reach(PROBE_TARGETS[1]),
        );
        let mut timing = self.timing.lock().unwrap_or_else(|e| e.into_inner());
        let after_seq = self.ok_seq.load(Ordering::Acquire);
        let online = a || b || after_seq != before_seq;
        let finished_at = tokio::time::Instant::now();
        {
            timing.last_probe = Some((finished_at, online));
            if online {
                timing.last_ok = Some(finished_at);
            }
        }
        let next = if online {
            WanState::Online
        } else {
            WanState::Offline
        };
        let prev = WanState::from_u8(self.state.swap(next as u8, Ordering::AcqRel));
        if prev != next {
            match next {
                WanState::Offline => {
                    tracing::warn!("Velvet Brain confirmed WAN connectivity loss");
                    self.hub.broadcast_wan_connectivity(false);
                }
                WanState::Online if prev == WanState::Offline => {
                    tracing::info!("Velvet Brain WAN connectivity restored");
                    self.hub.broadcast_wan_connectivity(true);
                }
                _ => {}
            }
        }
        drop(timing);
        if next == WanState::Offline {
            self.ensure_recovery_loop();
        }
        !online
    }

    /// Start the backed-off recovery loop only when currently offline AND at
    /// least one TV is connected. Stops automatically once online or idle.
    pub fn ensure_recovery_loop(self: &Arc<Self>) {
        if !self.is_offline() || self.hub.registered_tv_count() == 0 {
            return;
        }
        if self
            .recovery_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let monitor = Arc::clone(self);
        tokio::spawn(async move {
            let mut step = 0usize;
            loop {
                let delay = monitor.recovery_delays[step.min(monitor.recovery_delays.len() - 1)];
                step = step.saturating_add(1);
                tokio::time::sleep(delay).await;
                if !monitor.is_offline() || monitor.hub.registered_tv_count() == 0 {
                    break;
                }
                let still_offline = monitor.recheck_offline().await;
                if !still_offline {
                    break;
                }
            }
            monitor.recovery_running.store(false, Ordering::Release);
            // Re-check in case a TV connected or offline re-entered as we exited.
            if monitor.is_offline() && monitor.hub.registered_tv_count() > 0 {
                monitor.ensure_recovery_loop();
            }
        });
    }

    fn recent_ok(&self) -> bool {
        let now = tokio::time::Instant::now();
        self.timing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_ok
            .is_some_and(|t| now.saturating_duration_since(t) < RECENT_OK_WINDOW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use velvet_proto::{DeviceProfile, RemoteEvent};

    struct ScriptedProbe {
        t0: AtomicBool,
        t1: AtomicBool,
        calls: AtomicUsize,
        delay: Duration,
    }

    impl ScriptedProbe {
        fn new(t0: bool, t1: bool) -> Arc<Self> {
            Arc::new(Self {
                t0: AtomicBool::new(t0),
                t1: AtomicBool::new(t1),
                calls: AtomicUsize::new(0),
                delay: Duration::ZERO,
            })
        }
    }

    impl WanProbe for ScriptedProbe {
        fn reach(&self, target: &'static str) -> Pin<Box<dyn Future<Output = bool> + Send>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let ok = if target == PROBE_TARGETS[0] {
                self.t0.load(Ordering::SeqCst)
            } else {
                self.t1.load(Ordering::SeqCst)
            };
            let delay = self.delay;
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                ok
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn single_target_failure_stays_online_and_both_failing_goes_offline() {
        let hub = RemoteHub::default();
        let (tv, mut tv_rx) = hub.connect().unwrap();
        assert!(hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-wan")));
        while tv_rx.try_recv().is_ok() {}

        let probe = ScriptedProbe::new(false, true);
        let wan = WanMonitor::with_probe(hub.clone(), probe.clone());
        assert!(!wan.confirm_offline().await);
        assert_eq!(wan.state(), WanState::Online);
        assert!(tv_rx.try_recv().is_err(), "no event while staying online");

        // Advance past RECENT_OK_WINDOW + CACHE_TTL and fail both targets.
        tokio::time::advance(Duration::from_secs(10)).await;
        probe.t1.store(false, Ordering::SeqCst);
        assert!(wan.confirm_offline().await);
        assert_eq!(wan.state(), WanState::Offline);

        let msg = tv_rx.try_recv().unwrap();
        let ev: RemoteEvent = serde_json::from_str(&msg).unwrap();
        assert!(matches!(
            ev,
            RemoteEvent::BrainConnectivity { wan_online: false }
        ));

        // Real traffic immediately restores online and broadcasts recovery.
        wan.note_ok();
        assert_eq!(wan.state(), WanState::Online);
        let msg = tv_rx.try_recv().unwrap();
        let ev: RemoteEvent = serde_json::from_str(&msg).unwrap();
        assert!(matches!(
            ev,
            RemoteEvent::BrainConnectivity { wan_online: true }
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_failures_coalesce_and_real_success_overrides_failing_probe() {
        let hub = RemoteHub::default();
        let probe = Arc::new(ScriptedProbe {
            t0: AtomicBool::new(false),
            t1: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            delay: Duration::from_millis(200),
        });
        let wan = WanMonitor::with_probe(hub, probe.clone());

        let w1 = Arc::clone(&wan);
        let w2 = Arc::clone(&wan);
        let w3 = Arc::clone(&wan);
        let (r1, r2, r3) = tokio::join!(
            w1.confirm_offline(),
            w2.confirm_offline(),
            w3.confirm_offline()
        );
        assert!(r1 && r2 && r3);
        // Only ONE two-target probe round ran (2 calls total, not 6).
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);

        // If real traffic succeeds mid-probe, a failing probe must not mark Offline.
        tokio::time::advance(Duration::from_secs(10)).await;
        let w_probe = Arc::clone(&wan);
        let w_ok = Arc::clone(&wan);
        let probe_task = tokio::spawn(async move { w_probe.recheck_offline().await });
        tokio::time::advance(Duration::from_millis(50)).await;
        w_ok.note_ok();
        tokio::time::advance(Duration::from_millis(200)).await;
        assert!(!probe_task.await.unwrap());
        assert_eq!(wan.state(), WanState::Online);
    }

    #[tokio::test(start_paused = true)]
    async fn recovery_loop_wakes_tv_when_wan_returns() {
        let hub = RemoteHub::default();
        let (tv, mut tv_rx) = hub.connect().unwrap();
        assert!(hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-rec")));
        while tv_rx.try_recv().is_ok() {}

        let probe = ScriptedProbe::new(false, false);
        let wan = WanMonitor::with_probe(hub, probe.clone());
        assert!(wan.confirm_offline().await);
        let _ = tv_rx.try_recv().unwrap(); // wan_online: false

        // Let the spawned recovery loop register its initial 5s timer before advancing paused time.
        tokio::task::yield_now().await;

        // Restore connectivity and let the 5s recovery timer fire.
        probe.t0.store(true, Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(6)).await;
        tokio::task::yield_now().await;

        assert_eq!(wan.state(), WanState::Online);
        let msg = tv_rx.try_recv().unwrap();
        let ev: RemoteEvent = serde_json::from_str(&msg).unwrap();
        assert!(matches!(
            ev,
            RemoteEvent::BrainConnectivity { wan_online: true }
        ));
    }
}
