use std::sync::Arc;

use anyhow::Result;
use velvet_brain::{BrainState, http};
use velvet_brain::{cli, config};

/// Return freed memory to the system instead of keeping it for later.
///
/// By default glibc gives busy threads up to eight arenas per core, and once
/// a large buffer has been freed it serves the next ones from those arenas.
/// Artwork, probe and subtitle buffers come and go on the blocking pool, so
/// each arena keeps the high-water mark of whatever ran there: a browse and
/// four films left 45 MiB behind. Two arenas are plenty for the brain, and
/// buffers of a MiB or more always go back at once.
/// `scripts/bench-nas-memory.py` compares settings and other allocators.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn bound_heap() {
    for (name, option, value) in [
        ("MALLOC_ARENA_MAX", libc::M_ARENA_MAX, 2),
        ("MALLOC_MMAP_THRESHOLD_", libc::M_MMAP_THRESHOLD, 1 << 20),
    ] {
        if std::env::var_os(name).is_none() && std::env::var_os("GLIBC_TUNABLES").is_none() {
            // SAFETY: takes no pointers, and no other thread exists yet.
            unsafe { libc::mallopt(option, value) };
        }
    }
}

fn main() -> std::process::ExitCode {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    bound_heap();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let wants_json = args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json");
    let invocation = match args
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))
        })
        .collect::<Result<Vec<_>>>()
        .and_then(|args| cli::Invocation::parse(&args))
    {
        Ok(invocation) => invocation,
        Err(err) => {
            cli::print_error(wants_json, true, &err);
            return 2.into();
        }
    };

    let json = invocation.json;
    let serving = matches!(invocation.command, cli::Command::Serve(_));
    let log_file_path = match &invocation.command {
        cli::Command::Serve(options) => options.log_file.clone(),
        _ => None,
    };
    let log_to_stderr = json || !serving;
    let filter = if serving {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "velvet_brain=info,tower_http=info".into())
    } else {
        // Keep dependency-level protocol traces off for commands that handle secrets.
        "off,velvet_brain=info,velvet_plugins=warn".into()
    };
    if let Some(log_path) = log_file_path {
        match open_log_file(&log_path) {
            Ok(file) => {
                let file = std::sync::Mutex::new(file);
                tracing_subscriber::fmt()
                    .with_ansi(false)
                    .with_writer(file)
                    .with_env_filter(filter)
                    .init();
            }
            Err(err) => {
                cli::print_error(json, false, &err);
                return 1.into();
            }
        }
    } else {
        tracing_subscriber::fmt()
            .with_writer(move || -> Box<dyn std::io::Write> {
                if log_to_stderr {
                    Box::new(std::io::stderr())
                } else {
                    Box::new(std::io::stdout())
                }
            })
            .with_env_filter(filter)
            .init();
    }

    let mut runtime =
        if serving || matches!(invocation.command, cli::Command::Mcp { http: Some(_), .. }) {
            tokio::runtime::Builder::new_multi_thread()
        } else {
            tokio::runtime::Builder::new_current_thread()
        };
    let result = runtime
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| {
            runtime.block_on(async move {
                match invocation.command {
                    cli::Command::Serve(options) => serve(options, json).await,
                    _ => invocation.run().await,
                }
            })
        });
    match result {
        Ok(code) => code.into(),
        Err(err) => {
            cli::print_error(json, false, &err);
            cli::error_exit_code(&err).into()
        }
    }
}

fn open_log_file(path: &std::path::Path) -> Result<std::fs::File> {
    const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > MAX_LOG_BYTES
    {
        let mut rotated = path.as_os_str().to_os_string();
        rotated.push(".1");
        let _ = std::fs::rename(path, rotated);
    }
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?)
}

async fn serve(cli: config::CliOptions, json: bool) -> Result<u8> {
    #[cfg(target_os = "macos")]
    macos_runtime_prep();
    let loaded = config::load(&cli)?;
    let listener = tokio::net::TcpListener::bind(&loaded.brain.bind_addr).await?;
    let state = Arc::new(BrainState::new(loaded.brain, loaded.secrets).await?);
    state.initialize().await?;
    state.spawn_local_scanner();
    let adapter_sync_handle = state.spawn_adapter_sync();
    #[cfg(unix)]
    listen_for_reload(state.clone());
    // Background, throttled: legacy lossless artwork -> JPEG q84 in place.
    state.spawn_maintenance();
    state.db.recheck_ready_after_restart().await?;
    state.spawn_radar();
    let health_handle = state.spawn_account_health();
    let update_checker_handle = state.spawn_update_checker();
    let introdb_sync_handle = state.spawn_introdb_sync();

    let index_state = state.clone();
    tokio::spawn(async move {
        let interval = std::time::Duration::from_secs(velvet_brain::series::UP_NEXT_REFRESH_SECS);
        loop {
            velvet_brain::series::refresh_up_next_index(&index_state).await;
            index_state.hydrate_continue_watching_metadata().await;
            tokio::time::sleep(interval).await;
        }
    });

    if state.config.warm_interval_mins > 0 {
        let warm_state = state.clone();
        let interval =
            std::time::Duration::from_secs(state.config.warm_interval_mins.saturating_mul(60));
        tokio::spawn(async move {
            warm_state.hydrate_history_metadata().await;
            loop {
                tokio::time::sleep(interval).await;
                if let Err(err) = warm_state.refresh_warm_catalog().await {
                    tracing::warn!(error = %err, "warm catalog refresh failed");
                }
            }
        });
    }

    let addr = listener.local_addr()?;
    state.note_bound_addr(addr);
    let tailscale_watcher_handle = state.spawn_tailscale_watcher();
    let oauth_refresher_handle = state.spawn_oauth_token_refresher();
    let pairing = state.pairing_info();
    match state.write_first_run_setup_link().await {
        Ok(Some(path)) => {
            tracing::info!(path = %path.display(), "run velvet-brain setup-url to mint a setup link");
        }
        Ok(None) => {}
        Err(err) => tracing::warn!(error = %err, "could not write the first-run setup link"),
    }
    tracing::info!(
        bind = %addr,
        lan_url = %pairing.lan_url,
        fingerprint = %state.identity_fingerprint(),
        "velvet brain listening"
    );
    if json {
        cli::print(
            true,
            serde_json::json!({
                "status": "listening", "bind": addr, "lan_url": pairing.lan_url
            }),
            None,
        )?;
        // The startup receipt has already been written to stdout.
        let served = http::serve_until(listener, state, http::shutdown_signal()).await;
        tailscale_watcher_handle.abort();
        oauth_refresher_handle.abort();
        health_handle.abort();
        if let Some(handle) = update_checker_handle {
            handle.abort();
        }
        if let Some(handle) = introdb_sync_handle {
            handle.abort();
        }
        if let Some(handle) = adapter_sync_handle {
            handle.abort();
        }
        if let Err(error) = served {
            tracing::error!(%error, "brain stopped");
            return Ok(1);
        }
        return Ok(0);
    }
    let served = http::serve_until(listener, state, http::shutdown_signal()).await;
    tailscale_watcher_handle.abort();
    oauth_refresher_handle.abort();
    health_handle.abort();
    if let Some(handle) = update_checker_handle {
        handle.abort();
    }
    if let Some(handle) = introdb_sync_handle {
        handle.abort();
    }
    if let Some(handle) = adapter_sync_handle {
        handle.abort();
    }
    served.map(|()| 0)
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
            let reload_state = state.clone();
            match tokio::task::spawn_blocking(move || reload_state.reload_secrets_from_disk()).await
            {
                Ok(Ok(())) => {
                    state.persist_setup_completed_if_ready().await;
                    tracing::info!("provider credentials reloaded");
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "could not reload provider credentials")
                }
                Err(err) => tracing::warn!(error = %err, "credential reload task failed"),
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn macos_runtime_prep() {
    // macOS launchd and Terminal both default to a soft open-file limit of 256,
    // which is easily exhausted by Turso + HTTP clients + recursive library scans.
    // Cap at OPEN_MAX (10240) so Darwin does not reject with EINVAL when hard == RLIM_INFINITY.
    const DARWIN_OPEN_MAX: libc::rlim_t = 10_240;
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: valid mutable pointer to libc::rlimit.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 {
        let target = lim.rlim_max.min(DARWIN_OPEN_MAX);
        if lim.rlim_cur < target {
            lim.rlim_cur = target;
            // SAFETY: raising soft limit within rlim_max and DARWIN_OPEN_MAX.
            let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) };
        }
    }
}
