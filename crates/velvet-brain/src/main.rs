use std::sync::Arc;

use anyhow::Result;
use velvet_brain::config;
use velvet_brain::{BrainState, http};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "velvet_brain=info,tower_http=info".into()),
        )
        .init();

    let cli = match config::parse_cli(std::env::args().skip(1)) {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("{err:#}");
            std::process::exit(2);
        }
    };
    let loaded = config::load(&cli)?;
    let state = Arc::new(BrainState::new(loaded.brain, loaded.secrets).await?);
    state.initialize().await?;
    // Background, throttled: legacy lossless artwork -> JPEG q84 in place.
    state.spawn_maintenance();

    if state.config.warm_interval_mins > 0 {
        let warm_state = state.clone();
        let interval =
            std::time::Duration::from_secs(state.config.warm_interval_mins.saturating_mul(60));
        tokio::spawn(async move {
            warm_state.hydrate_continue_watching_metadata().await;
            loop {
                tokio::time::sleep(interval).await;
                if let Err(err) = warm_state.refresh_warm_catalog().await {
                    tracing::warn!(error = %err, "warm catalog refresh failed");
                }
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(&state.config.bind_addr).await?;
    tracing::info!(
        bind = %state.config.bind_addr,
        lan_url = %state.pairing_info().lan_url,
        "velvet brain listening"
    );
    http::serve(listener, state).await
}
