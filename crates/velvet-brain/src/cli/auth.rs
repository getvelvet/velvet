use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Method, StatusCode};
use serde_json::json;
use tokio::time::Instant;
use url::Url;
use velvet_proto::{
    DeviceAuthPollRequest, DeviceAuthPollResponse, DeviceAuthStartRequest, DeviceAuthStartResponse,
    DeviceAuthStatus, PairingInfo, SetupTokenResponse,
};

use super::{BrainClient, Output, brain_target, is_loopback, response_json};
use crate::{
    config::{self, CliOptions},
    providers,
    setup::{DeviceAuth, DeviceAuthError, Provider},
};

enum Session {
    Running(BrainClient),
    Local {
        manager: DeviceAuth,
        http: reqwest::Client,
        secrets_path: PathBuf,
    },
}

pub(super) async fn run(
    cli: &CliOptions,
    brain: Option<Url>,
    provider: String,
    mut request: DeviceAuthStartRequest,
    no_wait: bool,
) -> Result<Output> {
    let (base, config) = brain_target(cli, brain)?;
    let loopback = is_loopback(&base);
    if provider == "trakt" {
        request.client_secret = std::env::var("VELVET_TRAKT_CLIENT_SECRET")
            .ok()
            .filter(|secret| !secret.trim().is_empty());
    }
    if !loopback && request.client_secret.is_some() {
        bail!(
            "Configure the Trakt client secret on the Brain host and unset VELVET_TRAKT_CLIENT_SECRET before authorizing remotely"
        );
    }
    let can_fallback = loopback && base.scheme() == "http" && base.path() == "/";
    let client = BrainClient::new(base, config.as_ref())?;
    let start = client
        .request(
            Method::POST,
            &format!("/api/v1/setup/auth/{provider}/start"),
        )
        .json(&request)
        .send()
        .await;
    let (session, started) = match start {
        Ok(response) => (
            Session::Running(client),
            response_json(response, "device authorization start").await?,
        ),
        // An HTTP error or ambiguous timeout may already have started a session.
        Err(err) if err.is_connect() && can_fallback => {
            if no_wait {
                bail!(
                    "--no-wait requires a running brain to retain the session. Start velvet-brain serve or run auth in wait mode"
                );
            }
            let secrets_path = match config {
                Some(config) => config.secrets_path,
                None => config::load_client_brain(cli)?.secrets_path,
            };
            let secrets = config::load_secrets(&secrets_path)?;
            let provider =
                Provider::configured(&provider, request, &secrets).map_err(auth_error)?;
            let manager = DeviceAuth::default();
            let http = providers::client()?;
            let started = manager.start(&http, provider).await.map_err(auth_error)?;
            (
                Session::Local {
                    manager,
                    http,
                    secrets_path,
                },
                started,
            )
        }
        Err(_) => bail!("could not reach the brain to start device authorization"),
    };

    let DeviceAuthStartResponse {
        session_id,
        user_code,
        verification_url,
        expires_in_secs,
        interval_secs,
    } = started;
    // The server response is untrusted. In particular, avoid control characters
    // in terminal prompts and reject URLs with userinfo.
    let verified = Url::parse(&verification_url).ok().filter(|url| {
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    });
    if verified.is_none()
        || user_code.is_empty()
        || user_code.len() > 128
        || user_code.chars().any(char::is_control)
        || session_id.is_empty()
        || session_id.len() > 256
        || session_id.chars().any(char::is_control)
        || !(1..=900).contains(&expires_in_secs)
    {
        bail!("invalid device authorization start response");
    }
    let verification_url = verified.unwrap();
    if no_wait {
        return Output::new(json!({
            "session_id": session_id, "provider": provider, "verification_url": verification_url.as_str(),
            "user_code": user_code, "expires_in_secs": expires_in_secs, "interval_secs": interval_secs,
        }));
    }

    eprintln!("Open {verification_url} and enter code {user_code}.");
    let deadline = Instant::now() + Duration::from_secs(expires_in_secs);
    let poll_scale_ms = std::env::var("VELVET_TEST_AUTH_POLL_SCALE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms > 0 && ms <= 1000)
        .unwrap_or(1000);
    let mut delay = interval_secs;
    let status = loop {
        let wait = Duration::from_millis(delay.clamp(1, 900).saturating_mul(poll_scale_ms));
        let next = Instant::now() + wait;
        if next >= deadline {
            tokio::time::sleep_until(deadline).await;
            break DeviceAuthStatus::Expired;
        }
        tokio::time::sleep_until(next).await;
        let poll =
            match tokio::time::timeout_at(deadline, session.poll(&provider, &session_id)).await {
                Ok(poll) => poll?,
                Err(_) => break DeviceAuthStatus::Expired,
            };
        if poll.status != DeviceAuthStatus::Pending {
            break poll.status;
        }
        delay = poll.retry_after_secs.unwrap_or(interval_secs);
    };
    let configured = status == DeviceAuthStatus::Authorized;
    Ok(
        Output::new(json!({ "provider": provider, "status": status, "configured": configured }))?
            .failed(!configured),
    )
}

pub(super) async fn poll(
    cli: &CliOptions,
    brain: Option<Url>,
    provider: String,
    session_id: String,
) -> Result<Output> {
    let (base, config) = brain_target(cli, brain)?;
    let client = BrainClient::new(base, config.as_ref())?;
    let session = Session::Running(client);
    let reply = session.poll(&provider, &session_id).await?;
    let configured = reply.status == DeviceAuthStatus::Authorized;
    let failed = matches!(
        reply.status,
        DeviceAuthStatus::Expired | DeviceAuthStatus::Denied
    );
    Ok(Output::new(json!({
        "provider": provider,
        "status": reply.status,
        "configured": configured,
        "retry_after_secs": reply.retry_after_secs,
    }))?
    .failed(failed))
}

impl Session {
    async fn poll(&self, provider: &str, session_id: &str) -> Result<DeviceAuthPollResponse> {
        match self {
            Self::Running(brain) => {
                let response = brain
                    .request(Method::POST, &format!("/api/v1/setup/auth/{provider}/poll"))
                    .json(&DeviceAuthPollRequest {
                        session_id: session_id.into(),
                    })
                    .send()
                    .await
                    .map_err(|_| anyhow!("could not poll device authorization"))?;
                if response.status() == StatusCode::TOO_MANY_REQUESTS {
                    let retry = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u64>().ok());
                    let retry = match retry {
                        Some(delay) => Some(delay),
                        None => {
                            #[derive(serde::Deserialize)]
                            struct Retry {
                                retry_after_secs: Option<u64>,
                            }
                            providers::bounded_json::<Retry>(response)
                                .await
                                .and_then(|reply| reply.retry_after_secs)
                        }
                    };
                    return Ok(DeviceAuthPollResponse {
                        status: DeviceAuthStatus::Pending,
                        retry_after_secs: retry,
                    });
                }
                response_json(response, "device authorization poll").await
            }
            Self::Local {
                manager,
                http,
                secrets_path,
            } => manager
                .poll(http, provider, session_id, |provider, token| {
                    let _lock = config::lock_for_update(secrets_path)?;
                    let mut secrets = config::read_secrets_file(secrets_path)?;
                    provider.save(&mut secrets, token)?;
                    config::write_secrets_atomic(secrets_path, &secrets)
                })
                .await
                .map_err(auth_error),
        }
    }
}

fn auth_error(error: DeviceAuthError) -> anyhow::Error {
    anyhow!(match error {
        DeviceAuthError::TraktCredentials =>
            "Trakt needs an application client ID and client secret. Configure them in secrets.toml or use VELVET_TRAKT_CLIENT_ID and VELVET_TRAKT_CLIENT_SECRET",
        DeviceAuthError::Upstream => "provider device authorization request failed",
        DeviceAuthError::InvalidProvider => "provider does not support device authorization",
        DeviceAuthError::Capacity => "too many device authorization sessions. Wait and retry",
        DeviceAuthError::Storage => "could not save the authorized credential to the secrets file",
    })
}

pub(super) async fn setup_url(cli: &CliOptions, brain: Option<Url>) -> Result<Output> {
    let (base, config) = brain_target(cli, brain)?;
    let client = BrainClient::new(base, config.as_ref())?;
    let response = client
        .request(Method::POST, "/api/v1/setup/token")
        .send()
        .await
        .map_err(|_| {
            super::CliError::runtime(
                "brain_unreachable",
                "could not reach the brain to mint a setup URL",
                Some("Start velvet-brain serve or verify --brain URL."),
            )
        })?;
    let setup: SetupTokenResponse = response_json(response, "setup token request").await?;
    let url = Url::parse(&setup.setup_url).context("brain returned an invalid setup URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || setup.token.is_empty()
        || setup.token.chars().any(char::is_control)
    {
        bail!("brain returned an invalid setup URL");
    }
    let text = url.to_string();
    Ok(Output::new(setup)?.human(text))
}

#[derive(serde::Serialize)]
struct PairUrlOutput {
    brain_name: String,
    pair_code: String,
    pair_url: String,
    remote_url: String,
    lan_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mdns_pair_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tailscale_pair_url: Option<String>,
}

fn validate_brain_url(raw: &str, label: &str) -> Result<Url> {
    if raw.chars().any(char::is_control) {
        bail!("brain returned an invalid {label}");
    }
    let url = Url::parse(raw).with_context(|| format!("brain returned an invalid {label}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("brain returned an invalid {label}");
    }
    Ok(url)
}

fn pair_url_for_origin(raw: &str, code: &str, label: &str) -> Result<String> {
    let mut url = validate_brain_url(raw, label)?;
    let path = url.path().trim_end_matches('/');
    if !path.ends_with("/remote") {
        let next = if path.is_empty() {
            "/remote".to_owned()
        } else {
            format!("{path}/remote")
        };
        url.set_path(&next);
    }
    url.set_query(None);
    url.set_fragment(Some(&format!("pair={code}")));
    Ok(url.to_string())
}

pub(super) async fn pair_url(cli: &CliOptions, brain: Option<Url>) -> Result<Output> {
    let (base, config) = brain_target(cli, brain)?;
    let client = BrainClient::new(base, config.as_ref())?;
    let response = client
        .request(Method::GET, "/api/v1/pairing")
        .send()
        .await
        .map_err(|_| {
            super::CliError::runtime(
                "brain_unreachable",
                "could not reach the brain to read pairing details",
                Some("Start velvet-brain serve or verify --brain URL."),
            )
        })?;
    let info: PairingInfo = response_json(response, "pairing request").await?;
    let code = info.pair_code.trim();
    if code.is_empty() {
        return Err(super::CliError::runtime(
            "pairing_auth_required",
            "brain redacted the pairing code because authentication is required",
            Some(
                "Run velvet-brain pair-url on the brain host (or set VELVET_BRAIN_URL and VELVET_ADMIN_TOKEN / VELVET_BEARER_TOKEN).",
            ),
        )
        .into());
    }
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("brain returned an invalid pairing code");
    }
    let remote_url = validate_brain_url(&info.remote_url, "remote URL")?;
    let lan_url = validate_brain_url(&info.lan_url, "LAN URL")?;
    let pair_url = pair_url_for_origin(remote_url.as_str(), code, "remote URL")?;
    let mdns_pair_url = info
        .mdns_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .map(|u| pair_url_for_origin(u, code, "mDNS URL"))
        .transpose()?;
    let tailscale_pair_url = info
        .tailscale_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .map(|u| pair_url_for_origin(u, code, "Tailscale URL"))
        .transpose()?;
    let output = PairUrlOutput {
        brain_name: info.brain_name,
        pair_code: code.to_owned(),
        pair_url: pair_url.clone(),
        remote_url: remote_url.to_string(),
        lan_url: lan_url.to_string(),
        mdns_pair_url,
        tailscale_pair_url,
    };
    Ok(Output::new(output)?.human(pair_url))
}
