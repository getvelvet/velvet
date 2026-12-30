//! The **Lane Planner**: a pure decision from byte-truth facts, the catching screen and the
//! brain's environment to one way of playing a print on a phone or computer.
//!
//! * `Direct` — a verified seekable MP4 whose codecs the screen decodes (SDR, or HDR on an
//!   HDR display). Bytes go through the brain's ranged proxy; a CDN URL only for a viewer
//!   on the brain's own LAN (same public IP, so an IP-locked debrid link still works).
//! * `Remux` — video stream-copied into fragmented-MP4 HLS (`hvc1`-tagged HEVC, Dolby
//!   Vision profile 7 with its RPU/EL NAL units stripped, profile 8 played as its base
//!   layer; profile 5 never), audio copied when the screen decodes it or made stereo AAC,
//!   optionally the night mix. A full VOD timeline when the MKV has `Cues`, otherwise an
//!   honest event playlist that grows as it is made.
//! * `Sibling` — the active print can't play here at all (Dolby Vision 5, HDR on an SDR
//!   panel, a codec the screen lacks): a timing-identical lighter print plays instead.
//! * `Handoff` — no in-browser lane: a ranged ticket for Infuse / VLC / IINA.
//!
//! Viewer copy avoids internal pipeline jargon (lanes, containers, remux/HLS); when FFmpeg
//! is missing on Velvet Brain, it says so plainly alongside the external-player fallback.

use velvet_proto::{HandoffReason, ScreenCaps, WatchAudioTrack, WatchLane};

use crate::preflight::model::{AudioTrack, Container, SubTrack};
use crate::preflight::{AudioCodec, ContainerFacts, CuesState, HdrFormat, VideoCodec};
use crate::subtitles::{language_display_name, normalize_lang_code};

/// The video print's selected audio stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MainAudio {
    /// Zero-based audio stream ordinal, including commentary tracks.
    pub index: usize,
    pub codec: AudioCodec,
    pub channels: Option<u8>,
}

/// Facts about one print, as the planner needs them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SourceFacts {
    pub container: Container,
    pub vcodec: Option<VideoCodec>,
    pub bit_depth: Option<u8>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<(u32, u32)>,
    pub duration_ms: Option<u64>,
    pub hdr: HdrFormat,
    pub dv_profile: Option<u8>,
    pub main_audio: Option<MainAudio>,
    /// All probed tracks, so a cached source can be selected again for another TV.
    pub audio_tracks: Vec<AudioTrack>,
    pub sub_tracks: Vec<SubTrack>,
    /// A successful byte probe may still have stopped partway through the tracks.
    pub tracks_complete: bool,
    /// MP4 visual sample entry (`hvc1`, `hev1`, `avc1`, `dvh1`, ...).
    pub sample_entry: Option<[u8; 4]>,
    pub cues: CuesState,
    pub size_bytes: Option<u64>,
    /// Came from a byte probe (not guessed from a file name).
    pub verified: bool,
}

impl SourceFacts {
    pub fn from_container(facts: &ContainerFacts, sample_entry: Option<[u8; 4]>) -> Self {
        Self::from_container_with_hints(facts, sample_entry, None, false)
    }

    pub fn from_container_with_hints(
        facts: &ContainerFacts,
        sample_entry: Option<[u8; 4]>,
        tv_audio_track: Option<&str>,
        is_anime: bool,
    ) -> Self {
        Self::from_container_with_audio_hints(facts, sample_entry, tv_audio_track, is_anime, None)
    }

    pub fn from_container_with_audio_hints(
        facts: &ContainerFacts,
        sample_entry: Option<[u8; 4]>,
        tv_audio_track: Option<&str>,
        is_anime: bool,
        preferred_audio_lang: Option<&str>,
    ) -> Self {
        Self {
            container: facts.container,
            vcodec: facts.vcodec,
            bit_depth: facts.bit_depth,
            width: facts.width,
            height: facts.height,
            fps: facts.fps_num.zip(facts.fps_den),
            duration_ms: facts.duration_ms,
            hdr: facts.hdr,
            dv_profile: facts.dv_profile,
            main_audio: None,
            audio_tracks: facts.audio_tracks.clone(),
            sub_tracks: facts.sub_tracks.clone(),
            tracks_complete: facts.tracks_complete,
            sample_entry,
            cues: facts.cues,
            size_bytes: facts.size_bytes,
            verified: true,
        }
        .with_audio_hints(tv_audio_track, is_anime, preferred_audio_lang)
    }

    pub(crate) fn with_audio_hints(
        self,
        tv_audio_track: Option<&str>,
        is_anime: bool,
        preferred_audio_lang: Option<&str>,
    ) -> Self {
        self.with_audio_fallback(tv_audio_track, is_anime, preferred_audio_lang, None)
    }

    pub(super) fn with_audio_fallback(
        mut self,
        tv_audio_track: Option<&str>,
        is_anime: bool,
        preferred_audio_lang: Option<&str>,
        fallback_audio_lang: Option<&str>,
    ) -> Self {
        let tv_lang = tv_audio_track.and_then(audio_track_label_lang);
        let pref_lang = preferred_audio_lang.and_then(audio_lang_key);
        let fallback = fallback_audio_lang.and_then(audio_lang_key);
        let tv_label = tv_audio_track.unwrap_or_default().to_ascii_lowercase();
        let tokens = || tv_label.split(|c: char| c.is_whitespace() || c == '·');
        let tv_codec = tokens().find_map(label_codec);
        let tv_channels = tokens().find_map(label_channels);

        self.main_audio = self
            .audio_tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| !track.is_commentary)
            .min_by_key(|(_, track)| {
                let lang = track.lang.as_deref().and_then(audio_lang_key);
                let matches_tv = tv_lang.is_some() && lang == tv_lang;
                let matches_pref = pref_lang.is_some() && lang == pref_lang;
                let priority = match lang.as_deref() {
                    _ if matches_tv => 0,
                    _ if matches_pref => 1,
                    _ if fallback.is_some() && lang == fallback => 2,
                    Some("ja") if is_anime && pref_lang.is_none() && fallback.is_none() => 2,
                    Some("en") => 3,
                    _ => 4,
                };
                let mismatches = if matches_tv {
                    u8::from(tv_codec.is_some_and(|codec| codec != track.codec))
                        + u8::from(
                            tv_channels.is_some_and(|channels| Some(channels) != track.channels),
                        )
                } else {
                    0
                };
                (priority, mismatches, !track.is_default)
            })
            .or_else(|| self.audio_tracks.first().map(|track| (0, track)))
            .map(|(index, track)| MainAudio {
                index: track.stream_index.unwrap_or(index),
                codec: track.codec,
                channels: track.channels,
            });
        self
    }

    pub(crate) fn watch_audio_tracks(&self) -> Vec<WatchAudioTrack> {
        self.audio_tracks
            .iter()
            .enumerate()
            .map(|(ordinal, track)| {
                let index = track.stream_index.unwrap_or(ordinal);
                let lang = track.lang.as_deref().and_then(audio_lang_key);
                let name = match lang.as_deref() {
                    Some("yue") => "Cantonese".to_string(),
                    other => other
                        .map(language_display_name)
                        .filter(|name| *name != "Unknown")
                        .map_or_else(|| format!("Track {}", index + 1), str::to_string),
                };
                let label = if track.is_commentary {
                    format!("{name} · Commentary")
                } else {
                    let detail = [
                        codec_display_name(track.codec).map(str::to_string),
                        track.channels.and_then(channel_label),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                    if detail.is_empty() {
                        name
                    } else {
                        format!("{name} · {detail}")
                    }
                };
                WatchAudioTrack {
                    index,
                    label,
                    lang,
                    codec: codec_display_name(track.codec).map(|_| track.codec.as_str().into()),
                    channels: track.channels,
                    is_default: track.is_default,
                }
            })
            .collect()
    }

    fn is_hdr(&self) -> bool {
        // Profile 5 has no HDR10 base layer; it is handled before this gate.
        !matches!(self.hdr, HdrFormat::Sdr)
    }

    /// "4K HDR10", "1080p", "720p Dolby Vision".
    pub fn print_label(&self) -> String {
        let res = match self
            .height
            .unwrap_or(0)
            .max(self.width.unwrap_or(0) * 9 / 16)
        {
            h if h >= 2000 => "4K",
            h if h >= 1400 => "1440p",
            h if h >= 1000 => "1080p",
            h if h >= 700 => "720p",
            0 => "",
            _ => "SD",
        };
        let range = match self.hdr {
            HdrFormat::Sdr => "",
            HdrFormat::Hlg => "HLG",
            HdrFormat::Hdr10 => "HDR10",
            HdrFormat::Hdr10Plus => "HDR10+",
            HdrFormat::Dv | HdrFormat::DvHdr10 => "Dolby Vision",
        };
        [res, range]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Audio language comparison key: keeps Cantonese (`yue`) distinct from Mandarin (`cmn`/`zh`)
/// so a Cantonese track is never replaced by a default Mandarin track on catch.
fn audio_lang_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('_', "-");
    if normalized == "yue"
        || normalized == "cantonese"
        || normalized == "zh-hk"
        || normalized == "zh-yue"
        || normalized.starts_with("yue-")
    {
        return Some("yue".to_string());
    }
    normalize_lang_code(&trimmed)
}

fn audio_track_label_lang(label: &str) -> Option<String> {
    let language = label
        .trim()
        .split(|c: char| c.is_whitespace() || matches!(c, '·' | '(' | '#'))
        .next()?;
    audio_lang_key(language)
}

/// TV labels start with the display language or a tag, followed by details such as "· SDH".
pub(crate) fn track_label_lang(label: &str) -> Option<String> {
    let language = label
        .trim()
        .split(|c: char| c.is_whitespace() || matches!(c, '·' | '(' | '#'))
        .next()?;
    match language.to_ascii_lowercase().as_str() {
        "cantonese" => normalize_lang_code("yue"),
        "mandarin" => normalize_lang_code("cmn"),
        _ => normalize_lang_code(language),
    }
}

fn label_codec(token: &str) -> Option<AudioCodec> {
    Some(match token {
        "ac-3" => AudioCodec::Ac3,
        "dd+" | "e-ac-3" | "ec-3" => AudioCodec::Eac3,
        "dts-hd" | "dts:x" => AudioCodec::DtsHd,
        "true-hd" => AudioCodec::TrueHd,
        _ => match AudioCodec::parse(token) {
            AudioCodec::Other => return None,
            codec => codec,
        },
    })
}

fn label_channels(token: &str) -> Option<u8> {
    match token {
        "mono" | "1.0" => Some(1),
        "stereo" | "2.0" => Some(2),
        "5.1" => Some(6),
        "7.1" => Some(8),
        _ => token.strip_suffix("ch")?.parse().ok(),
    }
}

fn codec_display_name(codec: AudioCodec) -> Option<&'static str> {
    Some(match codec {
        AudioCodec::Aac => "AAC",
        AudioCodec::Ac3 => "AC-3",
        AudioCodec::Eac3 => "DD+",
        AudioCodec::Dts => "DTS",
        AudioCodec::DtsHd => "DTS-HD",
        AudioCodec::TrueHd => "TrueHD",
        AudioCodec::Pcm => "PCM",
        AudioCodec::Flac => "FLAC",
        AudioCodec::Opus => "Opus",
        AudioCodec::Mp3 => "MP3",
        AudioCodec::Vorbis => "Vorbis",
        AudioCodec::Other => return None,
    })
}

fn channel_label(channels: u8) -> Option<String> {
    Some(match channels {
        0 => return None,
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n}ch"),
    })
}

/// Where the viewer is relative to the brain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locality {
    /// A direct RFC1918 peer: behind the brain's own NAT, same public IP.
    Lan,
    /// Tailscale (CGNAT) or any forwarded request.
    Tailnet,
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Env {
    /// `ffmpeg` was found and successfully probed.
    pub ffmpeg: bool,
    pub locality: Locality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectVia {
    /// Ranged through `/api/v1/watch/{sid}/file`.
    Brain,
    /// The resolved CDN URL itself (LAN only).
    Cdn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoCopy {
    /// Retag HEVC as `hvc1` (Safari refuses `hev1` in HLS/MP4).
    pub tag_hvc1: bool,
    /// Strip Dolby Vision RPU (62) and EL (63) NAL units: profile 7 → its HDR10 base.
    pub strip_dv: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlan {
    Copy,
    /// Stereo AAC-LC 48 kHz 160 kb/s; `night` adds the dialogue-forward mix.
    Aac {
        night: bool,
    },
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistKind {
    /// Full timeline from MKV `Cues` keyframes.
    Vod,
    /// Grows as segments are made (no keyframe index).
    Event,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiblingReason {
    DolbyVision5,
    HdrOnSdr,
    Codec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Direct {
        via: DirectVia,
    },
    Remux {
        video: VideoCopy,
        audio: AudioPlan,
        playlist: PlaylistKind,
    },
    Sibling {
        reason: SiblingReason,
    },
    Handoff,
    Unavailable,
}

impl Lane {
    pub fn wire(self) -> WatchLane {
        match self {
            Self::Direct { .. } => WatchLane::Direct,
            Self::Remux { .. } => WatchLane::Remux,
            Self::Sibling { .. } => WatchLane::Sibling,
            Self::Handoff => WatchLane::Handoff,
            Self::Unavailable => WatchLane::Unavailable,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LanePlan {
    pub lane: Lane,
    /// Why a `Handoff` (or unresolved `Sibling`) couldn't play in-browser.
    pub handoff_reason: Option<HandoffReason>,
    /// Viewer truth line.
    pub truth: String,
    pub print: String,
    /// MSE `addSourceBuffer` type for HLS lanes.
    pub mime: Option<String>,
}

fn decodes(screen: &ScreenCaps, codec: AudioCodec) -> bool {
    let name = match codec {
        AudioCodec::Aac => return true,
        AudioCodec::Mp3 => "mp3",
        AudioCodec::Ac3 => "ac3",
        AudioCodec::Eac3 => "eac3",
        AudioCodec::Opus => "opus",
        AudioCodec::Flac => "flac",
        _ => return false,
    };
    screen
        .audio_decode
        .iter()
        .any(|c| c.eq_ignore_ascii_case(name))
}

/// The video codec decodes on this screen at this bit depth.
fn video_decodes(src: &SourceFacts, screen: &ScreenCaps) -> bool {
    match src.vcodec {
        // 10-bit H.264 (Hi10P) has no hardware decoder in any browser.
        Some(VideoCodec::Avc) => src.bit_depth.unwrap_or(8) <= 8,
        Some(VideoCodec::Hevc) if is_10_bit(src) => screen.hevc_10.unwrap_or(screen.hevc),
        Some(VideoCodec::Hevc) => screen.hevc,
        Some(VideoCodec::Av1) if is_10_bit(src) => screen.av1_10.unwrap_or(screen.av1),
        Some(VideoCodec::Av1) => screen.av1,
        _ => false,
    }
}

fn is_10_bit(src: &SourceFacts) -> bool {
    // HDR10/HLG/DV imply Main 10 when the container omits the depth.
    src.bit_depth
        .map_or_else(|| src.is_hdr(), |depth| depth > 8)
}

fn native_hls_first(screen: &ScreenCaps) -> bool {
    screen.native_hls && (!screen.mse || screen.prefer_native_hls)
}

fn screen_plays_hls(screen: &ScreenCaps) -> bool {
    screen.native_hls || screen.mse
}

fn handoff_player(screen: &ScreenCaps) -> &'static str {
    if screen.apple.unwrap_or_else(|| native_hls_first(screen)) {
        "Infuse"
    } else {
        "VLC"
    }
}

/// "This print plays best in Infuse" on Apple screens, VLC elsewhere.
pub fn handoff_truth(screen: &ScreenCaps) -> String {
    let player = handoff_player(screen);
    format!("This print plays best in {player}")
}

pub fn hdr_on_sdr_truth(screen: &ScreenCaps) -> String {
    let player = handoff_player(screen);
    format!("This video needs HDR output. Your browser reports an SDR display. Open in {player}")
}

/// Truth line when a browser-compatible print only needs FFmpeg on Velvet Brain.
pub fn ffmpeg_missing_truth(screen: &ScreenCaps) -> String {
    let player = handoff_player(screen);
    format!("Needs FFmpeg on Velvet Brain · Open in {player}")
}

fn mime_for(src: &SourceFacts, audio: AudioPlan) -> String {
    let video = match src.vcodec {
        Some(VideoCodec::Hevc) if is_10_bit(src) => "hvc1.2.4.L153.B0",
        Some(VideoCodec::Hevc) => "hvc1.1.6.L120.90",
        Some(VideoCodec::Av1) if is_10_bit(src) => "av01.0.08M.10",
        Some(VideoCodec::Av1) => "av01.0.08M.08",
        _ => "avc1.640028",
    };
    let audio = match audio {
        AudioPlan::None => None,
        AudioPlan::Aac { .. } => Some("mp4a.40.2"),
        AudioPlan::Copy => Some(match src.main_audio.map(|track| track.codec) {
            Some(AudioCodec::Ac3) => "ac-3",
            Some(AudioCodec::Eac3) => "ec-3",
            Some(AudioCodec::Opus) => "opus",
            Some(AudioCodec::Flac) => "flac",
            Some(AudioCodec::Mp3) => "mp4a.40.34",
            _ => "mp4a.40.2",
        }),
    };
    match audio {
        Some(a) => format!("video/mp4; codecs=\"{video},{a}\""),
        None => format!("video/mp4; codecs=\"{video}\""),
    }
}

/// Plan one print for one screen.
pub fn plan_lane(src: &SourceFacts, screen: &ScreenCaps, env: &Env, night: bool) -> LanePlan {
    let print = src.print_label();
    let plan = |lane: Lane,
                handoff_reason: Option<HandoffReason>,
                truth: String,
                mime: Option<String>| LanePlan {
        lane,
        handoff_reason,
        truth,
        print: print.clone(),
        mime,
    };

    // Dolby Vision 5 carries no HDR10 base layer: never copied, never stripped.
    if src.dv_profile == Some(5) {
        return plan(
            Lane::Sibling {
                reason: SiblingReason::DolbyVision5,
            },
            Some(HandoffReason::IncompatibleMedia),
            handoff_truth(screen),
            None,
        );
    }
    let hdr_on_sdr = src.is_hdr() && !screen.hdr_display;
    let decodable = video_decodes(src, screen);
    if !decodable && !hdr_on_sdr {
        return plan(
            Lane::Sibling {
                reason: SiblingReason::Codec,
            },
            Some(HandoffReason::IncompatibleMedia),
            handoff_truth(screen),
            None,
        );
    }
    let main_audio = src.main_audio.map(|track| track.codec);
    let audio_ok = main_audio.is_none_or(|codec| decodes(screen, codec));

    // Direct: verified seekable MP4, decodable codecs, Safari-safe HEVC tag.
    let mp4_ok = src.container == Container::Mp4
        && src.verified
        && match src.vcodec {
            Some(VideoCodec::Hevc) => src.sample_entry.is_some_and(|e| &e == b"hvc1"),
            Some(VideoCodec::Avc) => src
                .sample_entry
                .is_none_or(|e| matches!(&e, b"avc1" | b"avc3")),
            _ => true,
        }
        && src.dv_profile.is_none();
    let default_audio_index = src
        .audio_tracks
        .iter()
        .enumerate()
        .find(|(_, track)| track.is_default)
        .or_else(|| src.audio_tracks.first().map(|track| (0, track)))
        .map(|(ordinal, track)| track.stream_index.unwrap_or(ordinal));
    let wants_non_default_audio = src.audio_tracks.len() > 1
        && src
            .main_audio
            .zip(default_audio_index)
            .is_some_and(|(chosen, default)| chosen.index != default);
    let direct_audio = audio_ok
        && (!screen.mse
            || native_hls_first(screen)
            || main_audio.is_none_or(|codec| codec == AudioCodec::Aac))
        && (!wants_non_default_audio || !(env.ffmpeg && screen_plays_hls(screen)));
    let direct_night_ok = !night || !(env.ffmpeg && screen_plays_hls(screen));
    let direct = mp4_ok && direct_audio && direct_night_ok;
    let remuxable_container = matches!(src.container, Container::Mkv | Container::Mp4);
    let remux = env.ffmpeg && screen_plays_hls(screen) && remuxable_container;
    // Only blame the display if enabling HDR would make this print playable.
    if hdr_on_sdr {
        let (reason, truth) = if decodable && (direct || remux) {
            (HandoffReason::HdrOnSdr, hdr_on_sdr_truth(screen))
        } else {
            (HandoffReason::IncompatibleMedia, handoff_truth(screen))
        };
        return plan(
            Lane::Sibling {
                reason: SiblingReason::HdrOnSdr,
            },
            Some(reason),
            truth,
            None,
        );
    }
    if direct {
        let via = if env.locality == Locality::Lan {
            DirectVia::Cdn
        } else {
            DirectVia::Brain
        };
        return plan(Lane::Direct { via }, None, "Same print".into(), None);
    }

    if remux {
        let video = VideoCopy {
            tag_hvc1: src.vcodec == Some(VideoCodec::Hevc),
            strip_dv: src.dv_profile == Some(7),
        };
        let audio = match main_audio {
            None => AudioPlan::None,
            Some(AudioCodec::Ac3 | AudioCodec::Eac3)
                if audio_ok && !night && native_hls_first(screen) =>
            {
                AudioPlan::Copy
            }
            Some(AudioCodec::Aac) if !night => AudioPlan::Copy,
            Some(_) => AudioPlan::Aac { night },
        };
        let playlist = if src.container == Container::Mkv && src.cues == CuesState::Present {
            PlaylistKind::Vod
        } else {
            PlaylistKind::Event
        };
        let truth = match audio {
            AudioPlan::Aac { night: true } => "Same print · Night mix",
            AudioPlan::Aac { night: false } => "Same print · Stereo for headphones",
            AudioPlan::Copy | AudioPlan::None => "Same print",
        };
        let mime = Some(mime_for(src, audio));
        return plan(
            Lane::Remux {
                video,
                audio,
                playlist,
            },
            None,
            truth.into(),
            mime,
        );
    }
    if remuxable_container && screen_plays_hls(screen) && !env.ffmpeg {
        return plan(
            Lane::Handoff,
            Some(HandoffReason::FfmpegMissing),
            ffmpeg_missing_truth(screen),
            None,
        );
    }
    let reason = if remuxable_container && !screen_plays_hls(screen) {
        HandoffReason::BrowserUnsupported
    } else {
        HandoffReason::IncompatibleMedia
    };
    plan(Lane::Handoff, Some(reason), handoff_truth(screen), None)
}

/// Same cut: running times within 2 s and the same frame-rate family (23.976/24,
/// 25/50, 29.97/30/59.94/60), so a playhead lands on the same frame of story.
pub fn timing_sibling(active: &SourceFacts, other: &SourceFacts) -> bool {
    let (Some(a), Some(b)) = (active.duration_ms, other.duration_ms) else {
        return false;
    };
    if a.abs_diff(b) > 2_000 {
        return false;
    }
    match (fps_family(active.fps), fps_family(other.fps)) {
        (Some(x), Some(y)) => x == y,
        // An unknown rate only matches an unknown rate with a near-identical runtime.
        (None, None) => a.abs_diff(b) <= 500,
        _ => false,
    }
}

fn fps_family(fps: Option<(u32, u32)>) -> Option<u8> {
    let (num, den) = fps?;
    if den == 0 {
        return None;
    }
    let rate = f64::from(num) / f64::from(den);
    Some(match rate {
        r if (23.0..24.5).contains(&r) || (47.0..48.5).contains(&r) => 24,
        r if (24.5..25.5).contains(&r) || (49.0..50.5).contains(&r) => 25,
        r if (29.0..30.5).contains(&r) || (59.0..60.5).contains(&r) => 30,
        _ => 0,
    })
}

/// Pick the best timing sibling that plays in a browser lane (not another sibling or a
/// hand-off): the lightest file at the highest resolution the screen shows.
pub fn pick_sibling(
    active: &SourceFacts,
    candidates: &[SourceFacts],
    screen: &ScreenCaps,
    env: &Env,
) -> Option<(usize, LanePlan)> {
    let max_h = u32::from(screen.max_height.unwrap_or(1080));
    candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| timing_sibling(active, c))
        .map(|(i, c)| (i, c, plan_lane(c, screen, env, false)))
        .filter(|(_, _, p)| matches!(p.lane, Lane::Direct { .. } | Lane::Remux { .. }))
        .max_by_key(|(_, c, _)| {
            let h = c.height.unwrap_or(0);
            // Prefer the screen's own height, then lighter files.
            (
                h.min(max_h),
                std::cmp::Reverse(c.size_bytes.unwrap_or(u64::MAX)),
            )
        })
        .map(|(i, c, mut p)| {
            let label = c.print_label();
            p.truth = if label.is_empty() {
                "Lighter print".into()
            } else {
                format!("Lighter print · {label}")
            };
            p.print = label;
            (i, p)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safari() -> ScreenCaps {
        ScreenCaps {
            native_hls: true,
            hevc: true,
            hdr_display: true,
            audio_decode: vec!["aac".into(), "ac3".into(), "eac3".into()],
            containers: vec!["mp4".into(), "hls_fmp4".into()],
            max_height: Some(1170),
            ..Default::default()
        }
    }

    fn chrome_sdr() -> ScreenCaps {
        ScreenCaps {
            mse: true,
            audio_decode: vec!["aac".into(), "opus".into(), "flac".into()],
            containers: vec!["mp4".into(), "webm".into()],
            max_height: Some(1080),
            ..Default::default()
        }
    }

    fn env(locality: Locality) -> Env {
        Env {
            ffmpeg: true,
            locality,
        }
    }

    fn mkv_hevc() -> SourceFacts {
        SourceFacts {
            container: Container::Mkv,
            vcodec: Some(VideoCodec::Hevc),
            bit_depth: Some(10),
            width: Some(3840),
            height: Some(2160),
            fps: Some((24000, 1001)),
            duration_ms: Some(7_200_000),
            hdr: HdrFormat::Hdr10,
            main_audio: Some(MainAudio {
                index: 0,
                codec: AudioCodec::Eac3,
                channels: Some(6),
            }),
            cues: CuesState::Present,
            size_bytes: Some(70_000_000_000),
            verified: true,
            ..Default::default()
        }
    }

    fn mp4_avc() -> SourceFacts {
        SourceFacts {
            container: Container::Mp4,
            vcodec: Some(VideoCodec::Avc),
            bit_depth: Some(8),
            width: Some(1920),
            height: Some(1080),
            fps: Some((24000, 1001)),
            duration_ms: Some(7_200_400),
            main_audio: Some(MainAudio {
                index: 0,
                codec: AudioCodec::Aac,
                channels: Some(2),
            }),
            sample_entry: Some(*b"avc1"),
            size_bytes: Some(4_000_000_000),
            verified: true,
            ..Default::default()
        }
    }

    #[test]
    fn verified_mp4_with_decodable_codecs_plays_direct_lan_cdn_tailnet_brain() {
        let lan = plan_lane(&mp4_avc(), &chrome_sdr(), &env(Locality::Lan), false);
        assert_eq!(
            lan.lane,
            Lane::Direct {
                via: DirectVia::Cdn
            }
        );
        assert_eq!(lan.truth, "Same print");
        let tail = plan_lane(&mp4_avc(), &chrome_sdr(), &env(Locality::Tailnet), false);
        assert_eq!(
            tail.lane,
            Lane::Direct {
                via: DirectVia::Brain
            }
        );
        let remote = plan_lane(&mp4_avc(), &chrome_sdr(), &env(Locality::Remote), false);
        assert_eq!(
            remote.lane,
            Lane::Direct {
                via: DirectVia::Brain
            }
        );
        // Unverified (a guess from a name) never goes Direct.
        let guessed = SourceFacts {
            verified: false,
            ..mp4_avc()
        };
        assert!(matches!(
            plan_lane(&guessed, &chrome_sdr(), &env(Locality::Lan), false).lane,
            Lane::Remux { .. }
        ));
    }

    #[test]
    fn hevc_is_tagged_hvc1_and_hev1_mp4_is_remuxed_not_direct() {
        let hev1 = SourceFacts {
            vcodec: Some(VideoCodec::Hevc),
            sample_entry: Some(*b"hev1"),
            hdr: HdrFormat::Sdr,
            ..mp4_avc()
        };
        let plan = plan_lane(&hev1, &safari(), &env(Locality::Lan), false);
        assert!(matches!(
            plan.lane,
            Lane::Remux {
                video: VideoCopy {
                    tag_hvc1: true,
                    strip_dv: false
                },
                audio: AudioPlan::Copy,
                playlist: PlaylistKind::Event
            }
        ));
        let hvc1 = SourceFacts {
            sample_entry: Some(*b"hvc1"),
            ..hev1
        };
        assert_eq!(
            plan_lane(&hvc1, &safari(), &env(Locality::Lan), false).lane,
            Lane::Direct {
                via: DirectVia::Cdn
            }
        );
        let mkv = plan_lane(&mkv_hevc(), &safari(), &env(Locality::Tailnet), false);
        assert!(matches!(
            mkv.lane,
            Lane::Remux {
                video: VideoCopy { tag_hvc1: true, .. },
                playlist: PlaylistKind::Vod,
                ..
            }
        ));
        assert!(mkv.mime.unwrap().contains("hvc1"));
    }

    #[test]
    fn dolby_vision_7_is_stripped_8_plays_its_base_and_5_is_excluded() {
        let dv7 = SourceFacts {
            dv_profile: Some(7),
            hdr: HdrFormat::DvHdr10,
            ..mkv_hevc()
        };
        assert!(matches!(
            plan_lane(&dv7, &safari(), &env(Locality::Lan), false).lane,
            Lane::Remux {
                video: VideoCopy {
                    tag_hvc1: true,
                    strip_dv: true
                },
                ..
            }
        ));
        let dv8 = SourceFacts {
            dv_profile: Some(8),
            hdr: HdrFormat::DvHdr10,
            ..mkv_hevc()
        };
        assert!(matches!(
            plan_lane(&dv8, &safari(), &env(Locality::Lan), false).lane,
            Lane::Remux {
                video: VideoCopy {
                    tag_hvc1: true,
                    strip_dv: false
                },
                ..
            }
        ));
        let dv5 = SourceFacts {
            dv_profile: Some(5),
            hdr: HdrFormat::Dv,
            ..mkv_hevc()
        };
        let plan = plan_lane(&dv5, &safari(), &env(Locality::Lan), false);
        assert_eq!(
            plan.lane,
            Lane::Sibling {
                reason: SiblingReason::DolbyVision5
            }
        );
        assert_eq!(plan.truth, "This print plays best in Infuse");
    }

    #[test]
    fn safari_copies_ac3_eac3_chrome_gets_stereo_aac_and_night_mix_always_transcodes() {
        let safari_plan = plan_lane(&mkv_hevc(), &safari(), &env(Locality::Lan), false);
        assert!(matches!(
            safari_plan.lane,
            Lane::Remux {
                audio: AudioPlan::Copy,
                ..
            }
        ));
        assert!(safari_plan.mime.unwrap().contains("ec-3"));
        assert_eq!(safari_plan.truth, "Same print");

        let sdr_avc_eac3 = SourceFacts {
            container: Container::Mkv,
            main_audio: Some(MainAudio {
                index: 0,
                codec: AudioCodec::Eac3,
                channels: Some(6),
            }),
            ..mp4_avc()
        };
        let chrome = plan_lane(&sdr_avc_eac3, &chrome_sdr(), &env(Locality::Tailnet), false);
        assert!(matches!(
            chrome.lane,
            Lane::Remux {
                audio: AudioPlan::Aac { night: false },
                ..
            }
        ));
        assert_eq!(chrome.truth, "Same print · Stereo for headphones");
        assert!(chrome.mime.unwrap().contains("mp4a.40.2"));

        let night = plan_lane(&mkv_hevc(), &safari(), &env(Locality::Lan), true);
        assert!(matches!(
            night.lane,
            Lane::Remux {
                audio: AudioPlan::Aac { night: true },
                ..
            }
        ));
        assert_eq!(night.truth, "Same print · Night mix");
        // Night mix never plays Direct (it needs the brain's mix).
        let direct_night = plan_lane(&mp4_avc(), &chrome_sdr(), &env(Locality::Lan), true);
        assert!(matches!(
            direct_night.lane,
            Lane::Remux {
                audio: AudioPlan::Aac { night: true },
                ..
            }
        ));
    }

    #[test]
    fn chromium_hls_probe_does_not_authorize_dolby_copy_or_infuse() {
        let android = ScreenCaps {
            mse: true,
            ..safari()
        };
        assert_eq!(handoff_truth(&android), "This print plays best in VLC");
        for codec in [AudioCodec::Ac3, AudioCodec::Eac3, AudioCodec::Opus] {
            let source = SourceFacts {
                main_audio: Some(MainAudio {
                    index: 1,
                    codec,
                    channels: Some(6),
                }),
                ..mp4_avc()
            };
            let plan = plan_lane(&source, &android, &env(Locality::Remote), false);
            assert!(matches!(
                plan.lane,
                Lane::Remux {
                    audio: AudioPlan::Aac { night: false },
                    ..
                }
            ));
            assert_eq!(
                plan.mime.as_deref(),
                Some(r#"video/mp4; codecs="avc1.640028,mp4a.40.2""#)
            );
        }
        let safari_with_mse = ScreenCaps {
            prefer_native_hls: true,
            apple: Some(true),
            ..android
        };
        assert_eq!(
            handoff_truth(&safari_with_mse),
            "This print plays best in Infuse"
        );
        assert!(matches!(
            plan_lane(&mkv_hevc(), &safari_with_mse, &env(Locality::Remote), false).lane,
            Lane::Remux {
                audio: AudioPlan::Copy,
                ..
            }
        ));
    }

    #[test]
    fn mime_and_decode_gate_match_the_probed_bit_depth() {
        for (codec, depth, codec_string) in [
            (VideoCodec::Hevc, 8, "hvc1.1.6.L120.90"),
            (VideoCodec::Hevc, 10, "hvc1.2.4.L153.B0"),
            (VideoCodec::Av1, 8, "av01.0.08M.08"),
            (VideoCodec::Av1, 10, "av01.0.08M.10"),
        ] {
            let src = SourceFacts {
                container: Container::Mkv,
                vcodec: Some(codec),
                bit_depth: Some(depth),
                ..mp4_avc()
            };
            let ten_only = ScreenCaps {
                hevc_10: Some(true),
                av1_10: Some(true),
                ..chrome_sdr()
            };
            let eight_only = ScreenCaps {
                hevc: true,
                av1: true,
                hevc_10: Some(false),
                av1_10: Some(false),
                ..chrome_sdr()
            };
            let (supports, lacks) = if depth == 10 {
                (ten_only, eight_only)
            } else {
                (eight_only, ten_only)
            };
            assert_eq!(
                plan_lane(&src, &supports, &env(Locality::Remote), false).mime,
                Some(format!(r#"video/mp4; codecs="{codec_string},mp4a.40.2""#))
            );
            assert_eq!(
                plan_lane(&src, &lacks, &env(Locality::Remote), false).lane,
                Lane::Sibling {
                    reason: SiblingReason::Codec
                }
            );
        }
    }

    #[test]
    fn hdr_output_is_the_only_missing_capability() {
        let screen = ScreenCaps {
            hevc: true,
            hevc_10: Some(true),
            ..chrome_sdr()
        };
        let src = mkv_hevc();
        let env = env(Locality::Lan);
        let blocked = plan_lane(&src, &screen, &env, false);
        assert_eq!(blocked.handoff_reason, Some(HandoffReason::HdrOnSdr));
        let no_decoder = plan_lane(&src, &chrome_sdr(), &env, false);
        assert_eq!(
            no_decoder.handoff_reason,
            Some(HandoffReason::IncompatibleMedia)
        );
        let no_ffmpeg = Env {
            ffmpeg: false,
            ..env
        };
        assert_eq!(
            plan_lane(&src, &screen, &no_ffmpeg, false).handoff_reason,
            Some(HandoffReason::IncompatibleMedia)
        );
        assert_eq!(
            blocked.truth,
            "This video needs HDR output. Your browser reports an SDR display. Open in VLC"
        );
        let hdr = ScreenCaps {
            hdr_display: true,
            ..screen
        };
        let playable = plan_lane(&src, &hdr, &env, false);
        assert!(matches!(playable.lane, Lane::Remux { .. }));
        assert_eq!(playable.handoff_reason, None);
    }

    #[test]
    fn hdr_on_an_sdr_laptop_or_missing_codec_asks_for_a_timing_sibling() {
        let plan = plan_lane(&mkv_hevc(), &chrome_sdr(), &env(Locality::Lan), false);
        assert_eq!(
            plan.lane,
            Lane::Sibling {
                reason: SiblingReason::HdrOnSdr
            }
        );
        let sdr_hevc = SourceFacts {
            hdr: HdrFormat::Sdr,
            ..mkv_hevc()
        };
        assert_eq!(
            plan_lane(&sdr_hevc, &chrome_sdr(), &env(Locality::Lan), false).lane,
            Lane::Sibling {
                reason: SiblingReason::Codec
            }
        );
        let hi10p = SourceFacts {
            bit_depth: Some(10),
            ..mp4_avc()
        };
        assert_eq!(
            plan_lane(&hi10p, &chrome_sdr(), &env(Locality::Lan), false).lane,
            Lane::Sibling {
                reason: SiblingReason::Codec
            }
        );

        // A 1080p SDR print 0.4 s longer at the same rate is a sibling; a 25 fps PAL print
        // or a different cut (+3 min) is not.
        let candidates = vec![
            SourceFacts {
                duration_ms: Some(7_380_000),
                ..mp4_avc()
            },
            SourceFacts {
                fps: Some((25, 1)),
                ..mp4_avc()
            },
            mp4_avc(),
        ];
        let (idx, sibling) =
            pick_sibling(&mkv_hevc(), &candidates, &chrome_sdr(), &env(Locality::Lan)).unwrap();
        assert_eq!(idx, 2);
        assert_eq!(sibling.truth, "Lighter print · 1080p");
        assert!(
            pick_sibling(
                &mkv_hevc(),
                &candidates[..2],
                &chrome_sdr(),
                &env(Locality::Lan)
            )
            .is_none()
        );
    }

    #[test]
    fn without_ffmpeg_or_hls_the_viewer_is_offered_an_external_player_with_exact_reason() {
        let no_ffmpeg = Env {
            ffmpeg: false,
            locality: Locality::Lan,
        };
        let plan = plan_lane(&mkv_hevc(), &safari(), &no_ffmpeg, false);
        assert_eq!(plan.lane, Lane::Handoff);
        assert_eq!(plan.handoff_reason, Some(HandoffReason::FfmpegMissing));
        assert_eq!(plan.truth, "Needs FFmpeg on Velvet Brain · Open in Infuse");

        let sdr_avc_mkv = SourceFacts {
            container: Container::Mkv,
            ..mp4_avc()
        };
        let chrome_no_ffmpeg = plan_lane(&sdr_avc_mkv, &chrome_sdr(), &no_ffmpeg, false);
        assert_eq!(chrome_no_ffmpeg.lane, Lane::Handoff);
        assert_eq!(
            chrome_no_ffmpeg.handoff_reason,
            Some(HandoffReason::FfmpegMissing)
        );
        assert_eq!(
            chrome_no_ffmpeg.truth,
            "Needs FFmpeg on Velvet Brain · Open in VLC"
        );

        // Compatible MP4 still plays direct even without FFmpeg (including when night_mix is requested).
        let mp4_direct = plan_lane(&mp4_avc(), &chrome_sdr(), &no_ffmpeg, false);
        assert!(matches!(mp4_direct.lane, Lane::Direct { .. }));
        assert_eq!(mp4_direct.handoff_reason, None);
        let mp4_direct_night = plan_lane(&mp4_avc(), &chrome_sdr(), &no_ffmpeg, true);
        assert!(matches!(mp4_direct_night.lane, Lane::Direct { .. }));
        assert_eq!(mp4_direct_night.handoff_reason, None);

        // Codec/HDR incompatibilities still blame the print, not missing FFmpeg.
        let hdr_on_sdr = plan_lane(&mkv_hevc(), &chrome_sdr(), &no_ffmpeg, false);
        assert_eq!(
            hdr_on_sdr.lane,
            Lane::Sibling {
                reason: SiblingReason::HdrOnSdr
            }
        );
        assert_eq!(
            hdr_on_sdr.handoff_reason,
            Some(HandoffReason::IncompatibleMedia)
        );
        assert_eq!(hdr_on_sdr.truth, "This print plays best in VLC");

        // Non-remuxable containers (e.g. AVI) blame the media even when FFmpeg is absent.
        let avi = SourceFacts {
            container: Container::Avi,
            ..mp4_avc()
        };
        let avi_plan = plan_lane(&avi, &chrome_sdr(), &no_ffmpeg, false);
        assert_eq!(avi_plan.lane, Lane::Handoff);
        assert_eq!(
            avi_plan.handoff_reason,
            Some(HandoffReason::IncompatibleMedia)
        );
        assert_eq!(avi_plan.truth, "This print plays best in VLC");

        // A browser without MSE or native HLS gets BrowserUnsupported even when FFmpeg is absent.
        let no_hls = ScreenCaps {
            mse: false,
            ..chrome_sdr()
        };
        let no_hls_plan = plan_lane(&sdr_avc_mkv, &no_hls, &no_ffmpeg, false);
        assert_eq!(no_hls_plan.lane, Lane::Handoff);
        assert_eq!(
            no_hls_plan.handoff_reason,
            Some(HandoffReason::BrowserUnsupported)
        );
        assert_eq!(no_hls_plan.truth, "This print plays best in VLC");

        let plan = plan_lane(&sdr_avc_mkv, &no_hls, &env(Locality::Lan), false);
        assert_eq!(plan.lane, Lane::Handoff);
        assert_eq!(plan.handoff_reason, Some(HandoffReason::BrowserUnsupported));
        assert_eq!(plan.truth, "This print plays best in VLC");
        for lane in [plan.lane, Lane::Unavailable] {
            let _ = lane.wire();
        }
        // No viewer copy ever names internal pipeline machinery.
        for truth in [
            plan.truth,
            chrome_no_ffmpeg.truth,
            plan_lane(&mkv_hevc(), &safari(), &env(Locality::Lan), true).truth,
        ] {
            for jargon in ["Remux", "HLS", "remux", "hls", "transcode", "demux"] {
                assert!(!truth.contains(jargon), "{truth}");
            }
        }
    }

    #[test]
    fn from_container_preserves_ffmpeg_audio_ordinal_past_disabled_tracks() {
        let mut facts = ContainerFacts {
            container: Container::Mkv,
            ..Default::default()
        };
        facts
            .audio_tracks
            .push(crate::preflight::model::AudioTrack {
                track_idx: 3,
                stream_index: Some(1), // track 0 was disabled in Matroska
                codec: AudioCodec::Aac,
                channels: Some(2),
                lang: Some("eng".into()),
                title: None,
                is_default: true,
                is_commentary: false,
            });
        let src = SourceFacts::from_container(&facts, None);
        assert_eq!(src.main_audio.map(|a| a.index), Some(1));
    }

    fn audio_track(
        lang: Option<&str>,
        codec: AudioCodec,
        channels: u8,
        default: bool,
    ) -> AudioTrack {
        AudioTrack {
            track_idx: 0,
            stream_index: None,
            codec,
            channels: Some(channels),
            lang: lang.map(str::to_string),
            title: None,
            is_default: default,
            is_commentary: false,
        }
    }

    #[test]
    fn byte_probe_does_not_imply_a_complete_language_inventory() {
        use crate::preflight::{SubCodec, TrackLanguages, VerifiedLanguage};
        use velvet_proto::MediaKind;
        use velvet_ranker::AudioMode;

        let langs = TrackLanguages {
            audio: Some("fr".into()),
            subtitle: "en".into(),
            original: None,
        };
        let mut facts = ContainerFacts {
            audio_tracks: vec![audio_track(Some("eng"), AudioCodec::Aac, 2, true)],
            sub_tracks: vec![SubTrack {
                track_idx: 2,
                codec: SubCodec::Srt,
                lang: None,
                title: None,
                is_default: false,
                is_forced: false,
                is_sdh: false,
            }],
            ..Default::default()
        };
        let conflicts = |facts: &ContainerFacts| {
            let source = SourceFacts::from_container(facts, None);
            let (tracks, target) = VerifiedLanguage::from_probe(
                &source.audio_tracks,
                &source.sub_tracks,
                source.tracks_complete,
                &langs,
                MediaKind::Movie,
            );
            tracks.conflicts(&langs, AudioMode::Original, target, (true, true), false)
        };
        assert!(!conflicts(&facts));
        facts.tracks_complete = true;
        assert!(conflicts(&facts), "the subtitle cannot supply French audio");
        facts.audio_tracks[0].lang = Some("fra".into());
        assert!(!conflicts(&facts), "the subtitle might be English");
        facts.sub_tracks[0].is_forced = true;
        assert!(conflicts(&facts), "forced signs cannot supply dialogue");
    }

    #[test]
    fn catch_audio_respects_the_tv_then_the_titles_language_priority() {
        let mut facts = ContainerFacts {
            container: Container::Mkv,
            audio_tracks: vec![
                audio_track(Some("ita"), AudioCodec::Ac3, 6, true),
                audio_track(Some("eng"), AudioCodec::Ac3, 6, false),
                audio_track(Some("jpn"), AudioCodec::Opus, 6, false),
            ],
            ..Default::default()
        };
        let selected = |facts: &ContainerFacts, label, anime| {
            SourceFacts::from_container_with_hints(facts, None, label, anime)
                .main_audio
                .unwrap()
                .index
        };
        assert_eq!(selected(&facts, Some("English · AC-3 5.1"), false), 1);
        assert_eq!(selected(&facts, None, false), 1);
        assert_eq!(selected(&facts, Some("French · AAC"), false), 1);
        assert_eq!(selected(&facts, None, true), 2);
        assert_eq!(selected(&facts, Some("English · AC-3 5.1"), true), 1);
        assert_eq!(selected(&facts, Some("Italian · AC-3 5.1"), false), 0);
        assert_eq!(
            SourceFacts::from_container(&facts, None).watch_audio_tracks()[2].label,
            "Japanese · Opus 5.1"
        );
        facts.audio_tracks.pop();
        assert_eq!(selected(&facts, None, true), 1);
        facts.audio_tracks[1].is_commentary = true;
        assert_eq!(selected(&facts, Some("English · AC-3 5.1"), true), 0);
        facts.audio_tracks[0].is_commentary = true;
        assert_eq!(
            selected(&facts, None, false),
            0,
            "a commentary-only print still has audio"
        );
    }

    #[test]
    fn matching_tv_language_uses_codec_channels_default_and_track_order() {
        let mut facts = ContainerFacts {
            audio_tracks: vec![
                audio_track(Some("en-US"), AudioCodec::Aac, 2, true),
                audio_track(Some("eng"), AudioCodec::Ac3, 2, false),
                audio_track(Some("en"), AudioCodec::Ac3, 6, false),
                audio_track(Some("en"), AudioCodec::Ac3, 6, false),
                audio_track(Some("en"), AudioCodec::Ac3, 6, true),
            ],
            ..Default::default()
        };
        let selected = |facts: &ContainerFacts, label| {
            SourceFacts::from_container_with_hints(facts, None, Some(label), false)
                .main_audio
                .unwrap()
                .index
        };
        assert_eq!(selected(&facts, "English · AC-3 5.1"), 4);
        assert_eq!(selected(&facts, "eng · AC-3 2.0"), 1);
        assert_eq!(selected(&facts, "English · AAC Stereo"), 0);
        facts.audio_tracks[4].is_default = false;
        assert_eq!(selected(&facts, "English · AC-3 5.1"), 2);
    }

    #[test]
    fn audio_catalog_uses_ffmpeg_ordinals_and_viewer_labels() {
        let mut commentary = audio_track(Some("eng"), AudioCodec::Ac3, 6, true);
        commentary.stream_index = Some(0);
        commentary.is_commentary = true;
        let mut italian = audio_track(Some("ita"), AudioCodec::Ac3, 6, false);
        italian.stream_index = Some(5);
        let facts = ContainerFacts {
            audio_tracks: vec![
                commentary,
                audio_track(None, AudioCodec::Aac, 2, false),
                italian,
            ],
            ..Default::default()
        };
        let tracks = SourceFacts::from_container(&facts, None).watch_audio_tracks();
        assert_eq!(
            tracks.iter().map(|t| t.index).collect::<Vec<_>>(),
            [0, 1, 5]
        );
        assert_eq!(
            tracks.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(),
            [
                "English · Commentary",
                "Track 2 · AAC Stereo",
                "Italian · AC-3 5.1"
            ]
        );
        assert_eq!(tracks[0].lang.as_deref(), Some("en"));
        assert_eq!(tracks[2].codec.as_deref(), Some("ac3"));
    }

    #[test]
    fn non_anime_foreign_film_prefers_original_language_over_english_default_track() {
        // Dual-audio Japanese movie (e.g. Princess Mononoke, MediaKind::Movie): English is marked
        // default as track 0, Japanese is track 1. Original-language preference must pick Japanese
        // unless the user explicitly requested English or caught an English TV track.
        let facts = ContainerFacts {
            container: Container::Mkv,
            audio_tracks: vec![
                audio_track(Some("eng"), AudioCodec::Ac3, 6, true),
                audio_track(Some("jpn"), AudioCodec::Dts, 6, false),
            ],
            ..Default::default()
        };
        let pick = |tv_label, is_anime, pref_lang| {
            SourceFacts::from_container_with_audio_hints(
                &facts, None, tv_label, is_anime, pref_lang,
            )
            .main_audio
            .unwrap()
            .index
        };
        assert_eq!(
            pick(None, false, Some("ja")),
            1,
            "Japanese original_language beats English default"
        );
        assert_eq!(
            pick(None, false, Some("en")),
            0,
            "explicit English preference picks English"
        );
        assert_eq!(
            pick(Some("English · AC-3 5.1"), false, Some("ja")),
            0,
            "active TV track wins on catch"
        );
        assert_eq!(
            pick(None, true, Some("en")),
            0,
            "explicit English dub preference overrides anime default"
        );
    }
}
