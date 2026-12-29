//! Entity hops, role edges and spoiler-safe tags in the title snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};

use velvet_proto::{ConnectionRole, EdgeNodeKind, EntityHop, WorkRecord};

use super::graph::{
    ENTITY_PROBE_CAP, MIN_TAG_QUERY_CHARS, WALL_MEMBER_CAP, count_u32, dominant, tag_slug,
};
use super::search::Tokens;
use super::text::{TitleForm, query_terms, whole_title_token};
use super::{RecallHits, RecallVia, RecallWork, WorkSearchHit, col_i64, col_text};
use crate::sqlite::Connection;
use anyhow::{Context, Result};
use std::cmp::Reverse;

#[derive(Default)]
struct NodeRows {
    name: Option<(String, u32)>,
    tokens: Vec<String>,
    counts: [u32; ConnectionRole::ALL.len()],
    members: [Vec<u32>; ConnectionRole::ALL.len()],
}

struct Node {
    hop: EntityHop,
    /// Leading-role members, pre-ranked by year, sort title, and id.
    members: Vec<u32>,
}

struct Tag {
    slug: String,
    rank: i64,
    work_id: i64,
    doc: Option<u32>,
}

pub(super) struct RecallIndex {
    nodes: Vec<Option<Node>>,
    names: Tokens,
    tags: Vec<Tag>,
}

impl RecallIndex {
    pub(super) async fn load<'a>(
        conn: &Connection,
        works: &HashMap<i64, u32>,
        work: impl Fn(u32) -> &'a WorkRecord,
    ) -> Result<Self> {
        let mut grouped = BTreeMap::<(String, String), NodeRows>::new();
        let mut rows = conn
            .query(
                "SELECT node_kind, node_id, name, provider_titles FROM entity_names",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            grouped
                .entry((col_text(&row, 0)?, col_text(&row, 1)?))
                .or_default()
                .name = Some((col_text(&row, 2)?, count_u32(col_i64(&row, 3)?)));
        }
        drop(rows);
        let mut rows = conn
            .query(
                "SELECT node_kind, node_id, token FROM entity_name_tokens",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            grouped
                .entry((col_text(&row, 0)?, col_text(&row, 1)?))
                .or_default()
                .tokens
                .push(col_text(&row, 2)?);
        }
        drop(rows);
        // Scan edges once to count roles and collect work members; rank by
        // recency before applying `WALL_MEMBER_CAP` so large studios never lose
        // their newest works to an arbitrary index scan order.
        let mut rows = conn
            .query(
                "SELECT dst_kind, dst_id, edge_kind, src_kind, src_id FROM entity_edges",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let Some(role) = ConnectionRole::parse(&col_text(&row, 2)?) else {
                continue;
            };
            let dst = col_text(&row, 0)?;
            if role.node_kind().as_str() != dst {
                continue;
            }
            let Some(node) = grouped.get_mut(&(dst, col_text(&row, 1)?)) else {
                continue;
            };
            let slot = ConnectionRole::ALL
                .iter()
                .position(|r| *r == role)
                .expect("known role");
            node.counts[slot] = node.counts[slot].saturating_add(1);
            if col_text(&row, 3)? == "work"
                && let Ok(id) = col_text(&row, 4)?.parse::<i64>()
                && let Some(&doc) = works.get(&id)
            {
                node.members[slot].push(doc);
            }
        }
        drop(rows);

        // Dense node IDs preserve the BINARY (kind, id) order of the SQL
        // GROUP BY probes. Ineligible nodes still consume a probe slot.
        let mut nodes = Vec::with_capacity(grouped.len());
        let mut names = BTreeMap::<String, Vec<u32>>::new();
        for ((kind, id), row) in grouped {
            let doc = u32::try_from(nodes.len()).context("too many recall entities")?;
            for token in row.tokens {
                names.entry(token).or_default().push(doc);
            }
            let counts = ConnectionRole::ALL
                .into_iter()
                .zip(row.counts)
                .filter(|(_, n)| *n > 0)
                .collect::<Vec<_>>();
            let node = match (row.name, EdgeNodeKind::parse(&kind), dominant(&counts)) {
                (Some((name, provider)), Some(kind), Some((role, local))) => {
                    let mut members = row
                        .members
                        .into_iter()
                        .zip(ConnectionRole::ALL)
                        .find_map(|(members, r)| (r == role).then_some(members))
                        .expect("known role");
                    members.sort_unstable_by_key(|&doc| {
                        let w = work(doc);
                        (Reverse(w.year), &w.sort_title, w.work_id)
                    });
                    members.truncate(WALL_MEMBER_CAP);
                    Some(Node {
                        hop: EntityHop::new(role, kind, id, name, local.max(provider)),
                        members,
                    })
                }
                _ => None,
            };
            nodes.push(node);
        }
        let mut tags = Vec::new();
        let mut rows = conn.query("SELECT tag_slug, rank, work_id FROM work_tags WHERE is_spoiler = 0 ORDER BY tag_slug", ()).await?;
        while let Some(row) = rows.next().await? {
            let work_id = col_i64(&row, 2)?;
            tags.push(Tag {
                slug: col_text(&row, 0)?,
                rank: col_i64(&row, 1)?,
                work_id,
                doc: works.get(&work_id).copied(),
            });
        }
        Ok(Self {
            nodes,
            names: Tokens::new(names),
            tags,
        })
    }

    fn matching_nodes(&self, query: &str, norm: &str) -> Vec<&Node> {
        if self.nodes.is_empty() {
            return Vec::new();
        }
        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        let probe = whole_title_token(TitleForm::Full, norm);
        let mut tokens: Vec<_> = self.names.prefix(&probe).iter().collect();
        tokens.sort_unstable_by_key(|token| (token.chars, &token.text));
        for &doc in tokens
            .into_iter()
            .flat_map(|token| &token.postings)
            .take(ENTITY_PROBE_CAP)
        {
            if seen.insert(doc)
                && let Some(node) = &self.nodes[doc as usize]
            {
                candidates.push((true, node));
            }
        }
        let (terms, compact) = query_terms(query);
        for terms in
            std::iter::once(terms.as_slice()).chain(compact.as_ref().map(std::slice::from_ref))
        {
            let bits = self.names.matching_words(terms, None, self.nodes.len());
            for doc in documents(bits).take(ENTITY_PROBE_CAP) {
                if seen.insert(doc)
                    && let Some(node) = &self.nodes[doc as usize]
                {
                    candidates.push((false, node));
                }
            }
        }
        candidates
            .sort_by_key(|(whole, n)| (!*whole, Reverse(n.hop.titles), &n.hop.name, &n.hop.id));
        candidates
            .into_iter()
            .take(super::MAX_RECALL_HOPS)
            .map(|(_, n)| n)
            .collect()
    }

    pub(super) fn search<'a>(
        &self,
        query: &str,
        norm: &str,
        titles: Vec<WorkSearchHit>,
        limit: usize,
        work: impl Fn(u32) -> &'a WorkRecord,
    ) -> RecallHits {
        let mut seen = HashSet::new();
        let mut works: Vec<_> = titles
            .into_iter()
            .map(|hit| {
                seen.insert(hit.work.work_id);
                RecallWork {
                    work: hit.work,
                    via: RecallVia::Title(hit.tier),
                }
            })
            .collect();
        let nodes = self.matching_nodes(query, norm);
        let entities = nodes.iter().map(|n| n.hop.clone()).collect();
        if let Some(lead) = nodes.first() {
            for &doc in &lead.members {
                if works.len() >= limit {
                    break;
                }
                let w = work(doc);
                if seen.insert(w.work_id) {
                    works.push(RecallWork {
                        work: w.clone(),
                        via: RecallVia::Entity,
                    });
                }
            }
        }
        if works.len() < limit && !self.tags.is_empty() {
            let slug = tag_slug(norm);
            if slug.chars().count() >= MIN_TAG_QUERY_CHARS {
                let start = self.tags.partition_point(|t| t.slug < slug);
                let tail = &self.tags[start..];
                let end = tail.partition_point(|t| t.slug.starts_with(&slug));
                let mut ranked: Vec<_> = tail[..end].iter().collect();
                let cap = limit.saturating_mul(2);
                let key = |t: &&Tag| (Reverse(t.rank), t.work_id);
                if ranked.len() > cap {
                    ranked.select_nth_unstable_by_key(cap, key);
                    ranked.truncate(cap);
                }
                ranked.sort_unstable_by_key(key);
                for tag in ranked {
                    if let Some(doc) = tag.doc
                        && seen.insert(tag.work_id)
                    {
                        works.push(RecallWork {
                            work: work(doc).clone(),
                            via: RecallVia::Tag,
                        });
                        if works.len() == limit {
                            break;
                        }
                    }
                }
            }
        }
        RecallHits { works, entities }
    }
}

pub(super) fn documents(bits: Vec<u64>) -> impl Iterator<Item = u32> {
    bits.into_iter().enumerate().flat_map(|(block, mut word)| {
        std::iter::from_fn(move || {
            if word == 0 {
                return None;
            }
            let doc = (block * 64 + word.trailing_zeros() as usize) as u32;
            word &= word - 1;
            Some(doc)
        })
    })
}
