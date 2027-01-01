//! Release Radar inspects existing copies without starting a play. Discovery
//! can be shared across screens. Only the second pass knows the viewer, the
//! TV, or which files have failed for them.
mod fit;
mod library;
mod providers;
mod select;

#[cfg(test)]
pub(crate) mod tests;

use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use chrono::Utc;
use velvet_plugins::{PluginHost, ScrapeHints, canonical_info_hash};
use velvet_proto::{
    ExternalIds, MediaKind, StreamCandidate, StreamResolveRequest,
    profiles::SourceMatching,
    radar::{Assessment, Mode},
};

use super::{inventory, scope::Target};
use crate::{BrainState, adapters, local, pins, preflight};

#[derive(Clone, Eq, PartialEq)]
struct RequestKey {
    media: String,
    kind: MediaKind,
    ids: ExternalIds,
    title: String,
    year: Option<u16>,
    work: Option<i64>,
    season: Option<u16>,
    episode: Option<u16>,
    unit: Option<u32>,
}

impl From<&StreamResolveRequest> for RequestKey {
    fn from(r: &StreamResolveRequest) -> Self {
        Self {
            media: r.media_id.clone(),
            kind: r.kind,
            ids: r.ids.clone(),
            title: r.title.clone(),
            year: r.year,
            work: r.work_id,
            season: r.season,
            episode: r.episode,
            unit: r.unit,
        }
    }
}

// Never serialize or log an observation or a hint. Neither carries a URL,
// playback token, provider file handle, device ID or viewer preference.
pub(super) struct CacheOnlyHit {
    pub(super) provider: String,
    pub(super) hash: String,
    pub(super) label: String,
    pub(super) filename: Option<String>,
    pub(super) episode_identified: bool,
}

pub(super) struct ReleaseHit {
    pub(super) label: String,
    pub(super) filename: Option<String>,
    pub(super) episode_identified: bool,
}

pub(crate) struct Observation {
    request: RequestKey,
    mode: Mode,
    units: Vec<u16>,
    work: Option<i64>,
    generation: u64,
    checked_at: i64,
    files: Vec<File>,
    // Positive read-only cache hits from typed providers without `inspect`
    // (e.g. Premiumize). Kept for actionable "Source found" arrivals and
    // supplier-loss withdrawal, never turned into automatic playback hints.
    cache_only_hits: Vec<CacheOnlyHit>,
    // Scrapers found a clean matching release whose cache state could not be
    // queried read-only (e.g. Real-Debrid after `/instantAvailability` removal).
    release_detected: bool,
    // Candidate metadata for Real-Debrid `release_detected` hits so viewer
    // language and episode-identity checks run before announcing an arrival.
    release_detected_hits: Vec<ReleaseHit>,
    // True when at least one local library, media-server adapter, or typed
    // cache-checking debrid provider can verify availability automatically.
    // False for addon-only / cache-blind setups (activates release reminders).
    can_verify_sources: bool,
    // True once a movie's digital release date (or theatrical + 45d fallback)
    // has passed; always true for aired episodes and closed seasons.
    digital_released: bool,
    // A plausible result was found, but availability or file identity could
    // not be established. This is different from a definitive cache miss.
    unknown: bool,
    // Discovery was skipped or a provider check did not complete. This is
    // independent of whether we found any plausible or even playable files.
    deferred: bool,
    // A definitive cache reply can revoke another viewer's earlier result.
    // Drained once by the worker, never replayed from a shared observation.
    lost: std::collections::BTreeSet<(String, String)>,
}

impl Observation {
    pub(crate) fn set_digital_released(&mut self, released: bool) {
        self.digital_released = released;
    }

    pub(crate) fn take_losses(&mut self) -> std::collections::BTreeSet<(String, String)> {
        std::mem::take(&mut self.lost)
    }

    pub(crate) fn suppliers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files.iter().filter_map(|f| f.hint.supplier()).chain(
            self.cache_only_hits
                .iter()
                .map(|h| (h.provider.as_str(), h.hash.as_str())),
        )
    }

    pub(crate) fn file_count(&self) -> usize {
        self.files.len()
    }

    pub(crate) fn deferred(&self) -> bool {
        self.deferred
    }

    #[cfg(test)]
    fn uses_source(&self, provider: &str, hash: &str) -> bool {
        self.suppliers().any(|key| key == (provider, hash))
    }

    pub(crate) fn reusable(
        &self,
        state: &BrainState,
        stream: &StreamResolveRequest,
        units: &[u16],
        mode: Mode,
    ) -> bool {
        !self.deferred()
            && self.generation == state.plugins.provider_generation()
            && self.mode == mode
            && self.units == units
            && self.request == RequestKey::from(stream)
            && (0..300).contains(&Utc::now().timestamp().saturating_sub(self.checked_at))
    }
}

#[derive(Clone)]
enum Origin {
    Owned {
        id: String,
    },
    Torrent {
        provider: String,
        index: Option<u32>,
    },
}

#[derive(Clone)]
pub(crate) struct Hint {
    pub(crate) unit: u16,
    /// The chosen tier includes measured alternate episode evidence. It
    /// cannot be reconstructed safely from an indexed filename at Play.
    pub(crate) quality: Option<super::Quality>,
    // Only a unique measured length can bind a synthetic episode key.
    unique_length: bool,
    origin: Origin,
    hash: String,
    path: String,
    bytes: u64,
}

/// A directory belonging to the requested film cannot vouch for a different
/// feature inside it. Check the actual provider filename independently.
pub(crate) fn movie_file_matches(wanted: &[String], year: Option<u16>, path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    !wanted.is_empty() && crate::movie_candidate_matches_tokens(wanted, year, name, None)
}

/// Only an equality token goes into a stored assessment. This lets a
/// definitive loss retire a selection even after the bounded plan cache
/// evicts it. File paths, provider names and torrent ids stay out of it.
pub(crate) fn source_tag(provider: &str, hash: &str) -> String {
    crate::sha256_hex(format!("radar-source-v1\0{provider}\0{hash}").as_bytes())
}

impl Hint {
    #[cfg(test)]
    pub(crate) fn source_tag(&self) -> Option<String> {
        self.supplier()
            .map(|(provider, hash)| source_tag(provider, hash))
    }

    pub(crate) fn supplier(&self) -> Option<(&str, &str)> {
        match &self.origin {
            Origin::Torrent { provider, .. } => Some((provider, &self.hash)),
            Origin::Owned { .. } => None,
        }
    }

    /// The inspected file behind a matched row. Its scraper may supply
    /// only an index and a basename, with the size scoped to the pack.
    pub(in crate::season) fn torrent_file(&self) -> Option<(Option<u32>, &str, u64)> {
        let Origin::Torrent { index, .. } = &self.origin else {
            return None;
        };
        Some((*index, &self.path, self.bytes))
    }

    /// A cache miss invalidates every file in this supplier's torrent.
    /// The loss path supplies the canonical hash, just like inventory.
    #[cfg(test)]
    fn uses_source(&self, provider: &str, hash: &str) -> bool {
        self.supplier() == Some((provider, hash))
    }

    /// A hint only reorders an independently eligible row on a fresh resolve.
    /// A matching pack hash alone never identifies an episode.
    pub(crate) fn matches(&self, c: &StreamCandidate) -> bool {
        if c.veto != 0
            || c.score <= 0
            || !c.cached
            || c.direct_url.is_some()
            || PluginHost::is_playback_stream(&c.id)
            || c.parsed.is_cam
            || crate::is_legacy_release(&c.raw_title, c.filename.as_deref())
            || velvet_ranker::parse_release(&c.raw_title, c.filename.as_deref()).is_cam
        {
            return false;
        }
        match &self.origin {
            Origin::Owned { id } => {
                (local::is_candidate(c) || adapters::is_candidate(c))
                    && c.id == *id
                    && c.debrid_provider.is_none()
                    && c.info_hash.as_ref() == Some(&self.hash)
                    && c.size_bytes == self.bytes
                    && c.filename.as_deref() == Some(&self.path)
            }
            Origin::Torrent { provider, index } => {
                if c.debrid_provider.as_ref() != Some(provider)
                    || c.info_hash
                        .as_deref()
                        .and_then(canonical_info_hash)
                        .as_ref()
                        != Some(&self.hash)
                    || c.file_idx.is_some() && c.file_idx != *index
                    || (c.size_bytes != 0 && self.bytes != 0 && c.size_bytes != self.bytes)
                {
                    return false;
                }
                let claims = crate::episode_markers(c.raw_title.lines().next().unwrap_or_default());
                if !claims.is_empty() {
                    let expected =
                        crate::episode_markers(self.path.rsplit('/').next().unwrap_or_default());
                    if self.unit == 0 || !expected.iter().any(|m| claims.contains(m)) {
                        return false;
                    }
                }
                let indexed = c.file_idx.is_some();
                let Some(name) = c.filename.as_deref() else {
                    return indexed;
                };
                pins::normalize_path(name).is_some_and(|path| {
                    path == self.path
                        || (indexed
                            && !path.contains('/')
                            && self.path.rsplit('/').next() == Some(&path))
                })
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_hint(unit: u16, c: &StreamCandidate) -> Hint {
    let owned = local::is_candidate(c) || adapters::is_candidate(c);
    let hash = c
        .info_hash
        .as_deref()
        .expect("fixture needs a file identity");
    Hint {
        unit,
        quality: None,
        unique_length: true,
        origin: if owned {
            Origin::Owned { id: c.id.clone() }
        } else {
            Origin::Torrent {
                provider: c.debrid_provider.clone().expect("fixture needs a provider"),
                index: c.file_idx,
            }
        },
        hash: if owned {
            hash.to_owned()
        } else {
            canonical_info_hash(hash).expect("fixture needs a torrent hash")
        },
        path: c
            .filename
            .as_deref()
            .and_then(pins::normalize_path)
            .unwrap_or_default(),
        bytes: c.size_bytes,
    }
}

#[derive(Eq, Hash, Ord, PartialEq, PartialOrd)]
enum Edition {
    Library(String, String, String),
    Pack(String, String),
}

struct File {
    hint: Hint,
    edition: Edition,
    label: String,
    seeders: u32,
    hints: Option<Arc<ScrapeHints>>,
    sidecars: Vec<String>,
}

impl Hint {
    fn primary_index(&self) -> Option<u32> {
        match self.origin {
            Origin::Owned { .. } => Some(0),
            Origin::Torrent { index, .. } => index,
        }
    }

    fn alternate_key(&self, r: &StreamResolveRequest) -> Option<i64> {
        self.unique_length
            .then(|| preflight::file_key(r.kind, None, r.season.or(Some(1)), Some(self.unit)))
    }

    /// A fresh probe of this file outranks a previous inference. Resolve
    /// using the inspected identity even when the new scraper dropped its
    /// index. A filename alone must never erase measured Radar evidence.
    pub(crate) async fn refresh_quality(
        &mut self,
        state: &BrainState,
        ctx: &super::Context,
        r: &StreamResolveRequest,
    ) {
        if let Some((tier, true)) = ctx
            .file_quality(
                state,
                &self.hash,
                self.primary_index(),
                &self.path,
                self.bytes,
                self.alternate_key(r),
            )
            .await
        {
            self.quality = Some(tier);
        }
    }

    fn decoder_tags<'a>(
        &'a self,
        request: &StreamResolveRequest,
        model: &'a str,
    ) -> impl Iterator<Item = String> + 'a {
        self.indices(request)
            .map(move |index| velvet_db::radar::decoder_tag(model, &self.hash, index, self.bytes))
    }

    fn keys(&self, r: &StreamResolveRequest) -> impl Iterator<Item = (String, i64)> + '_ {
        self.indices(r).map(|k| (self.hash.clone(), k))
    }

    fn indices(&self, r: &StreamResolveRequest) -> impl Iterator<Item = i64> + use<> {
        [self.primary_index().map(i64::from), self.alternate_key(r)]
            .into_iter()
            .flatten()
    }
}

/// Translate a cour-relative unit once, using only unambiguous confirmed
/// aliases from the season scope. Never send a local E2 as the show's E2
/// when its second cour actually starts at E29.
fn coordinates(t: &Target, unit: u16) -> Option<(u16, u16)> {
    if let Some(season) = t.season {
        return Some((season, unit));
    }
    if t.spans.is_empty() {
        return Some((1, unit));
    }
    let mut coords = t
        .spans
        .iter()
        .filter_map(|s| crate::anime_crosswalk::unit_tmdb_coords(Some(s), u32::from(unit)));
    let (season, episode) = coords.next()?;
    coords
        .next()
        .is_none()
        .then_some((season, u16::try_from(episode).ok()?))
}

/// The scheduler supplies the final, closed list. Never extrapolate a season
/// from a pack, a future episode count, or the anchor's position in a cour.
pub(crate) async fn observe(
    state: &Arc<BrainState>,
    request: &StreamResolveRequest,
    units: &[u16],
    mode: Mode,
) -> Result<Observation> {
    collect(state, request, units, mode, true, None).await
}

/// Read the local and media-server indexes only. The next full pass must
/// still check providers, even if the local evidence is fresh.
pub(crate) async fn observe_local(
    state: &Arc<BrainState>,
    request: &StreamResolveRequest,
    units: &[u16],
    mode: Mode,
) -> Result<Observation> {
    collect(state, request, units, mode, false, None).await
}

/// A restricted observation is never inserted into the shared cache.
pub(crate) async fn observe_for_profile(
    state: &Arc<BrainState>,
    request: &StreamResolveRequest,
    units: &[u16],
    mode: Mode,
    include_providers: bool,
    profile: &velvet_proto::profiles::Profile,
) -> Result<Observation> {
    let mut observation = collect(
        state,
        request,
        units,
        mode,
        include_providers,
        Some(profile),
    )
    .await?;
    observation.restrict_to(state, profile).await?;
    Ok(observation)
}

async fn collect(
    state: &Arc<BrainState>,
    request: &StreamResolveRequest,
    units: &[u16],
    mode: Mode,
    include_providers: bool,
    profile: Option<&velvet_proto::profiles::Profile>,
) -> Result<Observation> {
    ensure!(
        !units.is_empty()
            && units.len() <= super::scope::MAX_UNITS
            && !request.title.trim().is_empty()
            && request.title.len() <= 512
            && request.media_id.len() <= 128,
        "invalid Radar target"
    );
    let generation = state.plugins.provider_generation();
    let (target, work) = if request.kind == MediaKind::Movie {
        ensure!(
            mode == Mode::Copy
                && units == [0]
                && request.episode.is_none()
                && request.season.is_none()
                && request.unit.is_none(),
            "invalid movie coordinates"
        );
        let work = state.db.resolve_legacy_media_id(&request.media_id).await?;
        ensure!(
            request.work_id.is_none_or(|w| Some(w) == work)
                && crate::parse_tmdb_id(&request.media_id).is_none_or(|id| {
                    request.media_id.starts_with("movie:")
                        && request.ids.tmdb.is_none_or(|t| id == t)
                }),
            "conflicting movie identity"
        );
        if let Some(id) = work {
            ensure!(
                state.db.get_work(id).await?.is_some_and(|w| {
                    w.entity_kind == velvet_proto::EntityKind::Movie && w.domain.is_core()
                }),
                "invalid movie work"
            );
        }
        (None, work)
    } else {
        let mut target = Target::load(state, request)
            .await
            .context("ambiguous episode identity")?;
        ensure!(
            units.contains(&target.episode),
            "anchor outside Radar target"
        );
        match mode {
            Mode::Copy => {
                ensure!(
                    units.len() == 1
                        && (target.aired.contains(&target.episode)
                            || (target.uncertain && target.future == 0)),
                    "invalid or unaired copy target"
                );
            }
            Mode::Season => {
                ensure!(
                    units.iter().copied().eq(1..=units.len() as u16)
                        && target.future == 0
                        && (target.uncertain
                            || target.aired.iter().copied().eq(units.iter().copied()))
                        && target.aired.iter().all(|u| units.contains(u)),
                    "incomplete or inconsistent season"
                );
            }
        }
        target.aired.extend(units);
        let work = target.work;
        (Some(target), work)
    };
    let mut observation = Observation {
        request: request.into(),
        mode,
        units: units.to_vec(),
        work,
        generation,
        checked_at: 0,
        files: Vec::new(),
        cache_only_hits: Vec::new(),
        release_detected: false,
        release_detected_hits: Vec::new(),
        can_verify_sources: false,
        digital_released: true,
        unknown: false,
        deferred: !include_providers,
        lost: Default::default(),
    };
    library::gather(state, &mut observation, target.as_ref(), profile).await?;
    if include_providers {
        providers::gather(state, &mut observation, target.as_ref()).await?;
    }
    ensure!(
        generation == state.plugins.provider_generation(),
        "source configuration changed"
    );
    observation.checked_at = Utc::now().timestamp();
    Ok(observation)
}

/// The public result and its two alternatives share one snapshot of the
/// viewer's TV, measured facts, outcomes and defects. No provider I/O.
/// Only the selected policy can issue playback hints. The comparison is
/// always ordered Exact, Balanced, Flexible, independent of that choice.
pub(crate) struct Evaluation {
    pub(crate) active: Assessment,
    pub(crate) hints: Vec<Hint>,
    pub(crate) policies: [Assessment; 3],
    pub(crate) sources: velvet_db::radar::Sources,
}

/// `dialogue_optional` has to be the value the caller fingerprints the result
/// with, so a setting changed meanwhile can't file it under the wrong policy.
pub(crate) async fn evaluate(
    state: &BrainState,
    observation: &Observation,
    request: &StreamResolveRequest,
    matching: SourceMatching,
    dialogue_optional: bool,
) -> Result<Evaluation> {
    ensure!(
        observation.request == RequestKey::from(request),
        "Radar target changed"
    );
    let result = fit::assess(state, observation, request, matching, dialogue_optional).await?;
    ensure!(
        observation.generation == state.plugins.provider_generation(),
        "source configuration changed"
    );
    Ok(result)
}

#[cfg(test)]
async fn compare(
    state: &BrainState,
    observation: &Observation,
    request: &StreamResolveRequest,
    matching: SourceMatching,
) -> Result<(Assessment, Vec<Hint>, [Assessment; 3])> {
    let Evaluation {
        active,
        hints,
        policies,
        ..
    } = tests::evaluate(state, observation, request, matching).await?;
    Ok((active, hints, policies))
}

#[cfg(test)]
async fn plan(
    state: &BrainState,
    observation: &Observation,
    request: &StreamResolveRequest,
    matching: SourceMatching,
) -> Result<(Assessment, Vec<Hint>)> {
    let (assessment, hints, _) = compare(state, observation, request, matching).await?;
    Ok((assessment, hints))
}
