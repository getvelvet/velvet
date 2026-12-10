use anyhow::{Result, bail};
use velvet_mcp::{McpConfig, run_stdio};

#[tokio::main]
async fn main() -> Result<()> {
    let mut brain = None;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--help" || flag == "-h" {
            eprintln!(
                "velvet-mcp [--brain URL]\nCredentials: VELVET_BEARER_TOKEN (or VELVET_TOKEN), VELVET_SETUP_TOKEN, VELVET_ADMIN_TOKEN\nFor a remote Brain, set VELVET_BRAIN_URL to its origin alongside your token."
            );
            return Ok(());
        }
        let Some(value) = args
            .next()
            .filter(|v| !v.is_empty() && !v.starts_with("--"))
        else {
            bail!("expected a flag followed by its value");
        };
        match flag.as_str() {
            "--brain" => brain = Some(value),
            _ => bail!("unknown option (see --help)"),
        }
    }
    run_stdio(McpConfig::from_env_for_brain(brain.as_deref())).await
}
