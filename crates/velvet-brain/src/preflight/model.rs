//! Shared, dependency-free types for the byte-truth parsers.
//!
//! The parsers (`mkv`, `mp4`, `codec`) are pure functions over [`SparseBytes`]: a few
//! fetched windows of a remote file. They either finish with [`ContainerFacts`] or ask the
//! async driver for more windows ([`Step::Need`] or [`Step::NeedMany`]). Re-running a
//! parser over a handful of KiB costs microseconds, so the driver re-parses after each batch.

/// Fetched windows of one remote file, keyed by absolute byte offset.
#[derive(Debug, Clone, Default)]
pub struct SparseBytes {
    windows: Vec<(u64, Vec<u8>)>,
    /// Total file size from `Content-Range` (or `Content-Length` on a full 200 reply).
    pub total_size: Option<u64>,
}

impl SparseBytes {
    pub fn new(total_size: Option<u64>) -> Self {
        Self {
            windows: Vec::new(),
            total_size,
        }
    }

    /// Add a fetched window. Overlapping and adjacent windows are merged, so a
    /// structure that straddles two fetches is still readable as one slice.
    pub fn insert(&mut self, offset: u64, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let mut start = offset;
        let mut merged = bytes;
        let mut kept = Vec::with_capacity(self.windows.len() + 1);
        for (w_start, w_bytes) in std::mem::take(&mut self.windows) {
            let w_end = w_start + w_bytes.len() as u64;
            let end = start + merged.len() as u64;
            if w_end < start || w_start > end {
                kept.push((w_start, w_bytes));
                continue;
            }
            // Union of [start, end) and [w_start, w_end); new bytes win on overlap.
            let union_start = start.min(w_start);
            let union_end = end.max(w_end);
            let mut union = vec![0u8; (union_end - union_start) as usize];
            union[(w_start - union_start) as usize..(w_end - union_start) as usize]
                .copy_from_slice(&w_bytes);
            union[(start - union_start) as usize..(end - union_start) as usize]
                .copy_from_slice(&merged);
            start = union_start;
            merged = union;
        }
        let at = kept.partition_point(|(w_start, _)| *w_start < start);
        kept.insert(at, (start, merged));
        self.windows = kept;
    }

    /// Total bytes held across all windows.
    pub fn buffered_bytes(&self) -> u64 {
        self.windows
            .iter()
            .map(|(_, bytes)| bytes.len() as u64)
            .sum()
    }

    /// Contiguous bytes `[offset, offset + len)` when one window covers them.
    pub fn get(&self, offset: u64, len: usize) -> Option<&[u8]> {
        let end = offset.checked_add(len as u64)?;
        self.windows.iter().find_map(|(start, bytes)| {
            let window_end = start + bytes.len() as u64;
            (*start <= offset && end <= window_end).then(|| {
                let from = (offset - start) as usize;
                &bytes[from..from + len]
            })
        })
    }

    /// The longest contiguous run available starting at `offset` (possibly empty).
    pub fn available_from(&self, offset: u64) -> &[u8] {
        self.windows
            .iter()
            .filter(|(start, bytes)| *start <= offset && offset < start + bytes.len() as u64)
            .map(|(start, bytes)| &bytes[(offset - start) as usize..])
            .max_by_key(|run| run.len())
            .unwrap_or(&[])
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// Bytes `[0, n)` when the first window covers them (the OpenSubtitles head).
    pub fn head(&self, n: usize) -> Option<&[u8]> {
        self.get(0, n)
    }
}

/// A byte range expressed as `(offset, length)`.
pub(super) type Window = (u64, u64);

/// One parser step.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Done(ContainerFacts),
    /// Fetch `[offset, offset + len)` (the driver may round `len` up) and parse again.
    Need {
        offset: u64,
        len: u64,
    },
    /// Independent windows. The driver may widen MP4 needs, but not MKV needs.
    NeedMany(Vec<Window>),
    /// Not this container, or bytes the parser refuses to trust.
    Fail(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Container {
    Mkv,
    Mp4,
    Ts,
    Avi,
    #[default]
    Unknown,
}

impl Container {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
            Self::Ts => "ts",
            Self::Avi => "avi",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "mkv" => Self::Mkv,
            "mp4" => Self::Mp4,
            "ts" => Self::Ts,
            "avi" => Self::Avi,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Hevc,
    Avc,
    Av1,
    Vp9,
    Mpeg2,
    Vc1,
}

impl VideoCodec {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hevc => "hevc",
            Self::Avc => "avc",
            Self::Av1 => "av1",
            Self::Vp9 => "vp9",
            Self::Mpeg2 => "mpeg2",
            Self::Vc1 => "vc1",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "hevc" => Self::Hevc,
            "avc" => Self::Avc,
            "av1" => Self::Av1,
            "vp9" => Self::Vp9,
            "mpeg2" => Self::Mpeg2,
            "vc1" => Self::Vc1,
            _ => return None,
        })
    }
}

/// Dynamic range of the main video track, decided from every evidence source the
/// container offers (Matroska `Colour`/MP4 `colr`, the codec configuration record's SPS
/// VUI, and Dolby Vision configuration records).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HdrFormat {
    #[default]
    Sdr,
    Hlg,
    Hdr10,
    Hdr10Plus,
    /// Dolby Vision without an HDR10-compatible base layer (profile 5, 8.2, 8.4, or
    /// an unknown compatibility id).
    Dv,
    /// Dolby Vision over an HDR10-compatible base layer (8.1, or profile 7 with
    /// compatibility id 6).
    DvHdr10,
}

impl HdrFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sdr => "sdr",
            Self::Hlg => "hlg",
            Self::Hdr10 => "hdr10",
            Self::Hdr10Plus => "hdr10_plus",
            Self::Dv => "dv",
            Self::DvHdr10 => "dv_hdr10",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "sdr" => Self::Sdr,
            "hlg" => Self::Hlg,
            "hdr10" => Self::Hdr10,
            "hdr10_plus" => Self::Hdr10Plus,
            "dv" => Self::Dv,
            "dv_hdr10" => Self::DvHdr10,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Aac,
    Ac3,
    Eac3,
    Dts,
    DtsHd,
    TrueHd,
    Pcm,
    Flac,
    Opus,
    Mp3,
    Vorbis,
    Other,
}

impl AudioCodec {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Dts => "dts",
            Self::DtsHd => "dts_hd",
            Self::TrueHd => "truehd",
            Self::Pcm => "pcm",
            Self::Flac => "flac",
            Self::Opus => "opus",
            Self::Mp3 => "mp3",
            Self::Vorbis => "vorbis",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "aac" => Self::Aac,
            "ac3" => Self::Ac3,
            "eac3" => Self::Eac3,
            "dts" => Self::Dts,
            "dts_hd" => Self::DtsHd,
            "truehd" => Self::TrueHd,
            "pcm" => Self::Pcm,
            "flac" => Self::Flac,
            "opus" => Self::Opus,
            "mp3" => Self::Mp3,
            "vorbis" => Self::Vorbis,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubCodec {
    Ass,
    Srt,
    Pgs,
    Vobsub,
    Webvtt,
    Ttml,
    Tx3g,
    Other,
}

impl SubCodec {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ass => "ass",
            Self::Srt => "srt",
            Self::Pgs => "pgs",
            Self::Vobsub => "vobsub",
            Self::Webvtt => "webvtt",
            Self::Ttml => "ttml",
            Self::Tx3g => "tx3g",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "ass" => Self::Ass,
            "srt" => Self::Srt,
            "pgs" => Self::Pgs,
            "vobsub" => Self::Vobsub,
            "webvtt" => Self::Webvtt,
            "ttml" => Self::Ttml,
            "tx3g" => Self::Tx3g,
            _ => Self::Other,
        }
    }
}

/// Matroska `Cues` presence. Only a verified absence can veto a print.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CuesState {
    Present,
    /// A complete `SeekHead` exists and lists no `Cues`.
    Absent,
    #[default]
    Unknown,
}

impl CuesState {
    /// `release_facts.has_cues`: 1 present, 0 verified absent, -1 unknown.
    pub const fn as_db(self) -> i64 {
        match self {
            Self::Present => 1,
            Self::Absent => 0,
            Self::Unknown => -1,
        }
    }

    pub const fn from_db(raw: i64) -> Self {
        match raw {
            1 => Self::Present,
            0 => Self::Absent,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioTrack {
    /// Container track number (Matroska `TrackNumber`, MP4 `track_ID`).
    pub track_idx: u32,
    /// Zero-based audio stream ordinal across ALL container audio tracks (including disabled
    /// tracks), matching FFmpeg's `0:a:<index>` stream specifier.
    pub stream_index: Option<usize>,
    pub codec: AudioCodec,
    pub channels: Option<u8>,
    /// BCP-47 `LanguageIETF` when present, otherwise the ISO 639-2 `Language`.
    /// `None` when both are absent or `und`: undetermined, never assumed English
    /// (anime files routinely omit `Language` on Japanese tracks).
    pub lang: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    /// `FlagCommentary`, or a title naming a commentary.
    pub is_commentary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubTrack {
    pub track_idx: u32,
    pub codec: SubCodec,
    pub lang: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    /// `FlagForced`, or a title naming forced, signs or songs.
    pub is_forced: bool,
    /// `FlagHearingImpaired`, or a title naming SDH/CC/hearing impaired.
    pub is_sdh: bool,
}

/// Everything a probe learned about one file. Field meanings match `release_facts`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerFacts {
    pub container: Container,
    pub duration_ms: Option<u64>,
    pub vcodec: Option<VideoCodec>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bit_depth: Option<u8>,
    pub fps_num: Option<u32>,
    pub fps_den: Option<u32>,
    pub hdr: HdrFormat,
    pub dv_profile: Option<u8>,
    pub dv_bl_compat: Option<u8>,
    pub dv_has_el: bool,
    pub cues: CuesState,
    pub has_font_attachments: bool,
    pub attachment_bytes: u64,
    pub has_ordered_chapters: bool,
    pub size_bytes: Option<u64>,
    pub audio_tracks: Vec<AudioTrack>,
    pub sub_tracks: Vec<SubTrack>,
    /// Some colour evidence was found (Matroska `Colour`/MP4 `colr` transfer, an SPS
    /// VUI colour description, or a Dolby Vision configuration record). Without it,
    /// `hdr == Sdr` means "unknown", never "verified SDR".
    pub hdr_evidence: bool,
    /// Every track entry was read. Track-absence decisions (no target subtitle, no
    /// target dub) require this.
    pub tracks_complete: bool,
    /// Matroska `StereoMode` (0x53B8) > 0 on the main video track: a 3D print.
    pub stereo_3d: bool,
    /// MP4 only: the main video track's sample entry (`hvc1`, `hev1`, `avc1`…). Apple
    /// players take HEVC in MP4 only as `hvc1`, so the Watch Here direct lane needs it.
    pub video_sample_entry: Option<[u8; 4]>,
}
