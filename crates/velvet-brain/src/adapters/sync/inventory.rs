//! The effective inventory is empty while a server is unreachable, even
//! though the last successful crawl stays in the database for recovery.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, atomic::Ordering};

use super::*;
use crate::{adapters::AdapterRuntime, local::InventoryChanges};

/// One fingerprint per media ID, independent of crawl order. Avoid keeping
/// a second copy of the server's metadata, paths or watch state in memory.
#[derive(Default)]
pub(crate) struct Snapshot(HashMap<String, u64>);

impl Snapshot {
    fn from_updates(updates: &[AdapterItemUpdate]) -> Self {
        let mut snapshot = Self::default();
        for update in updates {
            let item = &update.item;
            let mut identity = DefaultHasher::new();
            (
                &item.item_uid,
                &item.media_kind,
                item.work_id,
                item.tmdb_id,
                &item.imdb_id,
                item.match_state,
            )
                .hash(&mut identity);
            for u in &update.units {
                (u.season, u.episode, u.abs_episode).hash(&mut identity);
            }
            let mut fingerprint = 0_u64;
            for entry in &update.variants {
                let mut h = identity.clone();
                let v = &entry.variant;
                (&v.variant_uid, &v.revision, &v.filename, v.size_bytes).hash(&mut h);
                for s in &entry.sidecars {
                    (&s.lang, s.forced, &s.revision).hash(&mut h);
                }
                fingerprint = fingerprint.wrapping_add(h.finish());
            }
            if !update.variants.is_empty() {
                for key in InventoryChanges::adapter_keys(item) {
                    let total = snapshot.0.entry(key).or_default();
                    *total = total.wrapping_add(fingerprint);
                }
            }
        }
        snapshot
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

pub(super) struct Publication<'a> {
    state: &'a BrainState,
    id: &'a str,
    pub(super) runtime: Arc<AdapterRuntime>,
    generation: u64,
    previous: Option<Arc<Snapshot>>,
    pub(super) revisions: HashMap<(String, String), String>,
}

impl<'a> Publication<'a> {
    pub(super) async fn begin(state: &'a BrainState, id: &'a str) -> Result<Self, AdapterError> {
        let runtime = state
            .adapters
            .enabled_runtime(id)
            .ok_or(AdapterError::InvalidUrl(
                "adapter is not configured or is disabled",
            ))?;
        let generation = runtime.generation.load(Ordering::Acquire);
        let available = state
            .db
            .adapter_scope(id)
            .await
            .map_err(|_| AdapterError::InvalidResponse)?
            .is_some_and(|s| s.status == "ok" && s.scope_key == runtime.scope_key);
        let previous = if available {
            runtime
                .inventory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            Some(Arc::default())
        };
        let revisions = if previous.is_none() || runtime.secret.kind == AdapterKind::Webdav {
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
            runtime,
            generation,
            previous,
            revisions,
        })
    }

    pub(super) fn live(&self) -> bool {
        self.state
            .adapters
            .is_generation_live(self.id, self.generation)
    }

    async fn changes(
        &mut self,
        updates: &[AdapterItemUpdate],
        next: &Snapshot,
    ) -> Result<InventoryChanges> {
        if let Some(previous) = &self.previous {
            return Ok(previous.changes(next));
        }
        // First crawl after restart. Reuse the scoped revision index and
        // read old owners only for the changed or disappeared variants.
        let mut changes = InventoryChanges::default();
        for update in updates {
            for entry in &update.variants {
                let v = &entry.variant;
                let key = (v.locator_kind.clone(), v.locator_value.clone());
                if self.revisions.get(&key) == Some(&v.revision) {
                    self.revisions.remove(&key);
                } else {
                    changes.extend(InventoryChanges::adapter_keys(&update.item));
                }
            }
        }
        for (kind, value) in self.revisions.keys() {
            let uid = self.state.adapters.mint_variant_uid(self.id, kind, value);
            if let Some(row) = self.state.db.adapter_variant(&uid).await? {
                changes.extend(InventoryChanges::adapter_keys(&row.item));
            }
        }
        Ok(changes)
    }

    async fn committed(self, next: Snapshot, changes: InventoryChanges) {
        *self
            .runtime
            .inventory
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(next));
        changes.refresh(self.state).await;
    }

    pub(super) async fn failure(mut self, status: &str, message: &str) {
        let next = Snapshot::default();
        let changes = self.changes(&[], &next).await;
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
            && let Ok(changes) = changes
        {
            self.committed(next, changes).await;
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
        let next = Snapshot::from_updates(updates);
        let changes = self
            .changes(updates, &next)
            .await
            .map_err(|_| AdapterError::InvalidResponse)?;
        if !self.live() {
            return Err(AdapterError::ServerMismatch);
        }
        self.state
            .db
            .publish_adapter_sync(scope, updates, items, variants, true)
            .await
            .map_err(|_| AdapterError::InvalidResponse)?;
        self.committed(next, changes).await;
        Ok(())
    }
}
