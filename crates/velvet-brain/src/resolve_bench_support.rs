//! In-process entry points for replaying production paths with synthetic data.

use std::future::Future;
use std::sync::Arc;

use anyhow::Result;
use tokio::sync::Notify;
use velvet_proto::{StreamResolveRequest, StreamResolveResponse};

use crate::adapters::AdapterSource;
use crate::prefetch::PrefetchStatsSnapshot;
use crate::watch::{ProbedSource, SourceOrigin, SourceRecord};
use crate::{BrainState, plans};

pub fn resolve_stats(state: &BrainState) -> PrefetchStatsSnapshot {
    state.prefetch.stats()
}

pub fn clear_resolves(state: &BrainState) {
    state.prefetch.clear_resolve_cache();
}

/// Run real gathering and ranking, pausing just before the coordinator publishes.
pub async fn resolve_after_rank<F, Fut>(
    state: &Arc<BrainState>,
    request: StreamResolveRequest,
    after_rank: F,
) -> Result<StreamResolveResponse>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    state
        .resolve_ranked(
            request,
            None,
            crate::preflight::budget::Priority::Interactive,
            crate::season::Mode::Interactive,
            after_rank,
        )
        .await
}

pub fn attempt(state: &BrainState, hash: &str, model: &str) -> String {
    state.preflight.register_attempt(hash, 0, model)
}

pub fn start_facts_probe(state: &Arc<BrainState>, url: String, hash: String) -> Arc<Notify> {
    let done = Arc::new(Notify::new());
    let state = state.clone();
    let stored = done.clone();
    tokio::spawn(async move {
        state
            .preflight
            .spawn_probe(
                state.db.clone(),
                crate::preflight::ProbeJob {
                    url,
                    headers: Vec::new(),
                    info_hash: hash,
                    file_key: 0,
                    attempt_id: None,
                    resolve_cache: state.prefetch.clone(),
                    stored: Some(stored),
                },
            )
            .await;
    });
    done
}

pub fn remember_adapter_source(state: &BrainState, source: AdapterSource, playback_id: String) {
    state.preflight.note_adapter_attempt(&playback_id, &source);
    let filename = source.filename.clone();
    let size = source.size_bytes;
    state.watch.remember_source(SourceRecord::from_origin(
        playback_id,
        SourceOrigin::Adapter {
            source: Arc::new(source),
            adapters: state.adapters.clone(),
        },
        Some(filename),
        Some(size),
        None,
        Some(0),
        (None, None, None),
    ));
}

pub async fn probe_adapter_play(
    state: &BrainState,
    playback_id: &str,
) -> Option<Arc<ProbedSource>> {
    let source = state.watch.source(playback_id)?;
    match source.origin() {
        SourceOrigin::Adapter { source, adapters } => plans::probe_adapter(source, adapters).await,
        SourceOrigin::Http { .. } | SourceOrigin::Local(_) | SourceOrigin::Addon { .. } => None,
    }
}

/// Set candidate cache parameters on a fresh replay instance.
pub fn with_resolve_cache_limits(
    mut state: BrainState,
    entries: usize,
    ttl_secs: u64,
    segmented: bool,
) -> BrainState {
    state.prefetch = Arc::new(crate::prefetch::PrefetchCoordinator::with_policy(
        std::time::Duration::from_secs(ttl_secs),
        entries,
        segmented,
    ));
    state
}
