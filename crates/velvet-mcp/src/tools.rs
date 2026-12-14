use crate::{ADMIN_HEADER, McpServer, sensitive_header};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::Url;
use velvet_proto::*;

pub(crate) type ToolResult<T = Value> = Result<T, Value>;
pub(crate) fn error(code: &str, message: &str, hint: &str) -> Value {
    json!({"code":code,"error":message,"hint":hint})
}
fn invalid_response() -> Value {
    error(
        "invalid_brain_response",
        "Unexpected response from the brain",
        "Verify the brain version and endpoint.",
    )
}
fn transport() -> Value {
    error(
        "brain_unreachable",
        "Brain request failed or timed out",
        "Check the brain URL and service status before retrying.",
    )
}
fn decode<T: DeserializeOwned>(v: Value) -> ToolResult<T> {
    serde_json::from_value(v).map_err(|_| invalid_response())
}
fn encode<T: Serialize>(v: T) -> ToolResult {
    serde_json::to_value(v).map_err(|_| invalid_response())
}
fn api_error(body: &[u8], status: u16) -> Value {
    match serde_json::from_slice::<ApiErrorBody>(body) {
        Ok(e) => {
            let mut err = json!({"code":e.code,"error":e.error,"hint":e.hint});
            // A stale plan says what moved.
            if let Some(diff) = serde_json::from_slice::<Value>(body)
                .ok()
                .and_then(|v| v.get("diff").filter(|d| d.is_array()).cloned())
            {
                err["diff"] = diff;
            }
            err
        }
        Err(_) => error(
            "brain_http_error",
            &format!("Brain returned HTTP {status}"),
            "Check the brain version, URL and authentication.",
        ),
    }
}

fn redact_pin_material(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| {
                !matches!(
                    key.to_ascii_lowercase().as_str(),
                    "pin"
                        | "current_pin"
                        | "new_pin"
                        | "hash"
                        | "salt"
                        | "parental_token"
                        | "profile_pins"
                        | "pin_hash"
                        | "pin_salt"
                )
            });
            for item in fields.values_mut() {
                redact_pin_material(item);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_pin_material),
        _ => {}
    }
}

impl McpServer {
    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, self.base.join(path).expect("fixed endpoint path"))
    }
    pub(crate) async fn send(&self, request: RequestBuilder) -> ToolResult {
        let mut request = request.build().map_err(|_| transport())?;
        let sent_token = self.admin_token.read().expect("admin token lock").clone();
        if let Some(token) = &sent_token {
            request.headers_mut().insert(ADMIN_HEADER, token.clone());
        }
        let retry = self
            .admin_token_path
            .as_ref()
            .and_then(|_| request.try_clone());
        let mut response = self
            .client
            .execute(request)
            .await
            .map_err(|_| transport())?;
        if response.status() == StatusCode::UNAUTHORIZED
            && let Some(mut retry) = retry
            && let Some(token) = self.reload_admin_token(sent_token.as_ref())
        {
            retry.headers_mut().insert(ADMIN_HEADER, token);
            response = self.client.execute(retry).await.map_err(|_| transport())?;
        }
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| transport())? {
            if body.len() + chunk.len() > 16 * 1024 * 1024 {
                return Err(invalid_response());
            }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(api_error(&body, status.as_u16()));
        }
        serde_json::from_slice(&body).map_err(|_| invalid_response())
    }

    fn reload_admin_token(
        &self,
        sent: Option<&reqwest::header::HeaderValue>,
    ) -> Option<reqwest::header::HeaderValue> {
        let path = self.admin_token_path.as_deref()?;
        let mut cached = self.admin_token.write().expect("admin token lock");
        let token = sensitive_header(&(self.admin_token_reader)(path)?).ok()?;
        if Some(&token) == sent {
            return None;
        }
        *cached = Some(token.clone());
        Some(token)
    }

    fn request_with_id(
        &self,
        method: Method,
        collection: &str,
        id: &str,
        action: Option<&str>,
    ) -> ToolResult<RequestBuilder> {
        if matches!(id, "." | "..")
            || id.contains(['/', '\\', '%'])
            || id.chars().any(char::is_control)
        {
            return Err(error(
                "invalid_id",
                "Invalid path segment",
                "Use an ID returned by the corresponding list tool.",
            ));
        }
        let mut url = self.base.join(collection).expect("fixed endpoint path");
        {
            let mut segments = url.path_segments_mut().expect("HTTP URL");
            segments.push(id);
            if let Some(action) = action {
                segments.push(action);
            }
        }
        Ok(self.client.request(method, url))
    }

    pub(crate) async fn call(&self, name: &str, args: &Value) -> ToolResult {
        let string = |key: &str| args[key].as_str().unwrap_or_default();
        match name {
            "velvet_doctor" => {
                let mut req = self.request(Method::GET, "api/v1/diagnostics");
                if args["probe"] == true {
                    req = req.query(&[("probe", "1")])
                }
                let mut report = self.send(req).await?;
                redact_pin_material(&mut report);
                let steps = next_steps(&report)?;
                report["next_steps"] = json!(steps);
                Ok(report)
            }
            "velvet_start_device_auth" | "velvet_poll_device_auth" => {
                let start = name == "velvet_start_device_auth";
                let action = if start { "start" } else { "poll" };
                let mut body = args.clone();
                body.as_object_mut().unwrap().remove("provider");
                let path = format!("api/v1/setup/auth/{}/{action}", string("provider"));
                let response = self
                    .send(self.request(Method::POST, &path).json(&body))
                    .await?;
                if start {
                    encode(decode::<DeviceAuthStartResponse>(response)?)
                } else {
                    encode(decode::<DeviceAuthPollResponse>(response)?)
                }
            }
            "velvet_get_setup_url" => {
                let res: SetupTokenResponse = decode(
                    self.send(self.request(Method::POST, "api/v1/setup/token"))
                        .await?,
                )?;
                Ok(json!({"setup_url":res.setup_url,"expires_in_secs":res.expires_in_secs}))
            }
            "velvet_get_pair_url" => {
                let res: PairingLinkResponse = decode(
                    self.send(self.request(Method::POST, "api/v1/pairing/link"))
                        .await?,
                )?;
                if res.expires_in_secs == 0 {
                    return Err(invalid_response());
                }
                let mut out = json!({
                    "brain_name": compact_text(&res.brain_name),
                    "pair_url": validate_pair_link_url(&res.pair_url)?,
                    "expires_in_secs": res.expires_in_secs,
                    "single_use": res.single_use,
                });
                if let Some(mdns) = res
                    .mdns_pair_url
                    .as_deref()
                    .filter(|u| !u.trim().is_empty())
                {
                    out["mdns_pair_url"] = json!(validate_pair_link_url(mdns)?);
                }
                if let Some(ts) = res
                    .tailscale_pair_url
                    .as_deref()
                    .filter(|u| !u.trim().is_empty())
                {
                    out["tailscale_pair_url"] = json!(validate_pair_link_url(ts)?);
                }
                Ok(out)
            }
            "velvet_list_devices" => self.send(self.request(Method::GET, "api/v1/devices")).await,
            "velvet_set_device_audio_profile" => {
                let req = self
                    .request_with_id(
                        Method::POST,
                        "api/v1/devices",
                        string("device_id"),
                        Some("profile"),
                    )
                    .map_err(|_| {
                        error(
                            "invalid_device_id",
                            "Invalid device path segment",
                            "Use a registered device ID.",
                        )
                    })?;
                let patch: DeviceProfilePatchRequest = decode(args.clone())?;
                self.send(req.json(&patch)).await
            }
            "velvet_search" => {
                let mut req = self
                    .request(Method::GET, "api/v1/search")
                    .query(&[("q", string("query"))]);
                if let Some(id) = args["device_id"].as_str() {
                    req = req.header("x-velvet-device", id);
                }
                if let Some(kind) = args["kind"].as_str() {
                    req = req.query(&[("kind", kind)])
                }
                let results: Vec<SearchItem> = decode(self.send(req).await?)?;
                encode(
                    results
                        .into_iter()
                        .map(SearchResult::from)
                        .collect::<Vec<_>>(),
                )
            }
            "velvet_test_resolve" => {
                let mut body = args.clone();
                body["ids"] = json!({"tmdb":args["tmdb_id"],"imdb":args["imdb_id"]});
                let req: StreamResolveRequest = decode(body)?;
                let res: StreamResolveResponse = decode(
                    self.send(
                        self.request(Method::POST, "api/v1/streams/resolve")
                            .json(&req),
                    )
                    .await?,
                )?;
                Ok(
                    json!({"elapsed_ms":res.elapsed_ms,"candidate_count":res.candidates.len(),"cached_count":res.candidates.iter().filter(|s|s.cached).count(),"auto_play":res.auto_play.as_ref().map(candidate_summary),"candidates":res.candidates.iter().take(10).map(candidate_summary).collect::<Vec<_>>()}),
                )
            }
            "velvet_play_on_tv" => tokio::time::timeout(self.timeout, self.play(args))
                .await
                .map_err(|_| transport())?,
            "velvet_plan" => self.plan(args).await,
            "velvet_commit" => {
                self.commit(string("plan_id"), args["idempotency_key"].as_str())
                    .await
            }
            "velvet_plan_status" => {
                let path = format!("api/v1/plans/{}", plan_segment(string("plan_id"))?);
                let status: PlanStatus =
                    decode(self.send(self.request(Method::GET, &path)).await?)?;
                encode(status)
            }
            "velvet_import_history" => self.import_history(args).await,
            "velvet_list_local_libraries" => {
                self.send(self.request(Method::GET, "api/v1/setup/local-libraries"))
                    .await
            }
            "velvet_test_local_library" => {
                self.send(
                    self.request(Method::POST, "api/v1/setup/local-libraries/test")
                        .json(args),
                )
                .await
            }
            "velvet_rescan_local_library" => {
                self.send(self.request_with_id(
                    Method::POST,
                    "api/v1/setup/local-libraries",
                    string("id"),
                    Some("rescan"),
                )?)
                .await
            }
            "velvet_list_adapters" => {
                self.send(self.request(Method::GET, "api/v1/setup/adapters"))
                    .await
            }
            "velvet_sync_adapter" => {
                self.send(
                    self.request_with_id(
                        Method::POST,
                        "api/v1/setup/adapters",
                        string("id"),
                        Some("sync"),
                    )?
                    .timeout(self.timeout.max(std::time::Duration::from_secs(120))),
                )
                .await
            }
            "velvet_list_plugins" => {
                self.send(self.request(Method::GET, "api/v1/setup/plugins"))
                    .await
            }
            "velvet_install_plugin" => {
                validate_plugin_source(string("url"), args["sha256"].as_str())?;
                self.send(
                    self.request(Method::POST, "api/v1/setup/plugins/install")
                        .json(args),
                )
                .await
            }
            "velvet_remove_plugin" => {
                self.send(self.request_with_id(
                    Method::DELETE,
                    "api/v1/setup/plugins",
                    string("id"),
                    None,
                )?)
                .await
            }
            "velvet_update_status" => {
                self.send(self.request(Method::GET, "api/v1/system/update"))
                    .await
            }
            _ => unreachable!("validated against catalog"),
        }
    }

    /// Persist a preview of a TV action (`POST /api/v1/plans`).
    async fn plan(&self, args: &Value) -> ToolResult {
        let mut body = json!({"intent": args["intent"], "to": args["device_id"]});
        if let Some(media_id) = args["media_id"].as_str() {
            body["media"] = json!({
                "media_id": media_id,
                "season": args["season"],
                "episode": args["episode"],
                "stream_id": args["stream_id"],
            });
        }
        for key in ["start_secs", "idempotency_key"] {
            if !args[key].is_null() {
                body[key] = args[key].clone();
            }
        }
        let request: PlanRequest = decode(body)?;
        let plan: PlanResponse = decode(
            self.send(self.request(Method::POST, "api/v1/plans").json(&request))
                .await?,
        )?;
        encode(plan)
    }

    /// Commit a plan exactly once. Retries replay the stored result; a moved
    /// precondition comes back as `STALE` with what changed.
    async fn commit(&self, plan_id: &str, idempotency_key: Option<&str>) -> ToolResult {
        let path = format!("api/v1/plans/{}/commit", plan_segment(plan_id)?);
        let response: CommitResponse = decode(
            self.send(
                self.request(Method::POST, &path)
                    .json(&json!({"idempotency_key": idempotency_key})),
            )
            .await?,
        )?;
        encode(response)
    }

    /// Plan → commit over Brain HTTP: the TV's own confirmation decides the receipt.
    async fn play(&self, args: &Value) -> ToolResult {
        let target = args["device_id"].as_str().unwrap_or_default();
        let mut plan_args = args.clone();
        plan_args["intent"] = json!("play");
        let plan = self.plan(&plan_args).await?;
        if plan["preconditions"]["online"] != true {
            return Err(offline());
        }
        let plan_id = plan["plan_id"].as_str().ok_or_else(invalid_response)?;
        let commit = self.commit(plan_id, None).await?;
        let status = match commit["state"].as_str() {
            Some("confirmed") => "confirmed",
            Some("sent_unconfirmed") => "sent",
            Some("stale") => return Err(offline()),
            _ => return Err(invalid_response()),
        };
        Ok(json!({
            "status": status,
            "device_id": target,
            "media_id": args["media_id"],
            "plan_id": plan_id,
            "command_id": commit["command_id"],
        }))
    }
}

fn offline() -> Value {
    error(
        "device_offline",
        "TV is not connected",
        "Reconnect the TV and list devices.",
    )
}

/// Plan ids are brain-minted hex: anything else never reaches a URL path.
fn plan_segment(id: &str) -> ToolResult<&str> {
    if !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(id)
    } else {
        Err(error(
            "invalid_plan_id",
            "Invalid plan ID",
            "Use the plan_id returned by velvet_plan.",
        ))
    }
}

fn validate_pair_link_url(raw: &str) -> ToolResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(invalid_response());
    }
    let url = Url::parse(raw).map_err(|_| invalid_response())?;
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
        return Err(invalid_response());
    }
    Ok(url.to_string())
}

fn candidate_summary(s: &StreamCandidate) -> Value {
    json!({"id":compact_text(&s.id),"provider":compact_text(&s.provider),"title":compact_text(&s.raw_title),"cached":s.cached,"score":s.score,"optical_badge":s.optical_badge})
}

fn compact_text(text: &str) -> String {
    let mut separator = false;
    let mut result = String::new();
    let mut remaining = 200;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            separator = !result.is_empty();
            continue;
        }
        if remaining <= usize::from(separator) {
            break;
        }
        if separator {
            result.push(' ');
            remaining -= 1;
            separator = false;
        }
        result.push(ch);
        remaining -= 1;
    }
    result
}

#[derive(Deserialize)]
struct SearchItem {
    id: String,
    ids: ExternalIds,
    kind: MediaKind,
    title: String,
    year: Option<u16>,
}

#[derive(Serialize)]
struct SearchResult {
    media_id: String,
    kind: MediaKind,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    year: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tmdb_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    imdb_id: Option<String>,
}

impl From<SearchItem> for SearchResult {
    fn from(item: SearchItem) -> Self {
        Self {
            media_id: compact_text(&item.id),
            kind: item.kind,
            title: compact_text(&item.title),
            year: item.year,
            tmdb_id: item.ids.tmdb,
            imdb_id: item
                .ids
                .imdb
                .as_deref()
                .map(compact_text)
                .filter(|s| !s.is_empty()),
        }
    }
}

fn validate_plugin_source(url: &str, sha256: Option<&str>) -> ToolResult<()> {
    if !url.starts_with("https://")
        || !Url::parse(url).is_ok_and(|url| {
            url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
    {
        return Err(error(
            "invalid_plugin_url",
            "Expected a public HTTPS plugin URL without credentials, query, or fragment",
            "Use the URL of a release artifact.",
        ));
    }
    if sha256.is_some_and(|hash| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(error(
            "invalid_sha256",
            "Expected 64 hexadecimal digits",
            "Use the release artifact's SHA-256 digest.",
        ));
    }
    Ok(())
}

fn next_steps(report: &Value) -> ToolResult<Vec<String>> {
    let slots = report["slots"].as_array().ok_or_else(invalid_response)?;
    let has_tmdb = slots
        .iter()
        .any(|s| s["slot"] == "tmdb" && s["configured"] == true);
    let plugins = report["plugins"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let has_role = |plugin: &Value, role: &str| {
        plugin["roles"]
            .as_array()
            .is_some_and(|roles| roles.iter().any(|r| r == role))
    };
    let is_active_debrid = |slot: &str| {
        plugins
            .iter()
            .any(|plugin| plugin["id"] == slot && has_role(plugin, "debrid"))
    };
    let has_active_debrid = slots.iter().any(|s| {
        s["role"] == "debrid"
            && s["configured"] == true
            && s["slot"].as_str().is_some_and(is_active_debrid)
    });
    let mut steps = Vec::new();
    for s in slots {
        let slot = s["slot"].as_str().ok_or_else(invalid_response)?;
        let step = match s["status"].as_str() {
            Some("invalid") => Some(format!("Reauthorize {slot} using {}.", setup_tool(slot))),
            Some("missing") if report["needs_setup"] == true && slot == "tmdb" && !has_tmdb => {
                Some(
                    "Configure tmdb using velvet_get_setup_url (required for catalog metadata)."
                        .into(),
                )
            }
            Some("missing")
                if report["needs_setup"] == true
                    && s["role"] == "debrid"
                    && is_active_debrid(slot)
                    && !has_active_debrid =>
            {
                Some(format!(
                    "Configure {slot} using {} if this is your preferred debrid provider.",
                    setup_tool(slot),
                ))
            }
            Some("unreachable") => Some(format!(
                "Check connectivity to {slot}, then retry velvet_doctor with probe enabled."
            )),
            _ => None,
        };
        if let Some(step) = step {
            steps.push(step)
        }
    }
    if slots.iter().any(|s| s["status"] == "unchecked") {
        steps.push("Run velvet_doctor with probe enabled to check configured providers.".into())
    }
    // Custom Stremio addons: report by id only. Agents never handle addon
    // URLs (they embed debrid keys); the user re-enters them in the browser.
    let addons = report["addons"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for addon in addons {
        let Some(id) = addon["id"].as_str() else {
            continue;
        };
        match addon["status"].as_str() {
            Some("invalid") => steps.push(format!(
                "Custom addon {id} is misconfigured; ask the user to fix its URL via velvet_get_setup_url (LAN addons: velvet-brain addon add on the brain host)."
            )),
            Some("unreachable") => steps.push(format!(
                "Check that custom addon {id} is online, then retry velvet_doctor with probe enabled."
            )),
            _ => {}
        }
    }
    let adapters = report["adapters"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for adapter in adapters {
        if adapter["enabled"] != true {
            continue;
        }
        let Some(id) = adapter["id"].as_str() else {
            continue;
        };
        if adapter["status"].as_str() == Some("invalid") {
            let step = match adapter["problem"].as_str().filter(|p| !p.trim().is_empty()) {
                Some(problem) => format!("Adapter {id}: {problem}."),
                None => format!(
                    "Adapter {id} failed its check; inspect it with velvet_list_adapters or velvet-brain adapter test {id}."
                ),
            };
            steps.push(step);
        }
    }
    let configured =
        |source: &Value| !matches!(source["status"].as_str(), Some("invalid" | "missing"));
    let has_adapter = adapters.iter().any(|adapter| {
        adapter["enabled"] == true
            && adapter["status"].as_str() != Some("missing")
            && (adapter["origin"].as_str().is_some() || configured(adapter))
    });
    if report["needs_setup"].as_bool() != Some(false)
        && !has_adapter
        && !addons.iter().any(configured)
    {
        let has_scrapers = plugins.iter().any(|plugin| has_role(plugin, "scraper"));
        let has_debrid = plugins.iter().any(|plugin| has_role(plugin, "debrid"));
        if !has_scrapers || !has_debrid {
            steps.push("Install the Velvet provider-pack for scraper and debrid plugins. Then connect your debrid provider.".into());
        }
        if has_scrapers && report["builtin_scrapers"] == false {
            steps.push("No stream scrapers are enabled. Re-enable scrapers.builtin or add a custom addon via velvet_get_setup_url.".into());
        }
    }
    if report["devices"].as_array().is_some_and(Vec::is_empty) {
        steps.push("Open Velvet on the TV and connect it to this brain.".into())
    }
    Ok(steps)
}
fn setup_tool(slot: &str) -> &'static str {
    if matches!(slot, "realdebrid" | "trakt") {
        "velvet_start_device_auth"
    } else {
        "velvet_get_setup_url"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_steps_report_addons_by_id_and_check_installed_roles() {
        let report = json!({
            "slots": [], "plugins": [], "needs_setup": false, "devices": [{}],
            "builtin_scrapers": false,
            "addons": [
                {"id": "aio", "status": "invalid", "origin": "https://aio.example.com"},
                {"id": "home", "status": "unreachable", "origin": "http://192.168.1.2:8000"},
            ],
        });
        let steps = next_steps(&report).unwrap();
        assert!(
            steps
                .iter()
                .any(|s| s.starts_with("Custom addon aio is misconfigured"))
        );
        assert!(
            steps
                .iter()
                .any(|s| s.starts_with("Check that custom addon home is online"))
        );
        // An unreachable addon is still a configured source (often transient).
        assert!(
            !steps
                .iter()
                .any(|s| s.starts_with("No stream scrapers are enabled"))
        );
        let none = json!({
            "slots": [], "plugins": [], "devices": [{}], "builtin_scrapers": false,
            "addons": [{"id": "aio", "status": "invalid"}],
        });
        assert!(
            next_steps(&none)
                .unwrap()
                .iter()
                .any(|s| s.contains("provider-pack"))
        );
        let healthy = json!({"slots": [], "plugins": [{"roles":["scraper"]},{"roles":["debrid"]}], "devices": [{}], "builtin_scrapers": true});
        assert!(
            next_steps(&healthy).unwrap().is_empty(),
            "older brains without addon fields still work"
        );
    }

    #[test]
    fn next_steps_distinguish_adapter_playback_and_installed_debrid() {
        let mut report = json!({
            "slots":[{"slot":"realdebrid","role":"debrid","status":"missing","configured":false}],
            "plugins":[], "needs_setup":true, "devices":[{}], "builtin_scrapers":true
        });
        let steps = next_steps(&report).unwrap();
        assert_eq!(steps.len(), 1);
        assert!(steps[0].contains("provider-pack"));
        report["adapters"] = json!([{"enabled":true,"status":"unreachable"}]);
        assert!(next_steps(&report).unwrap().is_empty());
        report["adapters"][0]["enabled"] = json!(false);
        assert!(next_steps(&report).unwrap()[0].contains("provider-pack"));
        report["needs_setup"] = json!(false);
        assert!(
            next_steps(&report).unwrap().is_empty(),
            "healthy local-library-only brain should not recommend provider-pack"
        );
        report["needs_setup"] = json!(true);
        report["plugins"] =
            json!([{"id":"realdebrid","roles":["debrid"]},{"id":"scraper","roles":["scraper"]}]);
        let steps = next_steps(&report).unwrap();
        assert_eq!(steps.len(), 1);
        assert!(steps[0].contains("Configure realdebrid using velvet_start_device_auth"));
    }

    #[test]
    fn next_steps_reports_invalid_size_cap_adapter_without_demanding_provider_pack() {
        let report = json!({
            "slots": [],
            "plugins": [],
            "needs_setup": true,
            "devices": [{}],
            "builtin_scrapers": false,
            "adapters": [{
                "id": "home-jf",
                "enabled": true,
                "origin": "http://192.168.1.50:8096",
                "status": "invalid",
                "problem": "adapter response exceeded size cap"
            }]
        });
        let steps = next_steps(&report).unwrap();
        assert_eq!(
            steps,
            vec!["Adapter home-jf: adapter response exceeded size cap."]
        );
        assert!(
            !steps.iter().any(|s| s.contains("provider-pack")),
            "configured adapter with size-cap problem must not demand provider-pack: {steps:?}"
        );
    }
}
