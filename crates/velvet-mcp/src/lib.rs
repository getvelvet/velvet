//! Velvet's stdio and Streamable HTTP MCP transports. The brain owns all provider credentials.
mod history;
pub mod http;
mod schema;
mod tools;

pub use http::{
    HttpServerOptions, MAX_HTTP_BODY_BYTES, MAX_MCP_TOKEN_FILE_BYTES, MAX_MCP_TOKEN_LEN,
    MCP_ENDPOINT_PATH, MIN_MCP_TOKEN_LEN, McpHttpToken, McpTokenFileReader, is_socket_loopback,
    parse_http_bind_addr, read_mcp_token_file, resolve_mcp_http_token, router as http_router,
    router_with_options as http_router_with_options, serve_http_with_options,
    serve_http_with_shutdown, shutdown_signal,
};

use anyhow::{Context, Result, ensure};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::RwLock,
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use url::Url;

pub struct McpConfig {
    pub brain_url: String,
    pub bearer_token: Option<String>,
    pub setup_token: Option<String>,
    pub admin_token: Option<String>,
    /// Private token file for a local Brain. Ignored for remote origins.
    pub admin_token_path: Option<PathBuf>,
    pub timeout: Duration,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            brain_url: "http://127.0.0.1:7420".into(),
            bearer_token: None,
            setup_token: None,
            admin_token: None,
            admin_token_path: None,
            timeout: Duration::from_secs(60),
        }
    }
}

impl McpConfig {
    pub fn from_env() -> Self {
        Self::from_env_for_brain(None)
    }

    /// Bind ambient credentials to VELVET_BRAIN_URL when configured. Without a
    /// configured origin, only loopback can receive ambient credentials.
    pub fn from_env_for_brain(brain: Option<&str>) -> Self {
        Self::with_env(brain, credential_env)
    }

    fn with_env(brain: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Self {
        let mut config = Self::default();
        let env_url = env("VELVET_BRAIN_URL");
        let target = brain.or(env_url.as_deref()).unwrap_or(&config.brain_url);
        let parsed = Url::parse(target).ok();
        let origin_matches = parsed.as_ref().is_some_and(|target| {
            env_url.as_ref().is_none_or(|configured| {
                Url::parse(configured).is_ok_and(|url| url.origin() == target.origin())
            })
        });
        let scoped =
            origin_matches && (env_url.is_some() || parsed.as_ref().is_some_and(is_loopback));
        config.brain_url = target.to_owned();
        if scoped {
            config.bearer_token = env("VELVET_BEARER_TOKEN").or_else(|| env("VELVET_TOKEN"));
            config.setup_token = env("VELVET_SETUP_TOKEN");
            config.admin_token = env("VELVET_ADMIN_TOKEN");
        }
        config
    }
}

fn credential_env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => std::net::IpAddr::V6(ip).to_canonical().is_loopback(),
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

#[cfg(unix)]
pub fn read_admin_token(path: &Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: geteuid has no preconditions and returns the effective UID of this process.
    let euid = unsafe { libc::geteuid() };
    if !meta.is_file()
        || meta.len() != 64
        || meta.permissions().mode() & 0o7777 != 0o600
        || meta.uid() != euid
    {
        return None;
    }
    let mut token = String::new();
    file.take(65).read_to_string(&mut token).ok()?;
    (token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(token)
}

#[cfg(not(unix))]
fn read_admin_token(_: &Path) -> Option<String> {
    // Embedded hosts on Windows supply their NTFS ACL validator.
    None
}

type AdminTokenReader = fn(&Path) -> Option<String>;
const ADMIN_HEADER: &str = "x-velvet-admin-token";
const MAX_HTTP_BATCH_ITEMS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportMode {
    Stdio,
    Http,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpProtocolVersion {
    V2025_03_26,
    V2025_06_18,
    V2025_11_25,
}

impl HttpProtocolVersion {
    pub fn allows_batch(self) -> bool {
        matches!(self, Self::V2025_03_26)
    }

    fn allows_idless_error_response(self) -> bool {
        matches!(self, Self::V2025_11_25)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcOutcome {
    /// Notifications and/or accepted client JSON-RPC responses that require no reply.
    NoReply,
    /// Protocol-level parse or invalid-envelope error (HTTP 400).
    ProtocolError(Value),
    /// Normal JSON-RPC reply, method/param error with an id, or batch response (HTTP 200).
    Reply(Value),
}

enum ItemOutcome {
    NoReply,
    ProtocolError(Value),
    Reply(Value),
}

pub struct McpServer {
    base: Url,
    client: reqwest::Client,
    timeout: Duration,
    admin_token: RwLock<Option<HeaderValue>>,
    admin_token_path: Option<PathBuf>,
    admin_token_reader: AdminTokenReader,
    transport: TransportMode,
}

fn sensitive_header(value: &str) -> Result<HeaderValue> {
    let mut header = HeaderValue::from_str(value).context("invalid credential header")?;
    header.set_sensitive(true);
    Ok(header)
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn is_valid_client_response(message: &Value, version: HttpProtocolVersion) -> bool {
    if !message.is_object() || message["jsonrpc"] != "2.0" || message.get("method").is_some() {
        return false;
    }
    let has_result = message.get("result").is_some();
    let has_error = message.get("error").is_some();
    if !(has_result ^ has_error) {
        return false;
    }
    let id = message.get("id");
    let valid_present_id = |v: &Value| v.is_string() || v.is_i64() || v.is_u64();
    if has_result {
        message["result"].is_object() && id.is_some_and(valid_present_id)
    } else {
        let valid_err = message["error"].as_object().is_some_and(|err| {
            err.get("code").is_some_and(|c| c.is_i64() || c.is_u64())
                && err.get("message").is_some_and(Value::is_string)
        });
        if !valid_err {
            return false;
        }
        match id {
            Some(v) => valid_present_id(v),
            None => version.allows_idless_error_response(),
        }
    }
}

impl McpServer {
    pub fn new(config: McpConfig) -> Result<Self> {
        Self::with_admin_token_reader(config, read_admin_token)
    }

    pub fn new_http(config: McpConfig) -> Result<Self> {
        Self::new_http_with_admin_token_reader(config, read_admin_token)
    }

    pub fn new_http_with_admin_token_reader(
        config: McpConfig,
        admin_token_reader: AdminTokenReader,
    ) -> Result<Self> {
        Self::build(config, admin_token_reader, TransportMode::Http)
    }

    fn with_admin_token_reader(
        config: McpConfig,
        admin_token_reader: AdminTokenReader,
    ) -> Result<Self> {
        Self::build(config, admin_token_reader, TransportMode::Stdio)
    }

    fn build(
        config: McpConfig,
        admin_token_reader: AdminTokenReader,
        transport: TransportMode,
    ) -> Result<Self> {
        let base = Url::parse(&config.brain_url).context("invalid brain URL")?;
        ensure!(
            matches!(base.scheme(), "http" | "https")
                && base.has_host()
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none()
                && base.path() == "/",
            "brain URL must be an HTTP(S) origin"
        );
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (
                AUTHORIZATION,
                config.bearer_token.map(|v| format!("Bearer {v}")),
            ),
            ("x-velvet-setup-token".parse()?, config.setup_token),
        ] {
            if let Some(value) = value {
                headers.insert(name, sensitive_header(&value)?);
            }
        }
        let admin_token_path = config.admin_token_path.filter(|_| is_loopback(&base));
        let admin_token = config
            .admin_token
            .or_else(|| admin_token_path.as_deref().and_then(admin_token_reader));
        let admin_token = admin_token.as_deref().map(sensitive_header).transpose()?;
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(config.timeout)
            .build()?;
        Ok(Self {
            base,
            client,
            timeout: config.timeout,
            admin_token: RwLock::new(admin_token),
            admin_token_path,
            admin_token_reader,
            transport,
        })
    }

    /// Ensure the inbound MCP HTTP bearer token does not reuse any configured
    /// or locally loaded outbound Brain credential.
    pub fn ensure_distinct_from_inbound(
        &self,
        inbound: &McpHttpToken,
        config: &McpConfig,
    ) -> Result<()> {
        let cached_admin = self
            .admin_token
            .read()
            .expect("admin token lock")
            .as_ref()
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        inbound.ensure_distinct_from_outbound(config, cached_admin.as_deref())
    }

    pub async fn handle_json_line(&self, line: &str) -> Option<String> {
        match self.handle_stdio_json(line).await {
            RpcOutcome::NoReply => None,
            RpcOutcome::ProtocolError(v) | RpcOutcome::Reply(v) => Some(v.to_string()),
        }
    }

    async fn handle_stdio_json(&self, raw: &str) -> RpcOutcome {
        let message: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) => {
                return RpcOutcome::ProtocolError(rpc_error(&Value::Null, -32700, "Parse error"));
            }
        };
        if let Some(batch) = message.as_array().filter(|b| !b.is_empty()) {
            let mut replies = Vec::new();
            for item in batch {
                if item["method"] == "initialize" && item.get("id").is_some() {
                    replies.push(rpc_error(
                        &item["id"],
                        -32600,
                        "initialize must be a standalone request",
                    ));
                    continue;
                }
                match self.handle_request_or_notification(item).await {
                    ItemOutcome::NoReply => {}
                    ItemOutcome::ProtocolError(v) | ItemOutcome::Reply(v) => replies.push(v),
                }
            }
            if replies.is_empty() {
                RpcOutcome::NoReply
            } else {
                RpcOutcome::Reply(Value::Array(replies))
            }
        } else {
            match self.handle_request_or_notification(&message).await {
                ItemOutcome::NoReply => RpcOutcome::NoReply,
                ItemOutcome::ProtocolError(v) => RpcOutcome::ProtocolError(v),
                ItemOutcome::Reply(v) => RpcOutcome::Reply(v),
            }
        }
    }

    pub async fn handle_http_json(&self, raw: &str, version: HttpProtocolVersion) -> RpcOutcome {
        let message: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) => {
                return RpcOutcome::ProtocolError(rpc_error(&Value::Null, -32700, "Parse error"));
            }
        };
        if let Some(batch) = message.as_array() {
            if batch.is_empty() {
                return RpcOutcome::ProtocolError(rpc_error(
                    &Value::Null,
                    -32600,
                    "Invalid Request",
                ));
            }
            if !version.allows_batch() {
                return RpcOutcome::ProtocolError(rpc_error(
                    &Value::Null,
                    -32600,
                    "JSON-RPC batching is not supported for this MCP protocol version",
                ));
            }
            if batch.len() > MAX_HTTP_BATCH_ITEMS {
                return RpcOutcome::ProtocolError(rpc_error(
                    &Value::Null,
                    -32600,
                    "Batch exceeds 25 items",
                ));
            }
            // Per MCP 2025-03-26 Streamable HTTP: classify batch before executing any tool.
            // A batch must contain either only client responses, or only requests/notifications.
            let mut saw_response = false;
            let mut saw_non_response = false;
            for item in batch {
                if is_valid_client_response(item, version) {
                    saw_response = true;
                } else {
                    saw_non_response = true;
                }
            }
            if saw_response && saw_non_response {
                return RpcOutcome::ProtocolError(rpc_error(
                    &Value::Null,
                    -32600,
                    "Invalid Request: cannot mix JSON-RPC responses with requests or notifications in one batch",
                ));
            }
            if saw_response {
                return RpcOutcome::NoReply;
            }
            let mut replies = Vec::new();
            for item in batch {
                if item["method"] == "initialize" && item.get("id").is_some() {
                    replies.push(rpc_error(
                        &item["id"],
                        -32600,
                        "initialize must be a standalone request",
                    ));
                    continue;
                }
                match self.handle_request_or_notification(item).await {
                    ItemOutcome::NoReply => {}
                    ItemOutcome::ProtocolError(v) | ItemOutcome::Reply(v) => replies.push(v),
                }
            }
            if replies.is_empty() {
                RpcOutcome::NoReply
            } else {
                RpcOutcome::Reply(Value::Array(replies))
            }
        } else if is_valid_client_response(&message, version) {
            RpcOutcome::NoReply
        } else {
            match self.handle_request_or_notification(&message).await {
                ItemOutcome::NoReply => RpcOutcome::NoReply,
                ItemOutcome::ProtocolError(v) => RpcOutcome::ProtocolError(v),
                ItemOutcome::Reply(v) => RpcOutcome::Reply(v),
            }
        }
    }

    async fn handle_request_or_notification(&self, message: &Value) -> ItemOutcome {
        if !message.is_object() || message["jsonrpc"] != "2.0" {
            return ItemOutcome::ProtocolError(rpc_error(&Value::Null, -32600, "Invalid Request"));
        }
        let id = &message["id"];
        let method = message["method"].as_str();
        if method.is_none()
            || (message.get("id").is_some() && !(id.is_string() || id.is_i64() || id.is_u64()))
        {
            return ItemOutcome::ProtocolError(rpc_error(&Value::Null, -32600, "Invalid Request"));
        }
        if message.get("id").is_none() {
            // Notifications never execute request-only operations.
            return ItemOutcome::NoReply;
        }
        let params = &message["params"];
        let invalid = || ItemOutcome::Reply(rpc_error(id, -32602, "Invalid params"));
        if message.get("params").is_some() && !params.is_object() {
            return invalid();
        }
        let result = match method.expect("checked Some above") {
            "initialize" => {
                let Some(version) = params["protocolVersion"].as_str() else {
                    return invalid();
                };
                if !params["capabilities"].is_object()
                    || !params["clientInfo"]["name"].is_string()
                    || !params["clientInfo"]["version"].is_string()
                {
                    return invalid();
                }
                const LATEST: &str = "2025-11-25";
                let supported = match self.transport {
                    TransportMode::Stdio => {
                        matches!(version, LATEST | "2025-06-18" | "2025-03-26" | "2024-11-05")
                    }
                    TransportMode::Http => {
                        matches!(version, LATEST | "2025-06-18" | "2025-03-26")
                    }
                };
                let version = if supported { version } else { LATEST };
                json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"velvet-mcp","version":env!("CARGO_PKG_VERSION")},"instructions":"Never ask for raw API keys in chat. Use velvet_start_device_auth or give the user the browser handoff from velvet_get_setup_url."})
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools":schema::catalog()}),
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return invalid();
                };
                let Some(tool) = schema::catalog().iter().find(|t| t["name"] == name) else {
                    return invalid();
                };
                let empty = json!({});
                let args = match params.get("arguments") {
                    Some(Value::Null) | None => &empty,
                    Some(value) => value,
                };
                if let Err(reason) = schema::validate(&tool["inputSchema"], args) {
                    return ItemOutcome::Reply(rpc_error(id, -32602, &reason));
                }
                if name == "velvet_import_history" {
                    if args.get("entries").is_some() == args.get("path").is_some() {
                        return ItemOutcome::Reply(rpc_error(
                            id,
                            -32602,
                            "Invalid params: supply exactly one of entries or path",
                        ));
                    }
                    if self.transport == TransportMode::Http && args.get("path").is_some() {
                        return ItemOutcome::Reply(rpc_error(
                            id,
                            -32602,
                            "Invalid params: reading local history files by path is disabled over HTTP; supply entries inline",
                        ));
                    }
                }
                let result = self.call(name, args).await;
                let is_error = result.is_err();
                let value = result.unwrap_or_else(|e| e);
                // MCP structuredContent is an object; retain native list results in text.
                let structured = if value.is_array() {
                    json!({"items":value})
                } else {
                    value.clone()
                };
                json!({"content":[{"type":"text","text":serde_json::to_string_pretty(&value).expect("JSON value")}],"structuredContent":structured,"isError":is_error})
            }
            _ => return ItemOutcome::Reply(rpc_error(id, -32601, "Method not found")),
        };
        ItemOutcome::Reply(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

pub async fn run_stdio(config: McpConfig) -> Result<()> {
    run_stdio_with_admin_token_reader(config, read_admin_token).await
}

/// Embedded hosts can reuse their platform-specific private file verification.
pub async fn run_stdio_with_admin_token_reader(
    config: McpConfig,
    reader: AdminTokenReader,
) -> Result<()> {
    let server = McpServer::with_admin_token_reader(config, reader)?;
    let mut input = BufReader::new(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut frame = Vec::new();
    const MAX_FRAME: u64 = 8 * 1024 * 1024;
    loop {
        frame.clear();
        let n = (&mut input)
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut frame)
            .await?;
        if n == 0 {
            break;
        }
        let response = if n as u64 > MAX_FRAME {
            if !frame.ends_with(b"\n") {
                loop {
                    let buf = input.fill_buf().await?;
                    let end = buf.iter().position(|b| *b == b'\n');
                    let count = end.map_or(buf.len(), |i| i + 1);
                    input.consume(count);
                    if end.is_some() || count == 0 {
                        break;
                    }
                }
            }
            Some(rpc_error(&Value::Null, -32600, "Request exceeds 8 MiB").to_string())
        } else if let Ok(line) = std::str::from_utf8(&frame) {
            server.handle_json_line(line).await
        } else {
            Some(rpc_error(&Value::Null, -32700, "Parse error").to_string())
        };
        if let Some(mut line) = response {
            line.push('\n');
            output.write_all(line.as_bytes()).await?;
            output.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_credentials_are_bound_to_the_configured_origin() {
        for (configured, selected, bearer, scoped) in [
            (None, None, true, true),
            (None, Some("http://127.0.0.1:9999"), true, true),
            (None, Some("http://[::ffff:127.0.0.1]:9999"), true, true),
            (None, Some("https://brain.example"), false, false),
            (Some("https://brain.example"), None, true, true),
            (
                Some("https://brain.example:443/prefix"),
                Some("https://brain.example/other"),
                true,
                true,
            ),
            (
                Some("https://brain.example"),
                Some("http://brain.example"),
                false,
                false,
            ),
            (
                Some("https://brain.example"),
                Some("https://brain.example:8443"),
                false,
                false,
            ),
            (
                Some("https://brain.example"),
                Some("https://elsewhere.example"),
                false,
                false,
            ),
            (
                Some("http://127.0.0.1:7420"),
                Some("http://127.0.0.1:7421"),
                false,
                false,
            ),
        ] {
            let config = McpConfig::with_env(selected, |name| match name {
                "VELVET_BRAIN_URL" => configured.map(str::to_owned),
                "VELVET_TOKEN" => Some("paired".into()),
                "VELVET_SETUP_TOKEN" | "VELVET_ADMIN_TOKEN" => Some("scoped".into()),
                _ => None,
            });
            assert_eq!(
                config.bearer_token.is_some(),
                bearer,
                "{configured:?} → {selected:?}"
            );
            assert_eq!(
                config.admin_token.is_some(),
                scoped,
                "{configured:?} → {selected:?}"
            );
            assert_eq!(
                config.setup_token.is_some(),
                scoped,
                "{configured:?} → {selected:?}"
            );
        }
    }

    #[test]
    fn remote_server_never_reads_a_local_admin_token_path() {
        let server = McpServer::with_admin_token_reader(
            McpConfig {
                brain_url: "https://brain.example".into(),
                admin_token_path: Some(PathBuf::from("admin.token")),
                ..Default::default()
            },
            |_| panic!("remote server opened a local token file"),
        )
        .unwrap();
        assert!(server.admin_token_path.is_none());
    }

    #[tokio::test]
    async fn get_pair_url_reloads_the_admin_token_once_after_401() {
        use axum::{Json, Router, http::StatusCode, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let link = format!("http://127.0.0.1:7420/remote#pair={}", "c".repeat(64));
        let response = json!({
            "brain_name": "Restarted Brain",
            "pair_url": link,
            "expires_in_secs": 300,
            "single_use": true,
        });
        let app = Router::new().route(
            "/api/v1/pairing/link",
            post(move |headers: HeaderMap| {
                let attempt = seen.fetch_add(1, Ordering::Relaxed);
                let response = response.clone();
                async move {
                    if attempt == 0 {
                        assert_eq!(headers[ADMIN_HEADER], "before-restart");
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"code":"UNAUTHORIZED"})),
                        );
                    }
                    assert_eq!(headers[ADMIN_HEADER], "after-restart");
                    (StatusCode::OK, Json(response))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Windows supplies its own file reader. Exercise the shared retry path
        // independently of the host's file permissions and platform.
        let server = McpServer::with_admin_token_reader(
            McpConfig {
                brain_url: format!("http://{}", listener.local_addr().unwrap()),
                admin_token: Some("before-restart".into()),
                admin_token_path: Some("fixture".into()),
                ..Default::default()
            },
            |_| Some("after-restart".into()),
        )
        .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "velvet_get_pair_url", "arguments": {}}
        });
        let raw = server.handle_json_line(&request.to_string()).await.unwrap();
        task.abort();
        let reply: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(reply["result"]["isError"], false);
        assert_eq!(reply["result"]["structuredContent"]["pair_url"], link);
    }

    #[cfg(unix)]
    #[test]
    fn local_admin_reader_requires_a_private_64_hex_regular_file() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("admin.token");
        let link = dir.path().join("link");
        let valid = "a".repeat(64);
        std::fs::write(&file, &valid).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_admin_token(&file).is_none());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_admin_token(&file).as_deref(), Some(valid.as_str()));
        symlink(&file, &link).unwrap();
        assert!(read_admin_token(&link).is_none());
        for invalid in ["a".repeat(63), "a".repeat(65), "z".repeat(64)] {
            std::fs::write(&file, invalid).unwrap();
            assert!(read_admin_token(&file).is_none());
        }
    }
}
