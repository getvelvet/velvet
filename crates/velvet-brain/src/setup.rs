use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use velvet_plugins::{KNOWN_SLOTS, secret_for_slot};
use velvet_proto::{
    DeviceAuthPollResponse, DeviceAuthStartRequest, DeviceAuthStartResponse, DeviceAuthStatus,
    SetupSlotInfo, SetupStatusResponse, SetupTokenResponse,
};

use crate::{BrainState, config, providers};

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
                .map(|spec| SetupSlotInfo {
                    slot: spec.name.into(),
                    label: spec.label.into(),
                    role: spec.role.into(),
                    auth_mode: spec.auth_mode.into(),
                    docs_url: spec.docs_url.into(),
                    configured: secret_for_slot(spec.name, &secrets).is_some(),
                })
                .collect(),
        }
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
        self.device_auth
            .poll_async(
                &self.provider_http,
                provider,
                session_id,
                move |provider, token| async move {
                    tokio::spawn(async move {
                        let state_for_write = state.clone();
                        tokio::task::spawn_blocking(move || {
                            state_for_write
                                .change_secrets(true, |secrets| provider.save(secrets, &token))
                        })
                        .await??;
                        state.persist_setup_completed_if_ready().await;
                        Ok(())
                    })
                    .await?
                },
            )
            .await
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

type ActiveSession = (Instant, Arc<AsyncMutex<Session>>);

#[derive(Default)]
struct Sessions {
    active: HashMap<uuid::Uuid, ActiveSession>,
    receipts: VecDeque<(uuid::Uuid, &'static str, Instant, DeviceAuthStatus)>,
}

pub(crate) struct DeviceAuth {
    sessions: Mutex<Sessions>,
    capacity: Arc<Semaphore>,
    realdebrid: String,
    trakt: String,
}

impl Default for DeviceAuth {
    fn default() -> Self {
        Self {
            sessions: Mutex::default(),
            capacity: Arc::new(Semaphore::new(SESSION_CAPACITY)),
            realdebrid: "https://api.real-debrid.com/oauth/v2".into(),
            trakt: "https://api.trakt.tv/oauth".into(),
        }
    }
}

struct Session {
    _permit: OwnedSemaphorePermit,
    provider: Provider,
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
    Finished(DeviceAuthStatus),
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
        self.sessions
            .lock()
            .unwrap()
            .active
            .retain(|_, (expires, _)| *expires > Instant::now());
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
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .insert(
                id,
                (
                    expires,
                    Arc::new(AsyncMutex::new(Session {
                        _permit: permit,
                        provider,
                        expires,
                        next_poll: now + interval,
                        interval,
                        stage: Stage::Approval {
                            device_code: code.device_code,
                        },
                    })),
                ),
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
        self.poll_async(http, provider, session_id, |provider, token| async move {
            save(&provider, &token)
        })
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
        F: FnOnce(Provider, AuthorizedToken) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        if !matches!(provider, "realdebrid" | "trakt") {
            return Err(DeviceAuthError::InvalidProvider);
        }
        let Ok(id) = uuid::Uuid::parse_str(session_id) else {
            return Ok(poll_response(DeviceAuthStatus::Expired, None));
        };
        let session = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, _, _, status)) =
                sessions.receipts.iter().find(|(key, slot, expires, _)| {
                    *key == id && *slot == provider && *expires > Instant::now()
                })
            {
                return Ok(poll_response(*status, None));
            }
            sessions.active.get(&id).map(|(_, entry)| entry.clone())
        };
        let Some(session) = session else {
            return Ok(poll_response(DeviceAuthStatus::Expired, None));
        };
        let Ok(mut session) = session.try_lock() else {
            return Ok(poll_response(DeviceAuthStatus::Pending, Some(1)));
        };
        if session.provider.slot() != provider || Instant::now() >= session.expires {
            return Ok(poll_response(DeviceAuthStatus::Expired, None));
        }
        if let Stage::Finished(status) = session.stage {
            return Ok(poll_response(status, None));
        }
        let now = Instant::now();
        if !matches!(session.stage, Stage::Save(_)) && now < session.next_poll {
            return Ok(poll_response(
                DeviceAuthStatus::Pending,
                Some((session.next_poll - now).as_secs().max(1)),
            ));
        }
        session.next_poll = now + session.interval;
        let expires = session.expires;
        let status =
            match tokio::time::timeout_at(expires.into(), self.advance(http, &mut session)).await {
                Ok(result) => result?,
                Err(_) => DeviceAuthStatus::Expired,
            };
        let status = if let Stage::Save(token) = &session.stage {
            save(session.provider.clone(), token.clone())
                .await
                .map_err(|_| DeviceAuthError::Storage)?;
            DeviceAuthStatus::Authorized
        } else {
            status
        };
        if status != DeviceAuthStatus::Pending {
            session.stage = Stage::Finished(status);
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.active.remove(&id);
            if status != DeviceAuthStatus::Expired {
                sessions
                    .receipts
                    .retain(|(_, _, expires, _)| *expires > Instant::now());
                if sessions.receipts.len() == SESSION_CAPACITY {
                    sessions.receipts.pop_front();
                }
                sessions
                    .receipts
                    .push_back((id, session.provider.slot(), session.expires, status));
            }
        }
        Ok(poll_response(
            status,
            (status == DeviceAuthStatus::Pending).then(|| session.interval.as_secs()),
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
) -> DeviceAuthPollResponse {
    DeviceAuthPollResponse {
        status,
        retry_after_secs,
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
    let response = request
        .timeout(providers::PROVIDER_TIMEOUT)
        .send()
        .await
        .map_err(|_| DeviceAuthError::Upstream)?;
    let status = response.status();
    let data = if status.is_success() {
        providers::bounded_json(response).await
    } else {
        None
    };
    Ok((status, data))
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

    async fn allow_poll(auth: &DeviceAuth, session_id: &str) {
        let id = uuid::Uuid::parse_str(session_id).unwrap();
        let session = auth
            .sessions
            .lock()
            .unwrap()
            .active
            .get(&id)
            .unwrap()
            .1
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
        drop(brain);
        std::fs::remove_dir_all(dir).unwrap();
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
}
