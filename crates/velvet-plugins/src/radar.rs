//! Release Radar can ask installed scrapers for public discovery data only.
//! Guest metadata selects a possible operation, never a network capability.
//! Both HTTP ABIs must present the exact operation for this target before
//! the host sends a single, keyless, redirect-free GET.

use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use velvet_proto::MediaKind;

use crate::bindings::{v2::wit_http as h2, wit_http as h1};
use crate::{
    LoadedPluginInfo, OutboundRequest, PluginHost, PluginState, ScrapeResult, ScrapeTarget,
    Scraped, addons, merge_scrape_outcomes, policy, transport, v2,
};

const MAX_BODY: usize = 1024 * 1024;
const MAX_RESULTS: usize = 64;
const TIMEOUT: Duration = Duration::from_millis(2500);
const DENIED: &str = "outside the radar discovery permit";
const JSON: &str = "application/json";
const RSS: &str = "application/rss+xml, application/xml, text/xml";

impl PluginHost {
    /// Opt-in, public discovery for one movie or anchor episode. The caller
    /// owns scheduling and release dates. Honors `[scrapers] builtin` and
    /// only runs installed, recognized scraper routes. At most one GET per
    /// source (three IMDb sources plus two anime sources), no retries,
    /// configured addons, playback tickets, cache checks or acquisition.
    /// Each request gets 2.5 seconds, 1 MiB and up to 64 results. Results
    /// are unverified hashes, never direct links or cache claims. An approved
    /// source missing its required identity makes the search incomplete,
    /// even if other sources can still run.
    pub async fn scrape_radar_target(&self, target: &ScrapeTarget) -> ScrapeResult {
        if !self.builtin_scrapers_enabled() {
            return ScrapeResult::default();
        }
        let (plan, missing_identity) =
            Plan::for_scrapers(target, self.inner.routes().scrapers.iter().map(|p| &p.info));
        let Some(plan) = plan else {
            return ScrapeResult {
                incomplete: missing_identity,
                ..Default::default()
            };
        };
        let started = self.inner.context();
        let (outcomes, skipped) = self.scrape_builtins(target, Some(Arc::new(plan))).await;
        let mut result = merge_scrape_outcomes(outcomes, &[&started, &self.inner.context()]);
        result.incomplete |= skipped || missing_identity;
        result
    }
}

/// Only the approved Radar routes can consume these entries. A supplier's
/// backoff applies to its next title, even for a different viewer or screen.
#[derive(Default)]
pub(super) struct Cooldowns(
    std::sync::Mutex<std::collections::HashMap<String, tokio::time::Instant>>,
);

impl Cooldowns {
    pub(super) fn active(&self, id: &str) -> bool {
        let now = tokio::time::Instant::now();
        self.0
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|until| *until > now)
    }

    pub(super) fn observe(&self, id: &str, meter: crate::MeterSnapshot) {
        if !meter.rate_limited {
            return;
        }
        let now = tokio::time::Instant::now();
        let until = now + meter.retry_after.unwrap_or(Duration::from_secs(30));
        let mut deadlines = self.0.lock().unwrap();
        deadlines.retain(|_, deadline| *deadline > now);
        let deadline = deadlines.entry(id.to_owned()).or_insert(until);
        *deadline = (*deadline).max(until);
    }
}

/// Only the three shapes in the public provider pack. No manifest lookup,
/// arbitrary search terms from a guest, or fallback to another episode.
pub(super) struct Plan {
    stream: Option<Arc<str>>,
    nyaa: Option<Arc<str>>,
    seadex: Option<Arc<str>>,
}

impl Plan {
    /// An empty fan-out can mean no approved sources, or that an installed
    /// source could not be queried. Only the latter must retry.
    fn for_scrapers<'a>(
        target: &ScrapeTarget,
        scrapers: impl Iterator<Item = &'a LoadedPluginInfo>,
    ) -> (Option<Self>, bool) {
        // A title alone cannot identify the work for Radar discovery.
        let plan =
            if target.ids.imdb.is_none() && target.ids.tmdb.is_none() && target.anime.is_empty() {
                None
            } else {
                Self::new(target)
            };
        let anime = target.is_anime_target();
        let missing_identity = scrapers
            .filter_map(Source::approved)
            .filter(|source| anime || matches!(source, Source::Stream(_)))
            .any(|source| plan.as_ref().is_none_or(|p| p.route(source).is_none()));
        (plan, missing_identity)
    }

    fn new(target: &ScrapeTarget) -> Option<Self> {
        let episode = target
            .relative_episode
            .or(target.absolute_episode)
            .or(target.episode.map(u32::from));
        if target.title.len() > v2::MAX_QUERY_TITLE_BYTES
            || target.season.is_some() && target.episode.is_none()
            || target.episode == Some(0)
            || target.relative_episode == Some(0)
            || target.absolute_episode == Some(0)
            || target
                .tmdb_episode
                .is_some_and(|(_, e)| e == 0 || target.episode.is_none())
            || (target.kind == MediaKind::Movie) != episode.is_none()
        {
            return None;
        }

        let imdb = target.ids.imdb.as_deref();
        if imdb.is_some_and(|id| id != id.trim()) {
            return None;
        }
        let stream = match addons::stremio_target(imdb, target.kind, target.season, target.episode)
        {
            Ok(pair) => Some(Arc::from(format!("/stream/{}/{}.json", pair.kind, pair.id))),
            // An anime anchor can have work-relative coordinates without
            // an IMDb ID or provider episode. Keep the anime routes.
            Err(addons::AddonError::MissingId) if imdb.is_none() => None,
            Err(addons::AddonError::NeedsEpisode) => None,
            Err(_) => return None,
        };
        let anime = target.is_anime_target();
        let seadex = target
            .anime
            .anilist
            .filter(|&id| {
                id > 0 && (target.provider_episode().is_none() || target.relative_episode.is_some())
            })
            .map(|id| {
                Arc::from(format!(
                    concat!(
                        "https://seadex.moe/api/collections/entries/records?filter=alID%3D{}",
                        "&perPage=1&skipTotal=true&expand=trs&fields=alID,expand.trs.id,",
                        "expand.trs.infoHash,expand.trs.releaseGroup,expand.trs.isBest,",
                        "expand.trs.dualAudio,expand.trs.tracker,expand.trs.tags"
                    ),
                    id
                ))
            });
        let title = target.title.trim();
        let nyaa = (anime
            && !title.is_empty()
            && !title.chars().any(char::is_control)
            && !title.contains("://"))
        .then(|| {
            // Same RFC 3986 encoding and episode priority as the guest.
            // Only the primary query fits the budget, even on sparse RSS.
            let mut url = String::from("https://nyaa.si/?page=rss&c=1_2&f=0&q=");
            for b in title.bytes() {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    url.push(char::from(b));
                } else {
                    write!(url, "%{b:02X}").unwrap();
                }
            }
            if let Some(ep) = episode {
                write!(url, "%20{ep:02}").unwrap();
            }
            Arc::from(url)
        });
        Some(Self {
            stream,
            nyaa,
            seadex,
        })
    }

    pub(super) fn permit(&self, info: &LoadedPluginInfo) -> Option<Permit> {
        Some(Permit {
            route: self.route(Source::approved(info)?)?,
            answered: false,
        })
    }

    fn route(&self, source: Source) -> Option<Route> {
        Some(match source {
            Source::Nyaa => Route::Exact(self.nyaa.clone()?),
            Source::Seadex => Route::Exact(self.seadex.clone()?),
            Source::Stream(digest) => Route::Stream(digest, self.stream.clone()?),
        })
    }
}

enum Source {
    Nyaa,
    Seadex,
    Stream(&'static str),
}

impl Source {
    fn approved(info: &LoadedPluginInfo) -> Option<Self> {
        // The loader checks the implemented world and keeps one entry per ID.
        // Require the canonical filename, scraper ABI and sole exact host too.
        // These can be imitated, so the HTTP boundary independently pins the
        // complete route (including any fixed options) for each guest.
        if info
            .path
            .file_name()?
            .to_str()?
            .strip_suffix(".component.wasm")?
            != info.id
            || info.roles != ["scraper"]
        {
            return None;
        }
        let [host] = info.allowed_hosts.as_slice() else {
            return None;
        };
        Some(match (info.id.as_str(), info.abi.as_str(), host.as_str()) {
            ("nyaa", "0.2", "nyaa.si") => Self::Nyaa,
            ("seadex", "0.2", "seadex.moe") => Self::Seadex,
            // SHA-256 of each reviewed provider-pack `base_url` (no trailing
            // slash). Pin the exact public options, even across nondeterministic
            // Wasm rebuilds. Torrentio excludes SCR/CAM, Comet uses torrent
            // mode with empty key and proxy password, Torz only the P2P store
            // with empty token. Changes fail closed.
            ("torrentio", "0.1", "torrentio.strem.fun") => {
                Self::Stream("c6560f724a96364512b35e22f836f81ed1365a1ae5e2eefb23f607ac61849690")
            }
            ("comet", "0.1", "comet.elfhosted.com") => {
                Self::Stream("8dfd33fa03f18e0b72269a196956e37078616d6d6aba8b929e99f1b03dde51a7")
            }
            ("torz", "0.1", "stremthru.13377001.xyz") => {
                Self::Stream("c9811977cad7fe32faf4e46714ed78815d327b638c5f8584e467d3d2f3f9e069")
            }
            _ => return None,
        })
    }
}

enum Route {
    Exact(Arc<str>),
    Stream(&'static str, Arc<str>),
}

pub(super) struct Permit {
    route: Route,
    answered: bool,
}

impl Permit {
    fn matches(&self, raw: &str) -> bool {
        match &self.route {
            Route::Exact(expected) => raw == expected.as_ref(),
            Route::Stream(digest, suffix) => raw
                .strip_suffix(suffix.as_ref())
                .is_some_and(|base| format!("{:x}", Sha256::digest(base)) == *digest),
        }
    }

    pub(super) fn results(
        &self,
        answer: Result<Vec<Scraped>, String>,
    ) -> Result<Vec<Scraped>, String> {
        // Discard unsolicited results and guest errors (which may quote an
        // upstream body). A public scraper cannot attest a user's cache.
        let (true, Ok(streams)) = (self.answered, answer) else {
            return Err("radar lookup failed".into());
        };
        Ok(streams
            .into_iter()
            .filter(|s| s.raw.info_hash.is_some() && s.ticket.is_none())
            .take(MAX_RESULTS)
            .map(|mut s| {
                s.raw.direct_url = None;
                s.raw.cached_hint = None;
                s
            })
            .collect())
    }
}

fn denied(state: &PluginState) -> String {
    state.call.meter.refuse();
    DENIED.into()
}

pub(super) async fn fetch_v1(
    state: &mut PluginState,
    req: h1::Request,
) -> Result<h1::Response, String> {
    if req.method != "GET"
        || req.auth_slot.is_some()
        || req.body.is_some()
        || !req
            .headers
            .iter()
            .all(|h| h.name == "accept" && h.value == JSON)
    {
        return Err(denied(state));
    }
    let body = fetch(state, &req.url).await?;
    Ok(h1::Response {
        status: 200,
        headers: vec![],
        body,
    })
}

pub(super) async fn fetch_v2(
    state: &mut PluginState,
    req: h2::Request,
) -> Result<h2::Response, String> {
    if req.method != h2::Method::Get
        || req.op != h2::OpTag::Search
        || req.conditional.is_some()
        || req.auth_slot.is_some()
        || req.body.is_some()
        || !req
            .headers
            .iter()
            .all(|h| h.name == "accept" && matches!(h.value.as_str(), JSON | RSS))
    {
        return Err(denied(state));
    }
    let body = fetch(state, &req.url).await?;
    Ok(h2::Response {
        status: 200,
        headers: vec![],
        body,
        etag: None,
        last_modified: None,
        not_modified: false,
    })
}

/// Both ABIs converge here *before* any credential or generic HTTP path.
/// Only the exact URL may cross this boundary. The host supplies everything
/// else and never returns response headers, redirects or errors to the guest.
async fn fetch(state: &mut PluginState, raw: &str) -> Result<Vec<u8>, String> {
    let Some(permit) = &mut state.radar else {
        return Err(denied(state));
    };
    if state.call.meter.requests() != 0
        || raw.len() > 2048
        || !permit.matches(raw)
        || state.ctx.secret_matcher.contains_any_case(raw.as_bytes())
    {
        return Err(denied(state));
    }
    let Ok(url) = policy::authorize_url(raw, &state.allowed_hosts) else {
        return Err(denied(state));
    };
    // Admission spends the request even if the transport subsequently
    // returns an error, a redirect, or never produces a response.
    match permit.route {
        Route::Stream(..) => state.call.meter.dispatched_untagged(),
        Route::Exact(_) => state.call.meter.dispatched_search(),
    }
    let accept = if state.plugin_id == "nyaa" { RSS } else { JSON };
    let request = OutboundRequest {
        method: "GET".into(),
        url,
        headers: vec![("accept".into(), accept.into())],
        body: None,
        timeout: TIMEOUT,
    };
    let send = state
        .ctx
        .transport
        .send_no_redirect_capped(request, MAX_BODY);
    let observed = transport::RESPONSE_OBSERVER.scope(state.call.meter.clone(), send);
    let Ok(Ok(resp)) = tokio::time::timeout(TIMEOUT, observed).await else {
        return Err("radar lookup failed".into());
    };
    state.call.meter.observe(resp.status, &resp.headers);
    if resp.status != 200 || resp.body.len() > MAX_BODY {
        return Err("radar lookup failed".into());
    }
    let body = v2::scrub_body(
        resp.body,
        &state.ctx.redactions,
        &state.ctx.secret_values,
        MAX_BODY,
    )?;
    permit.answered = true;
    Ok(body)
}

#[cfg(test)]
mod tests;
