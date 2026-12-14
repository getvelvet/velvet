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
        let upsert = Hints {
            idempotent: true,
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
        let import = object(
            json!({"path":string("Relative path to a canonical JSON file inside the server working directory (50 MiB maximum; stdio transport only — use entries over HTTP)"),"entries":{"type":"array","items":progress,"description":"Canonical watch progress records"},"dry_run":{"type":"boolean","default":false,"description":"Validate and count without importing"}}),
            &[],
        );
        let id = |description| object(json!({"id":string(description)}), &["id"]);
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
                    json!({"provider":provider,"client_id":string("Optional OAuth application ID")}),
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
            // Mints a 15-minute setup credential (capable of editing secrets/addons/plugins
            // and evicting older setup tokens), so keep readOnlyHint: false so gateways
            // require approval before minting it.
            tool(
                "velvet_get_setup_url",
                "Mint a short-lived browser link for the user to enter provider keys privately.",
                object(json!({}), &[]),
                &create,
            ),
            tool(
                "velvet_get_pair_url",
                "Mint a short-lived (5 min), single-use browser pairing link for a require_auth Brain (open only one URL; expires automatically).",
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
                    json!({"query":string("Title search text"),"kind":kind,"device_id":device}),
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
                &create,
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
                "Validate canonical watch progress and upsert it in batches. Supply exactly one of entries or path.",
                import,
                &upsert,
            ),
            tool(
                "velvet_list_local_libraries",
                "List configured local media libraries and their scan status.",
                object(json!({}), &[]),
                &read,
            ),
            tool(
                "velvet_test_local_library",
                "Check a folder on the Brain host for local media without adding a library.",
                object(
                    json!({"path":string("Folder path on the Brain host"),"id":string("Existing or proposed library ID"),"removable":{"type":"boolean","description":"Whether the folder is on a removable drive"},"sentinel":string("Optional marker filename for a removable drive")}),
                    &["path"],
                ),
                &read,
            ),
            tool(
                "velvet_rescan_local_library",
                "Trigger a fresh scan of a configured local media library.",
                id("Library ID from velvet_list_local_libraries"),
                &create,
            ),
            tool(
                "velvet_list_adapters",
                "List configured Jellyfin, Plex, and WebDAV adapters and their status.",
                object(json!({}), &[]),
                &read,
            ),
            tool(
                "velvet_sync_adapter",
                "Sync the catalog of a configured media server adapter.",
                id("Adapter ID from velvet_list_adapters"),
                &oauth,
            ),
            tool(
                "velvet_list_plugins",
                "List installed Wasm plugins and their roles.",
                object(json!({}), &[]),
                &read,
            ),
            tool(
                "velvet_install_plugin",
                "Download, verify, and install a plugin from a public HTTPS release URL.",
                object(
                    json!({"url":string("Public HTTPS release artifact URL"),"sha256":string("Optional SHA-256 digest as 64 hexadecimal digits")}),
                    &["url"],
                ),
                &oauth,
            ),
            tool(
                "velvet_remove_plugin",
                "Remove an installed plugin and reload the plugin host.",
                id("Plugin ID from velvet_list_plugins"),
                &update,
            ),
            tool(
                "velvet_update_status",
                "Check the Brain's installed version and available update.",
                object(json!({}), &[]),
                &read,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_inputs_have_no_credential_properties() {
        fn check(value: &Value) {
            if let Some(object) = value.as_object() {
                if let Some(properties) = object.get("properties").and_then(Value::as_object) {
                    for property in properties.keys() {
                        let lower = property.to_ascii_lowercase();
                        assert!(
                            !["secret", "token", "password", "api_key"]
                                .iter()
                                .any(|key| lower.contains(key)),
                            "credential property {property}"
                        );
                    }
                }
                object.values().for_each(check);
            }
            if let Some(items) = value.as_array() {
                items.iter().for_each(check);
            }
        }
        for tool in catalog() {
            check(&tool["inputSchema"]);
        }
    }

    #[test]
    fn tool_inputs_have_no_root_composition_keywords() {
        for tool in catalog() {
            for keyword in ["oneOf", "anyOf", "allOf"] {
                assert!(
                    tool["inputSchema"].get(keyword).is_none(),
                    "{} has root-level {keyword}",
                    tool["name"]
                );
            }
        }
    }

    #[test]
    fn annotations_cover_every_tool_in_catalog() {
        let expected = [
            ("doctor", true, false, true, true),
            ("start_device_auth", false, false, false, true),
            ("poll_device_auth", false, false, false, true),
            ("get_setup_url", false, false, false, false),
            ("get_pair_url", false, false, false, false),
            ("list_devices", true, false, true, false),
            ("set_device_audio_profile", false, true, true, false),
            ("test_resolve", true, false, true, true),
            ("search", true, false, true, true),
            ("play_on_tv", false, true, false, false),
            ("plan", false, false, false, false),
            ("commit", false, true, true, false),
            ("plan_status", true, false, true, false),
            ("import_history", false, false, true, false),
            ("list_local_libraries", true, false, true, false),
            ("test_local_library", true, false, true, false),
            ("rescan_local_library", false, false, false, false),
            ("list_adapters", true, false, true, false),
            ("sync_adapter", false, false, false, true),
            ("list_plugins", true, false, true, false),
            ("install_plugin", false, false, false, true),
            ("remove_plugin", false, true, true, false),
            ("update_status", true, false, true, false),
        ];
        assert_eq!(
            expected.len(),
            catalog().len(),
            "update this annotation table whenever adding or removing MCP tools"
        );
        for (name, read, destructive, idempotent, external) in expected {
            let tool = catalog()
                .iter()
                .find(|tool| tool["name"] == format!("velvet_{name}"))
                .unwrap_or_else(|| panic!("missing tool velvet_{name}"));
            assert_eq!(
                tool["annotations"],
                json!({
                    "readOnlyHint": read, "destructiveHint": destructive, "idempotentHint": idempotent, "openWorldHint": external
                }),
                "{name}"
            );
        }
    }
}
