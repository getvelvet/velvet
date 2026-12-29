//! Covering read model for discovery. It stores facts and postings, never
//! pages, query strings, cursor state, or query-specific membership.

use std::sync::{Arc, RwLock};

use super::*;
use crate::{CommittedRevision, works::search::SearchCache};

#[derive(Default)]
pub(crate) struct LensViewCache(RwLock<Option<Published>>);

struct Published {
    stamp: CommittedRevision,
    view: Option<Arc<LensView>>,
}

impl LensViewCache {
    /// Call under the database connection lock. A snapshot that raced a WAL
    /// commit cannot be installed, even though its own reads were consistent.
    pub(super) async fn get(
        &self,
        conn: &Connection,
        search: &SearchCache,
    ) -> Option<Arc<LensView>> {
        let stamp = search.stamp()?;
        if let Some(cached) = crate::read(&self.0).as_ref().filter(|p| p.stamp == stamp) {
            return cached.view.clone();
        }
        // No other discovery holds an Arc while this connection is locked;
        // release the stale view so the refresh does not double memory use.
        *crate::write(&self.0) = None;
        conn.execute("BEGIN", ()).await.ok()?;
        let loaded = LensView::load(conn).await;
        if crate::commit_or_rollback(conn, "finish discovery view")
            .await
            .is_err()
        {
            return None;
        }
        if search.stamp() != Some(stamp) {
            return None;
        }
        let view = match loaded {
            Ok(view) => Some(Arc::new(view)),
            Err(err) => {
                tracing::debug!(error = %err, "using SQL discovery instead of a covering view");
                None
            }
        };
        *crate::write(&self.0) = Some(Published {
            stamp,
            view: view.clone(),
        });
        view
    }
}

#[derive(Default)]
pub(super) struct LensView {
    docs: HashMap<i64, Doc>,
    credits: HashMap<String, [Vec<i64>; 6]>,
    tags: HashMap<String, TagPostings>,
    seasons: HashMap<(i64, Option<AnimeSeason>), Vec<i64>>,
    statuses: HashMap<WorkStatus, Vec<i64>>,
    walks: HashMap<(LensSort, Partition), Vec<Position>>,
}

type Partition = Option<(WorkDomain, EntityKind)>;
type TagPostings = [Vec<(i64, i64)>; 2];

struct Doc {
    item: LensItem,
    year: Option<i64>,
    runtime: Option<i64>,
    episodes: Option<i64>,
    season_year: Option<i64>,
    title: String,
    updated: String,
    tags: Vec<Tag>,
    top_tags: [Vec<LensTag>; 2],
    tag_rows: [usize; 2],
    tmdb: Vec<(String, String)>,
    legacy: Option<String>,
    alternate_media_id: Option<String>,
}

struct Tag {
    rank: i64,
    visible: bool,
    slug: String,
    name: String,
}

fn int_ref(row: &rusqlite::Row<'_>, i: usize) -> Result<Option<i64>> {
    match row.get_ref(i)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        rusqlite::types::ValueRef::Integer(n) => Ok(Some(n)),
        _ => Err(anyhow!("non-integer lens data")),
    }
}

fn text_ref(row: &rusqlite::Row<'_>, i: usize) -> Result<Option<String>> {
    match row.get_ref(i)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        rusqlite::types::ValueRef::Text(b) => Ok(Some(
            std::str::from_utf8(b)
                .context("non-UTF-8 lens text")?
                .to_owned(),
        )),
        _ => Err(anyhow!("non-text lens data")),
    }
}

/// Limit the transient read model independently of SQL's per-query bounds.
/// Charge by entries and text size (including copies into lookup indexes).
struct Space(usize);

impl Space {
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.0 = self
            .0
            .checked_sub(bytes)
            .context("discovery view size budget")?;
        Ok(())
    }
}

impl LensView {
    async fn load(conn: &Connection) -> Result<Self> {
        let mut space = Space(20 * 1024 * 1024);
        let mut view = Self::default();
        conn.for_each(
            "SELECT w.work_id, w.entity_kind, w.domain, w.canonical_title, w.year, w.runtime_mins,
             w.episode_count, w.status, w.poster_url, w.backdrop_url, s.season, s.season_year,
             s.next_airing_at, s.next_episode, w.sort_title, w.updated_at
             FROM works w LEFT JOIN work_schedule s ON s.work_id = w.work_id",
            (),
            |row| {
                let work_id: i64 = row.get(0)?;
                let kind: String = row.get(1)?;
                let domain: String = row.get(2)?;
                let kind = EntityKind::parse(&kind)
                    .filter(|k| k.as_str() == kind)
                    .context("noncanonical lens work kind")?;
                let domain = WorkDomain::parse(&domain)
                    .filter(|d| d.as_str() == domain)
                    .context("noncanonical lens domain")?;
                let year = int_ref(row, 4)?;
                let runtime = int_ref(row, 5)?;
                let episodes = int_ref(row, 6)?;
                let season_year = int_ref(row, 11)?;
                let status_text = text_ref(row, 7)?;
                let season_text = text_ref(row, 10)?;
                let status = status_text.as_deref().and_then(WorkStatus::parse);
                let season = season_text.as_deref().and_then(AnimeSeason::parse);
                if status.is_some_and(|s| Some(s.as_str()) != status_text.as_deref())
                    || season.is_some_and(|s| Some(s.as_str()) != season_text.as_deref())
                {
                    return Err(anyhow!("noncanonical status or season"));
                }
                let item = LensItem {
                    work_id,
                    media_id: None,
                    kind,
                    domain,
                    status,
                    season,
                    tags: Vec::new(),
                    title: row.get(3)?,
                    year: year.and_then(|n| n.try_into().ok()),
                    runtime_mins: runtime.and_then(|n| n.try_into().ok()),
                    episode_count: episodes.and_then(|n| n.try_into().ok()),
                    poster_url: text_ref(row, 8)?,
                    backdrop_url: text_ref(row, 9)?,
                    season_year: season_year.and_then(|n| n.try_into().ok()),
                    next_airing_at: int_ref(row, 12)?,
                    next_episode: int_ref(row, 13)?.and_then(|n| n.try_into().ok()),
                };
                let title: String = row.get(14)?;
                let updated: String = row.get(15)?;
                space.charge(
                    700 + title.len()
                        + updated.len()
                        + item.title.len()
                        + item.poster_url.as_ref().map_or(0, String::len)
                        + item.backdrop_url.as_ref().map_or(0, String::len),
                )?;
                if let Some(status) = status {
                    view.statuses.entry(status).or_default().push(work_id);
                }
                if let Some(year) = season_year {
                    view.seasons.entry((year, None)).or_default().push(work_id);
                    if season.is_some() {
                        view.seasons
                            .entry((year, season))
                            .or_default()
                            .push(work_id);
                    }
                }
                view.docs.insert(
                    work_id,
                    Doc {
                        item,
                        year,
                        runtime,
                        episodes,
                        season_year,
                        title,
                        updated,
                        tags: Vec::new(),
                        top_tags: [Vec::new(), Vec::new()],
                        tag_rows: [0; 2],
                        tmdb: Vec::new(),
                        legacy: None,
                        alternate_media_id: None,
                    },
                );
                Ok(())
            },
        )
        .await?;
        conn.for_each(
            "SELECT work_id, tag_slug, tag_name, rank, is_spoiler FROM work_tags",
            (),
            |row| {
                let id: i64 = row.get(0)?;
                let slug: String = row.get(1)?;
                let name: String = row.get(2)?;
                let rank = int_ref(row, 3)?.context("missing tag rank")?;
                let spoiler = match int_ref(row, 4)? {
                    Some(0) => 0,
                    Some(1) => 1,
                    _ => return Err(anyhow!("noncanonical spoiler flag")),
                };
                space.charge(220 + 4 * slug.len() + 3 * name.len())?;
                view.tags.entry(slug.clone()).or_default()[spoiler].push((rank, id));
                if let Some(doc) = view.docs.get_mut(&id) {
                    doc.tags.push(Tag {
                        slug,
                        name,
                        rank,
                        visible: spoiler == 0,
                    });
                }
                Ok(())
            },
        )
        .await?;
        for group in view.tags.values_mut().flatten() {
            group.sort_unstable_by_key(|&(rank, _)| std::cmp::Reverse(rank));
        }
        conn.for_each(
            "SELECT src_id, edge_kind, dst_id FROM entity_edges WHERE
             (src_kind = 'work' AND dst_kind = 'person' AND edge_kind IN ('directed_by','written_by','scored_by'))
             OR (src_kind = 'person' AND dst_kind = 'work' AND edge_kind = 'acted_in')
             OR (src_kind = 'work' AND dst_kind = 'studio' AND edge_kind IN ('produced_by','distributed_by'))",
            (),
            |row| {
                let src: String = row.get(0)?;
                let dst: String = row.get(2)?;
                let kind: String = row.get(1)?;
                let branch = match kind.as_str() {
                    "directed_by" => 0,
                    "written_by" => 1,
                    "scored_by" => 2,
                    "acted_in" => 3,
                    "produced_by" => 4,
                    "distributed_by" => 5,
                    _ => unreachable!("restricted to lens credits"),
                };
                let (raw, other) = if branch == 3 { (dst, src) } else { (src, dst) };
                let id: i64 = raw
                    .parse()
                    .ok()
                    .filter(|id: &i64| *id > 0 && id.to_string() == raw)
                    .context("noncanonical credit endpoint")?;
                space.charge(100 + other.len())?;
                view.credits.entry(other).or_default()[branch].push(id);
                Ok(())
            },
        )
        .await?;
        for ids in view.credits.values_mut().flatten() {
            ids.sort_unstable();
        }
        conn.for_each(
            "SELECT work_id, namespace, entity_kind, external_id FROM entity_aliases
             WHERE namespace = 'legacy' OR (namespace = 'tmdb' AND state = 'confirmed'
               AND span_json IS NULL AND provenance != 'crosswalk')",
            (),
            |row| {
                let id: i64 = row.get(0)?;
                if let Some(doc) = view.docs.get_mut(&id) {
                    let ns: String = row.get(1)?;
                    if ns == "legacy" {
                        let key: String = row.get(3)?;
                        space.charge(key.len())?;
                        doc.legacy = Some(key);
                    } else if doc.tmdb.len() < 2 {
                        let kind: String = row.get(2)?;
                        let external: String = row.get(3)?;
                        space.charge(kind.len() + external.len())?;
                        doc.tmdb.push((kind, external));
                    }
                }
                Ok(())
            },
        )
        .await?;
        let mut catalog = HashSet::new();
        conn.for_each("SELECT id FROM catalog_items", (), |row| {
            let id: String = row.get(0)?;
            space.charge(64 + id.len())?;
            catalog.insert(id);
            Ok(())
        })
        .await?;
        for (&id, doc) in &mut view.docs {
            doc.finish(&catalog);
            let part = Some((doc.item.domain, doc.item.kind));
            for (sort, key) in [
                (LensSort::YearDesc, doc.year.map_or(Key::Null, Key::Int)),
                (LensSort::YearAsc, doc.year.map_or(Key::Null, Key::Int)),
                (
                    LensSort::RuntimeAsc,
                    doc.runtime.map_or(Key::Null, Key::Int),
                ),
                (LensSort::TitleAsc, Key::Text(doc.title.clone())),
                (LensSort::Updated, Key::Text(doc.updated.clone())),
            ] {
                space.charge(48 + if let Key::Text(s) = &key { s.len() } else { 0 })?;
                view.walks
                    .entry((sort, part))
                    .or_default()
                    .push(Position { key, id });
            }
            if let Some(at) = doc.item.next_airing_at {
                space.charge(48)?;
                view.walks
                    .entry((LensSort::NextAiring, None))
                    .or_default()
                    .push(Position {
                        key: Key::Int(at),
                        id,
                    });
            }
        }
        for (&(sort, _), positions) in &mut view.walks {
            positions.sort_unstable_by(|a, b| cmp_global(sort, (&a.key, a.id), (&b.key, b.id)));
        }
        Ok(view)
    }

    /// Read the very same index interval as a pinned SQL seek. The caller
    /// owns widening, dropped trailing runs, NULL phases, and the row debit.
    pub(super) fn fetch_walk(
        &self,
        q: &LensQuery,
        path: Path,
        sort: LensSort,
        stream: &Stream,
        lim: i64,
    ) -> Vec<Row> {
        let Some(positions) = self.walks.get(&(sort, stream.partition)) else {
            return Vec::new();
        };
        let ordered_key = |key: &Key, bound: &Key| {
            if matches!(key, Key::Null) {
                Ordering::Greater
            } else if sort.key_desc() {
                cmp_keys(key, bound).reverse()
            } else {
                cmp_keys(key, bound)
            }
        };
        let start = match &stream.state {
            StreamState::Open => 0,
            StreamState::Done => return Vec::new(),
            StreamState::From { key } => {
                positions.partition_point(|p| ordered_key(&p.key, key).is_lt())
            }
            StreamState::Range { key } => {
                positions.partition_point(|p| ordered_key(&p.key, key).is_le())
            }
            StreamState::Tail { key, id, .. } => {
                positions.partition_point(|p| cmp_global(sort, (&p.key, p.id), (key, *id)).is_le())
            }
            StreamState::Null { id } => positions
                .partition_point(|p| cmp_global(sort, (&p.key, p.id), (&Key::Null, *id)).is_le()),
        };
        positions[start..]
            .iter()
            .take(lim as usize)
            .take_while(|p| match &stream.state {
                StreamState::Tail { key, .. } => p.key == *key,
                StreamState::From { .. } | StreamState::Range { .. } => p.key != Key::Null,
                _ => true,
            })
            .map(|p| Row {
                id: p.id,
                key: p.key.clone(),
                ok: self.matches(q, path, &self.docs[&p.id]),
            })
            .collect()
    }

    pub(super) fn probe(
        &self,
        q: &LensQuery,
        kind: DriverKind,
        cap: usize,
        stats: &mut LensStats,
    ) -> Option<Vec<i64>> {
        let mut remaining = cap;
        let mut add = |ids: &mut HashSet<i64>, len: usize, rows: &mut dyn Iterator<Item = i64>| {
            let seen = len.min(remaining + 1);
            stats.driver_rows += seen as u64;
            if seen > remaining {
                stats.drivers_rejected += 1;
                return None;
            }
            remaining -= seen;
            ids.extend(rows.filter(|&id| id > 0));
            Some(())
        };
        let mut out = HashSet::new();
        match kind {
            DriverKind::Person | DriverKind::Studio => {
                let (other, range) = if kind == DriverKind::Person {
                    (&q.person_id, 0..4)
                } else {
                    (&q.studio_id, 4..6)
                };
                if let Some(branches) = other.as_ref().and_then(|name| self.credits.get(name)) {
                    for ids in &branches[range] {
                        add(&mut out, ids.len(), &mut ids.iter().copied())?;
                    }
                }
            }
            DriverKind::Season => {
                if let Some(ids) = q
                    .season_year
                    .and_then(|year| self.seasons.get(&(i64::from(year), q.season)))
                {
                    add(&mut out, ids.len(), &mut ids.iter().copied())?;
                }
            }
            DriverKind::Status => {
                if let Some(ids) = q
                    .airing_status
                    .and_then(|status| self.statuses.get(&status))
                {
                    add(&mut out, ids.len(), &mut ids.iter().copied())?;
                }
            }
            DriverKind::TagsAll | DriverKind::TagsAny => {
                let mut collect_tag = |ids: &mut HashSet<i64>, slug: &str| {
                    if let Some(branches) = self.tags.get(slug) {
                        for postings in branches.iter().take(if q.exclude_spoilers { 1 } else { 2 })
                        {
                            let hits = postings
                                .partition_point(|&(rank, _)| rank >= i64::from(q.min_tag_rank));
                            add(ids, hits, &mut postings[..hits].iter().map(|&(_, id)| id))?;
                        }
                    }
                    Some(())
                };
                if kind == DriverKind::TagsAny {
                    for slug in &q.tags_any {
                        collect_tag(&mut out, slug)?;
                    }
                } else {
                    for (index, slug) in q.tags_all.iter().enumerate() {
                        let mut hits = HashSet::new();
                        collect_tag(&mut hits, slug)?;
                        if index == 0 {
                            out = hits;
                        } else {
                            out.retain(|id| hits.contains(id));
                        }
                    }
                }
            }
        }
        let mut ids: Vec<_> = out.into_iter().collect();
        ids.sort_unstable();
        Some(ids)
    }

    fn matches(&self, q: &LensQuery, path: Path, doc: &Doc) -> bool {
        let item = &doc.item;
        let hit = |slug: &str, ranked: bool| {
            doc.tag_rank(slug, q.exclude_spoilers)
                .is_some_and(|rank| !ranked || rank >= i64::from(q.min_tag_rank))
        };
        let has_credit = |name: &str, range: std::ops::Range<usize>| {
            self.credits.get(name).is_some_and(|postings| {
                postings[range]
                    .iter()
                    .any(|ids| ids.binary_search(&item.work_id).is_ok())
            })
        };
        (path == Path::Partition
            || ((q.domain.is_empty() || q.domain.contains(&item.domain))
                && (q.formats.is_empty() || q.formats.contains(&item.kind))))
            && q.min_year
                .is_none_or(|n| doc.year.is_some_and(|y| y >= i64::from(n)))
            && q.max_year
                .is_none_or(|n| doc.year.is_some_and(|y| y <= i64::from(n)))
            && q.max_runtime_mins
                .is_none_or(|n| doc.runtime.is_some_and(|r| r <= i64::from(n)))
            && q.max_episodes
                .is_none_or(|n| doc.episodes.is_some_and(|e| e <= i64::from(n)))
            && (path == Path::Driver(DriverKind::Status)
                || q.airing_status.is_none_or(|s| item.status == Some(s)))
            && (path == Path::Driver(DriverKind::Season)
                || q.season_year.is_none_or(|year| {
                    doc.season_year == Some(i64::from(year))
                        && q.season.is_none_or(|s| item.season == Some(s))
                }))
            && (path == Path::Driver(DriverKind::TagsAll)
                || q.tags_all.iter().all(|s| hit(s, true)))
            && (path == Path::Driver(DriverKind::TagsAny)
                || q.tags_any.is_empty()
                || q.tags_any.iter().any(|s| hit(s, true)))
            && !q.tags_none.iter().any(|s| hit(s, false))
            && (path == Path::Driver(DriverKind::Person)
                || q.person_id.as_ref().is_none_or(|p| has_credit(p, 0..4)))
            && (path == Path::Driver(DriverKind::Studio)
                || q.studio_id.as_ref().is_none_or(|s| has_credit(s, 4..6)))
    }

    pub(super) fn materialize(
        &self,
        q: &LensQuery,
        kind: DriverKind,
        sort: LensSort,
        ids: &[i64],
        stats: &mut LensStats,
    ) -> Vec<Row> {
        ids.iter()
            .filter_map(|&id| {
                let doc = self.docs.get(&id)?;
                stats.materialized += 1;
                Some(Row {
                    id,
                    key: doc.key(q, sort),
                    ok: self.matches(q, Path::Driver(kind), doc),
                })
            })
            .collect()
    }

    pub(super) fn hydrate(
        &self,
        q: &LensQuery,
        ids: &[i64],
        stats: &mut LensStats,
    ) -> Vec<LensItem> {
        let mut served = HashSet::new();
        let items = ids
            .iter()
            .filter_map(|id| {
                let doc = self.docs.get(id)?;
                let mode = usize::from(!q.exclude_spoilers);
                stats.hydrate_rows += 1
                    + doc.tag_rows[mode] as u64
                    + doc.tmdb.len() as u64
                    + u64::from(doc.legacy.is_some());
                served.extend(doc.item.media_id.as_deref());
                served.extend(doc.alternate_media_id.as_deref());
                let mut item = doc.item.clone();
                item.tags.clone_from(&doc.top_tags[mode]);
                Some(item)
            })
            .collect();
        stats.hydrate_rows += served.len() as u64;
        items
    }
}

impl Doc {
    fn tag_rank(&self, slug: &str, exclude_spoilers: bool) -> Option<i64> {
        let i = self
            .tags
            .binary_search_by(|t| t.slug.as_str().cmp(slug))
            .ok()?;
        let tag = &self.tags[i];
        (tag.visible || !exclude_spoilers).then_some(tag.rank)
    }

    fn key(&self, q: &LensQuery, sort: LensSort) -> Key {
        match sort {
            LensSort::YearDesc | LensSort::YearAsc => self.year.map_or(Key::Null, Key::Int),
            LensSort::RuntimeAsc => self.runtime.map_or(Key::Null, Key::Int),
            LensSort::TitleAsc => Key::Text(self.title.clone()),
            LensSort::Updated => Key::Text(self.updated.clone()),
            LensSort::NextAiring => self.item.next_airing_at.map_or(Key::Null, Key::Int),
            LensSort::Relevance => Key::Int(
                q.tags_all
                    .iter()
                    .chain(&q.tags_any)
                    .filter_map(|slug| self.tag_rank(slug, q.exclude_spoilers))
                    .filter(|&rank| rank >= i64::from(q.min_tag_rank))
                    .max()
                    .unwrap_or(-1),
            ),
        }
    }

    fn finish(&mut self, catalog: &HashSet<String>) {
        self.tags.sort_unstable_by(|a, b| {
            b.visible
                .cmp(&a.visible)
                .then_with(|| b.rank.cmp(&a.rank))
                .then_with(|| a.slug.cmp(&b.slug))
        });
        let split = self.tags.partition_point(|tag| tag.visible);
        let to_item = |tag: &Tag| LensTag {
            slug: tag.slug.clone(),
            name: tag.name.clone(),
            rank: tag.rank.clamp(0, 100) as u8,
            spoiler: !tag.visible,
        };
        let mut visible: Vec<_> = self.tags[..split]
            .iter()
            .take(ITEM_TAG_LIMIT)
            .map(to_item)
            .collect();
        let mut with_spoilers = visible.clone();
        with_spoilers.extend(self.tags[split..].iter().take(ITEM_TAG_LIMIT).map(to_item));
        self.tag_rows = [visible.len(), with_spoilers.len()];
        let sort = |a: &LensTag, b: &LensTag| b.rank.cmp(&a.rank).then_with(|| a.slug.cmp(&b.slug));
        visible.sort_by(sort);
        with_spoilers.sort_by(sort);
        with_spoilers.truncate(ITEM_TAG_LIMIT);
        self.top_tags = [visible, with_spoilers];
        self.tags.sort_unstable_by(|a, b| a.slug.cmp(&b.slug));

        let mut ids = Vec::new();
        if let [(kind, external)] = self.tmdb.as_slice()
            && is_digits(external)
        {
            match kind.as_str() {
                "movie" => ids.push(format!("movie:{external}")),
                "tv" => ids.push(format!("{}:{external}", show_prefix(self.item.domain))),
                _ => {}
            }
        }
        if let Some(key) = &self.legacy {
            if let Some(raw) = key.strip_prefix("movie:").filter(|r| is_digits(r)) {
                ids.push(format!("movie:{raw}"));
            } else if let Some(raw) = key.strip_prefix("show:").filter(|r| is_digits(r)) {
                ids.push(format!("{}:{raw}", show_prefix(self.item.domain)));
            }
        }
        ids.dedup();
        let mut served = ids.into_iter().filter(|id| catalog.contains(id));
        self.item.media_id = served.next();
        self.alternate_media_id = served.next();
    }
}
