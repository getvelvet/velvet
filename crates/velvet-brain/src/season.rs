//! Whole-season planning happens *after* the ordinary resolve cache. Only
//! the short-lived read-only inventory is shared across viewers. No links,
//! account writes or per-episode requests are made by the planner.
mod diagnostics;
mod evidence;
mod inventory;
mod mapping;
mod play;
pub(crate) mod radar;
mod scope;
pub(crate) use diagnostics::routes;

pub(crate) use play::{Intent, Measurement, Selection};

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::future::join_all;
use tokio::time::{Instant, timeout};
use velvet_db::pins::ChoiceEpoch;
use velvet_plugins::{PluginHost, canonical_info_hash};
use velvet_proto::pins::{PinHit, PrintPin};
use velvet_proto::season::{InventoryStatus, SeasonPlan, SeasonSource};
use velvet_proto::{
    MediaKind, StreamCandidate, StreamResolveRequest, StreamResolveResponse, WatchCut,
};
use velvet_ranker::{DeviceCaps, RoomPrefs};

use crate::{BrainState, GatheredResolve, prefetch::ResolveKey, preflight};
use evidence::Report;
use inventory::Pack;
use mapping::Mapping;
use scope::Target;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Off,
    Interactive,
    Picker,
}

const CANDIDATES: usize = 32;
const PROVIDER_READS: usize = 3;
const INTERACTIVE_WAIT: Duration = Duration::from_millis(25);
const PICKER_WAIT: Duration = Duration::from_millis(650);

#[derive(Debug)]
pub(crate) struct Context {
    viewer: String,
    kind: MediaKind,
    device: Option<String>,
    caps: DeviceCaps,
    model: String,
    inherited_mode: Option<(i64, Option<String>)>,
    room: RoomPrefs,
    langs: preflight::TrackLanguages,
    required: (bool, bool),
    scrape_coords: (Option<u16>, Option<u16>),
}

impl Context {
    pub(super) fn for_rank(
        gathered: &GatheredResolve,
        required: (bool, bool),
    ) -> Option<Arc<Self>> {
        let req = &gathered.request;
        // Watch Here has its own resolver. A remembered-file claim is only
        // appropriate on TVs that can confirm the exact selection.
        if req.kind == MediaKind::Movie || req.screen.is_some() || gathered.candidates.is_empty() {
            return None;
        }
        let (room, langs) = BrainState::room_preferences(
            req,
            gathered.original_language.as_deref(),
            gathered.duration,
        );
        Some(Arc::new(Self {
            viewer: velvet_db::viewer::current(),
            kind: req.kind,
            device: req.device_id.clone(),
            caps: DeviceCaps::from(&gathered.device),
            model: gathered.device.model.clone(),
            inherited_mode: gathered
                .inherited_audio_root
                .map(|id| (id, req.audio_mode.clone())),
            room,
            langs,
            required,
            scrape_coords: gathered.scrape_coords,
        }))
    }

    async fn current(&self, state: &BrainState) -> bool {
        if self.viewer != velvet_db::viewer::current() {
            return false;
        }
        if let Some(id) = &self.device {
            let Ok(Some(profile)) = state.db.get_device(id).await else {
                return false;
            };
            let Ok(device) = state.effective_device_profile(profile).await else {
                return false;
            };
            if self.model != device.model || self.caps != DeviceCaps::from(&device) {
                return false;
            }
        }
        if let Some((root, mode)) = &self.inherited_mode {
            return crate::anime::get_work_audio_mode_opt(state, *root).await == *mode;
        }
        true
    }

    fn aligned(&self, state: &BrainState, target: &Target, hash: &str) -> bool {
        if let Some(s) = target.season {
            return self.scrape_coords == (Some(s), Some(target.episode))
                || state
                    .preflight
                    .is_tmdb_numbered(&target.media, s, target.episode, hash);
        }
        let Some(n) = state
            .preflight
            .native_numbering(&target.media, target.episode, hash)
        else {
            return self.scrape_coords == (Some(1), Some(target.episode));
        };
        target
            .map_span(velvet_proto::pins::UnitSpan {
                unit_kind: velvet_proto::UnitKind::Episode,
                season_num: Some(n.season),
                unit_start: u32::from(n.episode),
                unit_end: u32::from(n.episode),
            })
            .is_some_and(|s| s.contains(target.unit()))
    }
}

#[derive(Default)]
pub(crate) struct Seasons {
    cache: inventory::Cache,
    plays: play::Plays,
    recent: Mutex<VecDeque<Recent>>,
}

#[derive(Clone)]
struct Recent {
    until: Instant,
    generation: u64,
    query: ResolveKey,
    ctx: Arc<Context>,
    epoch: ChoiceEpoch,
    plan: SeasonPlan,
}

struct Evaluation {
    pack: Pack,
    mapping: Mapping,
    report: Report,
    hit: Option<PinHit>,
}

impl Evaluation {
    fn accepts(&self, target: &Target, c: &StreamCandidate) -> bool {
        let Some(f) = self.mapping.requested(target) else {
            // A cold lookup may finish during the actual play. There is no
            // ordering or binding based on this provisional observation.
            return self.mapping.status == InventoryStatus::Unknown;
        };
        self.report.veto == 0
            && (self.mapping.status == InventoryStatus::Inspected || self.hit.is_some())
            && mapping::candidate_agrees(c.filename.as_deref(), c.file_idx, f, self.hit.is_some())
    }
}

fn candidate_pack(state: &BrainState, c: &StreamCandidate) -> Option<Pack> {
    if !c.cached
        || c.score <= 0
        || c.veto != 0
        || c.direct_url.is_some()
        || c.id.len() > 512
        || PluginHost::is_playback_stream(&c.id)
        || crate::local::is_candidate(c)
        || crate::adapters::is_candidate(c)
    {
        return None;
    }
    let provider = c.debrid_provider.as_deref()?;
    if !state.plugins.debrid_capabilities(provider)?.typed {
        return None;
    }
    Some(Pack {
        provider: provider.into(),
        hash: canonical_info_hash(c.info_hash.as_deref()?)?,
        generation: state.plugins.credential_generation(),
    })
}

fn same_pack(pin: &PrintPin, pack: &Pack) -> bool {
    pin.spec.info_hash == pack.hash && pin.spec.provider_id == pack.provider
}

struct Decision {
    plan: SeasonPlan,
    query: ResolveKey,
    ctx: Arc<Context>,
    epoch: ChoiceEpoch,
    rows: Vec<Row>,
    generation: u64,
}

struct Row {
    source: SeasonSource,
    veto: u32,
    // None when there is no safe comparison. Release group is only a
    // preference between equivalent runs, never a file binding.
    preference: Option<(u16, u16, bool)>,
    offer: Option<play::Offer>,
}

// The caller passes the non-empty, veto-partitioned Goose order.
fn preferred_source(
    order: &[usize],
    rows: &[Row],
    owned_top: bool,
    score: impl Fn(usize) -> i32,
) -> usize {
    let first = order[0];
    if owned_top {
        return first;
    }
    let row = |i| rows.iter().find(|r| r.source.index == i);
    let mut best = first;
    let mut comparable = row(first).and_then(|r| r.preference).is_some();
    for &i in order.iter().skip(1).take(CANDIDATES - 1) {
        if !velvet_ranker::same_quality(score(first), score(i)) {
            break;
        }
        let current = row(best);
        if current.is_some_and(|r| r.source.remembered) {
            break;
        }
        // An addon at any position blocks speculative run comparisons.
        // Only the viewer's exact choice may cross it within this tier.
        let Some(b) = row(i) else {
            comparable = false;
            continue;
        };
        comparable &= b.preference.is_some();
        if b.source.remembered || (comparable && b.preference > current.and_then(|r| r.preference))
        {
            best = i;
        }
    }
    best
}

impl Decision {
    fn publish(mut self, seasons: &Seasons, response: &mut StreamResolveResponse) {
        for row in &self.rows {
            if row.veto != 0 {
                let c = &mut response.candidates[row.source.index];
                c.veto |= row.veto;
                c.veto_line = if row.source.inventory == InventoryStatus::Unavailable {
                    Some("Print unavailable".into())
                } else if row.source.gaps.contains(&self.plan.episode) {
                    Some(format!("E{} missing from this print", self.plan.episode))
                } else {
                    velvet_ranker::veto_line(c.veto).map(str::to_owned)
                };
                c.score = i32::MIN;
            }
        }
        let mut order: Vec<usize> = (0..response.candidates.len()).collect();
        // Stable partition. No boost can cross a Goose veto, an owned top
        // choice or a quality boundary. A verified pin is viewer evidence
        // even if the other providers cannot report their inventories.
        if self.rows.iter().any(|r| r.veto != 0) {
            order.sort_by_key(|&i| response.candidates[i].score <= 0);
        }
        if let Some(&first) = order.first() {
            let top = &response.candidates[first];
            let owned_top = crate::local::is_candidate(top) || crate::adapters::is_candidate(top);
            let best = preferred_source(&order, &self.rows, owned_top, |i| {
                response.candidates[i].score
            });
            if best != first {
                let at = order.iter().position(|&i| i == best).unwrap();
                order[..=at].rotate_right(1);
            }
        }
        for mut row in self.rows {
            if let Some(mut offer) = row.offer {
                let candidate = &mut response.candidates[row.source.index];
                offer.describe_hit(candidate);
                row.source.pick_id = Some(offer.pick_id(candidate));
                row.source.choice = Some(seasons.plays.offer(offer, candidate));
            }
            row.source.index = order.iter().position(|&i| i == row.source.index).unwrap();
            self.plan.sources.push(row.source);
        }
        self.plan.sources.sort_by_key(|r| r.index);
        if !order.iter().copied().eq(0..order.len()) {
            let mut old: Vec<_> = response.candidates.drain(..).map(Some).collect();
            response
                .candidates
                .extend(order.into_iter().map(|i| old[i].take().unwrap()));
        }
        if response.auto_play.is_some() {
            response.auto_play = response
                .candidates
                .first()
                .filter(|c| c.cached && c.score > 0)
                .cloned();
        }
        let mut diagnostic = self.plan.clone();
        for source in &mut diagnostic.sources {
            source.choice = None;
            source.pick_id = None;
        }
        let mut recent = seasons.recent.lock().unwrap();
        recent.retain(|r| r.until > Instant::now() && r.query != self.query);
        recent.push_front(Recent {
            until: Instant::now() + Duration::from_secs(20),
            generation: self.generation,
            query: self.query,
            ctx: self.ctx,
            epoch: self.epoch,
            plan: diagnostic,
        });
        recent.truncate(8);
        response.season_plan = Some(self.plan);
    }
}

impl Seasons {
    pub(crate) fn forget_report(&self, work: i64) {
        self.recent
            .lock()
            .unwrap()
            .retain(|s| s.plan.work_id != Some(work));
    }

    pub(crate) fn invalidate(&self) {
        self.cache.clear();
        self.recent.lock().unwrap().clear();
        self.plays.invalidate();
    }

    pub(super) async fn apply(
        &self,
        state: &BrainState,
        request: &StreamResolveRequest,
        context: Arc<Context>,
        detailed: bool,
        response: &mut StreamResolveResponse,
    ) {
        if request.screen.is_some() {
            return;
        }
        let wait = if detailed {
            PICKER_WAIT
        } else {
            INTERACTIVE_WAIT
        };
        let result = timeout(
            wait + Duration::from_millis(45),
            self.decide(state, request, context, wait, &response.candidates),
        )
        .await;
        // On contention the original ranked response is left intact.
        if let Ok(Some(plan)) = result
            && plan.generation == state.plugins.credential_generation()
        {
            plan.publish(self, response);
        }
    }

    async fn decide(
        &self,
        state: &BrainState,
        request: &StreamResolveRequest,
        ctx: Arc<Context>,
        wait: Duration,
        candidates: &[StreamCandidate],
    ) -> Option<Decision> {
        let generation = state.plugins.credential_generation();
        let plausible: Vec<_> = candidates
            .iter()
            .take(CANDIDATES)
            .enumerate()
            .filter_map(|(i, c)| Some((i, candidate_pack(state, c)?)))
            .collect();
        if plausible.is_empty() {
            return None;
        }
        let target = Arc::new(Target::load(state, request).await?);
        let mut plan = target.summary();
        let (epoch, pin) = if let Some(work) = target.work {
            let choice = state.db.print_choice(work, WatchCut::Default).await.ok()?;
            (choice.epoch, choice.pin)
        } else {
            (ChoiceEpoch::default(), None)
        };
        plan.remembered = epoch.active;
        plan.forgotten = epoch.disabled;
        let mut packs = Vec::new();
        let usable = |p: &Pack| ctx.aligned(state, &target, &p.hash);
        if let Some(pin) = &pin
            && let Some((_, p)) = plausible
                .iter()
                .find(|(_, p)| same_pack(pin, p) && usable(p))
        {
            packs.push(p.clone());
        }
        for (_, p) in &plausible {
            if packs.len() == PROVIDER_READS {
                break;
            }
            if usable(p) && !packs.contains(p) {
                packs.push(p.clone());
            }
        }
        let flights = packs
            .iter()
            .filter_map(|p| self.cache.request(state, p))
            .map(|mut rx| async move {
                let _ = rx.wait_for(Option::is_some).await;
            });
        let _ = timeout(wait, join_all(flights)).await;
        let mut evaluated = Vec::new();
        for pack in packs {
            let mut hit = None;
            let mut changed = false;
            let mut mapping = self
                .cache
                .current(&pack)
                .map_or_else(Mapping::default, |inv| Mapping::from_inspect(&target, &inv));
            if let Some(active) = pin.as_ref().filter(|p| same_pack(p, &pack)) {
                let saved = state
                    .db
                    .print_pin(active.work_id, WatchCut::Default)
                    .await
                    .ok()?;
                if saved.pin.revision != active.revision {
                    return None;
                }
                if mapping.status == InventoryStatus::Unknown
                    && saved.files.len() <= inventory::MAX_FILES
                {
                    mapping = Mapping::from_saved(&target, &saved);
                }
                if let Ok(found) = state
                    .db
                    .lookup_print_pin(active.work_id, WatchCut::Default, target.unit())
                    .await
                {
                    if found.pin.revision != active.revision {
                        return None;
                    }
                    if mapping.confirms(&target, &found.file, &pack.provider) {
                        hit = Some(found);
                    } else if mapping.status != InventoryStatus::Unavailable {
                        changed = true;
                    }
                }
            }
            let mut report = evidence::assess(state, &target, &ctx, &pack, &mapping, hit.is_some())
                .await
                .ok()?;
            if changed {
                // The same hash with a different path, length or unit cannot
                // quietly fall through to the heuristic resolver.
                report.veto |= velvet_ranker::VETO_IDENTITY_AMBIGUOUS;
                report.row.run = 0;
                if !report.row.blocked.contains(&target.episode) {
                    report.row.blocked.push(target.episode);
                }
            }
            evaluated.push(Evaluation {
                pack,
                mapping,
                report,
                hit,
            });
        }
        let mut decision = Decision {
            plan,
            query: ResolveKey::from_request(request, None),
            ctx: ctx.clone(),
            epoch,
            rows: Vec::new(),
            generation,
        };
        for (index, pack) in plausible {
            let Some(e) = evaluated.iter().find(|e| e.pack == pack) else {
                // Bounds and coordinate conflicts are uncertainty, not gaps.
                decision.rows.push(Row {
                    source: SeasonSource {
                        index,
                        line: "Season files unknown".into(),
                        ..Default::default()
                    },
                    veto: 0,
                    preference: None,
                    offer: None,
                });
                continue;
            };
            let c = &candidates[index];
            let mut source = e.report.row.clone();
            source.index = index;
            let eligible = e.accepts(&target, c);
            let group = pin
                .as_ref()
                .and_then(|p| p.spec.release_group.as_deref())
                .zip(c.release_group.as_deref())
                .is_some_and(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b));
            let preference = (eligible
                && !epoch.disabled
                && source.inventory == InventoryStatus::Inspected
                && source.run > 0
                && !target.uncertain
                && target.aired.len() > 1)
                .then_some((source.run, source.likely, group));
            let saved = e.hit.is_some() && source.inventory == InventoryStatus::Saved;
            let flight = if saved {
                None
            } else {
                self.cache.flight(&pack)
            };
            let offer = (eligible
                && !epoch.disabled
                && request
                    .device_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty() && id.len() <= 256)
                && (target.aired.contains(&target.episode) || e.hit.is_some())
                && (saved
                    || (flight.is_some()
                        && (e.hit.is_some()
                            || e.mapping.pack()
                            || e.mapping.status == InventoryStatus::Unknown))))
                .then(|| {
                    play::Offer::new(request, ctx.clone(), target.clone(), epoch, e, c, flight)
                });
            source.remembered = offer.is_some() && e.hit.is_some();
            source.line = evidence::describe(&target, &source);
            let veto = if source.inventory == InventoryStatus::Unavailable
                || (source.files > 0 && source.gaps.contains(&target.episode))
            {
                velvet_ranker::VETO_IDENTITY_AMBIGUOUS
            } else {
                e.report.veto
            };
            decision.rows.push(Row {
                source,
                veto,
                preference,
                offer,
            });
        }
        ctx.current(state).await.then_some(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exact_print_can_cross_an_intervening_unplanned_source() {
        let row = |index, run, remembered| Row {
            source: SeasonSource {
                index,
                remembered,
                ..Default::default()
            },
            preference: Some((run, 0, false)),
            veto: 0,
            offer: None,
        };
        // Row 1 is an opaque addon. Rows 0 and 2 are comparable packs.
        let mut rows = [row(0, 1, false), row(2, 5, false)];
        let choose = |order: &[usize], rows: &[Row], scores: [i32; 3]| {
            preferred_source(order, rows, false, |i| scores[i])
        };
        let tied = [104, 103, 101];
        assert_eq!(choose(&[1, 0, 2], &rows, tied), 1);
        assert_eq!(choose(&[0, 1, 2], &rows, tied), 0);
        assert_eq!(choose(&[0, 2, 1], &rows, tied), 2);
        rows[1].source.remembered = true;
        assert_eq!(choose(&[0, 1, 2], &rows, tied), 2);
        assert_eq!(choose(&[1, 0, 2], &rows, tied), 2);
        assert_eq!(choose(&[1, 2], &rows, tied), 2);
        assert_eq!(preferred_source(&[1, 0, 2], &rows, true, |i| tied[i]), 1);
        assert_eq!(choose(&[1, 2], &rows, [104, 103, 100]), 1);
        assert_eq!(choose(&[0, 1, 2], &rows, [104, 103, 100]), 0);
        assert_eq!(choose(&[0, 1, 2], &rows, [104, 103, i32::MIN]), 0);
    }
}
