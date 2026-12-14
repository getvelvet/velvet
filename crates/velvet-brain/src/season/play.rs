//! Resolve offers are short-lived, opaque and server-owned. They do not
//! grant authority to use another viewer's screen, pin or playback. Starting
//! any later play of the work supersedes an in-flight automatic choice.
use super::{ChoiceEpoch, Context, Mapping, Pack, Seasons, Target, evidence};
use crate::{BrainState, pins};
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;
use velvet_db::pins::PinBindMode;
use velvet_plugins::{FileSelector, ResolvedPlayback, SelectedFile, canonical_info_hash};
use velvet_proto::{
    StreamCandidate, StreamResolveRequest, StreamResolveResponse, WatchCut,
    pins::{NumberingScheme, PinFile, PinHit, PinSpec},
};

const MAX_OFFERS: usize = 256;
const MAX_PLAYING: usize = 64;
const TTL: Duration = Duration::from_secs(5 * 60);

#[derive(Debug)]
pub(super) struct Offer {
    ctx: Arc<Context>,
    target: Arc<Target>,
    epoch: ChoiceEpoch,
    pack: Pack,
    // A saved mapping can be bound by an exact provider resolve when
    // inspection isn't available. It cannot create a new learned choice.
    flight: Option<Uuid>,
    device: String,
    id: String,
    scraper: String,
    index: Option<u32>,
    name: Option<String>,
    group: Option<String>,
    hit: Option<PinHit>,
    inspected: Option<PinFile>,
}

impl Offer {
    pub(super) fn new(
        request: &StreamResolveRequest,
        ctx: Arc<Context>,
        target: Arc<Target>,
        epoch: ChoiceEpoch,
        evaluation: &super::Evaluation,
        c: &StreamCandidate,
        flight: Option<Uuid>,
    ) -> Self {
        let inspected = evaluation.mapping.requested(&target).cloned();
        Self {
            ctx,
            target,
            epoch,
            pack: evaluation.pack.clone(),
            flight,
            device: request.device_id.clone().unwrap_or_default(),
            id: c.id.clone(),
            scraper: c.provider.clone(),
            index: c.file_idx,
            name: c.filename.clone(),
            group: c.release_group.clone().filter(|s| {
                !s.trim().is_empty() && s.len() <= 80 && !s.chars().any(char::is_control)
            }),
            hit: evaluation.hit.clone(),
            inspected,
        }
    }

    // A verified active unit can supply the exact fields used by the
    // existing credits handoff, even if the scraper reported only a pack.
    // Do not expose this identity in the season report or diagnostics.
    pub(super) fn describe_hit(&mut self, candidate: &mut StreamCandidate) {
        if let Some(hit) = &self.hit {
            candidate.info_hash = Some(self.pack.hash.clone());
            candidate.filename = Some(hit.file.file_path.clone());
            candidate.size_bytes = hit.file.byte_length;
            candidate.file_idx = hit.file.torrent_index();
            self.name.clone_from(&candidate.filename);
            self.index = candidate.file_idx;
        }
    }

    // Phone and TV resolve independently. Their choice tokens must stay
    // distinct. A stable digest allows the TV to locate the same row after
    // a re-rank, including an exact saved file, or ask for a fresh choice.
    pub(super) fn pick_id(&self, c: &StreamCandidate) -> String {
        let identity = serde_json::json!([
            self.device,
            self.ctx.viewer,
            self.target.media,
            self.target.work,
            self.target.season,
            self.target.episode,
            self.epoch.generation,
            self.epoch.active,
            self.pack.generation,
            self.pack.provider,
            self.pack.hash,
            self.scraper,
            self.id,
            self.index,
            self.name,
            c.size_bytes,
            self.hit.as_ref().map(|h| h.selection()),
        ]);
        format!(
            "season:{}",
            crate::sha256_hex(identity.to_string().as_bytes())
        )
    }

    fn matches(&self, req: &Selection<'_>, c: &StreamCandidate) -> bool {
        self.ctx.viewer == velvet_db::viewer::current()
            && req.media == Some(self.target.media.as_str())
            && req.device == Some(self.device.as_str())
            && req.season == Some(self.target.season.unwrap_or(1))
            && req.episode == Some(self.target.episode)
            && req.unit.is_none_or(|u| u == u32::from(self.target.episode))
            && req.stream.is_none_or(|s| s == self.id)
            && self.id == c.id
            && self.scraper == c.provider
            && !req.direct
            && c.direct_url.is_none()
            && c.debrid_provider.as_deref() == Some(&self.pack.provider)
            && req
                .providers
                .iter()
                .flatten()
                .all(|p| *p == self.pack.provider)
            && c.info_hash
                .as_deref()
                .and_then(canonical_info_hash)
                .as_ref()
                == Some(&self.pack.hash)
            && req
                .hash
                .is_none_or(|h| canonical_info_hash(h).as_ref() == Some(&self.pack.hash))
            && c.file_idx == self.index
            && c.filename == self.name
            && self
                .hit
                .as_ref()
                .is_none_or(|h| c.size_bytes == h.file.byte_length)
            && req.index.is_none_or(|i| Some(i) == self.index)
    }

    async fn current_target(&self, state: &BrainState) -> Option<Target> {
        if !self.current_flight(state)
            || self.pack.generation != state.plugins.provider_generation()
            || !self.ctx.aligned(state, &self.target, &self.pack.hash)
        {
            return None;
        }
        if !self.ctx.current(state).await {
            return None;
        }
        self.target.reload(state, self.ctx.kind).await
    }

    fn current_flight(&self, state: &BrainState) -> bool {
        match self.flight {
            Some(id) => state.seasons.cache.flight(&self.pack) == Some(id),
            None => self.hit.is_some(),
        }
    }
}

#[derive(Default)]
pub(crate) struct Selection<'a> {
    pub token: Option<&'a str>,
    pub manual: bool,
    pub media: Option<&'a str>,
    pub device: Option<&'a str>,
    pub stream: Option<&'a str>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub unit: Option<u32>,
    pub hash: Option<&'a str>,
    pub index: Option<u32>,
    pub providers: [Option<&'a str>; 2],
    pub direct: bool,
    pub candidate: Option<&'a StreamCandidate>,
}

// Learning is optional. A matching advisory ticket which has aged out,
// been evicted or outlived the process can only fall back to the ordinary
// play path. The digest detects mix-ups, never authorizes a pin or a write.
// Exact tokens have no such representation and always require a live offer.
fn learning_hint(
    nonce: &str,
    generation: u64,
    device: &str,
    media: &str,
    season: u16,
    episode: u16,
    candidate: &StreamCandidate,
) -> String {
    let scope = serde_json::json!([
        nonce,
        generation,
        device,
        media,
        season,
        episode,
        candidate.id,
        candidate.provider,
        candidate.debrid_provider,
        candidate.info_hash.as_deref().and_then(canonical_info_hash),
        candidate.file_idx,
        candidate.filename,
        candidate.size_bytes,
    ]);
    format!(
        "learn:{nonce}:{}",
        crate::sha256_hex(scope.to_string().as_bytes())
    )
}

impl Selection<'_> {
    // Movies and Watch Here have no season ticket. Bind their Exact
    // primary to the same fields the player echoes, never just a stream ID.
    fn exact_key(&self, c: &StreamCandidate) -> String {
        let scope = serde_json::json!([
            self.device,
            self.media,
            self.season.or(self.episode.map(|_| 1)),
            self.episode,
            self.token,
            c.id,
            c.provider,
            c.debrid_provider,
            c.info_hash.as_deref().and_then(canonical_info_hash),
            c.file_idx,
            c.filename,
            c.size_bytes,
        ]);
        crate::sha256_hex(scope.to_string().as_bytes())
    }

    fn stale_hint(&self, token: &str, generation: u64) -> Option<()> {
        let (nonce, _) = token.strip_prefix("learn:")?.split_once(':')?;
        let c = self.candidate?;
        let hash = canonical_info_hash(c.info_hash.as_deref()?)?;
        let provider = c.debrid_provider.as_deref()?;
        let episode = self.episode?;
        if nonce.len() != 32
            || Uuid::parse_str(nonce).is_err()
            || self.direct
            || c.direct_url.is_some()
            || self.stream.is_some_and(|id| id != c.id)
            || self.unit.is_some_and(|unit| unit != u32::from(episode))
            || self.index.is_some_and(|i| Some(i) != c.file_idx)
            || self
                .hash
                .is_some_and(|h| canonical_info_hash(h).as_ref() != Some(&hash))
            || self.providers.iter().flatten().any(|p| *p != provider)
        {
            return None;
        }
        (token
            == learning_hint(
                nonce,
                generation,
                self.device?,
                self.media?,
                self.season?,
                episode,
                c,
            ))
        .then_some(())
    }
}

#[derive(Default)]
pub(crate) struct Measurement {
    pub clean: bool,
    pub hash: Option<String>,
    pub index: Option<u32>,
    pub media: Option<String>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub device: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Intent {
    offer: Arc<Offer>,
    serial: Uuid,
    manual: bool,
}

impl Intent {
    pub(crate) fn hit(&self) -> Option<&PinHit> {
        self.offer.hit.as_ref()
    }

    pub(crate) fn work(&self) -> Option<i64> {
        self.offer.target.work
    }

    pub(crate) fn inspected(&self) -> Option<&PinFile> {
        self.offer.inspected.as_ref()
    }

    pub(crate) async fn bind(
        &self,
        state: &BrainState,
        playback: &ResolvedPlayback,
        playback_id: &str,
    ) -> Option<PinHit> {
        let hit = self.hit()?;
        let offer = &self.offer;
        if !matches_selection(
            &hit.file,
            playback.selected.as_ref()?,
            Some(&offer.pack.provider),
        ) || !state
            .seasons
            .plays
            .latest
            .lock()
            .await
            .iter()
            .any(|p| p.1 == self.serial)
            || offer.pack.generation != state.plugins.provider_generation()
            || !offer.current_flight(state)
            || (offer.epoch.learned
                && offer.target.season.is_none()
                && !super::learned_cour_hit_current(state, hit).await)
        {
            return None;
        }
        let bound = state
            .db
            .bind_print_pin(
                hit.pin.work_id,
                WatchCut::Default,
                hit.unit,
                hit.pin.revision,
                playback_id,
                PinBindMode::Selection(&hit.selection()),
            )
            .await
            .ok()?;
        state
            .db
            .finish_print_pin_play(hit.pin.work_id, playback_id)
            .await
            .ok()?;
        Some(bound)
    }
}

fn matches_selection(file: &PinFile, served: &SelectedFile, exact_provider: Option<&str>) -> bool {
    // A basename, provider id, guessed torrent position or hash alone is
    // insufficient. Additional established ids must agree too.
    served
        .file_path
        .as_deref()
        .and_then(pins::normalize_path)
        .as_ref()
        == Some(&file.file_path)
        && served.byte_length == file.byte_length
        // Only a verified, path-based exact resolve can confirm an old
        // indexed pin on a component that has no stable torrent ordering.
        // New learning and any two reported indices must agree.
        && file.torrent_index().is_none_or(|i| {
            served.file_idx == Some(i)
                || (served.file_idx.is_none()
                    && matches!(exact_provider, Some("torbox" | "premiumize" | "realdebrid")))
        })
        && file.provider_file_id.as_deref().is_none_or(|id| {
            served.provider_file_id.as_deref().is_some_and(|got| {
                super::mapping::same_id(exact_provider, &file.file_path, id, got)
            })
        })
}

struct Proof {
    id: String,
    intent: Intent,
    served: SelectedFile,
    until: Instant,
}

/// A verified automatic selection without a pin. Kept out of the ranked
/// response cache, just like a season offer. It cannot bind or learn a pin.
pub(crate) struct ExactOffer {
    viewer: String,
    media: String,
    key: String,
    pack: Pack,
    until: Instant,
    pub work: Option<i64>,
    pub selector: FileSelector,
}

impl ExactOffer {
    pub(crate) fn provider(&self) -> &str {
        &self.pack.provider
    }

    pub(crate) fn current(&self, state: &BrainState) -> bool {
        self.pack.generation == state.plugins.provider_generation()
            && self.until > Instant::now()
            && state
                .seasons
                .plays
                .exact
                .lock()
                .unwrap()
                .iter()
                .any(|entry| {
                    entry.viewer == self.viewer
                        && entry.key == self.key
                        && entry.pack == self.pack
                        && entry.work == self.work
                        && entry.selector == self.selector
                })
    }
}

/// Only the suppliers in this ranking can become an Exact offer. A
/// withdrawal while we await file, policy or pin checks removes that
/// supplier, including when there is no published offer to revoke yet.
pub(crate) struct ExactCheck {
    viewer: String,
    media: String,
    work: Option<i64>,
    packs: Mutex<HashSet<Pack>>,
}

#[derive(Default)]
pub(super) struct Plays {
    checking: Mutex<Vec<Weak<ExactCheck>>>,
    offers: Mutex<VecDeque<(String, Instant, Arc<Offer>)>>,
    exact: Mutex<VecDeque<Arc<ExactOffer>>>,
    proofs: Mutex<VecDeque<Proof>>,
    // Hold this gate across only the final local compare-and-set, never a
    // provider call. An evicted marker fails closed just like a later play.
    latest: tokio::sync::Mutex<VecDeque<(String, Uuid)>>,
}

impl Plays {
    pub(super) fn offer(&self, offer: Offer, candidate: &StreamCandidate) -> String {
        let nonce = Uuid::new_v4().simple().to_string();
        let key = if offer.hit.is_some() {
            nonce
        } else {
            learning_hint(
                &nonce,
                offer.pack.generation,
                &offer.device,
                &offer.target.media,
                offer.target.season.unwrap_or(1),
                offer.target.episode,
                candidate,
            )
        };
        let mut offers = self.offers.lock().unwrap();
        offers.push_front((key.clone(), Instant::now() + TTL, Arc::new(offer)));
        offers.truncate(MAX_OFFERS);
        key
    }

    fn prune_checks(&self, keep: impl Fn(&ExactCheck, &Pack) -> bool) {
        self.checking.lock().unwrap().retain(|item| {
            let Some(check) = item.upgrade() else {
                return false;
            };
            let mut packs = check.packs.lock().unwrap();
            packs.retain(|pack| keep(&check, pack));
            !packs.is_empty()
        });
    }

    pub(super) fn invalidate(&self) {
        self.prune_checks(|_, _| false);
        self.offers.lock().unwrap().clear();
        self.exact.lock().unwrap().clear();
        self.proofs.lock().unwrap().clear();
    }

    async fn start(&self, key: String) -> Uuid {
        let serial = Uuid::new_v4();
        let mut current = self.latest.lock().await;
        current.retain(|p| p.0 != key);
        current.push_front((key, serial));
        current.truncate(MAX_PLAYING);
        serial
    }
}

impl Seasons {
    pub(crate) fn begin_exact(
        &self,
        request: &StreamResolveRequest,
        response: &StreamResolveResponse,
        generation: u64,
    ) -> Arc<ExactCheck> {
        let mut checking = self.plays.checking.lock().unwrap();
        checking.retain(|c| c.strong_count() > 0);
        let packs = response
            .candidates
            .iter()
            .filter_map(|c| {
                Some(Pack {
                    provider: c.debrid_provider.clone()?,
                    hash: canonical_info_hash(c.info_hash.as_deref()?)?,
                    generation,
                })
            })
            .collect();
        let check = Arc::new(ExactCheck {
            viewer: velvet_db::viewer::current(),
            media: request.media_id.clone(),
            work: request.work_id,
            packs: Mutex::new(packs),
        });
        checking.push(Arc::downgrade(&check));
        check
    }

    /// A reassigned cour can change the meaning of the same episode
    /// coordinates. A queued selection must be resolved against the new map.
    pub(crate) fn forget_numbering(&self, changes: Option<&velvet_db::radar::InventoryChanges>) {
        self.recent.lock().unwrap().retain(|report| {
            changes.is_some_and(|c| !report.query.affected_by(c, report.plan.work_id))
        });
        let unaffected = |media: &str, work| changes.is_some_and(|c| !c.contains(media, work));
        self.plays.prune_checks(|c, _| unaffected(&c.media, c.work));
        self.plays
            .exact
            .lock()
            .unwrap()
            .retain(|o| unaffected(&o.media, o.work));
        self.plays
            .offers
            .lock()
            .unwrap()
            .retain(|(_, _, o)| unaffected(&o.target.media, o.target.work));
    }

    pub(crate) fn forget_exact(&self, viewer: &str) {
        self.recent
            .lock()
            .unwrap()
            .retain(|report| report.ctx.viewer != viewer);
        self.plays.prune_checks(|check, _| check.viewer != viewer);
        self.plays
            .exact
            .lock()
            .unwrap()
            .retain(|e| e.viewer != viewer);
    }

    pub(crate) fn remember_exact(
        &self,
        request: &StreamResolveRequest,
        response: &StreamResolveResponse,
        inspected: &[super::InspectedFile],
        radar: Option<&super::radar::Hint>,
        generation: u64,
        check: &ExactCheck,
    ) {
        let Some(c) = &response.auto_play else { return };
        let (Some(provider), Some(hash)) = (
            c.debrid_provider.as_ref(),
            c.info_hash.as_deref().and_then(canonical_info_hash),
        ) else {
            return;
        };
        let mut rows = response.candidates.iter().enumerate().filter(|(_, row)| {
            row.id == c.id
                && row.provider == c.provider
                && row.debrid_provider == c.debrid_provider
                && row.info_hash == c.info_hash
                && row.file_idx == c.file_idx
                && row.filename == c.filename
                && row.size_bytes == c.size_bytes
        });
        let Some((index, _)) = rows.next() else {
            return;
        };
        let plan = response.season_plan.as_ref();
        let source = plan.and_then(|p| p.sources.iter().find(|s| s.index == index));
        if rows.next().is_some() || source.is_some_and(|s| s.remembered) || c.direct_url.is_some() {
            // A remembered file must always take the revision-bound pin path.
            return;
        }
        let file = inspected.iter().find(|file| file.index == index);
        let (file_idx, path, bytes) = if let Some(hint) = radar {
            let Some((idx, path, bytes)) = hint.torrent_file() else {
                return;
            };
            if file.is_some_and(|f| f.path != path || f.bytes != bytes) {
                return;
            }
            (idx, Some(path.to_owned()), bytes)
        } else {
            let path = file.map(|f| f.path.clone()).or_else(|| {
                // An indexed scraper may know only a basename. Verify it
                // against the selected file without pretending it is a path.
                c.filename
                    .as_deref()
                    .and_then(pins::normalize_path)
                    .filter(|p| c.file_idx.is_none() || p.contains('/'))
            });
            (c.file_idx, path, file.map_or(c.size_bytes, |f| f.bytes))
        };
        if bytes == 0 || (file_idx.is_none() && path.is_none()) {
            return;
        }
        let key = Selection {
            device: request.device_id.as_deref(),
            media: Some(&request.media_id),
            season: request.season,
            episode: request
                .episode
                .or_else(|| u16::try_from(request.unit?).ok()),
            token: source.and_then(|s| s.choice.as_deref()),
            ..Default::default()
        }
        .exact_key(c);
        let viewer = velvet_db::viewer::current();
        let pack = Pack {
            provider: provider.clone(),
            hash,
            generation,
        };
        // Withdrawal prunes pending checks before taking the offer lock.
        // Either it rejects this insertion, or it removes the inserted row.
        let mut offers = self.plays.exact.lock().unwrap();
        if check.viewer != viewer
            || check.media != request.media_id
            || check.work != request.work_id
            || !check.packs.lock().unwrap().contains(&pack)
        {
            return;
        }
        offers.retain(|e| e.viewer != viewer || e.key != key);
        offers.push_front(Arc::new(ExactOffer {
            viewer,
            media: request.media_id.clone(),
            key,
            pack,
            until: Instant::now() + TTL,
            work: plan.and_then(|p| p.work_id).or(request.work_id),
            selector: FileSelector::Exact {
                file_idx,
                provider_file_id: None,
                file_path: path,
                byte_length: Some(bytes),
            },
        }));
        offers.truncate(MAX_OFFERS);
    }

    pub(crate) fn exact_offer(
        &self,
        selection: &Selection<'_>,
        generation: u64,
    ) -> Option<Arc<ExactOffer>> {
        let c = selection.candidate?;
        let key = selection.exact_key(c);
        let viewer = velvet_db::viewer::current();
        self.plays
            .exact
            .lock()
            .unwrap()
            .iter()
            .find(|e| {
                e.viewer == viewer
                    && e.key == key
                    && e.pack.generation == generation
                    && e.until > Instant::now()
                    && selection.stream.is_none_or(|id| id == c.id)
                    && selection
                        .hash
                        .is_none_or(|h| canonical_info_hash(h).as_ref() == Some(&e.pack.hash))
                    && selection.index.is_none_or(|i| Some(i) == c.file_idx)
                    && selection
                        .providers
                        .iter()
                        .flatten()
                        .all(|p| *p == e.pack.provider)
                    && !selection.direct
                    && c.direct_url.is_none()
            })
            .cloned()
    }

    pub(crate) fn lost(&self, generation: u64, lost: &HashSet<(&str, &str)>) {
        let affected = |pack: &Pack| {
            pack.generation == generation
                && lost.contains(&(pack.provider.as_str(), pack.hash.as_str()))
        };
        self.plays.prune_checks(|_, pack| !affected(pack));
        self.cache.forget(generation, lost);
        self.plays
            .offers
            .lock()
            .unwrap()
            .retain(|(_, _, o)| !affected(&o.pack));
        self.plays
            .exact
            .lock()
            .unwrap()
            .retain(|o| !affected(&o.pack));
        self.recent
            .lock()
            .unwrap()
            .retain(|r| !r.sources.iter().any(affected));
    }

    /// Called once, before a resolver can finish out of order. Even legacy,
    /// local and opaque plays supersede an older attempt without contributing
    /// torrent evidence themselves.
    pub(crate) async fn begin(
        &self,
        state: &BrainState,
        req: Selection<'_>,
    ) -> Result<Option<Intent>, ()> {
        let offer = if let Some(token) = req.token {
            let offers = self.plays.offers.lock().unwrap();
            let generation = state.plugins.provider_generation();
            if let Some((_, _, offer)) = offers
                .iter()
                .find(|(k, until, _)| k == token && *until > Instant::now())
            {
                if !offer.matches(&req, req.candidate.ok_or(())?)
                    || offer.pack.generation != generation
                {
                    return Err(());
                }
                Some(offer.clone())
            } else {
                req.stale_hint(token, generation).ok_or(())?;
                None
            }
        } else {
            None
        };
        let Some(media) = req
            .media
            .filter(|s| s.len() <= 80 && !s.starts_with("movie:"))
        else {
            return Ok(None);
        };
        if req.episode.is_none() && req.unit.is_none() {
            return Ok(None);
        }
        let key = if let Some(id) = crate::parse_anilist_id(media) {
            let work = if let Some(offer) = &offer {
                offer.target.work
            } else if let Ok(Some(velvet_db::Resolution::Resolved(r))) = state
                .db
                .scrape_resolve_work("anilist", "anime", &id.to_string(), None)
                .await
            {
                Some(r.work_id)
            } else {
                None
            };
            work.map_or_else(|| media.to_string(), |w| format!("work:{w}"))
        } else if let Some(id) = crate::parse_tmdb_id(media) {
            format!("tv:{id}")
        } else {
            media.to_string()
        };
        let viewer = velvet_db::viewer::current();
        let serial = self
            .plays
            .start(format!("{}:{viewer}:{key}", viewer.len()))
            .await;
        let Some(offer) = offer else {
            return Ok(None);
        };
        if let Some(hit) = &offer.hit {
            let target = offer.current_target(state).await.ok_or(())?;
            let mut map = self
                .cache
                .current(&offer.pack)
                .map_or_else(Mapping::default, |inv| Mapping::from_inspect(&target, &inv));
            if map.status == velvet_proto::season::InventoryStatus::Unknown
                && offer.flight.is_none()
            {
                let saved = state
                    .db
                    .print_pin(hit.pin.work_id, WatchCut::Default)
                    .await
                    .map_err(|_| ())?;
                if saved.pin.revision != hit.pin.revision
                    || saved.files.len() > super::inventory::MAX_FILES
                {
                    return Err(());
                }
                map = Mapping::from_saved(&target, &saved, offer.epoch.learned);
            }
            if !map.confirms(&target, &hit.file, &offer.pack.provider)
                || state
                    .db
                    .lookup_print_pin(hit.pin.work_id, WatchCut::Default, hit.unit)
                    .await
                    .map_err(|_| ())?
                    .selection()
                    != hit.selection()
                || evidence::assess(state, &target, &offer.ctx, &offer.pack, &map, true)
                    .await
                    .map_err(|_| ())?
                    .veto
                    != 0
            {
                return Err(());
            }
        } else if !offer.ctx.current(state).await {
            return Err(());
        }
        Ok(Some(Intent {
            offer,
            serial,
            manual: req.manual,
        }))
    }

    pub(crate) fn resolved(
        &self,
        intent: Intent,
        id: &str,
        provider: &str,
        playback: &ResolvedPlayback,
    ) {
        let offer = &intent.offer;
        if offer.hit.is_some()
            || offer.epoch.disabled
            || (offer.epoch.active.is_some() && !intent.manual)
            || offer.pack.provider != provider
            || offer.device.is_empty()
        {
            return;
        }
        let Some(served) = playback.selected.clone() else {
            return;
        };
        if served.file_path.is_none()
            || served.byte_length == 0
            || matches!((offer.index, served.file_idx), (Some(i), Some(j)) if i != j)
        {
            return;
        }
        let mut proofs = self.plays.proofs.lock().unwrap();
        proofs.push_front(Proof {
            id: id.to_string(),
            intent,
            served,
            until: Instant::now() + TTL,
        });
        proofs.truncate(MAX_PLAYING);
    }

    /// Only after the existing outcome handler has claimed this playback
    /// for the caller and durably accepted its outcome.
    pub(crate) async fn recorded(
        &self,
        state: &BrainState,
        id: &str,
        report: &velvet_db::OutcomeReport,
        m: Measurement,
    ) -> Option<()> {
        let proof = {
            let mut proofs = self.plays.proofs.lock().unwrap();
            let pos = proofs.iter().position(|p| p.id == id)?;
            proofs.remove(pos)?
        };
        let id = proof.intent.offer.ctx.viewer.clone();
        if id == velvet_proto::profiles::GUEST {
            return None;
        }
        velvet_db::viewer::scope(id, self.record_proof(state, report, m, proof)).await
    }

    async fn record_proof(
        &self,
        state: &BrainState,
        report: &velvet_db::OutcomeReport,
        m: Measurement,
        proof: Proof,
    ) -> Option<()> {
        let offer = &proof.intent.offer;
        let episode_key = crate::preflight::file_key(
            offer.ctx.kind,
            None,
            Some(offer.target.season.unwrap_or(1)),
            Some(offer.target.episode),
        );
        if !m.clean
            || report.kind != velvet_db::PlaybackOutcomeKind::Ok
            || proof.until <= Instant::now()
            || offer.ctx.model != report.device_model
            || canonical_info_hash(&report.info_hash)? != offer.pack.hash
            || (report.file_idx != episode_key
                && Some(report.file_idx) != offer.index.map(i64::from))
            || m.hash
                .is_some_and(|h| canonical_info_hash(&h).as_ref() != Some(&offer.pack.hash))
            || m.media.as_ref().is_some_and(|s| s != &offer.target.media)
            || m.device.as_ref().is_some_and(|d| d != &offer.device)
            || m.season
                .is_some_and(|s| s != offer.target.season.unwrap_or(1))
            || m.episode.is_some_and(|n| n != offer.target.episode)
            || m.index
                .is_some_and(|i| Some(i) != offer.index && Some(i) != proof.served.file_idx)
        {
            return None;
        }
        let target = offer.current_target(state).await?;
        let work = target.work?;
        let inv = self.cache.current(&offer.pack)?;
        let mapping = Mapping::from_inspect(&target, &inv);
        let selected = mapping.files.get(&target.episode)?;
        if !mapping.pack()
            || !super::mapping::candidate_agrees(
                offer.name.as_deref(),
                offer.index,
                selected,
                false,
            )
            || !matches_selection(selected, &proof.served, None)
        {
            return None;
        }
        let fit = evidence::assess(state, &target, &offer.ctx, &offer.pack, &mapping, false)
            .await
            .ok()?;
        if fit.veto != 0 {
            return None;
        }
        let spec = PinSpec {
            cut: WatchCut::Default,
            scope: Default::default(),
            info_hash: offer.pack.hash.clone(),
            provider_id: offer.pack.provider.clone(),
            release_group: offer.group.clone(),
            curation_tier: Default::default(),
            numbering_scheme: if target.season.is_some() {
                NumberingScheme::SeasonEp
            } else {
                NumberingScheme::CourRelative
            },
        };
        let current = self.plays.latest.lock().await;
        if !current.iter().any(|p| p.1 == proof.intent.serial)
            || offer.pack.generation != state.plugins.provider_generation()
            || !Arc::ptr_eq(&inv, &self.cache.current(&offer.pack)?)
        {
            return None;
        }
        state
            .db
            .learn_print_pin(
                work,
                offer.epoch,
                spec,
                mapping.files.into_values().collect(),
            )
            .await
            .ok()?;
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premiumize_raw_path_id_only_matches_the_same_exact_file() {
        let path = "Pack/E01.mkv";
        let file = PinFile {
            file_idx: 11,
            path_only: true,
            file_path: path.into(),
            byte_length: 1234,
            provider_file_id: Some(path.into()),
            span: None,
            confidence: 1.0,
            state: velvet_proto::pins::PinFileState::Verified,
        };
        let mut served = SelectedFile {
            file_idx: None,
            provider_file_id: Some(format!("/{path}")),
            file_path: Some(path.into()),
            filename: "E01.mkv".into(),
            byte_length: file.byte_length,
        };
        assert!(matches_selection(&file, &served, Some("premiumize")));
        let mut inspected = file.clone();
        inspected
            .provider_file_id
            .clone_from(&served.provider_file_id);
        assert!(super::super::mapping::same_file(
            &file,
            &inspected,
            "premiumize"
        ));
        assert!(!super::super::mapping::same_file(
            &file,
            &inspected,
            "realdebrid"
        ));
        inspected.provider_file_id = Some("/Other/E01.mkv".into());
        assert!(!super::super::mapping::same_file(
            &file,
            &inspected,
            "premiumize"
        ));
        assert!(!matches_selection(&file, &served, None));
        assert!(!matches_selection(&file, &served, Some("realdebrid")));
        served.byte_length += 1;
        assert!(!matches_selection(&file, &served, Some("premiumize")));
        served.byte_length = file.byte_length;
        served.provider_file_id = Some("/Other/E01.mkv".into());
        assert!(!matches_selection(&file, &served, Some("premiumize")));
    }
}
