use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use velvet_plugins::{KNOWN_SLOTS, secret_for_slot};
use velvet_proto::{
    DeviceAuthPollResponse, DeviceAuthStartRequest, DeviceAuthStartResponse, DeviceAuthStatus,
    ProviderAccountInfo, ProviderStatus, SetupSlotInfo, SetupStatusResponse, SetupTokenResponse,
};

use crate::{BrainState, config, providers};

pub(crate) const TRAKT_ACCOUNT_KV_KEY: &str = "trakt:account:v1";
const TRAKT_WARM_BACKOFF: Duration = Duration::from_secs(5 * 60);
const TRAKT_REFRESH_REDIRECT_URI: &str = "urn:ietf:wg:oauth:2.0:oob";
const RD_REFRESH_REVOKED_BACKOFF: Duration = Duration::from_secs(15 * 60);
const RD_REFRESH_FORCED_COOLDOWN: Duration = Duration::from_secs(15 * 60);
const RD_REFRESH_TRANSIENT_BACKOFF: Duration = Duration::from_secs(60);
const RD_BACKGROUND_REFRESH_WINDOW_SECS: i64 = 2 * 3600;
const RD_ONDEMAND_REFRESH_WINDOW_SECS: i64 = 5 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RealDebridRefreshTrigger<'a> {
    /// Background refresher: rotates proactively within 2 hours of expiry.
    Background,
    /// On-demand call site: rotates proactively only if expired/malformed or
    /// expiring within 5 minutes so hot paths never stall on a slow OAuth host
    /// while the token is still valid for hours.
    OnDemand,
    /// Reactive rotation after a 401/AuthFailed with the exact token that failed.
    Forced(&'a str),
}

impl RealDebridRefreshTrigger<'_> {
    fn proactive_window_secs(self) -> i64 {
        match self {
            Self::Background => RD_BACKGROUND_REFRESH_WINDOW_SECS,
            Self::OnDemand | Self::Forced(_) => RD_ONDEMAND_REFRESH_WINDOW_SECS,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RealDebridRefreshBackoff {
    pub fingerprint: [u8; 32],
    pub until: Instant,
    /// True for post-rotation cooldowns (suppresses repeated forced 401/403
    /// rotations on account-level refusals while still allowing normal
    /// pre-expiry refresh once the token nears expiry).
    pub forced_only: bool,
}

fn realdebrid_oauth_fingerprint(
    access_token: &str,
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"velvet:realdebrid-oauth:v1:");
    for part in [access_token, refresh_token, client_id, client_secret] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

fn token_expires_within(expires_at: Option<&str>, window_secs: i64) -> bool {
    match expires_at {
        Some(ts) => match chrono::DateTime::parse_from_rfc3339(ts) {
            Ok(exp) => exp <= chrono::Utc::now() + chrono::Duration::seconds(window_secs),
            Err(_) => true,
        },
        None => false,
    }
}

/// True when a Real-Debrid plugin operation failed with an authentication error
/// (typed `AuthFailed` or an upstream HTTP 401 recorded by the host meter).
/// Always requires an unsuccessful result (`err.is_some()`) so a multi-request
/// call that recovered after an intermediate 401 is never retried or discarded.
pub(crate) fn is_realdebrid_auth_failure(
    provider: &str,
    err: Option<&velvet_plugins::DebridFailure>,
    meter: &velvet_plugins::MeterSnapshot,
) -> bool {
    provider == "realdebrid"
        && err.is_some_and(|e| {
            matches!(e, velvet_plugins::DebridFailure::AuthFailed)
                || matches!(meter.failure, Some(velvet_plugins::FetchFailure::Http(401)))
        })
}

/// Lightweight cloneable handle for single-flight Real-Debrid OAuth token
/// refresh from `&BrainState` or detached background workers (e.g. account
/// hash refresh and season inventory inspection).
#[derive(Clone)]
pub(crate) struct RealDebridRefresher {
    provider_http: Client,
    oauth_base: String,
    secrets: Arc<std::sync::RwLock<velvet_plugins::SecretConfig>>,
    secret_updates: Arc<Mutex<()>>,
    secrets_path: PathBuf,
    plugins: velvet_plugins::PluginHost,
    health: Arc<crate::provider_health::ProviderHealthTracker>,
    trakt_account: Arc<std::sync::RwLock<Option<CachedTraktAccount>>>,
    lock: Arc<AsyncMutex<()>>,
    backoff: Arc<Mutex<Option<RealDebridRefreshBackoff>>>,
}

impl RealDebridRefresher {
    /// Returns the active Real-Debrid access token only when this session was
    /// authorized via OAuth device-code (all refresh metadata present).
    /// Permanent `/apitoken` setups always return `None`.
    pub(crate) fn oauth_access_token(&self) -> Option<String> {
        let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
        let access_token = secret_for_slot("realdebrid", &secrets)?;
        (secret_for_slot("realdebrid_refresh_token", &secrets).is_some()
            && secret_for_slot("realdebrid_client_id", &secrets).is_some()
            && secret_for_slot("realdebrid_client_secret", &secrets).is_some())
        .then(|| access_token.to_owned())
    }

    /// Returns the active Real-Debrid access token, serially refreshing via the
    /// stored OAuth device-code `realdebrid_refresh_token` according to
    /// `trigger`. Permanent `/apitoken` users (no refresh metadata) return
    /// immediately without touching the network or disk.
    pub(crate) async fn refresh_if_needed(
        &self,
        trigger: RealDebridRefreshTrigger<'_>,
    ) -> Option<String> {
        let window_secs = trigger.proactive_window_secs();
        // Fast path: skip the async lock completely for permanent `/apitoken`
        // setups, already-rotated 401 tokens, and non-expiring OAuth tokens.
        {
            let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            let access_token = secret_for_slot("realdebrid", &secrets)?.to_owned();
            let has_oauth = secret_for_slot("realdebrid_refresh_token", &secrets).is_some()
                && secret_for_slot("realdebrid_client_id", &secrets).is_some()
                && secret_for_slot("realdebrid_client_secret", &secrets).is_some();
            if !has_oauth {
                return Some(access_token);
            }
            if let RealDebridRefreshTrigger::Forced(failed) = trigger {
                if failed != access_token {
                    return Some(access_token);
                }
            } else if !token_expires_within(
                secret_for_slot("realdebrid_expires_at", &secrets),
                window_secs,
            ) {
                return Some(access_token);
            }
        }

        let refresh_guard = self.lock.clone().lock_owned().await;
        let (access_token, refresh_token, client_id, client_secret, expires_at) = {
            let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            let access_token = secret_for_slot("realdebrid", &secrets)?.to_owned();
            let refresh_token =
                secret_for_slot("realdebrid_refresh_token", &secrets).map(str::to_owned);
            let client_id = secret_for_slot("realdebrid_client_id", &secrets).map(str::to_owned);
            let client_secret =
                secret_for_slot("realdebrid_client_secret", &secrets).map(str::to_owned);
            let expires_at = secret_for_slot("realdebrid_expires_at", &secrets).map(str::to_owned);
            (
                access_token,
                refresh_token,
                client_id,
                client_secret,
                expires_at,
            )
        };
        let (Some(refresh_token), Some(client_id), Some(client_secret)) =
            (refresh_token, client_id, client_secret)
        else {
            return Some(access_token);
        };
        // Only honor a forced 401 refresh if the active token is still the one
        // that failed; a stale Forced(old) waiter must never rotate an already
        // replaced token even if the new token has a short remaining TTL.
        let force = match trigger {
            RealDebridRefreshTrigger::Forced(failed) => {
                if failed != access_token {
                    return Some(access_token);
                }
                true
            }
            RealDebridRefreshTrigger::Background | RealDebridRefreshTrigger::OnDemand => false,
        };
        let proactive_due = !force && token_expires_within(expires_at.as_deref(), window_secs);
        if !force && !proactive_due {
            return Some(access_token);
        }

        let fingerprint =
            realdebrid_oauth_fingerprint(&access_token, &refresh_token, &client_id, &client_secret);
        let backed_off = {
            let guard = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
            matches!(
                *guard,
                Some(entry)
                    if entry.fingerprint == fingerprint
                        && Instant::now() < entry.until
                        && (!entry.forced_only || !proactive_due)
            )
        };
        if backed_off {
            if force {
                let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
                if secret_for_slot("realdebrid", &secrets) == Some(access_token.as_str()) {
                    self.health
                        .record("realdebrid", velvet_proto::HealthState::AuthFailed, None);
                }
            }
            return Some(access_token);
        }

        let this = self.clone();
        // Run the OAuth exchange + atomic commit in a detached task that owns
        // `refresh_guard` through persistence: cancelling a waiter (e.g. doctor's
        // 7s budget, inventory's 2s deadline, or a dropped HTTP request) never
        // discards a rotated token mid-flight or releases the lock early.
        let handle = tokio::spawn(async move {
            let _refresh_guard = refresh_guard;
            let set_backoff = |wait: Duration, fp: [u8; 32], forced_only: bool| {
                *this.backoff.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(RealDebridRefreshBackoff {
                        fingerprint: fp,
                        until: Instant::now() + wait,
                        forced_only,
                    });
            };
            let record_forced_auth_failure = || {
                if !force {
                    return;
                }
                let secrets = this.secrets.read().unwrap_or_else(|e| e.into_inner());
                if secret_for_slot("realdebrid", &secrets) == Some(access_token.as_str()) {
                    this.health
                        .record("realdebrid", velvet_proto::HealthState::AuthFailed, None);
                }
            };
            let request = this
                .provider_http
                .post(format!("{}/token", this.oauth_base))
                .form(&[
                    ("client_id", client_id.as_str()),
                    ("client_secret", client_secret.as_str()),
                    ("code", refresh_token.as_str()),
                    ("grant_type", RD_GRANT),
                ]);
            let Ok((status, retry_after, data)) =
                request_json_with_retry_after::<AccessToken>(request).await
            else {
                set_backoff(RD_REFRESH_TRANSIENT_BACKOFF, fingerprint, false);
                record_forced_auth_failure();
                tracing::warn!("Real-Debrid OAuth token refresh failed: transport error");
                return Some(access_token);
            };
            if !status.is_success() {
                if status == StatusCode::TOO_MANY_REQUESTS {
                    let wait = Duration::from_secs(retry_after.unwrap_or(60).clamp(1, 600));
                    set_backoff(wait, fingerprint, false);
                    tracing::warn!(
                        status = status.as_u16(),
                        retry_after_secs = wait.as_secs(),
                        "Real-Debrid OAuth token refresh rate-limited"
                    );
                } else if matches!(
                    status,
                    StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                ) {
                    set_backoff(RD_REFRESH_REVOKED_BACKOFF, fingerprint, false);
                    tracing::warn!(
                        status = status.as_u16(),
                        "Real-Debrid OAuth token refresh rejected; re-authorization required"
                    );
                } else {
                    set_backoff(RD_REFRESH_TRANSIENT_BACKOFF, fingerprint, false);
                    tracing::warn!(
                        status = status.as_u16(),
                        "Real-Debrid OAuth token refresh failed"
                    );
                }
                record_forced_auth_failure();
                return Some(access_token);
            }
            let Ok(token) =
                authorized_token(data, Some(client_id.clone()), Some(client_secret.clone()))
            else {
                set_backoff(RD_REFRESH_TRANSIENT_BACKOFF, fingerprint, false);
                record_forced_auth_failure();
                tracing::warn!("Real-Debrid OAuth token refresh returned a malformed response");
                return Some(access_token);
            };
            let new_access = token.access_token.clone();
            let new_refresh = token.refresh_token.clone();
            let effective_refresh = new_refresh.clone().unwrap_or_else(|| refresh_token.clone());
            let new_expires = token
                .expires_at
                .clone()
                .unwrap_or_else(|| (chrono::Utc::now() + chrono::Duration::hours(24)).to_rfc3339());
            let expected_access = access_token.clone();
            let expected_refresh = refresh_token.clone();
            let expected_cid = client_id.clone();
            let expected_csec = client_secret.clone();
            let new_access_for_write = new_access.clone();
            let new_refresh_for_write = effective_refresh.clone();
            let this_for_write = this.clone();
            let matches_expected = {
                let expected_access = expected_access.clone();
                let expected_refresh = expected_refresh.clone();
                let expected_cid = expected_cid.clone();
                let expected_csec = expected_csec.clone();
                move |secrets: &velvet_plugins::SecretConfig| {
                    secret_for_slot("realdebrid", secrets) == Some(expected_access.as_str())
                        && secret_for_slot("realdebrid_refresh_token", secrets)
                            == Some(expected_refresh.as_str())
                        && secret_for_slot("realdebrid_client_id", secrets)
                            == Some(expected_cid.as_str())
                        && secret_for_slot("realdebrid_client_secret", secrets)
                            == Some(expected_csec.as_str())
                }
            };
            let matches_persisted = matches_expected.clone();
            let rotate_result = tokio::task::spawn_blocking(move || {
                crate::commit_oauth_secret_rotation(
                    &this_for_write.secret_updates,
                    &this_for_write.secrets,
                    &this_for_write.secrets_path,
                    &this_for_write.plugins,
                    &this_for_write.trakt_account,
                    &this_for_write.health,
                    true,
                    matches_expected,
                    matches_persisted,
                    |secrets| {
                        secrets.realdebrid_api_key = Some(new_access_for_write.clone());
                        secrets.extra_slots.insert(
                            "realdebrid_refresh_token".into(),
                            new_refresh_for_write.clone(),
                        );
                        secrets
                            .extra_slots
                            .insert("realdebrid_client_id".into(), expected_cid.clone());
                        secrets
                            .extra_slots
                            .insert("realdebrid_client_secret".into(), expected_csec.clone());
                        secrets
                            .extra_slots
                            .insert("realdebrid_expires_at".into(), new_expires.clone());
                        Ok(())
                    },
                )
            })
            .await;
            match rotate_result {
                Ok(Ok(true)) => {
                    // Post-rotation cooldown on the freshly minted credential:
                    // suppresses repeated forced 401/403 rotations if the
                    // account itself is locked/free/denied, while still
                    // allowing normal pre-expiry refresh when `expires_at` nears.
                    let next_fp = realdebrid_oauth_fingerprint(
                        &new_access,
                        &effective_refresh,
                        &client_id,
                        &client_secret,
                    );
                    set_backoff(RD_REFRESH_FORCED_COOLDOWN, next_fp, true);
                    Some(new_access)
                }
                Ok(Ok(false)) => {
                    // Slot changed or cleared concurrently (in memory or on disk);
                    // back off for 15m if in-memory still holds the stale token so
                    // an external disk edit does not waste token exchanges every minute.
                    let current = {
                        let secrets = this.secrets.read().unwrap_or_else(|e| e.into_inner());
                        secret_for_slot("realdebrid", &secrets).map(str::to_owned)
                    };
                    if current.as_deref() == Some(access_token.as_str()) {
                        set_backoff(RD_REFRESH_REVOKED_BACKOFF, fingerprint, false);
                        record_forced_auth_failure();
                    }
                    current
                }
                Ok(Err(err)) => {
                    set_backoff(RD_REFRESH_TRANSIENT_BACKOFF, fingerprint, false);
                    record_forced_auth_failure();
                    tracing::warn!(error = %err, "could not persist rotated Real-Debrid token");
                    Some(access_token)
                }
                Err(err) => {
                    set_backoff(RD_REFRESH_TRANSIENT_BACKOFF, fingerprint, false);
                    record_forced_auth_failure();
                    tracing::warn!(error = %err, "Real-Debrid token rotation task failed");
                    Some(access_token)
                }
            }
        });
        match handle.await {
            Ok(result) => result,
            Err(err) => {
                tracing::warn!(error = %err, "Real-Debrid token rotation join failed");
                let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
                secret_for_slot("realdebrid", &secrets).map(str::to_owned)
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CachedTraktAccount {
    pub fingerprint: String,
    pub account: ProviderAccountInfo,
}

/// Non-secret SHA-256 fingerprint binding cached Trakt account metadata to the
/// active `(client_id, access_token)` pair without storing any credential.
pub(crate) fn trakt_session_fingerprint(client_id: &str, access_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"velvet:trakt-session:v1:");
    hasher.update(client_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(access_token.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn trakt_fingerprint_from_secrets(
    secrets: &velvet_plugins::SecretConfig,
) -> Option<String> {
    let client_id = secret_for_slot("trakt", secrets)?;
    let access_token = secret_for_slot("trakt_access_token", secrets)?;
    Some(trakt_session_fingerprint(client_id, access_token))
}

const TOKEN_TTL: Duration = Duration::from_secs(15 * 60);
const FIRST_RUN_TOKEN_TTL: Duration = Duration::from_secs(30 * 60);
const SESSION_TTL: Duration = Duration::from_secs(15 * 60);
const SESSION_CAPACITY: usize = 16;
const TOKEN_CAPACITY: usize = 16;
const RD_CLIENT_ID: &str = "X245A4XAIBGVM";
const RD_GRANT: &str = "http://oauth.net/grant_type/device/1.0";
pub(crate) const FIRST_RUN_LINK: &str = "first-run-setup.url";

pub(crate) fn new_token() -> Result<[u8; 32]> {
    let mut token = [0; 32];
    getrandom::fill(&mut token).map_err(|_| anyhow!("system randomness unavailable"))?;
    Ok(token)
}

pub(crate) fn remove_first_run_link(data_dir: &Path) -> Result<()> {
    match std::fs::remove_file(data_dir.join(FIRST_RUN_LINK)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[derive(Default)]
pub(crate) struct SetupTokens(Mutex<VecDeque<([u8; 32], Instant)>>);

impl SetupTokens {
    fn mint(&self, now: Instant, ttl: Duration) -> Result<String> {
        let token = new_token()?;
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(_, expiry)| *expiry > now);
        if entries.len() == TOKEN_CAPACITY {
            entries.pop_front();
        }
        entries.push_back((token, now + ttl));
        Ok(token.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub(crate) fn revoke_all(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn authorized(&self, token: &str, now: Instant) -> bool {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let mut decoded = [0; 32];
        for (i, byte) in decoded.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&token[i * 2..i * 2 + 2], 16).unwrap();
        }
        let mut tokens = self.0.lock().unwrap_or_else(|e| e.into_inner());
        tokens.retain(|(_, expiry)| *expiry > now);
        let matched = tokens
            .iter()
            .fold(subtle::Choice::from(0), |matched, (expected, _)| {
                matched | expected.ct_eq(&decoded)
            });
        bool::from(matched)
    }
}

impl BrainState {
    pub fn setup_status(&self) -> SetupStatusResponse {
        let needs_setup = self.needs_setup();
        let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
        let plugins = self.plugins.loaded_plugins();
        let installed = |role: &str| plugins.iter().any(|p| p.roles.iter().any(|r| r == role));
        SetupStatusResponse {
            needs_setup,
            require_auth: self.config.require_auth,
            scraper_plugin_installed: installed("scraper"),
            debrid_plugin_installed: installed("debrid"),
            playback_addon_configured: self.plugins.has_playback_addon(&secrets.addons),
            setup_token_required: self.setup_ever_completed()
                || self.config.require_auth
                || !needs_setup,
            setup_unlocked: false,
            brain_name: Some(self.config.name.clone()),
            lan_url: Some(self.pairing_info().lan_url),
            slots: KNOWN_SLOTS
                .iter()
                .map(|spec| {
                    let configured = secret_for_slot(spec.name, &secrets).is_some();
                    let (signed_in, app_credentials_configured, account) = match spec.name {
                        "trakt" => {
                            let has_token =
                                secret_for_slot("trakt_access_token", &secrets).is_some();
                            let has_app = configured
                                && secret_for_slot("trakt_client_secret", &secrets).is_some();
                            let account = if has_token {
                                self.cached_trakt_account_for_secrets(&secrets)
                            } else {
                                None
                            };
                            (has_token, Some(has_app), account)
                        }
                        "realdebrid" => (configured, None, None),
                        _ => (false, None, None),
                    };
                    SetupSlotInfo {
                        slot: spec.name.into(),
                        label: spec.label.into(),
                        role: spec.role.into(),
                        auth_mode: spec.auth_mode.into(),
                        docs_url: spec.docs_url.into(),
                        configured,
                        signed_in,
                        app_credentials_configured,
                        account,
                    }
                })
                .collect(),
        }
    }

    pub(crate) fn cached_trakt_account_for_secrets(
        &self,
        secrets: &velvet_plugins::SecretConfig,
    ) -> Option<ProviderAccountInfo> {
        let current_fp = trakt_fingerprint_from_secrets(secrets)?;
        let guard = self.trakt_account.read().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|entry| entry.fingerprint == current_fp)
            .map(|entry| entry.account.clone())
    }

    pub(crate) fn cached_trakt_account(&self) -> Option<ProviderAccountInfo> {
        let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
        self.cached_trakt_account_for_secrets(&secrets)
    }

    pub(crate) async fn set_trakt_account_for_session(
        &self,
        expected_fp: Option<&str>,
        account: Option<ProviderAccountInfo>,
    ) {
        let _write_guard = self.trakt_account_write.lock().await;
        let current_fp = {
            let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            trakt_fingerprint_from_secrets(&secrets)
        };
        match (account, expected_fp) {
            (Some(info), Some(fp)) => {
                // Reject late results if the user signed out or switched accounts in the meantime.
                if current_fp.as_deref() != Some(fp) {
                    return;
                }
                let entry = CachedTraktAccount {
                    fingerprint: fp.to_owned(),
                    account: info,
                };
                *self
                    .trakt_account
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = Some(entry.clone());
                if let Ok(encoded) = serde_json::to_string(&entry) {
                    let _ = self.db.kv_set(TRAKT_ACCOUNT_KV_KEY, &encoded).await;
                }
            }
            (Some(_), None) => {}
            (None, Some(fp)) => {
                if current_fp.as_deref() == Some(fp) || current_fp.is_none() {
                    *self
                        .trakt_account
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    let _ = self.db.kv_delete(TRAKT_ACCOUNT_KV_KEY).await;
                }
            }
            (None, None) => {
                *self
                    .trakt_account
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                let _ = self.db.kv_delete(TRAKT_ACCOUNT_KV_KEY).await;
            }
        }
    }

    pub(crate) async fn set_trakt_account(&self, account: Option<ProviderAccountInfo>) {
        let fp = {
            let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            trakt_fingerprint_from_secrets(&secrets)
        };
        self.set_trakt_account_for_session(fp.as_deref(), account)
            .await;
    }

    pub(crate) fn trakt_api_base(&self) -> String {
        self.device_auth.trakt_api_base()
    }

    pub(crate) fn realdebrid_api_base(&self) -> String {
        self.device_auth.realdebrid_api_base()
    }

    pub(crate) fn realdebrid_refresher(&self) -> RealDebridRefresher {
        RealDebridRefresher {
            provider_http: self.provider_http.clone(),
            oauth_base: self.device_auth.realdebrid.clone(),
            secrets: Arc::clone(&self.secrets),
            secret_updates: Arc::clone(&self.secret_updates),
            secrets_path: self.config.secrets_path.clone(),
            plugins: self.plugins.clone(),
            health: Arc::clone(&self.health),
            trakt_account: Arc::clone(&self.trakt_account),
            lock: Arc::clone(&self.realdebrid_refresh_lock),
            backoff: Arc::clone(&self.realdebrid_refresh_backoff),
        }
    }

    /// Active Real-Debrid access token when configured via OAuth device-code
    /// (all refresh fields present), or `None` for permanent `/apitoken` setups.
    pub(crate) fn realdebrid_oauth_access_token(&self) -> Option<String> {
        self.realdebrid_refresher().oauth_access_token()
    }

    /// True when the active Real-Debrid credentials are an OAuth device-code
    /// session whose forced 401 rotation is not currently suppressed by backoff
    /// or post-rotation cooldown. Callers pass an already-held `secrets` read
    /// guard so lock ordering stays `secrets -> realdebrid_refresh_backoff`.
    pub(crate) fn can_attempt_realdebrid_forced_refresh(
        &self,
        secrets: &velvet_plugins::SecretConfig,
    ) -> bool {
        let (Some(access), Some(refresh), Some(cid), Some(csec)) = (
            secret_for_slot("realdebrid", secrets),
            secret_for_slot("realdebrid_refresh_token", secrets),
            secret_for_slot("realdebrid_client_id", secrets),
            secret_for_slot("realdebrid_client_secret", secrets),
        ) else {
            return false;
        };
        let fp = realdebrid_oauth_fingerprint(access, refresh, cid, csec);
        let guard = self
            .realdebrid_refresh_backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        !matches!(*guard, Some(entry) if entry.fingerprint == fp && Instant::now() < entry.until)
    }

    /// Returns the active Real-Debrid access token, serially refreshing OAuth
    /// device-code sessions ahead of expiry or on a matching 401 token failure.
    /// Permanent `/apitoken` users return immediately with zero network/disk I/O.
    pub(crate) async fn refresh_realdebrid_token_if_needed(
        &self,
        trigger: RealDebridRefreshTrigger<'_>,
    ) -> Option<String> {
        self.realdebrid_refresher().refresh_if_needed(trigger).await
    }

    /// Returns `(client_id, access_token)` for Trakt, serially refreshing via
    /// the stored `trakt_refresh_token` if `force_if_token` matches the active
    /// access token or the token is expired, malformed, or expiring within two hours.
    pub(crate) async fn refresh_trakt_token_if_needed(
        self: &Arc<Self>,
        force_if_token: Option<&str>,
    ) -> Option<(String, String)> {
        let refresh_guard = self.trakt_refresh_lock.clone().lock_owned().await;
        let (client_id, access_token, refresh_token, client_secret, expires_at) = {
            let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            let client_id = secret_for_slot("trakt", &secrets)?.to_owned();
            let access_token = secret_for_slot("trakt_access_token", &secrets)?.to_owned();
            let refresh_token = secret_for_slot("trakt_refresh_token", &secrets).map(str::to_owned);
            let client_secret = secret_for_slot("trakt_client_secret", &secrets).map(str::to_owned);
            let expires_at = secret_for_slot("trakt_expires_at", &secrets).map(str::to_owned);
            (
                client_id,
                access_token,
                refresh_token,
                client_secret,
                expires_at,
            )
        };
        // Only honor a forced 401 refresh if the active token is still the one
        // that failed; avoids double-rotation or rotating a newly switched account.
        let force = force_if_token.is_some_and(|failed| failed == access_token);
        let needs_refresh = force
            || match expires_at.as_deref() {
                Some(ts) => match chrono::DateTime::parse_from_rfc3339(ts) {
                    Ok(exp) => exp <= chrono::Utc::now() + chrono::Duration::hours(2),
                    Err(_) => true,
                },
                None => false,
            };
        if !needs_refresh {
            return Some((client_id, access_token));
        }
        let (Some(refresh_token), Some(client_secret)) = (refresh_token, client_secret) else {
            return Some((client_id, access_token));
        };
        let prev_account = self.cached_trakt_account();
        let state = self.clone();
        // Run the actual OAuth rotation + commit in a detached task that owns
        // `refresh_guard` through persistence: dropping the waiter (e.g. doctor's
        // 7s budget or a cancelled HTTP validate request) never discards a rotated
        // refresh token mid-flight or releases the lock early for a duplicate POST.
        let handle = tokio::spawn(async move {
            let _refresh_guard = refresh_guard;
            let request = state
                .provider_http
                .post(format!("{}/token", state.device_auth.trakt))
                .json(&json!({
                    "refresh_token": refresh_token,
                    "client_id": client_id,
                    "client_secret": client_secret,
                    "redirect_uri": TRAKT_REFRESH_REDIRECT_URI,
                    "grant_type": "refresh_token",
                }));
            let Ok((status, data)) = request_json::<AccessToken>(request).await else {
                return Some((client_id, access_token));
            };
            if !status.is_success() {
                return Some((client_id, access_token));
            }
            let Ok(token) = authorized_token(data, None, None) else {
                return Some((client_id, access_token));
            };
            let new_access = token.access_token.clone();
            let new_refresh = token.refresh_token.clone();
            let new_expires = token
                .expires_at
                .clone()
                .unwrap_or_else(|| (chrono::Utc::now() + chrono::Duration::hours(24)).to_rfc3339());
            let expected_cid = client_id.clone();
            let expected_access = access_token.clone();
            let new_access_for_write = new_access.clone();
            let state_for_write = state.clone();
            // Atomic metadata-only rotation: skips disk write and cache flush on
            // concurrent sign-out/account change, and avoids flushing unrelated
            // playback/resolve/seasons/Radar caches on routine token refresh.
            let rotate_result = tokio::task::spawn_blocking(move || {
                state_for_write.try_change_secrets(
                    true,
                    true,
                    |secrets| {
                        secret_for_slot("trakt", secrets) == Some(expected_cid.as_str())
                            && secret_for_slot("trakt_access_token", secrets)
                                == Some(expected_access.as_str())
                    },
                    |secrets| {
                        secrets
                            .extra_slots
                            .insert("trakt_access_token".into(), new_access_for_write.clone());
                        if let Some(ref next_refresh) = new_refresh {
                            secrets
                                .extra_slots
                                .insert("trakt_refresh_token".into(), next_refresh.clone());
                        }
                        secrets
                            .extra_slots
                            .insert("trakt_expires_at".into(), new_expires.clone());
                        Ok(())
                    },
                    || {},
                )
            })
            .await;
            match rotate_result {
                Ok(Ok(true)) => {
                    // Persist cached account metadata under the rotated session fingerprint.
                    if let Some(acct) = prev_account {
                        let new_fp = trakt_session_fingerprint(&client_id, &new_access);
                        state
                            .set_trakt_account_for_session(Some(&new_fp), Some(acct))
                            .await;
                    }
                    Some((client_id, new_access))
                }
                Ok(Ok(false)) => {
                    // Account changed or signed out concurrently; return whatever is currently active.
                    let secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
                    let cur_cid = secret_for_slot("trakt", &secrets)?.to_owned();
                    let cur_tok = secret_for_slot("trakt_access_token", &secrets)?.to_owned();
                    Some((cur_cid, cur_tok))
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "could not persist rotated Trakt token");
                    Some((client_id, access_token))
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Trakt token rotation task failed");
                    Some((client_id, access_token))
                }
            }
        });
        match handle.await {
            Ok(result) => result,
            Err(err) => {
                tracing::warn!(error = %err, "Trakt token rotation join failed");
                let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
                let cur_cid = secret_for_slot("trakt", &secrets)?.to_owned();
                let cur_tok = secret_for_slot("trakt_access_token", &secrets)?.to_owned();
                Some((cur_cid, cur_tok))
            }
        }
    }

    /// Best-effort single-flight background warm when a Trakt OAuth token is
    /// already configured (e.g. upgraded brain) but account info isn't cached yet.
    /// Callers must only invoke this for authenticated/unlocked requests.
    pub(crate) fn warm_trakt_account_if_missing(self: &Arc<Self>) {
        let has_token = {
            let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            trakt_fingerprint_from_secrets(&secrets).is_some()
        };
        if !has_token || self.cached_trakt_account().is_some() {
            return;
        }
        {
            let mut last = self
                .trakt_warm_last_attempt
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|at| at.elapsed() < TRAKT_WARM_BACKOFF) {
                return;
            }
            *last = Some(Instant::now());
        }
        let Some(guard) = self.try_begin_job("trakt-account-warm") else {
            return;
        };
        let state = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let Some((client_id, access_token)) = state.refresh_trakt_token_if_needed(None).await
            else {
                return;
            };
            let base = state.trakt_api_base();
            let (status, account) = providers::validate_with_account(
                &state.provider_http,
                "trakt",
                &client_id,
                Some(&access_token),
                Some(&base),
            )
            .await;
            if status == ProviderStatus::Ok
                && let Some(acct) = account
            {
                let fp = trakt_session_fingerprint(&client_id, &access_token);
                state
                    .set_trakt_account_for_session(Some(&fp), Some(acct))
                    .await;
                return;
            }
            if status == ProviderStatus::Invalid
                && let Some((cid2, tok2)) = state
                    .refresh_trakt_token_if_needed(Some(&access_token))
                    .await
                && tok2 != access_token
                && let Some(acct) =
                    providers::fetch_trakt_account(&state.provider_http, &cid2, &tok2, Some(&base))
                        .await
            {
                let fp = trakt_session_fingerprint(&cid2, &tok2);
                state
                    .set_trakt_account_for_session(Some(&fp), Some(acct))
                    .await;
            }
        });
    }

    pub fn mint_setup_token(&self) -> Result<SetupTokenResponse> {
        self.setup_token(TOKEN_TTL, &self.pairing_info().lan_url)
    }

    pub async fn write_first_run_setup_link(&self) -> Result<Option<PathBuf>> {
        let _completion = self.setup_completion_persisted.lock().await;
        if self.setup_ever_completed() || !self.needs_setup() {
            return Ok(None);
        }
        let setup = self.setup_token(FIRST_RUN_TOKEN_TTL, &self.pairing_info().lan_url)?;
        let path = self.config.data_dir.join(FIRST_RUN_LINK);
        config::write_atomic(&path, setup.setup_url.as_bytes(), false)?;
        Ok(Some(path))
    }

    fn setup_token(&self, ttl: Duration, lan_url: &str) -> Result<SetupTokenResponse> {
        let token = self.setup_tokens.mint(Instant::now(), ttl)?;
        Ok(SetupTokenResponse {
            expires_in_secs: ttl.as_secs(),
            setup_url: format!(
                "{}/remote#setup?token={token}",
                lan_url.trim_end_matches('/')
            ),
            token,
        })
    }

    pub(crate) fn setup_token_authorized(&self, token: &str) -> bool {
        self.setup_tokens.authorized(token, Instant::now())
    }

    pub async fn start_device_auth(
        &self,
        provider: &str,
        request: DeviceAuthStartRequest,
    ) -> Result<DeviceAuthStartResponse, DeviceAuthError> {
        let provider = {
            let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            Provider::configured(provider, request, &secrets)?
        };
        self.device_auth.start(&self.provider_http, provider).await
    }

    pub async fn poll_device_auth(
        self: &Arc<Self>,
        provider: &str,
        session_id: &str,
    ) -> Result<DeviceAuthPollResponse, DeviceAuthError> {
        let state = self.clone();
        let parsed_id = uuid::Uuid::parse_str(session_id).ok();
        let mut response = self
            .device_auth
            .poll_async(
                &self.provider_http,
                provider,
                session_id,
                move |provider, token, session_gen, expires| async move {
                    let is_trakt = matches!(provider, Provider::Trakt { .. });
                    let slot_name = provider.slot();
                    let state_detached = state.clone();
                    // Persist in a detached task so a dropped HTTP poll cannot
                    // cancel the disk write or lose the terminal receipt.
                    tokio::spawn(async move {
                        let state_for_write = state_detached.clone();
                        let committed = tokio::task::spawn_blocking(move || {
                            state_for_write.try_change_secrets(
                                true,
                                false,
                                |_| {
                                    !is_trakt
                                        || state_for_write.device_auth.trakt_generation()
                                            == session_gen
                                },
                                |secrets| provider.save(secrets, &token),
                                || {
                                    // Record the Authorized receipt atomically under
                                    // `secret_updates` so any dropped poll / retry
                                    // returns Authorized without duplicate save.
                                    if let Some(id) = parsed_id {
                                        state_for_write.device_auth.record_authorized_receipt(
                                            id,
                                            slot_name,
                                            expires,
                                            is_trakt,
                                            session_gen,
                                        );
                                    }
                                },
                            )
                        })
                        .await??;
                        if !committed {
                            return Ok(SaveOutcome::Outdated);
                        }
                        state_detached.persist_setup_completed_if_ready().await;
                        Ok(SaveOutcome::Saved(None))
                    })
                    .await?
                },
            )
            .await?;

        // Fetch optional Trakt /users/settings AFTER persistence and receipt are
        // already finalized, inside a detached task with a short wait budget so a
        // stalled profile fetch or dropped poll never blocks or loses approval.
        if provider == "trakt"
            && response.status == DeviceAuthStatus::Authorized
            && response.account.is_none()
        {
            let creds = {
                let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
                secret_for_slot("trakt", &secrets).and_then(|cid| {
                    secret_for_slot("trakt_access_token", &secrets)
                        .map(|tok| (cid.to_owned(), tok.to_owned()))
                })
            };
            if let Some((client_id, access_token)) = creds {
                let fp = trakt_session_fingerprint(&client_id, &access_token);
                let expected_gen = self.device_auth.trakt_generation();
                let state_bg = self.clone();
                let mut handle = tokio::spawn(async move {
                    let base = state_bg.trakt_api_base();
                    let acct = providers::fetch_trakt_account(
                        &state_bg.provider_http,
                        &client_id,
                        &access_token,
                        Some(&base),
                    )
                    .await;
                    if let Some(ref info) = acct {
                        state_bg
                            .set_trakt_account_for_session(Some(&fp), Some(info.clone()))
                            .await;
                        if let Some(id) = parsed_id {
                            state_bg.device_auth.attach_receipt_account(
                                id,
                                expected_gen,
                                info.clone(),
                            );
                        }
                    }
                    acct
                });
                if let Ok(Ok(Some(acct))) =
                    tokio::time::timeout(Duration::from_millis(1500), &mut handle).await
                {
                    response.account = Some(acct);
                }
            }
        }
        Ok(response)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceAuthError {
    InvalidProvider,
    TraktCredentials,
    Capacity,
    Upstream,
    Storage,
}

#[derive(Clone)]
pub(crate) struct AuthorizedToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub expires_at: Option<String>,
}

#[derive(Clone)]
pub(crate) enum Provider {
    RealDebrid,
    Trakt {
        client_id: String,
        client_secret: String,
    },
}

impl Provider {
    pub(crate) fn configured(
        provider: &str,
        request: DeviceAuthStartRequest,
        secrets: &velvet_plugins::SecretConfig,
    ) -> Result<Self, DeviceAuthError> {
        match provider {
            "realdebrid" => Ok(Self::RealDebrid),
            "trakt" => {
                let client_id = request
                    .client_id
                    .as_deref()
                    .or_else(|| secret_for_slot("trakt", secrets));
                let client_secret = request
                    .client_secret
                    .as_deref()
                    .or_else(|| secret_for_slot("trakt_client_secret", secrets));
                Ok(Self::Trakt {
                    client_id: checked_credential(client_id)
                        .ok_or(DeviceAuthError::TraktCredentials)?,
                    client_secret: checked_credential(client_secret)
                        .ok_or(DeviceAuthError::TraktCredentials)?,
                })
            }
            _ => Err(DeviceAuthError::InvalidProvider),
        }
    }

    pub(crate) fn save(
        &self,
        secrets: &mut velvet_plugins::SecretConfig,
        token: &AuthorizedToken,
    ) -> Result<()> {
        config::set_secret_slot(
            secrets,
            self.slot(),
            Some(match self {
                Self::RealDebrid => token.access_token.clone(),
                Self::Trakt { client_id, .. } => client_id.clone(),
            }),
        )?;
        match self {
            Self::RealDebrid => {
                if let Some(refresh) = &token.refresh_token {
                    secrets
                        .extra_slots
                        .insert("realdebrid_refresh_token".into(), refresh.clone());
                }
                if let Some(client_id) = &token.client_id {
                    secrets
                        .extra_slots
                        .insert("realdebrid_client_id".into(), client_id.clone());
                }
                if let Some(client_secret) = &token.client_secret {
                    secrets
                        .extra_slots
                        .insert("realdebrid_client_secret".into(), client_secret.clone());
                }
                if let Some(expires_at) = &token.expires_at {
                    secrets
                        .extra_slots
                        .insert("realdebrid_expires_at".into(), expires_at.clone());
                }
            }
            Self::Trakt { client_secret, .. } => {
                secrets
                    .extra_slots
                    .insert("trakt_access_token".into(), token.access_token.clone());
                secrets
                    .extra_slots
                    .insert("trakt_client_secret".into(), client_secret.clone());
                if let Some(refresh) = &token.refresh_token {
                    secrets
                        .extra_slots
                        .insert("trakt_refresh_token".into(), refresh.clone());
                }
                if let Some(expires_at) = &token.expires_at {
                    secrets
                        .extra_slots
                        .insert("trakt_expires_at".into(), expires_at.clone());
                }
            }
        }
        Ok(())
    }

    fn slot(&self) -> &'static str {
        match self {
            Self::RealDebrid => "realdebrid",
            Self::Trakt { .. } => "trakt",
        }
    }
}

struct ActiveSession {
    expires: Instant,
    provider_slot: &'static str,
    session: Arc<AsyncMutex<Session>>,
}

pub(crate) enum SaveOutcome {
    Saved(Option<ProviderAccountInfo>),
    Outdated,
}

#[derive(Default)]
struct Sessions {
    active: HashMap<uuid::Uuid, ActiveSession>,
    receipts: VecDeque<(
        uuid::Uuid,
        &'static str,
        Instant,
        DeviceAuthStatus,
        Option<ProviderAccountInfo>,
    )>,
}

pub(crate) struct DeviceAuth {
    sessions: Mutex<Sessions>,
    trakt_generation: std::sync::atomic::AtomicU64,
    capacity: Arc<Semaphore>,
    realdebrid: String,
    trakt: String,
}

impl DeviceAuth {
    pub(crate) fn trakt_api_base(&self) -> String {
        let trimmed = self.trakt.trim_end_matches('/');
        trimmed.strip_suffix("/oauth").unwrap_or(trimmed).to_owned()
    }

    pub(crate) fn realdebrid_api_base(&self) -> String {
        let trimmed = self.realdebrid.trim_end_matches('/');
        trimmed
            .strip_suffix("/oauth/v2")
            .unwrap_or(trimmed)
            .to_owned()
    }

    #[cfg(test)]
    pub(crate) fn set_trakt_base(&mut self, base: String) {
        self.trakt = base;
    }

    #[cfg(test)]
    pub(crate) fn set_realdebrid_base(&mut self, base: String) {
        self.realdebrid = base;
    }

    pub(crate) fn trakt_generation(&self) -> u64 {
        self.trakt_generation
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn clear_trakt_sessions(&self) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        self.trakt_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        sessions
            .active
            .retain(|_, entry| entry.provider_slot != "trakt");
        sessions
            .receipts
            .retain(|(_, provider, _, _, _)| *provider != "trakt");
    }

    pub(crate) fn record_authorized_receipt(
        &self,
        id: uuid::Uuid,
        provider_slot: &'static str,
        expires: Instant,
        is_trakt: bool,
        session_gen: u64,
    ) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if is_trakt && self.trakt_generation() != session_gen {
            return;
        }
        sessions.active.remove(&id);
        sessions
            .receipts
            .retain(|(_, _, exp, _, _)| *exp > Instant::now());
        if sessions
            .receipts
            .iter()
            .any(|(key, slot, _, _, _)| *key == id && *slot == provider_slot)
        {
            return;
        }
        if sessions.receipts.len() == SESSION_CAPACITY {
            sessions.receipts.pop_front();
        }
        sessions.receipts.push_back((
            id,
            provider_slot,
            expires,
            DeviceAuthStatus::Authorized,
            None,
        ));
    }

    pub(crate) fn attach_receipt_account(
        &self,
        id: uuid::Uuid,
        expected_gen: u64,
        account: ProviderAccountInfo,
    ) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if self.trakt_generation() != expected_gen {
            return;
        }
        if let Some(entry) = sessions
            .receipts
            .iter_mut()
            .find(|(key, slot, _, _, _)| *key == id && *slot == "trakt")
        {
            entry.4 = Some(account);
        }
    }
}

impl Default for DeviceAuth {
    fn default() -> Self {
        Self {
            sessions: Mutex::default(),
            trakt_generation: std::sync::atomic::AtomicU64::new(0),
            capacity: Arc::new(Semaphore::new(SESSION_CAPACITY)),
            realdebrid: "https://api.real-debrid.com/oauth/v2".into(),
            trakt: "https://api.trakt.tv/oauth".into(),
        }
    }
}

struct Session {
    _permit: OwnedSemaphorePermit,
    provider: Provider,
    trakt_generation: u64,
    expires: Instant,
    next_poll: Instant,
    interval: Duration,
    stage: Stage,
}

enum Stage {
    Approval {
        device_code: String,
    },
    RealDebridExchange {
        code: String,
        client_id: String,
        client_secret: String,
    },
    Save(AuthorizedToken),
    Finished(DeviceAuthStatus, Option<ProviderAccountInfo>),
}

#[derive(Deserialize)]
struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_url: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct RealDebridCredentials {
    client_id: String,
    client_secret: String,
}

#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

impl DeviceAuth {
    pub(crate) async fn start(
        &self,
        http: &Client,
        provider: Provider,
    ) -> Result<DeviceAuthStartResponse, DeviceAuthError> {
        let start_gen = self.trakt_generation();
        self.sessions
            .lock()
            .unwrap()
            .active
            .retain(|_, entry| entry.expires > Instant::now());
        let permit = self
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| DeviceAuthError::Capacity)?;
        let request = match &provider {
            Provider::RealDebrid => http
                .get(format!("{}/device/code", self.realdebrid))
                .query(&[("client_id", RD_CLIENT_ID), ("new_credentials", "yes")]),
            Provider::Trakt { client_id, .. } => http
                .post(format!("{}/device/code", self.trakt))
                .json(&json!({ "client_id": client_id })),
        };
        let (status, data) = request_json::<DeviceCode>(request).await?;
        let code = data
            .filter(|_| status.is_success())
            .ok_or(DeviceAuthError::Upstream)?;
        let verification_url =
            url::Url::parse(&code.verification_url).map_err(|_| DeviceAuthError::Upstream)?;
        if verification_url.scheme() != "https"
            || verification_url.host().is_none()
            || !verification_url.username().is_empty()
            || verification_url.password().is_some()
            || code.expires_in == 0
            || checked_credential(Some(&code.device_code)).is_none()
            || code.user_code.is_empty()
            || code.user_code.len() > 128
            || code.user_code.chars().any(char::is_control)
        {
            return Err(DeviceAuthError::Upstream);
        }
        let now = Instant::now();
        let ttl = Duration::from_secs(code.expires_in.min(SESSION_TTL.as_secs()));
        let interval = Duration::from_secs(code.interval.clamp(1, SESSION_TTL.as_secs()));
        let id = uuid::Uuid::new_v4();
        let expires = now + ttl;
        let provider_slot = provider.slot();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .insert(
                id,
                ActiveSession {
                    expires,
                    provider_slot,
                    session: Arc::new(AsyncMutex::new(Session {
                        _permit: permit,
                        provider,
                        trakt_generation: start_gen,
                        expires,
                        next_poll: now + interval,
                        interval,
                        stage: Stage::Approval {
                            device_code: code.device_code,
                        },
                    })),
                },
            );
        Ok(DeviceAuthStartResponse {
            session_id: id.to_string(),
            user_code: code.user_code,
            verification_url: verification_url.into(),
            expires_in_secs: ttl.as_secs(),
            interval_secs: interval.as_secs(),
        })
    }

    pub(crate) async fn poll(
        &self,
        http: &Client,
        provider: &str,
        session_id: &str,
        save: impl FnOnce(&Provider, &AuthorizedToken) -> Result<()>,
    ) -> Result<DeviceAuthPollResponse, DeviceAuthError> {
        self.poll_async(
            http,
            provider,
            session_id,
            |provider, token, _, _| async move {
                save(&provider, &token)?;
                let account = match &provider {
                    Provider::Trakt { client_id, .. } => {
                        let base = self.trakt_api_base();
                        providers::fetch_trakt_account(
                            http,
                            client_id,
                            &token.access_token,
                            Some(&base),
                        )
                        .await
                    }
                    Provider::RealDebrid => None,
                };
                Ok(SaveOutcome::Saved(account))
            },
        )
        .await
    }

    pub(crate) async fn poll_async<F, Fut>(
        &self,
        http: &Client,
        provider: &str,
        session_id: &str,
        save: F,
    ) -> Result<DeviceAuthPollResponse, DeviceAuthError>
    where
        F: FnOnce(Provider, AuthorizedToken, u64, Instant) -> Fut,
        Fut: std::future::Future<Output = Result<SaveOutcome>>,
    {
        if !matches!(provider, "realdebrid" | "trakt") {
            return Err(DeviceAuthError::InvalidProvider);
        }
        let Ok(id) = uuid::Uuid::parse_str(session_id) else {
            return Ok(poll_response(DeviceAuthStatus::Expired, None, None));
        };
        let session = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, _, _, status, account)) =
                sessions.receipts.iter().find(|(key, slot, expires, _, _)| {
                    *key == id && *slot == provider && *expires > Instant::now()
                })
            {
                return Ok(poll_response(*status, None, account.clone()));
            }
            sessions.active.get(&id).map(|entry| entry.session.clone())
        };
        let Some(session) = session else {
            return Ok(poll_response(DeviceAuthStatus::Expired, None, None));
        };
        let Ok(mut session) = session.try_lock() else {
            return Ok(poll_response(DeviceAuthStatus::Pending, Some(1), None));
        };
        let is_trakt = matches!(session.provider, Provider::Trakt { .. });
        if session.provider.slot() != provider
            || Instant::now() >= session.expires
            || (is_trakt && self.trakt_generation() != session.trakt_generation)
        {
            return Ok(poll_response(DeviceAuthStatus::Expired, None, None));
        }
        if let Stage::Finished(status, ref account) = session.stage {
            return Ok(poll_response(status, None, account.clone()));
        }
        let now = Instant::now();
        if !matches!(session.stage, Stage::Save(_)) && now < session.next_poll {
            return Ok(poll_response(
                DeviceAuthStatus::Pending,
                Some((session.next_poll - now).as_secs().max(1)),
                None,
            ));
        }
        session.next_poll = now + session.interval;
        let expires = session.expires;
        let status =
            match tokio::time::timeout_at(expires.into(), self.advance(http, &mut session)).await {
                Ok(result) => result?,
                Err(_) => DeviceAuthStatus::Expired,
            };
        let (mut status, mut account) = if let Stage::Save(token) = &session.stage {
            if is_trakt && self.trakt_generation() != session.trakt_generation {
                (DeviceAuthStatus::Expired, None)
            } else {
                match save(
                    session.provider.clone(),
                    token.clone(),
                    session.trakt_generation,
                    session.expires,
                )
                .await
                .map_err(|_| DeviceAuthError::Storage)?
                {
                    SaveOutcome::Saved(account) => (DeviceAuthStatus::Authorized, account),
                    SaveOutcome::Outdated => (DeviceAuthStatus::Expired, None),
                }
            }
        } else {
            (status, None)
        };
        if status != DeviceAuthStatus::Pending {
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if is_trakt && self.trakt_generation() != session.trakt_generation {
                status = DeviceAuthStatus::Expired;
                account = None;
            }
            session.stage = Stage::Finished(status, account.clone());
            sessions.active.remove(&id);
            if status != DeviceAuthStatus::Expired {
                sessions
                    .receipts
                    .retain(|(_, _, expires, _, _)| *expires > Instant::now());
                if let Some(existing) = sessions
                    .receipts
                    .iter_mut()
                    .find(|(key, slot, _, _, _)| *key == id && *slot == session.provider.slot())
                {
                    existing.3 = status;
                    if account.is_some() {
                        existing.4 = account.clone();
                    }
                } else {
                    if sessions.receipts.len() == SESSION_CAPACITY {
                        sessions.receipts.pop_front();
                    }
                    sessions.receipts.push_back((
                        id,
                        session.provider.slot(),
                        session.expires,
                        status,
                        account.clone(),
                    ));
                }
            }
        }
        Ok(poll_response(
            status,
            (status == DeviceAuthStatus::Pending).then(|| session.interval.as_secs()),
            account,
        ))
    }

    async fn advance(
        &self,
        http: &Client,
        session: &mut Session,
    ) -> Result<DeviceAuthStatus, DeviceAuthError> {
        if let Stage::Approval { device_code } = &session.stage {
            match &session.provider {
                Provider::RealDebrid => {
                    let request = http
                        .get(format!("{}/device/credentials", self.realdebrid))
                        .query(&[("client_id", RD_CLIENT_ID), ("code", device_code)]);
                    let (status, credentials) =
                        request_json::<RealDebridCredentials>(request).await?;
                    if !status.is_success() {
                        return poll_status(session, status, false);
                    }
                    let credentials = credentials.ok_or(DeviceAuthError::Upstream)?;
                    session.stage = Stage::RealDebridExchange {
                        code: device_code.clone(),
                        client_id: credentials.client_id,
                        client_secret: credentials.client_secret,
                    };
                }
                Provider::Trakt {
                    client_id,
                    client_secret,
                } => {
                    let request = http.post(format!("{}/device/token", self.trakt))
                        .json(&json!({ "code": device_code, "client_id": client_id, "client_secret": client_secret }));
                    let (status, token) = request_json::<AccessToken>(request).await?;
                    if !status.is_success() {
                        return poll_status(session, status, true);
                    }
                    session.stage = Stage::Save(authorized_token(token, None, None)?);
                }
            }
        }
        if let Stage::RealDebridExchange {
            code,
            client_id,
            client_secret,
        } = &session.stage
        {
            let rd_client_id = client_id.clone();
            let rd_client_secret = client_secret.clone();
            let request = http.post(format!("{}/token", self.realdebrid)).form(&[
                ("client_id", client_id.as_str()),
                ("client_secret", client_secret.as_str()),
                ("code", code.as_str()),
                ("grant_type", RD_GRANT),
            ]);
            let (status, token) = request_json::<AccessToken>(request).await?;
            if !status.is_success() {
                return Err(DeviceAuthError::Upstream);
            }
            session.stage = Stage::Save(authorized_token(
                token,
                Some(rd_client_id),
                Some(rd_client_secret),
            )?);
        }
        Ok(DeviceAuthStatus::Pending)
    }
}

fn checked_credential(raw: Option<&str>) -> Option<String> {
    let value = raw?.trim();
    (!value.is_empty() && value.len() <= 8192 && !value.chars().any(char::is_control))
        .then(|| value.into())
}

fn authorized_token(
    token: Option<AccessToken>,
    client_id: Option<String>,
    client_secret: Option<String>,
) -> Result<AuthorizedToken, DeviceAuthError> {
    let token = token.ok_or(DeviceAuthError::Upstream)?;
    let access_token =
        checked_credential(Some(token.access_token.as_str())).ok_or(DeviceAuthError::Upstream)?;
    let refresh_token = checked_credential(token.refresh_token.as_deref());
    let expires_at = token
        .expires_in
        .filter(|secs| *secs > 0 && *secs <= 365 * 24 * 3600)
        .map(|secs| (chrono::Utc::now() + chrono::Duration::seconds(secs as i64)).to_rfc3339());
    Ok(AuthorizedToken {
        access_token,
        refresh_token,
        client_id: checked_credential(client_id.as_deref()),
        client_secret: checked_credential(client_secret.as_deref()),
        expires_at,
    })
}

fn poll_response(
    status: DeviceAuthStatus,
    retry_after_secs: Option<u64>,
    account: Option<ProviderAccountInfo>,
) -> DeviceAuthPollResponse {
    DeviceAuthPollResponse {
        status,
        retry_after_secs,
        account,
    }
}

fn poll_status(
    session: &mut Session,
    status: StatusCode,
    trakt: bool,
) -> Result<DeviceAuthStatus, DeviceAuthError> {
    match status.as_u16() {
        400 => Ok(DeviceAuthStatus::Pending),
        403 if !trakt => Ok(DeviceAuthStatus::Pending),
        404 | 409 | 410 => Ok(DeviceAuthStatus::Expired),
        418 => Ok(DeviceAuthStatus::Denied),
        429 => {
            session.interval = (session.interval + Duration::from_secs(5)).min(SESSION_TTL);
            session.next_poll = Instant::now() + session.interval;
            Ok(DeviceAuthStatus::Pending)
        }
        _ => Err(DeviceAuthError::Upstream),
    }
}

async fn request_json<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<(StatusCode, Option<T>), DeviceAuthError> {
    let (status, _, data) = request_json_with_retry_after(request).await?;
    Ok((status, data))
}

async fn request_json_with_retry_after<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<(StatusCode, Option<u64>, Option<T>), DeviceAuthError> {
    let response = request
        .timeout(providers::PROVIDER_TIMEOUT)
        .send()
        .await
        .map_err(|_| DeviceAuthError::Upstream)?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok()?.parse::<u64>().ok());
    let data = if status.is_success() {
        providers::bounded_json(response).await
    } else {
        None
    };
    Ok((status, retry_after, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Form, Json, Router,
        extract::Query,
        response::IntoResponse,
        routing::{get, post},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use velvet_plugins::{SecretConfig, secret_for_slot};

    fn device_code() -> serde_json::Value {
        json!({
            "device_code": "private-device-code",
            "user_code": "USER-CODE",
            "verification_url": "https://provider.example/activate",
            "expires_in": 1800,
            "interval": 1,
        })
    }

    async fn mock_server(routes: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async { axum::serve(listener, routes).await.unwrap() });
        (url, task)
    }

    /// Remove the data directory once detached and aborted tasks have let go of
    /// the state too. Until then the database in it is open.
    async fn close(brain: Arc<BrainState>, dir: &Path) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(&brain) > 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("a background task still holds the state");
        drop(brain);
        std::fs::remove_dir_all(dir).unwrap();
    }

    async fn allow_poll(auth: &DeviceAuth, session_id: &str) {
        let id = uuid::Uuid::parse_str(session_id).unwrap();
        let session = auth
            .sessions
            .lock()
            .unwrap()
            .active
            .get(&id)
            .unwrap()
            .session
            .clone();
        session.lock().await.next_poll = Instant::now();
    }

    #[test]
    fn setup_token_checks_entropy_shape_expiry_and_lifetime() {
        let tokens = SetupTokens::default();
        let now = Instant::now();
        let first = tokens.mint(now, FIRST_RUN_TOKEN_TTL).unwrap();
        let normal = tokens.mint(now, TOKEN_TTL).unwrap();
        assert_eq!(first.len(), 64);
        assert_ne!(first, normal);
        assert!(tokens.authorized(&normal, now));
        assert!(!tokens.authorized(&"g".repeat(64), now));
        assert!(!tokens.authorized(&"0".repeat(64), now));
        assert!(!tokens.authorized(&normal, now + TOKEN_TTL));
        assert!(tokens.authorized(&first, now + TOKEN_TTL));
        assert!(!tokens.authorized(&first, now + FIRST_RUN_TOKEN_TTL));
    }

    #[tokio::test]
    async fn realdebrid_pending_then_exchange_persists_and_hot_reloads() {
        let polls = Arc::new(AtomicUsize::new(0));
        let count = polls.clone();
        let (base, server) = mock_server(
            Router::new()
                .route(
                    "/device/code",
                    get(|Query(query): Query<HashMap<String, String>>| async move {
                        assert_eq!(query["client_id"], RD_CLIENT_ID);
                        assert_eq!(query["new_credentials"], "yes");
                        Json(device_code())
                    }),
                )
                .route(
                    "/device/credentials",
                    get(move |Query(query): Query<HashMap<String, String>>| {
                        let count = count.clone();
                        async move {
                            assert_eq!(query["client_id"], RD_CLIENT_ID);
                            assert_eq!(query["code"], "private-device-code");
                            if count.fetch_add(1, Ordering::Relaxed) == 0 {
                                return StatusCode::FORBIDDEN.into_response();
                            }
                            Json(json!({"client_id": "rd-client", "client_secret": "rd-secret"}))
                                .into_response()
                        }
                    }),
                )
                .route(
                    "/token",
                    post(|Form(form): Form<HashMap<String, String>>| async move {
                        assert_eq!(form["client_id"], "rd-client");
                        assert_eq!(form["client_secret"], "rd-secret");
                        assert_eq!(form["code"], "private-device-code");
                        assert_eq!(form["grant_type"], RD_GRANT);
                        Json(json!({"access_token": "rotated-rd-token"}))
                    }),
                ),
        )
        .await;
        let dir = std::env::temp_dir().join(format!("velvet-oauth-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut brain = BrainState::new(cfg, SecretConfig::default()).await.unwrap();
        brain.device_auth.realdebrid = base;
        let brain = Arc::new(brain);
        let start = brain
            .start_device_auth("realdebrid", DeviceAuthStartRequest::default())
            .await
            .unwrap();
        assert_eq!(start.expires_in_secs, SESSION_TTL.as_secs());
        assert_eq!(start.user_code, "USER-CODE");
        assert!(
            !serde_json::to_string(&start)
                .unwrap()
                .contains("private-device-code")
        );

        let poll = || brain.poll_device_auth("realdebrid", &start.session_id);
        assert_eq!(poll().await.unwrap().status, DeviceAuthStatus::Pending);
        assert_eq!(polls.load(Ordering::Relaxed), 0);
        allow_poll(&brain.device_auth, &start.session_id).await;
        assert_eq!(poll().await.unwrap().status, DeviceAuthStatus::Pending);
        allow_poll(&brain.device_auth, &start.session_id).await;
        assert_eq!(poll().await.unwrap().status, DeviceAuthStatus::Authorized);
        assert_eq!(
            secret_for_slot("realdebrid", &brain.plugins.secrets_snapshot()),
            Some("rotated-rd-token")
        );
        assert_eq!(
            secret_for_slot(
                "realdebrid",
                &config::read_secrets_file(&brain.config.secrets_path).unwrap()
            ),
            Some("rotated-rd-token")
        );
        assert_eq!(
            brain.device_auth.capacity.available_permits(),
            SESSION_CAPACITY
        );
        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn trakt_bounds_sessions_handles_backoff_denial_and_retries_failed_storage() {
        let count = Arc::new(AtomicUsize::new(0));
        let polls = count.clone();
        let (base, server) = mock_server(Router::new()
            .route("/device/code", post(|Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body, json!({"client_id": "app-id"}));
                Json(device_code())
            }))
            .route("/device/token", post(move |Json(body): Json<serde_json::Value>| {
                let polls = polls.clone();
                async move {
                    assert_eq!(body, json!({"client_id": "app-id", "client_secret": "app-secret", "code": "private-device-code"}));
                    match polls.fetch_add(1, Ordering::Relaxed) {
                        0 => StatusCode::TOO_MANY_REQUESTS.into_response(),
                        1 => StatusCode::IM_A_TEAPOT.into_response(),
                        _ => Json(json!({"access_token": "private-trakt-token"})).into_response(),
                    }
                }
            }))).await;
        let auth = DeviceAuth {
            trakt: base,
            ..Default::default()
        };
        let client = providers::client().unwrap();
        let start = || {
            auth.start(
                &client,
                Provider::Trakt {
                    client_id: "app-id".into(),
                    client_secret: "app-secret".into(),
                },
            )
        };
        let mut sessions = Vec::new();
        for _ in 0..SESSION_CAPACITY {
            sessions.push(start().await.unwrap().session_id);
        }
        assert_eq!(start().await.unwrap_err(), DeviceAuthError::Capacity);
        let id = &sessions[0];
        assert_eq!(
            auth.poll(&client, "realdebrid", id, |_, _| unreachable!())
                .await
                .unwrap()
                .status,
            DeviceAuthStatus::Expired
        );
        allow_poll(&auth, id).await;
        let pending = auth
            .poll(&client, "trakt", id, |_, _| unreachable!())
            .await
            .unwrap();
        assert_eq!(pending.status, DeviceAuthStatus::Pending);
        assert_eq!(pending.retry_after_secs, Some(6));
        allow_poll(&auth, id).await;
        assert_eq!(
            auth.poll(&client, "trakt", id, |_, _| unreachable!())
                .await
                .unwrap()
                .status,
            DeviceAuthStatus::Denied
        );
        assert!(start().await.is_ok());

        let id = &sessions[1];
        allow_poll(&auth, id).await;
        assert_eq!(
            auth.poll(&client, "trakt", id, |_, _| anyhow::bail!("disk failure"))
                .await
                .unwrap_err(),
            DeviceAuthError::Storage
        );
        let result = auth
            .poll(&client, "trakt", id, |provider, token| {
                assert_eq!(provider.slot(), "trakt");
                assert_eq!(token.access_token, "private-trakt-token");
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(result.status, DeviceAuthStatus::Authorized);
        assert_eq!(
            auth.poll(&client, "trakt", id, |_, _| unreachable!())
                .await
                .unwrap()
                .status,
            DeviceAuthStatus::Authorized
        );
        assert_eq!(count.load(Ordering::Relaxed), 3);
        server.abort();
    }

    #[tokio::test]
    async fn trakt_oauth_fetches_and_caches_account_info_refreshes_and_clears() {
        let refreshes = Arc::new(AtomicUsize::new(0));
        let refreshes_srv = refreshes.clone();
        let (base, server) = mock_server(
            Router::new()
                .route(
                    "/oauth/device/code",
                    post(|Json(body): Json<serde_json::Value>| async move {
                        assert_eq!(body, json!({"client_id": "trakt-app-id"}));
                        Json(device_code())
                    }),
                )
                .route(
                    "/oauth/device/token",
                    post(|Json(body): Json<serde_json::Value>| async move {
                        assert_eq!(
                            body,
                            json!({
                                "client_id": "trakt-app-id",
                                "client_secret": "trakt-app-secret",
                                "code": "private-device-code"
                            })
                        );
                        Json(json!({
                            "access_token": "trakt-access-1",
                            "refresh_token": "trakt-refresh-1",
                            "expires_in": 60
                        }))
                    }),
                )
                .route(
                    "/oauth/token",
                    post(move |Json(body): Json<serde_json::Value>| {
                        let refreshes_srv = refreshes_srv.clone();
                        async move {
                            refreshes_srv.fetch_add(1, Ordering::Relaxed);
                            assert_eq!(body["grant_type"], "refresh_token");
                            assert_eq!(body["refresh_token"], "trakt-refresh-1");
                            assert_eq!(body["client_id"], "trakt-app-id");
                            assert_eq!(body["client_secret"], "trakt-app-secret");
                            assert_eq!(body["redirect_uri"], TRAKT_REFRESH_REDIRECT_URI);
                            // Omit refresh_token on purpose to verify the previous one is preserved.
                            Json(json!({
                                "access_token": "trakt-access-2",
                                "expires_in": 86400
                            }))
                        }
                    }),
                )
                .route(
                    "/users/settings",
                    get(|headers: axum::http::HeaderMap| async move {
                        assert_eq!(headers["trakt-api-key"], "trakt-app-id");
                        assert_eq!(headers["trakt-api-version"], "2");
                        assert_eq!(headers["authorization"], "Bearer trakt-access-1");
                        Json(json!({
                            "user": {
                                "username": "velvetfan",
                                "name": "Velvet Fan",
                                "vip": true,
                                "private": false,
                                "joined_at": "2020-01-15T00:00:00.000Z",
                                "ids": { "slug": "velvetfan" },
                                "images": { "avatar": { "full": "https://walter.trakt.tv/av.jpg" } }
                            }
                        }))
                    }),
                ),
        )
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-trakt-acct-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut brain = BrainState::new(cfg, SecretConfig::default()).await.unwrap();
        brain.device_auth.trakt = format!("{base}/oauth");
        let brain = Arc::new(brain);

        let started = brain
            .start_device_auth(
                "trakt",
                DeviceAuthStartRequest {
                    client_id: Some("trakt-app-id".into()),
                    client_secret: Some("trakt-app-secret".into()),
                },
            )
            .await
            .unwrap();
        allow_poll(&brain.device_auth, &started.session_id).await;
        let poll = brain
            .poll_device_auth("trakt", &started.session_id)
            .await
            .unwrap();
        assert_eq!(poll.status, DeviceAuthStatus::Authorized);
        let acct = poll.account.expect("trakt account info returned on poll");
        assert_eq!(acct.username, "velvetfan");
        assert_eq!(acct.name.as_deref(), Some("Velvet Fan"));
        assert_eq!(acct.vip, Some(true));

        let status = brain.setup_status();
        let slot = status.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert!(slot.configured);
        assert!(slot.signed_in);
        assert_eq!(slot.app_credentials_configured, Some(true));
        assert_eq!(
            slot.account.as_ref().map(|a| a.username.as_str()),
            Some("velvetfan")
        );

        // Expiring token (expires_in=60s < 2h window) refreshes automatically,
        // preserves refresh_token when omitted, and keeps cached account metadata.
        let (cid, tok) = brain.refresh_trakt_token_if_needed(None).await.unwrap();
        assert_eq!(cid, "trakt-app-id");
        assert_eq!(tok, "trakt-access-2");
        assert_eq!(refreshes.load(Ordering::Relaxed), 1);
        {
            let secrets = brain.secrets.read().unwrap();
            assert_eq!(
                secret_for_slot("trakt_refresh_token", &secrets),
                Some("trakt-refresh-1")
            );
        }
        assert_eq!(
            brain
                .cached_trakt_account()
                .as_ref()
                .map(|a| a.username.as_str()),
            Some("velvetfan")
        );

        // Late account publication for a stale fingerprint is ignored.
        let old_fp = trakt_session_fingerprint("trakt-app-id", "trakt-access-1");
        brain
            .set_trakt_account_for_session(
                Some(&old_fp),
                Some(ProviderAccountInfo {
                    username: "wronguser".into(),
                    name: None,
                    slug: None,
                    vip: None,
                    private: None,
                    joined_at: None,
                    avatar_url: None,
                }),
            )
            .await;
        assert_eq!(
            brain
                .cached_trakt_account()
                .as_ref()
                .map(|a| a.username.as_str()),
            Some("velvetfan")
        );

        // Signing out (session_only) removes tokens & account while preserving app credentials.
        brain.clear_trakt_session(true).unwrap();
        brain.set_trakt_account(None).await;
        let signed_out = brain.setup_status();
        let signed_out_slot = signed_out.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert!(signed_out_slot.configured);
        assert!(!signed_out_slot.signed_in);
        assert_eq!(signed_out_slot.app_credentials_configured, Some(true));
        assert!(signed_out_slot.account.is_none());

        // Replacing Client ID clears the old Client Secret so mismatched pairs cannot occur.
        brain
            .update_secret_slot("trakt", Some("trakt-app-id-2".into()), true)
            .unwrap();
        let replaced = brain.setup_status();
        let replaced_slot = replaced.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert!(replaced_slot.configured);
        assert!(!replaced_slot.signed_in);
        assert_eq!(replaced_slot.app_credentials_configured, Some(false));

        // Clearing the Trakt slot removes everything.
        brain.update_secret_slot("trakt", None, true).unwrap();
        brain.set_trakt_account(None).await;
        let cleared = brain.setup_status();
        let cleared_slot = cleared.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert!(!cleared_slot.configured);
        assert!(!cleared_slot.signed_in);
        assert_eq!(cleared_slot.app_credentials_configured, Some(false));
        assert!(cleared_slot.account.is_none());

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn trakt_refresh_does_not_resurrect_signed_out_session() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let entered_srv = entered.clone();
        let release_srv = release.clone();
        let (base, server) = mock_server(Router::new().route(
            "/oauth/token",
            post(move |Json(_body): Json<serde_json::Value>| {
                let entered_srv = entered_srv.clone();
                let release_srv = release_srv.clone();
                async move {
                    entered_srv.notify_one();
                    release_srv.notified().await;
                    Json(json!({
                        "access_token": "trakt-resurrected",
                        "refresh_token": "trakt-refresh-resurrected",
                        "expires_in": 86400
                    }))
                }
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-trakt-race-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut secrets = SecretConfig {
            trakt_client_id: Some("trakt-app-id".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("trakt_client_secret".into(), "trakt-app-secret".into());
        secrets
            .extra_slots
            .insert("trakt_access_token".into(), "trakt-access-old".into());
        secrets
            .extra_slots
            .insert("trakt_refresh_token".into(), "trakt-refresh-old".into());
        secrets.extra_slots.insert(
            "trakt_expires_at".into(),
            (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339(),
        );
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain.device_auth.trakt = format!("{base}/oauth");
        let brain = Arc::new(brain);

        let refresh_brain = brain.clone();
        let refresh_task =
            tokio::spawn(async move { refresh_brain.refresh_trakt_token_if_needed(None).await });

        entered.notified().await;
        // Sign out while the refresh HTTP request is in flight.
        brain.clear_trakt_session(true).unwrap();
        release.notify_one();

        let result = refresh_task.await.unwrap();
        assert!(
            result.is_none(),
            "in-flight refresh must return None after concurrent sign-out"
        );
        {
            let secrets = brain.secrets.read().unwrap();
            assert!(secret_for_slot("trakt_access_token", &secrets).is_none());
            assert!(secret_for_slot("trakt_refresh_token", &secrets).is_none());
            assert_eq!(secret_for_slot("trakt", &secrets), Some("trakt-app-id"));
        }

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn setup_status_does_not_deadlock_with_concurrent_secret_updates() {
        let dir = std::env::temp_dir().join(format!("velvet-rwlock-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let brain = Arc::new(BrainState::new(cfg, SecretConfig::default()).await.unwrap());
        let writer_brain = brain.clone();
        let reader_brain = brain.clone();

        tokio::time::timeout(Duration::from_secs(5), async move {
            let writer = tokio::task::spawn_blocking(move || {
                for i in 0..80 {
                    let val = if i % 2 == 0 {
                        Some(format!("trakt-id-{i}"))
                    } else {
                        None
                    };
                    writer_brain
                        .update_secret_slot("trakt", val, false)
                        .unwrap();
                }
            });
            let reader = tokio::task::spawn_blocking(move || {
                for _ in 0..160 {
                    let _ = reader_brain.setup_status();
                }
            });
            writer.await.unwrap();
            reader.await.unwrap();
        })
        .await
        .expect("setup_status must not deadlock against concurrent secret writes");

        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn trakt_clear_withholds_in_flight_poll_without_evicting_busy_realdebrid_poll() {
        let trakt_entered = Arc::new(tokio::sync::Notify::new());
        let trakt_release = Arc::new(tokio::sync::Notify::new());
        let rd_entered = Arc::new(tokio::sync::Notify::new());
        let rd_release = Arc::new(tokio::sync::Notify::new());

        let te = trakt_entered.clone();
        let tr = trakt_release.clone();
        let re = rd_entered.clone();
        let rr = rd_release.clone();

        let (base, server) = mock_server(
            Router::new()
                .route("/trakt/device/code", post(|| async { Json(device_code()) }))
                .route(
                    "/trakt/device/token",
                    post(move || {
                        let te = te.clone();
                        let tr = tr.clone();
                        async move {
                            te.notify_one();
                            tr.notified().await;
                            Json(json!({
                                "access_token": "stale-trakt-access",
                                "refresh_token": "stale-trakt-refresh",
                                "expires_in": 3600
                            }))
                        }
                    }),
                )
                .route(
                    "/rd/device/code",
                    get(|| async {
                        Json(json!({
                            "device_code": "rd-private-code",
                            "user_code": "RD-CODE",
                            "verification_url": "https://real-debrid.com/device",
                            "expires_in": 600,
                            "interval": 5
                        }))
                    }),
                )
                .route(
                    "/rd/device/credentials",
                    get(move || {
                        let re = re.clone();
                        let rr = rr.clone();
                        async move {
                            re.notify_one();
                            rr.notified().await;
                            Json(json!({
                                "client_id": "rd-client-id",
                                "client_secret": "rd-client-secret"
                            }))
                        }
                    }),
                )
                .route(
                    "/rd/token",
                    post(|| async {
                        Json(json!({
                            "access_token": "rd-access-token"
                        }))
                    }),
                ),
        )
        .await;

        let dir =
            std::env::temp_dir().join(format!("velvet-trakt-rd-race-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut brain = BrainState::new(cfg, SecretConfig::default()).await.unwrap();
        brain.device_auth.trakt = format!("{base}/trakt");
        brain.device_auth.realdebrid = format!("{base}/rd");
        let brain = Arc::new(brain);

        let trakt_started = brain
            .start_device_auth(
                "trakt",
                DeviceAuthStartRequest {
                    client_id: Some("trakt-app-id".into()),
                    client_secret: Some("trakt-app-secret".into()),
                },
            )
            .await
            .unwrap();
        let rd_started = brain
            .start_device_auth("realdebrid", DeviceAuthStartRequest::default())
            .await
            .unwrap();
        allow_poll(&brain.device_auth, &trakt_started.session_id).await;
        allow_poll(&brain.device_auth, &rd_started.session_id).await;

        let b1 = brain.clone();
        let ts_id = trakt_started.session_id.clone();
        let trakt_poll = tokio::spawn(async move { b1.poll_device_auth("trakt", &ts_id).await });

        let b2 = brain.clone();
        let rs_id = rd_started.session_id.clone();
        let rd_poll = tokio::spawn(async move { b2.poll_device_auth("realdebrid", &rs_id).await });

        trakt_entered.notified().await;
        rd_entered.notified().await;

        // While BOTH polls hold their session locks, sign out / clear Trakt.
        brain.clear_trakt_session(true).unwrap();

        trakt_release.notify_one();
        rd_release.notify_one();

        let trakt_res = trakt_poll.await.unwrap().unwrap();
        assert_eq!(
            trakt_res.status,
            DeviceAuthStatus::Expired,
            "cleared Trakt poll must not return Authorized"
        );
        // Re-polling must also not return a stale Authorized receipt.
        let trakt_repoll = brain
            .poll_device_auth("trakt", &trakt_started.session_id)
            .await
            .unwrap();
        assert_eq!(trakt_repoll.status, DeviceAuthStatus::Expired);

        let rd_res = rd_poll.await.unwrap().unwrap();
        assert_eq!(
            rd_res.status,
            DeviceAuthStatus::Authorized,
            "busy Real-Debrid session must survive Trakt clear"
        );
        {
            let secrets = brain.secrets.read().unwrap();
            assert!(secret_for_slot("trakt_access_token", &secrets).is_none());
            assert_eq!(
                secret_for_slot("realdebrid", &secrets),
                Some("rd-access-token")
            );
        }

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn trakt_approval_persists_and_records_receipt_when_account_lookup_stalls_and_poll_drops()
    {
        let token_hits = Arc::new(AtomicUsize::new(0));
        let token_hits_srv = token_hits.clone();
        let settings_entered = Arc::new(tokio::sync::Notify::new());
        let settings_entered_srv = settings_entered.clone();
        let settings_release = Arc::new(tokio::sync::Notify::new());
        let settings_release_srv = settings_release.clone();

        let (base, server) = mock_server(
            Router::new()
                .route("/oauth/device/code", post(|| async { Json(device_code()) }))
                .route(
                    "/oauth/device/token",
                    post(move || {
                        let hits = token_hits_srv.clone();
                        async move {
                            hits.fetch_add(1, Ordering::Relaxed);
                            Json(json!({
                                "access_token": "trakt-approved-once",
                                "refresh_token": "trakt-refresh-once",
                                "expires_in": 7200
                            }))
                        }
                    }),
                )
                .route(
                    "/users/settings",
                    get(move || {
                        let entered = settings_entered_srv.clone();
                        let release = settings_release_srv.clone();
                        async move {
                            entered.notify_one();
                            release.notified().await;
                            Json(json!({
                                "user": { "username": "delayeduser" }
                            }))
                        }
                    }),
                ),
        )
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-trakt-stall-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut brain = BrainState::new(cfg, SecretConfig::default()).await.unwrap();
        brain.device_auth.trakt = format!("{base}/oauth");
        let brain = Arc::new(brain);

        let started = brain
            .start_device_auth(
                "trakt",
                DeviceAuthStartRequest {
                    client_id: Some("trakt-app-id".into()),
                    client_secret: Some("trakt-app-secret".into()),
                },
            )
            .await
            .unwrap();
        allow_poll(&brain.device_auth, &started.session_id).await;

        let b1 = brain.clone();
        let sid = started.session_id.clone();
        let poll_handle = tokio::spawn(async move { b1.poll_device_auth("trakt", &sid).await });

        // Wait until optional /users/settings begins (which runs AFTER persistence + receipt).
        settings_entered.notified().await;
        // Simulate a client disconnecting / dropping the in-flight poll request.
        poll_handle.abort();
        let _ = poll_handle.await;

        // Re-polling must return Authorized immediately from the receipt without re-hitting /oauth/device/token.
        let repoll = brain
            .poll_device_auth("trakt", &started.session_id)
            .await
            .unwrap();
        assert_eq!(repoll.status, DeviceAuthStatus::Authorized);
        assert_eq!(token_hits.load(Ordering::Relaxed), 1);
        {
            let secrets = brain.secrets.read().unwrap();
            assert_eq!(
                secret_for_slot("trakt_access_token", &secrets),
                Some("trakt-approved-once")
            );
        }

        settings_release.notify_one();
        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn trakt_oauth_refresh_preserves_plugin_generations_caches_and_dedups_forced_refresh() {
        let refreshes = Arc::new(AtomicUsize::new(0));
        let refreshes_srv = refreshes.clone();
        let (base, server) = mock_server(Router::new().route(
            "/oauth/token",
            post(move || {
                let refreshes_srv = refreshes_srv.clone();
                async move {
                    let n = refreshes_srv.fetch_add(1, Ordering::Relaxed) + 1;
                    Json(json!({
                        "access_token": format!("trakt-access-{n}"),
                        "refresh_token": format!("trakt-refresh-{n}"),
                        "expires_in": 86400
                    }))
                }
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-trakt-gen-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut secrets = SecretConfig {
            trakt_client_id: Some("trakt-app-id".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("trakt_client_secret".into(), "trakt-app-secret".into());
        secrets
            .extra_slots
            .insert("trakt_access_token".into(), "trakt-access-0".into());
        secrets
            .extra_slots
            .insert("trakt_refresh_token".into(), "trakt-refresh-0".into());
        secrets.extra_slots.insert(
            "trakt_expires_at".into(),
            (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339(),
        );
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain.device_auth.trakt = format!("{base}/oauth");
        let brain = Arc::new(brain);

        let prov_gen_before = brain.plugins.provider_generation();
        let cred_gen_before = brain.plugins.credential_generation();

        // Proactive refresh rotates token without bumping plugin generations (so concurrent debrid resolves stay live).
        let (cid, tok) = brain.refresh_trakt_token_if_needed(None).await.unwrap();
        assert_eq!(cid, "trakt-app-id");
        assert_eq!(tok, "trakt-access-1");
        assert_eq!(refreshes.load(Ordering::Relaxed), 1);
        assert_eq!(brain.plugins.provider_generation(), prov_gen_before);
        assert_eq!(brain.plugins.credential_generation(), cred_gen_before);

        // Forced refresh for the already-rotated old token returns the new token without rotating a second time.
        let (cid2, tok2) = brain
            .refresh_trakt_token_if_needed(Some("trakt-access-0"))
            .await
            .unwrap();
        assert_eq!(cid2, "trakt-app-id");
        assert_eq!(tok2, "trakt-access-1");
        assert_eq!(refreshes.load(Ordering::Relaxed), 1);

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn trakt_startup_refresher_refreshes_expired_token_immediately() {
        let (base, server) = mock_server(Router::new().route(
            "/oauth/token",
            post(|| async {
                Json(json!({
                    "access_token": "trakt-startup-refreshed",
                    "refresh_token": "trakt-startup-refresh-2",
                    "expires_in": 86400
                }))
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-trakt-boot-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut secrets = SecretConfig {
            trakt_client_id: Some("trakt-app-id".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("trakt_client_secret".into(), "trakt-app-secret".into());
        secrets
            .extra_slots
            .insert("trakt_access_token".into(), "trakt-expired-on-boot".into());
        secrets
            .extra_slots
            .insert("trakt_refresh_token".into(), "trakt-refresh-boot".into());
        secrets.extra_slots.insert(
            "trakt_expires_at".into(),
            (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339(),
        );
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain.device_auth.trakt = format!("{base}/oauth");
        let brain = Arc::new(brain);

        let handle = brain.spawn_oauth_token_refresher();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let current = {
                    let s = brain.secrets.read().unwrap();
                    secret_for_slot("trakt_access_token", &s).map(str::to_string)
                };
                if current.as_deref() == Some("trakt-startup-refreshed") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("startup refresher should rotate an already-expired Trakt token before sleeping");

        handle.abort();
        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn trakt_refresh_commits_once_even_when_waiter_drops_after_request_starts() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hits = Arc::new(AtomicUsize::new(0));
        let entered_srv = entered.clone();
        let release_srv = release.clone();
        let hits_srv = hits.clone();

        let (base, server) = mock_server(Router::new().route(
            "/oauth/token",
            post(move || {
                let entered_srv = entered_srv.clone();
                let release_srv = release_srv.clone();
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::Relaxed);
                    entered_srv.notify_one();
                    release_srv.notified().await;
                    Json(json!({
                        "access_token": "trakt-rotated-detached",
                        "refresh_token": "trakt-refresh-detached",
                        "expires_in": 86400
                    }))
                }
            }),
        ))
        .await;

        let dir =
            std::env::temp_dir().join(format!("velvet-trakt-detach-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let mut secrets = SecretConfig {
            trakt_client_id: Some("trakt-app-id".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("trakt_client_secret".into(), "trakt-app-secret".into());
        secrets
            .extra_slots
            .insert("trakt_access_token".into(), "trakt-access-initial".into());
        secrets
            .extra_slots
            .insert("trakt_refresh_token".into(), "trakt-refresh-initial".into());
        secrets.extra_slots.insert(
            "trakt_expires_at".into(),
            (chrono::Utc::now() + chrono::Duration::hours(12)).to_rfc3339(),
        );
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain.device_auth.trakt = format!("{base}/oauth");
        let brain = Arc::new(brain);

        let prov_gen_before = brain.plugins.provider_generation();
        let cred_gen_before = brain.plugins.credential_generation();

        // Waiter 1 triggers a forced 401 rotation, then is cancelled/dropped mid-POST
        // (matching doctor's 7s timeout or a dropped validate HTTP request).
        let b1 = brain.clone();
        let waiter1 = tokio::spawn(async move {
            b1.refresh_trakt_token_if_needed(Some("trakt-access-initial"))
                .await
        });
        entered.notified().await;
        waiter1.abort();
        let _ = waiter1.await;

        // Waiter 2 arrives while the detached rotation still owns the lock; it must wait
        // for the in-flight commit and return the committed token without a second POST.
        let b2 = brain.clone();
        let waiter2 = tokio::spawn(async move {
            b2.refresh_trakt_token_if_needed(Some("trakt-access-initial"))
                .await
        });
        tokio::task::yield_now().await;
        assert_eq!(
            hits.load(Ordering::Relaxed),
            1,
            "second waiter must not start a duplicate rotation while lock is owned"
        );

        release.notify_one();
        let (cid, tok) = tokio::time::timeout(Duration::from_secs(3), waiter2)
            .await
            .expect("detached rotation should finish and release lock")
            .unwrap()
            .expect("rotated credentials should be returned");
        assert_eq!(cid, "trakt-app-id");
        assert_eq!(tok, "trakt-rotated-detached");
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        assert_eq!(brain.plugins.provider_generation(), prov_gen_before);
        assert_eq!(brain.plugins.credential_generation(), cred_gen_before);
        {
            let secrets = brain.secrets.read().unwrap();
            assert_eq!(
                secret_for_slot("trakt_access_token", &secrets),
                Some("trakt-rotated-detached")
            );
            assert_eq!(
                secret_for_slot("trakt_refresh_token", &secrets),
                Some("trakt-refresh-detached")
            );
        }

        server.abort();
        close(brain, &dir).await;
    }

    fn rd_oauth_secrets(
        access: &str,
        refresh: &str,
        client_id: &str,
        client_secret: &str,
        expires_at: Option<String>,
    ) -> SecretConfig {
        let mut secrets = SecretConfig {
            realdebrid_api_key: Some(access.into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("realdebrid_refresh_token".into(), refresh.into());
        secrets
            .extra_slots
            .insert("realdebrid_client_id".into(), client_id.into());
        secrets
            .extra_slots
            .insert("realdebrid_client_secret".into(), client_secret.into());
        if let Some(exp) = expires_at {
            secrets
                .extra_slots
                .insert("realdebrid_expires_at".into(), exp);
        }
        secrets
    }

    #[tokio::test]
    async fn realdebrid_proactive_refresh_persists_atomically_and_preserves_generations() {
        let refreshes = Arc::new(AtomicUsize::new(0));
        let refreshes_srv = refreshes.clone();
        let (base, server) = mock_server(Router::new().route(
            "/oauth/v2/token",
            post(move |Form(form): Form<HashMap<String, String>>| {
                let refreshes_srv = refreshes_srv.clone();
                async move {
                    let n = refreshes_srv.fetch_add(1, Ordering::Relaxed) + 1;
                    assert_eq!(form["client_id"], "rd-cid-1");
                    assert_eq!(form["client_secret"], "rd-csec-1");
                    assert_eq!(form["grant_type"], RD_GRANT);
                    if n == 1 {
                        assert_eq!(form["code"], "rd-refresh-1");
                        // First refresh rotates refresh_token too.
                        Json(json!({
                            "access_token": "rd-access-2",
                            "refresh_token": "rd-refresh-2",
                            "expires_in": 60,
                            "token_type": "Bearer"
                        }))
                    } else {
                        assert_eq!(form["code"], "rd-refresh-2");
                        // Second refresh omits refresh_token; existing one must be preserved.
                        Json(json!({
                            "access_token": "rd-access-3",
                            "expires_in": 86400,
                            "token_type": "Bearer"
                        }))
                    }
                }
            }),
        ))
        .await;

        let dir =
            std::env::temp_dir().join(format!("velvet-rd-proactive-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let secrets = rd_oauth_secrets(
            "rd-access-1",
            "rd-refresh-1",
            "rd-cid-1",
            "rd-csec-1",
            Some((chrono::Utc::now() + chrono::Duration::minutes(30)).to_rfc3339()),
        );
        config::write_secrets_atomic(&cfg.secrets_path, &secrets).unwrap();
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let brain = Arc::new(brain);

        let prov_gen_before = brain.plugins.provider_generation();
        let cred_gen_before = brain.plugins.credential_generation();

        // 30 minutes left: OnDemand (5m window) skips refresh, Background (2h window) rotates.
        assert_eq!(
            brain
                .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::OnDemand)
                .await
                .as_deref(),
            Some("rd-access-1")
        );
        assert_eq!(refreshes.load(Ordering::Relaxed), 0);

        let tok = brain
            .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Background)
            .await
            .unwrap();
        assert_eq!(tok, "rd-access-2");
        assert_eq!(refreshes.load(Ordering::Relaxed), 1);
        assert_eq!(brain.plugins.provider_generation(), prov_gen_before);
        assert_eq!(brain.plugins.credential_generation(), cred_gen_before);
        assert_eq!(
            brain
                .plugins
                .secrets_snapshot()
                .realdebrid_api_key
                .as_deref(),
            Some("rd-access-2")
        );
        let on_disk = config::read_secrets_file(&brain.config.secrets_path).unwrap();
        assert_eq!(on_disk.realdebrid_api_key.as_deref(), Some("rd-access-2"));
        assert_eq!(
            secret_for_slot("realdebrid_refresh_token", &on_disk),
            Some("rd-refresh-2")
        );
        assert_eq!(
            secret_for_slot("realdebrid_client_id", &on_disk),
            Some("rd-cid-1")
        );
        assert_eq!(
            secret_for_slot("realdebrid_client_secret", &on_disk),
            Some("rd-csec-1")
        );

        // Stale Forced(old) waiter must NOT rotate rd-access-2 even though its TTL is 60s (< 5m).
        assert_eq!(
            brain
                .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Forced("rd-access-1"))
                .await
                .as_deref(),
            Some("rd-access-2")
        );
        assert_eq!(refreshes.load(Ordering::Relaxed), 1);

        // Second refresh (expires_in=60s < 5m OnDemand window): omits refresh_token, preserves rd-refresh-2.
        let tok2 = brain
            .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::OnDemand)
            .await
            .unwrap();
        assert_eq!(tok2, "rd-access-3");
        assert_eq!(refreshes.load(Ordering::Relaxed), 2);
        let on_disk2 = config::read_secrets_file(&brain.config.secrets_path).unwrap();
        assert_eq!(
            secret_for_slot("realdebrid_refresh_token", &on_disk2),
            Some("rd-refresh-2")
        );

        // Now expires_in was 86400s (>2h): subsequent proactive calls are no-ops.
        let tok3 = brain
            .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Background)
            .await
            .unwrap();
        assert_eq!(tok3, "rd-access-3");
        assert_eq!(refreshes.load(Ordering::Relaxed), 2);

        // Forced 401 refresh for an already-rotated old token is also a no-op.
        let tok4 = brain
            .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Forced("rd-access-1"))
            .await
            .unwrap();
        assert_eq!(tok4, "rd-access-3");
        assert_eq!(refreshes.load(Ordering::Relaxed), 2);

        // Post-rotation forced cooldown suppresses repeated forced 401/403 rotations
        // on the freshly minted token (e.g. account-level refusal / locked account).
        assert!(!brain.can_attempt_realdebrid_forced_refresh(&brain.secrets.read().unwrap()));
        let tok5 = brain
            .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Forced("rd-access-3"))
            .await
            .unwrap();
        assert_eq!(tok5, "rd-access-3");
        assert_eq!(refreshes.load(Ordering::Relaxed), 2);

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn realdebrid_refresh_coalesces_concurrent_callers_and_survives_waiter_drop() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hits = Arc::new(AtomicUsize::new(0));
        let entered_srv = entered.clone();
        let release_srv = release.clone();
        let hits_srv = hits.clone();

        let (base, server) = mock_server(Router::new().route(
            "/oauth/v2/token",
            post(move || {
                let entered_srv = entered_srv.clone();
                let release_srv = release_srv.clone();
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::Relaxed);
                    entered_srv.notify_one();
                    release_srv.notified().await;
                    Json(json!({
                        "access_token": "rd-access-coalesced",
                        "refresh_token": "rd-refresh-coalesced",
                        "expires_in": 86400
                    }))
                }
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-rd-coalesce-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let secrets = rd_oauth_secrets(
            "rd-access-init",
            "rd-refresh-init",
            "rd-cid-init",
            "rd-csec-init",
            Some((chrono::Utc::now() + chrono::Duration::hours(12)).to_rfc3339()),
        );
        config::write_secrets_atomic(&cfg.secrets_path, &secrets).unwrap();
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let brain = Arc::new(brain);

        // Waiter 1 initiates forced 401 rotation, then is aborted mid-POST.
        let b1 = brain.clone();
        let waiter1 = tokio::spawn(async move {
            b1.refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Forced(
                "rd-access-init",
            ))
            .await
        });
        entered.notified().await;
        waiter1.abort();
        let _ = waiter1.await;

        // 5 concurrent callers pile up on the same failed token; all must coalesce onto the 1 in-flight refresh.
        let mut waiters = Vec::new();
        for _ in 0..5 {
            let b = brain.clone();
            waiters.push(tokio::spawn(async move {
                b.refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Forced(
                    "rd-access-init",
                ))
                .await
            }));
        }
        tokio::task::yield_now().await;
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        release.notify_one();
        for w in waiters {
            let tok = tokio::time::timeout(Duration::from_secs(3), w)
                .await
                .expect("coalesced waiter must complete")
                .unwrap()
                .expect("rotated token must be returned");
            assert_eq!(tok, "rd-access-coalesced");
        }
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn realdebrid_refresh_does_not_overwrite_concurrent_apitoken_or_signout() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let entered_srv = entered.clone();
        let release_srv = release.clone();

        let (base, server) = mock_server(Router::new().route(
            "/oauth/v2/token",
            post(move || {
                let entered_srv = entered_srv.clone();
                let release_srv = release_srv.clone();
                async move {
                    entered_srv.notify_one();
                    release_srv.notified().await;
                    Json(json!({
                        "access_token": "rd-stale-rotated",
                        "refresh_token": "rd-stale-refresh",
                        "expires_in": 86400
                    }))
                }
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-rd-race-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let secrets = rd_oauth_secrets(
            "rd-access-old",
            "rd-refresh-old",
            "rd-cid-old",
            "rd-csec-old",
            Some((chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339()),
        );
        config::write_secrets_atomic(&cfg.secrets_path, &secrets).unwrap();
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let brain = Arc::new(brain);

        let b1 = brain.clone();
        let task = tokio::spawn(async move {
            b1.refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::OnDemand)
                .await
        });
        entered.notified().await;

        // User switches to a permanent `/apitoken` while refresh is in flight.
        brain
            .update_secret_slot("realdebrid", Some("permanent-apitoken-key".into()), true)
            .unwrap();
        release.notify_one();

        let result = task.await.unwrap();
        assert_eq!(result.as_deref(), Some("permanent-apitoken-key"));
        {
            let s = brain.secrets.read().unwrap();
            assert_eq!(
                secret_for_slot("realdebrid", &s),
                Some("permanent-apitoken-key")
            );
            assert!(secret_for_slot("realdebrid_refresh_token", &s).is_none());
            assert!(secret_for_slot("realdebrid_client_id", &s).is_none());
            assert!(secret_for_slot("realdebrid_client_secret", &s).is_none());
        }
        assert!(brain.realdebrid_oauth_access_token().is_none());

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn realdebrid_permanent_apitoken_never_triggers_oauth_refresh() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let (base, server) = mock_server(Router::new().route(
            "/oauth/v2/token",
            post(move || {
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::Relaxed);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-rd-static-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let secrets = SecretConfig {
            realdebrid_api_key: Some("permanent-rd-api-token".into()),
            ..Default::default()
        };
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let brain = Arc::new(brain);

        assert!(brain.realdebrid_oauth_access_token().is_none());
        assert_eq!(
            brain
                .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Background)
                .await
                .as_deref(),
            Some("permanent-rd-api-token")
        );
        assert_eq!(
            brain
                .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Forced(
                    "permanent-rd-api-token"
                ))
                .await
                .as_deref(),
            Some("permanent-rd-api-token")
        );
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn realdebrid_refresh_never_overwrites_external_disk_secret_edit() {
        let (base, server) = mock_server(Router::new().route(
            "/oauth/v2/token",
            post(|| async {
                Json(json!({
                    "access_token": "rd-rotated-should-not-overwrite-disk",
                    "refresh_token": "rd-refresh-2",
                    "expires_in": 86400
                }))
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-rd-disk-cas-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let secrets = rd_oauth_secrets(
            "rd-access-old",
            "rd-refresh-old",
            "rd-cid-old",
            "rd-csec-old",
            Some((chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339()),
        );
        config::write_secrets_atomic(&cfg.secrets_path, &secrets).unwrap();
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let brain = Arc::new(brain);

        // User edits secrets.toml externally to a permanent `/apitoken` before SIGHUP/restart.
        let external = SecretConfig {
            realdebrid_api_key: Some("external-permanent-key".into()),
            ..Default::default()
        };
        config::write_secrets_atomic(&brain.config.secrets_path, &external).unwrap();

        let tok = brain
            .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::OnDemand)
            .await;
        assert_eq!(tok.as_deref(), Some("rd-access-old"));
        let on_disk = config::read_secrets_file(&brain.config.secrets_path).unwrap();
        assert_eq!(
            on_disk.realdebrid_api_key.as_deref(),
            Some("external-permanent-key")
        );
        assert!(secret_for_slot("realdebrid_refresh_token", &on_disk).is_none());

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn realdebrid_revoked_token_fails_closed_with_backoff_and_scoped_reset() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let (base, server) = mock_server(Router::new().route(
            "/oauth/v2/token",
            post(move || {
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::Relaxed);
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "invalid_grant", "error_code": 8})),
                    )
                }
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-rd-revoked-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let secrets = rd_oauth_secrets(
            "RD_ACCESS_SECRET_991",
            "RD_REFRESH_SECRET_992",
            "RD_CLIENT_ID_993",
            "RD_CLIENT_SECRET_994",
            Some((chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339()),
        );
        config::write_secrets_atomic(&cfg.secrets_path, &secrets).unwrap();
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let brain = Arc::new(brain);

        // First attempt hits /oauth/v2/token once and returns unchanged token (fail-closed).
        assert_eq!(
            brain
                .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::OnDemand)
                .await
                .as_deref(),
            Some("RD_ACCESS_SECRET_991")
        );
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        // Backoff prevents repeated hits for both proactive and forced-401 calls.
        assert_eq!(
            brain
                .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Forced(
                    "RD_ACCESS_SECRET_991"
                ))
                .await
                .as_deref(),
            Some("RD_ACCESS_SECRET_991")
        );
        assert_eq!(
            brain
                .refresh_realdebrid_token_if_needed(RealDebridRefreshTrigger::Background)
                .await
                .as_deref(),
            Some("RD_ACCESS_SECRET_991")
        );
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        // Editing an unrelated provider slot must NOT clear Real-Debrid backoff.
        brain
            .update_secret_slot("tmdb", Some("tmdb-key-123".into()), false)
            .unwrap();
        assert!(brain.realdebrid_refresh_backoff.lock().unwrap().is_some());

        // Updating the Real-Debrid slot itself clears the backoff immediately.
        brain
            .update_secret_slot("realdebrid", Some("RD_NEW_STATIC".into()), false)
            .unwrap();
        assert!(brain.realdebrid_refresh_backoff.lock().unwrap().is_none());

        server.abort();
        close(brain, &dir).await;
    }

    #[tokio::test]
    async fn oauth_startup_refresher_rotates_expired_realdebrid_token_immediately() {
        let (base, server) = mock_server(Router::new().route(
            "/oauth/v2/token",
            post(|| async {
                Json(json!({
                    "access_token": "rd-startup-refreshed",
                    "refresh_token": "rd-startup-refresh-2",
                    "expires_in": 86400
                }))
            }),
        ))
        .await;

        let dir = std::env::temp_dir().join(format!("velvet-rd-boot-{}", uuid::Uuid::new_v4()));
        let cfg = config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            ..Default::default()
        };
        let secrets = rd_oauth_secrets(
            "rd-expired-on-boot",
            "rd-refresh-boot",
            "rd-cid-boot",
            "rd-csec-boot",
            Some((chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339()),
        );
        config::write_secrets_atomic(&cfg.secrets_path, &secrets).unwrap();
        let mut brain = BrainState::new(cfg, secrets).await.unwrap();
        brain
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let brain = Arc::new(brain);

        let handle = brain.spawn_oauth_token_refresher();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let current = {
                    let s = brain.secrets.read().unwrap();
                    secret_for_slot("realdebrid", &s).map(str::to_string)
                };
                if current.as_deref() == Some("rd-startup-refreshed") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("startup OAuth refresher should rotate an expired Real-Debrid token immediately");

        handle.abort();
        server.abort();
        close(brain, &dir).await;
    }

    #[test]
    fn realdebrid_auth_failure_classifier_matches_only_realdebrid_auth_errors() {
        use velvet_plugins::{DebridFailure, FetchFailure, MeterSnapshot};
        let ok_meter = MeterSnapshot::default();
        let http_401 = MeterSnapshot {
            failure: Some(FetchFailure::Http(401)),
            ..Default::default()
        };
        let http_500 = MeterSnapshot {
            failure: Some(FetchFailure::Http(500)),
            ..Default::default()
        };
        assert!(is_realdebrid_auth_failure(
            "realdebrid",
            Some(&DebridFailure::AuthFailed),
            &ok_meter
        ));
        assert!(is_realdebrid_auth_failure(
            "realdebrid",
            Some(&DebridFailure::Upstream("bad token".into())),
            &http_401
        ));
        assert!(!is_realdebrid_auth_failure("realdebrid", None, &http_401));
        assert!(!is_realdebrid_auth_failure(
            "realdebrid",
            Some(&DebridFailure::NotCached),
            &ok_meter
        ));
        assert!(!is_realdebrid_auth_failure(
            "realdebrid",
            Some(&DebridFailure::Upstream("boom".into())),
            &http_500
        ));
        assert!(!is_realdebrid_auth_failure(
            "torbox",
            Some(&DebridFailure::AuthFailed),
            &http_401
        ));
    }
}
