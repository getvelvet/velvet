//! One low-priority worker per Brain. A bounded batch shares a single source
//! observation across matching requests. Per-room judgments and ephemeral
//! hints are made separately, and a stale job cannot revive a stopped watch.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use super::{criteria, policy, preferences, schedule};
use crate::{
    BrainState,
    season::radar::{self as evidence, Hint},
};
use anyhow::Result;
use chrono::Utc;
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};
use velvet_db::{
    PlayheadKey,
    radar::{Arrival, InventoryChanges, Monitor, Sources},
    viewer,
};
use velvet_proto::{
    MediaKind, StreamResolveRequest, WatchProgress,
    radar::{Assessment, Request, State},
};

const HOUR: i64 = 3600;
const CHECK: i64 = 6 * HOUR;
pub(super) const FRESH: i64 = velvet_db::radar::FRESH_SECS;
const MAX_PLANS: usize = 128;
// Briefly share overlapping opt-ins, room joins, and profile edits. Large
// libraries must not turn a small title cache into an unbounded file index.
const MAX_OBSERVATIONS: usize = 12;
const MAX_FILES: usize = 3072;
const MAX_PENDING_PLAYS: usize = 128;
const MAX_DEFERRED_INVENTORIES: usize = 16;
const BATCH: u32 = 64;
const JOB_BUDGET: Duration = Duration::from_secs(35);
const MIN_PLAY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Worker {
    signal: Arc<Notify>,
    /// A changed catalog must hide old judgments even during the scan.
    epoch: AtomicU64,
    config_changed: AtomicBool,
    // Only interrupted crosswalk writes need the worker to finish publication.
    deferred_inventory: Mutex<VecDeque<Arc<InventoryChanges>>>,
    // Coalesce all screens published for a viewer at the same time. These
    // deadlines are independent of the small playback-hint cache and survive
    // playback deferring the next discovery pass.
    expires: Mutex<BTreeMap<i64, BTreeSet<String>>>,
    local_cursor: AtomicI64,
    /// Serialize only the short publish/invalidate step, never discovery.
    publication: tokio::sync::Mutex<()>,
    observations: Mutex<Observations>,
    plans: Mutex<VecDeque<Plan>>,
    plays: Mutex<HashMap<String, Play>>,
}

#[derive(Default)]
struct Observations {
    entries: VecDeque<CachedObservation>,
    // Home also changes on expiry and foreground losses. Only catalog
    // edits need to fence insertion of an otherwise unrelated observation.
    catalog_revision: u64,
    // A loss may arrive before discovery knows which packs it will use.
    // Retain it only for the single worker's current, time-bounded scan.
    losses: Option<BTreeMap<String, BTreeSet<String>>>,
}

impl Observations {
    fn lost<'a>(&self, mut suppliers: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
        self.losses.as_ref().is_some_and(|losses| {
            !losses.is_empty()
                && suppliers.any(|(provider, hash)| {
                    losses
                        .get(provider)
                        .is_some_and(|hashes| hashes.contains(hash))
                })
        })
    }
}

struct ScanGuard<'a>(&'a Worker);

impl Drop for ScanGuard<'_> {
    fn drop(&mut self) {
        self.0.observations.lock().unwrap().losses = None;
    }
}

struct CachedObservation {
    key: String,
    work_id: Option<i64>,
    evidence: Arc<evidence::Observation>,
}

struct Plan {
    viewer: String,
    key: String,
    screen: String,
    policy: String,
    season: Option<u16>,
    checked: i64,
    revision: String,
    generation: i64,
    hints: Vec<Hint>,
}

struct Play {
    key: PlayheadKey,
    kind: MediaKind,
    started: Instant,
    watched_secs: Option<f64>,
    observed_secs: f64,
    last_position: f64,
    last_elapsed: Duration,
    arrival: Option<Arrival>,
}

impl Play {
    /// Never infer a sustained start from a single seek or resume offset.
    fn sustained(
        &mut self,
        progress: &WatchProgress,
        watched_secs: Option<f64>,
        stopped: bool,
    ) -> bool {
        // Current players measure continuous playback on their own clocks.
        // Once present, never let a missing sample or an Undo substitute
        // changes in the scrubber position for active viewing time.
        if let Some(secs) = watched_secs {
            let previous = self.watched_secs.replace(secs);
            return secs.is_finite()
                && secs >= MIN_PLAY.as_secs_f64()
                && previous.is_some_and(|old| old >= 0. && old <= secs);
        }
        if self.watched_secs.is_some() {
            return false;
        }
        let elapsed = self.started.elapsed();
        let step = progress.position_secs - self.last_position;
        let interval = elapsed.saturating_sub(self.last_elapsed);
        self.last_position = progress.position_secs;
        self.last_elapsed = elapsed;
        // The TV clients report every 15 seconds, the phone every 10.
        // They fall silent on pause. Never credit an unobserved gap,
        // including a paused seek followed by a single terminal report.
        const REPORT_GRACE: Duration = Duration::from_secs(17);
        // Older LG players also report on Pause. After a quiet interval
        // a single skip at Stop can look like an entire heartbeat. Only
        // count a partial final interval consistent with normal playback.
        if stopped && (step >= 15. || (step - interval.as_secs_f64()).abs() > 1.) {
            return false;
        }
        if step < 0. || step > interval.as_secs_f64() * 1.1 + 1. {
            self.observed_secs = 0.;
        } else if interval <= REPORT_GRACE && step > 0. {
            // A stall on one tick and a seek on the next must not offset
            // each other. Credit only time with corresponding movement.
            self.observed_secs += step.min(interval.as_secs_f64());
        }
        self.observed_secs >= MIN_PLAY.as_secs_f64()
    }
}

impl Worker {
    pub(crate) fn configuration_changed(&self) {
        self.config_changed.store(true, Ordering::Release);
        self.notify();
    }

    fn forget_inventory(
        &self,
        changes: &InventoryChanges,
        affected: &HashMap<String, std::collections::HashSet<String>>,
    ) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        {
            let mut cache = self.observations.lock().unwrap();
            cache.catalog_revision = cache.catalog_revision.wrapping_add(1);
            cache.entries.retain(|obs| {
                !affected.contains_key(&obs.key) && !changes.contains(&obs.key, obs.work_id)
            });
        }
        self.plans.lock().unwrap().retain(|p| {
            !changes.contains(&p.key, None)
                && !affected
                    .get(&p.key)
                    .is_some_and(|viewers| viewers.contains(&p.viewer))
        });
    }

    /// A timed-out writer cannot await the publication lock in Drop. Fence
    /// memory now and leave the scoped durable wake to the existing worker.
    pub(crate) fn defer_inventory(&self, changes: InventoryChanges) {
        self.forget_inventory(&changes, &HashMap::new());
        let mut pending = self.deferred_inventory.lock().unwrap();
        if pending.len() == MAX_DEFERRED_INVENTORIES {
            // The full wake also covers this correction. Never grow a queue
            // or start more tasks while the database is unavailable.
            self.configuration_changed();
        } else {
            pending.push_back(Arc::new(changes));
            self.notify();
        }
    }

    pub(crate) fn notify(&self) {
        self.signal.notify_one()
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    fn begin_scan(&self) -> Result<ScanGuard<'_>> {
        let mut cache = self.observations.lock().unwrap();
        anyhow::ensure!(cache.losses.is_none(), "Radar scan already in progress");
        cache.losses = Some(BTreeMap::new());
        Ok(ScanGuard(self))
    }

    /// A report may change the decoder veto after the outcome read, even
    /// before this screen has its first result to withdraw. Reuse discovery
    /// and repeat only the local assessment if publication lost that race.
    async fn evaluate_for_publication<F>(
        &self,
        evaluate: impl Fn() -> F,
    ) -> Result<(evidence::Evaluation, tokio::sync::MutexGuard<'_, ()>)>
    where
        F: Future<Output = Result<evidence::Evaluation>>,
    {
        loop {
            let before = self.epoch();
            let decision = evaluate().await?;
            let guard = self.publication.lock().await;
            if self.epoch() == before {
                return Ok((decision, guard));
            }
        }
    }

    async fn observe(
        &self,
        state: &Arc<BrainState>,
        target: &schedule::Target,
        mode: velvet_proto::radar::Mode,
        local_only: bool,
    ) -> Result<Arc<evidence::Observation>> {
        let guard = self.publication.lock().await;
        let revision = {
            let cache = self.observations.lock().unwrap();
            if let Some(hit) = cache.entries.iter().find(|obs| {
                obs.evidence
                    .reusable(state, &target.stream, &target.units, mode)
            }) {
                return Ok(Arc::clone(&hit.evidence));
            }
            cache.catalog_revision
        };
        drop(guard);
        // Never satisfy a later provider check from a local-only observation.
        if local_only {
            let mut obs =
                evidence::observe_local(state, &target.stream, &target.units, mode).await?;
            obs.set_digital_released(target.digital_released);
            return Ok(Arc::new(obs));
        }
        let generation = state.plugins.provider_generation();
        let mut scan = evidence::observe(state, &target.stream, &target.units, mode).await?;
        scan.set_digital_released(target.digital_released);
        state
            .withdraw_discovery_losses(generation, scan.take_losses())
            .await?;
        let observation = Arc::new(scan);
        let mut cache = self.observations.lock().unwrap();
        if revision == cache.catalog_revision
            && generation == state.plugins.provider_generation()
            && !cache.lost(observation.suppliers())
            && !observation.deferred()
            && observation.file_count() <= MAX_FILES
        {
            let entries = &mut cache.entries;
            entries.push_front(CachedObservation {
                key: velvet_db::canonical_history_key(&target.stream.media_id),
                work_id: target.stream.work_id,
                evidence: Arc::clone(&observation),
            });
            let mut total = 0;
            let keep = entries
                .iter()
                .take(MAX_OBSERVATIONS)
                .take_while(|obs| {
                    total += obs.evidence.file_count();
                    total <= MAX_FILES
                })
                .count();
            entries.truncate(keep);
        }
        Ok(observation)
    }

    pub(crate) fn discard(&self, id: &str, key: &str) {
        self.plans
            .lock()
            .unwrap()
            .retain(|p| p.viewer != id || p.key != key);
    }
    /// Serialize TV removal with publication. Keep shared observations and
    /// pending viewer playbacks, which can outlive a particular screen.
    pub(crate) async fn forget_screen(
        &self,
        screen: &str,
        remove: impl Future<Output = Result<bool>>,
    ) -> Result<bool> {
        let _guard = self.publication.lock().await;
        let removed = remove.await?;
        self.plans.lock().unwrap().retain(|p| p.screen != screen);
        Ok(removed)
    }
    pub(crate) fn forget(&self, id: &str) {
        self.expires.lock().unwrap().retain(|_, viewers| {
            viewers.remove(id);
            !viewers.is_empty()
        });
        self.plans.lock().unwrap().retain(|p| p.viewer != id);
        self.plays
            .lock()
            .unwrap()
            .retain(|_, p| p.key.viewer_id != id);
    }

    fn start_play(
        &self,
        pid: &str,
        viewer: &str,
        progress: &WatchProgress,
        arrival: Option<Arrival>,
        watched_secs: Option<f64>,
    ) {
        let mut plays = self.plays.lock().unwrap();
        if plays.len() >= MAX_PENDING_PLAYS
            && !plays.contains_key(pid)
            && let Some(old) = plays
                .iter()
                .min_by_key(|(_, p)| p.started)
                .map(|(id, _)| id.clone())
        {
            plays.remove(&old);
        }
        plays.entry(pid.into()).or_insert_with(|| Play {
            key: PlayheadKey::of_progress(viewer, progress),
            kind: progress.kind,
            started: Instant::now(),
            watched_secs,
            observed_secs: 0.,
            last_position: progress.position_secs,
            last_elapsed: Duration::ZERO,
            arrival,
        });
    }

    /// A Home read may precede the worker's expiry event while a scan is
    /// in flight. Never serve (or store) a snapshot past the first deadline.
    pub(crate) fn home_epoch(&self, now: i64) -> Option<u64> {
        let expires = self.expires.lock().unwrap();
        if expires.first_key_value().is_some_and(|(&at, _)| at <= now) {
            return None;
        }
        Some(self.epoch())
    }

    fn expired_viewers(&self, now: i64) -> BTreeSet<String> {
        let mut expires = self.expires.lock().unwrap();
        let mut changed = BTreeSet::new();
        while expires.first_key_value().is_some_and(|(&at, _)| at <= now) {
            changed.append(&mut expires.pop_first().unwrap().1);
        }
        if !changed.is_empty() {
            // An expired arrival changes Home without a database commit.
            self.epoch.fetch_add(1, Ordering::AcqRel);
        }
        changed
    }

    pub(super) fn record(
        &self,
        watch: &Monitor,
        screen: &str,
        fingerprint: String,
        assessment: &Assessment,
        hints: Vec<Hint>,
    ) {
        if assessment.state == State::Ready {
            self.expires
                .lock()
                .unwrap()
                .entry(assessment.checked_at.saturating_add(FRESH + 1))
                .or_default()
                .insert(watch.viewer.clone());
        }
        let mut plans = self.plans.lock().unwrap();
        plans.retain(|p| p.viewer != watch.viewer || p.key != watch.key || p.screen != screen);
        if assessment.state != State::Ready || hints.is_empty() {
            return;
        }
        plans.push_front(Plan {
            viewer: watch.viewer.clone(),
            key: watch.key.clone(),
            screen: screen.into(),
            policy: fingerprint,
            season: watch.request.season,
            checked: assessment.checked_at,
            revision: watch.revision.clone(),
            generation: watch.generation,
            hints,
        });
        plans.truncate(MAX_PLANS);
    }

    pub(crate) fn hint(
        &self,
        viewer: &str,
        key: &str,
        screen: &str,
        policy: &str,
        req: &StreamResolveRequest,
    ) -> Option<(Hint, String, i64)> {
        let unit = if req.kind == MediaKind::Movie {
            0
        } else {
            req.unit
                .and_then(|n| u16::try_from(n).ok())
                .or(req.episode)?
        };
        let now = Utc::now().timestamp();
        let plans = self.plans.lock().unwrap();
        let plan = plans.iter().find(|p| {
            p.viewer == viewer
                && p.key == key
                && p.screen == screen
                && p.policy == policy
                && p.season == req.season
                && (0..=FRESH).contains(&(now.saturating_sub(p.checked)))
        })?;
        let hint = plan.hints.iter().find(|h| h.unit == unit)?;
        Some((hint.clone(), plan.revision.clone(), plan.generation))
    }
}

impl BrainState {
    /// Only accepted lease progress enters here, scoped to the original viewer.
    pub(crate) async fn radar_progress(
        &self,
        pid: &str,
        viewer: &str,
        progress: &WatchProgress,
        stopped: bool,
        watched_secs: Option<f64>,
    ) -> Result<()> {
        if pid.is_empty()
            || pid.len() > 64
            || !progress.position_secs.is_finite()
            || progress.position_secs < 0.
        {
            return Ok(());
        }
        let pending = {
            let mut plays = self.radar.plays.lock().unwrap();
            if let Some(play) = plays.get_mut(pid) {
                if play.kind != progress.kind
                    || self.db.unit_key(&play.key)
                        != self
                            .db
                            .unit_key(&PlayheadKey::of_progress(viewer, progress))
                {
                    return Ok(());
                }
                // A stop can be the first report to cross both thresholds.
                // A lone terminal report, or a seek followed by a stop, cannot.
                let pending = if play.sustained(progress, watched_secs, stopped) {
                    play.arrival.clone()
                } else {
                    None
                };
                if stopped {
                    plays.remove(pid);
                }
                let Some(arrival) = pending else {
                    return Ok(());
                };
                Some(arrival)
            } else if stopped {
                return Ok(());
            } else {
                None
            }
        };
        let Some(arrival) = pending else {
            let min_conf = preferences(self, viewer)
                .await
                .map(|p| super::graduation_confidence(p.source_matching))
                .unwrap_or(velvet_proto::radar::Confidence::Confirmed);
            let arrival = self
                .db
                .radar_play_arrival_with_confidence(
                    progress,
                    Utc::now().timestamp() - FRESH,
                    min_conf,
                )
                .await?;
            self.radar
                .start_play(pid, viewer, progress, arrival, watched_secs);
            return Ok(());
        };
        // A failed write leaves the play eligible for the next progress packet.
        if self.db.radar_acknowledge_play(&arrival).await? {
            if let Some(play) = self.radar.plays.lock().unwrap().get_mut(pid)
                && play.arrival.as_ref() == Some(&arrival)
            {
                play.arrival = None;
            }
            self.hub.radar_changed(viewer);
        }
        Ok(())
    }

    fn radar_invalidated(&self, viewers: BTreeSet<String>) {
        for viewer in viewers {
            self.hub.radar_changed(&viewer);
        }
        self.radar.notify();
    }

    /// The claimed attempt identifies the file and model. A different
    /// profile or another TV of that model may rely on the same evidence.
    pub(crate) async fn record_playback_outcome(
        &self,
        report: &velvet_db::OutcomeReport,
    ) -> Result<velvet_db::ReleaseOutcomeRow> {
        let _guard = self.radar.publication.lock().await;
        let (row, changed) = self.db.record_release_outcome_with_radar(report).await?;
        if let Some(withdrawn) = changed {
            self.radar.epoch.fetch_add(1, Ordering::AcqRel);
            if !withdrawn.is_empty() {
                self.radar.plans.lock().unwrap().retain(|plan| {
                    !withdrawn.iter().any(|r| {
                        r.viewer == plan.viewer && r.key == plan.key && r.screen == plan.screen
                    })
                });
            }
            // Recovery can precede the local sweep queued by the veto.
            self.radar_invalidated(withdrawn.into_iter().map(|r| r.viewer).collect());
        }
        Ok(row)
    }

    /// Interactive cache and Play misses can race the worker. Fence every
    /// affected supplier before yielding, even if publication is busy.
    pub(crate) async fn radar_sources_lost(
        &self,
        generation: u64,
        losses: BTreeSet<(String, String)>,
    ) {
        if losses.is_empty() || generation != self.plugins.provider_generation() {
            return;
        }
        if let Err(error) = self.withdraw_losses(generation, losses, true).await {
            tracing::warn!(%error, "could not withdraw unavailable Radar sources");
        }
    }

    fn prune_lost_sources(&self, losses: &BTreeSet<(String, String)>, fence_scan: bool) {
        let lost = losses
            .iter()
            .map(|(p, h)| (p.as_str(), h.as_str()))
            .collect::<BTreeSet<_>>();
        {
            let mut cache = self.radar.observations.lock().unwrap();
            if fence_scan {
                self.radar.epoch.fetch_add(1, Ordering::AcqRel);
                if let Some(pending) = &mut cache.losses {
                    for (provider, hash) in losses {
                        pending
                            .entry(provider.clone())
                            .or_default()
                            .insert(hash.clone());
                    }
                }
            }
            cache
                .entries
                .retain(|entry| !entry.evidence.suppliers().any(|key| lost.contains(&key)));
        }
        self.radar.plans.lock().unwrap().retain(|plan| {
            !plan
                .hints
                .iter()
                .filter_map(Hint::supplier)
                .any(|key| lost.contains(&key))
        });
    }

    /// The worker serializes discoveries. A scan's own negatives must
    /// withdraw prior results without cancelling the rest of that scan.
    async fn withdraw_discovery_losses(
        &self,
        generation: u64,
        losses: BTreeSet<(String, String)>,
    ) -> Result<()> {
        self.withdraw_losses(generation, losses, false).await
    }

    async fn withdraw_losses(
        &self,
        generation: u64,
        losses: BTreeSet<(String, String)>,
        concurrent: bool,
    ) -> Result<()> {
        if losses.is_empty() {
            return Ok(());
        }
        if concurrent {
            self.prune_lost_sources(&losses, true);
            crate::preflight::oracle::forget_sources(self, generation, &losses);
        }
        let _guard = self.radar.publication.lock().await;
        anyhow::ensure!(
            generation == self.plugins.provider_generation(),
            "supplier set changed"
        );
        // An overlapping publication may have recorded a plan after the
        // foreground fence. A second pass under the lock closes that window.
        self.prune_lost_sources(&losses, false);
        if !concurrent {
            crate::preflight::oracle::forget_sources(self, generation, &losses);
        }
        let tags = losses
            .iter()
            .map(|(p, h)| evidence::source_tag(p, h))
            .collect();
        let viewers = self
            .db
            .radar_withdraw_sources(&tags)
            .await
            .inspect_err(|_| {
                // A failed withdrawal must not leave its persisted decisions live.
                self.radar.configuration_changed();
            })?;
        if !viewers.is_empty() {
            self.radar_invalidated(viewers);
        }
        Ok(())
    }

    /// Inventory changes only invalidate matching titles. A removed edition
    /// loses its place on Home even while playback defers new observations.
    pub(crate) async fn refresh_radar_inventory(&self, media_ids: &[String]) {
        if media_ids.is_empty() {
            return;
        }
        let changes = match self.db.radar_inventory_changes(media_ids).await {
            Ok(changes) => changes,
            Err(error) => {
                tracing::warn!(%error, "could not expand changed inventory aliases");
                self.prefetch.clear_resolve_cache();
                self.radar.configuration_changed();
                return;
            }
        };
        self.prefetch.clear_inventory(&changes);
        if let Err(error) = self.publish_radar_inventory(&changes).await {
            tracing::warn!(%error, "could not invalidate changed Radar inventory");
        }
    }

    pub(crate) async fn publish_radar_inventory(&self, changes: &InventoryChanges) -> Result<()> {
        let _guard = self.radar.publication.lock().await;
        let affected = self.db.wake_radar_inventory(changes).await?;
        self.radar.forget_inventory(changes, &affected);
        if !affected.is_empty() {
            self.radar_invalidated(affected.into_values().flatten().collect());
        }
        Ok(())
    }

    pub(crate) async fn reassess_radar_screen(&self, screen: &str) {
        let _guard = self.radar.publication.lock().await;
        match self.db.wake_radar_screen(screen).await {
            Ok(viewers) => {
                self.radar
                    .plans
                    .lock()
                    .unwrap()
                    .retain(|p| p.screen != screen);
                self.radar_invalidated(viewers);
            }
            Err(error) => tracing::warn!(%error, "could not reassess this TV for Radar"),
        }
    }

    /// Reserve a full recheck for a configuration or viewer policy change.
    pub(crate) async fn refresh_radar(&self, viewer: Option<&str>) {
        if viewer.is_none() {
            self.radar.epoch.fetch_add(1, Ordering::AcqRel);
            let mut cache = self.radar.observations.lock().unwrap();
            cache.catalog_revision = cache.catalog_revision.wrapping_add(1);
            cache.entries.clear();
        }
        self.reassess_radar(viewer).await;
    }

    async fn invalidate_radar(&self, viewer: Option<&str>) -> Result<()> {
        let _guard = self.radar.publication.lock().await;
        let viewers = self.db.wake_radar(viewer).await?;
        self.radar
            .plans
            .lock()
            .unwrap()
            .retain(|p| !viewers.contains(&p.viewer));
        self.radar_invalidated(viewers);
        Ok(())
    }

    /// A changed preference leaves evidence and in-progress plays intact.
    pub(crate) async fn reassess_radar(&self, viewer: Option<&str>) {
        if let Err(error) = self.invalidate_radar(viewer).await {
            tracing::warn!(%error,"could not queue a Radar refresh");
        }
    }

    /// Run once at startup, before the worker. A new release can judge a
    /// viewer by rules their stored results predate. Those results are hidden
    /// by their policy, and a plain miss would stay so until its next check.
    /// Only optional dialogue has changed a policy since v0.3.0, so results
    /// for viewers with full subtitles on keep their deadlines.
    pub async fn recheck_radar_after_restart(&self) -> Result<()> {
        self.db.recheck_ready_after_restart().await?;
        let screens = self.hub.list_devices();
        for viewer in self.db.radar_viewers().await? {
            let Ok((prefs, true)) = criteria(self, &viewer).await else {
                continue;
            };
            for screen in &screens {
                let screen = &screen.device_id;
                let current = policy(self, &prefs, screen, true);
                self.db
                    .radar_retire_policies(&viewer, screen, &current)
                    .await?;
            }
        }
        Ok(())
    }

    pub fn spawn_radar(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let signal = self.radar.signal.clone();
        tokio::spawn(async move {
            loop {
                let Some(state) = weak.upgrade() else { break };
                let delay = match tick(&state).await {
                    Ok(more) if more => Duration::from_secs(3),
                    Ok(_) => Duration::from_secs(60),
                    Err(error) => {
                        tracing::warn!(%error,"Radar check deferred");
                        Duration::from_secs(60)
                    }
                };
                let next = state
                    .radar
                    .expires
                    .lock()
                    .unwrap()
                    .first_key_value()
                    .map(|(&at, _)| {
                        Duration::from_secs(at.saturating_sub(Utc::now().timestamp()).max(0) as u64)
                    });
                let delay = next.map_or(delay, |until| delay.min(until));
                drop(state);
                tokio::select! {_ = sleep(delay)=>{},_ = signal.notified()=>{}}
            }
        });
    }
}

fn same_target(a: &Request, b: &Request) -> bool {
    a.media_id == b.media_id
        && a.work_id == b.work_id
        && a.kind == b.kind
        && a.season == b.season
        && a.episode == b.episode
        && a.mode == b.mode
}

fn retry(misses: u32, ready: bool, deferred: bool) -> (i64, u32) {
    if deferred {
        return (HOUR, misses);
    }
    if ready {
        return (CHECK, 0);
    }
    let misses = misses.saturating_add(1);
    (if misses >= 4 { 24 * HOUR } else { CHECK }, misses)
}

pub(super) async fn tick(state: &Arc<BrainState>) -> Result<bool> {
    // Let screens re-read the time-sensitive assessment even if a movie
    // is playing elsewhere. No DB scan, provider call or retry is required.
    for viewer in state.radar.expired_viewers(Utc::now().timestamp()) {
        state.hub.radar_changed(&viewer);
    }
    if state.radar.config_changed.swap(false, Ordering::AcqRel)
        && let Err(error) = state.invalidate_radar(None).await
    {
        state.radar.config_changed.store(true, Ordering::Release);
        return Err(error);
    }
    // Keep the front entry until the durable write succeeds, even if this
    // pass itself is cancelled. A busy database must not block playback.
    for _ in 0..MAX_DEFERRED_INVENTORIES {
        let pending = &state.radar.deferred_inventory;
        let Some(changes) = pending.lock().unwrap().front().cloned() else {
            break;
        };
        state.publish_radar_inventory(&changes).await?;
        pending.lock().unwrap().pop_front();
    }
    let devices = state.hub.list_devices();
    if devices.is_empty()
        || devices.iter().any(|d| d.online && d.now_playing.is_some())
        || state.watch.has_active()
    {
        return Ok(false);
    }
    let screens: Vec<_> = devices.into_iter().map(|d| d.device_id).collect();
    let now = Utc::now().timestamp();
    // A constant stream of library edits must never displace a due provider
    // check. Unrelated monitors keep their deadlines and queue positions.
    let mut jobs = state.db.radar_due(now, BATCH).await?;
    let local_only = jobs.is_empty();
    if local_only {
        let after = state.radar.local_cursor.load(Ordering::Relaxed);
        jobs = state.db.radar_missing(&screens, now, after, BATCH).await?;
        let Some(first) = jobs.first() else {
            return Ok(false);
        };
        state
            .radar
            .local_cursor
            .store(first.rowid, Ordering::Relaxed);
    }
    let target = jobs[0].request.clone();
    let full = jobs.len() == BATCH as usize;
    let before = jobs.len();
    jobs.retain(|j| same_target(&j.request, &target));
    if !local_only {
        // Reserve the retry before discovery. An inventory edit during the
        // gather fences the stale result without causing a second remote call.
        let mut claimed = Vec::with_capacity(jobs.len());
        for job in jobs {
            if state
                .db
                .radar_schedule(&job, now + HOUR, job.misses)
                .await?
            {
                claimed.push(job);
            }
        }
        jobs = claimed;
        if jobs.is_empty() {
            return Ok(true);
        }
    }
    if let Ok(Err(error)) = timeout(JOB_BUDGET, check(state, &jobs, &screens, local_only)).await {
        tracing::debug!(%error,"Radar observation deferred")
    }
    Ok(full || before > jobs.len())
}

async fn check(
    state: &Arc<BrainState>,
    jobs: &[Monitor],
    screens: &[String],
    local_only: bool,
) -> Result<()> {
    // Only unrestricted requests share the observation cache. A restricted
    // viewer must never inherit another viewer's provider or library files.
    let mut shared = Vec::new();
    let mut restricted = Vec::new();
    for job in jobs {
        let p = preferences(state, &job.viewer).await?;
        if !p.is_restricted() {
            shared.push(job.clone());
            continue;
        }
        if state.require_title(&p, &job.request.media_id).await.is_ok() {
            restricted.push((job, p));
        }
    }
    if !shared.is_empty() {
        check_group(state, &shared, screens, local_only, None).await?;
    }
    for (job, p) in restricted {
        check_group(
            state,
            std::slice::from_ref(job),
            screens,
            local_only,
            Some(&p),
        )
        .await?;
    }
    Ok(())
}

async fn check_group(
    state: &Arc<BrainState>,
    jobs: &[Monitor],
    screens: &[String],
    local_only: bool,
    profile: Option<&velvet_proto::profiles::Profile>,
) -> Result<()> {
    let first = &jobs[0];
    let _scan = state.radar.begin_scan()?;
    let libraries_only =
        local_only || profile.is_some_and(|p| !crate::parental::external_sources_allowed(p));
    let target = if libraries_only {
        schedule::cached_target(state, &first.request).await
    } else {
        schedule::target(state, &first.request).await
    };
    let observation = match (&target, profile) {
        (Ok(target), Some(profile)) => {
            let mut observation = evidence::observe_for_profile(
                state,
                &target.stream,
                &target.units,
                first.request.mode,
                !libraries_only,
                profile,
            )
            .await?;
            observation.set_digital_released(target.digital_released);
            Some(Arc::new(observation))
        }
        (Ok(target), None) => Some(
            state
                .radar
                .observe(state, target, first.request.mode, local_only)
                .await?,
        ),
        (Err(_), _) => None,
    };
    // A schedule that could not be resolved (including a metadata outage)
    // is not a completed source search and must not advance miss backoff.
    let deferred = observation.as_ref().is_none_or(|obs| obs.deferred());
    let now = Utc::now().timestamp();
    for job in jobs {
        viewer::scope(job.viewer.clone(), async {
            let (prefs, dialogue_optional) = criteria(state, &job.viewer).await?;
            if profile.map(|p| p.policy_rev) != prefs.is_restricted().then_some(prefs.policy_rev) {
                return Ok::<(), anyhow::Error>(());
            }
            let mut ready = false;
            let mut published = false;
            let checked = if local_only {
                state.db.radar_checked_screens(job).await?
            } else {
                Default::default()
            };
            let mut stream = target.as_ref().ok().map(|t| t.stream.clone());
            if let Some(stream) = &mut stream {
                stream.preferred_audio_lang = prefs.audio_language.clone();
                stream.preferred_subtitle_lang = prefs.subtitle_language.clone();
                stream.audio_mode = super::audio_mode(state, stream).await;
            }
            for screen in screens {
                if checked.contains(screen) {
                    continue;
                }
                let fingerprint = policy(state, &prefs, screen, dialogue_optional);
                let (mut result, hints, comparison, tags, _guard) =
                    match (&mut stream, &observation) {
                        (Some(stream), Some(observation)) => {
                            stream.device_id = Some(screen.clone());
                            let stream = &*stream;
                            let (decision, guard) = state
                                .radar
                                .evaluate_for_publication(|| {
                                    evidence::evaluate(
                                        state,
                                        observation,
                                        stream,
                                        prefs.source_matching,
                                        dialogue_optional,
                                    )
                                })
                                .await?;
                            let evidence::Evaluation {
                                active,
                                hints,
                                policies,
                                mut sources,
                            } = decision;
                            let comparison = super::measurements::sample(
                                &active, policies, local_only, deferred,
                            );
                            if comparison.is_none() {
                                sources.comparison.clear();
                            }
                            (active, hints, comparison, sources, guard)
                        }
                        _ => (
                            Assessment {
                                summary: target
                                    .as_ref()
                                    .err()
                                    .copied()
                                    .unwrap_or("Waiting for a source check")
                                    .into(),
                                ..Default::default()
                            },
                            Vec::new(),
                            None,
                            Sources::default(),
                            state.radar.publication.lock().await,
                        ),
                    };
                if result.checked_at == 0 {
                    result.checked_at = now;
                }
                let current = |cache: &Observations| {
                    state.hub.device(screen).is_some()
                        && fingerprint == policy(state, &prefs, screen, dialogue_optional)
                        && observation
                            .as_ref()
                            .is_none_or(|obs| !cache.lost(obs.suppliers()))
                };
                if !current(&state.radar.observations.lock().unwrap()) {
                    continue;
                }
                if state
                    .db
                    .radar_publish_with_sources(
                        job,
                        screen,
                        &fingerprint,
                        &result,
                        comparison,
                        tags,
                    )
                    .await?
                {
                    // A foreground loss can prune hints while the DB write
                    // yields. Revalidate and record under the same lock as
                    // that fence. The queued withdrawal retires the DB row.
                    let cache = state.radar.observations.lock().unwrap();
                    if !current(&cache) {
                        continue;
                    }
                    published = true;
                    ready |= result.state == State::Ready;
                    state.radar.record(job, screen, fingerprint, &result, hints);
                }
            }
            if published {
                state.hub.radar_changed(&job.viewer);
            }
            if !local_only && published {
                let (delay, misses) = retry(job.misses, ready, deferred);
                state.db.radar_schedule(job, now + delay, misses).await?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn decoder_changes_fence_in_flight_assessments_in_both_directions() -> Result<()> {
        use crate::http::test_playback_outcome;
        use crate::season::radar::tests::{brain, disk, publish, request};
        use velvet_proto::{profiles::SourceMatching, radar::Mode};

        let (_dir, state) = brain().await;
        let movie = request(0);
        let file = disk(0);
        let report = async |result: &str| {
            let pid = state
                .preflight
                .register_attempt(&file.file.uid, 0, "AFTDCT31");
            let body = serde_json::json!({"playback_id":pid, "result":result});
            assert_eq!(test_playback_outcome(&state, body).await["recorded"], true);
        };
        publish(&state, std::slice::from_ref(&file)).await;
        let obs = evidence::observe_local(&state, &movie, &[0], Mode::Copy).await?;
        report("decoder_error").await;
        for (result, old, current) in [
            ("decoder_error", State::Ready, State::Waiting),
            ("ok", State::Waiting, State::Ready),
        ] {
            // Commit after the read and before the publication lock. No
            // existing result or playback plan can reveal this dependency.
            let first = AtomicBool::new(true);
            let (decision, _guard) = state
                .radar
                .evaluate_for_publication(|| async {
                    let decision =
                        evidence::evaluate(&state, &obs, &movie, SourceMatching::Exact, false)
                            .await?;
                    if first.swap(false, Ordering::Relaxed) {
                        assert_eq!(decision.active.state, old);
                        report(result).await;
                    }
                    Ok(decision)
                })
                .await?;
            assert_eq!(decision.active.state, current);
            assert_eq!(decision.hints.len(), usize::from(current == State::Ready));
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_changed_preference_reaches_screens_only_after_old_results_are_withdrawn() {
        use crate::season::radar::tests::{brain, default_subtitles};
        let (_dir, state) = brain().await;
        let (_id, mut screen) = state.hub.connect().unwrap();
        while screen.try_recv().is_ok() {}
        // The withdrawal can't finish while a result is being published.
        let publication = state.radar.publication.lock().await;
        let mut change = Box::pin(default_subtitles(&state, "off"));
        let blocked = timeout(Duration::from_millis(250), &mut change).await;
        assert!(blocked.is_err() && screen.try_recv().is_err());
        drop(publication);
        change.await;
        assert!(screen.try_recv().unwrap().contains("playback_prefs"));
    }

    #[tokio::test]
    async fn cancelled_crosswalk_retires_playback_and_finishes_only_its_radar_wake() {
        use crate::anime_crosswalk::{reconcile_links, test_cour};
        use crate::local::inventory_tests::{generations, monitor};
        use crate::season::radar::tests::{brain, disk, publish};

        let (_dir, state) = brain().await;
        state.plugins.set_builtin_scrapers(false);
        let (work, req) = test_cour::setup(&state).await;
        publish(&state, &[disk(2), disk(14)]).await;
        let ids = ["al:70001", "movie:4321"];
        for id in ids {
            monitor(&state, id, None).await;
        }
        let resolve = async || {
            state
                .resolve_streams(req.clone())
                .await
                .unwrap()
                .candidates
                .remove(0)
        };
        let old = resolve().await;
        assert!(old.filename.as_deref().unwrap().contains("S01E14"));
        let remembered = || {
            state
                .watch
                .lookup_candidate(&old.id, &[(ids[0], Some(1), Some(2))])
                .is_some()
        };
        assert!(remembered());
        let delayed = state.watch.begin_candidates(ids[0]);
        let show =
            serde_json::from_str(r#"{"seasons":[{"season_number":1,"episode_count":3}]}"#).unwrap();
        // Hold the actual publication lock to force a cancellation after
        // the swap, with no timing assumption about when COMMIT completes.
        let publication = state.radar.publication.lock().await;
        let mut writer = Box::pin(async {
            let _write = state.crosswalk_write.lock().await;
            reconcile_links(&state, 4321, Some(&show), work).await;
        });
        let committed = async {
            loop {
                if state
                    .db
                    .get_aliases_for_work(work)
                    .await
                    .unwrap()
                    .iter()
                    .any(|a| a.span.is_some_and(|s| s.ep_start == Some(1)))
                {
                    return;
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            () = &mut writer => panic!("Radar publication is still locked"),
            result = timeout(Duration::from_secs(10), committed) => result.unwrap(),
        }
        drop(writer);
        assert!(!remembered());
        assert!(!state.watch.publish_candidates(
            delayed,
            Some(1),
            Some(2),
            "Story",
            MediaKind::Anime,
            std::slice::from_ref(&old),
        ));
        assert_eq!(generations(&state, ids).await, [0, 0]);
        drop(publication);
        let fresh = resolve().await;
        assert!(fresh.filename.as_deref().unwrap().contains("S01E02"));
        tick(&state).await.unwrap();
        assert_eq!(generations(&state, ids).await, [1, 0]);
        assert!(
            state
                .watch
                .lookup_candidate(&fresh.id, &[(ids[0], Some(1), Some(2))])
                .is_some()
        );
        assert!(state.radar.deferred_inventory.lock().unwrap().is_empty());
    }

    async fn watch_movie(state: &BrainState, movie: &StreamResolveRequest) -> Monitor {
        let (key, _) = state
            .db
            .set_saved(&movie.media_id, movie.kind, &movie.title, None, true)
            .await
            .unwrap();
        let watch = Request {
            media_id: movie.media_id.clone(),
            title: movie.title.clone(),
            kind: movie.kind,
            mode: velvet_proto::radar::Mode::Copy,
            season: None,
            episode: None,
            work_id: None,
        };
        assert!(state.db.monitor_title(&key, &watch).await.unwrap());
        state.db.radar_due(0, 1).await.unwrap().remove(0)
    }

    #[tokio::test]
    async fn definitive_loss_fences_overlapping_discovery_and_withdraws_only_that_supplier() {
        use crate::season::radar::{
            test_hint,
            tests::{brain, request, torrent},
        };
        use velvet_proto::radar::Confidence;
        let (_dir, state) = brain().await;
        let movie = request(0);
        let job = watch_movie(&state, &movie).await;
        let hash = "b".repeat(40);
        let hint = test_hint(0, &torrent(0, &hash));
        let result = Assessment {
            state: State::Ready,
            confidence: Confidence::Confirmed,
            checked_at: Utc::now().timestamp(),
            ..Default::default()
        };
        assert!(
            state
                .db
                .radar_publish_with_sources(
                    &job,
                    "tv",
                    "en",
                    &result,
                    None,
                    Sources {
                        active: vec![hint.source_tag().unwrap()],
                        ..Default::default()
                    }
                )
                .await
                .unwrap()
        );
        state
            .radar
            .record(&job, "tv", "en".into(), &result, vec![hint]);
        let selected = || {
            state
                .radar
                .hint(&job.viewer, &job.key, "tv", "en", &movie)
                .is_some()
        };
        assert!(selected());
        let generation = state.plugins.provider_generation();
        let loss_for = |provider: &str| BTreeSet::from([(provider.to_owned(), hash.clone())]);
        let scan = state.radar.begin_scan().unwrap();
        let fenced = |provider: &str, hash: &str| {
            state
                .radar
                .observations
                .lock()
                .unwrap()
                .lost(std::iter::once((provider, hash)))
        };
        state
            .radar_sources_lost(generation, loss_for("other"))
            .await;
        state
            .radar_sources_lost(generation.wrapping_add(1), loss_for("torbox"))
            .await;
        assert!(selected());
        assert!(fenced("other", &hash));
        assert!(!fenced("torbox", &hash));
        let publication = state.radar.publication.lock().await;
        let before = state.radar.epoch();
        let mut batch = loss_for("torbox");
        batch.insert(("other".to_owned(), "c".repeat(40)));
        let mut loss = std::pin::pin!(state.radar_sources_lost(generation, batch));
        tokio::select! {
            biased;
            _ = &mut loss => panic!("loss must wait for publication"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(state.radar.epoch(), before.wrapping_add(1));
        assert!(fenced("torbox", &hash));
        assert!(fenced("other", &"c".repeat(40)));
        assert!(!fenced("torbox", &"c".repeat(40)));
        assert!(
            !selected(),
            "never reuse a known failed file while the DB is busy"
        );
        drop(publication);
        loss.await;
        assert!(!state.db.radar_entries("tv", "en").await.unwrap()[0].newly_ready);
        drop(scan);
        let _new_scan = state.radar.begin_scan().unwrap();
        assert!(!fenced("torbox", &hash));

        // A fresh cache miss on another screen can invalidate a partial
        // assessment or just one of the alternatives behind a comparison.
        let tag = evidence::source_tag("torbox", &hash);
        let partial = Assessment {
            state: State::Found,
            confidence: Confidence::Unknown,
            found: 1,
            total: 1,
            ..result.clone()
        };
        let sample = Some([
            Confidence::Unknown,
            Confidence::Confirmed,
            Confidence::Confirmed,
        ]);
        let sources = Sources {
            active: vec![tag.clone()],
            ..Default::default()
        };
        assert!(
            state
                .db
                .radar_publish_with_sources(&job, "tv", "en", &partial, sample, sources)
                .await
                .unwrap()
        );

        let backup = test_hint(0, &torrent(0, &"d".repeat(40)));
        let sources = Sources {
            active: vec![backup.source_tag().unwrap()],
            comparison: vec![tag],
            ..Default::default()
        };
        assert!(
            state
                .db
                .radar_publish_with_sources(&job, "other", "en", &result, sample, sources)
                .await
                .unwrap()
        );
        let losses = BTreeSet::from([("torbox".to_owned(), hash.clone())]);
        assert!(
            state
                .withdraw_discovery_losses(generation.wrapping_add(1), losses.clone())
                .await
                .is_err()
        );
        for screen in ["tv", "other"] {
            assert_eq!(state.db.radar_samples(screen, "en").await.unwrap().len(), 1);
        }
        state
            .withdraw_discovery_losses(generation, losses)
            .await
            .unwrap();
        assert!(!fenced("torbox", &hash), "discovery must not cancel itself");
        for screen in ["tv", "other"] {
            assert!(
                state
                    .db
                    .radar_samples(screen, "en")
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            state.db.radar_entries("tv", "en").await.unwrap()[0]
                .assessment
                .found,
            0
        );
        assert!(state.db.radar_entries("other", "en").await.unwrap()[0].newly_ready);
    }

    #[tokio::test]
    async fn unrelated_foreground_loss_does_not_strand_a_reserved_check() {
        use crate::season::radar::tests::{brain, disk, publish, request};
        use velvet_proto::DeviceProfile;
        let (_dir, state) = brain().await;
        let screen = "fire";
        assert!(
            state
                .hub
                .register_disconnected_device(DeviceProfile::fire_tv_aftdct31(screen))
        );
        publish(&state, &[disk(0)]).await;
        let movie = request(0);
        let job = watch_movie(&state, &movie).await;
        let now = Utc::now().timestamp();
        assert!(state.db.radar_schedule(&job, now + HOUR, 3).await.unwrap());
        let jobs = state.db.radar_due(now + HOUR, 1).await.unwrap();

        // Hold the worker before it can read the observation cache. Deliver
        // an unrelated withdrawal while both operations wait to publish.
        let publication = state.radar.publication.lock().await;
        let screens = [screen.to_owned()];
        let mut scan = std::pin::pin!(check(&state, &jobs, &screens, false));
        tokio::select! {
            biased;
            _ = &mut scan => panic!("scan must wait for publication"),
            _ = std::future::ready(()) => {}
        }
        let mut loss = std::pin::pin!(state.radar_sources_lost(
            state.plugins.provider_generation(),
            BTreeSet::from([("torbox".into(), "b".repeat(40))]),
        ));
        tokio::select! {
            biased;
            _ = &mut loss => panic!("withdrawal must wait for publication"),
            _ = std::future::ready(()) => {}
        }
        drop(publication);
        let (checked, ()) = tokio::join!(scan, loss);
        checked.unwrap();
        let prefs = preferences(&state, &job.viewer).await.unwrap();
        let fingerprint = policy(&state, &prefs, screen, false);
        assert!(state.db.radar_entries(screen, &fingerprint).await.unwrap()[0].newly_ready);
        assert!(
            state
                .radar
                .hint(&job.viewer, &job.key, screen, &fingerprint, &movie)
                .is_some()
        );
        assert_eq!(
            state
                .db
                .radar_samples(screen, &fingerprint)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            state
                .db
                .radar_due(now + CHECK - 1, 1)
                .await
                .unwrap()
                .is_empty()
        );
        let due = state
            .db
            .radar_due(Utc::now().timestamp() + CHECK, 1)
            .await
            .unwrap();
        assert_eq!(due[0].misses, 0);
    }

    #[tokio::test]
    async fn a_later_room_or_profile_reuses_observation_until_inventory_changes() {
        use crate::season::radar::tests::{brain, disk, publish, request};
        use velvet_proto::radar::Mode;
        let (_dir, state) = brain().await;
        publish(&state, &[disk(0)]).await;
        let mut target = schedule::Target {
            stream: request(0),
            units: vec![0],
            digital_released: true,
        };
        let first = state
            .radar
            .observe(&state, &target, Mode::Copy, false)
            .await
            .unwrap();
        assert_eq!(first.file_count(), 1);
        state.reassess_radar(None).await;
        state.refresh_radar(Some("profile:morgan")).await;
        target.stream.device_id = Some("cast".into());
        target.stream.preferred_audio_lang = Some("ja".into());
        let shared = state
            .radar
            .observe(&state, &target, Mode::Copy, false)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &shared));
        target.stream.title = "Another title".into();
        assert!(!first.reusable(&state, &target.stream, &[0], Mode::Copy));
        target.stream.title = "Story".into();
        state.refresh_radar_inventory(&["series:4321".into()]).await;
        let untouched = state
            .radar
            .observe(&state, &target, Mode::Copy, false)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &untouched));
        // The Saved alias can carry a work ID the original request lacks.
        let watch = Request {
            media_id: target.stream.media_id.clone(),
            title: "Story".into(),
            kind: MediaKind::Movie,
            mode: Mode::Copy,
            work_id: None,
            season: None,
            episode: None,
        };
        let (key, _) = state
            .db
            .set_saved(&watch.media_id, watch.kind, &watch.title, Some(42), true)
            .await
            .unwrap();
        assert!(state.db.monitor_title(&key, &watch).await.unwrap());
        state.refresh_radar_inventory(&["work:42".into()]).await;
        let local = state
            .radar
            .observe(&state, &target, Mode::Copy, true)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &local));
        let fresh = state
            .radar
            .observe(&state, &target, Mode::Copy, false)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &fresh));
        assert!(!Arc::ptr_eq(&local, &fresh));
        state.refresh_radar(None).await;
        assert!(state.radar.observations.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn retry_slows_down_after_four_misses_and_recovers() {
        assert_eq!(retry(0, false, false), (6 * HOUR, 1));
        assert_eq!(retry(3, false, false), (24 * HOUR, 4));
        assert_eq!(retry(19, true, false), (6 * HOUR, 0));
        assert_eq!(retry(3, false, true), (HOUR, 3));
        assert_eq!(retry(19, true, true), (HOUR, 19));
    }

    #[tokio::test]
    async fn sustained_play_keeps_the_original_arrival_across_refreshes_and_consumes_only_on_success()
     {
        use crate::season::radar::tests::brain;
        use velvet_proto::{
            profiles::EVERYONE,
            radar::{Confidence, Mode},
        };
        let (_dir, state) = brain().await;
        let request = Request {
            media_id: "series:42".into(),
            title: "Story".into(),
            kind: MediaKind::Series,
            mode: Mode::Season,
            work_id: None,
            season: Some(2),
            episode: None,
        };
        let mut play = WatchProgress {
            media_id: request.media_id.clone(),
            kind: request.kind,
            title: request.title.clone(),
            season: request.season,
            episode: Some(2),
            position_secs: 500.,
            duration_secs: None,
            percent: 0.,
            watched: false,
            last_played: Utc::now(),
        };
        let (key, _) = state
            .db
            .set_saved(&request.media_id, request.kind, &request.title, None, true)
            .await
            .unwrap();
        let ready = Assessment {
            state: State::Ready,
            confidence: Confidence::Confirmed,
            total: 3,
            found: 3,
            checked_at: Utc::now().timestamp(),
            summary: "Ready".into(),
        };
        let publish = || async {
            let watch = state.db.radar_due(0, 1).await.unwrap().remove(0);
            assert!(
                state
                    .db
                    .radar_publish(&watch, "fire", "en", &ready, None)
                    .await
                    .unwrap()
            );
        };
        let advance = |pid: &str, secs| {
            state
                .radar
                .plays
                .lock()
                .unwrap()
                .get_mut(pid)
                .unwrap()
                .started -= Duration::from_secs(secs);
        };
        let eligible = |pid: &str| {
            state
                .radar
                .plays
                .lock()
                .unwrap()
                .get(pid)
                .is_some_and(|p| p.arrival.is_some())
        };
        assert!(state.db.monitor_title(&key, &request).await.unwrap());
        publish().await;
        for (pid, season, unit) in [
            ("other", Some(1), Some(2)),
            ("outside", Some(2), Some(4)),
            ("special", Some(2), Some(0)),
            ("missing", Some(2), None),
        ] {
            let wrong = WatchProgress {
                season,
                episode: unit,
                ..play.clone()
            };
            state
                .radar_progress(pid, EVERYONE, &wrong, false, None)
                .await
                .unwrap();
            assert!(!eligible(pid));
        }
        state
            .radar_progress("bail", EVERYONE, &play, false, None)
            .await
            .unwrap();
        state
            .radar_progress("bail", EVERYONE, &play, true, None)
            .await
            .unwrap();
        assert!(!eligible("bail"));
        state
            .radar_progress("old", EVERYONE, &play, false, None)
            .await
            .unwrap();
        assert!(eligible("old"));
        state.db.stop_monitor(&key).await.unwrap();
        assert!(state.db.monitor_title(&key, &request).await.unwrap());
        publish().await;
        advance("old", 15);
        play.position_secs += 15.;
        state
            .radar_progress("old", EVERYONE, &play, false, None)
            .await
            .unwrap();
        advance("old", 16);
        play.position_secs += 16.;
        state
            .radar_progress("old", EVERYONE, &play, false, None)
            .await
            .unwrap();
        assert!(
            eligible("old"),
            "a zero-row write must not consume the play"
        );
        assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);

        state
            .radar_progress("ok", EVERYONE, &play, false, None)
            .await
            .unwrap();
        play.position_secs = 990.;
        state
            .radar_progress("ok", EVERYONE, &play, false, None)
            .await
            .unwrap();
        assert!(eligible("ok"), "a seek is not sustained playback");
        state.refresh_radar_inventory(&["tv:42".into()]).await;
        state.reassess_radar(Some(EVERYONE)).await;
        assert!(!state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);
        advance("ok", 15);
        play.position_secs += 15.;
        state
            .radar_progress("ok", EVERYONE, &play, false, None)
            .await
            .unwrap();
        advance("ok", 16);
        play.position_secs += 16.;
        state
            .radar_progress("ok", "profile:other", &play, false, None)
            .await
            .unwrap();
        let other = WatchProgress {
            episode: Some(1),
            ..play.clone()
        };
        state
            .radar_progress("ok", EVERYONE, &other, false, None)
            .await
            .unwrap();
        assert!(eligible("ok"));
        state
            .radar_progress("ok", EVERYONE, &play, false, None)
            .await
            .unwrap();
        assert!(!eligible("ok"));
        publish().await;
        assert!(!state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);

        // On a TV the first periodic callback can be at 15 s. Only the
        // final callback advances enough to acknowledge this new arrival.
        state.db.stop_monitor(&key).await.unwrap();
        assert!(state.db.monitor_title(&key, &request).await.unwrap());
        publish().await;
        play.position_secs = 15.;
        state
            .radar_progress("seek", EVERYONE, &play, false, None)
            .await
            .unwrap();
        advance("seek", 31);
        play.position_secs = 25.;
        state
            .radar_progress("seek", EVERYONE, &play, false, None)
            .await
            .unwrap();
        state
            .radar
            .plays
            .lock()
            .unwrap()
            .get_mut("seek")
            .unwrap()
            .started -= Duration::from_secs(1);
        play.position_secs = 55.;
        state
            .radar_progress("seek", EVERYONE, &play, true, None)
            .await
            .unwrap();
        assert!(
            state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready,
            "a terminal seek after a pause cannot acknowledge a release"
        );

        // webOS reports on pause, then falls silent. The user seeks in
        // the paused player and exits without resuming.
        play.position_secs = 15.;
        state
            .radar_progress("paused", EVERYONE, &play, false, None)
            .await
            .unwrap();
        advance("paused", 5);
        play.position_secs = 20.;
        state
            .radar_progress("paused", EVERYONE, &play, false, None)
            .await
            .unwrap();
        advance("paused", 31);
        play.position_secs = 65.;
        state
            .radar_progress("paused", EVERYONE, &play, true, None)
            .await
            .unwrap();
        assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);

        for (secs, position) in [(0, 15.), (16, 18.), (16, 47.)] {
            play.position_secs = position;
            if secs > 0 {
                advance("stalled", secs);
            }
            state
                .radar_progress("stalled", EVERYONE, &play, position == 47., None)
                .await
                .unwrap();
        }
        assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);

        // The same scrubber position can mean a fresh play, a long pause
        // followed by a seek, or a rewatch. Prefer the player clock.
        for counter in [false, true] {
            let pid = if counter { "reported" } else { "legacy" };
            for (secs, position, active) in [
                (0, 15., 15.),
                (11, 26., 26.),
                (4, 12., 27.),
                (1, 13., 28.),
                (20, 43., 28.),
            ] {
                if secs > 0 {
                    advance(pid, secs);
                }
                play.position_secs = position;
                state
                    .radar_progress(
                        pid,
                        EVERYONE,
                        &play,
                        position == 43.,
                        counter.then_some(active),
                    )
                    .await
                    .unwrap();
            }
            assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);
        }
        for (secs, position) in [(0, 15.), (12, 27.), (20, 57.)] {
            if secs > 0 {
                advance("short-pause", secs);
            }
            play.position_secs = position;
            state
                .radar_progress("short-pause", EVERYONE, &play, position == 57., None)
                .await
                .unwrap();
        }
        assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);

        // An old LG can remain paused through a whole heartbeat, then
        // report a single remote skip at Stop without an intervening seek.
        for (secs, position) in [(0, 7.), (8, 14.), (12, 26.), (18, 41.)] {
            if secs > 0 {
                advance("silent-pause", secs);
            }
            play.position_secs = position;
            state
                .radar_progress("silent-pause", EVERYONE, &play, position == 41., None)
                .await
                .unwrap();
        }
        assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);

        for position in [15., 30., 40.] {
            play.position_secs = position;
            if let Some(p) = state.radar.plays.lock().unwrap().get_mut("terminal") {
                p.started = Instant::now() - Duration::from_secs_f64(position - 15.);
            }
            state
                .radar_progress("terminal", EVERYONE, &play, false, None)
                .await
                .unwrap();
        }
        state
            .radar
            .plays
            .lock()
            .unwrap()
            .get_mut("terminal")
            .unwrap()
            .started = Instant::now() - Duration::from_secs(35);
        play.position_secs = 50.;
        state
            .radar_progress("terminal", "another", &play, true, None)
            .await
            .unwrap();
        assert!(eligible("terminal"));
        assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);
        state
            .radar_progress("terminal", EVERYONE, &play, true, None)
            .await
            .unwrap();
        assert!(!eligible("terminal"));
        assert!(!state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);

        state.db.stop_monitor(&key).await.unwrap();
        assert!(state.db.monitor_title(&key, &request).await.unwrap());
        publish().await;
        play.position_secs = 700.;
        state
            .radar_progress("clock", EVERYONE, &play, false, Some(15.))
            .await
            .unwrap();
        advance("clock", 15);
        play.position_secs += 15.;
        state
            .radar_progress("clock", EVERYONE, &play, false, Some(15.))
            .await
            .unwrap();
        advance("clock", 16);
        play.position_secs += 16.;
        state
            .radar_progress("clock", EVERYONE, &play, false, None)
            .await
            .unwrap();
        assert!(state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);
        state
            .radar_progress("clock", EVERYONE, &play, true, Some(31.))
            .await
            .unwrap();
        assert!(!state.db.radar_entries("fire", "en").await.unwrap()[0].newly_ready);
    }
}
