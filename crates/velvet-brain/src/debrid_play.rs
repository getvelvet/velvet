use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use velvet_db::CacheState;
use velvet_plugins::canonical_info_hash;

use crate::{BrainState, config::DebridIpPolicy, preflight::normalize_hash};

/// Keep a conservative lease for confirmed clients that disappear without a stop signal.
const PLAY_LEASE: Duration = Duration::from_secs(6 * 3600);
/// Newly returned plays start with a short lease until the client confirms with a
/// progress heartbeat, so a dropped play response cannot block other routes for hours.
const INITIAL_PLAY_LEASE: Duration = Duration::from_secs(90);

/// Public-IP egress group for single-IP debrid isolation.
/// LAN peers share the home public IP; remote peers share a bucket only when
/// their exact direct peer IP matches. Forwarded / unknown remote peers never
/// share a single-IP bucket with any other caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RouteOrigin {
    Lan,
    Remote(Option<IpAddr>),
}

impl RouteOrigin {
    pub(crate) fn from_peer(lan: bool, peer: Option<IpAddr>) -> Self {
        if lan { Self::Lan } else { Self::Remote(peer) }
    }

    pub(crate) fn is_lan(self) -> bool {
        matches!(self, Self::Lan)
    }

    fn compatible(self, other: Self) -> bool {
        match (self, other) {
            (Self::Lan, Self::Lan) => true,
            (Self::Remote(Some(a)), Self::Remote(Some(b))) => a == b,
            _ => false,
        }
    }
}

pub(crate) struct Viewer<'a> {
    pub(crate) peer: Option<IpAddr>,
    pub(crate) media_id: Option<&'a str>,
    pub(crate) season: Option<u16>,
    pub(crate) episode: Option<u16>,
}

impl Viewer<'_> {
    fn key(&self) -> ViewerKey {
        (
            self.peer,
            self.media_id.map(str::to_owned),
            self.season,
            self.episode,
        )
    }
}

type ViewerKey = (Option<IpAddr>, Option<String>, Option<u16>, Option<u16>);

struct Lease {
    origin: RouteOrigin,
    viewer: ViewerKey,
    started_at: Instant,
    expires: Instant,
    playback_id: Option<String>,
    owner: Option<String>,
}

#[derive(Default)]
struct ProviderRoutes {
    next_res_id: u64,
    resolving: HashMap<u64, RouteOrigin>,
    leases: HashMap<uuid::Uuid, Lease>,
}

#[derive(Clone, Default)]
pub(crate) struct DebridRoutes(Arc<Mutex<HashMap<String, ProviderRoutes>>>);

impl DebridRoutes {
    pub(crate) fn reserve(
        &self,
        provider: &str,
        origin: RouteOrigin,
    ) -> Result<Reservation, &'static str> {
        let mut routes = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let route = routes.entry(provider.to_owned()).or_default();
        let now = Instant::now();
        route.leases.retain(|_, lease| lease.expires > now);
        let conflict = route
            .resolving
            .values()
            .copied()
            .chain(route.leases.values().map(|lease| lease.origin))
            .find(|existing| !existing.compatible(origin));
        if let Some(existing) = conflict {
            return Err(if existing.is_lan() {
                "a stream is playing at home"
            } else {
                "a stream is playing away from home"
            });
        }
        route.next_res_id = route.next_res_id.wrapping_add(1);
        let res_id = route.next_res_id;
        route.resolving.insert(res_id, origin);
        Ok(Reservation(Arc::new(ReservationInner {
            routes: self.0.clone(),
            provider: provider.to_owned(),
            res_id,
            origin,
            committed: std::sync::atomic::AtomicBool::new(false),
        })))
    }

    pub(crate) fn progress(&self, origin: RouteOrigin, viewer: &Viewer<'_>, ended: bool) -> bool {
        let viewer_key = viewer.key();
        let now = Instant::now();
        let mut routes = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for route in routes.values_mut() {
            route.leases.retain(|_, lease| lease.expires > now);
        }
        if viewer_key.0.is_none() {
            return false;
        }
        if ended {
            // Release at most ONE matching lease globally (the oldest one) so a single
            // legacy lease-free stop can never clear multiple providers or newer sessions.
            let oldest = routes
                .iter()
                .flat_map(|(provider, route)| {
                    route
                        .leases
                        .iter()
                        .filter(|(_, lease)| lease.origin == origin && lease.viewer == viewer_key)
                        .map(move |(&id, lease)| (provider.clone(), id, lease.started_at))
                })
                .min_by_key(|(_, _, started)| *started);
            if let Some((provider, id, _)) = oldest
                && let Some(route) = routes.get_mut(&provider)
            {
                route.leases.remove(&id);
                return true;
            }
            return false;
        }
        let mut matched = false;
        for route in routes.values_mut() {
            for lease in route.leases.values_mut() {
                if lease.origin == origin && lease.viewer == viewer_key {
                    lease.expires = now + PLAY_LEASE;
                    matched = true;
                }
            }
        }
        matched
    }

    pub(crate) fn renew(&self, lease_id: uuid::Uuid) {
        let now = Instant::now();
        for route in self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            if let Some(lease) = route.leases.get_mut(&lease_id)
                && lease.expires > now
            {
                lease.expires = now + PLAY_LEASE;
            }
        }
    }

    /// Renew `lease_id` only if its recorded owner matches `caller_owner` (or both are open-LAN).
    pub(crate) fn renew_for(&self, lease_id: uuid::Uuid, caller_owner: Option<&str>) {
        let now = Instant::now();
        for route in self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            if let Some(lease) = route.leases.get_mut(&lease_id)
                && lease.expires > now
                && lease.owner.as_deref() == caller_owner
            {
                lease.expires = now + PLAY_LEASE;
            }
        }
    }

    pub(crate) fn release(&self, lease_id: uuid::Uuid) {
        for route in self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            route.leases.remove(&lease_id);
        }
    }

    /// Release `lease_id` only if its recorded owner matches `caller_owner` (or both are open-LAN).
    pub(crate) fn release_for(&self, lease_id: uuid::Uuid, caller_owner: Option<&str>) {
        for route in self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            if route
                .leases
                .get(&lease_id)
                .is_some_and(|lease| lease.owner.as_deref() == caller_owner)
            {
                route.leases.remove(&lease_id);
            }
        }
    }

    pub(crate) fn release_failed_attempt_for(&self, playback_id: &str, caller_owner: Option<&str>) {
        for route in self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            route.leases.retain(|_, lease| {
                !(lease.playback_id.as_deref() == Some(playback_id)
                    && lease.owner.as_deref() == caller_owner)
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn release_failed_attempt(&self, playback_id: &str) {
        self.release_failed_attempt_for(playback_id, None);
    }
}

struct ReservationInner {
    routes: Arc<Mutex<HashMap<String, ProviderRoutes>>>,
    provider: String,
    res_id: u64,
    origin: RouteOrigin,
    committed: std::sync::atomic::AtomicBool,
}

#[derive(Clone)]
pub(crate) struct Reservation(Arc<ReservationInner>);

impl Reservation {
    #[cfg(test)]
    pub(crate) fn commit(
        self,
        viewer: &Viewer<'_>,
        playback_id: Option<&str>,
        prefetch: bool,
    ) -> uuid::Uuid {
        self.commit_owned(viewer, playback_id, prefetch, None)
    }

    pub(crate) fn commit_owned(
        self,
        viewer: &Viewer<'_>,
        playback_id: Option<&str>,
        prefetch: bool,
        owner: Option<&str>,
    ) -> uuid::Uuid {
        let mut routes = self.0.routes.lock().unwrap_or_else(|e| e.into_inner());
        let route = routes.get_mut(&self.0.provider).unwrap();
        let now = Instant::now();
        let id = uuid::Uuid::new_v4();
        route.leases.retain(|_, lease| lease.expires > now);
        route.leases.insert(
            id,
            Lease {
                origin: self.0.origin,
                viewer: viewer.key(),
                started_at: now,
                expires: now
                    + if prefetch {
                        Duration::from_secs(60)
                    } else {
                        INITIAL_PLAY_LEASE
                    },
                playback_id: playback_id.map(str::to_owned),
                owner: owner.map(str::to_owned),
            },
        );
        if !self
            .0
            .committed
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            route.resolving.remove(&self.0.res_id);
        }
        id
    }
}

impl Drop for ReservationInner {
    fn drop(&mut self) {
        if !self.committed.load(std::sync::atomic::Ordering::Acquire)
            && let Some(route) = self
                .routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&self.provider)
        {
            route.resolving.remove(&self.res_id);
        }
    }
}

pub(crate) async fn provider_order(
    state: &BrainState,
    hash: &str,
    candidate: Option<&str>,
    lan: bool,
) -> Vec<String> {
    let hashes = [normalize_hash(hash)];
    let (generation, mut providers, fresh, now) = loop {
        let generation = state.plugins.provider_generation();
        let providers = state.plugins.debrid_provider_ids();
        let now = chrono::Utc::now();
        let fresh = state
            .debrid_cache
            .fresh(generation, &hashes, now)
            .await
            .unwrap_or_default();
        if generation == state.plugins.provider_generation() {
            break (generation, providers, fresh, now);
        }
    };
    let canonical = canonical_info_hash(hash);
    let truth = |provider: &str| {
        let row = fresh.iter().find(|row| row.provider_id == provider);
        if canonical.as_ref().is_some_and(|hash| {
            state
                .preflight
                .accounts
                .ready_since(provider, hash, generation, now)
                .is_some_and(|since| {
                    row.is_none_or(|row| {
                        !matches!(row.state, CacheState::Unavailable | CacheState::Unknown)
                            || row.observed_at < since
                    })
                })
        }) {
            CacheState::Ready
        } else {
            row.map_or(CacheState::Unknown, |row| row.state)
        }
    };
    providers.retain(|provider| truth(provider) != CacheState::Unavailable);
    providers.sort_by_key(|provider| {
        let multi_ip = state.config.debrid_ip_policy(provider) == DebridIpPolicy::MultiIp;
        (
            !lan && !multi_ip,
            candidate != Some(provider.as_str()),
            truth(provider) != CacheState::Ready,
        )
    });
    providers
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    fn viewer() -> Viewer<'static> {
        Viewer {
            peer: None,
            media_id: Some("series:9"),
            season: Some(1),
            episode: Some(2),
        }
    }

    #[test]
    fn opposite_scopes_cannot_both_dispatch() {
        let routes = DebridRoutes::default();
        let start = Barrier::new(2);
        let resolved = Barrier::new(2);
        let dispatched = AtomicUsize::new(0);
        let remote_ip: IpAddr = "203.0.113.10".parse().unwrap();
        std::thread::scope(|threads| {
            for origin in [RouteOrigin::Lan, RouteOrigin::Remote(Some(remote_ip))] {
                let (start, resolved, routes, dispatched) =
                    (&start, &resolved, &routes, &dispatched);
                threads.spawn(move || {
                    start.wait();
                    let reservation = routes.reserve("realdebrid", origin);
                    if reservation.is_ok() {
                        dispatched.fetch_add(1, Ordering::Relaxed);
                    }
                    resolved.wait();
                    drop(reservation);
                });
            }
        });
        assert_eq!(dispatched.into_inner(), 1);
        assert!(routes.reserve("realdebrid", RouteOrigin::Lan).is_ok());
        assert!(
            routes
                .reserve("realdebrid", RouteOrigin::Remote(Some(remote_ip)))
                .is_ok()
        );
    }

    #[test]
    fn distinct_or_unknown_remote_ips_cannot_share_single_ip_provider() {
        let routes = DebridRoutes::default();
        let ip_a: IpAddr = "203.0.113.10".parse().unwrap();
        let ip_b: IpAddr = "198.51.100.20".parse().unwrap();
        let lease_a = routes
            .reserve("realdebrid", RouteOrigin::Remote(Some(ip_a)))
            .unwrap()
            .commit(&viewer(), None, false);
        // Same concrete remote IP can share; another remote IP or unknown forwarded IP cannot.
        assert!(
            routes
                .reserve("realdebrid", RouteOrigin::Remote(Some(ip_a)))
                .is_ok()
        );
        assert!(
            routes
                .reserve("realdebrid", RouteOrigin::Remote(Some(ip_b)))
                .is_err()
        );
        assert!(
            routes
                .reserve("realdebrid", RouteOrigin::Remote(None))
                .is_err()
        );
        routes.release(lease_a);

        // Forwarded / unknown remote peer never shares even with another unknown remote peer.
        let lease_fwd = routes
            .reserve("realdebrid", RouteOrigin::Remote(None))
            .unwrap()
            .commit(&viewer(), None, false);
        assert!(
            routes
                .reserve("realdebrid", RouteOrigin::Remote(None))
                .is_err()
        );
        // Lease-free stop without a direct peer IP cannot clear a forwarded lease.
        routes.progress(RouteOrigin::Remote(None), &viewer(), true);
        assert!(routes.reserve("realdebrid", RouteOrigin::Lan).is_err());
        routes.release(lease_fwd);
        assert!(routes.reserve("realdebrid", RouteOrigin::Lan).is_ok());
    }

    #[test]
    fn session_release_is_exact_and_failed_outcomes_clear_active_leases() {
        let routes = DebridRoutes::default();
        let remote_ip: IpAddr = "203.0.113.10".parse().unwrap();
        for (origin, other) in [
            (RouteOrigin::Lan, RouteOrigin::Remote(Some(remote_ip))),
            (RouteOrigin::Remote(Some(remote_ip)), RouteOrigin::Lan),
        ] {
            let reservation = routes.reserve("realdebrid", origin).unwrap();
            assert!(routes.reserve("realdebrid", other).is_err());
            assert!(routes.reserve("torbox", other).is_ok());
            let first = reservation.commit(&viewer(), Some("attempt"), false);
            let next = routes
                .reserve("realdebrid", origin)
                .unwrap()
                .commit(&viewer(), None, false);
            routes.release_failed_attempt("attempt");
            routes.release(first);
            assert!(routes.reserve("realdebrid", other).is_err());
            routes.release(next);
            assert!(routes.reserve("realdebrid", other).is_ok());
        }
    }

    #[test]
    fn legacy_stop_clears_only_oldest_matching_direct_peer_lease() {
        let routes = DebridRoutes::default();
        let peer: IpAddr = "192.168.1.50".parse().unwrap();
        let v = Viewer {
            peer: Some(peer),
            ..viewer()
        };
        let _older = routes
            .reserve("realdebrid", RouteOrigin::Lan)
            .unwrap()
            .commit(&v, None, false);
        std::thread::sleep(Duration::from_millis(2));
        let newer = routes
            .reserve("realdebrid", RouteOrigin::Lan)
            .unwrap()
            .commit(&v, None, false);
        routes.progress(RouteOrigin::Lan, &v, true);
        // Newer session still holds the route until it stops too.
        assert!(
            routes
                .reserve("realdebrid", RouteOrigin::Remote(None))
                .is_err()
        );
        routes.release(newer);
        assert!(
            routes
                .reserve("realdebrid", RouteOrigin::Remote(None))
                .is_ok()
        );
    }
}
