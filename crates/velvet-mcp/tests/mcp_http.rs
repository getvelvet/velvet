use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};
use velvet_mcp::{
    HttpServerOptions, MAX_HTTP_BODY_BYTES, MCP_ENDPOINT_PATH, McpConfig, McpHttpToken, McpServer,
    serve_http_with_options, serve_http_with_shutdown,
};

const MCP_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const BRAIN_BEARER: &str = "brain-outbound-bearer-token-value-1234567890";
const BRAIN_ADMIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[derive(Clone, Default)]
struct BrainLog {
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn mock_brain_handler(
    State(log): State<BrainLog>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    log.calls.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let admin = headers
        .get("x-velvet-admin-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Inbound MCP token must NEVER be forwarded to Brain.
    assert!(
        !auth.contains(MCP_TOKEN),
        "inbound MCP token leaked to Brain Authorization header"
    );
    assert_eq!(auth, format!("Bearer {BRAIN_BEARER}"));
    assert_eq!(admin, BRAIN_ADMIN);

    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    log.requests.lock().unwrap().push(json!({
        "method": method.as_str(),
        "uri": uri.to_string(),
        "body": payload,
    }));

    let res = match (method.as_str(), uri.path()) {
        ("GET", "/api/v1/diagnostics") => json!({
            "profile_pins": [{"pin": "9999", "hash": "secret", "salt": "secret"}],
            "slots": [{"slot": "tmdb", "status": "ok", "role": "catalog", "configured": true}],
            "needs_setup": false,
            "devices": [{"device_id": "tv-1"}],
            "plugins": [{"id": "tmdb", "roles": ["catalog"]}],
        }),
        ("GET", "/api/v1/devices") => json!([
            {"device_id": "tv-1", "name": "Living Room", "model": "Fire", "online": true}
        ]),
        ("GET", "/api/v1/search") => json!([
            {"id": "movie:42", "ids": {"tmdb": 42, "imdb": "tt0042"}, "kind": "movie", "title": "The Matrix", "year": 1999}
        ]),
        ("POST", "/api/v1/setup/token") => json!({
            "token": "PRIVATE",
            "setup_url": "http://192.168.1.50:7420/remote#setup?token=short",
            "expires_in_secs": 900
        }),
        ("POST", "/api/v1/plans") => json!({
            "plan_id": "ab12",
            "expires_at": "2026-12-01T00:02:00Z",
            "intent": payload["intent"],
            "risk": "medium",
            "effects": ["Plays The Matrix on Living Room"],
            "preconditions": {"room_rev": 1, "online": true},
            "preview": {"audience": {"kind": "everyone"}}
        }),
        ("POST", "/api/v1/plans/ab12/commit") => json!({
            "plan_id": "ab12",
            "command_id": "cmd-1",
            "state": "confirmed"
        }),
        ("POST", "/api/v1/progress/batch") => json!({
            "ok": true,
            "received": payload.as_array().unwrap().len(),
            "upserted": payload.as_array().unwrap().len()
        }),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(res).into_response()
}

async fn spawn_mock_brain() -> (String, BrainLog, tokio::task::JoinHandle<()>) {
    let log = BrainLog::default();
    let app = Router::new()
        .fallback(mock_brain_handler)
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, log, handle)
}

async fn spawn_mcp_http(
    brain_url: &str,
) -> (
    String,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let config = McpConfig {
        brain_url: brain_url.to_owned(),
        bearer_token: Some(BRAIN_BEARER.to_owned()),
        admin_token: Some(BRAIN_ADMIN.to_owned()),
        ..Default::default()
    };
    let token = McpHttpToken::parse(MCP_TOKEN).unwrap();
    let server = McpServer::new_http(config).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}{MCP_ENDPOINT_PATH}",
        listener.local_addr().unwrap()
    );
    let (tx, rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        serve_http_with_shutdown(listener, Arc::new(server), token, async move {
            let _ = rx.await;
        })
        .await
    });
    (url, tx, handle)
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[tokio::test]
async fn auth_refusal_runs_before_body_parsing_and_brain_calls() {
    let (brain_url, log, brain_task) = spawn_mock_brain().await;
    let (mcp_url, shutdown, mcp_task) = spawn_mcp_http(&brain_url).await;
    let client = http_client();

    let call_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "velvet_doctor", "arguments": {}}
    })
    .to_string();

    // Missing Authorization header
    let res = client
        .post(&mcp_url)
        .header("content-type", "application/json")
        .body(call_body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        res.headers().get("www-authenticate").unwrap(),
        r#"Bearer realm="velvet-mcp""#
    );
    assert_eq!(res.headers().get("cache-control").unwrap(), "no-store");
    assert!(res.headers().get("access-control-allow-origin").is_none());

    // Wrong tokens (same length, shorter, longer, malformed schemes, empty)
    let same_len_wrong = format!("{}0", &MCP_TOKEN[..MCP_TOKEN.len() - 1]);
    for header_val in [
        format!("Bearer {same_len_wrong}"),
        "Bearer short".to_owned(),
        format!("Bearer {MCP_TOKEN}extra"),
        format!("Basic {MCP_TOKEN}"),
        "Bearer".to_owned(),
        "Bearer   ".to_owned(),
        format!("Bearer {MCP_TOKEN} extra"),
        MCP_TOKEN.to_owned(),
    ] {
        let res = client
            .post(&mcp_url)
            .header("authorization", header_val)
            .header("content-type", "application/json")
            .body(call_body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    // Duplicate Authorization headers must fail even if one matches
    let res = client
        .post(&mcp_url)
        .header("authorization", format!("Bearer {MCP_TOKEN}"))
        .header("authorization", format!("Bearer {MCP_TOKEN}"))
        .header("content-type", "application/json")
        .body(call_body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Unauthenticated request with invalid JSON + wrong Content-Type still returns 401 (not 400/415)
    let res = client
        .post(&mcp_url)
        .header("content-type", "text/plain")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Unauthenticated GET and DELETE return 401 (not 405)
    assert_eq!(
        client.get(&mcp_url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client.delete(&mcp_url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // OAuth well-known discovery probe returns plain 404 (no auth loop)
    let well_known = mcp_url.replace(MCP_ENDPOINT_PATH, "/.well-known/oauth-protected-resource");
    let res = client.get(&well_known).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(res.headers().get("www-authenticate").is_none());

    // Zero Brain calls should have executed across all refused requests
    assert_eq!(log.calls.load(Ordering::SeqCst), 0);

    let _ = shutdown.send(());
    mcp_task.await.unwrap().unwrap();
    brain_task.abort();
}

#[tokio::test]
async fn origin_and_dns_rebinding_hardening_preserves_reverse_proxy_host() {
    let (brain_url, log, brain_task) = spawn_mock_brain().await;
    let (mcp_url, shutdown, mcp_task) = spawn_mcp_http(&brain_url).await;
    let client = http_client();

    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

    // Non-loopback / malformed / null / duplicate Origins rejected with 403 even with valid token
    for bad_origin in [
        "https://evil.example",
        "http://evil.example:7421",
        "http://localhost.evil.com",
        "http://127.0.0.1.nip.io",
        "null",
        "http://127.0.0.1:7421/",
        "file://localhost",
    ] {
        let res = client
            .post(&mcp_url)
            .header("origin", bad_origin)
            .header("authorization", format!("Bearer {MCP_TOKEN}"))
            .header("content-type", "application/json")
            .body(ping)
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "origin {bad_origin} must be rejected"
        );
        assert!(res.headers().get("access-control-allow-origin").is_none());
    }

    // Duplicate Origin header rejected
    let res = client
        .post(&mcp_url)
        .header("origin", "http://127.0.0.1:3000")
        .header("origin", "http://127.0.0.1:3000")
        .header("authorization", format!("Bearer {MCP_TOKEN}"))
        .header("content-type", "application/json")
        .body(ping)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Valid loopback Origin accepted
    let res = client
        .post(&mcp_url)
        .header("origin", "http://localhost:3000")
        .header("authorization", format!("bearer {MCP_TOKEN}"))
        .header("content-type", "application/json")
        .body(ping)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers().get("access-control-allow-origin").is_none());

    // Reverse proxy forwarding external Host header without Origin works
    let res = client
        .post(&mcp_url)
        .header("host", "mcp.my-velvet.example")
        .header("authorization", format!("Bearer {MCP_TOKEN}"))
        .header("content-type", "application/json")
        .body(ping)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    assert_eq!(log.calls.load(Ordering::SeqCst), 0);
    let _ = shutdown.send(());
    mcp_task.await.unwrap().unwrap();
    brain_task.abort();
}

#[tokio::test]
async fn streamable_http_protocol_headers_status_codes_and_limits() {
    let (brain_url, _log, brain_task) = spawn_mock_brain().await;
    let (mcp_url, shutdown, mcp_task) = spawn_mcp_http(&brain_url).await;
    let client = http_client();
    let auth = format!("Bearer {MCP_TOKEN}");

    // Authenticated GET, DELETE, OPTIONS -> 405 with Allow: POST
    for method in [Method::GET, Method::DELETE, Method::OPTIONS, Method::PUT] {
        let res = client
            .request(method.clone(), &mcp_url)
            .header("authorization", &auth)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
        assert_eq!(res.headers().get("allow").unwrap(), "POST");
        assert_eq!(res.headers().get("cache-control").unwrap(), "no-store");
    }

    // Wrong Content-Type -> 415
    for bad_ct in ["text/plain", "application/json; charset=iso-8859-1"] {
        let res = client
            .post(&mcp_url)
            .header("authorization", &auth)
            .header("content-type", bad_ct)
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE, "{bad_ct}");
    }

    // Unacceptable Accept -> 406
    for bad_accept in [
        "text/event-stream",
        "text/html",
        "application/json;q=0, */*;q=1",
    ] {
        let res = client
            .post(&mcp_url)
            .header("authorization", &auth)
            .header("content-type", "application/json")
            .header("accept", bad_accept)
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_ACCEPTABLE, "{bad_accept}");
    }

    // Standard MCP Streamable HTTP Accept + charset=utf-8 + ignored Mcp-Session-Id -> 200
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json; charset=utf-8")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", "stale-client-session")
        .header("mcp-protocol-version", "2025-11-25")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get("content-type").unwrap(),
        "application/json"
    );
    assert_eq!(
        res.json::<Value>().await.unwrap(),
        json!({"jsonrpc":"2.0","id":1,"result":{}})
    );

    // Unsupported MCP-Protocol-Version header -> 400 on POST, GET, and DELETE
    for method in [Method::POST, Method::GET, Method::DELETE] {
        let mut req = client
            .request(method.clone(), &mcp_url)
            .header("authorization", &auth)
            .header("mcp-protocol-version", "1999-01-01");
        if method == Method::POST {
            req = req
                .header("content-type", "application/json")
                .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
        }
        let res = req.send().await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{method}");
    }

    // Notification -> 202 Accepted with empty body
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    assert!(res.bytes().await.unwrap().is_empty());

    // Client JSON-RPC responses: strict validation per protocol revision
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-11-25")
        .body(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    assert!(res.bytes().await.unwrap().is_empty());

    // 2025-11-25 allows error responses without an id, while 2025-06-18 rejects them
    let idless_err = r#"{"jsonrpc":"2.0","error":{"code":-32000,"message":"client error"}}"#;
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-11-25")
        .body(idless_err)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-06-18")
        .body(idless_err)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Malformed client responses -> 400 (id: null, non-object result, bad error shape)
    for bad_resp in [
        r#"{"jsonrpc":"2.0","id":null,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"x"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":"not-an-object"}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":"not-int","message":"x"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000}}"#,
    ] {
        let res = client
            .post(&mcp_url)
            .header("authorization", &auth)
            .header("content-type", "application/json")
            .header("mcp-protocol-version", "2025-11-25")
            .body(bad_resp)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{bad_resp}");
    }

    // Batch allowed under absent (2025-03-26 default) and explicit 2025-03-26, rejected under 2025-06-18 / 2025-11-25
    let batch =
        r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","id":2,"method":"ping"}]"#;
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .body(batch)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.json::<Value>().await.unwrap().as_array().unwrap().len(),
        2
    );

    // 2025-03-26 notification-only batch and response-only batch -> 202 Accepted
    for batch_202 in [
        r#"[{"jsonrpc":"2.0","method":"notifications/initialized"}]"#,
        r#"[{"jsonrpc":"2.0","id":1,"result":{}},{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"err"}}]"#,
    ] {
        let res = client
            .post(&mcp_url)
            .header("authorization", &auth)
            .header("content-type", "application/json")
            .header("mcp-protocol-version", "2025-03-26")
            .body(batch_202)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::ACCEPTED, "{batch_202}");
        assert!(res.bytes().await.unwrap().is_empty());
    }

    // 2025-03-26 mixed request+response batch -> 400 Bad Request
    let mixed_batch =
        r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","id":2,"result":{}}]"#;
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-03-26")
        .body(mixed_batch)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // 2025-03-26 oversized batch (> 25 items) -> 400 Bad Request
    let huge_batch: Vec<Value> = (1..=26)
        .map(|id| json!({"jsonrpc":"2.0","id":id,"method":"ping"}))
        .collect();
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-03-26")
        .json(&huge_batch)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-11-25")
        .body(batch)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(res.json::<Value>().await.unwrap()["error"]["code"], -32600);

    // Parse error & invalid envelope -> 400 with JSON-RPC error
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .body("{not valid json")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(res.json::<Value>().await.unwrap()["error"]["code"], -32700);

    // Method not found & Invalid params -> 200 with JSON-RPC error
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":9,"method":"no_such_method"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.json::<Value>().await.unwrap()["error"]["code"], -32601);

    // Oversized body (> 8 MiB) -> 413 Payload Too Large
    let oversized = vec![b' '; MAX_HTTP_BODY_BYTES + 16];
    let res = client
        .post(&mcp_url)
        .header("authorization", &auth)
        .header("content-type", "application/json")
        .body(oversized)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let _ = shutdown.send(());
    mcp_task.await.unwrap().unwrap();
    brain_task.abort();
}

#[tokio::test]
async fn initialize_tools_list_parity_and_full_tools_call_round_trip() {
    let (brain_url, log, brain_task) = spawn_mock_brain().await;
    let (mcp_url, shutdown, mcp_task) = spawn_mcp_http(&brain_url).await;
    let client = http_client();
    let auth = format!("Bearer {MCP_TOKEN}");

    let post_rpc = |body: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let auth = auth.clone();
        async move {
            let res = client
                .post(&mcp_url)
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-11-25")
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            assert_eq!(res.headers().get("cache-control").unwrap(), "no-store");
            res.json::<Value>().await.unwrap()
        }
    };

    // Compare initialize & tools/list directly against stdio McpServer
    let stdio_server = McpServer::new(McpConfig {
        brain_url: brain_url.clone(),
        bearer_token: Some(BRAIN_BEARER.to_owned()),
        admin_token: Some(BRAIN_ADMIN.to_owned()),
        ..Default::default()
    })
    .unwrap();

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "executor", "version": "1.0"}
        }
    });
    let http_init = post_rpc(init_req.clone()).await;
    let stdio_init: Value = serde_json::from_str(
        &stdio_server
            .handle_json_line(&init_req.to_string())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(http_init, stdio_init);

    // 2024-11-05 predates Streamable HTTP so HTTP negotiates latest (2025-11-25)
    let legacy_init = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "legacy", "version": "1.0"}
        }
    });
    assert_eq!(
        post_rpc(legacy_init).await["result"]["protocolVersion"],
        "2025-11-25"
    );

    // tools/list exact parity with stdio, including annotations
    let list_req = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"});
    let http_list = post_rpc(list_req.clone()).await;
    let stdio_list: Value = serde_json::from_str(
        &stdio_server
            .handle_json_line(&list_req.to_string())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(http_list, stdio_list);

    let tools = http_list["result"]["tools"].as_array().unwrap();
    let find_tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
    for ro in [
        "velvet_search",
        "velvet_doctor",
        "velvet_list_devices",
        "velvet_plan_status",
        "velvet_test_resolve",
        "velvet_list_local_libraries",
        "velvet_test_local_library",
        "velvet_list_adapters",
        "velvet_list_plugins",
        "velvet_update_status",
    ] {
        assert_eq!(
            find_tool(ro)["annotations"]["readOnlyHint"],
            true,
            "{ro} must have readOnlyHint: true"
        );
    }
    for mutating in [
        "velvet_play_on_tv",
        "velvet_commit",
        "velvet_plan",
        "velvet_import_history",
        "velvet_set_device_audio_profile",
        "velvet_get_setup_url",
        "velvet_get_pair_url",
    ] {
        assert_eq!(
            find_tool(mutating)["annotations"]["readOnlyHint"],
            false,
            "{mutating} must have readOnlyHint: false"
        );
    }

    // Full tools/call round trips over HTTP against mock Brain
    let doctor = post_rpc(json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "velvet_doctor", "arguments": {}}
    }))
    .await;
    assert_eq!(doctor["result"]["isError"], false);
    assert!(!doctor.to_string().contains("9999"));

    let search = post_rpc(json!({
        "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": {"name": "velvet_search", "arguments": {"query": "Matrix"}}
    }))
    .await;
    assert_eq!(search["result"]["isError"], false);
    assert_eq!(
        search["result"]["structuredContent"]["items"][0]["media_id"],
        "movie:42"
    );

    let setup = post_rpc(json!({
        "jsonrpc": "2.0", "id": 6, "method": "tools/call",
        "params": {"name": "velvet_get_setup_url", "arguments": {}}
    }))
    .await;
    assert_eq!(setup["result"]["isError"], false);
    assert!(
        setup["result"]["structuredContent"]["setup_url"]
            .as_str()
            .unwrap()
            .contains("#setup?token=")
    );

    let play = post_rpc(json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "velvet_play_on_tv", "arguments": {"device_id": "tv-1", "media_id": "movie:42"}}
    }))
    .await;
    assert_eq!(play["result"]["isError"], false);
    assert_eq!(play["result"]["structuredContent"]["status"], "confirmed");

    // velvet_import_history: inline entries allowed, host path disabled over HTTP
    let import_path = post_rpc(json!({
        "jsonrpc": "2.0", "id": 8, "method": "tools/call",
        "params": {"name": "velvet_import_history", "arguments": {"path": "watched.json"}}
    }))
    .await;
    assert_eq!(import_path["error"]["code"], -32602);
    assert!(
        import_path["error"]["message"]
            .as_str()
            .unwrap()
            .contains("disabled over HTTP")
    );

    let import_inline = post_rpc(json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {
            "name": "velvet_import_history",
            "arguments": {
                "entries": [{
                    "media_id": "movie:42",
                    "title": "The Matrix",
                    "kind": "movie",
                    "position_secs": 120,
                    "percent": 10,
                    "watched": false,
                    "last_played": "2026-12-01T00:00:00Z"
                }]
            }
        }
    }))
    .await;
    assert_eq!(import_inline["result"]["isError"], false);
    assert_eq!(import_inline["result"]["structuredContent"]["imported"], 1);

    assert!(log.calls.load(Ordering::SeqCst) >= 6);

    // Graceful shutdown cleanly exits the server task
    let _ = shutdown.send(());
    tokio::time::timeout(Duration::from_secs(5), mcp_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    brain_task.abort();
}

#[tokio::test]
async fn standalone_binary_refuses_missing_token_bad_bind_and_credential_reuse() {
    let binary = env!("CARGO_BIN_EXE_velvet-mcp");

    // Missing VELVET_MCP_TOKEN refuses startup with clear message
    let out = tokio::process::Command::new(binary)
        .args(["--http", "127.0.0.1:0"])
        .env_remove("VELVET_MCP_TOKEN")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("VELVET_MCP_TOKEN"), "{stderr}");
    assert!(out.stdout.is_empty());

    // Non-loopback without --allow-non-loopback refuses startup
    let out = tokio::process::Command::new(binary)
        .args(["--http", "0.0.0.0:0"])
        .env("VELVET_MCP_TOKEN", MCP_TOKEN)
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--allow-non-loopback"), "{stderr}");
    assert!(!stderr.contains(MCP_TOKEN));

    // --allow-non-loopback without --http refused
    let out = tokio::process::Command::new(binary)
        .args(["--allow-non-loopback"])
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());

    // Reusing VELVET_BEARER_TOKEN as VELVET_MCP_TOKEN refused without leaking token
    let out = tokio::process::Command::new(binary)
        .args(["--http", "127.0.0.1:0"])
        .env("VELVET_MCP_TOKEN", MCP_TOKEN)
        .env("VELVET_BEARER_TOKEN", MCP_TOKEN)
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("distinct"), "{stderr}");
    assert!(!stderr.contains(MCP_TOKEN));
}

#[tokio::test]
async fn chunked_oversized_body_body_timeout_concurrency_503_and_slowloris_shutdown() {
    // 1. Chunked body > 8 MiB without Content-Length returns 413 Payload Too Large
    let (brain_url, _log, brain_task) = spawn_mock_brain().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = McpHttpToken::parse(MCP_TOKEN).unwrap();
    let server = Arc::new(
        McpServer::new_http(McpConfig {
            brain_url: brain_url.clone(),
            bearer_token: Some(BRAIN_BEARER.to_owned()),
            admin_token: Some(BRAIN_ADMIN.to_owned()),
            ..Default::default()
        })
        .unwrap(),
    );
    let opts = HttpServerOptions {
        max_connections: 16,
        max_concurrent_requests: 1,
        header_read_timeout: Duration::from_millis(250),
        idle_keepalive_timeout: Duration::from_secs(5),
        body_read_timeout: Duration::from_millis(250),
        request_timeout: Duration::from_secs(5),
        shutdown_grace: Duration::from_millis(200),
    };
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let mcp_task = tokio::spawn(serve_http_with_options(
        listener,
        server.clone(),
        token.clone(),
        opts,
        async move {
            let _ = shutdown_rx.await;
        },
    ));

    // Chunked > 8 MiB without Content-Length
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let header = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {MCP_TOKEN}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n"
        );
        stream.write_all(header.as_bytes()).await.unwrap();
        let chunk_payload = vec![b' '; 1024 * 1024];
        let chunk_hdr = format!("{:x}\r\n", chunk_payload.len());
        // The server answers 413 at the 8 MiB mark while this client is still
        // transmitting. RFC 9112 §9.6 lingering close must keep accepting (and
        // discarding) the tail so every write succeeds: closing with unread bytes
        // makes the kernel send RST, which Windows Winsock surfaces as
        // WSAECONNABORTED (10053) and which discards the already-received 413.
        for _ in 0..9 {
            stream.write_all(chunk_hdr.as_bytes()).await.unwrap();
            stream.write_all(&chunk_payload).await.unwrap();
            stream.write_all(b"\r\n").await.unwrap();
        }
        stream.write_all(b"0\r\n\r\n").await.unwrap();
        let mut resp = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut resp))
            .await
            .expect("413 must be followed by a clean FIN within the linger window")
            .expect("413 must not be followed by a connection reset");
        let head = String::from_utf8_lossy(&resp);
        assert!(
            head.starts_with("HTTP/1.1 413"),
            "expected 413, got: {head}"
        );
    }

    // 1b. Oversized Content-Length is rejected from headers before any body byte is read;
    // a client that streams the whole body anyway (as reqwest/hyper do) must still be able
    // to finish writing and then read the 413 followed by a clean FIN.
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let body_len = MAX_HTTP_BODY_BYTES + 16;
        let header = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {MCP_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {body_len}\r\n\r\n"
        );
        stream.write_all(header.as_bytes()).await.unwrap();
        stream.write_all(&vec![b' '; body_len]).await.unwrap();
        let mut resp = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut resp))
            .await
            .expect("413 must be followed by a clean FIN within the linger window")
            .expect("413 must not be followed by a connection reset");
        let head = String::from_utf8_lossy(&resp);
        assert!(
            head.starts_with("HTTP/1.1 413"),
            "expected 413, got: {head}"
        );
    }

    // 2. Stalled body hits 408 Request Timeout
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {MCP_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{\"jsonrpc\":"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut resp = vec![0u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut resp))
            .await
            .unwrap()
            .unwrap();
        let head = String::from_utf8_lossy(&resp[..n]);
        assert!(
            head.starts_with("HTTP/1.1 408"),
            "expected 408, got: {head}"
        );
    }

    // 3. Concurrency cap (max_concurrent_requests = 1) returns 503 with Retry-After: 1
    {
        // Hold the 1 slot with a stalled body request while a second client sends ping
        let mut slow = TcpStream::connect(addr).await.unwrap();
        let slow_req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {MCP_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{"
        );
        slow.write_all(slow_req.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let res = http_client()
            .post(format!("http://{addr}/mcp"))
            .header("authorization", format!("Bearer {MCP_TOKEN}"))
            .header("content-type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(res.headers().get("retry-after").unwrap(), "1");
        drop(slow);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 4. Slowloris prefixes (partial request line, leading blank lines, partial HTTP/2 preface)
    // are all closed promptly by header_read_timeout without pinning connection permits.
    for prefix in [
        b"POST /mcp HTTP/1.1\r\n".as_slice(),
        b"\r\n\r\n".as_slice(),
        b"\n\n".as_slice(),
        b"PRI * HTTP/2.0\r\n\r\n".as_slice(),
    ] {
        let mut slow_hdr = TcpStream::connect(addr).await.unwrap();
        slow_hdr.write_all(prefix).await.unwrap();
        let mut buf = [0u8; 64];
        let read_res = tokio::time::timeout(Duration::from_secs(2), slow_hdr.read(&mut buf))
            .await
            .expect("header_read_timeout must close stalled prefix socket");
        assert!(matches!(read_res, Ok(0) | Err(_)), "prefix {prefix:?}");
    }

    // 5. Partial-header client open during shutdown is cleanly severed within shutdown_grace
    let mut stuck = TcpStream::connect(addr).await.unwrap();
    stuck.write_all(b"POST /mcp HTTP/1.1\r\n").await.unwrap();
    let _ = shutdown_tx.send(());
    tokio::time::timeout(Duration::from_secs(2), mcp_task)
        .await
        .expect("shutdown must not hang on partial-header client")
        .unwrap()
        .unwrap();
    drop(stuck);
    brain_task.abort();
}

#[tokio::test]
async fn expect_100_continue_and_slow_tool_calls_survive_header_timeout() {
    // Mock Brain that delays 400ms (> 150ms header_read_timeout)
    let slow_brain_app = Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        Json(json!([{"device_id": "tv-1", "name": "Den", "model": "Fire", "online": true}]))
    });
    let brain_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let brain_url = format!("http://{}", brain_listener.local_addr().unwrap());
    let brain_task = tokio::spawn(async move {
        axum::serve(brain_listener, slow_brain_app).await.unwrap();
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = McpHttpToken::parse(MCP_TOKEN).unwrap();
    let server = Arc::new(
        McpServer::new_http(McpConfig {
            brain_url,
            bearer_token: Some(BRAIN_BEARER.to_owned()),
            ..Default::default()
        })
        .unwrap(),
    );
    let opts = HttpServerOptions {
        max_connections: 16,
        max_concurrent_requests: 8,
        header_read_timeout: Duration::from_millis(150),
        idle_keepalive_timeout: Duration::from_secs(5),
        body_read_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(5),
        shutdown_grace: Duration::from_millis(200),
    };
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let mcp_task = tokio::spawn(serve_http_with_options(
        listener,
        server,
        token,
        opts,
        async move {
            let _ = shutdown_rx.await;
        },
    ));

    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "velvet_list_devices", "arguments": {}}
    })
    .to_string();

    // Case A: Expect: 100-continue with a slow tool call (> header_read_timeout) succeeds
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let headers = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {MCP_TOKEN}\r\nContent-Type: application/json\r\nExpect: 100-continue\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        let mut interim = vec![0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut interim))
            .await
            .unwrap()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&interim[..n]).starts_with("HTTP/1.1 100"),
            "expected 100 Continue"
        );
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut resp))
            .await
            .unwrap()
            .unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(
            text.starts_with("HTTP/1.1 200"),
            "expected 200, got: {text}"
        );
        assert!(text.contains("tv-1"), "expected tool result, got: {text}");
    }

    // Case B: LF-terminated headers + CRLF blank line with slow tool call succeeds
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST /mcp HTTP/1.1\nHost: 127.0.0.1\nAuthorization: Bearer {MCP_TOKEN}\nContent-Type: application/json\nContent-Length: {}\nConnection: close\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut resp))
            .await
            .unwrap()
            .unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(
            text.starts_with("HTTP/1.1 200"),
            "expected 200, got: {text}"
        );
    }

    // Case C: Modern 2026-07-28 probe gets 400 (non-JSON-RPC), then headerless initialize gets 200
    {
        let client = http_client();
        let probe = client
            .post(format!("http://{addr}/mcp"))
            .header("authorization", format!("Bearer {MCP_TOKEN}"))
            .header("content-type", "application/json")
            .header("mcp-protocol-version", "2026-07-28")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(probe.status(), StatusCode::BAD_REQUEST);
        let probe_body: Value = probe.json().await.unwrap();
        assert!(probe_body.get("jsonrpc").is_none());

        let fallback = client
            .post(format!("http://{addr}/mcp"))
            .header("authorization", format!("Bearer {MCP_TOKEN}"))
            .header("content-type", "application/json")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2026-07-28",
                    "capabilities": {},
                    "clientInfo": {"name": "modern", "version": "1.0"}
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(fallback.status(), StatusCode::OK);
        assert_eq!(
            fallback.json::<Value>().await.unwrap()["result"]["protocolVersion"],
            "2025-11-25"
        );
    }

    let _ = shutdown_tx.send(());
    tokio::time::timeout(Duration::from_secs(2), mcp_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    brain_task.abort();
}

#[test]
fn distinctness_check_catches_file_loaded_admin_token() {
    let admin = "e".repeat(64);
    let config = McpConfig {
        brain_url: "http://127.0.0.1:7420".into(),
        admin_token_path: Some("fixture".into()),
        ..Default::default()
    };
    let server =
        McpServer::new_http_with_admin_token_reader(config, |_| Some("e".repeat(64))).unwrap();
    let reused = McpHttpToken::parse(&admin).unwrap();
    let check_config = McpConfig {
        brain_url: "http://127.0.0.1:7420".into(),
        ..Default::default()
    };
    assert!(
        server
            .ensure_distinct_from_inbound(&reused, &check_config)
            .is_err()
    );
}
