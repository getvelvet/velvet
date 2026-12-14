use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        Query, State,
        ws::{Message, WebSocketUpgrade},
    },
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use velvet_mcp::{McpConfig, McpServer};

fn device() -> Value {
    json!({"device_id":"tv","name":"Den","model":"Fire","online":true,"now_playing":null,"telemetry":{"audio_codec":"ac3"}})
}
fn progress() -> Value {
    json!({"media_id":"movie:1","title":"One","kind":"movie","season":null,"position_secs":10,"percent":1,"watched":false,"last_played":"2026-01-01T00:00:00Z"})
}
type Log = Arc<Mutex<Vec<Value>>>;
fn authenticated(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|h| h.to_str().ok()) == Some("Bearer example")
        && headers
            .get("x-velvet-setup-token")
            .and_then(|h| h.to_str().ok())
            == Some("setup")
        && headers
            .get("x-velvet-admin-token")
            .and_then(|h| h.to_str().ok())
            == Some("admin")
}
fn denied() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"code":"unauthorized","error":"Pair first","hint":"Pair the client"})),
    )
        .into_response()
}
/// Phone bearers trade for a single-use WebSocket ticket (not logged).
async fn ws_ticket(headers: HeaderMap) -> Response {
    if !authenticated(&headers) {
        return denied();
    }
    Json(json!({"ticket":"one-time","expires_in":30})).into_response()
}
async fn ws(
    State(log): State<Log>,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    // Like the Brain: a ticket, and never a bearer header on the upgrade.
    if query.get("ticket").map(String::as_str) != Some("one-time")
        || headers.contains_key("authorization")
    {
        return denied();
    }
    ws.on_upgrade(move |mut socket| async move {
        socket
            .send(Message::Text(
                json!({"type":"device_list","devices":[device()]})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        if let Some(Ok(Message::Text(text))) = socket.recv().await {
            log.lock()
                .unwrap()
                .push(serde_json::from_str(&text).unwrap());
        }
    })
}
async fn http(
    State(log): State<Log>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authenticated(&headers) {
        return denied();
    }
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    log.lock()
        .unwrap()
        .push(json!({"method":method.as_str(),"uri":uri.to_string(),"body":payload}));
    if headers
        .get("x-velvet-device")
        .is_some_and(|id| id == "children")
        || payload["device_id"] == "children"
        || payload["to"] == "children"
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"code":"CONTENT_BLOCKED","error":"Not available on this profile."})),
        )
            .into_response();
    }
    let res = match (method.as_str(), uri.path()) {
        ("GET", "/api/v1/diagnostics") => {
            json!({"profile_pins":[{"pin":"PRIVATE","salt":"PRIVATE","hash":"PRIVATE"}],"slots":[{"slot":"tmdb","status":"ok","role":"catalog","configured":true},{"slot":"realdebrid","status":"missing","role":"debrid","configured":false}],"needs_setup":true,"devices":[],"plugins":[{"id":"realdebrid","roles":["debrid"]}]})
        }
        ("POST", "/api/v1/setup/auth/trakt/start") => {
            json!({"session_id":"session","verification_url":"https://example.invalid","user_code":"code","expires_in_secs":200,"interval_secs":2,"access_token":"PRIVATE"})
        }
        ("POST", "/api/v1/setup/auth/trakt/poll") => {
            json!({"status":"pending","retry_after_secs":2})
        }
        ("POST", "/api/v1/setup/token") => {
            json!({"token":"PRIVATE","setup_url":"http://localhost/remote#setup?token=short","expires_in_secs":900})
        }
        ("POST", "/api/v1/pairing/link") => {
            let tok = "b".repeat(64);
            json!({
                "brain_name": "Velvet Brain",
                "pair_url": format!("http://192.168.1.50:7420/remote#pair={tok}"),
                "expires_in_secs": 300,
                "single_use": true,
                "mdns_pair_url": format!("http://velvet.local:7420/remote#pair={tok}"),
                "tailscale_pair_url": format!("http://100.64.0.1:7420/remote#pair={tok}"),
            })
        }
        ("GET", "/api/v1/devices") => json!([device()]),
        ("POST", "/api/v1/devices/tv/profile") => {
            json!(velvet_proto::DeviceProfile::fire_tv_aftdct31("tv"))
        }
        ("POST", "/api/v1/streams/resolve") => {
            let request: velvet_proto::StreamResolveRequest =
                serde_json::from_value(payload).unwrap();
            assert_eq!(request.ids.tmdb, Some(1));
            let candidates: Vec<_> = (0..12)
                .map(|i| {
                    let parsed = velvet_proto::ParsedRelease {
                        dv_profile: (i == 1).then_some(velvet_proto::DolbyVisionProfile::Profile8),
                        ..Default::default()
                    };
                    json!({"id":i.to_string(),"provider":format!("scraper\x1b\t{}", "é".repeat(220)),"raw_title":"One\r\n\x00 Two","direct_url":"PRIVATE","size_bytes":23,"seeders":2,"cached":i%2==0,"parsed":parsed,"score":100-i,"optical_badge":"optical_native"})
                })
                .collect();
            json!({"candidates":candidates,"auto_play":candidates[0],"elapsed_ms":20})
        }
        ("GET", "/api/v1/search") => json!([
            {"id":"movie:1","ids":{"tmdb":1,"imdb":"tt001"},"kind":"movie","title":"One\n\r Two", "year":2026, "overview":"PRIVATE", "description":"PRIVATE"},
            {"id":"series:2","ids":{},"kind":"series","title":"字".repeat(201)},
        ]),
        ("GET", "/api/v1/setup/local-libraries") => json!({"libraries":[{"id":"movies"}]}),
        ("POST", "/api/v1/setup/local-libraries/test") => json!({"ok":true,"path":payload["path"]}),
        ("POST", "/api/v1/setup/local-libraries/movies/rescan") => json!({"queued":true}),
        ("GET", "/api/v1/setup/adapters") => json!({"adapters":[{"id":"jellyfin"}]}),
        ("POST", "/api/v1/setup/adapters/jellyfin/sync") => json!({"matched":2}),
        ("GET", "/api/v1/setup/plugins") => json!({"plugins":[{"id":"catalog"}]}),
        ("POST", "/api/v1/setup/plugins/install") => json!({"reloaded":true}),
        ("DELETE", "/api/v1/setup/plugins/catalog") => json!({"removed":true}),
        ("GET", "/api/v1/system/update") => json!({"latest_version":"1.2.3"}),
        ("POST", "/api/v1/plans") => {
            let online = payload["to"] == "tv";
            let id = if payload["idempotency_key"] == "stale-key" {
                "5ca1e"
            } else {
                "ab12"
            };
            json!({"plan_id":id,"expires_at":"2026-12-01T00:02:00Z","intent":payload["intent"],"risk":"medium","effects":["Plays One on Den"],"preconditions":{"room_rev":3,"online":online},"preview":{"audience":{"kind":"everyone"}}})
        }
        ("POST", "/api/v1/plans/ab12/commit") => {
            json!({"plan_id":"ab12","command_id":"c1","state":"sent_unconfirmed"})
        }
        ("POST", "/api/v1/plans/5ca1e/commit") => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"code":"STALE","error":"plan is stale","hint":"Plan again","state":"stale","diff":["Den changed what it is showing"]})),
            )
                .into_response();
        }
        ("GET", "/api/v1/plans/ab12") => {
            json!({"plan_id":"ab12","intent":"play","state":"committed","expires_at":"2026-12-01T00:02:00Z","command_id":"c1","commit_state":"confirmed"})
        }
        ("POST", "/api/v1/progress/batch") if payload[0]["media_id"] == "fail-batch" => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"code":"unavailable","error":"DB unavailable","hint":"Retry later"})),
            )
                .into_response();
        }
        ("POST", "/api/v1/progress/batch") => {
            json!({"ok":true,"received":payload.as_array().unwrap().len(),"upserted":payload.as_array().unwrap().len()})
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(res).into_response()
}
async fn brain() -> (String, Log) {
    let log = Log::default();
    let app = Router::new()
        .route("/ws/remote", get(ws))
        .route("/api/v1/ws/ticket", post(ws_ticket))
        .fallback(http)
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, log)
}
fn server(url: &str) -> McpServer {
    McpServer::new(McpConfig {
        brain_url: url.into(),
        bearer_token: Some("example".into()),
        setup_token: Some("setup".into()),
        admin_token: Some("admin".into()),
        ..Default::default()
    })
    .unwrap()
}
async fn rpc(server: &McpServer, method: &str, params: Value) -> Value {
    let line = json!({"jsonrpc":"2.0","id":"request","method":method,"params":params}).to_string();
    let raw = server.handle_json_line(&line).await.unwrap();
    let res: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(res["id"], "request");
    res
}
async fn call(s: &McpServer, name: &str, args: Value) -> Value {
    rpc(
        s,
        "tools/call",
        json!({"name":format!("velvet_{name}"),"arguments":args}),
    )
    .await
}
#[tokio::test]
async fn parental_http_decisions_are_preserved_by_mcp_tools() {
    let (url, _log) = brain().await;
    let server = server(&url);
    for (tool, args) in [
        ("search", json!({"device_id":"children","query":"Story"})),
        (
            "test_resolve",
            json!({"device_id":"children","media_id":"movie:1","kind":"movie","title":"Story"}),
        ),
        (
            "play_on_tv",
            json!({"device_id":"children","media_id":"movie:1"}),
        ),
        (
            "plan",
            json!({"intent":"play","device_id":"children","media_id":"movie:1"}),
        ),
    ] {
        let reply = call(&server, tool, args).await;
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(reply.to_string().contains("CONTENT_BLOCKED"), "{reply}");
    }
}
fn cases() -> Vec<(&'static str, Value)> {
    vec![
        ("doctor", json!({"probe":true})),
        (
            "start_device_auth",
            json!({"provider":"trakt","client_id":"client"}),
        ),
        (
            "poll_device_auth",
            json!({"provider":"trakt","session_id":"session"}),
        ),
        ("get_setup_url", json!({})),
        ("get_pair_url", json!({})),
        ("list_devices", json!({})),
        (
            "set_device_audio_profile",
            json!({"device_id":"tv","audio_output":"hdmi_earc","max_bitrate_mbps":60}),
        ),
        (
            "test_resolve",
            json!({"media_id":"movie:1","kind":"movie","title":"One","tmdb_id":1}),
        ),
        ("search", json!({"query":"A&B + Ä","kind":"movie"})),
        (
            "play_on_tv",
            json!({"device_id":"tv","media_id":"movie:1","episode":2}),
        ),
        ("import_history", json!({"entries":vec![progress();501]})),
        (
            "plan",
            json!({"intent":"play","device_id":"tv","media_id":"movie:1","start_secs":4325.0,"idempotency_key":"k1"}),
        ),
        ("commit", json!({"plan_id":"ab12","idempotency_key":"k1"})),
        ("plan_status", json!({"plan_id":"ab12"})),
        ("list_local_libraries", json!({})),
        (
            "test_local_library",
            json!({"path":"/movies","id":"movies","removable":true,"sentinel":".ready"}),
        ),
        ("rescan_local_library", json!({"id":"movies"})),
        ("list_adapters", json!({})),
        ("sync_adapter", json!({"id":"jellyfin"})),
        ("list_plugins", json!({})),
        (
            "install_plugin",
            json!({"url":"https://example.test/catalog.component.wasm","sha256":"aF".repeat(32)}),
        ),
        ("remove_plugin", json!({"id":"catalog"})),
        ("update_status", json!({})),
    ]
}
#[tokio::test]
async fn all_tools_use_the_brain_wire_contract() {
    let (url, log) = brain().await;
    let s = server(&url);
    let list = rpc(&s, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: BTreeSet<_> = tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(tools.len(), 23);
    assert_eq!(
        names,
        cases().iter().map(|(n, _)| format!("velvet_{n}")).collect()
    );
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object");
        assert_eq!(t["inputSchema"]["additionalProperties"], false);
        assert!(t["inputSchema"]["required"].is_array());
        for hint in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(t["annotations"][hint].is_boolean());
        }
    }
    for (name, args) in cases() {
        let r = call(&s, name, args).await;
        assert_eq!(r["result"]["isError"], false, "{r}");
        assert!(!r.to_string().contains("PRIVATE"));
        let value = &r["result"]["structuredContent"];
        match name {
            "doctor" => assert!(
                value["next_steps"][0]
                    .as_str()
                    .unwrap()
                    .contains("velvet_start_device_auth")
            ),
            "start_device_auth" => assert_eq!(value["session_id"], "session"),
            "poll_device_auth" => assert_eq!(value["retry_after_secs"], 2),
            "get_setup_url" => assert!(value.get("token").is_none()),
            "get_pair_url" => {
                let tok = "b".repeat(64);
                assert!(value.get("pair_code").is_none());
                assert!(value.get("token").is_none());
                assert_eq!(value["expires_in_secs"], 300);
                assert_eq!(value["single_use"], true);
                assert_eq!(
                    value["pair_url"],
                    format!("http://192.168.1.50:7420/remote#pair={tok}")
                );
                assert_eq!(
                    value["mdns_pair_url"],
                    format!("http://velvet.local:7420/remote#pair={tok}")
                );
                assert_eq!(
                    value["tailscale_pair_url"],
                    format!("http://100.64.0.1:7420/remote#pair={tok}")
                );
            }
            "list_devices" => assert_eq!(value["items"][0]["telemetry"]["audio_codec"], "ac3"),
            "set_device_audio_profile" => assert_eq!(value["device_id"], "tv"),
            "test_resolve" => {
                assert_eq!(value["candidate_count"], 12);
                assert_eq!(value["cached_count"], 6);
                assert_eq!(value["candidates"].as_array().unwrap().len(), 10);
                assert_eq!(value["auto_play"]["score"], 100);
                assert_eq!(value["auto_play"]["title"], "One Two");
                assert_eq!(
                    value["candidates"][0]["provider"],
                    format!("scraper {}", "é".repeat(192))
                );
                assert_eq!(value["candidates"][1]["optical_badge"], "optical_native");
                assert!(value["candidates"][1].get("parsed").is_none());
            }
            "search" => assert_eq!(
                value["items"],
                json!([
                    {"media_id":"movie:1","kind":"movie","title":"One Two","year":2026,"tmdb_id":1,"imdb_id":"tt001"},
                    {"media_id":"series:2","kind":"series","title":"字".repeat(200)},
                ])
            ),
            "play_on_tv" => {
                assert_eq!(value["status"], "sent");
                assert_eq!(value["command_id"], "c1");
            }
            "plan" => {
                assert_eq!(value["plan_id"], "ab12");
                assert_eq!(value["preconditions"]["online"], true);
            }
            "commit" => assert_eq!(value["state"], "sent_unconfirmed"),
            "plan_status" => assert_eq!(value["commit_state"], "confirmed"),
            "import_history" => assert_eq!(
                value,
                &json!({"parsed":501,"imported":501,"skipped":0,"dry_run":false})
            ),
            "list_local_libraries" => assert_eq!(value["libraries"][0]["id"], "movies"),
            "test_local_library" => assert_eq!(value["path"], "/movies"),
            "rescan_local_library" => assert_eq!(value["queued"], true),
            "list_adapters" => assert_eq!(value["adapters"][0]["id"], "jellyfin"),
            "sync_adapter" => assert_eq!(value["matched"], 2),
            "list_plugins" => assert_eq!(value["plugins"][0]["id"], "catalog"),
            "install_plugin" => assert_eq!(value["reloaded"], true),
            "remove_plugin" => assert_eq!(value["removed"], true),
            "update_status" => assert_eq!(value["latest_version"], "1.2.3"),
            _ => unreachable!(),
        }
    }
    let events = log.lock().unwrap();
    for (uri, body) in [
        (
            "/api/v1/setup/local-libraries/test",
            json!({"path":"/movies","id":"movies","removable":true,"sentinel":".ready"}),
        ),
        (
            "/api/v1/setup/plugins/install",
            json!({"url":"https://example.test/catalog.component.wasm","sha256":"aF".repeat(32)}),
        ),
    ] {
        assert!(events.iter().any(|event| event["method"] == "POST"
            && event["uri"] == uri
            && event["body"] == body));
    }
    assert!(
        events
            .iter()
            .any(|e| e["uri"] == "/api/v1/diagnostics?probe=1")
    );
    assert!(
        events
            .iter()
            .any(|e| e["uri"] == "/api/v1/search?q=A%26B+%2B+%C3%84&kind=movie")
    );
    assert!(
        events
            .iter()
            .any(|e| e["body"] == json!({"client_id":"client"}))
    );
    assert!(
        events
            .iter()
            .any(|e| e["body"] == json!({"session_id":"session"}))
    );
    assert!(
        events.iter().any(
            |e| e["body"]["audio_output"] == "hdmi_earc" && e["body"]["max_bitrate_mbps"] == 60
        )
    );
    // Play goes through Plan → Commit over HTTP (never a raw WebSocket command).
    assert!(events.iter().any(|e| e["uri"] == "/api/v1/plans"
        && e["body"]["intent"] == "play"
        && e["body"]["to"] == "tv"
        && e["body"]["media"] == json!({"media_id":"movie:1","episode":2})));
    assert!(events.iter().any(|e| e["uri"] == "/api/v1/plans"
        && e["body"]["start_secs"] == 4325.0
        && e["body"]["idempotency_key"] == "k1"));
    assert!(
        events.iter().any(
            |e| e["uri"] == "/api/v1/plans/ab12/commit" && e["body"]["idempotency_key"] == "k1"
        )
    );
    let batches: Vec<_> = events
        .iter()
        .filter(|e| e["uri"] == "/api/v1/progress/batch")
        .map(|e| e["body"].as_array().unwrap().len())
        .collect();
    assert_eq!(batches, [500, 1]);
}
#[tokio::test]
async fn errors_and_invalid_inputs_for_every_tool() {
    let (url, log) = brain().await;
    let s = McpServer::new(McpConfig {
        brain_url: url,
        ..Default::default()
    })
    .unwrap();
    for (name, mut args) in cases() {
        let r = call(&s, name, args.clone()).await;
        assert_eq!(r["result"]["isError"], true, "{name}: {r}");
        let err = &r["result"]["structuredContent"];
        assert_eq!(err["code"], "unauthorized", "{name}");
        assert_eq!(err["error"], "Pair first");
        assert_eq!(err["hint"], "Pair the client");
        args["api_key"] = json!("PRIVATE");
        let r = call(&s, name, args).await;
        assert_eq!(r["error"]["code"], -32602);
        assert!(!r.to_string().contains("PRIVATE"));
    }
    for (name, args) in [
        ("search", json!({})),
        ("start_device_auth", json!({"provider":"other"})),
        ("doctor", json!({"probe":"yes"})),
        ("import_history", json!({"entries":[],"path":"file"})),
        (
            "play_on_tv",
            json!({"media_id":"a","device_id":"b","episode":70000}),
        ),
    ] {
        assert_eq!(call(&s, name, args).await["error"]["code"], -32602);
    }
    assert!(log.lock().unwrap().is_empty());
}
#[tokio::test]
async fn history_files_and_dry_runs() {
    struct TempFile(String);
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    let (url, log) = brain().await;
    let s = server(&url);
    // `velvet_import_history` restricts file reads to paths under the working directory;
    // keep the temporary file guarded by Drop so a panic never leaves 51 MiB in the workspace.
    let guard = TempFile(format!("mcp-history-{}.json", std::process::id()));
    let path = &guard.0;
    let file = std::fs::File::create_new(path).unwrap();
    serde_json::to_writer(&file, &json!({"items":[progress()]})).unwrap();
    let r = call(&s, "import_history", json!({"path":path,"dry_run":true})).await;
    assert_eq!(
        r["result"]["structuredContent"],
        json!({"parsed":1,"skipped":0,"imported":0,"dry_run":true})
    );
    file.set_len(51 * 1024 * 1024).unwrap();
    let r = call(&s, "import_history", json!({"path":path})).await;
    drop(file);
    drop(guard);
    assert_eq!(
        r["result"]["structuredContent"]["code"],
        "history_too_large"
    );
    let r = call(&s, "import_history", json!({"path":"../Cargo.toml"})).await;
    assert_eq!(
        r["result"]["structuredContent"]["code"],
        "invalid_history_path"
    );
    let mut invalid = progress();
    invalid["last_played"] = json!("yesterday");
    let r = call(
        &s,
        "import_history",
        json!({"entries":[progress(),invalid]}),
    )
    .await;
    assert_eq!(r["result"]["structuredContent"]["code"], "invalid_history");
    assert_eq!(r["result"]["structuredContent"]["confirmed_imported"], 0);
    assert_eq!(r["result"]["structuredContent"]["batch_start"], 0);
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tools_reject_unsafe_arguments_before_contacting_the_brain() {
    let (url, log) = brain().await;
    let s = server(&url);
    let r = call(
        &s,
        "start_device_auth",
        json!({"provider":"trakt","client_secret":"PRIVATE"}),
    )
    .await;
    assert_eq!(r["error"]["code"], -32602);
    assert!(!r.to_string().contains("PRIVATE"));
    for args in [json!({}), json!({"entries":[],"path":"history.json"})] {
        let r = call(&s, "import_history", args).await;
        assert_eq!(r["error"]["code"], -32602);
        assert_eq!(
            r["error"]["message"],
            "Invalid params: supply exactly one of entries or path"
        );
    }
    for tool in ["rescan_local_library", "sync_adapter", "remove_plugin"] {
        for id in [".", "..", "one/two", "one\\two", "one%2ftwo", "one\ntwo"] {
            let r = call(&s, tool, json!({"id":id})).await;
            assert_eq!(
                r["result"]["structuredContent"]["code"], "invalid_id",
                "{r}"
            );
        }
    }
    for url in [
        "http://example.test/plugin.zip",
        "https://user:PRIVATE@example.test/plugin.zip",
        "https://example.test/plugin.zip?key=PRIVATE",
        "https://",
    ] {
        let r = call(&s, "install_plugin", json!({"url":url})).await;
        assert_eq!(
            r["result"]["structuredContent"]["code"], "invalid_plugin_url",
            "{r}"
        );
        assert!(!r.to_string().contains("PRIVATE"));
    }
    for hash in ["a".repeat(63), "x".repeat(64)] {
        let r = call(
            &s,
            "install_plugin",
            json!({"url":"https://example.test/plugin.zip","sha256":hash}),
        )
        .await;
        assert_eq!(
            r["result"]["structuredContent"]["code"], "invalid_sha256",
            "{r}"
        );
    }
    assert!(log.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_reloads_a_changed_private_admin_token_once_after_401() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("admin.token");
    let rotate = |ch: &str, mode| {
        let next = dir.path().join("next");
        fs::write(&next, ch.repeat(64)).unwrap();
        fs::set_permissions(&next, Permissions::from_mode(mode)).unwrap();
        fs::rename(next, &path).unwrap();
    };
    rotate("a", 0o600);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = Router::new().route(
        "/api/v1/setup/local-libraries/test",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let log = log.clone();
            async move {
                let token = headers
                    .get("x-velvet-admin-token")
                    .unwrap()
                    .to_str()
                    .unwrap();
                log.lock().unwrap().push(token.chars().next().unwrap());
                assert_eq!(body, json!({"path":"test"}));
                if token == "b".repeat(64) {
                    Json(json!({"ok":true})).into_response()
                } else {
                    denied()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let brain_url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let s = McpServer::new(McpConfig {
        brain_url: brain_url.clone(),
        admin_token_path: Some(path.clone()),
        ..Default::default()
    })
    .unwrap();
    let args = json!({"path":"test"});
    rotate("b", 0o600);
    assert_eq!(
        call(&s, "test_local_library", args.clone()).await["result"]["isError"],
        false
    );
    assert_eq!(
        call(&s, "test_local_library", args.clone()).await["result"]["isError"],
        false
    );
    rotate("c", 0o600);
    // The still-accepted token remains cached until an actual HTTP 401.
    assert_eq!(
        call(&s, "test_local_library", args.clone()).await["result"]["isError"],
        false
    );
    assert_eq!(*seen.lock().unwrap(), ['a', 'b', 'b', 'b']);

    let s = McpServer::new(McpConfig {
        brain_url,
        admin_token_path: Some(path.clone()),
        ..Default::default()
    })
    .unwrap();
    rotate("d", 0o600);
    assert_eq!(
        call(&s, "test_local_library", args.clone()).await["result"]["structuredContent"]["code"],
        "unauthorized"
    );
    rotate("e", 0o644);
    assert_eq!(
        call(&s, "test_local_library", args).await["result"]["structuredContent"]["code"],
        "unauthorized"
    );
    assert_eq!(*seen.lock().unwrap(), ['a', 'b', 'b', 'b', 'c', 'd', 'd']);
    task.abort();
}
#[tokio::test]
async fn standalone_mcp_reads_credentials_from_env_and_rejects_secret_flags() {
    let (url, _) = brain().await;
    let binary = env!("CARGO_BIN_EXE_velvet-mcp");
    for flag in ["--token", "--setup-token"] {
        let output = tokio::process::Command::new(binary)
            .args([flag, "sentinel"])
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("sentinel"));
    }
    let mut process = tokio::process::Command::new(binary)
        .env("VELVET_BRAIN_URL", url)
        .env_remove("VELVET_BEARER_TOKEN")
        .env("VELVET_TOKEN", "example")
        .env("VELVET_SETUP_TOKEN", "setup")
        .env("VELVET_ADMIN_TOKEN", "admin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = process.stdin.take().unwrap();
    stdin.write_all(br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"velvet_doctor","arguments":{}}}"#)
        .await.unwrap();
    stdin.write_all(b"\n").await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(5), process.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["result"]["isError"], false, "{result}");
}

#[tokio::test]
async fn stdio_flushes_frames_and_recovers_through_eof() {
    let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_velvet-mcp"))
        .env("VELVET_BRAIN_URL", "invalid")
        .args(["--brain", "http://127.0.0.1:7420"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    async fn receive(
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    ) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
    input.write_all(b"oops\n").await.unwrap();
    assert_eq!(receive(&mut lines).await["error"]["code"], -32700);
    let init = json!({"id":1,"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}});
    input
        .write_all(format!("{init}\n").as_bytes())
        .await
        .unwrap();
    let r = receive(&mut lines).await;
    assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(r["result"]["serverInfo"]["name"], "velvet-mcp");
    for method in ["notifications/initialized", "notifications/cancelled"] {
        let n = json!({"jsonrpc":"2.0","method":method});
        input.write_all(format!("{n}\n").as_bytes()).await.unwrap();
    }
    input
        .write_all(b"{\"id\":2,\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n")
        .await
        .unwrap();
    assert_eq!(
        receive(&mut lines).await,
        json!({"jsonrpc":"2.0","id":2,"result":{}})
    );
    input
        .write_all(&vec![b' '; 8 * 1024 * 1024 + 10])
        .await
        .unwrap();
    input
        .write_all(b"\n{\"id\":3,\"jsonrpc\":\"2.0\",\"method\":\"bogus\"}\n")
        .await
        .unwrap();
    assert_eq!(receive(&mut lines).await["error"]["code"], -32600);
    assert_eq!(receive(&mut lines).await["error"]["code"], -32601);
    drop(input);
    assert!(process.wait().await.unwrap().success());
    assert!(lines.next_line().await.unwrap().is_none());
}
#[tokio::test]
async fn versions_notifications_and_bad_envelopes() {
    let s = server("http://127.0.0.1:7420");
    for (version, expected) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2025-03-26", "2025-03-26"),
        ("2024-11-05", "2024-11-05"),
        ("2030-01-01", "2025-11-25"),
    ] {
        let r=rpc(&s,"initialize",json!({"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"agent","version":"1"}})).await;
        assert_eq!(r["result"]["protocolVersion"], expected);
    }
    for msg in ["42", "[]", "{}", "{\"method\":\"ping\"}"] {
        let r: Value = serde_json::from_str(&s.handle_json_line(msg).await.unwrap()).unwrap();
        assert_eq!(r["error"]["code"], -32600);
    }
    assert!(
        s.handle_json_line(
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"velvet_get_setup_url"}}"#
        )
        .await
        .is_none()
    );
}

#[tokio::test]
async fn offline_tv_and_partial_import_report_confirmed_state() {
    let (url, log) = brain().await;
    let s = server(&url);
    let r = call(
        &s,
        "play_on_tv",
        json!({"device_id":"absent","media_id":"movie:1"}),
    )
    .await;
    assert_eq!(r["result"]["structuredContent"]["code"], "device_offline");
    // A stale commit says what moved; a malformed plan id never reaches a URL.
    let r = call(
        &s,
        "plan",
        json!({"intent":"stop","device_id":"tv","idempotency_key":"stale-key"}),
    )
    .await;
    assert_eq!(r["result"]["structuredContent"]["plan_id"], "5ca1e");
    let r = call(&s, "commit", json!({"plan_id":"5ca1e"})).await;
    let stale = &r["result"]["structuredContent"];
    assert_eq!(r["result"]["isError"], true);
    assert_eq!(stale["code"], "STALE");
    assert_eq!(stale["diff"][0], "Den changed what it is showing");
    let r = call(&s, "plan_status", json!({"plan_id":"../../setup/token"})).await;
    assert_eq!(r["result"]["structuredContent"]["code"], "invalid_plan_id");
    let mut entries = vec![progress(); 501];
    entries[500]["media_id"] = json!("fail-batch");
    let r = call(&s, "import_history", json!({"entries":entries})).await;
    let error = &r["result"]["structuredContent"];
    assert_eq!(error["code"], "unavailable");
    assert_eq!(error["confirmed_imported"], 500);
    assert_eq!(error["batch_start"], 500);
    // The offline plan, the stale plan and commit, and the two import batches.
    assert_eq!(log.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn import_keeps_confirmed_count_on_incomplete_receipt() {
    let app = Router::new().route(
        "/api/v1/progress/batch",
        post(|Json(items): Json<Vec<Value>>| async move {
            if items.len() == 500 {
                Json(json!({"ok":true, "received":500, "upserted":497}))
            } else {
                Json(json!({"ok":true, "received":1}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s = server(&format!("http://{}", listener.local_addr().unwrap()));
    let handle = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    let entries = vec![progress(); 501];
    let r = call(&s, "import_history", json!({"entries":entries})).await;
    handle.abort();
    let error = &r["result"]["structuredContent"];
    assert_eq!(error["code"], "invalid_import_receipt");
    assert_eq!(error["confirmed_imported"], 497, "{error}");
    assert_eq!(error["batch_start"], 500);
}

#[tokio::test]
async fn get_pair_url_reloads_rotated_admin_token_after_401_and_surfaces_auth_not_required() {
    let dir = tempfile::tempdir().unwrap();
    let token_path = dir.path().join("admin.token");
    let old_token = "1".repeat(64);
    let new_token = "2".repeat(64);
    std::fs::write(&token_path, &old_token).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let expected = new_token.clone();
    let tok = "c".repeat(64);
    let link_body = json!({
        "brain_name": "Restarted Brain",
        "pair_url": format!("http://192.168.1.50:7420/remote#pair={tok}"),
        "expires_in_secs": 300,
        "single_use": true,
    });
    let app = Router::new().route(
        "/api/v1/pairing/link",
        post(move |headers: HeaderMap| {
            let expected = expected.clone();
            let link_body = link_body.clone();
            async move {
                let got = headers
                    .get("x-velvet-admin-token")
                    .and_then(|v| v.to_str().ok());
                if got == Some(expected.as_str()) {
                    (StatusCode::OK, Json(link_body))
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "code": "UNAUTHORIZED",
                            "error": "an admin token or bearer token is required",
                            "hint": "Reload admin.token",
                        })),
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    let s = McpServer::new(McpConfig {
        brain_url: url,
        admin_token: Some(old_token),
        admin_token_path: Some(token_path.clone()),
        ..Default::default()
    })
    .unwrap();
    // Simulate a Brain restart rotating admin.token on disk before calling velvet_get_pair_url.
    std::fs::write(&token_path, &new_token).unwrap();
    let r = call(&s, "get_pair_url", json!({})).await;
    handle.abort();
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert_eq!(
        r["result"]["structuredContent"]["pair_url"],
        format!("http://192.168.1.50:7420/remote#pair={tok}")
    );

    // Open-LAN Brain returns 409 AUTH_NOT_REQUIRED, surfaced cleanly as a structured tool error.
    let open_app = Router::new().route(
        "/api/v1/pairing/link",
        post(|| async {
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "code": "AUTH_NOT_REQUIRED",
                    "error": "pairing links are only needed when require_auth is enabled",
                    "hint": "Open /remote directly.",
                })),
            )
        }),
    );
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s2 = server(&format!("http://{}", listener2.local_addr().unwrap()));
    let handle2 = tokio::spawn(async { axum::serve(listener2, open_app).await.unwrap() });
    let r2 = call(&s2, "get_pair_url", json!({})).await;
    handle2.abort();
    assert_eq!(r2["result"]["isError"], true);
    assert_eq!(
        r2["result"]["structuredContent"]["code"],
        "AUTH_NOT_REQUIRED"
    );
}
