use anyhow::{Result, bail};
use velvet_mcp::{McpConfig, run_stdio};

#[tokio::main]
async fn main() -> Result<()> {
    let mut config = McpConfig::from_env();
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--help" || flag == "-h" {
            eprintln!("velvet-mcp [--brain URL] [--token TOKEN] [--setup-token TOKEN]");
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
            "--token" => config.bearer_token = Some(value),
            "--setup-token" => config.setup_token = Some(value),
            _ => bail!("unknown option (see --help)"),
        }
    }
    run_stdio(config).await
}
