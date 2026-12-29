//! Legacy public additive score, including the duration-aware batch path.
use crate::{KernelRelease, MOVIE_DEFAULT_DURATION_SECS, codes::*};
use velvet_proto::{
    AudioOutputProfile::*,
    DeviceProfile,
    OpticalAudioBadge::{self, *},
};

impl KernelRelease {
    pub(crate) fn score(
        &self,
        size: u64,
        seeders: u32,
        cached: bool,
        c: &DeviceProfile,
        duration: u32,
    ) -> (i32, OpticalAudioBadge) {
        let mut score = seeders.min(80) as i32 + i32::from(cached) * 1000;
        score += match self.height {
            2160 => 440,
            1080 => 300,
            720 => 160,
            480 => 60,
            _ => 0,
        };
        if c.max_height != 0 && self.height > c.max_height {
            score -= 1600;
        }
        if (self.codec == AV1 && !c.supports_av1) || (self.codec == HEVC && !c.supports_hevc) {
            score -= 1800;
        }
        let dv = self.hdr & DV != 0;
        let hdr10 = self.hdr & (HDR10 | HDR10_PLUS) != 0;
        let base = hdr10 && c.supports_hdr10;
        let fel = matches!(self.dv_profile, PROFILE_7 | FEL | LIKELY_PROFILE_7)
            || (self.dv_profile == 0 && self.source == REMUX);
        score += if dv && c.supports_dolby_vision {
            if fel && !c.supports_dv_fel {
                if base { 15 } else { -1800 }
            } else {
                110
            }
        } else if base {
            75
        } else if dv {
            -1800
        } else if hdr10 {
            -120
        } else if self.hdr == HLG {
            35
        } else {
            0
        };
        score += match self.source {
            CAM => -2500,
            REMUX => 85,
            WEBDL | WEBRIP => 45,
            _ => 0,
        };
        if c.max_bitrate_mbps != 0 && size != 0 {
            let seconds = if duration == 0 {
                MOVIE_DEFAULT_DURATION_SECS
            } else {
                duration
            };
            let mbps = size.div_ceil(u64::from(seconds) * 125000);
            let excess = mbps.saturating_sub(u64::from(c.max_bitrate_mbps));
            if excess != 0 {
                score -= 100 + 15 * excess.min(100) as i32;
            }
        }
        let heavy = matches!(self.audio, TRUEHD | DTS_HD);
        let native =
            matches!(self.audio, AC3 | DTS) || (self.audio == PCM && self.channels <= STEREO);
        let friendly = matches!(self.audio, AAC | PCM | AC3);
        let (fit, badge) = match c.audio_output {
            OpticalSpdif if native => (180, OpticalNative),
            OpticalSpdif if heavy && self.flags & OPTICAL_COMPAT != 0 => (60, OpticalNative),
            OpticalSpdif if matches!(self.audio, EAC3 | PCM) => (-40, OpticalDownmix),
            OpticalSpdif if heavy => (-220, OpticalHeavy),
            HdmiEarc if heavy => (180, Unknown),
            HdmiEarc if self.audio == EAC3 => (50, Unknown),
            HdmiEarc if native || self.audio == PCM => (30, Unknown),
            StereoPcm if friendly && self.channels == STEREO => (180, Unknown),
            StereoPcm if friendly && self.channels == 0 => (60, Unknown),
            StereoPcm if self.channels >= SURROUND_51 || heavy => (-80, Unknown),
            _ => (0, Unknown),
        };
        (
            if self.flags & STEREOSCOPIC != 0 {
                i32::MIN
            } else {
                score + fit
            },
            badge,
        )
    }
}
