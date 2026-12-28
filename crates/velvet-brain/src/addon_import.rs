//! Shared AIOManager (Hydra pull) import planner and ephemeral Brain-side
//! preview cache.
//!
//! Secret invariants:
//! - The AIOManager API key is never stored here; callers drop it as soon as
//!   `GET /hydra/addons` completes.
//! - Stored candidates hold normalized `AddonUrl`s only in RAM for at most
//!   [`PREVIEW_TTL`] and are dropped per item the moment that item is imported.
//! - Preview IDs are 256-bit random hex tokens matched in constant time.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use subtle::ConstantTimeEq;
use velvet_plugins::{
    AddonSecret, AddonUrl, HydraAddon, HydraCollection, MAX_ADDONS, NetworkScope,
    addon_id_from_name, fallback_addon_label, is_private_network_url_error, is_reserved_addon_id,
    normalize_addon_url, valid_addon_id,
};
use velvet_proto::{
    AioManagerImportSkipReason, AioManagerPreviewItem, SetupAioManagerPreviewResponse,
};

/// Ephemeral lifetime of an in-memory AIOManager preview session.
pub const PREVIEW_TTL: Duration = Duration::from_secs(10 * 60);
/// Maximum concurrent preview sessions kept in Brain RAM.
const MAX_PREVIEW_SESSIONS: usize = 4;

/// Known bundled/provider-pack scraper plugin ids that can overlap with
/// user-imported Stremio addons.
const SCRAPER_PLUGIN_IDS: &[&str] = &["torrentio", "comet", "torz", "seadex", "nyaa"];

/// Candidate addon planned from a Hydra collection. `Debug` never prints `url`.
#[derive(Clone)]
pub struct PlannedCandidate {
    pub key: u32,
    pub item: AioManagerPreviewItem,
    /// Normalized addon URL when `item.importable` is true (never serialized).
    pub url: Option<AddonUrl>,
    /// True only when this specific addon requires `allow_private_network = true`
    /// (CLI `--allow-private-network` only; always `false` for HTTP setup).
    pub needs_private_network: bool,
    /// Set once this candidate has been imported in a session commit, so
    /// re-submitting the same key returns `AlreadyAdded` and drops the secret.
    pub imported_addon_id: Option<String>,
}

impl std::fmt::Debug for PlannedCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlannedCandidate")
            .field("key", &self.key)
            .field("item", &self.item)
            .field("needs_private_network", &self.needs_private_network)
            .field("has_url", &self.url.is_some())
            .finish()
    }
}

/// Result of planning a Hydra collection against the current Velvet config.
#[derive(Debug)]
pub struct PlannedPreview {
    pub total_remote: usize,
    pub truncated: bool,
    pub configured_addons: usize,
    pub remaining_slots: usize,
    pub candidates: Vec<PlannedCandidate>,
}

/// Validated addon ready to commit atomically in a batch.
#[derive(Clone)]
pub struct BatchAddonSpec {
    pub key: u32,
    pub name: String,
    pub url: AddonUrl,
    pub allow_private_network: bool,
    pub playback_links: bool,
    pub timeout_ms: Option<u64>,
}

impl std::fmt::Debug for BatchAddonSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchAddonSpec")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("allow_private_network", &self.allow_private_network)
            .field("playback_links", &self.playback_links)
            .finish_non_exhaustive()
    }
}

/// Outcome of one item inside an atomic batch commit.
#[derive(Debug, Clone)]
pub enum BatchAddonOutcome {
    Imported { key: u32, id: String },
    AlreadyAdded { key: u32, existing_id: String },
    CapacityExceeded { key: u32 },
}

/// Allocate the first free valid addon id starting from `base` (`base`,
/// `base-2`, `base-3`, ...) where `is_taken(id)` is false.
pub fn unique_addon_id_with(base: &str, mut is_taken: impl FnMut(&str) -> bool) -> String {
    let base = if valid_addon_id(base) {
        base
    } else {
        "imported"
    };
    if !is_taken(base) {
        return base.to_owned();
    }
    (2u32..)
        .map(|n| {
            let suffix = format!("-{n}");
            let stem = base[..base.len().min(32 - suffix.len())].trim_end_matches('-');
            let stem = if stem.is_empty() { "a" } else { stem };
            format!("{stem}{suffix}")
        })
        .find(|id| valid_addon_id(id) && !is_taken(id))
        .expect("a free addon id suffix exists")
}

/// Normalize every existing addon URL under its own scope for exact-URL and
/// same-origin lookups.
pub fn index_existing_addons(
    existing: &BTreeMap<String, AddonSecret>,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut by_url: HashMap<String, String> = HashMap::new();
    let mut by_origin: HashMap<String, String> = HashMap::new();
    for (id, secret) in existing {
        if let Ok(url) = normalize_addon_url(&secret.url, secret.scope()) {
            by_url
                .entry(url.expose_secret().to_owned())
                .or_insert_with(|| id.clone());
            by_origin.entry(url.origin()).or_insert_with(|| id.clone());
        }
    }
    (by_url, by_origin)
}

/// Detect whether a candidate addon clearly overlaps with a currently loaded
/// and enabled Velvet scraper plugin.
pub fn detect_plugin_overlap(
    name: &str,
    origin: Option<&str>,
    builtin_scrapers: bool,
    loaded_plugin_ids: &HashSet<String>,
) -> Option<String> {
    if !builtin_scrapers {
        return None;
    }
    let name_lower = name.to_ascii_lowercase();
    let host_lower = origin
        .and_then(|o| o.split("://").nth(1))
        .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase())
        .unwrap_or_default();
    for &plugin in SCRAPER_PLUGIN_IDS {
        if !loaded_plugin_ids.contains(plugin) {
            continue;
        }
        // Check token boundaries in name or host labels so substrings don't
        // false-positive (e.g. "torz" vs unrelated words).
        let name_hit = name_lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == plugin);
        let host_hit = host_lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == plugin);
        if name_hit || host_hit {
            return Some(plugin.to_owned());
        }
    }
    None
}

/// Plan a display-safe preview of a Hydra collection against existing Velvet
/// addons and loaded plugins.
///
/// When `scope` is [`NetworkScope::PrivateOptIn`] (host CLI opt-in), each
/// addon URL is tried under [`NetworkScope::Public`] first so public addons
/// imported via a LAN AIOManager stay editable from the web remote instead of
/// needlessly becoming host-managed.
pub fn plan_aiomanager_preview(
    collection: &HydraCollection,
    existing: &BTreeMap<String, AddonSecret>,
    loaded_plugin_ids: &HashSet<String>,
    builtin_scrapers: bool,
    scope: NetworkScope,
) -> PlannedPreview {
    let (existing_by_url, existing_by_origin) = index_existing_addons(existing);
    let configured_addons = existing.len();
    let remaining_slots = MAX_ADDONS.saturating_sub(configured_addons);

    let mut seen_urls: HashMap<String, usize> = HashMap::new();
    let mut planned_ids: HashSet<String> = existing.keys().cloned().collect();
    let mut candidates: Vec<PlannedCandidate> = Vec::with_capacity(collection.addons.len());

    for (idx, raw) in collection.addons.iter().enumerate() {
        let key = idx as u32;
        let (normalized_url, needs_private_network, url_skip_reason, preview_origin) =
            classify_candidate_url(raw, scope);

        let name = raw
            .name
            .clone()
            .unwrap_or_else(|| fallback_addon_label(normalized_url.as_ref()));

        let origin = normalized_url
            .as_ref()
            .map(AddonUrl::origin)
            .or(preview_origin);

        let supported_resource = raw.has_streams || raw.has_subtitles;
        let mut importable = false;
        let mut skip_reason = None;
        let mut existing_addon_id = None;
        let mut similar_existing_id = None;

        if let Some(reason) = url_skip_reason {
            skip_reason = Some(reason);
        } else if !supported_resource {
            skip_reason = Some(AioManagerImportSkipReason::UnsupportedResources);
        } else if let Some(url) = &normalized_url {
            let canonical = url.expose_secret();
            if let Some(&first_idx) = seen_urls.get(canonical) {
                skip_reason = Some(AioManagerImportSkipReason::DuplicateInSource);
                // If an earlier copy of the exact same URL was disabled but a
                // later copy is enabled, promote the first copy to enabled so
                // the addon is not silently hidden by its disabled duplicate.
                if raw.enabled
                    && let Some(first) = candidates.get_mut(first_idx)
                    && first.item.importable
                    && !first.item.enabled
                {
                    first.item.enabled = true;
                    if first.item.skip_reason == Some(AioManagerImportSkipReason::Disabled) {
                        first.item.skip_reason = None;
                    }
                }
            } else if let Some(existing_id) = existing_by_url.get(canonical) {
                seen_urls.insert(canonical.to_owned(), idx);
                skip_reason = Some(AioManagerImportSkipReason::AlreadyConfigured);
                existing_addon_id = Some(existing_id.clone());
            } else {
                seen_urls.insert(canonical.to_owned(), idx);
                importable = true;
                if let Some(sim_id) = existing_by_origin.get(&url.origin()) {
                    similar_existing_id = Some(sim_id.clone());
                }
                if !raw.enabled {
                    skip_reason = Some(AioManagerImportSkipReason::Disabled);
                }
            }
        }

        let suggested_id = if importable {
            let base = addon_id_from_name(&name).unwrap_or_else(|| "imported".to_owned());
            let id = unique_addon_id_with(&base, |candidate| {
                is_reserved_addon_id(candidate)
                    || loaded_plugin_ids.contains(candidate)
                    || planned_ids.contains(candidate)
            });
            planned_ids.insert(id.clone());
            Some(id)
        } else {
            None
        };

        let overlaps_plugin = if importable && raw.has_streams {
            detect_plugin_overlap(
                &name,
                origin.as_deref(),
                builtin_scrapers,
                loaded_plugin_ids,
            )
        } else {
            None
        };

        candidates.push(PlannedCandidate {
            key,
            item: AioManagerPreviewItem {
                key,
                name,
                suggested_id,
                origin,
                has_streams: raw.has_streams,
                has_subtitles: raw.has_subtitles,
                enabled: raw.enabled,
                importable,
                default_selected: false,
                skip_reason,
                existing_addon_id,
                similar_existing_id,
                overlaps_plugin,
            },
            url: if importable { normalized_url } else { None },
            needs_private_network,
            imported_addon_id: None,
        });
    }

    // Auto-select up to `remaining_slots` enabled, importable, non-similar
    // candidates: stream-capable addons first, then subtitle-only addons,
    // preserving AIOManager's order within each tier.
    let mut selected = 0usize;
    for want_streams in [true, false] {
        for cand in &mut candidates {
            if selected >= remaining_slots {
                break;
            }
            if cand.item.importable
                && cand.item.enabled
                && cand.item.similar_existing_id.is_none()
                && cand.item.has_streams == want_streams
                && !cand.item.default_selected
            {
                cand.item.default_selected = true;
                selected += 1;
            }
        }
    }

    PlannedPreview {
        total_remote: collection.total_remote,
        truncated: collection.truncated,
        configured_addons,
        remaining_slots,
        candidates,
    }
}

fn classify_candidate_url(
    raw: &HydraAddon,
    scope: NetworkScope,
) -> (
    Option<AddonUrl>,
    bool,
    Option<AioManagerImportSkipReason>,
    Option<String>,
) {
    match scope {
        NetworkScope::Public => match normalize_addon_url(&raw.transport_url, NetworkScope::Public)
        {
            Ok(url) => (Some(url), false, None, None),
            Err(err) if is_private_network_url_error(&raw.transport_url, err) => {
                let origin = normalize_addon_url(&raw.transport_url, NetworkScope::PrivateOptIn)
                    .ok()
                    .map(|u| u.origin());
                (
                    None,
                    true,
                    Some(AioManagerImportSkipReason::PrivateNetworkRequired),
                    origin,
                )
            }
            Err(_) => (
                None,
                false,
                Some(AioManagerImportSkipReason::InvalidUrl),
                None,
            ),
        },
        NetworkScope::PrivateOptIn => {
            // Try Public first so public addons imported via a LAN AIOManager
            // do not needlessly get marked `allow_private_network = true`.
            if let Ok(url) = normalize_addon_url(&raw.transport_url, NetworkScope::Public) {
                (Some(url), false, None, None)
            } else if let Ok(url) =
                normalize_addon_url(&raw.transport_url, NetworkScope::PrivateOptIn)
            {
                (Some(url), true, None, None)
            } else {
                (
                    None,
                    false,
                    Some(AioManagerImportSkipReason::InvalidUrl),
                    None,
                )
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Ephemeral Brain-side preview store
// ---------------------------------------------------------------------------

struct PreviewSession {
    token: [u8; 32],
    expires_at: Instant,
    in_flight: bool,
    candidates: Vec<PlannedCandidate>,
}

/// Bounded, ephemeral, RAM-only store for AIOManager import previews.
#[derive(Default)]
pub struct AioManagerPreviewStore {
    sessions: Mutex<VecDeque<PreviewSession>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewLookupError {
    Expired,
    InProgress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewInsertError {
    Busy,
    Randomness,
}

/// Snapshot of one candidate leased for probing/committing.
#[derive(Clone)]
pub struct LeasedCandidate {
    pub key: u32,
    pub name: String,
    pub has_streams: bool,
    pub url: Option<AddonUrl>,
    pub imported_addon_id: Option<String>,
}

/// RAII guard that always clears `in_flight` on the preview session even if
/// the request is cancelled or errors early.
pub struct PreviewLeaseGuard {
    store: Arc<AioManagerPreviewStore>,
    token: [u8; 32],
}

impl Drop for PreviewLeaseGuard {
    fn drop(&mut self) {
        let mut sessions = self
            .store
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions
            .iter_mut()
            .find(|s| bool::from(s.token.ct_eq(&self.token)))
        {
            session.in_flight = false;
        }
    }
}

impl AioManagerPreviewStore {
    /// Store a newly planned preview and return its display-safe response.
    /// Schedules background RAM purge at [`PREVIEW_TTL`] so unselected URLs
    /// never linger past expiry even if no further previews arrive.
    pub fn insert(
        self: &Arc<Self>,
        source_origin: String,
        planned: PlannedPreview,
    ) -> std::result::Result<SetupAioManagerPreviewResponse, PreviewInsertError> {
        let token = crate::setup::new_token().map_err(|_| PreviewInsertError::Randomness)?;
        let import_id: String = token.iter().map(|b| format!("{b:02x}")).collect();
        let now = Instant::now();
        let items: Vec<AioManagerPreviewItem> =
            planned.candidates.iter().map(|c| c.item.clone()).collect();
        {
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.retain(|s| s.expires_at > now);
            while sessions.len() >= MAX_PREVIEW_SESSIONS {
                if let Some(pos) = sessions.iter().position(|s| !s.in_flight) {
                    sessions.remove(pos);
                } else {
                    return Err(PreviewInsertError::Busy);
                }
            }
            sessions.push_back(PreviewSession {
                token,
                expires_at: now + PREVIEW_TTL,
                in_flight: false,
                candidates: planned.candidates,
            });
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(self);
            handle.spawn(async move {
                tokio::time::sleep(PREVIEW_TTL).await;
                if let Some(store) = weak.upgrade() {
                    let now = Instant::now();
                    let mut sessions = store.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    sessions.retain(|s| s.expires_at > now && !bool::from(s.token.ct_eq(&token)));
                }
            });
        }
        Ok(SetupAioManagerPreviewResponse {
            import_id,
            expires_in_secs: PREVIEW_TTL.as_secs(),
            source_origin,
            total_remote: planned.total_remote,
            truncated: planned.truncated,
            configured_addons: planned.configured_addons,
            max_addons: MAX_ADDONS,
            remaining_slots: planned.remaining_slots,
            items,
        })
    }

    /// Look up `import_id` in constant time, mark it `in_flight`, and lease
    /// the requested `keys` for validation and commit.
    pub fn lease(
        self: &Arc<Self>,
        import_id: &str,
        keys: &[u32],
    ) -> Result<(PreviewLeaseGuard, Vec<LeasedCandidate>), PreviewLookupError> {
        let decoded = decode_token_hex(import_id).ok_or(PreviewLookupError::Expired)?;
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|s| s.expires_at > now);

        // Constant-time scan over all active sessions.
        let mut found_idx: Option<usize> = None;
        for (idx, session) in sessions.iter().enumerate() {
            if bool::from(session.token.ct_eq(&decoded)) {
                found_idx = Some(idx);
            }
        }
        let idx = found_idx.ok_or(PreviewLookupError::Expired)?;
        let session = &mut sessions[idx];
        if session.in_flight {
            return Err(PreviewLookupError::InProgress);
        }

        let mut leased = Vec::with_capacity(keys.len());
        for &key in keys {
            if let Some(cand) = session.candidates.iter().find(|c| c.key == key) {
                leased.push(LeasedCandidate {
                    key: cand.key,
                    name: cand.item.name.clone(),
                    has_streams: cand.item.has_streams,
                    url: cand.url.clone(),
                    imported_addon_id: cand.imported_addon_id.clone(),
                });
            }
        }
        session.in_flight = true;
        Ok((
            PreviewLeaseGuard {
                store: Arc::clone(self),
                token: decoded,
            },
            leased,
        ))
    }

    /// Record committed keys and immediately drop their secret `AddonUrl`s
    /// from the session.
    pub fn mark_imported(&self, import_id: &str, committed: &[(u32, String)]) {
        let Some(decoded) = decode_token_hex(import_id) else {
            return;
        };
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions
            .iter_mut()
            .find(|s| bool::from(s.token.ct_eq(&decoded)))
        {
            for (key, addon_id) in committed {
                if let Some(cand) = session.candidates.iter_mut().find(|c| c.key == *key) {
                    cand.imported_addon_id = Some(addon_id.clone());
                    cand.url = None;
                }
            }
        }
    }
}

fn decode_token_hex(token: &str) -> Option<[u8; 32]> {
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&token[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hydra_item(
        url: &str,
        name: &str,
        enabled: bool,
        has_streams: bool,
        has_subtitles: bool,
    ) -> HydraAddon {
        HydraAddon {
            transport_url: url.into(),
            name: Some(name.into()),
            enabled,
            has_streams,
            has_subtitles,
        }
    }

    #[test]
    fn planner_filters_dedups_detects_overlap_and_caps_selection() {
        let mut existing = BTreeMap::new();
        existing.insert(
            "existing-aio".into(),
            AddonSecret {
                url: "https://aio.example.com/cfg-1".into(),
                name: Some("Existing AIO".into()),
                ..Default::default()
            },
        );
        let plugins = HashSet::from(["torrentio".to_string()]);
        let collection = HydraCollection {
            addons: vec![
                hydra_item(
                    "https://v3-cinemeta.strem.io/manifest.json",
                    "Cinemeta",
                    true,
                    false,
                    false,
                ),
                hydra_item(
                    "https://aio.example.com/cfg-1/manifest.json",
                    "Duplicate Existing",
                    true,
                    true,
                    false,
                ),
                hydra_item(
                    "https://aio.example.com/cfg-2/manifest.json",
                    "Second AIO",
                    true,
                    true,
                    false,
                ),
                hydra_item(
                    "https://torrentio.strem.fun/secretcfg/manifest.json",
                    "Torrentio RD",
                    true,
                    true,
                    false,
                ),
                hydra_item(
                    "https://torrentio.strem.fun/secretcfg/manifest.json",
                    "Torrentio Duplicate",
                    true,
                    true,
                    false,
                ),
                hydra_item(
                    "http://192.168.1.50:8000/cfg/manifest.json",
                    "LAN Comet",
                    true,
                    true,
                    false,
                ),
                hydra_item(
                    "https://subs.example.com/cfg/manifest.json",
                    "OpenSubs",
                    false,
                    false,
                    true,
                ),
            ],
            total_remote: 7,
            truncated: false,
        };

        let plan =
            plan_aiomanager_preview(&collection, &existing, &plugins, true, NetworkScope::Public);
        assert_eq!(plan.remaining_slots, MAX_ADDONS - 1);
        assert_eq!(
            plan.candidates[0].item.skip_reason,
            Some(AioManagerImportSkipReason::UnsupportedResources)
        );
        assert!(!plan.candidates[0].item.importable);

        assert_eq!(
            plan.candidates[1].item.skip_reason,
            Some(AioManagerImportSkipReason::AlreadyConfigured)
        );
        assert_eq!(
            plan.candidates[1].item.existing_addon_id.as_deref(),
            Some("existing-aio")
        );

        // Same origin, different path -> importable but unselected by default with similar hint.
        assert!(plan.candidates[2].item.importable);
        assert!(!plan.candidates[2].item.default_selected);
        assert_eq!(
            plan.candidates[2].item.similar_existing_id.as_deref(),
            Some("existing-aio")
        );

        // Overlaps loaded torrentio plugin, still default_selected and importable.
        assert!(plan.candidates[3].item.importable);
        assert!(plan.candidates[3].item.default_selected);
        assert_eq!(
            plan.candidates[3].item.overlaps_plugin.as_deref(),
            Some("torrentio")
        );
        assert_eq!(
            plan.candidates[3].item.suggested_id.as_deref(),
            Some("torrentio-rd")
        );

        // Duplicate within Hydra response.
        assert_eq!(
            plan.candidates[4].item.skip_reason,
            Some(AioManagerImportSkipReason::DuplicateInSource)
        );

        // Private LAN addon rejected under Public scope with PrivateNetworkRequired.
        assert_eq!(
            plan.candidates[5].item.skip_reason,
            Some(AioManagerImportSkipReason::PrivateNetworkRequired)
        );
        assert_eq!(
            plan.candidates[5].item.origin.as_deref(),
            Some("http://192.168.1.50:8000")
        );

        // Disabled subtitle addon is importable if user opts in, unselected by default.
        assert!(plan.candidates[6].item.importable);
        assert!(!plan.candidates[6].item.default_selected);
        assert_eq!(
            plan.candidates[6].item.skip_reason,
            Some(AioManagerImportSkipReason::Disabled)
        );

        // Under CLI PrivateOptIn, LAN addon gets needs_private_network = true while public gets false.
        let cli_plan = plan_aiomanager_preview(
            &collection,
            &existing,
            &plugins,
            true,
            NetworkScope::PrivateOptIn,
        );
        assert!(cli_plan.candidates[3].item.importable);
        assert!(!cli_plan.candidates[3].needs_private_network);
        assert!(cli_plan.candidates[5].item.importable);
        assert!(cli_plan.candidates[5].needs_private_network);
    }
}
