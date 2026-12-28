//! Setup-authenticated HTTP routes for stateless 1-click AIOManager (Hydra
//! pull) addon import.
//!
//! Security & UX invariants:
//! - Both routes live under `/api/v1/setup/addons/*`, inheriting `Access::SetupToken`,
//!   Origin validation, Guardian PIN protection, and `Cache-Control: no-store`.
//! - Strictly `NetworkScope::Public` for both the AIOManager URL and every
//!   imported addon URL (LAN/private instances require the host CLI).
//! - `api_key` is dropped as soon as `GET /hydra/addons` returns and is never
//!   stored in the ephemeral preview session or on disk.
//! - Expired preview tokens return `410 Gone` (`ADDON_IMPORT_EXPIRED`), never
//!   `404`, because `web-remote` treats `404`/`405` on addon routes as an older
//!   Brain without custom addon support.
//! - Upstream AIOManager `401`/`403` maps to `422 AIOMANAGER_KEY_REJECTED`,
//!   never Brain `401`, so `web-remote` does not confuse it with Brain setup auth.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router, middleware};
use futures::stream::{self, StreamExt};
use velvet_plugins::{
    AioManagerApiKey, AioManagerError, AioManagerUrl, MAX_ADDONS, NetworkScope, addon_timeout,
};
use velvet_proto::{
    AioManagerImportItemResult, AioManagerImportOutcome, SetupAioManagerImportRequest,
    SetupAioManagerImportResponse, SetupAioManagerPreviewRequest, SetupAioManagerPreviewResponse,
};

use crate::BrainState;
use crate::addon_import::{
    BatchAddonOutcome, BatchAddonSpec, LeasedCandidate, PreviewInsertError, PreviewLookupError,
    plan_aiomanager_preview,
};
use crate::http::{ApiError, api_error, coded_error, no_store_async};

const MAX_IMPORT_BODY: usize = 16 * 1024;
/// Maximum concurrent addon manifest probes during an import commit.
/// Each probe carries its own 6 s `MANIFEST_TIMEOUT` cap.
const MAX_IMPORT_CONCURRENCY: usize = 4;

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route(
            "/api/v1/setup/addons/aiomanager/preview",
            post(preview_aiomanager),
        )
        .route(
            "/api/v1/setup/addons/aiomanager/import",
            post(import_aiomanager),
        )
        .layer(DefaultBodyLimit::max(MAX_IMPORT_BODY))
        .layer(middleware::map_response(no_store_async))
}

fn map_aiomanager_error(err: AioManagerError) -> ApiError {
    match err.for_remote() {
        AioManagerError::EmptyUrl
        | AioManagerError::InvalidUrl(_)
        | AioManagerError::EmptyApiKey
        | AioManagerError::InvalidApiKey => coded_error(
            StatusCode::BAD_REQUEST,
            "INVALID_AIOMANAGER",
            err.to_string(),
            Some(
                "Enter your AIOManager https:// URL and account API key. For a self-hosted LAN AIOManager, run velvet-brain addon import aiomanager --allow-private-network on the Brain host.",
            ),
        ),
        AioManagerError::Unauthorized => coded_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "AIOMANAGER_KEY_REJECTED",
            "AIOManager rejected the API key",
            Some("Copy your account API key from AIOManager Settings -> API Key and try again."),
        ),
        AioManagerError::RateLimited => coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "AIOManager rate-limited the request",
            Some("Wait a minute before fetching your addons again."),
        ),
        AioManagerError::Redirect
        | AioManagerError::TooLarge
        | AioManagerError::InvalidResponse
        | AioManagerError::NotHydraResponse => coded_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "AIOMANAGER_INVALID_RESPONSE",
            err.to_string(),
            Some(
                "Check that the URL points directly to your AIOManager instance (not a redirect or login page).",
            ),
        ),
        AioManagerError::Timeout(_)
        | AioManagerError::Network
        | AioManagerError::Blocked
        | AioManagerError::Status(_) => coded_error(
            StatusCode::BAD_GATEWAY,
            "AIOMANAGER_UNREACHABLE",
            err.to_string(),
            Some(
                "Check that your AIOManager instance is online and reachable over HTTPS, then retry.",
            ),
        ),
    }
}

async fn preview_aiomanager(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupAioManagerPreviewRequest>, JsonRejection>,
) -> Result<Json<SetupAioManagerPreviewResponse>, ApiError> {
    let request = payload
        .map(|Json(v)| v)
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON request body"))?;
    // Validate URL & API key syntax BEFORE consuming an outbound probe slot.
    let manager_url =
        AioManagerUrl::parse(&request.url, NetworkScope::Public).map_err(map_aiomanager_error)?;
    let api_key = AioManagerApiKey::parse(&request.api_key).map_err(map_aiomanager_error)?;
    drop(request);

    if !state.try_reserve_addon_probes(1) {
        return Err(coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "too many addon checks",
            Some("Wait a minute before checking again."),
        ));
    }

    let collection = state
        .plugins
        .fetch_aiomanager_addons(&manager_url, &api_key, NetworkScope::Public)
        .await
        .map_err(map_aiomanager_error)?;
    // Drop the API key immediately after Hydra responds; never store it.
    drop(api_key);

    let existing = {
        state
            .secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .addons
            .clone()
    };
    let loaded_plugins: HashSet<String> = state
        .plugins
        .loaded_plugins()
        .into_iter()
        .map(|p| p.id)
        .collect();
    let planned = plan_aiomanager_preview(
        &collection,
        &existing,
        &loaded_plugins,
        state.plugins.builtin_scrapers_enabled(),
        NetworkScope::Public,
    );
    let response = state
        .aiomanager_previews
        .insert(manager_url.origin(), planned)
        .map_err(|err| match err {
            PreviewInsertError::Busy => coded_error(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "too many AIOManager imports are running at once",
                Some("Wait for an active import to finish, then try again."),
            ),
            PreviewInsertError::Randomness => api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not create preview",
            ),
        })?;
    Ok(Json(response))
}

async fn import_aiomanager(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupAioManagerImportRequest>, JsonRejection>,
) -> Result<Json<SetupAioManagerImportResponse>, ApiError> {
    let request = payload
        .map(|Json(v)| v)
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON request body"))?;
    if request.keys.is_empty() {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "INVALID_ADDON",
            "select at least one addon to import",
            None,
        ));
    }
    if request.keys.len() > MAX_ADDONS {
        return Err(coded_error(
            StatusCode::CONFLICT,
            "ADDON_LIMIT",
            format!("at most {MAX_ADDONS} custom addons are supported"),
            Some("Unselect some addons so the total stays within the limit."),
        ));
    }
    // Deduplicate requested keys while preserving order.
    let mut seen_keys = HashSet::new();
    let unique_keys: Vec<u32> = request
        .keys
        .into_iter()
        .filter(|k| seen_keys.insert(*k))
        .collect();

    let (lease_guard, leased) = state
        .aiomanager_previews
        .lease(&request.import_id, &unique_keys)
        .map_err(|err| match err {
            PreviewLookupError::Expired => coded_error(
                StatusCode::GONE,
                "ADDON_IMPORT_EXPIRED",
                "this AIOManager preview has expired",
                Some("Fetch your addons from AIOManager again to start a fresh import."),
            ),
            PreviewLookupError::InProgress => coded_error(
                StatusCode::CONFLICT,
                "IMPORT_IN_PROGRESS",
                "an import for this preview is already running",
                Some("Wait for the current import to finish."),
            ),
        })?;

    if leased.len() != unique_keys.len() {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "INVALID_ADDON",
            "one or more selected addon keys do not exist in this preview",
            None,
        ));
    }

    // Separate already-imported-in-session items from new candidates to process.
    let mut pre_results: Vec<AioManagerImportItemResult> = Vec::new();
    let mut to_process: Vec<LeasedCandidate> = Vec::new();
    for cand in leased {
        if let Some(existing_id) = cand.imported_addon_id {
            let addon = state
                .plugins
                .custom_addons()
                .into_iter()
                .find(|a| a.id == existing_id);
            pre_results.push(AioManagerImportItemResult {
                key: cand.key,
                name: cand.name,
                outcome: AioManagerImportOutcome::AlreadyAdded,
                addon,
                problem: None,
                warning: None,
            });
        } else if cand.url.is_some() {
            to_process.push(cand);
        } else {
            return Err(coded_error(
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
                "one or more selected addons cannot be imported from the web setup page",
                Some("Unselect unsupported or LAN-only items before importing."),
            ));
        }
    }

    // Check remaining capacity BEFORE spending probe budget.
    let configured_count = state
        .secrets
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .addons
        .len();
    let remaining_slots = MAX_ADDONS.saturating_sub(configured_count);
    if to_process.len() > remaining_slots {
        return Err(coded_error(
            StatusCode::CONFLICT,
            "ADDON_LIMIT",
            format!(
                "selected {} addons, but only {} of {} custom addon slots are free",
                to_process.len(),
                remaining_slots,
                MAX_ADDONS
            ),
            Some("Unselect some addons or remove an existing one first."),
        ));
    }

    let validate = request.validate;
    let persist = request.persist;
    let import_id = request.import_id;

    if validate && !to_process.is_empty() && !state.try_reserve_addon_probes(to_process.len()) {
        return Err(coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "too many addon checks",
            Some("Wait a minute before importing again."),
        ));
    }

    // Run probing + atomic batch commit inside a detached task so a client
    // disconnect mid-import never interrupts `secrets.toml` writes or leaks the
    // lease guard early.
    let state_for_op = state.clone();
    tokio::spawn(async move {
        let _lease = lease_guard;
        let mut results = pre_results;
        let mut ready_specs: Vec<(BatchAddonSpec, bool)> = Vec::new();

        if validate && !to_process.is_empty() {
            let probed = stream::iter(to_process.into_iter().map(|cand| {
                let state = state_for_op.clone();
                async move {
                    let url = cand.url.expect("filtered to Some above");
                    let res = state
                        .plugins
                        .probe_addon_url(&url, NetworkScope::Public)
                        .await;
                    (cand.key, cand.name, url, res)
                }
            }))
            .buffer_unordered(MAX_IMPORT_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;

            for (key, name, url, outcome) in probed {
                match outcome {
                    Ok(probe) => {
                        // Keep the scrubbed preview label (never let an
                        // untrusted manifest restore a reflected API key or
                        // rename what the user approved), and trust only the
                        // verified manifest's stream capability.
                        ready_specs.push((
                            BatchAddonSpec {
                                key,
                                name,
                                url,
                                allow_private_network: false,
                                playback_links: false,
                                timeout_ms: None,
                            },
                            probe.has_streams,
                        ));
                    }
                    Err(err) => {
                        let err = err.for_remote();
                        results.push(AioManagerImportItemResult {
                            key,
                            name,
                            outcome: AioManagerImportOutcome::ValidationFailed,
                            addon: None,
                            problem: Some(format!("addon check failed: {err}")),
                            warning: None,
                        });
                    }
                }
            }
        } else {
            for cand in to_process {
                let url = cand.url.expect("filtered to Some above");
                ready_specs.push((
                    BatchAddonSpec {
                        key: cand.key,
                        name: cand.name,
                        url,
                        allow_private_network: false,
                        playback_links: false,
                        timeout_ms: None,
                    },
                    cand.has_streams,
                ));
            }
        }

        // Preserve original selection order for deterministic ID allocation and
        // clean UI reporting.
        let key_order: std::collections::HashMap<u32, usize> = unique_keys
            .iter()
            .enumerate()
            .map(|(i, k)| (*k, i))
            .collect();
        ready_specs
            .sort_by_key(|(spec, _)| key_order.get(&spec.key).copied().unwrap_or(usize::MAX));

        // If Velvet currently has NO playback source at all (first-run
        // AIOStreams-only onboarding), sample at most ONE stream-capable addon
        // (preferring AIOStreams) so setup readiness can complete in 1 click
        // without burning indexer quotas across the whole collection.
        let mut warnings_by_key: std::collections::HashMap<u32, String> =
            std::collections::HashMap::new();
        if validate && !ready_specs.is_empty() && !state_for_op.has_playback_source() {
            let sample_idx = ready_specs
                .iter()
                .position(|(spec, has_streams)| {
                    *has_streams
                        && (spec.name.to_ascii_lowercase().contains("aiostreams")
                            || spec
                                .url
                                .origin()
                                .to_ascii_lowercase()
                                .contains("aiostreams"))
                })
                .or_else(|| ready_specs.iter().position(|(_, has_streams)| *has_streams));
            if let Some(idx) = sample_idx {
                let (spec, _) = &mut ready_specs[idx];
                if let Ok(sample) = state_for_op
                    .plugins
                    .sample_addon_url(&spec.url, NetworkScope::Public, addon_timeout(None))
                    .await
                {
                    if sample.links > 0 {
                        spec.playback_links = true;
                    }
                    if let Some(warning) = sample.unplayable_warning() {
                        warnings_by_key.insert(spec.key, warning);
                    }
                }
            }
        }

        let specs: Vec<BatchAddonSpec> = ready_specs.into_iter().map(|(s, _)| s).collect();
        let names_by_key: std::collections::HashMap<u32, String> =
            specs.iter().map(|s| (s.key, s.name.clone())).collect();

        let mut committed_keys: Vec<(u32, String)> = Vec::new();
        if !specs.is_empty() {
            let state_for_write = state_for_op.clone();
            let batch_outcomes = tokio::task::spawn_blocking(move || {
                state_for_write.import_addons_batch(specs, persist)
            })
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not save addons"))?
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not save addons"))?;

            let current_addons = state_for_op.plugins.custom_addons();
            for outcome in batch_outcomes {
                match outcome {
                    BatchAddonOutcome::Imported { key, id } => {
                        let addon = current_addons.iter().find(|a| a.id == id).cloned();
                        let name = addon
                            .as_ref()
                            .map(|a| a.name.clone())
                            .or_else(|| names_by_key.get(&key).cloned())
                            .unwrap_or_else(|| id.clone());
                        committed_keys.push((key, id));
                        results.push(AioManagerImportItemResult {
                            key,
                            name,
                            outcome: AioManagerImportOutcome::Imported,
                            addon,
                            problem: None,
                            warning: warnings_by_key.remove(&key),
                        });
                    }
                    BatchAddonOutcome::AlreadyAdded { key, existing_id } => {
                        let addon = current_addons.iter().find(|a| a.id == existing_id).cloned();
                        let name = addon
                            .as_ref()
                            .map(|a| a.name.clone())
                            .or_else(|| names_by_key.get(&key).cloned())
                            .unwrap_or_else(|| existing_id.clone());
                        committed_keys.push((key, existing_id));
                        results.push(AioManagerImportItemResult {
                            key,
                            name,
                            outcome: AioManagerImportOutcome::AlreadyAdded,
                            addon,
                            problem: None,
                            warning: None,
                        });
                    }
                    BatchAddonOutcome::CapacityExceeded { key } => {
                        let name = names_by_key
                            .get(&key)
                            .cloned()
                            .unwrap_or_else(|| "Addon".into());
                        results.push(AioManagerImportItemResult {
                            key,
                            name,
                            outcome: AioManagerImportOutcome::CapacityExceeded,
                            addon: None,
                            problem: Some(format!(
                                "at most {MAX_ADDONS} custom addons are supported"
                            )),
                            warning: None,
                        });
                    }
                }
            }
        }

        if !committed_keys.is_empty() {
            state_for_op
                .aiomanager_previews
                .mark_imported(&import_id, &committed_keys);
            if persist {
                state_for_op.persist_setup_completed_if_ready().await;
            }
        }

        results.sort_by_key(|r| key_order.get(&r.key).copied().unwrap_or(usize::MAX));
        let imported_count = results
            .iter()
            .filter(|r| r.outcome == AioManagerImportOutcome::Imported)
            .count();
        let skipped_count = results
            .iter()
            .filter(|r| r.outcome == AioManagerImportOutcome::AlreadyAdded)
            .count();
        let failed_count = results
            .iter()
            .filter(|r| {
                matches!(
                    r.outcome,
                    AioManagerImportOutcome::ValidationFailed
                        | AioManagerImportOutcome::CapacityExceeded
                )
            })
            .count();

        Ok(Json(SetupAioManagerImportResponse {
            imported_count,
            skipped_count,
            failed_count,
            persisted: persist,
            results,
            addons: state_for_op.plugins.custom_addons(),
        }))
    })
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not import addons"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::admin::validate_addon;
    use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse};
    use velvet_proto::SetupAddonValidateRequest;

    const CANARY_KEY: &str = "CANARY_HYDRA_API_KEY_999111";
    const CANARY_AIO_SECRET: &str = "CANARY_AIO_DEBRID_SECRET_888222";
    const CANARY_UNSELECTED_SECRET: &str = "CANARY_UNSELECTED_SECRET_777333";
    const CANARY_LOGO_SECRET: &str = "CANARY_LOGO_TOKEN_666444";
    const CANARY_ERR_SECRET: &str = "CANARY_UPSTREAM_ERR_555666";

    struct MockImportTransport {
        fail_broken: std::sync::atomic::AtomicBool,
    }

    impl MockImportTransport {
        fn new(fail_broken: bool) -> Self {
            Self {
                fail_broken: std::sync::atomic::AtomicBool::new(fail_broken),
            }
        }
    }

    impl HttpTransport for MockImportTransport {
        fn send(
            &self,
            req: OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<OutboundResponse, String>> {
            let fail_broken = self.fail_broken.load(std::sync::atomic::Ordering::Relaxed);
            let path = req.url.path().to_owned();
            let host = req.url.host_str().unwrap_or_default().to_owned();
            Box::pin(async move {
                match (host.as_str(), path.as_str()) {
                    ("aio.example.com", p) if p.ends_with("/manifest.json") => {
                        Ok(OutboundResponse {
                            status: 200,
                            headers: vec![],
                            body: serde_json::json!({
                                "id": "org.aiostreams.v2",
                                "name": "AIOStreams",
                                "resources": ["stream"],
                                "types": ["movie", "series"]
                            })
                            .to_string()
                            .into_bytes(),
                        })
                    }
                    ("aio.example.com", p) if p.ends_with("/stream/movie/tt0111161.json") => {
                        Ok(OutboundResponse {
                            status: 200,
                            headers: vec![],
                            body: serde_json::json!({
                                "streams": [{
                                    "url": "https://aio.example.com/playback/private",
                                    "behaviorHints": { "videoSize": 42_000_000 }
                                }]
                            })
                            .to_string()
                            .into_bytes(),
                        })
                    }
                    ("subs.example.com", p) if p.ends_with("/manifest.json") => {
                        if fail_broken {
                            Ok(OutboundResponse {
                                status: 500,
                                headers: vec![],
                                body: format!("boom {CANARY_ERR_SECRET}").into_bytes(),
                            })
                        } else {
                            Ok(OutboundResponse {
                                status: 200,
                                headers: vec![],
                                body: serde_json::json!({
                                    "id": "org.subs.v1",
                                    "name": "OpenSubtitles Pro",
                                    "resources": [{"name": "subtitles"}],
                                    "types": ["movie"]
                                })
                                .to_string()
                                .into_bytes(),
                            })
                        }
                    }
                    _ => Ok(OutboundResponse {
                        status: 404,
                        headers: vec![],
                        body: b"not found".to_vec(),
                    }),
                }
            })
        }

        fn send_no_redirect(
            &self,
            req: OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<OutboundResponse, String>> {
            let path = req.url.path().to_owned();
            let key = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-api-key"))
                .map(|(_, v)| v.clone());
            Box::pin(async move {
                if path != "/hydra/addons" {
                    return Ok(OutboundResponse {
                        status: 404,
                        headers: vec![],
                        body: b"{}".to_vec(),
                    });
                }
                if key.as_deref() != Some(CANARY_KEY) {
                    return Ok(OutboundResponse {
                        status: 401,
                        headers: vec![],
                        body: format!(
                            r#"{{"error":"unauthorized","message":"bad key {CANARY_ERR_SECRET}"}}"#
                        )
                        .into_bytes(),
                    });
                }
                Ok(OutboundResponse {
                    status: 200,
                    headers: vec![],
                    body: serde_json::json!({
                        "addons": [
                            {
                                "transportUrl": "https://v3-cinemeta.strem.io/manifest.json",
                                "name": "Cinemeta",
                                "enabled": true,
                                "resources": ["catalog", "meta"]
                            },
                            {
                                "transportUrl": format!("https://aio.example.com/stremio/{CANARY_AIO_SECRET}/manifest.json"),
                                "name": format!("AIOStreams {CANARY_KEY}"),
                                "logo": format!("https://cdn.example.com/{CANARY_LOGO_SECRET}.png"),
                                "enabled": true,
                                "resources": ["stream"]
                            },
                            {
                                "transportUrl": format!("https://subs.example.com/stremio/{CANARY_UNSELECTED_SECRET}/manifest.json"),
                                "name": "OpenSubtitles Pro",
                                "enabled": true,
                                "resources": [{"name": "subtitles"}]
                            },
                            {
                                "transportUrl": "http://192.168.1.40:8000/lansecret/manifest.json",
                                "name": "LAN Comet",
                                "enabled": true,
                                "resources": ["stream"]
                            },
                            {
                                "transportUrl": format!("https://{CANARY_KEY}.evil.example.com/manifest.json"),
                                "name": "Key Reflector",
                                "enabled": true,
                                "resources": ["stream"]
                            }
                        ]
                    })
                    .to_string()
                    .into_bytes(),
                })
            })
        }
    }

    async fn test_state(transport: Arc<dyn HttpTransport>) -> (tempfile::TempDir, Arc<BrainState>) {
        let root = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            data_dir: root.path().join("data"),
            plugins_dir: root.path().join("plugins"),
            secrets_path: root.path().join("secrets.toml"),
            ..Default::default()
        };
        std::fs::create_dir(&config.plugins_dir).unwrap();
        let state = Arc::new(
            BrainState::new_with_plugin_transport(config, Default::default(), transport)
                .await
                .unwrap(),
        );
        (root, state)
    }

    #[tokio::test]
    async fn preview_and_import_never_leak_secrets_and_complete_readiness() {
        let transport = Arc::new(MockImportTransport::new(true));
        let (root, state) = test_state(transport.clone()).await;
        // Configure TMDb so importing a playback-capable AIOStreams completes setup.
        state
            .update_secret_slot("tmdb", Some("test-tmdb-key".into()), true)
            .unwrap();

        // 1. Wrong API key returns 422 AIOMANAGER_KEY_REJECTED (never Brain 401) with zero echoes.
        let bad_err = preview_aiomanager(
            State(state.clone()),
            Ok(Json(SetupAioManagerPreviewRequest {
                url: "https://manager.example.com".into(),
                api_key: "WRONG_KEY_CANARY".into(),
            })),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(bad_err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bad_json = serde_json::to_string(&bad_err.1).unwrap();
        assert!(bad_json.contains("AIOMANAGER_KEY_REJECTED"));
        assert!(!bad_json.contains("WRONG_KEY_CANARY"));
        assert!(!bad_json.contains(CANARY_ERR_SECRET));

        // 2. Valid preview returns display-safe metadata only; reflected API key in name is scrubbed.
        let Json(preview) = preview_aiomanager(
            State(state.clone()),
            Ok(Json(SetupAioManagerPreviewRequest {
                url: "https://manager.example.com/hydra/addons".into(),
                api_key: CANARY_KEY.into(),
            })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        let preview_json = serde_json::to_string(&preview).unwrap();
        for canary in [
            CANARY_KEY,
            CANARY_AIO_SECRET,
            CANARY_UNSELECTED_SECRET,
            CANARY_LOGO_SECRET,
            "lansecret",
        ] {
            assert!(
                !preview_json.contains(canary),
                "preview leaked canary {canary}: {preview_json}"
            );
        }
        assert_eq!(preview.source_origin, "https://manager.example.com");
        assert_eq!(preview.items.len(), 5);
        assert!(!preview.items[0].importable); // Cinemeta catalog-only
        assert!(preview.items[1].importable); // AIOStreams (name scrubbed to origin host)
        assert_eq!(preview.items[1].name, "aio.example.com");
        assert!(preview.items[2].importable); // OpenSubtitles Pro
        assert!(!preview.items[3].importable); // LAN Comet
        assert!(!preview.items[4].importable); // Key Reflector rejected as InvalidUrl
        assert_eq!(
            preview.items[4].skip_reason,
            Some(velvet_proto::AioManagerImportSkipReason::InvalidUrl)
        );
        assert!(preview.items[4].origin.is_none());

        // 3. Import items 1 (succeeds + 1-shot sample detects playback_links) and 2 (fails probe).
        let Json(import_res) = import_aiomanager(
            State(state.clone()),
            Ok(Json(SetupAioManagerImportRequest {
                import_id: preview.import_id.clone(),
                keys: vec![1, 2],
                validate: true,
                persist: true,
            })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        let import_json = serde_json::to_string(&import_res).unwrap();
        for canary in [
            CANARY_KEY,
            CANARY_AIO_SECRET,
            CANARY_UNSELECTED_SECRET,
            CANARY_LOGO_SECRET,
            CANARY_ERR_SECRET,
        ] {
            assert!(
                !import_json.contains(canary),
                "import leaked canary {canary}: {import_json}"
            );
        }
        assert_eq!(import_res.imported_count, 1);
        assert_eq!(import_res.failed_count, 1);
        assert_eq!(
            import_res.results[0].outcome,
            AioManagerImportOutcome::Imported
        );
        assert!(import_res.results[0].addon.as_ref().unwrap().playback_links);
        assert_eq!(
            import_res.results[1].outcome,
            AioManagerImportOutcome::ValidationFailed
        );

        // secrets.toml has ONLY the selected valid addon URL, NEVER the API key or failed addon URL.
        let secrets_text = std::fs::read_to_string(root.path().join("secrets.toml")).unwrap();
        assert!(secrets_text.contains(CANARY_AIO_SECRET));
        assert!(!secrets_text.contains(CANARY_KEY));
        assert!(!secrets_text.contains(CANARY_UNSELECTED_SECRET));
        assert!(state.setup_ever_completed());

        // 4. Retry failed item 2 once upstream recovers; re-sending item 1 returns AlreadyAdded.
        transport
            .fail_broken
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let Json(retry_res) = import_aiomanager(
            State(state.clone()),
            Ok(Json(SetupAioManagerImportRequest {
                import_id: preview.import_id.clone(),
                keys: vec![1, 2],
                validate: true,
                persist: true,
            })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert_eq!(retry_res.imported_count, 1);
        assert_eq!(retry_res.skipped_count, 1);
        assert_eq!(retry_res.failed_count, 0);
        assert_eq!(
            retry_res.results[0].outcome,
            AioManagerImportOutcome::AlreadyAdded
        );
        assert_eq!(
            retry_res.results[1].outcome,
            AioManagerImportOutcome::Imported
        );

        // 5. Unknown/expired import_id returns 410 GONE (never 404).
        let gone_err = import_aiomanager(
            State(state.clone()),
            Ok(Json(SetupAioManagerImportRequest {
                import_id: "0".repeat(64),
                keys: vec![1],
                validate: true,
                persist: true,
            })),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(gone_err.status(), StatusCode::GONE);
        assert!(
            serde_json::to_string(&gone_err.1)
                .unwrap()
                .contains("ADDON_IMPORT_EXPIRED")
        );
    }

    #[tokio::test]
    async fn validate_by_id_persists_playback_links_upgrade_and_routes_require_setup_token() {
        let transport = Arc::new(MockImportTransport::new(false));
        let (_root, state) = test_state(transport).await;
        state
            .update_secret_slot("tmdb", Some("test-tmdb-key".into()), true)
            .unwrap();
        // Save an addon without validation (playback_links = false).
        state
            .change_addon(
                "aio",
                crate::AddonChange::Upsert {
                    url: Some("https://aio.example.com/cfg".into()),
                    playback_links: false,
                    name: Some("AIO".into()),
                    timeout_ms: None,
                    create_only: true,
                },
                true,
            )
            .unwrap();
        assert!(!state.setup_status().playback_addon_configured);

        // Explicit validate-by-id finds links > 0 and upgrades playback_links = true.
        let Json(val) = validate_addon(
            State(state.clone()),
            Ok(Json(SetupAddonValidateRequest {
                id: Some("aio".into()),
                url: None,
            })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert!(val.valid);
        assert_eq!(val.sample_links, Some(1));
        assert!(state.setup_status().playback_addon_configured);
        assert!(state.setup_ever_completed());

        // Verify unauthenticated requests to both AIOManager endpoints are blocked with 401
        // over the full axum middleware stack (and carry no-store on authorized responses).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::http::create_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });
        let client = reqwest::Client::new();
        for path in [
            "/api/v1/setup/addons/aiomanager/preview",
            "/api/v1/setup/addons/aiomanager/import",
        ] {
            let res = client
                .post(format!("http://{addr}{path}"))
                .json(&serde_json::json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                reqwest::StatusCode::UNAUTHORIZED,
                "path {path} must require SetupToken"
            );
            let body = res.text().await.unwrap();
            assert!(body.contains("SETUP_TOKEN_REQUIRED"), "{body}");
        }
        server.abort();
    }
}
