//! Velvet's newline-delimited MCP transport. The brain owns all provider credentials.
mod history;
mod schema;
mod tools;

use anyhow::{Context, Result, ensure};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use url::Url;

pub struct McpConfig {
    pub brain_url: String,
    pub bearer_token: Option<String>,
    pub setup_token: Option<String>,
    pub admin_token: Option<String>,
    pub timeout: Duration,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            brain_url: "http://127.0.0.1:7420".into(),
            bearer_token: None,
            setup_token: None,
            admin_token: None,
            timeout: Duration::from_secs(60),
        }
    }
}

impl McpConfig {
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Some(url) = credential_env("VELVET_BRAIN_URL") {
            config.brain_url = url;
        }
        config.bearer_token =
            credential_env("VELVET_BEARER_TOKEN").or_else(|| credential_env("VELVET_TOKEN"));
        config.setup_token = credential_env("VELVET_SETUP_TOKEN");
        config.admin_token = credential_env("VELVET_ADMIN_TOKEN");
        config
    }
}

fn credential_env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub struct McpServer {
    base: Url,
    client: reqwest::Client,
    headers: HeaderMap,
    timeout: Duration,
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

impl McpServer {
    pub fn new(config: McpConfig) -> Result<Self> {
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
            ("x-velvet-admin-token".parse()?, config.admin_token),
        ] {
            if let Some(value) = value {
                let mut header =
                    HeaderValue::from_str(&value).context("invalid credential header")?;
                header.set_sensitive(true);
                headers.insert(name, header);
            }
        }
        let client = reqwest::Client::builder()
            .default_headers(headers.clone())
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(config.timeout)
            .build()?;
        Ok(Self {
            base,
            client,
            headers,
            timeout: config.timeout,
        })
    }

    pub async fn handle_json_line(&self, line: &str) -> Option<String> {
        let message: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(rpc_error(&Value::Null, -32700, "Parse error").to_string()),
        };
        let response = if let Some(batch) = message.as_array().filter(|b| !b.is_empty()) {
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
                if let Some(v) = self.handle(item).await {
                    replies.push(v);
                }
            }
            if replies.is_empty() {
                return None;
            }
            Value::Array(replies)
        } else {
            self.handle(&message).await?
        };
        Some(response.to_string())
    }

    async fn handle(&self, message: &Value) -> Option<Value> {
        let id = &message["id"];
        let method = message["method"].as_str();
        if message["jsonrpc"] != "2.0"
            || method.is_none()
            || (message.get("id").is_some() && !(id.is_string() || id.is_i64() || id.is_u64()))
        {
            return Some(rpc_error(&Value::Null, -32600, "Invalid Request"));
        }
        message.get("id")?; // Notifications never execute request-only operations.
        let params = &message["params"];
        let invalid = || Some(rpc_error(id, -32602, "Invalid params"));
        if message.get("params").is_some() && !params.is_object() {
            return invalid();
        }
        let result = match method? {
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
                let version = if version == "2025-03-26" {
                    version
                } else {
                    "2024-11-05"
                };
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
                let args = params.get("arguments").unwrap_or(&empty);
                if let Err(reason) = schema::validate(&tool["inputSchema"], args) {
                    return Some(rpc_error(id, -32602, &reason));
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
            _ => return Some(rpc_error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

pub async fn run_stdio(config: McpConfig) -> Result<()> {
    let server = McpServer::new(config)?;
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
