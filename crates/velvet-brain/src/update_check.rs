//! Lightweight, non-blocking, opt-outable release update checker for Velvet Brain.
//!
//! - Zero telemetry: sends `User-Agent: velvet-brain`, no cookies, no version or Brain ID.
//! - Never blocks startup or playback: delayed background task with a 12-hour monotonic TTL.
//! - Read-only API surface: `GET /api/v1/system/update` and `DiagnosticsReport.update` only
//!   read the in-memory cached snapshot and never trigger outbound HTTP requests.
//! - Opt-out via `[brain] update_check = false`, `VELVET_UPDATE_CHECK=false`, or
//!   `VELVET_NO_UPDATE_CHECK=1`.

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use reqwest::{StatusCode, header, redirect::Policy};
use semver::Version;
use serde::Deserialize;
use url::{Host, Url};
use velvet_proto::{UpdateCheckState, UpdateStatus};

pub const GITHUB_OWNER: &str = "getvelvet";
pub const GITHUB_REPO: &str = "velvet";
pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/getvelvet/velvet/releases/latest";

const INITIAL_DELAY: Duration = Duration::from_secs(15);
const CHECK_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
const FAILURE_BACKOFF: Duration = Duration::from_secs(60 * 60);
const MAX_RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_RELEASE_JSON_BYTES: usize = 1024 * 1024;
const USER_AGENT: &str = "velvet-brain";

#[derive(Debug, Default)]
struct CacheEntry {
    latest_version: Option<String>,
    release_url: Option<String>,
    update_available: bool,
    status: Option<UpdateCheckState>,
    checked_at: Option<DateTime<Utc>>,
    checked_monotonic: Option<Instant>,
    etag: Option<String>,
}

/// In-memory cached update status + background refresh coordinator.
pub struct UpdateChecker {
    enabled: bool,
    current_version: String,
    install_kind: String,
    api_url: String,
    /// Only true when a unit/integration test injects a loopback mock server via
    /// `BrainConfig::update_api_base`. Production always enforces public HTTPS.
    allow_test_loopback: bool,
    cache: RwLock<CacheEntry>,
}

impl UpdateChecker {
    pub fn new(enabled: bool, update_api_base: Option<String>) -> Self {
        Self::with_version(
            enabled,
            env!("VELVET_VERSION").to_owned(),
            detect_install_kind().to_owned(),
            update_api_base,
        )
    }

    pub fn with_version(
        enabled: bool,
        current_version: String,
        install_kind: String,
        update_api_base: Option<String>,
    ) -> Self {
        let (api_url, allow_test_loopback) = match update_api_base {
            Some(base) => (
                format!(
                    "{}/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest",
                    base.trim_end_matches('/')
                ),
                true,
            ),
            None => (GITHUB_LATEST_RELEASE_URL.to_owned(), false),
        };
        Self {
            enabled,
            current_version,
            install_kind,
            api_url,
            allow_test_loopback,
            cache: RwLock::new(CacheEntry::default()),
        }
    }

    /// Return the current cached update status without performing any I/O.
    pub fn snapshot(&self) -> UpdateStatus {
        let current_semver = parse_comparable_version(&self.current_version);
        if !self.enabled {
            return UpdateStatus {
                current_version: self.current_version.clone(),
                latest_version: None,
                update_available: false,
                status: UpdateCheckState::Disabled,
                release_url: None,
                checked_at: None,
                enabled: false,
                install_kind: self.install_kind.clone(),
            };
        }
        let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
        let status = match guard.status {
            None => {
                if current_semver.is_none() {
                    UpdateCheckState::Uncomparable
                } else {
                    UpdateCheckState::Pending
                }
            }
            Some(UpdateCheckState::Ok) => {
                if guard
                    .checked_monotonic
                    .is_some_and(|t| t.elapsed() >= STALE_AFTER)
                {
                    UpdateCheckState::Stale
                } else {
                    UpdateCheckState::Ok
                }
            }
            Some(other) => other,
        };
        UpdateStatus {
            current_version: self.current_version.clone(),
            latest_version: guard.latest_version.clone(),
            update_available: if current_semver.is_some() {
                guard.update_available
            } else {
                false
            },
            status,
            release_url: guard.release_url.clone(),
            checked_at: guard.checked_at,
            enabled: true,
            install_kind: self.install_kind.clone(),
        }
    }

    /// Spawn the non-blocking background update checker loop.
    /// Returns `None` when update checks are disabled.
    pub fn spawn_background(self: &Arc<Self>) -> Option<tokio::task::AbortHandle> {
        if !self.enabled {
            return None;
        }
        let checker = Arc::clone(self);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(INITIAL_DELAY).await;
            let client = match checker.build_client() {
                Ok(client) => client,
                Err(err) => {
                    tracing::debug!(error = %err, "update checker client init failed");
                    return;
                }
            };
            loop {
                let wait = checker.refresh_once(&client).await;
                tokio::time::sleep(wait).await;
            }
        });
        Some(handle.abort_handle())
    }

    /// Perform one bounded update check and update the in-memory cache.
    /// Returns the recommended delay before the next check.
    pub async fn refresh_once(&self, client: &reqwest::Client) -> Duration {
        if !self.enabled {
            return CHECK_TTL;
        }
        let etag = self
            .cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .etag
            .clone();
        let sent_etag = etag.is_some();
        let mut req = client
            .get(&self.api_url)
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(etag) = etag {
            req = req.header(header::IF_NONE_MATCH, etag);
        }

        let response = match req.send().await {
            Ok(resp) => resp,
            Err(_) => {
                self.record_failure(UpdateCheckState::Unreachable);
                return jitter_duration(FAILURE_BACKOFF);
            }
        };

        let status = response.status();
        if status == StatusCode::NOT_MODIFIED && sent_etag {
            let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
            let now = Utc::now();
            guard.checked_at = Some(now);
            guard.checked_monotonic = Some(Instant::now());
            if matches!(
                guard.status,
                Some(UpdateCheckState::Ok | UpdateCheckState::Stale)
            ) {
                guard.status = Some(UpdateCheckState::Ok);
            }
            return jitter_duration(CHECK_TTL);
        }

        if status == StatusCode::TOO_MANY_REQUESTS
            || (status == StatusCode::FORBIDDEN && is_rate_limited(response.headers()))
        {
            let delay = rate_limit_delay(response.headers()).unwrap_or(FAILURE_BACKOFF);
            self.record_failure(UpdateCheckState::RateLimited);
            return delay.min(MAX_RATE_LIMIT_BACKOFF);
        }

        if !status.is_success() {
            self.record_failure(UpdateCheckState::Unreachable);
            return jitter_duration(FAILURE_BACKOFF);
        }

        let new_etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty() && v.len() <= 256)
            .map(str::to_owned);

        let body = match read_bounded_body(response, MAX_RELEASE_JSON_BYTES).await {
            Ok(bytes) => bytes,
            Err(_) => {
                self.record_failure(UpdateCheckState::Unreachable);
                return jitter_duration(FAILURE_BACKOFF);
            }
        };

        #[derive(Deserialize)]
        struct GithubRelease {
            tag_name: String,
            #[serde(default)]
            draft: bool,
            #[serde(default)]
            prerelease: bool,
        }

        let release: GithubRelease = match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.record_failure(UpdateCheckState::Unreachable);
                return jitter_duration(FAILURE_BACKOFF);
            }
        };

        if release.draft || release.prerelease {
            self.record_failure(UpdateCheckState::Unreachable);
            return jitter_duration(CHECK_TTL);
        }

        let Some(latest_ver) = parse_stable_release_tag(&release.tag_name) else {
            self.record_failure(UpdateCheckState::Unreachable);
            return jitter_duration(CHECK_TTL);
        };
        let Some(release_url) = build_release_url(&release.tag_name) else {
            self.record_failure(UpdateCheckState::Unreachable);
            return jitter_duration(CHECK_TTL);
        };

        let (update_available, state) = match parse_comparable_version(&self.current_version) {
            Some(current_ver) => (
                compare_precedence(&latest_ver, &current_ver).is_gt(),
                UpdateCheckState::Ok,
            ),
            None => (false, UpdateCheckState::Uncomparable),
        };

        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.latest_version = Some(latest_ver.to_string());
        guard.release_url = Some(release_url);
        guard.update_available = update_available;
        guard.status = Some(state);
        guard.checked_at = Some(Utc::now());
        guard.checked_monotonic = Some(Instant::now());
        // Always replace ETag (including with `None`) so a future 304 can never
        // validate an older response's ETag against a newer payload.
        guard.etag = new_etag;
        jitter_duration(CHECK_TTL)
    }

    pub fn build_client(&self) -> anyhow::Result<reqwest::Client> {
        if self.allow_test_loopback {
            let parsed = Url::parse(&self.api_url)?;
            anyhow::ensure!(
                is_loopback_url(&parsed),
                "test update API base must be loopback"
            );
            return Ok(reqwest::Client::builder()
                .no_proxy()
                .referer(false)
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(5))
                .build()?);
        }
        Ok(velvet_artwork::public_client_builder()
            .https_only(true)
            .no_proxy()
            .referer(false)
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .redirect(Policy::custom(|hop| {
                if hop.previous().len() <= 3 && is_allowed_github_api_url(hop.url()) {
                    hop.follow()
                } else {
                    hop.error("update check redirect refused")
                }
            }))
            .build()?)
    }

    fn record_failure(&self, failure_state: UpdateCheckState) {
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        // Preserve a previous successful version snapshot (marking it stale if expired),
        // otherwise surface the failure state directly.
        if guard.checked_monotonic.is_some() {
            if guard
                .checked_monotonic
                .is_some_and(|t| t.elapsed() >= STALE_AFTER)
            {
                guard.status = Some(UpdateCheckState::Stale);
            }
        } else {
            guard.status = Some(failure_state);
        }
    }
}

/// Detect whether the Brain is running inside a container or as a standalone binary.
pub fn detect_install_kind() -> &'static str {
    if std::path::Path::new("/.dockerenv").exists()
        || std::env::var("VELVET_IN_DOCKER")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    {
        "docker"
    } else {
        "binary"
    }
}

/// Strip a single optional leading `v` and parse as SemVer.
/// Returns `None` for unparseable versions or CI dry-run dev builds (`0.0.0-dev.*`).
pub fn parse_comparable_version(raw: &str) -> Option<Version> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let ver = Version::parse(stripped).ok()?;
    if ver.major == 0 && ver.minor == 0 && ver.patch == 0 && ver.pre.as_str().starts_with("dev") {
        return None;
    }
    Some(ver)
}

/// Strictly validate a stable GitHub release tag (`^v[0-9]+\.[0-9]+\.[0-9]+$`)
/// and return its parsed SemVer.
pub fn parse_stable_release_tag(tag: &str) -> Option<Version> {
    let stripped = tag.strip_prefix('v')?;
    let parts: Vec<&str> = stripped.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let ver = Version::parse(stripped).ok()?;
    if !ver.pre.is_empty() || !ver.build.is_empty() {
        return None;
    }
    Some(ver)
}

/// Strictly validate any release tag (stable or prerelease) for explicit `--version` pins.
pub fn validate_release_tag(raw: &str) -> Option<(String, Version)> {
    let trimmed = raw.trim();
    let normalized = if trimmed.starts_with('v') {
        trimmed.to_owned()
    } else {
        format!("v{trimmed}")
    };
    let rest = normalized.strip_prefix('v')?;
    if rest.is_empty()
        || rest.len() > 64
        || !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return None;
    }
    let ver = Version::parse(rest).ok()?;
    if !ver.build.is_empty() {
        return None;
    }
    Some((normalized, ver))
}

/// Compare two SemVer versions by precedence (ignoring build metadata per SemVer §11).
pub fn compare_precedence(a: &Version, b: &Version) -> std::cmp::Ordering {
    a.cmp_precedence(b)
}

/// Construct the canonical GitHub release URL server-side from a validated tag.
pub fn build_release_url(tag: &str) -> Option<String> {
    let (normalized, _) = validate_release_tag(tag)?;
    Some(format!(
        "https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/{normalized}"
    ))
}

fn is_allowed_github_api_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host(),
            Some(Host::Domain(host))
                if host.eq_ignore_ascii_case("api.github.com")
                    || host.eq_ignore_ascii_case("github.com")
        )
}

fn is_loopback_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => std::net::IpAddr::V6(ip).to_canonical().is_loopback(),
            Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            None => false,
        }
}

fn is_rate_limited(headers: &header::HeaderMap) -> bool {
    headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "0")
        || headers.contains_key(header::RETRY_AFTER)
}

fn rate_limit_delay(headers: &header::HeaderMap) -> Option<Duration> {
    if let Some(retry_after) = headers
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        return Some(Duration::from_secs(retry_after.max(60)));
    }
    if let Some(reset_unix) = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
    {
        let now = Utc::now().timestamp();
        if reset_unix > now {
            return Some(Duration::from_secs((reset_unix - now) as u64 + 15));
        }
    }
    None
}

async fn read_bounded_body(
    mut response: reqwest::Response,
    limit: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        if chunk.len() > limit.saturating_sub(out.len()) {
            anyhow::bail!("response exceeded {limit} bytes");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn jitter_duration(base: Duration) -> Duration {
    let mut buf = [0u8; 2];
    let offset_secs = if getrandom::fill(&mut buf).is_ok() {
        u64::from(u16::from_le_bytes(buf)) % 300
    } else {
        0
    };
    base + Duration::from_secs(offset_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::HeaderMap, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(
            parse_comparable_version("0.2.0"),
            Some(Version::new(0, 2, 0))
        );
        assert_eq!(
            parse_comparable_version("v0.2.0"),
            Some(Version::new(0, 2, 0))
        );
        assert_eq!(parse_comparable_version("0.0.0-dev.abc1234"), None);
        assert_eq!(parse_comparable_version("not-a-version"), None);

        assert_eq!(
            parse_stable_release_tag("v0.3.1"),
            Some(Version::new(0, 3, 1))
        );
        assert_eq!(parse_stable_release_tag("0.3.1"), None);
        assert_eq!(parse_stable_release_tag("v0.3.1-rc.1"), None);
        assert_eq!(parse_stable_release_tag("v0.3.1/evil"), None);

        let v010 = Version::parse("0.1.0").unwrap();
        let v020 = Version::parse("0.2.0").unwrap();
        let v020_rc = Version::parse("0.2.0-rc.1").unwrap();
        assert!(compare_precedence(&v020, &v010).is_gt());
        assert!(compare_precedence(&v020, &v020_rc).is_gt());
        assert!(compare_precedence(&v010, &v020).is_lt());

        // Git-derived dev builds ahead of a release tag (`0.4.0+dev.2.gb949ce0`) share
        // SemVer precedence with their base tag so `v0.4.0` is never flagged as an update,
        // while a newer `v0.5.0` release still is.
        let dev_after_040 = parse_comparable_version("0.4.0+dev.2.gb949ce0").unwrap();
        let v040 = parse_stable_release_tag("v0.4.0").unwrap();
        let v050 = parse_stable_release_tag("v0.5.0").unwrap();
        assert!(!compare_precedence(&v040, &dev_after_040).is_gt());
        assert!(compare_precedence(&v050, &dev_after_040).is_gt());
    }

    #[test]
    fn release_url_is_always_pinned_and_validated() {
        assert_eq!(
            build_release_url("v0.2.0").as_deref(),
            Some("https://github.com/getvelvet/velvet/releases/tag/v0.2.0")
        );
        assert_eq!(
            build_release_url("0.2.0-rc.1").as_deref(),
            Some("https://github.com/getvelvet/velvet/releases/tag/v0.2.0-rc.1")
        );
        assert!(build_release_url("v0.2.0/../../evil").is_none());
        assert!(build_release_url("v0.2.0?foo=bar").is_none());
    }

    #[test]
    fn disabled_snapshot_never_reports_available() {
        let checker = UpdateChecker::with_version(false, "0.1.0".into(), "binary".into(), None);
        let snap = checker.snapshot();
        assert!(!snap.enabled);
        assert!(!snap.update_available);
        assert_eq!(snap.status, UpdateCheckState::Disabled);
        assert!(snap.latest_version.is_none());
    }

    #[tokio::test]
    async fn mock_github_refresh_handles_newer_etag_and_rate_limit() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let app = Router::new().route(
            "/repos/getvelvet/velvet/releases/latest",
            get(move |headers: HeaderMap| {
                let calls = calls_clone.clone();
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    if n == 1
                        && headers
                            .get(header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some("\"etag-v2\"")
                    {
                        return (StatusCode::NOT_MODIFIED, HeaderMap::new(), String::new());
                    }
                    if n == 2 {
                        let mut h = HeaderMap::new();
                        h.insert(header::RETRY_AFTER, "120".parse().unwrap());
                        return (StatusCode::TOO_MANY_REQUESTS, h, String::new());
                    }
                    let mut h = HeaderMap::new();
                    h.insert(header::ETAG, "\"etag-v2\"".parse().unwrap());
                    let body = serde_json::json!({
                        "tag_name": "v0.2.0",
                        "draft": false,
                        "prerelease": false,
                        "html_url": "https://evil.example/ignored"
                    })
                    .to_string();
                    (StatusCode::OK, h, body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let checker = UpdateChecker::with_version(
            true,
            "0.1.0".into(),
            "binary".into(),
            Some(format!("http://{addr}")),
        );
        assert_eq!(checker.snapshot().status, UpdateCheckState::Pending);

        let client = checker.build_client().unwrap();
        // First call: 200 OK with v0.2.0 > 0.1.0
        checker.refresh_once(&client).await;
        let snap = checker.snapshot();
        assert_eq!(snap.status, UpdateCheckState::Ok);
        assert!(snap.update_available);
        assert_eq!(snap.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(
            snap.release_url.as_deref(),
            Some("https://github.com/getvelvet/velvet/releases/tag/v0.2.0")
        );
        assert!(snap.checked_at.is_some());

        // Second call: 304 Not Modified via ETag keeps snapshot fresh
        checker.refresh_once(&client).await;
        assert_eq!(checker.snapshot().status, UpdateCheckState::Ok);

        // Third call: 429 rate limited respects Retry-After and preserves last known snapshot
        let delay = checker.refresh_once(&client).await;
        assert_eq!(delay, Duration::from_secs(120));
        assert_eq!(checker.snapshot().latest_version.as_deref(), Some("0.2.0"));

        server.abort();
    }

    #[tokio::test]
    async fn dev_build_marks_uncomparable_and_never_claims_update() {
        let app = Router::new().route(
            "/repos/getvelvet/velvet/releases/latest",
            get(|| async {
                serde_json::json!({
                    "tag_name": "v0.2.0",
                    "draft": false,
                    "prerelease": false
                })
                .to_string()
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let checker = UpdateChecker::with_version(
            true,
            "0.0.0-dev.1234567".into(),
            "binary".into(),
            Some(format!("http://{addr}")),
        );
        let client = checker.build_client().unwrap();
        checker.refresh_once(&client).await;
        let snap = checker.snapshot();
        assert_eq!(snap.status, UpdateCheckState::Uncomparable);
        assert!(!snap.update_available);
        assert_eq!(snap.latest_version.as_deref(), Some("0.2.0"));

        server.abort();
    }
}
