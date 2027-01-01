//! Public Foundation 1 API on [`VelvetDb`]: works, aliases and resolution,
//! titles and local search, tags, the typed graph, and watch receipts.

use std::collections::{HashMap, HashSet};

use crate::sqlite::{Connection, Value as TursoValue};
use anyhow::{Context, Result, anyhow, bail, ensure};
use velvet_proto::{
    EdgeKind, EdgeNodeKind, EntityAlias, EntityEdge, EntityKind, MediaKind, TitleKind, UnitKind,
    WatchCut, WatchProgress, WatchReceipt, WorkDomain, WorkRecord, WorkTag, WorkTitle,
};

use super::text::{self, title_tokens};
#[cfg(test)]
use super::text::{TitleForm, prefix_successor, query_terms, strip_article, whole_title_token};
use super::*;
use crate::{canonical_history_key, read};

/// Most titles one work holds before evidence imports stop adding new
/// ones (existing titles still update): bounds the table and an import.
pub(crate) const MAX_WORK_TITLES: usize = 64;
/// Most tag rows one work may hold for an evidence import to replace its
/// tags: a replacement reads at most this many (+1) and is all-or-nothing.
pub(crate) const MAX_WORK_TAG_ROWS: usize = 512;
/// Most aliases a scrape reads for a work or an external id (more is
/// withheld as ambiguous rather than read whole).
pub(crate) const MAX_WORK_ALIASES: usize = 64;
/// Bounded statements, shared with the plan tests.
pub(crate) const IMPORT_TITLE_COUNT_SQL: &str =
    "SELECT 1 FROM work_titles WHERE work_id = ?1 LIMIT ?2";
pub(crate) const ALIAS_IDENTITY_SQL: &str = "SELECT COALESCE(span_json, '') FROM entity_aliases \
     INDEXED BY idx_entity_aliases_identity \
     WHERE namespace = ?1 AND entity_kind = ?2 AND external_id = ?3 AND work_id = ?4 LIMIT ?5";
pub(crate) const EXTERNAL_ALIAS_PROBE_SQL: &str = "SELECT alias_id, namespace, entity_kind, external_id, work_id, \
     span_json, confidence, provenance, state, updated_at FROM entity_aliases INDEXED BY idx_entity_aliases_lookup \
     WHERE namespace = ?1 AND entity_kind = ?2 AND external_id = ?3 LIMIT ?4";
pub(crate) const WORK_TOKEN_PROBE_SQL: &str = "SELECT 1 FROM work_title_tokens INDEXED BY idx_work_title_tokens_work WHERE work_id = ?1 LIMIT ?2";
/// Most token rows a work may hold for an import to rebuild its token index.
pub(crate) const MAX_WORK_TOKENS: usize = 4096;
pub(crate) const SCRAPE_ALIASES_SQL: &str = "SELECT alias_id, namespace, entity_kind, external_id, work_id, \
     span_json, confidence, provenance, state, updated_at FROM entity_aliases \
     INDEXED BY idx_entity_aliases_work WHERE work_id = ?1 LIMIT ?2";
pub(crate) const IMPORT_TITLE_ROW_SQL: &str = "SELECT lang, norm_title FROM work_titles WHERE work_id = ?1 AND title_kind = ?2 AND title = ?3";
pub(crate) const IMPORT_TAG_SCAN_SQL: &str =
    "SELECT tag_slug FROM work_tags WHERE work_id = ?1 ORDER BY tag_slug LIMIT ?2";

/// One spelling per span meaning: empty is no span, and the documented
/// default `work_ep_start = 1` is stored (and compared) as omitted.
pub(crate) fn canonical_span(span: Option<AliasSpan>) -> Option<AliasSpan> {
    let mut span = span.filter(|s| !s.is_empty())?;
    if span.work_ep_start == Some(1) {
        span.work_ep_start = None;
    }
    Some(span)
}

impl VelvetDb {
    /// The bounds above, for the importer's tests.
    #[cfg(test)]
    pub(crate) const MAX_WORK_TITLES: usize = MAX_WORK_TITLES;
    #[cfg(test)]
    pub(crate) const MAX_WORK_TAG_ROWS: usize = MAX_WORK_TAG_ROWS;
    #[cfg(test)]
    pub(crate) const MAX_WORK_ALIASES: usize = MAX_WORK_ALIASES;
    #[cfg(test)]
    pub(crate) const MAX_WORK_TOKENS: usize = MAX_WORK_TOKENS;
    /// `(sql, parameter count, expected index search)` of every bounded
    /// import and scrape read, for the plan tests.
    #[cfg(test)]
    pub(crate) const BOUNDED_READS: [(&'static str, &'static str); 7] = [
        (
            EXTERNAL_ALIAS_PROBE_SQL,
            "idx_entity_aliases_lookup (namespace=? AND entity_kind=? AND external_id=?)",
        ),
        (
            WORK_TOKEN_PROBE_SQL,
            "idx_work_title_tokens_work (work_id=?)",
        ),
        (
            IMPORT_TITLE_COUNT_SQL,
            "sqlite_autoindex_work_titles_1 (work_id=?)",
        ),
        (
            IMPORT_TITLE_ROW_SQL,
            "sqlite_autoindex_work_titles_1 (work_id=? AND title_kind=? AND title=?)",
        ),
        (
            IMPORT_TAG_SCAN_SQL,
            "sqlite_autoindex_work_tags_1 (work_id=?)",
        ),
        (SCRAPE_ALIASES_SQL, "idx_entity_aliases_work (work_id=?)"),
        (
            ALIAS_IDENTITY_SQL,
            "idx_entity_aliases_identity (namespace=? AND entity_kind=? AND external_id=? AND work_id=?",
        ),
    ];

    pub(crate) fn canonical_alias_span(span: Option<AliasSpan>) -> Option<AliasSpan> {
        canonical_span(span)
    }

    /// [`Self::resolve_work`] for the play path's scrape ids, bounded: an
    /// external id carried by more than [`MAX_WORK_ALIASES`] aliases is not
    /// resolved (`None`) rather than read and sorted whole.
    pub async fn scrape_resolve_work(
        &self,
        namespace: &str,
        entity_kind: &str,
        external_id: &str,
        hint: Option<EpisodeHint>,
    ) -> Result<Option<Resolution>> {
        Ok(self
            .scrape_aliases_for_external(namespace, entity_kind, external_id)
            .await?
            .map(|candidates| choose_alias(candidates, hint)))
    }

    /// One bounded probe for a whole season. Callers validating an episode
    /// range must see competing spans without issuing a query per episode.
    pub async fn scrape_aliases_for_external(
        &self,
        namespace: &str,
        entity_kind: &str,
        external_id: &str,
    ) -> Result<Option<Vec<EntityAlias>>> {
        // Probe exactly the key the resolution below reads.
        let external_id = if namespace == "imdb" {
            external_id.trim().to_ascii_lowercase()
        } else {
            external_id.trim().to_string()
        };
        let external_id = external_id.as_str();
        // One capped, indexed read: the rows resolution ranks are exactly
        // the rows counted (ordered here, by id, as `resolve_work` reads them).
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .prepare_cached(EXTERNAL_ALIAS_PROBE_SQL)
            .await?
            .query(vec![
                text(namespace),
                text(entity_kind),
                text(external_id),
                int((MAX_WORK_ALIASES + 1) as i64),
            ])
            .await?;
        let mut seen = 0usize;
        let mut candidates = Vec::new();
        while let Some(row) = rows.next().await? {
            seen += 1;
            candidates.extend(decode_alias(&row)?);
        }
        if seen > MAX_WORK_ALIASES {
            return Ok(None);
        }
        candidates.sort_by_key(|a| a.alias_id);
        Ok(Some(candidates))
    }

    /// Aliases a work holds, at most [`MAX_WORK_ALIASES`] of them read by
    /// an index seek: `None` when it holds more (a scrape then withholds the
    /// ids, which can no longer be told apart from noise).
    pub async fn scrape_aliases_for_work(&self, work_id: i64) -> Result<Option<Vec<EntityAlias>>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .prepare_cached(SCRAPE_ALIASES_SQL)
            .await?
            .query((work_id, (MAX_WORK_ALIASES + 1) as i64))
            .await?;
        let mut out = Vec::new();
        let mut seen = 0usize;
        while let Some(row) = rows.next().await? {
            seen += 1;
            out.extend(decode_alias(&row)?);
        }
        Ok((seen <= MAX_WORK_ALIASES).then_some(out))
    }
}

/// How a spine work's units are enumerated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Numbering {
    /// Watched in one sitting: a single `film` unit.
    Single,
    /// Work-relative `1..=episode_count` (cours, OVAs, ONAs, ...).
    Relative(u32),
    /// Known only from receipts; `seasonal` for TMDb-style `series` works.
    Derived { seasonal: bool },
}

fn numbering_of(work: &WorkRecord) -> Numbering {
    let count = work.episode_count;
    if work.entity_kind == EntityKind::Series {
        return Numbering::Derived { seasonal: true };
    }
    if work.entity_kind.is_single_unit_by_default() && count.is_none_or(|c| c <= 1) {
        return Numbering::Single;
    }
    match count {
        Some(n) if n >= 1 => Numbering::Relative(n),
        _ => Numbering::Derived { seasonal: false },
    }
}

impl VelvetDb {
    /// Run `body` in an IMMEDIATE transaction; commit, then publish the
    /// returned index changes. Rolls back on error.
    async fn in_write_tx<T>(
        &self,
        conn: &crate::WriteConn,
        context: &'static str,
        result: impl std::future::Future<Output = Result<(T, PendingIndex)>>,
    ) -> Result<T> {
        conn.execute("BEGIN IMMEDIATE", ())
            .await
            .with_context(|| format!("{context}: BEGIN failed"))?;
        match result.await {
            Ok((value, pending)) => {
                self.commit_and_publish(conn, context, || pending.publish(&self.cache))
                    .await?;
                Ok(value)
            }
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                Err(err)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Works
    // -----------------------------------------------------------------------

    /// Create a canonical work and index its canonical title. `work_id` and
    /// `updated_at` are assigned; an empty `sort_title` is derived.
    pub async fn create_work(&self, work: &WorkRecord) -> Result<i64> {
        validate_work(work)?;
        validate_title_length(&work.canonical_title)?;
        let mut record = work.clone();
        record.sort_title = normalized_sort_title(&record);
        let conn = self.lock_write_conn().await?;
        self.in_write_tx(&conn, "create work", async {
            let mut ids = WorkIdAllocator::load(&conn).await?;
            let work_id = ids.next_id();
            insert_works_with_ids(&conn, vec![work_params(Some(work_id), &record, &now_ts())?])
                .await?;
            ids.persist(&conn).await?;
            reindex_tokens(&conn, work_id).await?;
            Ok((work_id, PendingIndex::default()))
        })
        .await
    }

    /// Replace a work's fields (by `work_id`). Returns `false` when absent.
    pub async fn update_work(&self, work: &WorkRecord) -> Result<bool> {
        validate_work(work)?;
        ensure!(work.work_id > 0, "update_work needs a work_id");
        let conn = self.lock_write_conn().await?;
        let legacy_key = read(&self.cache.works)
            .key_of(work.work_id)
            .map(str::to_string);
        // Every check reads the stored row inside the write transaction, so
        // no other connection can change it between check and write.
        self.in_write_tx(&conn, "update work", async {
            let Some(stored) = fetch_work(&conn, work.work_id).await? else {
                return Ok((false, PendingIndex::default()));
            };
            if work.canonical_title != stored.canonical_title {
                validate_title_length(&work.canonical_title)?;
            }
            let mut record = work.clone();
            // A sort title still derived from the old canonical title follows a
            // rename; a custom one is kept (normalized).
            if normalize_title(&record.sort_title) == sort_title_for(&stored.canonical_title) {
                record.sort_title.clear();
            }
            record.sort_title = normalized_sort_title(&record);
            // Franchise membership edges must stay valid across a kind change.
            if stored.entity_kind != record.entity_kind {
                let id = record.work_id.to_string();
                if stored.entity_kind == EntityKind::Franchise {
                    let members = edges_conn(
                        &conn,
                        Side::Dst,
                        EdgeNodeKind::Work,
                        std::slice::from_ref(&id),
                        &[EdgeKind::PartOfFranchise],
                    )
                    .await?;
                    ensure!(
                        members.is_empty(),
                        "work {id} still has franchise members; detach them before changing its kind"
                    );
                }
                if record.entity_kind == EntityKind::Franchise {
                    let parents = edges_conn(
                        &conn,
                        Side::Src,
                        EdgeNodeKind::Work,
                        std::slice::from_ref(&id),
                        &[EdgeKind::PartOfFranchise],
                    )
                    .await?;
                    ensure!(
                        parents.is_empty(),
                        "work {id} is part of a franchise and cannot become one"
                    );
                }
            }
            let params = work_params(Some(record.work_id), &record, &now_ts())?;
            let changed = conn
                .execute(
                    "UPDATE works SET entity_kind = ?2, domain = ?3, canonical_title = ?4, sort_title = ?5, \
                     year = ?6, runtime_mins = ?7, episode_count = ?8, original_lang = ?9, status = ?10, \
                     poster_url = ?11, backdrop_url = ?12, overview = ?13, metadata_json = ?14, updated_at = ?15 \
                     WHERE work_id = ?1",
                    params,
                )
                .await
                .context("failed to update work")?;
            let mut pending = PendingIndex::default();
            if changed > 0 {
                reindex_tokens(&conn, record.work_id).await?;
                if let Some(key) = legacy_key {
                    pending.set(key, LegacyWork { work_id: record.work_id, domain: record.domain });
                }
            }
            Ok((changed > 0, pending))
        })
        .await
    }

    /// Reserve legacy title keys for a domain (replacing any earlier
    /// reservation): a work watch history creates for one of these keys is
    /// created in that domain. Memory only; pair it with
    /// [`Self::claim_works_for_domain`] for works that already exist.
    pub fn reserve_legacy_domains(&self, keys: impl IntoIterator<Item = (String, WorkDomain)>) {
        *crate::write(&self.cache.reserved_domains) = keys.into_iter().collect();
    }

    /// Move every work that carries one of `aliases` (`namespace`,
    /// `entity_kind`, `external_id`, e.g. `("tmdb", "tv", "1234")` or
    /// `("legacy", "work", "show:1234")`) into `domain`, in one transaction.
    /// Works already there are untouched (a consistent graph writes
    /// nothing). Returns how many works moved.
    pub async fn claim_works_for_domain(
        &self,
        domain: WorkDomain,
        aliases: &[(String, String, String)],
    ) -> Result<usize> {
        if aliases.is_empty() {
            return Ok(0);
        }
        let conn = self.lock_write_conn().await?;
        let mut work_ids: Vec<i64> = Vec::new();
        let mut groups: HashMap<(&str, &str), Vec<&str>> = HashMap::new();
        for (namespace, kind, external_id) in aliases {
            groups
                .entry((namespace, kind))
                .or_default()
                .push(external_id);
        }
        for ((namespace, kind), exts) in groups {
            for chunk in exts.chunks(IN_CHUNK) {
                let mut params = vec![
                    TursoValue::Text(namespace.to_string()),
                    TursoValue::Text(kind.to_string()),
                    TursoValue::Text(domain.as_str().to_string()),
                ];
                params.extend(chunk.iter().map(|e| TursoValue::Text(e.to_string())));
                let sql = format!(
                    "SELECT DISTINCT a.work_id FROM entity_aliases a JOIN works w ON w.work_id = a.work_id \
                     WHERE a.namespace = ?1 AND a.entity_kind = ?2 AND w.domain != ?3 AND a.external_id {}",
                    padded_in(4, chunk.len(), &mut params)
                );
                let mut rows = conn
                    .prepare_cached(&sql)
                    .await?
                    .query(params)
                    .await
                    .context("failed to find works to claim")?;
                while let Some(row) = rows.next().await? {
                    work_ids.push(col_i64(&row, 0)?);
                }
            }
        }
        work_ids.sort_unstable();
        work_ids.dedup();
        if work_ids.is_empty() {
            return Ok(0);
        }
        let legacy: Vec<(String, i64)> = {
            let index = read(&self.cache.works);
            work_ids
                .iter()
                .filter_map(|&id| index.key_of(id).map(|key| (key.to_string(), id)))
                .collect()
        };
        self.in_write_tx(&conn, "claim works for domain", async {
            let now = now_ts();
            let mut moved = 0;
            for &work_id in &work_ids {
                moved += conn
                    .prepare_cached("UPDATE works SET domain = ?2, updated_at = ?3 WHERE work_id = ?1 AND domain != ?2")
                    .await?
                    .execute((work_id, domain.as_str().to_string(), now.clone()))
                    .await
                    .context("failed to claim work for domain")? as usize;
            }
            let mut pending = PendingIndex::default();
            for (key, work_id) in legacy {
                pending.set(key, LegacyWork { work_id, domain });
            }
            Ok((moved, pending))
        })
        .await
    }

    pub async fn get_work(&self, work_id: i64) -> Result<Option<WorkRecord>> {
        let conn = self.lock_conn().await?;
        fetch_work(&conn, work_id).await
    }

    /// Works in input order; unknown ids are skipped.
    pub async fn get_works(&self, ids: &[i64]) -> Result<Vec<WorkRecord>> {
        let conn = self.lock_conn().await?;
        let map = fetch_works(&conn, ids).await?;
        Ok(ids.iter().filter_map(|id| map.get(id).cloned()).collect())
    }

    /// Delete a work with its aliases, titles, tokens, tags, receipts, and
    /// every graph edge touching it. Legacy-backed works belong to watch
    /// history and are refused (use `remove_history`).
    pub async fn delete_work(&self, work_id: i64) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        if read(&self.cache.works).key_of(work_id).is_some() {
            bail!("work {work_id} is owned by legacy watch history; remove its history instead");
        }
        self.in_write_tx(&conn, "delete work", async {
            // The cache can be stale for another handle on the same file:
            // the persisted legacy alias is authoritative.
            let mut owned = conn
                .query(
                    "SELECT 1 FROM entity_aliases WHERE namespace = 'legacy' AND work_id = ?1 LIMIT 1",
                    (work_id,),
                )
                .await?;
            let legacy_owned = owned.next().await?.is_some();
            drop(owned);
            ensure!(
                !legacy_owned,
                "work {work_id} is owned by legacy watch history; remove its history instead"
            );
            let id = work_id.to_string();
            // Two indexed deletes (PK prefix, then the dst index) instead of a
            // cross-column OR that could fall back to a scan.
            conn.execute(
                "DELETE FROM entity_edges WHERE src_kind = 'work' AND src_id = ?1",
                (id.clone(),),
            )
            .await?;
            conn.execute(
                "DELETE FROM entity_edges WHERE dst_kind = 'work' AND dst_id = ?1",
                (id,),
            )
            .await?;
            for table in [
                "entity_aliases",
                "work_titles",
                "work_title_tokens",
                "work_tags",
                "watch_receipts",
            ] {
                conn.execute(
                    &format!("DELETE FROM {table} WHERE work_id = ?1"),
                    (work_id,),
                )
                .await?;
            }
            let deleted = conn
                .execute("DELETE FROM works WHERE work_id = ?1", (work_id,))
                .await?;
            let mut pending = PendingIndex::default();
            pending.removed.push(work_id);
            Ok((deleted > 0, pending))
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Aliases & resolution
    // -----------------------------------------------------------------------

    /// Insert or update one alias, idempotent on (namespace, kind, external
    /// id, work, span). A `user` alias is sticky: automated provenance never
    /// overwrites it. Returns the alias id.
    pub async fn upsert_alias(&self, alias: &EntityAlias) -> Result<i64> {
        let conn = self.lock_write_conn().await?;
        Self::upsert_alias_conn(&conn, alias).await
    }

    async fn upsert_alias_conn(conn: &Connection, alias: &EntityAlias) -> Result<i64> {
        validate_vocab("namespace", &alias.namespace)?;
        ensure!(
            alias.namespace != LEGACY_NAMESPACE,
            "the legacy alias namespace is reserved for watch history"
        );
        validate_vocab("alias entity_kind", &alias.entity_kind)?;
        validate_vocab("provenance", &alias.provenance)?;
        // IMDb ids are case-insensitive (`tt…`); resolution lowercases too.
        let external_id = if alias.namespace == "imdb" {
            alias.external_id.trim().to_ascii_lowercase()
        } else {
            alias.external_id.trim().to_string()
        };
        let external_id = external_id.as_str();
        ensure!(
            !external_id.is_empty() && external_id.len() <= 256,
            "external_id must be 1-256 chars"
        );
        ensure!(
            alias.confidence.is_finite() && (0.0..=1.0).contains(&alias.confidence),
            "confidence must be 0..=1"
        );
        let span = alias.span.filter(|s| !s.is_empty());
        if let Some(span) = &span {
            validate_span(span)?;
        }
        let span_key = span.as_ref().map(span_json).unwrap_or_default();
        ensure!(
            fetch_work(conn, alias.work_id).await?.is_some(),
            "work {} does not exist",
            alias.work_id
        );
        let mut rows = conn
            .query(
                "SELECT alias_id, provenance FROM entity_aliases WHERE namespace = ?1 AND entity_kind = ?2 \
                 AND external_id = ?3 AND work_id = ?4 AND COALESCE(span_json, '') = ?5",
                (alias.namespace.clone(), alias.entity_kind.clone(), external_id.to_string(), alias.work_id, span_key.clone()),
            )
            .await?;
        let existing = match rows.next().await? {
            Some(row) => Some((col_i64(&row, 0)?, col_text(&row, 1)?)),
            None => None,
        };
        drop(rows);
        let now = now_ts();
        match existing {
            Some((alias_id, provenance))
                if provenance == USER_PROVENANCE && alias.provenance != USER_PROVENANCE =>
            {
                Ok(alias_id)
            }
            Some((alias_id, _)) => {
                conn.execute(
                    "UPDATE entity_aliases SET confidence = ?2, provenance = ?3, state = ?4, updated_at = ?5 \
                     WHERE alias_id = ?1",
                    (alias_id, alias.confidence, alias.provenance.clone(), alias.state.as_str().to_string(), now),
                )
                .await
                .context("failed to update alias")?;
                Ok(alias_id)
            }
            None => {
                let mut rows = conn
                    .query(
                        "INSERT INTO entity_aliases (namespace, entity_kind, external_id, work_id, span_json, \
                         confidence, provenance, state, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                         RETURNING alias_id",
                        vec![
                            text(alias.namespace.clone()),
                            text(alias.entity_kind.clone()),
                            text(external_id),
                            int(alias.work_id),
                            if span_key.is_empty() { TursoValue::Null } else { text(span_key) },
                            real(alias.confidence),
                            text(alias.provenance.clone()),
                            text(alias.state.as_str()),
                            text(now),
                        ],
                    )
                    .await
                    .context("failed to insert alias")?;
                let row = rows
                    .next()
                    .await?
                    .ok_or_else(|| anyhow!("INSERT returned no alias_id"))?;
                col_i64(&row, 0)
            }
        }
    }

    /// Publish a show's replacement spans in one transaction. Return both
    /// sides of actual changes to confirmed mappings, including works whose
    /// last link was removed. A user-owned alias may block an automated write.
    pub async fn reconcile_anime_crosswalk(
        &self,
        show: u64,
        desired: &[EntityAlias],
    ) -> Result<HashSet<i64>> {
        let id = show.to_string();
        ensure!(
            !desired.is_empty()
                && desired.iter().all(|a| {
                    a.namespace == "tmdb"
                        && a.entity_kind == "tv"
                        && a.external_id == id
                        && a.provenance == "crosswalk"
                        && a.state == AliasState::Confirmed
                }),
            "invalid anime crosswalk"
        );
        self.write_tx("reconcile anime crosswalk", async |conn| {
            let existing = aliases_for_external_conn(conn, "tmdb", "tv", &id).await?;
            if desired.iter().all(|a| a.span.is_none())
                && existing.iter().any(|a| {
                    a.provenance == "crosswalk"
                        && a.state == AliasState::Confirmed
                        && a.span.is_some()
                })
            {
                // An unavailable season listing cannot erase known spans.
                return Ok(HashSet::new());
            }
            let key = |a: &EntityAlias| (a.work_id, canonical_span(a.span));
            let wanted: HashSet<_> = desired.iter().map(key).collect();
            let confirmed = |aliases: &[EntityAlias]| {
                aliases
                    .iter()
                    .filter(|a| a.state == AliasState::Confirmed)
                    .map(key)
                    .collect::<HashSet<_>>()
            };
            let before = confirmed(&existing);
            for alias in desired {
                let mut next = alias.clone();
                if let Some(prior) = existing.iter().find(|a| key(a) == key(alias)) {
                    if prior.provenance == USER_PROVENANCE
                        || (prior.provenance == alias.provenance
                            && prior.state == alias.state
                            && prior.confidence == alias.confidence)
                    {
                        continue;
                    }
                    // Older imports may omit the default work episode offset.
                    // Keep their stored key when refreshing the same mapping.
                    next.span = prior.span;
                }
                Self::upsert_alias_conn(conn, &next).await?;
            }
            for alias in existing.iter().filter(|a| a.provenance == "crosswalk") {
                if !wanted.contains(&key(alias)) {
                    conn.execute(
                        "DELETE FROM entity_aliases WHERE alias_id = ?1",
                        (alias.alias_id,),
                    )
                    .await?;
                }
            }
            let after = confirmed(&aliases_for_external_conn(conn, "tmdb", "tv", &id).await?);
            Ok(before
                .symmetric_difference(&after)
                .map(|&(work, _)| work)
                .collect())
        })
        .await
    }

    pub async fn delete_alias(&self, alias_id: i64) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let n = conn
            .execute(
                "DELETE FROM entity_aliases WHERE alias_id = ?1 AND namespace != 'legacy'",
                (alias_id,),
            )
            .await?;
        Ok(n > 0)
    }

    pub async fn get_aliases_for_work(&self, work_id: i64) -> Result<Vec<EntityAlias>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                &format!("SELECT {ALIAS_COLS} FROM entity_aliases WHERE work_id = ?1 ORDER BY namespace, entity_kind, external_id, alias_id"),
                (work_id,),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.extend(decode_alias(&row)?);
        }
        Ok(out)
    }

    /// Aliases grouped by work, in the same order as `get_aliases_for_work`.
    pub async fn get_aliases_for_works(
        &self,
        work_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<EntityAlias>>> {
        if work_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.lock_conn().await?;
        aliases_for_works_conn(&conn, work_ids).await
    }

    /// Every alias of one external id (all works, all spans, all states).
    pub async fn aliases_for_external(
        &self,
        namespace: &str,
        entity_kind: &str,
        external_id: &str,
    ) -> Result<Vec<EntityAlias>> {
        let conn = self.lock_conn().await?;
        aliases_for_external_conn(&conn, namespace, entity_kind, external_id).await
    }

    /// Batch equivalent of `aliases_for_external`, grouped by normalized ID
    /// with each group in alias-id order.
    pub async fn aliases_for_externals(
        &self,
        namespace: &str,
        entity_kind: &str,
        external_ids: &[&str],
    ) -> Result<HashMap<String, Vec<EntityAlias>>> {
        if external_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.lock_conn().await?;
        aliases_for_externals_conn(&conn, namespace, entity_kind, external_ids).await
    }

    /// Resolve many items onto canonical works with exactly the rules of the
    /// per-item path (TMDb, then IMDb with conflict quarantine, then TVDb,
    /// then a unique exact-title match only when no TMDb/IMDb id is known;
    /// unambiguous confirmed span-less aliases fill missing TMDb/IMDb ids),
    /// holding the connection for at most `IDENTITY_CHUNK` items at a time and
    /// deduplicating every alias and title lookup within a chunk.
    pub async fn resolve_identities(
        &self,
        queries: &[IdentityQuery],
    ) -> Result<Vec<IdentityMatch>> {
        let mut out = Vec::with_capacity(queries.len());
        for chunk in queries.chunks(IDENTITY_CHUNK) {
            let conn = self.lock_conn().await?;
            out.extend(resolve_identity_chunk(&conn, chunk).await?);
        }
        Ok(out)
    }

    /// Resolve an external id to a canonical work. See [`choose_alias`] for
    /// the ranking; ambiguity is reported, never guessed.
    pub async fn resolve_work(
        &self,
        namespace: &str,
        entity_kind: &str,
        external_id: &str,
        hint: Option<EpisodeHint>,
    ) -> Result<Resolution> {
        let conn = self.lock_conn().await?;
        let candidates =
            aliases_for_external_conn(&conn, namespace, entity_kind, external_id).await?;
        Ok(choose_alias(candidates, hint))
    }

    /// [`Self::resolve_work`] reduced to the work id (`None` when unknown or
    /// ambiguous).
    pub async fn resolve_work_id(
        &self,
        namespace: &str,
        entity_kind: &str,
        external_id: &str,
        hint: Option<EpisodeHint>,
    ) -> Result<Option<i64>> {
        Ok(self
            .resolve_work(namespace, entity_kind, external_id, hint)
            .await?
            .work_id())
    }

    /// Resolve a legacy Velvet media id (`movie:123`, `series:456`,
    /// `anime:456`, `tv:456`, bare `456`, or `tt…`). Legacy title keys are
    /// answered from memory; otherwise TMDb/IMDb aliases are consulted. A
    /// bare number that names both a TMDb movie and show is ambiguous.
    pub async fn resolve_legacy_media_id(&self, media_id: &str) -> Result<Option<i64>> {
        let id = media_id.trim();
        if id.is_empty() {
            return Ok(None);
        }
        let key = canonical_history_key(id);
        if let Some(work) = read(&self.cache.works).get(&key) {
            return Ok(Some(work.work_id));
        }
        if let Some(wid) = id
            .strip_prefix("work:")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&n| n > 0)
        {
            let conn = self.lock_conn().await?;
            return Ok(work_shape(&conn, wid).await?.map(|_| wid));
        }
        if let Some(raw) = crate::anilist_raw(id) {
            let conn = self.lock_conn().await?;
            let candidates = aliases_for_external_conn(&conn, "anilist", "anime", raw).await?;
            return Ok(match choose_alias(candidates, None) {
                Resolution::Resolved(r) => Some(r.work_id),
                _ => None,
            });
        }
        let (kinds, raw): (&[&str], &str) = if let Some(raw) = id.strip_prefix("movie:") {
            (&["movie"], raw)
        } else if let Some(raw) = id
            .strip_prefix("series:")
            .or_else(|| id.strip_prefix("anime:"))
            .or_else(|| id.strip_prefix("tv:"))
            .or_else(|| id.strip_prefix("show:"))
        {
            (&["tv"], raw)
        } else {
            (&["movie", "tv"], id)
        };
        let (namespace, external_id) = if is_imdb_id(raw) {
            ("imdb", raw.to_ascii_lowercase())
        } else if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            ("tmdb", raw.to_string())
        } else {
            return Ok(None);
        };
        let conn = self.lock_conn().await?;
        let mut found = Vec::new();
        for kind in kinds {
            let candidates =
                aliases_for_external_conn(&conn, namespace, kind, &external_id).await?;
            match choose_alias(candidates, None) {
                Resolution::Resolved(r) => found.push(r.work_id),
                // An ambiguous kind makes the whole lookup ambiguous.
                Resolution::Ambiguous(_) => return Ok(None),
                Resolution::Unknown => {}
            }
        }
        found.dedup();
        Ok(match found.as_slice() {
            [one] => Some(*one),
            _ => None,
        })
    }

    // -----------------------------------------------------------------------
    // Titles & local search
    // -----------------------------------------------------------------------

    /// Insert or update titles of one work (keyed by kind + title) and
    /// rebuild its search tokens. Returns rows inserted or changed.
    pub async fn upsert_work_titles(&self, work_id: i64, titles: &[WorkTitle]) -> Result<u64> {
        for t in titles {
            ensure!(
                !t.title.trim().is_empty() && t.title.len() <= MAX_TITLE_BYTES,
                "titles must be 1-{MAX_TITLE_BYTES} bytes"
            );
        }
        let conn = self.lock_write_conn().await?;
        ensure!(
            fetch_work(&conn, work_id).await?.is_some(),
            "work {work_id} does not exist"
        );
        self.in_write_tx(&conn, "upsert work titles", async {
            let mut changed = 0;
            for t in titles {
                changed += conn
                    .prepare_cached(
                        "INSERT INTO work_titles (work_id, title_kind, lang, title, norm_title) VALUES (?1, ?2, ?3, ?4, ?5) \
                         ON CONFLICT (work_id, title_kind, title) DO UPDATE SET lang = excluded.lang, \
                         norm_title = excluded.norm_title \
                         WHERE work_titles.lang IS NOT excluded.lang OR work_titles.norm_title IS NOT excluded.norm_title",
                    )
                    .await?
                    .execute(vec![
                        int(work_id),
                        text(t.title_kind.as_str()),
                        opt_text(t.lang.as_deref()),
                        text(t.title.clone()),
                        text(normalize_title(&t.title)),
                    ])
                    .await
                    .context("failed to upsert work title")?;
            }
            if changed > 0 {
                reindex_tokens(&conn, work_id).await?;
            }
            Ok((changed, PendingIndex::default()))
        })
        .await
    }

    pub async fn remove_work_title(
        &self,
        work_id: i64,
        title_kind: TitleKind,
        title: &str,
    ) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        self.in_write_tx(&conn, "remove work title", async {
            let n = conn
                .execute(
                    "DELETE FROM work_titles WHERE work_id = ?1 AND title_kind = ?2 AND title = ?3",
                    (work_id, title_kind.as_str().to_string(), title.to_string()),
                )
                .await?;
            if n > 0 {
                reindex_tokens(&conn, work_id).await?;
            }
            Ok((n > 0, PendingIndex::default()))
        })
        .await
    }

    pub async fn work_titles(&self, work_id: i64) -> Result<Vec<WorkTitle>> {
        let conn = self.lock_conn().await?;
        let map = fetch_titles(&conn, &[work_id]).await?;
        Ok(map.into_iter().next().map(|(_, v)| v).unwrap_or_default())
    }

    /// Works having a title (any kind) whose normalized form equals `title`'s.
    pub async fn works_by_normalized_title(&self, title: &str) -> Result<Vec<i64>> {
        let norm = normalize_title(title);
        if norm.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT DISTINCT work_id FROM work_titles WHERE norm_title = ?1 ORDER BY work_id",
                (norm,),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(col_i64(&row, 0)?);
        }
        Ok(out)
    }

    // SQL reference for parity tests while the in-memory index evolves.
    #[cfg(test)]
    pub(super) async fn search_works_sql(
        &self,
        query: &str,
        domain: Option<WorkDomain>,
        limit: usize,
    ) -> Result<Vec<WorkSearchHit>> {
        let q_norm = normalize_title(query);
        // One effective limit for every tier (documented cap).
        let limit = limit.min(SEARCH_CANDIDATE_CAP);
        if q_norm.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let (terms, compact) = query_terms(query);
        let q_sort = strip_article(&q_norm).to_string();
        let domain_param = domain.map_or(TursoValue::Null, |d| text(d.as_str()));
        let want = limit as i64;
        let conn = self.lock_conn().await?;

        // work_id -> (tier, ranking length, matched title, title kind)
        let mut ranked: HashMap<i64, (MatchTier, usize, String, Option<TitleKind>)> =
            HashMap::new();
        // Tier A: whole-title prefixes. A title has two forms (full and
        // article-stripped) and so does the query; every (title form, query
        // form) pair is one probe, so "A-Team" finds "The A-Team" and
        // "The A-Team" finds "A-Team". A pair's key is (not exact, matched
        // length); a work's key is its best pair. Within one probe an exact
        // match is the shortest possible token, so each probe's SQL order is
        // that key, and merging per-probe top-N lists by it is exact.
        let mut qforms = vec![q_norm.clone()];
        if q_sort != q_norm {
            qforms.push(q_sort.clone());
        }
        // work_id -> (best (not exact, token length) key, sort title)
        let mut best_key: HashMap<i64, (TitleKey, String)> = HashMap::new();
        for form in [TitleForm::Full, TitleForm::Stripped] {
            for q in &qforms {
                let probe = whole_title_token(form, q);
                let Some(upper) = prefix_successor(&probe) else {
                    continue;
                };
                let probe_len = probe.chars().count() as i64;
                let mut rows = conn
                    .prepare_cached(
                        "SELECT t.work_id, MIN(length(t.token)) AS len, MIN(w.sort_title) AS st \
                         FROM work_title_tokens t INDEXED BY sqlite_autoindex_work_title_tokens_1 \
                         CROSS JOIN works w ON w.work_id = t.work_id \
                         WHERE t.token >= ?1 AND t.token < ?2 AND (?3 IS NULL OR w.domain = ?3) \
                         GROUP BY t.work_id ORDER BY len, st, t.work_id LIMIT ?4",
                    )
                    .await?
                    .query(vec![
                        text(probe.clone()),
                        text(upper),
                        domain_param.clone(),
                        int(want),
                    ])
                    .await?;
                while let Some(row) = rows.next().await? {
                    let (id, len, st) = (col_i64(&row, 0)?, col_i64(&row, 1)?, col_text(&row, 2)?);
                    let key = (len != probe_len, len);
                    best_key
                        .entry(id)
                        .and_modify(|cur| {
                            if key < cur.0 {
                                cur.0 = key;
                            }
                        })
                        .or_insert((key, st));
                }
            }
        }
        let mut merged: Vec<(i64, (TitleKey, String))> = best_key.into_iter().collect();
        merged.sort_by(|a, b| (&a.1.0, &a.1.1, a.0).cmp(&(&b.1.0, &b.1.1, b.0)));
        merged.truncate(want as usize);
        let prefix_ids: Vec<i64> = merged.into_iter().map(|(id, _)| id).collect();
        if !prefix_ids.is_empty() {
            let works = fetch_works(&conn, &prefix_ids).await?;
            let titles = fetch_titles(&conn, &prefix_ids).await?;
            for id in &prefix_ids {
                let Some(work) = works.get(id) else { continue };
                let canonical = normalize_title(&work.canonical_title);
                let candidates =
                    std::iter::once((canonical.as_str(), work.canonical_title.as_str(), None))
                        .chain(titles.get(id).into_iter().flatten().map(|t| {
                            (t.norm_title.as_str(), t.title.as_str(), Some(t.title_kind))
                        }));
                // Same pairs, same key as the SQL probes.
                let mut best: Option<TitleMatch> = None;
                for (norm, title, kind) in candidates {
                    for form in [norm, strip_article(norm)] {
                        for q in &qforms {
                            if !form.starts_with(q.as_str()) {
                                continue;
                            }
                            let key = (form != q.as_str(), form.chars().count());
                            let cand = (key, u8::from(kind.is_some()), title.to_string(), kind);
                            if best.as_ref().is_none_or(|b| (cand.0, cand.1) < (b.0, b.1)) {
                                best = Some(cand);
                            }
                        }
                    }
                }
                if let Some(((not_exact, len), _, title, kind)) = best {
                    let tier = if not_exact {
                        MatchTier::Prefix
                    } else {
                        MatchTier::Exact
                    };
                    ranked.insert(*id, (tier, len, title, kind));
                }
            }
        }
        // Tier B: every term prefixes a token of the work (or the compact form does).
        let mut words: Vec<(usize, String, i64)> = Vec::new();
        if ranked.len() < limit {
            let room = want + ranked.len() as i64;
            let mut seen = HashSet::new();
            for probe in [
                Some(terms.as_slice()),
                compact.as_ref().map(std::slice::from_ref),
            ]
            .into_iter()
            .flatten()
            {
                if probe.is_empty() {
                    continue;
                }
                for (id, sort) in word_matches(&conn, probe, &domain_param, room).await? {
                    if !ranked.contains_key(&id) && seen.insert(id) {
                        words.push((sort.chars().count(), sort, id));
                    }
                }
            }
            words.sort();
            words.truncate(limit - ranked.len());
        }
        let word_ids: Vec<i64> = words.iter().map(|w| w.2).collect();
        let mut ids: Vec<i64> = ranked
            .keys()
            .copied()
            .chain(word_ids.iter().copied())
            .collect();
        let works = fetch_works(&conn, &ids).await?;
        let titles = if word_ids.is_empty() {
            HashMap::new()
        } else {
            fetch_titles(&conn, &word_ids).await?
        };
        drop(conn);

        for (len, _, id) in &words {
            let Some(work) = works.get(id) else { continue };
            // Report the shortest single title that carries every term.
            let mut matched: Option<(usize, String, Option<TitleKind>)> = None;
            let canonical = normalize_title(&work.canonical_title);
            let candidates =
                std::iter::once((canonical.as_str(), work.canonical_title.as_str(), None)).chain(
                    titles
                        .get(id)
                        .into_iter()
                        .flatten()
                        .map(|t| (t.norm_title.as_str(), t.title.as_str(), Some(t.title_kind))),
                );
            for (norm, title, kind) in candidates {
                if words_match(norm, &terms, compact.as_deref())
                    && matched.as_ref().is_none_or(|m| norm.len() < m.0)
                {
                    matched = Some((norm.len(), title.to_string(), kind));
                }
            }
            let (_, title, kind) = matched.unwrap_or((0, work.canonical_title.clone(), None));
            ranked.insert(*id, (MatchTier::Words, *len, title, kind));
        }
        ids.retain(|id| works.contains_key(id));
        ids.sort_by(|a, b| {
            let (ra, rb) = (&ranked[a], &ranked[b]);
            (ra.0, ra.1, &works[a].sort_title, *a).cmp(&(rb.0, rb.1, &works[b].sort_title, *b))
        });
        ids.truncate(limit);
        Ok(ids
            .into_iter()
            .map(|id| {
                let (tier, _, matched_title, title_kind) = ranked.remove(&id).expect("ranked hit");
                WorkSearchHit {
                    work: works[&id].clone(),
                    matched_title,
                    title_kind,
                    tier,
                }
            })
            .collect())
    }

    // -----------------------------------------------------------------------
    // Tags
    // -----------------------------------------------------------------------

    /// Insert or update tags of one work. Returns rows inserted or changed.
    pub async fn upsert_work_tags(&self, work_id: i64, tags: &[WorkTag]) -> Result<u64> {
        for t in tags {
            validate_vocab("tag_slug", &t.tag_slug).or_else(|_| {
                ensure!(
                    !t.tag_slug.is_empty()
                        && t.tag_slug.len() <= 64
                        && t.tag_slug.bytes().all(|b| b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || b == b'-'
                            || b == b'_'),
                    "tag_slug must be 1-64 chars of [a-z0-9_-]"
                );
                Ok(())
            })?;
            ensure!(!t.tag_name.trim().is_empty(), "tag_name must not be blank");
            ensure!(t.rank <= 100, "tag rank must be 0..=100");
        }
        let conn = self.lock_write_conn().await?;
        ensure!(
            fetch_work(&conn, work_id).await?.is_some(),
            "work {work_id} does not exist"
        );
        self.in_write_tx(&conn, "upsert work tags", async {
            let mut changed = 0;
            for t in tags {
                changed += conn
                    .prepare_cached(
                        "INSERT INTO work_tags (work_id, tag_slug, tag_name, category, rank, is_spoiler) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (work_id, tag_slug) DO UPDATE SET \
                         tag_name = excluded.tag_name, category = excluded.category, rank = excluded.rank, \
                         is_spoiler = excluded.is_spoiler \
                         WHERE work_tags.tag_name IS NOT excluded.tag_name OR work_tags.category IS NOT excluded.category \
                            OR work_tags.rank IS NOT excluded.rank OR work_tags.is_spoiler IS NOT excluded.is_spoiler",
                    )
                    .await?
                    .execute(vec![
                        int(work_id),
                        text(t.tag_slug.clone()),
                        text(t.tag_name.clone()),
                        opt_text(t.category.as_deref()),
                        int(i64::from(t.rank)),
                        int(i64::from(t.is_spoiler)),
                    ])
                    .await
                    .context("failed to upsert work tag")?;
            }
            Ok((changed, PendingIndex::default()))
        })
        .await
    }

    pub async fn remove_work_tag(&self, work_id: i64, tag_slug: &str) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let n = conn
            .execute(
                "DELETE FROM work_tags WHERE work_id = ?1 AND tag_slug = ?2",
                (work_id, tag_slug.to_string()),
            )
            .await?;
        Ok(n > 0)
    }

    /// Tags of one work, strongest first; spoilers only when asked.
    pub async fn work_tags(&self, work_id: i64, include_spoilers: bool) -> Result<Vec<WorkTag>> {
        let conn = self.lock_conn().await?;
        let mut rows = conn
            .query(
                "SELECT work_id, tag_slug, tag_name, category, rank, is_spoiler FROM work_tags \
                 WHERE work_id = ?1 AND (?2 = 1 OR is_spoiler = 0) ORDER BY rank DESC, tag_slug",
                (work_id, i64::from(include_spoilers)),
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(decode_tag(&row)?);
        }
        Ok(out)
    }

    /// `(work_id, rank)` of works carrying a tag at `min_rank` or stronger,
    /// strongest first (served by `idx_work_tags_slug_rank`).
    pub async fn works_with_tag(
        &self,
        tag_slug: &str,
        min_rank: u8,
        include_spoilers: bool,
        limit: usize,
    ) -> Result<Vec<(i64, u8)>> {
        let conn = self.lock_conn().await?;
        let mut out = Vec::new();
        for spoiler in if include_spoilers {
            &[0i64, 1][..]
        } else {
            &[0i64][..]
        } {
            let mut rows = conn
                .prepare_cached(
                    "SELECT work_id, rank FROM work_tags WHERE tag_slug = ?1 AND is_spoiler = ?2 AND rank >= ?3 \
                     ORDER BY rank DESC, work_id LIMIT ?4",
                )
                .await?
                .query((tag_slug.to_string(), *spoiler, i64::from(min_rank), limit as i64))
                .await?;
            while let Some(row) = rows.next().await? {
                out.push((
                    col_i64(&row, 0)?,
                    u8::try_from(col_i64(&row, 1)?).unwrap_or(100),
                ));
            }
        }
        out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        out.dedup_by_key(|x| x.0);
        out.truncate(limit);
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Typed graph
    // -----------------------------------------------------------------------

    /// Insert or update an edge after validating its endpoint kinds, that
    /// work endpoints exist, that `part_of_franchise` targets a franchise,
    /// and that no work relates to itself.
    pub async fn upsert_edge(&self, edge: &EntityEdge) -> Result<()> {
        let (src_ok, dst_ok) = edge_endpoints(edge.edge_kind);
        ensure!(
            src_ok.contains(&edge.src_kind),
            "{} edges cannot start at a {}",
            edge.edge_kind,
            edge.src_kind
        );
        ensure!(
            dst_ok.contains(&edge.dst_kind),
            "{} edges cannot end at a {}",
            edge.edge_kind,
            edge.dst_kind
        );
        for id in [&edge.src_id, &edge.dst_id] {
            ensure!(
                !id.trim().is_empty() && id.len() <= 256,
                "edge endpoint ids must be 1-256 chars"
            );
        }
        ensure!(edge.weight.is_finite(), "edge weight must be finite");
        ensure!(
            edge.metadata.is_object(),
            "edge metadata must be a JSON object"
        );
        let mut work_ids = Vec::new();
        if edge.src_kind == EdgeNodeKind::Work {
            work_ids.push(work_id_of(&edge.src_id)?);
        }
        if edge.dst_kind == EdgeNodeKind::Work {
            work_ids.push(work_id_of(&edge.dst_id)?);
        }
        if work_ids.len() == 2 {
            ensure!(work_ids[0] != work_ids[1], "a work cannot relate to itself");
        }
        let src_id = canonical_endpoint(edge.src_kind, &edge.src_id)?;
        let dst_id = canonical_endpoint(edge.dst_kind, &edge.dst_id)?;
        let metadata = serde_json::to_string(&edge.metadata)?;
        let conn = self.lock_write_conn().await?;
        // Endpoint reads, kind checks, and the insert share one IMMEDIATE
        // transaction: no other connection can change an endpoint between.
        self.in_write_tx(&conn, "upsert edge", async {
            let works = fetch_works(&conn, &work_ids).await?;
            for id in &work_ids {
                ensure!(works.contains_key(id), "work {id} does not exist");
            }
            if edge.edge_kind == EdgeKind::PartOfFranchise {
                let dst = &works[&work_id_of(&edge.dst_id)?];
                ensure!(
                    dst.entity_kind == EntityKind::Franchise,
                    "part_of_franchise must target a franchise work"
                );
                let src = &works[&work_id_of(&edge.src_id)?];
                ensure!(
                    src.entity_kind != EntityKind::Franchise,
                    "a franchise cannot be part of another franchise"
                );
            }
            conn.execute(
                "INSERT INTO entity_edges (src_kind, src_id, edge_kind, dst_kind, dst_id, ordinal, weight, metadata_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT (src_kind, src_id, edge_kind, dst_kind, dst_id) \
                 DO UPDATE SET ordinal = excluded.ordinal, weight = excluded.weight, metadata_json = excluded.metadata_json",
                vec![
                    text(edge.src_kind.as_str()),
                    text(src_id.clone()),
                    text(edge.edge_kind.as_str()),
                    text(edge.dst_kind.as_str()),
                    text(dst_id.clone()),
                    opt_int(edge.ordinal),
                    real(edge.weight),
                    text(metadata.clone()),
                ],
            )
            .await
            .context("failed to upsert edge")?;
            Ok(((), PendingIndex::default()))
        })
        .await
    }

    /// Remove the edge with `edge`'s primary key.
    pub async fn remove_edge(&self, edge: &EntityEdge) -> Result<bool> {
        let conn = self.lock_write_conn().await?;
        let n = conn
            .execute(
                "DELETE FROM entity_edges WHERE src_kind = ?1 AND src_id = ?2 AND edge_kind = ?3 AND dst_kind = ?4 AND dst_id = ?5",
                (
                    edge.src_kind.as_str().to_string(),
                    canonical_endpoint(edge.src_kind, &edge.src_id)?,
                    edge.edge_kind.as_str().to_string(),
                    edge.dst_kind.as_str().to_string(),
                    canonical_endpoint(edge.dst_kind, &edge.dst_id)?,
                ),
            )
            .await?;
        Ok(n > 0)
    }

    /// Outgoing edges of a node, optionally filtered by kind.
    pub async fn edges_from(
        &self,
        kind: EdgeNodeKind,
        id: &str,
        kinds: &[EdgeKind],
    ) -> Result<Vec<EntityEdge>> {
        let conn = self.lock_conn().await?;
        edges_conn(
            &conn,
            Side::Src,
            kind,
            &[canonical_endpoint(kind, id)?],
            kinds,
        )
        .await
    }

    /// Incoming edges of a node, optionally filtered by kind.
    pub async fn edges_to(
        &self,
        kind: EdgeNodeKind,
        id: &str,
        kinds: &[EdgeKind],
    ) -> Result<Vec<EntityEdge>> {
        let conn = self.lock_conn().await?;
        edges_conn(
            &conn,
            Side::Dst,
            kind,
            &[canonical_endpoint(kind, id)?],
            kinds,
        )
        .await
    }

    /// Credits of a work: `directed_by`, `written_by`, `scored_by`,
    /// `produced_by`, `distributed_by` (outgoing) and `acted_in` (incoming),
    /// in billing order.
    pub async fn work_credits(&self, work_id: i64) -> Result<Vec<EntityEdge>> {
        let conn = self.lock_conn().await?;
        let id = work_id.to_string();
        let outgoing: Vec<EdgeKind> = EdgeKind::CREDITS
            .iter()
            .copied()
            .filter(|k| *k != EdgeKind::ActedIn)
            .collect();
        let mut out = edges_conn(
            &conn,
            Side::Src,
            EdgeNodeKind::Work,
            std::slice::from_ref(&id),
            &outgoing,
        )
        .await?;
        out.extend(
            edges_conn(
                &conn,
                Side::Dst,
                EdgeNodeKind::Work,
                &[id],
                &[EdgeKind::ActedIn],
            )
            .await?,
        );
        out.sort_by(|a, b| {
            (
                a.edge_kind,
                a.ordinal.unwrap_or(i64::MAX),
                &a.src_id,
                &a.dst_id,
            )
                .cmp(&(
                    b.edge_kind,
                    b.ordinal.unwrap_or(i64::MAX),
                    &b.src_id,
                    &b.dst_id,
                ))
        });
        Ok(out)
    }

    /// Narrative relations touching a work in either direction (sequel,
    /// prequel, side story, spin-off, alternative, summary, compilation).
    pub async fn work_relations(&self, work_id: i64) -> Result<Vec<EntityEdge>> {
        let conn = self.lock_conn().await?;
        let id = work_id.to_string();
        let mut out = edges_conn(
            &conn,
            Side::Src,
            EdgeNodeKind::Work,
            std::slice::from_ref(&id),
            EdgeKind::RELATIONS,
        )
        .await?;
        out.extend(
            edges_conn(
                &conn,
                Side::Dst,
                EdgeNodeKind::Work,
                &[id],
                EdgeKind::RELATIONS,
            )
            .await?,
        );
        out.sort_by(|a, b| {
            (
                a.edge_kind,
                a.ordinal.unwrap_or(i64::MAX),
                &a.src_id,
                &a.dst_id,
            )
                .cmp(&(
                    b.edge_kind,
                    b.ordinal.unwrap_or(i64::MAX),
                    &b.src_id,
                    &b.dst_id,
                ))
        });
        out.dedup();
        Ok(out)
    }

    /// Ordered watch spine through a work's franchise (or its sequel chain).
    /// See [`order_spine`]: chain edges are respected, ordinals then years
    /// then ids break ties, and cycles are condensed deterministically.
    pub async fn franchise_spine(&self, work_id: i64) -> Result<FranchiseSpine> {
        if let Ok(index) = self.title_index().await
            && let Some(graph) = &index.spine
        {
            return Ok(graph.spine(&index, work_id));
        }
        let conn = self.lock_conn().await?;
        franchise_spine_conn(&conn, work_id).await
    }

    // -----------------------------------------------------------------------
    // Watch receipts
    // -----------------------------------------------------------------------

    /// Record a receipt (newer `last_played` wins). A managed viewer’s default-cut,
    /// single-unit receipt on a legacy-backed work is in the legacy
    /// projection space and is written through the legacy path (tombstones
    /// apply; `source_print` cannot be stored there and is dropped). Returns
    /// rows changed.
    pub async fn upsert_watch_receipt(&self, receipt: &WatchReceipt) -> Result<u64> {
        validate_receipt(receipt)?;
        crate::viewer::scope(receipt.viewer_id.clone(), self.write_receipt(receipt)).await
    }

    async fn write_receipt(&self, receipt: &WatchReceipt) -> Result<u64> {
        let conn = self.lock_write_conn().await?;
        crate::viewer::writable(&conn, &receipt.viewer_id).await?;
        let domain = work_domain(&conn, receipt.work_id)
            .await?
            .ok_or_else(|| anyhow!("work {} does not exist", receipt.work_id))?;
        let coord = UnitCoord::of_receipt(receipt);
        let legacy_key = read(&self.cache.works)
            .key_of(receipt.work_id)
            .map(str::to_string);
        if crate::viewer::managed(&receipt.viewer_id)
            && receipt.cut == WatchCut::Default
            && let Some(key) = legacy_key
            && let Some((season, episode)) = coord.to_legacy()
        {
            // Only shapes every legacy reader understands are routed: a whole
            // film, a seasonal episode, or a season-0 special. Season-less or
            // seasonal-film coordinates are legacy-owned but not writable here.
            ensure!(
                matches!(
                    (coord.unit_kind, season, episode),
                    (UnitKind::Film, None, None)
                        | (UnitKind::Episode, Some(1..), Some(_))
                        | (UnitKind::Special, Some(0), Some(_))
                ),
                "default-cut receipts on legacy-backed work {} must be a film, a seasonal episode, \
                 or a season-0 special",
                receipt.work_id
            );
            let canonical = fetch_work(&conn, receipt.work_id)
                .await?
                .map(|w| w.canonical_title)
                .unwrap_or_default();
            let progress = self.legacy_row_for(receipt, &key, season, episode, domain, &canonical);
            return self.upsert_watch_progress_locked(&conn, &progress).await;
        }
        let changed = conn
            .prepare_cached(&native_receipt_upsert_sql())
            .await?
            .execute(vec![
                text(receipt.viewer_id.clone()),
                int(receipt.work_id),
                text(coord.unit_kind.as_str()),
                int(coord.season_num),
                int(coord.unit_start),
                int(coord.unit_end),
                text(receipt.cut.as_str()),
                real(receipt.position_secs),
                real(encode_duration(receipt.duration_secs)),
                real(f64::from(receipt.percent)),
                int(i64::from(receipt.watched)),
                opt_text(receipt.source_print.as_deref()),
                text(ts(receipt.last_played)),
            ])
            .await
            .context("failed to upsert watch receipt")?;
        Ok(changed)
    }

    /// The legacy row a projection-space receipt becomes: the spelling,
    /// kind, and title of the coordinate's current winner (else the title's
    /// newest row, else derived from the key and domain).
    fn legacy_row_for(
        &self,
        receipt: &WatchReceipt,
        key: &str,
        season: Option<u16>,
        episode: Option<u16>,
        domain: WorkDomain,
        canonical_title: &str,
    ) -> WatchProgress {
        let progress = read(&self.cache.progress);
        let spellings = spellings_of_key(key);
        let rows = || spellings.iter().filter_map(|s| progress.get(s)).flatten();
        let pick = |filter: &dyn Fn(&WatchProgress) -> bool| {
            rows()
                .filter(|r| filter(r))
                .fold(None::<&WatchProgress>, |acc, r| match acc {
                    Some(a) if !beats(r, a) => Some(a),
                    _ => Some(r),
                })
        };
        let template = pick(&|r: &WatchProgress| r.season == season && r.episode == episode)
            .or_else(|| pick(&|_| true));
        let derived_id = match key.strip_prefix("show:") {
            Some(raw) if domain == WorkDomain::Anime => format!("anime:{raw}"),
            Some(raw) => format!("series:{raw}"),
            None => key.to_string(),
        };
        let derived_kind = match domain {
            WorkDomain::Movie => MediaKind::Movie,
            WorkDomain::Anime => MediaKind::Anime,
            // `MediaKind` is a frozen wire contract: a wrestling premium live
            // event (legacy `movie:` key) plays as a movie, a weekly show
            // projects onto the legacy series shape.
            WorkDomain::Wrestling if key.starts_with("movie:") => MediaKind::Movie,
            WorkDomain::Tv | WorkDomain::Wrestling => MediaKind::Series,
        };
        let newest_title = pick(&|_| true).map(|r| r.title.clone());
        WatchProgress {
            media_id: template.map_or(derived_id, |t| t.media_id.clone()),
            kind: template.map_or(derived_kind, |t| t.kind),
            title: newest_title.unwrap_or_else(|| canonical_title.to_string()),
            season,
            episode,
            position_secs: receipt.position_secs,
            duration_secs: receipt.duration_secs,
            percent: receipt.percent,
            watched: receipt.watched,
            last_played: receipt.last_played,
        }
    }

    /// Delete a viewer's native receipts of one work. Each managed viewer's legacy
    /// projection is owned by watch history (use `remove_history`) and is
    /// left untouched. Returns rows deleted.
    pub async fn delete_watch_receipts(&self, viewer_id: &str, work_id: i64) -> Result<u64> {
        let conn = self.lock_write_conn().await?;
        crate::viewer::writable(&conn, viewer_id).await?;
        let legacy = read(&self.cache.works).key_of(work_id).is_some();
        let sql = if legacy && crate::viewer::managed(viewer_id) {
            format!(
                "DELETE FROM watch_receipts WHERE viewer_id = ?1 AND work_id = ?2 AND NOT (cut = 'default' AND {PROJECTION_PREDICATE})"
            )
        } else {
            "DELETE FROM watch_receipts WHERE viewer_id = ?1 AND work_id = ?2".to_string()
        };
        Ok(conn.execute(&sql, (viewer_id.to_string(), work_id)).await?)
    }

    /// A viewer's receipts of one work, in unit order; `watched` is
    /// normalized against the work's domain (88% anime, 90% otherwise).
    pub async fn watch_receipts_for_work(
        &self,
        viewer_id: &str,
        work_id: i64,
    ) -> Result<Vec<WatchReceipt>> {
        let conn = self.lock_conn().await?;
        let Some(domain) = work_domain(&conn, work_id).await? else {
            return Ok(Vec::new());
        };
        let mut rows = conn
            .prepare_cached(&format!(
                "SELECT {RECEIPT_COLS}, timer_stopped FROM watch_receipts WHERE viewer_id = ?1 AND work_id = ?2 \
                 ORDER BY season_num, unit_start, unit_end, unit_kind, cut"
            ))
            .await?
            .query((viewer_id.to_string(), work_id))
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.extend(decode_receipt(&row, domain)?);
        }
        Ok(out)
    }

    /// [`Self::watch_receipts_for_work`] of many works, without recaps. Works
    /// the viewer never played are absent.
    pub async fn watch_receipts_for_works(
        &self,
        viewer_id: &str,
        work_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<WatchReceipt>>> {
        let mut out: HashMap<i64, Vec<WatchReceipt>> = HashMap::new();
        if work_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.lock_conn().await?;
        for chunk in work_ids.chunks(IN_CHUNK) {
            let mut params = vec![text(viewer_id)];
            params.extend(chunk.iter().map(|id| int(*id)));
            let cols: Vec<String> = RECEIPT_COLS.split(", ").map(|c| format!("r.{c}")).collect();
            let sql = format!(
                "SELECT {}, r.timer_stopped, w.domain FROM watch_receipts r \
                 JOIN works w ON w.work_id = r.work_id \
                 WHERE r.viewer_id = ?1 AND r.work_id {} AND r.unit_kind != 'recap'",
                cols.join(", "),
                padded_in(2, chunk.len(), &mut params)
            );
            let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
            while let Some(row) = rows.next().await? {
                let Some(domain) = WorkDomain::parse(&col_text(&row, 14)?) else {
                    continue;
                };
                if let Some(receipt) = decode_receipt(&row, domain)? {
                    out.entry(receipt.work_id).or_default().push(receipt);
                }
            }
        }
        Ok(out)
    }

    /// A viewer's most recent receipts across all works.
    pub async fn recent_watch_receipts(
        &self,
        viewer_id: &str,
        limit: usize,
    ) -> Result<Vec<WatchReceipt>> {
        let conn = self.lock_conn().await?;
        let cols: Vec<String> = RECEIPT_COLS.split(", ").map(|c| format!("r.{c}")).collect();
        let mut rows = conn
            .prepare_cached(&format!(
                "SELECT {}, r.timer_stopped, w.domain FROM watch_receipts r JOIN works w ON w.work_id = r.work_id \
                 WHERE r.viewer_id = ?1 ORDER BY r.last_played DESC LIMIT ?2",
                cols.join(", ")
            ))
            .await?
            .query((viewer_id.to_string(), limit as i64))
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let Some(domain) = WorkDomain::parse(&col_text(&row, 14)?) else {
                continue;
            };
            out.extend(decode_receipt(&row, domain)?);
        }
        Ok(out)
    }

    /// Is `unit` of `season` watched by `viewer`? Merged receipts
    /// (`unit_start..=unit_end`) satisfy every unit they cover, any cut
    /// counts, and recaps never satisfy an episode. Episodes and specials
    /// match each other; `film` matches whole-work receipts.
    pub async fn unit_watched(
        &self,
        viewer_id: &str,
        work_id: i64,
        unit_kind: UnitKind,
        season: Option<u16>,
        unit: u32,
    ) -> Result<bool> {
        let conn = self.lock_conn().await?;
        let Some(domain) = work_domain(&conn, work_id).await? else {
            return Ok(false);
        };
        let (kinds, season_num, unit_num) = match unit_kind {
            UnitKind::Recap => return Ok(false),
            UnitKind::Film => ("('film')", -1i64, -1i64),
            UnitKind::Episode | UnitKind::Special => (
                "('episode', 'special')",
                season.map_or(-1, i64::from),
                i64::from(unit),
            ),
        };
        let mut rows = conn
            .query(
                &format!(
                    "SELECT percent, watched, timer_stopped FROM watch_receipts WHERE viewer_id = ?1 AND work_id = ?2 \
                     AND unit_kind IN {kinds} AND season_num = ?3 AND unit_start <= ?4 AND unit_end >= ?4"
                ),
                (viewer_id.to_string(), work_id, if unit_kind == UnitKind::Film { -1 } else { season_num }, unit_num),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            if col_i64(&row, 2)? == 0
                && domain.is_watched(col_i64(&row, 1)? != 0, col_f64(&row, 0)? as f32)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The next unit to watch through `work_id`'s franchise spine (or the
    /// work alone). Films and single-unit specials/OVAs are one unit;
    /// cours/OVAs/ONAs with an `episode_count` enumerate `1..=n` in
    /// work-relative numbering; seasonal `series` works (and episodic works
    /// without a count) are known only from receipts, so their next unit is
    /// flagged `speculative`. Returns `None` when caught up.
    pub async fn next_unwatched_unit(
        &self,
        viewer_id: &str,
        work_id: i64,
        policy: NextUnitPolicy,
    ) -> Result<Option<NextUnit>> {
        self.next_unwatched_unit_with(viewer_id, work_id, policy, &HashMap::new())
            .await
    }

    /// [`Self::next_unwatched_unit`] with `extra` receipts merged in per work
    /// (e.g. legacy TMDb progress mapped onto spine units), so units watched
    /// elsewhere are never offered again.
    pub async fn next_unwatched_unit_with(
        &self,
        viewer_id: &str,
        work_id: i64,
        policy: NextUnitPolicy,
        extra: &HashMap<i64, Vec<WatchReceipt>>,
    ) -> Result<Option<NextUnit>> {
        let conn = self.lock_conn().await?;
        let spine = franchise_spine_conn(&conn, work_id).await?;
        let works: Vec<WorkRecord> = spine
            .entries
            .into_iter()
            .map(|e| e.work)
            .filter(|w| w.entity_kind != EntityKind::Franchise)
            .collect();
        if works.is_empty() {
            return Ok(None);
        }
        let ids: Vec<i64> = works.iter().map(|w| w.work_id).collect();
        let domains: HashMap<i64, WorkDomain> =
            works.iter().map(|w| (w.work_id, w.domain)).collect();
        let mut receipts: HashMap<i64, Vec<WatchReceipt>> = HashMap::new();
        for chunk in ids.chunks(IN_CHUNK) {
            let mut params = vec![text(viewer_id)];
            params.extend(chunk.iter().map(|id| int(*id)));
            let sql = format!(
                "SELECT {RECEIPT_COLS}, timer_stopped FROM watch_receipts WHERE viewer_id = ?1 AND work_id {} AND unit_kind != 'recap'",
                padded_in(2, chunk.len(), &mut params)
            );
            let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
            while let Some(row) = rows.next().await? {
                let work_id = col_i64(&row, 1)?;
                if let Some(r) = decode_receipt(&row, domains[&work_id])? {
                    receipts.entry(work_id).or_default().push(r);
                }
            }
        }
        drop(conn);
        for (wid, more) in extra {
            if domains.contains_key(wid) {
                receipts
                    .entry(*wid)
                    .or_default()
                    .extend(more.iter().cloned());
            }
        }
        for list in receipts.values_mut() {
            list.sort_by_key(|r| std::cmp::Reverse(r.last_played));
        }
        Ok(pick_next_unit(&works, &receipts, policy))
    }

    // -----------------------------------------------------------------------
    // Foundation 3B evidence-import seams (additive)
    //
    // Connection-level twins of the public writers above for callers that
    // must make several writes in ONE transaction (`lens_write_tx`). Each
    // mirrors its public counterpart's validation and never BEGINs or
    // COMMITs itself, so it must run inside `lens_write_tx`.
    // -----------------------------------------------------------------------

    /// Run `body` in one IMMEDIATE transaction on the shared connection,
    /// with `lock_conn`'s cancellation recovery and `commit_and_publish`'s
    /// commit bracketing; any error (or a dropped future) rolls everything
    /// back. `body` must not change legacy-index state (a legacy work's kind
    /// or domain, or a `legacy` alias): nothing is published after COMMIT.
    pub(crate) async fn lens_write_tx<T>(
        &self,
        context: &'static str,
        body: impl AsyncFnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let conn = self.lock_write_conn().await?;
        let conn_ref: &crate::WriteConn = &conn;
        self.in_write_tx(conn_ref, context, async move {
            Ok((body(conn_ref).await?, PendingIndex::default()))
        })
        .await
    }

    /// Confirmed works holding exactly `(namespace, entity_kind,
    /// external_id, span)`: a spanned id matches only the same span, an
    /// un-spanned id only `span_json IS NULL`. Seeks
    /// `idx_entity_aliases_lookup (namespace, entity_kind, external_id,
    /// state = 'confirmed')` and filters the span in Rust, reading at most
    /// `fan_out + 1` raw rows: `None` when the external id's confirmed
    /// fan-out exceeds `fan_out` (callers treat that as ambiguous).
    /// Otherwise the distinct matching work ids, ascending.
    pub(crate) async fn tx_confirmed_alias_works(
        conn: &Connection,
        namespace: &str,
        entity_kind: &str,
        external_id: &str,
        span: Option<&AliasSpan>,
        fan_out: usize,
    ) -> Result<Option<Vec<i64>>> {
        let external_id = if namespace == "imdb" {
            external_id.trim().to_ascii_lowercase()
        } else {
            external_id.trim().to_string()
        };
        // Spans compare by meaning, not spelling: the bounded fan-out is
        // decoded and canonicalized (an omitted `work_ep_start` is 1).
        let want = canonical_span(span.copied());
        let mut rows = conn
            .prepare_cached(
                "SELECT work_id, COALESCE(span_json, '') FROM entity_aliases INDEXED BY idx_entity_aliases_lookup \
                 WHERE namespace = ?1 AND entity_kind = ?2 AND external_id = ?3 AND state = 'confirmed' LIMIT ?4",
            )
            .await?
            .query(vec![
                text(namespace),
                text(entity_kind),
                text(external_id),
                int(i64::try_from(fan_out.saturating_add(1)).unwrap_or(i64::MAX)),
            ])
            .await?;
        let mut raw = 0usize;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            raw += 1;
            let stored = col_text(&row, 1)?;
            let stored = if stored.is_empty() {
                None
            } else {
                // An undecodable span never equals anything asserted.
                match serde_json::from_str::<AliasSpan>(&stored) {
                    Ok(s) => canonical_span(Some(s)),
                    Err(_) => continue,
                }
            };
            if stored == want {
                out.push(col_i64(&row, 0)?);
            }
        }
        if raw > fan_out {
            return Ok(None);
        }
        out.sort_unstable();
        out.dedup();
        Ok(Some(out))
    }

    /// `create_work` inside the caller's transaction.
    pub(crate) async fn tx_create_work(conn: &Connection, work: &WorkRecord) -> Result<i64> {
        validate_work(work)?;
        validate_title_length(&work.canonical_title)?;
        let mut record = work.clone();
        record.sort_title = normalized_sort_title(&record);
        let mut ids = WorkIdAllocator::load(conn).await?;
        let work_id = ids.next_id();
        insert_works_with_ids(conn, vec![work_params(Some(work_id), &record, &now_ts())?]).await?;
        ids.persist(conn).await?;
        reindex_tokens(conn, work_id).await?;
        Ok(work_id)
    }

    pub(crate) async fn tx_fetch_work(
        conn: &Connection,
        work_id: i64,
    ) -> Result<Option<WorkRecord>> {
        fetch_work(conn, work_id).await
    }

    /// Insert `alias` (validated exactly like `upsert_alias`) unless the
    /// work already holds an alias with the same identity, in any state or
    /// provenance: existing rows (sticky `user`, bridge `seed`) are never
    /// rewritten. Returns whether a row was inserted.
    pub(crate) async fn tx_insert_alias(conn: &Connection, alias: &EntityAlias) -> Result<bool> {
        validate_vocab("namespace", &alias.namespace)?;
        ensure!(
            alias.namespace != LEGACY_NAMESPACE,
            "the legacy alias namespace is reserved for watch history"
        );
        validate_vocab("alias entity_kind", &alias.entity_kind)?;
        validate_vocab("provenance", &alias.provenance)?;
        let external_id = if alias.namespace == "imdb" {
            alias.external_id.trim().to_ascii_lowercase()
        } else {
            alias.external_id.trim().to_string()
        };
        ensure!(
            !external_id.is_empty() && external_id.len() <= 256,
            "external_id must be 1-256 chars"
        );
        ensure!(
            alias.confidence.is_finite() && (0.0..=1.0).contains(&alias.confidence),
            "confidence must be 0..=1"
        );
        if let Some(span) = alias.span.filter(|s| !s.is_empty()) {
            validate_span(&span)?;
        }
        let span = canonical_span(alias.span);
        let span_key = span.as_ref().map(span_json).unwrap_or_default();
        ensure!(
            fetch_work(conn, alias.work_id).await?.is_some(),
            "work {} does not exist",
            alias.work_id
        );
        // The alias exists when any row for this id and work means the same
        // span, whatever its spelling or state (a user's rejection stays).
        let mut rows = conn
            .prepare_cached(ALIAS_IDENTITY_SQL)
            .await?
            .query(vec![
                text(alias.namespace.clone()),
                text(alias.entity_kind.clone()),
                text(external_id.clone()),
                int(alias.work_id),
                int(33),
            ])
            .await?;
        let mut exists = false;
        let mut read = 0usize;
        while let Some(row) = rows.next().await? {
            read += 1;
            let stored = col_text(&row, 0)?;
            let stored = if stored.is_empty() {
                None
            } else {
                match serde_json::from_str::<AliasSpan>(&stored) {
                    Ok(s) => canonical_span(Some(s)),
                    Err(_) => continue,
                }
            };
            if stored == span {
                exists = true;
                break;
            }
        }
        drop(rows);
        // Past the window the equivalent row may simply be unseen: fail
        // closed (no insert) rather than risk overriding a user decision.
        if read >= 33 {
            exists = true;
        }
        if exists {
            return Ok(false);
        }
        conn.prepare_cached(
            "INSERT INTO entity_aliases (namespace, entity_kind, external_id, work_id, span_json, \
             confidence, provenance, state, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .await?
        .execute(vec![
            text(alias.namespace.clone()),
            text(alias.entity_kind.clone()),
            text(external_id),
            int(alias.work_id),
            if span_key.is_empty() { TursoValue::Null } else { text(span_key) },
            real(alias.confidence),
            text(alias.provenance.clone()),
            text(alias.state.as_str()),
            text(now_ts()),
        ])
        .await
        .context("failed to insert alias")?;
        Ok(true)
    }

    /// Write a work's provider metadata (year, runtime, episode count,
    /// original language, status, artwork, overview) from `work`. Identity
    /// columns (kind, domain, canonical and sort titles, metadata JSON) are
    /// never touched. Writes, and bumps `updated_at`, only when a value
    /// changes; returns whether it did.
    pub(crate) async fn tx_update_work_metadata(
        conn: &Connection,
        work: &WorkRecord,
    ) -> Result<bool> {
        ensure!(work.work_id > 0, "work metadata update needs a work_id");
        if let Some(lang) = &work.original_lang {
            ensure!(
                !lang.is_empty()
                    && lang.len() <= 35
                    && lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "original_lang must be a BCP-47 tag"
            );
        }
        let changed = conn
            .prepare_cached(
                "UPDATE works SET year = ?2, runtime_mins = ?3, episode_count = ?4, original_lang = ?5, \
                 status = ?6, poster_url = ?7, backdrop_url = ?8, overview = ?9, updated_at = ?10 \
                 WHERE work_id = ?1 AND (year IS NOT ?2 OR runtime_mins IS NOT ?3 OR episode_count IS NOT ?4 \
                 OR original_lang IS NOT ?5 OR status IS NOT ?6 OR poster_url IS NOT ?7 \
                 OR backdrop_url IS NOT ?8 OR overview IS NOT ?9)",
            )
            .await?
            .execute(vec![
                int(work.work_id),
                opt_int(work.year.map(i64::from)),
                opt_int(work.runtime_mins.map(i64::from)),
                opt_int(work.episode_count.map(i64::from)),
                opt_text(work.original_lang.as_deref()),
                opt_text(work.status.map(WorkStatus::as_str)),
                opt_text(work.poster_url.as_deref()),
                opt_text(work.backdrop_url.as_deref()),
                opt_text(work.overview.as_deref()),
                text(now_ts()),
            ])
            .await
            .context("failed to update work metadata")?;
        Ok(changed > 0)
    }

    /// `upsert_work_titles` inside the caller's transaction.
    pub(crate) async fn tx_upsert_work_titles(
        conn: &Connection,
        work_id: i64,
        titles: &[WorkTitle],
    ) -> Result<u64> {
        for t in titles {
            ensure!(
                !t.title.trim().is_empty() && t.title.len() <= MAX_TITLE_BYTES,
                "titles must be 1-{MAX_TITLE_BYTES} bytes"
            );
        }
        ensure!(
            fetch_work(conn, work_id).await?.is_some(),
            "work {work_id} does not exist"
        );
        // Bounded work per title: one primary-key read, one write, and the
        // title's own tokens. Titles are only ever added or updated here, so
        // the token index grows incrementally. New titles stop at
        // MAX_WORK_TITLES. A title whose normal form changed (a normalizer
        // upgrade) rebuilds the work's token index, which reads every title:
        // bounded by the cap, so a work past it keeps the stored form.
        let mut held = {
            let mut rows = conn
                .prepare_cached(IMPORT_TITLE_COUNT_SQL)
                .await?
                .query((work_id, (MAX_WORK_TITLES + 1) as i64))
                .await?;
            let mut n = 0usize;
            while rows.next().await?.is_some() {
                n += 1;
            }
            n
        };
        // A rebuild deletes the work's whole token range: only when that
        // range is bounded too (other writers may have left many rows). The
        // probe runs once, and only when a rebuild is actually possible.
        let mut tokens_bounded: Option<bool> = None;
        let mut changed = 0;
        let mut tokens = Vec::new();
        let mut reindex = false;
        for t in titles {
            let norm = normalize_title(&t.title);
            let existing = {
                let mut rows = conn
                    .prepare_cached(IMPORT_TITLE_ROW_SQL)
                    .await?
                    .query(vec![
                        int(work_id),
                        text(t.title_kind.as_str()),
                        text(t.title.clone()),
                    ])
                    .await?;
                match rows.next().await? {
                    Some(row) => Some((col_opt_text(&row, 0)?, col_text(&row, 1)?)),
                    None => None,
                }
            };
            match existing {
                None if held >= MAX_WORK_TITLES => {}
                None => {
                    changed += conn
                        .prepare_cached(
                            "INSERT INTO work_titles (work_id, title_kind, lang, title, norm_title) \
                             VALUES (?1, ?2, ?3, ?4, ?5)",
                        )
                        .await?
                        .execute(vec![
                            int(work_id),
                            text(t.title_kind.as_str()),
                            opt_text(t.lang.as_deref()),
                            text(t.title.clone()),
                            text(norm.clone()),
                        ])
                        .await
                        .context("failed to insert work title")?;
                    held += 1;
                    title_tokens(&norm, &mut tokens);
                }
                Some((lang, stored_norm)) => {
                    // Decided on its own, so a language change alongside it
                    // never skips the re-normalization.
                    let renorm = stored_norm != norm
                        && held <= MAX_WORK_TITLES
                        && tx_tokens_bounded(conn, work_id, &mut tokens_bounded).await?;
                    if lang == t.lang && !renorm {
                        continue;
                    }
                    let norm = if renorm { norm } else { stored_norm };
                    changed += conn
                        .prepare_cached(
                            "UPDATE work_titles SET lang = ?4, norm_title = ?5 \
                             WHERE work_id = ?1 AND title_kind = ?2 AND title = ?3",
                        )
                        .await?
                        .execute(vec![
                            int(work_id),
                            text(t.title_kind.as_str()),
                            text(t.title.clone()),
                            opt_text(t.lang.as_deref()),
                            text(norm.clone()),
                        ])
                        .await
                        .context("failed to update work title")?;
                    reindex |= renorm;
                }
            }
        }
        if reindex {
            // At most MAX_WORK_TITLES + 1 titles: drops the old form's tokens.
            reindex_tokens(conn, work_id).await?;
        } else if !tokens.is_empty() {
            tokens.sort_unstable();
            tokens.dedup();
            insert_tokens(
                conn,
                tokens
                    .into_iter()
                    .map(|t| vec![text(t), int(work_id)])
                    .collect(),
            )
            .await?;
        }
        Ok(changed)
    }

    /// Replace a work's tags with exactly `tags` (validated like
    /// `upsert_work_tags`; the last duplicate slug wins) inside the caller's
    /// transaction. Returns rows inserted, changed, or removed; `None` when
    /// the work holds too many tags to replace in one bounded step (nothing
    /// is changed).
    pub(crate) async fn tx_replace_work_tags(
        conn: &Connection,
        work_id: i64,
        tags: &[WorkTag],
    ) -> Result<Option<u64>> {
        for t in tags {
            ensure!(
                !t.tag_slug.is_empty()
                    && t.tag_slug.len() <= 64
                    && t.tag_slug.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || b == b'-'
                        || b == b'_'),
                "tag_slug must be 1-64 chars of [a-z0-9_-]"
            );
            ensure!(!t.tag_name.trim().is_empty(), "tag_name must not be blank");
            ensure!(t.rank <= 100, "tag rank must be 0..=100");
        }
        ensure!(
            fetch_work(conn, work_id).await?.is_some(),
            "work {work_id} does not exist"
        );
        // Bounded and all-or-nothing: at most MAX_WORK_TAG_ROWS + 1 rows are
        // read (in primary-key order). A work holding more (rows from other
        // writers) is left exactly as it is, never half replaced; otherwise
        // every stale row goes in this one transaction.
        let keep: HashSet<&str> = tags.iter().map(|t| t.tag_slug.as_str()).collect();
        let mut rows = conn
            .prepare_cached(IMPORT_TAG_SCAN_SQL)
            .await?
            .query((work_id, (MAX_WORK_TAG_ROWS + 1) as i64))
            .await?;
        let mut held = 0usize;
        let mut stale = Vec::new();
        while let Some(row) = rows.next().await? {
            held += 1;
            let slug = col_text(&row, 0)?;
            if !keep.contains(slug.as_str()) {
                stale.push(slug);
            }
        }
        drop(rows);
        if held > MAX_WORK_TAG_ROWS {
            tracing::warn!(
                work_id,
                "evidence tags not replaced: the work holds more than {MAX_WORK_TAG_ROWS} tags"
            );
            return Ok(None);
        }
        let mut changed = 0;
        for slug in stale {
            changed += conn
                .prepare_cached("DELETE FROM work_tags WHERE work_id = ?1 AND tag_slug = ?2")
                .await?
                .execute((work_id, slug))
                .await?;
        }
        for t in tags {
            changed += conn
                .prepare_cached(
                    "INSERT INTO work_tags (work_id, tag_slug, tag_name, category, rank, is_spoiler) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (work_id, tag_slug) DO UPDATE SET \
                     tag_name = excluded.tag_name, category = excluded.category, rank = excluded.rank, \
                     is_spoiler = excluded.is_spoiler \
                     WHERE work_tags.tag_name IS NOT excluded.tag_name OR work_tags.category IS NOT excluded.category \
                        OR work_tags.rank IS NOT excluded.rank OR work_tags.is_spoiler IS NOT excluded.is_spoiler",
                )
                .await?
                .execute(vec![
                    int(work_id),
                    text(t.tag_slug.clone()),
                    text(t.tag_name.clone()),
                    opt_text(t.category.as_deref()),
                    int(i64::from(t.rank)),
                    int(i64::from(t.is_spoiler)),
                ])
                .await
                .context("failed to upsert work tag")?;
        }
        Ok(Some(changed))
    }

    /// `upsert_edge` inside the caller's transaction (same validation).
    pub(crate) async fn tx_upsert_edge(conn: &Connection, edge: &EntityEdge) -> Result<()> {
        let (src_ok, dst_ok) = edge_endpoints(edge.edge_kind);
        ensure!(
            src_ok.contains(&edge.src_kind),
            "{} edges cannot start at a {}",
            edge.edge_kind,
            edge.src_kind
        );
        ensure!(
            dst_ok.contains(&edge.dst_kind),
            "{} edges cannot end at a {}",
            edge.edge_kind,
            edge.dst_kind
        );
        for id in [&edge.src_id, &edge.dst_id] {
            ensure!(
                !id.trim().is_empty() && id.len() <= 256,
                "edge endpoint ids must be 1-256 chars"
            );
        }
        ensure!(edge.weight.is_finite(), "edge weight must be finite");
        ensure!(
            edge.metadata.is_object(),
            "edge metadata must be a JSON object"
        );
        let mut work_ids = Vec::new();
        if edge.src_kind == EdgeNodeKind::Work {
            work_ids.push(work_id_of(&edge.src_id)?);
        }
        if edge.dst_kind == EdgeNodeKind::Work {
            work_ids.push(work_id_of(&edge.dst_id)?);
        }
        if work_ids.len() == 2 {
            ensure!(work_ids[0] != work_ids[1], "a work cannot relate to itself");
        }
        let src_id = canonical_endpoint(edge.src_kind, &edge.src_id)?;
        let dst_id = canonical_endpoint(edge.dst_kind, &edge.dst_id)?;
        let metadata = serde_json::to_string(&edge.metadata)?;
        let works = fetch_works(conn, &work_ids).await?;
        for id in &work_ids {
            ensure!(works.contains_key(id), "work {id} does not exist");
        }
        if edge.edge_kind == EdgeKind::PartOfFranchise {
            let dst = &works[&work_id_of(&edge.dst_id)?];
            ensure!(
                dst.entity_kind == EntityKind::Franchise,
                "part_of_franchise must target a franchise work"
            );
            let src = &works[&work_id_of(&edge.src_id)?];
            ensure!(
                src.entity_kind != EntityKind::Franchise,
                "a franchise cannot be part of another franchise"
            );
        }
        conn.prepare_cached(
            "INSERT INTO entity_edges (src_kind, src_id, edge_kind, dst_kind, dst_id, ordinal, weight, metadata_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT (src_kind, src_id, edge_kind, dst_kind, dst_id) \
             DO UPDATE SET ordinal = excluded.ordinal, weight = excluded.weight, metadata_json = excluded.metadata_json",
        )
        .await?
        .execute(vec![
            text(edge.src_kind.as_str()),
            text(src_id),
            text(edge.edge_kind.as_str()),
            text(edge.dst_kind.as_str()),
            text(dst_id),
            opt_int(edge.ordinal),
            real(edge.weight),
            text(metadata),
        ])
        .await
        .context("failed to upsert edge")?;
        Ok(())
    }
}

/// Tier-A ranking key of a (title form, query form) pair: (not exact,
/// matched length). An exact match is the shortest token its probe admits.
#[cfg(test)]
type TitleKey = (bool, i64);

/// Best verified tier-A match of one work: key (not exact, length in
/// chars), canonical-before-alternative flag, title, and title kind.
#[cfg(test)]
type TitleMatch = ((bool, usize), u8, String, Option<TitleKind>);

/// A unit position in a work's own numbering: season (`None` for
/// work-relative numbering) and unit.
type UnitPos = (Option<u16>, u32);

/// One spine work with its receipts, answering interval queries in the
/// work's numbering. Nothing is enumerated per unit, so a huge (or
/// hostile) `episode_count` or a long merged range costs nothing extra.
struct Block<'a> {
    work: &'a WorkRecord,
    numbering: Numbering,
    /// Receipts in this work's coordinate system, newest first.
    receipts: Vec<&'a WatchReceipt>,
}

impl<'a> Block<'a> {
    fn new(work: &'a WorkRecord, all: &'a [WatchReceipt]) -> Self {
        let numbering = numbering_of(work);
        let ranged = |r: &WatchReceipt| {
            r.unit_kind != UnitKind::Film && r.unit_start.is_some() && r.unit_end.is_some()
        };
        let receipts = all
            .iter()
            .filter(|r| match numbering {
                Numbering::Single => true,
                Numbering::Relative(_) | Numbering::Derived { seasonal: false } => {
                    (r.season.is_none() || r.season == Some(1)) && ranged(r)
                }
                // Season-0 specials are side content: never part of the main run.
                Numbering::Derived { seasonal: true } => {
                    r.season.is_some_and(|s| s >= 1) && ranged(r)
                }
            })
            .collect();
        Self {
            work,
            numbering,
            receipts,
        }
    }

    fn norm_season(&self, season: Option<u16>) -> Option<u16> {
        if matches!(
            self.numbering,
            Numbering::Relative(_) | Numbering::Derived { seasonal: false }
        ) && season == Some(1)
        {
            None
        } else {
            season
        }
    }

    fn span(r: &WatchReceipt) -> (u32, u32) {
        (r.unit_start.unwrap_or(0), r.unit_end.unwrap_or(0))
    }

    /// Sorted, merged watched intervals of one season.
    fn watched(&self, season: Option<u16>) -> Vec<(u32, u32)> {
        let mut spans: Vec<(u32, u32)> = self
            .receipts
            .iter()
            .filter(|r| r.watched && self.norm_season(r.season) == season)
            .map(|r| Self::span(r))
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(spans.len());
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1.saturating_add(1) => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    /// First unit `>= from` not covered by `watched`; `None` past `u32::MAX`.
    fn first_gap(watched: &[(u32, u32)], from: u32) -> Option<u32> {
        let mut unit = from;
        for &(start, end) in watched {
            if end < unit {
                continue;
            }
            if start > unit {
                break;
            }
            unit = end.checked_add(1)?;
        }
        Some(unit)
    }

    fn seasons(&self) -> Vec<Option<u16>> {
        let mut seasons: Vec<Option<u16>> = self
            .receipts
            .iter()
            .map(|r| self.norm_season(r.season))
            .collect();
        seasons.sort_unstable();
        seasons.dedup();
        seasons
    }

    fn max_end(&self, season: Option<u16>) -> u32 {
        self.receipts
            .iter()
            .filter(|r| self.norm_season(r.season) == season)
            .map(|r| Self::span(r).1)
            .max()
            .unwrap_or(0)
    }

    /// Furthest watched position (`Single` works report unit 0).
    fn furthest_watched(&self) -> Option<UnitPos> {
        match self.numbering {
            Numbering::Single => self.receipts.iter().any(|r| r.watched).then_some((None, 0)),
            Numbering::Relative(n) => self
                .receipts
                .iter()
                .filter(|r| r.watched && Self::span(r).0 <= n)
                .map(|r| (None, Self::span(r).1.min(n)))
                .max(),
            Numbering::Derived { .. } => self
                .receipts
                .iter()
                .filter(|r| r.watched)
                .map(|r| (self.norm_season(r.season), Self::span(r).1))
                .max(),
        }
    }

    fn resume(r: &WatchReceipt) -> ResumePoint {
        ResumePoint {
            position_secs: r.position_secs,
            duration_secs: r.duration_secs,
            percent: r.percent,
            unit_start: r.unit_start,
            unit_end: r.unit_end,
            cut: r.cut,
        }
    }

    fn unit(&self, (season, unit): UnitPos) -> NextUnit {
        let covering = || {
            self.receipts.iter().filter(move |r| {
                self.norm_season(r.season) == season
                    && r.unit_start.is_some_and(|start| start <= unit)
                    && r.unit_end.is_some_and(|end| unit <= end)
            })
        };
        NextUnit {
            work: self.work.clone(),
            unit_kind: if season == Some(0) {
                UnitKind::Special
            } else {
                UnitKind::Episode
            },
            season,
            unit: Some(unit),
            resume: covering()
                .find(|r| !r.watched && r.percent > 0.0)
                .map(|r| Self::resume(r)),
            // Derived works only know units someone has played.
            speculative: matches!(self.numbering, Numbering::Derived { .. })
                && covering().next().is_none(),
        }
    }

    fn film(&self) -> NextUnit {
        NextUnit {
            work: self.work.clone(),
            unit_kind: UnitKind::Film,
            season: None,
            unit: None,
            resume: self
                .receipts
                .iter()
                .find(|r| !r.watched && r.percent > 0.0)
                .map(|r| Self::resume(r)),
            speculative: false,
        }
    }

    /// First unwatched unit of the work, gaps included.
    fn first_open(&self) -> Option<NextUnit> {
        match self.numbering {
            Numbering::Single => (!self.receipts.iter().any(|r| r.watched)).then(|| self.film()),
            Numbering::Relative(n) => Self::first_gap(&self.watched(None), 1)
                .filter(|&u| u <= n)
                .map(|u| self.unit((None, u))),
            Numbering::Derived { seasonal } => {
                let seasons = self.seasons();
                for &season in &seasons {
                    if let Some(unit) = Self::first_gap(&self.watched(season), 1)
                        && unit <= self.max_end(season)
                    {
                        return Some(self.unit((season, unit)));
                    }
                }
                let next = match seasons.last() {
                    Some(&season) => (season, self.max_end(season).checked_add(1)?),
                    None => (seasonal.then_some(1), 1),
                };
                Some(self.unit(next))
            }
        }
    }

    /// First unwatched unit after `from` within the work.
    fn after(&self, (season, unit): UnitPos) -> Option<NextUnit> {
        match self.numbering {
            Numbering::Single => None,
            Numbering::Relative(n) => Self::first_gap(&self.watched(None), unit.checked_add(1)?)
                .filter(|&u| u <= n)
                .map(|u| self.unit((None, u))),
            Numbering::Derived { .. } => {
                let watched = self.watched(season);
                let next_here = unit
                    .checked_add(1)
                    .and_then(|from| Self::first_gap(&watched, from));
                // 1. The earliest played-but-unwatched unit at or beyond the
                //    gap in this season (S1E12 partial after S1E10 watched).
                if let Some(from) = next_here {
                    let known = self
                        .receipts
                        .iter()
                        .filter(|r| self.norm_season(r.season) == season && Self::span(r).1 >= from)
                        .filter_map(|r| {
                            let (start, end) = Self::span(r);
                            let u = Self::first_gap(&watched, start.max(from))?;
                            (u <= end).then_some(u)
                        })
                        .min();
                    if let Some(u) = known {
                        return Some(self.unit((season, u)));
                    }
                }
                // 2. A later season someone already started (e.g. S2E1 partial
                //    after S1E10 watched) beats extrapolating this one.
                for later in self.seasons().into_iter().filter(|&s| s > season) {
                    if let Some(u) = Self::first_gap(&self.watched(later), 1)
                        && u <= self.max_end(later)
                    {
                        return Some(self.unit((later, u)));
                    }
                }
                // 3. Unknown episode counts: extrapolate within this season.
                next_here.map(|u| self.unit((season, u)))
            }
        }
    }
}

/// Pure "next unit" selection over spine works and their receipts (newest
/// first per work).
pub(super) fn pick_next_unit(
    works: &[WorkRecord],
    receipts: &HashMap<i64, Vec<WatchReceipt>>,
    policy: NextUnitPolicy,
) -> Option<NextUnit> {
    let blocks: Vec<Block<'_>> = works
        .iter()
        .map(|w| Block::new(w, receipts.get(&w.work_id).map_or(&[][..], Vec::as_slice)))
        .collect();
    match policy {
        NextUnitPolicy::FirstIncomplete => blocks.iter().find_map(Block::first_open),
        NextUnitPolicy::Frontier => {
            let Some((index, furthest)) = blocks
                .iter()
                .enumerate()
                .rev()
                .find_map(|(i, b)| b.furthest_watched().map(|pos| (i, pos)))
            else {
                return blocks.iter().find_map(Block::first_open);
            };
            blocks[index]
                .after(furthest)
                .or_else(|| blocks[index + 1..].iter().find_map(Block::first_open))
        }
    }
}

// ---------------------------------------------------------------------------
// Connection-level helpers
// ---------------------------------------------------------------------------

/// Stored sort titles are always normalized (searchable via their index).
fn normalized_sort_title(w: &WorkRecord) -> String {
    let explicit = normalize_title(&w.sort_title);
    if explicit.is_empty() {
        sort_title_for(&w.canonical_title)
    } else {
        explicit
    }
}

/// Does one normalized title carry every term as a word prefix (or CJK
/// substring), or start with the compact query form?
pub(super) fn words_match(norm: &str, terms: &[String], compact: Option<&str>) -> bool {
    let term_hits = |term: &str| {
        norm.split(' ').any(|word| {
            word.starts_with(term)
                || word.char_indices().any(|(i, c)| {
                    i > 0
                        && c.is_alphanumeric()
                        && word[i..].starts_with(term)
                        && script_boundary(word, i)
                })
        })
    };
    (!terms.is_empty() && terms.iter().all(|t| term_hits(t)))
        || compact.is_some_and(|c| {
            norm.chars()
                .filter(|&ch| ch != ' ')
                .collect::<String>()
                .starts_with(c)
        })
}

/// A token can start at byte `i` of `word` when the script changes there
/// or anywhere inside a CJK run (suffix tokens).
fn script_boundary(word: &str, i: usize) -> bool {
    let prev = word[..i].chars().next_back();
    let here = word[i..].chars().next();
    match (prev, here) {
        (Some(p), Some(h)) => text::is_cjk(h) || text::is_cjk(p) != text::is_cjk(h),
        _ => false,
    }
}

/// `(work_id, sort_title)` of works whose tokens are prefixed by every
/// term, shortest sort title first, limited in SQL.
#[cfg(test)]
async fn word_matches(
    conn: &Connection,
    terms: &[String],
    domain: &TursoValue,
    limit: i64,
) -> Result<Vec<(i64, String)>> {
    if terms.len() > 1
        && let Some(ranked) = intersect_word_postings(conn, terms, domain, limit).await?
    {
        return Ok(ranked);
    }
    let mut params: Vec<TursoValue> = Vec::new();
    let bound = |alias: &str, term: &str, params: &mut Vec<TursoValue>| -> String {
        params.push(text(term));
        let lo = params.len();
        match prefix_successor(term) {
            Some(hi) => {
                params.push(text(hi));
                format!(
                    "{alias}.token >= ?{lo} AND {alias}.token < ?{}",
                    params.len()
                )
            }
            None => format!("{alias}.token >= ?{lo}"),
        }
    };
    // Drive from the token range. Correlated checks must instead seek within
    // the current work, not rescan the global range for the next term.
    let mut sql = String::from(
        "SELECT t0.work_id, w.sort_title \
         FROM work_title_tokens t0 INDEXED BY sqlite_autoindex_work_title_tokens_1 \
         CROSS JOIN works w ON w.work_id = t0.work_id WHERE ",
    );
    sql.push_str(&bound("t0", &terms[0], &mut params));
    for (i, term) in terms.iter().enumerate().skip(1) {
        let alias = format!("t{i}");
        let cond = bound(&alias, term, &mut params);
        sql.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM work_title_tokens {alias} INDEXED BY idx_work_title_tokens_work \
             WHERE {alias}.work_id = t0.work_id AND {cond})"
        ));
    }
    params.push(domain.clone());
    sql.push_str(&format!(
        " AND (?{0} IS NULL OR w.domain = ?{0})",
        params.len()
    ));
    params.push(int(limit));
    sql.push_str(&format!(
        " GROUP BY t0.work_id ORDER BY length(w.sort_title), w.sort_title, t0.work_id LIMIT ?{}",
        params.len()
    ));
    let mut rows = conn
        .prepare_cached(&sql)
        .await?
        .query(params)
        .await
        .context("title token search failed")?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push((col_i64(&row, 0)?, col_text(&row, 1)?));
    }
    Ok(out)
}

/// On modest posting lists, intersect covering index scans without either
/// correlated seeks or SQLite's ephemeral B-trees. Larger lists fall back
/// to SQL without accumulating an unbounded set of IDs in Rust.
#[cfg(test)]
async fn intersect_word_postings(
    conn: &Connection,
    terms: &[String],
    domain: &TursoValue,
    limit: i64,
) -> Result<Option<Vec<(i64, String)>>> {
    let started_tx = conn.is_autocommit();
    if started_tx {
        conn.execute("BEGIN", ()).await?;
    }
    let result = intersect_word_postings_inner(conn, terms, domain, limit).await;
    if started_tx && !conn.is_autocommit() {
        let end_sql = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
        let _ = conn.execute(end_sql, ()).await;
    }
    result
}

#[cfg(test)]
async fn intersect_word_postings_inner(
    conn: &Connection,
    terms: &[String],
    domain: &TursoValue,
    limit: i64,
) -> Result<Option<Vec<(i64, String)>>> {
    const POSTING_LIMIT: usize = 4096;
    let mut prior: Option<HashSet<i64>> = None;
    let mut stmt = conn
        .prepare_cached(
            "SELECT work_id FROM work_title_tokens INDEXED BY sqlite_autoindex_work_title_tokens_1 \
         WHERE token >= ?1 AND token < ?2 LIMIT ?3",
        )
        .await?;
    for term in terms {
        let Some(hi) = prefix_successor(term) else {
            return Ok(None);
        };
        let mut rows = stmt
            .query((term.as_str(), hi, (POSTING_LIMIT + 1) as i64))
            .await?;
        let mut next = HashSet::new();
        let mut read = 0;
        while let Some(row) = rows.next().await? {
            read += 1;
            if read > POSTING_LIMIT {
                return Ok(None);
            }
            let id = col_i64(&row, 0)?;
            if prior.as_ref().is_none_or(|ids| ids.contains(&id)) {
                next.insert(id);
            }
        }
        if next.is_empty() {
            return Ok(Some(Vec::new()));
        }
        prior = Some(next);
    }
    let ids: Vec<_> = prior.into_iter().flatten().collect();
    let mut ranked = Vec::new();
    for chunk in ids.chunks(IN_CHUNK) {
        let mut params = vec![domain.clone()];
        params.extend(chunk.iter().copied().map(int));
        let list = padded_in(2, chunk.len(), &mut params);
        let mut rows = conn
            .prepare_cached(format!(
                "SELECT work_id, sort_title, length(sort_title) FROM works \
             WHERE work_id {list} AND (?1 IS NULL OR domain = ?1)",
            ))
            .await?
            .query(params)
            .await?;
        while let Some(row) = rows.next().await? {
            ranked.push((col_i64(&row, 2)?, col_text(&row, 1)?, col_i64(&row, 0)?));
        }
    }
    ranked.sort_unstable();
    ranked.truncate(limit as usize);
    Ok(Some(
        ranked
            .into_iter()
            .map(|(_, title, id)| (id, title))
            .collect(),
    ))
}

/// Rebuild the search tokens of one work from its canonical title and
/// every `work_titles` row.
/// Recompute the stored `norm_title` of every title of one work (used when
/// the tokenizer version, which also covers normalization, changes).
pub(super) async fn renormalize_titles(conn: &Connection, work_id: i64) -> Result<()> {
    let mut stale = Vec::new();
    let mut rows = conn
        .query(
            "SELECT title_kind, title, norm_title FROM work_titles WHERE work_id = ?1",
            (work_id,),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let (kind, title, norm) = (col_text(&row, 0)?, col_text(&row, 1)?, col_text(&row, 2)?);
        let fresh = normalize_title(&title);
        if fresh != norm {
            stale.push((kind, title, fresh));
        }
    }
    drop(rows);
    for (kind, title, fresh) in stale {
        conn.execute(
            "UPDATE work_titles SET norm_title = ?4 WHERE work_id = ?1 AND title_kind = ?2 AND title = ?3",
            (work_id, kind, title, fresh),
        )
        .await?;
    }
    Ok(())
}

/// Whether `work_id` holds at most [`MAX_WORK_TOKENS`] token rows, probed
/// once per transaction (`cache`).
async fn tx_tokens_bounded(
    conn: &Connection,
    work_id: i64,
    cache: &mut Option<bool>,
) -> Result<bool> {
    if let Some(bounded) = *cache {
        return Ok(bounded);
    }
    let mut rows = conn
        .prepare_cached(WORK_TOKEN_PROBE_SQL)
        .await?
        .query((work_id, (MAX_WORK_TOKENS + 1) as i64))
        .await?;
    let mut n = 0usize;
    while rows.next().await?.is_some() {
        n += 1;
    }
    let bounded = n <= MAX_WORK_TOKENS;
    *cache = Some(bounded);
    Ok(bounded)
}

pub(super) async fn reindex_tokens(conn: &Connection, work_id: i64) -> Result<()> {
    conn.prepare_cached("DELETE FROM work_title_tokens WHERE work_id = ?1")
        .await?
        .execute((work_id,))
        .await?;
    let mut norms = Vec::new();
    let mut rows = conn
        .query(
            "SELECT canonical_title FROM works WHERE work_id = ?1",
            (work_id,),
        )
        .await?;
    if let Some(row) = rows.next().await? {
        norms.push(normalize_title(&col_text(&row, 0)?));
    }
    drop(rows);
    let mut rows = conn
        .query(
            "SELECT norm_title FROM work_titles WHERE work_id = ?1",
            (work_id,),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        norms.push(col_text(&row, 0)?);
    }
    drop(rows);
    let mut tokens = Vec::new();
    for norm in &norms {
        title_tokens(norm, &mut tokens);
    }
    tokens.sort_unstable();
    tokens.dedup();
    insert_tokens(
        conn,
        tokens
            .into_iter()
            .map(|t| vec![text(t), int(work_id)])
            .collect(),
    )
    .await
}

pub(super) async fn fetch_work(conn: &Connection, work_id: i64) -> Result<Option<WorkRecord>> {
    let mut rows = conn
        .prepare_cached(&format!("SELECT {WORK_COLS} FROM works WHERE work_id = ?1"))
        .await?
        .query((work_id,))
        .await?;
    match rows.next().await? {
        Some(row) => decode_work(&row),
        None => Ok(None),
    }
}

pub(super) async fn fetch_works(
    conn: &Connection,
    ids: &[i64],
) -> Result<HashMap<i64, WorkRecord>> {
    let mut unique: Vec<i64> = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let mut out = HashMap::with_capacity(unique.len());
    for chunk in unique.chunks(IN_CHUNK) {
        let mut params: Vec<TursoValue> = chunk.iter().map(|id| int(*id)).collect();
        let sql = format!(
            "SELECT {WORK_COLS} FROM works WHERE work_id {}",
            padded_in(1, chunk.len(), &mut params)
        );
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        while let Some(row) = rows.next().await? {
            if let Some(work) = decode_work(&row)? {
                out.insert(work.work_id, work);
            }
        }
    }
    Ok(out)
}

async fn fetch_titles(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, Vec<WorkTitle>>> {
    let mut out: HashMap<i64, Vec<WorkTitle>> = HashMap::new();
    for chunk in ids.chunks(IN_CHUNK) {
        let mut params: Vec<TursoValue> = chunk.iter().map(|id| int(*id)).collect();
        let sql = format!(
            "SELECT work_id, title_kind, lang, title, norm_title FROM work_titles WHERE work_id {} \
             ORDER BY work_id, title_kind, title",
            padded_in(1, chunk.len(), &mut params)
        );
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        while let Some(row) = rows.next().await? {
            let Some(title_kind) = TitleKind::parse(&col_text(&row, 1)?) else {
                continue;
            };
            let work_id = col_i64(&row, 0)?;
            out.entry(work_id).or_default().push(WorkTitle {
                work_id,
                title_kind,
                lang: col_opt_text(&row, 2)?,
                title: col_text(&row, 3)?,
                norm_title: col_text(&row, 4)?,
            });
        }
    }
    Ok(out)
}

async fn work_domain(conn: &Connection, work_id: i64) -> Result<Option<WorkDomain>> {
    let mut rows = conn
        .prepare_cached("SELECT domain FROM works WHERE work_id = ?1")
        .await?
        .query((work_id,))
        .await?;
    match rows.next().await? {
        Some(row) => Ok(WorkDomain::parse(&col_text(&row, 0)?)),
        None => Ok(None),
    }
}

fn normalize_external_id(namespace: &str, external_id: &str) -> String {
    if namespace == "imdb" {
        external_id.trim().to_ascii_lowercase()
    } else {
        external_id.trim().to_string()
    }
}

async fn aliases_for_external_conn(
    conn: &Connection,
    namespace: &str,
    entity_kind: &str,
    external_id: &str,
) -> Result<Vec<EntityAlias>> {
    let external_id = normalize_external_id(namespace, external_id);
    let mut rows = conn
        .prepare_cached(&format!(
            "SELECT {ALIAS_COLS} FROM entity_aliases WHERE namespace = ?1 AND entity_kind = ?2 AND external_id = ?3 \
             ORDER BY alias_id"
        ))
        .await?
        .query((namespace.to_string(), entity_kind.to_string(), external_id))
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.extend(decode_alias(&row)?);
    }
    Ok(out)
}

fn decode_tag(row: &crate::sqlite::Row) -> Result<WorkTag> {
    Ok(WorkTag {
        work_id: col_i64(row, 0)?,
        tag_slug: col_text(row, 1)?,
        tag_name: col_text(row, 2)?,
        category: col_opt_text(row, 3)?,
        rank: u8::try_from(col_i64(row, 4)?.clamp(0, 100)).unwrap_or(100),
        is_spoiler: col_i64(row, 5)? != 0,
    })
}

/// Work endpoints are stored in canonical decimal form.
fn canonical_endpoint(kind: EdgeNodeKind, id: &str) -> Result<String> {
    Ok(match kind {
        EdgeNodeKind::Work => work_id_of(id.trim())?.to_string(),
        _ => id.trim().to_string(),
    })
}

#[derive(Clone, Copy)]
enum Side {
    Src,
    Dst,
}

/// `?{first}, ?{first+1}, ...` IN list.
fn in_clause_from(len: usize, first: usize) -> String {
    let list: Vec<String> = (first..first + len).map(|i| format!("?{i}")).collect();
    format!("IN ({})", list.join(", "))
}

/// Edges whose `side` endpoint is `(kind, id)` for any id in `ids`.
async fn edges_conn(
    conn: &Connection,
    side: Side,
    kind: EdgeNodeKind,
    ids: &[String],
    kinds: &[EdgeKind],
) -> Result<Vec<EntityEdge>> {
    let (kind_col, id_col) = match side {
        Side::Src => ("src_kind", "src_id"),
        Side::Dst => ("dst_kind", "dst_id"),
    };
    let mut out = Vec::new();
    for chunk in ids.chunks(IN_CHUNK) {
        let mut params = vec![text(kind.as_str())];
        params.extend(chunk.iter().map(|id| text(id.clone())));
        let mut sql = format!(
            "SELECT {EDGE_COLS} FROM entity_edges WHERE {kind_col} = ?1 AND {id_col} {}",
            padded_in(2, chunk.len(), &mut params)
        );
        if !kinds.is_empty() {
            sql.push_str(&format!(
                " AND edge_kind {}",
                in_clause_from(kinds.len(), params.len() + 1)
            ));
            params.extend(kinds.iter().map(|k| text(k.as_str())));
        }
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        while let Some(row) = rows.next().await? {
            out.extend(decode_edge(&row)?);
        }
    }
    Ok(out)
}

async fn franchise_spine_conn(conn: &Connection, work_id: i64) -> Result<FranchiseSpine> {
    let Some(start) = fetch_work(conn, work_id).await? else {
        return Ok(FranchiseSpine::default());
    };
    let franchise = if start.entity_kind == EntityKind::Franchise {
        Some(start.clone())
    } else {
        let mut parents = edges_conn(
            conn,
            Side::Src,
            EdgeNodeKind::Work,
            &[start.work_id.to_string()],
            &[EdgeKind::PartOfFranchise],
        )
        .await?;
        parents.sort_by(|a, b| {
            b.weight.total_cmp(&a.weight).then_with(|| {
                a.dst_id
                    .parse::<i64>()
                    .unwrap_or(i64::MAX)
                    .cmp(&b.dst_id.parse().unwrap_or(i64::MAX))
            })
        });
        match parents.first() {
            Some(edge) => fetch_work(conn, work_id_of(&edge.dst_id)?).await?,
            None => None,
        }
    };
    let mut ordinals: HashMap<i64, Option<i64>> = HashMap::new();
    if let Some(f) = &franchise {
        for edge in edges_conn(
            conn,
            Side::Dst,
            EdgeNodeKind::Work,
            &[f.work_id.to_string()],
            &[EdgeKind::PartOfFranchise],
        )
        .await?
        {
            if let Ok(id) = work_id_of(&edge.src_id) {
                ordinals.insert(id, edge.ordinal);
            }
        }
    }
    // The cap covers direct members too: keep the first MAX_SPINE_WORKS in
    // franchise order (ordinal, then id; unordered last).
    let mut members: Vec<(i64, Option<i64>)> = ordinals.iter().map(|(id, o)| (*id, *o)).collect();
    members.sort_unstable_by_key(|&(id, ordinal)| (ordinal.unwrap_or(i64::MAX), id));
    let mut truncated = false;
    let mut visited: HashSet<i64> = HashSet::new();
    if start.entity_kind != EntityKind::Franchise {
        visited.insert(start.work_id);
    }
    for (id, _) in members {
        if visited.contains(&id) {
            continue;
        }
        if visited.len() >= MAX_SPINE_WORKS {
            truncated = true;
            break;
        }
        visited.insert(id);
    }
    let mut frontier: Vec<i64> = visited.iter().copied().collect();
    frontier.sort_unstable();
    let chain = [EdgeKind::SequelTo, EdgeKind::PrequelTo];
    let mut before_after: HashSet<(i64, i64)> = HashSet::new();
    while !frontier.is_empty() {
        let ids: Vec<String> = frontier.iter().map(i64::to_string).collect();
        let mut edges = edges_conn(conn, Side::Src, EdgeNodeKind::Work, &ids, &chain).await?;
        edges.extend(edges_conn(conn, Side::Dst, EdgeNodeKind::Work, &ids, &chain).await?);
        // Deterministic traversal (and cap) regardless of SQL row order.
        edges.sort_by(|a, b| {
            (&a.src_id, a.edge_kind, &a.dst_id).cmp(&(&b.src_id, b.edge_kind, &b.dst_id))
        });
        edges.dedup();
        let mut next = Vec::new();
        for edge in edges {
            if edge.src_kind != EdgeNodeKind::Work || edge.dst_kind != EdgeNodeKind::Work {
                continue;
            }
            let (Ok(src), Ok(dst)) = (work_id_of(&edge.src_id), work_id_of(&edge.dst_id)) else {
                continue;
            };
            before_after.insert(match edge.edge_kind {
                EdgeKind::SequelTo => (dst, src),
                _ => (src, dst),
            });
            for id in [src, dst] {
                if !visited.contains(&id) {
                    if visited.len() >= MAX_SPINE_WORKS {
                        truncated = true;
                        continue;
                    }
                    visited.insert(id);
                    next.push(id);
                }
            }
        }
        next.sort_unstable();
        frontier = next;
    }
    let ids: Vec<i64> = visited.iter().copied().collect();
    let works = fetch_works(conn, &ids).await?;
    let nodes: Vec<(i64, (i64, u16, i64))> = works
        .values()
        .filter(|w| w.entity_kind != EntityKind::Franchise)
        .map(|w| {
            let ordinal = ordinals.get(&w.work_id).copied().flatten();
            (
                w.work_id,
                (
                    ordinal.unwrap_or(i64::MAX),
                    w.year.unwrap_or(u16::MAX),
                    w.work_id,
                ),
            )
        })
        .collect();
    let edges: Vec<(i64, i64)> = before_after.into_iter().collect();
    let (order, cycle_broken) = order_spine(&nodes, &edges);
    let entries = order
        .into_iter()
        .filter_map(|id| {
            let work = works.get(&id)?.clone();
            Some(SpineEntry {
                ordinal: ordinals.get(&id).copied().flatten(),
                work,
            })
        })
        .collect();
    Ok(FranchiseSpine {
        franchise,
        entries,
        cycle_broken,
        truncated,
    })
}

fn native_receipt_upsert_sql() -> String {
    format!(
        "INSERT INTO watch_receipts ({RECEIPT_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
         ON CONFLICT (viewer_id, work_id, unit_kind, season_num, unit_start, unit_end, cut) DO UPDATE SET \
         position_secs = excluded.position_secs, duration_secs = excluded.duration_secs, percent = excluded.percent, \
         watched = excluded.watched, source_print = excluded.source_print, last_played = excluded.last_played \
         WHERE watch_receipts.last_played <= excluded.last_played AND ( \
            watch_receipts.position_secs IS NOT excluded.position_secs \
            OR watch_receipts.duration_secs IS NOT excluded.duration_secs \
            OR watch_receipts.percent IS NOT excluded.percent \
            OR watch_receipts.watched IS NOT excluded.watched \
            OR watch_receipts.source_print IS NOT excluded.source_print \
            OR watch_receipts.last_played IS NOT excluded.last_played)"
    )
}

/// Items resolved per connection-lock acquisition in [`VelvetDb::resolve_identities`].
pub(crate) const IDENTITY_CHUNK: usize = 256;

async fn aliases_for_externals_conn(
    conn: &Connection,
    namespace: &str,
    entity_kind: &str,
    external_ids: &[&str],
) -> Result<HashMap<String, Vec<EntityAlias>>> {
    let mut out: HashMap<String, Vec<EntityAlias>> = HashMap::new();
    if external_ids.is_empty() {
        return Ok(out);
    }
    let mut ids: Vec<_> = external_ids
        .iter()
        .map(|id| normalize_external_id(namespace, id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    for chunk in ids.chunks(IN_CHUNK) {
        let mut params = vec![text(namespace), text(entity_kind)];
        params.extend(chunk.iter().map(|id| text(id.as_str())));
        let sql = format!(
            "SELECT {ALIAS_COLS} FROM entity_aliases \
             WHERE namespace = ?1 AND entity_kind = ?2 AND external_id {} \
             ORDER BY external_id, alias_id",
            padded_in(3, chunk.len(), &mut params)
        );
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        while let Some(row) = rows.next().await? {
            if let Some(alias) = decode_alias(&row)? {
                out.entry(alias.external_id.clone())
                    .or_default()
                    .push(alias);
            }
        }
    }
    Ok(out)
}

/// Aliases of `work_ids` grouped by work (same order as `get_aliases_for_work`).
async fn aliases_for_works_conn(
    conn: &Connection,
    work_ids: &[i64],
) -> Result<HashMap<i64, Vec<EntityAlias>>> {
    let mut unique = work_ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let mut out: HashMap<i64, Vec<EntityAlias>> = HashMap::with_capacity(unique.len());
    for chunk in unique.chunks(IN_CHUNK) {
        let mut params: Vec<TursoValue> = chunk.iter().copied().map(int).collect();
        let sql = format!(
            "SELECT {ALIAS_COLS} FROM entity_aliases WHERE work_id {} \
             ORDER BY work_id, namespace, entity_kind, external_id, alias_id",
            padded_in(1, chunk.len(), &mut params)
        );
        let mut rows = conn.prepare_cached(&sql).await?.query(params).await?;
        while let Some(row) = rows.next().await? {
            if let Some(alias) = decode_alias(&row)? {
                out.entry(alias.work_id).or_default().push(alias);
            }
        }
    }
    Ok(out)
}

/// Resolve one chunk of identity queries on a held connection. Every lookup
/// a per-item resolution would issue is fetched once (grouped by namespace and
/// entity kind), then each item runs the per-item decision rules in memory.
async fn resolve_identity_chunk(
    conn: &Connection,
    queries: &[IdentityQuery],
) -> Result<Vec<IdentityMatch>> {
    type Lookup = HashMap<(&'static str, String), Vec<EntityAlias>>;
    async fn fetch(
        conn: &Connection,
        ns: &'static str,
        wanted: Vec<(&'static str, String)>,
    ) -> Result<Lookup> {
        let mut by_entity: HashMap<&'static str, Vec<String>> = HashMap::new();
        for (entity, id) in wanted {
            by_entity.entry(entity).or_default().push(id);
        }
        let mut out = Lookup::new();
        for (entity, ids) in by_entity {
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            for (id, aliases) in aliases_for_externals_conn(conn, ns, entity, &refs).await? {
                out.insert((entity, id), aliases);
            }
        }
        Ok(out)
    }
    let resolve =
        |lookup: &Lookup, ns: &str, entity: &'static str, raw: &str, hint: Option<EpisodeHint>| {
            let key = (entity, normalize_external_id(ns, raw));
            choose_alias(lookup.get(&key).cloned().unwrap_or_default(), hint).work_id()
        };

    let tmdb_ids: Vec<_> = queries
        .iter()
        .filter_map(|q| q.tmdb.map(|t| (q.entity, t.to_string())))
        .collect();
    let imdb_ids: Vec<_> = queries
        .iter()
        .filter_map(|q| q.imdb.clone().map(|i| (q.entity, i)))
        .collect();
    let tmdb = fetch(conn, "tmdb", tmdb_ids).await?;
    let imdb = fetch(conn, "imdb", imdb_ids).await?;

    // TMDb, then IMDb (a disagreement quarantines the item).
    let mut works: Vec<Option<i64>> = Vec::with_capacity(queries.len());
    let mut conflict = vec![false; queries.len()];
    for (n, q) in queries.iter().enumerate() {
        let mut work = q
            .tmdb
            .and_then(|t| resolve(&tmdb, "tmdb", q.entity, &t.to_string(), q.hint));
        if let Some(i) = q.imdb.as_deref() {
            let imdb_work = resolve(&imdb, "imdb", q.entity, i, q.hint);
            if work.is_some() && imdb_work.is_some() && work != imdb_work {
                conflict[n] = true;
            }
            work = work.or(imdb_work);
        }
        works.push(work);
    }

    // TVDb only for items TMDb/IMDb left unresolved.
    let tvdb_ids: Vec<_> = queries
        .iter()
        .zip(&works)
        .zip(&conflict)
        .filter(|((q, w), c)| w.is_none() && !**c && q.tvdb.is_some())
        .map(|((q, _), _)| (q.entity, q.tvdb.unwrap_or_default().to_string()))
        .collect();
    if !tvdb_ids.is_empty() {
        let tvdb = fetch(conn, "tvdb", tvdb_ids).await?;
        for (n, q) in queries.iter().enumerate() {
            if works[n].is_none()
                && !conflict[n]
                && let Some(t) = q.tvdb
            {
                works[n] = resolve(&tvdb, "tvdb", q.entity, &t.to_string(), q.hint);
            }
        }
    }

    // A unique exact title only when no TMDb/IMDb id is known at all.
    let mut titles: HashMap<(String, &'static str, Option<i64>), Option<i64>> = HashMap::new();
    for (n, q) in queries.iter().enumerate() {
        if works[n].is_some() || conflict[n] || q.tmdb.is_some() || q.imdb.is_some() {
            continue;
        }
        let key = (q.title.clone(), q.domain, q.year);
        let work = match titles.get(&key) {
            Some(found) => *found,
            None => {
                let found = match crate::local::title_works_conn(conn, &q.title, q.domain, q.year)
                    .await?
                    .as_slice()
                {
                    [one] => Some(*one),
                    _ => None,
                };
                titles.insert(key, found);
                found
            }
        };
        works[n] = work;
    }

    let resolved: Vec<i64> = works
        .iter()
        .zip(&conflict)
        .filter(|(_, c)| !**c)
        .filter_map(|(w, _)| *w)
        .collect();
    let aliases = aliases_for_works_conn(conn, &resolved).await?;
    Ok(queries
        .iter()
        .enumerate()
        .map(|(n, q)| {
            if conflict[n] {
                return IdentityMatch {
                    conflict: true,
                    ..IdentityMatch::default()
                };
            }
            let work_id = works[n];
            let mut tmdb_out = q.tmdb;
            let mut imdb_out = q.imdb.clone();
            if let Some(wid) = work_id {
                let empty = Vec::new();
                let list = aliases.get(&wid).unwrap_or(&empty);
                let unambiguous = |ns: &str| {
                    let mut ids = list
                        .iter()
                        .filter(|a| {
                            a.namespace == ns
                                && a.entity_kind == q.entity
                                && a.span.is_none()
                                && a.state == velvet_proto::works::AliasState::Confirmed
                        })
                        .map(|a| a.external_id.as_str());
                    let first = ids.next()?;
                    ids.all(|id| id == first).then_some(first)
                };
                tmdb_out = tmdb_out.or_else(|| {
                    unambiguous("tmdb")
                        .and_then(|s| s.trim().parse::<i64>().ok().filter(|&n| n > 0))
                });
                if imdb_out.is_none() {
                    imdb_out = unambiguous("imdb").map(str::to_owned);
                }
            }
            IdentityMatch {
                work_id,
                tmdb: tmdb_out,
                imdb: imdb_out,
                conflict: false,
            }
        })
        .collect())
}
