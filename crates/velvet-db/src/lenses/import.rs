//! Evidence import: provider assertions into the Foundation 1 works graph.
//!
//! * **Exact identity.** Every asserted id (`ids`, `aliases`, a work-ref's
//!   primary alias) is looked up on *confirmed* aliases by `(namespace,
//!   entity_kind, external_id, span)`: a spanned id matches only the same
//!   span, an un-spanned id only an un-spanned alias. One external id's
//!   confirmed fan-out is read raw and capped at 32 rows; more is
//!   ambiguous. The resolved set decides: 0 → create (a work) or skip (a
//!   credit or relation), 1 → update or attach, 2+ → skip as ambiguous.
//!   `resolve_work` (a playback resolver that folds cours into whole
//!   series) is never used here.
//! * **Atomic per assertion.** Each work assertion (work, aliases, titles,
//!   tags, schedule) and each credit or relation is one cancellation-safe
//!   transaction through Foundation 1's `lens_write_tx` seam.
//! * **Ownership.** A matched work's identity (kind, domain, canonical and
//!   sort title) is never changed. Provider metadata overwrites with
//!   present values and keeps stored ones for absent values; on a
//!   legacy-bridge-owned work it only fills what is empty (scalar fields,
//!   and tags or schedule only when the work has none). Tags are replaced
//!   only when the evidence carries tags; the schedule only when it carries
//!   schedule fields. Aliases are inserted when new and never rewritten,
//!   and nothing is ever deleted except a replaced tag.
//! * **Edges** attach only when the work-ref's primary alias resolves to
//!   exactly one work; corroborating ids can only veto. Credits and
//!   relations never create works: an unresolved end skips the assertion.
//! * **Bounded writes.** Spans are canonical (an omitted `work_ep_start` is
//!   1); aliases already held (in any state or spelling) are not rewritten
//!   (an overflowing identity probe fails closed); titles index their own
//!   tokens incrementally (at most `MAX_WORK_TITLES` per work); a tag
//!   replacement is all-or-nothing over at most `MAX_WORK_TAG_ROWS` rows.

use std::collections::BTreeSet;

use crate::sqlite::Connection;
use anyhow::{Result, ensure};
use velvet_proto::lenses::{
    CreditEvidence, CreditRole, EvidenceAlias, EvidenceIds, ImportReport, RelationEvidence,
    RelationKind, WorkEvidence, WorkRef, WorkSchedule, is_tag_slug,
};
use velvet_proto::{
    AliasSpan, AliasState, EdgeKind, EdgeNodeKind, EntityAlias, EntityEdge, EntityKind, WorkRecord,
    WorkTag, WorkTitle,
};

use super::write_schedule;
use crate::VelvetDb;

/// Raw confirmed alias rows read per external id before it is ambiguous.
pub(crate) const IDENTITY_FAN_OUT: usize = 32;
const MAX_TITLES: usize = 32;
const MAX_TAGS: usize = 64;
const MAX_GENRES: usize = 32;
const MAX_ALIASES: usize = 16;
const MAX_TITLE_BYTES: usize = 1024;
const MAX_TEXT_BYTES: usize = 32 * 1024;
const MAX_URL_BYTES: usize = 2048;
const MAX_LABEL_BYTES: usize = 1024;
const RESERVED_PROVENANCE: [&str; 3] = ["user", "seed", "legacy"];

/// One asserted alias, validated to Foundation 1's alias rules.
#[derive(Debug, Clone, PartialEq)]
struct Asserted {
    namespace: String,
    kind: String,
    id: String,
    span: Option<AliasSpan>,
    confidence: f64,
}

fn is_vocab(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn confidence(c: f64) -> f64 {
    if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].trim_end().to_string()
}

fn clean_text(s: Option<&str>, max: usize) -> Option<String> {
    s.map(|s| truncate(s, max)).filter(|s| !s.is_empty())
}

fn clean_url(s: Option<&str>) -> Option<String> {
    let s = s?.trim();
    (s.len() <= MAX_URL_BYTES && (s.starts_with("https://") || s.starts_with("http://")))
        .then(|| s.to_string())
}

fn clean_lang(s: Option<&str>) -> Option<String> {
    let s = s?.trim();
    (!s.is_empty() && s.len() <= 35 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| s.to_string())
}

fn clean_span(span: Option<AliasSpan>) -> Result<Option<AliasSpan>, ()> {
    let Some(span) = span.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if let (Some(a), Some(b)) = (span.ep_start, span.ep_end)
        && a > b
    {
        return Err(());
    }
    if span.work_ep_start.is_some() && span.ep_start.is_none() {
        return Err(());
    }
    // One spelling per meaning: an explicit `work_ep_start = 1` is the
    // documented default and is the same span as an omitted one.
    Ok(VelvetDb::canonical_alias_span(Some(span)))
}

fn asserted(
    namespace: &str,
    kind: &str,
    id: &str,
    span: Option<AliasSpan>,
    conf: f64,
) -> Option<Asserted> {
    let namespace = namespace.trim();
    let kind = kind.trim();
    if !is_vocab(namespace) || namespace == crate::LEGACY_NAMESPACE || !is_vocab(kind) {
        return None;
    }
    let id = if namespace == "imdb" {
        id.trim().to_ascii_lowercase()
    } else {
        id.trim().to_string()
    };
    if id.is_empty() || id.len() > 256 {
        return None;
    }
    Some(Asserted {
        namespace: namespace.to_string(),
        kind: kind.to_string(),
        id,
        span: clean_span(span).ok()?,
        confidence: confidence(conf),
    })
}

fn from_alias(a: &EvidenceAlias) -> Option<Asserted> {
    asserted(&a.namespace, &a.kind, &a.id, a.span, a.confidence)
}

/// How a namespace spells its alias entity kind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    /// `movie` / `tv`, and ids collide across the two (TMDb, Trakt, TVDB,
    /// provider extras): the kind must be known.
    Colliding,
    /// `movie` / `tv`, but ids are globally unique (IMDb `tt…`).
    Imdb,
    /// `anime` (AniList, MAL, AniDB, Kitsu).
    Anime,
    /// `work` (Wikidata QIDs).
    Work,
}

fn id_entries(ids: &EvidenceIds) -> Vec<(String, Family, String)> {
    let mut out = Vec::new();
    let mut num = |ns: &str, fam: Family, v: Option<u64>| {
        if let Some(v) = v {
            out.push((ns.to_string(), fam, v.to_string()));
        }
    };
    num("tmdb", Family::Colliding, ids.tmdb);
    num("trakt", Family::Colliding, ids.trakt);
    num("tvdb", Family::Colliding, ids.tvdb);
    num("anilist", Family::Anime, ids.anilist);
    num("mal", Family::Anime, ids.mal);
    num("anidb", Family::Anime, ids.anidb);
    num("kitsu", Family::Anime, ids.kitsu);
    if let Some(v) = &ids.imdb {
        out.push(("imdb".into(), Family::Imdb, v.clone()));
    }
    if let Some(v) = &ids.wikidata {
        out.push(("wikidata".into(), Family::Work, v.clone()));
    }
    const KNOWN: [&str; 10] = [
        "tmdb", "imdb", "trakt", "tvdb", "anilist", "mal", "anidb", "kitsu", "wikidata", "legacy",
    ];
    for (ns, v) in &ids.others {
        let ns = ns.trim();
        let ok = !ns.is_empty()
            && ns.len() <= 32
            && ns
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            && !KNOWN.contains(&ns);
        if ok {
            out.push((ns.to_string(), Family::Colliding, v.clone()));
        }
    }
    out
}

/// `movie` for films, `tv` for everything else.
fn screen_kind(kind: EntityKind) -> &'static str {
    if kind == EntityKind::Movie {
        "movie"
    } else {
        "tv"
    }
}

/// Un-spanned aliases for `ids`. `screen` is the movie/tv kind when known;
/// without it colliding namespaces are skipped and IMDb tries both kinds.
fn id_aliases(ids: &EvidenceIds, screen: Option<&'static str>, conf: f64) -> Vec<Asserted> {
    let mut out = Vec::new();
    for (ns, family, id) in id_entries(ids) {
        let kinds: &[&str] = match (family, screen) {
            (Family::Anime, _) => &["anime"],
            (Family::Work, _) => &["work"],
            (Family::Colliding | Family::Imdb, Some(k)) => {
                if k == "movie" {
                    &["movie"]
                } else {
                    &["tv"]
                }
            }
            (Family::Imdb, None) => &["movie", "tv"],
            (Family::Colliding, None) => &[],
        };
        for kind in kinds {
            out.extend(asserted(&ns, kind, &id, None, conf));
        }
    }
    out
}

fn dedup_aliases(list: Vec<Asserted>) -> Vec<Asserted> {
    let mut out: Vec<Asserted> = Vec::with_capacity(list.len());
    for a in list {
        if !out.iter().any(|b| {
            b.namespace == a.namespace && b.kind == a.kind && b.id == a.id && b.span == a.span
        }) {
            out.push(a);
        }
    }
    out
}

/// `[a-z0-9-]` slug of a genre or malformed tag (`Sci-Fi` → `sci-fi`).
fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    truncate(out, 64).trim_end_matches('-').to_string()
}

/// A work assertion validated into Foundation 1 shapes.
struct WorkPlan {
    record: WorkRecord,
    rating: Option<u8>,
    aliases: Vec<Asserted>,
    titles: Vec<WorkTitle>,
    tags: Vec<WorkTag>,
    schedule: Option<WorkSchedule>,
}

impl WorkPlan {
    fn from_evidence(w: &WorkEvidence) -> Option<Self> {
        let title = truncate(&w.title, MAX_TITLE_BYTES);
        if title.is_empty() {
            tracing::warn!("evidence work skipped: blank title");
            return None;
        }
        let mut aliases = id_aliases(&w.ids, Some(screen_kind(w.kind)), w.confidence);
        aliases.extend(w.aliases.iter().take(MAX_ALIASES).filter_map(from_alias));
        let aliases = dedup_aliases(aliases);
        if aliases.is_empty() {
            // Nothing could ever find it again: creating it would duplicate
            // it on every import.
            tracing::warn!("evidence work skipped: no valid ids");
            return None;
        }
        let mut record = WorkRecord::new(w.kind, w.domain, title);
        record.year = w.year;
        record.runtime_mins = w.runtime_mins;
        record.episode_count = w.episode_count;
        record.status = w.status;
        record.original_lang = clean_lang(w.original_language.as_deref());
        record.overview = clean_text(w.overview.as_deref(), MAX_TEXT_BYTES);
        record.poster_url = clean_url(w.poster_url.as_deref());
        record.backdrop_url = clean_url(w.backdrop_url.as_deref());
        let titles = w
            .titles
            .iter()
            .filter_map(|t| {
                let title = t.title.trim();
                (!title.is_empty() && title.len() <= MAX_TITLE_BYTES).then(|| WorkTitle {
                    work_id: 0,
                    title_kind: t.kind,
                    lang: clean_lang(t.lang.as_deref()),
                    title: title.to_string(),
                    norm_title: String::new(),
                })
            })
            .take(MAX_TITLES)
            .collect();
        let mut tags: Vec<WorkTag> = Vec::new();
        for t in w.tags.iter().take(MAX_TAGS) {
            let lower = t.slug.trim().to_ascii_lowercase();
            let slug = if is_tag_slug(&lower) {
                lower
            } else {
                slugify(&t.slug)
            };
            if !is_tag_slug(&slug) || tags.iter().any(|x| x.tag_slug == slug) {
                continue;
            }
            let name = truncate(&t.name, MAX_LABEL_BYTES);
            tags.push(WorkTag {
                work_id: 0,
                tag_name: if name.is_empty() { slug.clone() } else { name },
                tag_slug: slug,
                category: clean_text(t.category.as_deref(), 64),
                rank: t.rank.min(100),
                is_spoiler: t.spoiler,
            });
        }
        for genre in w.genres.iter().take(MAX_GENRES) {
            let slug = slugify(genre);
            if !is_tag_slug(&slug) || tags.iter().any(|x| x.tag_slug == slug) {
                continue;
            }
            tags.push(WorkTag {
                work_id: 0,
                tag_name: truncate(genre, MAX_LABEL_BYTES),
                tag_slug: slug,
                category: Some("genre".into()),
                rank: 100,
                is_spoiler: false,
            });
        }
        let schedule = WorkSchedule {
            work_id: 0,
            season: w.season,
            season_year: w.season_year,
            next_airing_at: w.next_airing_at,
            next_episode: w.next_airing_episode,
        };
        Some(Self {
            record,
            rating: w.rating.and_then(crate::works::score_100),
            aliases,
            titles,
            tags,
            schedule: (!schedule.is_empty()).then_some(schedule),
        })
    }
}

/// What one assertion's transaction did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Outcome {
    created: u32,
    updated: u32,
    ambiguous: u32,
    unknown: u32,
    aliases: u32,
    tags: u32,
    edges: u32,
    schedules: u32,
}

impl Outcome {
    fn add_to(self, r: &mut ImportReport) {
        r.created += self.created;
        r.updated += self.updated;
        r.skipped_ambiguous += self.ambiguous;
        r.skipped_unknown_subject += self.unknown;
        r.aliases += self.aliases;
        r.tags += self.tags;
        r.edges += self.edges;
        r.schedules += self.schedules;
    }
}

/// Confirmed works of one exact alias (`None` = ambiguous by fan-out).
async fn exact(conn: &Connection, a: &Asserted) -> Result<Option<Vec<i64>>> {
    VelvetDb::tx_confirmed_alias_works(
        conn,
        &a.namespace,
        &a.kind,
        &a.id,
        a.span.as_ref(),
        IDENTITY_FAN_OUT,
    )
    .await
}

async fn exists(conn: &Connection, sql: &str, work_id: i64) -> Result<bool> {
    let mut rows = conn.prepare_cached(sql).await?.query((work_id,)).await?;
    Ok(rows.next().await?.is_some())
}

async fn is_legacy_owned(conn: &Connection, work_id: i64) -> Result<bool> {
    exists(
        conn,
        "SELECT 1 FROM entity_aliases INDEXED BY idx_entity_aliases_legacy_work \
         WHERE work_id = ?1 AND namespace = 'legacy' LIMIT 1",
        work_id,
    )
    .await
}

fn alias_row(a: &Asserted, work_id: i64, provider: &str) -> EntityAlias {
    let mut alias = EntityAlias::new(&a.namespace, &a.kind, &a.id, work_id);
    alias.span = a.span;
    alias.confidence = a.confidence;
    alias.provenance = provider.to_string();
    alias.state = AliasState::Confirmed;
    alias
}

async fn insert_aliases(
    conn: &Connection,
    aliases: &[Asserted],
    work_id: i64,
    provider: &str,
) -> Result<u32> {
    let mut n = 0;
    for a in aliases {
        if VelvetDb::tx_insert_alias(conn, &alias_row(a, work_id, provider)).await? {
            n += 1;
        }
    }
    Ok(n)
}

async fn apply_work(
    conn: &Connection,
    provider: &str,
    plan: &WorkPlan,
    observed_at: &str,
) -> Result<Outcome> {
    let mut out = Outcome::default();
    let mut matched = BTreeSet::new();
    // Aliases the graph already holds (on the one matched work) are not
    // written again: spans compare by meaning, so a re-spelled one would
    // otherwise add a second row for the same identity.
    let mut fresh: Vec<Asserted> = Vec::new();
    for a in &plan.aliases {
        match exact(conn, a).await? {
            Some(works) if works.len() <= 1 => {
                if works.is_empty() {
                    fresh.push(a.clone());
                }
                matched.extend(works);
            }
            _ => {
                out.ambiguous = 1;
                return Ok(out);
            }
        }
    }
    if matched.len() > 1 {
        out.ambiguous = 1;
        return Ok(out);
    }
    let (work_id, legacy) = match matched.first() {
        None => {
            let id = VelvetDb::tx_create_work(conn, &plan.record).await?;
            out.created = 1;
            (id, false)
        }
        Some(&id) => {
            let stored = VelvetDb::tx_fetch_work(conn, id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("matched work {id} vanished"))?;
            let legacy = is_legacy_owned(conn, id).await?;
            let mut merged = stored.clone();
            let r = &plan.record;
            macro_rules! merge {
                ($($field:ident),+) => {$(
                    if r.$field.is_some() && (!legacy || stored.$field.is_none()) {
                        merged.$field = r.$field.clone();
                    }
                )+};
            }
            merge!(
                year,
                runtime_mins,
                episode_count,
                status,
                original_lang,
                overview,
                poster_url,
                backdrop_url
            );
            if merged != stored {
                VelvetDb::tx_update_work_metadata(conn, &merged).await?;
            }
            out.updated = 1;
            (id, legacy)
        }
    };
    if plan.rating.is_some() || matches!(provider, "anilist" | "tmdb") {
        crate::works::write_work_rating(conn, work_id, provider, plan.rating, observed_at).await?;
    }
    // Every asserted identity is kept (dropping one could split the work
    // later); a scrape's alias read is capped instead.
    out.aliases = insert_aliases(conn, &fresh, work_id, provider).await?;
    if !plan.titles.is_empty() {
        VelvetDb::tx_upsert_work_titles(conn, work_id, &plan.titles).await?;
    }
    if !plan.tags.is_empty()
        && (!legacy
            || !exists(
                conn,
                "SELECT 1 FROM work_tags WHERE work_id = ?1 LIMIT 1",
                work_id,
            )
            .await?)
        && VelvetDb::tx_replace_work_tags(conn, work_id, &plan.tags)
            .await?
            .is_some()
    {
        out.tags = plan.tags.len() as u32;
    }
    if let Some(schedule) = plan.schedule
        && (!legacy
            || !exists(
                conn,
                "SELECT 1 FROM work_schedule WHERE work_id = ?1",
                work_id,
            )
            .await?)
    {
        write_schedule(
            conn,
            &WorkSchedule {
                work_id,
                ..schedule
            },
        )
        .await?;
        out.schedules = 1;
    }
    Ok(out)
}

/// How a work-ref resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefMatch {
    Unique(i64),
    Unknown,
    /// Ambiguous primary, or a corroborating id naming another work.
    Ambiguous,
}

/// The movie/tv kind for a ref's colliding namespaces: `kind` first, else
/// the primary alias's kind when it is `movie` / `tv`.
fn ref_screen(r: &WorkRef) -> Option<&'static str> {
    match (r.kind, r.primary.kind.trim()) {
        (Some(kind), _) => Some(screen_kind(kind)),
        (None, "movie") => Some("movie"),
        (None, "tv") => Some("tv"),
        _ => None,
    }
}

async fn resolve_ref(conn: &Connection, r: &WorkRef) -> Result<RefMatch> {
    let Some(primary) = from_alias(&r.primary) else {
        return Ok(RefMatch::Unknown);
    };
    let work = match exact(conn, &primary).await?.as_deref() {
        None => return Ok(RefMatch::Ambiguous),
        Some([]) => return Ok(RefMatch::Unknown),
        Some([one]) => *one,
        Some(_) => return Ok(RefMatch::Ambiguous),
    };
    for a in id_aliases(&r.corroborating, ref_screen(r), 1.0) {
        match exact(conn, &a).await? {
            Some(works) if works.iter().all(|w| *w == work) => {}
            // Names another work (or cannot be verified): veto.
            _ => return Ok(RefMatch::Ambiguous),
        }
    }
    Ok(RefMatch::Unique(work))
}

fn edge_metadata(provider: &str, name: &str, character: Option<&str>) -> serde_json::Value {
    let mut meta = serde_json::Map::new();
    meta.insert("provenance".into(), provider.into());
    let name = truncate(name, MAX_LABEL_BYTES);
    if !name.is_empty() {
        meta.insert("name".into(), name.into());
    }
    if let Some(c) = clean_text(character, MAX_LABEL_BYTES) {
        meta.insert("character".into(), c.into());
    }
    serde_json::Value::Object(meta)
}

async fn apply_credit(conn: &Connection, provider: &str, c: &CreditEvidence) -> Result<Outcome> {
    let mut out = Outcome::default();
    let entity = c.entity_id.trim();
    if entity.is_empty() || entity.len() > 256 {
        tracing::warn!("evidence credit skipped: invalid entity id");
        return Ok(out);
    }
    let work = match resolve_ref(conn, &c.subject).await? {
        RefMatch::Unique(w) => w.to_string(),
        RefMatch::Unknown => {
            out.unknown = 1;
            return Ok(out);
        }
        RefMatch::Ambiguous => {
            out.ambiguous = 1;
            return Ok(out);
        }
    };
    let (kind, dst) = match c.role {
        CreditRole::Director => (EdgeKind::DirectedBy, EdgeNodeKind::Person),
        CreditRole::Writer => (EdgeKind::WrittenBy, EdgeNodeKind::Person),
        CreditRole::Composer => (EdgeKind::ScoredBy, EdgeNodeKind::Person),
        CreditRole::Studio => (EdgeKind::ProducedBy, EdgeNodeKind::Studio),
        CreditRole::Distributor => (EdgeKind::DistributedBy, EdgeNodeKind::Studio),
        CreditRole::Cast => (EdgeKind::ActedIn, EdgeNodeKind::Person),
        CreditRole::Creator => (EdgeKind::CreatedBy, EdgeNodeKind::Person),
        CreditRole::Collection => (EdgeKind::InCollection, EdgeNodeKind::Collection),
        CreditRole::Cinematographer => (EdgeKind::ShotBy, EdgeNodeKind::Person),
    };
    let mut edge = if kind == EdgeKind::ActedIn {
        EntityEdge::new(EdgeNodeKind::Person, entity, kind, EdgeNodeKind::Work, work)
    } else {
        EntityEdge::new(EdgeNodeKind::Work, work, kind, dst, entity)
    };
    edge.ordinal = c.ordinal.map(i64::from);
    edge.metadata = edge_metadata(provider, &c.name, c.character.as_deref());
    VelvetDb::tx_upsert_edge(conn, &edge).await?;
    // High-signal nodes get a searchable display name in the same
    // transaction (recall + Connection Walls); cast and writers do not.
    if velvet_proto::ConnectionRole::from_edge(kind).is_some() {
        crate::works::tx_upsert_entity_name(conn, dst, entity, &c.name).await?;
    }
    out.edges = 1;
    Ok(out)
}

async fn apply_relation(
    conn: &Connection,
    provider: &str,
    r: &RelationEvidence,
) -> Result<Outcome> {
    let mut out = Outcome::default();
    let subject = match resolve_ref(conn, &r.subject).await? {
        RefMatch::Unique(w) => w,
        RefMatch::Unknown => {
            out.unknown = 1;
            return Ok(out);
        }
        RefMatch::Ambiguous => {
            out.ambiguous = 1;
            return Ok(out);
        }
    };
    let subject_work = VelvetDb::tx_fetch_work(conn, subject)
        .await?
        .ok_or_else(|| anyhow::anyhow!("matched work {subject} vanished"))?;
    let target = match resolve_ref(conn, &r.target).await? {
        RefMatch::Unique(w) => w,
        RefMatch::Ambiguous => {
            out.ambiguous = 1;
            return Ok(out);
        }
        // Both ends must already resolve to exactly one work: a relation
        // never creates a work (work assertions establish identities), so
        // a rejected edge can never leave a half-asserted work behind.
        RefMatch::Unknown => {
            out.unknown = 1;
            return Ok(out);
        }
    };
    if target == subject {
        tracing::warn!("evidence relation skipped: a work cannot relate to itself");
        return Ok(out);
    }
    let edge = match r.kind {
        RelationKind::Franchise => {
            let target_work = VelvetDb::tx_fetch_work(conn, target)
                .await?
                .ok_or_else(|| anyhow::anyhow!("matched work {target} vanished"))?;
            if target_work.entity_kind != EntityKind::Franchise
                || subject_work.entity_kind == EntityKind::Franchise
            {
                tracing::warn!("evidence relation skipped: franchise target is not a franchise");
                return Ok(out);
            }
            EntityEdge::between_works(subject, EdgeKind::PartOfFranchise, target)
        }
        kind => {
            let edge_kind = match kind {
                RelationKind::Sequel => EdgeKind::SequelTo,
                RelationKind::Prequel => EdgeKind::PrequelTo,
                RelationKind::SideStory => EdgeKind::SideStoryOf,
                RelationKind::SpinOff => EdgeKind::SpinOffOf,
                RelationKind::Alternative => EdgeKind::AlternativeOf,
                RelationKind::Summary => EdgeKind::SummaryOf,
                RelationKind::Compilation => EdgeKind::CompilationOf,
                RelationKind::Franchise => unreachable!("handled above"),
            };
            // "target <kind> subject": a sequel target comes after the subject.
            EntityEdge::between_works(target, edge_kind, subject)
        }
    };
    let mut edge = edge;
    edge.metadata = edge_metadata(provider, "", None);
    VelvetDb::tx_upsert_edge(conn, &edge).await?;
    out.edges = 1;
    Ok(out)
}

impl VelvetDb {
    /// Import one page of provider evidence (works first, then credits,
    /// then relations), each assertion in its own transaction. `provider`
    /// becomes the provenance of every alias it creates. Returns what was
    /// done; a database failure aborts the remaining assertions (committed
    /// ones stay committed).
    pub async fn import_evidence(
        &self,
        provider: &str,
        works: &[WorkEvidence],
        credits: &[CreditEvidence],
        relations: &[RelationEvidence],
    ) -> Result<ImportReport> {
        ensure!(
            is_vocab(provider) && !RESERVED_PROVENANCE.contains(&provider),
            "evidence provider id must be 1-32 chars of [a-z0-9_-] and not a reserved provenance"
        );
        let observed_at = chrono::Utc::now().to_rfc3339();
        let mut report = ImportReport::default();
        for w in works {
            let Some(plan) = WorkPlan::from_evidence(w) else {
                continue;
            };
            self.lens_write_tx("import work evidence", async |conn: &Connection| {
                apply_work(conn, provider, &plan, &observed_at).await
            })
            .await?
            .add_to(&mut report);
        }
        for c in credits {
            self.lens_write_tx("import credit evidence", async |conn: &Connection| {
                apply_credit(conn, provider, c).await
            })
            .await?
            .add_to(&mut report);
        }
        for r in relations {
            self.lens_write_tx("import relation evidence", async |conn: &Connection| {
                apply_relation(conn, provider, r).await
            })
            .await?
            .add_to(&mut report);
        }
        Ok(report)
    }
}
