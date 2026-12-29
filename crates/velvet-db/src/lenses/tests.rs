//! Lens tests: pinned plans with bound columns, keyset walks against an
//! independent oracle (every sort, both plans, NULL phases, page sizes,
//! skew, empty partitions, deep pages, budget exhaustion), rows-visited
//! bounds, spoiler-stripped-copy equality, cursors, `media_id`, evidence
//! import, atomicity, and release perf.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, TimeZone, Utc};
use velvet_proto::lenses::{
    AnimeSeason, CreditEvidence, CreditRole, DiscoveryPage, EvidenceAlias, EvidenceIds,
    EvidenceTag, EvidenceTitle, LensError, LensParams, LensQuery, LensSort, RelationEvidence,
    RelationKind, WorkEvidence, WorkRef, WorkSchedule,
};
use velvet_proto::{
    AliasSpan, AliasState, EdgeKind, EdgeNodeKind, EntityAlias, EntityKind, MediaKind, TitleKind,
    WatchProgress, WorkDomain, WorkRecord, WorkStatus,
};

use super::cursor::{self, CursorPayload};
use super::*;
use crate::VelvetDb;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

async fn open(name: &str) -> (VelvetDb, std::path::PathBuf) {
    let n = COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "velvet-lenses-{name}-{}-{nanos}-{n}",
        std::process::id()
    ));
    (VelvetDb::open(&path).await.unwrap(), path)
}

fn cleanup(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
}

fn params(query: &str) -> LensParams {
    LensParams::from_query(query).unwrap()
}

// ---------------------------------------------------------------------------
// Fixture and oracle
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct FW {
    id: i64,
    domain: WorkDomain,
    kind: EntityKind,
    sort_title: String,
    year: Option<i64>,
    runtime: Option<i64>,
    episodes: Option<i64>,
    status: Option<WorkStatus>,
    updated_at: String,
}

#[derive(Clone, Debug)]
struct FTag {
    work: i64,
    slug: String,
    rank: i64,
    spoiler: bool,
}

#[derive(Clone, Debug)]
struct FEdge {
    src_kind: &'static str,
    src_id: String,
    edge_kind: &'static str,
    dst_kind: &'static str,
    dst_id: String,
}

#[derive(Clone, Debug)]
struct FSched {
    work: i64,
    season: Option<AnimeSeason>,
    season_year: Option<i64>,
    next: Option<i64>,
}

#[derive(Clone, Debug, Default)]
struct Fixture {
    works: Vec<FW>,
    tags: Vec<FTag>,
    edges: Vec<FEdge>,
    scheds: Vec<FSched>,
}

/// Deterministic xorshift.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

const TAG_POOL: [&str; 14] = [
    "mecha",
    "space",
    "romance",
    "gore",
    "time-skip",
    "elf",
    "school",
    "idol",
    "isekai",
    "music",
    "sports",
    "magic",
    "detective",
    "cyberpunk",
];

fn fixture(seed: u64, n: usize) -> Fixture {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let words = [
        "alpha", "Beta", "gamma", "Ōkami", "進撃", "zeta", "Alpha", "omega", "delta",
    ];
    let mut f = Fixture::default();
    for i in 0..n {
        let id = i as i64 + 1;
        let (domain, kind) = match r.below(100) {
            0..=24 => (
                WorkDomain::Movie,
                [
                    EntityKind::Movie,
                    EntityKind::Movie,
                    EntityKind::Movie,
                    EntityKind::Special,
                ][r.below(4) as usize],
            ),
            25..=59 => (
                WorkDomain::Tv,
                [EntityKind::Series, EntityKind::Series, EntityKind::Special][r.below(3) as usize],
            ),
            _ => (
                WorkDomain::Anime,
                [
                    EntityKind::Cour,
                    EntityKind::Cour,
                    EntityKind::Ona,
                    EntityKind::Ova,
                    EntityKind::Movie,
                    EntityKind::Special,
                    EntityKind::Short,
                    EntityKind::Series,
                    EntityKind::Franchise,
                ][r.below(9) as usize],
            ),
        };
        let year = if r.chance(12) {
            None
        } else if r.chance(25) {
            Some(2020)
        } else {
            Some(1990 + r.below(37) as i64)
        };
        let runtime = if r.chance(20) {
            None
        } else if kind == EntityKind::Movie {
            Some(70 + r.below(130) as i64)
        } else {
            Some(5 + r.below(60) as i64)
        };
        let episodes = if r.chance(25) {
            None
        } else {
            Some(1 + r.below(60) as i64)
        };
        let status = match r.below(10) {
            0 | 1 => None,
            2..=4 => Some(WorkStatus::Releasing),
            5..=7 => Some(WorkStatus::Finished),
            8 => Some(WorkStatus::Upcoming),
            _ => Some(WorkStatus::Cancelled),
        };
        let sort_title = format!(
            "{} {}",
            words[r.below(words.len() as u64) as usize],
            if r.chance(30) {
                String::new()
            } else {
                (r.below(50)).to_string()
            }
        )
        .trim()
        .to_string();
        let updated_at = format!("2026-10-01T12:{:02}:00.000000000Z", r.below(40));
        f.works.push(FW {
            id,
            domain,
            kind,
            sort_title,
            year,
            runtime,
            episodes,
            status,
            updated_at,
        });
        let mut used = HashSet::new();
        for _ in 0..r.below(6) {
            let slug = TAG_POOL[r.below(TAG_POOL.len() as u64) as usize];
            if used.insert(slug) {
                f.tags.push(FTag {
                    work: id,
                    slug: slug.into(),
                    rank: r.below(101) as i64,
                    spoiler: r.chance(15),
                });
            }
        }
        let mut seen_edges = HashSet::new();
        for _ in 0..r.below(4) {
            let p = format!("p{}", r.below(30));
            let edge = match r.below(4) {
                0 => ("work", id.to_string(), "directed_by", "person", p),
                1 => ("work", id.to_string(), "written_by", "person", p),
                2 => ("work", id.to_string(), "scored_by", "person", p),
                _ => ("person", p, "acted_in", "work", id.to_string()),
            };
            if seen_edges.insert(edge.clone()) {
                f.edges.push(FEdge {
                    src_kind: edge.0,
                    src_id: edge.1,
                    edge_kind: edge.2,
                    dst_kind: edge.3,
                    dst_id: edge.4,
                });
            }
        }
        for _ in 0..r.below(3) {
            let s = format!("s{}", r.below(10));
            let kind = if r.chance(70) {
                "produced_by"
            } else {
                "distributed_by"
            };
            if seen_edges.insert(("work", id.to_string(), kind, "studio", s.clone())) {
                f.edges.push(FEdge {
                    src_kind: "work",
                    src_id: id.to_string(),
                    edge_kind: kind,
                    dst_kind: "studio",
                    dst_id: s,
                });
            }
        }
        let scheduled = match domain {
            WorkDomain::Anime => r.chance(45),
            WorkDomain::Tv => r.chance(10),
            WorkDomain::Movie | WorkDomain::Wrestling => false,
        };
        if scheduled {
            f.scheds.push(FSched {
                work: id,
                season: Some(AnimeSeason::ALL[r.below(4) as usize]),
                season_year: Some(2024 + r.below(4) as i64),
                next: if r.chance(40) {
                    None
                } else {
                    Some(1_790_000_000 + (r.below(200) as i64) * 3600)
                },
            });
        }
    }
    f
}

impl Fixture {
    fn without_spoilers(&self) -> Self {
        let mut f = self.clone();
        f.tags.retain(|t| !t.spoiler);
        f
    }
}

/// Write the fixture straight into the Foundation 1 tables (one
/// transaction), so `updated_at` and every column are controlled.
async fn seed(db: &VelvetDb, f: &Fixture) {
    let conn = db.lock_conn().await.unwrap();
    conn.execute("BEGIN IMMEDIATE", ()).await.unwrap();
    for w in &f.works {
        conn.prepare_cached(
            "INSERT INTO works (work_id, entity_kind, domain, canonical_title, sort_title, year, runtime_mins, \
             episode_count, status, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .await
        .unwrap()
        .execute(vec![
            TursoValue::Integer(w.id),
            TursoValue::Text(w.kind.as_str().into()),
            TursoValue::Text(w.domain.as_str().into()),
            TursoValue::Text(format!("Work {}", w.id)),
            TursoValue::Text(w.sort_title.clone()),
            w.year.map_or(TursoValue::Null, TursoValue::Integer),
            w.runtime.map_or(TursoValue::Null, TursoValue::Integer),
            w.episodes.map_or(TursoValue::Null, TursoValue::Integer),
            w.status
                .map_or(TursoValue::Null, |s| TursoValue::Text(s.as_str().into())),
            TursoValue::Text(w.updated_at.clone()),
        ])
        .await
        .unwrap();
    }
    for t in &f.tags {
        conn.prepare_cached(
            "INSERT INTO work_tags (work_id, tag_slug, tag_name, rank, is_spoiler) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .await
        .unwrap()
        .execute(vec![
            TursoValue::Integer(t.work),
            TursoValue::Text(t.slug.clone()),
            TursoValue::Text(t.slug.to_uppercase()),
            TursoValue::Integer(t.rank),
            TursoValue::Integer(i64::from(t.spoiler)),
        ])
        .await
        .unwrap();
    }
    for e in &f.edges {
        conn.prepare_cached(
            "INSERT INTO entity_edges (src_kind, src_id, edge_kind, dst_kind, dst_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .await
        .unwrap()
        .execute(vec![
            TursoValue::Text(e.src_kind.into()),
            TursoValue::Text(e.src_id.clone()),
            TursoValue::Text(e.edge_kind.into()),
            TursoValue::Text(e.dst_kind.into()),
            TursoValue::Text(e.dst_id.clone()),
        ])
        .await
        .unwrap();
    }
    for s in &f.scheds {
        conn.prepare_cached(
            "INSERT INTO work_schedule (work_id, season, season_year, next_airing_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, 'x')",
        )
        .await
        .unwrap()
        .execute(vec![
            TursoValue::Integer(s.work),
            s.season
                .map_or(TursoValue::Null, |v| TursoValue::Text(v.as_str().into())),
            s.season_year.map_or(TursoValue::Null, TursoValue::Integer),
            s.next.map_or(TursoValue::Null, TursoValue::Integer),
        ])
        .await
        .unwrap();
    }
    conn.execute("COMMIT", ()).await.unwrap();
}

/// An independent model of the lens semantics (no SQL, no executor code).
struct Oracle<'a> {
    f: &'a Fixture,
    tags: HashMap<i64, Vec<&'a FTag>>,
    scheds: HashMap<i64, &'a FSched>,
}

impl<'a> Oracle<'a> {
    fn new(f: &'a Fixture) -> Self {
        let mut tags: HashMap<i64, Vec<&FTag>> = HashMap::new();
        for t in &f.tags {
            tags.entry(t.work).or_default().push(t);
        }
        Self {
            f,
            tags,
            scheds: f.scheds.iter().map(|s| (s.work, s)).collect(),
        }
    }

    fn visible(&self, work: i64, q: &LensQuery) -> Vec<&'a FTag> {
        self.tags
            .get(&work)
            .map(|v| {
                v.iter()
                    .copied()
                    .filter(|t| !q.exclude_spoilers || !t.spoiler)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn has_tag(&self, work: i64, q: &LensQuery, slug: &str, min: i64) -> bool {
        self.visible(work, q)
            .iter()
            .any(|t| t.slug == slug && t.rank >= min)
    }

    fn matches(&self, w: &FW, q: &LensQuery, sort: LensSort) -> bool {
        let id = w.id.to_string();
        let edge = |src_kind: &str, src: &str, kind: &str, dst_kind: &str, dst: &str| {
            self.f.edges.iter().any(|e| {
                e.src_kind == src_kind
                    && e.src_id == src
                    && e.edge_kind == kind
                    && e.dst_kind == dst_kind
                    && e.dst_id == dst
            })
        };
        let min = i64::from(q.min_tag_rank);
        (q.domain.is_empty() || q.domain.contains(&w.domain))
            && (q.formats.is_empty() || q.formats.contains(&w.kind))
            && q.min_year
                .is_none_or(|y| w.year.is_some_and(|v| v >= i64::from(y)))
            && q.max_year
                .is_none_or(|y| w.year.is_some_and(|v| v <= i64::from(y)))
            && q.max_runtime_mins
                .is_none_or(|m| w.runtime.is_some_and(|v| v <= i64::from(m)))
            && q.max_episodes
                .is_none_or(|m| w.episodes.is_some_and(|v| v <= i64::from(m)))
            && q.airing_status.is_none_or(|s| w.status == Some(s))
            && q.season_year.is_none_or(|y| {
                self.scheds.get(&w.id).is_some_and(|s| {
                    s.season_year == Some(i64::from(y))
                        && q.season.is_none_or(|x| s.season == Some(x))
                })
            })
            && q.tags_all.iter().all(|t| self.has_tag(w.id, q, t, min))
            && (q.tags_any.is_empty() || q.tags_any.iter().any(|t| self.has_tag(w.id, q, t, min)))
            && q.tags_none.iter().all(|t| !self.has_tag(w.id, q, t, 0))
            && q.person_id.as_deref().is_none_or(|p| {
                ["directed_by", "written_by", "scored_by"]
                    .iter()
                    .any(|k| edge("work", &id, k, "person", p))
                    || edge("person", p, "acted_in", "work", &id)
            })
            && q.studio_id.as_deref().is_none_or(|s| {
                edge("work", &id, "produced_by", "studio", s)
                    || edge("work", &id, "distributed_by", "studio", s)
            })
            && (sort != LensSort::NextAiring
                || self.scheds.get(&w.id).is_some_and(|s| s.next.is_some()))
    }

    fn relevance(&self, w: &FW, q: &LensQuery) -> i64 {
        let min = i64::from(q.min_tag_rank);
        self.visible(w.id, q)
            .iter()
            .filter(|t| {
                t.rank >= min && (q.tags_all.contains(&t.slug) || q.tags_any.contains(&t.slug))
            })
            .map(|t| t.rank)
            .max()
            .unwrap_or(-1)
    }

    /// The full result in the C1 global order, written independently of
    /// `cmp_global` (sort tuples per sort).
    fn ordered(&self, q: &LensQuery, sort: LensSort) -> Vec<i64> {
        let mut ws: Vec<&FW> = self
            .f
            .works
            .iter()
            .filter(|w| self.matches(w, q, sort))
            .collect();
        use std::cmp::Reverse;
        match sort {
            LensSort::YearDesc => {
                ws.sort_by_key(|w| (w.year.is_none(), Reverse(w.year), Reverse(w.id)))
            }
            LensSort::YearAsc => ws.sort_by_key(|w| (w.year.is_none(), w.year, w.id)),
            LensSort::RuntimeAsc => ws.sort_by_key(|w| (w.runtime.is_none(), w.runtime, w.id)),
            LensSort::TitleAsc => ws.sort_by(|a, b| {
                a.sort_title
                    .as_bytes()
                    .cmp(b.sort_title.as_bytes())
                    .then(a.id.cmp(&b.id))
            }),
            LensSort::Updated => {
                ws.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)))
            }
            LensSort::NextAiring => ws.sort_by_key(|w| (self.scheds[&w.id].next, w.id)),
            LensSort::Relevance => ws.sort_by_key(|w| (Reverse(self.relevance(w, q)), w.id)),
        }
        ws.into_iter().map(|w| w.id).collect()
    }
}

/// Follow cursors to the end; checks per-page invariants on the way.
async fn walk_pages(
    db: &VelvetDb,
    base: &LensParams,
    limits: Limits,
) -> (Vec<i64>, Vec<(DiscoveryPage, LensStats)>) {
    let mut p = base.clone();
    let mut ids = Vec::new();
    let mut pages = Vec::new();
    for _ in 0..20_000 {
        let (page, stats) = db.discover_with_stats(&p, now(), limits).await.unwrap();
        let limit = page.applied_lens.query.limit as usize;
        assert!(page.items.len() <= limit, "page over limit");
        assert_eq!(
            page.has_more,
            page.next_cursor.is_some(),
            "cursor iff has_more"
        );
        assert!(
            stats.walk_debited as i64 <= limits.visit_budget,
            "budget overrun: {stats:?}"
        );
        assert!(
            stats.driver_rows as usize <= 6 * (limits.driver_cap + 1),
            "{stats:?}"
        );
        assert!(
            stats.materialized as usize <= limits.driver_cap,
            "{stats:?}"
        );
        ids.extend(page.items.iter().map(|i| i.work_id));
        let next = page.next_cursor.clone();
        pages.push((page, stats));
        match next {
            Some(c) => {
                assert_ne!(Some(&c), p.cursor.as_ref(), "a page must make progress");
                p.cursor = Some(c);
            }
            None => return (ids, pages),
        }
    }
    panic!("lens never finished");
}

fn assert_unique(ids: &[i64]) {
    let set: HashSet<_> = ids.iter().collect();
    assert_eq!(set.len(), ids.len(), "duplicate work in a traversal");
}

// ---------------------------------------------------------------------------
// Schema, plans, and bound columns
// ---------------------------------------------------------------------------

async fn plan_of(conn: &Connection, sql: &str, params: Vec<TursoValue>) -> String {
    let mut rows = conn
        .query(format!("EXPLAIN QUERY PLAN {sql}"), params)
        .await
        .unwrap_or_else(|e| panic!("EXPLAIN failed ({e}): {sql}"));
    let mut out = String::new();
    while let Some(row) = rows.next().await.unwrap() {
        if let TursoValue::Text(t) = row.get_value(3).unwrap() {
            out.push_str(&t);
            out.push_str(" | ");
        }
    }
    out
}

fn assert_plan(plan: &str, wants: &[&str], sql: &str) {
    for want in wants {
        assert!(
            plan.contains(want),
            "plan lacks `{want}`:\n  {plan}\n  {sql}"
        );
    }
    for banned in ["SCAN ", "USE TEMP B-TREE", "AUTOMATIC"] {
        assert!(
            !plan.contains(banned),
            "plan has `{banned}`:\n  {plan}\n  {sql}"
        );
    }
}

fn heavy_query() -> LensQuery {
    let mut q = LensQuery {
        tags_all: vec!["mecha".into()],
        tags_any: vec!["space".into(), "music".into()],
        tags_none: vec!["gore".into()],
        person_id: Some("p1".into()),
        studio_id: Some("s1".into()),
        season: Some(AnimeSeason::Fall),
        season_year: Some(2026),
        airing_status: Some(WorkStatus::Releasing),
        min_year: Some(2000),
        max_year: Some(2030),
        max_runtime_mins: Some(30),
        max_episodes: Some(26),
        domain: vec![WorkDomain::Anime, WorkDomain::Tv],
        formats: vec![EntityKind::Cour, EntityKind::Ona],
        ..LensQuery::default()
    };
    q.min_tag_rank = 40;
    q
}

const PROBES: [&str; 3] = [
    "sqlite_autoindex_work_tags_1 (work_id=? AND tag_slug=?)",
    "sqlite_autoindex_entity_edges_1 (src_kind=? AND src_id=? AND edge_kind=? AND dst_kind=? AND dst_id=?)",
    "USING INTEGER PRIMARY KEY (rowid=?)",
];

#[tokio::test]
async fn schema_is_idempotent_and_delete_work_cascades_the_schedule() {
    let (db, path) = open("schema").await;
    let id = db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Frieren",
        ))
        .await
        .unwrap();
    db.upsert_work_schedules(&[WorkSchedule {
        work_id: id,
        season: Some(AnimeSeason::Fall),
        season_year: Some(2023),
        next_airing_at: Some(1_700_000_000),
        next_episode: Some(3),
    }])
    .await
    .unwrap();
    assert_eq!(
        db.work_schedule(id).await.unwrap().unwrap().next_episode,
        Some(3)
    );
    {
        let conn = db.lock_conn().await.unwrap();
        init_schema(&conn).await.unwrap(); // idempotent, keeps the key
        let mut rows = conn
            .query("SELECT name FROM sqlite_master WHERE type = 'index'", ())
            .await
            .unwrap();
        let mut names = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            names.push(row.get::<String>(0).unwrap());
        }
        for want in [
            "idx_work_schedule_season",
            "idx_work_schedule_next",
            "idx_works_lens_year",
            "idx_works_lens_title",
            "idx_works_lens_updated",
            "idx_works_lens_runtime",
            "idx_works_lens_status",
            "idx_work_tags_work_rank",
            "idx_entity_aliases_work_tmdb",
        ] {
            assert!(names.iter().any(|n| n == want), "missing {want}");
        }
    }
    let key_before = db.kv_get(CURSOR_KEY).await.unwrap().unwrap();
    assert_eq!(key_before.len(), 64);
    // Foundation 1's delete_work never names work_schedule: the FK cascade
    // removes it (proven on Turso 0.8.4).
    assert!(db.delete_work(id).await.unwrap());
    assert_eq!(db.work_schedule(id).await.unwrap(), None);
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        db.kv_get(CURSOR_KEY).await.unwrap().unwrap(),
        key_before,
        "key survives restarts"
    );
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn every_statement_shape_pins_its_index_with_bound_columns() {
    let (db, path) = open("plans").await;
    seed(&db, &fixture(3, 300)).await;
    let conn = db.lock_conn().await.unwrap();
    let trivial = build_residual(&LensQuery::default(), Path::Partition);
    assert!(trivial.is_trivial());
    let heavy = heavy_query();
    let heavy_part = build_residual(&heavy, Path::Partition);
    let heavy_sched = build_residual(&heavy, Path::Schedule);
    for sort in [
        LensSort::YearDesc,
        LensSort::YearAsc,
        LensSort::RuntimeAsc,
        LensSort::TitleAsc,
        LensSort::Updated,
    ] {
        let (col, index) = walk_index(sort).unwrap();
        let k = if sort.key_desc() { "<" } else { ">" };
        let t = if sort.tie_desc() { "<" } else { ">" };
        let key_val = if sort.text_key() {
            TursoValue::Text("m".into())
        } else {
            TursoValue::Integer(2000)
        };
        let mut bounds = vec![
            (
                Bound::Tail,
                format!("{index} (domain=? AND entity_kind=? AND {col}=? AND work_id{t}?)"),
                vec![key_val.clone(), TursoValue::Integer(5)],
            ),
            (
                Bound::Range,
                format!("{index} (domain=? AND entity_kind=? AND {col}{k}?)"),
                vec![key_val.clone()],
            ),
        ];
        // SQLite EXPLAIN QUERY PLAN displays both `<`/`<=` as `<` and `>`/`>=` as `>`.
        bounds.push((
            Bound::From,
            format!("{index} (domain=? AND entity_kind=? AND {col}{k}?)"),
            vec![key_val.clone()],
        ));
        if sort.nullable() {
            bounds.push((
                Bound::Null,
                format!("{index} (domain=? AND entity_kind=? AND {col}=? AND work_id{t}?)"),
                vec![TursoValue::Integer(5)],
            ));
        } else {
            bounds.push((
                Bound::Open,
                format!("{index} (domain=? AND entity_kind=?)"),
                vec![],
            ));
        }
        for (bound, want, bound_params) in bounds {
            for residual in [&trivial, &heavy_part] {
                let sql = walk_sql(sort, bound, residual);
                let mut p = residual.params.clone();
                p.extend([
                    TursoValue::Text("anime".into()),
                    TursoValue::Text("cour".into()),
                    TursoValue::Integer(64),
                ]);
                p.extend(bound_params.iter().cloned());
                let plan = plan_of(&conn, &sql, p).await;
                let mut wants = vec![want.as_str()];
                if !residual.is_trivial() {
                    wants.extend(PROBES);
                }
                assert_plan(&plan, &wants, &sql);
                assert!(
                    !plan.contains("SORTER"),
                    "walk order comes from the index: {plan}"
                );
            }
        }
    }
    // The schedule stream (next_airing).
    for (bound, want, bound_params) in [
        (
            Bound::From,
            "idx_work_schedule_next (next_airing_at>?)",
            vec![TursoValue::Integer(0)],
        ),
        (
            Bound::Tail,
            "idx_work_schedule_next (next_airing_at=? AND work_id>?)",
            vec![TursoValue::Integer(9), TursoValue::Integer(5)],
        ),
        (
            Bound::Range,
            "idx_work_schedule_next (next_airing_at>?)",
            vec![TursoValue::Integer(9)],
        ),
    ] {
        let sql = walk_sql(LensSort::NextAiring, bound, &heavy_sched);
        let mut p = heavy_sched.params.clone();
        p.push(TursoValue::Integer(64));
        p.extend(bound_params);
        let plan = plan_of(&conn, &sql, p).await;
        let mut wants = vec![want, "SEARCH w USING INTEGER PRIMARY KEY (rowid=?)"];
        wants.extend(PROBES);
        assert_plan(&plan, &wants, &sql);
        assert!(!plan.contains("SORTER"), "{plan}");
    }
    // Driver branches.
    let mut q = heavy_query();
    q.exclude_spoilers = false;
    q.season = None;
    for (kind, want) in [
        (
            DriverKind::Person,
            "idx_entity_edges_dst (dst_kind=? AND dst_id=? AND edge_kind=?)",
        ),
        (
            DriverKind::Studio,
            "idx_entity_edges_dst (dst_kind=? AND dst_id=? AND edge_kind=?)",
        ),
        (
            DriverKind::Season,
            "idx_work_schedule_season (season_year=?)",
        ),
        (
            DriverKind::TagsAll,
            "idx_work_tags_slug_rank (tag_slug=? AND is_spoiler=? AND rank>?)",
        ),
        (
            DriverKind::TagsAny,
            "idx_work_tags_slug_rank (tag_slug=? AND is_spoiler=? AND rank>?)",
        ),
        (DriverKind::Status, "idx_works_lens_status (status=?)"),
    ] {
        for (gi, group) in branches(&q, kind).into_iter().enumerate() {
            for (bi, branch) in group.into_iter().enumerate() {
                let mut p = branch.params.clone();
                p.push(TursoValue::Integer(1001));
                let plan = plan_of(&conn, branch.sql, p).await;
                let want = if kind == DriverKind::Person && bi == 3 {
                    "sqlite_autoindex_entity_edges_1 (src_kind=? AND src_id=? AND edge_kind=? AND dst_kind=?)"
                } else {
                    want
                };
                assert_plan(&plan, &[want], branch.sql);
                let _ = gi;
            }
        }
    }
    let seasoned = heavy_query();
    let branch = branches(&seasoned, DriverKind::Season).remove(0).remove(0);
    let mut p = branch.params.clone();
    p.push(TursoValue::Integer(1001));
    assert_plan(
        &plan_of(&conn, branch.sql, p).await,
        &["idx_work_schedule_season (season_year=? AND season=?)"],
        branch.sql,
    );
    // Driver materialization: rowid lookups, residuals and relevance probes.
    let mut rq = heavy_query();
    rq.sort = LensSort::Relevance;
    for kind in [DriverKind::Person, DriverKind::TagsAny] {
        let mut residual = build_residual(&rq, Path::Driver(kind));
        let rel = relevance_expr(&rq, &mut residual);
        let mut p = residual.params.clone();
        let list = padded_ids(p.len() + 1, &[1, 2, 3], &mut p);
        let sql = format!(
            "SELECT {rel}, w.work_id, {} FROM works w {} WHERE w.work_id {list}",
            residual.ok_column(),
            residual.joins
        );
        let plan = plan_of(&conn, &sql, p).await;
        let mut wants = vec!["SEARCH w USING INTEGER PRIMARY KEY (rowid=?)"];
        wants.extend(PROBES);
        assert_plan(&plan, &wants, &sql);
    }
    // Hydration.
    let mut p = Vec::new();
    let list = padded_ids(1, &[1, 2], &mut p);
    let sql = format!(
        "SELECT w.work_id, w.entity_kind, w.domain, w.canonical_title, w.year, w.runtime_mins, \
         w.episode_count, w.status, w.poster_url, w.backdrop_url, s.season, s.season_year, \
         s.next_airing_at, s.next_episode FROM works w LEFT JOIN work_schedule s ON s.work_id = w.work_id \
         WHERE w.work_id {list}"
    );
    assert_plan(
        &plan_of(&conn, &sql, p).await,
        &[
            "SEARCH w USING INTEGER PRIMARY KEY (rowid=?)",
            "SEARCH s USING INTEGER PRIMARY KEY (rowid=?)",
        ],
        &sql,
    );
    for (sql, params, want) in [
        (
            "SELECT tag_slug, tag_name, rank, is_spoiler FROM work_tags INDEXED BY idx_work_tags_work_rank \
             WHERE work_id = ?1 AND is_spoiler = ?2 ORDER BY rank DESC, tag_slug LIMIT ?3",
            vec![
                TursoValue::Integer(1),
                TursoValue::Integer(0),
                TursoValue::Integer(5),
            ],
            "idx_work_tags_work_rank (work_id=? AND is_spoiler=?)",
        ),
        (
            "SELECT entity_kind, external_id FROM entity_aliases INDEXED BY idx_entity_aliases_work_tmdb \
             WHERE work_id = ?1 AND namespace = 'tmdb' AND state = 'confirmed' AND span_json IS NULL LIMIT 2",
            vec![TursoValue::Integer(1)],
            "idx_entity_aliases_work_tmdb (work_id=?)",
        ),
        (
            "SELECT external_id FROM entity_aliases INDEXED BY idx_entity_aliases_legacy_work \
             WHERE work_id = ?1 AND namespace = 'legacy' LIMIT 1",
            vec![TursoValue::Integer(1)],
            "idx_entity_aliases_legacy_work (work_id=?)",
        ),
        (
            "SELECT id FROM catalog_items WHERE id IN (?1, ?2, ?3, ?4)",
            (0..4)
                .map(|i| TursoValue::Text(format!("movie:{i}")))
                .collect(),
            "sqlite_autoindex_catalog_items_1 (id=?)",
        ),
        // Import identity: the lookup index, state bound, raw-capped.
        (
            "SELECT work_id, COALESCE(span_json, '') FROM entity_aliases INDEXED BY idx_entity_aliases_lookup \
             WHERE namespace = ?1 AND entity_kind = ?2 AND external_id = ?3 AND state = 'confirmed' LIMIT ?4",
            vec![
                TursoValue::Text("tmdb".into()),
                TursoValue::Text("tv".into()),
                TursoValue::Text("1".into()),
                TursoValue::Integer(33),
            ],
            "idx_entity_aliases_lookup (namespace=? AND entity_kind=? AND external_id=? AND state=?)",
        ),
        (
            "SELECT 1 FROM entity_aliases INDEXED BY idx_entity_aliases_identity \
             WHERE namespace = ?1 AND entity_kind = ?2 AND external_id = ?3 AND work_id = ?4 \
             AND COALESCE(span_json, '') = ?5",
            vec![
                TursoValue::Text("tmdb".into()),
                TursoValue::Text("tv".into()),
                TursoValue::Text("1".into()),
                TursoValue::Integer(1),
                TursoValue::Text(String::new()),
            ],
            "idx_entity_aliases_identity (namespace=? AND entity_kind=? AND external_id=? AND work_id=?",
        ),
    ] {
        let plan = plan_of(&conn, sql, params).await;
        assert_plan(&plan, &[want], sql);
        assert!(!plan.contains("SORTER"), "{plan}");
    }
    // Import and scrape reads (titles, tags, aliases): the production
    // statements, each an index search under a row cap.
    for (sql, want) in VelvetDb::BOUNDED_READS {
        let params = match sql.matches('?').count() {
            3 => vec![
                TursoValue::Integer(1),
                TursoValue::Text("canonical".into()),
                TursoValue::Text("x".into()),
            ],
            4 => vec![
                TursoValue::Text("tmdb".into()),
                TursoValue::Text("tv".into()),
                TursoValue::Text("1".into()),
                TursoValue::Integer(65),
            ],
            5 => vec![
                TursoValue::Text("tmdb".into()),
                TursoValue::Text("tv".into()),
                TursoValue::Text("1".into()),
                TursoValue::Integer(1),
                TursoValue::Integer(33),
            ],
            _ => vec![TursoValue::Integer(1), TursoValue::Integer(65)],
        };
        let plan = plan_of(&conn, sql, params).await;
        assert_plan(&plan, &[want], sql);
        assert!(!plan.contains("SORTER"), "{plan}");
    }
    drop(conn);
    cleanup(&path);
}

#[tokio::test]
async fn rust_global_order_matches_sql_order_by_for_every_sort() {
    let (db, path) = open("order").await;
    let f = fixture(11, 400);
    seed(&db, &f).await;
    let conn = db.lock_conn().await.unwrap();
    for (sort, sql) in [
        (
            LensSort::YearDesc,
            "SELECT year, work_id FROM works ORDER BY year IS NULL, year DESC, work_id DESC",
        ),
        (
            LensSort::YearAsc,
            "SELECT year, work_id FROM works ORDER BY year IS NULL, year ASC, work_id ASC",
        ),
        (
            LensSort::RuntimeAsc,
            "SELECT runtime_mins, work_id FROM works ORDER BY runtime_mins IS NULL, runtime_mins, work_id",
        ),
        (
            LensSort::TitleAsc,
            "SELECT sort_title, work_id FROM works ORDER BY sort_title, work_id",
        ),
        (
            LensSort::Updated,
            "SELECT updated_at, work_id FROM works ORDER BY updated_at DESC, work_id DESC",
        ),
    ] {
        let mut rows = conn.query(sql, ()).await.unwrap();
        let mut from_sql = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            from_sql.push((
                Key::from_value(row.get_value(0).unwrap()).unwrap(),
                row.get::<i64>(1).unwrap(),
            ));
        }
        drop(rows);
        let mut from_rust = from_sql.clone();
        from_rust.sort_by(|a, b| cmp_global(sort, (&a.0, a.1), (&b.0, b.1)));
        assert_eq!(from_rust, from_sql, "{sort:?}");
        let ids: Vec<i64> = from_sql.iter().map(|r| r.1).collect();
        assert_eq!(
            ids,
            Oracle::new(&f).ordered(&LensQuery::default(), sort),
            "{sort:?} oracle"
        );
    }
    drop(conn);
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Keyset correctness
// ---------------------------------------------------------------------------

#[tokio::test]
async fn keyset_walks_equal_the_full_ordered_result_for_every_sort_and_plan() {
    let (db, path) = open("keyset").await;
    let f = fixture(7, 700);
    seed(&db, &f).await;
    let oracle = Oracle::new(&f);
    let lenses = [
        "",
        "sort=year_asc",
        "sort=runtime_asc",
        "sort=title_asc",
        "sort=updated",
        "sort=next_airing",
        "domain=anime&formats=cour,ona,short&sort=title_asc",
        "domain=movie&max_runtime_mins=120&sort=runtime_asc",
        "tags_none=gore,romance&min_year=2000&sort=year_desc",
        "tags_any=mecha,space&min_tag_rank=30&sort=relevance",
        "tags_all=magic&sort=relevance",
        "person_id=p3&sort=year_asc",
        "studio_id=s2&sort=updated",
        "season_year=2025&sort=title_asc",
        "season=FALL&season_year=2026",
        "airing_status=releasing&sort=runtime_asc",
        "airing_status=finished&domain=tv&max_episodes=13",
        "preset=currently_airing",
        "sort=relevance",
    ];
    for lens in lenses {
        for limit in [1usize, 7, 24, 100] {
            if limit == 1
                && !lens.contains("person")
                && !lens.contains("studio")
                && !lens.is_empty()
            {
                continue; // limit 1 over the big walks is covered by "" and the driver lenses
            }
            let base = params(&format!(
                "{lens}{}limit={limit}",
                if lens.is_empty() { "" } else { "&" }
            ));
            for limits in [
                Limits::default(),
                Limits {
                    driver_cap: 0,
                    ..Limits::default()
                },
            ] {
                let (ids, pages) = walk_pages(&db, &base, limits).await;
                let applied = &pages[0].0.applied_lens;
                let want = oracle.ordered(&applied.query, applied.effective_sort);
                assert_unique(&ids);
                assert_eq!(
                    ids, want,
                    "lens {lens:?} limit {limit} cap {}",
                    limits.driver_cap
                );
                assert!(pages.iter().all(|(p, _)| p.applied_lens == *applied));
            }
        }
    }
    // Both plans really ran.
    let (_, pages) = walk_pages(&db, &params("person_id=p3"), Limits::default()).await;
    assert_eq!(pages[0].1.plan, "driver:person");
    let (_, pages) = walk_pages(
        &db,
        &params("person_id=p3"),
        Limits {
            driver_cap: 0,
            ..Limits::default()
        },
    )
    .await;
    assert_eq!(pages[0].1.plan, "walk");
    assert_eq!(pages[0].1.drivers_rejected, 1);
    let (_, pages) = walk_pages(&db, &params("preset=currently_airing"), Limits::default()).await;
    assert_eq!(
        pages[0].1.plan, "schedule",
        "next_airing always walks the schedule index"
    );
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn committed_lens_view_matches_sql_pages_and_driver_accounting() {
    let (sql, path) = open("covering-view").await;
    sql.cache.search.disable_stamp();
    assert!(sql.committed_revision().await.unwrap().is_none());
    seed(&sql, &fixture(13, 180)).await;
    let indexed = VelvetDb::open(&path).await.unwrap();
    assert!(indexed.committed_revision().await.unwrap().is_some());
    let queries = [
        "person_id=p2&sort=title_asc",
        "studio_id=s1&sort=year_asc",
        "season_year=2026&sort=runtime_asc",
        "airing_status=releasing&sort=updated",
        "tags_all=mecha&tags_any=gore&sort=relevance&exclude_spoilers=false",
        "tags_any=romance&tags_none=magic&sort=year_desc",
        "sort=next_airing",
        "sort=year_asc",
        "sort=year_desc",
        "sort=runtime_asc",
        "sort=updated",
        "sort=title_asc",
        "domain=anime&formats=cour&tags_none=space&sort=year_asc",
    ];
    for query in queries {
        let mut p = params(&format!("{query}&limit=4"));
        let limits = if query.contains("tags_none=space") {
            Limits {
                visit_budget: 12,
                driver_cap: 0,
                ..Limits::default()
            }
        } else {
            Limits::default()
        };
        for _ in 0..3 {
            let (want, mut want_stats) = sql.discover_with_stats(&p, now(), limits).await.unwrap();
            let (got, mut got_stats) = indexed
                .discover_with_stats(&p, now(), limits)
                .await
                .unwrap();
            assert!(
                want_stats.statements > 0,
                "SQL reference must execute SQL: {query}"
            );
            assert_eq!(got_stats.statements, 0, "{query}");
            got_stats.statements = 0;
            want_stats.statements = 0;
            assert_eq!(got_stats, want_stats, "{query}");
            assert_eq!(got, want, "{query}");
            if !got.has_more {
                break;
            }
            p.cursor = got.next_cursor;
        }
    }
    drop(indexed);
    drop(sql);
    cleanup(&path);
}

#[tokio::test]
async fn null_phase_boundaries_hold_at_exactly_limit_rows() {
    let (db, path) = open("nulls").await;
    let mut f = Fixture::default();
    // One partition: 7 dated works (two share a year), then 9 undated ones.
    for id in 1..=16 {
        f.works.push(FW {
            id,
            domain: WorkDomain::Movie,
            kind: EntityKind::Movie,
            sort_title: format!("t{id:02}"),
            year: (id <= 7).then_some(2000 + (id % 6)),
            runtime: (id % 2 == 0).then_some(90),
            episodes: None,
            status: None,
            updated_at: "2026-10-01T12:00:00.000000000Z".into(),
        });
    }
    seed(&db, &f).await;
    let oracle = Oracle::new(&f);
    for sort in ["year_desc", "year_asc", "runtime_asc"] {
        for limit in [6, 7, 8, 9, 16] {
            let base = params(&format!(
                "domain=movie&formats=movie&sort={sort}&limit={limit}"
            ));
            let (ids, pages) = walk_pages(&db, &base, Limits::default()).await;
            let applied = &pages[0].0.applied_lens;
            assert_eq!(
                ids,
                oracle.ordered(&applied.query, applied.effective_sort),
                "{sort} {limit}"
            );
            if sort.starts_with("year") && limit == 7 {
                // Page one ends exactly on the last dated work: the cursor is
                // still phase 0, and page two is entirely the NULL phase.
                let key = Key::Int(2000);
                let _ = key;
                assert_eq!(pages[0].0.items.len(), 7);
                assert!(pages[0].0.items.iter().all(|i| i.year.is_some()));
                assert!(pages[1].0.items.iter().all(|i| i.year.is_none()));
                let raw = pages[0].0.next_cursor.as_deref().unwrap();
                let k = cursor_key(&db.lock_conn().await.unwrap()).await.unwrap();
                let payload = cursor::decode(&k, raw).unwrap();
                assert_eq!(payload.phase, 0);
            }
        }
    }
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn skewed_equal_key_runs_and_empty_partitions_walk_exactly() {
    let (db, path) = open("skew").await;
    let mut f = Fixture::default();
    // 300 anime cours share one year (one equal-key run five chunks long),
    // 40 tv series are spread out, and 25 of 27 partitions are empty.
    for id in 1..=340 {
        let cour = id <= 300;
        f.works.push(FW {
            id,
            domain: if cour {
                WorkDomain::Anime
            } else {
                WorkDomain::Tv
            },
            kind: if cour {
                EntityKind::Cour
            } else {
                EntityKind::Series
            },
            sort_title: "same".into(),
            year: Some(if cour { 2020 } else { 1980 + id % 40 }),
            runtime: Some(24),
            episodes: Some(12),
            status: None,
            updated_at: "2026-10-01T12:00:00.000000000Z".into(),
        });
    }
    seed(&db, &f).await;
    let oracle = Oracle::new(&f);
    for lens in [
        "",
        "sort=year_asc",
        "sort=title_asc",
        "sort=updated",
        "sort=runtime_asc",
    ] {
        for limit in [7, 100] {
            let base = params(&format!("{lens}&limit={limit}"));
            let (ids, pages) = walk_pages(&db, &base, Limits::default()).await;
            let applied = &pages[0].0.applied_lens;
            assert_eq!(
                ids,
                oracle.ordered(&applied.query, applied.effective_sort),
                "{lens} {limit}"
            );
            // The equal-key tail escalates 8 → 64, so fetched rows stay
            // proportional to rows popped (no re-reading of the run).
            let fetched: u64 = pages.iter().map(|(_, s)| s.walk_fetched).sum();
            assert!(
                fetched <= 2 * 340 + 64 * 27 * pages.len() as u64,
                "fetched {fetched}"
            );
        }
    }
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn deep_pages_and_budget_exhaustion_report_partial_and_resume_exactly() {
    let (db, path) = open("budget").await;
    let mut f = Fixture::default();
    // 3,000 movies; only every 400th carries the tag the lens wants, so a
    // page needs far more visits than any small budget allows.
    for id in 1..=3000 {
        f.works.push(FW {
            id,
            domain: WorkDomain::Movie,
            kind: EntityKind::Movie,
            sort_title: format!("m{id}"),
            year: Some(1950 + id % 70),
            runtime: Some(90),
            episodes: None,
            status: None,
            updated_at: "2026-10-01T12:00:00.000000000Z".into(),
        });
        if id % 400 == 0 {
            f.tags.push(FTag {
                work: id,
                slug: "rare".into(),
                rank: 50,
                spoiler: false,
            });
        }
        // A common tag so the walk residual has a probe on every row.
        f.tags.push(FTag {
            work: id,
            slug: "common".into(),
            rank: 50,
            spoiler: false,
        });
    }
    seed(&db, &f).await;
    let oracle = Oracle::new(&f);
    // Force the walk (the rare tag would otherwise drive) with a small budget.
    let base = params("domain=movie&formats=movie&tags_all=rare,common&limit=3");
    for budget in [100, 257, 4096] {
        let limits = Limits {
            driver_cap: 0,
            visit_budget: budget,
            ..Limits::default()
        };
        let (ids, pages) = walk_pages(&db, &base, limits).await;
        let applied = &pages[0].0.applied_lens;
        assert_eq!(
            ids,
            oracle.ordered(&applied.query, applied.effective_sort),
            "budget {budget}"
        );
        assert!(pages.iter().all(|(_, s)| s.plan == "walk"));
        let partial = pages.iter().filter(|(p, _)| p.partial).count();
        if budget < 3000 {
            assert!(partial > 0, "budget {budget} never ran out");
        } else {
            assert_eq!(partial, 0, "3,000 rows fit one full budget");
        }
        for (page, stats) in &pages {
            assert!(stats.walk_debited <= budget as u64);
            if page.partial {
                assert!(page.has_more && page.items.len() < 3);
                assert_eq!(page.total_estimate, None);
            }
        }
    }
    // A deep page continues from its cursor at the same cost as page one.
    let base = params("domain=movie&formats=movie&sort=title_asc&limit=24");
    let (ids, pages) = walk_pages(&db, &base, Limits::default()).await;
    assert_eq!(ids.len(), 3000);
    let first = pages[0].1.walk_fetched;
    let deep = pages[100].1.walk_fetched;
    assert!(
        deep <= first + 72,
        "deep page fetched {deep} vs first {first}"
    );
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn driver_probes_share_one_raw_budget_and_reject_on_overflow() {
    let (db, path) = open("drivers").await;
    let mut f = Fixture::default();
    // 16 tags × 80 works each = 1,280 raw hits: tags_any overflows the
    // shared 1,000-row budget even though each branch alone fits.
    for id in 1..=1280 {
        f.works.push(FW {
            id,
            domain: WorkDomain::Anime,
            kind: EntityKind::Cour,
            sort_title: format!("w{id}"),
            year: Some(2000 + id % 20),
            runtime: None,
            episodes: None,
            status: Some(if id % 3 == 0 {
                WorkStatus::Releasing
            } else {
                WorkStatus::Finished
            }),
            updated_at: "2026-10-01T12:00:00.000000000Z".into(),
        });
        f.tags.push(FTag {
            work: id,
            slug: format!("t{}", (id - 1) / 80),
            rank: id % 101,
            spoiler: false,
        });
    }
    // A small studio for the next driver.
    for id in 1..=12 {
        f.edges.push(FEdge {
            src_kind: "work",
            src_id: id.to_string(),
            edge_kind: "produced_by",
            dst_kind: "studio",
            dst_id: "tiny".into(),
        });
    }
    seed(&db, &f).await;
    let oracle = Oracle::new(&f);
    let all_tags = (0..16)
        .map(|i| format!("t{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let (ids, pages) = walk_pages(
        &db,
        &params(&format!("tags_any={all_tags}&sort=relevance")),
        Limits::default(),
    )
    .await;
    let first = &pages[0];
    assert_eq!(first.1.plan, "walk");
    assert_eq!(first.1.drivers_rejected, 1);
    assert!(
        first.1.driver_rows <= 1001,
        "one shared budget: {}",
        first.1.driver_rows
    );
    assert_eq!(
        first.0.applied_lens.effective_sort,
        LensSort::YearDesc,
        "relevance fell back"
    );
    assert_eq!(
        ids,
        oracle.ordered(&first.0.applied_lens.query, LensSort::YearDesc)
    );
    // With the studio present, the overflowing tags driver is skipped for
    // the next one in priority order... studio comes first anyway, so test
    // status (releasing: 426 works) after an overflowing tags_any.
    let (ids, pages) = walk_pages(
        &db,
        &params(&format!(
            "tags_any={all_tags}&airing_status=releasing&sort=relevance&limit=50"
        )),
        Limits::default(),
    )
    .await;
    assert_eq!(pages[0].1.plan, "driver:status");
    assert_eq!(pages[0].1.drivers_rejected, 1);
    assert!(pages[0].1.driver_rows <= 1001 + 427);
    assert_eq!(
        pages[0].0.applied_lens.effective_sort,
        LensSort::Relevance,
        "any fitting driver allows relevance"
    );
    assert_eq!(
        ids,
        oracle.ordered(&pages[0].0.applied_lens.query, LensSort::Relevance)
    );
    assert!(
        pages
            .iter()
            .all(|(p, _)| p.total_estimate == Some(ids.len() as u64))
    );
    // Studio driver: 12 candidates, exact count, materialized ≤ 12.
    let (ids, pages) = walk_pages(&db, &params("studio_id=tiny&limit=5"), Limits::default()).await;
    assert_eq!(pages[0].1.plan, "driver:studio");
    assert_eq!(pages[0].1.driver_rows, 12);
    assert_eq!(pages[0].1.materialized, 12);
    assert_eq!(ids.len(), 12);
    assert!(pages.iter().all(|(p, _)| p.total_estimate == Some(12)));
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn a_person_with_three_credits_on_one_work_appears_once_in_both_plans() {
    let (db, path) = open("dedupe").await;
    let mut f = Fixture::default();
    for id in 1..=5 {
        f.works.push(FW {
            id,
            domain: WorkDomain::Movie,
            kind: EntityKind::Movie,
            sort_title: format!("w{id}"),
            year: Some(2000 + id),
            runtime: Some(100),
            episodes: None,
            status: None,
            updated_at: "2026-10-01T12:00:00.000000000Z".into(),
        });
    }
    for (src_kind, src, kind, dst_kind, dst) in [
        ("work", "2", "directed_by", "person", "auteur"),
        ("work", "2", "written_by", "person", "auteur"),
        ("work", "2", "scored_by", "person", "auteur"),
        ("person", "auteur", "acted_in", "work", "2"),
        ("person", "auteur", "acted_in", "work", "4"),
        ("work", "5", "written_by", "person", "auteur"),
    ] {
        f.edges.push(FEdge {
            src_kind,
            src_id: src.into(),
            edge_kind: kind,
            dst_kind,
            dst_id: dst.into(),
        });
    }
    seed(&db, &f).await;
    for limits in [
        Limits::default(),
        Limits {
            driver_cap: 0,
            ..Limits::default()
        },
    ] {
        let (ids, pages) = walk_pages(&db, &params("person_id=auteur&limit=2"), limits).await;
        assert_eq!(ids, vec![5, 4, 2], "cap {}", limits.driver_cap);
        if limits.driver_cap > 0 {
            assert_eq!(pages[0].1.plan, "driver:person");
            assert_eq!(pages[0].0.total_estimate, Some(3));
        }
    }
    drop(db);
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Spoilers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn spoiler_rows_are_invisible_every_preset_equals_a_stripped_copy() {
    let full = fixture(21, 600);
    let stripped = full.without_spoilers();
    assert!(stripped.tags.len() < full.tags.len());
    let (a, pa) = open("spoil-a").await;
    let (b, pb) = open("spoil-b").await;
    seed(&a, &full).await;
    seed(&b, &stripped).await;
    let mut lenses: Vec<String> = velvet_proto::lenses::LensPreset::ALL
        .iter()
        .flat_map(|p| {
            [
                format!("preset={}", p.as_str()),
                format!("preset={}&tags_any=mecha,space&sort=relevance", p.as_str()),
                format!("preset={}&tags_none=gore", p.as_str()),
            ]
        })
        .collect();
    lenses.extend(
        [
            "tags_all=romance&limit=9",
            "tags_any=elf,magic,isekai&min_tag_rank=20&sort=relevance&limit=13",
            "tags_none=time-skip,gore&sort=title_asc",
            "tags_any=elf&tags_none=gore&sort=relevance",
            "tags_all=school,music",
        ]
        .map(String::from),
    );
    for lens in &lenses {
        for limits in [
            Limits::default(),
            Limits {
                driver_cap: 0,
                ..Limits::default()
            },
        ] {
            let (ids_a, pages_a) = walk_pages(&a, &params(lens), limits).await;
            let (ids_b, pages_b) = walk_pages(&b, &params(lens), limits).await;
            assert_eq!(ids_a, ids_b, "{lens}");
            assert_eq!(pages_a.len(), pages_b.len(), "{lens}");
            for ((x, _), (y, _)) in pages_a.iter().zip(&pages_b) {
                assert_eq!(x.items, y.items, "{lens}: items (incl. tags) differ");
                assert_eq!(
                    (x.has_more, x.total_estimate, x.partial, &x.applied_lens),
                    (y.has_more, y.total_estimate, y.partial, &y.applied_lens),
                    "{lens}"
                );
            }
            assert!(
                pages_a
                    .iter()
                    .flat_map(|(p, _)| &p.items)
                    .all(|i| i.tags.iter().all(|t| !t.spoiler)),
                "{lens}: a spoiler tag leaked into an item"
            );
        }
    }
    // Opting in shows them (and so differs from the stripped copy).
    let (with, _) = walk_pages(
        &a,
        &params("tags_any=gore&exclude_spoilers=false&limit=100"),
        Limits::default(),
    )
    .await;
    let (without, _) = walk_pages(
        &b,
        &params("tags_any=gore&exclude_spoilers=false&limit=100"),
        Limits::default(),
    )
    .await;
    assert!(with.len() > without.len());
    drop(a);
    drop(b);
    cleanup(&pa);
    cleanup(&pb);
}

// ---------------------------------------------------------------------------
// Cursors and totals
// ---------------------------------------------------------------------------

async fn first_page(db: &VelvetDb, lens: &str) -> DiscoveryPage {
    db.discover_params(&params(lens), now()).await.unwrap()
}

fn lens_err(r: Result<DiscoveryPage, DiscoverError>) -> LensError {
    match r {
        Err(DiscoverError::Lens(e)) => e,
        other => panic!("expected a lens error, got {other:?}"),
    }
}

#[tokio::test]
async fn cursors_reject_tamper_and_mismatch_and_freeze_traversal_choices() {
    let (db, path) = open("cursors").await;
    let mut f = fixture(5, 500);
    // Guarantee a multi-page FALL 2026 seasonal lens.
    let scheduled: HashSet<i64> = f.scheds.iter().map(|s| s.work).collect();
    let extra: Vec<i64> = f
        .works
        .iter()
        .filter(|w| {
            w.domain == WorkDomain::Anime
                && matches!(
                    w.kind,
                    EntityKind::Cour | EntityKind::Ona | EntityKind::Short
                )
                && !scheduled.contains(&w.id)
        })
        .map(|w| w.id)
        .take(9)
        .collect();
    assert_eq!(extra.len(), 9);
    for work in extra {
        f.scheds.push(FSched {
            work,
            season: Some(AnimeSeason::Fall),
            season_year: Some(2026),
            next: None,
        });
    }
    seed(&db, &f).await;
    let page = first_page(&db, "domain=anime&limit=5").await;
    let cursor = page.next_cursor.unwrap();
    let with = |lens: &str, c: &str| params(&format!("{lens}&cursor={c}"));
    // Tamper: flip one payload character.
    let mut bytes = cursor.clone().into_bytes();
    bytes[6] = if bytes[6] == b'A' { b'B' } else { b'A' };
    let forged = String::from_utf8(bytes).unwrap();
    assert_eq!(
        lens_err(
            db.discover_params(&with("domain=anime&limit=5", &forged), now())
                .await
        ),
        LensError::InvalidCursor
    );
    assert_eq!(
        lens_err(
            db.discover_params(&with("domain=anime", "lc1.x.y"), now())
                .await
        ),
        LensError::InvalidCursor
    );
    // A different lens: mismatch. A different page size: fine.
    assert_eq!(
        lens_err(
            db.discover_params(&with("domain=tv&limit=5", &cursor), now())
                .await
        ),
        LensError::CursorMismatch
    );
    assert_eq!(
        lens_err(
            db.discover_params(&with("domain=anime&sort=relevance&limit=5", &cursor), now())
                .await
        ),
        LensError::CursorMismatch,
        "requested sort is part of the fingerprint"
    );
    let resumed = db
        .discover_params(&with("domain=anime&limit=9", &cursor), now())
        .await
        .unwrap();
    assert_eq!(resumed.items.len(), 9);
    // A cursor signed by another database is invalid here.
    let (other, opath) = open("cursors-other").await;
    seed(&other, &f).await;
    assert_eq!(
        lens_err(
            other
                .discover_params(&with("domain=anime&limit=5", &cursor), now())
                .await
        ),
        LensError::InvalidCursor
    );
    drop(other);
    cleanup(&opath);

    // Frozen season default: a FALL 2026 traversal keeps going in winter.
    let page = first_page(&db, "preset=seasonal_anime&limit=2").await;
    assert_eq!(page.applied_lens.query.season, Some(AnimeSeason::Fall));
    let c = page.next_cursor.expect("seasonal fixture has more than 2");
    let winter = Utc.with_ymd_and_hms(2027, 2, 1, 0, 0, 0).unwrap();
    let next = db
        .discover_params(&with("preset=seasonal_anime&limit=2", &c), winter)
        .await
        .unwrap();
    assert_eq!(
        next.applied_lens.query.season,
        Some(AnimeSeason::Fall),
        "frozen, not re-resolved"
    );
    assert_eq!(next.applied_lens.query.season_year, Some(2026));
    // An explicit, different season is a different lens.
    assert_eq!(
        lens_err(
            db.discover_params(
                &with(
                    "preset=seasonal_anime&season=winter&season_year=2027&limit=2",
                    &c
                ),
                winter
            )
            .await
        ),
        LensError::CursorMismatch
    );
    // The whole frozen traversal equals the oracle for FALL 2026.
    let (ids, _) = walk_pages(
        &db,
        &params("preset=seasonal_anime&limit=3"),
        Limits::default(),
    )
    .await;
    let fall = params("preset=seasonal_anime")
        .resolve(now())
        .unwrap()
        .query;
    assert_eq!(ids, Oracle::new(&f).ordered(&fall, LensSort::TitleAsc));
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn a_relevance_cursor_whose_driver_overflows_is_stale() {
    let (db, path) = open("stale").await;
    let mut f = Fixture::default();
    for id in 1..=6 {
        f.works.push(FW {
            id,
            domain: WorkDomain::Anime,
            kind: EntityKind::Cour,
            sort_title: format!("w{id}"),
            year: Some(2020),
            runtime: None,
            episodes: None,
            status: None,
            updated_at: "2026-10-01T12:00:00.000000000Z".into(),
        });
        f.tags.push(FTag {
            work: id,
            slug: "mecha".into(),
            rank: 10 * id,
            spoiler: false,
        });
    }
    seed(&db, &f).await;
    let page = first_page(&db, "tags_any=mecha&sort=relevance&limit=2").await;
    assert_eq!(page.applied_lens.effective_sort, LensSort::Relevance);
    assert_eq!(
        page.items.iter().map(|i| i.work_id).collect::<Vec<_>>(),
        vec![6, 5]
    );
    let cursor = page.next_cursor.unwrap();
    // The tag now has 1,200 hits: the driver no longer fits.
    let mut more = Fixture::default();
    for id in 7..=1206 {
        more.works.push(FW {
            id,
            domain: WorkDomain::Anime,
            kind: EntityKind::Cour,
            sort_title: format!("w{id}"),
            year: Some(2021),
            runtime: None,
            episodes: None,
            status: None,
            updated_at: "2026-10-01T12:00:00.000000000Z".into(),
        });
        more.tags.push(FTag {
            work: id,
            slug: "mecha".into(),
            rank: 1,
            spoiler: false,
        });
    }
    seed(&db, &more).await;
    let r = db
        .discover_params(
            &params(&format!(
                "tags_any=mecha&sort=relevance&limit=2&cursor={cursor}"
            )),
            now(),
        )
        .await;
    assert_eq!(lens_err(r), LensError::StaleCursor);
    // A fresh request falls back to year_desc, explicitly.
    let fresh = first_page(&db, "tags_any=mecha&sort=relevance&limit=2").await;
    assert_eq!(fresh.applied_lens.effective_sort, LensSort::YearDesc);
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn total_estimate_is_exact_for_drivers_and_first_page_only_for_walks() {
    let (db, path) = open("totals").await;
    let f = fixture(9, 500);
    seed(&db, &f).await;
    let oracle = Oracle::new(&f);
    let lens = "studio_id=s1&limit=3";
    let (ids, pages) = walk_pages(&db, &params(lens), Limits::default()).await;
    assert!(pages.len() > 1);
    let want = ids.len() as u64;
    assert!(
        pages
            .iter()
            .all(|(p, s)| p.total_estimate == Some(want) && s.plan == "driver:studio")
    );
    assert_eq!(
        ids,
        oracle.ordered(&pages[0].0.applied_lens.query, LensSort::YearDesc)
    );
    // Walk: unknown while more remains, and on every later page.
    let (_, pages) = walk_pages(&db, &params("domain=tv&limit=10"), Limits::default()).await;
    assert!(pages.len() > 1);
    assert!(pages.iter().all(|(p, _)| p.total_estimate.is_none()));
    // A walk that fits one page reports its count.
    let one = first_page(
        &db,
        "domain=movie&formats=movie&max_runtime_mins=75&limit=100",
    )
    .await;
    assert!(!one.has_more);
    assert_eq!(one.total_estimate, Some(one.items.len() as u64));
    drop(db);
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Items and media ids
// ---------------------------------------------------------------------------

async fn catalog(db: &VelvetDb, id: &str) {
    let conn = db.lock_conn().await.unwrap();
    conn.execute(
        "INSERT INTO catalog_items (id, kind, payload, updated_at) VALUES (?1, 'movie', '{}', 'x')",
        (id,),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn media_ids_are_emitted_only_for_ids_the_local_catalog_serves() {
    let (db, path) = open("media").await;
    let new = |kind, domain, title: &str, year| {
        let mut w = WorkRecord::new(kind, domain, title);
        w.year = Some(year);
        w
    };
    let alias = |ns: &str, kind: &str, ext: &str, work| EntityAlias::new(ns, kind, ext, work);
    // Alias-only movie with a catalog entry.
    let film = db
        .create_work(&new(
            EntityKind::Movie,
            WorkDomain::Movie,
            "Inception",
            2010,
        ))
        .await
        .unwrap();
    db.upsert_alias(&alias("tmdb", "movie", "27205", film))
        .await
        .unwrap();
    catalog(&db, "movie:27205").await;
    // An anime film: a `movie` alias stays `movie:` in the anime domain.
    let anime_film = db
        .create_work(&new(
            EntityKind::Movie,
            WorkDomain::Anime,
            "Your Name",
            2016,
        ))
        .await
        .unwrap();
    db.upsert_alias(&alias("tmdb", "movie", "372058", anime_film))
        .await
        .unwrap();
    catalog(&db, "movie:372058").await;
    // An anime show: a `tv` alias becomes `anime:`.
    let show = db
        .create_work(&new(EntityKind::Series, WorkDomain::Anime, "Frieren", 2023))
        .await
        .unwrap();
    db.upsert_alias(&alias("tmdb", "tv", "209867", show))
        .await
        .unwrap();
    catalog(&db, "anime:209867").await;
    // Not in the catalog: no media id.
    let uncataloged = db
        .create_work(&new(EntityKind::Movie, WorkDomain::Movie, "Nowhere", 2001))
        .await
        .unwrap();
    db.upsert_alias(&alias("tmdb", "movie", "999", uncataloged))
        .await
        .unwrap();
    // Only a spanned alias (a cour): no media id.
    let cour = db
        .create_work(&new(EntityKind::Cour, WorkDomain::Anime, "AoT S1", 2013))
        .await
        .unwrap();
    let mut spanned = alias("tmdb", "tv", "1429", cour);
    spanned.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(1),
        ep_end: Some(25),
        work_ep_start: None,
    });
    db.upsert_alias(&spanned).await.unwrap();
    catalog(&db, "anime:1429").await;
    // Two un-spanned TMDb aliases suppress the alias candidate.
    let twice = db
        .create_work(&new(EntityKind::Movie, WorkDomain::Movie, "Twice", 2005))
        .await
        .unwrap();
    db.upsert_alias(&alias("tmdb", "movie", "555", twice))
        .await
        .unwrap();
    db.upsert_alias(&alias("tmdb", "tv", "556", twice))
        .await
        .unwrap();
    catalog(&db, "movie:555").await;
    // History-only: a legacy work from watch history, in the catalog.
    db.upsert_watch_progress(&WatchProgress {
        media_id: "series:95479".into(),
        kind: MediaKind::Series,
        title: "Jujutsu Kaisen".into(),
        season: Some(1),
        episode: Some(1),
        position_secs: 10.0,
        duration_secs: Some(1400.0),
        percent: 1.0,
        watched: false,
        last_played: now(),
    })
    .await
    .unwrap();
    catalog(&db, "series:95479").await;
    let legacy = db
        .resolve_legacy_media_id("series:95479")
        .await
        .unwrap()
        .unwrap();
    // Drop its seed TMDb alias so only the legacy key can produce the id.
    {
        let conn = db.lock_conn().await.unwrap();
        conn.execute(
            "DELETE FROM entity_aliases WHERE work_id = ?1 AND namespace = 'tmdb'",
            (legacy,),
        )
        .await
        .unwrap();
    }
    let page = first_page(&db, "limit=100").await;
    let media: HashMap<i64, Option<String>> = page
        .items
        .iter()
        .map(|i| (i.work_id, i.media_id.clone()))
        .collect();
    assert_eq!(media[&film].as_deref(), Some("movie:27205"));
    assert_eq!(media[&anime_film].as_deref(), Some("movie:372058"));
    assert_eq!(media[&show].as_deref(), Some("anime:209867"));
    assert_eq!(media[&uncataloged], None);
    assert_eq!(media[&cour], None);
    assert_eq!(media[&twice], None, "two un-spanned TMDb aliases suppress");
    assert_eq!(media[&legacy].as_deref(), Some("series:95479"));
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn items_carry_top_five_visible_tags_and_schedule_fields() {
    let (db, path) = open("items").await;
    let mut f = Fixture::default();
    f.works.push(FW {
        id: 1,
        domain: WorkDomain::Anime,
        kind: EntityKind::Cour,
        sort_title: "x".into(),
        year: Some(2026),
        runtime: Some(24),
        episodes: Some(12),
        status: Some(WorkStatus::Releasing),
        updated_at: "2026-10-01T12:00:00.000000000Z".into(),
    });
    for (slug, rank, spoiler) in [
        ("a", 90, false),
        ("b", 95, true),
        ("c", 80, false),
        ("d", 80, false),
        ("e", 70, false),
        ("f", 60, false),
        ("g", 99, true),
    ] {
        f.tags.push(FTag {
            work: 1,
            slug: slug.into(),
            rank,
            spoiler,
        });
    }
    f.scheds.push(FSched {
        work: 1,
        season: Some(AnimeSeason::Fall),
        season_year: Some(2026),
        next: Some(1_790_000_000),
    });
    seed(&db, &f).await;
    let item = first_page(&db, "").await.items.remove(0);
    let slugs: Vec<&str> = item.tags.iter().map(|t| t.slug.as_str()).collect();
    assert_eq!(
        slugs,
        ["a", "c", "d", "e", "f"],
        "visible only, rank desc then slug"
    );
    let item = first_page(&db, "exclude_spoilers=false")
        .await
        .items
        .remove(0);
    let slugs: Vec<&str> = item.tags.iter().map(|t| t.slug.as_str()).collect();
    assert_eq!(slugs, ["g", "b", "a", "c", "d"], "both partitions merged");
    assert!(item.tags[0].spoiler);
    assert_eq!(
        (item.season, item.season_year, item.next_airing_at),
        (Some(AnimeSeason::Fall), Some(2026), Some(1_790_000_000))
    );
    assert_eq!(
        (item.status, item.episode_count, item.title.as_str()),
        (Some(WorkStatus::Releasing), Some(12), "Work 1")
    );
    drop(db);
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Evidence import
// ---------------------------------------------------------------------------

fn ids(f: impl FnOnce(&mut EvidenceIds)) -> EvidenceIds {
    let mut ids = EvidenceIds::default();
    f(&mut ids);
    ids
}

fn work_ev(kind: EntityKind, domain: WorkDomain, title: &str, ids: EvidenceIds) -> WorkEvidence {
    WorkEvidence {
        ids,
        kind,
        domain,
        title: title.into(),
        titles: vec![],
        year: None,
        runtime_mins: None,
        episode_count: None,
        status: None,
        season: None,
        season_year: None,
        next_airing_at: None,
        next_airing_episode: None,
        original_language: None,
        overview: None,
        rating: None,
        genres: vec![],
        tags: vec![],
        poster_url: None,
        backdrop_url: None,
        aliases: vec![],
        confidence: 0.9,
    }
}

fn ev_alias(ns: &str, kind: &str, id: &str, span: Option<AliasSpan>) -> EvidenceAlias {
    EvidenceAlias {
        namespace: ns.into(),
        kind: kind.into(),
        id: id.into(),
        span,
        confidence: 0.8,
    }
}

fn wref(primary: EvidenceAlias) -> WorkRef {
    WorkRef {
        primary,
        corroborating: EvidenceIds::default(),
        kind: None,
    }
}

fn span(season: u16, a: u32, b: u32) -> Option<AliasSpan> {
    Some(AliasSpan {
        season: Some(season),
        ep_start: Some(a),
        ep_end: Some(b),
        work_ep_start: None,
    })
}

fn tag(slug: &str, rank: u8, spoiler: bool) -> EvidenceTag {
    EvidenceTag {
        slug: slug.into(),
        name: slug.to_uppercase(),
        category: None,
        rank,
        spoiler,
    }
}

#[tokio::test]
async fn evidence_import_creates_updates_and_attaches_with_exact_identity() {
    let (db, path) = open("import").await;
    assert!(
        db.import_evidence("user", &[], &[], &[]).await.is_err(),
        "reserved provenance"
    );
    assert!(
        db.import_evidence("Bad Provider", &[], &[], &[])
            .await
            .is_err()
    );

    // Create: ids + spanned alias + titles + tags (+ genre) + schedule.
    let mut frieren = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Frieren",
        ids(|i| {
            i.anilist = Some(154587);
            i.mal = Some(52991);
        }),
    );
    frieren.aliases = vec![ev_alias("tmdb", "tv", "209867", span(1, 1, 28))];
    frieren.titles = vec![EvidenceTitle {
        kind: TitleKind::Romaji,
        lang: Some("ja-Latn".into()),
        title: "Sousou no Frieren".into(),
    }];
    frieren.tags = vec![
        tag("elf", 90, false),
        tag("time-skip", 70, true),
        tag("Bad:Slug", 50, false),
    ];
    frieren.genres = vec!["Fantasy".into(), "Slice of Life".into()];
    frieren.year = Some(2023);
    frieren.episode_count = Some(28);
    frieren.status = Some(WorkStatus::Releasing);
    frieren.season = Some(AnimeSeason::Fall);
    frieren.season_year = Some(2026);
    frieren.next_airing_at = Some(1_790_000_000);
    frieren.next_airing_episode = Some(5);
    frieren.original_language = Some("ja".into());
    let report = db
        .import_evidence("anilist", &[frieren.clone()], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        (
            report.created,
            report.updated,
            report.aliases,
            report.schedules
        ),
        (1, 0, 3, 1)
    );
    assert_eq!(
        report.tags, 5,
        "elf, time-skip, bad-slug, fantasy, slice-of-life"
    );
    let work = db
        .resolve_work_id("anilist", "anime", "154587", None)
        .await
        .unwrap()
        .unwrap();
    let stored = db.get_work(work).await.unwrap().unwrap();
    assert_eq!(
        (stored.year, stored.episode_count, stored.status),
        (Some(2023), Some(28), Some(WorkStatus::Releasing))
    );
    let aliases = db.get_aliases_for_work(work).await.unwrap();
    assert!(
        aliases
            .iter()
            .all(|a| a.provenance == "anilist" && a.state == AliasState::Confirmed)
    );
    assert!(
        aliases
            .iter()
            .any(|a| a.namespace == "tmdb" && a.span.is_some())
    );
    let tags: Vec<String> = db
        .work_tags(work, true)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.tag_slug)
        .collect();
    assert!(tags.contains(&"fantasy".to_string()) && tags.contains(&"bad-slug".to_string()));
    assert!(
        db.works_by_normalized_title("Sousou no Frieren")
            .await
            .unwrap()
            .contains(&work)
    );
    assert_eq!(
        db.work_schedule(work).await.unwrap().unwrap().next_episode,
        Some(5)
    );

    // Re-import: matched (no duplicate aliases), tags replaced, schedule
    // replaced, empty tag lists leave tags intact.
    let mut again = frieren.clone();
    again.tags = vec![tag("elf", 95, false), tag("magic", 60, false)];
    again.genres = vec![];
    again.next_airing_at = Some(1_790_600_000);
    again.next_airing_episode = Some(6);
    let report = db
        .import_evidence("anilist", &[again.clone()], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        (
            report.created,
            report.updated,
            report.aliases,
            report.tags,
            report.schedules
        ),
        (0, 1, 0, 2, 1)
    );
    let tags: Vec<String> = db
        .work_tags(work, true)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.tag_slug)
        .collect();
    assert_eq!(tags, vec!["elf", "magic"]);
    assert_eq!(
        db.work_schedule(work).await.unwrap().unwrap().next_episode,
        Some(6)
    );
    let mut no_tags = again.clone();
    no_tags.tags = vec![];
    let report = db
        .import_evidence("anilist", &[no_tags], &[], &[])
        .await
        .unwrap();
    assert_eq!(report.tags, 0);
    assert_eq!(
        db.work_tags(work, true).await.unwrap().len(),
        2,
        "empty tag list keeps tags"
    );
    let before = db.get_work(work).await.unwrap().unwrap().updated_at;
    db.import_evidence("anilist", &[again.clone()], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        db.get_work(work).await.unwrap().unwrap().updated_at,
        before,
        "no-op import keeps updated_at"
    );

    // Alias reuse: another provider names the same work by MAL plus a new
    // Kitsu id; the Kitsu alias joins the existing work.
    let kitsu = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Frieren: Beyond",
        ids(|i| {
            i.mal = Some(52991);
            i.kitsu = Some(46474);
        }),
    );
    let report = db
        .import_evidence("kitsu", &[kitsu], &[], &[])
        .await
        .unwrap();
    assert_eq!((report.created, report.updated, report.aliases), (0, 1, 1));
    assert_eq!(
        db.resolve_work_id("kitsu", "anime", "46474", None)
            .await
            .unwrap(),
        Some(work)
    );
    assert_eq!(
        db.get_work(work).await.unwrap().unwrap().canonical_title,
        "Frieren",
        "identity never changes"
    );

    // Exact spans: an un-spanned TMDb id does not match the cour's spanned
    // alias, and a second cour of the same show is its own work.
    let cour2 = {
        let mut w = work_ev(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Frieren S2",
            ids(|i| i.anilist = Some(182255)),
        );
        w.aliases = vec![ev_alias("tmdb", "tv", "209867", span(1, 29, 40))];
        w
    };
    let report = db
        .import_evidence("anilist", &[cour2], &[], &[])
        .await
        .unwrap();
    assert_eq!(report.created, 1);
    let whole = work_ev(
        EntityKind::Series,
        WorkDomain::Anime,
        "Frieren (TMDb)",
        ids(|i| i.tmdb = Some(209867)),
    );
    let report = db
        .import_evidence("tmdb", &[whole], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        report.created, 1,
        "un-spanned id matches only un-spanned aliases"
    );

    // Ambiguity: ids that name two different works are skipped.
    let both = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Conflict",
        ids(|i| {
            i.anilist = Some(154587);
            i.kitsu = Some(1);
        }),
    );
    let other = db
        .import_evidence(
            "kitsu",
            &[work_ev(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Other",
                ids(|i| i.kitsu = Some(1)),
            )],
            &[],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(other.created, 1);
    let report = db
        .import_evidence("anilist", &[both], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        (report.created, report.updated, report.skipped_ambiguous),
        (0, 0, 1)
    );

    // Credits with Foundation 1 directions, and unknown/ambiguous subjects.
    let subject = || wref(ev_alias("anilist", "anime", "154587", None));
    let credit = |role, id: &str| CreditEvidence {
        subject: subject(),
        role,
        entity_id: id.into(),
        name: "Name".into(),
        character: (role == CreditRole::Cast).then(|| "Frieren".into()),
        ordinal: Some(1),
    };
    let unknown = CreditEvidence {
        subject: wref(ev_alias("anilist", "anime", "424242", None)),
        ..credit(CreditRole::Director, "anilist:staff:1")
    };
    let mut vetoed = credit(CreditRole::Writer, "anilist:staff:9");
    vetoed.subject.corroborating = ids(|i| i.kitsu = Some(1)); // names "Other"
    let report = db
        .import_evidence(
            "anilist",
            &[],
            &[
                credit(CreditRole::Director, "anilist:staff:1"),
                credit(CreditRole::Cast, "anilist:staff:2"),
                credit(CreditRole::Studio, "anilist:studio:3"),
                unknown,
                vetoed,
            ],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            report.edges,
            report.skipped_unknown_subject,
            report.skipped_ambiguous
        ),
        (3, 1, 1)
    );
    let credits = db.work_credits(work).await.unwrap();
    let directed = credits
        .iter()
        .find(|e| e.edge_kind == EdgeKind::DirectedBy)
        .unwrap();
    assert_eq!(
        (
            directed.src_kind,
            directed.dst_kind,
            directed.dst_id.as_str()
        ),
        (EdgeNodeKind::Work, EdgeNodeKind::Person, "anilist:staff:1")
    );
    let acted = credits
        .iter()
        .find(|e| e.edge_kind == EdgeKind::ActedIn)
        .unwrap();
    assert_eq!(
        (acted.src_kind, acted.src_id.as_str(), acted.dst_id.clone()),
        (EdgeNodeKind::Person, "anilist:staff:2", work.to_string())
    );
    assert_eq!(acted.metadata["character"], "Frieren");
    let studio = credits
        .iter()
        .find(|e| e.edge_kind == EdgeKind::ProducedBy)
        .unwrap();
    assert_eq!(studio.dst_kind, EdgeNodeKind::Studio);

    // Relations: sequel reads "target sequel_to subject"; franchise reads
    // "subject part_of_franchise target". A relation never creates a work:
    // an unknown end is skipped, titled or not, until a work assertion
    // establishes it.
    let s2 = db
        .resolve_work_id("anilist", "anime", "182255", None)
        .await
        .unwrap()
        .unwrap();
    let sequel = RelationEvidence {
        subject: subject(),
        kind: RelationKind::Sequel,
        target: wref(ev_alias("anilist", "anime", "182255", None)),
        target_title: None,
    };
    let franchise = RelationEvidence {
        subject: subject(),
        kind: RelationKind::Franchise,
        target: WorkRef {
            primary: ev_alias("wikidata", "work", "Q110925", None),
            corroborating: EvidenceIds::default(),
            kind: Some(EntityKind::Franchise),
        },
        target_title: Some("Frieren (franchise)".into()),
    };
    // A franchise relation whose (unknown) target is a movie: the edge
    // would be rejected, and no movie may be committed on the way.
    let movie_target = RelationEvidence {
        target: WorkRef {
            primary: ev_alias("tmdb", "movie", "999001", None),
            corroborating: ids(|i| i.imdb = Some("tt0999001".into())),
            kind: Some(EntityKind::Movie),
        },
        target_title: Some("Not A Franchise".into()),
        ..franchise.clone()
    };
    let report = db
        .import_evidence(
            "anilist",
            &[],
            &[],
            &[sequel, franchise.clone(), movie_target],
        )
        .await
        .unwrap();
    assert_eq!(
        (report.edges, report.created, report.skipped_unknown_subject),
        (1, 0, 2)
    );
    assert!(
        db.resolve_work_id("wikidata", "work", "Q110925", None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.resolve_work_id("tmdb", "movie", "999001", None)
            .await
            .unwrap()
            .is_none(),
        "no half-asserted work"
    );
    assert!(
        db.resolve_work_id("imdb", "movie", "tt0999001", None)
            .await
            .unwrap()
            .is_none()
    );
    let rel = db.work_relations(work).await.unwrap();
    assert!(rel.iter().any(|e| e.edge_kind == EdgeKind::SequelTo
        && e.src_id == s2.to_string()
        && e.dst_id == work.to_string()));
    // The franchise's own work assertion establishes it.
    let parent = work_ev(
        EntityKind::Franchise,
        WorkDomain::Anime,
        "Frieren (franchise)",
        ids(|i| i.wikidata = Some("Q110925".into())),
    );
    assert_eq!(
        db.import_evidence("wikidata", &[parent], &[], &[])
            .await
            .unwrap()
            .created,
        1
    );
    let fid = db
        .resolve_work_id("wikidata", "work", "Q110925", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        db.get_work(fid).await.unwrap().unwrap().entity_kind,
        EntityKind::Franchise
    );
    // Replaying the relation page attaches to the now-known franchise.
    let report = db
        .import_evidence("anilist", &[], &[], &[franchise])
        .await
        .unwrap();
    assert_eq!((report.created, report.edges), (0, 1));
    let parts = db
        .edges_from(
            EdgeNodeKind::Work,
            &work.to_string(),
            &[EdgeKind::PartOfFranchise],
        )
        .await
        .unwrap();
    assert_eq!(parts[0].dst_id, fid.to_string());

    // TMDb kinds collide: a movie id and a tv id with the same number are
    // different works.
    let m = work_ev(
        EntityKind::Movie,
        WorkDomain::Movie,
        "M",
        ids(|i| i.tmdb = Some(77)),
    );
    let t = work_ev(
        EntityKind::Series,
        WorkDomain::Tv,
        "T",
        ids(|i| i.tmdb = Some(77)),
    );
    let report = db.import_evidence("tmdb", &[m, t], &[], &[]).await.unwrap();
    assert_eq!(report.created, 2);

    // The imported graph is lens-visible.
    let page = first_page(&db, "preset=currently_airing").await;
    assert!(
        page.items
            .iter()
            .any(|i| i.work_id == work && i.next_episode == Some(6))
    );
    let page = first_page(&db, "tags_all=elf&domain=anime").await;
    assert_eq!(
        page.items.iter().map(|i| i.work_id).collect::<Vec<_>>(),
        vec![work]
    );
    let page = first_page(&db, "person_id=anilist:staff:2").await;
    assert_eq!(page.items.len(), 1);
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn identity_fan_out_over_32_raw_rows_is_ambiguous() {
    let (db, path) = open("fanout").await;
    // 33 cours each hold a confirmed spanned alias of TMDb tv 1429.
    for i in 0..33u32 {
        let w = db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                format!("Cour {i}"),
            ))
            .await
            .unwrap();
        let mut a = EntityAlias::new("tmdb", "tv", "1429", w);
        a.span = span(1, i * 10 + 1, i * 10 + 10);
        db.upsert_alias(&a).await.unwrap();
    }
    // The 34th cour's exact span matches nothing, yet the external id's
    // fan-out exceeds 32 raw rows: ambiguous, never a create.
    let mut w = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Cour 33",
        EvidenceIds::default(),
    );
    w.aliases = vec![ev_alias("tmdb", "tv", "1429", span(1, 331, 340))];
    let report = db.import_evidence("tmdb", &[w], &[], &[]).await.unwrap();
    assert_eq!((report.created, report.skipped_ambiguous), (0, 1));
    // With exactly 32 rows it is decided normally (an exact span matches).
    {
        let conn = db.lock_conn().await.unwrap();
        conn.execute("DELETE FROM entity_aliases WHERE alias_id = (SELECT alias_id FROM entity_aliases WHERE namespace = 'tmdb' ORDER BY alias_id DESC LIMIT 1)", ()).await.unwrap();
        let found = VelvetDb::tx_confirmed_alias_works(
            &conn,
            "tmdb",
            "tv",
            "1429",
            span(1, 1, 10).as_ref(),
            32,
        )
        .await
        .unwrap();
        assert_eq!(found.map(|v| v.len()), Some(1));
        let unspanned = VelvetDb::tx_confirmed_alias_works(&conn, "tmdb", "tv", "1429", None, 32)
            .await
            .unwrap();
        assert_eq!(
            unspanned,
            Some(vec![]),
            "un-spanned matches only span IS NULL"
        );
    }
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn legacy_owned_works_keep_identity_and_only_gain_empty_metadata() {
    let (db, path) = open("legacy").await;
    db.upsert_watch_progress(&WatchProgress {
        media_id: "movie:27205".into(),
        kind: MediaKind::Movie,
        title: "Inception".into(),
        season: None,
        episode: None,
        position_secs: 10.0,
        duration_secs: Some(8880.0),
        percent: 1.0,
        watched: false,
        last_played: now(),
    })
    .await
    .unwrap();
    let work = db
        .resolve_legacy_media_id("movie:27205")
        .await
        .unwrap()
        .unwrap();
    let before = db.get_work(work).await.unwrap().unwrap();
    let mut ev = work_ev(
        EntityKind::Series,
        WorkDomain::Anime,
        "Renamed",
        ids(|i| {
            i.tmdb = Some(27205);
            i.imdb = Some("tt1375666".into());
        }),
    );
    ev.kind = EntityKind::Movie; // movie kind so the tmdb alias is `movie`
    ev.year = Some(2010);
    ev.runtime_mins = Some(148);
    ev.tags = vec![tag("heist", 90, false)];
    let report = db
        .import_evidence("tmdb", &[ev.clone()], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        (report.created, report.updated, report.aliases, report.tags),
        (0, 1, 1, 1)
    );
    let after = db.get_work(work).await.unwrap().unwrap();
    assert_eq!(
        (
            after.entity_kind,
            after.domain,
            &after.canonical_title,
            &after.sort_title
        ),
        (
            before.entity_kind,
            before.domain,
            &before.canonical_title,
            &before.sort_title
        )
    );
    assert_eq!((after.year, after.runtime_mins), (Some(2010), Some(148)));
    // A second import only fills what is still empty.
    ev.year = Some(1999);
    ev.overview = Some("A thief.".into());
    ev.tags = vec![tag("dreams", 80, false)];
    db.import_evidence("tmdb", &[ev], &[], &[]).await.unwrap();
    let again = db.get_work(work).await.unwrap().unwrap();
    assert_eq!(
        (again.year, again.overview.as_deref()),
        (Some(2010), Some("A thief."))
    );
    let tags: Vec<String> = db
        .work_tags(work, true)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.tag_slug)
        .collect();
    assert_eq!(
        tags,
        vec!["heist"],
        "legacy works gain tags only when they have none"
    );
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn an_assertion_is_one_transaction_rolled_back_on_error_or_cancellation() {
    let (db, path) = open("atomic").await;
    let count = |db: &VelvetDb| {
        let db = db.clone();
        async move {
            let conn = db.lock_conn().await.unwrap();
            let mut rows = conn
                .query(
                    "SELECT (SELECT COUNT(*) FROM works) + (SELECT COUNT(*) FROM entity_aliases)",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        }
    };
    let alias_for = |w| {
        let mut a = EntityAlias::new("anilist", "anime", "1", w);
        a.provenance = "anilist".into();
        a
    };
    // An error after the work and alias were written rolls both back.
    let err: anyhow::Result<()> = db
        .lens_write_tx("atomic test", async |conn: &Connection| {
            let w = VelvetDb::tx_create_work(
                conn,
                &WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "X"),
            )
            .await?;
            VelvetDb::tx_insert_alias(conn, &alias_for(w)).await?;
            anyhow::bail!("boom")
        })
        .await;
    assert!(err.is_err());
    assert_eq!(count(&db).await, 0);
    // A future dropped mid-transaction leaves nothing behind either: the
    // next connection user rolls the abandoned transaction back.
    let db2 = db.clone();
    let slow = db2.lens_write_tx("cancelled", async |conn: &Connection| {
        let w = VelvetDb::tx_create_work(
            conn,
            &WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Y"),
        )
        .await?;
        VelvetDb::tx_insert_alias(conn, &alias_for(w)).await?;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        Ok(())
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(200), slow)
            .await
            .is_err()
    );
    assert_eq!(count(&db).await, 0, "no orphan work or alias");
    // And a real import still works afterwards.
    let report = db
        .import_evidence(
            "anilist",
            &[work_ev(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Z",
                ids(|i| i.anilist = Some(1)),
            )],
            &[],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(report.created, 1);
    assert_eq!(count(&db).await, 2);
    drop(db);
    cleanup(&path);
}

#[test]
fn cursor_payload_positions_follow_the_last_visited_row() {
    let at = Position {
        key: Key::Text("abc".into()),
        id: 9,
    };
    let p = CursorPayload::new("f".into(), LensSort::TitleAsc, &at, None);
    assert_eq!(p.position().unwrap(), at);
}

/// The play path's bounded resolution: an external id carried by more than
/// `MAX_WORK_ALIASES` aliases is not resolved, however the id is spelled.
#[tokio::test]
async fn scrape_resolution_is_bounded_for_any_spelling_of_the_id() {
    let (db, path) = open("scrape-resolve").await;
    let one = db
        .create_work(&WorkRecord::new(EntityKind::Series, WorkDomain::Tv, "One"))
        .await
        .unwrap();
    db.upsert_alias(&EntityAlias::new("imdb", "tv", "tt0000001", one))
        .await
        .unwrap();
    let found = db
        .scrape_resolve_work("imdb", "tv", " TT0000001 ", None)
        .await
        .unwrap();
    assert_eq!(found.and_then(|r| r.work_id()), Some(one));
    for i in 0..VelvetDb::MAX_WORK_ALIASES {
        let w = db
            .create_work(&WorkRecord::new(
                EntityKind::Series,
                WorkDomain::Tv,
                format!("W{i}"),
            ))
            .await
            .unwrap();
        let mut alias = EntityAlias::new("imdb", "tv", "tt0000001", w);
        alias.span = Some(AliasSpan {
            season: Some(i as u16 + 1),
            ep_start: None,
            ep_end: None,
            work_ep_start: None,
        });
        db.upsert_alias(&alias).await.unwrap();
    }
    for spelling in ["tt0000001", " TT0000001 "] {
        assert!(
            db.scrape_resolve_work("imdb", "tv", spelling, None)
                .await
                .unwrap()
                .is_none(),
            "{spelling:?}"
        );
    }
    drop(db);
    cleanup(&path);
}

/// An omitted `work_ep_start` and an explicit `1` are one span: either
/// spelling finds the work stored under the other, and the equivalent alias
/// is never written a second time.
#[tokio::test]
async fn equivalent_span_spellings_share_one_work_identity() {
    let (db, path) = open("span-canon").await;
    let explicit = |season: u16, a: u32, b: u32| {
        Some(AliasSpan {
            season: Some(season),
            ep_start: Some(a),
            ep_end: Some(b),
            work_ep_start: Some(1),
        })
    };
    // Another writer stored the explicit default.
    let cour = db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Cour 2",
        ))
        .await
        .unwrap();
    let mut alias = EntityAlias::new("tmdb", "tv", "1429", cour);
    alias.span = explicit(1, 25, 47);
    alias.state = AliasState::Confirmed;
    db.upsert_alias(&alias).await.unwrap();
    // The importer asserts the omitted spelling: same work, no new alias.
    let mut ev = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Cour 2",
        ids(|i| i.kitsu = Some(8671)),
    );
    ev.aliases = vec![ev_alias("tmdb", "tv", "1429", span(1, 25, 47))];
    let report = db.import_evidence("kitsu", &[ev], &[], &[]).await.unwrap();
    assert_eq!(
        (report.created, report.updated, report.skipped_ambiguous),
        (0, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        db.resolve_work_id("kitsu", "anime", "8671", None)
            .await
            .unwrap(),
        Some(cour)
    );
    let tmdb = |aliases: Vec<EntityAlias>| {
        aliases
            .into_iter()
            .filter(|a| a.namespace == "tmdb")
            .count()
    };
    assert_eq!(
        tmdb(db.get_aliases_for_work(cour).await.unwrap()),
        1,
        "the equivalent alias is not duplicated"
    );

    // The other direction: imported omitted, asserted explicit.
    let mut first = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Cour 3",
        ids(|i| i.kitsu = Some(9000)),
    );
    first.aliases = vec![ev_alias("tmdb", "tv", "1429", span(2, 1, 12))];
    assert_eq!(
        db.import_evidence("kitsu", &[first.clone()], &[], &[])
            .await
            .unwrap()
            .created,
        1
    );
    let mut again = first.clone();
    again.aliases = vec![ev_alias("tmdb", "tv", "1429", explicit(2, 1, 12))];
    let report = db
        .import_evidence("kitsu", &[again], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        (report.created, report.updated, report.aliases),
        (0, 1, 0),
        "{report:?}"
    );
    let cour3 = db
        .resolve_work_id("kitsu", "anime", "9000", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tmdb(db.get_aliases_for_work(cour3).await.unwrap()), 1);

    // A user's decision on an alias holds whatever the spelling: a contested
    // row stored with the explicit default is not re-added as confirmed.
    let mut contested = EntityAlias::new("tmdb", "tv", "777", cour);
    contested.span = explicit(1, 1, 12);
    contested.state = AliasState::Contested;
    contested.provenance = "user".into();
    db.upsert_alias(&contested).await.unwrap();
    let mut again = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Cour 2",
        ids(|i| i.kitsu = Some(8671)),
    );
    again.aliases = vec![ev_alias("tmdb", "tv", "777", span(1, 1, 12))];
    let report = db
        .import_evidence("kitsu", &[again], &[], &[])
        .await
        .unwrap();
    assert_eq!((report.updated, report.aliases), (1, 0), "{report:?}");
    let rows: Vec<EntityAlias> = db
        .get_aliases_for_work(cour)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.external_id == "777")
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, AliasState::Contested);
    drop(db);
    cleanup(&path);
}

async fn rows_for(db: &VelvetDb, table: &str, work: i64) -> i64 {
    let conn = db.lock_conn().await.unwrap();
    let mut rows = conn
        .query(
            format!("SELECT COUNT(*) FROM {table} WHERE work_id = ?1"),
            (work,),
        )
        .await
        .unwrap();
    rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
}

/// A small import against a heavily populated work does bounded work: no
/// whole-work title reindex for a new title (a token no title produces
/// survives), a re-normalized title rebuilds the (capped) token index, new
/// titles and aliases stop at their per-work caps, and a tag replacement is
/// all-or-nothing within `MAX_WORK_TAG_ROWS`.
#[tokio::test]
async fn small_imports_do_bounded_work_on_heavily_populated_works() {
    let (db, path) = open("import-bounds").await;
    let mut ev = work_ev(
        EntityKind::Series,
        WorkDomain::Tv,
        "Heavy",
        ids(|i| i.tmdb = Some(4242)),
    );
    ev.tags = vec![tag("drama", 90, false)];
    db.import_evidence("tmdb", &[ev.clone()], &[], &[])
        .await
        .unwrap();
    let work = db
        .resolve_work_id("tmdb", "tv", "4242", None)
        .await
        .unwrap()
        .unwrap();
    // Other writers: 200 tags, 10 titles, and a token no title produces.
    {
        let conn = db.lock_conn().await.unwrap();
        for i in 0..200 {
            conn.execute(
                "INSERT INTO work_tags (work_id, tag_slug, tag_name) VALUES (?1, ?2, 'Legacy')",
                (work, format!("legacy-{i:03}")),
            )
            .await
            .unwrap();
        }
        for i in 0..10 {
            conn.execute(
                "INSERT INTO work_titles (work_id, title_kind, title, norm_title) VALUES (?1, 'synonym', ?2, ?3)",
                (work, format!("Legacy Title {i}"), format!("legacy title {i}")),
            )
            .await
            .unwrap();
        }
        conn.execute(
            "INSERT INTO work_title_tokens (token, work_id) VALUES ('zzsentinel', ?1)",
            (work,),
        )
        .await
        .unwrap();
    }
    let token = |t: &'static str| {
        let db = &db;
        async move {
            let conn = db.lock_conn().await.unwrap();
            let mut rows = conn
                .query(
                    "SELECT 1 FROM work_title_tokens WHERE token = ?1 AND work_id = ?2",
                    (t, work),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().is_some()
        }
    };

    // One new title: its own tokens are added, nothing is rebuilt.
    let tokens_before = rows_for(&db, "work_title_tokens", work).await;
    let mut small = ev.clone();
    small.titles = vec![EvidenceTitle {
        kind: TitleKind::En,
        lang: None,
        title: "Quixotic Heavy".into(),
    }];
    db.import_evidence("tmdb", &[small.clone()], &[], &[])
        .await
        .unwrap();
    assert!(token("zzsentinel").await, "no whole-work token rebuild");
    assert!(token("quixotic").await, "the new title is searchable");
    assert!(rows_for(&db, "work_title_tokens", work).await > tokens_before);
    assert_eq!(rows_for(&db, "work_titles", work).await, 11);

    // Tags: the import above replaced all 201 rows at once.
    assert_eq!(rows_for(&db, "work_tags", work).await, 1);
    // Past MAX_WORK_TAG_ROWS a replacement changes nothing (never half done).
    {
        let conn = db.lock_conn().await.unwrap();
        for i in 0..VelvetDb::MAX_WORK_TAG_ROWS {
            conn.execute(
                "INSERT INTO work_tags (work_id, tag_slug, tag_name) VALUES (?1, ?2, 'Legacy')",
                (work, format!("legacy-{i:04}")),
            )
            .await
            .unwrap();
        }
    }
    let crowded = rows_for(&db, "work_tags", work).await;
    let report = db
        .import_evidence("tmdb", &[ev.clone()], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        (report.tags, rows_for(&db, "work_tags", work).await),
        (0, crowded)
    );

    // A title stored under an older normal form is re-normalized, and the
    // work's tokens are rebuilt from its titles: the old form's tokens go.
    {
        let conn = db.lock_conn().await.unwrap();
        conn.execute(
            "UPDATE work_titles SET norm_title = 'zzold quixotic heavy' WHERE work_id = ?1 AND title = 'Quixotic Heavy'",
            (work,),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO work_title_tokens (token, work_id) VALUES ('zzold', ?1)",
            (work,),
        )
        .await
        .unwrap();
    }
    db.import_evidence("tmdb", &[small.clone()], &[], &[])
        .await
        .unwrap();
    assert!(!token("zzold").await, "the old form's tokens are dropped");
    assert!(
        token("quixotic").await && token("legacy").await,
        "every title is indexed again"
    );
    // A language change alongside a stale normal form updates both.
    {
        let conn = db.lock_conn().await.unwrap();
        conn.execute(
            "UPDATE work_titles SET norm_title = 'zzolder quixotic heavy' WHERE work_id = ?1 AND title = 'Quixotic Heavy'",
            (work,),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO work_title_tokens (token, work_id) VALUES ('zzolder', ?1)",
            (work,),
        )
        .await
        .unwrap();
    }
    let mut both = small.clone();
    both.titles[0].lang = Some("en".into());
    db.import_evidence("tmdb", &[both], &[], &[]).await.unwrap();
    assert!(
        !token("zzolder").await,
        "re-normalized despite the language change"
    );
    let retitled = db
        .work_titles(work)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.title == "Quixotic Heavy")
        .unwrap();
    assert_eq!(retitled.lang.as_deref(), Some("en"));
    assert_ne!(retitled.norm_title, "zzolder quixotic heavy");
    // A rebuild deletes the work's whole token range, so it only happens
    // while that range is bounded: past MAX_WORK_TOKENS rows (left by other
    // writers) the stored form is kept and nothing is deleted.
    {
        let conn = db.lock_conn().await.unwrap();
        for i in 0..=VelvetDb::MAX_WORK_TOKENS {
            conn.execute(
                "INSERT INTO work_title_tokens (token, work_id) VALUES (?1, ?2)",
                (format!("zjunk{i:05}"), work),
            )
            .await
            .unwrap();
        }
        conn.execute(
            "UPDATE work_titles SET norm_title = 'zzold2 quixotic heavy' WHERE work_id = ?1 AND title = 'Quixotic Heavy'",
            (work,),
        )
        .await
        .unwrap();
    }
    let crowded = rows_for(&db, "work_title_tokens", work).await;
    db.import_evidence("tmdb", &[small.clone()], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        rows_for(&db, "work_title_tokens", work).await,
        crowded,
        "no unbounded delete"
    );
    let titles = db.work_titles(work).await.unwrap();
    let kept = titles.iter().find(|t| t.title == "Quixotic Heavy").unwrap();
    assert_eq!(
        kept.norm_title, "zzold2 quixotic heavy",
        "the stored form is kept"
    );

    // Aliases: every asserted identity is kept (dropping one could split
    // the work later), and a scrape reads at most MAX_WORK_ALIASES of them
    // (more is withheld as ambiguous).
    let held = rows_for(&db, "entity_aliases", work).await as usize;
    {
        let conn = db.lock_conn().await.unwrap();
        for i in held..VelvetDb::MAX_WORK_ALIASES {
            conn.execute(
                "INSERT INTO entity_aliases (namespace, entity_kind, external_id, work_id, confidence, provenance, state, updated_at) \
                 VALUES ('extra', 'tv', ?1, ?2, 1.0, 'seed', 'confirmed', '2026-01-01T00:00:00Z')",
                (format!("x{i}"), work),
            )
            .await
            .unwrap();
        }
    }
    assert_eq!(
        db.scrape_aliases_for_work(work)
            .await
            .unwrap()
            .map(|a| a.len()),
        Some(VelvetDb::MAX_WORK_ALIASES)
    );
    let mut more = ev.clone();
    more.ids.anilist = Some(31337);
    let report = db.import_evidence("tmdb", &[more], &[], &[]).await.unwrap();
    assert_eq!(
        (report.updated, report.aliases),
        (1, 1),
        "a new identity is kept past the scrape cap"
    );
    assert_eq!(
        db.resolve_work_id("anilist", "anime", "31337", None)
            .await
            .unwrap(),
        Some(work)
    );
    assert_eq!(
        db.scrape_aliases_for_work(work).await.unwrap(),
        None,
        "over the cap: withheld at scrape time"
    );

    // The title cap: past MAX_WORK_TITLES a new title is not added (an
    // existing one still updates).
    {
        let conn = db.lock_conn().await.unwrap();
        for i in 10..VelvetDb::MAX_WORK_TITLES {
            conn.execute(
                "INSERT INTO work_titles (work_id, title_kind, title, norm_title) VALUES (?1, 'synonym', ?2, ?3)",
                (work, format!("Legacy Title {i}"), format!("legacy title {i}")),
            )
            .await
            .unwrap();
        }
    }
    let held = rows_for(&db, "work_titles", work).await;
    let mut capped = ev.clone();
    capped.titles = vec![
        EvidenceTitle {
            kind: TitleKind::En,
            lang: None,
            title: "Zephyr Overflow".into(),
        },
        EvidenceTitle {
            kind: TitleKind::En,
            lang: Some("en".into()),
            title: "Quixotic Heavy".into(),
        },
    ];
    db.import_evidence("tmdb", &[capped], &[], &[])
        .await
        .unwrap();
    assert_eq!(
        rows_for(&db, "work_titles", work).await,
        held,
        "no new title past the cap"
    );
    assert!(!token("zephyr").await);
    let titles = db.work_titles(work).await.unwrap();
    assert_eq!(
        titles
            .iter()
            .find(|t| t.title == "Quixotic Heavy")
            .unwrap()
            .lang
            .as_deref(),
        Some("en")
    );
    drop(db);
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Release performance
// ---------------------------------------------------------------------------

/// p95 budget of every representative lens page (the Part C page target).
const REPRESENTATIVE_P95: Duration = Duration::from_millis(5);
/// p95 regression ceiling of the budget-bound worst case (a walk that
/// spends its whole 4,096-row visit budget and returns `partial`): a bound,
/// not the page target.
const BUDGET_BOUND_P95: Duration = Duration::from_millis(15);
/// p95 regression ceiling of an exhaustive walk (a ~1%-selective lens whose
/// walk finishes inside the visit budget, `partial = false`).
const EXHAUSTIVE_WALK_P95: Duration = Duration::from_millis(15);

/// Release lens latency, gated (and reported) only under
/// `VELVET_PERF_GATES` (`./scripts/verify.sh --perf`): representative pages
/// against [`REPRESENTATIVE_P95`], budget-bound worst cases against
/// [`BUDGET_BOUND_P95`]. Ungated runs check every page once, not 40 times.
#[tokio::test]
async fn release_perf_pages_meet_their_named_p95_budgets() {
    let gates = std::env::var_os("VELVET_PERF_GATES").is_some();
    let (db, path) = open("perf").await;
    let f = fixture(42, 5_000);
    seed(&db, &f).await;
    // A deep cursor for the unfiltered walk (page 6).
    let mut deep = params("limit=24");
    for _ in 0..5 {
        let page = db.discover_params(&deep, now()).await.unwrap();
        deep.cursor = page.next_cursor;
    }
    // Representative lenses: every preset, each driver, walk residuals,
    // spoiler opt-in hydration, and a deep page. Gated at REPRESENTATIVE_P95.
    let representative: Vec<(&str, LensParams)> = vec![
        ("unfiltered year_desc (27 partitions)", params("limit=24")),
        ("under_95_min", params("preset=under_95_min")),
        ("miniseries", params("preset=miniseries")),
        ("seasonal_anime", params("preset=seasonal_anime")),
        ("currently_airing", params("preset=currently_airing")),
        ("anime_films", params("preset=anime_films")),
        ("anime_ova_ona", params("preset=anime_ova_ona")),
        (
            "anime_films spoilers shown",
            params("preset=anime_films&exclude_spoilers=false"),
        ),
        (
            "tags_any relevance (overflow → walk)",
            params("tags_any=mecha,space&sort=relevance"),
        ),
        (
            "tags_any relevance (driver)",
            params("tags_any=cyberpunk&domain=anime&sort=relevance"),
        ),
        ("person driver", params("person_id=p3")),
        (
            "studio driver title_asc",
            params("studio_id=s2&sort=title_asc"),
        ),
        (
            "anime tags_none updated (walk residual)",
            params("domain=anime&tags_none=gore&sort=updated"),
        ),
        ("deep page 6 unfiltered", deep),
    ];
    // Worst cases: ~1% selectivity with an overflowing driver. Across 27
    // partitions the walk spends its whole 4,096-row visit budget (asserted,
    // gated at BUDGET_BOUND_P95); anime only, it finishes the walk inside
    // the budget (asserted, gated at EXHAUSTIVE_WALK_P95).
    let worst_case: Vec<(&str, LensParams)> = vec![
        (
            "tags_all+finished, 27 partitions (budget-bound)",
            params("tags_all=magic,school&airing_status=finished"),
        ),
        (
            "tags_all+finished, anime only (exhaustive walk)",
            params("domain=anime&tags_all=magic,school&airing_status=finished"),
        ),
    ];
    let iterations = if gates { 40 } else { 1 };
    let mut all = Vec::new();
    let mut gated: Vec<(String, Duration, Duration, bool)> = Vec::new();
    for (group, lenses) in [(true, &representative), (false, &worst_case)] {
        for (name, p) in lenses.iter() {
            // Warm the statement cache once.
            let (page, stats) = db
                .discover_with_stats(p, now(), Limits::default())
                .await
                .unwrap();
            if name.ends_with("(budget-bound)") {
                assert!(
                    page.partial && stats.walk_debited >= super::VISIT_BUDGET as u64,
                    "{name}: {stats:?}"
                );
            }
            if name.ends_with("(exhaustive walk)") {
                assert!(
                    !page.partial && stats.walk_debited < super::VISIT_BUDGET as u64,
                    "{name}: {stats:?}"
                );
            }
            let mut samples = Vec::with_capacity(iterations);
            for _ in 0..iterations {
                let start = Instant::now();
                let page = db.discover_params(p, now()).await.unwrap();
                samples.push(start.elapsed());
                assert!(!page.items.is_empty() || !page.has_more || page.partial);
            }
            samples.sort();
            let p50 = samples[samples.len() / 2];
            let p95 = samples[samples.len() * 95 / 100];
            if gates {
                println!(
                    "lens perf {name:<48} p50={p50:>9.2?} p95={p95:>9.2?} plan={:<14} items={:<3} total={:?} partial={} fetched={} debited={} stmts={} drivers={}",
                    stats.plan,
                    page.items.len(),
                    page.total_estimate,
                    page.partial,
                    stats.walk_fetched,
                    stats.walk_debited,
                    stats.statements,
                    stats.driver_rows
                );
            }
            if group {
                all.extend(samples.iter().copied());
            }
            gated.push((name.to_string(), p50, p95, group));
        }
    }
    all.sort();
    let p50 = all[all.len() / 2];
    let p95 = all[all.len() * 95 / 100];
    if gates {
        println!(
            "lens perf representative overall over {} works: p50={p50:?} p95={p95:?} max={:?}",
            f.works.len(),
            all.last().unwrap()
        );
        for (name, p50, p95, representative) in &gated {
            let budget = if *representative {
                REPRESENTATIVE_P95
            } else if name.ends_with("(budget-bound)") {
                BUDGET_BOUND_P95
            } else {
                EXHAUSTIVE_WALK_P95
            };
            assert!(
                *p95 < budget,
                "{name}: p95 {p95:?} (p50 {p50:?}) over its {budget:?} budget"
            );
        }
    }
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn top_anime_studios_filters_aggregates_in_sql_and_pins_index() {
    let (db, path) = open("top_anime_studios").await;
    let w_a1 = db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Anime 1",
        ))
        .await
        .unwrap();
    let w_a2 = db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Anime 2",
        ))
        .await
        .unwrap();
    let w_a3 = db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Anime 3",
        ))
        .await
        .unwrap();
    let w_tv = db
        .create_work(&WorkRecord::new(
            EntityKind::Series,
            WorkDomain::Tv,
            "Live Action",
        ))
        .await
        .unwrap();

    for (wid, studio_id, name) in [
        (w_a1, "anilist:11", "Madhouse"),
        (w_a2, "anilist:11", "Madhouse"),
        (w_a3, "anilist:858", "Wit Studio"),
        (w_tv, "tmdb:999", "HBO"),
    ] {
        db.upsert_edge(&velvet_proto::EntityEdge {
            src_kind: EdgeNodeKind::Work,
            src_id: wid.to_string(),
            edge_kind: EdgeKind::ProducedBy,
            dst_kind: EdgeNodeKind::Studio,
            dst_id: studio_id.to_string(),
            weight: 1.0,
            ordinal: None,
            metadata: serde_json::json!({ "name": name }),
        })
        .await
        .unwrap();
    }

    let top = db.top_anime_studios(12).await.unwrap();
    assert_eq!(
        top,
        vec![
            ("anilist:11".to_string(), "Madhouse".to_string(), 2),
            ("anilist:858".to_string(), "Wit Studio".to_string(), 1),
        ],
        "non-anime studios must be excluded and anime studios ranked by count"
    );

    let conn = db.lock_conn().await.unwrap();
    let mut rows = conn
        .query(
            "EXPLAIN QUERY PLAN \
             SELECT e.dst_id, MAX(e.metadata_json), COUNT(*) AS cnt \
             FROM entity_edges AS e INDEXED BY idx_entity_edges_dst \
             JOIN works AS w ON w.work_id = CAST(e.src_id AS INTEGER) \
             WHERE e.dst_kind = 'studio' AND e.edge_kind = 'produced_by' \
               AND e.src_kind = 'work' AND w.domain = 'anime' \
             GROUP BY e.dst_id \
             ORDER BY cnt DESC, e.dst_id ASC \
             LIMIT 12",
            (),
        )
        .await
        .unwrap();
    let mut plan = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        if let Ok(detail) = row.get::<String>(3) {
            plan.push(detail);
        }
    }
    drop(rows);
    drop(conn);
    let joined = plan.join(" | ");
    assert!(
        joined.contains("idx_entity_edges_dst"),
        "expected idx_entity_edges_dst in EXPLAIN QUERY PLAN, got: {joined}"
    );
    assert!(
        !joined.contains("SCAN e") && !joined.contains("SCAN entity_edges"),
        "unexpected full table scan on entity_edges: {joined}"
    );

    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn work_ratings_are_independent_by_source_and_cascade() {
    let (db, _path) = open("ratings").await;
    let mut cour = work_ev(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Cour",
        ids(|i| i.anilist = Some(86)),
    );
    cour.rating = Some(8.6);
    db.import_evidence("anilist", &[cour.clone()], &[], &[])
        .await
        .unwrap();
    let work = db
        .resolve_work_id("anilist", "anime", "86", None)
        .await
        .unwrap()
        .unwrap();
    cour.rating = Some(7.29);
    db.import_evidence("tmdb", &[cour.clone()], &[], &[])
        .await
        .unwrap();
    assert_eq!(db.work_rating(work, "anilist").await.unwrap(), Some(86));
    assert_eq!(db.work_rating(work, "tmdb").await.unwrap(), Some(73));
    cour.rating = None;
    db.import_evidence("anilist", &[cour], &[], &[])
        .await
        .unwrap();
    assert_eq!(db.work_rating(work, "anilist").await.unwrap(), None);
    assert_eq!(db.work_rating(work, "tmdb").await.unwrap(), Some(73));
    assert!(db.delete_work(work).await.unwrap());
    assert_eq!(db.work_rating(work, "tmdb").await.unwrap(), None);
}
