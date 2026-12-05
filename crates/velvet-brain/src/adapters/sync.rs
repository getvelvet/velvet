//! Inventory synchronization, canonical Foundation 1 identity resolution,
//! artwork caching, optional monotonic watch-state import, and non-blocking
//! outbound scrobble dispatch for media-server adapters.

use std::collections::{HashMap, HashSet};
use std::sync::Weak;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use tokio::sync::mpsc;
use velvet_artwork::ArtworkVariant;
use velvet_db::adapters::{AdapterItem, AdapterItemUpdate, AdapterScope, AdapterVariant, AdapterVariantUpdate};
use velvet_db::{EpisodeHint, VelvetDb};
use velvet_proto::{
    AdapterKind, AdapterSyncReceipt, AdapterSyncState, AdaptivePalette, MediaKind, WatchProgress,
};

use super::proxy::{AdapterError, MAX_ART_RESPONSE_BYTES};
use super::{AdaptersService, RawAdapterItem, jellyfin, plex, webdav};
use crate::BrainState;

const SCROBBLE_QUEUE_CAP: usize = 256;
const HEARTBEAT_THROTTLE: Duration = Duration::from_secs(30);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(5 * 60);
const MAX_ART_FETCHES_PER_SYNC: usize = 200;

/// Event enqueued by `/api/v1/progress` or `/api/v1/watched` after Turso commits.
#[derive(Debug, Clone)]
pub enum ScrobbleEvent {
    Progress {
        media_id: String,
        kind: MediaKind,
        season: Option<u16>,
        episode: Option<u16>,
        position_secs: f64,
        duration_secs: Option<f64>,
        watched: bool,
        stopped: bool,
        /// When playback originated directly from an adapter variant, its `(adapter_id, item_uid)`.
        origin_adapter: Option<(String, String)>,
    },
    Watched {
        media_id: String,
        kind: MediaKind,
        season: Option<u16>,
        episode: Option<u16>,
        watched: bool,
    },
    /// Bulk mark-watched (e.g. entire season or show) queued as a single job so it
    /// never overflows the bounded scrobble channel.
    BatchWatched {
        items: Vec<(String, MediaKind, Option<u16>, Option<u16>)>,
        watched: bool,
    },
}

#[derive(Default)]
struct AdapterCircuit {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

/// Spawn the background outbound scrobble worker. Holds a `Weak<AdaptersService>` so
/// dropping `BrainState` terminates the task cleanly without leaking resources.
pub(crate) fn spawn_scrobble_worker(
    db: VelvetDb,
    adapters: Weak<AdaptersService>,
) -> mpsc::Sender<ScrobbleEvent> {
    let (tx, mut rx) = mpsc::channel::<ScrobbleEvent>(SCROBBLE_QUEUE_CAP);
    tokio::spawn(async move {
        let mut last_heartbeat: HashMap<(String, String), Instant> = HashMap::new();
        let mut circuits: HashMap<String, AdapterCircuit> = HashMap::new();
        while let Some(event) = rx.recv().await {
            let Some(adapters) = adapters.upgrade() else {
                break;
            };
            match event {
                ScrobbleEvent::BatchWatched { items, watched } => {
                    for (media_id, kind, season, episode) in items {
                        handle_scrobble_event(
                            &db,
                            &adapters,
                            &mut last_heartbeat,
                            &mut circuits,
                            ScrobbleEvent::Watched {
                                media_id,
                                kind,
                                season,
                                episode,
                                watched,
                            },
                        )
                        .await;
                    }
                }
                single => {
                    handle_scrobble_event(&db, &adapters, &mut last_heartbeat, &mut circuits, single)
                        .await;
                }
            }
        }
    });
    tx
}

async fn handle_scrobble_event(
    db: &VelvetDb,
    adapters: &AdaptersService,
    last_heartbeat: &mut HashMap<(String, String), Instant>,
    circuits: &mut HashMap<String, AdapterCircuit>,
    event: ScrobbleEvent,
) {
    let (media_id, kind, season, episode, origin_adapter) = match &event {
        ScrobbleEvent::Progress {
            media_id,
            kind,
            season,
            episode,
            origin_adapter,
            ..
        } => (media_id.as_str(), *kind, *season, *episode, origin_adapter.as_ref()),
        ScrobbleEvent::Watched {
            media_id,
            kind,
            season,
            episode,
            ..
        } => (media_id.as_str(), *kind, *season, *episode, None),
        ScrobbleEvent::BatchWatched { .. } => return,
    };

    let item_uid = origin_adapter
        .map(|(_, uid)| uid.as_str())
        .or_else(|| super::parse_adapter_media_id(media_id));
    let tmdb_id = crate::parse_tmdb_id(media_id).and_then(|id| i64::try_from(id).ok());
    let work_id = match crate::parse_work_id(media_id) {
        Some(id) => Some(id),
        None => db.resolve_legacy_media_id(media_id).await.ok().flatten(),
    };
    let imdb_id = media_id.starts_with("tt").then_some(media_id);

    let Ok(targets) = db
        .adapter_scrobble_targets(
            item_uid,
            work_id,
            tmdb_id,
            imdb_id,
            kind.as_str(),
            season.map(i64::from),
            episode.map(i64::from),
        )
        .await
    else {
        return;
    };

    let now = Instant::now();
    for target in targets {
        if let Some((origin_id, _)) = origin_adapter
            && origin_id != &target.adapter_id
        {
            // When playback originated from one specific adapter, only scrobble to that adapter.
            continue;
        }
        let Some((secret, _)) = adapters.active_runtime(&target.adapter_id) else {
            continue;
        };
        if !secret.sync_watch_state || secret.kind == AdapterKind::Webdav {
            continue;
        }
        // Verify persisted inventory scope matches the currently configured server/account
        // so a repointed adapter slug never mutates watch state on the wrong server.
        let expected_scope = super::compute_scope_key(&secret);
        if let Ok(Some(scope)) = db.adapter_scope(&target.adapter_id).await
            && !scope.scope_key.is_empty()
            && scope.scope_key != expected_scope
        {
            continue;
        }
        let circuit = circuits.entry(target.adapter_id.clone()).or_default();
        if circuit.open_until.is_some_and(|until| until > now) {
            continue;
        }

        let device_id = adapters.device_id_for(&target.adapter_id);
        let result = match &event {
            ScrobbleEvent::Progress {
                position_secs,
                duration_secs,
                watched,
                stopped,
                ..
            } => {
                let key = (target.adapter_id.clone(), target.upstream_id.clone());
                let is_terminal = *stopped || *watched;
                if !is_terminal
                    && last_heartbeat
                        .get(&key)
                        .is_some_and(|prev| now.duration_since(*prev) < HEARTBEAT_THROTTLE)
                {
                    continue;
                }
                last_heartbeat.insert(key, now);
                if last_heartbeat.len() > 2048 {
                    last_heartbeat.retain(|_, t| now.duration_since(*t) < HEARTBEAT_THROTTLE * 4);
                }
                match secret.kind {
                    AdapterKind::Jellyfin => {
                        let r = jellyfin::report_progress(
                            &adapters.http,
                            &secret,
                            &device_id,
                            &target.upstream_id,
                            *position_secs,
                            *stopped,
                        )
                        .await;
                        if r.is_ok() && *watched {
                            jellyfin::set_watched(
                                &adapters.http,
                                &secret,
                                &device_id,
                                &target.upstream_id,
                                true,
                            )
                            .await
                        } else {
                            r
                        }
                    }
                    AdapterKind::Plex => {
                        let r = plex::report_progress(
                            &adapters.http,
                            &secret,
                            &device_id,
                            &target.upstream_id,
                            *position_secs,
                            *duration_secs,
                            *stopped,
                        )
                        .await;
                        if r.is_ok() && *watched {
                            plex::set_watched(
                                &adapters.http,
                                &secret,
                                &device_id,
                                &target.upstream_id,
                                true,
                            )
                            .await
                        } else {
                            r
                        }
                    }
                    AdapterKind::Webdav => Ok(()),
                }
            }
            ScrobbleEvent::Watched { watched, .. } => match secret.kind {
                AdapterKind::Jellyfin => {
                    jellyfin::set_watched(
                        &adapters.http,
                        &secret,
                        &device_id,
                        &target.upstream_id,
                        *watched,
                    )
                    .await
                }
                AdapterKind::Plex => {
                    plex::set_watched(
                        &adapters.http,
                        &secret,
                        &device_id,
                        &target.upstream_id,
                        *watched,
                    )
                    .await
                }
                AdapterKind::Webdav => Ok(()),
            },
            ScrobbleEvent::BatchWatched { .. } => Ok(()),
        };

        match result {
            Ok(()) => {
                circuit.consecutive_failures = 0;
                circuit.open_until = None;
            }
            Err(err) => {
                circuit.consecutive_failures = circuit.consecutive_failures.saturating_add(1);
                if circuit.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
                    circuit.open_until = Some(now + CIRCUIT_BREAKER_COOLDOWN);
                }
                tracing::debug!(
                    adapter = %target.adapter_id,
                    error = %err,
                    "adapter outbound watch-state scrobble failed"
                );
            }
        }
    }
}

struct ReceiptGuard<'a> {
    adapters: &'a AdaptersService,
    adapter_id: String,
    started_at: String,
    finalized: bool,
}

impl<'a> ReceiptGuard<'a> {
    fn finish(mut self, receipt: AdapterSyncReceipt) -> AdapterSyncReceipt {
        self.finalized = true;
        self.adapters.set_sync_receipt(receipt.clone());
        receipt
    }
}

impl Drop for ReceiptGuard<'_> {
    fn drop(&mut self) {
        if !self.finalized {
            self.adapters.set_sync_receipt(AdapterSyncReceipt {
                id: self.adapter_id.clone(),
                state: AdapterSyncState::Error,
                scanned: 0,
                matched: 0,
                unmatched: 0,
                started_at: self.started_at.clone(),
                finished_at: Some(Utc::now().to_rfc3339()),
                error: Some("sync aborted before completion".into()),
            });
        }
    }
}

/// Run a single-flight full or incremental inventory sync for one adapter.
pub(crate) async fn sync_adapter(
    state: &BrainState,
    adapter_id: &str,
) -> Result<AdapterSyncReceipt, AdapterError> {
    // Acquire the per-adapter sync lock BEFORE snapshotting runtime credentials/generation.
    let lock = state.adapters.sync_lock(adapter_id);
    let _guard = lock.lock().await;
    let (secret, start_gen) = state
        .adapters
        .active_runtime(adapter_id)
        .ok_or(AdapterError::InvalidUrl("adapter is not configured or is disabled"))?;

    let started = Instant::now();
    let started_at = Utc::now().to_rfc3339();
    state.adapters.set_sync_receipt(AdapterSyncReceipt {
        id: adapter_id.to_owned(),
        state: AdapterSyncState::Syncing,
        scanned: 0,
        matched: 0,
        unmatched: 0,
        started_at: started_at.clone(),
        finished_at: None,
        error: None,
    });
    let receipt_guard = ReceiptGuard {
        adapters: &state.adapters,
        adapter_id: adapter_id.to_owned(),
        started_at: started_at.clone(),
        finalized: false,
    };

    let device_id = state.adapters.device_id_for(adapter_id);
    let existing_revs = state
        .db
        .adapter_variant_revisions(adapter_id)
        .await
        .unwrap_or_default();

    let crawled = match secret.kind {
        AdapterKind::Jellyfin => {
            jellyfin::sync_inventory(&state.adapters.http, &secret, &device_id).await
        }
        AdapterKind::Plex => plex::sync_inventory(&state.adapters.http, &secret, &device_id).await,
        AdapterKind::Webdav => {
            webdav::sync_inventory(&state.adapters.http, &secret, &existing_revs).await
        }
    };

    let (probe_res, raw_items, complete) = match crawled {
        Ok(res) => res,
        Err(err) => {
            let msg = err.clone().for_remote().to_string();
            let pub_lock = state.adapters.publish_lock(adapter_id);
            let _pub_guard = pub_lock.lock().await;
            if state.adapters.is_generation_live(adapter_id, start_gen) {
                let _ = state
                    .db
                    .record_adapter_sync_error(adapter_id, secret.kind.as_str(), &msg)
                    .await;
            }
            receipt_guard.finish(AdapterSyncReceipt {
                id: adapter_id.to_owned(),
                state: AdapterSyncState::Error,
                scanned: 0,
                matched: 0,
                unmatched: 0,
                started_at,
                finished_at: Some(Utc::now().to_rfc3339()),
                error: Some(msg),
            });
            return Err(err);
        }
    };

    // Preserve last good snapshot on incomplete full scans rather than reporting Ok
    // or overwriting counts/timestamps with partial results.
    if !complete {
        let msg = "adapter scan was incomplete; retained previous library snapshot".to_owned();
        let pub_lock = state.adapters.publish_lock(adapter_id);
        let _pub_guard = pub_lock.lock().await;
        if state.adapters.is_generation_live(adapter_id, start_gen) {
            let _ = state
                .db
                .record_adapter_sync_error(adapter_id, secret.kind.as_str(), &msg)
                .await;
        }
        receipt_guard.finish(AdapterSyncReceipt {
            id: adapter_id.to_owned(),
            state: AdapterSyncState::Error,
            scanned: raw_items.len() as u64,
            matched: 0,
            unmatched: 0,
            started_at,
            finished_at: Some(Utc::now().to_rfc3339()),
            error: Some(msg),
        });
        return Err(AdapterError::InvalidResponse);
    }

    if !state.adapters.is_generation_live(adapter_id, start_gen) {
        return Err(AdapterError::ServerMismatch);
    }

    let mut updates = Vec::with_capacity(raw_items.len());
    let mut seen_items = HashSet::with_capacity(raw_items.len());
    let mut seen_variants = HashSet::new();
    let mut watch_imports: Vec<(WatchProgress, bool)> = Vec::new();
    let mut matched_count = 0u64;
    let mut unmatched_count = 0u64;
    let mut art_attempts = 0usize;

    for raw in raw_items {
        let item_uid = state.adapters.mint_item_uid(adapter_id, &raw.upstream_id);
        let (work_id, tmdb_id, imdb_id, match_state) =
            resolve_canonical_identity(&state.db, &raw).await;
        if match_state != 0 {
            matched_count += 1;
        } else {
            unmatched_count += 1;
        }

        // Cache artwork through velvet-artwork for Jellyfin/Plex items (capped by attempts per sync).
        let mut poster_path = None;
        let mut backdrop_path = None;
        let mut landscape_path = None;
        let mut clearlogo_path = None;

        if secret.kind != AdapterKind::Webdav && art_attempts < MAX_ART_FETCHES_PER_SYNC {
            let tag = raw.art_tag.as_deref().unwrap_or("");
            if raw.has_poster && art_attempts < MAX_ART_FETCHES_PER_SYNC {
                art_attempts += 1;
                if let Some((path, _)) = fetch_and_cache_art(
                    state,
                    adapter_id,
                    &secret,
                    &device_id,
                    &item_uid,
                    &raw.upstream_id,
                    ArtworkVariant::Poster,
                    tag,
                )
                .await
                {
                    poster_path = Some(path);
                }
            }
            if raw.has_backdrop && art_attempts < MAX_ART_FETCHES_PER_SYNC {
                art_attempts += 1;
                if let Some((path, _)) = fetch_and_cache_art(
                    state,
                    adapter_id,
                    &secret,
                    &device_id,
                    &item_uid,
                    &raw.upstream_id,
                    ArtworkVariant::Backdrop,
                    tag,
                )
                .await
                {
                    backdrop_path = Some(path.clone());
                    landscape_path = Some(path);
                }
            }
            if raw.has_logo && art_attempts < MAX_ART_FETCHES_PER_SYNC {
                art_attempts += 1;
                if let Some((path, _)) = fetch_and_cache_art(
                    state,
                    adapter_id,
                    &secret,
                    &device_id,
                    &item_uid,
                    &raw.upstream_id,
                    ArtworkVariant::Clearlogo,
                    tag,
                )
                .await
                {
                    clearlogo_path = Some(path);
                }
            }
        }

        let mut variant_updates = Vec::with_capacity(raw.variants.len());
        for rv in raw.variants {
            let variant_uid = state
                .adapters
                .mint_variant_uid(adapter_id, &rv.locator_kind, &rv.locator_value);
            let facts_hash = super::variant_facts_hash(&variant_uid, &rv.revision);
            let facts = rv.facts.map(|mut f| {
                f.info_hash = facts_hash.clone();
                f
            });
            seen_variants.insert(variant_uid.clone());
            variant_updates.push(AdapterVariantUpdate {
                variant: AdapterVariant {
                    variant_uid,
                    item_uid: item_uid.clone(),
                    adapter_id: adapter_id.to_owned(),
                    locator_kind: rv.locator_kind,
                    locator_value: rv.locator_value,
                    filename: rv.filename,
                    container: rv.container,
                    size_bytes: rv.size_bytes.min(i64::MAX as u64) as i64,
                    duration_ms: rv.duration_ms,
                    bitrate_bps: rv.bitrate_bps,
                    revision: rv.revision,
                    facts_hash,
                    missing_since: None,
                },
                sidecars: rv.sidecars,
                facts,
            });
        }

        let db_item = AdapterItem {
            item_uid: item_uid.clone(),
            adapter_id: adapter_id.to_owned(),
            upstream_id: raw.upstream_id,
            parent_upstream_id: raw.parent_upstream_id,
            media_kind: raw.media_kind.as_str().to_owned(),
            title: raw.title.clone(),
            norm_title: velvet_db::adapters::normalize_title(&raw.title),
            year: raw.year,
            overview: raw.overview.clone(),
            genres: raw.genres.clone(),
            runtime_mins: raw.runtime_mins,
            tmdb_id,
            imdb_id: imdb_id.clone(),
            tvdb_id: raw.tvdb_id,
            work_id,
            match_state,
            poster_path: poster_path.clone(),
            backdrop_path: backdrop_path.clone(),
            landscape_path: landscape_path.clone(),
            clearlogo_path: clearlogo_path.clone(),
            poster_has_title: raw.poster_has_title,
            art_tag: raw.art_tag,
            date_added: raw.date_added,
            missing_since: None,
        };

        // Optional monotonic inbound watch-state import.
        if secret.import_watch_state
            && let Some(obs) = raw.watch
        {
            let media_id = canonical_media_id(&db_item);
            let (season, episode) = raw
                .units
                .first()
                .map(|u| (u16::try_from(u.season).ok(), u16::try_from(u.episode).ok()))
                .unwrap_or((None, None));
            let percent = if obs.watched {
                100.0
            } else if let Some(dur) = obs.duration_secs.filter(|&d| d > 0.0) {
                ((obs.position_secs / dur) * 100.0).clamp(0.0, 100.0) as f32
            } else {
                0.0
            };
            let dated = obs.updated_at.is_some();
            watch_imports.push((
                WatchProgress {
                    media_id,
                    kind: raw.media_kind,
                    title: db_item.title.clone(),
                    season,
                    episode,
                    position_secs: obs.position_secs,
                    duration_secs: obs.duration_secs,
                    percent,
                    watched: obs.watched,
                    last_played: obs.updated_at.unwrap_or_else(Utc::now),
                },
                dated,
            ));
        }

        seen_items.insert(item_uid);
        updates.push(AdapterItemUpdate {
            item: db_item,
            units: raw.units,
            variants: variant_updates,
        });
    }

    let finished_at = Utc::now().to_rfc3339();
    let scanned = updates.len() as u64;
    let scope_key = super::compute_scope_key(&secret);
    let scope = AdapterScope {
        adapter_id: adapter_id.to_owned(),
        kind: secret.kind.as_str().to_owned(),
        server_id: probe_res.server_id,
        server_name: probe_res.server_name,
        server_version: probe_res.server_version,
        status: "ok".into(),
        last_sync_at: Some(finished_at.clone()),
        sync_ms: Some(started.elapsed().as_millis() as i64),
        item_count: scanned as i64,
        matched_count: matched_count as i64,
        unmatched_count: unmatched_count as i64,
        libraries: probe_res.libraries,
        last_error: None,
        scope_key,
    };

    // Serialize final generation check + atomic DB publication + watch imports with
    // concurrent adapter removal/repointing so a stale sync can never resurrect rows.
    let pub_lock = state.adapters.publish_lock(adapter_id);
    let _pub_guard = pub_lock.lock().await;
    if !state.adapters.is_generation_live(adapter_id, start_gen) {
        return Err(AdapterError::ServerMismatch);
    }

    state
        .db
        .publish_adapter_sync(&scope, &updates, &seen_items, &seen_variants, true)
        .await
        .map_err(|_| AdapterError::InvalidResponse)?;

    for (progress, dated) in &watch_imports {
        let _ = state.db.import_adapter_watch_state(progress, *dated).await;
    }

    let receipt = receipt_guard.finish(AdapterSyncReceipt {
        id: adapter_id.to_owned(),
        state: AdapterSyncState::Ok,
        scanned,
        matched: matched_count,
        unmatched: unmatched_count,
        started_at,
        finished_at: Some(finished_at),
        error: None,
    });
    Ok(receipt)
}

async fn resolve_canonical_identity(
    db: &VelvetDb,
    raw: &RawAdapterItem,
) -> (Option<i64>, Option<i64>, Option<String>, i64) {
    let domain = match raw.media_kind {
        MediaKind::Movie => "movie",
        MediaKind::Series => "tv",
        MediaKind::Anime => "anime",
    };
    let entity = if raw.media_kind == MediaKind::Movie {
        "movie"
    } else {
        "tv"
    };
    let hint = raw.units.first().and_then(|u| {
        Some(EpisodeHint {
            season: Some(u16::try_from(u.season).ok()?),
            episode: Some(u32::try_from(u.episode).ok()?),
        })
    });

    let mut work = None;
    if let Some(tmdb) = raw.tmdb_id
        && let Ok(found) = db
            .resolve_work_id("tmdb", entity, &tmdb.to_string(), hint)
            .await
    {
        work = found;
    }
    if let Some(imdb) = raw.imdb_id.as_deref()
        && let Ok(imdb_work) = db.resolve_work_id("imdb", entity, imdb, hint).await
    {
        if work.is_some() && imdb_work.is_some() && work != imdb_work {
            // Conflicting external IDs: quarantine cross-catalog match rather than guessing!
            return (None, None, None, 0);
        }
        work = work.or(imdb_work);
    }
    if work.is_none()
        && let Some(tvdb) = raw.tvdb_id
        && let Ok(tvdb_work) = db
            .resolve_work_id("tvdb", entity, &tvdb.to_string(), hint)
            .await
    {
        work = tvdb_work;
    }
    if work.is_none()
        && raw.tmdb_id.is_none()
        && raw.imdb_id.is_none()
        && let Ok(matches) = db.local_title_works(&raw.title, domain, raw.year).await
        && matches.len() == 1
    {
        work = Some(matches[0]);
    }

    let mut tmdb = raw.tmdb_id;
    let mut imdb = raw.imdb_id.clone();
    if let Some(wid) = work
        && let Ok(aliases) = db.get_aliases_for_work(wid).await
    {
        let unambiguous = |ns: &str| {
            let mut ids = aliases
                .iter()
                .filter(|a| {
                    a.namespace == ns
                        && a.entity_kind == entity
                        && a.span.is_none()
                        && a.state == velvet_proto::works::AliasState::Confirmed
                })
                .map(|a| a.external_id.as_str());
            let first = ids.next()?;
            ids.all(|id| id == first).then_some(first)
        };
        tmdb = tmdb.or_else(|| unambiguous("tmdb").and_then(super::parse_positive_i64));
        if imdb.is_none() {
            imdb = unambiguous("imdb").map(str::to_owned);
        }
    }
    let matched = i64::from(work.is_some() || tmdb.is_some() || imdb.is_some());
    (work, tmdb, imdb, matched)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_and_cache_art(
    state: &BrainState,
    adapter_id: &str,
    secret: &velvet_plugins::AdapterSecret,
    device_id: &str,
    item_uid: &str,
    upstream_id: &str,
    variant: ArtworkVariant,
    tag: &str,
) -> Option<(String, Option<AdaptivePalette>)> {
    let req = match secret.kind {
        AdapterKind::Jellyfin => jellyfin::build_art_request(secret, device_id, upstream_id, variant).ok()?,
        AdapterKind::Plex => plex::build_art_request(secret, device_id, upstream_id, variant).ok()?,
        AdapterKind::Webdav => return None,
    };
    let resp = state
        .adapters
        .http
        .execute_capped(secret.scope(), req, MAX_ART_RESPONSE_BYTES)
        .await
        .ok()?;
    if !(200..300).contains(&resp.status) || resp.body.is_empty() {
        return None;
    }
    let key = format!("adapter:{adapter_id}:{item_uid}:{}:{tag}", variant.as_str());
    let data_dir = state.config.data_dir.clone();
    let extract_palette = variant == ArtworkVariant::Poster;
    tokio::task::spawn_blocking(move || {
        let cached = velvet_artwork::cache_image_bytes(&data_dir, variant, key.as_bytes(), &resp.body).ok()?;
        let pal = if extract_palette {
            velvet_artwork::extract_adaptive_palette_from_path(&cached.path).ok()
        } else {
            None
        };
        let path = format!("/api/v1/artwork/{}/{}.webp", variant.as_str(), cached.sha256);
        Some((path, pal))
    })
    .await
    .ok()
    .flatten()
}

pub(crate) fn canonical_media_id(item: &AdapterItem) -> String {
    if let Some(tmdb) = item.tmdb_id {
        match item.media_kind.as_str() {
            "movie" => format!("movie:{tmdb}"),
            "anime" => format!("anime:{tmdb}"),
            _ => format!("series:{tmdb}"),
        }
    } else if let Some(wid) = item.work_id {
        format!("work:{wid}")
    } else {
        format!("adapter:{}", item.item_uid)
    }
}
