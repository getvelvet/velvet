//! `velvet:provider@0.2.0` evidence providers: typed work, credit, relation
//! and change assertions in pages, with host-owned cursors.
//!
//! * **Bound handles, not tokens.** A guest's `next-cursor` and `etag` never
//!   leave the host. Callers get `ec_…` / `et_…` handles from a bounded,
//!   expiring store; each handle is bound to the ABI, plugin id, component
//!   digest, credential generation, op and canonical op arguments (an ETag
//!   handle also to the page it validates: its cursor handle and page size).
//!   A handle that doesn't match the request is refused with fixed text.
//! * **Capability gated.** An op the plugin didn't advertise is refused
//!   without calling it.
//! * **Validated pages.** `not-modified` must carry no items and no
//!   continuation; `has-more` needs a cursor; items whose variant doesn't
//!   match the op are dropped (work pages may also carry credits for their
//!   works); every nested list and string is capped.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use sha2::Digest;
use velvet_proto::lenses::{
    AnimeSeason, CreditEvidence, CreditRole, EvidenceAlias, EvidenceIds, EvidenceTag,
    EvidenceTitle, RelationEvidence, RelationKind, WorkEvidence, WorkRef,
};
use velvet_proto::{AliasSpan, EntityKind, MediaKind, TitleKind, WorkDomain, WorkStatus};

use crate::bindings::v2::{wit_evidence as e2, wit_types as t2};
use crate::v2::printable;
use crate::{Abi, MAX_GUEST_LIST_ITEMS, cap_str};

/// Handles kept, and how long one stays valid.
const MAX_HANDLES: usize = 4096;
const HANDLE_TTL: Duration = Duration::from_secs(30 * 60);
/// Longest search query and lens name accepted.
const MAX_QUERY_BYTES: usize = 512;
const MAX_LENS_BYTES: usize = 64;
/// Nested caps per assertion.
const MAX_TITLES: usize = 32;
const MAX_TAGS: usize = 64;
const MAX_ALIASES: usize = 16;
const MAX_GENRES: usize = 32;
const MAX_OTHER_IDS: usize = 16;
const MAX_ENTITY_ID_BYTES: usize = 256;
const MAX_EXTERNAL_ID_BYTES: usize = 256;

/// One evidence call.
#[derive(Debug, Clone, PartialEq)]
pub enum EvidenceOp {
    Lookup {
        ids: EvidenceIds,
        kind: Option<MediaKind>,
    },
    Search {
        query: String,
        kind: Option<MediaKind>,
    },
    ReadLens {
        lens: String,
    },
    Credits {
        ids: EvidenceIds,
        kind: Option<MediaKind>,
    },
    Relations {
        ids: EvidenceIds,
        kind: Option<MediaKind>,
    },
    Changes {
        since_epoch: u64,
    },
}

impl EvidenceOp {
    fn name(&self) -> &'static str {
        match self {
            Self::Lookup { .. } => "lookup",
            Self::Search { .. } => "search",
            Self::ReadLens { .. } => "read-lens",
            Self::Credits { .. } => "credits",
            Self::Relations { .. } => "relations",
            Self::Changes { .. } => "changes",
        }
    }

    fn capability(&self) -> e2::Capability {
        match self {
            Self::Lookup { .. } => e2::Capability::Lookup,
            Self::Search { .. } => e2::Capability::Search,
            Self::ReadLens { .. } => e2::Capability::ReadLens,
            Self::Credits { .. } => e2::Capability::Credits,
            Self::Relations { .. } => e2::Capability::Relations,
            Self::Changes { .. } => e2::Capability::Changes,
        }
    }

    /// SHA-256 of the op's canonical arguments (the page excluded).
    fn args_digest(&self) -> [u8; 32] {
        let canonical = match self {
            Self::Lookup { ids, kind }
            | Self::Credits { ids, kind }
            | Self::Relations { ids, kind } => {
                format!(
                    "{}|{:?}",
                    serde_json::to_string(ids).unwrap_or_default(),
                    kind
                )
            }
            Self::Search { query, kind } => format!("{query}|{kind:?}"),
            Self::ReadLens { lens } => lens.clone(),
            Self::Changes { since_epoch } => since_epoch.to_string(),
        };
        let mut hasher = sha2::Sha256::new();
        hasher.update(self.name().as_bytes());
        hasher.update([0]);
        hasher.update(canonical.as_bytes());
        hasher.finalize().into()
    }
}

/// The page asked for: handles from an earlier page (or none).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EvidencePageRequest {
    /// A `next_cursor` handle from the previous page of the same request.
    pub cursor: Option<String>,
    /// An `etag` handle for this same page, to revalidate it.
    pub if_none_match: Option<String>,
    pub limit: u32,
}

/// A changed entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEvidence {
    pub ids: EvidenceIds,
    pub kind: Option<MediaKind>,
    pub changed_at: u64,
}

/// One validated page of evidence.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvidencePage {
    pub works: Vec<WorkEvidence>,
    pub credits: Vec<CreditEvidence>,
    pub relations: Vec<RelationEvidence>,
    pub changes: Vec<ChangeEvidence>,
    pub has_more: bool,
    /// Handle for the next page.
    pub next_cursor: Option<String>,
    /// Handle for revalidating this page.
    pub etag: Option<String>,
    pub not_modified: bool,
    /// Items the host dropped (wrong variant for the op, or invalid).
    pub dropped: u32,
}

/// Why an evidence call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceFailure {
    NotFound,
    RateLimited {
        retry_after: Option<Duration>,
    },
    AuthFailed,
    Unsupported,
    /// A cursor or ETag handle that is unknown, expired, or not this
    /// request's.
    BadHandle,
    /// The arguments themselves are invalid (lens name, query length).
    BadRequest(&'static str),
    /// The page broke the contract (e.g. `not-modified` with items).
    BadPage(&'static str),
    Upstream(String),
    Host(String),
}

impl std::fmt::Display for EvidenceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::RateLimited { .. } => f.write_str("rate limited"),
            Self::AuthFailed => f.write_str("authentication failed"),
            Self::Unsupported => f.write_str("not supported by this provider"),
            Self::BadHandle => f.write_str("cursor expired or does not match this request"),
            Self::BadRequest(what) => write!(f, "invalid request: {what}"),
            Self::BadPage(what) => write!(f, "invalid page: {what}"),
            Self::Upstream(text) | Self::Host(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for EvidenceFailure {}

impl EvidenceFailure {
    /// `observed`: the `Retry-After` the host read during the call.
    pub(crate) fn from_wit(
        error: e2::ProviderError,
        needles: &[Vec<u8>],
        observed: Option<Duration>,
    ) -> Self {
        match error {
            e2::ProviderError::NotFound => Self::NotFound,
            e2::ProviderError::RateLimited(secs) => Self::RateLimited {
                retry_after: secs
                    .map(|s| Duration::from_secs(s as u64))
                    .or(observed)
                    .map(|d| d.clamp(Duration::from_secs(1), Duration::from_secs(600))),
            },
            e2::ProviderError::AuthFailed => Self::AuthFailed,
            e2::ProviderError::Unsupported => Self::Unsupported,
            e2::ProviderError::Upstream(text) => {
                let mut text = crate::policy::redact_string(text, needles, &[]);
                text.truncate(text.floor_char_boundary(512));
                Self::Upstream(text)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Handle store
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Binding {
    pub(crate) abi: Abi,
    pub(crate) plugin: String,
    pub(crate) digest: [u8; 8],
    pub(crate) generation: u64,
    pub(crate) op: &'static str,
    pub(crate) args: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Cursor,
    /// An ETag for the page fetched with this cursor handle and page size.
    Etag {
        page_cursor: Option<String>,
        limit: u32,
    },
}

struct Handle {
    binding: Binding,
    kind: Kind,
    value: String,
    expires: Instant,
}

/// Bounded, expiring map of cursor and ETag handles (oldest evicted first).
#[derive(Default)]
pub(crate) struct Handles {
    map: HashMap<String, Handle>,
    order: VecDeque<String>,
}

impl Handles {
    fn mint(
        &mut self,
        prefix: &str,
        binding: Binding,
        kind: Kind,
        value: String,
    ) -> Option<String> {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).ok()?;
        let id = format!("{prefix}{}", crate::hex(&raw));
        let now = Instant::now();
        // Expired entries leave first, then the oldest past the cap.
        while let Some(front) = self.order.front() {
            let stale = self.map.get(front).is_none_or(|h| h.expires <= now);
            if !stale && self.map.len() < MAX_HANDLES {
                break;
            }
            let front = self.order.pop_front().unwrap_or_default();
            self.map.remove(&front);
        }
        self.map.insert(
            id.clone(),
            Handle {
                binding,
                kind,
                value,
                expires: now + HANDLE_TTL,
            },
        );
        self.order.push_back(id.clone());
        Some(id)
    }

    fn resolve(&self, id: &str, binding: &Binding, kind: &Kind) -> Result<String, EvidenceFailure> {
        match self.map.get(id) {
            Some(h) if h.expires > Instant::now() && &h.binding == binding && &h.kind == kind => {
                Ok(h.value.clone())
            }
            _ => Err(EvidenceFailure::BadHandle),
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

/// Resolve the request's handles into the guest's own cursor and ETag.
pub(crate) fn resolve_page(
    handles: &Handles,
    binding: &Binding,
    page: &EvidencePageRequest,
) -> Result<e2::PageRequest, EvidenceFailure> {
    let cursor = match &page.cursor {
        Some(id) => Some(handles.resolve(id, binding, &Kind::Cursor)?),
        None => None,
    };
    let limit = page.limit.clamp(1, MAX_GUEST_LIST_ITEMS as u32);
    let if_none_match = match &page.if_none_match {
        Some(id) => Some(handles.resolve(
            id,
            binding,
            &Kind::Etag {
                page_cursor: page.cursor.clone(),
                limit,
            },
        )?),
        None => None,
    };
    Ok(e2::PageRequest {
        cursor,
        if_none_match,
        limit,
    })
}

/// Validate a guest page and mint handles for its continuation and ETag.
pub(crate) fn accept_page(
    handles: &mut Handles,
    binding: &Binding,
    op: &EvidenceOp,
    request: &EvidencePageRequest,
    page: e2::PageResult,
) -> Result<EvidencePage, EvidenceFailure> {
    if page.not_modified && (!page.items.is_empty() || page.has_more || page.next_cursor.is_some())
    {
        return Err(EvidenceFailure::BadPage(
            "not-modified with items or a continuation",
        ));
    }
    let next = match (page.has_more, page.next_cursor) {
        (true, Some(cursor)) if printable(&cursor, crate::v2::MAX_GUEST_CURSOR_BYTES) => {
            Some(cursor)
        }
        (true, _) => return Err(EvidenceFailure::BadPage("has-more without a valid cursor")),
        (false, _) => None,
    };
    let etag = page
        .etag
        .filter(|tag| crate::policy::valid_entity_tags(tag) && !tag.contains(',') && tag != "*");
    let mut out = EvidencePage {
        has_more: next.is_some(),
        not_modified: page.not_modified,
        ..EvidencePage::default()
    };
    for item in page.items.into_iter().take(MAX_GUEST_LIST_ITEMS) {
        let kept = match (op, item) {
            (
                EvidenceOp::Lookup { .. } | EvidenceOp::Search { .. } | EvidenceOp::ReadLens { .. },
                e2::Evidence::Work(w),
            ) => work(w).map(|w| out.works.push(w)).is_some(),
            // Work pages may carry the credits of their own works (e.g. each
            // AniList lens card's main animation studio), so a lens warm
            // creates `produced_by` edges without a second call per work.
            (
                EvidenceOp::Credits { .. }
                | EvidenceOp::Lookup { .. }
                | EvidenceOp::Search { .. }
                | EvidenceOp::ReadLens { .. },
                e2::Evidence::Credit(c),
            ) => credit(c).map(|c| out.credits.push(c)).is_some(),
            (EvidenceOp::Relations { .. }, e2::Evidence::Relation(r)) => {
                relation(r).map(|r| out.relations.push(r)).is_some()
            }
            (EvidenceOp::Changes { .. }, e2::Evidence::Change(c)) => {
                out.changes.push(ChangeEvidence {
                    ids: ids(c.ids),
                    kind: c.kind.map(media_kind),
                    changed_at: c.changed_at,
                });
                true
            }
            _ => false,
        };
        if !kept {
            out.dropped += 1;
        }
    }
    let limit = request.limit.clamp(1, MAX_GUEST_LIST_ITEMS as u32);
    if let Some(cursor) = next {
        out.next_cursor = handles.mint("ec_", binding.clone(), Kind::Cursor, cursor);
        if out.next_cursor.is_none() {
            return Err(EvidenceFailure::Host(
                "system randomness unavailable".into(),
            ));
        }
    }
    if let Some(tag) = etag {
        out.etag = handles.mint(
            "et_",
            binding.clone(),
            Kind::Etag {
                page_cursor: request.cursor.clone(),
                limit,
            },
            tag,
        );
    }
    Ok(out)
}

/// Validate the op's own arguments before any guest call.
pub(crate) fn validate_op(op: &EvidenceOp) -> Result<(), EvidenceFailure> {
    match op {
        EvidenceOp::Search { query, .. }
            if query.trim().is_empty() || query.len() > MAX_QUERY_BYTES =>
        {
            Err(EvidenceFailure::BadRequest(
                "search query must be 1-512 bytes",
            ))
        }
        EvidenceOp::ReadLens { lens }
            if lens.is_empty()
                || lens.len() > MAX_LENS_BYTES
                || !lens
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b':' | b'_' | b'-')) =>
        {
            Err(EvidenceFailure::BadRequest(
                "lens names are [a-z0-9:_-]{1,64}",
            ))
        }
        _ => Ok(()),
    }
}

pub(crate) fn binding(
    abi: Abi,
    plugin: &str,
    digest: [u8; 8],
    generation: u64,
    op: &EvidenceOp,
) -> Binding {
    Binding {
        abi,
        plugin: plugin.to_string(),
        digest,
        generation,
        op: op.name(),
        args: op.args_digest(),
    }
}

pub(crate) fn has_capability(caps: &[e2::Capability], op: &EvidenceOp) -> bool {
    caps.contains(&op.capability())
}

// ---------------------------------------------------------------------------
// WIT <-> proto conversions
// ---------------------------------------------------------------------------

pub(crate) fn media_kind_to_wit(kind: MediaKind) -> t2::MediaKind {
    match kind {
        MediaKind::Movie => t2::MediaKind::Movie,
        MediaKind::Series => t2::MediaKind::Series,
        MediaKind::Anime => t2::MediaKind::Anime,
    }
}

fn media_kind(kind: t2::MediaKind) -> MediaKind {
    match kind {
        t2::MediaKind::Movie => MediaKind::Movie,
        t2::MediaKind::Series => MediaKind::Series,
        t2::MediaKind::Anime => MediaKind::Anime,
    }
}

fn valid_namespace(ns: &str) -> bool {
    (1..=32).contains(&ns.len())
        && ns
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

pub(crate) fn ids_to_wit(ids: &EvidenceIds) -> t2::ExternalIds {
    t2::ExternalIds {
        tmdb: ids.tmdb,
        imdb: ids.imdb.clone(),
        trakt: ids.trakt,
        tvdb: ids.tvdb,
        anilist: ids.anilist,
        mal: ids.mal,
        anidb: ids.anidb,
        kitsu: ids.kitsu,
        wikidata: ids.wikidata.clone(),
        others: ids
            .others
            .iter()
            .take(MAX_OTHER_IDS)
            .map(|(namespace, id)| t2::OtherId {
                namespace: namespace.clone(),
                id: id.clone(),
            })
            .collect(),
    }
}

fn ids(raw: t2::ExternalIds) -> EvidenceIds {
    let imdb = raw.imdb.map(|i| i.trim().to_ascii_lowercase()).filter(|i| {
        i.strip_prefix("tt")
            .is_some_and(|d| (1..=12).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
    });
    let wikidata = raw.wikidata.filter(|w| {
        w.strip_prefix('Q')
            .is_some_and(|d| (1..=12).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
    });
    EvidenceIds {
        tmdb: raw.tmdb,
        imdb,
        trakt: raw.trakt,
        tvdb: raw.tvdb,
        anilist: raw.anilist,
        mal: raw.mal,
        anidb: raw.anidb,
        kitsu: raw.kitsu,
        wikidata,
        others: raw
            .others
            .into_iter()
            .filter(|o| valid_namespace(&o.namespace) && printable(&o.id, MAX_EXTERNAL_ID_BYTES))
            .take(MAX_OTHER_IDS)
            .map(|o| (o.namespace, o.id))
            .collect(),
    }
}

fn entity_kind(kind: e2::EntityKind) -> EntityKind {
    match kind {
        e2::EntityKind::Franchise => EntityKind::Franchise,
        e2::EntityKind::Movie => EntityKind::Movie,
        e2::EntityKind::Series => EntityKind::Series,
        e2::EntityKind::Cour => EntityKind::Cour,
        e2::EntityKind::Ova => EntityKind::Ova,
        e2::EntityKind::Ona => EntityKind::Ona,
        e2::EntityKind::Special => EntityKind::Special,
        e2::EntityKind::Short => EntityKind::Short,
        e2::EntityKind::Extra => EntityKind::Extra,
    }
}

fn domain(d: e2::WorkDomain) -> WorkDomain {
    match d {
        e2::WorkDomain::Movie => WorkDomain::Movie,
        e2::WorkDomain::Tv => WorkDomain::Tv,
        e2::WorkDomain::Anime => WorkDomain::Anime,
    }
}

fn status(s: e2::WorkStatus) -> WorkStatus {
    match s {
        e2::WorkStatus::Releasing => WorkStatus::Releasing,
        e2::WorkStatus::Finished => WorkStatus::Finished,
        e2::WorkStatus::Upcoming => WorkStatus::Upcoming,
        e2::WorkStatus::Cancelled => WorkStatus::Cancelled,
    }
}

fn season(s: e2::AnimeSeason) -> AnimeSeason {
    match s {
        e2::AnimeSeason::Winter => AnimeSeason::Winter,
        e2::AnimeSeason::Spring => AnimeSeason::Spring,
        e2::AnimeSeason::Summer => AnimeSeason::Summer,
        e2::AnimeSeason::Fall => AnimeSeason::Fall,
    }
}

fn title_kind(k: e2::TitleKind) -> TitleKind {
    match k {
        e2::TitleKind::En => TitleKind::En,
        e2::TitleKind::Romaji => TitleKind::Romaji,
        e2::TitleKind::Native => TitleKind::Native,
        e2::TitleKind::Synonym => TitleKind::Synonym,
        e2::TitleKind::Alt => TitleKind::Alt,
    }
}

/// A guest `f32` confidence as a clamped `f64`, rounded to 6 decimals so
/// `0.9` stays `0.9` rather than `0.8999999761581421`.
fn confidence(c: f32) -> f64 {
    if c.is_finite() {
        (f64::from(c).clamp(0.0, 1.0) * 1e6).round() / 1e6
    } else {
        0.0
    }
}

fn span(s: e2::AliasSpan) -> AliasSpan {
    AliasSpan {
        season: s.season,
        ep_start: s.ep_start,
        ep_end: s.ep_end,
        work_ep_start: s.work_ep_start,
    }
}

fn alias(a: e2::AliasAssertion) -> Option<EvidenceAlias> {
    let kind = a.kind.trim().to_ascii_lowercase();
    (valid_namespace(&a.namespace)
        && matches!(kind.as_str(), "movie" | "tv" | "anime" | "work")
        && printable(&a.id, MAX_EXTERNAL_ID_BYTES))
    .then(|| EvidenceAlias {
        namespace: a.namespace,
        kind,
        id: a.id.trim().to_string(),
        span: a.span.map(span),
        confidence: confidence(a.confidence),
    })
}

fn tag(t: e2::TagAssertion) -> Option<EvidenceTag> {
    let slug = t.slug.trim().to_ascii_lowercase();
    ((1..=64).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')))
    .then(|| EvidenceTag {
        slug,
        name: cap_str(t.name),
        category: t.category.map(cap_str),
        rank: t.rank.min(100),
        spoiler: t.spoiler,
    })
}

fn url(u: Option<String>) -> Option<String> {
    u.filter(|u| u.starts_with("https://") && u.len() <= crate::MAX_GUEST_STRING_BYTES)
}

fn work(w: e2::WorkAssertion) -> Option<WorkEvidence> {
    let title = cap_str(w.title).trim().to_string();
    if title.is_empty() {
        return None;
    }
    Some(WorkEvidence {
        ids: ids(w.ids),
        kind: entity_kind(w.kind),
        domain: domain(w.domain),
        title,
        titles: w
            .titles
            .into_iter()
            .take(MAX_TITLES)
            .filter(|t| !t.title.trim().is_empty())
            .map(|t| EvidenceTitle {
                kind: title_kind(t.kind),
                lang: t.lang.map(cap_str),
                title: cap_str(t.title),
            })
            .collect(),
        year: w.year,
        runtime_mins: w.runtime_mins,
        episode_count: w.episode_count,
        status: w.status.map(status),
        season: w.season.map(season),
        season_year: w.season_year,
        next_airing_at: w.next_airing_at.and_then(|t| i64::try_from(t).ok()),
        next_airing_episode: w.next_airing_episode,
        original_language: w.original_language.map(cap_str),
        overview: w.overview.map(cap_str),
        rating: w
            .rating
            .filter(|score| score.is_finite() && *score > 0.0 && *score <= 10.0),
        genres: w.genres.into_iter().take(MAX_GENRES).map(cap_str).collect(),
        tags: w.tags.into_iter().take(MAX_TAGS).filter_map(tag).collect(),
        poster_url: url(w.poster_url),
        backdrop_url: url(w.backdrop_url),
        aliases: w
            .aliases
            .into_iter()
            .take(MAX_ALIASES)
            .filter_map(alias)
            .collect(),
        confidence: confidence(w.confidence),
    })
}

fn work_ref(r: e2::WorkRef) -> Option<WorkRef> {
    Some(WorkRef {
        primary: alias(r.primary)?,
        corroborating: ids(r.corroborating),
        kind: r.kind.map(entity_kind),
    })
}

fn credit(c: e2::CreditAssertion) -> Option<CreditEvidence> {
    if !printable(&c.entity_id, MAX_ENTITY_ID_BYTES) {
        return None;
    }
    Some(CreditEvidence {
        subject: work_ref(c.subject)?,
        role: match c.role {
            e2::CreditRole::Director => CreditRole::Director,
            e2::CreditRole::Writer => CreditRole::Writer,
            e2::CreditRole::Composer => CreditRole::Composer,
            e2::CreditRole::Studio => CreditRole::Studio,
            e2::CreditRole::Distributor => CreditRole::Distributor,
            e2::CreditRole::Cast => CreditRole::Cast,
        },
        entity_id: c.entity_id,
        name: cap_str(c.name),
        character: c.character.map(cap_str),
        ordinal: c.ordinal,
    })
}

fn relation(r: e2::RelationAssertion) -> Option<RelationEvidence> {
    Some(RelationEvidence {
        subject: work_ref(r.subject)?,
        kind: match r.kind {
            e2::RelationKind::Sequel => RelationKind::Sequel,
            e2::RelationKind::Prequel => RelationKind::Prequel,
            e2::RelationKind::SideStory => RelationKind::SideStory,
            e2::RelationKind::SpinOff => RelationKind::SpinOff,
            e2::RelationKind::Alternative => RelationKind::Alternative,
            e2::RelationKind::Summary => RelationKind::Summary,
            e2::RelationKind::Compilation => RelationKind::Compilation,
            e2::RelationKind::Franchise => RelationKind::Franchise,
        },
        target: work_ref(r.target)?,
        target_title: r.target_title.map(cap_str),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding_for(op: &EvidenceOp) -> Binding {
        binding(Abi::V2, "evidence-v2", [1; 8], 3, op)
    }

    #[test]
    fn handles_bind_to_the_request_that_minted_them() {
        let mut handles = Handles::default();
        let naruto = EvidenceOp::Search {
            query: "Naruto".into(),
            kind: None,
        };
        let bleach = EvidenceOp::Search {
            query: "Bleach".into(),
            kind: None,
        };
        let b = binding_for(&naruto);
        let id = handles
            .mint("ec_", b.clone(), Kind::Cursor, "guest-page-2".into())
            .unwrap();
        assert!(id.starts_with("ec_") && id.len() == 35);
        assert_eq!(
            handles.resolve(&id, &b, &Kind::Cursor).unwrap(),
            "guest-page-2"
        );
        // Another query, another plugin build, another generation: refused.
        assert_eq!(
            handles.resolve(&id, &binding_for(&bleach), &Kind::Cursor),
            Err(EvidenceFailure::BadHandle)
        );
        let rotated = Binding {
            generation: 4,
            ..b.clone()
        };
        assert_eq!(
            handles.resolve(&id, &rotated, &Kind::Cursor),
            Err(EvidenceFailure::BadHandle)
        );
        let rebuilt = Binding {
            digest: [2; 8],
            ..b.clone()
        };
        assert_eq!(
            handles.resolve(&id, &rebuilt, &Kind::Cursor),
            Err(EvidenceFailure::BadHandle)
        );
        assert_eq!(
            handles.resolve("ec_forged", &b, &Kind::Cursor),
            Err(EvidenceFailure::BadHandle)
        );
        // A cursor handle is never accepted as an ETag handle.
        assert!(
            handles
                .resolve(
                    &id,
                    &b,
                    &Kind::Etag {
                        page_cursor: None,
                        limit: 20
                    }
                )
                .is_err()
        );
        // Reusable until expiry (retries work).
        assert!(handles.resolve(&id, &b, &Kind::Cursor).is_ok());
    }

    #[test]
    fn the_store_is_bounded() {
        let mut handles = Handles::default();
        let op = EvidenceOp::ReadLens {
            lens: "trending".into(),
        };
        for i in 0..(MAX_HANDLES + 100) {
            handles
                .mint("ec_", binding_for(&op), Kind::Cursor, i.to_string())
                .unwrap();
        }
        assert_eq!(handles.len(), MAX_HANDLES);
    }

    #[test]
    fn op_arguments_are_validated_before_any_call() {
        assert!(
            validate_op(&EvidenceOp::ReadLens {
                lens: "seasonal:2026:fall".into()
            })
            .is_ok()
        );
        for bad in ["", "Trending", "../x", &"x".repeat(65)] {
            assert!(
                validate_op(&EvidenceOp::ReadLens { lens: bad.into() }).is_err(),
                "{bad}"
            );
        }
        assert!(
            validate_op(&EvidenceOp::Search {
                query: " ".into(),
                kind: None
            })
            .is_err()
        );
        assert!(
            validate_op(&EvidenceOp::Search {
                query: "x".repeat(513),
                kind: None
            })
            .is_err()
        );
    }

    #[test]
    fn alias_kinds_include_kindless_namespaces() {
        let assertion = |namespace: &str, kind: &str| e2::AliasAssertion {
            namespace: namespace.into(),
            kind: kind.into(),
            id: "Q1".into(),
            span: None,
            confidence: 0.9,
        };
        let wikidata =
            alias(assertion("wikidata", "Work")).expect("a kindless namespace's ids are works");
        assert_eq!((wikidata.kind.as_str(), wikidata.confidence), ("work", 0.9));
        for kind in ["movie", "tv", "anime"] {
            assert!(alias(assertion("tmdb", kind)).is_some(), "{kind}");
        }
        assert!(
            alias(assertion("tmdb", "person")).is_none(),
            "people are not work aliases"
        );
    }
}
