//! Inventory synchronization, canonical Foundation 1 identity resolution,
//! artwork caching, optional monotonic watch-state import, and non-blocking
//! outbound scrobble dispatch for media-server adapters.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use futures::StreamExt;
use tokio::sync::{mpsc, oneshot};
use velvet_artwork::ArtworkVariant;
use velvet_db::adapters::{
    AdapterItem, AdapterItemUpdate, AdapterScope, AdapterVariant, AdapterVariantUpdate,
};
use velvet_db::{EpisodeHint, IdentityQuery, VelvetDb};
use velvet_plugins::AdapterSecret;
use velvet_proto::{
    AdapterKind, AdapterSyncReceipt, AdapterSyncState, MediaKind, ProviderStatus, WatchProgress,
};

use super::proxy::{AdapterError, AdapterHttp, MAX_ART_RESPONSE_BYTES};
use super::{AdapterProbeResult, AdaptersService, RawAdapterItem, jellyfin, plex, webdav};
use crate::BrainState;
mod inventory;
use inventory::Publication;
pub(super) use inventory::Snapshot;

#[cfg(test)]
mod tests;

const SCROBBLE_QUEUE_CAP: usize = 256;
const HEARTBEAT_THROTTLE: Duration = Duration::from_secs(30);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(5 * 60);
const MAX_ART_FETCHES_PER_SYNC: usize = 200;
/// Per-file WebDAV byte-truth deadline (the shared probe budget also applies).
const WEBDAV_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Wall-clock cap on one sync's WebDAV probe pass; it overlaps identity and art.
const WEBDAV_PROBE_PASS: Duration = Duration::from_secs(12);

/// Evidence that this crawl reached the catalog. A URL alone cannot identify
/// an unpinned server, or the Jellyfin user resolved from a token.
#[derive(PartialEq, Eq)]
pub(super) enum CatalogIdentity {
    Server {
        id: String,
        user: Option<String>,
    },
    /// WebDAV identifies a collection by its configured origin and root.
    Webdav,
}

impl CatalogIdentity {
    pub(super) fn from_probe(kind: AdapterKind, probe: &AdapterProbeResult) -> Option<Self> {
        if kind == AdapterKind::Webdav {
            return Some(Self::Webdav);
        }
        let id = probe.server_id.as_ref().filter(|s| !s.trim().is_empty())?;
        Some(Self::Server {
            id: id.clone(),
            user: probe.resolved_user_id.clone(),
        })
    }
}

/// Who wants a sync to happen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Trigger {
    /// A person, who sees the result.
    Requested,
    /// The schedule. A server that is briefly away keeps its library.
    Background,
}

/// Belongs to one runtime (including its credentials). A persisted snapshot
/// alone cannot establish that it was indexed with the current credentials.
#[derive(Default)]
pub(super) struct ManualRetry {
    // Each successful sync creates a distinct publication, even when a
    // later server happens to report the same identity.
    pub(super) published: Option<Arc<CatalogIdentity>>,
    pub(super) available: bool,
}

impl ManualRetry {
    pub(super) fn observe(&mut self, server: Option<&str>, resolved_user: Option<&str>) {
        if let Some(CatalogIdentity::Server { id, user }) = self.published.as_deref()
            && (server != Some(id.as_str())
                || (resolved_user.is_some() && resolved_user != user.as_deref()))
        {
            *self = Self::default();
        }
    }

    /// A probe can revoke an earlier publication. Only a successful sync
    /// can establish a new one, even if a later probe succeeds.
    pub(super) fn verify(&mut self, identity: Option<&CatalogIdentity>) {
        if identity.is_none() || identity != self.published.as_deref() {
            *self = Self::default();
        }
    }
}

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

/// Owned by `BrainState`. Dropping it lets go of the worker's database and
/// cancels the worker, even in the middle of a request or a batch.
#[must_use = "dropping the handle stops the worker"]
pub(crate) struct ScrobbleWorker {
    _db: Arc<VelvetDb>,
    /// Never sent to: the receiver resolves when this is dropped.
    _shutdown: oneshot::Sender<Infallible>,
}

/// What the worker needs from `BrainState`, which can go away at any time.
///
/// The task only ends the next time it is polled, and an upstream server can
/// take long to answer. So it upgrades these for a lookup, and holds neither
/// across a request: that would keep the database open until then.
struct ScrobbleContext {
    adapters: Weak<AdaptersService>,
    db: Weak<VelvetDb>,
    http: AdapterHttp,
}

/// `BrainState` is gone, and the worker has to end.
struct Stopped;

/// Spawn the background outbound scrobble worker.
pub(super) fn spawn_scrobble_worker(
    adapters: Weak<AdaptersService>,
    http: AdapterHttp,
    db: VelvetDb,
) -> (mpsc::Sender<ScrobbleEvent>, ScrobbleWorker) {
    let (tx, rx) = mpsc::channel::<ScrobbleEvent>(SCROBBLE_QUEUE_CAP);
    let (shutdown, stopped) = oneshot::channel();
    let db = Arc::new(db);
    let context = ScrobbleContext {
        adapters,
        db: Arc::downgrade(&db),
        http,
    };
    tokio::spawn(async move {
        // Whatever the worker awaits, a request included, ends with the state.
        tokio::select! {
            biased;
            _ = stopped => {}
            _ = run_scrobble_worker(context, rx) => {}
        }
    });
    let worker = ScrobbleWorker {
        _db: db,
        _shutdown: shutdown,
    };
    (tx, worker)
}

async fn run_scrobble_worker(
    context: ScrobbleContext,
    mut rx: mpsc::Receiver<ScrobbleEvent>,
) -> Result<(), Stopped> {
    let mut last_heartbeat: HashMap<(String, String), Instant> = HashMap::new();
    let mut circuits: HashMap<String, AdapterCircuit> = HashMap::new();
    while let Some(event) = rx.recv().await {
        match event {
            ScrobbleEvent::BatchWatched { items, watched } => {
                for (media_id, kind, season, episode) in items {
                    let single = ScrobbleEvent::Watched {
                        media_id,
                        kind,
                        season,
                        episode,
                        watched,
                    };
                    handle_scrobble_event(&context, &mut last_heartbeat, &mut circuits, single)
                        .await?;
                }
            }
            single => {
                handle_scrobble_event(&context, &mut last_heartbeat, &mut circuits, single).await?;
            }
        }
    }
    Ok(())
}

impl ScrobbleContext {
    fn db(&self) -> Result<Arc<VelvetDb>, Stopped> {
        self.db.upgrade().ok_or(Stopped)
    }

    /// The credentials and device ID to scrobble to an adapter with, or `None`
    /// when it does not take watch state.
    async fn credentials(
        &self,
        adapter_id: &str,
    ) -> Result<Option<(AdapterSecret, String)>, Stopped> {
        let (secret, device_id) = {
            let adapters = self.adapters.upgrade().ok_or(Stopped)?;
            let Some((secret, _)) = adapters.active_runtime(adapter_id) else {
                return Ok(None);
            };
            (secret, adapters.device_id_for(adapter_id))
        };
        if !secret.sync_watch_state || secret.kind == AdapterKind::Webdav {
            return Ok(None);
        }
        // Verify persisted inventory scope matches the currently configured server/account
        // so a repointed adapter slug never mutates watch state on the wrong server.
        if let Ok(Some(scope)) = self.db()?.adapter_scope(adapter_id).await
            && !scope.scope_key.is_empty()
            && scope.scope_key != super::compute_scope_key(&secret)
        {
            return Ok(None);
        }
        Ok(Some((secret, device_id)))
    }
}

async fn handle_scrobble_event(
    context: &ScrobbleContext,
    last_heartbeat: &mut HashMap<(String, String), Instant>,
    circuits: &mut HashMap<String, AdapterCircuit>,
    event: ScrobbleEvent,
) -> Result<(), Stopped> {
    let (media_id, kind, season, episode, origin_adapter) = match &event {
        ScrobbleEvent::Progress {
            media_id,
            kind,
            season,
            episode,
            origin_adapter,
            ..
        } => (
            media_id.as_str(),
            *kind,
            *season,
            *episode,
            origin_adapter.as_ref(),
        ),
        ScrobbleEvent::Watched {
            media_id,
            kind,
            season,
            episode,
            ..
        } => (media_id.as_str(), *kind, *season, *episode, None),
        ScrobbleEvent::BatchWatched { .. } => return Ok(()),
    };

    let item_uid = origin_adapter
        .map(|(_, uid)| uid.as_str())
        .or_else(|| super::parse_adapter_media_id(media_id));
    let tmdb_id = crate::parse_tmdb_id(media_id).and_then(|id| i64::try_from(id).ok());
    let work_id = match crate::parse_work_id(media_id) {
        Some(id) => Some(id),
        None => {
            let db = context.db()?;
            db.resolve_legacy_media_id(media_id).await.ok().flatten()
        }
    };
    let imdb_id = media_id.starts_with("tt").then_some(media_id);

    let Ok(targets) = context
        .db()?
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
        return Ok(());
    };

    let now = Instant::now();
    for target in targets {
        if let Some((origin_id, _)) = origin_adapter
            && origin_id != &target.adapter_id
        {
            // When playback originated from one specific adapter, only scrobble to that adapter.
            continue;
        }
        let Some((secret, device_id)) = context.credentials(&target.adapter_id).await? else {
            continue;
        };
        let circuit = circuits.entry(target.adapter_id.clone()).or_default();
        if circuit.open_until.is_some_and(|until| until > now) {
            continue;
        }

        // From here on, nothing may hold the database or the service.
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
                            &context.http,
                            &secret,
                            &device_id,
                            &target.upstream_id,
                            *position_secs,
                            *stopped,
                        )
                        .await;
                        if r.is_ok() && *watched {
                            jellyfin::set_watched(
                                &context.http,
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
                            &context.http,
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
                                &context.http,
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
                        &context.http,
                        &secret,
                        &device_id,
                        &target.upstream_id,
                        *watched,
                    )
                    .await
                }
                AdapterKind::Plex => {
                    plex::set_watched(
                        &context.http,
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
    Ok(())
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

/// Wall-clock phase breakdown of one `sync_adapter` run (bench/diagnostics only).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SyncPhaseTimes {
    pub crawl_ms: f64,
    pub identity_ms: f64,
    pub art_ms: f64,
    pub publish_ms: f64,
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Run a single-flight full or incremental inventory sync for one adapter.
pub(crate) async fn sync_adapter(
    state: &BrainState,
    adapter_id: &str,
) -> Result<AdapterSyncReceipt, AdapterError> {
    sync_adapter_timed(state, adapter_id, &mut SyncPhaseTimes::default()).await
}

/// [`sync_adapter`] recording its phase wall times into `times`.
pub(crate) async fn sync_adapter_timed(
    state: &BrainState,
    adapter_id: &str,
    times: &mut SyncPhaseTimes,
) -> Result<AdapterSyncReceipt, AdapterError> {
    // Acquire the per-adapter sync lock BEFORE snapshotting runtime credentials/generation.
    let lock = state.adapters.sync_lock(adapter_id);
    let _guard = lock.lock().await;
    sync_locked(state, adapter_id, Trigger::Requested, times).await
}

/// The caller holds this adapter's sync lock.
pub(super) async fn sync_locked(
    state: &BrainState,
    adapter_id: &str,
    trigger: Trigger,
    times: &mut SyncPhaseTimes,
) -> Result<AdapterSyncReceipt, AdapterError> {
    let mut publication = Publication::begin(state, adapter_id, trigger).await?;
    let secret = publication.runtime.secret.clone();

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
    let slots = state.adapters.sync_slots(adapter_id);
    let crawl_started = Instant::now();
    let http = &state.adapters.http;
    let crawled = match secret.kind {
        AdapterKind::Webdav => {
            webdav::crawl(
                http,
                &secret,
                &slots,
                &publication.revisions,
                &mut publication.catalog,
            )
            .await
        }
        AdapterKind::Jellyfin | AdapterKind::Plex => {
            match publication.probe_server(&device_id).await {
                Ok(probe) if secret.kind == AdapterKind::Jellyfin => {
                    jellyfin::crawl(http, &secret, &device_id, &slots, probe).await
                }
                Ok(probe) => plex::crawl(http, &secret, &device_id, &slots, probe).await,
                Err(error) => Err(error),
            }
        }
    };

    times.crawl_ms = ms_since(crawl_started);
    {
        use velvet_proto::HealthState as H;
        let health = match &crawled {
            Ok((_, _, true)) => H::Healthy,
            Err(AdapterError::Unauthorized) => H::AuthFailed,
            Err(AdapterError::Status(429)) => H::RateLimited,
            Err(AdapterError::Timeout | AdapterError::Network | AdapterError::Tls) => {
                H::Unreachable
            }
            _ => H::Degraded,
        };
        let lock = state.adapters.publish_lock(adapter_id);
        let _guard = lock.lock().await;
        // publish_secrets replaces runtimes and clears their health under
        // the write side. Never hold this read guard across an await.
        let _secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
        if publication.live() {
            state
                .health
                .record(&format!("server:{adapter_id}"), health, None);
        }
    }
    let (probe_res, raw_items, complete) = match crawled {
        Ok(res) => res,
        Err(err) => {
            let remote_err = err.clone().for_remote();
            let status = match remote_err.provider_status() {
                ProviderStatus::Invalid => "invalid",
                _ => "unreachable",
            };
            let msg = remote_err.to_string();
            publication
                .failure(status, &msg, &err, err.is_transient())
                .await;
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
        publication
            .failure("invalid", &msg, &AdapterError::InvalidResponse, true)
            .await;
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

    if !publication.live() {
        return Err(AdapterError::ServerMismatch);
    }

    let mut updates = Vec::with_capacity(raw_items.len());
    let mut seen_items = HashSet::with_capacity(raw_items.len());
    let mut seen_variants = HashSet::new();
    let mut watch_imports: Vec<(WatchProgress, bool)> = Vec::new();
    let mut matched_count = 0u64;
    let mut unmatched_count = 0u64;
    // Artwork downloads (network-bound) and canonical identity resolution
    // (Turso-bound) are independent, so they run concurrently before publish.
    let item_uids: Vec<String> = raw_items
        .iter()
        .map(|raw| state.adapters.mint_item_uid(adapter_id, &raw.upstream_id))
        .collect();
    let art_jobs = plan_art_jobs(secret.kind, &raw_items, &item_uids);
    let ctx = ArtContext {
        state,
        adapter_id,
        secret: &secret,
        device_id: &device_id,
        slots: &slots,
        decode: tokio::sync::Semaphore::new(ART_DECODE_CONCURRENCY),
    };
    let identity_fut = async {
        let t = Instant::now();
        let ids = resolve_identities(&state.db, &raw_items).await;
        (ids, ms_since(t))
    };
    let ctx = &ctx;
    let art_fut = async {
        let t = Instant::now();
        // Index-based so the stream closure takes no borrowed argument
        // (keeps the sync future provably `Send`).
        let art_jobs = &art_jobs;
        let fetched: Vec<_> = futures::stream::iter(0..art_jobs.len())
            .map(|i| async move { (i, fetch_and_cache_art(ctx, &art_jobs[i]).await) })
            .buffer_unordered(ART_FETCH_CONCURRENCY)
            .collect()
            .await;
        (fetched, ms_since(t))
    };
    let facts_fut = async {
        if secret.kind == AdapterKind::Webdav {
            let generation = publication.runtime.generation.load(Ordering::Acquire);
            webdav_byte_truth(
                state, adapter_id, generation, &secret, &raw_items, &item_uids,
            )
            .await
        } else {
            HashMap::new()
        }
    };
    let ((identities, identity_ms), (fetched, art_ms), mut probed) =
        tokio::join!(identity_fut, art_fut, facts_fut);
    times.identity_ms = identity_ms;
    times.art_ms = art_ms;
    let mut art: HashMap<usize, ItemArt> = HashMap::with_capacity(fetched.len());
    for (i, path) in fetched {
        let job = &art_jobs[i];
        if let Some(path) = path {
            let slot = art.entry(job.idx).or_default();
            match job.variant {
                ArtworkVariant::Poster => slot.poster = Some(path),
                ArtworkVariant::Backdrop | ArtworkVariant::Landscape => slot.backdrop = Some(path),
                ArtworkVariant::Clearlogo => slot.clearlogo = Some(path),
            }
        }
    }

    for (idx, ((raw, (work_id, tmdb_id, imdb_id, match_state)), item_uid)) in raw_items
        .into_iter()
        .zip(identities)
        .zip(item_uids)
        .enumerate()
    {
        let media_kind = raw.stored_kind().to_owned();
        if match_state != 0 {
            matched_count += 1;
        } else {
            unmatched_count += 1;
        }

        let ItemArt {
            poster: poster_path,
            backdrop: backdrop_path,
            clearlogo: clearlogo_path,
        } = art.remove(&idx).unwrap_or_default();
        let mut variant_updates = Vec::with_capacity(raw.variants.len());
        for rv in raw.variants {
            let variant_uid =
                state
                    .adapters
                    .mint_variant_uid(adapter_id, &rv.locator_kind, &rv.locator_value);
            let facts_hash = super::variant_facts_hash(&variant_uid, &rv.revision);
            let facts = rv
                .facts
                .or_else(|| probed.remove(&facts_hash))
                .map(|mut f| {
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

        let mut library_keys = raw.library_keys;
        library_keys.sort();
        library_keys.dedup();
        let mut videos = raw.videos;
        videos.sort_by(|a, b| a.library.cmp(&b.library));

        let db_item = AdapterItem {
            certification: raw.certification,
            library_keys,
            item_uid: item_uid.clone(),
            adapter_id: adapter_id.to_owned(),
            upstream_id: raw.upstream_id,
            parent_upstream_id: raw.parent_upstream_id,
            media_kind,
            videos,
            norm_title: velvet_db::adapters::normalize_title(&raw.title),
            title: raw.title,
            year: raw.year,
            overview: raw.overview,
            genres: raw.genres,
            runtime_mins: raw.runtime_mins,
            tmdb_id,
            imdb_id,
            tvdb_id: raw.tvdb_id,
            work_id,
            match_state,
            poster_path,
            landscape_path: backdrop_path.clone(),
            backdrop_path,
            clearlogo_path,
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
            // Finishing a file finishes every episode in it. A position only
            // says where the file was left, so the first one keeps it.
            let mut coordinates: Vec<_> = raw
                .units
                .iter()
                .take(if obs.watched { usize::MAX } else { 1 })
                .map(|u| (u16::try_from(u.season).ok(), u16::try_from(u.episode).ok()))
                .collect();
            if coordinates.is_empty() {
                coordinates.push((None, None));
            }
            let percent = if obs.watched {
                100.0
            } else if let Some(dur) = obs.duration_secs.filter(|&d| d > 0.0) {
                ((obs.position_secs / dur) * 100.0).clamp(0.0, 100.0) as f32
            } else {
                0.0
            };
            let dated = obs.updated_at.is_some();
            let last_played = obs.updated_at.unwrap_or_else(Utc::now);
            for (season, episode) in coordinates {
                watch_imports.push((
                    WatchProgress {
                        media_id: media_id.clone(),
                        kind: raw.media_kind,
                        title: db_item.title.clone(),
                        season,
                        episode,
                        position_secs: obs.position_secs,
                        duration_secs: obs.duration_secs,
                        percent,
                        watched: obs.watched,
                        last_played,
                    },
                    dated,
                ));
            }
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
        library_entries: probe_res.library_entries,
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
    let publish_started = Instant::now();
    let pub_lock = state.adapters.publish_lock(adapter_id);
    let _pub_guard = pub_lock.lock().await;
    publication
        .success(&scope, &updates, &seen_items, &seen_variants)
        .await?;
    // The complete crawl contains every live revision: changed and missing
    // variants are invalidated while the inventory publication lock is held.
    let tracked = state.adapters.byte_truth.tracked_variants(adapter_id);
    if !tracked.is_empty() {
        let live = updates
            .iter()
            .flat_map(|item| &item.variants)
            .filter_map(|entry| {
                let variant = &entry.variant;
                tracked.contains(&variant.variant_uid).then(|| {
                    (
                        variant.variant_uid.as_str(),
                        (
                            super::proxy::AdapterTickets::revision_digest(&variant.revision),
                            variant.size_bytes.max(0) as u64,
                        ),
                    )
                })
            })
            .collect();
        state.adapters.byte_truth.reconcile(adapter_id, &live);
    }

    state.db.import_adapter_watch_states(&watch_imports).await;
    times.publish_ms = ms_since(publish_started);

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

/// Byte truth for WebDAV variants, keyed by `facts_hash`. Revisions that
/// already have a `release_facts` row are reused without a request (keeping
/// the item digest stable); the rest are Range-probed through the adapter's
/// own transport within [`webdav::probe_budget`]. A probe that fails, times
/// out, or meets an unsupported container just leaves the variant unfacted.
async fn webdav_byte_truth(
    state: &BrainState,
    adapter_id: &str,
    generation: u64,
    secret: &velvet_plugins::AdapterSecret,
    raw_items: &[RawAdapterItem],
    item_uids: &[String],
) -> HashMap<String, velvet_db::ReleaseFactsRow> {
    let mut sources = Vec::new();
    for (raw, item_uid) in raw_items.iter().zip(item_uids) {
        for rv in raw.variants.iter().filter(|rv| {
            rv.facts.is_none() && matches!(rv.container.as_deref(), Some("mkv" | "mp4"))
        }) {
            let variant_uid =
                state
                    .adapters
                    .mint_variant_uid(adapter_id, &rv.locator_kind, &rv.locator_value);
            let facts_hash = super::variant_facts_hash(&variant_uid, &rv.revision);
            sources.push(super::proxy::AdapterSource {
                adapter_id: adapter_id.to_owned(),
                kind: AdapterKind::Webdav,
                variant_uid,
                item_uid: item_uid.clone(),
                upstream_id: raw.upstream_id.clone(),
                locator_kind: rv.locator_kind.clone(),
                locator_value: rv.locator_value.clone(),
                filename: rv.filename.clone(),
                container: rv.container.clone(),
                size_bytes: rv.size_bytes,
                revision: rv.revision.clone(),
                facts_hash,
                generation,
            });
        }
    }
    if sources.is_empty() {
        return HashMap::new();
    }
    let keys: Vec<(String, i64)> = sources.iter().map(|s| (s.facts_hash.clone(), 0)).collect();
    // Without the settled set, probing could re-fetch the whole library.
    let Ok(settled) = state.db.release_facts(&keys).await else {
        return HashMap::new();
    };
    let mut facts: HashMap<String, velvet_db::ReleaseFactsRow> = settled
        .into_iter()
        .map(|((hash, _), row)| (hash, row))
        .collect();
    let budget = webdav::probe_budget(secret);
    let now = Instant::now();
    const WEBDAV_PROBE_BACKOFF: Duration = Duration::from_secs(24 * 3600);
    const MAX_WEBDAV_PROBE_BACKOFF: usize = 2048;
    // Prune expired entries once per sync instead of once per source.
    let mut eligible: Vec<_> = {
        let mut backoff = state
            .adapters
            .webdav_probe_backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        backoff.retain(|_, &mut until| until > now);
        sources
            .into_iter()
            .filter(|s| {
                let norm = crate::preflight::normalize_hash(&s.facts_hash);
                !facts.contains_key(&norm) && !backoff.contains_key(&(s.adapter_id.clone(), norm))
            })
            .collect()
    };
    // Rotate starting offset per adapter so a failing prefix can never starve
    // later files even after the 24h backoff TTL expires. Advance the cursor
    // only by actually attempted probes after the pass completes, so a 12s
    // pass-deadline cutoff never wraps the cursor back to zero on the next sync.
    let cursor_offset = if !eligible.is_empty() && budget.probes > 0 {
        let cursors = state
            .adapters
            .webdav_probe_cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let offset = cursors.get(adapter_id).copied().unwrap_or(0) % eligible.len();
        eligible.rotate_left(offset);
        offset
    } else {
        0
    };
    let pending: Vec<_> = eligible.into_iter().take(budget.probes).collect();
    let pass_deadline = tokio::time::Instant::now() + WEBDAV_PROBE_PASS;
    let pending = &pending;
    enum SyncProbe {
        Probed(Box<velvet_db::ReleaseFactsRow>),
        Failed,
        Skipped,
    }
    let probed: Vec<_> = futures::stream::iter(0..pending.len())
        .map(|i| async move {
            let source = &pending[i];
            let norm = crate::preflight::normalize_hash(&source.facts_hash);
            let now_tokio = tokio::time::Instant::now();
            if now_tokio >= pass_deadline {
                return (source.adapter_id.clone(), norm, SyncProbe::Skipped);
            }
            let deadline = pass_deadline.min(now_tokio + WEBDAV_PROBE_TIMEOUT);
            let outcome = match tokio::time::timeout_at(
                deadline,
                state
                    .adapters
                    .byte_truth
                    .probe_detailed(&state.adapters, source),
            )
            .await
            {
                Ok(super::byte_truth::ProbeOutcome::Probed(truth)) => {
                    let f = &truth.facts;
                    if f.vcodec.is_some() || !f.audio_tracks.is_empty() {
                        let report = crate::preflight::ProbeReport {
                            facts: truth.facts.clone(),
                            os_file_hash: None,
                            windows: 0,
                            elapsed: Duration::ZERO,
                        };
                        SyncProbe::Probed(Box::new(crate::preflight::facts_row(
                            &source.facts_hash,
                            0,
                            &report,
                        )))
                    } else {
                        SyncProbe::Failed
                    }
                }
                Ok(super::byte_truth::ProbeOutcome::Skipped) => SyncProbe::Skipped,
                Ok(super::byte_truth::ProbeOutcome::Failed) => SyncProbe::Failed,
                Err(_) => {
                    if tokio::time::Instant::now() >= pass_deadline {
                        SyncProbe::Skipped
                    } else {
                        SyncProbe::Failed
                    }
                }
            };
            (source.adapter_id.clone(), norm, outcome)
        })
        .buffer_unordered(budget.concurrency.max(1))
        .collect()
        .await;
    let mut attempted = 0usize;
    {
        let mut backoff = state
            .adapters
            .webdav_probe_backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (aid, norm, outcome) in probed {
            let key = (aid, norm);
            match outcome {
                SyncProbe::Probed(row) => {
                    attempted += 1;
                    backoff.remove(&key);
                    facts.insert(row.info_hash.clone(), *row);
                }
                SyncProbe::Failed => {
                    attempted += 1;
                    if backoff.len() >= MAX_WEBDAV_PROBE_BACKOFF
                        && !backoff.contains_key(&key)
                        && let Some(evict) = backoff
                            .iter()
                            .min_by_key(|(_, until)| **until)
                            .map(|(k, _)| k.clone())
                    {
                        backoff.remove(&evict);
                    }
                    backoff.insert(key, Instant::now() + WEBDAV_PROBE_BACKOFF);
                }
                SyncProbe::Skipped => {}
            }
        }
    }
    if attempted > 0 {
        let mut cursors = state
            .adapters
            .webdav_probe_cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cursors.insert(
            adapter_id.to_owned(),
            cursor_offset.saturating_add(attempted),
        );
    }
    facts
}

type Identity = (Option<i64>, Option<i64>, Option<String>, i64);

fn identity_query(raw: &RawAdapterItem) -> IdentityQuery {
    let (domain, entity) = match raw.media_kind {
        MediaKind::Movie => ("movie", "movie"),
        MediaKind::Series => ("tv", "tv"),
        MediaKind::Anime => ("anime", "tv"),
    };
    IdentityQuery {
        entity,
        domain,
        tmdb: raw.tmdb_id,
        imdb: raw.imdb_id.clone(),
        tvdb: raw.tvdb_id,
        title: raw.title.clone(),
        year: raw.year,
        hint: raw.units.first().and_then(|u| {
            Some(EpisodeHint {
                season: Some(u16::try_from(u.season).ok()?),
                episode: Some(u32::try_from(u.episode).ok()?),
            })
        }),
    }
}

/// Canonical identities for every crawled item in chunked, deduplicated
/// lookups. A failing batch falls back to the per-item path, whose lookup
/// errors degrade to "unmatched" exactly as before.
/// A video of a home video library never has one.
async fn resolve_identities(db: &VelvetDb, raw_items: &[RawAdapterItem]) -> Vec<Identity> {
    let titles = || raw_items.iter().filter(|raw| !raw.video);
    let queries: Vec<IdentityQuery> = titles().map(identity_query).collect();
    let found: Vec<Identity> = match db.resolve_identities(&queries).await {
        Ok(found) => found
            .into_iter()
            .map(|m| {
                let matched = i64::from(m.matched());
                (m.work_id, m.tmdb, m.imdb, matched)
            })
            .collect(),
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "batched adapter identity resolution failed; resolving per item");
            let mut out = Vec::with_capacity(queries.len());
            for raw in titles() {
                out.push(resolve_canonical_identity(db, raw).await);
            }
            out
        }
    };
    let mut found = found.into_iter();
    raw_items
        .iter()
        .map(|raw| {
            (!raw.video)
                .then(|| found.next())
                .flatten()
                .unwrap_or_default()
        })
        .collect()
}

async fn resolve_canonical_identity(db: &VelvetDb, raw: &RawAdapterItem) -> Identity {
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

/// Concurrent artwork downloads per sync (network-bound).
const ART_FETCH_CONCURRENCY: usize = 6;
/// Concurrent blocking decode/resize/encode jobs per sync (CPU-bound).
const ART_DECODE_CONCURRENCY: usize = 3;

/// Cached artwork paths for one adapter item.
#[derive(Default)]
struct ItemArt {
    poster: Option<String>,
    backdrop: Option<String>,
    clearlogo: Option<String>,
}

/// One artwork attempt: item index into the crawl, variant and cache key inputs.
struct ArtJob<'a> {
    idx: usize,
    variant: ArtworkVariant,
    upstream_id: &'a str,
    item_uid: &'a str,
    tag: &'a str,
}

struct ArtContext<'a> {
    state: &'a BrainState,
    adapter_id: &'a str,
    secret: &'a velvet_plugins::AdapterSecret,
    device_id: &'a str,
    slots: &'a tokio::sync::Semaphore,
    decode: tokio::sync::Semaphore,
}

/// Plan artwork attempts in crawl order (poster, backdrop, logo per item),
/// capped at [`MAX_ART_FETCHES_PER_SYNC`] so the same items get art as before.
fn plan_art_jobs<'a>(
    kind: AdapterKind,
    raw_items: &'a [RawAdapterItem],
    item_uids: &'a [String],
) -> Vec<ArtJob<'a>> {
    let mut jobs = Vec::new();
    if kind == AdapterKind::Webdav {
        return jobs;
    }
    'items: for (idx, (raw, item_uid)) in raw_items.iter().zip(item_uids).enumerate() {
        let tag = raw.art_tag.as_deref().unwrap_or("");
        for (wanted, variant) in [
            (raw.has_poster, ArtworkVariant::Poster),
            (raw.has_backdrop, ArtworkVariant::Backdrop),
            (raw.has_logo, ArtworkVariant::Clearlogo),
        ] {
            if jobs.len() >= MAX_ART_FETCHES_PER_SYNC {
                break 'items;
            }
            if wanted {
                jobs.push(ArtJob {
                    idx,
                    variant,
                    upstream_id: &raw.upstream_id,
                    item_uid,
                    tag,
                });
            }
        }
    }
    jobs
}

async fn fetch_and_cache_art(ctx: &ArtContext<'_>, job: &ArtJob<'_>) -> Option<String> {
    let variant = job.variant;
    let key = format!(
        "adapter:{}:{}:{}:{}",
        ctx.adapter_id,
        job.item_uid,
        variant.as_str(),
        job.tag
    );
    let sha256 = velvet_artwork::sha256_hex(key.as_bytes());
    let path = format!("/api/v1/artwork/{}/{sha256}.webp", variant.as_str());
    let data_dir = ctx.state.config.data_dir.clone();

    // A valid cache file for this key short-circuits the download: an existing
    // file is served as-is regardless of the bytes, so re-fetching changes nothing.
    let cache_file = velvet_artwork::artwork_cache_path(&data_dir, variant, &sha256);
    let cached = tokio::task::spawn_blocking(move || {
        matches!(
            velvet_artwork::inspect_cached_artwork(&cache_file, variant),
            velvet_artwork::CachedProbe::Valid(..)
        )
    })
    .await
    .unwrap_or(false);
    if cached {
        return Some(path);
    }

    let req = match ctx.secret.kind {
        AdapterKind::Jellyfin => {
            jellyfin::build_art_request(ctx.secret, ctx.device_id, job.upstream_id, variant).ok()?
        }
        AdapterKind::Plex => {
            plex::build_art_request(ctx.secret, ctx.device_id, job.upstream_id, variant).ok()?
        }
        AdapterKind::Webdav => return None,
    };
    let resp = {
        let _slot = ctx.slots.acquire().await.ok()?;
        ctx.state
            .adapters
            .http
            .execute_capped(ctx.secret.scope(), req, MAX_ART_RESPONSE_BYTES)
            .await
            .ok()?
    };
    if !(200..300).contains(&resp.status) || resp.body.is_empty() {
        return None;
    }
    let _permit = ctx.decode.acquire().await.ok()?;
    tokio::task::spawn_blocking(move || {
        velvet_artwork::cache_image_bytes(&data_dir, variant, key.as_bytes(), &resp.body).ok()
    })
    .await
    .ok()
    .flatten()
    .map(|_| path)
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
