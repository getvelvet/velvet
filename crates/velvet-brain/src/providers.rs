use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use velvet_plugins::looks_like_jwt;
use velvet_proto::ProviderStatus;

pub(crate) const PROVIDER_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_PROVIDER_BODY: usize = 128 * 1024;

pub(crate) fn client() -> reqwest::Result<Client> {
    Client::builder()
        .timeout(PROVIDER_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent(concat!("velvet-brain/", env!("CARGO_PKG_VERSION")))
        .build()
}

pub(crate) async fn bounded_json<T: DeserializeOwned>(mut response: Response) -> Option<T> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_PROVIDER_BODY - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

pub async fn validate_provider_slot(http: &Client, slot: &str, secret: &str) -> ProviderStatus {
    validate(http, slot, secret, None, None).await
}

pub(crate) async fn validate(
    http: &Client,
    slot: &str,
    secret: &str,
    trakt_access_token: Option<&str>,
    base_override: Option<&str>,
) -> ProviderStatus {
    use ProviderStatus::{Invalid, Missing, Ok, Unreachable};
    if secret.trim().is_empty() {
        return Missing;
    }
    let Some(request) = probe_request(http, slot, secret, trakt_access_token, base_override) else {
        return Invalid;
    };
    // Never render transport errors, URLs, or upstream bodies in diagnostics.
    let response = match request.timeout(PROVIDER_TIMEOUT).send().await {
        std::result::Result::Ok(response) => response,
        Err(err) if err.is_builder() => return Invalid,
        Err(_) => return Unreachable,
    };
    if matches!(
        response.status(),
        StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        return Invalid;
    }
    if !response.status().is_success() {
        return Unreachable;
    }
    let Some(value) = bounded_json::<Value>(response).await else {
        return Unreachable;
    };
    match slot {
        "premiumize" | "alldebrid" if value["status"] == "success" => Ok,
        "premiumize" | "alldebrid" if value["status"] == "error" => Invalid,
        "torbox" if value["success"] == true => Ok,
        "torbox" if value["success"] == false => Invalid,
        "tmdb" if value.get("images").is_some() => Ok,
        "realdebrid" if value.get("id").is_some() => Ok,
        "trakt" if value.is_array() || value.get("user").is_some() => Ok,
        "mdblist" if value.get("error").is_some() || value["response"] == false => Invalid,
        "mdblist" if value.is_object() => Ok,
        _ => Unreachable,
    }
}

fn probe_request(
    http: &Client,
    slot: &str,
    secret: &str,
    trakt_access_token: Option<&str>,
    base_override: Option<&str>,
) -> Option<RequestBuilder> {
    let (base, path) = match slot {
        "tmdb" => ("https://api.themoviedb.org", "/3/configuration"),
        "realdebrid" => ("https://api.real-debrid.com", "/rest/1.0/user"),
        "premiumize" => ("https://www.premiumize.me", "/api/account/info"),
        "trakt" if trakt_access_token.is_some() => ("https://api.trakt.tv", "/users/settings"),
        "trakt" => ("https://api.trakt.tv", "/shows/trending?limit=1"),
        "torbox" => ("https://api.torbox.app", "/v1/api/user/me"),
        "alldebrid" => ("https://api.alldebrid.com", "/v4/user?agent=velvet"),
        "mdblist" => ("https://api.mdblist.com", "/user"),
        _ => return None,
    };
    let req = http.get(format!("{}{path}", base_override.unwrap_or(base)));
    Some(match slot {
        "tmdb" if looks_like_jwt(secret) => req.bearer_auth(secret),
        "tmdb" => req.query(&[("api_key", secret)]),
        "realdebrid" | "torbox" => req.bearer_auth(secret),
        // Keep the legacy query shape while supporting v4's Bearer auth.
        "alldebrid" => req.query(&[("apikey", secret)]).bearer_auth(secret),
        "trakt" => {
            let req = req
                .header("trakt-api-key", secret)
                .header("trakt-api-version", "2");
            match trakt_access_token {
                Some(token) => req.bearer_auth(token),
                None => req,
            }
        }
        _ => req.query(&[("apikey", secret)]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Request, response::IntoResponse};
    use serde_json::json;

    #[tokio::test]
    async fn probes_use_provider_auth_shapes_and_classify_provider_failures() {
        let app = Router::new().fallback(|req: Request| async move {
            let query = req.uri().query().unwrap_or_default();
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok());
            let key = req
                .headers()
                .get("trakt-api-key")
                .and_then(|v| v.to_str().ok());
            let result = match req.uri().path() {
                "/3/configuration"
                    if query == "api_key=test%2Bkey" || auth == Some("Bearer eyJ.foo.bar") =>
                {
                    json!({"images": {}})
                }
                "/rest/1.0/user" if auth == Some("Bearer test+key") => json!({"id": 1}),
                "/api/account/info" if query == "apikey=test%2Bkey" => json!({"status": "success"}),
                "/shows/trending"
                    if query == "limit=1"
                        && key == Some("test+key")
                        && req.headers()["trakt-api-version"] == "2" =>
                {
                    json!([])
                }
                "/users/settings"
                    if key == Some("test+key")
                        && auth == Some("Bearer oauth-token")
                        && req.headers()["trakt-api-version"] == "2" =>
                {
                    json!({"user": {}})
                }
                "/v1/api/user/me" if auth == Some("Bearer test+key") => json!({"success": true}),
                "/v4/user"
                    if query == "agent=velvet&apikey=test%2Bkey"
                        && auth == Some("Bearer test+key") =>
                {
                    json!({"status": "success"})
                }
                "/user" if query == "apikey=test%2Bkey" => json!({"user": "mock"}),
                "/api/account/info" if query.starts_with("apikey=denied") => {
                    json!({"status": "error", "message": query})
                }
                "/api/account/info" if query.starts_with("apikey=down") => {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                "/api/account/info" if query.starts_with("apikey=big") => {
                    return "a".repeat(MAX_PROVIDER_BODY + 1).into_response();
                }
                _ => return StatusCode::UNAUTHORIZED.into_response(),
            };
            Json(result).into_response()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
        let client = client().unwrap();

        for slot in velvet_plugins::KNOWN_SLOTS {
            assert_eq!(
                validate(&client, slot.name, "test+key", None, Some(&base)).await,
                ProviderStatus::Ok,
                "{}",
                slot.name
            );
        }
        assert_eq!(
            validate(&client, "tmdb", "eyJ.foo.bar", None, Some(&base)).await,
            ProviderStatus::Ok
        );
        assert_eq!(
            validate(
                &client,
                "trakt",
                "test+key",
                Some("oauth-token"),
                Some(&base)
            )
            .await,
            ProviderStatus::Ok
        );
        for (secret, expected) in [
            ("", ProviderStatus::Missing),
            ("denied-secret", ProviderStatus::Invalid),
            ("incorrect-token", ProviderStatus::Invalid),
            ("down-secret", ProviderStatus::Unreachable),
            ("big-secret", ProviderStatus::Unreachable),
        ] {
            assert_eq!(
                validate(&client, "premiumize", secret, None, Some(&base)).await,
                expected
            );
        }
        server.abort();
    }
}
