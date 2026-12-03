//! The committed franchise graph, sharing the title index's work records.

use super::search::TitleIndex;
use super::*;

#[derive(Default)]
pub(super) struct SpineGraph {
    parents: HashMap<i64, (i64, f64)>,
    members: HashMap<i64, Vec<(i64, Option<i64>)>>,
    incident: HashMap<i64, Vec<usize>>,
    chain: Vec<(i64, i64, EdgeKind)>,
}

impl SpineGraph {
    pub(super) async fn load(conn: &Connection) -> Result<Option<Self>> {
        let mut graph = Self::default();
        let mut chain = Vec::new();
        let mut rows = conn.query(
            "SELECT src_id, dst_id, edge_kind, ordinal, weight, src_kind, dst_kind FROM entity_edges \
             WHERE edge_kind IN ('part_of_franchise', 'sequel_to', 'prequel_to') \
             AND (src_kind = 'work' OR dst_kind = 'work')",
            (),
        ).await?;
        while let Some(row) = rows.next().await? {
            let kind = EdgeKind::parse(&col_text(&row, 2)?).expect("restricted to spine edges");
            if col_text(&row, 5)? != "work" || col_text(&row, 6)? != "work" {
                if kind == EdgeKind::PartOfFranchise {
                    return Ok(None);
                }
                continue;
            }
            let src_text = col_text(&row, 0)?;
            let dst_text = col_text(&row, 1)?;
            let (Some(src), Some(dst)) = (canonical_id(&src_text), canonical_id(&dst_text)) else {
                // Older or directly edited files may not use canonical decimal
                // endpoints. The SQL implementation preserves their exact matching.
                return Ok(None);
            };
            if kind == EdgeKind::PartOfFranchise {
                let weight = col_f64(&row, 4)?;
                let ordinal = col_opt_i64(&row, 3)?;
                graph
                    .parents
                    .entry(src)
                    .and_modify(|parent| {
                        if weight.total_cmp(&parent.1).is_gt()
                            || (weight.total_cmp(&parent.1).is_eq() && dst < parent.0)
                        {
                            *parent = (dst, weight);
                        }
                    })
                    .or_insert((dst, weight));
                graph.members.entry(dst).or_default().push((src, ordinal));
            } else {
                chain.push((src_text, kind, dst_text, src, dst));
            }
        }
        for members in graph.members.values_mut() {
            members.sort_unstable_by_key(|&(id, ordinal)| (ordinal.unwrap_or(i64::MAX), id));
        }
        // A capped BFS admits nodes in textual edge order, not numeric ID order.
        chain.sort_unstable_by(|a, b| (&a.0, a.1, &a.2).cmp(&(&b.0, b.1, &b.2)));
        for (_, kind, _, src, dst) in chain {
            let edge = graph.chain.len();
            graph.chain.push((src, dst, kind));
            graph.incident.entry(src).or_default().push(edge);
            if src != dst {
                graph.incident.entry(dst).or_default().push(edge);
            }
        }
        Ok(Some(graph))
    }

    pub(super) fn spine(&self, index: &TitleIndex, work_id: i64) -> FranchiseSpine {
        let Some(start) = index.work(work_id) else {
            return FranchiseSpine::default();
        };
        let is_franchise = start.entity_kind == EntityKind::Franchise;
        let franchise = if is_franchise {
            Some(start)
        } else {
            self.parents.get(&work_id).and_then(|p| index.work(p.0))
        };
        if franchise.is_none() && !self.incident.contains_key(&work_id) {
            return FranchiseSpine {
                entries: vec![SpineEntry {
                    work: start.clone(),
                    ordinal: None,
                }],
                ..FranchiseSpine::default()
            };
        }
        let members = franchise.and_then(|f| self.members.get(&f.work_id));
        let mut ordinals = HashMap::new();
        let mut visited = HashSet::new();
        if !is_franchise {
            visited.insert(work_id);
        }
        let mut truncated = false;
        if let Some(members) = members {
            // Retain ordinals for admitted members, including the starting work
            // if it lies beyond the cap in the explicit franchise order.
            if let Some(&(_, ordinal)) = members.iter().find(|m| m.0 == work_id) {
                ordinals.insert(work_id, ordinal);
            }
            for &(id, ordinal) in members {
                if visited.contains(&id) {
                    continue;
                }
                if visited.len() == MAX_SPINE_WORKS {
                    truncated = true;
                    break;
                }
                visited.insert(id);
                ordinals.insert(id, ordinal);
            }
        }
        let mut before_after = Vec::new();
        let mut seen_edges = HashSet::new();
        let mut frontier: Vec<_> = visited.iter().copied().collect();
        let mut next = Vec::new();
        let mut edges = Vec::new();
        while !frontier.is_empty() {
            edges.clear();
            for id in frontier.drain(..) {
                if let Some(incident) = self.incident.get(&id) {
                    edges.extend(
                        incident
                            .iter()
                            .copied()
                            .filter(|&edge| seen_edges.insert(edge)),
                    );
                }
            }
            edges.sort_unstable();
            for &edge in &edges {
                let (src, dst, kind) = self.chain[edge];
                before_after.push(if kind == EdgeKind::SequelTo {
                    (dst, src)
                } else {
                    (src, dst)
                });
                for id in [src, dst] {
                    if !visited.contains(&id) {
                        if visited.len() == MAX_SPINE_WORKS {
                            truncated = true;
                        } else {
                            visited.insert(id);
                            next.push(id);
                        }
                    }
                }
            }
            std::mem::swap(&mut frontier, &mut next);
        }
        let ordinal = |id: i64| ordinals.get(&id).copied().flatten();
        let nodes: Vec<_> = visited
            .into_iter()
            .filter_map(|id| {
                let work = index.work(id)?;
                (work.entity_kind != EntityKind::Franchise).then(|| {
                    (
                        id,
                        (
                            ordinal(id).unwrap_or(i64::MAX),
                            work.year.unwrap_or(u16::MAX),
                            id,
                        ),
                    )
                })
            })
            .collect();
        let (order, cycle_broken) = order_spine(&nodes, &before_after);
        FranchiseSpine {
            franchise: franchise.cloned(),
            entries: order
                .into_iter()
                .map(|id| SpineEntry {
                    work: index
                        .work(id)
                        .expect("spine node has a work record")
                        .clone(),
                    ordinal: ordinal(id),
                })
                .collect(),
            cycle_broken,
            truncated,
        }
    }
}

fn canonical_id(text: &str) -> Option<i64> {
    let id: i64 = text.parse().ok()?;
    (id > 0
        && text
            .as_bytes()
            .first()
            .is_some_and(|b| matches!(b, b'1'..=b'9')))
    .then_some(id)
}
