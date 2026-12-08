use crate::McpServer;
use reqwest::{Method, RequestBuilder};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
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

impl McpServer {
    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, self.base.join(path).expect("fixed endpoint path"))
    }
    pub(crate) async fn send(&self, request: RequestBuilder) -> ToolResult {
        let mut response = request.send().await.map_err(|_| transport())?;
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

    pub(crate) async fn call(&self, name: &str, args: &Value) -> ToolResult {
        let string = |key: &str| args[key].as_str().unwrap_or_default();
        match name {
            "velvet_doctor" => {
                let mut req = self.request(Method::GET, "api/v1/diagnostics");
                if args["probe"] == true {
                    req = req.query(&[("probe", "1")])
                }
                let mut report = self.send(req).await?;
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
            "velvet_list_devices" => self.send(self.request(Method::GET, "api/v1/devices")).await,
            "velvet_set_device_audio_profile" => {
                let id = string("device_id");
                if matches!(id, "." | "..") || id.contains(['/', '\\', '%']) {
                    return Err(error(
                        "invalid_device_id",
                        "Invalid device path segment",
                        "Use a registered device ID.",
                    ));
                }
                let mut url = self.base.clone();
                url.path_segments_mut()
                    .unwrap()
                    .extend(["api", "v1", "devices", id, "profile"]);
                let patch: DeviceProfilePatchRequest = decode(args.clone())?;
                self.send(self.client.post(url).json(&patch)).await
            }
            "velvet_search" => {
                let mut req = self
                    .request(Method::GET, "api/v1/search")
                    .query(&[("q", string("query"))]);
                if let Some(kind) = args["kind"].as_str() {
                    req = req.query(&[("kind", kind)])
                }
                self.send(req).await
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
            _ => unreachable!("validated against catalog"),
        }
    }

    /// Preview a TV action (`POST /api/v1/plans`): read-only, nothing on a screen changes.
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

fn candidate_summary(s: &StreamCandidate) -> Value {
    json!({"id":s.id,"provider":s.provider,"title":s.raw_title,"cached":s.cached,"score":s.score,"optical_badge":s.optical_badge})
}

fn next_steps(report: &Value) -> ToolResult<Vec<String>> {
    let slots = report["slots"].as_array().ok_or_else(invalid_response)?;
    let has_tmdb = slots
        .iter()
        .any(|s| s["slot"] == "tmdb" && s["configured"] == true);
    let loaded_debrid_ids: Vec<&str> = report["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| {
            p["roles"]
                .as_array()
                .is_some_and(|roles| roles.iter().any(|r| r == "debrid"))
        })
        .filter_map(|p| p["id"].as_str())
        .collect();
    let is_active_debrid = |slot: &str| {
        if loaded_debrid_ids.is_empty() {
            matches!(slot, "realdebrid" | "premiumize" | "torbox")
        } else {
            loaded_debrid_ids.contains(&slot)
        }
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
    if report["builtin_scrapers"] == false && !addons.iter().any(|a| a["status"] != "invalid") {
        steps.push("No stream scrapers are enabled: re-enable scrapers.builtin or add a custom addon via velvet_get_setup_url.".into())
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
    fn next_steps_report_addons_by_id_and_flag_missing_scrapers() {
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
                .any(|s| s.starts_with("No stream scrapers are enabled"))
        );
        let healthy =
            json!({"slots": [], "plugins": [], "devices": [{}], "builtin_scrapers": true});
        assert!(
            next_steps(&healthy).unwrap().is_empty(),
            "older brains without addon fields still work"
        );
    }
}
