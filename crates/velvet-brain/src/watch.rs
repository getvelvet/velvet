//! **Watch Here** (Wave 3B, `docs/HANDOFF.md`): the brain's side of The Catch.
//!
//! A catching phone or computer gets a *session*: one server-owned source (a URL the brain
//! resolved itself for a TV play, never one a client sent), one planned lane
//! ([`lanes`]), and a private scratch directory `<data_dir>/watch/<sid>/gen-<g>/` for remux
//! generations. Media routes under `/api/v1/watch/{sid}/` are reachable without the bearer
//! (a native `<video>` cannot send one) but only with the session capability — an
//! `HttpOnly; SameSite=Strict` cookie scoped to the session path, or the opaque `c=` query
//! the brain writes into its own playlists. External players get a separate, revocable
//! ticket that opens `/file` and nothing else.
//!
//! Supervision: at most [`supervisor::MAX_FFMPEG`] children brain-wide and one per session;
//! a request waits at most [`STARTUP_DEADLINE`] overall and starts at most one fresh child
//! (a child that dies without writing what was asked fails the request at once). A
//! generation lives on the clock of the request that started it — a late spawn never gets a
//! fresh one — and a generation that has written no media by then (nothing, or an init
//! segment alone) is killed, reaped and its scratch removed. A generation directory that
//! never made it into the session's slot (the request was cancelled mid-spawn) is removed
//! when its guard drops. A session whose media nobody fetched for [`IDLE_TEARDOWN`]
//! (playlist polling does not count; a connected `/stream.mp4` reader whose browser still
//! reports playback does) loses its child and scratch and is *parked*, all under
//! the session's slot lock: a bare event-playlist poll then answers the last snapshot and
//! never respawns `ffmpeg` — it checks the park under that same lock — and only a resume (or
//! the night mix) at the viewer's position unparks it. Brain shutdown reaps every child,
//! cancels every relay and sweeps the scratch root.
//!
//! Scratch reads are anchored: the scratch root, the session and generation directories
//! and the file are each opened `O_NOFOLLOW` relative to the one before (`openat`), so a
//! planted symlink anywhere below the root is refused.

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod addon_tests;
pub(crate) mod direct_subs;
pub mod hls;
pub(crate) mod hvcc;
pub mod lanes;
pub mod proxy;
pub(crate) mod routes;
pub(crate) mod sample_proxy;
pub(crate) mod stream;
pub mod subtitle_text;
pub mod supervisor;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::Semaphore;
use velvet_proto::{
    Audience, SubtitleOrigin, SubtitleRole, WatchAudioTrack, WatchSession, WatchSubtitle,
};

use crate::preflight::cues::CueIndex;
use crate::preflight::mkv::subblocks::{
    DEFAULT_WINDOW_BYTE_BUDGET, ExtractedSubEvent, HttpRangeSource, LocalRangeSource, RangeSource,
    extract_window,
};
use crate::preflight::model::{Container, SparseBytes};

use lanes::{AudioPlan, Lane, LanePlan, PlaylistKind};
use supervisor::{FfmpegInfo, FfmpegProbeError, RemuxArgs, Supervised};

/// A generation must write its init segment within this.
pub const STARTUP_DEADLINE: Duration = Duration::from_secs(15);
/// The same, for a stream the brain relays from an addon: the addon may
/// still be fetching the part of the file `ffmpeg` asks for first
/// (`docs/AIOSTREAMS.md`, section 5).
pub const ADDON_STARTUP_DEADLINE: Duration = Duration::from_secs(30);
/// No media bytes fetched for this long: the child and scratch go.
pub const IDLE_TEARDOWN: Duration = Duration::from_secs(60);
/// A session record (metadata, capability) outlives its child this long, so a paused
/// bedside player resumes by simply fetching again.
pub const SESSION_TTL: Duration = Duration::from_secs(6 * 3600);
/// External-player tickets live this long (renewed by a new hand-off).
pub const TICKET_TTL: Duration = Duration::from_secs(4 * 3600);
/// Server-owned sources remembered for a later catch.
const SOURCE_TTL: Duration = Duration::from_secs(12 * 3600);
const MAX_SOURCES: usize = 64;
const MAX_SESSIONS: usize = 16;
/// Server-owned resolved candidates remembered for Choose Source → Play Here.
const CANDIDATE_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_CANDIDATES: usize = 2048;
const MAX_START_KEYS: usize = 128;
/// Media seconds a running VOD generation may lag behind a requested segment before it is
/// replaced with a freshly seeked child. At `-readrate 2`, 16 s of media finishes in ~8 s,
/// staying comfortably inside `STARTUP_DEADLINE` even if upstream delivers 1.3×.
const AHEAD_SECS: f64 = 16.0;
/// Closed-loop lead cap for VOD & Event remuxing: throttle the loopback relay feeding
/// `ffmpeg` when it gets more than this many media seconds ahead of the viewer's last
/// requested segment (or when scratch `.m4s` bytes exceed `MAX_SCRATCH_BYTES`), and resume
/// below `RESUME_LEAD_SECS` and `RESUME_SCRATCH_BYTES`. Keeps scratch disk and debrid
/// bandwidth bounded cross-platform (Linux, macOS, Windows).
const MAX_LEAD_SECS: f64 = 75.0;
const RESUME_LEAD_SECS: f64 = 45.0;
const MAX_SCRATCH_BYTES: u64 = 512 * 1024 * 1024;
const RESUME_SCRATCH_BYTES: u64 = 384 * 1024 * 1024;
/// Prune finished `.m4s` segments older than this behind the viewer's current segment
/// (never pruning `init.mp4`). A rewind further back respawns a seeked generation.
const KEEP_BEHIND_SECS: f64 = 60.0;
const REAP_EVERY: Duration = Duration::from_secs(5);

/// The relay dispatches by the origin the Brain resolved.
#[derive(Clone)]
pub(crate) enum SourceOrigin {
    Http {
        url: String,
        headers: Vec<(String, String)>,
    },
    Local(Arc<crate::local::stream::LocalSource>),
    Adapter {
        source: Arc<crate::adapters::AdapterSource>,
        adapters: Arc<crate::adapters::AdaptersService>,
    },
    /// A stream the plugin host relays for an addon (`docs/AIOSTREAMS.md`).
    /// It has no URL and no headers here, only a handle: its bytes are
    /// read through the plugin host. A TV plays it from the brain's addon
    /// media route. Watch Here, handoff, probes and subtitle windows read
    /// it through `addons`.
    Addon {
        relay: velvet_plugins::AddonRelay,
        addons: Arc<crate::addon_source::AddonSources>,
    },
}

/// Borrowed upstream details, available only for HTTP sources.
pub(crate) struct HttpSource<'a> {
    pub url: &'a str,
    pub headers: &'a [(String, String)],
}

/// A source the brain resolved itself for playback.
#[derive(Clone)]
pub struct SourceRecord {
    /// Captured at resolution. Older TVs can omit a playback id on Catch.
    pub(crate) viewer: String,
    /// The `playback_id` of the play that resolved it.
    pub source_id: String,
    origin: SourceOrigin,
    pub(crate) sync_lan: Option<IpAddr>,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub info_hash: Option<String>,
    pub file_key: Option<i64>,
    pub media_id: Option<String>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    /// Device ID that started this playback attempt (used to authorize direct-play subtitle routes).
    pub owner_device: Option<String>,
    pub registered: Instant,
    verified_container: Option<Container>,
    audio_index: Option<usize>,
    audio_tracks: Vec<WatchAudioTrack>,
}

impl std::fmt::Debug for SourceRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceRecord")
            .field("source_id", &self.source_id)
            .field("url", &"<redacted>")
            .field("headers", &self.http().map_or(0, |http| http.headers.len()))
            // An addon chose the name of a stream it serves itself, and can
            // put anything in it.
            .field(
                "filename",
                match self.origin() {
                    SourceOrigin::Addon { .. } => &None::<String>,
                    _ => &self.filename,
                },
            )
            // The handle prints its addon, size and kind: never its id.
            .field(
                "relay",
                &match self.origin() {
                    SourceOrigin::Addon { relay, .. } => Some(relay),
                    _ => None,
                },
            )
            .finish()
    }
}

impl SourceRecord {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        source_id: String,
        url: String,
        headers: Vec<(String, String)>,
        filename: Option<String>,
        size_bytes: Option<u64>,
        info_hash: Option<String>,
        file_key: Option<i64>,
        media: (Option<String>, Option<u16>, Option<u16>),
    ) -> Self {
        Self::from_origin(
            source_id,
            SourceOrigin::Http { url, headers },
            filename,
            size_bytes,
            info_hash,
            file_key,
            media,
        )
    }

    pub(crate) fn from_origin(
        source_id: String,
        origin: SourceOrigin,
        filename: Option<String>,
        size_bytes: Option<u64>,
        info_hash: Option<String>,
        file_key: Option<i64>,
        media: (Option<String>, Option<u16>, Option<u16>),
    ) -> Self {
        Self {
            viewer: velvet_db::viewer::current(),
            sync_lan: None,
            source_id,
            origin,
            filename,
            size_bytes,
            info_hash,
            file_key,
            media_id: media.0,
            season: media.1,
            episode: media.2,
            owner_device: None,
            registered: Instant::now(),
            verified_container: None,
            audio_index: None,
            audio_tracks: Vec::new(),
        }
    }

    pub fn with_owner_device(mut self, device_id: Option<String>) -> Self {
        self.owner_device = device_id;
        self
    }

    pub(crate) fn origin(&self) -> &SourceOrigin {
        &self.origin
    }

    pub(crate) fn http(&self) -> Option<HttpSource<'_>> {
        match self.origin() {
            SourceOrigin::Http { url, headers } => Some(HttpSource { url, headers }),
            SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } | SourceOrigin::Addon { .. } => {
                None
            }
        }
    }

    /// The relay behind a source the brain relays from an addon.
    pub(crate) fn addon_relay(&self) -> Option<&velvet_plugins::AddonRelay> {
        match self.origin() {
            SourceOrigin::Addon { relay, .. } => Some(relay),
            SourceOrigin::Http { .. } | SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } => {
                None
            }
        }
    }

    pub(crate) fn with_facts(mut self, facts: &lanes::SourceFacts) -> Self {
        if facts.verified {
            self.verified_container = Some(facts.container);
            self.audio_index = facts.main_audio.map(|track| track.index);
            self.audio_tracks = facts.watch_audio_tracks();
        }
        self
    }

    fn container(&self) -> Container {
        if let Some(container) = self.verified_container {
            return container;
        }
        // A file an addon serves itself is whatever its name's extension or
        // its first bytes have said, and unknown until one of them has: it
        // is never assumed to be Matroska.
        if let SourceOrigin::Addon { relay, addons } = self.origin() {
            return addons.container(relay);
        }
        // Unprobed handoffs keep their filename-based content type.
        let Some(name) = self
            .filename
            .as_deref()
            .or_else(|| self.http().map(|http| http.url))
        else {
            return Container::Mkv;
        };
        let name = name.to_ascii_lowercase();
        let name = name.split('?').next().unwrap_or_default();
        if name.ends_with(".mp4") || name.ends_with(".m4v") || name.ends_with(".mov") {
            Container::Mp4
        } else {
            Container::Mkv
        }
    }

    pub(crate) fn content_type(&self) -> &'static str {
        match self.container() {
            Container::Mp4 => "video/mp4",
            Container::Mkv => "video/x-matroska",
            Container::Ts => "video/mp2t",
            Container::Avi => "video/x-msvideo",
            Container::Unknown => "application/octet-stream",
        }
    }

    pub fn demuxer(&self) -> &'static str {
        supervisor::demuxer(self.container())
    }

    /// Whether the file is Matroska as far as the brain can tell. (The
    /// demuxer of a file nothing has told apart is Matroska's, which says
    /// what `ffmpeg` would be given and not what the file is.)
    pub(crate) fn is_matroska(&self) -> bool {
        self.container() != Container::Unknown && self.demuxer() == "matroska"
    }
}

/// Everything about a session the viewer sees.
#[derive(Debug, Clone, Default)]
pub struct SessionMeta {
    pub display_season: Option<u16>,
    pub title: String,
    pub subtitle: Option<String>,
    pub artwork: Option<String>,
    pub media_id: String,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub audience: Audience,
    pub from_device: Option<String>,
    pub from_name: Option<String>,
    /// The `playback_id` the TV was playing when it was caught: the first claim pauses
    /// the TV only while it is still playing exactly that.
    pub from_playback_id: Option<String>,
    pub duration_secs: Option<f64>,
    pub preferred_subtitle_lang: Option<String>,
    /// A deliberate Off survives a catch, even with foreign audio.
    pub subtitles_off: bool,
    /// The lease the catch was planned (and committed) against: the first claim takes the
    /// playhead only while it is still that one.
    pub expected_lease: Option<velvet_db::LeaseExpectation>,
}

/// One remux generation's slot.
#[derive(Default)]
struct GenSlot {
    generation: u32,
    child: Option<Supervised>,
    stream: Option<Arc<stream::StreamPipe>>,
    dir: Option<PathBuf>,
    start_segment: usize,
    /// Last VOD segment the viewer requested from this generation (drives closed-loop lead pacing).
    last_requested_segment: Option<usize>,
    /// Last observed `(highest_segment, at)` while unpaused, so a hung generation that wrote
    /// one segment and then stalled forever is caught and replaced.
    last_progress: Option<(Option<usize>, Instant)>,
    /// When this generation must have written media by: the deadline of the request that
    /// started it. A late spawn inherits what is left of that request's clock, never a
    /// fresh one of its own.
    due: Option<Instant>,
    /// Idle cleanup removed an already-dead, incomplete event generation.
    failed_event: bool,
}

/// A freshly made generation directory, removed on drop unless it was handed to the
/// session's slot: a request cancelled mid-spawn never leaks its scratch.
struct ScratchGuard(Option<PathBuf>);

impl ScratchGuard {
    fn path(&self) -> &Path {
        self.0
            .as_deref()
            .expect("an armed scratch guard holds its path")
    }

    /// The slot owns the directory from here on.
    fn disarm(mut self) -> PathBuf {
        self.0
            .take()
            .expect("an armed scratch guard holds its path")
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// What counts as a generation's first real output.
#[derive(Debug, Clone, Copy)]
enum Output {
    /// A VOD generation: a finished media segment (an init segment alone is nothing yet).
    Media,
    /// An event generation: its playlist.
    Playlist,
}

impl Output {
    fn written(self, dir: &Path) -> bool {
        match self {
            Self::Media => highest_segment(dir).is_some(),
            Self::Playlist => regular_file(&dir.join("index.m3u8")),
        }
    }
}

struct PlaybackPlan {
    lane: LanePlan,
    audio_index: Option<usize>,
    audio_channels: Option<u8>,
}

pub(crate) struct DebridLease {
    routes: crate::debrid_play::DebridRoutes,
    lease_id: uuid::Uuid,
}

impl DebridLease {
    pub(crate) fn new(routes: crate::debrid_play::DebridRoutes, lease_id: uuid::Uuid) -> Self {
        Self { routes, lease_id }
    }

    pub(crate) fn renew(&self) {
        self.routes.renew(self.lease_id);
    }
}

impl Drop for DebridLease {
    fn drop(&mut self) {
        self.routes.release(self.lease_id);
    }
}

/// Duration of one cached embedded subtitle window (60 s).
pub(crate) const SUB_WINDOW_SECS: u64 = 60;
pub(crate) const SUB_WINDOW_MS: u64 = SUB_WINDOW_SECS * 1_000;
/// Concurrent HTTP range permits reserved exclusively for embedded subtitle extraction.
const MAX_SUB_RANGE_PERMITS: usize = 4;
/// Maximum cached 60 s subtitle windows across sessions.
const MAX_CACHED_SUB_WINDOWS: usize = 128;

#[derive(Debug, Clone)]
pub(crate) enum SessionSubKind {
    Embedded {
        /// Index into `Session.cue_index.tracks`.
        track_slot: usize,
        is_default: bool,
    },
    External(Box<velvet_proto::ExternalSubtitle>),
}

#[derive(Debug, Clone)]
pub(crate) struct SessionSubEntry {
    pub(crate) id: u32,
    pub(crate) label: String,
    pub(crate) lang: Option<String>,
    pub(crate) forced: bool,
    pub(crate) origin: SubtitleOrigin,
    pub(crate) role: SubtitleRole,
    pub(crate) detail: Option<String>,
    pub(crate) progressive: bool,
    pub(crate) hash_match: bool,
    pub(crate) kind: SessionSubKind,
}

impl SessionSubEntry {
    pub(crate) fn is_default(&self) -> bool {
        matches!(
            self.kind,
            SessionSubKind::Embedded {
                is_default: true,
                ..
            }
        )
    }
}

#[derive(Debug, Default)]
pub(crate) struct SessionSubs {
    pub(crate) entries: Vec<SessionSubEntry>,
    pub(crate) externals_loaded: bool,
    /// `(audio_index, picked_sub_id)` so auto-select upgrades `None -> Some(id)` without
    /// yanking an already-chosen subtitle mid-play, while recomputing cleanly on audio switch.
    pub(crate) last_auto: Option<(Option<usize>, Option<u32>)>,
}

impl SessionSubs {
    pub(crate) fn next_id(&self) -> u32 {
        self.entries.len() as u32
    }

    pub(crate) fn by_id(&self, id: u32) -> Option<&SessionSubEntry> {
        self.entries.iter().find(|e| e.id == id)
    }
}

pub(crate) fn language_display_name(code: Option<&str>) -> String {
    match code
        .and_then(crate::subtitles::normalize_lang_code)
        .as_deref()
    {
        Some("en") => "English".into(),
        Some("ja") => "Japanese".into(),
        Some("es") => "Spanish".into(),
        Some("fr") => "French".into(),
        Some("de") => "German".into(),
        Some("it") => "Italian".into(),
        Some("pt") => "Portuguese".into(),
        Some("ko") => "Korean".into(),
        Some("zh") => "Chinese".into(),
        Some("ru") => "Russian".into(),
        Some("ar") => "Arabic".into(),
        Some("hi") => "Hindi".into(),
        Some("nl") => "Dutch".into(),
        Some("pl") => "Polish".into(),
        Some("sv") => "Swedish".into(),
        Some("tr") => "Turkish".into(),
        Some("vi") => "Vietnamese".into(),
        Some("th") => "Thai".into(),
        Some("id") => "Indonesian".into(),
        Some(other) => other.to_ascii_uppercase(),
        None => "Subtitles".into(),
    }
}

fn title_names_signs(title: Option<&str>) -> bool {
    let Some(t) = title else {
        return false;
    };
    let lower = t.to_ascii_lowercase();
    (lower.contains("sign") || lower.contains("song"))
        && !lower.contains("full")
        && !lower.contains("dialogue")
        && !lower.contains("dialog")
}

/// Seed session-stable embedded subtitle entries (`0..k`) synchronously from a probed MKV `CueIndex`.
pub(crate) fn seed_embedded_subtitles(cue_index: Option<&CueIndex>) -> SessionSubs {
    let Some(index) = cue_index else {
        return SessionSubs::default();
    };
    let mut subs = SessionSubs::default();
    for (track_slot, track) in index.tracks.iter().enumerate() {
        if !track.addressable {
            continue;
        }
        let norm_lang = track
            .sub
            .lang
            .as_deref()
            .and_then(crate::subtitles::normalize_lang_code);
        let role = if track.sub.is_sdh {
            SubtitleRole::Sdh
        } else if track.sub.is_forced {
            if title_names_signs(track.sub.title.as_deref()) {
                SubtitleRole::Signs
            } else {
                SubtitleRole::Forced
            }
        } else {
            SubtitleRole::Full
        };
        let lang_name = language_display_name(norm_lang.as_deref());
        let label = match role {
            SubtitleRole::Signs => format!("{lang_name} · Signs & Songs"),
            SubtitleRole::Forced => format!("{lang_name} · Forced"),
            SubtitleRole::Sdh => format!("{lang_name} · SDH"),
            _ => lang_name.clone(),
        };
        let detail = track
            .sub
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| {
                !t.is_empty()
                    && !t.eq_ignore_ascii_case(&label)
                    && !t.eq_ignore_ascii_case(&lang_name)
            })
            .map(str::to_owned);
        let id = subs.next_id();
        subs.entries.push(SessionSubEntry {
            id,
            label,
            lang: norm_lang,
            forced: matches!(role, SubtitleRole::Signs | SubtitleRole::Forced),
            origin: SubtitleOrigin::Embedded,
            role,
            detail,
            progressive: true,
            hash_match: false,
            kind: SessionSubKind::Embedded {
                track_slot,
                is_default: track.sub.is_default,
            },
        });
    }
    subs
}

/// Convert an external/local subtitle into a session-stable entry with assigned `id`.
pub(crate) fn make_external_sub_entry(
    id: u32,
    sub: velvet_proto::ExternalSubtitle,
    is_local: bool,
) -> SessionSubEntry {
    let norm_lang = crate::subtitles::normalize_lang_code(&sub.language);
    let role = if sub.hearing_impaired {
        SubtitleRole::Sdh
    } else if sub.forced {
        SubtitleRole::Forced
    } else {
        SubtitleRole::Full
    };
    let origin = if is_local {
        SubtitleOrigin::Local
    } else {
        SubtitleOrigin::Online
    };
    let detail = if is_local {
        Some("Local sidecar".into())
    } else if sub.hash_match {
        Some("OpenSubtitles · Matched to this print".into())
    } else if !sub.provider.trim().is_empty() && !sub.provider.eq_ignore_ascii_case("fixture") {
        Some(sub.provider.clone())
    } else {
        None
    };
    let label = if !sub.label.trim().is_empty() {
        sub.label.clone()
    } else {
        language_display_name(norm_lang.as_deref())
    };
    SessionSubEntry {
        id,
        label,
        lang: norm_lang,
        forced: sub.forced,
        origin,
        role,
        detail,
        progressive: false,
        hash_match: sub.hash_match,
        kind: SessionSubKind::External(Box::new(sub)),
    }
}

/// Sort entries for display (capped at 24, preserving embedded tracks first) without changing
/// any entry's permanent `id`.
pub(crate) fn display_ordered_subtitles(
    entries: &[SessionSubEntry],
    preferred: Option<&str>,
    sid: &str,
    q: &str,
) -> Vec<WatchSubtitle> {
    display_ordered_subtitles_with_url(
        entries,
        preferred,
        |id| format!("/api/v1/watch/{sid}/subs/{id}.vtt{q}"),
        |id| format!("/api/v1/watch/{sid}/subs/{id}.m3u8{q}"),
    )
}

pub(crate) fn display_ordered_subtitles_with_url(
    entries: &[SessionSubEntry],
    preferred: Option<&str>,
    vtt_url: impl Fn(u32) -> String,
    playlist_url: impl Fn(u32) -> String,
) -> Vec<WatchSubtitle> {
    let pref = preferred
        .and_then(crate::subtitles::normalize_lang_code)
        .unwrap_or_else(|| "en".to_string());
    let mut ranked: Vec<&SessionSubEntry> = entries.iter().collect();
    ranked.sort_by_key(|e| {
        let is_pref = e.lang.as_deref() == Some(pref.as_str());
        let is_en = e.lang.as_deref() == Some("en");
        let is_embedded = e.origin == SubtitleOrigin::Embedded;
        let is_external_forced = !is_embedded && e.forced;
        let lang_tier = if is_pref && !is_external_forced {
            0u8
        } else if is_en && !is_external_forced {
            1
        } else if e.lang.is_none() && is_embedded {
            2
        } else {
            3
        };
        let origin_role_tier = match (e.origin, e.role, e.hash_match) {
            (SubtitleOrigin::Embedded, SubtitleRole::Full, _) => 0u8,
            (SubtitleOrigin::Embedded, SubtitleRole::Signs, _) => 1,
            (SubtitleOrigin::Embedded, SubtitleRole::Forced, _) => 2,
            (SubtitleOrigin::Embedded, SubtitleRole::Sdh, _) => 3,
            (SubtitleOrigin::Local, SubtitleRole::Full, _) => 4,
            (SubtitleOrigin::Online, SubtitleRole::Full, true) => 5,
            (SubtitleOrigin::Online, SubtitleRole::Full, false) => 6,
            (_, SubtitleRole::Sdh, _) => 7,
            (_, SubtitleRole::Signs | SubtitleRole::Forced, _) => 8,
            _ => 9,
        };
        (lang_tier, origin_role_tier, !e.is_default(), e.id)
    });
    // Guarantee all embedded tracks survive the 24-track cap even if providers return many tracks.
    let mut chosen: Vec<&SessionSubEntry> = Vec::with_capacity(ranked.len().min(24));
    let embedded_count = ranked
        .iter()
        .filter(|e| e.origin == SubtitleOrigin::Embedded)
        .count();
    let mut non_embedded_budget = 24usize.saturating_sub(embedded_count.min(24));
    for e in ranked {
        if chosen.len() >= 24 {
            break;
        }
        if e.origin == SubtitleOrigin::Embedded {
            chosen.push(e);
        } else if non_embedded_budget > 0 {
            non_embedded_budget -= 1;
            chosen.push(e);
        }
    }
    chosen
        .into_iter()
        .map(|e| WatchSubtitle {
            sync_id: None,
            track_idx: None,
            id: e.id,
            label: e.label.clone(),
            lang: e.lang.clone(),
            vtt_url: vtt_url(e.id),
            playlist_url: playlist_url(e.id),
            forced: e.forced,
            origin: Some(e.origin),
            role: Some(e.role),
            detail: e.detail.clone(),
            progressive: e.progressive,
        })
        .collect()
}

/// Pure Brain auto-subtitle decision.
///
/// * Foreign audio (e.g. Japanese anime): embedded full (default first) -> sole untagged
///   embedded full -> embedded SDH -> online hash-matched -> online -> forced last resort.
/// * Audio already in the viewer's language (e.g. GJM English dub, Dune English): embedded
///   signs/forced in that language, else `None` (Off).
pub(crate) fn compute_auto_subtitle(
    entries: &[SessionSubEntry],
    audio_tracks: &[WatchAudioTrack],
    audio_index: Option<usize>,
    preferred_subtitle_lang: Option<&str>,
) -> Option<u32> {
    if entries.is_empty() {
        return None;
    }
    let pref = preferred_subtitle_lang
        .and_then(crate::subtitles::normalize_lang_code)
        .unwrap_or_else(|| "en".to_string());
    let active_audio = audio_index
        .and_then(|idx| audio_tracks.iter().find(|t| t.index == idx))
        .or_else(|| audio_tracks.iter().find(|t| t.is_default))
        .or_else(|| audio_tracks.first());
    let audio_lang = active_audio
        .and_then(|t| t.lang.as_deref())
        .and_then(crate::subtitles::normalize_lang_code);

    let audio_is_preferred = audio_lang.as_deref() == Some(pref.as_str());
    let audio_is_known_foreign = audio_lang.as_deref().is_some_and(|l| l != pref.as_str());

    if audio_is_preferred {
        // Audio matches viewer language: turn on embedded Signs & Songs / Forced only.
        return entries
            .iter()
            .filter(|e| {
                e.origin == SubtitleOrigin::Embedded
                    && matches!(e.role, SubtitleRole::Signs | SubtitleRole::Forced)
                    && e.lang.as_deref() == Some(pref.as_str())
            })
            .min_by_key(|e| (!e.is_default(), e.role != SubtitleRole::Signs, e.id))
            .map(|e| e.id);
    }

    let has_default_embedded_full = entries.iter().any(|e| {
        e.origin == SubtitleOrigin::Embedded && e.role == SubtitleRole::Full && e.is_default()
    });
    let wants_foreign_subs = audio_is_known_foreign
        || (audio_lang.is_none()
            && (preferred_subtitle_lang.is_some() || has_default_embedded_full));
    if !wants_foreign_subs {
        return None;
    }

    // 1. Embedded Full in preferred language (default flag first).
    if let Some(e) = entries
        .iter()
        .filter(|e| {
            e.origin == SubtitleOrigin::Embedded
                && e.role == SubtitleRole::Full
                && e.lang.as_deref() == Some(pref.as_str())
        })
        .min_by_key(|e| (!e.is_default(), e.id))
    {
        return Some(e.id);
    }

    // 2. Sole untagged embedded Full text track.
    let untagged_full: Vec<&SessionSubEntry> = entries
        .iter()
        .filter(|e| {
            e.origin == SubtitleOrigin::Embedded && e.role == SubtitleRole::Full && e.lang.is_none()
        })
        .collect();
    if untagged_full.len() == 1 {
        return Some(untagged_full[0].id);
    }

    // 3. Embedded SDH in preferred language.
    if let Some(e) = entries
        .iter()
        .filter(|e| {
            e.origin == SubtitleOrigin::Embedded
                && e.role == SubtitleRole::Sdh
                && e.lang.as_deref() == Some(pref.as_str())
        })
        .min_by_key(|e| (!e.is_default(), e.id))
    {
        return Some(e.id);
    }

    // 4. Online/local full (hash-matched first) in preferred language.
    if let Some(e) = entries
        .iter()
        .filter(|e| {
            e.origin != SubtitleOrigin::Embedded
                && e.role == SubtitleRole::Full
                && e.lang.as_deref() == Some(pref.as_str())
        })
        .min_by_key(|e| (!e.hash_match, e.id))
    {
        return Some(e.id);
    }

    // 5. Online/local SDH in preferred language.
    if let Some(e) = entries
        .iter()
        .filter(|e| {
            e.origin != SubtitleOrigin::Embedded
                && e.role == SubtitleRole::Sdh
                && e.lang.as_deref() == Some(pref.as_str())
        })
        .min_by_key(|e| (!e.hash_match, e.id))
    {
        return Some(e.id);
    }

    // 6. Forced/Signs in preferred language as a last resort.
    entries
        .iter()
        .filter(|e| {
            matches!(e.role, SubtitleRole::Signs | SubtitleRole::Forced)
                && e.lang.as_deref() == Some(pref.as_str())
        })
        .min_by_key(|e| (e.origin != SubtitleOrigin::Embedded, !e.is_default(), e.id))
        .map(|e| e.id)
}

pub struct Session {
    pub sid: String,
    cap: String,
    loop_token: String,
    tickets: Mutex<HashMap<String, Instant>>,
    pub source: SourceRecord,
    /// Matroska `Cues` index (with subtitle track metadata & block byte offsets), when probed.
    pub(crate) cue_index: Option<Arc<CueIndex>>,
    tx3g: tokio::sync::OnceCell<Option<Arc<CueIndex>>>,
    plan: Mutex<PlaybackPlan>,
    pub playback_id: String,
    pub meta: SessionMeta,
    pub owner_principal: String,
    /// Where the session starts (a resume or audio change moves it for event playlists).
    start_secs: Mutex<f64>,
    /// VOD grid (MKV with `Cues`).
    segments: Option<Vec<hls::Segment>>,
    dir: PathBuf,
    slot: tokio::sync::Mutex<GenSlot>,
    last_media: Mutex<Instant>,
    // A browser may already have buffered several minutes of media. Its
    // accepted playhead updates prove activity. Alone they never keep a remux alive: only a
    // `/stream.mp4` reader that is still connected does (see `reap_once`).
    last_progress: Mutex<Option<Instant>>,
    last_seen: Mutex<Instant>,
    /// The event playlist's media time zero (seconds into the title).
    offset_secs: Mutex<f64>,
    pub(crate) subtitles: Mutex<SessionSubs>,
    /// Serializes the one-shot external subtitle lookup without blocking wire reads or `/audio`.
    pub(crate) subtitles_gate: tokio::sync::Mutex<()>,
    /// Set only once the first claim took the lease.
    pub claimed: AtomicBool,
    /// Set under `claim_gate` when this session closes so a queued claim can never write after release.
    closed: AtomicBool,
    /// Serializes claims and close, so two racing first frames take the lease once and release wins cleanly.
    pub(crate) claim_gate: tokio::sync::Mutex<()>,
    bytes_served: AtomicU64,
    /// Bumped when the media changes under the same URLs: every URI
    /// carries it, so no player mixes segments of two audio plans.
    rev: AtomicU32,
    /// The catching screen's address, for Cue-Clock leases against this session's source.
    sync_peer: Mutex<Option<IpAddr>>,
    /// Idle teardown took the generation away: playlist polls answer the snapshot below and
    /// never respawn until the viewer resumes.
    parked: AtomicBool,
    /// The last event playlist served (generation, raw text).
    last_playlist: Mutex<Option<(u32, String)>>,
    /// Flipped when this session ends/evicts/shuts down so in-flight `/file` & loopback relays stop immediately.
    cancelled: tokio::sync::watch::Sender<bool>,
    /// Closed-loop loopback pacing flag (`true` = trickle input to `ffmpeg` until lead drops).
    paced: tokio::sync::watch::Sender<bool>,
    /// Drop-owned debrid route lease shared with active relays (released once teardown cancels & drains relays).
    debrid_lease: Mutex<Option<Arc<DebridLease>>>,
    /// The session's hold on the relay of a stream the brain relays from an
    /// addon: it keeps the relay for as long as the session plays, and is
    /// given back at teardown by being dropped.
    addon_hold: Mutex<Option<velvet_plugins::RelayHold>>,
    /// Per-session startup RAM cache (probed header/Cues + cut-through prefetch spans).
    pub(crate) read_cache: Arc<proxy::WatchReadCache>,
    /// Monotonic counter incremented on every `/src/{sid}` loopback GET so a superseded
    /// `ffmpeg` probe socket cancels its pre-splice grace window before opening a phantom WAN fetch.
    loopback_seq: tokio::sync::watch::Sender<u64>,
    /// Ensures deferred embedded subtitle prewarm fires at most once after first media delivery.
    pub(crate) sub_prewarmed: AtomicBool,
    /// Rebuilt `hvcC` box cached once extracted from a video fragment, so subsequent seeks
    /// and HLS/stream handoffs repair empty `hvcC` init segments immediately.
    cached_hvcc: Arc<Mutex<Option<Vec<u8>>>>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("sid", &self.sid)
            .field("cap", &"<redacted>")
            .finish()
    }
}

/// What a media request presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAccess {
    /// The session capability (cookie or `c=`): every media route.
    Session,
    /// An external-player ticket: `/file` only.
    Ticket,
    Denied,
}

fn constant_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn random_token() -> String {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).expect("OS randomness");
    hex::encode(bytes)
}

impl Session {
    pub fn plan(&self) -> LanePlan {
        self.plan.lock().unwrap().lane.clone()
    }

    pub fn lane(&self) -> Lane {
        self.plan.lock().unwrap().lane.lane
    }

    pub fn capability(&self) -> &str {
        &self.cap
    }

    pub fn segments(&self) -> Option<&[hls::Segment]> {
        self.segments.as_deref()
    }

    pub(crate) fn cached_hvcc_slot(&self) -> Arc<Mutex<Option<Vec<u8>>>> {
        self.cached_hvcc.clone()
    }

    pub(crate) fn cached_hvcc_bytes(&self) -> Option<Vec<u8>> {
        self.cached_hvcc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn store_cached_hvcc(&self, hvcc_box: Vec<u8>) {
        *self.cached_hvcc.lock().unwrap_or_else(|e| e.into_inner()) = Some(hvcc_box);
    }

    pub fn offset_secs(&self) -> f64 {
        *self.offset_secs.lock().unwrap()
    }

    pub fn start_secs(&self) -> f64 {
        *self.start_secs.lock().unwrap()
    }

    /// Parked by idle teardown (no generation; polls answer the snapshot).
    pub fn parked(&self) -> bool {
        self.parked.load(Ordering::SeqCst)
    }

    fn is_event(&self) -> bool {
        matches!(
            self.lane(),
            Lane::Remux {
                playlist: PlaylistKind::Event,
                ..
            }
        )
    }

    /// Move an event playlist's zero while the caller holds the generation and plan locks.
    fn set_event_position(&self, at: f64) {
        let at = self
            .meta
            .duration_secs
            .map_or(at, |d| at.min((d - 1.0).max(0.0)));
        *self.start_secs.lock().unwrap() = at;
        *self.offset_secs.lock().unwrap() = at;
    }

    pub fn revision(&self) -> u32 {
        self.rev.load(Ordering::Relaxed)
    }

    pub(crate) fn sync_peer(&self) -> Option<IpAddr> {
        *self.sync_peer.lock().unwrap()
    }

    pub(crate) fn set_sync_peer(&self, peer: Option<IpAddr>) {
        *self.sync_peer.lock().unwrap() = peer;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn mark_closed_locked(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    pub(crate) async fn close_claim_gate(&self) {
        let _gate = self.claim_gate.lock().await;
        self.closed.store(true, Ordering::SeqCst);
    }

    pub(crate) fn cancel_relays(&self) {
        self.cancelled.send_replace(true);
        self.read_cache.clear();
    }

    pub(crate) fn cancel_rx(&self) -> tokio::sync::watch::Receiver<bool> {
        self.cancelled.subscribe()
    }

    pub(crate) fn is_paced(&self) -> bool {
        *self.paced.borrow()
    }

    pub(crate) fn set_paced(&self, paced: bool) {
        if *self.paced.borrow() != paced {
            self.paced.send_replace(paced);
        }
    }

    pub(crate) fn pace_rx(&self) -> tokio::sync::watch::Receiver<bool> {
        self.paced.subscribe()
    }

    /// Register a new `/src/{sid}` loopback GET, notifying any previous loopback stream that
    /// `ffmpeg` has moved on to a new byte range.
    pub(crate) fn begin_loopback_read(&self) -> tokio::sync::watch::Receiver<u64> {
        self.loopback_seq
            .send_modify(|seq| *seq = seq.wrapping_add(1));
        self.loopback_seq.subscribe()
    }

    pub(crate) fn debrid_lease_handle(&self) -> Option<Arc<DebridLease>> {
        self.debrid_lease.lock().unwrap().clone()
    }

    pub(crate) fn release_debrid_lease(&self) {
        let _ = self.debrid_lease.lock().unwrap().take();
    }

    /// Give back the session's hold on its addon relay. The relay itself
    /// is the plugin host's to end: it stays for another play that holds
    /// it, and for the rest of its ten-minute reuse window.
    pub(crate) fn release_addon_hold(&self) {
        let hold = self
            .addon_hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(hold);
    }

    /// Fires when the relay this session holds is retired.
    fn addon_stop(&self) -> Option<velvet_plugins::RelayStop> {
        self.addon_hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(velvet_plugins::RelayHold::stop)
    }

    /// The session's source is a relayed addon stream whose relay is over:
    /// nothing more can be read for it, by anyone.
    fn addon_relay_over(&self) -> bool {
        match self.source.origin() {
            SourceOrigin::Addon { relay, addons } => !addons.is_live(relay),
            SourceOrigin::Http { .. } | SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } => {
                false
            }
        }
    }

    /// The session's source is a local file whose lease is over: its library is
    /// gone or changed, or it is an extra that lost its title. What `ffmpeg`
    /// already made of it may not be served either.
    pub(crate) fn lease_revoked(&self) -> bool {
        match self.source.origin() {
            SourceOrigin::Local(local) => local.lease.is_revoked(),
            SourceOrigin::Http { .. }
            | SourceOrigin::Adapter { .. }
            | SourceOrigin::Addon { .. } => false,
        }
    }

    /// Stop the relays, `ffmpeg` and its output as soon as the lease of a local
    /// source is revoked. The session stays, to answer `410` instead of `404`.
    fn stop_with_lease(self: &Arc<Self>) {
        let SourceOrigin::Local(local) = self.source.origin() else {
            return;
        };
        let mut lease = local.lease.subscribe();
        let mut ended = self.cancel_rx();
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = ended.wait_for(|ended| *ended) => return,
                _ = lease.wait_for(|revoked| *revoked) => {}
            }
            if let Some(session) = session.upgrade() {
                session.cancel_relays();
                stop_generation(&session).await;
            }
        });
    }

    /// Check a presented capability (constant time). Tickets past their TTL are dropped.
    pub fn access(&self, presented: Option<&str>) -> MediaAccess {
        let Some(presented) = presented.filter(|p| !p.is_empty()) else {
            return MediaAccess::Denied;
        };
        if constant_eq(presented, &self.cap) {
            return MediaAccess::Session;
        }
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|_, expiry| *expiry > Instant::now());
        if tickets.keys().any(|t| constant_eq(presented, t)) {
            MediaAccess::Ticket
        } else {
            MediaAccess::Denied
        }
    }

    pub fn mint_ticket(&self) -> String {
        let ticket = random_token();
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|_, expiry| *expiry > Instant::now());
        tickets.insert(ticket.clone(), Instant::now() + TICKET_TTL);
        ticket
    }

    pub fn revoke_tickets(&self) {
        self.tickets.lock().unwrap().clear();
    }

    /// Media bytes went out: renews the idle clock (playlists never call this).
    pub fn touch_media(&self, bytes: u64) {
        *self.last_media.lock().unwrap() = Instant::now();
        *self.last_seen.lock().unwrap() = Instant::now();
        self.bytes_served.fetch_add(bytes, Ordering::Relaxed);
        if let Some(lease) = self.debrid_lease.lock().unwrap().as_ref() {
            lease.renew();
        }
    }

    pub fn touch_seen(&self) {
        *self.last_seen.lock().unwrap() = Instant::now();
    }

    pub(crate) fn report_activity(&self, stopped: bool) {
        *self.last_progress.lock().unwrap() = (!stopped).then(Instant::now);
    }

    /// The browser reported a moving playhead within [`IDLE_TEARDOWN`] (it reports every ten
    /// seconds while playing, and once when it pauses).
    pub(crate) fn reported_playing(&self) -> bool {
        self.last_progress
            .lock()
            .unwrap()
            .is_some_and(|at| at.elapsed() <= IDLE_TEARDOWN)
    }

    pub fn media_idle(&self) -> Duration {
        self.last_media.lock().unwrap().elapsed()
    }

    pub fn bytes_served(&self) -> u64 {
        self.bytes_served.load(Ordering::Relaxed)
    }

    /// The wire description for the phone.
    pub fn wire(&self) -> WatchSession {
        self.wire_with_revision().0
    }

    fn wire_with_revision(&self) -> (WatchSession, u32) {
        let playback = self.plan.lock().unwrap();
        let plan = &playback.lane;
        let audio_index = playback.audio_index;
        let revision = self.revision();
        let q = self.media_query_for(revision);
        let base = format!("/api/v1/watch/{}", self.sid);
        let (url, stream_url, playlist) = match plan.lane {
            Lane::Direct { via } => {
                let url = match self.source.origin() {
                    SourceOrigin::Http { url, .. } if via == lanes::DirectVia::Cdn => url.clone(),
                    // Only an HTTP source has a URL of its own to emit. An
                    // addon's stream is always the session's file route,
                    // whatever the plan said about the CDN.
                    SourceOrigin::Http { .. }
                    | SourceOrigin::Local(_)
                    | SourceOrigin::Adapter { .. }
                    | SourceOrigin::Addon { .. } => {
                        format!("{base}/file{q}")
                    }
                };
                (Some(url), None, None)
            }
            Lane::Remux { playlist, .. } => (
                Some(format!("{base}/index.m3u8{q}")),
                Some(format!("{base}/stream.mp4{q}")),
                Some(match playlist {
                    PlaylistKind::Vod => "vod".to_string(),
                    PlaylistKind::Event => "event".to_string(),
                }),
            ),
            _ => (None, None, None),
        };
        let night = matches!(
            plan.lane,
            Lane::Remux {
                audio: AudioPlan::Aac { night: true },
                ..
            }
        );
        let (subtitles, auto_subtitle) = {
            let mut subs = self.subtitles.lock().unwrap();
            let list = display_ordered_subtitles(
                &subs.entries,
                self.meta.preferred_subtitle_lang.as_deref(),
                &self.sid,
                &q,
            );
            let auto = match subs.last_auto {
                _ if self.meta.subtitles_off => None,
                Some((prev_audio, Some(prev_id)))
                    if prev_audio == audio_index && subs.by_id(prev_id).is_some() =>
                {
                    Some(prev_id)
                }
                _ => {
                    let pick = compute_auto_subtitle(
                        &subs.entries,
                        &self.source.audio_tracks,
                        audio_index,
                        self.meta.preferred_subtitle_lang.as_deref(),
                    );
                    subs.last_auto = Some((audio_index, pick));
                    pick
                }
            };
            (list, auto)
        };
        let watch = WatchSession {
            display_season: self.meta.display_season,
            sid: self.sid.clone(),
            playback_id: self.playback_id.clone(),
            lane: plan.lane.wire(),
            handoff_reason: (plan.lane == Lane::Handoff)
                .then_some(plan.handoff_reason)
                .flatten(),
            url,
            stream_url,
            playlist,
            mime: plan.mime.clone(),
            start_secs: self.start_secs(),
            duration_secs: self.meta.duration_secs,
            title: self.meta.title.clone(),
            subtitle: self.meta.subtitle.clone(),
            artwork: self.meta.artwork.clone(),
            truth: plan.truth.clone(),
            subtitles,
            auto_subtitle,
            audio_tracks: self.source.audio_tracks.clone(),
            audio_index,
            preferred_subtitle_lang: self.meta.preferred_subtitle_lang.clone(),
            night_mix_available: matches!(plan.lane, Lane::Remux { audio, .. } if audio != AudioPlan::None),
            night_mix: night,
            from_device: self.meta.from_device.clone(),
            from_name: self.meta.from_name.clone(),
            audience: self.meta.audience.clone(),
            media_id: self.meta.media_id.clone(),
            season: self.meta.season,
            episode: self.meta.episode,
            idle_secs: IDLE_TEARDOWN.as_secs(),
            offset_secs: match plan.lane {
                Lane::Remux {
                    playlist: PlaylistKind::Event,
                    ..
                } => self.offset_secs(),
                _ => 0.0,
            },
        };
        (watch, revision)
    }
}

/// Inputs for a new session.
pub struct NewSession {
    pub source: SourceRecord,
    pub plan: LanePlan,
    pub keyframes_ms: Option<Vec<i64>>,
    pub cue_index: Option<Arc<CueIndex>>,
    pub start_secs: f64,
    pub meta: SessionMeta,
    pub owner_principal: String,
    pub playback_id: String,
    pub audio_channels: Option<u8>,
    pub(crate) debrid_lease: Option<DebridLease>,
    /// The session's hold on its addon relay, for a source the brain
    /// relays from an addon.
    pub(crate) addon_hold: Option<velvet_plugins::RelayHold>,
}

/// Why a watch operation could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchError {
    NotFound,
    InvalidAudioIndex,
    AudioSwitchUnavailable,
    /// Every remux slot is in use.
    Busy,
    /// `ffmpeg` produced nothing within [`STARTUP_DEADLINE`].
    Timeout,
    Failed,
}

/// What one byte probe of a server-owned source found (cached per source).
#[derive(Debug, Clone)]
pub struct ProbedSource {
    pub facts: lanes::SourceFacts,
    /// Video keyframe starts from Matroska `Cues` (the VOD grid).
    pub keyframes_ms: Option<Vec<i64>>,
    /// Full Matroska `Cues` index (tracks + byte addresses) for windowed embedded subtitles.
    pub cue_index: Option<Arc<CueIndex>>,
}

/// Maximum decoded subtitle events retained per 60 s window cache entry.
pub(crate) const MAX_SUB_WINDOW_EVENTS: usize = 4_000;
/// Maximum decoded payload bytes retained per 60 s window cache entry (2 MiB).
const MAX_SUB_WINDOW_EVENT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct CachedSubWindow {
    pub(crate) events: Vec<ExtractedSubEvent>,
    /// True only when the entire 60 s window was extracted within the byte/event budget.
    pub(crate) complete: bool,
}

/// Session-independent view of a probed MKV source for embedded subtitle extraction.
#[derive(Clone, Copy)]
pub(crate) struct SubSource<'a> {
    pub(crate) source: &'a SourceRecord,
    pub(crate) cue_index: &'a CueIndex,
}

type SubWindowKey = (String, u32, u32);
type SubWindowCell = Arc<tokio::sync::OnceCell<Arc<CachedSubWindow>>>;
type ClusterHdrMap = Arc<Mutex<HashMap<u64, u64>>>;
type SourceValidatorCell = Arc<Mutex<Option<String>>>;

#[derive(Default)]
struct SubWindowCache {
    cells: HashMap<SubWindowKey, SubWindowCell>,
    order: VecDeque<SubWindowKey>,
}

impl SubWindowCache {
    fn get_or_insert(&mut self, key: SubWindowKey) -> SubWindowCell {
        if let Some(cell) = self.cells.get(&key) {
            return cell.clone();
        }
        while self.cells.len() >= MAX_CACHED_SUB_WINDOWS {
            if let Some(oldest) = self.order.pop_front() {
                self.cells.remove(&oldest);
            } else {
                break;
            }
        }
        let cell = Arc::new(tokio::sync::OnceCell::new());
        self.cells.insert(key.clone(), cell.clone());
        self.order.push_back(key);
        cell
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CandidateCacheKey {
    viewer: String,
    stream_id: String,
    title_key: String,
    season: Option<u16>,
    episode: Option<u16>,
}

#[derive(Default)]
struct CandidateCache {
    entries: HashMap<CandidateCacheKey, ResolvedCandidateEntry>,
    pending: HashMap<String, std::sync::Weak<()>>,
}

pub(crate) struct CandidateWrite<'a> {
    media_id: &'a str,
    key: String,
    generation: Arc<()>,
}

/// A server-owned candidate remembered from `resolve_streams` so `POST /api/v1/watch`
/// with an explicit `stream_id` never accepts client URLs or re-scrapes providers.
#[derive(Clone)]
pub struct ResolvedCandidateEntry {
    pub candidate: velvet_proto::StreamCandidate,
    pub media_id: String,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub title: String,
    pub kind: velvet_proto::MediaKind,
    pub recorded: Instant,
}

enum StartKeyState {
    InFlight(tokio::sync::watch::Receiver<Option<Result<String, ()>>>),
    Ready(String),
}

struct StartKeyEntry {
    id: u64,
    payload_hash: String,
    created: Instant,
    state: StartKeyState,
}

type StartKeysMap = Arc<Mutex<HashMap<(String, String), StartKeyEntry>>>;

pub(crate) enum StartIdempotency {
    Leader(StartKeyGuard),
    Follow(tokio::sync::watch::Receiver<Option<Result<String, ()>>>),
    Replay(String),
    Conflict,
}

/// Drops an in-flight start key unless `finish(sid)` records the winning session id.
pub(crate) struct StartKeyGuard {
    map: StartKeysMap,
    key: (String, String),
    entry_id: u64,
    tx: Option<tokio::sync::watch::Sender<Option<Result<String, ()>>>>,
    finished: bool,
}

impl StartKeyGuard {
    pub(crate) fn finish(mut self, sid: String) {
        self.finished = true;
        if let Some(entry) = self.map.lock().unwrap().get_mut(&self.key)
            && entry.id == self.entry_id
        {
            entry.state = StartKeyState::Ready(sid.clone());
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(Ok(sid)));
        }
    }
}

impl Drop for StartKeyGuard {
    fn drop(&mut self) {
        if !self.finished {
            let mut map = self.map.lock().unwrap();
            if map.get(&self.key).is_some_and(|e| e.id == self.entry_id) {
                map.remove(&self.key);
            }
            drop(map);
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(Some(Err(())));
            }
        }
    }
}

// A Guest has no durable playhead. For an old TV that omits *both* ids on
// progress we can also locate a recent play by a peer + title-unit digest.
// No profile name, media id or Guest history is retained here.
struct RecentPlay {
    at: Instant,
    guest: bool,
    legacy_tv: Option<(String, String, String)>, // (unit digest, device, viewer digest)
}

/// Maximum total buffered bytes retained across `WatchService::probed_bytes`.
const MAX_PROBED_BYTES_TOTAL: usize = 16 * 1024 * 1024;
/// Maximum number of parked speculative byte-0 probe spans awaiting session admission.
const MAX_PROBED_SPANS: usize = 8;
/// Reap an unclaimed pre-ignited `StreamPipe` after this duration.
const UNCLAIMED_STREAM_TTL: Duration = Duration::from_secs(15);

/// Runtime-configurable mobile TTFF tuning flags. Production uses [`WatchTuning::default`]
/// (all optimizations enabled); benchmarks toggle individual arms for controlled A/B testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchTuning {
    /// Team B: cap `ffmpeg`'s pre-seek `avformat_find_stream_info` pass (`-probesize 32768
    /// -analyzeduration 50000 -fpsprobesize 0`) and remove the 12 ms `grace_after_probed` stall.
    pub fast_ffmpeg_probe: bool,
    /// Team B: target fragment duration in microseconds for `/stream.mp4` (`80_000` vs `200_000`).
    pub stream_frag_duration_us: u32,
    /// Team B: keep the byte-0 probe HTTP response alive and hand it straight into `WatchSpan(0..)`.
    pub fuse_probe_span: bool,
    /// Team A: fetch a bounded speculative MKV tail concurrently with the byte-0 head probe.
    pub parallel_mkv_tail_probe: bool,
    /// Team A: reuse probe facts + sparse head/Cues across taps keyed by `(url, size_bytes)`.
    pub content_addressed_probe_cache: bool,
}

impl Default for WatchTuning {
    fn default() -> Self {
        Self {
            fast_ffmpeg_probe: true,
            stream_frag_duration_us: 80_000,
            fuse_probe_span: true,
            parallel_mkv_tail_probe: true,
            content_addressed_probe_cache: true,
        }
    }
}

impl WatchTuning {
    /// Post-Wave-2 (`021fe43a`) behavior for apples-to-apples A/B baselines.
    pub fn r2_baseline() -> Self {
        Self {
            fast_ffmpeg_probe: false,
            stream_frag_duration_us: 200_000,
            fuse_probe_span: false,
            parallel_mkv_tail_probe: false,
            content_addressed_probe_cache: false,
        }
    }

    /// Team B (Iterate & Deepen) arm only.
    pub fn team_b() -> Self {
        Self {
            fast_ffmpeg_probe: true,
            stream_frag_duration_us: 80_000,
            fuse_probe_span: true,
            parallel_mkv_tail_probe: false,
            content_addressed_probe_cache: false,
        }
    }

    /// Team A (Net-New / Orthogonal) arm only.
    pub fn team_a() -> Self {
        Self {
            fast_ffmpeg_probe: false,
            stream_frag_duration_us: 200_000,
            fuse_probe_span: false,
            parallel_mkv_tail_probe: true,
            content_addressed_probe_cache: true,
        }
    }
}

type ContentProbeEntry = (Instant, Arc<ProbedSource>, Option<Arc<SparseBytes>>);

type FfmpegAttempt = Arc<tokio::sync::OnceCell<Result<(), FfmpegProbeError>>>;

pub struct WatchService {
    /// Each playback relay holds a receiver for its body lifetime. The scanner
    /// waits for the last receiver to drop, including on disconnect or error.
    pub(crate) relays: tokio::sync::watch::Sender<()>,
    root: PathBuf,
    /// [`STARTUP_DEADLINE`], and [`ADDON_STARTUP_DEADLINE`] for a relayed
    /// addon stream (tests shorten both).
    startup_deadline: Mutex<(Duration, Duration)>,
    /// Flipped once at shutdown: relays end, idle reaping stops.
    stopping: tokio::sync::watch::Sender<bool>,
    sources: Mutex<HashMap<String, SourceRecord>>,
    recent_plays: Mutex<HashMap<String, RecentPlay>>,
    probed: Mutex<HashMap<String, (Instant, Arc<ProbedSource>)>>,
    probed_bytes: Mutex<HashMap<String, (Instant, Arc<SparseBytes>)>>,
    probed_spans: Mutex<HashMap<String, Arc<proxy::WatchSpan>>>,
    probed_by_content: Mutex<HashMap<String, ContentProbeEntry>>,
    tuning: Mutex<WatchTuning>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    candidates: Mutex<CandidateCache>,
    start_keys: StartKeysMap,
    next_start_key_id: AtomicU64,
    ffmpeg: OnceLock<Option<FfmpegInfo>>,
    ffmpeg_attempt: Mutex<FfmpegAttempt>,
    pub(crate) speech: crate::subsync::speech::Service,
    permits: Arc<Semaphore>,
    /// Dedicated range-fetch semaphore for embedded MKV subtitles (isolated from preflight & ffmpeg).
    sub_range_permits: Arc<Semaphore>,
    sub_window_cache: Mutex<SubWindowCache>,
    cluster_hdr_cache: Mutex<HashMap<String, ClusterHdrMap>>,
    sub_validators: Mutex<HashMap<String, SourceValidatorCell>>,
    direct_subs: Mutex<direct_subs::DirectSubCache>,
    upstream: proxy::Upstream,
    allow_private: AtomicBool,
    loopback: tokio::sync::OnceCell<SocketAddr>,
    reaper: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl WatchService {
    /// The scratch root is service-owned: anything left by a crashed brain is swept.
    pub fn new(data_dir: &Path) -> Result<Self> {
        let root = data_dir.join("watch");
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        Ok(Self {
            root,
            relays: tokio::sync::watch::channel(()).0,
            startup_deadline: Mutex::new((STARTUP_DEADLINE, ADDON_STARTUP_DEADLINE)),
            stopping: tokio::sync::watch::channel(false).0,
            sources: Mutex::new(HashMap::new()),
            recent_plays: Mutex::new(HashMap::new()),
            probed: Mutex::new(HashMap::new()),
            probed_bytes: Mutex::new(HashMap::new()),
            probed_spans: Mutex::new(HashMap::new()),
            probed_by_content: Mutex::new(HashMap::new()),
            tuning: Mutex::new(WatchTuning::default()),
            sessions: Mutex::new(HashMap::new()),
            candidates: Mutex::default(),
            start_keys: Arc::new(Mutex::new(HashMap::new())),
            next_start_key_id: AtomicU64::new(1),
            ffmpeg: OnceLock::new(),
            ffmpeg_attempt: Mutex::default(),
            speech: Default::default(),
            permits: Arc::new(Semaphore::new(supervisor::MAX_FFMPEG)),
            sub_range_permits: Arc::new(Semaphore::new(MAX_SUB_RANGE_PERMITS)),
            sub_window_cache: Mutex::new(SubWindowCache::default()),
            cluster_hdr_cache: Mutex::new(HashMap::new()),
            sub_validators: Mutex::new(HashMap::new()),
            direct_subs: Mutex::new(direct_subs::DirectSubCache::default()),
            upstream: proxy::Upstream::new().context("failed to build the watch relay client")?,
            allow_private: AtomicBool::new(false),
            loopback: tokio::sync::OnceCell::new(),
            reaper: Mutex::new(None),
        })
    }

    fn cluster_hdr_cache_for(&self, source_id: &str) -> ClusterHdrMap {
        let mut map = self.cluster_hdr_cache.lock().unwrap();
        if map.len() >= 64 && !map.contains_key(source_id) {
            map.clear();
        }
        map.entry(source_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(HashMap::new())))
            .clone()
    }

    fn sub_validator_for(&self, source_id: &str) -> SourceValidatorCell {
        let mut map = self.sub_validators.lock().unwrap();
        if map.len() >= 64 && !map.contains_key(source_id) {
            map.clear();
        }
        map.entry(source_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(None)))
            .clone()
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn set_ffmpeg_for_test(&self, info: FfmpegInfo) {
        assert!(self.ffmpeg.set(Some(info)).is_ok());
    }
    #[cfg(test)]
    pub(crate) fn seed_sub_window(
        &self,
        source_id: &str,
        track_idx: u32,
        window_idx: u32,
        events: Vec<ExtractedSubEvent>,
    ) {
        let cell = self.sub_window_cache.lock().unwrap().get_or_insert((
            source_id.into(),
            track_idx,
            window_idx,
        ));
        let window = CachedSubWindow {
            events,
            complete: true,
        };
        assert!(cell.set(Arc::new(window)).is_ok());
    }

    pub(crate) fn direct_subs(&self) -> &Mutex<direct_subs::DirectSubCache> {
        &self.direct_subs
    }

    /// Clear cached direct-play subtitle state and source record on stop or supersession.
    /// The source itself stays for late reports, so sampling it ends here.
    pub fn release_direct_playback(&self, playback_id: &str) {
        self.speech.stop(playback_id);
        self.direct_subs.lock().unwrap().remove(playback_id);
        self.sub_validators.lock().unwrap().remove(playback_id);
        self.cluster_hdr_cache.lock().unwrap().remove(playback_id);
    }

    /// Extract (or return cached) 60 s window `window_idx` of an embedded MKV subtitle track.
    /// Single-flight per `(source_id, track_idx, window_idx)` so concurrent requests share one fetch.
    pub(crate) async fn extract_embedded_window(
        &self,
        src: SubSource<'_>,
        track_slot: usize,
        window_idx: u32,
    ) -> Result<Arc<CachedSubWindow>> {
        let Some(track) = src.cue_index.tracks.get(track_slot) else {
            anyhow::bail!("embedded subtitle track slot out of range");
        };
        let key = (
            src.source.source_id.clone(),
            track.sub.track_idx,
            window_idx,
        );
        let cell = self.sub_window_cache.lock().unwrap().get_or_insert(key);
        let window = cell
            .get_or_try_init(|| async {
                let from_ms = (u64::from(window_idx) * SUB_WINDOW_MS) as i64;
                let to_ms = ((u64::from(window_idx) + 1) * SUB_WINDOW_MS) as i64;
                let hdr_cache = self.cluster_hdr_cache_for(&src.source.source_id);
                let range_src: &dyn RangeSource = match src.source.origin() {
                    SourceOrigin::Local(local) => &LocalRangeSource::new(local.clone()),
                    SourceOrigin::Adapter { source, adapters } => {
                        &crate::adapters::proxy::AdapterRangeSource::new(
                            adapters.clone(),
                            source.clone(),
                        )
                    }
                    // Looks at the file through the plugin host's probe
                    // path, in the pool probes have to themselves.
                    SourceOrigin::Addon { relay, addons } => &addons.ranges(relay),
                    SourceOrigin::Http { url, headers } => &HttpRangeSource::new(
                        self.client().clone(),
                        url.clone(),
                        headers.clone(),
                        self.sub_range_permits.clone(),
                        self.allows_private(),
                        src.source.size_bytes,
                        self.sub_validator_for(&src.source.source_id),
                    ),
                };
                let extracted = if track.sub.codec == crate::preflight::model::SubCodec::Tx3g {
                    crate::preflight::mp4::subtitles::extract(range_src, track, from_ms, to_ms)
                        .await?
                } else {
                    extract_window(
                        range_src,
                        src.cue_index,
                        track,
                        from_ms,
                        to_ms,
                        &hdr_cache,
                        DEFAULT_WINDOW_BYTE_BUDGET,
                    )
                    .await?
                };
                let mut total_bytes = 0usize;
                let mut capped =
                    Vec::with_capacity(extracted.events.len().min(MAX_SUB_WINDOW_EVENTS));
                let mut truncated = extracted.budget_exceeded;
                for ev in extracted.events {
                    if capped.len() >= MAX_SUB_WINDOW_EVENTS
                        || total_bytes.saturating_add(ev.payload.len()) > MAX_SUB_WINDOW_EVENT_BYTES
                    {
                        truncated = true;
                        break;
                    }
                    total_bytes += ev.payload.len();
                    capped.push(ev);
                }
                Ok::<Arc<CachedSubWindow>, anyhow::Error>(Arc::new(CachedSubWindow {
                    events: capped,
                    complete: !truncated,
                }))
            })
            .await?;
        Ok(window.clone())
    }

    /// Best-effort background pre-warm of the first 60 s window for the auto-selected embedded
    /// subtitle track, fired once after the first media bytes are served so it never contends
    /// with video startup or floods the CDN with range requests before Frame 0.
    pub(crate) fn maybe_prewarm_auto_embedded_subtitle(self: &Arc<Self>, session: &Arc<Session>) {
        if session.sub_prewarmed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.prewarm_auto_embedded_subtitle(session);
    }

    /// Best-effort background pre-warm of the first 60 s window for the auto-selected embedded
    /// subtitle track so initial cues are already cached when the browser attaches.
    pub(crate) fn prewarm_auto_embedded_subtitle(self: &Arc<Self>, session: &Arc<Session>) {
        let wire = session.wire();
        let Some(auto_id) = wire.auto_subtitle else {
            return;
        };
        let track_slot = {
            let subs = session.subtitles.lock().unwrap();
            match subs.by_id(auto_id).map(|e| &e.kind) {
                Some(SessionSubKind::Embedded { track_slot, .. }) => Some(*track_slot),
                _ => None,
            }
        };
        let Some(track_slot) = track_slot else {
            return;
        };
        let Some(cue_index) = session.cue_index.clone() else {
            return;
        };
        let start_window = ((session.start_secs().max(0.0) as u64) / SUB_WINDOW_SECS) as u32;
        let svc = self.clone();
        let source = session.source.clone();
        let mut cancel = session.cancel_rx();
        tokio::spawn(async move {
            if *cancel.borrow() {
                return;
            }
            let sub_src = SubSource {
                source: &source,
                cue_index: &cue_index,
            };
            tokio::select! {
                biased;
                _ = cancel.wait_for(|c| *c) => {}
                _ = svc.extract_embedded_window(sub_src, track_slot, start_window) => {}
            }
        });
    }

    pub(crate) fn prewarm_embedded_source_window(
        self: &Arc<Self>,
        source: SourceRecord,
        cue_index: Arc<CueIndex>,
        track_slot: usize,
        window_idx: u32,
    ) {
        let svc = self.clone();
        tokio::spawn(async move {
            let sub_src = SubSource {
                source: &source,
                cue_index: &cue_index,
            };
            let _ = svc
                .extract_embedded_window(sub_src, track_slot, window_idx)
                .await;
        });
    }

    pub fn set_allow_private(&self, allow: bool) {
        self.allow_private.store(allow, Ordering::Relaxed);
    }

    /// Sampling gives way while a viewer waits on a remux: at once for its first output, and
    /// for later media once the wait is long enough to be a stall. A remux that keeps ahead of
    /// its viewer leaves room for both.
    fn yield_sampling<'a>(
        &'a self,
        held: &mut Option<crate::subsync::speech::Priority<'a>>,
        started: bool,
        poll_step: u32,
    ) {
        if held.is_none() && (!started || poll_step > STALL_POLL_STEPS) {
            *held = Some(self.speech.playback());
        }
    }
    pub(crate) fn mark_sync_lan(&self, id: &str, peer: Option<IpAddr>) {
        if let Some(src) = self.sources.lock().unwrap().get_mut(id) {
            src.sync_lan = peer.map(|p| p.to_canonical());
        }
    }
    pub(crate) fn allows_private(&self) -> bool {
        self.allow_private.load(Ordering::Relaxed)
    }

    pub(crate) fn client(&self) -> &reqwest::Client {
        self.upstream.client(self.allows_private())
    }

    pub(crate) fn shutdown_rx(&self) -> tokio::sync::watch::Receiver<bool> {
        self.stopping.subscribe()
    }

    /// What a relay of one of this service's sessions runs with: tracks both brain shutdown
    /// and per-session teardown, and keeps the session's debrid lease alive until the body drops.
    pub(crate) fn relay_ctx_for(&self, session: &Session) -> proxy::RelayCtx<'_> {
        proxy::RelayCtx {
            client: self.client(),
            allow_private: self.allows_private(),
            shutdown: self.stopping.subscribe(),
            session_cancel: session.cancelled.subscribe(),
            lease_hold: session.debrid_lease_handle(),
            source_stop: session.addon_stop(),
            supervised_reader: false,
        }
    }

    /// Does `source`'s upstream pass the host checks (scheme, no userinfo, no loopback or
    /// private address, literal or resolved)? A source that fails is never offered.
    pub async fn upstream_allowed(&self, source: &SourceRecord) -> bool {
        match source.origin() {
            SourceOrigin::Local(local) => local.check().await.is_ok(),
            SourceOrigin::Adapter { source, adapters } => adapters
                .active_runtime(&source.adapter_id)
                .is_some_and(|(_, g)| g == source.generation),
            SourceOrigin::Http { url, .. } => proxy::validate_upstream(url, self.allows_private())
                .await
                .is_ok(),
            // A relayed addon stream has no URL to check: it can be read
            // while its relay is live. Costs no request.
            SourceOrigin::Addon { relay, addons } => addons.is_live(relay),
        }
    }

    /// How long a request of `session` waits for its generation's output.
    fn startup_deadline(&self, session: &Session) -> Duration {
        let (plain, addon) = *self.startup_deadline.lock().unwrap();
        match session.source.origin() {
            SourceOrigin::Addon { .. } => addon,
            SourceOrigin::Http { .. } | SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } => {
                plain
            }
        }
    }

    #[doc(hidden)]
    pub fn set_startup_deadline_for_tests(&self, deadline: Duration) {
        *self.startup_deadline.lock().unwrap() = (deadline, deadline);
    }

    /// The boot probe warms this cache. Retry transient errors on demand.
    pub async fn ffmpeg(&self) -> Option<&FfmpegInfo> {
        self.probe().await.ok()
    }

    pub async fn probe(&self) -> Result<&FfmpegInfo, FfmpegProbeError> {
        self.probe_with(supervisor::probe_ffmpeg).await
    }

    async fn probe_with<F>(
        &self,
        probe: impl FnOnce() -> F,
    ) -> Result<&FfmpegInfo, FfmpegProbeError>
    where
        F: Future<Output = Result<FfmpegInfo, FfmpegProbeError>>,
    {
        if self.ffmpeg.get().is_none() {
            // Share even a failed attempt with its waiters. get_or_try_init alone
            // would make every queued caller run its own probe after a timeout.
            let attempt = self.ffmpeg_attempt.lock().unwrap().clone();
            (*attempt
                .get_or_init(|| async {
                    let info = match probe().await {
                        Ok(info) => Some(info),
                        Err(FfmpegProbeError::NotFound) => None,
                        Err(err) => {
                            *self.ffmpeg_attempt.lock().unwrap() = FfmpegAttempt::default();
                            return Err(err);
                        }
                    };
                    let _ = self.ffmpeg.set(info);
                    Ok(())
                })
                .await)?;
        }
        self.ffmpeg
            .get()
            .and_then(Option::as_ref)
            .ok_or(FfmpegProbeError::NotFound)
    }

    /// Already-probed state without waiting (diagnostics).
    pub fn ffmpeg_version(&self) -> Option<String> {
        self.ffmpeg
            .get()
            .and_then(|f| f.as_ref())
            .map(|f| f.version.clone())
    }

    #[doc(hidden)]
    pub fn set_ffmpeg_for_tests(&self, info: Option<FfmpegInfo>) {
        let _ = self.ffmpeg.set(info);
    }

    pub(crate) fn remember_play(
        &self,
        id: &str,
        guest: bool,
        legacy_tv: Option<(String, String, String)>,
    ) {
        if !guest && legacy_tv.is_none() {
            return;
        }
        let mut plays = self.recent_plays.lock().unwrap();
        plays.retain(|_, play| play.at.elapsed() < SOURCE_TTL);
        if plays.len() >= MAX_SOURCES
            && let Some(oldest) = plays
                .iter()
                .min_by_key(|(_, play)| play.at)
                .map(|(id, _)| id.clone())
        {
            plays.remove(&oldest);
        }
        // Replaying the same unit under the same viewer and device renews
        // the lease. Retain ambiguity only across distinct owners. Keep an
        // older Guest marker by id even after its legacy lookup is retired.
        if let Some(identity) = &legacy_tv {
            for play in plays.values_mut() {
                if play.legacy_tv.as_ref() == Some(identity) {
                    play.legacy_tv = None;
                }
            }
            plays.retain(|_, play| play.guest || play.legacy_tv.is_some());
        }
        plays.insert(
            id.to_owned(),
            RecentPlay {
                at: Instant::now(),
                guest,
                legacy_tv,
            },
        );
    }

    pub(crate) fn guest_play(&self, id: &str) -> bool {
        self.recent_plays
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|play| play.guest && play.at.elapsed() < SOURCE_TTL)
    }

    /// The digest alone never confers ownership. The caller still validates
    /// the recovered playback id and device against the live lease.
    pub(crate) fn legacy_tv_play(
        &self,
        digest: &str,
    ) -> Result<Option<(String, String)>, &'static str> {
        let plays = self.recent_plays.lock().unwrap();
        let mut matching = plays.iter().filter_map(|(id, play)| {
            let (key, device, _) = play.legacy_tv.as_ref()?;
            (key == digest && play.at.elapsed() < SOURCE_TTL).then_some((id, device))
        });
        let first = matching.next();
        if matching.next().is_some() {
            // Multiple plays of this unit from the same peer. Choosing the
            // latest would credit a late packet to the wrong viewer.
            return Err("profile_changed");
        }
        Ok(first.map(|(id, tv)| (id.clone(), tv.clone())))
    }

    pub fn remember_source(&self, mut record: SourceRecord) {
        let screen = record.owner_device.as_deref();
        self.speech.registered(&record.source_id, screen);
        let mut sources = self.sources.lock().unwrap();
        sources.retain(|_, s| s.registered.elapsed() < SOURCE_TTL);
        // Enriching a play's source details must not change who started it.
        if let Some(existing) = sources.get(&record.source_id) {
            record.sync_lan = existing.sync_lan;
            record.viewer.clone_from(&existing.viewer);
            record.owner_device.clone_from(&existing.owner_device);
        }
        if sources.len() >= MAX_SOURCES
            && let Some(oldest) = sources
                .iter()
                .min_by_key(|(_, s)| s.registered)
                .map(|(k, _)| k.clone())
        {
            sources.remove(&oldest);
        }
        sources.insert(record.source_id.clone(), record);
    }

    pub fn probed(&self, source_id: &str) -> Option<Arc<ProbedSource>> {
        let probed = self.probed.lock().unwrap();
        probed.get(source_id).map(|(_, probe)| probe.clone())
    }

    pub fn remember_probe(&self, source_id: &str, probe: ProbedSource) -> Arc<ProbedSource> {
        let probe = Arc::new(probe);
        let mut probed = self.probed.lock().unwrap();
        if probed.len() >= MAX_SOURCES {
            let live: std::collections::HashSet<String> =
                self.sources.lock().unwrap().keys().cloned().collect();
            probed.retain(|k, _| live.contains(k));
        }
        probed.insert(source_id.to_string(), (Instant::now(), probe.clone()));
        probe
    }

    pub fn tuning(&self) -> WatchTuning {
        *self.tuning.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_tuning(&self, tuning: WatchTuning) {
        *self.tuning.lock().unwrap_or_else(|e| e.into_inner()) = tuning;
    }

    pub(crate) fn remember_probed_bytes_arc(&self, source_id: &str, sparse: Arc<SparseBytes>) {
        if sparse.buffered_bytes() == 0 {
            return;
        }
        let mut map = self.probed_bytes.lock().unwrap();
        let now = Instant::now();
        map.insert(source_id.to_string(), (now, sparse));
        let mut total_bytes: usize = map.values().map(|(_, s)| s.buffered_bytes() as usize).sum();
        while (map.len() > MAX_SOURCES || total_bytes > MAX_PROBED_BYTES_TOTAL) && map.len() > 1 {
            let oldest = map
                .iter()
                .filter(|(k, _)| k.as_str() != source_id)
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            if let Some((_, removed)) = map.remove(&oldest) {
                total_bytes = total_bytes.saturating_sub(removed.buffered_bytes() as usize);
            }
        }
    }

    pub(crate) fn probed_bytes(&self, source_id: &str) -> Option<Arc<SparseBytes>> {
        self.probed_bytes
            .lock()
            .unwrap()
            .get(source_id)
            .map(|(_, s)| s.clone())
    }

    pub(crate) fn remember_probed_span(&self, source_id: &str, span: Arc<proxy::WatchSpan>) {
        let mut evicted = Vec::new();
        {
            let mut map = self.probed_spans.lock().unwrap();
            map.retain(|_, s| !s.is_expired_unadopted());
            if let Some(prev) = map.insert(source_id.to_string(), span) {
                evicted.push(prev);
            }
            while map.len() > MAX_PROBED_SPANS {
                if let Some(k) = map.keys().find(|k| k.as_str() != source_id).cloned() {
                    if let Some(old) = map.remove(&k) {
                        evicted.push(old);
                    }
                } else {
                    break;
                }
            }
        }
        for s in evicted {
            s.clear();
        }
    }

    pub(crate) fn take_probed_span(&self, source_id: &str) -> Option<Arc<proxy::WatchSpan>> {
        self.probed_spans.lock().unwrap().remove(source_id)
    }

    pub(crate) fn discard_probed_span(&self, source_id: &str) {
        if let Some(span) = self.probed_spans.lock().unwrap().remove(source_id) {
            span.clear();
        }
    }

    fn content_probe_key(url: &str, size_bytes: Option<u64>) -> String {
        format!("{url}\0{}", size_bytes.unwrap_or(0))
    }

    pub(crate) fn probed_by_content(
        &self,
        url: &str,
        size_bytes: Option<u64>,
    ) -> Option<(Arc<ProbedSource>, Option<Arc<SparseBytes>>)> {
        if !self.tuning().content_addressed_probe_cache {
            return None;
        }
        let key = Self::content_probe_key(url, size_bytes);
        let map = self.probed_by_content.lock().unwrap();
        let (at, probed, bytes) = map.get(&key)?;
        if at.elapsed() > SOURCE_TTL {
            return None;
        }
        Some((probed.clone(), bytes.clone()))
    }

    pub(crate) fn remember_probed_content(
        &self,
        url: &str,
        size_bytes: Option<u64>,
        probed: Arc<ProbedSource>,
        bytes: Option<Arc<SparseBytes>>,
    ) {
        if !self.tuning().content_addressed_probe_cache {
            return;
        }
        let key = Self::content_probe_key(url, size_bytes);
        let mut map = self.probed_by_content.lock().unwrap();
        if map.len() >= 32 && !map.contains_key(&key) {
            map.retain(|_, (at, _, _)| at.elapsed() <= SOURCE_TTL);
            if map.len() >= 32
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (at, _, _))| *at)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(key, (Instant::now(), probed, bytes));
    }

    pub fn source(&self, source_id: &str) -> Option<SourceRecord> {
        self.sources
            .lock()
            .unwrap()
            .get(source_id)
            .filter(|s| s.registered.elapsed() < SOURCE_TTL)
            .cloned()
    }

    /// The newest remembered source for a title unit (an older TV that reports no
    /// `playback_id` in its state).
    pub(crate) fn source_for_media(
        &self,
        viewer: &str,
        device: &str,
        title_key: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Option<SourceRecord> {
        self.sources
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.registered.elapsed() < SOURCE_TTL)
            .filter(|s| s.viewer == viewer && s.owner_device.as_deref().is_none_or(|d| d == device))
            .filter(|s| {
                s.media_id
                    .as_deref()
                    .map(velvet_db::canonical_history_key)
                    .as_deref()
                    == Some(title_key)
                    && s.season == season
                    && s.episode == episode
            })
            .max_by_key(|s| s.registered)
            .cloned()
    }

    /// Other remembered prints of the same title unit (sibling candidates).
    pub fn sources_for_unit(
        &self,
        viewer: &str,
        title_key: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Vec<SourceRecord> {
        self.sources
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.viewer == viewer && s.registered.elapsed() < SOURCE_TTL)
            .filter(|s| {
                s.media_id
                    .as_deref()
                    .map(velvet_db::canonical_history_key)
                    .as_deref()
                    == Some(title_key)
                    && s.season == season
                    && s.episode == episode
            })
            .cloned()
            .collect()
    }

    pub fn session(&self, sid: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(sid).cloned()
    }

    pub fn session_source_by_playback_id(&self, playback_id: &str) -> Option<SourceRecord> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .find(|s| s.playback_id == playback_id)
            .map(|s| s.source.clone())
    }

    pub fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    // Hold a marker only for the duration of a resolve. A mapping correction
    // can then retire slow writers without interrupting other titles or plays.
    pub(crate) fn begin_candidates<'a>(&self, media_id: &'a str) -> CandidateWrite<'a> {
        let key = velvet_db::canonical_history_key(media_id);
        let mut cache = self.candidates.lock().unwrap();
        cache.pending.retain(|_, entry| entry.strong_count() > 0);
        let entry = cache.pending.entry(key.clone()).or_default();
        let generation = entry.upgrade().unwrap_or_else(|| {
            let token = Arc::new(());
            *entry = Arc::downgrade(&token);
            token
        });
        CandidateWrite {
            media_id,
            key,
            generation,
        }
    }

    /// Retire browser picks and their underlying lookups at one boundary.
    /// A regather must not get a new ranking under the old writer marker.
    /// The callback only clears synchronous caches. Resolve takes its writer
    /// marker outside the prefetch lock, never in the reverse order.
    pub(crate) fn retire_numbering(
        &self,
        changes: &velvet_db::radar::InventoryChanges,
        retire_lookups: impl FnOnce(),
    ) {
        let mut cache = self.candidates.lock().unwrap();
        retire_lookups();
        cache.pending.retain(|key, _| !changes.contains(key, None));
        cache
            .entries
            .retain(|key, _| !changes.contains(&key.title_key, None));
    }

    /// Remember server-owned candidates produced by `resolve_streams` so Choose Source →
    /// Play Here can resolve an explicit `stream_id` without re-scraping or trusting client URLs.
    /// Keyed by `(stream_id, canonical_title_key, season, episode)` so distinct episodes from
    /// the same season pack never overwrite each other.
    pub fn remember_candidates(
        &self,
        media_id: &str,
        season: Option<u16>,
        episode: Option<u16>,
        title: &str,
        kind: velvet_proto::MediaKind,
        candidates: &[velvet_proto::StreamCandidate],
    ) {
        self.publish_candidates(
            self.begin_candidates(media_id),
            season,
            episode,
            title,
            kind,
            candidates,
        );
    }

    /// False means a mapping correction retired this writer. A caller
    /// returning picks must resolve again, never re-stamp those same rows.
    pub(crate) fn publish_candidates(
        &self,
        write: CandidateWrite<'_>,
        season: Option<u16>,
        episode: Option<u16>,
        title: &str,
        kind: velvet_proto::MediaKind,
        candidates: &[velvet_proto::StreamCandidate],
    ) -> bool {
        let now = Instant::now();
        let CandidateWrite {
            media_id,
            key: title_key,
            generation,
        } = write;
        let mut cache = self.candidates.lock().unwrap();
        if !cache
            .pending
            .get(&title_key)
            .is_some_and(|entry| entry.ptr_eq(&Arc::downgrade(&generation)))
        {
            return false;
        }
        let cache = &mut cache.entries;
        cache.retain(|_, entry| now.duration_since(entry.recorded) < CANDIDATE_TTL);
        for candidate in candidates {
            if candidate.id.trim().is_empty() {
                continue;
            }
            let key = CandidateCacheKey {
                viewer: velvet_db::viewer::current(),
                stream_id: candidate.id.clone(),
                title_key: title_key.clone(),
                season,
                episode,
            };
            if cache.len() >= MAX_CANDIDATES
                && !cache.contains_key(&key)
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, e)| e.recorded)
                    .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
            cache.insert(
                key,
                ResolvedCandidateEntry {
                    candidate: candidate.clone(),
                    media_id: media_id.to_string(),
                    season,
                    episode,
                    title: title.to_string(),
                    kind,
                    recorded: now,
                },
            );
        }
        true
    }

    /// Look up a previously resolved server-owned candidate, requiring an exact match against
    /// one of the caller's authorized `(media_id, season, episode)` targets (the normalized
    /// wire unit, or the exact raw franchise unit that normalized to it).
    pub fn lookup_candidate(
        &self,
        stream_id: &str,
        targets: &[(&str, Option<u16>, Option<u16>)],
    ) -> Option<ResolvedCandidateEntry> {
        let now = Instant::now();
        let cache = self.candidates.lock().unwrap();
        let cache = &cache.entries;
        for &(media_id, season, episode) in targets {
            let key = CandidateCacheKey {
                viewer: velvet_db::viewer::current(),
                stream_id: stream_id.to_string(),
                title_key: velvet_db::canonical_history_key(media_id),
                season,
                episode,
            };
            // Before room contexts, standalone phones resolved a public
            // candidate as Everyone and chose Guest only when starting it.
            // Never borrow a named profile's queue or a TV's session here.
            let legacy = key.viewer == velvet_proto::profiles::GUEST
                && crate::profiles::current_device().is_none();
            if let Some(entry) = cache.get(&key).or_else(|| {
                if !legacy {
                    return None;
                }
                cache.get(&CandidateCacheKey {
                    viewer: velvet_db::HOUSEHOLD_VIEWER.into(),
                    ..key
                })
            }) && now.duration_since(entry.recorded) < CANDIDATE_TTL
            {
                return Some(entry.clone());
            }
        }
        None
    }

    /// Single-flight idempotency for `POST /api/v1/watch`: identical retries share one
    /// in-flight resolve and one `sid`; payload mismatch conflicts. In-flight keys are
    /// never evicted under capacity pressure.
    pub(crate) fn begin_start_idempotency(
        &self,
        principal_id: &str,
        key: &str,
        payload_hash: &str,
    ) -> StartIdempotency {
        let map_key = (principal_id.to_string(), key.to_string());
        let now = Instant::now();
        let mut keys = self.start_keys.lock().unwrap();
        keys.retain(|_, entry| {
            matches!(entry.state, StartKeyState::InFlight(_))
                || now.duration_since(entry.created) < SESSION_TTL
        });
        if let Some(entry) = keys.get(&map_key) {
            if entry.payload_hash != payload_hash {
                return StartIdempotency::Conflict;
            }
            match &entry.state {
                StartKeyState::InFlight(rx) => return StartIdempotency::Follow(rx.clone()),
                StartKeyState::Ready(sid) => {
                    if self.sessions.lock().unwrap().contains_key(sid) {
                        return StartIdempotency::Replay(sid.clone());
                    }
                    // The previous session ended/expired; allow a fresh start under the same key.
                    keys.remove(&map_key);
                }
            }
        }
        if keys.len() >= MAX_START_KEYS
            && let Some(oldest) = keys
                .iter()
                .filter(|(_, e)| matches!(e.state, StartKeyState::Ready(_)))
                .min_by_key(|(_, e)| e.created)
                .map(|(k, _)| k.clone())
        {
            keys.remove(&oldest);
        }
        let entry_id = self.next_start_key_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = tokio::sync::watch::channel(None);
        keys.insert(
            map_key.clone(),
            StartKeyEntry {
                id: entry_id,
                payload_hash: payload_hash.to_string(),
                created: now,
                state: StartKeyState::InFlight(rx),
            },
        );
        StartIdempotency::Leader(StartKeyGuard {
            map: self.start_keys.clone(),
            key: map_key,
            entry_id,
            tx: Some(tx),
            finished: false,
        })
    }

    /// Drop a `Ready(sid)` idempotency record when its session disappeared between admission and lookup.
    pub(crate) fn clear_stale_start_key(&self, principal_id: &str, key: &str, stale_sid: &str) {
        let map_key = (principal_id.to_string(), key.to_string());
        let mut keys = self.start_keys.lock().unwrap();
        if let Some(entry) = keys.get(&map_key)
            && matches!(&entry.state, StartKeyState::Ready(sid) if sid == stale_sid)
        {
            keys.remove(&map_key);
        }
    }

    pub fn create_session(&self, new: NewSession) -> Result<Arc<Session>> {
        let sid = uuid::Uuid::new_v4().simple().to_string();
        let segments = match (&new.keyframes_ms, &new.plan.lane) {
            (
                Some(kf),
                Lane::Remux {
                    playlist: PlaylistKind::Vod,
                    ..
                },
            ) => new
                .meta
                .duration_secs
                .and_then(|d| hls::segments_from_keyframes(kf, (d * 1000.0) as u64)),
            _ => None,
        };
        let mut plan = new.plan;
        // No usable keyframe grid: an honest growing playlist instead.
        if let Lane::Remux {
            playlist: playlist @ PlaylistKind::Vod,
            ..
        } = &mut plan.lane
            && segments.is_none()
        {
            *playlist = PlaylistKind::Event;
        }
        let start_secs = new.start_secs.max(0.0);
        // An event playlist's zero is the start point from the outset, so subtitles fetched
        // before the first generation are already on its timeline.
        let offset = if matches!(
            plan.lane,
            Lane::Remux {
                playlist: PlaylistKind::Event,
                ..
            }
        ) {
            start_secs
        } else {
            0.0
        };
        let seeded_subs = seed_embedded_subtitles(new.cue_index.as_deref());
        let probed_bytes = self.probed_bytes(&new.source.source_id);
        let read_cache = Arc::new(proxy::WatchReadCache::new(probed_bytes));
        if let Some(span) = self.take_probed_span(&new.source.source_id) {
            read_cache.adopt_span(span);
        }
        let session = Arc::new(Session {
            sid: sid.clone(),
            cap: random_token(),
            loop_token: random_token(),
            tickets: Mutex::new(HashMap::new()),
            plan: Mutex::new(PlaybackPlan {
                lane: plan,
                audio_index: new.source.audio_index,
                audio_channels: new.audio_channels,
            }),
            source: new.source,
            cue_index: new.cue_index,
            tx3g: Default::default(),
            playback_id: new.playback_id,
            meta: new.meta,
            owner_principal: new.owner_principal,
            start_secs: Mutex::new(start_secs),
            segments,
            dir: self.root.join(&sid),
            slot: tokio::sync::Mutex::new(GenSlot::default()),
            last_media: Mutex::new(Instant::now()),
            last_progress: Mutex::new(None),
            last_seen: Mutex::new(Instant::now()),
            offset_secs: Mutex::new(offset),
            subtitles: Mutex::new(seeded_subs),
            subtitles_gate: tokio::sync::Mutex::new(()),
            claimed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            claim_gate: tokio::sync::Mutex::new(()),
            bytes_served: AtomicU64::new(0),
            rev: AtomicU32::new(1),
            sync_peer: Mutex::new(None),
            parked: AtomicBool::new(false),
            last_playlist: Mutex::new(None),
            cancelled: tokio::sync::watch::channel(false).0,
            paced: tokio::sync::watch::channel(false).0,
            debrid_lease: Mutex::new(new.debrid_lease.map(Arc::new)),
            addon_hold: Mutex::new(new.addon_hold),
            read_cache,
            loopback_seq: tokio::sync::watch::channel(0).0,
            sub_prewarmed: AtomicBool::new(false),
            cached_hvcc: Arc::new(Mutex::new(None)),
        });
        session.stop_with_lease();
        self.speech.begin(&session.playback_id);
        if session.meta.audience.viewer_id().is_none() {
            self.remember_play(&session.playback_id, true, None);
        }
        let evicted = {
            let mut sessions = self.sessions.lock().unwrap();
            let evict = if sessions.len() >= MAX_SESSIONS {
                sessions
                    .iter()
                    .min_by_key(|(_, s)| *s.last_seen.lock().unwrap())
                    .map(|(k, _)| k.clone())
                    .and_then(|k| sessions.remove(&k))
            } else {
                None
            };
            sessions.insert(sid, session.clone());
            evict
        };
        if let Some(old) = evicted {
            // An evicted session cancels its relays, closes its claim gate, reaps its child,
            // drops its debrid route lease once relays unwind, and sweeps its scratch.
            old.revoke_tickets();
            old.cancel_relays();
            // Given back with the streams stopped, not after the child is reaped.
            old.release_addon_hold();
            tokio::spawn(async move {
                old.close_claim_gate().await;
                stop_generation(&old).await;
                old.release_debrid_lease();
                let _ = tokio::fs::remove_dir_all(&old.dir).await;
            });
        }
        Ok(session)
    }

    /// Move an event session to `position_secs` (seconds into the title): its playlist zero
    /// becomes that point, the URIs change revision, and the next poll starts a fresh
    /// generation there. A parked session is unparked. VOD sessions only unpark (their
    /// segments are absolute). Returns whether a generation was stopped.
    pub async fn reposition(&self, session: &Arc<Session>, position_secs: Option<f64>) -> bool {
        self.speech.begin(&session.playback_id);
        let position = valid_position(position_secs);
        // Under the slot lock, like the park itself: a poll never sees half a move.
        let mut slot = session.slot.lock().await;
        if let (true, Some(at)) = (session.is_event(), position) {
            let stopped = discard_generation(&mut slot).await;
            let _plan = session.plan.lock().unwrap();
            session.set_event_position(at);
            *session.last_playlist.lock().unwrap() = None;
            session.rev.fetch_add(1, Ordering::Relaxed);
            slot.failed_event = false;
            session.parked.store(false, Ordering::SeqCst);
            return stopped;
        }
        session.parked.store(false, Ordering::SeqCst);
        false
    }

    /// Switch a remux session's track or night mix. The next fetch starts a fresh
    /// generation, at the viewer's title position for an event playlist.
    pub async fn set_audio(
        &self,
        session: &Arc<Session>,
        night: Option<bool>,
        audio_index: Option<usize>,
        position_secs: Option<f64>,
    ) -> Result<bool, WatchError> {
        let track = audio_index
            .map(|index| {
                session
                    .source
                    .audio_tracks
                    .iter()
                    .find(|track| track.index == index)
                    .ok_or(WatchError::InvalidAudioIndex)
            })
            .transpose()?;
        // The same lock guards spawning and seeking. Once an old generation is discarded,
        // its replacement can only start with the updated track, mix and timeline.
        let mut slot = session.slot.lock().await;
        let (video, playlist, night) = {
            let plan = session.plan.lock().unwrap();
            let Lane::Remux {
                video,
                audio,
                playlist,
            } = plan.lane.lane
            else {
                return Err(WatchError::AudioSwitchUnavailable);
            };
            let was_night = matches!(audio, AudioPlan::Aac { night: true });
            let night = night.unwrap_or(was_night);
            if track.is_none_or(|track| Some(track.index) == plan.audio_index) && night == was_night
            {
                return Ok(false);
            }
            if audio == AudioPlan::None {
                return Err(WatchError::AudioSwitchUnavailable);
            }
            (video, playlist, night)
        };

        discard_generation(&mut slot).await;
        slot.failed_event = false;
        let mut plan = session.plan.lock().unwrap();
        if let Some(track) = track {
            plan.audio_index = Some(track.index);
            plan.audio_channels = track.channels;
        }
        // Stereo AAC-LC works in either browser playback mode, including after a
        // switch to a source codec that cannot be copied.
        plan.lane.lane = Lane::Remux {
            video,
            audio: AudioPlan::Aac { night },
            playlist,
        };
        let lead = plan
            .lane
            .truth
            .split(" · ")
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("Same print");
        let suffix = if night {
            "Night mix"
        } else {
            "Stereo for headphones"
        };
        plan.lane.truth = format!("{lead} · {suffix}");
        if let Some(mime) = plan.lane.mime.as_mut()
            && let Some((video, _)) = mime.split_once(',')
        {
            *mime = format!("{video},mp4a.40.2\"");
        }
        if let Some(at) = valid_position(position_secs) {
            if playlist == PlaylistKind::Event {
                session.set_event_position(at);
            } else {
                *session.start_secs.lock().unwrap() = at;
            }
        }
        *session.last_playlist.lock().unwrap() = None;
        session.rev.fetch_add(1, Ordering::Relaxed);
        session.parked.store(false, Ordering::SeqCst);
        Ok(true)
    }

    pub async fn set_night_mix(
        &self,
        session: &Arc<Session>,
        night: bool,
        position_secs: Option<f64>,
    ) -> bool {
        self.set_audio(session, Some(night), None, position_secs)
            .await
            .unwrap_or(false)
    }

    pub(crate) async fn end_viewer_sessions(&self, viewer: &str) {
        let ids = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| crate::profiles::viewer_for(&s.meta.audience) == viewer)
            .map(|s| s.sid.clone())
            .collect::<Vec<_>>();
        for id in ids {
            self.end_session(&id).await;
        }
    }

    /// End a session now: relays cancelled, claim gate closed, child reaped, debrid lease released, scratch removed, capability dead.
    pub async fn end_session(&self, sid: &str) -> bool {
        let session = self.sessions.lock().unwrap().remove(sid);
        match session {
            Some(session) => {
                self.speech.stop(&session.playback_id);
                session.revoke_tickets();
                session.cancel_relays();
                // The session's streams are stopping: its hold on an addon
                // relay goes back now, before anything slow.
                session.release_addon_hold();
                session.close_claim_gate().await;
                stop_generation(&session).await;
                session.release_debrid_lease();
                let _ = tokio::fs::remove_dir_all(&session.dir).await;
                true
            }
            None => false,
        }
    }

    /// End every relay now — bodies and upstream header waits both watch this — and refuse
    /// new remux children (the first step of a graceful brain shutdown).
    pub fn cancel_relays(&self) {
        self.stopping.send_replace(true);
    }

    /// Reap every child, end every relay and sweep the scratch root (graceful brain
    /// shutdown). Safe to call more than once.
    pub async fn shutdown(&self) {
        self.stopping.send_replace(true);
        if let Some(reaper) = self.reaper.lock().unwrap().take() {
            reaper.abort();
        }
        let sessions: Vec<_> = self
            .sessions
            .lock()
            .unwrap()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for session in sessions {
            session.revoke_tickets();
            session.cancel_relays();
            session.release_addon_hold();
            session.close_claim_gate().await;
            stop_generation(&session).await;
            session.release_debrid_lease();
        }
        let _ = tokio::fs::remove_dir_all(&self.root).await;
    }

    /// Idle teardown and record expiry, every few seconds.
    pub fn spawn_reaper(self: &Arc<Self>) {
        let mut slot = self.reaper.lock().unwrap();
        if slot.is_some() {
            return;
        }
        let service = Arc::downgrade(self);
        *slot = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(REAP_EVERY).await;
                let Some(service) = service.upgrade() else {
                    return;
                };
                service.reap_once().await;
            }
        }));
    }

    /// One reaper pass (tests drive it directly).
    pub async fn reap_once(&self) {
        // Each of these holds a film's cue index, a MiB or more.
        self.probed
            .lock()
            .unwrap()
            .retain(|_, (at, _)| at.elapsed() < SOURCE_TTL);
        self.probed_by_content
            .lock()
            .unwrap()
            .retain(|_, (at, _, _)| at.elapsed() < SOURCE_TTL);
        self.probed_bytes
            .lock()
            .unwrap()
            .retain(|_, (at, _)| at.elapsed() < SOURCE_TTL);
        self.direct_subs.lock().unwrap().expire(SOURCE_TTL);
        self.speech.expire();
        let sessions: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
        for session in sessions {
            // A session whose addon relay is over (its addon was removed or
            // changed, the file turned out to be another one, its six hours
            // are up) can play nothing more: its streams stopped with the
            // relay, and the session goes too, child and hold with it.
            session.read_cache.prune_expired();
            if session.last_seen.lock().unwrap().elapsed() > SESSION_TTL
                || session.addon_relay_over()
            {
                self.end_session(&session.sid).await;
            } else if session.media_idle() > IDLE_TEARDOWN {
                // Teardown and park happen under the slot lock, and a poll checks the park
                // under the same lock: no poll can slip between them and respawn ffmpeg.
                let mut slot = session.slot.lock().await;
                // A media fetch that renewed the clock while we waited keeps its generation.
                if session.media_idle() <= IDLE_TEARDOWN {
                    continue;
                }
                // So does a stream just opened after a long pause, and one whose player is
                // still playing from what the browser and the socket have buffered: at a low
                // bitrate that is more than a minute between two chunks.
                if slot
                    .stream
                    .as_ref()
                    .is_some_and(|p| p.serves_viewer(IDLE_TEARDOWN, session.reported_playing()))
                {
                    continue;
                }
                // Park only what had a generation: a session nobody started yet still
                // starts on its first poll.
                let failed_event = if session.is_event()
                    && slot.child.as_mut().is_none_or(Supervised::exited)
                    && let Some(dir) = &slot.dir
                {
                    match read_event_playlist(dir).await {
                        Ok(raw) if event_ended(&raw) => {
                            *session.last_playlist.lock().unwrap() = Some((slot.generation, raw));
                            false
                        }
                        _ => true,
                    }
                } else {
                    false
                };
                if discard_generation(&mut slot).await {
                    slot.failed_event = failed_event;
                    session.parked.store(!failed_event, Ordering::SeqCst);
                }
                session.set_paced(false);
                let _ = tokio::fs::remove_dir_all(&session.dir).await;
            } else if let Ok(mut slot) = session.slot.try_lock() {
                if slot
                    .stream
                    .as_ref()
                    .is_some_and(|p| p.is_unclaimed_stale(UNCLAIMED_STREAM_TTL))
                {
                    discard_generation(&mut slot).await;
                    session.set_paced(false);
                }
                if let Some(segments) = session.segments() {
                    pace_generation(Some(segments), &session, &mut slot);
                } else if session.is_event() {
                    let event_segs = match slot.dir.as_deref() {
                        Some(dir) if slot.child.is_some() => read_event_playlist(dir)
                            .await
                            .ok()
                            .and_then(|raw| hls::event_segments(&raw)),
                        _ => None,
                    };
                    pace_generation(event_segs.as_deref(), &session, &mut slot);
                }
            }
        }
    }

    /// Running children (diagnostics and tests).
    pub async fn running_children(&self) -> usize {
        let sessions: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
        let mut n = 0;
        for session in sessions {
            let mut slot = session.slot.lock().await;
            if slot.child.as_mut().is_some_and(|c| !c.exited()) {
                n += 1;
            } else if let Some(pipe) = slot.stream.as_ref()
                && pipe.is_alive().await
            {
                n += 1;
            }
        }
        n
    }

    /// The loopback relay `ffmpeg` reads from (bound once, `127.0.0.1` only).
    async fn loopback(self: &Arc<Self>) -> Result<SocketAddr> {
        let service = Arc::downgrade(self);
        self.loopback
            .get_or_try_init(|| async move {
                let listener =
                    tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
                let addr = listener.local_addr()?;
                let app = routes::loopback_router(service);
                tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                });
                Ok::<_, anyhow::Error>(addr)
            })
            .await
            .copied()
    }

    /// The loopback token check (constant time) for the internal relay.
    pub(crate) fn loopback_session(&self, sid: &str, token: &str) -> Option<Arc<Session>> {
        self.session(sid)
            .filter(|s| constant_eq(token, &s.loop_token))
    }

    /// Path of VOD segment `n` (or the init segment, `None`), starting or replacing a
    /// generation as needed and waiting for `ffmpeg` to finish writing it. One overall
    /// deadline per request, and at most one fresh child, which runs on that same deadline:
    /// a child this request started that exits without writing the file fails it at once,
    /// and one still without it when the deadline passes (an init segment alone included)
    /// is killed, reaped and discarded with the request.
    pub async fn vod_file(
        self: &Arc<Self>,
        session: &Arc<Session>,
        segment: Option<usize>,
    ) -> Result<PathBuf, WatchError> {
        self.vod_file_at_revision(session, segment, session.revision())
            .await
    }

    async fn vod_file_at_revision(
        self: &Arc<Self>,
        session: &Arc<Session>,
        segment: Option<usize>,
        revision: u32,
    ) -> Result<PathBuf, WatchError> {
        let segments = session.segments().ok_or(WatchError::NotFound)?;
        let wanted = match segment {
            Some(n) if n >= segments.len() => return Err(WatchError::NotFound),
            Some(n) => n,
            None => hls::segment_at(segments, session.start_secs()),
        };
        let deadline = Instant::now() + self.startup_deadline(session);
        let mut spawned_gen: Option<u32> = None;
        let mut poll_step: u32 = 0;
        let mut waiting = None;
        let mut started;
        loop {
            {
                let mut slot = lock_slot_until(&session.slot, deadline).await?;
                if session.revision() != revision {
                    return Err(WatchError::NotFound);
                }
                if let Some(n) = segment {
                    slot.last_requested_segment = Some(n);
                }
                if let Some(dir) = slot.dir.clone() {
                    let file = match segment {
                        Some(n) => dir.join(format!("{n}.m4s")),
                        None => dir.join("init.mp4"),
                    };
                    // Segments appear only once renamed into place; the init segment is
                    // complete once the first media segment is.
                    let ready = regular_file(&file)
                        && (segment.is_some() || highest_segment(&dir).is_some());
                    if ready {
                        if let Some(n) = segment {
                            prune_segments_behind(segments, &dir, n);
                        }
                        pace_generation(Some(segments), session, &mut slot);
                        return Ok(file);
                    }
                }
                // Unthrottle immediately when the viewer needs a segment that isn't on disk yet.
                if session.is_paced() {
                    session.set_paced(false);
                    let cur = slot.dir.as_deref().and_then(highest_segment);
                    slot.last_progress = Some((cur, Instant::now()));
                }
                let highest = slot.dir.as_deref().and_then(highest_segment);
                update_vod_progress(&mut slot, highest);
                // If the request's clock is already spent, discard our own timed-out
                // generation (or a stalled one) without starting a fresh respawn.
                if Instant::now() >= deadline {
                    tracing::warn!(
                        sid = %session.sid,
                        generation = slot.generation,
                        segment = ?segment,
                        start_segment = slot.start_segment,
                        highest = ?highest,
                        "watch vod_file timed out waiting for segment"
                    );
                    if spawned_gen == Some(slot.generation)
                        || self.stalled(&slot, Output::Media)
                        || self.vod_progress_stalled(session, &slot)
                    {
                        discard_generation(&mut slot).await;
                        session.set_paced(false);
                    }
                    return Err(WatchError::Timeout);
                }
                // A generation another request left behind (it gave up or was cancelled)
                // that is past its own deadline without media (or stopped making progress)
                // is dead: it goes, and this request starts clean on its own clock.
                if spawned_gen.is_none()
                    && (self.stalled(&slot, Output::Media)
                        || self.vod_progress_stalled(session, &slot))
                {
                    discard_generation(&mut slot).await;
                    session.set_paced(false);
                }
                let highest = slot.dir.as_deref().and_then(highest_segment);
                started = highest.is_some();
                let alive = slot.child.as_mut().is_some_and(|c| !c.exited());
                let covers = match segment {
                    None => slot.dir.is_some() && alive,
                    Some(n) => {
                        // We already verified `n.m4s` is not on disk above. If `ffmpeg` has
                        // already written past `n` (e.g. `n.m4s` was pruned behind the viewer),
                        // this generation will never write `n.m4s` again — respawn cleanly.
                        alive
                            && n >= slot.start_segment
                            && highest.is_none_or(|h| n > h)
                            && within_ahead_window(segments, highest, slot.start_segment, n)
                    }
                };
                if !covers {
                    if let Some(mine) = spawned_gen {
                        tracing::warn!(
                            sid = %session.sid,
                            generation = slot.generation,
                            segment = ?segment,
                            "watch vod generation exited before writing requested segment"
                        );
                        // Only discard the generation this request started; a concurrent
                        // seek may have already replaced it with a newer generation.
                        if slot.generation == mine {
                            discard_generation(&mut slot).await;
                        }
                        return Err(WatchError::Failed);
                    }
                    self.respawn(session, &mut slot, wanted, deadline).await?;
                    spawned_gen = Some(slot.generation);
                }
                if Instant::now() >= deadline {
                    tracing::warn!(
                        sid = %session.sid,
                        generation = slot.generation,
                        segment = ?segment,
                        "watch vod_file timed out after respawn"
                    );
                    // The request's time is spent. Discard our own generation if it is
                    // still the current one, or any generation past its own deadline with
                    // no media at all, without touching a newer replacement generation.
                    if spawned_gen == Some(slot.generation) || self.stalled(&slot, Output::Media) {
                        discard_generation(&mut slot).await;
                    }
                    return Err(WatchError::Timeout);
                }
            }
            self.yield_sampling(&mut waiting, started, poll_step);
            let nap =
                poll_interval(poll_step).min(deadline.saturating_duration_since(Instant::now()));
            poll_step = poll_step.saturating_add(1);
            if !nap.is_zero() {
                tokio::time::sleep(nap).await;
            }
        }
    }

    /// The current event playlist (generation, raw text). A parked session answers its last
    /// snapshot (or an empty event playlist) and never starts `ffmpeg`: polling a paused
    /// player must not wake the remux. Only [`Self::reposition`] unparks it. The park is
    /// checked under the slot lock, the same lock the reaper parks under.
    pub async fn event_playlist(
        self: &Arc<Self>,
        session: &Arc<Session>,
    ) -> Result<(u32, String), WatchError> {
        self.event_playlist_at_revision(session, session.revision())
            .await
    }

    async fn event_playlist_at_revision(
        self: &Arc<Self>,
        session: &Arc<Session>,
        revision: u32,
    ) -> Result<(u32, String), WatchError> {
        let Some((generation, _, raw)) = self.event_generation(session, revision).await? else {
            return Ok(session
                .last_playlist
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| (0, hls::EMPTY_EVENT_PLAYLIST.to_string())));
        };
        Ok((generation, raw))
    }

    /// The current event generation's directory, started on first use (same deadline and
    /// one-fresh-child rule as [`Self::vod_file`]). A parked session has none.
    pub async fn event_dir(
        self: &Arc<Self>,
        session: &Arc<Session>,
    ) -> Result<(u32, PathBuf), WatchError> {
        self.event_generation(session, session.revision())
            .await?
            .map(|(generation, dir, _)| (generation, dir))
            .ok_or(WatchError::NotFound)
    }

    /// [`Self::event_dir`], or `None` for a parked session (never a respawn).
    async fn event_generation(
        self: &Arc<Self>,
        session: &Arc<Session>,
        revision: u32,
    ) -> Result<Option<(u32, PathBuf, String)>, WatchError> {
        let deadline = Instant::now() + self.startup_deadline(session);
        let mut spawned_gen: Option<u32> = None;
        let mut poll_step: u32 = 0;
        let mut waiting = None;
        loop {
            {
                let mut slot = lock_slot_until(&session.slot, deadline).await?;
                if session.revision() != revision {
                    return Err(WatchError::NotFound);
                }
                // Under the slot lock: idle teardown parks under it too, so a poll that
                // raced the teardown sees the park here and never respawns.
                if session.parked() {
                    return Ok(None);
                }
                if slot.failed_event {
                    return Err(WatchError::Failed);
                }
                let alive = slot.child.as_mut().is_some_and(|c| !c.exited());
                if let Some(dir) = slot.dir.clone()
                    && regular_file(&dir.join("index.m3u8"))
                {
                    let raw = read_event_playlist(&dir).await?;
                    if !raw.trim().is_empty() {
                        if !alive {
                            // A finished generation keeps its files but frees the FFmpeg slot.
                            slot.child.take();
                            session.set_paced(false);
                        }
                        if !alive && !event_ended(&raw) {
                            return Err(WatchError::Failed);
                        }
                        if alive {
                            pace_generation(
                                hls::event_segments(&raw).as_deref(),
                                session,
                                &mut slot,
                            );
                        }
                        *session.last_playlist.lock().unwrap() =
                            Some((slot.generation, raw.clone()));
                        return Ok(Some((slot.generation, dir, raw)));
                    }
                }
                if Instant::now() >= deadline {
                    if spawned_gen == Some(slot.generation) || self.stalled(&slot, Output::Playlist)
                    {
                        discard_generation(&mut slot).await;
                    }
                    return Err(WatchError::Timeout);
                }
                match slot.dir.clone() {
                    Some(_) if alive => {}
                    _ if spawned_gen.is_some() => {
                        if spawned_gen == Some(slot.generation) {
                            discard_generation(&mut slot).await;
                        }
                        return Err(WatchError::Failed);
                    }
                    _ => {
                        self.respawn(session, &mut slot, 0, deadline).await?;
                        spawned_gen = Some(slot.generation);
                    }
                }
                if Instant::now() >= deadline {
                    if spawned_gen == Some(slot.generation) || self.stalled(&slot, Output::Playlist)
                    {
                        discard_generation(&mut slot).await;
                    }
                    return Err(WatchError::Timeout);
                }
                if self.stalled(&slot, Output::Playlist) {
                    discard_generation(&mut slot).await;
                    return Err(WatchError::Timeout);
                }
            }
            self.yield_sampling(&mut waiting, false, poll_step);
            let nap =
                poll_interval(poll_step).min(deadline.saturating_duration_since(Instant::now()));
            poll_step = poll_step.saturating_add(1);
            if !nap.is_zero() {
                tokio::time::sleep(nap).await;
            }
        }
    }

    /// A finished segment of event generation `generation`, if it is still the current one.
    pub async fn event_file(
        &self,
        session: &Arc<Session>,
        generation: u32,
        segment: Option<u32>,
    ) -> Result<PathBuf, WatchError> {
        let deadline = Instant::now() + self.startup_deadline(session);
        let mut poll_step: u32 = 0;
        let mut waiting = None;
        loop {
            {
                let mut slot = lock_slot_until(&session.slot, deadline).await?;
                let Some(dir) = slot.dir.clone().filter(|_| slot.generation == generation) else {
                    return Err(WatchError::NotFound);
                };
                if let Some(n) = segment {
                    slot.last_requested_segment = Some(n as usize);
                }
                let file = match segment {
                    Some(n) => dir.join(format!("{n}.m4s")),
                    None => dir.join("init.mp4"),
                };
                if regular_file(&file) {
                    let event_segs = read_event_playlist(&dir)
                        .await
                        .ok()
                        .and_then(|raw| hls::event_segments(&raw));
                    if let (Some(n), Some(segs)) = (segment, event_segs.as_deref()) {
                        prune_segments_behind(segs, &dir, n as usize);
                    }
                    pace_generation(event_segs.as_deref(), session, &mut slot);
                    return Ok(file);
                }
                // A segment already pruned behind the viewer (or past a finished child) will never reappear.
                if let Some(n) = segment
                    && highest_segment(&dir).is_some_and(|h| (n as usize) < h)
                {
                    return Err(WatchError::NotFound);
                }
                let alive = slot.child.as_mut().is_some_and(|c| !c.exited());
                if !alive {
                    slot.child = None;
                    session.set_paced(false);
                    return Err(WatchError::NotFound);
                }
                if session.is_paced() {
                    session.set_paced(false);
                }
            }
            if Instant::now() >= deadline {
                return Err(WatchError::Timeout);
            }
            self.yield_sampling(&mut waiting, true, poll_step);
            let nap =
                poll_interval(poll_step).min(deadline.saturating_duration_since(Instant::now()));
            poll_step = poll_step.saturating_add(1);
            if !nap.is_zero() {
                tokio::time::sleep(nap).await;
            }
        }
    }

    /// Eagerly kick off cut-through upstream byte prefetch and (for Remux sessions) the
    /// initial `ffmpeg` generation right when a session is published over HTTP, overlapping
    /// upstream download and process startup with the JSON response RTT and client setup.
    ///
    /// When `prefer_stream` is true (MSE clients), pre-ignites the zero-disk streaming fMP4
    /// pipe (`/stream.mp4`); otherwise (iOS Safari native HLS) pre-ignites the HLS generation.
    pub(crate) fn preignite(self: &Arc<Self>, session: &Arc<Session>, prefer_stream: bool) {
        if *self.stopping.borrow() || session.is_closed() || session.parked() {
            return;
        }
        let lane = session.lane();
        self.prefetch_for_position(session, session.start_secs());
        // Non-blocking background `ffmpeg` pre-spawn for Remux lanes.
        let Lane::Remux { playlist, .. } = lane else {
            return;
        };
        self.speech.preempt();
        if self.permits.available_permits() == 0 {
            return;
        }
        let svc = self.clone();
        let session = session.clone();
        tokio::spawn(async move {
            let Ok(mut slot) = session.slot.try_lock() else {
                return;
            };
            if session.is_closed()
                || session.parked()
                || slot.child.is_some()
                || slot.stream.is_some()
                || slot.dir.is_some()
                || svc.permits.available_permits() == 0
            {
                return;
            }
            let due = Instant::now() + svc.startup_deadline(&session);
            // Nobody has asked for this output yet, but it is still a viewer's start.
            let _priority = svc.speech.playback();
            if prefer_stream {
                let started = svc
                    .spawn_stream(&session, &mut slot, session.start_secs(), due)
                    .await;
                drop(slot);
                if let Ok(pipe) = started {
                    let _ = pipe.wait_init(due).await;
                }
            } else {
                let start_seg = match (playlist, session.segments()) {
                    (PlaylistKind::Vod, Some(segments)) => {
                        hls::segment_at(segments, session.start_secs())
                    }
                    _ => 0,
                };
                let _ = svc.respawn(&session, &mut slot, start_seg, due).await;
                let dir = slot.dir.clone();
                drop(slot);
                while let Some(dir) = &dir
                    && dir.exists()
                    && highest_segment(dir).is_none()
                    && Instant::now() < due
                {
                    tokio::time::sleep(poll_interval(u32::MAX)).await;
                }
            }
        });
    }

    /// Launch a cut-through upstream prefetch span for `position_secs` (head for cold start,
    /// or exact MKV Cluster byte offset from `CueIndex` for mid-movie catches/seeks).
    pub(crate) fn prefetch_for_position(&self, session: &Arc<Session>, position_secs: f64) {
        let Some(http) = session.source.http() else {
            return;
        };
        let lane = session.lane();
        let probed = self.probed_bytes(&session.source.source_id);
        let total = probed
            .as_ref()
            .and_then(|s| s.total_size)
            .or(session.source.size_bytes);
        let head_cached = probed
            .as_ref()
            .map(|s| s.available_from(0).len() as u64)
            .unwrap_or(0);
        let prefetch_range = match lane {
            Lane::Direct { .. } if position_secs <= 0.5 => {
                Some((head_cached, proxy::WATCH_DIRECT_PREFETCH_LEN))
            }
            Lane::Remux { playlist, .. } => {
                if position_secs > 0.5 && playlist == PlaylistKind::Vod {
                    session
                        .segments()
                        .and_then(|segs| {
                            let idx = hls::segment_at(segs, position_secs);
                            let seg_start = segs.get(idx)?.start;
                            session
                                .cue_index
                                .as_deref()?
                                .cluster_offset_for_secs(seg_start)
                        })
                        .map(|cluster_off| (cluster_off, proxy::WATCH_REMUX_PREFETCH_LEN))
                } else if position_secs <= 0.5 {
                    Some((head_cached, proxy::WATCH_REMUX_PREFETCH_LEN))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((start, len)) = prefetch_range {
            session.read_cache.spawn_prefetch(
                self.client().clone(),
                self.allows_private(),
                http.url.to_string(),
                http.headers.to_vec(),
                total,
                start,
                len,
                self.shutdown_rx(),
                session.cancel_rx(),
                session.debrid_lease_handle(),
            );
        }
    }

    /// Open (or reuse a pre-ignited) zero-disk sub-GOP streaming fMP4 pipe for MSE clients
    /// starting at `from_secs`, waiting up to `startup_deadline` for the `ftyp+moov` init boxes.
    pub(crate) async fn open_stream(
        self: &Arc<Self>,
        session: &Arc<Session>,
        from_secs: Option<f64>,
        revision: u32,
    ) -> Result<Arc<stream::StreamPipe>, WatchError> {
        let target_secs = valid_position(from_secs).unwrap_or_else(|| session.start_secs());
        let start_key = match session.segments() {
            Some(segments) => hls::segment_at(segments, target_secs) as u64,
            None => target_secs.round().max(0.0) as u64,
        };
        let deadline = Instant::now() + self.startup_deadline(session);
        let pipe = match self
            .open_stream_attempt(session, target_secs, start_key, revision, deadline, true)
            .await
        {
            Ok(pipe) => Ok(pipe),
            Err(WatchError::Failed) if self.tuning().fast_ffmpeg_probe => {
                // Fast-probe fallback: if `-probesize 32768` wasn't enough for an unusual
                // stream's codec headers, retry once with FFmpeg's default analysis window.
                self.open_stream_attempt(session, target_secs, start_key, revision, deadline, false)
                    .await
            }
            Err(err) => Err(err),
        }?;
        Ok(pipe)
    }

    async fn open_stream_attempt(
        self: &Arc<Self>,
        session: &Arc<Session>,
        target_secs: f64,
        start_key: u64,
        revision: u32,
        deadline: Instant,
        allow_fast_probe: bool,
    ) -> Result<Arc<stream::StreamPipe>, WatchError> {
        let pipe = {
            let mut slot = lock_slot_until(&session.slot, deadline).await?;
            if session.revision() != revision || session.is_closed() {
                return Err(WatchError::NotFound);
            }
            session.parked.store(false, Ordering::SeqCst);
            if allow_fast_probe
                && let Some(existing) = slot.stream.as_ref()
                && existing.can_serve_from_start(start_key)
            {
                existing.claim_reader();
                existing.clone()
            } else {
                self.prefetch_for_position(session, target_secs);
                let pipe = self
                    .spawn_stream_inner(session, &mut slot, target_secs, deadline, allow_fast_probe)
                    .await?;
                pipe.claim_reader();
                pipe
            }
        };
        let _priority = self.speech.playback();
        match pipe.wait_init(deadline).await {
            Ok(()) => {
                if session.revision() != revision || session.is_closed() {
                    return Err(WatchError::NotFound);
                }
                Ok(pipe)
            }
            Err(timed_out) => {
                let mut slot = session.slot.lock().await;
                if slot
                    .stream
                    .as_ref()
                    .is_some_and(|cur| Arc::ptr_eq(cur, &pipe))
                {
                    discard_generation(&mut slot).await;
                    session.set_paced(false);
                }
                Err(if timed_out {
                    WatchError::Timeout
                } else {
                    WatchError::Failed
                })
            }
        }
    }

    async fn spawn_stream(
        self: &Arc<Self>,
        session: &Arc<Session>,
        slot: &mut GenSlot,
        target_secs: f64,
        due: Instant,
    ) -> Result<Arc<stream::StreamPipe>, WatchError> {
        self.spawn_stream_inner(session, slot, target_secs, due, true)
            .await
    }

    async fn spawn_stream_inner(
        self: &Arc<Self>,
        session: &Arc<Session>,
        slot: &mut GenSlot,
        target_secs: f64,
        due: Instant,
        allow_fast_probe: bool,
    ) -> Result<Arc<stream::StreamPipe>, WatchError> {
        let _priority = self.speech.playback();
        let info = self.ffmpeg().await.cloned().ok_or(WatchError::Failed)?;
        let (lane, audio_index, audio_channels) = {
            let plan = session.plan.lock().unwrap();
            (plan.lane.lane, plan.audio_index, plan.audio_channels)
        };
        let Lane::Remux {
            video,
            audio,
            playlist,
        } = lane
        else {
            return Err(WatchError::NotFound);
        };
        if *self.stopping.borrow() || session.addon_relay_over() || session.lease_revoked() {
            return Err(WatchError::Failed);
        }
        if due
            .checked_duration_since(Instant::now())
            .is_none_or(|left| left.is_zero())
        {
            return Err(WatchError::Timeout);
        }
        discard_generation(slot).await;
        session.set_paced(false);
        slot.generation += 1;
        let addr = self.loopback().await.map_err(|_| WatchError::Failed)?;
        let (seek_secs, start_key) = match (playlist, session.segments()) {
            (PlaylistKind::Vod, Some(segments)) => {
                let idx = hls::segment_at(segments, target_secs);
                (hls::seek_for(segments, idx), idx as u64)
            }
            _ => {
                let offset = target_secs.max(0.0);
                *session.offset_secs.lock().unwrap() = offset;
                (Some(offset).filter(|o| *o > 0.0), offset.round() as u64)
            }
        };
        let tuning = self.tuning();
        let args = RemuxArgs {
            input_url: format!("http://{addr}/src/{}?k={}", session.sid, session.loop_token),
            container: session.source.container(),
            seek_secs,
            start_number: 0,
            video,
            audio,
            audio_index: audio_index.unwrap_or_default(),
            audio_channels,
            playlist,
            out_dir: PathBuf::from("."),
            pace_readrate: info.supports_readrate_initial_burst,
            fast_probe: allow_fast_probe && tuning.fast_ffmpeg_probe,
            stream_frag_duration_us: tuning.stream_frag_duration_us,
            rw_timeout: match session.source.origin() {
                SourceOrigin::Addon { .. } => supervisor::ADDON_RW_TIMEOUT,
                SourceOrigin::Http { .. }
                | SourceOrigin::Local(_)
                | SourceOrigin::Adapter { .. } => supervisor::RW_TIMEOUT,
            },
        };
        let argv = supervisor::remux_stream_argv(&args);
        let Some(left) = due
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        else {
            return Err(WatchError::Timeout);
        };
        let wait = left.min(Duration::from_secs(2));
        let (child, stdout) = supervisor::spawn_piped(&info, &argv, &self.permits, wait)
            .await
            .map_err(|err| {
                if err.busy {
                    WatchError::Busy
                } else {
                    WatchError::Failed
                }
            })?;
        let pace_session = session.clone();
        let pipe = stream::StreamPipe::start(
            start_key,
            child,
            stdout,
            session.cached_hvcc_slot(),
            move |paced| pace_session.set_paced(paced),
            self.shutdown_rx(),
            session.cancel_rx(),
        );
        slot.stream = Some(pipe.clone());
        slot.due = Some(due);
        Ok(pipe)
    }

    /// The generation's deadline passed and it still has not written its first output.
    fn stalled(&self, slot: &GenSlot, output: Output) -> bool {
        slot.due.is_some_and(|due| Instant::now() >= due)
            && slot.dir.as_deref().is_some_and(|d| !output.written(d))
    }

    /// An unpaused VOD generation that has produced no new segment for an entire startup
    /// deadline while a viewer is waiting for a later segment.
    fn vod_progress_stalled(&self, session: &Session, slot: &GenSlot) -> bool {
        if slot.child.is_none() || session.is_paced() {
            return false;
        }
        slot.last_progress
            .is_some_and(|(_, at)| at.elapsed() >= self.startup_deadline(session))
    }

    /// Replace the session's generation with one starting at segment `start`, due by the
    /// requesting call's `due`. The old loader is discarded: its child reaped and its
    /// directory removed. A request with no time left starts nothing.
    async fn respawn(
        self: &Arc<Self>,
        session: &Arc<Session>,
        slot: &mut GenSlot,
        start: usize,
        due: Instant,
    ) -> Result<(), WatchError> {
        let _priority = self.speech.playback();
        let info = self.ffmpeg().await.cloned().ok_or(WatchError::Failed)?;
        let (lane, audio_index, audio_channels) = {
            let plan = session.plan.lock().unwrap();
            (plan.lane.lane, plan.audio_index, plan.audio_channels)
        };
        let Lane::Remux {
            video,
            audio,
            playlist,
        } = lane
        else {
            return Err(WatchError::NotFound);
        };
        if *self.stopping.borrow() {
            return Err(WatchError::Failed);
        }
        // Nothing can be read for a relay or a lease that is over: no child is
        // started to find that out from its first request.
        if session.addon_relay_over() || session.lease_revoked() {
            return Err(WatchError::Failed);
        }
        if due
            .checked_duration_since(Instant::now())
            .is_none_or(|left| left.is_zero())
        {
            return Err(WatchError::Timeout);
        }
        discard_generation(slot).await;
        session.set_paced(false);
        slot.generation += 1;
        let dir = session.dir.join(format!("gen-{}", slot.generation));
        create_private_dir(&dir).map_err(|_| WatchError::Failed)?;
        // From here on the directory is removed on any failure, and on cancellation too:
        // only a generation that reaches the slot keeps it.
        let scratch = ScratchGuard(Some(dir));
        let addr = self.loopback().await.map_err(|_| WatchError::Failed)?;
        let (seek_secs, start_number) = match (playlist, session.segments()) {
            (PlaylistKind::Vod, Some(segments)) => (hls::seek_for(segments, start), start as u32),
            _ => {
                let offset = session.start_secs();
                *session.offset_secs.lock().unwrap() = offset;
                (Some(offset).filter(|o| *o > 0.0), 0)
            }
        };
        let tuning = self.tuning();
        let args = RemuxArgs {
            input_url: format!("http://{addr}/src/{}?k={}", session.sid, session.loop_token),
            container: session.source.container(),
            seek_secs,
            start_number,
            video,
            audio,
            audio_index: audio_index.unwrap_or_default(),
            audio_channels,
            playlist,
            // spawn() already runs in this generation's scratch directory.
            // Repeating a relative data_dir here would nest it inside itself.
            out_dir: PathBuf::from("."),
            pace_readrate: info.supports_readrate_initial_burst,
            fast_probe: tuning.fast_ffmpeg_probe,
            stream_frag_duration_us: tuning.stream_frag_duration_us,
            rw_timeout: match session.source.origin() {
                SourceOrigin::Addon { .. } => supervisor::ADDON_RW_TIMEOUT,
                SourceOrigin::Http { .. }
                | SourceOrigin::Local(_)
                | SourceOrigin::Adapter { .. } => supervisor::RW_TIMEOUT,
            },
        };
        let argv = supervisor::remux_argv(&args);
        // Recompute remaining budget after tearing down the old generation and binding
        // loopback so waiting for a permit can never run past `due` or start FFmpeg late.
        let Some(left) = due
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        else {
            return Err(WatchError::Timeout);
        };
        let wait = left.min(Duration::from_secs(2));
        let child = supervisor::spawn(&info, &argv, &self.permits, wait, scratch.path())
            .await
            .map_err(|err| {
                if err.busy {
                    WatchError::Busy
                } else {
                    WatchError::Failed
                }
            })?;
        slot.child = Some(child);
        slot.dir = Some(scratch.disarm());
        slot.start_segment = start;
        slot.last_requested_segment = Some(start);
        slot.last_progress = Some((None, Instant::now()));
        slot.due = Some(due);
        Ok(())
    }
}

/// [`poll_interval`] steps after which a wait for media (about 0.8 s) counts as a stall.
const STALL_POLL_STEPS: u32 = 55;

/// Fast adaptive polling interval while waiting for `ffmpeg` to publish its init/segment
/// file: 5 ms initially for sub-frame reaction time, ramping smoothly to 40 ms so stalls
/// never burn CPU.
fn poll_interval(step: u32) -> Duration {
    match step {
        0..=9 => Duration::from_millis(5),
        10..=29 => Duration::from_millis(10),
        30..=54 => Duration::from_millis(20),
        _ => Duration::from_millis(40),
    }
}

/// Acquire a session's generation lock without waiting past the request's deadline.
/// An uncontended lock is taken immediately so a request waking right at its deadline
/// can still clean up its own timed-out generation before returning `Timeout`.
async fn lock_slot_until<'a>(
    slot: &'a tokio::sync::Mutex<GenSlot>,
    deadline: Instant,
) -> Result<tokio::sync::MutexGuard<'a, GenSlot>, WatchError> {
    if let Ok(guard) = slot.try_lock() {
        return Ok(guard);
    }
    let Some(left) = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return Err(WatchError::Timeout);
    };
    tokio::time::timeout(left, slot.lock())
        .await
        .map_err(|_| WatchError::Timeout)
}

/// Update the last-observed progress timestamp whenever `highest` advances.
fn update_vod_progress(slot: &mut GenSlot, highest: Option<usize>) {
    match slot.last_progress {
        Some((prev, _)) if prev == highest => {}
        _ => slot.last_progress = Some((highest, Instant::now())),
    }
}

/// Closed-loop lead & disk pacing (VOD and Event, all OSes):
/// - Releases the global `ffmpeg` semaphore permit immediately on early EOF while keeping
///   already-written segments on disk.
/// - Throttles the loopback relay feeding `ffmpeg` when lead exceeds `MAX_LEAD_SECS` or
///   scratch `.m4s` disk usage exceeds `MAX_SCRATCH_BYTES` (with >= 2 segments of runway),
///   and resumes below `RESUME_LEAD_SECS` and `RESUME_SCRATCH_BYTES`.
fn pace_generation(segments: Option<&[hls::Segment]>, session: &Session, slot: &mut GenSlot) {
    if slot.child.as_mut().is_some_and(Supervised::exited) {
        slot.child = None;
        session.set_paced(false);
        return;
    }
    if slot.child.is_none() {
        return;
    }
    let Some(dir) = slot.dir.as_deref() else {
        return;
    };
    let Some((highest, scratch_bytes)) = scratch_stats(dir) else {
        return;
    };
    let anchor = slot.last_requested_segment.unwrap_or(slot.start_segment);
    let lead = segments.and_then(|segs| {
        let hi = segs.get(highest)?;
        let lo = segs.get(anchor)?;
        Some((hi.start + hi.duration) - (lo.start + lo.duration))
    });
    let over_lead = lead.is_some_and(|l| l > MAX_LEAD_SECS);
    let over_bytes = highest > anchor.saturating_add(2) && scratch_bytes > MAX_SCRATCH_BYTES;
    if over_lead || over_bytes {
        session.set_paced(true);
    } else if session.is_paced()
        && lead.is_none_or(|l| l < RESUME_LEAD_SECS)
        && scratch_bytes < RESUME_SCRATCH_BYTES
    {
        session.set_paced(false);
        slot.last_progress = Some((Some(highest), Instant::now()));
    }
}

/// Delete finished `.m4s` files strictly older than `KEEP_BEHIND_SECS` behind segment `at`,
/// keeping `init.mp4` and `index.m3u8` intact so scratch disk stays bounded on long movies.
fn prune_segments_behind(segments: &[hls::Segment], dir: &Path, at: usize) {
    let Some(cur) = segments.get(at) else {
        return;
    };
    let cutoff = cur.start - KEEP_BEHIND_SECS;
    if cutoff <= 0.0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(n) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".m4s"))
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        if n < at
            && let Some(seg) = segments.get(n)
            && seg.start + seg.duration < cutoff
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Does a running VOD generation starting at `start_segment` (currently finished through
/// `highest`) reasonably cover `wanted` without needing a fresh seeked respawn?
/// Always covers `<= highest`, the immediate next segment `highest + 1`, and the starting
/// segment before the first file appears; farther jumps are bounded by [`AHEAD_SECS`].
fn within_ahead_window(
    segments: &[hls::Segment],
    highest: Option<usize>,
    start_segment: usize,
    wanted: usize,
) -> bool {
    let Some(target) = segments.get(wanted) else {
        return false;
    };
    let wanted_end = target.start + target.duration;
    match highest {
        Some(h) if wanted <= h + 1 => true,
        Some(h) => segments
            .get(h)
            .is_some_and(|cur| wanted_end - (cur.start + cur.duration) <= AHEAD_SECS),
        None if wanted == start_segment => true,
        None => segments
            .get(start_segment)
            .is_some_and(|first| wanted_end - first.start <= AHEAD_SECS),
    }
}

/// A real place in a title (seconds): finite and not negative.
fn valid_position(position_secs: Option<f64>) -> Option<f64> {
    position_secs.filter(|p| p.is_finite() && *p >= 0.0)
}

#[cfg(test)]
impl Session {
    /// Pretend nobody fetched media for `by`.
    pub(crate) fn age_media_for_tests(&self, by: Duration) {
        let past = Instant::now().checked_sub(by).unwrap_or_else(Instant::now);
        *self.last_media.lock().unwrap() = past;
    }

    pub(crate) async fn generation_for_tests(&self) -> (u32, Option<PathBuf>, Option<u32>) {
        let slot = self.slot.lock().await;
        (
            slot.generation,
            slot.dir.clone(),
            slot.child.as_ref().and_then(Supervised::pid),
        )
    }

    pub(crate) fn dir_for_tests(&self) -> &Path {
        &self.dir
    }
}

/// Reap a session's child (if any) and remove its generation's scratch. Returns whether
/// there was a generation to stop.
async fn stop_generation(session: &Arc<Session>) -> bool {
    let mut slot = session.slot.lock().await;
    slot.failed_event = false;
    session.set_paced(false);
    discard_generation(&mut slot).await
}

/// Terminate and reap the slot's child, remove its directory and clear the slot.
async fn discard_generation(slot: &mut GenSlot) -> bool {
    let had = slot.child.is_some() || slot.stream.is_some() || slot.dir.is_some();
    let mut scratch = ScratchGuard(slot.dir.take());
    slot.due = None;
    slot.last_requested_segment = None;
    slot.last_progress = None;
    if let Some(pipe) = slot.stream.take() {
        pipe.terminate().await;
    }
    if let Some(child) = slot.child.take() {
        child.terminate().await;
    }
    if let Some(dir) = scratch.0.as_ref()
        && tokio::fs::remove_dir_all(dir).await.is_ok()
    {
        scratch.0 = None;
    }
    had
}

async fn read_event_playlist(dir: &Path) -> Result<String, WatchError> {
    let raw = read_scratch(dir.join("index.m3u8"))
        .await
        .map_err(|_| WatchError::Timeout)?;
    String::from_utf8(raw).map_err(|_| WatchError::Failed)
}

fn event_ended(raw: &str) -> bool {
    raw.lines().any(|line| line.trim() == "#EXT-X-ENDLIST")
}

/// A regular file that is not a symlink (scratch is never followed through links).
pub(crate) fn regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn scratch_stats(dir: &Path) -> Option<(usize, u64)> {
    let mut highest: Option<usize> = None;
    let mut bytes = 0u64;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        if let Some(n) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".m4s"))
            .and_then(|s| s.parse::<usize>().ok())
        {
            highest = Some(highest.map_or(n, |cur| cur.max(n)));
            if let Ok(meta) = entry.metadata() {
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    highest.map(|h| (h, bytes))
}

fn highest_segment(dir: &Path) -> Option<usize> {
    scratch_stats(dir).map(|(h, _)| h)
}

fn segment_numbers_asc(dir: &Path) -> std::io::Result<Vec<usize>> {
    let mut nums: Vec<usize> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".m4s"))
                .and_then(|s| s.parse::<usize>().ok())
        })
        .collect();
    nums.sort_unstable();
    Ok(nums)
}

/// Read an HLS `init.mp4` scratch file, repairing an empty HEVC `hvcC` from the session's
/// cached record or the first finished `.m4s` segment in the same generation directory.
/// Valid `hvcC` (and non-HEVC) init segments are returned byte-for-byte unchanged.
/// Returns `Err` if the generation directory or segment disappears mid-read (e.g. concurrent
/// seek) or if no finished segment exists to repair an empty `hvcC`, so HTTP 200 is never
/// served with unusable empty-`hvcC` bytes on a vanished or incomplete generation.
pub(crate) async fn read_init_segment(
    session: &Session,
    path: PathBuf,
) -> std::io::Result<Vec<u8>> {
    let init = read_scratch(path.clone()).await?;
    if !hvcc::hevc_config_is_empty(&init) {
        return Ok(init);
    }
    if let Some(cached) = session.cached_hvcc_bytes()
        && let Some(repaired) = hvcc::splice_hvcc_box(&init, &cached)
    {
        return Ok(repaired);
    }
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "missing generation dir"))?
        .to_path_buf();
    let dir_for_scan = dir.clone();
    let seg_nums = tokio::task::spawn_blocking(move || segment_numbers_asc(&dir_for_scan))
        .await
        .map_err(std::io::Error::other)??;
    if seg_nums.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no media segment available to repair empty hvcC",
        ));
    }
    let mut read_any = false;
    for n in seg_nums.into_iter().take(4) {
        let seg_path = dir.join(format!("{n}.m4s"));
        let seg = match read_scratch(seg_path).await {
            Ok(seg) => {
                read_any = true;
                seg
            }
            Err(_) if !dir.exists() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "generation removed during hvcC repair",
                ));
            }
            Err(_) => continue,
        };
        if let Some((repaired, hvcc_box)) = hvcc::repair_empty_hevc_init(&init, &seg) {
            session.store_cached_hvcc(hvcc_box);
            return Ok(repaired);
        }
    }
    if !read_any {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "failed to read media segment for hvcC repair",
        ));
    }
    Ok(init)
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut node = Some(dir);
        // The session dir and its generation dir are owner-only.
        for _ in 0..2 {
            if let Some(path) = node {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
                node = path.parent();
            }
        }
    }
    Ok(())
}

/// Read one finished scratch file, anchored: `<root>/<sid>/gen-<g>/<name>` is walked from
/// the scratch root with `openat`, every component `O_NOFOLLOW` (directories also
/// `O_DIRECTORY`), so a symlinked session or generation directory, or a symlinked file or
/// playlist, is refused rather than followed. Never a path-based read.
pub(crate) async fn read_scratch(path: PathBuf) -> std::io::Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || read_anchored(&path))
        .await
        .map_err(std::io::Error::other)?
}

fn scratch_components(path: &Path) -> std::io::Result<(&Path, [&std::ffi::OsStr; 3])> {
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a scratch file");
    let name = path.file_name().ok_or_else(bad)?;
    let generation_dir = path.parent().ok_or_else(bad)?;
    let generation = generation_dir.file_name().ok_or_else(bad)?;
    let session_dir = generation_dir.parent().ok_or_else(bad)?;
    let session = session_dir.file_name().ok_or_else(bad)?;
    let root = session_dir.parent().ok_or_else(bad)?;
    for part in [session, generation, name] {
        let raw = part.to_str().ok_or_else(bad)?;
        if raw.is_empty() || raw == "." || raw == ".." || raw.contains('/') {
            return Err(bad());
        }
    }
    Ok((root, [session, generation, name]))
}

#[cfg(unix)]
fn read_anchored(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let (root, [session, generation, name]) = scratch_components(path)?;
    let c = |raw: &[u8]| {
        CString::new(raw)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in path"))
    };
    let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let root_path = c(root.as_os_str().as_bytes())?;
    // SAFETY: a plain `open(2)` of a NUL-terminated path; the fd is owned right after.
    let fd = unsafe { libc::open(root_path.as_ptr(), dir_flags) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor this function owns.
    let mut dir = unsafe { OwnedFd::from_raw_fd(fd) };
    for component in [session, generation] {
        let name = c(component.as_bytes())?;
        // SAFETY: `openat(2)` relative to a descriptor we own, single-component name.
        let next = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), dir_flags) };
        if next < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fresh descriptor, owned from here on.
        dir = unsafe { OwnedFd::from_raw_fd(next) };
    }
    let file_name = c(name.as_bytes())?;
    // SAFETY: as above; the file itself is never followed through a link either.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            file_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fresh descriptor, owned by the `File`.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut body = Vec::new();
    file.read_to_end(&mut body)?;
    Ok(body)
}

#[cfg(windows)]
fn read_anchored(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::{ErrorKind, Read};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
        NtCreateFile,
    };
    use windows_sys::Win32::Foundation::{
        HANDLE, INVALID_HANDLE_VALUE, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_READ, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_TYPE_DISK,
        GetFileInformationByHandle, GetFileType, OPEN_EXISTING, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    let (root, [session, generation, name]) = scratch_components(path)?;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL-terminated wide path; `FILE_FLAG_OPEN_REPARSE_POINT` refuses symlinks/junctions.
    let root_h = unsafe {
        CreateFileW(
            root_wide.as_ptr(),
            FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            share,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if root_h == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let mut dir = unsafe { std::fs::File::from_raw_handle(root_h as _) };

    let nt_rel = |parent: &std::fs::File,
                  comp: &std::ffi::OsStr,
                  access: u32,
                  opts: u32|
     -> std::io::Result<std::fs::File> {
        let mut wide: Vec<u16> = comp.encode_wide().collect();
        let byte_len = u16::try_from(wide.len().saturating_mul(2))
            .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "name too long"))?;
        let unicode = UNICODE_STRING {
            Length: byte_len,
            MaximumLength: byte_len,
            Buffer: wide.as_mut_ptr(),
        };
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle() as HANDLE,
            ObjectName: &unicode,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let mut iosb: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        let mut handle: HANDLE = std::ptr::null_mut();
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                access,
                &oa,
                &mut iosb,
                std::ptr::null(),
                0,
                share,
                FILE_OPEN,
                opts | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            let win32 = unsafe { RtlNtStatusToDosError(status) };
            return Err(std::io::Error::from_raw_os_error(win32 as i32));
        }
        Ok(unsafe { std::fs::File::from_raw_handle(handle as _) })
    };

    for comp in [session, generation] {
        dir = nt_rel(
            &dir,
            comp,
            FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_DIRECTORY_FILE,
        )?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(dir.as_raw_handle() as HANDLE, &mut info) } == 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
        {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "not a scratch directory",
            ));
        }
    }

    let mut file = nt_rel(&dir, name, FILE_GENERIC_READ | SYNCHRONIZE, 0)?;
    let fh = file.as_raw_handle() as HANDLE;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileType(fh) } != FILE_TYPE_DISK
        || unsafe { GetFileInformationByHandle(fh, &mut info) } == 0
        || (info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) != 0
    {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "not a regular scratch file",
        ));
    }
    let mut body = Vec::new();
    file.read_to_end(&mut body)?;
    Ok(body)
}

#[cfg(not(any(unix, windows)))]
fn read_anchored(path: &Path) -> std::io::Result<Vec<u8>> {
    let (root, [session, generation, _]) = scratch_components(path)?;
    let linked = |p: &Path| {
        std::fs::symlink_metadata(p)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
    };
    let session_dir = root.join(session);
    let generation_dir = session_dir.join(generation);
    if linked(&session_dir) || linked(&generation_dir) || !regular_file(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a scratch file",
        ));
    }
    std::fs::read(path)
}
