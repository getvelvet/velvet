use anyhow::{Result, bail};
use velvet_mcp::{McpConfig, run_stdio};

#[tokio::main]
async fn main() -> Result<()> {
    let mut config = McpConfig::from_env();
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--help" || flag == "-h" {
            eprintln!(
                "velvet-mcp [--brain URL]\nCredentials: VELVET_BEARER_TOKEN (or VELVET_TOKEN), VELVET_SETUP_TOKEN, VELVET_ADMIN_TOKEN"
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
            "--brain" => config.brain_url = value,
            _ => bail!("unknown option (see --help)"),
        }
    }
    run_stdio(config).await
}
