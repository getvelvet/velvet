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
pub(crate) use scope::learned_cour_hit_current;

pub(crate) use play::{ExactOffer, Intent, Measurement, Selection};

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
use velvet_ranker::{DeviceCaps, RoomPrefs, Why};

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

/// The same picture and audio tier on Radar and on a fresh resolve. The
/// sortable score also contains history, language, codec and seeder signals.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Quality {
    pub height: u16,
    hdr: u32,
    channels: Option<&'static str>,
}

impl From<Why> for Quality {
    fn from(why: Why) -> Self {
        Self {
            height: why.height(),
            hdr: why.hdr_class(),
            channels: why.channels(),
        }
    }
}

pub(crate) fn measured_picture(truth: &velvet_ranker::ContainerTruth) -> bool {
    use velvet_ranker::TruthContainer;
    truth.height > 0
        && truth.vcodec.is_some()
        && matches!(truth.container, TruthContainer::Mkv | TruthContainer::Mp4)
}

/// How a file's known tracks suit the viewer, for a season plan, a Radar
/// check and an Exact movie. With full subtitles off, missing dialogue is
/// waived only for a soundtrack the viewer would play.
#[derive(Clone, Copy)]
pub(crate) struct TrackFit {
    /// Positive evidence of a match. Unread audio never counts as one.
    pub fits: bool,
    /// Ruled out, however the unread tracks turn out.
    pub conflicts: bool,
    /// What the ranker may assume about this file's missing dialogue.
    pub dialogue_optional: bool,
}

impl TrackFit {
    pub(crate) fn new(
        tracks: preflight::VerifiedLanguage,
        langs: &preflight::TrackLanguages,
        mode: velvet_ranker::AudioMode,
        truth: &velvet_ranker::ContainerTruth,
        required: (bool, bool),
        dialogue_optional: bool,
    ) -> Self {
        let waived = |soundtrack: bool| preflight::VerifiedLanguage {
            has_target_sub: tracks.has_target_sub || (dialogue_optional && soundtrack),
            ..tracks
        };
        let heard = tracks.has_original_audio || tracks.has_understood_audio;
        let possible = heard || !tracks.audio_complete;
        Self {
            fits: waived(heard).satisfies(langs, mode, truth, required),
            conflicts: waived(possible).conflicts(
                langs,
                mode,
                truth.has_target_audio,
                required,
                true,
            ),
            dialogue_optional: dialogue_optional && possible,
        }
    }
}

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
    /// The reading of `Default subtitles` this ranking was made from.
    dialogue_optional: bool,
    scrape_coords: (Option<u16>, Option<u16>),
    title: String,
    alternate_titles: Vec<String>,
    year: Option<u16>,
    /// Positions in the ranked movie list, which the season planner never
    /// permutes. Kept off the wire and scoped to this ranking's cache key.
    pub(crate) confirmed_movies: Vec<usize>,
}

impl Context {
    pub(super) fn for_rank(
        gathered: &GatheredResolve,
        required: (bool, bool),
        dialogue_optional: bool,
        confirmed_movies: Vec<usize>,
    ) -> Option<Arc<Self>> {
        let req = &gathered.request;
        if gathered.candidates.is_empty() {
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
            dialogue_optional,
            scrape_coords: gathered.scrape_coords,
            title: req.title.clone(),
            alternate_titles: gathered.anime_titles.clone(),
            year: req.year,
            confirmed_movies,
        }))
    }

    fn matches_title(&self, path: &str) -> bool {
        std::iter::once(&self.title)
            .chain(&self.alternate_titles)
            .any(|title| {
                let wanted = crate::significant_title_tokens(title);
                !wanted.is_empty()
                    && crate::movie_candidate_matches_tokens(&wanted, None, path, None)
            })
    }

    /// Read a saved edition's tier even when the requested unit is a gap.
    /// The synthetic episode key is usable only for a unique measured length.
    pub(crate) async fn file_quality(
        &self,
        state: &BrainState,
        hash: &str,
        index: Option<u32>,
        path: &str,
        bytes: u64,
        alternate: Option<i64>,
    ) -> Option<(Quality, bool)> {
        let keys: Vec<_> = [index.map(i64::from), alternate]
            .into_iter()
            .flatten()
            .map(|idx| (hash.to_owned(), idx))
            .collect();
        let facts = state.db.release_facts(&keys).await.ok()?;
        let fact = keys
            .iter()
            .filter_map(|key| facts.get(key))
            // A torrent index identifies the file without a reported
            // length. Synthetic episode and whole-torrent keys never do.
            .filter(|f| match f.size_bytes {
                Some(n) => u64::try_from(n).ok() == Some(bytes),
                None => f.file_idx >= 0,
            })
            .max_by_key(|f| (f.height.unwrap_or(0) > 0, f.probed_at));
        let signals = velvet_ranker::CandidateSignals {
            truth: fact.map(|f| preflight::truth_from_facts(f, &self.langs, self.kind, true)),
            ..Default::default()
        };
        let scored = velvet_ranker::score_release_v2(
            "",
            Some(path),
            bytes,
            0,
            true,
            &self.caps,
            &self.room,
            &signals,
        );
        let quality = Quality::from(Why(scored.why));
        let measured = signals.truth.as_ref().is_some_and(measured_picture);
        (quality.height != 0).then_some((quality, measured))
    }

    pub(crate) async fn valid_for_exact(
        &self,
        state: &BrainState,
        request: &StreamResolveRequest,
        required: (bool, bool),
    ) -> bool {
        // A generic profile used for ordinary ranking cannot certify a TV.
        // Browser caps are part of the resolve key and must have been the
        // actual input to the ranker (a supplied device ID takes precedence).
        self.title == request.title
            && request.year.is_none_or(|y| self.year == Some(y))
            && self.required == required
            && (request.screen.is_some() != self.device.is_some())
            && self.current(state).await
    }

    async fn current(&self, state: &BrainState) -> bool {
        if self.viewer != velvet_db::viewer::current() {
            return false;
        }
        // A plan or veto made for full subtitles can't answer for a viewer
        // who has since turned them off, nor the other way around.
        if !crate::household::load_playback_prefs(state)
            .await
            .is_ok_and(|p| preflight::wants_dialogue_subtitles(&p) != self.dialogue_optional)
        {
            return false;
        }
        if let Some(id) = &self.device {
            let Ok(Some(profile)) = state.db.get_device(id).await else {
                return false;
            };
            let Ok(device) = state.effective_device_profile(profile).await else {
                return false;
            };
            if !device.device_class.is_tv()
                || self.model != device.model
                || self.caps != DeviceCaps::from(&device)
            {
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
    sources: Vec<Pack>,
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

    fn inspected(
        &self,
        target: &Target,
        c: &StreamCandidate,
        index: usize,
    ) -> Option<InspectedFile> {
        if self.mapping.status != InventoryStatus::Inspected || !self.accepts(target, c) {
            return None;
        }
        let file = self.mapping.requested(target)?;
        Some(InspectedFile {
            index,
            path: file.file_path.clone(),
            bytes: file.byte_length,
            consistent: self.report.consistent
                && radar::Hint::inspected(target.episode, &self.pack, file, c),
        })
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
        generation: state.plugins.provider_generation(),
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
    sources: Vec<Pack>,
}

struct Row {
    source: SeasonSource,
    veto: u32,
    // None when there is no safe comparison. Release group is only a
    // preference between equivalent runs, never a file binding.
    preference: Option<(u16, u16, bool)>,
    offer: Option<play::Offer>,
    file: Option<InspectedFile>,
}

/// File identity and whole-run evidence in the *published* candidate order.
/// Neither the picker counts nor the existence of a learning offer proves it.
pub(crate) struct InspectedFile {
    pub index: usize,
    pub path: String,
    pub bytes: u64,
    pub consistent: bool,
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
    fn publish(
        mut self,
        seasons: &Seasons,
        response: &mut StreamResolveResponse,
    ) -> Vec<InspectedFile> {
        let mut inspected = Vec::new();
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
            if best != first
                && Quality::from(Why(response.candidates[first].why))
                    == Quality::from(Why(response.candidates[best].why))
            {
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
            if let Some(mut file) = row.file {
                file.index = row.source.index;
                inspected.push(file);
            }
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
            sources: self.sources,
        });
        recent.truncate(8);
        response.season_plan = Some(self.plan);
        inspected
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
        state: &Arc<BrainState>,
        request: &StreamResolveRequest,
        context: Arc<Context>,
        query: ResolveKey,
        detailed: bool,
        response: &mut StreamResolveResponse,
    ) -> Vec<InspectedFile> {
        if request.screen.is_some() || request.kind == MediaKind::Movie {
            return Vec::new();
        }
        let wait = if detailed {
            PICKER_WAIT
        } else {
            INTERACTIVE_WAIT
        };
        let result = timeout(
            wait + Duration::from_millis(45),
            self.decide(state, request, context, query, wait, &response.candidates),
        )
        .await;
        // On contention the original ranked response is left intact.
        if let Ok(Some(plan)) = result
            && plan.generation == state.plugins.provider_generation()
        {
            return plan.publish(self, response);
        }
        Vec::new()
    }

    async fn decide(
        &self,
        state: &Arc<BrainState>,
        request: &StreamResolveRequest,
        ctx: Arc<Context>,
        query: ResolveKey,
        wait: Duration,
        candidates: &[StreamCandidate],
    ) -> Option<Decision> {
        let generation = state.plugins.provider_generation();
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
            .filter_map(|p| self.cache.request(state, p, inventory::Caller::Interactive))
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
                    mapping = Mapping::from_saved(&target, &saved, epoch.learned);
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
            query,
            ctx: ctx.clone(),
            epoch,
            rows: Vec::new(),
            generation,
            sources: evaluated.iter().map(|e| e.pack.clone()).collect(),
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
                    file: None,
                });
                continue;
            };
            let c = &candidates[index];
            let mut source = e.report.row.clone();
            source.index = index;
            let eligible = e.accepts(&target, c);
            let file = e.inspected(&target, c, index);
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
                file,
            });
        }
        ctx.current(state).await.then_some(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn season_reports_follow_viewer_policy_revisions_and_invalidation() {
        use radar::tests::{brain, request, torrent};
        use velvet_db::viewer;
        let (_dir, state) = brain().await;
        let req = request(2);
        let mut profile = velvet_proto::profiles::Profile::everyone();
        profile.id = "profile:junior".into();
        profile.policy_rev = 7;
        viewer::scope(profile.id.clone(), async {
            state
                .content_profiles
                .write()
                .unwrap()
                .insert(profile.id.clone(), profile.clone());
            let (mut response, ctx) = crate::radar::play::tests::rank(
                &state,
                &req,
                vec![torrent(2, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")],
            )
            .await;
            let mut key = ResolveKey::from_request(&req, Some(40));
            key.policy_rev = profile.policy_rev;
            Decision {
                query: key.season_query(),
                ctx: ctx.unwrap(),
                plan: Target::load(&state, &req).await.unwrap().summary(),
                epoch: ChoiceEpoch::default(),
                generation: state.plugins.provider_generation(),
                rows: vec![],
                sources: vec![],
            }
            .publish(&state.seasons, &mut response);
            assert!(state.cached_season_plan(&req).await.is_some());
            state.seasons.forget_exact("profile:other");
            assert_eq!(state.recent_season_plans().await.len(), 1);
            profile.policy_rev += 1;
            state
                .content_profiles
                .write()
                .unwrap()
                .insert(profile.id.clone(), profile.clone());
            assert!(state.cached_season_plan(&req).await.is_none());
            assert!(state.recent_season_plans().await.is_empty());
            state.seasons.forget_exact(&profile.id);
            assert!(state.seasons.recent.lock().unwrap().is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn exact_run_requires_consistent_measurements_and_an_accepted_file_selector() {
        use radar::tests::{brain, disk, request, torrent};
        use velvet_plugins::{CacheAnswer, InventoryFile, TorrentInventory};
        let (_dir, state) = brain().await;
        let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let req = request(2);
        let mut target = Target::load(&state, &req).await.unwrap();
        target.aired.extend([1, 2]);
        target.uncertain = false;
        let candidate = torrent(2, hash);
        let (_, ctx) = crate::radar::play::tests::rank(&state, &req, vec![candidate.clone()]).await;
        let ctx = ctx.unwrap();
        let inventory = TorrentInventory {
            cache: CacheAnswer::Ready,
            complete: true,
            files: (1..=2)
                .map(|n| {
                    let c = torrent(n, hash);
                    InventoryFile {
                        file_idx: c.file_idx,
                        file_path: c.filename.unwrap(),
                        byte_length: c.size_bytes,
                        provider_file_id: None,
                    }
                })
                .collect(),
        };
        let pack = Pack {
            hash: hash.into(),
            provider: "torbox".into(),
            generation: state.plugins.provider_generation(),
        };
        for unit in [1, 2] {
            let mut facts = disk(unit).facts.unwrap();
            facts.info_hash = hash.into();
            facts.file_idx = unit.into();
            state.db.upsert_release_facts(&facts).await.unwrap();
        }
        let mapping = Mapping::from_inspect(&target, &inventory);
        let report = evidence::assess(&state, &target, &ctx, &pack, &mapping, false)
            .await
            .unwrap();
        let mut e = Evaluation {
            pack,
            mapping,
            report,
            hit: None,
        };
        assert!(e.inspected(&target, &candidate, 0).unwrap().consistent);
        let mut rejected = candidate.clone();
        rejected.file_idx = Some(1);
        assert!(e.inspected(&target, &rejected, 0).is_none());
        let mut pack_only = candidate.clone();
        pack_only.file_idx = None;
        pack_only.filename = None;
        assert!(!e.inspected(&target, &pack_only, 0).unwrap().consistent);

        let mut changed = disk(1).facts.unwrap();
        changed.info_hash = hash.into();
        changed.file_idx = 1;
        changed.width = Some(1280);
        changed.height = Some(720);
        state.db.upsert_release_facts(&changed).await.unwrap();
        e.report = evidence::assess(&state, &target, &ctx, &e.pack, &e.mapping, false)
            .await
            .unwrap();
        assert_eq!(e.report.row.likely, 2);
        assert!(!e.inspected(&target, &candidate, 0).unwrap().consistent);
    }

    #[tokio::test]
    async fn season_evidence_and_its_reuse_follow_the_default_subtitles_setting() {
        use radar::tests::{brain, default_subtitles, disk, request, torrent};
        let (_dir, state) = brain().await;
        let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let pack = Pack {
            hash: hash.into(),
            provider: "torbox".into(),
            generation: state.plugins.provider_generation(),
        };
        let candidate = torrent(2, hash);
        let inventory = velvet_plugins::TorrentInventory {
            cache: velvet_plugins::CacheAnswer::Ready,
            complete: true,
            files: vec![velvet_plugins::InventoryFile {
                file_idx: candidate.file_idx,
                file_path: candidate.filename.clone().unwrap(),
                byte_length: candidate.size_bytes,
                provider_file_id: None,
            }],
        };
        for kind in [MediaKind::Series, MediaKind::Anime] {
            let mut req = request(2);
            req.kind = kind;
            if kind == MediaKind::Anime {
                req.media_id = "anime:4321".into();
                req.audio_mode = Some("sub".into());
            }
            req.original_language = Some("ja".into());
            req.preferred_subtitle_lang = Some("en".into());
            let mut target = Target::load(&state, &req).await.unwrap();
            target.aired.insert(2);
            let mapping = Mapping::from_inspect(&target, &inventory);
            let mut previous: Option<Arc<Context>> = None;
            for (mode, lang, fits) in [
                ("on", "jpn", false),
                ("off", "jpn", true),
                ("on", "jpn", false),
                ("forced_only", "jpn", true),
                ("forced_only", "ita", false),
            ] {
                let mut facts = disk(2).facts.unwrap();
                facts.info_hash = hash.into();
                facts.file_idx = 2;
                facts.audio_tracks_json = facts.audio_tracks_json.replace("eng", lang);
                state.db.upsert_release_facts(&facts).await.unwrap();
                default_subtitles(&state, mode).await;
                let (_, ctx) =
                    crate::radar::play::tests::rank(&state, &req, vec![candidate.clone()]).await;
                let ctx = ctx.unwrap();
                assert!(ctx.current(&state).await);
                if let Some(old) = &previous {
                    let same = old.dialogue_optional == ctx.dialogue_optional;
                    assert_eq!(old.current(&state).await, same, "{kind:?} {mode}");
                }
                let report = evidence::assess(&state, &target, &ctx, &pack, &mapping, false)
                    .await
                    .unwrap();
                assert_eq!(report.veto == 0, fits, "{kind:?} {mode} {lang}");
                assert_eq!(report.row.likely, u16::from(fits));
                assert_eq!(report.row.missing_tracks.is_empty(), fits);
                previous = Some(ctx);
            }
            default_subtitles(&state, "on").await;
        }
    }

    #[tokio::test]
    async fn a_cached_season_plan_is_not_reported_after_the_subtitle_setting_flips() {
        use radar::tests::{brain, default_subtitles, request, torrent};
        let (_dir, state) = brain().await;
        let req = request(2);
        let (mut response, ctx) = crate::radar::play::tests::rank(
            &state,
            &req,
            vec![torrent(2, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")],
        )
        .await;
        Decision {
            query: ResolveKey::from_request(&req, None).season_query(),
            ctx: ctx.unwrap(),
            plan: Target::load(&state, &req).await.unwrap().summary(),
            epoch: ChoiceEpoch::default(),
            generation: state.plugins.provider_generation(),
            rows: vec![],
            sources: vec![],
        }
        .publish(&state.seasons, &mut response);
        assert!(state.cached_season_plan(&req).await.is_some());
        default_subtitles(&state, "off").await;
        assert!(state.cached_season_plan(&req).await.is_none());
        assert!(state.recent_season_plans().await.is_empty());
    }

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
            file: None,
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
