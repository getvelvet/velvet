use anyhow::{Context, Result, bail, ensure};
use std::sync::Arc;
use velvet_mcp::{
    MCP_ENDPOINT_PATH, McpConfig, McpServer, is_socket_loopback, parse_http_bind_addr,
    read_mcp_token_file, resolve_mcp_http_token, run_stdio, serve_http_with_shutdown,
    shutdown_signal,
};

#[tokio::main]
async fn main() -> Result<()> {
    let mut brain = None;
    let mut http_bind = None;
    let mut allow_non_loopback = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            eprintln!(
                "velvet-mcp [--brain URL] [--http ADDR] [--allow-non-loopback]\nOutbound credentials: VELVET_BEARER_TOKEN (or VELVET_TOKEN), VELVET_SETUP_TOKEN, VELVET_ADMIN_TOKEN\nInbound HTTP auth (required with --http): VELVET_MCP_TOKEN\nFor a remote Brain, set VELVET_BRAIN_URL to its origin alongside your token."
            );
            return Ok(());
        }
        if arg == "--allow-non-loopback" {
            allow_non_loopback = true;
            continue;
        }
        let (flag, attached) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        let value = match flag {
            "--brain" | "--http" => attached
                .map(str::to_owned)
                .or_else(|| args.next().filter(|v| !v.starts_with("--")))
                .filter(|v| !v.is_empty())
                .with_context(|| format!("{flag} requires a value"))?,
            _ => bail!("unknown option (see --help)"),
        };
        match flag {
            "--brain" => brain = Some(value),
            "--http" => http_bind = Some(value),
            _ => unreachable!(),
        }
    }
    let config = McpConfig::from_env_for_brain(brain.as_deref());
    let Some(bind_raw) = http_bind else {
        ensure!(
            !allow_non_loopback,
            "--allow-non-loopback can only be used with --http"
        );
        return run_stdio(config).await;
    };
    let bind_addr = parse_http_bind_addr(&bind_raw, allow_non_loopback)?;
    let token = resolve_mcp_http_token(
        std::env::var_os("VELVET_MCP_TOKEN"),
        None,
        read_mcp_token_file,
    )?;
    let server = McpServer::new_http(McpConfig::from_env_for_brain(brain.as_deref()))?;
    server.ensure_distinct_from_inbound(&token, &config)?;
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("could not bind MCP HTTP listener on {bind_addr}"))?;
    let local_addr = listener.local_addr()?;
    ensure!(
        allow_non_loopback || is_socket_loopback(local_addr),
        "refusing non-loopback MCP HTTP listener on {local_addr} without --allow-non-loopback"
    );
    if !is_socket_loopback(local_addr) {
        eprintln!(
            "WARNING: velvet-mcp HTTP listener bound to non-loopback address {local_addr} without TLS; place a TLS-terminating proxy or encrypted tunnel in front so bearer tokens and setup/pair links never travel in plaintext"
        );
    }
    eprintln!("velvet-mcp listening on http://{local_addr}{MCP_ENDPOINT_PATH}");
    serve_http_with_shutdown(listener, Arc::new(server), token, shutdown_signal()).await
}
