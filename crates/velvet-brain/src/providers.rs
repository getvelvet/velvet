use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use velvet_plugins::looks_like_jwt;
use velvet_proto::{ProviderAccountInfo, ProviderStatus};

pub(crate) const PROVIDER_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_PROVIDER_BODY: usize = 128 * 1024;

pub(crate) fn client() -> reqwest::Result<Client> {
    Client::builder()
        .timeout(PROVIDER_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent(concat!("velvet-brain/", env!("VELVET_VERSION")))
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

const TRAKT_AVATAR_HOSTS: &[&str] = &[
    "walter-r2.trakt.tv",
    "walter.trakt.tv",
    "trakt.tv",
    "secure.gravatar.com",
    "www.gravatar.com",
    "gravatar.com",
];

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn contains_protected_secret(text: &str, protected: &[&str]) -> bool {
    let lower = text.to_ascii_lowercase();
    let decoded = percent_decode_lossy(text).to_ascii_lowercase();
    protected.iter().any(|secret| {
        let needle = secret.trim();
        if needle.len() < 4 {
            return false;
        }
        let needle_lower = needle.to_ascii_lowercase();
        lower.contains(&needle_lower) || decoded.contains(&needle_lower)
    })
}

fn clean_account_field(raw: Option<&str>, max_len: usize, protected: &[&str]) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= max_len
        && !trimmed.chars().any(char::is_control)
        && !contains_protected_secret(trimmed, protected))
    .then(|| trimmed.to_owned())
}

fn clean_joined_at(raw: Option<&str>, protected: &[&str]) -> Option<String> {
    let value = clean_account_field(raw, 64, protected)?;
    let b = value.as_bytes();
    let valid_date = b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit);
    valid_date.then_some(value)
}

fn clean_avatar_url(raw: Option<&str>, protected: &[&str]) -> Option<String> {
    let trimmed = clean_account_field(raw, 512, protected)?;
    let parsed = url::Url::parse(&trimmed).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let allowed_host = TRAKT_AVATAR_HOSTS.iter().any(|&h| h == host);
    (parsed.scheme() == "https"
        && allowed_host
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none())
    .then(|| {
        let s: String = parsed.into();
        (!contains_protected_secret(&s, protected)).then_some(s)
    })
    .flatten()
}

pub(crate) fn parse_trakt_account(
    value: &Value,
    protected: &[&str],
) -> Option<ProviderAccountInfo> {
    let user = value.get("user")?.as_object()?;
    let username =
        clean_account_field(user.get("username").and_then(Value::as_str), 128, protected)?;
    let name = clean_account_field(user.get("name").and_then(Value::as_str), 128, protected)
        .filter(|n| !n.eq_ignore_ascii_case(&username));
    let slug = clean_account_field(
        user.get("ids")
            .and_then(|ids| ids.get("slug"))
            .and_then(Value::as_str),
        128,
        protected,
    );
    let vip = user.get("vip").and_then(Value::as_bool);
    let private = user.get("private").and_then(Value::as_bool);
    let joined_at = clean_joined_at(user.get("joined_at").and_then(Value::as_str), protected);
    let avatar_url = clean_avatar_url(
        user.get("images")
            .and_then(|imgs| imgs.get("avatar"))
            .and_then(|av| av.get("full"))
            .and_then(Value::as_str),
        protected,
    );
    Some(ProviderAccountInfo {
        username,
        name,
        slug,
        vip,
        private,
        joined_at,
        avatar_url,
    })
}

pub(crate) async fn fetch_trakt_account(
    http: &Client,
    client_id: &str,
    access_token: &str,
    base_override: Option<&str>,
) -> Option<ProviderAccountInfo> {
    let (status, account) =
        validate_with_account(http, "trakt", client_id, Some(access_token), base_override).await;
    (status == ProviderStatus::Ok).then_some(account).flatten()
}

pub(crate) async fn validate(
    http: &Client,
    slot: &str,
    secret: &str,
    trakt_access_token: Option<&str>,
    base_override: Option<&str>,
) -> ProviderStatus {
    validate_with_account(http, slot, secret, trakt_access_token, base_override)
        .await
        .0
}

pub(crate) async fn validate_with_account(
    http: &Client,
    slot: &str,
    secret: &str,
    trakt_access_token: Option<&str>,
    base_override: Option<&str>,
) -> (ProviderStatus, Option<ProviderAccountInfo>) {
    let r = probe(http, slot, secret, trakt_access_token, base_override, None).await;
    (r.status, r.account)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    Ok,
    Missing,
    Auth,
    Forbidden,
    RateLimited(u64),
    Quota,
    Transport,
    Malformed,
    Upstream,
}
pub(crate) struct Probe {
    pub status: ProviderStatus,
    pub outcome: Outcome,
    pub account: Option<ProviderAccountInfo>,
    pub subscription: Option<velvet_proto::Subscription>,
}
impl Probe {
    fn failure(outcome: Outcome) -> Self {
        let status = match outcome {
            Outcome::Missing => ProviderStatus::Missing,
            Outcome::Auth | Outcome::Forbidden => ProviderStatus::Invalid,
            Outcome::Ok => ProviderStatus::Ok,
            _ => ProviderStatus::Unreachable,
        };
        Self {
            status,
            outcome,
            account: None,
            subscription: None,
        }
    }
}

pub(crate) async fn probe(
    http: &Client,
    slot: &str,
    secret: &str,
    trakt_access_token: Option<&str>,
    base_override: Option<&str>,
    wan: Option<&crate::wan::WanMonitor>,
) -> Probe {
    use Outcome::*;
    if secret.trim().is_empty() {
        return Probe::failure(Missing);
    }
    let Some(req) = probe_request(http, slot, secret, trakt_access_token, base_override) else {
        return Probe::failure(Auth);
    };
    let response = match req.timeout(PROVIDER_TIMEOUT).send().await {
        Result::Ok(r) => r,
        Err(e) if e.is_builder() => return Probe::failure(Auth),
        Err(_) => return Probe::failure(Transport),
    };
    if let Some(w) = wan
        && response
            .remote_addr()
            .is_some_and(|a| velvet_proto::net::is_public_ip(a.ip()))
    {
        w.note_ok();
    }
    let retry = response
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok()?.parse::<u64>().ok());
    match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Probe::failure(Auth),
        StatusCode::BAD_REQUEST => return Probe::failure(Forbidden),
        StatusCode::PAYMENT_REQUIRED => return Probe::failure(Quota),
        s if s == StatusCode::TOO_MANY_REQUESTS
            || (s == StatusCode::SERVICE_UNAVAILABLE && retry.is_some()) =>
        {
            return Probe::failure(RateLimited(retry.unwrap_or(30).clamp(1, 600)));
        }
        s if !s.is_success() => return Probe::failure(Upstream),
        _ => {}
    }
    let Some(v) = bounded_json::<Value>(response).await else {
        return Probe::failure(Malformed);
    };
    let outcome = match slot {
        "premiumize" | "alldebrid" if v["status"] == "success" => Ok,
        "premiumize" | "alldebrid" if v["status"] == "error" => Auth,
        "torbox" if v["success"] == true => Ok,
        "torbox" if v["error"] == "MONTHLY_LIMIT" => Quota,
        "torbox" if v["success"] == false => Auth,
        "tmdb" if v.get("images").is_some() => Ok,
        "realdebrid" if v.get("id").is_some() => Ok,
        "trakt" if v.is_array() || v.get("user").is_some() => Ok,
        "mdblist" if v.get("error").is_some() || v["response"] == false => Auth,
        "mdblist" if v.is_object() => Ok,
        _ => Malformed,
    };
    let mut report = Probe::failure(outcome);
    if outcome == Ok {
        if slot == "trakt"
            && let Some(t) = trakt_access_token
        {
            report.account = parse_trakt_account(&v, &[secret, t]);
        }
        report.subscription = subscription(slot, &v, chrono::Utc::now());
    }
    report
}

fn subscription(
    slot: &str,
    v: &Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<velvet_proto::Subscription> {
    use chrono::{DateTime, Utc};
    let epoch = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str()?.parse().ok())
            .filter(|n| *n > 0)
            .and_then(|n| DateTime::<Utc>::from_timestamp(n, 0))
            .filter(|t| t.timestamp() < 4102444800)
    };
    let iso = |v: &Value| {
        DateTime::parse_from_rfc3339(v.as_str()?)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    };
    let mut s = velvet_proto::Subscription {
        checked_at: now,
        state: "unknown".into(),
        ..Default::default()
    };
    let mut active = None;
    match slot {
        "premiumize" => {
            s.expires_at = epoch(&v["premium_until"]);
            if v.get("premium_until")
                .is_some_and(|x| x.is_null() || x == false)
            {
                active = Some(false);
            }
            s.quota_used_pct = v["limit_used"]
                .as_f64()
                .filter(|p| (0.0..=1.0).contains(p))
                .map(|p| 100. * p);
        }
        "realdebrid" => {
            active = match v["type"].as_str() {
                Some("premium") => Some(true),
                Some("free") => Some(false),
                _ => None,
            };
            s.expires_at = iso(&v["expiration"]).or_else(|| {
                v["premium"]
                    .as_i64()
                    .filter(|n| (1..=315360000).contains(n))
                    .map(|n| now + chrono::Duration::seconds(n))
            });
        }
        "torbox" => {
            let d = &v["data"];
            active = match d["plan"].as_u64() {
                Some(0) => Some(false),
                Some(1..=3) => Some(true),
                _ => None,
            };
            s.plan = match d["plan"].as_u64() {
                Some(0) => Some("Free"),
                Some(1) => Some("Essential"),
                Some(2) => Some("Standard"),
                Some(3) => Some("Pro"),
                _ => None,
            }
            .map(str::to_owned);
            s.auto_renews = d["is_subscribed"].as_bool();
            s.expires_at = iso(&d["premium_expires_at"]);
        }
        "alldebrid" => {
            let u = &v["data"]["user"];
            active = u["isPremium"].as_bool();
            s.auto_renews = u["isSubscribed"].as_bool();
            s.expires_at = epoch(&u["premiumUntil"]);
        }
        "trakt" => {
            active = v["user"]["vip"].as_bool();
            s.plan = active.map(|vip| if vip { "VIP" } else { "Standard" }.into());
        }
        "mdblist" => {
            s.plan = v["plan"]
                .as_str()
                .filter(|p| matches!(*p, "Free" | "Supporter" | "Premium" | "Pro" | "Standard"))
                .map(str::to_owned);
            active = if v["patron_status"] == "active_patron" {
                Some(true)
            } else {
                s.plan.as_ref().map(|p| p != "Free")
            };
            let usage = v["rate_limit"]
                .as_u64()
                .zip(v["rate_limit_remaining"].as_u64())
                .and_then(|(n, r)| Some((n, n.checked_sub(r)?)))
                .or_else(|| {
                    v["api_requests"]
                        .as_u64()
                        .zip(v["api_requests_count"].as_u64())
                });
            if let Some((max, used)) = usage
                && max > 0
                && used <= max
            {
                s.quota_used_pct = Some(100. * used as f64 / max as f64);
            }
            s.quota_reset_at = epoch(&v["rate_limit_reset"]);
        }
        _ => return None,
    }
    s.state = match (s.expires_at, active) {
        (Some(t), Some(false)) if t > now => {
            s.expires_at = None;
            "unknown"
        }
        (Some(t), _) if t <= now => "expired",
        (Some(_), _) | (_, Some(true)) => "active",
        (_, Some(false)) => "free",
        _ => "unknown",
    }
    .into();
    Some(s)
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
                "/api/account/info" if query == "apikey=forbidden" => {
                    return StatusCode::FORBIDDEN.into_response();
                }
                "/v4/user" => json!({"status":"error","error":{"code":"AUTH_BAD_APIKEY"}}),
                "/v1/api/user/me" => json!({"success":false,"error":"BAD_TOKEN"}),
                "/user" => json!({"response":false,"error":"Invalid API key"}),
                "/api/account/info" if query.starts_with("apikey=denied") => {
                    json!({"status": "error", "message": "not logged in"})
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
        for (slot, secret) in [
            ("premiumize", "denied"),
            ("premiumize", "forbidden"),
            ("alldebrid", "bad"),
            ("torbox", "bad"),
            ("mdblist", "bad"),
        ] {
            assert_eq!(
                probe(&client, slot, secret, None, Some(&base), None)
                    .await
                    .outcome,
                Outcome::Auth
            );
        }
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

    #[test]
    fn subscriptions_project_only_recognized_fields() {
        use serde_json::json;
        let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let parse = |id, v| subscription(id, &v, now).unwrap();
        for until in [json!(false), json!(null)] {
            let s = parse(
                "premiumize",
                json!({"premium_until":until,"limit_used":0.55}),
            );
            assert_eq!(s.state, "free");
            assert_eq!(s.quota_used_pct.unwrap().round(), 55.);
        }
        let s = parse("realdebrid", json!({"type":"premium","premium":86400}));
        assert_eq!(s.expires_at, Some(now + chrono::Duration::days(1)));
        let s = parse(
            "torbox",
            json!({"data":{"plan":2,"premium_expires_at":"2025-03-12T12:00:00Z","is_subscribed":false}}),
        );
        assert_eq!(s.state, "expired");
        assert_eq!(s.auto_renews, Some(false));
        assert_eq!(
            parse(
                "alldebrid",
                json!({"data":{"user":{"isPremium":true,"premiumUntil":1_900_000_000}}})
            )
            .state,
            "active"
        );
        assert_eq!(
            parse("trakt", json!({"user":{"vip":true}})).plan.as_deref(),
            Some("VIP")
        );
        let s = parse(
            "mdblist",
            json!({"api_requests":400,"api_requests_count":100,"plan":"private","email":"private"}),
        );
        assert_eq!(s.quota_used_pct, Some(25.));
        assert!(!serde_json::to_string(&s).unwrap().contains("private"));
        assert_eq!(
            parse("premiumize", json!({"premium_until":{}})).state,
            "unknown"
        );
    }

    #[test]
    fn parse_trakt_account_extracts_sanitized_profile_fields() {
        let payload = json!({
            "user": {
                "username": "cinephile",
                "name": "Alex Rivera",
                "vip": true,
                "private": false,
                "joined_at": "2019-04-12T10:00:00.000Z",
                "ids": { "slug": "cinephile" },
                "images": { "avatar": { "full": "https://walter.trakt.tv/images/avatar.png" } }
            }
        });
        let acct = parse_trakt_account(&payload, &["trakt-cid-canary", "trakt-tok-canary"])
            .expect("valid account");
        assert_eq!(acct.username, "cinephile");
        assert_eq!(acct.name.as_deref(), Some("Alex Rivera"));
        assert_eq!(acct.slug.as_deref(), Some("cinephile"));
        assert_eq!(acct.vip, Some(true));
        assert_eq!(acct.private, Some(false));
        assert_eq!(acct.joined_at.as_deref(), Some("2019-04-12T10:00:00.000Z"));
        assert_eq!(
            acct.avatar_url.as_deref(),
            Some("https://walter.trakt.tv/images/avatar.png")
        );

        // Rejects non-allowlisted hosts, non-https, custom ports, and duplicate display name.
        let unsafe_payload = json!({
            "user": {
                "username": "bread",
                "name": "BREAD",
                "joined_at": "not-a-date",
                "images": { "avatar": { "full": "https://evil.example/a.png" } }
            }
        });
        let safe = parse_trakt_account(&unsafe_payload, &[]).expect("sanitized account");
        assert_eq!(safe.username, "bread");
        assert_eq!(safe.name, None);
        assert_eq!(safe.joined_at, None);
        assert_eq!(safe.avatar_url, None);

        // Rejects credential reflection (raw or percent-encoded) across fields.
        let reflected_user = json!({
            "user": { "username": "hi-trakt-tok-canary" }
        });
        assert!(parse_trakt_account(&reflected_user, &["trakt-cid", "trakt-tok-canary"]).is_none());

        let reflected_fields = json!({
            "user": {
                "username": "safeuser",
                "name": "leaks trakt-cid-1234",
                "ids": { "slug": "trakt%2Dtok%2D9999" },
                "images": { "avatar": { "full": "https://walter.trakt.tv/img?x=trakt%2Dcid%2D1234" } }
            }
        });
        let filtered =
            parse_trakt_account(&reflected_fields, &["trakt-cid-1234", "trakt-tok-9999"])
                .expect("safe username survives while tainted fields drop");
        assert_eq!(filtered.username, "safeuser");
        assert_eq!(filtered.name, None);
        assert_eq!(filtered.slug, None);
        assert_eq!(filtered.avatar_url, None);

        // Rejects missing or control-character usernames.
        assert!(parse_trakt_account(&json!({"user": {}}), &[]).is_none());
        assert!(parse_trakt_account(&json!({"user": {"username": "bad\nname"}}), &[]).is_none());
    }
}
