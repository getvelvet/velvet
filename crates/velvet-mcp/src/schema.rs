use serde_json::{Value, json};
use std::sync::LazyLock;

fn string(description: &str) -> Value {
    json!({"type":"string","minLength":1,"description":description})
}
fn integer(description: &str, max: u64) -> Value {
    json!({"type":"integer","minimum":0,"maximum":max,"description":description})
}
fn choice(description: &str, values: &[&str]) -> Value {
    json!({"type":"string","enum":values,"description":description})
}
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

struct Hints {
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
}
fn tool(name: &str, description: &str, schema: Value, h: &Hints) -> Value {
    json!({"name":name,"description":description,"inputSchema":schema,"annotations":{"readOnlyHint":h.read_only,"destructiveHint":h.destructive,"idempotentHint":h.idempotent,"openWorldHint":h.open_world}})
}
pub fn catalog() -> &'static [Value] {
    static TOOLS: LazyLock<Vec<Value>> = LazyLock::new(|| {
        let provider = choice("Device authorization provider", &["realdebrid", "trakt"]);
        let kind = choice("Velvet media kind", &["movie", "series", "anime"]);
        let device = string("Device ID from velvet_list_devices");
        let media = string("Canonical Velvet media ID, for example movie:42");
        let season = integer("Season number", 65535);
        let episode = integer("Episode number", 65535);
        let title = string("Catalog title");
        let read = Hints {
            read_only: true,
            destructive: false,
            idempotent: true,
            open_world: false,
        };
        let external = Hints {
            open_world: true,
            ..read
        };
        let create = Hints {
            read_only: false,
            destructive: false,
            idempotent: false,
            open_world: false,
        };
        let oauth = Hints {
            open_world: true,
            ..create
        };
        let update = Hints {
            read_only: false,
            destructive: true,
            idempotent: true,
            open_world: false,
        };
        let playback = Hints {
            idempotent: false,
            ..update
        };
        // A plan writes only its own record; no screen changes.
        let planning = Hints {
            read_only: true,
            ..create
        };
        let commit = Hints {
            idempotent: true,
            ..update
        };
        let idempotency = json!({"type":"string","minLength":1,"maxLength":128,"description":"Optional key: the same request under the same key is the same plan"});
        let progress = object(
            json!({"media_id":media,"title":title,"kind":kind,"season":{"anyOf":[season,{"type":"null"}]},"episode":{"anyOf":[episode,{"type":"null"}]},"position_secs":{"type":"number","minimum":0,"description":"Resume position in seconds"},"duration_secs":{"anyOf":[{"type":"number","minimum":0},{"type":"null"}],"description":"Duration in seconds, if known"},"percent":{"type":"number","minimum":0,"maximum":100,"description":"Percentage watched"},"watched":{"type":"boolean","description":"Whether playback finished"},"last_played":{"type":"string","format":"date-time","description":"RFC 3339 playback timestamp"}}),
            &[
                "media_id",
                "title",
                "kind",
                "position_secs",
                "percent",
                "watched",
                "last_played",
            ],
        );
        let mut import = object(
            json!({"path":string("Canonical JSON file inside the server working directory (50 MiB maximum)"),"entries":{"type":"array","items":progress,"description":"Canonical watch progress records"},"dry_run":{"type":"boolean","default":false,"description":"Validate and count without importing"}}),
            &[],
        );
        import["oneOf"] = json!([{"required":["entries"]},{"required":["path"]}]);
        vec![
            tool(
                "velvet_doctor",
                "Inspect brain health and return actionable next steps.",
                object(
                    json!({"probe":{"type":"boolean","default":false,"description":"Make live provider health checks"}}),
                    &[],
                ),
                &external,
            ),
            tool(
                "velvet_start_device_auth",
                "Start device authorization. Give the user the verification URL and code.",
                object(
                    json!({"provider":provider,"client_id":string("Optional OAuth application ID"),"client_secret":string("Optional OAuth application secret. Never solicit secrets in chat.")}),
                    &["provider"],
                ),
                &oauth,
            ),
            tool(
                "velvet_poll_device_auth",
                "Poll after the provider's interval. Approval stores credentials in the brain.",
                object(
                    json!({"provider":provider,"session_id":string("Session ID returned by start")}),
                    &["provider", "session_id"],
                ),
                &oauth,
            ),
            tool(
                "velvet_get_setup_url",
                "Mint a short-lived browser link for the user to enter provider keys privately.",
                object(json!({}), &[]),
                &create,
            ),
            tool(
                "velvet_list_devices",
                "List registered devices with profile and latest telemetry.",
                object(json!({}), &[]),
                &read,
            ),
            tool(
                "velvet_set_device_audio_profile",
                "Update a TV profile used for stream ranking.",
                object(
                    json!({"device_id":device,"audio_output":choice("Audio connection",&["optical_spdif","hdmi_earc","stereo_pcm"]),"max_bitrate_mbps":integer("Preferred maximum bitrate in Mbps",65535),"name":string("TV display name")}),
                    &["device_id", "audio_output"],
                ),
                &update,
            ),
            tool(
                "velvet_test_resolve",
                "Scrape, check cache and rank streams without starting playback.",
                object(
                    json!({"media_id":media,"title":title,"kind":kind,"tmdb_id":integer("Numeric TMDb ID",u64::MAX),"imdb_id":string("IMDb title ID"),"year":integer("Release year",65535),"season":season,"episode":episode,"device_id":device}),
                    &["media_id", "title", "kind"],
                ),
                &external,
            ),
            tool(
                "velvet_search",
                "Find titles in the brain's catalogs.",
                object(
                    json!({"query":string("Title search text"),"kind":kind}),
                    &["query"],
                ),
                &external,
            ),
            tool(
                "velvet_play_on_tv",
                "Start a title on a TV only when the user asks (plans, then commits once). Reports whether the TV confirmed.",
                object(
                    json!({"device_id":device,"media_id":media,"season":season,"episode":episode,"stream_id":string("Optional selected stream ID")}),
                    &["device_id", "media_id"],
                ),
                &playback,
            ),
            tool(
                "velvet_plan",
                "Preview a TV action without changing any screen: effects, risk and preconditions. Commit it with velvet_commit.",
                object(
                    json!({"intent":choice("What the plan does",&["play","stop"]),"device_id":device,"media_id":media,"season":season,"episode":episode,"stream_id":string("Optional selected stream ID"),"start_secs":{"type":"number","minimum":0,"description":"Start here instead of the saved bookmark"},"idempotency_key":idempotency.clone()}),
                    &["intent", "device_id"],
                ),
                &planning,
            ),
            tool(
                "velvet_commit",
                "Commit a plan only when the user asks. Runs once; retries replay the result. A stale plan is refused with what changed.",
                object(
                    json!({"plan_id":string("plan_id from velvet_plan"),"idempotency_key":idempotency}),
                    &["plan_id"],
                ),
                &commit,
            ),
            tool(
                "velvet_plan_status",
                "Check a plan: planned, committed or expired, and whether its TV confirmed.",
                object(
                    json!({"plan_id":string("plan_id from velvet_plan")}),
                    &["plan_id"],
                ),
                &read,
            ),
            tool(
                "velvet_import_history",
                "Validate canonical watch progress and upsert it in batches.",
                import,
                &update,
            ),
        ]
    });
    &TOOLS
}

// Only implements the schema vocabulary used by the fixed tool catalog above.
pub fn validate(schema: &Value, value: &Value) -> Result<(), String> {
    let invalid = || "Invalid params: value does not match the tool schema".to_owned();
    if let Some(options) = schema["anyOf"].as_array() {
        return options
            .iter()
            .any(|s| validate(s, value).is_ok())
            .then_some(())
            .ok_or_else(invalid);
    }
    match schema["type"].as_str() {
        Some("object") => {
            let obj = value.as_object().ok_or_else(invalid)?;
            let fields = &schema["properties"];
            for key in schema["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !obj.contains_key(key) {
                    return Err(format!("Invalid params: missing {key}"));
                }
            }
            if let Some(options) = schema["oneOf"].as_array() {
                let count = options
                    .iter()
                    .filter(|s| {
                        s["required"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .all(|k| obj.contains_key(k.as_str().unwrap()))
                    })
                    .count();
                if count != 1 {
                    return Err("Invalid params: supply exactly one of entries or path".into());
                }
            }
            for (key, v) in obj {
                validate(fields.get(key).ok_or_else(invalid)?, v)?;
            }
        }
        Some("array") => {
            for v in value.as_array().ok_or_else(invalid)? {
                validate(&schema["items"], v)?
            }
        }
        Some("string")
            if value.as_str().is_some_and(|s| !s.trim().is_empty())
                && schema["enum"]
                    .as_array()
                    .is_none_or(|items| items.contains(value)) => {}
        Some("integer")
            if value
                .as_u64()
                .is_some_and(|n| n <= schema["maximum"].as_u64().unwrap_or(u64::MAX)) => {}
        Some("number")
            if value.as_f64().is_some_and(|n| {
                n >= 0.0 && schema["maximum"].as_f64().is_none_or(|max| n <= max)
            }) => {}
        Some("boolean") if value.is_boolean() => {}
        Some("null") if value.is_null() => {}
        _ => return Err(invalid()),
    }
    Ok(())
}
