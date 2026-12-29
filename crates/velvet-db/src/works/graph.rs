//! Wave 3A: the read side of the lazy crew/collection graph.
//!
//! * `entity_names` / `entity_name_tokens` give every high-signal credit
//!   node (directors, creators, composers, cinematographers, studios,
//!   collections) a display name and prefix-searchable tokens, written in
//!   the same transaction as the edge that introduced it.
//! * [`VelvetDb::work_connections`] answers the Detail Connection Strip.
//! * [`VelvetDb::connection_members`] answers a Connection Wall's local
//!   half.
//! * [`VelvetDb::recall`] is the sub-50 ms local-first search tier: title
//!   tokens, entity names, works reached through a matched entity, and
//!   spoiler-safe tags from a single committed search snapshot.
//!
//! Nothing here crawls: the graph only holds what hydration of viewed and
//! warm titles wrote.

use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;

use crate::sqlite::Connection;
#[cfg(test)]
use crate::sqlite::Value as TursoValue;
use anyhow::{Context, Result};
use chrono::Utc;
use velvet_proto::{
    ConnectionRole, EdgeKind, EdgeNodeKind, EntityHop, WorkConnection, WorkRecord,
    select_connections,
};

use super::api::fetch_works;
#[cfg(test)]
use super::text::{TitleForm, prefix_successor, query_terms, whole_title_token};
use super::text::{normalize_title, title_tokens};
use super::{MatchTier, VelvetDb, col_i64, col_opt_i64, col_text, int, text};

pub(crate) const GRAPH_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS entity_names (
    node_kind       TEXT NOT NULL,
    node_id         TEXT NOT NULL,
    name            TEXT NOT NULL,
    norm_name       TEXT NOT NULL,
    provider_titles INTEGER NOT NULL DEFAULT 0,
    updated_at      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (node_kind, node_id)
);

CREATE TABLE IF NOT EXISTS entity_name_tokens (
    token     TEXT NOT NULL,
    node_kind TEXT NOT NULL,
    node_id   TEXT NOT NULL,
    PRIMARY KEY (token, node_kind, node_id)
);
CREATE INDEX IF NOT EXISTS idx_entity_name_tokens_node ON entity_name_tokens(node_kind, node_id);
"#;

/// Most entity candidates one recall probe reads.
pub(super) const ENTITY_PROBE_CAP: usize = 24;
/// Most Entity Hops a recall answer carries.
pub const MAX_RECALL_HOPS: usize = 3;
/// Most members a Connection Wall reads from the local graph.
pub(super) const WALL_MEMBER_CAP: usize = 500;
/// Shortest normalized query that probes tags (shorter ones are noise).
pub(super) const MIN_TAG_QUERY_CHARS: usize = 3;
/// Longest display name kept for an entity.
const MAX_ENTITY_NAME_BYTES: usize = 256;

/// The edge kinds that carry a [`ConnectionRole`], as SQL literals.
fn role_kinds_sql() -> String {
    ConnectionRole::ALL
        .iter()
        .map(|r| format!("'{}'", r.as_str()))
        .collect::<Vec<_>>()
        .join(",")
}

/// One member of a Connection Wall's local half.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionMembers {
    pub role: ConnectionRole,
    pub name: String,
    /// The provider's own title count, when hydration recorded one.
    pub provider_titles: u32,
    /// Works joined through the graph, in no particular order.
    pub works: Vec<WorkRecord>,
}

/// Why a work is in a recall answer (ranking order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RecallVia {
    Title(MatchTier),
    /// Reached through the leading Entity Hop (`villeneuve` → his films).
    Entity,
    /// A spoiler-safe tag matched (`is_spoiler = 0`).
    Tag,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecallWork {
    pub work: WorkRecord,
    pub via: RecallVia,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecallHits {
    pub works: Vec<RecallWork>,
    pub entities: Vec<EntityHop>,
}

fn clamp_name(name: &str) -> &str {
    let name = name.trim();
    if name.len() <= MAX_ENTITY_NAME_BYTES {
        return name;
    }
    let mut end = MAX_ENTITY_NAME_BYTES;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

pub(super) fn tag_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

pub(super) fn count_u32(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}

/// A down-level writer can add edges without touching the schema cookie.
/// Keep this data repair available even on a schema-fast open.
pub(crate) async fn needs_entity_name_backfill(conn: &Connection) -> Result<bool> {
    let sql = format!(
        "SELECT CASE WHEN EXISTS (SELECT 1 FROM entity_names) THEN 0 ELSE EXISTS (
            SELECT 1 FROM entity_edges WHERE src_kind = 'work' AND edge_kind IN ({})
         ) END",
        role_kinds_sql()
    );
    let row = conn.prepare_cached(&sql).await?.query_row(()).await?;
    Ok(col_i64(&row, 0)? != 0)
}

/// Create the graph tables and, once, backfill names for credit edges
/// written before names existed.
pub(crate) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(GRAPH_SCHEMA)
        .await
        .context("failed to migrate the entity name schema")?;
    let mut rows = conn.query("SELECT 1 FROM entity_names LIMIT 1", ()).await?;
    let has_names = rows.next().await?.is_some();
    drop(rows);
    if has_names {
        return Ok(());
    }
    let sql = format!(
        "SELECT dst_kind, dst_id, metadata_json FROM entity_edges WHERE src_kind = 'work' AND edge_kind IN ({})",
        role_kinds_sql()
    );
    let mut rows = conn.query(&sql, ()).await?;
    let mut named: HashMap<(String, String), String> = HashMap::new();
    while let Some(row) = rows.next().await? {
        let (kind, id, meta) = (col_text(&row, 0)?, col_text(&row, 1)?, col_text(&row, 2)?);
        let name = serde_json::from_str::<serde_json::Value>(&meta)
            .ok()
            .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
            .unwrap_or_default();
        if !name.trim().is_empty() {
            named.entry((kind, id)).or_insert(name);
        }
    }
    drop(rows);
    // The outer schema transaction includes this backfill.
    for ((kind, id), name) in &named {
        let Some(kind) = EdgeNodeKind::parse(kind) else {
            continue;
        };
        tx_upsert_entity_name(conn, kind, id, name).await?;
    }
    if !named.is_empty() {
        tracing::info!(
            names = named.len(),
            "backfilled entity names from credit edges"
        );
    }
    Ok(())
}

/// Insert or rename one entity and rebuild its name tokens. Must run inside
/// a write transaction. A no-op when the stored name is already `name`.
pub(crate) async fn tx_upsert_entity_name(
    conn: &Connection,
    kind: EdgeNodeKind,
    id: &str,
    name: &str,
) -> Result<()> {
    let name = clamp_name(name);
    let norm = normalize_title(name);
    if norm.is_empty() || id.trim().is_empty() {
        return Ok(());
    }
    let mut rows = conn
        .prepare_cached("SELECT name FROM entity_names WHERE node_kind = ?1 AND node_id = ?2")
        .await?
        .query(vec![text(kind.as_str()), text(id)])
        .await?;
    let existing = match rows.next().await? {
        Some(row) => Some(col_text(&row, 0)?),
        None => None,
    };
    drop(rows);
    if existing.as_deref() == Some(name) {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO entity_names (node_kind, node_id, name, norm_name, provider_titles, updated_at) \
         VALUES (?1, ?2, ?3, ?4, 0, ?5) \
         ON CONFLICT (node_kind, node_id) DO UPDATE SET name = excluded.name, \
         norm_name = excluded.norm_name, updated_at = excluded.updated_at",
    )
    .await?
    .execute(vec![
        text(kind.as_str()),
        text(id),
        text(name),
        text(norm.clone()),
        int(Utc::now().timestamp()),
    ])
    .await
    .context("failed to upsert entity name")?;
    conn.prepare_cached("DELETE FROM entity_name_tokens WHERE node_kind = ?1 AND node_id = ?2")
        .await?
        .execute(vec![text(kind.as_str()), text(id)])
        .await?;
    let mut tokens = Vec::new();
    title_tokens(&norm, &mut tokens);
    for token in tokens {
        conn.prepare_cached(
            "INSERT OR IGNORE INTO entity_name_tokens (token, node_kind, node_id) VALUES (?1, ?2, ?3)",
        )
        .await?
        .execute(vec![text(token), text(kind.as_str()), text(id)])
        .await?;
    }
    Ok(())
}

async fn entity_name_row(
    conn: &Connection,
    kind: EdgeNodeKind,
    id: &str,
) -> Result<Option<(String, u32)>> {
    let mut rows = conn
        .prepare_cached(
            "SELECT name, provider_titles FROM entity_names WHERE node_kind = ?1 AND node_id = ?2",
        )
        .await?
        .query(vec![text(kind.as_str()), text(id)])
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some((col_text(&row, 0)?, count_u32(col_i64(&row, 1)?))),
        None => None,
    })
}

/// Local works joined to a node through one role (`COUNT(*)` is exact: the
/// edge primary key makes each (work, kind, node) unique).
async fn local_title_count(
    conn: &Connection,
    kind: EdgeNodeKind,
    id: &str,
    role: ConnectionRole,
) -> Result<u32> {
    let mut rows = conn
        .prepare_cached(
            "SELECT COUNT(*) FROM entity_edges WHERE dst_kind = ?1 AND dst_id = ?2 AND edge_kind = ?3",
        )
        .await?
        .query(vec![text(kind.as_str()), text(id), text(role.as_str())])
        .await?;
    Ok(match rows.next().await? {
        Some(row) => count_u32(col_i64(&row, 0)?),
        None => 0,
    })
}

/// Per-role local counts for one node (roles with no edges omitted), in
/// [`ConnectionRole::ALL`] order.
async fn role_counts(
    conn: &Connection,
    kind: EdgeNodeKind,
    id: &str,
) -> Result<Vec<(ConnectionRole, u32)>> {
    let mut rows = conn
        .prepare_cached(
            "SELECT edge_kind, COUNT(*) FROM entity_edges WHERE dst_kind = ?1 AND dst_id = ?2 GROUP BY edge_kind",
        )
        .await?
        .query(vec![text(kind.as_str()), text(id)])
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let Some(role) = EdgeKind::parse(&col_text(&row, 0)?).and_then(ConnectionRole::from_edge)
        else {
            continue;
        };
        if role.node_kind() == kind {
            out.push((role, count_u32(col_i64(&row, 1)?)));
        }
    }
    out.sort_by_key(|(role, _)| ConnectionRole::ALL.iter().position(|r| r == role));
    Ok(out)
}

/// The role a node is best known for: most local titles, ties in
/// [`ConnectionRole::ALL`] order.
pub(super) fn dominant(counts: &[(ConnectionRole, u32)]) -> Option<(ConnectionRole, u32)> {
    let mut best: Option<(ConnectionRole, u32)> = None;
    for &(role, n) in counts {
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((role, n));
        }
    }
    best
}

impl VelvetDb {
    /// Record the provider's own title count for a node (filmography size,
    /// collection parts, company catalog), creating the name row when
    /// needed. Used by connection hydration so a fresh title's strip is not
    /// thinned to nothing before the household owns two of its films.
    pub async fn set_entity_provider_titles(
        &self,
        kind: EdgeNodeKind,
        id: &str,
        name: &str,
        titles: u32,
    ) -> Result<()> {
        self.lens_write_tx("set entity provider titles", async |conn: &Connection| {
            tx_upsert_entity_name(conn, kind, id, name).await?;
            conn.prepare_cached(
                "UPDATE entity_names SET provider_titles = ?3, updated_at = ?4 WHERE node_kind = ?1 AND node_id = ?2",
            )
            .await?
            .execute(vec![
                text(kind.as_str()),
                text(id),
                int(i64::from(titles)),
                int(Utc::now().timestamp()),
            ])
            .await?;
            Ok(())
        })
        .await
    }

    /// Display name and provider title count of a node.
    pub async fn entity_name(&self, kind: EdgeNodeKind, id: &str) -> Result<Option<(String, u32)>> {
        let conn = self.lock_conn().await?;
        entity_name_row(&conn, kind, id).await
    }

    /// The Detail Connection Strip for a work: high-signal roles only,
    /// thin connections (fewer than two known/provider titles) dropped,
    /// capped at four in fixed slot order.
    pub async fn work_connections(&self, work_id: i64) -> Result<Vec<WorkConnection>> {
        let conn = self.lock_conn().await?;
        let sql = format!(
            "SELECT edge_kind, dst_kind, dst_id, ordinal, metadata_json FROM entity_edges \
             WHERE src_kind = 'work' AND src_id = ?1 AND edge_kind IN ({})",
            role_kinds_sql()
        );
        let mut rows = conn
            .prepare_cached(&sql)
            .await?
            .query(vec![text(work_id.to_string())])
            .await?;
        // (slot, ordinal, role, node kind, node id, edge name)
        let mut edges = Vec::new();
        while let Some(row) = rows.next().await? {
            let Some(role) =
                EdgeKind::parse(&col_text(&row, 0)?).and_then(ConnectionRole::from_edge)
            else {
                continue;
            };
            let Some(slot) = role.slot() else { continue };
            let Some(kind) = EdgeNodeKind::parse(&col_text(&row, 1)?) else {
                continue;
            };
            let id = col_text(&row, 2)?;
            let ordinal = col_opt_i64(&row, 3)?.unwrap_or(i64::MAX);
            let name = serde_json::from_str::<serde_json::Value>(&col_text(&row, 4)?)
                .ok()
                .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .unwrap_or_default();
            // Directed-by outranks created-by inside slot 0.
            let role_rank = ConnectionRole::ALL.iter().position(|r| *r == role);
            edges.push(((slot, role_rank, ordinal), role, kind, id, name));
        }
        drop(rows);
        edges.sort_by(|a, b| (&a.0, &a.3).cmp(&(&b.0, &b.3)));
        let mut candidates = Vec::with_capacity(edges.len());
        for (_, role, kind, id, edge_name) in edges {
            let (name, provider) = entity_name_row(&conn, kind, &id)
                .await?
                .unwrap_or((edge_name, 0));
            let local = local_title_count(&conn, kind, &id, role).await?;
            candidates.push(WorkConnection::new(
                role,
                kind,
                id,
                name,
                local.max(provider),
            ));
        }
        Ok(select_connections(candidates))
    }

    /// A Connection Wall's local half: every work joined to the node through
    /// `role` (or, without one, the role it is best known for), its display
    /// name, and the provider's title count. `None` when the node is
    /// unknown locally.
    pub async fn connection_members(
        &self,
        kind: EdgeNodeKind,
        id: &str,
        role: Option<ConnectionRole>,
    ) -> Result<Option<ConnectionMembers>> {
        let conn = self.lock_conn().await?;
        let counts = role_counts(&conn, kind, id).await?;
        let named = entity_name_row(&conn, kind, id).await?;
        let role = match role {
            Some(r) if r.node_kind() == kind => r,
            Some(_) => return Ok(None),
            None => match dominant(&counts) {
                Some((r, _)) => r,
                None if named.is_some() => match kind {
                    EdgeNodeKind::Studio => ConnectionRole::ProducedBy,
                    EdgeNodeKind::Collection => ConnectionRole::InCollection,
                    _ => ConnectionRole::DirectedBy,
                },
                None => return Ok(None),
            },
        };
        let mut rows = conn
            .prepare_cached(
                "SELECT src_id, metadata_json FROM entity_edges \
                 WHERE dst_kind = ?1 AND dst_id = ?2 AND edge_kind = ?3 AND src_kind = 'work' LIMIT ?4",
            )
            .await?
            .query(vec![
                text(kind.as_str()),
                text(id),
                text(role.as_str()),
                int(WALL_MEMBER_CAP as i64),
            ])
            .await?;
        let mut ids = Vec::new();
        let mut edge_name = String::new();
        while let Some(row) = rows.next().await? {
            if let Ok(wid) = col_text(&row, 0)?.parse::<i64>() {
                ids.push(wid);
            }
            if edge_name.is_empty() {
                edge_name = serde_json::from_str::<serde_json::Value>(&col_text(&row, 1)?)
                    .ok()
                    .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
                    .unwrap_or_default();
            }
        }
        drop(rows);
        let (name, provider_titles) = named.unwrap_or((edge_name, 0));
        if ids.is_empty() && name.is_empty() {
            return Ok(None);
        }
        let mut found = fetch_works(&conn, &ids).await?;
        let works = ids.iter().filter_map(|id| found.remove(id)).collect();
        Ok(Some(ConnectionMembers {
            role,
            name,
            provider_titles,
            works,
        }))
    }

    /// Local-first recall across English/Romaji/Native titles,
    /// normalized tokens and prefixes, entity names (directors, composers,
    /// cinematographers, studios, networks, collections), and spoiler-safe
    /// tags. Works come title matches first, then works of the leading
    /// Entity Hop, then tag matches; at most `limit` works and
    /// [`MAX_RECALL_HOPS`] hops.
    pub async fn recall(&self, query: &str, limit: usize) -> Result<RecallHits> {
        let norm = normalize_title(query);
        if norm.is_empty() || limit == 0 {
            return Ok(RecallHits::default());
        }
        Ok(self.title_index().await?.recall(query, &norm, limit))
    }

    #[cfg(test)]
    pub(super) async fn recall_sql(&self, query: &str, limit: usize) -> Result<RecallHits> {
        let q_norm = normalize_title(query);
        if q_norm.is_empty() || limit == 0 {
            return Ok(RecallHits::default());
        }
        let title_hits = self.search_works_sql(query, None, limit).await?;
        let conn = self.lock_conn().await?;
        let mut out = RecallHits::default();
        let mut seen: HashSet<i64> = HashSet::new();
        for hit in title_hits {
            if seen.insert(hit.work.work_id) {
                out.works.push(RecallWork {
                    work: hit.work,
                    via: RecallVia::Title(hit.tier),
                });
            }
        }

        // Entity names: whole-name prefixes first, then every-term matches.
        let (terms, compact) = query_terms(query);
        let mut nodes: Vec<(bool, EdgeNodeKind, String)> = Vec::new();
        let mut node_seen: HashSet<(EdgeNodeKind, String)> = HashSet::new();
        let probe = whole_title_token(TitleForm::Full, &q_norm);
        if let Some(upper) = prefix_successor(&probe) {
            let mut rows = conn
                .prepare_cached(
                    "SELECT node_kind, node_id FROM entity_name_tokens WHERE token >= ?1 AND token < ?2 \
                     ORDER BY length(token), token LIMIT ?3",
                )
                .await?
                .query(vec![text(probe), text(upper), int(ENTITY_PROBE_CAP as i64)])
                .await?;
            while let Some(row) = rows.next().await? {
                if let Some(kind) = EdgeNodeKind::parse(&col_text(&row, 0)?) {
                    let id = col_text(&row, 1)?;
                    if node_seen.insert((kind, id.clone())) {
                        nodes.push((true, kind, id));
                    }
                }
            }
        }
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
            for (kind, id) in entity_word_matches(&conn, probe, ENTITY_PROBE_CAP as i64).await? {
                if node_seen.insert((kind, id.clone())) {
                    nodes.push((false, kind, id));
                }
            }
        }
        // (whole-name prefix, titles, name) per node with high-signal edges.
        let mut hops: Vec<(bool, EntityHop)> = Vec::new();
        for (whole, kind, id) in nodes {
            let counts = role_counts(&conn, kind, &id).await?;
            let Some((role, local)) = dominant(&counts) else {
                continue;
            };
            let Some((name, provider)) = entity_name_row(&conn, kind, &id).await? else {
                continue;
            };
            hops.push((
                whole,
                EntityHop::new(role, kind, id, name, local.max(provider)),
            ));
        }
        hops.sort_by(|a, b| {
            (!a.0, std::cmp::Reverse(a.1.titles), &a.1.name, &a.1.id).cmp(&(
                !b.0,
                std::cmp::Reverse(b.1.titles),
                &b.1.name,
                &b.1.id,
            ))
        });
        hops.truncate(MAX_RECALL_HOPS);
        out.entities = hops.into_iter().map(|(_, h)| h).collect();

        // Works of the leading hop ("villeneuve" → his films), newest first.
        if out.works.len() < limit
            && let Some(lead) = out.entities.first()
        {
            let mut rows = conn
                .prepare_cached(
                    "SELECT src_id FROM entity_edges WHERE dst_kind = ?1 AND dst_id = ?2 AND edge_kind = ?3 \
                     AND src_kind = 'work' LIMIT ?4",
                )
                .await?
                .query(vec![
                    text(lead.kind.as_str()),
                    text(lead.id.clone()),
                    text(lead.role.as_str()),
                    int(WALL_MEMBER_CAP as i64),
                ])
                .await?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next().await? {
                if let Ok(wid) = col_text(&row, 0)?.parse::<i64>()
                    && !seen.contains(&wid)
                {
                    ids.push(wid);
                }
            }
            drop(rows);
            let works = fetch_works(&conn, &ids).await?;
            let mut via: Vec<WorkRecord> = works.into_values().collect();
            via.sort_by(|a, b| {
                (std::cmp::Reverse(a.year), &a.sort_title, a.work_id).cmp(&(
                    std::cmp::Reverse(b.year),
                    &b.sort_title,
                    b.work_id,
                ))
            });
            for work in via {
                if out.works.len() >= limit {
                    break;
                }
                if seen.insert(work.work_id) {
                    out.works.push(RecallWork {
                        work,
                        via: RecallVia::Entity,
                    });
                }
            }
        }

        // Spoiler-safe tags (`is_spoiler = 0`), best-ranked first.
        let slug = tag_slug(&q_norm);
        if out.works.len() < limit
            && slug.chars().count() >= MIN_TAG_QUERY_CHARS
            && let Some(upper) = prefix_successor(&slug)
        {
            let mut rows = conn
                .prepare_cached(
                    "SELECT work_id FROM work_tags WHERE tag_slug >= ?1 AND tag_slug < ?2 AND is_spoiler = 0 \
                     ORDER BY rank DESC, work_id LIMIT ?3",
                )
                .await?
                .query(vec![text(slug), text(upper), int((limit * 2) as i64)])
                .await?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next().await? {
                let wid = col_i64(&row, 0)?;
                if !seen.contains(&wid) && !ids.contains(&wid) {
                    ids.push(wid);
                }
            }
            drop(rows);
            let mut works = fetch_works(&conn, &ids).await?;
            for wid in ids {
                if out.works.len() >= limit {
                    break;
                }
                if let Some(work) = works.remove(&wid)
                    && seen.insert(wid)
                {
                    out.works.push(RecallWork {
                        work,
                        via: RecallVia::Tag,
                    });
                }
            }
        }
        out.works.truncate(limit);
        Ok(out)
    }
}

/// Nodes whose name tokens carry every term as a prefix.
#[cfg(test)]
async fn entity_word_matches(
    conn: &Connection,
    terms: &[String],
    limit: i64,
) -> Result<Vec<(EdgeNodeKind, String)>> {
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
    let mut sql = String::from("SELECT t0.node_kind, t0.node_id FROM entity_name_tokens t0 WHERE ");
    sql.push_str(&bound("t0", &terms[0], &mut params));
    for (i, term) in terms.iter().enumerate().skip(1) {
        let alias = format!("t{i}");
        let cond = bound(&alias, term, &mut params);
        sql.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM entity_name_tokens {alias} WHERE {alias}.node_kind = t0.node_kind \
             AND {alias}.node_id = t0.node_id AND {cond})"
        ));
    }
    params.push(int(limit));
    sql.push_str(&format!(
        " GROUP BY t0.node_kind, t0.node_id LIMIT ?{}",
        params.len()
    ));
    let mut rows = conn
        .prepare_cached(&sql)
        .await?
        .query(params)
        .await
        .context("entity name search failed")?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        if let Some(kind) = EdgeNodeKind::parse(&col_text(&row, 0)?) {
            out.push((kind, col_text(&row, 1)?));
        }
    }
    Ok(out)
}
