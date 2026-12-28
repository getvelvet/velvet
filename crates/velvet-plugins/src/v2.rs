//! `velvet:provider@0.2.0` host support: call modes, per-call request
//! metering under prepaid allowances, the v2 `http` import, and the typed
//! debrid results the brain consumes.
//!
//! The v1 host import and its policy are untouched; v2 shares only the
//! pure policy helpers (allowlist, SSRF guards, injection shapes, redaction).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::bindings::v2::{wit_debrid as d2, wit_http as h2, wit_scraper as s2, wit_types as t2};
use crate::bindings::wit_types as t1;
use crate::target::ScrapeTarget;
use crate::transport::{MAX_RESPONSE_BYTES, OutboundRequest};
use crate::{
    DEFAULT_FETCH_TIMEOUT, MAX_FETCH_TIMEOUT, MAX_FETCHES_PER_CALL, MAX_REQUEST_BODY, PluginState,
    policy,
};

/// Per-call hostcall-lift allowance for v2 stores: Wasmtime charges every
/// lifted list (native element size) and string (encoded guest bytes)
/// against it before allocating, for import arguments and export results
/// alike. v1 stores keep Wasmtime's 128 MiB default.
pub(crate) const V2_LIFT_ALLOWANCE: usize = 4 << 20;
/// Inventory files kept per `inspect` answer.
pub const MAX_INVENTORY_FILES: usize = 2048;
/// Hashes kept per `account-hashes` page.
pub const MAX_ACCOUNT_HASHES_PER_PAGE: usize = 1000;
/// Longest `account-ref` kept.
const MAX_ACCOUNT_REF_BYTES: usize = 128;
/// Longest guest cursor kept.
pub(crate) const MAX_GUEST_CURSOR_BYTES: usize = 1024;
/// Longest provider file id kept.
const MAX_PROVIDER_FILE_ID_BYTES: usize = 4096;
/// Longest `upstream` error text kept.
const MAX_UPSTREAM_ERROR_BYTES: usize = 512;
/// `Retry-After` bounds.
const MIN_RETRY_AFTER: Duration = Duration::from_secs(1);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(600);

/// Which provider ABI a component implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Abi {
    V1,
    V2,
}

impl Abi {
    pub fn as_str(self) -> &'static str {
        match self {
            Abi::V1 => "0.1",
            Abi::V2 => "0.2",
        }
    }
}

/// What a guest call may do on the network. Fixed when its `Store` is
/// created, before the component is instantiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallMode {
    /// `meta` and capability probes at load: no network at all.
    Init,
    /// Evidence and scrape calls (and every v1 call).
    Standard,
    /// `check-cache`, `inspect`, `account-hashes`: GET/HEAD only, no body,
    /// credentialed requests limited to the read-only route table.
    ReadOnly,
    /// `resolve`: the only call that may mutate a debrid account.
    Mutating,
    /// Exact playback may sign a link using an existing cloud record.
    ExistingPlayback,
}

/// The `op-tag` names, in WIT order.
pub const OP_NAMES: [&str; 13] = [
    "lookup",
    "search",
    "read-lens",
    "credits",
    "relations",
    "changes",
    "cache-check",
    "inventory",
    "account",
    "resolve",
    "unrestrict",
    "cleanup",
    "other",
];

fn op_index(op: h2::OpTag) -> usize {
    match op {
        h2::OpTag::Lookup => 0,
        h2::OpTag::Search => 1,
        h2::OpTag::ReadLens => 2,
        h2::OpTag::Credits => 3,
        h2::OpTag::Relations => 4,
        h2::OpTag::Changes => 5,
        h2::OpTag::CacheCheck => 6,
        h2::OpTag::Inventory => 7,
        h2::OpTag::Account => 8,
        h2::OpTag::Resolve => 9,
        h2::OpTag::Unrestrict => 10,
        h2::OpTag::Cleanup => 11,
        h2::OpTag::Other => 12,
    }
}

/// Host evidence survives guests that turn errors into an empty success.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FetchFailure {
    Timeout,
    Transport,
    Malformed,
    Http(u16),
    Busy,
    Policy,
}

pub trait HealthObserver: Send + Sync + std::fmt::Debug {
    fn revision(&self, id: &str) -> u64;
    fn public_response(&self);
    /// Check the selection's health generation with `PluginHost::guard_health_generation`
    /// before publishing a sample. It includes catalog and evidence reloads.
    fn completed(
        &self,
        id: &str,
        health_generation: u64,
        revision: u64,
        meter: MeterSnapshot,
        elapsed: Duration,
        public: bool,
    );
}

/// Upstream request counters for one guest call. Atomic and shared, so the
/// counts survive a trap or a cancelled call.
#[derive(Debug, Default)]
pub struct CallMeter {
    pub(crate) cache_check: std::sync::atomic::AtomicBool,
    pub(crate) observer: std::sync::OnceLock<(Arc<dyn HealthObserver>, u64, u64)>,
    unavailable: std::sync::atomic::AtomicBool,
    failure: std::sync::Mutex<Option<FetchFailure>>,
    guest: std::sync::OnceLock<DebridFailure>,
    status: AtomicU32,
    started: std::sync::OnceLock<tokio::time::Instant>,
    requests: AtomicU32,
    refused: AtomicU32,
    not_modified: AtomicU32,
    by_op: [AtomicU32; 13],
    /// Longest `Retry-After` (seconds) on a 429/503 answer; 0 when none.
    retry_after: AtomicU32,
    /// A 429, or a 503 asking for a wait, was received.
    rate_limited: std::sync::atomic::AtomicBool,
    monthly_limit: std::sync::atomic::AtomicBool,
    /// ExistingPlayback mode blocked a mutating fallback (e.g. `addMagnet`).
    mutation_blocked: std::sync::atomic::AtomicBool,
    /// Account records this call created (see [`policy::CREATED_RECORDS`]).
    created: std::sync::Mutex<Vec<String>>,
    /// Confirmed, still-undeleted TorBox records from this resolve.
    torbox_created: std::sync::Mutex<Vec<u64>>,
}

#[test]
fn cache_check_observes_invalid_body_even_when_guest_answers_unknown() {
    let meter = CallMeter::default();
    meter.cache_check.store(true, Ordering::Relaxed);
    meter.dispatched_untagged();
    meter.body(200, br#"{"result":[]}"#, false, false);
    assert_eq!(meter.snapshot().failure, None);
    meter.body(200, b"<html>", false, false);
    assert_eq!(meter.snapshot().failure, Some(FetchFailure::Malformed));
    meter.observe(429, &[("retry-after".into(), "72".into())]);
    assert_eq!(meter.snapshot().retry_after, Some(Duration::from_secs(72)));
    assert_eq!(meter.snapshot().requests, 1);
}

#[test]
fn disabled_rd_endpoint_is_not_an_auth_failure_and_redirects_cannot_supply_cache_truth() {
    let rd = CallMeter::default();
    rd.cache_check.store(true, Ordering::Relaxed);
    rd.observe(403, &[]);
    rd.body(
        403,
        br#"{"error":"disabled_endpoint","error_code":37}"#,
        true,
        true,
    );
    assert!(rd.snapshot().unavailable);
    assert_eq!(rd.snapshot().failure, None);
    for answer in [Ok(vec![]), Err(DebridFailure::AuthFailed)] {
        assert_eq!(
            super::normalize_cache_answer(answer, rd.snapshot(), 2),
            Ok(vec![CacheAnswer::Unknown; 2])
        );
    }

    for status in [302, 401, 402, 403, 500] {
        let check = CallMeter::default();
        check.cache_check.store(true, Ordering::Relaxed);
        check.observe(status, &[]);
        check.body(status, br#"{"error":"bad_token"}"#, true, true);
        assert_eq!(check.snapshot().failure, Some(FetchFailure::Http(status)));
        assert!(!check.snapshot().unavailable);
    }
    let anilist = CallMeter::default();
    for status in [404, 410, 200] {
        anilist.observe(status, &[]);
        assert_eq!(anilist.snapshot().failure, None);
    }
}

#[test]
fn a_guest_rejection_replaces_an_http_success_before_publication() {
    #[derive(Default, Debug)]
    struct Samples(std::sync::Mutex<Vec<MeterSnapshot>>);
    impl HealthObserver for Samples {
        fn revision(&self, _: &str) -> u64 {
            1
        }
        fn public_response(&self) {}
        fn completed(&self, _: &str, _: u64, _: u64, sample: MeterSnapshot, _: Duration, _: bool) {
            self.0.lock().unwrap().push(sample);
        }
    }
    let samples = Arc::new(Samples::default());
    for err in [
        DebridFailure::AuthFailed,
        DebridFailure::RateLimited {
            retry_after: Some(Duration::from_secs(18)),
        },
    ] {
        let meter = CallMeter::default();
        meter.observer.set((samples.clone(), 1, 1)).unwrap();
        meter.dispatched_untagged();
        meter.observe(200, &[]);
        meter.guest_failure(&err);
        meter.finish("torbox", true);
    }
    for err in [
        DebridFailure::Upstream("torrent refused".into()),
        DebridFailure::Host("unavailable file".into()),
    ] {
        let meter = CallMeter::default();
        meter.observer.set((samples.clone(), 1, 1)).unwrap();
        meter.dispatched_untagged();
        meter.observe(404, &[]);
        meter.guest_failure(&err);
        meter.finish("torbox", true);
    }
    let seen = samples.0.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].failure, Some(FetchFailure::Http(401)));
    assert!(seen[1].rate_limited);
    assert_eq!(seen[1].retry_after, Some(Duration::from_secs(18)));
}

impl CallMeter {
    pub(crate) fn begin(&self) {
        self.started.get_or_init(tokio::time::Instant::now);
    }
    pub(crate) fn fail(&self, reason: FetchFailure) {
        self.failure.lock().unwrap().get_or_insert(reason);
    }
    pub(crate) fn finish(&self, id: &str, public: bool) {
        if let Some((observer, generation, revision)) = self.observer.get() {
            let elapsed = self.started.get().map(|t| t.elapsed()).unwrap_or_default();
            let mut sample = self.snapshot();
            // Preserve the transport meter for cache and playback decisions.
            // Fold guest evidence only into the single passive health sample.
            match self.guest.get() {
                Some(DebridFailure::AuthFailed) => sample.failure = Some(FetchFailure::Http(401)),
                Some(DebridFailure::RateLimited { retry_after }) => {
                    sample.rate_limited = true;
                    sample.retry_after = sample.retry_after.or(*retry_after);
                }
                // Generic refusals can describe a single torrent. Without
                // transport evidence they say nothing about provider health.
                Some(DebridFailure::Upstream(_) | DebridFailure::Host(_))
                    if sample.failure.is_none()
                        && !sample.rate_limited
                        && !sample.monthly_limit =>
                {
                    return;
                }
                _ => {}
            }
            observer.completed(id, *generation, *revision, sample, elapsed, public);
        }
    }
    pub(crate) fn guest_failure(&self, error: &DebridFailure) {
        let _ = self.guest.set(error.clone());
    }

    pub(crate) fn body(&self, status: u16, body: &[u8], json: bool, rd_availability: bool) {
        // The transport observes headers before the body. Only this removed
        // endpoint can turn a cache-check 403 into a capability miss.
        if self.cache_check.load(Ordering::Relaxed) && status == 403 {
            if rd_availability
                && serde_json::from_slice::<serde_json::Value>(body)
                    .is_ok_and(|v| v["error_code"] == 37 || v["error"] == "disabled_endpoint")
            {
                self.unavailable.store(true, Ordering::Relaxed);
            } else {
                self.fail(FetchFailure::Http(status));
            }
        }
        if (json || self.cache_check.load(Ordering::Relaxed))
            && (200..=299).contains(&status)
            && (!matches!(
                body.iter().find(|b| !b.is_ascii_whitespace()),
                Some(b'{' | b'[')
            ) || serde_json::from_slice::<serde::de::IgnoredAny>(body).is_err())
        {
            self.fail(FetchFailure::Malformed);
        }
    }
    fn dispatched(&self, op: usize) {
        self.begin();
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.by_op[op].fetch_add(1, Ordering::Relaxed);
    }

    /// An answer's rate-limit signals: a 429, or a 503 with `Retry-After`
    /// (whose delta-seconds wait is kept, the longest one winning).
    pub(crate) fn observe(&self, status: u16, headers: &[(String, String)]) {
        self.status.store(status as u32, Ordering::Relaxed);
        let cache = self.cache_check.load(Ordering::Relaxed);
        if matches!(status, 401 | 402 | 429 | 500..=599)
            || (!cache && status == 403)
            || (cache && !(200..300).contains(&status) && !matches!(status, 403 | 404 | 410))
        {
            self.fail(FetchFailure::Http(status));
        }
        if !matches!(status, 429 | 503) {
            return;
        }
        let wait = policy::retry_after_secs(headers);
        if let Some(secs) = wait {
            self.retry_after.fetch_max(secs, Ordering::Relaxed);
        }
        if status == 429 || wait.is_some() {
            self.rate_limited.store(true, Ordering::Relaxed);
        }
    }

    fn record_created(&self, id: String) {
        let mut created = self.created.lock().unwrap_or_else(|e| e.into_inner());
        if created.len() < 8 {
            created.push(id);
        }
    }

    pub(crate) fn has_torbox_created(&self) -> bool {
        !self
            .torbox_created
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    fn created(&self, id: &str) -> bool {
        self.created
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|c| c == id)
    }

    /// A v1 request reached the transport (v1 has no op tags).
    pub(crate) fn dispatched_untagged(&self) {
        self.dispatched(if self.cache_check.load(Ordering::Relaxed) {
            op_index(h2::OpTag::CacheCheck)
        } else {
            OP_NAMES.len() - 1
        });
    }

    pub(crate) fn dispatched_search(&self) {
        self.dispatched(op_index(h2::OpTag::Search));
    }

    pub(crate) fn refuse(&self) {
        self.refused.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn requests(&self) -> u32 {
        self.requests.load(Ordering::Relaxed)
    }

    /// The upstream's own backoff, read host-side from the answers this call
    /// received, so a guest that reports `rate-limited(none)` still carries
    /// the wait without parsing headers itself.
    /// Clamped to the backoff bounds (1 s ..= 10 min): an upstream asking
    /// for a day never locks a provider out for that long.
    pub(crate) fn retry_after(&self) -> Option<Duration> {
        match self.retry_after.load(Ordering::Relaxed) {
            0 => None,
            secs => Some(Duration::from_secs(secs as u64).clamp(MIN_RETRY_AFTER, MAX_RETRY_AFTER)),
        }
    }

    pub fn snapshot(&self) -> MeterSnapshot {
        MeterSnapshot {
            unavailable: self.unavailable.load(Ordering::Relaxed),
            failure: *self.failure.lock().unwrap(),
            status: self.status.load(Ordering::Relaxed) as u16,
            requests: self.requests.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            not_modified: self.not_modified.load(Ordering::Relaxed),
            by_op: std::array::from_fn(|i| self.by_op[i].load(Ordering::Relaxed)),
            retry_after: self.retry_after(),
            rate_limited: self.rate_limited.load(Ordering::Relaxed),
            monthly_limit: self.monthly_limit.load(Ordering::Relaxed),
            mutation_blocked: self.mutation_blocked.load(Ordering::Relaxed),
        }
    }
}

/// What one guest call did upstream: requests dispatched (by `op-tag`, see
/// [`OP_NAMES`]), requests the host refused (policy, allowance), and
/// `304 Not Modified` answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MeterSnapshot {
    /// The provider explicitly disabled this cache endpoint.
    pub unavailable: bool,
    pub failure: Option<FetchFailure>,
    pub status: u16,
    pub requests: u32,
    pub refused: u32,
    pub not_modified: u32,
    pub by_op: [u32; 13],
    /// Longest `Retry-After` the upstream sent on a 429/503 during the call.
    pub retry_after: Option<Duration>,
    /// The upstream rate-limited the call (a 429, or a 503 with
    /// `Retry-After`), whatever the guest reported: a backoff signal even
    /// when the call returned partial answers.
    pub rate_limited: bool,
    /// TorBox reported that the account exhausted its monthly allowance.
    pub monthly_limit: bool,
    /// ExistingPlayback mode refused an account-mutating fallback.
    pub mutation_blocked: bool,
}

impl MeterSnapshot {
    /// Add another call's counts (a resolve that tried several providers).
    pub fn absorb(&mut self, other: &MeterSnapshot) {
        self.unavailable |= other.unavailable;
        self.failure = self.failure.or(other.failure);
        self.status = self.status.max(other.status);
        self.requests += other.requests;
        self.refused += other.refused;
        self.not_modified += other.not_modified;
        for (mine, theirs) in self.by_op.iter_mut().zip(other.by_op) {
            *mine += theirs;
        }
        self.retry_after = self.retry_after.max(other.retry_after);
        self.rate_limited |= other.rate_limited;
        self.monthly_limit |= other.monthly_limit;
        self.mutation_blocked |= other.mutation_blocked;
    }

    /// Requests dispatched with this op name.
    pub fn op(&self, name: &str) -> u32 {
        OP_NAMES
            .iter()
            .position(|n| *n == name)
            .map_or(0, |i| self.by_op[i])
    }
}

/// A credential-bearing TorBox CDN download link captured at the host
/// boundary before response scrubbing. The Wasm guest receives only
/// `stand_in` (where `token=<api_key>` is replaced with a 128-bit random
/// nonce); the host unseals `real` only on an exact byte-for-byte match
/// during this same resolve call.
#[derive(Clone)]
pub(crate) struct SealedTorBoxLink {
    pub(crate) stand_in: String,
    pub(crate) nonce: String,
    pub(crate) real: url::Url,
    pub(crate) file_id: Option<String>,
    pub(crate) account_generation: u64,
}

impl std::fmt::Debug for SealedTorBoxLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedTorBoxLink")
            .field("host", &self.real.host_str())
            .field("file_id", &self.file_id)
            .field("account_generation", &self.account_generation)
            .finish_non_exhaustive()
    }
}

/// The network contract of one guest call.
#[derive(Debug, Clone)]
pub(crate) struct CallContext {
    pub(crate) mode: CallMode,
    /// Prepaid upstream requests (debrid calls); `None` keeps the plain
    /// per-call fetch budget.
    pub(crate) allowance: Option<u32>,
    pub(crate) meter: Arc<CallMeter>,
    pub(crate) torbox_cleanup: Option<Arc<TorBoxCleanup>>,
    pub(crate) sealed_torbox_links: Arc<std::sync::Mutex<Vec<SealedTorBoxLink>>>,
}

impl CallContext {
    pub(crate) fn v1() -> Self {
        Self {
            mode: CallMode::Standard,
            allowance: None,
            meter: Arc::default(),
            torbox_cleanup: None,
            sealed_torbox_links: Arc::default(),
        }
    }

    pub(crate) fn v2(mode: CallMode, allowance: Option<u32>) -> Self {
        Self {
            mode,
            allowance,
            meter: Arc::default(),
            torbox_cleanup: None,
            sealed_torbox_links: Arc::default(),
        }
    }
}

/// The resolve and its last TorBox mutation share this guard. If the resolve
/// is dropped during a create, the bounded request can still return the ID
/// and the last owner cleans it up. The credential snapshot never changes.
pub(crate) struct TorBoxCleanup {
    ctx: Arc<crate::HostContext>,
    meter: Arc<CallMeter>,
    runtime: tokio::runtime::Handle,
    keep: std::sync::atomic::AtomicBool,
    cleanup_started: std::sync::atomic::AtomicBool,
    settled: Arc<tokio::sync::watch::Sender<bool>>,
}

impl std::fmt::Debug for TorBoxCleanup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TorBoxCleanup").finish_non_exhaustive()
    }
}

impl TorBoxCleanup {
    pub(crate) fn arm(state: &mut PluginState) -> Arc<Self> {
        let (settled, _) = tokio::sync::watch::channel(false);
        let cleanup = Arc::new(Self {
            ctx: state.ctx.clone(),
            meter: state.call.meter.clone(),
            runtime: tokio::runtime::Handle::current(),
            keep: false.into(),
            cleanup_started: false.into(),
            settled: Arc::new(settled),
        });
        state.call.torbox_cleanup = Some(cleanup.clone());
        cleanup
    }

    pub(crate) fn keep(&self) {
        self.keep.store(true, Ordering::Release);
        let _ = self.settled.send(true);
    }

    pub(crate) fn settled_rx(&self) -> tokio::sync::watch::Receiver<bool> {
        self.settled.subscribe()
    }

    /// Start the detached bounded TorBox delete at most once. The detached task
    /// alone signals `settled` on completion, so dropping the awaiting future
    /// mid-cleanup can never cancel the delete or signal `settled` early.
    fn start_cleanup(&self) {
        if self.keep.load(Ordering::Acquire) {
            let _ = self.settled.send(true);
            return;
        }
        if self.cleanup_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let ids = std::mem::take(
            &mut *self
                .meter
                .torbox_created
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if ids.is_empty() {
            let _ = self.settled.send(true);
            return;
        }
        let ctx = self.ctx.clone();
        let settled = self.settled.clone();
        self.runtime.spawn(async move {
            struct SettleOnDrop(Arc<tokio::sync::watch::Sender<bool>>);
            impl Drop for SettleOnDrop {
                fn drop(&mut self) {
                    let _ = self.0.send(true);
                }
            }
            let _done = SettleOnDrop(settled);
            delete_torbox_ids(&ctx, ids).await;
        });
    }

    /// Trigger detached cleanup and wait until it finishes before returning.
    /// Cancel-safe: dropping this future leaves the detached delete running and
    /// keeps `settled == false` until the delete completes.
    pub(crate) async fn cleanup_now(&self) {
        let mut rx = self.settled_rx();
        self.start_cleanup();
        let _ = rx.wait_for(|&done| done).await;
    }
}

async fn delete_torbox_ids(ctx: &crate::HostContext, ids: Vec<u64>) {
    let Ok(mut url) = policy::authorize_url(
        &format!("https://api.torbox.app{}", policy::TORBOX_CONTROL),
        &["api.torbox.app".to_owned()],
    ) else {
        return;
    };
    let Ok(injections) = policy::credential_injections_v2(
        "torbox",
        "POST",
        &url,
        "torbox",
        &["debrid".to_owned()],
        false,
        &ctx.secrets,
    ) else {
        return;
    };
    let mut headers = vec![("content-type".into(), "application/json".into())];
    policy::apply_injections(&mut url, &mut headers, injections);
    for id in ids {
        let request = OutboundRequest {
            method: "POST".into(),
            url: url.clone(),
            headers: headers.clone(),
            body: Some(
                serde_json::json!({"torrent_id": id, "operation": "delete"})
                    .to_string()
                    .into_bytes(),
            ),
            timeout: Duration::from_millis(1500),
        };
        if !send_bounded(ctx, request)
            .await
            .is_ok_and(|response| torbox_success(&response).is_some())
        {
            tracing::warn!(
                "TorBox could not confirm cleanup of a torrent created by an unsuccessful resolve"
            );
        }
    }
}

impl Drop for TorBoxCleanup {
    fn drop(&mut self) {
        self.start_cleanup();
    }
}

fn torbox_success(response: &crate::OutboundResponse) -> Option<serde_json::Value> {
    if !(200..300).contains(&response.status) || response.body.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    let body: serde_json::Value = serde_json::from_slice(&response.body).ok()?;
    (body["success"].as_bool() == Some(true)).then_some(body)
}

async fn send_bounded(
    ctx: &crate::HostContext,
    request: OutboundRequest,
) -> Result<crate::OutboundResponse, String> {
    let timeout = request.timeout;
    match tokio::time::timeout(
        timeout + crate::transport::TRANSPORT_GRACE,
        ctx.transport.send_no_redirect(request),
    )
    .await
    {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(err)) => {
            crate::transport::fetch_failure(FetchFailure::Transport);
            Err(policy::redact_str(&err, &ctx.redactions))
        }
        Err(_) => {
            crate::transport::fetch_failure(FetchFailure::Timeout);
            Err(format!(
                "request timed out after {} ms",
                timeout.as_millis()
            ))
        }
    }
}

fn method_str(method: h2::Method) -> &'static str {
    match method {
        h2::Method::Get => "GET",
        h2::Method::Head => "HEAD",
        h2::Method::Post => "POST",
        h2::Method::Put => "PUT",
        h2::Method::Patch => "PATCH",
        h2::Method::Delete => "DELETE",
    }
}

impl h2::Host for PluginState {
    async fn fetch(&mut self, req: h2::Request) -> Result<h2::Response, String> {
        fetch(self, req).await
    }
}

impl crate::bindings::v2::wit_types::Host for PluginState {}

/// The `velvet:provider/http@0.2.0` import. Every request is authorized in
/// full (allowlist, SSRF guards, mode, headers, conditionals, slot grant,
/// route table), admitted against the call's prepaid allowance, sent with
/// no redirect following and no automatic retry, and redacted on the way
/// back. Refusals never reach the network and are counted.
async fn fetch(state: &mut PluginState, req: h2::Request) -> Result<h2::Response, String> {
    let meter = state.call.meter.clone();
    let refuse = |msg: String| {
        meter.refuse();
        Err(msg)
    };
    state.fetches += 1;
    if state.fetches > MAX_FETCHES_PER_CALL {
        return refuse(format!(
            "fetch budget of {MAX_FETCHES_PER_CALL} requests per call exhausted"
        ));
    }
    if state.call.mode == CallMode::Init {
        return refuse("network access is not available while a plugin initializes".into());
    }
    if state.radar.is_some() {
        return crate::radar::fetch_v2(state, req).await;
    }
    let op = op_index(req.op);
    let mut url = match policy::authorize_url(&req.url, &state.allowed_hosts) {
        Ok(url) => url,
        Err(e) => return refuse(e),
    };
    let method = method_str(req.method);
    let read = matches!(method, "GET" | "HEAD");
    let read_only = state.call.mode == CallMode::ReadOnly;
    if read_only && (!read || req.body.is_some()) {
        return refuse(
            "read-only call: only GET/HEAD requests without a body are permitted".into(),
        );
    }
    if req
        .body
        .as_ref()
        .is_some_and(|b| b.len() > MAX_REQUEST_BODY)
    {
        return refuse("request body too large".into());
    }
    let mut headers =
        policy::v2_headers(req.headers.into_iter().map(|h| (h.name, h.value)).collect());
    // Only a validator makes a request conditional: an empty `conditional`
    // is ignored, so a 304 can never be reported for an unconditional GET.
    let conditional = req
        .conditional
        .as_ref()
        .is_some_and(|c| c.if_none_match.is_some() || c.if_modified_since.is_some());
    if let Some(c) = req.conditional.filter(|_| conditional) {
        if !read {
            return refuse("conditional requests must be GET or HEAD".into());
        }
        if let Some(value) = c.if_none_match {
            if !policy::valid_entity_tags(&value) {
                return refuse("invalid if-none-match validator".into());
            }
            headers.push(("if-none-match".into(), value));
        }
        if let Some(value) = c.if_modified_since {
            if !policy::valid_http_date(&value) {
                return refuse("invalid if-modified-since date".into());
            }
            headers.push(("if-modified-since".into(), value));
        }
    }
    if state.call.mode == CallMode::ExistingPlayback
        && !policy::existing_playback_route(req.auth_slot.as_deref(), method, &url)
    {
        state
            .call
            .meter
            .mutation_blocked
            .store(true, Ordering::Relaxed);
        return refuse("existing playback: account mutation is not permitted".into());
    }
    if let Some(slot) = req.auth_slot.as_deref() {
        let injections = match policy::credential_injections_v2(
            slot,
            method,
            &url,
            &state.plugin_id,
            &state.roles,
            read_only,
            &state.ctx.secrets,
        ) {
            Ok(injections) => injections,
            Err(e) => return refuse(e),
        };
        policy::apply_injections(&mut url, &mut headers, injections);
    }
    // After an upstream rate limit, a call sends nothing more except the
    // cleanup of what it already added: an authenticated DELETE (route
    // table above) in a mutating call, of a record this very call created.
    // The remaining work waits for the backoff (answers read are kept).
    let slot = req.auth_slot.as_deref();
    let torbox_delete =
        (slot == Some("torbox") && method == "POST" && url.path() == policy::TORBOX_CONTROL)
            .then(|| torbox_delete_id(req.body.as_deref()))
            .flatten();
    let cleanup = state.call.mode == CallMode::Mutating
        && slot.is_some_and(|slot| {
            policy::CREATED_RECORDS.iter().any(|record| {
                if slot != record.slot {
                    return false;
                }
                match record.delete {
                    policy::DeleteRecord::PathPrefix(prefix) => {
                        method == "DELETE"
                            && url
                                .path()
                                .strip_prefix(prefix)
                                .is_some_and(|id| meter.created(id))
                    }
                    policy::DeleteRecord::TorBoxControl => torbox_delete.is_some_and(|id| {
                        meter
                            .torbox_created
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains(&id)
                    }),
                }
            })
        });
    let torbox_create = slot == Some("torbox") && url.path() == policy::TORBOX_CREATE;
    if slot == Some("torbox") {
        if url.path() == policy::TORBOX_CONTROL && !cleanup {
            return refuse("TorBox cleanup can only delete a torrent created by this call".into());
        }
        if torbox_create && !policy::torbox_create_is_cache_only(&headers, req.body.as_deref()) {
            return refuse("TorBox create requires a cache-only magnet".into());
        }
    }
    if meter.rate_limited.load(Ordering::Relaxed) && !cleanup {
        return refuse("rate limited by the upstream: no further requests in this call".into());
    }
    // Admission: one dispatch spends one prepaid request.
    if let Some(limit) = state.call.allowance
        && meter.requests() >= limit
    {
        return refuse(format!("debrid request allowance of {limit} exhausted"));
    }
    meter.dispatched(op);
    let timeout = match req.timeout_ms {
        0 => DEFAULT_FETCH_TIMEOUT,
        ms => Duration::from_millis(ms as u64).min(MAX_FETCH_TIMEOUT),
    };
    tracing::debug!(plugin = %state.plugin_id, method, op = OP_NAMES[op], host = url.host_str().unwrap_or(""), "plugin fetch (v2)");
    let url_path = url.path().to_string();
    let torbox_file_id = (slot == Some("torbox") && url_path == policy::TORBOX_LINK)
        .then(|| {
            url.query_pairs()
                .find(|(k, _)| k == "file_id")
                .map(|(_, v)| v.into_owned())
        })
        .flatten();
    let outbound = OutboundRequest {
        method: method.to_string(),
        url,
        headers,
        body: req.body,
        timeout,
    };
    let needles = &state.ctx.redactions;
    // The transport enforces `timeout` itself and, for a 429/503, returns
    // status and headers even when the body stalls past it; the outer guard
    // only backs that up, so it never cuts the rate-limit signal short.
    let resp = if (torbox_create || torbox_delete.is_some())
        && let Some(guard) = state.call.torbox_cleanup.clone()
    {
        let meter = meter.clone();
        tokio::spawn(async move {
            let response = crate::transport::RESPONSE_OBSERVER
                .scope(meter.clone(), send_bounded(&guard.ctx, outbound))
                .await?;
            if let Some(body) = torbox_success(&response) {
                let mut ids = meter
                    .torbox_created
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(id) = torbox_delete {
                    ids.retain(|created| *created != id);
                } else if let Some(id) = body
                    .pointer("/data/torrent_id")
                    .and_then(serde_json::Value::as_u64)
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
            Ok::<_, String>(response)
        })
        .await
        .map_err(|_| "TorBox mutation task failed".to_string())??
    } else {
        crate::transport::RESPONSE_OBSERVER
            .scope(meter.clone(), send_bounded(&state.ctx, outbound))
            .await?
    };
    if resp.body.len() > MAX_RESPONSE_BYTES {
        return Err(format!("response exceeds {MAX_RESPONSE_BYTES} bytes"));
    }
    // Literal, form-encoded and escaped spellings of every secret are
    // scrubbed before anything is lowered into guest memory; validators are
    // read from the scrubbed headers only.
    let encoded = &state.ctx.secret_values;
    let headers: Vec<(String, String)> = resp
        .headers
        .into_iter()
        .map(|(name, value)| {
            let name = policy::redact_encoded_string(policy::redact_string(name, needles), encoded);
            let value =
                policy::redact_encoded_string(policy::redact_string(value, needles), encoded);
            (name, value)
        })
        .collect();
    meter.observe(resp.status, &headers);
    meter.body(
        resp.status,
        &resp.body,
        op == op_index(h2::OpTag::CacheCheck),
        slot == Some("realdebrid")
            && url_path.starts_with("/rest/1.0/torrents/instantAvailability/"),
    );
    let created_by = (200..300).contains(&resp.status) && method == "POST";
    let creating = slot.and_then(|slot| {
        policy::CREATED_RECORDS
            .iter()
            .find(|r| created_by && r.slot == slot && url_path == r.create_path)
    });
    let mut resp_body = resp.body;
    if slot == Some("torbox") {
        let mut answer = serde_json::from_slice::<serde_json::Value>(&resp_body).ok();
        if let Some(code) = answer.as_ref().and_then(|a| a["error"].as_str())
            && matches!(code, "ACTIVE_LIMIT" | "COOLDOWN_LIMIT" | "MONTHLY_LIMIT")
        {
            meter.rate_limited.store(true, Ordering::Relaxed);
            if code == "MONTHLY_LIMIT" {
                meter.monthly_limit.store(true, Ordering::Relaxed);
            }
        }
        if url_path == policy::TORBOX_LINK
            && let Some(raw_url) = answer
                .as_ref()
                .and_then(|a| a["data"].as_str())
                .map(str::to_owned)
            && state
                .ctx
                .secret_matcher
                .contains_any_case(raw_url.as_bytes())
        {
            // TorBox's live `requestdl` CDN links embed `?token=<api_key>`.
            // Seal validated TorBox CDN links at the host boundary so the
            // Wasm guest receives only a single-use nonced stand-in URL and
            // never sees the API key; reject any other credential echo.
            let sealed = (200..300)
                .contains(&resp.status)
                .then(|| {
                    answer
                        .as_ref()
                        .and_then(|a| a["success"].as_bool())
                        .filter(|&ok| ok)
                        .and_then(|_| seal_torbox_cdn_link(&state.ctx, &raw_url, torbox_file_id))
                })
                .flatten();
            let Some(sealed) = sealed else {
                return Err("TorBox download link contains a configured credential".into());
            };
            let stand_in = sealed.stand_in.clone();
            state
                .call
                .sealed_torbox_links
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(sealed);
            if let Some(obj) = answer.as_mut().and_then(serde_json::Value::as_object_mut) {
                obj.insert("data".into(), serde_json::Value::String(stand_in));
            }
            if let Some(rewritten) = answer.and_then(|a| serde_json::to_vec(&a).ok()) {
                resp_body = rewritten;
            } else {
                return Err("TorBox download link contains a configured credential".into());
            }
        }
    }
    let etag = policy::response_etag(&headers);
    let last_modified = policy::response_last_modified(&headers);
    let not_modified = conditional && resp.status == 304;
    let body = if not_modified {
        meter.not_modified.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    } else {
        scrub_body(resp_body, needles, encoded, MAX_RESPONSE_BYTES)?
    };
    if let Some(record) = creating
        && let Ok(answer) = serde_json::from_slice::<serde_json::Value>(&body)
    {
        let id = match record.delete {
            policy::DeleteRecord::PathPrefix(_) => answer[record.id_field]
                .as_str()
                .filter(|id| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .map(str::to_owned),
            policy::DeleteRecord::TorBoxControl => None,
        };
        if let Some(id) = id {
            meter.record_created(id);
        }
    }
    Ok(h2::Response {
        status: resp.status,
        headers: headers
            .into_iter()
            .map(|(name, value)| h2::Header { name, value })
            .collect(),
        body,
        etag,
        last_modified,
        not_modified,
    })
}

fn seal_torbox_cdn_link(
    ctx: &crate::HostContext,
    raw_url: &str,
    file_id: Option<String>,
) -> Option<SealedTorBoxLink> {
    let torbox_secret = policy::secret_for_slot("torbox", &ctx.secrets)?;
    let parsed = url::Url::parse(raw_url).ok()?;
    let split = policy::split_torbox_cdn_url(&parsed)?;
    if split.token != torbox_secret {
        return None;
    }
    if ctx
        .secret_matcher
        .contains_any_case(split.scrubbed.as_str().as_bytes())
    {
        return None;
    }
    let mut raw_nonce = [0u8; 16];
    getrandom::fill(&mut raw_nonce).ok()?;
    let nonce: String = raw_nonce.iter().map(|b| format!("{b:02x}")).collect();
    let stand_in = policy::rewrite_torbox_cdn_token(&parsed, &nonce)?;
    let stand_in_str = stand_in.to_string();
    if ctx
        .secret_matcher
        .contains_any_case(stand_in_str.as_bytes())
    {
        return None;
    }
    Some(SealedTorBoxLink {
        stand_in: stand_in_str,
        nonce,
        real: parsed,
        file_id,
        account_generation: ctx.account_generation,
    })
}

fn torbox_delete_id(body: Option<&[u8]>) -> Option<u64> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Delete {
        operation: String,
        torrent_id: u64,
    }
    let delete: Delete = serde_json::from_slice(body?).ok()?;
    (delete.operation == "delete").then_some(delete.torrent_id)
}

/// Scrub literal, form-encoded and escaped secret spellings from a v2 body,
/// then hold the size cap again: "[redacted]" over a short secret can make
/// the body longer than the transport's cap allowed.
pub(crate) fn scrub_body(
    body: Vec<u8>,
    needles: &[Vec<u8>],
    encoded: &[Vec<u8>],
    cap: usize,
) -> Result<Vec<u8>, String> {
    let body = policy::redact_encoded(policy::redact_owned(body, needles), encoded);
    if body.len() > cap {
        return Err(format!("response exceeds {cap} bytes"));
    }
    Ok(body)
}

// ---------------------------------------------------------------------------
// v2 scrapers
// ---------------------------------------------------------------------------

/// Keys sent per scrape, and titles per title query.
const MAX_SCRAPE_KEYS: usize = 8;
const MAX_QUERY_TITLES: usize = 8;
pub(crate) const MAX_QUERY_TITLE_BYTES: usize = 512;
/// Tracker/source entries kept per stream.
const MAX_STREAM_SOURCES: usize = 16;

fn valid_imdb(id: &str) -> bool {
    id.strip_prefix("tt").is_some_and(|digits| {
        (1..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Every key the target carries, best first, plus a title query.
pub(crate) fn scrape_query(target: &ScrapeTarget) -> s2::ScrapeQuery {
    let mut keys = Vec::new();
    if let Some(imdb) = target
        .ids
        .imdb
        .as_deref()
        .map(|id| id.trim().to_ascii_lowercase())
        .filter(|id| valid_imdb(id))
    {
        keys.push(s2::ScrapeKey::Imdb(imdb));
    }
    // One provider coordinate serves every key: when it was remapped for
    // IMDb, a TMDb key would scrape the wrong episode.
    if let Some(id) = target.ids.tmdb
        && !target.tmdb_numbering_differs()
    {
        keys.push(s2::ScrapeKey::Tmdb(id));
    }
    // The brain keeps a TVDB id only where it numbers episodes like the
    // work, while `tvdb` keys take the provider coordinate: send it only
    // when the two agree (no episode, or provider S1E<relative>).
    let tvdb_fits = match target.provider_episode() {
        None => true,
        Some((season, episode)) => {
            season == 1 && target.relative_episode == Some(u32::from(episode))
        }
    };
    if let Some(id) = target.anime.tvdb.filter(|_| tvdb_fits) {
        keys.push(s2::ScrapeKey::Tvdb(id));
    }
    // Anime keys mean work-relative numbering: an episode request without a
    // work-relative episode must not send them (they would scrape the wrong
    // episode).
    let episode_without_relative =
        target.provider_episode().is_some() && target.relative_episode.is_none();
    if !episode_without_relative {
        if let Some(id) = target.anime.anilist {
            keys.push(s2::ScrapeKey::Anilist(id));
        }
        if let Some(id) = target.anime.mal {
            keys.push(s2::ScrapeKey::Mal(id));
        }
        if let Some(id) = target.anime.kitsu {
            keys.push(s2::ScrapeKey::Kitsu(id));
        }
        if let Some(id) = target.anime.anidb {
            keys.push(s2::ScrapeKey::Anidb(id));
        }
    }
    let mut titles: Vec<String> = Vec::new();
    for title in std::iter::once(&target.title).chain(&target.titles) {
        let title = title.trim();
        if !title.is_empty()
            && title.len() <= MAX_QUERY_TITLE_BYTES
            && !titles.iter().any(|t| t == title)
        {
            titles.push(title.to_string());
        }
        if titles.len() == MAX_QUERY_TITLES {
            break;
        }
    }
    if !titles.is_empty() {
        keys.push(s2::ScrapeKey::TitleQuery(s2::TitleQuery {
            titles,
            year: target.year,
            airing_window: None,
            episode_count: None,
        }));
    }
    keys.truncate(MAX_SCRAPE_KEYS);
    s2::ScrapeQuery {
        keys,
        kind: wit_kind(target.kind),
        episode: target
            .provider_episode()
            .map(|(season, episode)| t2::EpisodeRef { season, episode }),
        relative_episode: target.relative_episode,
        absolute_episode: target.absolute_episode,
    }
}

/// The query for a scraper that can use none of [`scrape_query`]'s keys but
/// takes TMDb ids, when the provider coordinates were remapped for IMDb
/// (and so the TMDb key was withheld there): that key alone, with TMDb's
/// own coordinates. One call per scraper either way.
pub(crate) fn scrape_query_tmdb(target: &ScrapeTarget) -> Option<s2::ScrapeQuery> {
    let id = target
        .ids
        .tmdb
        .filter(|_| target.tmdb_numbering_differs())?;
    let (season, episode) = target.tmdb_episode?;
    Some(s2::ScrapeQuery {
        keys: vec![s2::ScrapeKey::Tmdb(id)],
        kind: wit_kind(target.kind),
        episode: Some(t2::EpisodeRef { season, episode }),
        relative_episode: None,
        absolute_episode: target.absolute_episode,
    })
}

fn wit_kind(kind: velvet_proto::MediaKind) -> t2::MediaKind {
    match kind {
        velvet_proto::MediaKind::Movie => t2::MediaKind::Movie,
        velvet_proto::MediaKind::Series => t2::MediaKind::Series,
        velvet_proto::MediaKind::Anime => t2::MediaKind::Anime,
    }
}

fn key_kind(key: &s2::ScrapeKey) -> s2::KeyKind {
    match key {
        s2::ScrapeKey::Imdb(_) => s2::KeyKind::Imdb,
        s2::ScrapeKey::Tmdb(_) => s2::KeyKind::Tmdb,
        s2::ScrapeKey::Tvdb(_) => s2::KeyKind::Tvdb,
        s2::ScrapeKey::Anilist(_) => s2::KeyKind::Anilist,
        s2::ScrapeKey::Mal(_) => s2::KeyKind::Mal,
        s2::ScrapeKey::Kitsu(_) => s2::KeyKind::Kitsu,
        s2::ScrapeKey::Anidb(_) => s2::KeyKind::Anidb,
        s2::ScrapeKey::TitleQuery(_) => s2::KeyKind::TitleQuery,
    }
}

/// Does the query carry a key kind the scraper accepts?
pub(crate) fn query_has_accepted_key(query: &s2::ScrapeQuery, accepted: &[s2::KeyKind]) -> bool {
    query
        .keys
        .iter()
        .any(|key| accepted.contains(&key_kind(key)))
}

/// Bounded v2 scraper hints preserved across canonical-hash fusion and handed
/// to Goose v2. Curation claims are only honored for host-verified built-in
/// curation providers (currently `seadex.component.wasm`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScrapeHints {
    pub release_group: Option<String>,
    pub sub_langs: Vec<String>,
    /// `"best"` or `"alt"` when asserted by a host-verified curation provider.
    pub curation: Option<String>,
    /// True when a host-verified curation provider marked this hash dual-audio.
    pub dual_audio: bool,
    /// True on a single raw stream when `size-scope` explicitly attested a single-file byte size.
    pub size_is_file: bool,
    /// Specific `file_idx` values whose `size_bytes` came from `SizeScope::File`, preventing
    /// torrent-wide provenance bleed across mixed pack/file candidates sharing an info-hash.
    pub size_is_file_indices: Vec<Option<u32>>,
}

impl ScrapeHints {
    pub fn size_is_file_for(&self, file_idx: Option<u32>) -> bool {
        self.size_is_file_indices.contains(&file_idx)
    }
}

const MAX_HINT_STR_BYTES: usize = 128;
const MAX_SUB_LANGS: usize = 16;

fn cap_hint_str(s: Option<String>) -> Option<String> {
    let raw = s?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut end = trimmed.len().min(MAX_HINT_STR_BYTES);
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    Some(trimmed[..end].to_string())
}

/// Parse SeaDex's closed `curation-hint` grammar (`seadex:best|alt[;dual]`)
/// strictly when the host verified the component's built-in curation trust.
fn parse_curation_hint(trusted_curation: bool, hint: Option<&str>) -> (Option<String>, bool) {
    if !trusted_curation {
        return (None, false);
    }
    let Some(raw) = hint.map(str::trim) else {
        return (None, false);
    };
    let Some(rest) = raw.strip_prefix("seadex:") else {
        return (None, false);
    };
    let mut parts = rest.split(';');
    let tier = match parts.next() {
        Some("best") => Some("best".to_string()),
        Some("alt") => Some("alt".to_string()),
        _ => return (None, false),
    };
    let dual = parts.any(|flag| flag.eq_ignore_ascii_case("dual"));
    (tier, dual)
}

/// A v2 stream in the shape the candidate pipeline consumes, paired with its
/// validated v2 hints. The rank size follows `size-scope`: a file size counts,
/// a pack size never does, and an unknown scope keeps v1's rule (counted for
/// movies, not for episodes).
pub(crate) fn raw_stream_v1(
    trusted_curation: bool,
    raw: s2::RawStream,
    episode: bool,
) -> (t1::RawStream, ScrapeHints) {
    let size_is_file =
        raw.size_scope == s2::SizeScope::File && raw.size_bytes.is_some_and(|n| n > 0);
    let size_bytes = match raw.size_scope {
        s2::SizeScope::File => raw.size_bytes,
        s2::SizeScope::Pack => None,
        s2::SizeScope::Unknown if episode => None,
        s2::SizeScope::Unknown => raw.size_bytes,
    };
    let release_group = cap_hint_str(raw.release_group);
    let sub_langs: Vec<String> = raw
        .sub_langs
        .into_iter()
        .filter_map(|l| cap_hint_str(Some(l)).map(|s| s.to_ascii_lowercase()))
        .take(MAX_SUB_LANGS)
        .collect();
    let (curation, dual_audio) =
        parse_curation_hint(trusted_curation, raw.curation_hint.as_deref());
    let file_idx = raw.file_idx;
    let hints = ScrapeHints {
        release_group,
        sub_langs,
        curation,
        dual_audio,
        size_is_file,
        size_is_file_indices: if size_is_file {
            vec![file_idx]
        } else {
            Vec::new()
        },
    };
    let stream = t1::RawStream {
        provider: raw.provider,
        title: raw.title,
        filename: raw.filename,
        info_hash: raw.info_hash,
        file_idx: raw.file_idx,
        direct_url: raw.direct_url,
        size_bytes,
        seeders: raw.seeders,
        cached_hint: raw.cached_hint,
        sources: raw.sources.into_iter().take(MAX_STREAM_SOURCES).collect(),
    };
    (stream, hints)
}

// ---------------------------------------------------------------------------
// Typed debrid results
// ---------------------------------------------------------------------------

/// A provider's cache answer for one hash. A v1 `true` is `Ready`; a v1
/// `false` is `Unknown` (v1 guests fold rate limits and outages into it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheAnswer {
    Ready,
    Pending,
    /// A definitive "not cached" (only typed v2 answers can say this).
    Unavailable,
    Unknown,
}

impl CacheAnswer {
    pub(crate) fn from_v1(cached: bool) -> Self {
        if cached { Self::Ready } else { Self::Unknown }
    }

    pub(crate) fn from_wit(state: d2::CacheState) -> Self {
        match state {
            d2::CacheState::Ready => Self::Ready,
            d2::CacheState::Pending => Self::Pending,
            d2::CacheState::Unavailable => Self::Unavailable,
            d2::CacheState::Unknown => Self::Unknown,
        }
    }
}

/// Why a debrid call failed. `Host` covers traps, timeouts, policy and
/// lift-allowance failures; everything else is the provider's own typed
/// answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebridFailure {
    /// Host verification rejected the file returned by an exact resolve.
    SelectionMismatch,
    NotCached,
    NoMatchingFile,
    RateLimited {
        retry_after: Option<Duration>,
    },
    AuthFailed,
    Unsupported,
    Upstream(String),
    Host(String),
}

impl DebridFailure {
    /// `observed` is the `Retry-After` the host itself read during the call
    /// ([`CallMeter::retry_after`]); the guest's own figure wins when given.
    pub(crate) fn from_wit(
        error: d2::DebridError,
        needles: &[Vec<u8>],
        observed: Option<Duration>,
    ) -> Self {
        match error {
            d2::DebridError::NotCached => Self::NotCached,
            d2::DebridError::NoMatchingFile => Self::NoMatchingFile,
            d2::DebridError::RateLimited(secs) => Self::RateLimited {
                retry_after: secs
                    .map(|s| Duration::from_secs(s as u64))
                    .or(observed)
                    .map(|d| d.clamp(MIN_RETRY_AFTER, MAX_RETRY_AFTER)),
            },
            d2::DebridError::AuthFailed => Self::AuthFailed,
            d2::DebridError::Unsupported => Self::Unsupported,
            d2::DebridError::Upstream(text) => Self::Upstream(cap_bytes(
                policy::redact_string(text, needles),
                MAX_UPSTREAM_ERROR_BYTES,
            )),
        }
    }

    /// The text the brain's string-based paths parse, without the plugin id
    /// prefix. `NotCached` keeps `is_definitive_miss`'s "torrent is not
    /// cached", `NoMatchingFile` the anime retry's "no file matches", and
    /// `RateLimited` `is_rate_limited`'s "rate limit".
    pub fn legacy_text(&self, episode: bool) -> String {
        match self {
            Self::SelectionMismatch => "served file does not match the exact selection".into(),
            Self::NotCached => "torrent is not cached".into(),
            Self::NoMatchingFile if episode => "no file matches the requested episode".into(),
            Self::NoMatchingFile => "no playable video file in torrent".into(),
            Self::RateLimited {
                retry_after: Some(d),
            } => {
                format!("rate limited (HTTP 429), retry after {} s", d.as_secs())
            }
            Self::RateLimited { retry_after: None } => "rate limited (HTTP 429)".into(),
            Self::AuthFailed => "authentication failed".into(),
            Self::Unsupported => "operation not supported by this provider".into(),
            Self::Upstream(text) => text.clone(),
            Self::Host(text) => text.clone(),
        }
    }
}

impl std::fmt::Display for DebridFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.legacy_text(false))
    }
}

impl std::error::Error for DebridFailure {}

/// How `resolve` picks a file. See the WIT `file-selector`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileSelector {
    /// Exactly this file. Supply an index, a provider id, or both a path
    /// and byte length. Every supplied field must match.
    Exact {
        file_idx: Option<u32>,
        provider_file_id: Option<String>,
        file_path: Option<String>,
        byte_length: Option<u64>,
    },
    /// The best video file for an episode (`file_idx_hint` is only a hint).
    Episode {
        season: Option<u16>,
        episode: u16,
        file_idx_hint: Option<u32>,
    },
    /// The largest video file, honouring an optional `fileIdx` hint.
    Best(Option<u32>),
}

impl FileSelector {
    /// Today's play-path triple as a heuristic selector.
    pub fn heuristic(file_idx: Option<u32>, season: Option<u16>, episode: Option<u16>) -> Self {
        match episode {
            Some(episode) => Self::Episode {
                season,
                episode,
                file_idx_hint: file_idx,
            },
            None => Self::Best(file_idx),
        }
    }

    pub(crate) fn is_episode(&self) -> bool {
        matches!(self, Self::Episode { .. })
    }

    pub(crate) fn to_wit(&self) -> Result<d2::FileSelector, DebridFailure> {
        Ok(match self {
            Self::Exact {
                file_idx,
                provider_file_id,
                file_path,
                byte_length,
            } => {
                if file_idx.is_none()
                    && provider_file_id.is_none()
                    && (file_path
                        .as_ref()
                        .is_none_or(|p| normalize_path(p).is_empty())
                        || byte_length.is_none())
                {
                    return Err(DebridFailure::Host(
                        "an exact selector needs a file index, provider file id, or path and size"
                            .into(),
                    ));
                }
                d2::FileSelector::Exact(d2::ExactFile {
                    file_idx: *file_idx,
                    provider_file_id: provider_file_id.clone(),
                    file_path: file_path.clone(),
                    byte_length: *byte_length,
                })
            }
            Self::Episode {
                season,
                episode,
                file_idx_hint,
            } => d2::FileSelector::Episode(d2::EpisodeHint {
                season: *season,
                episode: *episode,
                file_idx_hint: *file_idx_hint,
            }),
            Self::Best(hint) => d2::FileSelector::Best(*hint),
        })
    }

    /// For exact selectors: does the file the plugin reports match every
    /// field that was asked for?
    pub fn verify(&self, selected: &SelectedFile) -> bool {
        match self {
            Self::Exact {
                file_idx,
                provider_file_id,
                file_path,
                byte_length,
            } => {
                file_idx.is_none_or(|idx| selected.file_idx == Some(idx))
                    && provider_file_id.as_ref().is_none_or(|id| {
                        selected.provider_file_id.as_deref().is_some_and(|got| {
                            got == id
                                || (file_path.is_some()
                                    && normalize_path(got) == normalize_path(id))
                        })
                    })
                    && file_path.as_ref().is_none_or(|path| {
                        selected.file_path.as_deref() == Some(normalize_path(path).as_str())
                    })
                    && byte_length.is_none_or(|len| selected.byte_length == len)
            }
            _ => true,
        }
    }
}

/// The file a resolve actually served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedFile {
    /// 0-based torrent position, when the provider can establish it.
    pub file_idx: Option<u32>,
    pub provider_file_id: Option<String>,
    /// Path inside the torrent, without a leading `/`.
    pub file_path: Option<String>,
    pub filename: String,
    pub byte_length: u64,
}

impl SelectedFile {
    pub(crate) fn from_wit(file: d2::SelectedFile) -> Self {
        Self {
            file_idx: file.file_idx,
            provider_file_id: file
                .provider_file_id
                .filter(|id| printable(id, MAX_PROVIDER_FILE_ID_BYTES)),
            file_path: file
                .file_path
                .map(|p| normalize_path(&p))
                .filter(|p| !p.is_empty() && p.len() <= crate::MAX_GUEST_STRING_BYTES),
            filename: crate::cap_str(file.filename),
            byte_length: file.byte_length,
        }
    }
}

/// An in-torrent path compared without its leading `/`.
fn normalize_path(path: &str) -> String {
    path.trim_start_matches('/').to_string()
}

/// One file of a torrent, as `inspect` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryFile {
    pub file_idx: Option<u32>,
    pub file_path: String,
    pub byte_length: u64,
    pub provider_file_id: Option<String>,
}

/// A torrent's file inventory, read without adding it to the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentInventory {
    pub cache: CacheAnswer,
    pub files: Vec<InventoryFile>,
    /// False for partial views (an availability variant, or truncated at
    /// [`MAX_INVENTORY_FILES`]).
    pub complete: bool,
}

impl TorrentInventory {
    pub(crate) fn from_wit(inv: d2::TorrentInventory) -> Self {
        let truncated = inv.files.len() > MAX_INVENTORY_FILES;
        Self {
            cache: CacheAnswer::from_wit(inv.cache),
            files: inv
                .files
                .into_iter()
                .take(MAX_INVENTORY_FILES)
                .map(|f| InventoryFile {
                    file_idx: f.file_idx,
                    file_path: crate::cap_str(f.file_path),
                    byte_length: f.byte_length,
                    provider_file_id: f
                        .provider_file_id
                        .filter(|id| printable(id, MAX_PROVIDER_FILE_ID_BYTES)),
                })
                .collect(),
            complete: inv.complete && !truncated,
        }
    }
}

/// A hash already in the user's debrid cloud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountHash {
    /// Canonical lowercase hex.
    pub info_hash: String,
    pub state: CacheAnswer,
    pub account_ref: Option<String>,
}

/// One page of the user's debrid cloud.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HashPage {
    pub hashes: Vec<AccountHash>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

impl HashPage {
    pub(crate) fn from_wit(page: d2::HashPage) -> Self {
        let hashes = page
            .hashes
            .into_iter()
            .take(MAX_ACCOUNT_HASHES_PER_PAGE)
            .filter_map(|h| {
                Some(AccountHash {
                    info_hash: canonical_info_hash(&h.info_hash)?,
                    state: CacheAnswer::from_wit(h.state),
                    account_ref: h
                        .account_ref
                        .filter(|r| printable(r, MAX_ACCOUNT_REF_BYTES)),
                })
            })
            .collect();
        let next_cursor = page
            .next_cursor
            .filter(|c| printable(c, MAX_GUEST_CURSOR_BYTES));
        // `has-more` without a cursor cannot continue: report the end.
        let has_more = page.has_more && next_cursor.is_some();
        Self {
            hashes,
            has_more,
            next_cursor: if has_more { next_cursor } else { None },
        }
    }
}

/// What a debrid provider can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DebridCaps {
    /// Implements `velvet:provider@0.2.0` (typed cache states and errors).
    pub typed: bool,
    pub inspect: bool,
    pub account_hashes: bool,
}

impl DebridCaps {
    pub(crate) fn from_wit(caps: &[d2::DebridCapability]) -> Self {
        Self {
            typed: true,
            inspect: caps.contains(&d2::DebridCapability::Inspect),
            account_hashes: caps.contains(&d2::DebridCapability::AccountHashes),
        }
    }
}

/// `1..=max` bytes of printable ASCII.
pub(crate) fn printable(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| (0x20..0x7f).contains(&b))
}

fn cap_bytes(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

/// A BTIH in canonical form: 40 lowercase hex characters. 32-character
/// base32 hashes (either case) are decoded to hex; anything else is `None`.
pub fn canonical_info_hash(raw: &str) -> Option<String> {
    let h = raw.trim();
    if h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(h.to_ascii_lowercase());
    }
    if h.len() != 32 {
        return None;
    }
    let mut bits: u64 = 0;
    let mut nbits = 0u32;
    let mut out = String::with_capacity(40);
    for b in h.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        } as u64;
        bits = (bits << 5) | v;
        nbits += 5;
        while nbits >= 8 {
            nbits -= 8;
            out.push_str(&format!("{:02x}", (bits >> nbits) & 0xff));
        }
    }
    (out.len() == 40).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tmdb_key_never_rides_coordinates_remapped_for_imdb() {
        let ids = velvet_proto::ExternalIds {
            tmdb: Some(1429),
            imdb: Some("tt2560140".into()),
            trakt: None,
        };
        let has_tmdb = |t: &ScrapeTarget| {
            scrape_query(t)
                .keys
                .iter()
                .any(|k| matches!(k, s2::ScrapeKey::Tmdb(1429)))
        };
        let mut target = ScrapeTarget::new(
            &ids,
            velvet_proto::MediaKind::Anime,
            "Show",
            None,
            Some(2),
            Some(5),
        );
        assert!(has_tmdb(&target), "same numbering: both keys");
        target.tmdb_episode = Some((1, 30));
        assert!(
            !has_tmdb(&target),
            "IMDb S2E5 is TMDb S1E30: the TMDb key is withheld"
        );
        assert!(
            scrape_query(&target)
                .keys
                .iter()
                .any(|k| matches!(k, s2::ScrapeKey::Imdb(_)))
        );
        target.tmdb_episode = Some((2, 5));
        assert!(
            has_tmdb(&target),
            "a remap that changed nothing keeps the key"
        );
    }

    #[test]
    fn tmdb_only_scrapers_get_tmdb_coordinates_and_tvdb_needs_matching_numbering() {
        let ids = velvet_proto::ExternalIds {
            tmdb: Some(1429),
            imdb: Some("tt2560140".into()),
            trakt: None,
        };
        let mut target = ScrapeTarget::new(
            &ids,
            velvet_proto::MediaKind::Anime,
            "Show",
            None,
            Some(2),
            Some(5),
        );
        assert!(
            scrape_query_tmdb(&target).is_none(),
            "no remap: the shared query carries the TMDb key"
        );
        target.tmdb_episode = Some((1, 30));
        let tmdb = scrape_query_tmdb(&target).unwrap();
        assert!(matches!(tmdb.keys.as_slice(), [s2::ScrapeKey::Tmdb(1429)]));
        assert_eq!(
            tmdb.episode.map(|e| (e.season, e.episode)),
            Some((1, 30)),
            "TMDb's own coordinates"
        );
        assert_eq!(tmdb.relative_episode, None);
        let accepted = [s2::KeyKind::Tmdb];
        assert!(!query_has_accepted_key(&scrape_query(&target), &accepted));
        assert!(query_has_accepted_key(&tmdb, &accepted));

        // TVDB rides the provider coordinate only when it equals the work's.
        let tvdb = |t: &ScrapeTarget| {
            scrape_query(t)
                .keys
                .iter()
                .any(|k| matches!(k, s2::ScrapeKey::Tvdb(_)))
        };
        let mut cour = ScrapeTarget::new(
            &ids,
            velvet_proto::MediaKind::Anime,
            "Cour",
            None,
            Some(1),
            Some(30),
        );
        cour.anime.tvdb = Some(267440);
        cour.relative_episode = Some(6);
        assert!(!tvdb(&cour), "S1E30 is the cour's episode 6");
        cour.relative_episode = Some(30);
        assert!(tvdb(&cour));
        let film = ScrapeTarget {
            anime: cour.anime.clone(),
            ..ScrapeTarget::new(&ids, velvet_proto::MediaKind::Movie, "F", None, None, None)
        };
        assert!(tvdb(&film));
    }

    #[test]
    fn scrubbing_that_lengthens_a_body_past_the_cap_is_refused() {
        // An 8-byte secret becomes the 10-byte "[redacted]": a body of echoes
        // just under the cap grows past it after scrubbing.
        let secret = b"abcd1234".to_vec();
        let cap = 8 * 1000;
        let body: Vec<u8> = secret.iter().copied().cycle().take(cap).collect();
        let err = scrub_body(body.clone(), std::slice::from_ref(&secret), &[], cap).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        // The same echoes escaped are caught by the encoded pass and refused too.
        let escaped: Vec<u8> = b"%61bcd1234"
            .iter()
            .copied()
            .cycle()
            .take(10 * 800)
            .collect();
        assert!(scrub_body(escaped, &[], std::slice::from_ref(&secret), 7_999).is_err());
        // Under the cap, the scrubbed body passes through.
        let ok = scrub_body(
            b"x abcd1234 y".to_vec(),
            std::slice::from_ref(&secret),
            &[],
            cap,
        )
        .unwrap();
        assert_eq!(ok, b"x [redacted] y");
    }

    #[test]
    fn base32_hashes_canonicalize_to_hex() {
        let hex = "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9";
        assert_eq!(
            canonical_info_hash(&hex.to_ascii_uppercase()).as_deref(),
            Some(hex)
        );
        // The same 20 bytes in RFC 4648 base32.
        let b32 = "MEDF5IIVW7GD5DNZ7NNLD5XTE7YIXUOJ";
        assert_eq!(canonical_info_hash(b32).as_deref(), Some(hex));
        assert_eq!(
            canonical_info_hash(&b32.to_ascii_lowercase()).as_deref(),
            Some(hex)
        );
        assert_eq!(canonical_info_hash("not-a-hash"), None);
        assert_eq!(
            canonical_info_hash("MEDF5IIVW7GD5DNZ7NNLD5XTE7YIXUO1"),
            None
        );
    }

    #[test]
    fn legacy_text_keeps_the_brain_parsers_working() {
        assert_eq!(
            DebridFailure::NotCached.legacy_text(true),
            "torrent is not cached"
        );
        assert!(
            DebridFailure::NoMatchingFile
                .legacy_text(true)
                .contains("no file matches")
        );
        let limited = DebridFailure::RateLimited {
            retry_after: Some(Duration::from_secs(12)),
        }
        .legacy_text(false);
        assert!(
            limited.contains("rate limit") && limited.contains("429"),
            "{limited}"
        );
    }

    #[test]
    fn exact_selectors_verify_every_requested_field() {
        let served = SelectedFile {
            file_idx: Some(3),
            provider_file_id: Some("4".into()),
            file_path: Some("Show/a.mkv".into()),
            filename: "a.mkv".into(),
            byte_length: 100,
        };
        let exact = |idx, id: Option<&str>, len| FileSelector::Exact {
            file_idx: idx,
            provider_file_id: id.map(str::to_string),
            file_path: None,
            byte_length: len,
        };
        assert!(exact(Some(3), None, None).verify(&served));
        assert!(exact(Some(3), Some("4"), Some(100)).verify(&served));
        assert!(!exact(Some(2), None, None).verify(&served));
        assert!(!exact(None, Some("5"), None).verify(&served));
        assert!(!exact(Some(3), None, Some(99)).verify(&served));
        let unknown_order = SelectedFile {
            file_idx: None,
            ..served.clone()
        };
        assert!(!exact(Some(3), None, None).verify(&unknown_order));
        assert!(FileSelector::Best(None).verify(&served));
        assert!(exact(None, None, Some(1)).to_wit().is_err());
        let by_path = |path: &str| FileSelector::Exact {
            file_idx: None,
            provider_file_id: Some("4".into()),
            file_path: Some(path.into()),
            byte_length: None,
        };
        assert!(by_path("/Show/a.mkv").verify(&served));
        assert!(by_path("Show/a.mkv").verify(&served));
        assert!(!by_path("Show/b.mkv").verify(&served));
        let no_path = SelectedFile {
            file_path: None,
            ..served.clone()
        };
        assert!(!by_path("Show/a.mkv").verify(&no_path));
    }

    #[test]
    fn hash_pages_drop_invalid_entries_and_dangling_cursors() {
        let page = HashPage::from_wit(d2::HashPage {
            hashes: vec![
                d2::AccountHash {
                    info_hash: "61065EA115B7CC3E8DB9FB5AB1F6F327F08BD1C9".into(),
                    state: d2::CacheState::Ready,
                    account_ref: Some("ABC".into()),
                },
                d2::AccountHash {
                    info_hash: "nope".into(),
                    state: d2::CacheState::Ready,
                    account_ref: None,
                },
                d2::AccountHash {
                    info_hash: "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c8".into(),
                    state: d2::CacheState::Pending,
                    account_ref: Some("x".repeat(129)),
                },
            ],
            has_more: true,
            next_cursor: None,
        });
        assert_eq!(page.hashes.len(), 2);
        assert_eq!(
            page.hashes[0].info_hash,
            "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9"
        );
        assert_eq!(page.hashes[1].account_ref, None);
        assert!(!page.has_more && page.next_cursor.is_none());
    }
}
