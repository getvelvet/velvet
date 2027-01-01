use std::collections::HashMap;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use axum::body::{Body, Bytes};
use axum::extract::{Path as RoutePath, Query, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ring::{digest, hmac};
use serde::Deserialize;
use serde_json::{Value, json};
use velvet_db::local::{FileRevision, LocalFile, LocalSidecar};
use velvet_proto::ExternalSubtitle;

use super::{
    LibraryLease, LocalLibraryConfig, fadvise, filename, fs_safe, preflight, probe, valid_id,
};
use crate::BrainState;
use crate::preflight::{
    CuesState, EVIDENCE_LOCAL_EXTENDED, EVIDENCE_TRACKS_COMPLETE, ProbeReport,
    cues::{CueIndex, ResumePoint},
    facts_row, mkv, sniff,
};
use crate::watch::proxy::{self, ByteRange, RelayCtx};
use tokio::sync::{OnceCell, OwnedSemaphorePermit};

pub(crate) const TICKET_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const PAYLOAD: usize = 8 + 8 + 4 * 8 + 32 + 16;
const VIDEO_SCOPE: [u8; 32] = [0; 32];
const CHUNK: u64 = 1024 * 1024;

/// A server-owned origin. Neither host paths nor an HTTP URL supplied by the
/// client can create one. The root and file revisions travel with a session.
pub(crate) struct LocalSource {
    pub(super) relays: tokio::sync::watch::Sender<()>,
    pub cfg: LocalLibraryConfig,
    pub lease: Arc<LibraryLease>,
    pub root: (i64, i64),
    pub sentinel_stamp: Option<String>,
    pub file: LocalFile,
}

#[derive(Default)]
pub(super) struct PlaybackProbe {
    background: OnceCell<()>,
    attempt: OnceCell<probe::Attempt>,
    cues: OnceCell<Option<Arc<CueIndex>>>,
}

impl LocalSource {
    fn open(&self) -> Result<File, StatusCode> {
        if self.lease.is_revoked() {
            return Err(StatusCode::GONE);
        }
        let root = fs_safe::verify_root(&self.cfg, self.root, self.sentinel_stamp.as_deref())
            .map_err(|_| StatusCode::GONE)?;
        let file = fs_safe::open_regular_anchored(&root, Path::new(&self.file.rel_path))
            .map_err(|_| StatusCode::GONE)?;
        if fs_safe::stat(&file).map(|s| s.revision()).ok() != Some(self.file.revision) {
            return Err(StatusCode::CONFLICT);
        }
        fs_safe::verify_root(&self.cfg, self.root, self.sentinel_stamp.as_deref())
            .map_err(|_| StatusCode::GONE)?;
        Ok(file)
    }

    pub async fn check(self: &Arc<Self>) -> Result<(), StatusCode> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || source.open().map(drop))
            .await
            .unwrap_or(Err(StatusCode::GONE))
    }

    /// Range requests and Watch Here can race on the first play. Share the
    /// in-flight read even when they resolved different LocalSource snapshots.
    fn flight(&self, state: &BrainState) -> Arc<PlaybackProbe> {
        let mut probes = state.local.playback_probes.lock().expect("local probes");
        probes.retain(|_, cell| cell.strong_count() > 0);
        let slot = probes
            .entry((self.file.uid.clone(), self.file.revision))
            .or_default();
        slot.upgrade().unwrap_or_else(|| {
            let cell = Arc::new(PlaybackProbe::default());
            *slot = Arc::downgrade(&cell);
            cell
        })
    }

    pub async fn probe_for_watch(
        self: &Arc<Self>,
        state: &BrainState,
    ) -> Option<(ProbeReport, Option<Arc<CueIndex>>)> {
        let flight = self.flight(state);
        let attempt = flight
            .attempt
            .get_or_try_init(|| async { self.probe_once(state, None).await.ok_or(()) })
            .await
            .ok()?;
        if !attempt.parsed {
            return None;
        }
        let report = &attempt.report;
        let cues = if report.facts.container == crate::preflight::model::Container::Mkv
            && report.facts.cues == CuesState::Present
        {
            flight
                .cues
                .get_or_init(|| async {
                    self.read_cue_index(None)
                        .await
                        .map(|(index, _)| Arc::new(index))
                })
                .await
                .clone()
        } else {
            None
        };
        Some((report.clone(), cues))
    }

    pub(super) async fn background_probe(self: &Arc<Self>, state: &BrainState) {
        let flight = self.flight(state);
        // Queue once per revision, outside the attempt cell so a foreground
        // request never waits for the background slot on another file.
        flight
            .background
            .get_or_init(|| async {
                let Ok(slot) = state
                    .local
                    .playback_probe_slot
                    .clone()
                    .acquire_owned()
                    .await
                else {
                    return;
                };
                let _ = flight
                    .attempt
                    .get_or_try_init(|| async {
                        self.probe_once(state, Some(slot)).await.ok_or(())
                    })
                    .await;
            })
            .await;
    }

    async fn probe_once(
        self: &Arc<Self>,
        state: &BrainState,
        slot: Option<OwnedSemaphorePermit>,
    ) -> Option<probe::Attempt> {
        let current = state.db.local_probe_status(&self.file).await.ok()??;
        let cues = current
            .has_cues
            .map_or(CuesState::Unknown, CuesState::from_db);
        // Only facts joined to the pinned file's current hash carry this
        // bit. Expiration or a revision reset makes a new attempt eligible.
        let evidence = current.evidence.unwrap_or_default();
        let complete = cues != CuesState::Unknown
            && (matches!(current.container.as_deref(), Some("ts" | "avi"))
                || evidence & EVIDENCE_TRACKS_COMPLETE != 0);
        if slot.is_some() && (complete || evidence & EVIDENCE_LOCAL_EXTENDED != 0) {
            // A direct range needs no in-memory report. Leave the cell
            // uninitialized for a concurrent Watch Here request.
            return None;
        }
        let needs_hash = current.os_hash.is_none();
        let hash = current.os_hash;
        let source = self.clone();
        let attempt = tokio::task::spawn_blocking(move || {
            let read = || {
                let file = source.open().ok()?;
                let attempt = probe::probe(
                    source.file.revision.size_bytes as u64,
                    hash,
                    cues,
                    |at, len| {
                        if source.lease.is_revoked() {
                            return Err(io::ErrorKind::BrokenPipe.into());
                        }
                        probe::read_at(&file, at, len)
                    },
                )
                .ok()??;
                (fs_safe::stat(&file).ok()?.revision() == source.file.revision).then_some(attempt)
            };
            if let Some(_slot) = slot {
                crate::process::background_io(read)
            } else {
                read()
            }
        })
        .await
        .ok()??;
        if self.lease.is_revoked() {
            return None;
        }
        if !complete {
            let mut facts = facts_row(&self.file.uid, 0, &attempt.report);
            facts.evidence |= EVIDENCE_LOCAL_EXTENDED;
            // Serialize only publication with scan commit, never file I/O.
            let mut gate = state.local.publish_gate.lock().await;
            if needs_hash
                && facts.os_file_hash.is_some()
                && let Some(edits) = gate.as_mut()
            {
                edits.new_hashes.insert(self.file.file_id.clone());
            }
            if let Err(error) = state.db.store_local_probe(&self.file, &facts).await {
                tracing::warn!(%error, "could not persist local playback facts");
            }
        }
        Some(attempt)
    }

    pub async fn read_range(self: &Arc<Self>, offset: u64, len: usize) -> Result<Vec<u8>> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let file = source
                .open()
                .map_err(|s| anyhow!("local source unavailable ({s})"))?;
            let total = source.file.revision.size_bytes.max(0) as u64;
            if offset >= total || len == 0 {
                return Ok(Vec::new());
            }
            let to_read = (len as u64).min(total - offset) as usize;
            let bytes = probe::read_at(&file, offset, to_read)?;
            if fs_safe::stat(&file).map(|s| s.revision()).ok() != Some(source.file.revision) {
                return Err(anyhow!("local file changed during read"));
            }
            Ok(bytes)
        })
        .await
        .map_err(|e| anyhow!("local range task failed: {e}"))?
    }

    /// Hand `work` positional reads of this file, all through one descriptor. Every read holds
    /// the file to its revision and the library to its lease, as [`relay`] does, and stops once
    /// `cancelled`. They wait behind other users of the disk.
    pub async fn scan<T: Send + 'static>(
        self: &Arc<Self>,
        cancelled: tokio::sync::watch::Receiver<bool>,
        work: impl FnOnce(&mut dyn FnMut(u64, usize) -> io::Result<Vec<u8>>) -> Option<T>
        + Send
        + 'static,
    ) -> Option<T> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || {
            let file = source.open().ok()?;
            let revision = source.file.revision;
            let allowed = || {
                if *cancelled.borrow() || source.lease.is_revoked() {
                    return Err(io::Error::from(ErrorKind::BrokenPipe));
                }
                if fs_safe::stat(&file)?.revision() != revision {
                    return Err(io::Error::from(ErrorKind::InvalidData));
                }
                Ok(())
            };
            crate::process::background_io(|| {
                work(&mut |at, len| {
                    allowed()?;
                    let bytes = probe::read_at(&file, at, len)?;
                    allowed()?;
                    Ok(bytes)
                })
            })
        })
        .await
        .ok()
        .flatten()
    }

    /// Share only the revision's Cues with Watch Here. A resume must not
    /// wait for the background probe slot or trigger a full facts/hash probe.
    pub(crate) async fn resume_point(
        self: &Arc<Self>,
        state: &BrainState,
        target_ms: i64,
    ) -> Option<ResumePoint> {
        let flight = self.flight(state);
        let mut checked = None;
        let index = flight
            .cues
            .get_or_init(|| async {
                // The first reader can validate its Cluster on the same descriptor.
                let (index, point) = self.read_cue_index(Some(target_ms)).await?;
                checked = Some(point);
                Some(Arc::new(index))
            })
            .await
            .as_ref()?;
        if let Some(point) = checked {
            return point;
        }
        // A concurrent reader may have requested a different keyframe.
        let point = index.resume_point(target_ms, self.file.revision.size_bytes as u64)?;
        let id = self.read_range(point.cluster_offset, 4).await.ok()?;
        (!self.lease.is_revoked() && id == mkv::ID_CLUSTER.to_be_bytes()).then_some(point)
    }

    /// Read a local MKV's Cues under the same caps as remote preflight.
    async fn read_cue_index(
        self: &Arc<Self>,
        target_ms: Option<i64>,
    ) -> Option<(CueIndex, Option<ResumePoint>)> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || {
            let file = source.open().ok()?;
            let total = source.file.revision.size_bytes.max(0) as u64;
            let mut sparse = crate::preflight::model::SparseBytes::new(Some(total));
            let head_len = (64 * 1024u64).min(total) as usize;
            let head = probe::read_at(&file, 0, head_len).ok()?;
            sparse.insert(0, head);
            if sniff(sparse.available_from(0)) != crate::preflight::model::Container::Mkv {
                return None;
            }
            let mut windows = 1usize;
            for _ in 0..16 {
                let needs = match crate::preflight::cues::read_cues(&sparse) {
                    crate::preflight::cues::CueStep::Done(index) => {
                        let point = target_ms.and_then(|ms| {
                            let point = index.resume_point(ms, total)?;
                            let id = probe::read_at(&file, point.cluster_offset, 4).ok()?;
                            (id == mkv::ID_CLUSTER.to_be_bytes()).then_some(point)
                        });
                        return (!source.lease.is_revoked()
                            && fs_safe::stat(&file).ok()?.revision() == source.file.revision)
                            .then_some((index, point));
                    }
                    crate::preflight::cues::CueStep::Fail(_) => return None,
                    crate::preflight::cues::CueStep::Need { offset, len } => vec![(offset, len)],
                    crate::preflight::cues::CueStep::NeedMany(needs) => needs,
                };
                for (offset, len) in needs {
                    if offset >= total || windows >= 32 {
                        return None;
                    }
                    let capped = len.min(4 * 1024 * 1024).min(total - offset) as usize;
                    if capped == 0 {
                        continue;
                    }
                    let bytes = probe::read_at(&file, offset, capped).ok()?;
                    sparse.insert(offset, bytes);
                    windows += 1;
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
    }

    fn read_subtitle(&self, sidecar: &LocalSidecar) -> Result<(String, Vec<u8>), StatusCode> {
        self.open()?;
        let root = fs_safe::verify_root(&self.cfg, self.root, self.sentinel_stamp.as_deref())
            .map_err(|_| StatusCode::GONE)?;
        let file = fs_safe::open_regular_anchored(&root, Path::new(&sidecar.rel_path))
            .map_err(|_| StatusCode::GONE)?;
        let revision = fs_safe::stat(&file)
            .map(|s| s.revision())
            .map_err(|_| StatusCode::GONE)?;
        if revision.size_bytes != sidecar.size_bytes
            || revision.mtime_ns != sidecar.mtime_ns
            || !(1..=fs_safe::MAX_SIDECAR).contains(&revision.size_bytes)
        {
            return Err(StatusCode::CONFLICT);
        }
        let bytes =
            probe::read_at(&file, 0, revision.size_bytes as usize).map_err(|_| StatusCode::GONE)?;
        if fs_safe::stat(&file).map(|s| s.revision()).ok() != Some(revision) {
            return Err(StatusCode::CONFLICT);
        }
        self.open()?;
        let mime = crate::subtitles::mime_for_format(&sidecar.format);
        let bytes = crate::subtitles::normalize_subtitle_bytes_for_format(&bytes, mime)
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        Ok((mime.into(), bytes))
    }

    pub fn media_path(&self, tickets: &Tickets) -> String {
        format!(
            "/api/v1/local/media/{}?t={}",
            self.file.file_id,
            tickets.mint(&self.file, self.lease.epoch, VIDEO_SCOPE)
        )
    }
}

pub(crate) struct Tickets {
    key: hmac::Key,
    started: Instant,
    // Restarting rotates the signing key, invalidating all outstanding grants.
    revoked: Mutex<HashMap<[u8; 16], u64>>,
    #[cfg(test)]
    clock_offset_secs: std::sync::atomic::AtomicU64,
}

struct Grant {
    expires_at: u64,
    lease_epoch: u64,
    revision: FileRevision,
    scope: [u8; 32],
    nonce: [u8; 16],
}

impl Tickets {
    pub fn new() -> Result<Self> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|err| anyhow!("local media ticket key: {err}"))?;
        Ok(Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            started: Instant::now(),
            revoked: Mutex::default(),
            #[cfg(test)]
            clock_offset_secs: Default::default(),
        })
    }

    fn mint(&self, file: &LocalFile, lease_epoch: u64, scope: [u8; 32]) -> String {
        let mut signed = Vec::with_capacity(PAYLOAD + 64);
        signed.extend_from_slice(file.file_id.as_bytes());
        signed.extend_from_slice(&(self.now() + TICKET_TTL.as_secs()).to_be_bytes());
        signed.extend_from_slice(&lease_epoch.to_be_bytes());
        let r = file.revision;
        for value in [r.dev, r.ino, r.mtime_ns, r.size_bytes] {
            signed.extend_from_slice(&value.to_be_bytes());
        }
        signed.extend_from_slice(&scope);
        signed.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        let tag = hmac::sign(&self.key, &signed);
        signed.extend_from_slice(tag.as_ref());
        hex::encode(&signed[32..])
    }

    fn verify(&self, id: &str, query: Option<&str>) -> Option<Grant> {
        let grant = self.issued(id, query_token(query)?)?;
        (grant.expires_at > self.now()
            && !self
                .revoked
                .lock()
                .expect("revoked local tickets")
                .contains_key(&grant.nonce))
        .then_some(grant)
    }

    fn revoke(&self, id: &str, token: &str) -> Option<()> {
        let grant = self.issued(id, token)?;
        let now = self.now();
        let mut revoked = self.revoked.lock().expect("revoked local tickets");
        revoked.retain(|_, expiry| *expiry > now);
        if grant.expires_at > now {
            revoked.insert(grant.nonce, grant.expires_at);
        }
        Some(())
    }

    fn issued(&self, id: &str, token: &str) -> Option<Grant> {
        if !valid_id(id) || token.len() != (PAYLOAD + 32) * 2 {
            return None;
        }
        let mut signed = [0; 32 + PAYLOAD + 32];
        signed[..32].copy_from_slice(id.as_bytes());
        hex::decode_to_slice(token, &mut signed[32..]).ok()?;
        let (payload, tag) = signed.split_at(32 + PAYLOAD);
        hmac::verify(&self.key, payload, tag).ok()?;
        let expires_at = u64::from_be_bytes(payload[32..40].try_into().ok()?);
        let lease_epoch = u64::from_be_bytes(payload[40..48].try_into().ok()?);
        let read =
            |at| i64::from_be_bytes(payload[at..at + 8].try_into().expect("fixed ticket layout"));
        Some(Grant {
            expires_at,
            lease_epoch,
            revision: FileRevision {
                dev: read(48),
                ino: read(56),
                mtime_ns: read(64),
                size_bytes: read(72),
            },
            scope: payload[80..112].try_into().ok()?,
            nonce: payload[112..].try_into().ok()?,
        })
    }

    fn now(&self) -> u64 {
        let now = self.started.elapsed().as_secs();
        #[cfg(test)]
        let now = now
            + self
                .clock_offset_secs
                .load(std::sync::atomic::Ordering::Relaxed);
        now
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(super) fn advance_clock(&self, duration: Duration) {
        self.clock_offset_secs
            .fetch_add(duration.as_secs(), std::sync::atomic::Ordering::Relaxed);
    }
}

fn query_token(query: Option<&str>) -> Option<&str> {
    let mut pairs = query?.split('&');
    let token = pairs.next()?.strip_prefix("t=")?;
    pairs.all(|pair| pair == "companion=auto").then_some(token)
}

fn sidecar_scope(idx: usize, sidecar: &LocalSidecar) -> [u8; 32] {
    let mut hash = digest::Context::new(&digest::SHA256);
    hash.update(b"velvet local subtitles");
    hash.update(&(idx as u64).to_be_bytes());
    hash.update(&sidecar.size_bytes.to_be_bytes());
    hash.update(&sidecar.mtime_ns.to_be_bytes());
    hash.update(sidecar.rel_path.as_bytes());
    hash.finish().as_ref().try_into().expect("sha256 size")
}

pub(crate) fn subtitles_for(
    tickets: &Tickets,
    source: &LocalSource,
    sidecars: &[LocalSidecar],
    languages: &[String],
) -> Vec<ExternalSubtitle> {
    let langs = crate::subtitles::normalize_wanted_languages(languages);
    let mut matches: Vec<_> = sidecars
        .iter()
        .enumerate()
        .filter(|(_, sub)| sub.lang.as_ref().is_none_or(|lang| langs.contains(lang)))
        .collect();
    matches.sort_by_key(|(_, s)| (!s.is_default, s.forced, s.sdh));
    matches
        .into_iter()
        .map(|(idx, sub)| {
            let language = sub.lang.clone().unwrap_or_else(|| "und".into());
            let language_name = if sub.lang.is_some() {
                crate::subtitles::language_display_name(&language)
            } else {
                "Unknown language"
            }
            .to_owned();
            let mut label = format!("{language_name} · Local");
            if sub.forced {
                label.push_str(" · Forced");
            }
            if sub.sdh {
                label.push_str(" · SDH");
            }
            let id = &source.file.file_id;
            let t = tickets.mint(&source.file, source.lease.epoch, sidecar_scope(idx, sub));
            ExternalSubtitle {
                id: format!("local:{id}:{idx}"),
                provider: "local".into(),
                language,
                language_name,
                label,
                format: sub.format.clone(),
                mime_type: crate::subtitles::mime_for_format(&sub.format).into(),
                url: format!("/api/v1/local/subs/{id}/{idx}?t={t}"),
                hearing_impaired: sub.sdh,
                forced: sub.forced,
                hash_match: true,
                sync_id: None,
            }
        })
        .collect()
}

pub(crate) fn media_routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/local/media/{file_id}", get(media))
        .route("/api/v1/local/subs/{file_id}/{idx}", get(subtitle))
}

pub(crate) fn control_routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/local/libraries", get(libraries))
        .route("/api/v1/local/rescan", post(rescan))
        .route("/api/v1/local/revoke", post(revoke))
        .route("/api/v1/local/unmatched", get(unmatched))
}

async fn libraries(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<Value>, crate::http::ApiError> {
    let rows = state.db.local_libraries().await.map_err(db_error)?;
    let configs = state.local_configs();
    let items: Vec<_> = configs.iter().map(|cfg| {
        let row = rows.iter().find(|l| l.library_id == cfg.id && Path::new(&l.root_path) == cfg.path);
        let mut item = json!({
            "id": cfg.id, "name": cfg.name, "kind": cfg.kind.as_str(), "enabled": cfg.enabled,
            "removable": cfg.removable,
            "status": if !cfg.enabled { "disabled" } else { row.map_or("pending", |r| r.status.as_str()) },
            "last_scan_at": row.and_then(|r| r.last_scan_at.as_deref()), "scan_ms": row.and_then(|r| r.scan_ms),
        });
        if let Some(issue) = state.local_root_issue(&cfg.id)
            && let Some(map) = item.as_object_mut()
        {
            // Keep host filesystem paths off the OpenLan status surface; full
            // paths and detailed checks live on the setup-authenticated endpoint.
            map.insert(
                "issue".into(),
                json!({
                    "code": issue.code,
                    "message": preflight::sanitize_issue_message(&issue.code, &cfg.path),
                    "hint": preflight::sanitize_issue_hint(&issue.code),
                }),
            );
        }
        item
    }).collect();
    Ok(Json(json!({ "libraries": items })))
}

async fn rescan(state: State<Arc<BrainState>>) -> Result<Json<Value>, crate::http::ApiError> {
    state.request_local_rescan().await.map_err(db_error)?;
    libraries(state).await
}

#[derive(Deserialize)]
struct RevokeRequest {
    file_id: String,
    ticket: String,
}

async fn revoke(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<RevokeRequest>,
) -> StatusCode {
    match state
        .local
        .tickets
        .revoke(&request.file_id, &request.ticket)
    {
        Some(()) => StatusCode::NO_CONTENT,
        None => StatusCode::NOT_FOUND,
    }
}

#[derive(Deserialize)]
struct UnmatchedQuery {
    after: Option<String>,
    limit: Option<u16>,
    library_id: Option<String>,
}

async fn unmatched(
    State(state): State<Arc<BrainState>>,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<Value>, crate::http::ApiError> {
    let after = q.after.as_deref().unwrap_or_default();
    if !after.is_empty() && !valid_id(after) {
        return Err(crate::http::api_error(
            StatusCode::BAD_REQUEST,
            "invalid cursor",
        ));
    }
    let library_id = q
        .library_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(lib_id) = library_id {
        if lib_id.len() > 128 || lib_id.chars().any(char::is_control) {
            return Err(crate::http::api_error(
                StatusCode::BAD_REQUEST,
                "invalid library_id",
            ));
        }
        if state.local_config(lib_id).is_none() {
            return Ok(Json(json!({ "items": [], "next": Value::Null })));
        }
    }
    let limit = usize::from(q.limit.unwrap_or(100).clamp(1, 200));
    let files = state
        .db
        .local_unmatched(after, limit as i64 + 1, library_id)
        .await
        .map_err(db_error)?;
    let next = (files.len() > limit).then(|| files[limit - 1].file_id.clone());
    let visible: Vec<&LocalFile> = files
        .iter()
        .take(limit)
        .filter(|f| state.local_config(&f.library_id).is_some())
        .collect();
    let file_ids: Vec<&str> = visible.iter().map(|f| f.file_id.as_str()).collect();
    let units_by_file = state
        .db
        .local_units_for_files(&file_ids)
        .await
        .map_err(db_error)?;
    let mut items = Vec::with_capacity(visible.len());
    for file in visible {
        let units: Vec<_> = units_by_file
            .get(&file.file_id)
            .into_iter()
            .flatten()
            .map(
                |u| json!({"season": u.season, "episode": u.episode, "abs_episode": u.abs_episode}),
            )
            .collect();
        let (hint, candidates) = super::tmdb_lookup::unmatched_guidance(&state, file);
        items.push(json!({
            "hint": hint, "candidates": candidates,
            "media_id": format!("local:{}", file.file_id), "file_id": file.file_id, "uid": file.uid,
            "library_id": file.library_id, "title": file.title, "year": file.year, "kind": file.media_kind,
            "filename": filename(file), "size_bytes": file.revision.size_bytes,
            "units": units,
        }));
    }
    Ok(Json(json!({ "items": items, "next": next })))
}

fn db_error(err: anyhow::Error) -> crate::http::ApiError {
    tracing::warn!(error = %err, "local inventory operation failed");
    crate::http::api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "local inventory unavailable",
    )
}

async fn media(
    State(state): State<Arc<BrainState>>,
    RoutePath(id): RoutePath<String>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(grant) = state
        .local
        .tickets
        .verify(&id, query.as_deref())
        .filter(|g| g.scope == VIDEO_SCOPE)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let source = match granted_source(&state, &id, grant.revision, grant.lease_epoch).await {
        Ok(source) => source,
        Err(status) => return status.into_response(),
    };
    let range = match request_range(&headers) {
        Ok(range) => range,
        Err(_) => return proxy::unsatisfiable(Some(source.file.revision.size_bytes as u64)),
    };
    let head = method == Method::HEAD;
    let response = relay(source.clone(), range, head, None, |_| {}).await;
    // A direct TV play bypasses Watch Here planning. Keep its first byte
    // independent of the optional hash and seek index.
    if !head && response.status().is_success() {
        tokio::spawn(async move { source.background_probe(&state).await });
    }
    response
}

pub(crate) fn request_range(headers: &HeaderMap) -> Result<ByteRange, proxy::Unsatisfiable> {
    let mut headers = headers.get_all(header::RANGE).iter();
    let Some(value) = headers.next() else {
        return Ok(ByteRange::Full);
    };
    let value = value.to_str().map_err(|_| proxy::Unsatisfiable)?;
    if headers.next().is_some() || value.trim().is_empty() {
        return Err(proxy::Unsatisfiable);
    }
    proxy::parse_range(Some(value))
}

async fn granted_source(
    state: &BrainState,
    id: &str,
    revision: FileRevision,
    lease_epoch: u64,
) -> Result<Arc<LocalSource>, StatusCode> {
    let source = state
        .local_source(Some(id), None)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::GONE)?;
    if source.lease.epoch != lease_epoch || source.lease.is_revoked() {
        return Err(StatusCode::GONE);
    }
    if revision != source.file.revision {
        return Err(StatusCode::CONFLICT);
    }
    Ok(source)
}

async fn subtitle(
    State(state): State<Arc<BrainState>>,
    RoutePath((id, idx)): RoutePath<(String, String)>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(grant) = state
        .local
        .tickets
        .verify(&id, query.as_deref())
        .filter(|g| g.scope != VIDEO_SCOPE)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(idx) = idx.parse::<usize>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let source = match granted_source(&state, &id, grant.revision, grant.lease_epoch).await {
        Ok(source) => source,
        Err(status) => return status.into_response(),
    };
    let Ok(sidecars) = state.db.local_sidecars(&id).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if sidecars
        .get(idx)
        .is_none_or(|s| sidecar_scope(idx, s) != grant.scope)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let overlay = query
        .as_deref()
        .is_some_and(|q| q.split('&').any(|pair| pair == "companion=auto"));
    match load_sidecar(source, sidecars, idx, overlay, false).await {
        Ok((mime, bytes)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
        Err(status) => status.into_response(),
    }
}

pub(crate) async fn watch_subtitle(
    state: &BrainState,
    source: &Arc<LocalSource>,
    selected: &ExternalSubtitle,
) -> Option<Vec<u8>> {
    // The Watch session capability already grants access. The internally
    // minted ticket only pins the sidecar behind this ordinal across scans.
    let (path, query) = selected.url.split_once('?')?;
    let idx: usize = path.rsplit('/').next()?.parse().ok()?;
    let grant = state
        .local
        .tickets
        .issued(&source.file.file_id, query_token(Some(query))?)?;
    let sidecars = state.db.local_sidecars(&source.file.file_id).await.ok()?;
    if grant.revision != source.file.revision
        || sidecar_scope(idx, sidecars.get(idx)?) != grant.scope
    {
        return None;
    }
    load_sidecar(source.clone(), sidecars, idx, true, true)
        .await
        .ok()
        .map(|(_, bytes)| bytes)
}

async fn load_sidecar(
    source: Arc<LocalSource>,
    sidecars: Vec<LocalSidecar>,
    idx: usize,
    overlay: bool,
    webvtt: bool,
) -> Result<(String, Vec<u8>), StatusCode> {
    tokio::task::spawn_blocking(move || {
        let selected = sidecars.get(idx).ok_or(StatusCode::NOT_FOUND)?;
        let (mut mime, mut bytes) = source.read_subtitle(selected)?;
        if webvtt && mime != "text/vtt" {
            let vtt = crate::watch::hls::to_webvtt(&bytes, &mime)
                .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
            bytes = vtt.into_bytes();
            mime = "text/vtt".into();
        }
        if selected.forced || !overlay {
            return Ok((mime, bytes));
        }
        // Explicit sibling flags establish that both tracks are from this file.
        // Use the same overlap/dedup rules as the online Forced+Full overlay.
        if let Some(forced) = sidecars
            .iter()
            .find(|s| s.forced && s.lang == selected.lang)
            && let Ok((other_mime, other)) = source.read_subtitle(forced)
            && let Some((out_mime, merged)) =
                crate::subtitles::merge_local_sidecars(&mime, &bytes, &other_mime, &other)
        {
            return Ok((out_mime, merged));
        }
        Ok((mime, bytes))
    })
    .await
    .unwrap_or(Err(StatusCode::GONE))
}

/// Each response owns its file cursor. Only read on demand: a paused body
/// must check the revision again before it can give Hyper any more bytes.
struct Reader {
    _relay: tokio::sync::watch::Receiver<()>,
    file: Arc<File>,
    residency: fadvise::Residency,
    revision: FileRevision,
    lease: Arc<LibraryLease>,
    at: u64,
    end: u64,
    buffers: [Bytes; 2],
}

impl Reader {
    fn check(&self) -> io::Result<()> {
        if self.lease.is_revoked() {
            return Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "local library lease revoked",
            ));
        }
        if fs_safe::stat(&self.file)?.revision() != self.revision {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "local file revision changed",
            ));
        }
        Ok(())
    }

    fn read(mut self) -> io::Result<(Self, Bytes)> {
        let count = (self.end - self.at).min(CHUNK) as usize;
        // Hyper may retain a slice, or a consumer may collect the whole
        // body. Never wait for it or overwrite a buffer it still owns.
        let slot = self.buffers.iter().position(Bytes::is_unique);
        let mut buf = match slot {
            Some(i) => Vec::from(std::mem::take(&mut self.buffers[i])),
            None => vec![0; count],
        };
        buf.truncate(count);
        self.check()?;
        self.file.as_ref().read_exact(&mut buf)?;
        self.check()?;
        self.at += count as u64;
        self.residency.advance(self.at);
        let bytes = Bytes::from(buf);
        // Prefer an unused slot. If both are still held, release our
        // first reference and let its consumer own the allocation.
        let i = slot
            .or_else(|| self.buffers.iter().position(Bytes::is_empty))
            .unwrap_or(0);
        self.buffers[i] = bytes.clone();
        Ok((self, bytes))
    }
}

struct ReadJob {
    reader: Reader,
    reply: tokio::sync::oneshot::Sender<io::Result<(Reader, Bytes)>>,
}

/// Reuse a blocking worker while the client keeps asking for bytes.
/// The reader moves with the single outstanding request. An idle worker
/// holds no file or buffer, and exits on body drop or a pause.
#[derive(Default)]
struct Worker(Option<SyncSender<ReadJob>>);

impl Worker {
    async fn read(&mut self, reader: Reader) -> io::Result<(Reader, Bytes)> {
        let (reply, result) = tokio::sync::oneshot::channel();
        let job = ReadJob { reader, reply };
        let pending = match &self.0 {
            // A rendezvous cannot strand a job behind a timed-out reader.
            Some(tx) => tx.try_send(job).err().map(|err| match err {
                TrySendError::Full(job) | TrySendError::Disconnected(job) => job,
            }),
            None => Some(job),
        };
        if let Some(mut job) = pending {
            // Never tie up the blocking pool with slow clients. Beyond
            // this limit each job simply exits after its own read.
            static KEEP_ALIVE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
            let next = KEEP_ALIVE.try_acquire().ok().map(|permit| {
                let (tx, rx) = mpsc::sync_channel(0);
                self.0 = Some(tx);
                (permit, rx)
            });
            tokio::task::spawn_blocking(move || {
                loop {
                    if job.reply.is_closed() || job.reply.send(job.reader.read()).is_err() {
                        break;
                    }
                    let Some((_, rx)) = &next else { break };
                    let Ok(request) = rx.recv_timeout(Duration::from_millis(500)) else {
                        break;
                    };
                    job = request;
                }
            });
        }
        result
            .await
            .map_err(|_| io::Error::other("local read failed"))?
    }
}

pub(crate) async fn relay(
    source: Arc<LocalSource>,
    range: ByteRange,
    head: bool,
    ctx: Option<RelayCtx<'_>>,
    on_bytes: impl Fn(u64) + Send + Sync + 'static,
) -> Response {
    let revision = source.file.revision;
    let size = revision.size_bytes as u64;
    let (start, end) = match range {
        ByteRange::Full => (0, size),
        ByteRange::From(start) => (start, size),
        ByteRange::Span(start, end) => (start, end.saturating_add(1).min(size)),
        ByteRange::Suffix(n) => (size.saturating_sub(n), size),
    };
    if start >= end {
        return proxy::unsatisfiable(Some(size));
    }
    // The subtitle sampler asks for single chunks, players for what follows.
    let sample = ctx.as_ref().is_some_and(|ctx| ctx.supervised_reader) && end - start <= CHUNK;
    let control = ctx.map(|ctx| (ctx.shutdown, ctx.session_cancel, ctx.lease_hold));
    if control
        .as_ref()
        .is_some_and(|(shutdown, cancel, _)| *shutdown.borrow() || *cancel.borrow())
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let lease = source.lease.clone();
    let relay = source.relays.subscribe();
    let opened = tokio::task::spawn_blocking(move || {
        let mut file = source.open()?;
        let signature = probe::read_at(&file, 0, 384).map_err(|_| StatusCode::GONE)?;
        if fs_safe::stat(&file).map(|s| s.revision()).ok() != Some(revision) {
            return Err(StatusCode::CONFLICT);
        }
        let mime = match sniff(&signature) {
            crate::preflight::model::Container::Mkv => "video/x-matroska",
            crate::preflight::model::Container::Mp4 => "video/mp4",
            crate::preflight::model::Container::Avi => "video/x-msvideo",
            crate::preflight::model::Container::Ts => "video/mp2t",
            _ => return Err(StatusCode::GONE),
        };
        if !head {
            // Windows seek_read advances the cursor during sniffing.
            file.seek(SeekFrom::Start(start))
                .map_err(|_| StatusCode::GONE)?;
        }
        Ok((file, mime))
    })
    .await;
    let (file, mime) = match opened {
        Ok(Ok(result)) => result,
        Ok(Err(status)) => return status.into_response(),
        Err(_) => return StatusCode::GONE.into_response(),
    };
    let body = if head {
        Body::empty()
    } else {
        let lease_rx = lease.subscribe();
        let file = Arc::new(file);
        let reader = Reader {
            _relay: relay,
            residency: fadvise::Residency::new(&file, revision, &lease, start, sample),
            file,
            revision,
            lease: lease.clone(),
            at: start,
            end,
            buffers: Default::default(),
        };
        let chunks = futures::stream::try_unfold(
            (reader, Worker::default(), on_bytes, control, lease_rx),
            move |(reader, mut worker, on_bytes, mut control, mut lease_rx)| {
                let lease = lease.clone();
                async move {
                    if reader.at == end || lease.is_revoked() || *lease_rx.borrow() {
                        return Ok::<_, io::Error>(None);
                    }
                    let cancelled = async {
                        let Some((shutdown, cancel, _)) = &mut control else {
                            return std::future::pending::<()>().await;
                        };
                        if !*shutdown.borrow() && !*cancel.borrow() {
                            tokio::select! {
                                _ = shutdown.changed() => {},
                                _ = cancel.changed() => {},
                            }
                        }
                    };
                    let result = tokio::select! {
                        biased;
                        _ = lease_rx.changed() => return Ok(None),
                        _ = cancelled => return Ok(None),
                        result = worker.read(reader) => result,
                    };
                    if lease.is_revoked()
                        || control.as_ref().is_some_and(|(shutdown, cancel, _)| {
                            *shutdown.borrow() || *cancel.borrow()
                        })
                    {
                        return Ok(None);
                    }
                    let (reader, bytes) = result?;
                    on_bytes(bytes.len() as u64);
                    Ok(Some((bytes, (reader, worker, on_bytes, control, lease_rx))))
                }
            },
        );
        Body::from_stream(chunks)
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    proxy::private_headers(headers);
    headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(mime));
    headers.insert(
        header::ACCEPT_RANGES,
        header::HeaderValue::from_static("bytes"),
    );
    headers.insert(header::CONTENT_LENGTH, (end - start).into());
    if range != ByteRange::Full {
        headers.insert(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", end - 1)
                .parse()
                .expect("numeric range"),
        );
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    response
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[tokio::test]
async fn mkv_resume_shares_watch_cues_without_starting_a_facts_probe() {
    use super::tests::{config, state};

    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    std::fs::create_dir(&cfg.path).unwrap();
    std::fs::write(cfg.path.join(".mounted"), "").unwrap();
    let path = cfg.path.join("Film.mkv");
    let (bytes, second) = mkv::cues::resume_fixture();
    std::fs::write(&path, bytes).unwrap();
    let brain = state(&dir, cfg, false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();
    let flight = source.flight(&brain);
    let _slot = brain.local.playback_probe_slot.acquire().await.unwrap();
    let point = tokio::time::timeout(Duration::from_secs(5), source.resume_point(&brain, 65_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(point.cluster_offset, second as u64);
    assert!(!flight.attempt.initialized());
    assert!(!flight.background.initialized());

    let shared = flight.cues.get().unwrap().as_ref().unwrap();
    let other = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();
    let (_, watch) = other.probe_for_watch(&brain).await.unwrap();
    assert!(Arc::ptr_eq(shared, &watch.unwrap()));
    let earlier = other.resume_point(&brain, 1_000).await.unwrap();
    assert!(earlier.cluster_offset < point.cluster_offset);
    std::fs::write(&path, b"changed revision").unwrap();
    assert!(other.resume_point(&brain, 65_000).await.is_none());
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[tokio::test]
async fn direct_ranges_probe_a_truncated_mkv_only_once() {
    use super::tests::{config, state};

    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    std::fs::create_dir(&cfg.path).unwrap();
    std::fs::write(cfg.path.join(".mounted"), "").unwrap();
    let mut bytes = crate::preflight::mkv::local_fixture(true);
    bytes.truncate(fs_safe::MIN_VIDEO as usize); // inside the first Cluster, before Cues
    std::fs::write(cfg.path.join("Film.mkv"), bytes).unwrap();
    let brain = state(&dir, cfg, false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();

    let first = source.flight(&brain);
    source.background_probe(&brain).await;
    let report = &first.attempt.get().unwrap().report;
    assert_eq!(report.facts.cues, CuesState::Unknown);
    assert!(report.os_file_hash.is_some());
    drop(first);

    // A new flight cannot reuse the in-memory report. The persisted
    // attempt should make the range skip disk I/O and the facts write.
    let next = source.flight(&brain);
    source.background_probe(&brain).await;
    assert!(next.background.initialized());
    assert!(!next.attempt.initialized());
    let status = brain.db.local_probe_status(&file).await.unwrap().unwrap();
    assert_ne!(status.evidence.unwrap() & EVIDENCE_LOCAL_EXTENDED, 0);
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[tokio::test]
async fn direct_ranges_remember_a_rejected_mp4_but_retry_io_errors() {
    use super::tests::{config, state};
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let mut bytes = crate::preflight::mp4::local_fixture();
    let moov = bytes.windows(4).position(|w| w == b"moov").unwrap();
    bytes.truncate(moov + 2); // header is visible only after the head probe
    let path = cfg.path.join("Film.mp4");
    fs::write(&path, &bytes).unwrap();
    let brain = state(&dir, cfg, false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();
    let status = async || brain.db.local_probe_status(&file).await.unwrap().unwrap();

    let away = dir.path().join("away");
    fs::rename(&path, &away).unwrap();
    source.background_probe(&brain).await;
    assert!(status().await.os_hash.is_none());
    fs::rename(away, path).unwrap();

    let first = source.flight(&brain);
    source.background_probe(&brain).await;
    assert!(!first.attempt.get().unwrap().parsed);
    assert!(source.probe_for_watch(&brain).await.is_none());
    let saved = status().await;
    assert_eq!(saved.container.as_deref(), Some("mp4"));
    assert_eq!(saved.evidence, Some(EVIDENCE_LOCAL_EXTENDED));
    assert_eq!(
        saved.os_hash,
        crate::preflight::oshash::opensubtitles_hash(&bytes, &bytes, bytes.len() as u64)
    );
    drop(first);

    let next = source.flight(&brain);
    source.background_probe(&brain).await;
    assert!(!next.attempt.initialized());
}
