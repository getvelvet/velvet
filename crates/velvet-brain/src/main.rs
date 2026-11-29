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
    #[cfg(unix)]
    listen_for_reload(state.clone());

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
    let addr = listener.local_addr()?;
    state.note_bound_addr(addr);
    let pairing = state.pairing_info();
    if state.needs_setup() {
        match state.first_run_setup_token(&pairing.lan_url) {
            Ok(setup) => {
                tracing::info!(url = %setup.setup_url, "first-run setup link (expires in 30 minutes)")
            }
            Err(err) => tracing::warn!(error = %err, "could not mint a first-run setup link"),
        }
    }
    tracing::info!(
        bind = %addr,
        lan_url = %pairing.lan_url,
        "velvet brain listening"
    );
    http::serve(listener, state).await
}

#[cfg(unix)]
fn listen_for_reload(state: Arc<BrainState>) {
    use tokio::signal::unix::{SignalKind, signal};

    let mut hangup = match signal(SignalKind::hangup()) {
        Ok(signal) => signal,
        Err(err) => {
            tracing::warn!(error = %err, "SIGHUP credential reload unavailable");
            return;
        }
    };
    tokio::spawn(async move {
        while hangup.recv().await.is_some() {
            let state = state.clone();
            match tokio::task::spawn_blocking(move || state.reload_secrets_from_disk()).await {
                Ok(Ok(())) => tracing::info!("provider credentials reloaded"),
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "could not reload provider credentials")
                }
                Err(err) => tracing::warn!(error = %err, "credential reload task failed"),
            }
        }
    });
}
