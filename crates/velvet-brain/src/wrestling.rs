//! Stage 4B: opt-in pro wrestling (v1).
//!
//! Wrestling is a fourth library section ([`WorkDomain::Wrestling`]) that a
//! household has to turn on. Until it does, nothing about it exists:
//!
//! * The flag lives in its **own** `brain_kv` key ([`WRESTLING_KV_KEY`]),
//!   never in `household:prefs:v1` (writing that key flips its `is_default`
//!   and would break the TV's `only_if_default` Lights-out migration). It is
//!   mirrored in an `AtomicBool` on `BrainState` so every request reads it
//!   for free.
//! * `GET /api/v1/home`, `GET /api/v1/discovery` and
//!   `GET /api/v1/household/prefs` stay byte-identical while it is off;
//!   lenses default to [`WorkDomain::CORE`] and refuse `domain=wrestling`;
//!   recall and search drop wrestling works and promotion entities; every
//!   `/api/v1/wrestling/*` route but `settings` is a 404; nothing is seeded,
//!   warmed or fetched.
//! * Turning it off hides everything immediately and never deletes watch
//!   progress or history.
//!
//! The catalog is a curated in-repo registry of flagship weekly shows
//! (`EntityKind::Series`) and premium live events (`EntityKind::Special`,
//! Night 1 / Night 2 as distinct entries), seeded into the works graph the
//! first time the section is enabled.
//!
//! Playback is spoiler-safe and date-first: release names are matched by
//! air date (±1 day for the US-ET / UTC rollover), shoulder programming
//! (pre-shows, recaps, press conferences, ...) and the wrong night of a
//! two-night event are never autoplayed, episode lists are newest-first with
//! neutral titles and no overviews or stills, and Up Next never slides over
//! a finish.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Result;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Datelike, NaiveDate, Utc, Weekday};
use serde::{Deserialize, Serialize};
use velvet_proto::lenses::{EvidenceAlias, EvidenceIds, WorkEvidence};
use velvet_proto::{
    DiscoveryCatalog, DiscoveryCategory, EntityHop, EntityKind, EpisodeItem, ExternalIds,
    FeedPageResponse, MediaItem, MediaKind, NextUpEpisode, WorkDomain, WorkRecord, WorkStatus,
};

use crate::BrainState;
use crate::http::api_error;

/// `brain_kv` key holding `{"enabled":bool,"rev":u64}`. Deliberately not
/// `household:prefs:v1` (see the module docs).
pub const WRESTLING_KV_KEY: &str = "wrestling:enabled:v1";

/// The section's rail / feed / category key.
pub const SECTION: &str = "wrestling";

/// Home rail holding wrestling Continue Watching cards (only when enabled).
pub const CONTINUE_RAIL: &str = "continue-wrestling";

// ---------------------------------------------------------------------------
// The opt-in flag
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Stored {
    enabled: bool,
    #[serde(default)]
    rev: u64,
}

/// `GET|POST /api/v1/wrestling/settings` body and the `wrestling_prefs`
/// WebSocket event's payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WrestlingPrefs {
    pub enabled: bool,
    /// 0 until the household first sets the flag.
    pub rev: u64,
}

/// `POST /api/v1/wrestling/settings` body.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WrestlingPatch {
    pub enabled: bool,
}

fn parse_stored(raw: &str) -> WrestlingPrefs {
    match serde_json::from_str::<Stored>(raw) {
        Ok(stored) => WrestlingPrefs {
            enabled: stored.enabled,
            rev: stored.rev,
        },
        Err(err) => {
            tracing::warn!(error = %err, "unreadable wrestling prefs; answering off");
            WrestlingPrefs::default()
        }
    }
}

/// The stored flag straight from the database (startup and settings reads).
pub async fn load_from_db(db: &velvet_db::VelvetDb) -> Result<WrestlingPrefs> {
    Ok(db
        .kv_get(WRESTLING_KV_KEY)
        .await?
        .map(|raw| parse_stored(&raw))
        .unwrap_or_default())
}

pub async fn load(state: &BrainState) -> Result<WrestlingPrefs> {
    load_from_db(&state.db).await
}

/// Store `enabled` (bumping the revision), mirror it into the hot flag,
/// drop cached payloads, tell every screen, and seed the registry the first
/// time the section turns on. Setting the current value writes nothing.
pub async fn set_enabled(state: &Arc<BrainState>, enabled: bool) -> Result<WrestlingPrefs> {
    let _write = state.wrestling_write.lock().await;
    let current = load(state).await?;
    if current.enabled == enabled {
        state.wrestling_enabled.store(enabled, Ordering::Release);
        return Ok(current);
    }
    let prefs = WrestlingPrefs {
        enabled,
        rev: current.rev.saturating_add(1),
    };
    let stored = Stored {
        enabled,
        rev: prefs.rev,
    };
    state
        .db
        .kv_set(WRESTLING_KV_KEY, &serde_json::to_string(&stored)?)
        .await?;
    state.wrestling_enabled.store(enabled, Ordering::Release);
    state.invalidate_home_payload();
    state.hub.broadcast_wrestling_prefs(&prefs);
    if enabled {
        // Lazy seeding: only ever on an off → on transition, never at startup.
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(err) = seed_registry(&state).await {
                tracing::warn!(error = %format!("{err:#}"), "wrestling registry seed failed");
            }
        });
    }
    Ok(prefs)
}

/// `{"type":"wrestling_prefs","enabled":bool,"rev":u64}`.
pub(crate) fn prefs_message(prefs: &WrestlingPrefs) -> String {
    serde_json::json!({
        "type": "wrestling_prefs",
        "enabled": prefs.enabled,
        "rev": prefs.rev,
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// Curated registry
// ---------------------------------------------------------------------------

/// A wrestling promotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Promotion {
    Wwe,
    Aew,
    Tna,
    Njpw,
}

impl Promotion {
    pub const ALL: [Self; 4] = [Self::Wwe, Self::Aew, Self::Tna, Self::Njpw];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Wwe => "wwe",
            Self::Aew => "aew",
            Self::Tna => "tna",
            Self::Njpw => "njpw",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Wwe => "WWE",
            Self::Aew => "AEW",
            Self::Tna => "TNA",
            Self::Njpw => "NJPW",
        }
    }

    /// Lowercase names a studio / network entity of this promotion goes by.
    const fn names(self) -> &'static [&'static str] {
        match self {
            Self::Wwe => &[
                "wwe",
                "world wrestling entertainment",
                "world wrestling federation",
                "wwf",
                "wwe network",
            ],
            Self::Aew => &["aew", "all elite wrestling"],
            Self::Tna => &[
                "tna",
                "tna wrestling",
                "total nonstop action wrestling",
                "impact wrestling",
                "total nonstop action",
            ],
            Self::Njpw => &[
                "njpw",
                "new japan pro-wrestling",
                "new japan pro wrestling",
                "njpw world",
            ],
        }
    }

    fn parse(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.slug() == slug)
    }
}

/// A flagship weekly show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeeklyShow {
    pub slug: &'static str,
    pub title: &'static str,
    /// Neutral episode-title prefix (`Raw · Mon 13 Apr 2026`).
    pub short: &'static str,
    pub promotion: Promotion,
    pub imdb: &'static str,
    /// TMDb **TV** id.
    pub tmdb: u64,
    pub weekday: Weekday,
    pub premiered: u16,
}

/// A premium live event (one night of it, for two-night events).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveEvent {
    pub slug: &'static str,
    pub title: &'static str,
    pub promotion: Promotion,
    /// Whole-event IMDb id (both nights share it), when IMDb has a clean one.
    pub imdb: Option<&'static str>,
    /// TMDb **movie** id.
    pub tmdb: u64,
    /// `(year, month, day)` in the promotion's local (US-ET for WWE/AEW/TNA) date.
    pub ymd: (i32, u32, u32),
    /// `Some(1)` / `Some(2)` for one night of a two-night event.
    pub night: Option<u8>,
}

impl LiveEvent {
    pub fn date(&self) -> NaiveDate {
        let (y, m, d) = self.ymd;
        NaiveDate::from_ymd_opt(y, m, d).expect("registry dates are valid")
    }
}

pub use registry::{EVENTS, WEEKLY_SHOWS};

mod registry;

pub fn weekly_show_by_tmdb(tmdb: u64) -> Option<&'static WeeklyShow> {
    WEEKLY_SHOWS.iter().find(|s| s.tmdb == tmdb)
}

pub fn event_by_tmdb(tmdb: u64) -> Option<&'static LiveEvent> {
    EVENTS.iter().find(|e| e.tmdb == tmdb)
}

fn by_imdb(imdb: &str) -> Option<Target> {
    WEEKLY_SHOWS
        .iter()
        .find(|s| s.imdb == imdb)
        .map(Target::Show)
        .or_else(|| {
            EVENTS
                .iter()
                .find(|e| e.imdb == Some(imdb))
                .map(Target::Event)
        })
}

/// A registry entry a request or card points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Show(&'static WeeklyShow),
    Event(&'static LiveEvent),
}

/// The registry entry behind a legacy media id (`series:<tmdb>`,
/// `show:<tmdb>`, `tv:<tmdb>`, `tmdb:tv:<tmdb>`, `movie:<tmdb>`,
/// `tmdb:movie:<tmdb>`, `imdb:tt...` or a bare `tt...`).
pub fn target_of_media_id(id: &str) -> Option<Target> {
    let id = id.trim();
    let (prefix, raw) = match id.rsplit_once(':') {
        Some((prefix, raw)) => (prefix, raw),
        None => ("", id),
    };
    if raw.starts_with("tt") {
        return by_imdb(raw);
    }
    let n: u64 = raw.parse().ok()?;
    match prefix {
        "series" | "show" | "tv" | "anime" | "tmdb:tv" => weekly_show_by_tmdb(n).map(Target::Show),
        "movie" | "tmdb:movie" => event_by_tmdb(n).map(Target::Event),
        _ => None,
    }
}

/// Is this media id a registry wrestling title?
pub fn is_wrestling_media_id(id: &str) -> bool {
    target_of_media_id(id).is_some()
}

/// First significant tokens that name a promotion's own programming.
const PROMOTION_TITLE_PREFIXES: &[&[&str]] = &[
    &["wwe"],
    &["wwf"],
    &["aew"],
    &["tna"],
    &["njpw"],
    &["impact", "wrestling"],
    &["all", "elite", "wrestling"],
    &["new", "japan", "pro", "wrestling"],
];

/// A title that opens with a promotion's name (`WWE Raw`, `AEW: Fight
/// Forever`): promotion programming outside the curated registry.
fn has_promotion_title(title: &str) -> bool {
    let tokens = tokens_of(title);
    PROMOTION_TITLE_PREFIXES.iter().any(|prefix| {
        tokens.len() >= prefix.len() && tokens.iter().zip(prefix.iter()).all(|(t, p)| t == p)
    })
}

/// Is this card wrestling (a registry title by id, external id or a
/// promotion-branded title, or a card for a wrestling work: wrestling-domain
/// works always carry the [`GENRE`] marker, `work:<id>` cards included)?
pub fn is_wrestling_item(item: &MediaItem) -> bool {
    if item.genres.iter().any(|g| g.eq_ignore_ascii_case(GENRE))
        || is_wrestling_media_id(&item.id)
        || item
            .progress
            .as_ref()
            .is_some_and(|p| is_wrestling_media_id(&p.media_id))
        || item
            .ids
            .imdb
            .as_deref()
            .is_some_and(|imdb| by_imdb(imdb).is_some())
    {
        return true;
    }
    if let Some(tmdb) = item.ids.tmdb {
        let hit = match item.kind {
            MediaKind::Movie => event_by_tmdb(tmdb).is_some(),
            MediaKind::Series | MediaKind::Anime => weekly_show_by_tmdb(tmdb).is_some(),
        };
        if hit {
            return true;
        }
    }
    has_promotion_title(&item.title)
}

/// A studio / network hop that is a wrestling promotion.
pub fn is_promotion_entity(hop: &EntityHop) -> bool {
    let name = hop.name.trim().to_ascii_lowercase();
    Promotion::ALL
        .iter()
        .any(|p| p.names().contains(&name.as_str()))
}

/// Is this work visible to a household with wrestling `enabled`?
pub fn work_visible(work: &WorkRecord, enabled: bool) -> bool {
    enabled || work.domain.is_core()
}

/// Drop wrestling cards when the section is off.
pub fn retain_visible(items: &mut Vec<MediaItem>, enabled: bool) {
    if !enabled {
        items.retain(|item| !is_wrestling_item(item));
    }
}

/// The work id a card stands for (`work_id`, or a native `work:<id>`).
fn card_work_id(item: &MediaItem) -> Option<i64> {
    item.work_id
        .or_else(|| {
            item.id
                .strip_prefix("work:")
                .and_then(|raw| raw.parse().ok())
        })
        .filter(|&id| id > 0)
}

/// [`retain_visible`] that also asks the works graph: a card whose work is
/// in the wrestling domain is dropped while the section is off, even when
/// the card itself (a cached `work:<id>` copy) carries no other marker.
pub async fn retain_visible_works(state: &BrainState, items: &mut Vec<MediaItem>) {
    let enabled = state.wrestling_enabled();
    retain_visible(items, enabled);
    if enabled {
        return;
    }
    let mut ids: Vec<i64> = items.iter().filter_map(card_work_id).collect();
    if ids.is_empty() {
        return;
    }
    ids.sort_unstable();
    ids.dedup();
    let hidden: HashSet<i64> = match state.db.get_works(&ids).await {
        Ok(works) => works
            .into_iter()
            .filter(|w| !w.domain.is_core())
            .map(|w| w.work_id)
            .collect(),
        Err(err) => {
            tracing::debug!(error = %err, "wrestling work visibility lookup failed");
            return;
        }
    };
    if !hidden.is_empty() {
        items.retain(|item| card_work_id(item).is_none_or(|id| !hidden.contains(&id)));
    }
}

/// Would fetching provider metadata for this title touch wrestling while
/// the section is off? Every warmup, ledger rebuild and hydration checks
/// this first, so a disabled section never reaches TMDb.
pub fn provider_blocked(enabled: bool, media_id: &str, kind: MediaKind, tmdb: Option<u64>) -> bool {
    if enabled {
        return false;
    }
    is_wrestling_media_id(media_id)
        || tmdb.is_some_and(|tmdb| match kind {
            MediaKind::Movie => event_by_tmdb(tmdb).is_some(),
            MediaKind::Series | MediaKind::Anime => weekly_show_by_tmdb(tmdb).is_some(),
        })
}

/// [`provider_blocked`] for a weekly show's TMDb id (Up Next ledgers).
pub fn show_fetch_blocked(enabled: bool, tmdb: u64) -> bool {
    !enabled && weekly_show_by_tmdb(tmdb).is_some()
}

// ---------------------------------------------------------------------------
// Release-name parsing: dates, shoulder-programming traps, nights
// ---------------------------------------------------------------------------

/// Lowercase alphanumeric tokens.
fn tokens_of(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn month_of(token: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let t = token.to_ascii_lowercase();
    if t.len() < 3 {
        return None;
    }
    let idx = MONTHS.iter().position(|m| t.starts_with(m))?;
    const FULL: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    // `apr`, `april`, `sept` and `sep` all count; `mayhem` does not.
    let ok = t.len() == 3 || FULL[idx] == t || (idx == 8 && t == "sept");
    ok.then_some(idx as u32 + 1)
}

/// `19`, `19th`, `1st`, `2nd`, `3rd` → the day number.
fn day_of(token: &str) -> Option<u32> {
    let digits = token.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &token[digits.len()..];
    if digits.is_empty() || digits.len() > 2 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !suffix.is_empty()
        && !matches!(
            suffix.to_ascii_lowercase().as_str(),
            "st" | "nd" | "rd" | "th"
        )
    {
        return None;
    }
    digits.parse().ok().filter(|d| (1..=31).contains(d))
}

fn year_of(token: &str) -> Option<i32> {
    (token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit()))
        .then(|| token.parse().ok())
        .flatten()
        .filter(|y| (1980..=2100).contains(y))
}

/// A raw token with the byte span of its source.
struct Span<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

fn spans(text: &str) -> Vec<Span<'_>> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push(Span {
                    text: &text[s..i],
                    start: s,
                    end: i,
                });
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push(Span {
            text: &text[s..],
            start: s,
            end: text.len(),
        });
    }
    out
}

/// Every air date written in a release name, in order of appearance
/// (deduplicated): `2026.04.13`, `2026-04-13`, `2026_04_13`, `2026 04 13`,
/// `20260413`, `13 Apr 2026`, `13th April 2026`, `Apr.13.2026`,
/// `April 13, 2026`.
pub fn extract_release_dates(text: &str) -> Vec<NaiveDate> {
    let toks = spans(text);
    // Numeric triples must be joined by exactly one date separator.
    let joined = |a: &Span<'_>, b: &Span<'_>| {
        let gap = &text[a.end..b.start];
        gap.len() == 1 && matches!(gap, "." | "-" | "_" | " " | "/")
    };
    // Word forms tolerate `, ` / `. ` between parts.
    let near = |a: &Span<'_>, b: &Span<'_>| {
        let gap = &text[a.end..b.start];
        !gap.is_empty()
            && gap.len() <= 2
            && gap
                .chars()
                .all(|c| matches!(c, '.' | '-' | '_' | ' ' | ','))
    };
    let mut out: Vec<NaiveDate> = Vec::new();
    let mut push = |d: Option<NaiveDate>| {
        if let Some(d) = d
            && !out.contains(&d)
        {
            out.push(d);
        }
    };
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        // YYYYMMDD
        if t.text.len() == 8 && t.text.bytes().all(|b| b.is_ascii_digit()) {
            let y = year_of(&t.text[..4]);
            let m: u32 = t.text[4..6].parse().unwrap_or(0);
            let d: u32 = t.text[6..].parse().unwrap_or(0);
            if let Some(date) = y.and_then(|y| NaiveDate::from_ymd_opt(y, m, d)) {
                push(Some(date));
                i += 1;
                continue;
            }
        }
        if i + 2 < toks.len() {
            let (a, b, c) = (&toks[i], &toks[i + 1], &toks[i + 2]);
            let numeric = |s: &Span<'_>| {
                (1..=2).contains(&s.text.len()) && s.text.bytes().all(|b| b.is_ascii_digit())
            };
            // YYYY.MM.DD
            if let Some(y) = year_of(a.text)
                && numeric(b)
                && numeric(c)
                && joined(a, b)
                && joined(b, c)
                && let Some(date) = NaiveDate::from_ymd_opt(
                    y,
                    b.text.parse().unwrap_or(0),
                    c.text.parse().unwrap_or(0),
                )
            {
                push(Some(date));
                i += 3;
                continue;
            }
            // 13 Apr 2026 / 13th April 2026
            if let (Some(d), Some(m), Some(y)) = (day_of(a.text), month_of(b.text), year_of(c.text))
                && near(a, b)
                && near(b, c)
                && let Some(date) = NaiveDate::from_ymd_opt(y, m, d)
            {
                push(Some(date));
                i += 3;
                continue;
            }
            // Apr.13.2026 / April 13, 2026
            if let (Some(m), Some(d), Some(y)) = (month_of(a.text), day_of(b.text), year_of(c.text))
                && near(a, b)
                && near(b, c)
                && let Some(date) = NaiveDate::from_ymd_opt(y, m, d)
            {
                push(Some(date));
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Shoulder programming that shares a show's or event's name but is never
/// the main card. Matched as whole-token phrases.
const TRAPS: &[&[&str]] = &[
    &["pre", "show"],
    &["preshow"],
    &["kickoff"],
    &["kick", "off"],
    &["countdown"],
    &["highlights"],
    &["recap"],
    &["post", "show"],
    &["postshow"],
    &["press", "conference"],
    &["presser"],
    &["watch", "along"],
    &["watchalong"],
    &["best", "of"],
    &["top", "10"],
    &["full", "match"],
    &["raw", "talk"],
    &["talking", "smack"],
    &["the", "bump"],
];

fn contains_phrase(tokens: &[String], phrase: &[&str]) -> bool {
    tokens.len() >= phrase.len()
        && tokens
            .windows(phrase.len())
            .any(|w| w.iter().zip(phrase).all(|(t, p)| t == p))
}

/// Does `raw` name shoulder programming (a pre-show, kickoff, countdown,
/// highlights, recap, post-show, press conference, watch-along, `best of`,
/// `top 10`, `full match`, `Raw Talk`, `Talking Smack`, `The Bump`) rather
/// than the card itself? A phrase the requested title itself contains
/// (`title_tokens`, lowercase) is exempt.
pub fn is_wrestling_trap(raw: &str, title_tokens: &[String]) -> bool {
    let tokens = tokens_of(raw);
    let title: Vec<String> = title_tokens.iter().map(|t| t.to_lowercase()).collect();
    TRAPS
        .iter()
        .any(|phrase| contains_phrase(&tokens, phrase) && !contains_phrase(&title, phrase))
}

/// `Night 1` / `Night.2` / `Night One` / `Night1` → the night.
pub fn night_of(text: &str) -> Option<u8> {
    let tokens = tokens_of(text);
    let number = |t: &str| match t {
        "1" | "one" | "i" => Some(1),
        "2" | "two" | "ii" => Some(2),
        _ => None,
    };
    for (i, t) in tokens.iter().enumerate() {
        if let Some(rest) = t.strip_prefix("night") {
            if rest.is_empty() {
                if let Some(n) = tokens.get(i + 1).and_then(|n| number(n)) {
                    return Some(n);
                }
            } else if let Some(n) = number(rest) {
                return Some(n);
            }
        }
    }
    None
}

/// What a wrestling playback request is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrestlingTarget {
    /// The episode's or event's air date.
    pub air_date: Option<NaiveDate>,
    /// The night of a two-night event.
    pub night: Option<u8>,
    /// Lowercase tokens of the requested title (trap exemptions).
    pub title_tokens: Vec<String>,
}

const WRESTLING_IGNORED_TITLE_TOKENS: &[&str] = &[
    "wwe",
    "wwf",
    "aew",
    "tna",
    "njpw",
    "roh",
    "wcw",
    "ecw",
    "pro",
    "wrestling",
    "night",
    "one",
    "two",
    "part",
    "the",
    "of",
    "a",
    "an",
    "and",
    "or",
];

/// Significant event/show identity tokens (dropping promotion prefixes, night markers,
/// stopwords, 4-digit years, and edition numerals like `39`/`41`/`xl` that torrents
/// often swap between Roman and Arabic or omit).
fn core_wrestling_tokens(title_tokens: &[String]) -> Vec<&str> {
    title_tokens
        .iter()
        .map(String::as_str)
        .filter(|t| {
            !WRESTLING_IGNORED_TITLE_TOKENS.contains(t)
                && !t.bytes().all(|b| b.is_ascii_digit())
                && !matches!(*t, "xl" | "xli" | "xlii" | "xliii" | "xxxix")
        })
        .collect()
}

fn token_matches_core(have: &str, core: &str) -> bool {
    if have == core {
        return true;
    }
    // Match joined edition suffixes like `wrestlemania41` against `wrestlemania`.
    core.len() >= 5
        && have.starts_with(core)
        && have[core.len()..].bytes().all(|b| b.is_ascii_digit())
}

fn release_matches_wrestling_title(parts: &[&str], title_tokens: &[String]) -> bool {
    let core = core_wrestling_tokens(title_tokens);
    if core.is_empty() {
        return true;
    }
    let have: Vec<String> = parts.iter().flat_map(|part| tokens_of(part)).collect();
    let missing = core
        .iter()
        .filter(|c| !have.iter().any(|h| token_matches_core(h, c)))
        .count();
    let allowed_missing = if core.len() >= 3 { 1 } else { 0 };
    missing <= allowed_missing
}

impl WrestlingTarget {
    pub fn new(air_date: Option<NaiveDate>, night: Option<u8>, title: &str) -> Self {
        Self {
            air_date,
            night,
            title_tokens: tokens_of(title),
        }
    }

    /// Date-first identity of one candidate, or `None` when the name says
    /// nothing wrestling-specific (the caller's generic rules apply).
    ///
    /// The label (`raw_title`'s first line) and the `filename` are read
    /// **separately**, and each one can veto on its own: a matching label
    /// never masks a filename that names another night or another date.
    ///
    /// * unrelated non-matching title (e.g. a mis-indexed movie under the same
    ///   IMDb id like `KillTonyMania 2026` on `Royal Rumble 2026`) → `Ambiguous`;
    /// * shoulder programming in either → `Ambiguous` (never autoplayed,
    ///   still pickable in Choose Source);
    /// * another night in either (or a label and a filename that disagree on
    ///   the night) → `Ambiguous`;
    /// * a date in either that is not within ±1 day of the air date (US-ET
    ///   vs UTC rollover) → `Ambiguous`; for one night of a two-night event
    ///   a nightless release must carry only the night's exact date (the
    ///   next day is the other night);
    /// * a matching date → `Exact`, whatever `SxxEyy` says;
    /// * one night of a two-night event with neither a night nor a date →
    ///   `Ambiguous` (it could be either night: never autoplayed).
    pub fn identity(
        &self,
        raw_title: &str,
        filename: Option<&str>,
    ) -> Option<velvet_ranker::IdentityTier> {
        use velvet_ranker::IdentityTier;
        let label = raw_title.lines().next().unwrap_or_default();
        let parts: Vec<&str> = std::iter::once(label)
            .chain(filename.filter(|f| !f.trim().is_empty()))
            .collect();
        if !release_matches_wrestling_title(&parts, &self.title_tokens) {
            return Some(IdentityTier::Ambiguous);
        }
        if parts
            .iter()
            .any(|part| is_wrestling_trap(part, &self.title_tokens))
        {
            return Some(IdentityTier::Ambiguous);
        }
        let nights: Vec<u8> = parts.iter().filter_map(|part| night_of(part)).collect();
        if nights.windows(2).any(|w| w[0] != w[1])
            || self
                .night
                .is_some_and(|want| nights.iter().any(|&got| got != want))
        {
            return Some(IdentityTier::Ambiguous);
        }
        let night_named = !nights.is_empty();
        let night_required = self.night.is_some();
        let dates: Vec<NaiveDate> = parts
            .iter()
            .flat_map(|part| extract_release_dates(part))
            .collect();
        let Some(air) = self.air_date else {
            return (night_required && !night_named && dates.is_empty())
                .then_some(IdentityTier::Ambiguous);
        };
        if dates.is_empty() {
            // If the release names a 4-digit year without a full calendar date, reject a different
            // year (allowing ±1 only for Dec 31 / Jan 1 UTC rollover).
            let years: Vec<i32> = parts
                .iter()
                .flat_map(|part| tokens_of(part))
                .filter(|t| t.len() == 4)
                .filter_map(|t| t.parse::<i32>().ok())
                .filter(|y| (1980..=2099).contains(y))
                .collect();
            let year_tol =
                if (air.month() == 1 && air.day() == 1) || (air.month() == 12 && air.day() == 31) {
                    1
                } else {
                    0
                };
            if !years.is_empty() && !years.iter().any(|y| (*y - air.year()).abs() <= year_tol) {
                return Some(IdentityTier::Ambiguous);
            }
            return (night_required && !night_named).then_some(IdentityTier::Ambiguous);
        }
        let tolerance = if night_required && !night_named { 0 } else { 1 };
        if dates
            .iter()
            .all(|d| (*d - air).num_days().abs() <= tolerance)
        {
            Some(IdentityTier::Exact)
        } else {
            Some(IdentityTier::Ambiguous)
        }
    }
}

/// The wrestling target of a stream request, if it is one. Reads only local
/// state (the registry and the cached season), never a provider.
pub(crate) async fn target_for_request(
    state: &BrainState,
    request: &velvet_proto::StreamResolveRequest,
) -> Option<WrestlingTarget> {
    let target = target_of_media_id(&request.media_id)
        .or_else(|| match (request.kind, request.ids.tmdb) {
            (MediaKind::Movie, Some(tmdb)) => event_by_tmdb(tmdb).map(Target::Event),
            (MediaKind::Series, Some(tmdb)) => weekly_show_by_tmdb(tmdb).map(Target::Show),
            _ => None,
        })
        .or_else(|| request.ids.imdb.as_deref().and_then(by_imdb))?;
    Some(match target {
        Target::Event(event) => WrestlingTarget::new(Some(event.date()), event.night, event.title),
        Target::Show(show) => {
            let air_date = match (request.season, request.episode) {
                (Some(season), Some(episode)) => {
                    crate::series::cached_episode_air_date(state, show.tmdb, season, episode).await
                }
                _ => None,
            };
            WrestlingTarget::new(air_date, None, show.title)
        }
    })
}

// ---------------------------------------------------------------------------
// Spoiler-safe episode lists
// ---------------------------------------------------------------------------

fn parse_date(raw: Option<&str>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(raw?.trim(), "%Y-%m-%d").ok()
}

/// `Raw · Mon 13 Apr 2026`, or `Raw · Episode 12` without a date.
pub fn neutral_episode_title(
    show: &WeeklyShow,
    air_date: Option<NaiveDate>,
    episode: u16,
) -> String {
    match air_date {
        Some(d) => format!("{} \u{00b7} {}", show.short, d.format("%a %-d %b %Y")),
        None => format!("{} \u{00b7} Episode {episode}", show.short),
    }
}

/// Seasons newest-first (the highest regular season first, Specials last).
pub fn sort_seasons_newest_first<T>(seasons: &mut [T], number: impl Fn(&T) -> u16) {
    seasons.sort_by_key(|s| match number(s) {
        0 => (1u8, 0u16),
        n => (0u8, u16::MAX - n),
    });
}

/// Present a weekly show's episodes spoiler-free: unaired episodes dropped,
/// newest first (`air_date DESC, episode DESC`), neutral dated titles, and
/// no overview or still (so neither TV nor Web Remote can show a finish).
pub fn present_episodes(show: &WeeklyShow, episodes: &mut Vec<EpisodeItem>, today: NaiveDate) {
    episodes.retain(|ep| parse_date(ep.air_date.as_deref()).is_none_or(|d| d <= today));
    episodes.sort_by(|a, b| {
        let (da, db) = (
            parse_date(a.air_date.as_deref()),
            parse_date(b.air_date.as_deref()),
        );
        db.cmp(&da)
            .then(b.season.cmp(&a.season))
            .then(b.episode.cmp(&a.episode))
    });
    for ep in episodes.iter_mut() {
        ep.title = neutral_episode_title(show, parse_date(ep.air_date.as_deref()), ep.episode);
        ep.overview = String::new();
        ep.still_path = None;
    }
}

fn in_progress(ep: &EpisodeItem) -> bool {
    ep.progress
        .as_ref()
        .is_some_and(|p| velvet_db::has_resume_point(p) && p.percent < 95.0)
}

/// Up Next for a weekly show over newest-first `episodes`: resume the most
/// recently played in-progress episode, else the newest aired unwatched
/// episode, else the newest episode. Never the show's first-ever episode
/// just because nothing was watched.
pub fn next_up(episodes: &[EpisodeItem]) -> Option<NextUpEpisode> {
    if let Some(ep) = episodes
        .iter()
        .filter(|ep| in_progress(ep))
        .max_by_key(|ep| ep.progress.as_ref().map(|p| p.last_played))
    {
        return Some(NextUpEpisode {
            season: ep.season,
            episode: ep.episode,
            title: ep.title.clone(),
            resume_secs: ep.progress.as_ref().map_or(0.0, |p| p.position_secs),
            is_resume: true,
        });
    }
    let pick = episodes
        .iter()
        .find(|ep| !ep.progress.as_ref().is_some_and(|p| p.watched))
        .or_else(|| episodes.first())?;
    Some(NextUpEpisode {
        season: pick.season,
        episode: pick.episode,
        title: pick.title.clone(),
        resume_secs: 0.0,
        is_resume: false,
    })
}

// ---------------------------------------------------------------------------
// Discovery and feeds
// ---------------------------------------------------------------------------

fn cat(id: &str, label: &str, group: &str) -> DiscoveryCategory {
    DiscoveryCategory {
        id: id.into(),
        label: label.into(),
        group: group.into(),
        section: SECTION.into(),
    }
}

/// `GET /api/v1/wrestling/discovery`: `This Week`, `Promotions`, `Shows`
/// and `Events` (mirrors `/api/v1/anime/discovery`).
pub fn discovery_catalog() -> DiscoveryCatalog {
    let mut categories = vec![cat("wrestling_this_week", "This Week", "this_week")];
    for p in Promotion::ALL {
        categories.push(cat(
            &format!("wrestling_promotion_{}", p.slug()),
            p.label(),
            "promotion",
        ));
    }
    categories.push(cat("wrestling_weekly", "Weekly Shows", "show"));
    categories.push(cat("wrestling_events", "All Events", "event"));
    for p in Promotion::ALL {
        if EVENTS.iter().any(|e| e.promotion == p) {
            categories.push(cat(
                &format!("wrestling_events_{}", p.slug()),
                p.label(),
                "event",
            ));
        }
    }
    DiscoveryCatalog { categories }
}

/// Feeds the wrestling section owns (`wrestling_*`, and the generic tab
/// feeds a TV builds for the section: `trending_wrestling`, ...).
pub fn is_wrestling_feed(feed: &str) -> bool {
    feed.starts_with("wrestling_") || feed.ends_with("_wrestling")
}

/// The genre every wrestling item carries, so a TV can tell a wrestling
/// show (no Up Next countdown) from any other series.
pub const GENRE: &str = "Wrestling";

/// Adds [`GENRE`] to `item` once.
pub fn tag_genre(item: &mut MediaItem) {
    if !item.genres.iter().any(|g| g.eq_ignore_ascii_case(GENRE)) {
        item.genres.push(GENRE.into());
    }
}

fn bare(id: String, kind: MediaKind, title: &str) -> MediaItem {
    let mut item = crate::connections::bare_item(id, kind, title.into());
    item.genres = vec![GENRE.into()];
    item
}

pub fn show_card(show: &WeeklyShow) -> MediaItem {
    let mut item = bare(
        format!("series:{}", show.tmdb),
        MediaKind::Series,
        show.title,
    );
    item.ids = ExternalIds {
        tmdb: Some(show.tmdb),
        imdb: Some(show.imdb.into()),
        trakt: None,
    };
    item.year = Some(show.premiered);
    item
}

pub fn event_card(event: &LiveEvent) -> MediaItem {
    let mut item = bare(
        format!("movie:{}", event.tmdb),
        MediaKind::Movie,
        event.title,
    );
    item.ids = ExternalIds {
        tmdb: Some(event.tmdb),
        imdb: event.imdb.map(Into::into),
        trakt: None,
    };
    item.year = u16::try_from(event.ymd.0).ok();
    item.premiered = Some(event.date().to_string());
    item
}

/// Days since the show last aired (0 on air day).
fn days_since_airing(show: &WeeklyShow, today: NaiveDate) -> u32 {
    (today.weekday().num_days_from_monday() + 7 - show.weekday.num_days_from_monday()) % 7
}

fn shows_by_recency(today: NaiveDate, promotion: Option<Promotion>) -> Vec<&'static WeeklyShow> {
    let mut shows: Vec<_> = WEEKLY_SHOWS
        .iter()
        .filter(|s| promotion.is_none_or(|p| s.promotion == p))
        .collect();
    shows.sort_by_key(|s| days_since_airing(s, today));
    shows
}

/// Events up to `ahead` days out, newest first.
fn events_newest_first(
    today: NaiveDate,
    promotion: Option<Promotion>,
    ahead: i64,
) -> Vec<&'static LiveEvent> {
    let mut events: Vec<_> = EVENTS
        .iter()
        .filter(|e| promotion.is_none_or(|p| e.promotion == p))
        .filter(|e| (e.date() - today).num_days() <= ahead)
        .collect();
    events.sort_by(|a, b| b.date().cmp(&a.date()).then(b.night.cmp(&a.night)));
    events
}

/// `(title, cards)` of a wrestling feed's single page, before hydration.
pub fn feed_cards(feed: &str, today: NaiveDate) -> Option<(String, Vec<MediaItem>)> {
    let shows = |p| shows_by_recency(today, p).into_iter().map(show_card);
    let events = |p, ahead| {
        events_newest_first(today, p, ahead)
            .into_iter()
            .map(event_card)
    };
    let out = match feed {
        "wrestling_this_week" | "trending_wrestling" => {
            let mut items: Vec<_> = events_newest_first(today, None, 7)
                .into_iter()
                .filter(|e| (today - e.date()).num_days() <= 7)
                .map(event_card)
                .collect();
            items.extend(shows(None));
            ("This Week".into(), items)
        }
        "wrestling_weekly" | "popular_wrestling" => ("Weekly Shows".into(), shows(None).collect()),
        "wrestling_events" => ("All Events".into(), events(None, 30).collect()),
        _ => {
            if let Some(slug) = feed.strip_prefix("wrestling_promotion_") {
                let p = Promotion::parse(slug)?;
                let mut items: Vec<_> = shows(Some(p)).collect();
                items.extend(events(Some(p), 30));
                (p.label().into(), items)
            } else {
                let p = Promotion::parse(feed.strip_prefix("wrestling_events_")?)?;
                (
                    format!("{} Events", p.label()),
                    events(Some(p), 30).collect(),
                )
            }
        }
    };
    Some(out)
}

/// One page of a wrestling feed (the caller has checked the flag). Cards are
/// hydrated with art when TMDb answers in time; event overviews are dropped
/// (a provider may rewrite them with results).
pub async fn fetch_feed(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    if feed == "history_wrestling" {
        return history_feed(state, page).await;
    }
    if feed == "saved_wrestling" {
        return crate::saved::fetch_saved_wrestling_feed_page(state, page).await;
    }
    let (title, cards) = feed_cards(feed, Utc::now().date_naive())
        .ok_or_else(|| anyhow::anyhow!("unknown wrestling feed"))?;
    let mut items = if page > 1 {
        Vec::new()
    } else {
        hydrate_cards(state, cards).await
    };
    let _ = state.db.attach_latest_progress(&mut items).await;
    crate::series::stamp_title_watched(state, &mut items);
    Ok(FeedPageResponse {
        feed: feed.into(),
        title,
        section: SECTION.into(),
        page,
        has_more: false,
        items,
    })
}

const HYDRATE_BUDGET: std::time::Duration = std::time::Duration::from_millis(2500);

async fn hydrate_cards(state: &Arc<BrainState>, cards: Vec<MediaItem>) -> Vec<MediaItem> {
    let jobs = cards.into_iter().map(|card| async move {
        let hydrated = if state.has_secret("tmdb") {
            tokio::time::timeout(
                HYDRATE_BUDGET,
                state.hydrate_media_item(&card.id, card.kind, card.ids.tmdb),
            )
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        let mut item = match hydrated {
            Some(mut item) => {
                item.title = card.title.clone();
                item.ids.imdb = item.ids.imdb.or(card.ids.imdb.clone());
                item
            }
            None => card,
        };
        if item.kind == MediaKind::Movie {
            item.overview = String::new();
        }
        tag_genre(&mut item);
        item
    });
    futures::future::join_all(jobs).await
}

/// Wrestling titles from watch history (TV and movie history never show them).
async fn history_feed(state: &Arc<BrainState>, page: u32) -> Result<FeedPageResponse> {
    const SCAN_PAGES: u32 = 4;
    const PAGE: usize = 30;
    let mut items = Vec::new();
    if page == 1 {
        for section in ["tv", "movies"] {
            for p in 1..=SCAN_PAGES {
                let (batch, more) = state.db.history_items(section, p, PAGE).await?;
                items.extend(batch.into_iter().filter(is_wrestling_item).map(|mut item| {
                    // A history card's overview can name a winner: never shipped.
                    item.overview = String::new();
                    tag_genre(&mut item);
                    item
                }));
                if !more {
                    break;
                }
            }
        }
        items.sort_by(|a, b| {
            let at = |i: &MediaItem| i.progress.as_ref().map(|p| p.last_played);
            at(b).cmp(&at(a)).then_with(|| a.id.cmp(&b.id))
        });
    }
    Ok(FeedPageResponse {
        feed: "history_wrestling".into(),
        title: "History".into(),
        section: SECTION.into(),
        page,
        has_more: false,
        items,
    })
}

// ---------------------------------------------------------------------------
// Seeding
// ---------------------------------------------------------------------------

fn movie_alias(namespace: &str, id: String) -> EvidenceAlias {
    EvidenceAlias {
        namespace: namespace.into(),
        kind: "movie".into(),
        id,
        span: None,
        confidence: 1.0,
    }
}

/// Works-graph evidence for the whole registry.
pub fn registry_evidence(today: NaiveDate) -> Vec<WorkEvidence> {
    let base = |kind, title: &str, year: Option<u16>, status| WorkEvidence {
        ids: EvidenceIds::default(),
        kind,
        domain: WorkDomain::Wrestling,
        title: title.into(),
        titles: vec![],
        year,
        runtime_mins: None,
        episode_count: None,
        status: Some(status),
        season: None,
        season_year: None,
        next_airing_at: None,
        next_airing_episode: None,
        original_language: Some("en".into()),
        overview: None,
        rating: None,
        genres: vec![GENRE.into()],
        tags: vec![],
        poster_url: None,
        backdrop_url: None,
        aliases: vec![],
        confidence: 1.0,
    };
    let mut out = Vec::with_capacity(WEEKLY_SHOWS.len() + EVENTS.len());
    for show in WEEKLY_SHOWS {
        let mut w = base(
            EntityKind::Series,
            show.title,
            Some(show.premiered),
            WorkStatus::Releasing,
        );
        w.ids.tmdb = Some(show.tmdb);
        w.ids.imdb = Some(show.imdb.into());
        out.push(w);
    }
    for event in EVENTS {
        let status = if event.date() > today {
            WorkStatus::Upcoming
        } else {
            WorkStatus::Finished
        };
        let mut w = base(
            EntityKind::Special,
            event.title,
            u16::try_from(event.ymd.0).ok(),
            status,
        );
        // Both nights of a two-night event share IMDb's whole-event id: only
        // the TMDb per-night id is a work identity.
        w.aliases = vec![movie_alias("tmdb", event.tmdb.to_string())];
        out.push(w);
    }
    out
}

/// Seed the registry into the works graph (idempotent: matched works are
/// updated in place). Local only: no provider is contacted.
pub async fn seed_registry(state: &BrainState) -> Result<velvet_proto::lenses::ImportReport> {
    let works = registry_evidence(Utc::now().date_naive());
    let report = crate::lenses::import_evidence_page(state, "wrestling", &works, &[], &[]).await?;
    // A legacy `tv` / `movie` work the import matched keeps its domain:
    // move it into the section.
    reconcile_legacy_domains(&state.db).await?;
    Ok(report)
}

/// Legacy watch-history keys of every registry title.
pub fn legacy_keys() -> Vec<String> {
    let mut keys = Vec::with_capacity(WEEKLY_SHOWS.len() * 2 + EVENTS.len());
    for show in WEEKLY_SHOWS {
        keys.push(format!("show:{}", show.tmdb));
        keys.push(show.imdb.to_ascii_lowercase());
    }
    for event in EVENTS {
        keys.push(format!("movie:{}", event.tmdb));
    }
    keys
}

/// Every alias that marks a work as a registry title: TMDb / IMDb ids and
/// the legacy watch-history keys.
pub fn registry_aliases() -> Vec<(String, String, String)> {
    let alias = |ns: &str, kind: &str, id: String| (ns.to_string(), kind.to_string(), id);
    let mut out = Vec::new();
    for show in WEEKLY_SHOWS {
        out.push(alias("tmdb", "tv", show.tmdb.to_string()));
        out.push(alias("imdb", "tv", show.imdb.to_ascii_lowercase()));
    }
    for event in EVENTS {
        out.push(alias("tmdb", "movie", event.tmdb.to_string()));
        if let Some(imdb) = event.imdb {
            out.push(alias("imdb", "movie", imdb.to_ascii_lowercase()));
        }
    }
    out.extend(
        legacy_keys()
            .into_iter()
            .map(|key| alias("legacy", "work", key)),
    );
    out
}

/// Keep every registry title in [`WorkDomain::Wrestling`], whether or not
/// the section is on: reserve the legacy keys (a work watch history creates
/// later is born there) and move works that already exist under a core
/// domain. Visibility is decided by the domain scope, so a disabled section
/// hides them from every core lens (`domain=tv` never answers WWE Raw).
/// Local writes only, and none when the graph is already consistent.
pub async fn reconcile_legacy_domains(db: &velvet_db::VelvetDb) -> Result<usize> {
    db.reserve_legacy_domains(
        legacy_keys()
            .into_iter()
            .map(|key| (key, WorkDomain::Wrestling)),
    );
    db.claim_works_for_domain(WorkDomain::Wrestling, &registry_aliases())
        .await
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route(
            "/api/v1/wrestling/settings",
            get(get_settings).post(post_settings),
        )
        .route("/api/v1/wrestling/discovery", get(discovery))
        .route("/api/v1/wrestling/feed/{feed}", get(feed_route))
}

/// The same 404 an unknown route answers: a disabled section is invisible.
pub(crate) fn hidden() -> Response {
    api_error(StatusCode::NOT_FOUND, "route not found").into_response()
}

fn private(body: WrestlingPrefs) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(body)).into_response()
}

async fn get_settings(State(state): State<Arc<BrainState>>) -> Response {
    match load(&state).await {
        Ok(prefs) => private(prefs),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

async fn post_settings(
    State(state): State<Arc<BrainState>>,
    body: std::result::Result<Json<WrestlingPatch>, JsonRejection>,
) -> Response {
    let Json(patch) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return api_error(StatusCode::BAD_REQUEST, rejection.body_text()).into_response();
        }
    };
    match set_enabled(&state, patch.enabled).await {
        Ok(prefs) => private(prefs),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

async fn discovery(State(state): State<Arc<BrainState>>) -> Response {
    if !state.wrestling_enabled() {
        return hidden();
    }
    Json(discovery_catalog()).into_response()
}

#[derive(Debug, Deserialize)]
struct FeedParams {
    page: Option<u32>,
}

async fn feed_route(
    State(state): State<Arc<BrainState>>,
    AxumPath(feed): AxumPath<String>,
    Query(params): Query<FeedParams>,
) -> Response {
    serve_feed(&state, &feed, params.page.unwrap_or(1)).await
}

/// A wrestling feed page, or the hidden 404 when the section is off.
pub(crate) async fn serve_feed(state: &Arc<BrainState>, feed: &str, page: u32) -> Response {
    if !state.wrestling_enabled() {
        return hidden();
    }
    let mut result = fetch_feed(state, feed, page.max(1)).await;
    if let Ok(page) = &mut result {
        let p = match state.content_profile().await {
            Ok(p) => p,
            Err(err) => return err.into_response(),
        };
        if let Err(err) = state.filter_cards(&p, vec![&mut page.items]).await {
            return err.into_response();
        }
    }
    match result {
        Ok(page) if feed == "saved_wrestling" => (
            [(axum::http::header::CACHE_CONTROL, "private, no-store")],
            Json(page),
        )
            .into_response(),
        Ok(page) => Json(page).into_response(),
        Err(err) => api_error(StatusCode::NOT_FOUND, err).into_response(),
    }
}

/// Registry ids a test or caller can use to recognize seeded works.
pub fn registry_imdb_ids() -> HashSet<&'static str> {
    WEEKLY_SHOWS
        .iter()
        .map(|s| s.imdb)
        .chain(EVENTS.iter().filter_map(|e| e.imdb))
        .collect()
}

#[cfg(test)]
mod tests;
