//! One low-priority worker per Brain. A bounded batch shares a single source
//! observation across matching requests. Per-room judgments and ephemeral
//! hints are made separately, and a stale job cannot revive a stopped watch.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use super::{policy, preferences, schedule};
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
use velvet_db::{radar::Monitor, viewer};
use velvet_proto::{
    MediaKind, StreamResolveRequest,
    radar::{Assessment, Request, State},
};

const HOUR: i64 = 3600;
const CHECK: i64 = 6 * HOUR;
pub(super) const FRESH: i64 = CHECK + HOUR;
const MAX_PLANS: usize = 128;
// Briefly share overlapping opt-ins, room joins, and profile edits. Large
// libraries must not turn a small title cache into an unbounded file index.
const MAX_OBSERVATIONS: usize = 12;
const MAX_FILES: usize = 3072;
const MAX_PENDING_PLAYS: usize = 128;
const BATCH: u32 = 64;
const JOB_BUDGET: Duration = Duration::from_secs(35);
const MIN_PLAY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Worker {
    signal: Arc<Notify>,
    /// A changed catalog must hide old judgments even during the scan.
    epoch: AtomicU64,
    config_changed: AtomicBool,
    observations: Mutex<VecDeque<Arc<evidence::Observation>>>,
    plans: Mutex<VecDeque<Plan>>,
    plays: Mutex<HashMap<String, Play>>,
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
    viewer: String,
    started: Instant,
    initial: f64,
    acknowledged: bool,
}

impl Worker {
    pub(crate) fn configuration_changed(&self) {
        self.config_changed.store(true, Ordering::Release);
        self.notify();
    }

    pub(crate) fn notify(&self) {
        self.signal.notify_one()
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
    async fn observe(
        &self,
        state: &Arc<BrainState>,
        target: &schedule::Target,
        mode: velvet_proto::radar::Mode,
    ) -> Result<Arc<evidence::Observation>> {
        let epoch = self.epoch();
        if let Some(hit) = self
            .observations
            .lock()
            .unwrap()
            .iter()
            .find(|obs| obs.reusable(state, &target.stream, &target.units, mode))
            .cloned()
        {
            return Ok(hit);
        }
        let observation =
            Arc::new(evidence::observe(state, &target.stream, &target.units, mode).await?);
        let mut entries = self.observations.lock().unwrap();
        if epoch == self.epoch() && observation.file_count() <= MAX_FILES {
            entries.push_front(Arc::clone(&observation));
            let mut total = 0;
            let keep = entries
                .iter()
                .take(MAX_OBSERVATIONS)
                .take_while(|obs| {
                    total += obs.file_count();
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
    pub(crate) fn forget(&self, id: &str) {
        self.plans.lock().unwrap().retain(|p| p.viewer != id);
        self.plays.lock().unwrap().retain(|_, p| p.viewer != id);
    }

    /// Never infer a sustained start from a single seek, resume offset, or
    /// stopped packet. Accept only progress the playback lease has accepted.
    pub(crate) fn sustained(&self, pid: &str, viewer: &str, position: f64, stopped: bool) -> bool {
        let mut plays = self.plays.lock().unwrap();
        if stopped {
            plays.remove(pid);
            return false;
        }
        if pid.is_empty() || !position.is_finite() || position < 0. {
            return false;
        }
        if plays.len() >= MAX_PENDING_PLAYS
            && !plays.contains_key(pid)
            && let Some(old) = plays
                .iter()
                .min_by_key(|(_, p)| p.started)
                .map(|(id, _)| id.clone())
        {
            plays.remove(&old);
        }
        let entry = plays.entry(pid.into()).or_insert_with(|| Play {
            viewer: viewer.into(),
            started: Instant::now(),
            initial: position,
            acknowledged: false,
        });
        if entry.viewer != viewer || entry.acknowledged {
            return false;
        }
        let elapsed = entry.started.elapsed();
        let delta = position - entry.initial;
        if delta < 0. || delta > elapsed.as_secs_f64() * 3. + 10. {
            entry.started = Instant::now();
            entry.initial = position;
        } else if elapsed >= MIN_PLAY && delta >= MIN_PLAY.as_secs_f64() {
            entry.acknowledged = true;
            return true;
        }
        false
    }

    fn record(
        &self,
        watch: &Monitor,
        screen: &str,
        fingerprint: String,
        assessment: &Assessment,
        hints: Vec<Hint>,
    ) {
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
    /// Called on actual inventory changes. A removed edition must lose its
    /// place on Home immediately, including while playback defers discovery.
    pub(crate) async fn refresh_radar(&self, viewer: Option<&str>) {
        if viewer.is_none() {
            self.radar.epoch.fetch_add(1, Ordering::AcqRel);
            self.radar.observations.lock().unwrap().clear();
        }
        self.reassess_radar(viewer).await;
    }

    /// A changed TV or preference invalidates judgments, not file evidence.
    pub(crate) async fn reassess_radar(&self, viewer: Option<&str>) {
        if let Some(id) = viewer {
            self.radar.forget(id)
        } else {
            self.radar.plans.lock().unwrap().clear()
        }
        if let Err(error) = self.db.wake_radar(viewer).await {
            tracing::warn!(%error,"could not queue a Radar refresh");
        }
        self.radar.notify();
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

fn retry(misses: u32, ready: bool) -> (i64, u32) {
    if ready {
        return (CHECK, 0);
    }
    let misses = misses.saturating_add(1);
    (if misses >= 4 { 24 * HOUR } else { CHECK }, misses)
}

pub(super) async fn tick(state: &Arc<BrainState>) -> Result<bool> {
    if state.radar.config_changed.swap(false, Ordering::AcqRel)
        && let Err(error) = state.db.wake_radar(None).await
    {
        state.radar.config_changed.store(true, Ordering::Release);
        return Err(error);
    }
    let now = Utc::now().timestamp();
    let mut jobs = state.db.radar_due(now, BATCH).await?;
    if jobs.is_empty() {
        return Ok(false);
    }
    let devices = state.hub.list_devices();
    if devices.is_empty()
        || devices.iter().any(|d| d.online && d.now_playing.is_some())
        || state.watch.has_active()
    {
        return Ok(false);
    }
    let target = jobs[0].request.clone();
    let full = jobs.len() == BATCH as usize;
    let before = jobs.len();
    jobs.retain(|j| same_target(&j.request, &target));
    let screens: Vec<_> = devices.into_iter().map(|d| d.device_id).collect();
    match timeout(JOB_BUDGET, check(state, &jobs, &screens)).await {
        Ok(Ok(())) => {}
        outcome => {
            if let Ok(Err(error)) = outcome {
                tracing::debug!(%error,"Radar observation deferred")
            }
            for job in &jobs {
                state.db.radar_schedule(job, now + HOUR, job.misses).await?;
            }
        }
    }
    Ok(full || before > jobs.len())
}

async fn check(state: &Arc<BrainState>, jobs: &[Monitor], screens: &[String]) -> Result<()> {
    let first = &jobs[0];
    let target = schedule::target(state, &first.request).await;
    let observation = match &target {
        Ok(target) => Some(
            state
                .radar
                .observe(state, target, first.request.mode)
                .await?,
        ),
        Err(_) => None,
    };
    let now = Utc::now().timestamp();
    for job in jobs {
        viewer::scope(job.viewer.clone(), async {
            let prefs = preferences(state, &job.viewer).await?;
            let mut ready = false;
            let mut published = false;
            let mut stream = target.as_ref().ok().map(|t| t.stream.clone());
            if let Some(stream) = &mut stream {
                stream.preferred_audio_lang = prefs.audio_language.clone();
                stream.preferred_subtitle_lang = prefs.subtitle_language.clone();
                stream.audio_mode = super::audio_mode(state, &prefs, stream).await;
            }
            for screen in screens {
                let fingerprint = policy(state, &prefs, screen);
                let (mut result, hints, comparison) = match (&mut stream, &observation) {
                    (Some(stream), Some(observation)) => {
                        stream.device_id = Some(screen.clone());
                        let (active, hints, policies) =
                            evidence::compare(state, observation, stream, prefs.source_matching)
                                .await?;
                        let comparison = (active.total > 0).then(|| policies.map(|p| p.confidence));
                        (active, hints, comparison)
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
                    ),
                };
                if result.checked_at == 0 {
                    result.checked_at = now;
                }
                ready |= result.state == State::Ready;
                if state
                    .db
                    .radar_publish(job, screen, &fingerprint, &result, comparison)
                    .await?
                {
                    published = true;
                    state.radar.record(job, screen, fingerprint, &result, hints);
                }
            }
            if published {
                state.hub.radar_changed(&job.viewer);
            }
            let (delay, misses) = retry(job.misses, ready);
            state.db.radar_schedule(job, now + delay, misses).await
        })
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_later_room_or_profile_reuses_observation_until_inventory_changes() {
        use crate::season::radar::tests::{brain, disk, publish, request};
        use velvet_proto::radar::Mode;
        let (_dir, state) = brain().await;
        publish(&state, &[disk(0)]).await;
        let mut target = schedule::Target {
            stream: request(0),
            units: vec![0],
        };
        let first = state
            .radar
            .observe(&state, &target, Mode::Copy)
            .await
            .unwrap();
        assert_eq!(first.file_count(), 1);
        state.reassess_radar(None).await;
        state.refresh_radar(Some("profile:morgan")).await;
        target.stream.device_id = Some("cast".into());
        target.stream.preferred_audio_lang = Some("ja".into());
        let shared = state
            .radar
            .observe(&state, &target, Mode::Copy)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &shared));
        target.stream.title = "Another title".into();
        assert!(!first.reusable(&state, &target.stream, &[0], Mode::Copy));
        target.stream.title = "Story".into();
        state.refresh_radar(None).await;
        let fresh = state
            .radar
            .observe(&state, &target, Mode::Copy)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &fresh));
    }

    #[test]
    fn retry_slows_down_after_four_misses_and_recovers() {
        assert_eq!(retry(0, false), (6 * HOUR, 1));
        assert_eq!(retry(3, false), (24 * HOUR, 4));
        assert_eq!(retry(19, true), (6 * HOUR, 0));
    }

    #[test]
    fn resume_stop_and_seek_do_not_consume_an_arrival() {
        let radar = Worker::default();
        assert!(!radar.sustained("failed", "A", 500., false));
        assert!(!radar.sustained("failed", "A", 500., true));
        assert!(!radar.sustained("ok", "A", 500., false));
        assert!(!radar.sustained("ok", "A", 990., false));
        radar.plays.lock().unwrap().get_mut("ok").unwrap().started -= Duration::from_secs(31);
        assert!(!radar.sustained("ok", "B", 1021., false));
        assert!(radar.sustained("ok", "A", 1021., false));
        assert!(!radar.sustained("ok", "A", 1022., false));
    }
}
