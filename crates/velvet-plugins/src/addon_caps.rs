//! Custom addon manifest capabilities (Foundation 3B, Part B): which
//! `(type, id)` pairs an addon's `stream` and `subtitles` resources accept,
//! the candidate pairs a [`ScrapeTarget`] offers, and a stale-while-revalidate
//! cache that keeps manifest fetches off the warm scrape path.
//!
//! Matching follows Stremio core, with one deliberate narrowing:
//! - a resource keeps up to [`MAX_RULES`] *clauses* (`types`, `idPrefixes`),
//!   one per `resources` entry after inheriting omitted fields from the
//!   top level; a pair matches only if **one** clause accepts both its type
//!   and its id, so `[{movie, tt}, {anime, kitsu:}]` never admits
//!   `(anime, tt…)`;
//! - a declared `types` list must contain the requested type; an id must
//!   `starts_with` one prefix; an explicit `idPrefixes: []` matches nothing;
//! - **narrowing:** with no `idPrefixes` anywhere, Stremio treats the
//!   resource as unrestricted. Velvet falls back to `["tt"]` instead (as for
//!   a malformed list), so an addon is only ever sent the ids it has been
//!   sent since custom addons shipped, unless its manifest says otherwise.
//!
//! Cache rules (see [`CapsCache`]): positive entries live 6 h and are kept
//! through failed refreshes; a failure with no good entry means "tt-only"
//! for 5 min; one detached fetch per entry at a time; entries exist only for
//! currently configured addons, and a late fetch never repopulates an addon
//! that was removed or changed (generation guard).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use tokio::sync::watch;
use velvet_proto::MediaKind;

use crate::ScrapeTarget;
use crate::addons::{
    AddonError, LenientStr, ManifestProbe, NetworkScope, StremioAddon, StremioTarget, drain_map,
    drain_seq, fetch_manifest, lenient_visitor, stremio_target,
};
use crate::transport::HttpTransport;

/// Clauses kept per resource (extra `resources` entries are ignored).
pub(crate) const MAX_RULES: usize = 16;
/// Prefixes kept per `idPrefixes` list.
pub(crate) const MAX_PREFIXES: usize = 16;
/// Types kept per `types` list.
pub(crate) const MAX_TYPES: usize = 16;
/// A prefix or type is 1..=32 visible ASCII bytes.
const MAX_TOKEN_BYTES: usize = 32;
/// Positive manifest answers are reused this long, then refreshed in the
/// background while still being used.
pub(crate) const CAPS_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// A failed fetch is not retried for this long (with no good entry, the
/// addon is treated as "tt-only" meanwhile).
pub(crate) const FAILURE_TTL: Duration = Duration::from_secs(5 * 60);
/// Longest a non-IMDb target waits for a cold manifest.
pub(crate) const MAX_COLD_WAIT: Duration = Duration::from_millis(1_500);

/// How long a lookup with no caps may wait for the manifest: at most
/// [`MAX_COLD_WAIT`] and a third of the addon's own budget, so the rest of
/// its deadline goes to the scrape itself.
pub(crate) fn cold_wait(addon_timeout: Duration) -> Duration {
    MAX_COLD_WAIT.min(addon_timeout / 3)
}

// ---------------------------------------------------------------------------
// Capabilities and matching
// ---------------------------------------------------------------------------

/// An `idPrefixes` value after decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prefixes {
    /// No `idPrefixes` in the entry or at the top level.
    Omitted,
    /// The valid prefixes of a list (an explicit `[]` stays empty).
    List(Vec<String>),
    /// Not a list, or a list without one valid prefix.
    Malformed,
}

impl Prefixes {
    /// `Omitted` and `Malformed` accept `tt` ids only; a list accepts ids
    /// starting with one of its prefixes (none for `[]`).
    pub(crate) fn accepts(&self, id: &str) -> bool {
        match self {
            Self::Omitted | Self::Malformed => id.starts_with("tt"),
            Self::List(prefixes) => prefixes.iter().any(|p| id.starts_with(p.as_str())),
        }
    }
}

/// One clause of a resource: `types` (`None` = any type) and prefixes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResourceRule {
    pub(crate) types: Option<Vec<String>>,
    pub(crate) prefixes: Prefixes,
}

impl ResourceRule {
    pub(crate) fn accepts(&self, kind: &str, id: &str) -> bool {
        self.types
            .as_ref()
            .is_none_or(|types| types.iter().any(|t| t == kind))
            && self.prefixes.accepts(id)
    }
}

/// The clauses of one resource (at most [`MAX_RULES`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResourceCaps {
    pub(crate) rules: Vec<ResourceRule>,
}

impl ResourceCaps {
    /// True when one clause accepts both `kind` and `id`.
    pub(crate) fn accepts(&self, kind: &str, id: &str) -> bool {
        self.rules.iter().any(|rule| rule.accepts(kind, id))
    }
}

/// What a manifest offers. `None` means the resource is not offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManifestCaps {
    pub(crate) stream: Option<ResourceCaps>,
    pub(crate) subtitles: Option<ResourceCaps>,
}

/// Whether an addon with `caps` (`None` = unknown: cold or failed) takes
/// `pair` for streams. Unknown caps mean "tt-only", which is exactly how
/// every addon was queried before manifests were read.
pub(crate) fn accepts_stream(caps: Option<&ManifestCaps>, pair: &StremioTarget) -> bool {
    match caps {
        None => pair.id.starts_with("tt"),
        Some(caps) => caps
            .stream
            .as_ref()
            .is_some_and(|rules| rules.accepts(pair.kind, &pair.id)),
    }
}

/// Whether an addon takes `pair` for subtitles. Subtitles need positive
/// evidence: an addon whose manifest is unknown is never sent `/subtitles/`.
pub(crate) fn accepts_subtitles(caps: Option<&ManifestCaps>, pair: &StremioTarget) -> bool {
    caps.and_then(|caps| caps.subtitles.as_ref())
        .is_some_and(|rules| rules.accepts(pair.kind, &pair.id))
}

// ---------------------------------------------------------------------------
// Bounded manifest decoding (inheritance is resolved after the object ends)
// ---------------------------------------------------------------------------

fn valid_token(token: &str) -> bool {
    (1..=MAX_TOKEN_BYTES).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
}

/// One list element that may be a prefix or type: `Some` only for a valid
/// token; anything else (wrong type, too long, invisible bytes) is `None`.
struct WireToken(Option<String>);

impl<'de> Deserialize<'de> for WireToken {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<String>;
            lenient_visitor!(Option<String>);
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Option<String>, E> {
                Ok(valid_token(v).then(|| v.to_string()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Option<String>, E> {
                Ok(valid_token(&v).then_some(v))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Option<String>, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Option<String>, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Option<String>, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Option<String>, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Option<String>, A::Error> {
                drain_map(map).map(|_| None)
            }
        }
        d.deserialize_any(V).map(WireToken)
    }
}

/// Up to `max` distinct valid tokens of a list, plus how many elements it had.
fn collect_tokens<'de, A: SeqAccess<'de>>(
    mut seq: A,
    max: usize,
) -> Result<(Vec<String>, usize), A::Error> {
    let mut tokens: Vec<String> = Vec::new();
    let mut elements = 0usize;
    loop {
        if tokens.len() >= max {
            if seq.next_element::<IgnoredAny>()?.is_none() {
                break;
            }
        } else {
            match seq.next_element::<WireToken>()? {
                None => break,
                Some(WireToken(Some(token))) if !tokens.contains(&token) => tokens.push(token),
                Some(_) => {}
            }
        }
        elements += 1;
    }
    Ok((tokens, elements))
}

/// A `types` value: `Some(list)` for a list (an explicit `[]` stays empty);
/// `None` (no restriction, so an entry inherits) for `null`, a wrong type,
/// or a non-empty list without one valid type.
pub(crate) struct WireTypes(pub(crate) Option<Vec<String>>);

impl<'de> Deserialize<'de> for WireTypes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<Vec<String>>;
            lenient_visitor!(Option<Vec<String>>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                let (types, elements) = collect_tokens(seq, MAX_TYPES)?;
                Ok((elements == 0 || !types.is_empty()).then_some(types))
            }
        }
        d.deserialize_any(V).map(WireTypes)
    }
}

/// An `idPrefixes` value: `None` when `null` (absent: inherit / omitted),
/// `List` for a list (`[]` stays empty), `Malformed` for anything else or a
/// non-empty list without one valid prefix.
pub(crate) struct WirePrefixes(pub(crate) Option<Prefixes>);

impl<'de> Deserialize<'de> for WirePrefixes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<Prefixes>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Some(Prefixes::Malformed))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Some(Prefixes::Malformed))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Some(Prefixes::Malformed))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Some(Prefixes::Malformed))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Some(Prefixes::Malformed))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| Some(Prefixes::Malformed))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                let (prefixes, elements) = collect_tokens(seq, MAX_PREFIXES)?;
                Ok(Some(if elements > 0 && prefixes.is_empty() {
                    Prefixes::Malformed
                } else {
                    Prefixes::List(prefixes)
                }))
            }
        }
        d.deserialize_any(V).map(WirePrefixes)
    }
}

/// A resource entry's own fields, before inheritance (`None` = inherit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WireRule {
    types: Option<Vec<String>>,
    prefixes: Option<Prefixes>,
}

#[derive(Clone, Copy)]
enum Resource {
    Stream,
    Subtitles,
}

fn resource(name: &str) -> Option<Resource> {
    match name {
        "stream" => Some(Resource::Stream),
        "subtitles" => Some(Resource::Subtitles),
        _ => None,
    }
}

/// One `resources` element: a resource name (inherits both fields) or an
/// object with `name` and optional `types` / `idPrefixes`. Other resources
/// and other shapes are `None`.
struct WireEntry(Option<(Resource, WireRule)>);

impl<'de> Deserialize<'de> for WireEntry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<(Resource, WireRule)>;
            lenient_visitor!(Option<(Resource, WireRule)>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(resource(v).map(|r| {
                    (
                        r,
                        WireRule {
                            types: None,
                            prefixes: None,
                        },
                    )
                }))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = None;
                let mut rule = WireRule {
                    types: None,
                    prefixes: None,
                };
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => name = map.next_value::<LenientStr>()?.0,
                        "types" => rule.types = map.next_value::<WireTypes>()?.0,
                        "idPrefixes" => rule.prefixes = map.next_value::<WirePrefixes>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(name.as_deref().and_then(resource).map(|r| (r, rule)))
            }
        }
        d.deserialize_any(V).map(WireEntry)
    }
}

/// The `stream` and `subtitles` entries of `resources`, before inheritance.
/// `Some` once the resource appears (even with every clause past the cap).
#[derive(Debug, Default)]
pub(crate) struct WireResources {
    pub(crate) stream: Option<Vec<WireRule>>,
    pub(crate) subtitles: Option<Vec<WireRule>>,
}

impl WireResources {
    /// Resolve inheritance: an entry's own `types` / `idPrefixes` win, absent
    /// ones take the top-level value; no `idPrefixes` anywhere is `Omitted`.
    pub(crate) fn resolve(
        &self,
        top_types: Option<&[String]>,
        top_prefixes: Option<&Prefixes>,
    ) -> ManifestCaps {
        let resolve = |entries: &Option<Vec<WireRule>>| {
            entries.as_ref().map(|entries| {
                let mut rules: Vec<ResourceRule> = Vec::with_capacity(entries.len());
                for entry in entries {
                    let rule = ResourceRule {
                        types: entry
                            .types
                            .clone()
                            .or_else(|| top_types.map(<[String]>::to_vec)),
                        prefixes: entry
                            .prefixes
                            .clone()
                            .or_else(|| top_prefixes.cloned())
                            .unwrap_or(Prefixes::Omitted),
                    };
                    if !rules.contains(&rule) {
                        rules.push(rule);
                    }
                }
                ResourceCaps { rules }
            })
        };
        ManifestCaps {
            stream: resolve(&self.stream),
            subtitles: resolve(&self.subtitles),
        }
    }
}

/// `resources`: `Some` for an array (bounded to [`MAX_RULES`] distinct
/// clauses per resource), `None` for anything else.
pub(crate) struct MaybeResources(pub(crate) Option<WireResources>);

impl<'de> Deserialize<'de> for MaybeResources {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<WireResources>;
            lenient_visitor!(Option<WireResources>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = WireResources::default();
                while let Some(WireEntry(entry)) = seq.next_element()? {
                    let Some((resource, rule)) = entry else {
                        continue;
                    };
                    let rules = match resource {
                        Resource::Stream => out.stream.get_or_insert_with(Vec::new),
                        Resource::Subtitles => out.subtitles.get_or_insert_with(Vec::new),
                    };
                    if rules.len() < MAX_RULES && !rules.contains(&rule) {
                        rules.push(rule);
                    }
                }
                Ok(Some(out))
            }
        }
        d.deserialize_any(V).map(MaybeResources)
    }
}

// ---------------------------------------------------------------------------
// Candidate (type, id) pairs
// ---------------------------------------------------------------------------

/// One `(type, id)` an addon may be asked for, and whether it names an
/// episode (episode size semantics).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) target: StremioTarget,
    pub(crate) episode: bool,
}

/// A target's candidate pairs in preference order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Candidates {
    pub(crate) pairs: Vec<Candidate>,
    /// The first pair is the IMDb one (the warm path: never waits).
    pub(crate) imdb: bool,
    /// Some pair uses an anime id (worth learning a cold manifest for).
    pub(crate) anime: bool,
}

impl Candidates {
    /// The first pair the addon's stream resource accepts.
    pub(crate) fn for_streams(&self, caps: Option<&ManifestCaps>) -> Option<&Candidate> {
        self.pairs
            .iter()
            .find(|pair| accepts_stream(caps, &pair.target))
    }

    /// The first pair the addon's subtitles resource accepts.
    pub(crate) fn for_subtitles(&self, caps: Option<&ManifestCaps>) -> Option<&Candidate> {
        self.pairs
            .iter()
            .find(|pair| accepts_subtitles(caps, &pair.target))
    }

    /// How a scrape treats an addon whose manifest is not cached: an IMDb
    /// target never waits (`tt` now, plus a background fetch whenever another
    /// id — anime or TMDb — might suit the addon better, so a `tmdb:`-only
    /// addon is learned without an admin probe); only a target whose sole id
    /// is IMDb never fetches. Any other target waits briefly.
    pub(crate) fn cold_policy(&self, addon_timeout: Duration) -> Cold {
        match (self.imdb, self.pairs.len() > 1) {
            (true, false) => Cold::Fallback,
            (true, true) => Cold::Refresh,
            (false, _) => Cold::Wait(cold_wait(addon_timeout)),
        }
    }
}

/// Candidate pairs for `target`, in order:
/// 1. `tt…` (`movie`) or `tt…:S:E` (`series`) in provider coordinates;
/// 2. per anime namespace (`kitsu`, `anilist`, `mal`, `anidb`): for an
///    episode `("series", "<ns>:<id>:<ep>")` then `("anime", …)` with the
///    work-relative episode (never a bare id: without a relative episode the
///    namespace is skipped); for a movie `("movie", "<ns>:<id>")` then
///    `("anime", …)`;
/// 3. `tmdb:<id>:S:E` (`series`) or `tmdb:<id>` (`movie`).
///
/// Every id component is digits or `tt` + digits. `NeedsEpisode` when ids
/// exist but an episode is missing, `MissingId` when there is no id at all.
pub(crate) fn candidates(target: &ScrapeTarget) -> Result<Candidates, AddonError> {
    let mut out = Candidates::default();
    let mut has_id = false;
    let provider_episode = target.provider_episode();
    let movie = provider_episode.is_none() && target.kind == MediaKind::Movie;
    match stremio_target(
        target.ids.imdb.as_deref(),
        target.kind,
        target.season,
        target.episode,
    ) {
        Ok(pair) => {
            let episode = pair.kind == "series";
            out.pairs.push(Candidate {
                target: pair,
                episode,
            });
            out.imdb = true;
            has_id = true;
        }
        Err(AddonError::NeedsEpisode) => has_id = true,
        Err(_) => {}
    }
    let anime = &target.anime;
    for (namespace, id) in [
        ("kitsu", anime.kitsu),
        ("anilist", anime.anilist),
        ("mal", anime.mal),
        ("anidb", anime.anidb),
    ] {
        let Some(id) = id.filter(|id| *id > 0) else {
            continue;
        };
        has_id = true;
        if movie {
            for kind in ["movie", "anime"] {
                out.pairs.push(Candidate {
                    target: StremioTarget {
                        kind,
                        id: format!("{namespace}:{id}"),
                    },
                    episode: false,
                });
            }
            out.anime = true;
        } else if let Some(episode) = target.relative_episode.filter(|ep| *ep > 0) {
            for kind in ["series", "anime"] {
                let pair = StremioTarget {
                    kind,
                    id: format!("{namespace}:{id}:{episode}"),
                };
                out.pairs.push(Candidate {
                    target: pair,
                    episode: true,
                });
            }
            out.anime = true;
        }
    }
    if let Some(tmdb) = target.ids.tmdb.filter(|id| *id > 0) {
        has_id = true;
        // TMDb's own numbering, never coordinates remapped for IMDb.
        match target.tmdb_coordinates() {
            Some((season, episode)) => out.pairs.push(Candidate {
                target: StremioTarget {
                    kind: "series",
                    id: format!("tmdb:{tmdb}:{season}:{episode}"),
                },
                episode: true,
            }),
            None if movie => out.pairs.push(Candidate {
                target: StremioTarget {
                    kind: "movie",
                    id: format!("tmdb:{tmdb}"),
                },
                episode: false,
            }),
            None => {}
        }
    }
    match (out.pairs.is_empty(), has_id) {
        (false, _) => Ok(out),
        (true, true) => Err(AddonError::NeedsEpisode),
        (true, false) => Err(AddonError::MissingId),
    }
}

// ---------------------------------------------------------------------------
// Stale-while-revalidate cache
// ---------------------------------------------------------------------------

/// A configured addon as one cache entry: id, normalized (secret) base URL
/// and network scope. `Debug` prints the id only.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct CapsKey {
    id: String,
    base: String,
    scope: NetworkScope,
}

impl std::fmt::Debug for CapsKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapsKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl CapsKey {
    pub(crate) fn of(addon: &StremioAddon) -> Self {
        Self {
            id: addon.id.clone(),
            base: addon.url.secret_str().to_string(),
            scope: addon.scope,
        }
    }
}

/// How a lookup treats an addon without usable caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cold {
    /// Use the "tt-only" fallback; start no fetch for an addon nothing has
    /// cached yet (a plain IMDb scrape asks exactly what it always asked).
    Fallback,
    /// Use the fallback now and fetch the manifest in the background.
    Refresh,
    /// Fetch the manifest and wait up to this long for it.
    Wait(Duration),
}

type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;
type FetchResult = Result<ManifestCaps, AddonError>;

struct Slot {
    /// Generation: a fetch only publishes into the slot it started for.
    epoch: u64,
    good: Option<(Arc<ManifestCaps>, Instant)>,
    failed_at: Option<Instant>,
    /// Closed (sender dropped) when the in-flight background fetch ends.
    refreshing: Option<watch::Receiver<()>>,
}

#[derive(Default)]
struct CacheState {
    /// Keys of the addons configured right now.
    live: HashSet<CapsKey>,
    slots: HashMap<CapsKey, Slot>,
    next_epoch: u64,
}

impl CacheState {
    fn slot(&mut self, key: &CapsKey) -> &mut Slot {
        if !self.slots.contains_key(key) {
            self.next_epoch += 1;
            let slot = Slot {
                epoch: self.next_epoch,
                good: None,
                failed_at: None,
                refreshing: None,
            };
            self.slots.insert(key.clone(), slot);
        }
        self.slots.get_mut(key).expect("slot was just inserted")
    }
}

/// Manifest capabilities of the configured addons. Holds at most one entry
/// per configured addon (≤ [`crate::MAX_ADDONS`]), each a few KiB at most.
pub(crate) struct CapsCache {
    state: Mutex<CacheState>,
    clock: Clock,
}

impl std::fmt::Debug for CapsCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapsCache").finish_non_exhaustive()
    }
}

impl CapsCache {
    pub(crate) fn new() -> Self {
        Self::with_clock(Arc::new(Instant::now))
    }

    pub(crate) fn with_clock(clock: Clock) -> Self {
        Self {
            state: Mutex::default(),
            clock,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Make `live` the configured set: entries of removed or changed addons
    /// are dropped, so their in-flight fetches can never publish again.
    pub(crate) fn retain(&self, live: impl IntoIterator<Item = CapsKey>) {
        let mut state = self.lock();
        state.live = live.into_iter().collect();
        let CacheState { live, slots, .. } = &mut *state;
        slots.retain(|key, _| live.contains(key));
    }

    /// Caps for `key`, refreshing per the cache rules:
    /// - fresh positive caps are returned as they are;
    /// - stale positive caps are returned and refreshed in the background;
    /// - with no positive caps, `cold` decides between the fallback (`None`),
    ///   a background fetch, or a bounded wait for one;
    /// - a failure within [`FAILURE_TTL`] is not retried.
    ///
    /// Fetches run on a detached task: dropping this future (a caller's
    /// timeout) never cancels a fetch other callers wait for.
    pub(crate) async fn caps<F>(
        self: &Arc<Self>,
        key: &CapsKey,
        cold: Cold,
        fetch: F,
    ) -> Option<Arc<ManifestCaps>>
    where
        F: FnOnce() -> BoxFuture<'static, FetchResult>,
    {
        let wait = {
            let mut state = self.lock();
            if !state.live.contains(key)
                || (cold == Cold::Fallback && !state.slots.contains_key(key))
            {
                return None;
            }
            let now = (self.clock)();
            let slot = state.slot(key);
            let fresh = slot
                .good
                .as_ref()
                .is_some_and(|(_, at)| now.saturating_duration_since(*at) < CAPS_TTL);
            let failed_recently = slot
                .failed_at
                .is_some_and(|at| now.saturating_duration_since(at) < FAILURE_TTL);
            if !fresh && !failed_recently && slot.refreshing.is_none() {
                let (done, receiver) = watch::channel(());
                slot.refreshing = Some(receiver);
                let (cache, key, epoch, fetching) =
                    (self.clone(), key.clone(), slot.epoch, fetch());
                tokio::spawn(async move {
                    let result = fetching.await;
                    if let Err(err) = &result {
                        tracing::debug!(addon = %key.id, error = %err, "addon manifest refresh failed");
                    }
                    cache.publish(&key, epoch, result, true);
                    drop(done);
                });
            }
            if let Some((caps, _)) = &slot.good {
                return Some(caps.clone());
            }
            match (cold, failed_recently) {
                (Cold::Wait(limit), false) => {
                    slot.refreshing.clone().map(|receiver| (receiver, limit))
                }
                _ => None,
            }
        };
        let (mut receiver, limit) = wait?;
        // `changed` returns as soon as the fetch task drops its sender.
        let _ = tokio::time::timeout(limit, receiver.changed()).await;
        self.peek(key)
    }

    /// Positive caps for `key` without refreshing anything.
    pub(crate) fn peek(&self, key: &CapsKey) -> Option<Arc<ManifestCaps>> {
        let state = self.lock();
        state
            .slots
            .get(key)
            .and_then(|slot| slot.good.as_ref().map(|(caps, _)| caps.clone()))
    }

    /// Start a probe of a configured addon: the generation its result may
    /// publish into (`None` when the addon is no longer configured).
    pub(crate) fn begin(&self, key: &CapsKey) -> Option<u64> {
        let mut state = self.lock();
        state.live.contains(key).then(|| state.slot(key).epoch)
    }

    /// Publish a fetch result into `key`'s slot if it is still the same
    /// generation: a success replaces the caps, a failure keeps the last
    /// good caps and only records the time.
    pub(crate) fn publish(&self, key: &CapsKey, epoch: u64, result: FetchResult, background: bool) {
        let now = (self.clock)();
        let mut state = self.lock();
        let Some(slot) = state.slots.get_mut(key).filter(|slot| slot.epoch == epoch) else {
            return;
        };
        if background {
            slot.refreshing = None;
        }
        match result {
            Ok(caps) => {
                slot.good = Some((Arc::new(caps), now));
                slot.failed_at = None;
            }
            Err(_) => slot.failed_at = Some(now),
        }
    }
}

/// The detached manifest fetch for `addon`, for [`CapsCache::caps`].
pub(crate) fn manifest_fetch(
    addon: Arc<StremioAddon>,
    transport: Arc<dyn HttpTransport>,
) -> impl FnOnce() -> BoxFuture<'static, FetchResult> {
    move || {
        Box::pin(async move {
            fetch_manifest(transport.as_ref(), &addon.url, addon.scope)
                .await?
                .caps
                .ok_or(AddonError::NotStremioAddon)
        })
    }
}

/// Caps for a configured addon under `cold` (see [`CapsCache::caps`]).
pub(crate) async fn caps_for(
    cache: &Arc<CapsCache>,
    addon: &Arc<StremioAddon>,
    transport: &Arc<dyn HttpTransport>,
    cold: Cold,
) -> Option<Arc<ManifestCaps>> {
    cache
        .caps(
            &CapsKey::of(addon),
            cold,
            manifest_fetch(addon.clone(), transport.clone()),
        )
        .await
}

/// Probe a configured addon's manifest and publish what it says into the
/// cache (configured probes are the only probes that write).
pub(crate) async fn probe_configured(
    cache: &CapsCache,
    addon: &StremioAddon,
    transport: &dyn HttpTransport,
) -> Result<ManifestProbe, AddonError> {
    let key = CapsKey::of(addon);
    let epoch = cache.begin(&key);
    let fetched = fetch_manifest(transport, &addon.url, addon.scope).await;
    if let Some(epoch) = epoch {
        let caps = match &fetched {
            Ok(manifest) => manifest.caps.clone().ok_or(AddonError::NotStremioAddon),
            Err(err) => Err(*err),
        };
        cache.publish(&key, epoch, caps, false);
    }
    fetched?.usable()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AnimeIds;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use velvet_proto::ExternalIds;

    fn manifest(json: &str) -> Option<ManifestCaps> {
        serde_json::from_str::<crate::addons::WireManifest>(json)
            .unwrap()
            .caps()
    }

    fn caps(json: &str) -> ManifestCaps {
        manifest(json).expect("a resources array")
    }

    fn pair(kind: &'static str, id: &str) -> StremioTarget {
        StremioTarget {
            kind,
            id: id.to_string(),
        }
    }

    fn stream_accepts(caps: &ManifestCaps, kind: &'static str, id: &str) -> bool {
        accepts_stream(Some(caps), &pair(kind, id))
    }

    #[test]
    fn inheritance_is_resolved_after_the_object_in_any_key_order() {
        let orders = [
            r#"{"types":["movie","series"],"idPrefixes":["tt","kitsu"],"resources":["stream"]}"#,
            r#"{"resources":["stream"],"idPrefixes":["tt","kitsu"],"types":["movie","series"]}"#,
            r#"{"idPrefixes":["tt","kitsu"],"resources":["stream"],"types":["movie","series"]}"#,
        ];
        for json in orders {
            let c = caps(json);
            let rule = &c.stream.as_ref().unwrap().rules;
            assert_eq!(rule.len(), 1, "{json}");
            assert_eq!(
                rule[0].types.as_deref(),
                Some(&["movie".to_string(), "series".to_string()][..]),
                "{json}"
            );
            assert_eq!(
                rule[0].prefixes,
                Prefixes::List(vec!["tt".into(), "kitsu".into()]),
                "{json}"
            );
            assert!(c.subtitles.is_none());
        }
        // A long-form entry's own fields win; absent ones inherit.
        let c = caps(
            r#"{"resources":[{"name":"stream","idPrefixes":["kitsu:"]},{"types":["movie"],"name":"subtitles"}],
                "types":["series","anime"],"idPrefixes":["tt"]}"#,
        );
        let stream = &c.stream.unwrap().rules[0];
        assert_eq!(
            (stream.types.clone(), stream.prefixes.clone()),
            (
                Some(vec!["series".into(), "anime".into()]),
                Prefixes::List(vec!["kitsu:".into()])
            )
        );
        let subs = &c.subtitles.unwrap().rules[0];
        assert_eq!(
            (subs.types.clone(), subs.prefixes.clone()),
            (
                Some(vec!["movie".into()]),
                Prefixes::List(vec!["tt".into()])
            )
        );
    }

    #[test]
    fn clauses_never_union_types_and_prefixes_across_entries() {
        let c = caps(
            r#"{"resources":[{"name":"stream","types":["movie"],"idPrefixes":["tt"]},
                {"name":"stream","types":["anime"],"idPrefixes":["kitsu:"]}],"types":["movie","anime"]}"#,
        );
        assert!(stream_accepts(&c, "movie", "tt0133093"));
        assert!(stream_accepts(&c, "anime", "kitsu:7442:6"));
        assert!(
            !stream_accepts(&c, "anime", "tt0133093"),
            "no single clause admits (anime, tt)"
        );
        assert!(!stream_accepts(&c, "movie", "kitsu:7442"));
        assert!(
            !stream_accepts(&c, "series", "tt0944947:1:2"),
            "series is in no clause"
        );
        // A string entry plus a long-form one: two clauses.
        let c = caps(
            r#"{"resources":["stream",{"name":"stream","idPrefixes":["mal:"]}],"types":["series"]}"#,
        );
        assert_eq!(c.stream.as_ref().unwrap().rules.len(), 2);
        assert!(stream_accepts(&c, "series", "tt1:1:1") && stream_accepts(&c, "series", "mal:5:1"));
        assert!(!stream_accepts(&c, "movie", "tt1"));
    }

    #[test]
    fn empty_omitted_and_malformed_prefixes_and_types() {
        let empty = caps(r#"{"resources":["stream"],"idPrefixes":[]}"#);
        assert_eq!(
            empty.stream.as_ref().unwrap().rules[0].prefixes,
            Prefixes::List(vec![])
        );
        assert!(
            !stream_accepts(&empty, "movie", "tt0133093"),
            "an explicit [] matches nothing (Stremio core)"
        );
        let omitted = caps(r#"{"resources":["stream"]}"#);
        assert_eq!(
            omitted.stream.as_ref().unwrap().rules[0].prefixes,
            Prefixes::Omitted
        );
        assert!(stream_accepts(&omitted, "movie", "tt0133093"));
        assert!(
            !stream_accepts(&omitted, "series", "kitsu:1:1"),
            "omitted narrows to tt (Stremio: unrestricted)"
        );
        for malformed in [
            r#""tt""#,
            "7",
            "{}",
            "true",
            r#"[5, "", "x y", "0123456789abcdef0123456789abcdef0"]"#,
        ] {
            let c = caps(&format!(
                r#"{{"resources":["stream"],"idPrefixes":{malformed}}}"#
            ));
            assert_eq!(
                c.stream.as_ref().unwrap().rules[0].prefixes,
                Prefixes::Malformed,
                "{malformed}"
            );
            assert!(
                stream_accepts(&c, "movie", "tt1") && !stream_accepts(&c, "movie", "kitsu:1"),
                "{malformed}"
            );
        }
        // null is absent (inherits), invalid elements are dropped, duplicates merge.
        let c = caps(
            r#"{"resources":[{"name":"stream","idPrefixes":null}],"idPrefixes":["kitsu",7,"kitsu","tt"]}"#,
        );
        assert_eq!(
            c.stream.unwrap().rules[0].prefixes,
            Prefixes::List(vec!["kitsu".into(), "tt".into()])
        );
        // Types: [] matches nothing, malformed / null mean no restriction.
        assert!(!stream_accepts(
            &caps(r#"{"resources":["stream"],"types":[]}"#),
            "movie",
            "tt1"
        ));
        for open in [r#""movie""#, "null", "[1, 2]", "{}"] {
            let c = caps(&format!(r#"{{"resources":["stream"],"types":{open}}}"#));
            assert_eq!(c.stream.as_ref().unwrap().rules[0].types, None, "{open}");
        }
    }

    #[test]
    fn resources_accept_strings_and_objects_only_and_are_bounded() {
        let c = caps(r#"{"resources":["catalog",{"name":["stream"]},5,null,{"name":"meta"}]}"#);
        assert_eq!((c.stream, c.subtitles), (None, None));
        let c = caps(r#"{"resources":["subtitles"]}"#);
        assert!(c.stream.is_none() && c.subtitles.is_some());
        // Last `resources` wins; a non-array is no resources at all.
        assert!(manifest(r#"{"resources":["stream"],"resources":"stream"}"#).is_none());
        // Hundreds of distinct entries keep at most MAX_RULES clauses, each
        // with at most MAX_PREFIXES / MAX_TYPES tokens.
        let entries: Vec<String> = (0..500)
            .map(|i| {
                let prefixes: Vec<String> = (0..100).map(|p| format!("\"p{i}-{p}\"")).collect();
                let types: Vec<String> = (0..100).map(|t| format!("\"t{t}\"")).collect();
                format!(
                    r#"{{"name":"stream","idPrefixes":[{}],"types":[{}]}}"#,
                    prefixes.join(","),
                    types.join(",")
                )
            })
            .collect();
        let c = caps(&format!(r#"{{"resources":[{}]}}"#, entries.join(",")));
        let rules = c.stream.unwrap().rules;
        assert_eq!(rules.len(), MAX_RULES);
        assert!(
            rules
                .iter()
                .all(|r| matches!(&r.prefixes, Prefixes::List(l) if l.len() == MAX_PREFIXES))
        );
        assert!(
            rules
                .iter()
                .all(|r| r.types.as_ref().is_some_and(|t| t.len() == MAX_TYPES))
        );
        // Repeated identical entries collapse into one clause.
        let c = caps(&format!(
            r#"{{"resources":[{}]}}"#,
            vec![r#""stream""#; 1000].join(",")
        ));
        assert_eq!(c.stream.unwrap().rules.len(), 1);
    }

    fn target(
        imdb: Option<&str>,
        kind: MediaKind,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> ScrapeTarget {
        let ids = ExternalIds {
            tmdb: Some(1429),
            imdb: imdb.map(str::to_string),
            trakt: None,
        };
        ScrapeTarget::new(&ids, kind, "x", None, season, episode)
    }

    fn ids(c: &Candidates) -> Vec<String> {
        c.pairs
            .iter()
            .map(|p| format!("{}/{}", p.target.kind, p.target.id))
            .collect()
    }

    #[test]
    fn candidates_prefer_tt_then_anime_ids_then_tmdb() {
        let mut t = target(Some("tt2560140"), MediaKind::Anime, Some(1), Some(30));
        t.anime = AnimeIds {
            kitsu: Some(7442),
            anilist: Some(16498),
            mal: None,
            anidb: Some(9541),
            tvdb: Some(267440),
        };
        t.relative_episode = Some(6);
        let c = candidates(&t).unwrap();
        assert_eq!(
            ids(&c),
            [
                "series/tt2560140:1:30",
                "series/kitsu:7442:6",
                "anime/kitsu:7442:6",
                "series/anilist:16498:6",
                "anime/anilist:16498:6",
                "series/anidb:9541:6",
                "anime/anidb:9541:6",
                "series/tmdb:1429:1:30",
            ]
        );
        assert!(c.imdb && c.anime && c.pairs.iter().all(|p| p.episode));
        assert_eq!(c.cold_policy(Duration::from_secs(5)), Cold::Refresh);

        // Without IMDb, kitsu leads and the target waits (briefly) for caps.
        t.ids.imdb = None;
        let c = candidates(&t).unwrap();
        assert_eq!(ids(&c)[0], "series/kitsu:7442:6");
        assert_eq!(
            c.cold_policy(Duration::from_secs(6)),
            Cold::Wait(Duration::from_millis(1_500))
        );
        assert_eq!(
            c.cold_policy(Duration::from_millis(900)),
            Cold::Wait(Duration::from_millis(300))
        );

        // An episode request never emits a bare anime id.
        t.relative_episode = None;
        assert_eq!(ids(&candidates(&t).unwrap()), ["series/tmdb:1429:1:30"]);
        t.ids.tmdb = None;
        assert_eq!(
            candidates(&t),
            Err(AddonError::NeedsEpisode),
            "ids exist, but no episode in their numbering"
        );

        // Coordinates remapped for IMDb stay with the `tt` id; the TMDb id
        // keeps TMDb's own numbering.
        let mut remapped = target(Some("tt2560140"), MediaKind::Anime, Some(2), Some(5));
        remapped.tmdb_episode = Some((1, 30));
        assert_eq!(
            ids(&candidates(&remapped).unwrap()),
            ["series/tt2560140:2:5", "series/tmdb:1429:1:30"]
        );

        // Anime films: movie, then anime, with no episode part.
        let mut film = target(None, MediaKind::Movie, None, None);
        film.anime.mal = Some(28851);
        assert_eq!(
            ids(&candidates(&film).unwrap()),
            ["movie/mal:28851", "anime/mal:28851", "movie/tmdb:1429"]
        );
    }

    #[test]
    fn candidates_keep_the_imdb_fast_path_and_reject_bad_ids() {
        let c = candidates(&target(Some("tt0133093"), MediaKind::Movie, None, None)).unwrap();
        assert_eq!(ids(&c), ["movie/tt0133093", "movie/tmdb:1429"]);
        assert_eq!(
            c.cold_policy(Duration::from_secs(5)),
            Cold::Refresh,
            "IMDb targets never wait; a TMDb id is learned for"
        );
        let mut imdb_only = target(Some("tt0133093"), MediaKind::Movie, None, None);
        imdb_only.ids.tmdb = None;
        let c = candidates(&imdb_only).unwrap();
        assert_eq!(
            c.cold_policy(Duration::from_secs(5)),
            Cold::Fallback,
            "a sole IMDb id never fetches or waits"
        );
        let mut bad = target(Some("tt1/../../admin"), MediaKind::Movie, None, None);
        bad.ids.tmdb = None;
        assert_eq!(candidates(&bad), Err(AddonError::MissingId));
        assert_eq!(
            candidates(&target(Some("tt1"), MediaKind::Series, None, None)),
            Err(AddonError::NeedsEpisode)
        );
        let mut zero = target(None, MediaKind::Movie, None, None);
        zero.ids.tmdb = Some(0);
        zero.anime.kitsu = Some(0);
        assert_eq!(
            candidates(&zero),
            Err(AddonError::MissingId),
            "zero ids are not ids"
        );
        for pair in candidates(&target(
            Some("tt0944947"),
            MediaKind::Series,
            Some(1),
            Some(2),
        ))
        .unwrap()
        .pairs
        {
            assert!(pair.target.id.split(':').all(|part| {
                part.bytes().all(|b| b.is_ascii_digit())
                    || part == "tmdb"
                    || part
                        .strip_prefix("tt")
                        .is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit()))
            }));
        }
    }

    #[test]
    fn unknown_caps_mean_tt_only_for_streams_and_nothing_for_subtitles() {
        let mut t = target(Some("tt2560140"), MediaKind::Anime, Some(1), Some(30));
        t.anime.kitsu = Some(7442);
        t.relative_episode = Some(6);
        let c = candidates(&t).unwrap();
        assert_eq!(c.for_streams(None).unwrap().target.id, "tt2560140:1:30");
        assert!(c.for_subtitles(None).is_none());
        let kitsu_only = caps(
            r#"{"resources":["stream","subtitles"],"types":["anime"],"idPrefixes":["kitsu:"]}"#,
        );
        assert_eq!(
            c.for_streams(Some(&kitsu_only)).unwrap().target,
            pair("anime", "kitsu:7442:6")
        );
        assert_eq!(
            c.for_subtitles(Some(&kitsu_only)).unwrap().target,
            pair("anime", "kitsu:7442:6")
        );
        let subtitles_only = caps(r#"{"resources":["subtitles"]}"#);
        assert!(
            c.for_streams(Some(&subtitles_only)).is_none(),
            "no stream resource: never scraped"
        );
    }

    // -- cache -------------------------------------------------------------

    struct TestClock {
        base: Instant,
        offset_ms: AtomicU64,
    }

    impl TestClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                base: Instant::now(),
                offset_ms: AtomicU64::new(0),
            })
        }
        fn advance(&self, by: Duration) {
            self.offset_ms
                .fetch_add(by.as_millis() as u64, Ordering::SeqCst);
        }
        fn now(&self) -> Instant {
            self.base + Duration::from_millis(self.offset_ms.load(Ordering::SeqCst))
        }
    }

    fn cache_with(clock: &Arc<TestClock>) -> Arc<CapsCache> {
        let clock = clock.clone();
        Arc::new(CapsCache::with_clock(Arc::new(move || clock.now())))
    }

    fn key(id: &str) -> CapsKey {
        CapsKey {
            id: id.into(),
            base: format!("https://{id}.example.com/SECRET"),
            scope: NetworkScope::Public,
        }
    }

    fn kitsu_caps() -> ManifestCaps {
        caps(r#"{"resources":["stream"],"idPrefixes":["kitsu"]}"#)
    }

    /// A fetch that counts calls and answers after `delay` with `result`.
    fn fetcher(
        calls: &Arc<AtomicUsize>,
        delay: Duration,
        result: FetchResult,
    ) -> impl FnOnce() -> BoxFuture<'static, FetchResult> + use<> {
        let calls = calls.clone();
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                result
            })
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    #[tokio::test]
    async fn stale_caps_are_served_while_revalidating_and_survive_failures() {
        let clock = TestClock::new();
        let cache = cache_with(&clock);
        let k = key("aio");
        cache.retain([k.clone()]);
        let calls = Arc::new(AtomicUsize::new(0));
        // Cold, waiting caller: gets the fetched caps.
        let got = cache
            .caps(
                &k,
                Cold::Wait(Duration::from_secs(1)),
                fetcher(&calls, Duration::ZERO, Ok(kitsu_caps())),
            )
            .await;
        assert_eq!(got.as_deref(), Some(&kitsu_caps()));
        // Fresh: no fetch.
        let got = cache
            .caps(
                &k,
                Cold::Fallback,
                fetcher(&calls, Duration::ZERO, Err(AddonError::Network)),
            )
            .await;
        assert!(got.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Stale: served immediately, refreshed in the background; the
        // refresh fails and the last good caps stay.
        clock.advance(CAPS_TTL + Duration::from_secs(1));
        let got = cache
            .caps(
                &k,
                Cold::Fallback,
                fetcher(&calls, Duration::ZERO, Err(AddonError::Network)),
            )
            .await;
        assert_eq!(
            got.as_deref(),
            Some(&kitsu_caps()),
            "stale caps are served while revalidating"
        );
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            cache.peek(&k).as_deref(),
            Some(&kitsu_caps()),
            "a failed refresh keeps the last good caps"
        );
        // The failure is not retried for FAILURE_TTL, then it is.
        cache
            .caps(
                &k,
                Cold::Fallback,
                fetcher(&calls, Duration::ZERO, Err(AddonError::Network)),
            )
            .await;
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        clock.advance(FAILURE_TTL);
        let fresh = caps(r#"{"resources":["stream"],"idPrefixes":["tt","kitsu"]}"#);
        cache
            .caps(
                &k,
                Cold::Fallback,
                fetcher(&calls, Duration::ZERO, Ok(fresh.clone())),
            )
            .await;
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(cache.peek(&k).as_deref(), Some(&fresh));
    }

    #[tokio::test]
    async fn failures_without_good_caps_mean_tt_only_for_five_minutes() {
        let clock = TestClock::new();
        let cache = cache_with(&clock);
        let k = key("down");
        cache.retain([k.clone()]);
        let calls = Arc::new(AtomicUsize::new(0));
        let wait = Cold::Wait(Duration::from_secs(1));
        assert!(
            cache
                .caps(
                    &k,
                    wait,
                    fetcher(&calls, Duration::ZERO, Err(AddonError::Status(404)))
                )
                .await
                .is_none()
        );
        // Within FAILURE_TTL: no fetch and no wait.
        let started = Instant::now();
        assert!(
            cache
                .caps(
                    &k,
                    wait,
                    fetcher(&calls, Duration::from_secs(5), Ok(kitsu_caps()))
                )
                .await
                .is_none()
        );
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        clock.advance(FAILURE_TTL + Duration::from_secs(1));
        assert!(
            cache
                .caps(&k, wait, fetcher(&calls, Duration::ZERO, Ok(kitsu_caps())))
                .await
                .is_some()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn one_detached_fetch_serves_every_waiter_and_survives_cancelled_callers() {
        let cache = Arc::new(CapsCache::new());
        let k = key("slow");
        cache.retain([k.clone()]);
        let calls = Arc::new(AtomicUsize::new(0));
        // The first caller gives up long before the fetch answers.
        let first = tokio::time::timeout(
            Duration::from_millis(20),
            cache.caps(
                &k,
                Cold::Wait(Duration::from_secs(5)),
                fetcher(&calls, Duration::from_millis(200), Ok(kitsu_caps())),
            ),
        )
        .await;
        assert!(first.is_err(), "the caller was cancelled mid-wait");
        // Concurrent waiters join the same fetch instead of starting more.
        let waiters = (0..8).map(|_| {
            let cache = cache.clone();
            let (k, calls) = (k.clone(), calls.clone());
            tokio::spawn(async move {
                cache
                    .caps(
                        &k,
                        Cold::Wait(Duration::from_secs(1)),
                        fetcher(&calls, Duration::ZERO, Err(AddonError::Network)),
                    )
                    .await
            })
        });
        for waiter in futures::future::join_all(waiters).await {
            assert_eq!(waiter.unwrap().as_deref(), Some(&kitsu_caps()));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "single-flight");
        // A plain IMDb lookup never creates an entry for an unknown addon.
        let other = key("other");
        cache.retain([k.clone(), other.clone()]);
        assert!(
            cache
                .caps(
                    &other,
                    Cold::Fallback,
                    fetcher(&calls, Duration::ZERO, Ok(kitsu_caps()))
                )
                .await
                .is_none()
        );
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(cache.peek(&other).is_none());
        // ...but a refresh-mode lookup fetches in the background without waiting.
        let started = Instant::now();
        assert!(
            cache
                .caps(
                    &other,
                    Cold::Refresh,
                    fetcher(&calls, Duration::from_millis(50), Ok(kitsu_caps()))
                )
                .await
                .is_none()
        );
        assert!(started.elapsed() < Duration::from_millis(40));
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(cache.peek(&other).is_some());
    }

    #[tokio::test]
    async fn late_fetches_never_repopulate_removed_or_changed_addons() {
        let cache = Arc::new(CapsCache::new());
        let k = key("aio");
        cache.retain([k.clone()]);
        let calls = Arc::new(AtomicUsize::new(0));
        let _ = tokio::time::timeout(
            Duration::from_millis(10),
            cache.caps(
                &k,
                Cold::Wait(Duration::from_secs(1)),
                fetcher(&calls, Duration::from_millis(100), Ok(kitsu_caps())),
            ),
        )
        .await;
        // Removed, then configured again with the same URL while the old
        // fetch is still running: the old generation must not publish.
        cache.retain([]);
        cache.retain([k.clone()]);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            cache.peek(&k).is_none(),
            "a late fetch never repopulates a removed addon"
        );
        // Probes publish into the current generation only.
        let epoch = cache.begin(&k).unwrap();
        cache.retain([]);
        cache.publish(&k, epoch, Ok(kitsu_caps()), false);
        assert!(cache.peek(&k).is_none());
        assert!(cache.begin(&k).is_none(), "unconfigured keys get no slot");
        cache.retain([k.clone()]);
        let epoch = cache.begin(&k).unwrap();
        cache.publish(&k, epoch, Ok(kitsu_caps()), false);
        assert!(cache.peek(&k).is_some());
        assert!(!format!("{k:?} {cache:?}").contains("SECRET"));
    }
}
