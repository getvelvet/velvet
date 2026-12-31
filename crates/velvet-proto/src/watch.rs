//! Wire types for **The Catch** (TV ↔ phone/computer handoff), the household playhead
//! lease, Tonight's audience and the durable `Plan → Commit` API (`docs/HANDOFF.md`).
//!
//! Viewer-facing strings (`truth`, `effects`) are written for people; lane and codec
//! vocabulary stays in the typed fields and in Brain details.

use serde::{Deserialize, Serialize};

/// Longest accepted idempotency key, in bytes.
pub const IDEMPOTENCY_KEY_MAX: usize = 128;

/// What a plan would do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanIntent {
    /// Continue what a TV is playing on this phone or computer.
    Catch,
    /// Send what this phone is playing to a TV, at its playhead.
    Throw,
    /// Start a title on a TV.
    #[default]
    Play,
    /// Stop playback on a TV.
    Stop,
}

impl PlanIntent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Catch => "catch",
            Self::Throw => "throw",
            Self::Play => "play",
            Self::Stop => "stop",
        }
    }
}

/// Who is watching tonight.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudienceKind {
    #[default]
    Everyone,
    /// One named household viewer.
    Viewer,
    /// Guest night: nothing is saved to history; ends when the TV sleeps.
    Guest,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Audience {
    /// Omitted by pre-profile clients, which key temporary viewers by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub kind: AudienceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Audience {
    /// Temporary name-based IDs have to fit the TV's 128-byte viewer buffer.
    /// A permanent profile's display name is independent of its opaque ID.
    pub fn legacy_viewer_id(name: &str) -> Option<String> {
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            return None;
        }
        let id = format!("viewer:{}", name.trim().to_lowercase());
        (id.len() <= 128).then_some(id)
    }

    /// The playhead/receipt viewer id this audience writes under (`None`: nothing is saved).
    pub fn viewer_id(&self) -> Option<String> {
        match self.kind {
            AudienceKind::Everyone => Some("household".into()),
            AudienceKind::Viewer => {
                if let Some(id) = self.profile_id.as_ref() {
                    return id.starts_with("profile:").then(|| id.clone());
                }
                Self::legacy_viewer_id(self.name.as_deref()?)
            }
            AudienceKind::Guest => None,
        }
    }
}

/// A title reference inside a plan or direct Watch Here request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanMedia {
    pub media_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::MediaKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<crate::ExternalIds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_mode: Option<String>,
}

/// Start a Watch Here session directly on a phone or desktop browser without an
/// active TV (`POST /api/v1/watch`). Carries no URL-capable fields:
/// `media.stream_id` only references server-owned candidates or addon tickets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WatchStartRequest {
    pub media: PlanMedia,
    pub screen: ScreenCaps,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<Audience>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub night_mix: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Browser device form factor reported in [`ScreenCaps`].
/// Unknown values deserialize to [`ScreenForm::Unknown`] for forward compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenForm {
    Phone,
    Tablet,
    Desktop,
    #[serde(other)]
    Unknown,
}

/// The catching screen, as its browser measured it (`POST /api/v1/plans`, `catch`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenCaps {
    /// `browser` for a phone or computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_class: Option<crate::DeviceClass>,
    /// `phone`, `tablet`, or `desktop`. Older clients omit this and behave as desktop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<ScreenForm>,
    /// Native HLS support reported by `<video>`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_hls: bool,
    /// Media Source Extensions with fMP4 (Chromium, Firefox, Android).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mse: bool,
    /// Explicit preference on screens that also report MSE support.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prefer_native_hls: bool,
    /// iOS, iPadOS or macOS (for external player suggestions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hevc: bool,
    /// Main 10 support. Older clients reported only `hevc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hevc_10: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub av1: bool,
    /// 10-bit Main profile support. Older clients reported only `av1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub av1_10: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hdr_display: bool,
    /// `aac`, `ac3`, `eac3`, `opus`, `flac`, `mp3`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_decode: Vec<String>,
    /// `mp4`, `webm`, `hls_fmp4`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<String>,
    /// Longest edge the screen shows, in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanRequest {
    /// Host season for an inline special when sending playback to a TV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_season: Option<u16>,
    pub intent: PlanIntent,
    /// Device the action starts from (`catch`: the TV now playing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Device the action lands on (`throw` / `play` / `stop`: a TV id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<PlanMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<Audience>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// The catching screen's capabilities (`catch` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenCaps>,
    /// Dialogue-forward night mix for headphones / a sleeping house.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub night_mix: bool,
    /// The phone session being thrown (`throw`): its playhead and lease move to the TV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanRisk {
    /// Nothing anyone is watching changes.
    Low,
    /// Someone's screen changes (a TV starts, pauses or stops).
    Medium,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanPreconditions {
    /// The target room's revision when planned (`ConnectedDeviceSummary::room_rev`).
    pub room_rev: u64,
    /// The playhead lease epoch when planned (`None`: no lease yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playhead_epoch: Option<i64>,
    /// The device the plan acts on was online.
    pub online: bool,
}

/// How a catching screen would play the print.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchLane {
    /// Original bytes, ranged through the brain.
    Direct,
    /// Video copied into fragmented MP4 HLS by the brain; audio copied or made stereo.
    Remux,
    /// A lighter timing-identical print plays instead.
    Sibling,
    /// An external player (Infuse, VLC, IINA, an Android chooser) plays a ranged ticket.
    Handoff,
    /// Nothing on this screen can play it.
    Unavailable,
}

/// Why a print fell back to an external player instead of playing in the browser.
/// Additive wire hint; unknown values deserialize to [`HandoffReason::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffReason {
    /// Velvet Brain does not have FFmpeg available to repackage this print for the browser.
    FfmpegMissing,
    /// This print's codec, HDR/Dolby Vision format, or container needs an external player here.
    IncompatibleMedia,
    /// The browser can decode this video but reports an SDR display.
    HdrOnSdr,
    /// This browser lacks the playback APIs required to play this print in-browser.
    BrowserUnsupported,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanPreview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<WatchLane>,
    /// Why a `handoff` lane couldn't play in the browser (`None` on browser-playable lanes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_reason: Option<HandoffReason>,
    /// A short print label ("4K HDR10 · Atmos", "1080p").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub print: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_secs: Option<f64>,
    #[serde(default)]
    pub audience: Audience,
    /// One viewer-facing truth line ("Same print · Stereo for headphones").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanResponse {
    pub plan_id: String,
    /// RFC 3339.
    pub expires_at: String,
    pub intent: PlanIntent,
    pub risk: PlanRisk,
    /// What committing does, in plain words.
    pub effects: Vec<String>,
    pub preconditions: PlanPreconditions,
    pub preview: PlanPreview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitState {
    /// The device (or the brain, for a catch) confirmed it acted.
    Confirmed,
    /// Sent; no confirmation within 8 s. Reconcile with `GET /api/v1/plans/{id}`.
    SentUnconfirmed,
    /// A precondition moved; nothing was sent.
    Stale,
}

impl CommitState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::SentUnconfirmed => "sent_unconfirmed",
            Self::Stale => "stale",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "confirmed" => Self::Confirmed,
            "sent_unconfirmed" => Self::SentUnconfirmed,
            "stale" => Self::Stale,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitResponse {
    pub plan_id: String,
    pub command_id: String,
    pub state: CommitState,
    /// A catch's session on this screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchSession>,
    /// True when this reply replays an earlier commit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStatus {
    pub plan_id: String,
    pub intent: PlanIntent,
    /// `planned`, `committed` or `expired`.
    pub state: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_state: Option<CommitState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

/// Where a Watch Here subtitle track came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleOrigin {
    Embedded,
    Online,
    Local,
    #[serde(other)]
    Unknown,
}

/// What kind of subtitle track this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleRole {
    Full,
    Signs,
    Forced,
    Sdh,
    #[serde(other)]
    Unknown,
}

/// One subtitle the catching screen can show.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchSubtitle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_idx: Option<u32>,
    /// Session-stable track id (`/subs/{id}.vtt`). Never an unstable list index.
    pub id: u32,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Brain-relative WebVTT URL (capability included).
    pub vtt_url: String,
    /// WebVTT rendition playlist for native HLS.
    pub playlist_url: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SubtitleOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<SubtitleRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// True when the track is fetched in title-time windows (`?from=<secs>`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub progressive: bool,
}

impl std::fmt::Debug for WatchSubtitle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchSubtitle")
            .field("id", &self.id)
            .field("sync_id", &self.sync_id.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

/// One audio track in the catching screen's source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchAudioTrack {
    /// FFmpeg audio stream ordinal (`0:a:<index>`).
    pub index: usize,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u8>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_default: bool,
}

/// A catching screen's media session (`/api/v1/watch/{sid}/...`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchSession {
    /// Regular season containing this Season 0 episode in playback order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_season: Option<u16>,
    pub sid: String,
    /// The playhead lease id this screen reports progress under once it claims.
    pub playback_id: String,
    pub lane: WatchLane,
    /// Why a `handoff` lane couldn't play in the browser (`None` on browser-playable lanes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_reason: Option<HandoffReason>,
    /// Brain-relative media URL: an HLS playlist (`remux`) or ranged file (`direct`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Brain-relative sub-GOP streaming fMP4 URL for MSE clients (`remux` lanes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_url: Option<String>,
    /// `vod` (full timeline) or `event` (grows as it is made) for HLS lanes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist: Option<String>,
    /// MIME codecs string for an MSE feeder (`video/mp4; codecs="avc1.640028,mp4a.40.2"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    pub start_secs: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork: Option<String>,
    /// Viewer truth line.
    pub truth: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitles: Vec<WatchSubtitle>,
    /// Brain-chosen automatic subtitle id (`null` means explicitly Off). Always serialized
    /// so clients can distinguish a Brain decision from an older server.
    #[serde(default)]
    pub auto_subtitle: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_tracks: Vec<WatchAudioTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_subtitle_lang: Option<String>,
    /// The night mix can be switched on for this session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub night_mix_available: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub night_mix: bool,
    /// The TV this catch came from (`Send to …` returns there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    #[serde(default)]
    pub audience: Audience,
    pub media_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u16>,
    /// Seconds of idleness before the brain tears the session down.
    pub idle_secs: u64,
    /// Title time at the playlist's zero (a growing `event` playlist starts at the
    /// catch point; a `vod` playlist carries the real timeline, so this is 0).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub offset_secs: f64,
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

/// `POST /api/v1/watch/{sid}/handoff`: a revocable ranged ticket for an external player.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffTicket {
    /// Brain-relative ranged URL; the capability rides in the query, never the path.
    pub url: String,
    pub expires_in: u64,
    /// `infuse://x-callback-url/play?url=…`, `vlc://…`, `iina://weblink?url=…` templates
    /// filled with the absolute URL by the client (it knows its own origin).
    pub players: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WatchClaimRequest {
    /// The phone's first frame is up: take the playhead now, here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_secs: Option<f64>,
}

/// `POST /api/v1/watch/{sid}/release`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WatchReleaseRequest {
    /// Undo a catch: the playhead goes back to the screen it came from, which resumes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_secs: Option<f64>,
}

/// Reply to a claim or release: who holds the playhead now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchLeaseState {
    pub playback_id: String,
    pub epoch: i64,
    pub owner_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_device: Option<String>,
    pub position_secs: f64,
}

/// `POST /api/v1/devices/{id}/audience`: Tonight's audience for a TV.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudienceRequest {
    #[serde(default)]
    pub audience: Audience,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    #[test]
    fn watch_session_track_fields_are_additive() {
        let legacy = json!({
            "sid": "catch", "playback_id": "play", "lane": "remux", "start_secs": 5.0,
            "title": "Dune", "truth": "Same print", "media_id": "movie:1", "idle_secs": 60
        });
        let mut session: WatchSession = serde_json::from_value(legacy).unwrap();
        assert!(session.audio_tracks.is_empty());
        assert_eq!(session.audio_index, None);
        assert_eq!(session.preferred_subtitle_lang, None);
        let wire = to_value(&session).unwrap();
        for key in ["audio_tracks", "audio_index", "preferred_subtitle_lang"] {
            assert!(wire.get(key).is_none());
        }

        session.audio_tracks = vec![
            WatchAudioTrack {
                index: 0,
                label: "Italian · AC-3 5.1".into(),
                lang: Some("it".into()),
                codec: Some("ac3".into()),
                channels: Some(6),
                is_default: true,
            },
            WatchAudioTrack {
                index: 2,
                label: "Track 3".into(),
                lang: None,
                codec: None,
                channels: None,
                is_default: false,
            },
        ];
        session.audio_index = Some(0);
        session.preferred_subtitle_lang = Some("it".into());
        let wire = to_value(&session).unwrap();
        assert_eq!(
            wire["audio_tracks"],
            json!([
                {"index": 0, "label": "Italian · AC-3 5.1", "lang": "it", "codec": "ac3", "channels": 6, "is_default": true},
                {"index": 2, "label": "Track 3"},
            ])
        );
        assert_eq!(wire["audio_index"], 0);
        assert_eq!(wire["preferred_subtitle_lang"], "it");
        assert_eq!(wire["auto_subtitle"], serde_json::Value::Null);
        assert_eq!(
            serde_json::from_value::<WatchSession>(wire).unwrap(),
            session
        );

        let sub = WatchSubtitle {
            sync_id: None,
            track_idx: None,
            id: 2,
            label: "English · Signs & Songs".into(),
            lang: Some("en".into()),
            vtt_url: "/api/v1/watch/s/subs/2.vtt?c=k&v=1".into(),
            playlist_url: "/api/v1/watch/s/subs/2.m3u8?c=k&v=1".into(),
            forced: true,
            origin: Some(SubtitleOrigin::Embedded),
            role: Some(SubtitleRole::Signs),
            detail: Some("Signs & Songs [GJM]".into()),
            progressive: true,
        };
        let sub_wire = to_value(&sub).unwrap();
        assert_eq!(sub_wire["origin"], "embedded");
        assert_eq!(sub_wire["role"], "signs");
        assert_eq!(sub_wire["detail"], "Signs & Songs [GJM]");
        assert_eq!(sub_wire["progressive"], true);
        assert_eq!(
            serde_json::from_value::<WatchSubtitle>(sub_wire).unwrap(),
            sub
        );
        let unknown_sub: WatchSubtitle = serde_json::from_value(json!({
            "id": 0, "label": "English", "vtt_url": "/a", "playlist_url": "/b",
            "origin": "future_origin", "role": "future_role"
        }))
        .unwrap();
        assert_eq!(unknown_sub.origin, Some(SubtitleOrigin::Unknown));
        assert_eq!(unknown_sub.role, Some(SubtitleRole::Unknown));
        assert!(!unknown_sub.progressive);
    }

    #[test]
    fn handoff_reason_is_additive_and_forward_compatible() {
        let legacy_preview: PlanPreview = serde_json::from_value(json!({
            "lane": "handoff",
            "truth": "This print plays best in VLC"
        }))
        .unwrap();
        assert_eq!(legacy_preview.handoff_reason, None);
        assert!(
            to_value(&legacy_preview)
                .unwrap()
                .get("handoff_reason")
                .is_none()
        );

        let ffmpeg_missing = PlanPreview {
            lane: Some(WatchLane::Handoff),
            handoff_reason: Some(HandoffReason::FfmpegMissing),
            truth: Some("Needs FFmpeg on Velvet Brain · Open in VLC".into()),
            ..Default::default()
        };
        let wire = to_value(&ffmpeg_missing).unwrap();
        assert_eq!(wire["handoff_reason"], "ffmpeg_missing");
        assert_eq!(
            serde_json::from_value::<PlanPreview>(wire).unwrap(),
            ffmpeg_missing
        );

        let hdr_preview = PlanPreview {
            lane: Some(WatchLane::Handoff),
            handoff_reason: Some(HandoffReason::HdrOnSdr),
            ..Default::default()
        };
        let wire = to_value(&hdr_preview).unwrap();
        assert_eq!(wire["handoff_reason"], "hdr_on_sdr");
        assert_eq!(
            serde_json::from_value::<PlanPreview>(wire).unwrap(),
            hdr_preview
        );

        let future_session: WatchSession = serde_json::from_value(json!({
            "sid": "s1",
            "playback_id": "p1",
            "lane": "handoff",
            "handoff_reason": "some_future_reason",
            "start_secs": 0.0,
            "title": "Dune",
            "truth": "This print plays best in VLC",
            "media_id": "movie:1",
            "idle_secs": 60
        }))
        .unwrap();
        assert_eq!(future_session.handoff_reason, Some(HandoffReason::Unknown));
    }

    #[test]
    fn plan_request_round_trips_minimal_and_full() {
        let minimal: PlanRequest =
            serde_json::from_str(r#"{"intent":"catch","from":"tv-1"}"#).unwrap();
        assert_eq!(minimal.intent, PlanIntent::Catch);
        assert_eq!(minimal.from.as_deref(), Some("tv-1"));
        assert!(minimal.media.is_none());
        let json = serde_json::to_value(&minimal).unwrap();
        assert_eq!(json, serde_json::json!({"intent":"catch","from":"tv-1"}));

        let full = PlanRequest {
            intent: PlanIntent::Throw,
            to: Some("tv-1".into()),
            media: Some(PlanMedia {
                media_id: "series:1".into(),
                season: Some(1),
                episode: Some(2),
                stream_id: None,
                ..Default::default()
            }),
            start_secs: Some(4313.0),
            audience: Some(Audience {
                profile_id: None,
                kind: AudienceKind::Guest,
                name: None,
            }),
            idempotency_key: Some("k-1".into()),
            ..Default::default()
        };
        let back: PlanRequest =
            serde_json::from_value(serde_json::to_value(&full).unwrap()).unwrap();
        assert_eq!(back, full);
    }

    #[test]
    fn audience_maps_to_viewer_ids_and_guest_saves_nothing() {
        assert_eq!(
            Audience::default().viewer_id().as_deref(),
            Some("household")
        );
        let sam = Audience {
            profile_id: None,
            kind: AudienceKind::Viewer,
            name: Some(" Sam ".into()),
        };
        assert_eq!(sam.viewer_id().as_deref(), Some("viewer:sam"));
        assert_eq!(
            Audience {
                profile_id: None,
                kind: AudienceKind::Guest,
                name: None
            }
            .viewer_id(),
            None
        );
        assert_eq!(
            Audience {
                profile_id: None,
                kind: AudienceKind::Viewer,
                name: None
            }
            .viewer_id(),
            None
        );
    }

    #[test]
    fn commit_state_wire_names() {
        for state in [
            CommitState::Confirmed,
            CommitState::SentUnconfirmed,
            CommitState::Stale,
        ] {
            assert_eq!(CommitState::parse(state.as_str()), Some(state));
            assert_eq!(serde_json::to_value(state).unwrap(), state.as_str());
        }
    }

    #[test]
    fn watch_start_request_and_neutral_and_screen_profiles_behave_as_specified() {
        let minimal: WatchStartRequest = serde_json::from_value(serde_json::json!({
            "media": { "media_id": "movie:603" },
            "screen": { "mse": true, "audio_decode": ["aac"] },
            "direct_url": "https://evil.example/ignored.mkv"
        }))
        .unwrap();
        assert_eq!(minimal.media.media_id, "movie:603");
        assert!(minimal.screen.mse);
        assert!(!minimal.night_mix);

        let generic = crate::DeviceProfile::generic("unknown");
        assert!(
            generic.model.is_empty(),
            "neutral fallback must never inherit model-keyed outcomes"
        );
        assert!(generic.supports_hevc);
        assert!(!generic.supports_dolby_vision);
        assert!(generic.supports_hdr10);
        assert_eq!(generic.audio_output, crate::AudioOutputProfile::StereoPcm);

        let phone_sdr = crate::DeviceProfile::for_screen(
            &ScreenCaps {
                mse: true,
                hevc: true,
                hevc_10: Some(false),
                hdr_display: false,
                max_height: Some(750),
                audio_decode: vec!["aac".into()],
                ..Default::default()
            },
            20,
        );
        assert_eq!(phone_sdr.device_class, crate::DeviceClass::Browser);
        assert!(phone_sdr.model.is_empty());
        assert_eq!(
            phone_sdr.max_height, 1080,
            "browser floor avoids vetoing 1080p on small phones"
        );
        assert!(
            phone_sdr.supports_hevc,
            "8-bit HEVC stays enabled for ranking; 10-bit is gated by hdr10/lanes"
        );
        assert!(
            !phone_sdr.supports_hdr10,
            "HDR10 requires 10-bit decode and HDR display"
        );
        assert!(!phone_sdr.supports_dolby_vision);
        assert_eq!(phone_sdr.max_bitrate_mbps, 20);
    }
}
