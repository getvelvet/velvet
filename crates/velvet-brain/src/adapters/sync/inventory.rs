//! The effective inventory is empty while a server is unreachable, even
//! though the last successful crawl stays in the database for recovery.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::*;
use crate::{adapters::AdapterRuntime, local::InventoryChanges};
use velvet_db::adapters::AdapterFileIdentity;

/// One fingerprint per media ID, independent of crawl order. Avoid keeping
/// a second copy of the server's metadata, paths or watch state in memory.
#[derive(Default, Eq, PartialEq)]
pub(crate) struct Snapshot(HashMap<String, u64>);

impl Snapshot {
    fn add(&mut self, file: AdapterFileIdentity<'_>) {
        let mut hasher = DefaultHasher::new();
        file.hash(&mut hasher);
        let fingerprint = hasher.finish();
        for key in InventoryChanges::adapter_keys(&file) {
            let total = self.0.entry(key).or_default();
            *total = total.wrapping_add(fingerprint);
        }
    }

    fn changes(&self, next: &Self) -> InventoryChanges {
        let mut changes = InventoryChanges::default();
        for (a, b) in [(&self.0, &next.0), (&next.0, &self.0)] {
            changes.extend(
                a.iter()
                    .filter(|(k, v)| b.get(*k) != Some(*v))
                    .map(|(k, _)| k.clone()),
            );
        }
        changes
    }
}

/// Which configuration the stored inventory was indexed with.
fn config_key(id: &str) -> String {
    format!("adapter:{id}:synced-config")
}

pub(super) struct Publication<'a> {
    state: &'a BrainState,
    id: &'a str,
    trigger: Trigger,
    /// The catalog is being offered from a sync of this very server.
    available: bool,
    /// It was indexed with the very configuration that is in use now. A new
    /// token can belong to an account that may see less.
    same_config: bool,
    /// The server it was indexed from.
    server_id: Option<String>,
    /// This sync reached some other server, even if it got no further.
    strayed: bool,
    published: Option<Arc<CatalogIdentity>>,
    pub(super) runtime: Arc<AdapterRuntime>,
    generation: u64,
    previous: Arc<Snapshot>,
    pub(super) catalog: Option<CatalogIdentity>,
    pub(super) revisions: HashMap<(String, String), String>,
}

impl<'a> Publication<'a> {
    pub(super) async fn begin(
        state: &'a BrainState,
        id: &'a str,
        trigger: Trigger,
    ) -> Result<Self, AdapterError> {
        let runtime = state
            .adapters
            .enabled_runtime(id)
            .ok_or(AdapterError::InvalidUrl(
                "adapter is not configured or is disabled",
            ))?;
        let generation = runtime.generation.load(Ordering::Acquire);
        let published = runtime.retry().published.clone();
        let scope = state
            .db
            .adapter_scope(id)
            .await
            .map_err(|_| AdapterError::InvalidResponse)?
            .filter(|s| s.scope_key == runtime.scope_key);
        let available = scope.as_ref().is_some_and(|s| s.status == "ok");
        // In the database, since credentials can also change while the Brain
        // is off.
        let same_config = state
            .db
            .kv_get(&config_key(id))
            .await
            .is_ok_and(|mark| mark == Some(state.adapters.config_mark(&runtime)));
        let previous = if available {
            runtime
                .inventory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            Some(Arc::default())
        };
        let previous = match previous {
            Some(snapshot) => snapshot,
            None => {
                // A catalog correction can reassign the same bytes to another
                // episode or title while the Brain is offline.
                let mut snapshot = Snapshot::default();
                state
                    .db
                    .visit_adapter_inventory(id, |file| snapshot.add(file))
                    .await
                    .map_err(|_| AdapterError::InvalidResponse)?;
                Arc::new(snapshot)
            }
        };
        let revisions = if runtime.secret.kind == AdapterKind::Webdav {
            state
                .db
                .adapter_variant_revisions(id)
                .await
                .map_err(|_| AdapterError::InvalidResponse)?
        } else {
            HashMap::new()
        };
        Ok(Self {
            state,
            id,
            trigger,
            available,
            same_config,
            server_id: scope
                .and_then(|s| s.server_id)
                .filter(|id| !id.trim().is_empty()),
            strayed: false,
            published,
            runtime,
            generation,
            previous,
            catalog: None,
            revisions,
        })
    }

    pub(super) async fn probe_server(
        &mut self,
        device_id: &str,
    ) -> Result<AdapterProbeResult, AdapterError> {
        let strayed = AtomicBool::new(false);
        let probe = self
            .runtime
            .probe_current(
                &self.state.adapters.http,
                device_id,
                self.generation,
                self.trigger,
                |server| {
                    let server = server.filter(|id| !id.trim().is_empty());
                    if server != self.server_id.as_deref() {
                        strayed.store(true, Ordering::Relaxed);
                    }
                },
            )
            .await;
        // The next request can fail before the probe has a result.
        self.strayed = strayed.into_inner();
        let probe = probe?;
        self.catalog = CatalogIdentity::from_probe(self.runtime.secret.kind, &probe);
        Ok(probe)
    }

    pub(super) fn live(&self) -> bool {
        self.state
            .adapters
            .is_generation_live(self.id, self.generation)
    }

    async fn committed(self, next: Arc<Snapshot>) {
        *self
            .runtime
            .inventory
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&next));
        if self.previous != next {
            // A reassignment can also affect a cached result that never
            // mentioned this server. Make overlapping resolves gather again.
            self.state.prefetch.clear_resolve_cache();
            self.previous.changes(&next).refresh(self.state).await;
        }
    }

    /// Nothing seen in this sync says the catalog belongs to another server
    /// or account than the one it was indexed from.
    fn same_catalog(&self) -> bool {
        if !self.same_config || self.strayed {
            return false;
        }
        if let Some(before) = &self.published {
            return self
                .runtime
                .retry()
                .published
                .as_ref()
                .is_some_and(|now| Arc::ptr_eq(now, before))
                && self.catalog.as_ref().is_none_or(|c| c == before.as_ref());
        }
        // Since a restart only the database knows the server.
        match (&self.catalog, &self.server_id) {
            (Some(CatalogIdentity::Server { id, .. }), Some(before)) => id == before,
            _ => true,
        }
    }

    /// `transient`: the crawl may well succeed the next time.
    pub(super) async fn failure(
        self,
        status: &str,
        message: &str,
        error: &AdapterError,
        transient: bool,
    ) {
        // Nobody asked for a background sync, so a dropped packet during one
        // must not take a working library away, or the copies offered for a
        // manual try since an earlier failure. Health and the receipt show
        // this one, and the scheduler tries again.
        if self.trigger == Trigger::Background
            && transient
            && (self.available || self.runtime.can_retry())
            && self.live()
            && self.same_catalog()
        {
            return;
        }
        // An identity, configuration or reachability failure revokes a prior
        // opportunity to retry. Later failed scans cannot bring it back.
        let identity = self.catalog.as_ref().filter(|_| {
            matches!(
                error,
                AdapterError::TooLarge | AdapterError::Status(500..=599)
            )
        });
        self.runtime.verify_retry(self.generation, identity);
        let lock = self.state.adapters.publish_lock(self.id);
        let _guard = lock.lock().await;
        if self.live()
            && self
                .state
                .db
                .record_adapter_sync_failure(
                    self.id,
                    self.runtime.secret.kind.as_str(),
                    status,
                    message,
                )
                .await
                .is_ok()
        {
            {
                let mut retry = self.runtime.retry();
                if self.runtime.generation.load(Ordering::Acquire) == self.generation {
                    retry.available = retry.published.is_some();
                }
            }
            self.committed(Arc::default()).await;
        }
    }

    /// Caller holds the server's publish lock through the watch imports.
    pub(super) async fn success(
        mut self,
        scope: &AdapterScope,
        updates: &[AdapterItemUpdate],
        items: &HashSet<String>,
        variants: &HashSet<String>,
    ) -> Result<(), AdapterError> {
        if !self.live() {
            return Err(AdapterError::ServerMismatch);
        }
        let mut next = Snapshot::default();
        // Recovery starts from an empty effective inventory even if the
        // server returns exactly the rows retained through an outage.
        let can_reuse = !self.previous.0.is_empty();
        let rebuilt = self
            .state
            .db
            .publish_adapter_inventory(scope, updates, items, variants, can_reuse, |file| {
                next.add(file)
            })
            .await
            .map_err(|_| AdapterError::InvalidResponse)?;
        if !self.same_config
            && let Err(error) = self
                .state
                .db
                .kv_set(
                    &config_key(self.id),
                    &self.state.adapters.config_mark(&self.runtime),
                )
                .await
        {
            tracing::debug!(adapter = %self.id, %error, "could not note the synced configuration");
        }
        let next = if rebuilt {
            Arc::new(next)
        } else {
            Arc::clone(&self.previous)
        };
        *self
            .runtime
            .synced
            .lock()
            .unwrap_or_else(|e| e.into_inner()) =
            Some((self.generation, tokio::time::Instant::now()));
        *self.runtime.retry() = ManualRetry {
            published: self
                .catalog
                .take()
                .filter(|_| !next.0.is_empty())
                .map(Arc::new),
            available: false,
        };
        self.committed(next).await;
        Ok(())
    }
}
