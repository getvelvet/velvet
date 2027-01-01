//! Scalar kernel. Verified facts replace individual name hints before the
//! shared feasibility, quality and provenance rules run.
use super::*;
use crate::codes::*;

struct Picture {
    r: KernelRelease,
    needs_fel: bool,
    inferred: bool,
    compat: u32,
}

impl Picture {
    fn apply(&mut self, t: &ContainerTruth) {
        let r = &mut self.r;
        if t.height != 0 {
            r.height = t.height;
        }
        if let Some(codec) = t.vcodec {
            r.codec = codec.kernel_code();
        }
        if t.bit_depth != 0 {
            r.bit_depth = t.bit_depth;
        }
        let hdr = match t.hdr {
            Some(TruthHdr::Sdr) => SDR,
            Some(TruthHdr::Hlg) => HLG,
            Some(TruthHdr::Hdr10) => HDR10,
            Some(TruthHdr::Hdr10Plus) => HDR10_PLUS,
            Some(TruthHdr::Dv) => DV,
            Some(TruthHdr::DvHdr10) => DV_HDR10,
            None => 0,
        };
        if let Some(profile) = t.dv_profile {
            // A missing enhancement layer is definitive. Its presence alone
            // cannot distinguish MEL from FEL, so preserve the named layer.
            r.hdr = if hdr != 0 {
                hdr
            } else if matches!((profile, t.dv_bl_compat), (8, Some(1)) | (7, Some(6))) {
                // The record itself proves an HDR10 base layer.
                DV_HDR10
            } else if r.hdr & DV != 0 {
                r.hdr
            } else {
                DV
            };
            r.dv_profile = match profile {
                5 | 8 => profile,
                7 if !t.dv_has_el => MEL,
                7 if matches!(r.dv_profile, MEL | FEL) => r.dv_profile,
                7 => PROFILE_7,
                _ => 0,
            };
            self.needs_fel = t.dv_has_el && r.dv_profile != MEL;
            self.inferred = false;
            self.compat = match t.dv_bl_compat {
                Some(1 | 6) => 1,
                Some(2) => 2,
                Some(4) => 3,
                _ => 0,
            };
        } else if hdr == SDR || hdr & (HDR10 | HDR10_PLUS | HLG) != 0 {
            r.hdr = if (hdr | r.hdr) & HDR10_PLUS != 0 && !matches!(hdr, HLG | SDR) {
                HDR10_PLUS
            } else {
                hdr
            };
            r.dv_profile = 0;
            self.needs_fel = false;
            self.inferred = false;
        }
    }

    fn fit(&self, c: &DeviceCaps) -> u64 {
        let hdr = self.r.hdr;
        let pq = hdr & (HDR10 | HDR10_PLUS) != 0 && self.r.dv_profile != PROFILE_5;
        if hdr & DV != 0 {
            if !c.supports_dolby_vision {
                return if pq && c.supports_hdr10 { 5 } else { 0 };
            }
            if (!self.needs_fel && !self.inferred) || c.supports_dv_fel {
                return 7;
            }
            if pq && c.supports_hdr10 {
                return 4;
            }
            if self.inferred && c.supports_hdr10 {
                return 3;
            }
            return 0;
        }
        if pq {
            if !c.supports_hdr10 {
                return 1;
            }
            return if hdr == HDR10_PLUS { 6 } else { 5 };
        }
        let display = c.supports_dolby_vision || c.supports_hdr10;
        if (hdr == HLG) == display { 3 } else { 2 }
    }
}

fn subtitle_fit(tags: u16, mode: AudioMode, truth: Option<&ContainerTruth>) -> u64 {
    use AudioMode::*;
    if let Some(t) = truth.filter(|t| t.tracks_complete || t.has_target_audio || t.has_target_sub) {
        return match mode {
            Dub if t.has_target_audio => 6 + u64::from(t.has_signs_songs),
            Dub if t.has_target_sub => 2,
            DualPreferred if t.has_dual_audio => 6 + u64::from(t.has_target_sub),
            DualPreferred if t.has_target_audio => 5,
            DualPreferred if t.has_target_sub => 4,
            Original | Sub if t.has_target_sub && t.has_styled_sub => {
                6 + u64::from(t.has_signs_songs)
            }
            Original | Sub if t.has_target_sub => 5,
            Original | Sub if t.has_target_audio => 2,
            _ => 0,
        };
    }
    if tags & TAG_RAW != 0 {
        return 0;
    }
    match mode {
        Dub if tags & (TAG_DUB | TAG_DUAL_AUDIO) != 0 => 5,
        Dub if tags & TAG_MULTI_SUB != 0 => 2,
        DualPreferred if tags & TAG_DUAL_AUDIO != 0 => 5,
        DualPreferred if tags & TAG_DUB != 0 => 4,
        Original | Sub if tags & (TAG_MULTI_SUB | TAG_DUAL_AUDIO) != 0 => 4,
        _ => 3,
    }
}

// Dividing bytes by 1250 first preserves all integer percentage thresholds
// and keeps even 116 * u32::MAX * u16::MAX inside u64.
fn link_fit(
    mut bytes: u64,
    bitrate: u16,
    room: &RoomPrefs,
    s: &CandidateSignals,
    veto: &mut u32,
) -> u64 {
    let mut seconds = room.duration_secs;
    let mut duration_trusted = room.duration_trusted && seconds != 0;
    let mut size_trusted = s.size_trusted;
    if let Some(t) = s.truth.as_ref().filter(|t| t.verified_size_bytes != 0) {
        bytes = t.verified_size_bytes;
        size_trusted = true;
        if t.verified_duration_secs != 0 {
            seconds = t.verified_duration_secs;
            duration_trusted = true;
        }
    }
    let trusted = size_trusted && duration_trusted;
    if bytes == 0 || bitrate == 0 || (room.domain == Domain::Anime && !trusted) {
        return 6;
    }
    if seconds == 0 {
        seconds = MOVIE_DEFAULT_DURATION_SECS;
    }
    let unit = u64::from(seconds) * u64::from(bitrate);
    let blocks = bytes / 1250;
    if trusted && blocks >= unit * 116 {
        *veto |= VETO_OVER_LINK;
    }
    if blocks < unit * 8 {
        return 7;
    }
    if blocks < unit * 15 {
        return 8;
    }
    match blocks / unit {
        pct @ 0..=60 => 7 + pct * 8 / 60,
        61..=85 => 15,
        pct @ 86..=100 => 15 - (pct - 85) / 3,
        101..=115 => 2,
        _ => 1,
    }
}

fn anime_bits(r: &KernelRelease, sub: u64, audio: u32) -> u64 {
    let anti = if r.tags & TAG_UPSCALE != 0 {
        1
    } else if r.height == 2160 && r.source != REMUX && r.hdr & (HDR10 | HDR10_PLUS | DV) == 0 {
        2
    } else {
        3
    };
    let source = if r.tags & TAG_HARDSUB != 0 {
        0
    } else if r.tags & TAG_HDTV != 0 {
        1
    } else if r.tags & TAG_MINI != 0 {
        2
    } else if matches!(r.source, BLURAY | REMUX) {
        5
    } else if matches!(r.source, WEBDL | WEBRIP) {
        4
    } else {
        3
    };
    let res = match r.height {
        2160 | 1440 | 1080 => 3,
        720 => 2,
        480 => 0,
        _ => 1,
    };
    let revision = u64::from(r.revision.saturating_sub(1).min(3));
    (anti << 14)
        | (source << 11)
        | (res << 9)
        | (sub << 6)
        | (u64::from(audio >> 11) << 4)
        | (revision << 2)
}

fn movie_bits(
    r: &KernelRelease,
    hdr: u64,
    audio: u32,
    link: u64,
    suspect: bool,
    over: bool,
) -> u64 {
    let source = match r.source {
        REMUX => 5,
        BLURAY | WEBDL => 4,
        WEBRIP => 3,
        _ if r.tags & TAG_HDTV != 0 => 1,
        _ => 2,
    };
    let up = suspect || r.tags & TAG_UPSCALE != 0;
    let height = if over {
        0
    } else if up {
        2
    } else {
        match r.height {
            2160 => 6,
            1440 => 5,
            1080 => 4,
            720 => 3,
            576 | 480 => 2,
            _ => 1,
        }
    };
    let range = if up { 0 } else { hdr };
    (height << 13) | (range << 10) | (u64::from((audio >> 8) & 7) << 7) | (source << 4) | link
}

fn picture_why(pic: &Picture) -> u32 {
    let r = &pic.r;
    let resolution = match r.height {
        480 => 1,
        576 => 2,
        720 => 3,
        1080 => 4,
        2160 => 5,
        1440 => 6,
        _ => 0,
    };
    let hdr = match r.hdr {
        HLG => 1,
        HDR10 => 2,
        HDR10_PLUS => 3,
        DV => 4,
        DV_HDR10 => 5,
        _ => 0,
    };
    let source = match r.source {
        BLURAY..=REMUX => u32::from(r.source),
        _ if r.tags & TAG_HDTV != 0 => 5,
        _ => 0,
    };
    let mut why =
        (resolution << 1) | (hdr << 4) | (source << 18) | (u32::from(r.bit_depth >= 10) << 25);
    if r.hdr & DV != 0 {
        let profile = match r.dv_profile {
            PROFILE_5 => 1,
            PROFILE_7 => 2,
            PROFILE_8 => 3,
            FEL => 4,
            MEL => 5,
            HYBRID => 6,
            LIKELY_PROFILE_7 => 7,
            _ => 0,
        };
        why |= (profile << 7) | (pic.compat << 10);
    }
    why
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fields(
    release: KernelRelease,
    size: u64,
    seeders: u32,
    cached: bool,
    caps: &PreparedCaps,
    room: &RoomPrefs,
    s: &CandidateSignals,
    suspect: bool,
) -> ScoreResult {
    let c = &caps.device;
    let profile = release.dv_profile;
    let mut pic = Picture {
        r: release,
        needs_fel: matches!(profile, PROFILE_7 | FEL),
        inferred: profile == LIKELY_PROFILE_7 || (profile == 0 && release.source == REMUX),
        compat: 0,
    };
    let mut veto = 0;
    let mut why = 0;
    let mut key = 0;
    let truth = s.truth.as_ref();
    let truth_avi = truth.is_some_and(|t| t.container == TruthContainer::Avi);
    let confirmed_non_avi = truth
        .is_some_and(|t| !matches!(t.container, TruthContainer::Avi | TruthContainer::Unknown));
    let is_avi = truth_avi || (!confirmed_non_avi && s.avi_container);
    let is_legacy = s.legacy_container || is_avi;
    if let Some(t) = truth {
        why |= 1;
        pic.apply(t);
        if t.stereo_3d {
            veto |= VETO_3D_SBS;
        }
        if t.container == TruthContainer::Mkv && t.cues == TruthCues::Absent {
            veto |= VETO_NOT_SEEKABLE;
        }
        if t.has_ordered_chapters && !c.supports_ordered_chapters {
            veto |= VETO_ORDERED_CHAPTERS;
        }
        if t.container == TruthContainer::Mp4 || t.cues == TruthCues::Present {
            key |= 1 << 7;
        }
        if t.has_dual_audio {
            why |= 1 << 28;
        }
        if t.has_signs_songs {
            why |= 1 << 29;
        }
    }
    let r = &pic.r;
    if r.flags & STEREOSCOPIC != 0 {
        veto |= VETO_3D_SBS;
    }
    if r.source == CAM {
        veto |= VETO_CAM;
    }
    if is_legacy && !(c.supports_avi && is_avi) {
        veto |= VETO_LEGACY_CONTAINER;
    }
    // Media3's AviExtractor/StreamFormatChunk does not recognize HEVC or AV1
    // FourCCs in AVI, so veto those codecs inside AVI even when the TV decodes
    // them in modern containers.
    if (r.codec == AV1 && !c.supports_av1)
        || (r.codec == HEVC && !c.supports_hevc)
        || (is_avi && matches!(r.codec, HEVC | AV1))
    {
        veto |= VETO_CODEC_UNSUPPORTED;
    }
    if r.codec == AVC && r.bit_depth >= 10 && !c.has_hi10p_hw {
        veto |= VETO_HI10P_NO_HW_DECODE;
    }
    if c.max_height != 0 && r.height > c.max_height {
        veto |= VETO_OVER_RESOLUTION;
    }
    if s.identity == IdentityTier::Ambiguous {
        veto |= VETO_IDENTITY_AMBIGUOUS;
    }
    if s.outcome.decoder_fails >= 2 {
        veto |= VETO_OUTCOME_FAILED;
    }
    if s.lang_unfit {
        veto |= VETO_NO_TARGET_SUB_OR_AUDIO;
    }
    let hdr = pic.fit(c);
    if hdr == 0 {
        veto |= VETO_DV_EL_UNSUPPORTED;
    }
    let link = link_fit(size, c.max_bitrate_mbps, room, s, &mut veto);
    let audio = match truth {
        Some(t) if t.audio_codec_mask != 0 => audio::verified(t, c.audio_output),
        _ => audio::named(r, caps.audio_offset),
    };
    let curation = match s.curation {
        CurationTier::None => 0u32,
        CurationTier::Alt => 1,
        CurationTier::Best => 2,
    };
    let bits = if room.domain == Domain::Anime {
        let mut sub = subtitle_fit(r.tags, room.audio_mode, truth);
        if sub == 0 && s.dialogue_optional && room.audio_mode != AudioMode::Dub {
            sub = 3;
        }
        if sub == 0 {
            veto |= VETO_NO_TARGET_SUB_OR_AUDIO;
        }
        anime_bits(r, sub, audio)
    } else {
        movie_bits(
            r,
            hdr,
            audio,
            link,
            suspect || s.suspected_upscale,
            veto & VETO_OVER_RESOLUTION != 0,
        )
    };

    let outcome = 8 + u64::from(s.outcome.plays_ok.min(4))
        - 4 * u64::from(s.outcome.decoder_fails != 0)
        - 2 * u64::from(s.outcome.heavy_drops);
    key |= (u64::from(cached) << 35)
        | (u64::from(!is_legacy) << 34)
        | (u64::from(s.identity == IdentityTier::Exact) << 33)
        | (u64::from(s.pin_lineage_match) << 32)
        | (u64::from(s.lang_fit.min(3)) << 30)
        | (u64::from(curation) << 28)
        | (bits << 12)
        | (outcome << 8)
        | u64::from(seeders.min(127));
    why |= picture_why(&pic)
        | ((audio & 63) << 12)
        | (curation << 21)
        | (((audio >> 6) & 3) << 23)
        | (u32::from(cached) << 26)
        | (u32::from(s.outcome.plays_ok != 0 && s.outcome.decoder_fails == 0) << 27)
        | (u32::from(r.tags & TAG_DUAL_AUDIO != 0) << 28);
    why |= match room.domain {
        Domain::Movie => 0,
        Domain::Tv => 1 << 30,
        Domain::Anime => 2 << 30,
    };
    ScoreResult { key, veto, why }
}
