//! Subtitles from custom Stremio addons (Foundation 3B, B4).
//!
//! `GET <base>/subtitles/<type>/<id>.json` is sent only to addons whose
//! manifest offers a `subtitles` resource that accepts one of the target's
//! `(type, id)` pairs. Subtitle URLs are addon output and can carry the
//! addon's secret config, so they never leave the host: each admitted URL is
//! kept in a [`SubtitleTickets`] store and the caller gets an opaque ticket.
//! Fetching a ticket re-checks that its addon is still configured with the
//! same URL and holds the request to the addon's network rules (its own
//! scope only on its own host and port; public https anywhere else).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use tokio::task::JoinSet;
use url::Url;

use crate::addon_caps::{Cold, caps_for, cold_wait};
use crate::addons::{
    AddonError, LenientStr, StremioAddon, drain_map, drain_seq, get_body, get_raw, hmac_sha256,
    lenient_visitor, link_reachable, link_scope,
};
use crate::{Inner, ScrapeTarget};

/// Subtitles kept per addon response.
pub(crate) const MAX_ADDON_SUBTITLES: usize = 100;
/// Largest subtitle list accepted (the same cap the OpenSubtitles search uses).
const MAX_SUBTITLE_LIST_BYTES: usize = 2 * 1024 * 1024;
/// Largest subtitle file fetched.
pub(crate) const MAX_SUBTITLE_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Longest subtitle URL kept (real ones are a few hundred bytes; the cap
/// bounds what a hostile addon can park in the ticket store).
const MAX_SUBTITLE_LINK_BYTES: usize = 2048;
/// Budget for one subtitle file fetch.
pub(crate) const SUBTITLE_FETCH_TIMEOUT: Duration = Duration::from_secs(8);
/// Subtitle tickets live this long after the search that minted them.
const SUBTITLE_TICKET_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// Upper bound on stored subtitle tickets (oldest evicted first).
const MAX_SUBTITLE_TICKETS: usize = 4096;

/// One addon subtitle. Display-safe: the URL stays in the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonSubtitle {
    pub addon_id: String,
    /// Normalized ISO 639-1 code (see [`normalize_subtitle_lang`]).
    pub lang: String,
    /// `srt`, `vtt` or `ass`, from the URL's extension (`srt` without one).
    pub format: &'static str,
    /// Opaque id for [`crate::PluginHost::fetch_addon_subtitle`].
    pub ticket: String,
    pub hearing_impaired: bool,
    pub forced: bool,
}

// ---------------------------------------------------------------------------
// Language codes and formats
// ---------------------------------------------------------------------------

/// Normalize ISO 639-1, ISO 639-2 (T and B), OpenSubtitles' custom codes and
/// English language names to canonical 2-letter BCP-47 primary tags. Shared
/// with the brain's subtitle service so addon and OpenSubtitles results are
/// filtered by one table.
pub fn normalize_subtitle_lang(raw: &str) -> Option<String> {
    let cleaned = raw.trim().to_ascii_lowercase().replace('_', "-");
    if cleaned.is_empty()
        || matches!(
            cleaned.as_str(),
            "und" | "xx" | "unknown" | "zxx" | "mis" | "mul" | "device_default" | "original"
        )
    {
        return None;
    }
    let primary = cleaned.split('-').next().unwrap_or("");
    let mapped = match primary {
        "en" | "eng" | "english" => "en",
        "zh" | "chi" | "zho" | "zhs" | "zht" | "zhc" | "cn" | "yue" | "cmn" | "chinese" => "zh",
        "ja" | "jpn" | "japanese" => "ja",
        "es" | "spa" | "spanish" => "es",
        "fr" | "fre" | "fra" | "french" => "fr",
        "de" | "ger" | "deu" | "german" => "de",
        "pt" | "por" | "pob" | "portuguese" => "pt",
        "it" | "ita" | "italian" => "it",
        "ko" | "kor" | "korean" => "ko",
        "ru" | "rus" | "russian" => "ru",
        "ar" | "ara" | "arabic" => "ar",
        "nl" | "dut" | "nld" | "dutch" => "nl",
        "pl" | "pol" | "polish" => "pl",
        "tr" | "tur" | "turkish" => "tr",
        "vi" | "vie" | "vietnamese" => "vi",
        "th" | "tha" | "thai" => "th",
        "he" | "heb" | "iw" | "hebrew" => "he",
        "el" | "gre" | "ell" | "greek" => "el",
        "sv" | "swe" | "swedish" => "sv",
        "no" | "nor" | "nob" | "nno" | "norwegian" => "no",
        "da" | "dan" | "danish" => "da",
        "fi" | "fin" | "finnish" => "fi",
        "cs" | "cze" | "ces" | "czech" => "cs",
        "ro" | "rum" | "ron" | "romanian" => "ro",
        "hu" | "hun" | "hungarian" => "hu",
        "uk" | "ukr" | "ukrainian" => "uk",
        "id" | "ind" | "indonesian" => "id",
        "hi" | "hin" | "hindi" => "hi",
        "sk" | "slo" | "slk" | "slovak" => "sk",
        "bg" | "bul" | "bulgarian" => "bg",
        "hr" | "hrv" | "croatian" => "hr",
        "sr" | "srp" | "serbian" => "sr",
        other if other.len() == 2 && other.bytes().all(|b| b.is_ascii_alphabetic()) => other,
        _ => return None,
    };
    Some(mapped.to_string())
}

/// The subtitle format a URL names, like the brain's OpenSubtitles path.
fn subtitle_format(url: &Url) -> &'static str {
    let path = url.path().to_ascii_lowercase();
    if path.ends_with(".vtt") || path.ends_with(".vtt.gz") {
        "vtt"
    } else if [".ass", ".ssa", ".ass.gz", ".ssa.gz"]
        .iter()
        .any(|ext| path.ends_with(ext))
    {
        "ass"
    } else {
        "srt"
    }
}

/// `(hearing impaired, forced)` from the entry id and URL, with the
/// heuristics the OpenSubtitles path uses. Only the flags leave the host.
fn subtitle_flags(id: Option<&str>, url: &Url) -> (bool, bool) {
    let meta = format!("{} {}", id.unwrap_or_default(), url.as_str()).to_ascii_lowercase();
    let hearing_impaired = meta.contains("sdh")
        || meta.contains(".hi.")
        || meta.contains("_hi_")
        || meta.contains("hearing");
    (hearing_impaired, meta.contains("forced"))
}

// ---------------------------------------------------------------------------
// Bounded decoding: {"subtitles":[{"id","url","lang"}, ...]}
// ---------------------------------------------------------------------------

/// One kept entry: a URL within [`MAX_SUBTITLE_LINK_BYTES`], a wanted
/// language, and the flags derived from its id.
#[derive(Debug)]
pub(crate) struct WireSubtitle {
    url: String,
    lang: String,
    id: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct WireSubtitles {
    entries: Vec<WireSubtitle>,
    /// Every element of the `subtitles` array.
    total: usize,
}

/// One element: `(id, url, lang)` for objects, `None` otherwise.
struct MaybeSubtitle(Option<(Option<String>, Option<String>, Option<String>)>);

impl<'de> de::Deserialize<'de> for MaybeSubtitle {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        type Fields = Option<(Option<String>, Option<String>, Option<String>)>;
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Fields;
            lenient_visitor!(Fields);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Fields, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Fields, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Fields, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Fields, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Fields, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
                let (mut id, mut url, mut lang) = (None, None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => id = map.next_value::<LenientStr>()?.0,
                        "url" => url = map.next_value::<LenientStr>()?.0,
                        "lang" => lang = map.next_value::<LenientStr>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(Some((id, url, lang)))
            }
        }
        d.deserialize_any(V).map(MaybeSubtitle)
    }
}

/// The `subtitles` array, keeping up to [`MAX_ADDON_SUBTITLES`] entries in
/// a wanted language (any language when `langs` is empty).
struct ListSeed<'a> {
    langs: &'a [String],
}

impl<'de> DeserializeSeed<'de> for ListSeed<'_> {
    type Value = WireSubtitles;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<WireSubtitles, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ListSeed<'_> {
    type Value = WireSubtitles;
    lenient_visitor!(WireSubtitles);
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireSubtitles, A::Error> {
        drain_map(map).map(|_| WireSubtitles::default())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireSubtitles, A::Error> {
        let mut out = WireSubtitles::default();
        loop {
            if out.entries.len() >= MAX_ADDON_SUBTITLES {
                if seq.next_element::<IgnoredAny>()?.is_none() {
                    break;
                }
            } else {
                match seq.next_element::<MaybeSubtitle>()? {
                    None => break,
                    Some(MaybeSubtitle(Some((id, Some(url), Some(lang)))))
                        if url.len() <= MAX_SUBTITLE_LINK_BYTES =>
                    {
                        if let Some(lang) = normalize_subtitle_lang(&lang)
                            && (self.langs.is_empty() || self.langs.contains(&lang))
                        {
                            out.entries.push(WireSubtitle { url, lang, id });
                        }
                    }
                    Some(_) => {}
                }
            }
            out.total += 1;
        }
        Ok(out)
    }
}

/// The response object; the last `subtitles` key wins, like a JSON object.
struct EnvelopeSeed<'a> {
    langs: &'a [String],
}

impl<'de> DeserializeSeed<'de> for EnvelopeSeed<'_> {
    type Value = WireSubtitles;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<WireSubtitles, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for EnvelopeSeed<'_> {
    type Value = WireSubtitles;
    lenient_visitor!(WireSubtitles);
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<WireSubtitles, E> {
        Ok(WireSubtitles::default())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireSubtitles, A::Error> {
        drain_seq(seq).map(|_| WireSubtitles::default())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireSubtitles, A::Error> {
        let mut out = WireSubtitles::default();
        while let Some(key) = map.next_key::<String>()? {
            if key == "subtitles" {
                out = map.next_value_seed(ListSeed { langs: self.langs })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }
}

pub(crate) fn decode_subtitles(body: &[u8], langs: &[String]) -> Result<WireSubtitles, AddonError> {
    let mut de = serde_json::Deserializer::from_slice(body);
    let decoded = EnvelopeSeed { langs }
        .deserialize(&mut de)
        .map_err(|_| AddonError::InvalidResponse)?;
    de.end().map_err(|_| AddonError::InvalidResponse)?;
    Ok(decoded)
}

// ---------------------------------------------------------------------------
// Subtitle tickets
// ---------------------------------------------------------------------------

/// What a subtitle ticket stands for. Secret (holds the URL).
#[derive(Clone)]
pub(crate) struct SubtitleEntry {
    addon_id: String,
    /// The addon's normalized base URL when the ticket was minted: the
    /// ticket only resolves while the addon is configured with it.
    addon_base: Arc<str>,
    url: Url,
    created: Instant,
}

impl std::fmt::Debug for SubtitleEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleEntry")
            .field("addon_id", &self.addon_id)
            .finish_non_exhaustive()
    }
}

/// Host-side store of addon subtitle URLs behind HMAC tickets (per-boot
/// key, [`SUBTITLE_TICKET_TTL`], at most [`MAX_SUBTITLE_TICKETS`], oldest
/// evicted first). The same URL of the same addon keeps its ticket.
pub(crate) struct SubtitleTickets {
    key: [u8; 32],
    entries: HashMap<String, SubtitleEntry>,
    /// Insertion/refresh records; stale records are skipped when pruning.
    order: VecDeque<(String, Instant)>,
}

impl std::fmt::Debug for SubtitleTickets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleTickets")
            .field("len", &self.entries.len())
            .finish()
    }
}

/// A well-formed ticket: 32 lowercase hex characters.
pub(crate) fn valid_ticket(ticket: &str) -> bool {
    ticket.len() == 32
        && ticket
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl SubtitleTickets {
    /// A store with a fresh per-boot key; `None` without system randomness.
    pub(crate) fn new() -> Option<Self> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).ok()?;
        Some(Self {
            key,
            entries: HashMap::new(),
            order: VecDeque::new(),
        })
    }

    fn prune(&mut self, now: Instant) {
        while let Some((id, at)) = self.order.front() {
            match self.entries.get(id) {
                Some(entry) if entry.created != *at => {}
                Some(entry)
                    if now.duration_since(entry.created) < SUBTITLE_TICKET_TTL
                        && self.entries.len() <= MAX_SUBTITLE_TICKETS =>
                {
                    break;
                }
                Some(_) => {
                    self.entries.remove(id);
                }
                None => {}
            }
            self.order.pop_front();
        }
        if self.order.len() > 4 * MAX_SUBTITLE_TICKETS {
            let mut live: Vec<_> = self
                .entries
                .iter()
                .map(|(id, e)| (id.clone(), e.created))
                .collect();
            live.sort_by_key(|(_, at)| *at);
            self.order = live.into();
        }
    }

    /// The ticket for `url` of `addon` (minting or refreshing its entry).
    pub(crate) fn mint(&mut self, addon: &StremioAddon, url: &Url) -> String {
        let base = addon.url.secret_str();
        let mac = hmac_sha256(
            &self.key,
            &[
                b"subtitle",
                addon.id.as_bytes(),
                base.as_bytes(),
                url.as_str().as_bytes(),
            ],
        );
        let ticket: String = mac[..16].iter().map(|b| format!("{b:02x}")).collect();
        let now = Instant::now();
        match self.entries.get_mut(&ticket) {
            Some(entry) => entry.created = now,
            None => {
                let addon_base = self
                    .entries
                    .values()
                    .find(|e| &*e.addon_base == base)
                    .map(|e| e.addon_base.clone())
                    .unwrap_or_else(|| Arc::from(base));
                let entry = SubtitleEntry {
                    addon_id: addon.id.clone(),
                    addon_base,
                    url: url.clone(),
                    created: now,
                };
                self.entries.insert(ticket.clone(), entry);
            }
        }
        self.order.push_back((ticket.clone(), now));
        self.prune(now);
        ticket
    }

    pub(crate) fn get(&self, ticket: &str) -> Option<SubtitleEntry> {
        self.entries
            .get(ticket)
            .filter(|e| e.created.elapsed() < SUBTITLE_TICKET_TTL)
            .cloned()
    }

    /// Drop the tickets of addons that are no longer configured as minted.
    pub(crate) fn retain(&mut self, mut live: impl FnMut(&str, &str) -> bool) {
        self.entries
            .retain(|_, entry| live(&entry.addon_id, &entry.addon_base));
        let entries = &self.entries;
        self.order.retain(|(id, _)| entries.contains_key(id));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

// ---------------------------------------------------------------------------
// Search and fetch
// ---------------------------------------------------------------------------

/// Query every configured addon whose `subtitles` resource accepts one of
/// `target`'s pairs, concurrently, each under its own timeout (a cold
/// manifest is waited for, bounded by [`cold_wait`], inside that budget).
/// Results come back in addon (id) order, then upstream order.
pub(crate) async fn search(
    inner: &Inner,
    target: &ScrapeTarget,
    langs: &[String],
) -> Vec<AddonSubtitle> {
    let addons = inner.routes().addons.clone();
    if addons.is_empty() {
        return Vec::new();
    }
    let Ok(candidates) = crate::addon_caps::candidates(target) else {
        return Vec::new();
    };
    let candidates = Arc::new(candidates);
    let langs: Arc<[String]> = langs.into();
    let mut set = JoinSet::new();
    for (order, addon) in addons.iter().cloned().enumerate() {
        let transport = inner.addon_transports.for_scope(addon.scope);
        let (cache, permits, tickets) = (
            inner.caps.clone(),
            inner.addon_permits.clone(),
            inner.subtitle_tickets.clone(),
        );
        let (candidates, langs) = (candidates.clone(), langs.clone());
        set.spawn(async move {
            let lookup = async {
                let caps = caps_for(
                    &cache,
                    &addon,
                    &transport,
                    Cold::Wait(cold_wait(addon.timeout)),
                )
                .await;
                let Some(pair) = candidates.for_subtitles(caps.as_deref()) else {
                    return Ok(None);
                };
                let _permit = permits.acquire().await.map_err(|_| AddonError::Network)?;
                let url = addon.url.subtitles_url(&pair.target);
                let body = get_body(
                    transport.as_ref(),
                    url,
                    addon.scope,
                    addon.timeout,
                    MAX_SUBTITLE_LIST_BYTES,
                )
                .await?;
                let decoded = decode_subtitles(&body, &langs)?;
                drop(body);
                Ok(Some(admit(&addon, decoded, &tickets)))
            };
            let result = match tokio::time::timeout(addon.timeout, lookup).await {
                Ok(result) => result,
                Err(_) => Err(AddonError::Timeout(addon.timeout.as_millis() as u64)),
            };
            (order, result)
        });
    }
    let mut outcomes = Vec::with_capacity(addons.len());
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(outcome) => outcomes.push(outcome),
            // A JoinError's text can include a panic message: keep it out.
            Err(_) => tracing::warn!("addon subtitle task failed"),
        }
    }
    outcomes.sort_by_key(|(order, ..)| *order);
    let mut out = Vec::new();
    for (order, result) in outcomes {
        match result {
            Ok(Some(found)) => {
                tracing::debug!(
                    addon_index = order,
                    subtitles = found.len(),
                    "addon subtitles found"
                );
                out.extend(found);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(addon_index = order, error = %err, "addon subtitle search failed")
            }
        }
    }
    out
}

/// Admit decoded entries (link rules of [`crate::addons::admit_link`]) and
/// mint one ticket per distinct URL.
fn admit(
    addon: &StremioAddon,
    decoded: WireSubtitles,
    tickets: &std::sync::Mutex<SubtitleTickets>,
) -> Vec<AddonSubtitle> {
    let mut tickets = tickets.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<AddonSubtitle> = Vec::with_capacity(decoded.entries.len());
    for entry in decoded.entries {
        let Some(url) =
            crate::addons::admit_link(&addon.url, addon.scope, &entry.url, MAX_SUBTITLE_LINK_BYTES)
        else {
            continue;
        };
        let ticket = tickets.mint(addon, &url);
        if out.iter().any(|s| s.ticket == ticket) {
            continue;
        }
        let (hearing_impaired, forced) = subtitle_flags(entry.id.as_deref(), &url);
        out.push(AddonSubtitle {
            addon_id: addon.id.clone(),
            lang: entry.lang,
            format: subtitle_format(&url),
            ticket,
            hearing_impaired,
            forced,
        });
    }
    out
}

/// The live ticket's addon (still configured with the URL it was minted
/// under) and subtitle URL.
fn live_entry(inner: &Inner, ticket: &str) -> Option<(Arc<StremioAddon>, Url)> {
    if !valid_ticket(ticket) {
        return None;
    }
    let entry = inner
        .subtitle_tickets
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(ticket)?;
    let addon = inner
        .routes()
        .addons
        .iter()
        .find(|a| a.id == entry.addon_id && a.url.secret_str() == &*entry.addon_base)
        .cloned()?;
    Some((addon, entry.url))
}

pub(crate) fn is_live(inner: &Inner, ticket: &str) -> bool {
    live_entry(inner, ticket).is_some()
}

/// Fetch a ticket's subtitle file: `Ok(None)` for an unknown, expired or
/// changed ticket (the caller's 404), `Err` for a failed fetch (its 502).
/// `accept: */*`, a [`MAX_SUBTITLE_FILE_BYTES`] cap enforced while
/// streaming, same-origin redirects only (the addon transports), and the
/// raw bytes: the caller normalizes encodings.
pub(crate) async fn fetch(
    inner: &Inner,
    ticket: &str,
) -> Result<Option<FetchedSubtitle>, AddonError> {
    if !is_live(inner, ticket) {
        return Ok(None);
    }
    let fetch = async {
        let _permit = inner
            .addon_permits
            .acquire()
            .await
            .map_err(|_| AddonError::Network)?;
        // Admitted: the credentials and ticket in force as the request goes
        // out. A rotation during the download must not retire the secrets
        // the response is checked for.
        let secrets = inner.context().secret_matcher.clone();
        let Some((addon, url)) = live_entry(inner, ticket) else {
            return Ok(None);
        };
        let scope = link_scope(&addon.url, addon.scope, &url);
        if !link_reachable(&url, scope) {
            return Err(AddonError::Blocked);
        }
        let transport = inner.addon_transports.for_scope(scope);
        let result = get_raw(
            transport.as_ref(),
            url,
            scope,
            SUBTITLE_FETCH_TIMEOUT,
            MAX_SUBTITLE_FILE_BYTES,
            "*/*",
        )
        .await;
        if let Err(err) = &result {
            tracing::warn!(error = %err, "addon subtitle fetch failed");
        }
        result.map(|bytes| {
            Some(FetchedSubtitle {
                bytes: Arc::from(bytes),
                secrets,
            })
        })
    };
    match tokio::time::timeout(SUBTITLE_FETCH_TIMEOUT, fetch).await {
        Ok(result) => result,
        Err(_) => Err(AddonError::Timeout(
            SUBTITLE_FETCH_TIMEOUT.as_millis() as u64
        )),
    }
}

/// A downloaded addon subtitle and the secret set in force when it was
/// requested.
pub struct FetchedSubtitle {
    pub bytes: Arc<[u8]>,
    secrets: Arc<crate::policy::SecretMatcher>,
}

impl std::fmt::Debug for FetchedSubtitle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchedSubtitle")
            .field("len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// A cloneable handle the brain's subtitle registry keeps to fetch addon
/// subtitles by ticket (it never sees a URL).
#[derive(Clone)]
pub struct AddonSubtitleSource {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for AddonSubtitleSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AddonSubtitleSource")
    }
}

impl AddonSubtitleSource {
    /// True while `ticket` resolves (known, unexpired, addon unchanged).
    pub fn is_live(&self, ticket: &str) -> bool {
        is_live(&self.inner, ticket)
    }

    /// See [`crate::PluginHost::fetch_addon_subtitle`].
    pub async fn fetch(&self, ticket: &str) -> Result<Option<FetchedSubtitle>, AddonError> {
        fetch(&self.inner, ticket).await
    }

    /// True when decoded subtitle content (decompressed and transcoded to
    /// UTF-8, exactly what would be served) spells any secret configured
    /// now — an addon's config, a debrid key — literally, form-encoded or
    /// through `%XX` / `\uXXXX` escapes. Such a file is refused, never cached.
    pub fn reveals_secret(&self, decoded: &[u8]) -> bool {
        self.inner.context().secret_matcher.contains(decoded)
    }

    /// One validation against one credential snapshot: whether `decoded`
    /// (the exact bytes to be served) spells no secret configured when
    /// `fetched` was requested (if given) or in the snapshot, and `ticket`
    /// still resolves. Returns that snapshot's generation on success; the
    /// caller publishes only while the generation is unchanged.
    pub fn validate(
        &self,
        fetched: Option<&FetchedSubtitle>,
        decoded: &[u8],
        ticket: &str,
    ) -> Validation {
        let ctx = self.inner.context();
        if fetched.is_some_and(|f| f.secrets.contains(decoded))
            || ctx.secret_matcher.contains(decoded)
        {
            return Validation::RevealsSecret;
        }
        if !self.is_live(ticket) {
            return Validation::Gone;
        }
        Validation::Clean {
            generation: ctx.generation,
        }
    }

    /// The credential generation: content checked under another one is
    /// checked again before it is served.
    pub fn generation(&self) -> u64 {
        self.inner.context().generation
    }
}

/// [`AddonSubtitleSource::validate`]'s verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validation {
    /// Spells a secret: refused, never cached.
    RevealsSecret,
    /// The ticket no longer resolves (its addon changed or was removed).
    Gone,
    /// Clean under the credential snapshot of `generation`.
    Clean { generation: u64 },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::{DEFAULT_ADDON_TIMEOUT, NetworkScope, normalize_addon_url};

    fn langs(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn decoder_keeps_wanted_languages_within_the_cap() {
        let body = br#"{"subtitles":[
            {"id":"1","url":"https://subs.example.com/1.srt","lang":"eng"},
            {"id":"2","url":"https://subs.example.com/2.srt","lang":"spa"},
            {"id":"3","url":"https://subs.example.com/3.vtt","lang":"en-US"},
            {"url":"https://subs.example.com/4.srt"},
            {"lang":"eng"},
            5, "x", null, [1],
            {"id":"6","url":"https://subs.example.com/6.srt","lang":"und"}
        ],"other":{"deep":[1,2,3]}}"#;
        let decoded = decode_subtitles(body, &langs(&["en"])).unwrap();
        assert_eq!(decoded.total, 10);
        let urls: Vec<&str> = decoded.entries.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://subs.example.com/1.srt",
                "https://subs.example.com/3.vtt"
            ]
        );
        assert!(decoded.entries.iter().all(|e| e.lang == "en"));
        assert_eq!(
            decode_subtitles(body, &[]).unwrap().entries.len(),
            3,
            "no filter keeps every known language"
        );
        // Wanted entries past hundreds of others are still found; the cap
        // applies to kept entries only.
        let mut many: Vec<String> = (0..400)
            .map(|i| format!(r#"{{"url":"https://s.example.com/{i}.srt","lang":"fre"}}"#))
            .collect();
        many.extend(
            (0..150).map(|i| format!(r#"{{"url":"https://s.example.com/e{i}.srt","lang":"eng"}}"#)),
        );
        let body = format!(r#"{{"subtitles":[{}]}}"#, many.join(","));
        let decoded = decode_subtitles(body.as_bytes(), &langs(&["en"])).unwrap();
        assert_eq!(
            (decoded.entries.len(), decoded.total),
            (MAX_ADDON_SUBTITLES, 550)
        );
        // Over-long URLs are dropped at decode time; the last key wins.
        let long = format!(
            r#"{{"subtitles":[{{"url":"https://s.example.com/{}","lang":"en"}}]}}"#,
            "a".repeat(3000)
        );
        assert!(
            decode_subtitles(long.as_bytes(), &[])
                .unwrap()
                .entries
                .is_empty()
        );
        let twice =
            br#"{"subtitles":[{"url":"https://s.example.com/1.srt","lang":"en"}],"subtitles":7}"#;
        assert!(decode_subtitles(twice, &[]).unwrap().entries.is_empty());
        for bad in [
            &b"{not json"[..],
            br#"{"subtitles":[1,2"#,
            br#"{} trailing"#,
        ] {
            assert_eq!(
                decode_subtitles(bad, &[]).unwrap_err(),
                AddonError::InvalidResponse
            );
        }
    }

    #[test]
    fn formats_flags_and_languages() {
        let url = |s: &str| Url::parse(s).unwrap();
        assert_eq!(
            subtitle_format(&url("https://s.example.com/a.VTT?x=1")),
            "vtt"
        );
        assert_eq!(
            subtitle_format(&url("https://s.example.com/a.ssa.gz")),
            "ass"
        );
        assert_eq!(
            subtitle_format(&url("https://s.example.com/download/123")),
            "srt"
        );
        assert_eq!(
            subtitle_flags(Some("eng-SDH"), &url("https://s.example.com/1")),
            (true, false)
        );
        assert_eq!(
            subtitle_flags(None, &url("https://s.example.com/x.forced.srt")),
            (false, true)
        );
        assert_eq!(normalize_subtitle_lang("pob").as_deref(), Some("pt"));
        assert_eq!(normalize_subtitle_lang(" ENG ").as_deref(), Some("en"));
        assert_eq!(normalize_subtitle_lang("klingon"), None);
    }

    fn addon(id: &str, base: &str, scope: NetworkScope) -> StremioAddon {
        StremioAddon {
            id: id.into(),
            name: id.into(),
            url: normalize_addon_url(base, scope).unwrap(),
            scope,
            timeout: DEFAULT_ADDON_TIMEOUT,
            from_env: false,
            allow_p2p_engine: false,
            incarnation: 1,
        }
    }

    #[test]
    fn tickets_are_stable_bounded_and_scoped_to_their_addon() {
        let aio = addon(
            "aio",
            "https://aio.example.com/SECRETCONFIGSECRETCONFIG",
            NetworkScope::Public,
        );
        let url = Url::parse("https://subs.example.com/SECRETCONFIGSECRETCONFIG/1.srt").unwrap();
        let mut store = SubtitleTickets::new().unwrap();
        let first = store.mint(&aio, &url);
        assert!(valid_ticket(&first));
        assert_eq!(
            store.mint(&aio, &url),
            first,
            "the same URL keeps its ticket"
        );
        assert_eq!(store.len(), 1);
        assert_ne!(
            SubtitleTickets::new().unwrap().mint(&aio, &url),
            first,
            "tickets depend on the per-boot key"
        );
        let entry = store.get(&first).unwrap();
        assert!(!format!("{entry:?} {store:?}").contains("SECRET"));
        for n in 0..MAX_SUBTITLE_TICKETS + 10 {
            store.mint(
                &aio,
                &Url::parse(&format!("https://subs.example.com/{n}.srt")).unwrap(),
            );
        }
        assert_eq!(store.len(), MAX_SUBTITLE_TICKETS);
        assert!(
            store.get(&first).is_none(),
            "oldest tickets are evicted first"
        );
        let bases: std::collections::HashSet<*const u8> = store
            .entries
            .values()
            .map(|e| e.addon_base.as_ptr())
            .collect();
        assert_eq!(bases.len(), 1, "one shared copy of the addon base URL");
        store.retain(|id, _| id != "aio");
        assert_eq!((store.len(), store.order.len()), (0, 0));
        for bad in [
            "",
            "ABCDEF0123456789abcdef0123456789",
            "0123456789abcdef0123456789abcde",
            "../etc/passwd",
        ] {
            assert!(!valid_ticket(bad), "{bad}");
        }
    }

    #[test]
    fn subtitle_links_follow_the_addon_network_rules() {
        let decoded = |urls: &[&str]| WireSubtitles {
            entries: urls
                .iter()
                .map(|u| WireSubtitle {
                    url: u.to_string(),
                    lang: "en".into(),
                    id: None,
                })
                .collect(),
            total: urls.len(),
        };
        let store = std::sync::Mutex::new(SubtitleTickets::new().unwrap());
        let public = addon("aio", "https://aio.example.com/cfg", NetworkScope::Public);
        let kept = admit(
            &public,
            decoded(&[
                "https://subs.example.com/1.srt",
                "https://subs.example.com/1.srt",
                "http://subs.example.com/2.srt",
                "https://192.168.1.4/3.srt",
                "https://u:p@subs.example.com/4.srt",
                "https://localhost/5.srt",
                "not a url",
            ]),
            &store,
        );
        assert_eq!(
            kept.len(),
            1,
            "public https only; duplicates share one ticket"
        );
        // A LAN opt-in covers the addon's own host and port only.
        let lan = addon(
            "lan",
            "http://192.168.1.20:8000/cfg",
            NetworkScope::PrivateOptIn,
        );
        let kept = admit(
            &lan,
            decoded(&[
                "http://192.168.1.20:8000/subs/1.srt",
                "http://192.168.1.21:8000/subs/2.srt",
                "http://127.0.0.1:7070/api/v1/admin/x",
                "http://192.168.1.20:8001/subs/3.srt",
                "https://subs.example.com/4.vtt",
            ]),
            &store,
        );
        let formats: Vec<&str> = kept.iter().map(|s| s.format).collect();
        assert_eq!(
            formats,
            ["srt", "vtt"],
            "own host:port over http, and public https elsewhere"
        );
    }
}
