use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Method, StatusCode};
use serde_json::json;
use tokio::time::Instant;
use url::Url;
use velvet_proto::{
    DeviceAuthPollRequest, DeviceAuthPollResponse, DeviceAuthStartRequest, DeviceAuthStartResponse,
    DeviceAuthStatus, PairingLinkResponse, SetupTokenResponse,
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
    let (status, account) = loop {
        let wait = Duration::from_millis(delay.clamp(1, 900).saturating_mul(poll_scale_ms));
        let next = Instant::now() + wait;
        if next >= deadline {
            tokio::time::sleep_until(deadline).await;
            break (DeviceAuthStatus::Expired, None);
        }
        tokio::time::sleep_until(next).await;
        let poll =
            match tokio::time::timeout_at(deadline, session.poll(&provider, &session_id)).await {
                Ok(poll) => poll?,
                Err(_) => break (DeviceAuthStatus::Expired, None),
            };
        if poll.status != DeviceAuthStatus::Pending {
            break (poll.status, poll.account);
        }
        delay = poll.retry_after_secs.unwrap_or(interval_secs);
    };
    let configured = status == DeviceAuthStatus::Authorized;
    let mut body = json!({ "provider": provider, "status": status, "configured": configured });
    if let Some(acct) = account {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("account".into(), serde_json::to_value(&acct)?);
        }
        let safe_username = sanitize_terminal_text(&acct.username);
        if !safe_username.is_empty() {
            eprintln!("Signed in to Trakt as @{safe_username}.");
        }
    }
    Ok(Output::new(body)?.failed(!configured))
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
    let mut body = json!({
        "provider": provider,
        "status": reply.status,
        "configured": configured,
        "retry_after_secs": reply.retry_after_secs,
    });
    if let Some(acct) = reply.account
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("account".into(), serde_json::to_value(&acct)?);
    }
    Ok(Output::new(body)?.failed(failed))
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
                        account: None,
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

fn sanitize_terminal_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        // Strip ANSI/OSC escape sequences if present.
        if ch == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            } else if matches!(chars.peek(), Some(']')) {
                chars.next();
                let mut prev_esc = false;
                for c in chars.by_ref() {
                    if c == '\x07' || (prev_esc && c == '\\') {
                        break;
                    }
                    prev_esc = c == '\x1b';
                }
            }
            continue;
        }
        if ch.is_control()
            || matches!(
                ch,
                '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            )
        {
            continue;
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

fn validate_pair_link_url(raw: &str, label: &str) -> Result<String> {
    if raw.chars().any(char::is_control) {
        bail!("brain returned an invalid {label}");
    }
    let url = Url::parse(raw).with_context(|| format!("brain returned an invalid {label}"))?;
    let token = url
        .fragment()
        .and_then(|f| f.strip_prefix("pair="))
        .unwrap_or("");
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || !url.path().trim_end_matches('/').ends_with("/remote")
        || token.len() != 64
        || !token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("brain returned an invalid {label}");
    }
    Ok(url.to_string())
}

pub(super) async fn pair_url(cli: &CliOptions, brain: Option<Url>) -> Result<Output> {
    let (base, config) = brain_target(cli, brain)?;
    let client = BrainClient::new(base, config.as_ref())?;
    let response = client
        .request(Method::POST, "/api/v1/pairing/link")
        .send()
        .await
        .map_err(|_| {
            super::CliError::runtime(
                "brain_unreachable",
                "could not reach the brain to mint a pairing link",
                Some("Start velvet-brain serve or verify --brain URL."),
            )
        })?;
    let mut link: PairingLinkResponse = response_json(response, "pairing link request").await?;
    if link.expires_in_secs == 0 {
        bail!("brain returned an invalid pairing link expiry");
    }
    link.pair_url = validate_pair_link_url(&link.pair_url, "pairing URL")?;
    link.mdns_pair_url = link
        .mdns_pair_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .map(|u| validate_pair_link_url(u, "mDNS pairing URL"))
        .transpose()?;
    link.tailscale_pair_url = link
        .tailscale_pair_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .map(|u| validate_pair_link_url(u, "Tailscale pairing URL"))
        .transpose()?;
    let text = link.pair_url.clone();
    Ok(Output::new(link)?.human(text))
}
