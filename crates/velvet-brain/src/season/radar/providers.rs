//! The only network path in Radar. One approved scrape for the anchor,
//! one small typed cache batch per supplier, then at most three shared
//! inspections. No account refresh, cache writes, probes, or playback calls.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use chrono::Utc;
use futures::future::join_all;
use tokio::time::{Instant, timeout};
use velvet_db::pins::MAX_FILE_BYTES;
use velvet_plugins::{
    CacheAnswer, DebridFailure, PluginHost, ScrapeHints, ScrapeTarget, TorrentInventory,
    canonical_info_hash,
};
use velvet_proto::{
    MediaKind, StreamCandidate,
    pins::{PinFile, PinFileState},
    season::InventoryStatus,
};

use super::super::{
    CANDIDATES, PROVIDER_READS,
    mapping::{self, Mapping},
};
use super::{
    BrainState, Edition, File, Hint, Observation, Origin, Target,
    inventory::{self, Pack},
    pins,
};
use crate::{
    episode_map,
    preflight::{budget::Priority, oracle},
    scrape_target,
};

const CACHE_WAIT: Duration = Duration::from_secs(3);
const INSPECTION_WAIT: Duration = Duration::from_millis(2100);

async fn query(
    state: &BrainState,
    obs: &Observation,
    target: Option<&Target>,
) -> Result<ScrapeTarget> {
    let r = &obs.request;
    let mut ids = r.ids.clone();
    ids.tmdb = ids
        .tmdb
        .or_else(|| crate::parse_tmdb_id(&r.media))
        .or_else(|| target.and_then(|t| t.show));
    ids.imdb = ids.imdb.filter(|id| episode_map::is_valid_imdb_id(id));
    let anchor = target.and_then(|t| super::coordinates(t, t.episode));
    ensure!(
        target.is_none() || anchor.is_some(),
        "unmapped Radar episode"
    );
    let native =
        crate::parse_work_id(&r.media).is_some() || crate::parse_anilist_id(&r.media).is_some();
    let anime = scrape_target::anime_coordinates_native(
        &state.db,
        obs.work.filter(|_| native),
        crate::parse_anilist_id(&r.media),
        r.kind,
        ids.tmdb,
        r.season,
        r.episode,
        r.unit,
    )
    .await;
    // The ordinary crosswalk may hydrate missing data or fetch Cinemeta.
    // Only use the local ledger. When IMDb numbers the show differently,
    // request the TMDb and native routes alone, never the wrong IMDb unit.
    if let (Some((s, e)), Some(imdb)) = (anchor, &ids.imdb)
        && let Some(raw) = state.db.kv_get(&format!("cinemeta:series:{imdb}")).await?
        && let Ok(episodes) = serde_json::from_str::<Vec<episode_map::CinemetaEpisode>>(&raw)
    {
        let mut ctx = episode_map::TmdbEpisodeContext::default();
        if let Some(show) = ids.tmdb {
            ctx.air_date = crate::series::cached_episode_air_date(state, show, s, e).await;
        }
        if episode_map::map_episode(s, e, Some(&ctx), &episodes).remapped {
            ids.imdb = None;
        }
    }
    Ok(scrape_target::target(
        &ids,
        r.kind,
        &r.title,
        r.year,
        anchor.map(|c| c.0),
        anchor.map(|c| c.1),
        None,
        &anime,
    ))
}

/// The playback oracle also refreshes accounts and writes through to Turso.
/// Reuse its pure cache planning and the same prepaid pool, without either
/// side effect. A denied or timed-out check is never a negative answer.
async fn cache(
    state: &BrainState,
    provider: &str,
    hashes: &[String],
    generation: u64,
) -> Option<Vec<CacheAnswer>> {
    if provider == "realdebrid" {
        let _ = state
            .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::OnDemand)
            .await;
    }
    let budget = &state.preflight.budget;
    let permit = budget
        .acquire(
            &[provider],
            Priority::Background,
            oracle::check_cost(hashes.len()),
            Instant::now(),
        )
        .await
        .ok()?;
    if state.plugins.provider_generation() != generation
        || !state
            .plugins
            .debrid_capabilities(provider)
            .is_some_and(|c| c.typed)
    {
        permit.settle(0.);
        return None;
    }
    let scope = [provider.to_owned()];
    let rd_token_before = (provider == "realdebrid")
        .then(|| state.realdebrid_oauth_access_token())
        .flatten();
    let mut check = timeout(
        CACHE_WAIT,
        state.plugins.check_debrid_cache_with(Some(&scope), hashes),
    )
    .await
    .ok()?;
    let mut permit = Some(permit);
    if state.plugins.provider_generation() == generation
        && let [(id, meter)] = check.meters.as_slice()
        && let [(supplier, outcome)] = check.outcomes.as_slice()
        && id == provider
        && supplier == provider
        && crate::setup::is_realdebrid_auth_failure(provider, outcome.as_ref().err(), meter)
        && let Some(failed_token) = rd_token_before
    {
        if let Some(p) = permit.take() {
            p.settle(f64::from(meter.requests));
        }
        if let Some(new_token) = state
            .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::Forced(
                &failed_token,
            ))
            .await
            && new_token != failed_token
            && state.plugins.provider_generation() == generation
        {
            let retry_permit = budget
                .acquire(
                    &[provider],
                    Priority::Background,
                    oracle::check_cost(hashes.len()),
                    Instant::now(),
                )
                .await
                .ok()?;
            if state.plugins.provider_generation() != generation {
                retry_permit.settle(0.);
                return None;
            }
            permit = Some(retry_permit);
            check = timeout(
                CACHE_WAIT,
                state.plugins.check_debrid_cache_with(Some(&scope), hashes),
            )
            .await
            .ok()?;
        }
    }
    let [(id, meter)] = check.meters.as_slice() else {
        return None;
    };
    let [(supplier, outcome)] = check.outcomes.as_slice() else {
        return None;
    };
    if state.plugins.provider_generation() != generation {
        if let Some(p) = permit.take() {
            p.settle(f64::from(meter.requests));
        }
        return None;
    }
    let limited = match outcome {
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
    }
    if let Some(p) = permit.take() {
        p.settle(f64::from(meter.requests));
    }
    if id != provider
        || supplier != provider
        || meter.rate_limited
        || meter.monthly_limit
        || meter.mutation_blocked
        || meter.refused > 0
        || check.hashes != hashes
        || state.plugins.provider_generation() != generation
    {
        return None;
    }
    outcome
        .as_ref()
        .ok()
        .filter(|a| a.len() == hashes.len())
        .cloned()
}

fn candidate_episode_identified(
    kind: MediaKind,
    season: Option<u16>,
    episode: Option<u16>,
    c: &StreamCandidate,
) -> bool {
    if kind == MediaKind::Movie {
        return true;
    }
    let filename_markers = c
        .filename
        .as_deref()
        .map(crate::episode_markers)
        .unwrap_or_default();
    if !filename_markers.is_empty()
        && !season
            .zip(episode)
            .is_some_and(|anchor| filename_markers.contains(&anchor))
    {
        return false;
    }
    let label_markers = crate::episode_markers(c.raw_title.lines().next().unwrap_or_default());
    c.file_idx.is_some() || !label_markers.is_empty() || !filename_markers.is_empty()
}

pub(super) async fn available(
    state: &BrainState,
    obs: &mut Observation,
    suppliers: &[String],
    hashes: &[String],
    candidates: &HashMap<String, &StreamCandidate>,
) -> Result<Vec<Pack>> {
    let fresh = state
        .debrid_cache
        .fresh(obs.generation, hashes, Utc::now())
        .await?;
    // A fresh negative skips the live check below. It must still revoke
    // matching decisions, including those made on a different screen.
    obs.lost.extend(
        oracle::unavailable_sources(&fresh)
            .into_iter()
            .filter(|(provider, _)| suppliers.contains(provider)),
    );
    // A fresh hit on a supplier without file inspection cannot settle a
    // different supplier's answer about the file we can actually verify.
    let inspectable = suppliers
        .iter()
        .take_while(|id| {
            state
                .plugins
                .debrid_capabilities(id)
                .is_some_and(|c| c.inspect)
        })
        .count();
    let mut plan = oracle::plan(hashes, &suppliers[..inspectable], &fresh);
    let unverified = oracle::plan(hashes, &suppliers[inspectable..], &fresh);
    obs.unknown |= unverified
        .cached
        .keys()
        .any(|hash| !plan.cached.contains_key(hash));
    let checks = suppliers.iter().map(|provider| {
        let ask = oracle::asks_for(provider, &plan.ask, &fresh);
        let generation = obs.generation;
        async move {
            let answers = if ask.is_empty() {
                None
            } else {
                cache(state, provider, &ask, generation).await
            };
            (provider, ask, answers)
        }
    });
    let mut uncertain = HashSet::new();
    let mut answered_known = false;
    for (provider, ask, answers) in join_all(checks).await {
        for (i, hash) in ask.into_iter().enumerate() {
            match answers.as_ref().and_then(|a| a.get(i)) {
                Some(CacheAnswer::Ready) => {
                    answered_known = true;
                    plan.cached.entry(hash).or_insert_with(|| provider.clone());
                }
                Some(CacheAnswer::Unavailable) => {
                    answered_known = true;
                    obs.lost.insert((provider.clone(), hash));
                }
                Some(CacheAnswer::Pending) => obs.deferred = true,
                // Real-Debrid disabled `/instantAvailability`, so its `Unknown`
                // reply is a completed check (not an outage): record release
                // detection without looping hourly via `deferred`. For every
                // other provider (including v1 guests), `Unknown` stays deferred.
                Some(CacheAnswer::Unknown) => {
                    if provider.eq_ignore_ascii_case("realdebrid") {
                        obs.release_detected = true;
                        if let Some(c) = candidates.get(&hash) {
                            let episode_identified = candidate_episode_identified(
                                obs.request.kind,
                                obs.request.season,
                                obs.request.episode,
                                c,
                            );
                            if obs.release_detected_hits.len() < PROVIDER_READS {
                                obs.release_detected_hits.push(super::ReleaseHit {
                                    label: c.raw_title.clone(),
                                    filename: c.filename.clone(),
                                    episode_identified,
                                });
                            }
                        }
                    } else {
                        obs.deferred = true;
                    }
                    uncertain.insert(hash);
                }
                None => {
                    obs.deferred = true;
                    uncertain.insert(hash);
                }
            }
        }
    }
    if answered_known || !plan.cached.is_empty() || !unverified.cached.is_empty() {
        obs.can_verify_sources = true;
    }
    obs.unknown |= uncertain
        .iter()
        .any(|h| !plan.cached.contains_key(h) && !unverified.cached.contains_key(h));
    let mut packs = Vec::new();
    for hash in hashes {
        let provider = plan
            .cached
            .get(hash)
            .or_else(|| unverified.cached.get(hash));
        let Some(provider) = provider else {
            continue;
        };
        let caps = state.plugins.debrid_capabilities(provider);
        if caps.is_some_and(|c| c.typed && c.inspect) {
            if packs.len() >= PROVIDER_READS {
                obs.unknown = true;
                continue;
            }
            packs.push(Pack {
                provider: provider.clone(),
                hash: hash.clone(),
                generation: obs.generation,
            });
        } else if caps.is_some_and(|c| c.typed) {
            // Preserve definitive cache hits from typed providers without
            // read-only `inspect` (e.g. Premiumize) for actionable "Source
            // found" arrivals instead of discarding them.
            if obs.cache_only_hits.len() < PROVIDER_READS {
                let (label, filename, episode_identified) = candidates
                    .get(hash)
                    .map(|c| {
                        let ep_id = candidate_episode_identified(
                            obs.request.kind,
                            obs.request.season,
                            obs.request.episode,
                            c,
                        );
                        (c.raw_title.clone(), c.filename.clone(), ep_id)
                    })
                    .unwrap_or_else(|| (String::new(), None, true));
                obs.cache_only_hits.push(super::CacheOnlyHit {
                    provider: provider.clone(),
                    hash: hash.clone(),
                    label,
                    filename,
                    episode_identified,
                });
            }
            obs.unknown = true;
        } else {
            obs.unknown = true;
        }
    }
    Ok(packs)
}

fn source_hash(c: &StreamCandidate, target: &ScrapeTarget) -> Option<String> {
    if c.direct_url.is_some()
        || c.id.len() > 512
        || c.raw_title.len() > 2048
        || c.filename.as_ref().is_some_and(|f| f.len() > 1024)
        || PluginHost::is_playback_stream(&c.id)
        || c.parsed.is_cam
        || velvet_ranker::parse_release(&c.raw_title, c.filename.as_deref()).is_cam
        || crate::is_legacy_release(&c.raw_title, c.filename.as_deref())
    {
        return None;
    }
    let markers = crate::episode_markers(c.raw_title.lines().next().unwrap_or_default());
    if target.kind == MediaKind::Movie {
        // Scraper labels can contain separators such as "EN / FR". Only
        // the inspected inventory below supplies an actual path.
        if !markers.is_empty()
            || !title_matches(target, |wanted| {
                crate::movie_candidate_matches_tokens(
                    wanted,
                    target.year,
                    &c.raw_title,
                    c.filename.as_deref(),
                )
            })
        {
            return None;
        }
    } else if !markers.is_empty()
        && !target
            .season
            .zip(target.episode)
            .is_some_and(|anchor| markers.contains(&anchor))
    {
        return None;
    }
    canonical_info_hash(c.info_hash.as_deref()?)
}

fn title_matches(target: &ScrapeTarget, matches: impl Fn(&[String]) -> bool) -> bool {
    std::iter::once(&target.title)
        .chain(target.titles.iter())
        .any(|name| {
            let wanted = crate::significant_title_tokens(name);
            !wanted.is_empty() && matches(&wanted)
        })
}

/// Movies have no episode map. Require a single unambiguous, non-extra
/// feature. An explicit scraper index cannot disambiguate a collection.
fn movie(inv: &TorrentInventory) -> Option<PinFile> {
    let mut indices = HashSet::new();
    let mut paths = HashSet::new();
    let mut ids = HashSet::new();
    let mut feature = None;
    for f in &inv.files {
        let path = pins::normalize_path(&f.file_path)?;
        if !paths.insert(path.clone())
            || f.file_idx.is_some_and(|i| !indices.insert(i))
            || f.provider_file_id.as_ref().is_some_and(|id| {
                id.is_empty()
                    || id.len() > 256
                    || id.chars().any(char::is_control)
                    || !ids.insert(id)
            })
        {
            return None;
        }
        if pins::is_noise(&path) {
            continue;
        }
        if feature.is_some()
            || !(1..=MAX_FILE_BYTES).contains(&f.byte_length)
            || pins::episode_span(&path).is_some()
            || !crate::episode_markers(&path).is_empty()
        {
            return None;
        }
        feature = Some(PinFile {
            file_idx: f.file_idx.unwrap_or_default(),
            path_only: f.file_idx.is_none(),
            file_path: path,
            byte_length: f.byte_length,
            provider_file_id: None,
            span: None,
            confidence: 1.,
            state: PinFileState::Verified,
        });
    }
    feature
}

pub(super) fn add_inventory(
    obs: &mut Observation,
    target: Option<&Target>,
    query: &ScrapeTarget,
    pack: &Pack,
    c: &StreamCandidate,
    hints: Option<&ScrapeHints>,
    inv: &TorrentInventory,
) {
    match inv.cache {
        CacheAnswer::Unavailable => {
            obs.lost.insert((pack.provider.clone(), pack.hash.clone()));
            return;
        }
        CacheAnswer::Pending => {
            obs.deferred = true;
            return;
        }
        CacheAnswer::Unknown => {
            obs.deferred = true;
            obs.unknown = true;
            return;
        }
        CacheAnswer::Ready => {}
    }
    if !inv.complete || inv.files.is_empty() || inv.files.len() > inventory::MAX_FILES {
        obs.deferred = true;
        obs.unknown = true;
        return;
    }
    let mut mapping = match target {
        Some(t) => Mapping::from_inspect(t, inv),
        None => {
            let Some(file) = movie(inv) else { return };
            let mut m = Mapping::default();
            if inv
                .files
                .iter()
                .filter(|f| f.byte_length == file.byte_length)
                .count()
                > 1
            {
                m.repeated_lengths.insert(file.byte_length);
            }
            m.status = InventoryStatus::Inspected;
            m.files.insert(0, file);
            m
        }
    };
    if mapping.status != InventoryStatus::Inspected {
        obs.unknown = true;
        return;
    }
    let anchor = target.map_or(0, |t| t.episode);
    if let Some(file) = mapping.files.get(&anchor) {
        if !mapping::candidate_agrees(c.filename.as_deref(), c.file_idx, file, false)
            || (hints.is_some_and(|h| h.size_is_file_for(c.file_idx))
                && c.size_bytes != 0
                && c.size_bytes != file.byte_length)
        {
            return;
        }
    } else if c.file_idx.is_some() || c.filename.is_some() {
        return;
    }
    let hints = hints.cloned().map(Arc::new);
    for &unit in &obs.units {
        let Some(f) = mapping.files.remove(&unit) else {
            continue;
        };
        if !title_matches(query, |wanted| {
            if query.kind == MediaKind::Movie {
                super::movie_file_matches(wanted, query.year, &f.file_path)
            } else {
                crate::movie_candidate_matches_tokens(wanted, None, &f.file_path, None)
            }
        }) {
            continue;
        }
        let index = f.torrent_index();
        obs.files.push(File {
            edition: Edition::Pack(pack.provider.clone(), pack.hash.clone()),
            hint: Hint {
                unit,
                quality: None,
                unique_length: !mapping.repeated_lengths.contains(&f.byte_length),
                origin: Origin::Torrent {
                    provider: pack.provider.clone(),
                    index,
                },
                hash: pack.hash.clone(),
                path: f.file_path,
                bytes: f.byte_length,
            },
            // Never lend an anchor's technical labels to a different file.
            label: if unit == anchor {
                c.raw_title.clone()
            } else {
                String::new()
            },
            seeders: c.seeders,
            hints: hints.clone(),
            sidecars: Vec::new(),
        });
    }
}

impl Observation {
    pub(crate) async fn restrict_to(
        &mut self,
        state: &BrainState,
        p: &velvet_proto::profiles::Profile,
    ) -> Result<()> {
        let mut allowed = Vec::new();
        let media = crate::parental::playback_id(
            &self.request.media,
            self.request.season,
            crate::parental::episode_number(self.request.episode, self.request.unit),
        );
        let external = state.source_allowed(p, "", &media).await?;
        for file in self.files.drain(..) {
            let keep = match &file.hint.origin {
                Origin::Owned { id } => state.source_allowed(p, id, &media).await?,
                Origin::Torrent { .. } => external,
            };
            if keep {
                allowed.push(file);
            }
        }
        self.files = allowed;
        if !external {
            self.cache_only_hits.clear();
            self.release_detected = false;
            self.release_detected_hits.clear();
            // Restricted profiles with external streaming disabled only use
            // their permitted local/adapter libraries and must never receive
            // external "Out now · Check sources to play" reminders.
            self.can_verify_sources = true;
        }
        Ok(())
    }
}

pub(super) async fn gather(
    state: &Arc<BrainState>,
    obs: &mut Observation,
    target: Option<&Target>,
) -> Result<()> {
    if !state.plugins.builtin_scrapers_enabled()
        || state.plugins.builtin_scraper_count() == 0
        || crate::local::is_local_title(&obs.request.media)
        || crate::adapters::parse_adapter_media_id(&obs.request.media).is_some()
    {
        return Ok(());
    }
    let mut suppliers: Vec<_> = state
        .plugins
        .debrid_provider_ids()
        .into_iter()
        .filter(|id| {
            state
                .plugins
                .debrid_capabilities(id)
                .is_some_and(|c| c.typed)
        })
        .collect();
    suppliers.sort_by_key(|id| {
        !state
            .plugins
            .debrid_capabilities(id)
            .is_some_and(|c| c.inspect)
    });
    suppliers.truncate(PROVIDER_READS);
    if suppliers.is_empty() {
        return Ok(());
    }
    // Providers with a working read-only cache check (`inspect` or non-RD typed
    // like Premiumize) can verify absence when scrapers return nothing.
    if suppliers
        .iter()
        .any(|id| !id.eq_ignore_ascii_case("realdebrid"))
    {
        obs.can_verify_sources = true;
    }
    // Only the host knows which installed routes can use these identities.
    let q = query(state, obs, target).await?;
    let result = state.plugins.scrape_radar_target(&q).await;
    ensure!(
        state.plugins.provider_generation() == obs.generation,
        "source configuration changed"
    );
    obs.deferred |= result.incomplete;
    let mut candidates = HashMap::<String, &StreamCandidate>::new();
    let mut disputed = HashSet::new();
    let mut hashes = Vec::new();
    obs.unknown |= result.candidates.len() > CANDIDATES;
    for c in result.candidates.iter().take(CANDIDATES) {
        let Some(hash) = source_hash(c, &q) else {
            continue;
        };
        if c.provider.eq_ignore_ascii_case("nyaa")
            && !result
                .hints
                .get(&hash)
                .is_some_and(|h| h.curation.is_some())
        {
            // Title-only search is not a canonical work identity.
            obs.unknown = true;
            continue;
        }
        // Multiple scrapers can return the same hash. Prefer the explicit
        // file selection, but don't pick an arbitrary one if two disagree.
        match candidates.entry(hash) {
            std::collections::hash_map::Entry::Vacant(e) => {
                hashes.push(e.key().clone());
                e.insert(c);
            }
            std::collections::hash_map::Entry::Occupied(mut e) => {
                match (e.get().file_idx, c.file_idx) {
                    (Some(i), Some(j)) if i != j => {
                        disputed.insert(e.key().clone());
                    }
                    (None, Some(_)) => {
                        e.insert(c);
                    }
                    _ => {}
                }
            }
        }
    }
    hashes.retain(|hash| !disputed.contains(hash));
    if hashes.is_empty() {
        return Ok(());
    }
    let packs = available(state, obs, &suppliers, &hashes, &candidates).await?;
    let flights = packs
        .iter()
        .filter_map(|p| {
            state
                .seasons
                .cache
                .request(state, p, inventory::Caller::Discovery)
        })
        .map(|mut rx| async move {
            let _ = rx.wait_for(Option::is_some).await;
        });
    let _ = timeout(INSPECTION_WAIT, join_all(flights)).await;
    for pack in packs {
        let Some(inv) = state.seasons.cache.current(&pack) else {
            obs.deferred = true;
            obs.unknown = true;
            continue;
        };
        add_inventory(
            obs,
            target,
            &q,
            &pack,
            candidates[&pack.hash],
            result.hints.get(&pack.hash),
            &inv,
        );
    }
    Ok(())
}

#[test]
fn language_slashes_in_scraper_labels_are_not_file_separators() {
    let r = super::tests::request(0);
    let q = ScrapeTarget::new(&r.ids, r.kind, &r.title, r.year, r.season, r.episode);
    let hash = "b".repeat(40);
    let mut release = super::tests::torrent(0, &hash);
    release.filename = None;
    release.raw_title = "Story.2024.1080p.WEB-DL\nEN / FR".into();
    assert_eq!(source_hash(&release, &q), Some(hash));
    release.raw_title = "Different.2024.1080p.WEB-DL\nEN / FR".into();
    assert!(source_hash(&release, &q).is_none());
}

#[test]
fn indexed_season_pack_filename_for_another_episode_is_not_identified_for_target() {
    let hash = "c".repeat(40);
    let mut wrong = super::tests::torrent(1, &hash);
    wrong.raw_title = "Story.S01.Complete.1080p.WEB-DL".into();
    wrong.file_idx = Some(1);
    wrong.filename = Some("Story.S01E02.1080p.WEB-DL.mkv".into());
    assert!(!candidate_episode_identified(
        MediaKind::Series,
        Some(1),
        Some(1),
        &wrong
    ));
    wrong.filename = Some("Story.S01E01.1080p.WEB-DL.mkv".into());
    assert!(candidate_episode_identified(
        MediaKind::Series,
        Some(1),
        Some(1),
        &wrong
    ));
}
