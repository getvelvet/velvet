//! Codec configuration records and HDR classification shared by `mkv` and `mp4`.
//!
//! Every reader here takes attacker-controlled bytes. All reads are bounds-checked, no
//! function panics, and truncated input yields whatever was learned before the bytes ran
//! out (a `VideoConfig` with fewer fields set), never a guess.
//!
//! Sources of colour truth, in the order [`classify_hdr`] trusts them:
//!
//! 1. A Dolby Vision decoder configuration record (`dvcC`/`dvvC`/`dvwC`).
//! 2. A PQ/HLG transfer from any of: an SEI `alternative_transfer_characteristics`, the
//!    bitstream (H.265/H.264 SPS VUI, AV1 sequence header, `vpcC`), or the container
//!    (Matroska `Colour`, MP4 `colr`). Real UHD remuxes often omit the container copy, so
//!    the bitstream alone is enough.
//! 3. HDR10+ (ITU-T T.35, Samsung provider code), only over PQ.

use super::model::HdrFormat;

/// ITU-T H.273 `transfer_characteristics`: SMPTE ST 2084 (PQ).
pub const TRANSFER_PQ: u8 = 16;
/// ITU-T H.273 `transfer_characteristics`: ARIB STD-B67 (HLG).
pub const TRANSFER_HLG: u8 = 18;

/// The first six bytes of an HDR10+ ITU-T T.35 payload: country code 0xB5 (United
/// States), terminal provider code 0x003C (Samsung), provider-oriented code 0x0001,
/// application identifier 4 (ST 2094-40).
const HDR10PLUS_T35: [u8; 6] = [0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04];

/// H.264 profiles whose SPS carries `chroma_format_idc` and the bit depths.
const AVC_HIGH_FAMILY: [u8; 13] = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135];

/// Standard frame rates that near-miss timings snap to, as exact rationals.
const STANDARD_RATES: [(u32, u32); 13] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (48000, 1001),
    (48, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
    (100, 1),
    (120000, 1001),
    (120, 1),
];

// ---------------------------------------------------------------------------------------
// Public records
// ---------------------------------------------------------------------------------------

/// An H.273 colour description. The value 2 means "unspecified" in all three code points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
}

impl Colour {
    pub const UNSPECIFIED: Self = Self {
        primaries: 2,
        transfer: 2,
        matrix: 2,
    };

    /// BT.709/BT.601-family primaries or matrix. HDR10, HLG and Dolby Vision always
    /// signal BT.2020 (or P3) primaries with a BT.2020/ICtCp matrix, so these code
    /// points describe an SDR master.
    fn sdr_only_gamut(self) -> bool {
        matches!(self.primaries, 1 | 4..=7) || matches!(self.matrix, 1 | 4..=7)
    }
}

/// What a codec configuration record (and the parameter sets inside it) says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoConfig {
    /// Luma bit depth.
    pub bit_depth: Option<u8>,
    /// Coded size after the SPS conformance/cropping window.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Bitstream colour description (VUI / AV1 sequence header / `vpcC`).
    pub colour: Option<Colour>,
    /// SEI `alternative_transfer_characteristics` (HLG signalled over a BT.2020 VUI).
    pub alt_transfer: Option<u8>,
    /// An HDR10+ T.35 payload in a declarative SEI or an AV1 metadata OBU.
    pub hdr10plus: bool,
    /// Mastering display colour volume or content light level metadata.
    pub static_metadata: bool,
}

/// Dolby Vision decoder configuration record (`dvcC`/`dvvC`/`dvwC`), per Dolby's
/// "Dolby Vision Streams Within the ISO Base Media File Format" v2.x. Matroska carries
/// the same bytes in `BlockAddIDExtraData` under `BlockAddIDType` `dvcC`/`dvvC`/`dvwC`.
///
/// ```text
/// byte 0      dv_version_major                        u8
/// byte 1      dv_version_minor                        u8
/// byte 2      dv_profile (7) | dv_level bit 5 (1)
/// byte 3      dv_level bits 4..0 (5) | rpu_present_flag (1) | el_present_flag (1)
///             | bl_present_flag (1)
/// byte 4      dv_bl_signal_compatibility_id (4) | reserved (4)
/// bytes 5..   reserved (28 bits total after the id, then 4 x u32), 24 bytes in all
/// ```
///
/// Records written before spec 2.1 stop after byte 3; their compatibility id reads 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoviConfig {
    pub profile: u8,
    pub rpu_present: bool,
    pub el_present: bool,
    pub bl_present: bool,
    pub bl_compat_id: u8,
}

/// Every piece of colour evidence a container offered for one video track.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HdrEvidence {
    /// Matroska `Colour` / MP4 `colr` (`nclx`/`nclc`). Missing code points are 2.
    pub container: Option<Colour>,
    /// SPS VUI / AV1 sequence header / `vpcC`.
    pub bitstream: Option<Colour>,
    pub alt_transfer: Option<u8>,
    pub dovi: Option<DoviConfig>,
    /// An HDR10+ signal: Matroska `BlockAddIDType` 4 (ITU-T T.35) or a T.35 payload in
    /// the codec configuration. Only honoured over PQ.
    pub hdr10plus: bool,
    /// Mastering display / content light level metadata anywhere.
    pub static_metadata: bool,
    /// Verified luma bit depth.
    pub bit_depth: Option<u8>,
}

/// The decision [`classify_hdr`] makes from [`HdrEvidence`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HdrClass {
    pub hdr: HdrFormat,
    pub dv_profile: Option<u8>,
    pub dv_bl_compat: Option<u8>,
    pub dv_has_el: bool,
    /// The decision rests on evidence. Without it, `Sdr` means "unknown".
    pub evidence: bool,
}

// ---------------------------------------------------------------------------------------
// HDR classification
// ---------------------------------------------------------------------------------------

/// Combine every colour source into one dynamic-range decision.
///
/// - A Dolby Vision record with an RPU wins: compatibility id 1 (profile 8.1) or 6
///   (profile 7, UHD Blu-ray HDR10 base layer) is `DvHdr10`; 0, 2 (SDR base), 4 (HLG
///   base) and anything else is `Dv`. `el_present` cannot tell MEL from FEL, so it only
///   sets `dv_has_el`.
/// - Otherwise the first PQ/HLG transfer among SEI alternative transfer, bitstream and
///   container decides: PQ is `Hdr10` (`Hdr10Plus` with a T.35 signal), HLG is `Hlg`.
/// - Everything else is `Sdr`. It counts as evidence when some source states a defined
///   SDR transfer, or (absent HDR static metadata) BT.709/601 primaries or matrix, or an
///   8-bit video (BT.2100 PQ and HLG require 10 or 12 bits).
pub fn classify_hdr(e: &HdrEvidence) -> HdrClass {
    let transfers = [
        e.alt_transfer,
        e.bitstream.map(|c| c.transfer),
        e.container.map(|c| c.transfer),
    ];
    let hdr_transfer = transfers
        .iter()
        .flatten()
        .copied()
        .find(|t| *t == TRANSFER_PQ || *t == TRANSFER_HLG);
    let sdr_transfer = transfers
        .iter()
        .flatten()
        .any(|t| matches!(t, 1 | 4..=15 | 17));
    let sdr_gamut = [e.container, e.bitstream]
        .iter()
        .flatten()
        .any(|c| c.sdr_only_gamut());
    let inferred_sdr = !e.static_metadata && (sdr_gamut || e.bit_depth == Some(8));
    let evidence = e.dovi.is_some() || hdr_transfer.is_some() || sdr_transfer || inferred_sdr;

    if let Some(dv) = e.dovi.filter(|dv| dv.rpu_present) {
        let hdr = match dv.bl_compat_id {
            1 | 6 => HdrFormat::DvHdr10,
            _ => HdrFormat::Dv,
        };
        return HdrClass {
            hdr,
            dv_profile: Some(dv.profile),
            dv_bl_compat: Some(dv.bl_compat_id),
            dv_has_el: dv.el_present,
            evidence,
        };
    }
    let hdr = match hdr_transfer {
        Some(TRANSFER_PQ) if e.hdr10plus => HdrFormat::Hdr10Plus,
        Some(TRANSFER_PQ) => HdrFormat::Hdr10,
        Some(_) => HdrFormat::Hlg,
        None => HdrFormat::Sdr,
    };
    HdrClass {
        hdr,
        evidence,
        ..HdrClass::default()
    }
}

// ---------------------------------------------------------------------------------------
// Dolby Vision
// ---------------------------------------------------------------------------------------

/// Parse a Dolby Vision decoder configuration record (layout on [`DoviConfig`]).
pub fn parse_dovi(rec: &[u8]) -> Option<DoviConfig> {
    let b2 = *rec.get(2)?;
    let b3 = *rec.get(3)?;
    let rpu_present = b3 & 0x04 != 0;
    let el_present = b3 & 0x02 != 0;
    let bl_present = b3 & 0x01 != 0;
    if !(rpu_present || el_present || bl_present) {
        return None;
    }
    Some(DoviConfig {
        profile: b2 >> 1,
        rpu_present,
        el_present,
        bl_present,
        bl_compat_id: rec.get(4).map_or(0, |b| b >> 4),
    })
}

// ---------------------------------------------------------------------------------------
// H.265 / HEVC
// ---------------------------------------------------------------------------------------

/// Parse an `HEVCDecoderConfigurationRecord` (`hvcC`, Matroska `V_MPEGH/ISO/HEVC`
/// `CodecPrivate`). Annex B parameter sets (some muxers write those instead) are
/// accepted too.
///
/// ```text
/// 0      configurationVersion
/// 1      general_profile_space(2) general_tier_flag(1) general_profile_idc(5)
/// 2..6   general_profile_compatibility_flags
/// 6..12  general_constraint_indicator_flags
/// 12     general_level_idc
/// 13..15 reserved(4) min_spatial_segmentation_idc(12)
/// 15     reserved(6) parallelismType(2)
/// 16     reserved(6) chromaFormat(2)
/// 17     reserved(5) bitDepthLumaMinus8(3)
/// 18     reserved(5) bitDepthChromaMinus8(3)
/// 19..21 avgFrameRate
/// 21     constantFrameRate(2) numTemporalLayers(3) temporalIdNested(1) lengthSizeMinusOne(2)
/// 22     numOfArrays, then per array: array_completeness(1) reserved(1)
///        NAL_unit_type(6), numNalus(16), and per NAL unit nalUnitLength(16) + bytes
/// ```
///
/// The SPS (type 33) decides bit depth, cropped size and VUI colour; byte 17 is the
/// fallback bit depth. Prefix/suffix SEI arrays (types 39/40) are scanned for HDR10+,
/// mastering metadata and alternative transfer characteristics.
pub fn parse_hvcc(rec: &[u8]) -> Option<VideoConfig> {
    let mut cfg = VideoConfig::default();
    let mut sps_seen = false;
    if is_annex_b(rec) {
        for nal in AnnexB::new(rec).take(64) {
            hevc_nal(nal, &mut cfg, &mut sps_seen);
        }
        return Some(cfg);
    }
    if rec.len() < 23 {
        return None;
    }
    let header_depth = 8 + (rec[17] & 0x07);
    hvcc_arrays(rec, &mut cfg, &mut sps_seen);
    cfg.bit_depth = cfg.bit_depth.or(Some(header_depth));
    Some(cfg)
}

fn hvcc_arrays(rec: &[u8], cfg: &mut VideoConfig, sps_seen: &mut bool) -> Option<()> {
    let arrays = *rec.get(22)?;
    let mut pos = 23usize;
    for _ in 0..arrays.min(16) {
        let count = be16(rec, pos + 1)?;
        pos += 3;
        for _ in 0..count.min(64) {
            let len = usize::from(be16(rec, pos)?);
            pos += 2;
            let nal = rec.get(pos..pos.checked_add(len)?)?;
            pos += len;
            hevc_nal(nal, cfg, sps_seen);
        }
    }
    Some(())
}

fn hevc_nal(nal: &[u8], cfg: &mut VideoConfig, sps_seen: &mut bool) {
    let (Some(&b0), Some(&b1)) = (nal.first(), nal.get(1)) else {
        return;
    };
    let nal_type = (b0 >> 1) & 0x3F;
    let layer_id = ((b0 & 1) << 5) | (b1 >> 3);
    match nal_type {
        // Multi-layer SPSs (nuh_layer_id > 0, MV-HEVC) use another syntax: skip them.
        33 if layer_id == 0 && !*sps_seen => {
            *sps_seen = true;
            let sps = parse_hevc_sps(nal);
            cfg.bit_depth = sps.bit_depth;
            cfg.width = sps.width;
            cfg.height = sps.height;
            cfg.colour = sps.colour;
        }
        39 | 40 => {
            let mut r = Bits::rbsp(&nal[2..]);
            sei_messages(&mut r, cfg);
        }
        _ => {}
    }
}

/// HEVC SPS fields required to synthesize an `HEVCDecoderConfigurationRecord` (`hvcC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HevcSpsHvccFields {
    pub ptl: [u8; 12],
    pub max_sub_layers_minus1: u8,
    pub temporal_id_nesting: bool,
    pub chroma_format_idc: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
}

/// Parse the base-layer (`nuh_layer_id == 0`) HEVC SPS fields needed to build an `hvcC`
/// decoder configuration record (2-byte NAL header included, emulation prevention bytes
/// still in place). Returns `None` on truncated, malformed, or multi-layer SPS NAL units.
pub fn parse_hevc_sps_hvcc_fields(nal: &[u8]) -> Option<HevcSpsHvccFields> {
    if nal.len() < 15 {
        return None;
    }
    let nal_type = (nal[0] >> 1) & 0x3F;
    let layer_id = ((nal[0] & 1) << 5) | (nal[1] >> 3);
    if nal_type != 33 || layer_id != 0 {
        return None;
    }
    let mut r = Bits::rbsp(&nal[2..]);
    r.skip(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = r.u(3)? as u8;
    if max_sub_layers_minus1 > 6 {
        return None; // H.265 §7.4.3.2.1: 0..=6
    }
    let temporal_id_nesting = r.flag()?;
    let mut ptl = [0u8; 12];
    for byte in &mut ptl {
        *byte = r.u8()?;
    }
    hevc_sub_layer_ptl(&mut r, usize::from(max_sub_layers_minus1))?;
    if r.ue()? > 15 {
        return None; // sps_seq_parameter_set_id
    }
    let chroma_format_idc = r.ue()?;
    if chroma_format_idc > 3 {
        return None;
    }
    if chroma_format_idc == 3 {
        r.skip(1)?; // separate_colour_plane_flag
    }
    r.ue()?; // pic_width_in_luma_samples
    r.ue()?; // pic_height_in_luma_samples
    if r.flag()? {
        // conformance_window_flag
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let bit_depth_luma_minus8 = r.ue()?;
    if bit_depth_luma_minus8 > 7 {
        return None;
    }
    let bit_depth_chroma_minus8 = r.ue()?;
    if bit_depth_chroma_minus8 > 7 {
        return None;
    }
    Some(HevcSpsHvccFields {
        ptl,
        max_sub_layers_minus1,
        temporal_id_nesting,
        chroma_format_idc: chroma_format_idc as u8,
        bit_depth_luma_minus8: bit_depth_luma_minus8 as u8,
        bit_depth_chroma_minus8: bit_depth_chroma_minus8 as u8,
    })
}

/// Parse an H.265 SPS NAL unit (2-byte NAL header included, emulation prevention bytes
/// still in place) through the VUI colour description. Truncated or out-of-range input
/// returns the fields decoded before the problem.
pub fn parse_hevc_sps(nal: &[u8]) -> VideoConfig {
    let mut cfg = VideoConfig::default();
    if nal.len() > 2 && (nal[0] >> 1) & 0x3F == 33 {
        let mut r = Bits::rbsp(&nal[2..]);
        hevc_sps(&mut r, &mut cfg);
    }
    cfg
}

fn hevc_sps(r: &mut Bits<'_>, cfg: &mut VideoConfig) -> Option<()> {
    r.skip(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = r.u(3)? as usize; // 0..=6, a 3-bit field cannot exceed 7
    r.skip(1)?; // sps_temporal_id_nesting_flag
    hevc_profile_tier_level(r, max_sub_layers_minus1)?;
    if r.ue()? > 15 {
        return None; // sps_seq_parameter_set_id
    }
    let chroma_format_idc = r.ue()?;
    if chroma_format_idc > 3 {
        return None;
    }
    let separate_colour_plane = chroma_format_idc == 3 && r.flag()?;
    let pic_width = u64::from(r.ue()?);
    let pic_height = u64::from(r.ue()?);
    let mut window = [0u64; 4]; // left, right, top, bottom
    if r.flag()? {
        for side in &mut window {
            *side = u64::from(r.ue()?);
        }
    }
    let (sub_w, sub_h) = match (chroma_format_idc, separate_colour_plane) {
        (1, _) => (2, 2),
        (2, _) => (2, 1),
        _ => (1, 1),
    };
    cfg.width = pic_width
        .checked_sub(sub_w * (window[0] + window[1]))
        .and_then(|w| u32::try_from(w).ok())
        .filter(|w| *w > 0);
    cfg.height = pic_height
        .checked_sub(sub_h * (window[2] + window[3]))
        .and_then(|h| u32::try_from(h).ok())
        .filter(|h| *h > 0);
    let bit_depth_luma_minus8 = r.ue()?;
    if bit_depth_luma_minus8 > 8 {
        return None;
    }
    cfg.bit_depth = Some(8 + bit_depth_luma_minus8 as u8);
    r.ue()?; // bit_depth_chroma_minus8
    let log2_max_poc_lsb = r.ue()?.checked_add(4)?;
    if log2_max_poc_lsb > 16 {
        return None;
    }
    let ordering_all = r.flag()?;
    let first = if ordering_all {
        0
    } else {
        max_sub_layers_minus1
    };
    for _ in first..=max_sub_layers_minus1 {
        r.ue()?; // sps_max_dec_pic_buffering_minus1
        r.ue()?; // sps_max_num_reorder_pics
        r.ue()?; // sps_max_latency_increase_plus1
    }
    for _ in 0..6 {
        // log2_min_luma_coding_block_size_minus3, log2_diff_max_min_luma_coding_block_size,
        // log2_min_luma_transform_block_size_minus2, log2_diff_max_min_luma_transform_block_size,
        // max_transform_hierarchy_depth_inter, max_transform_hierarchy_depth_intra
        r.ue()?;
    }
    if r.flag()? && r.flag()? {
        // scaling_list_enabled_flag && sps_scaling_list_data_present_flag
        skip_hevc_scaling_list_data(r)?;
    }
    r.skip(2)?; // amp_enabled_flag, sample_adaptive_offset_enabled_flag
    if r.flag()? {
        // pcm_enabled_flag: two 4-bit sample depths, two ue(v) sizes, loop filter flag
        r.skip(8)?;
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    let num_short_term_ref_pic_sets = r.ue()?;
    if num_short_term_ref_pic_sets > 64 {
        return None;
    }
    let mut prev = Rps::default();
    for idx in 0..num_short_term_ref_pic_sets {
        prev = st_ref_pic_set(r, idx, &prev)?;
    }
    if r.flag()? {
        // long_term_ref_pics_present_flag
        let num_long_term = r.ue()?;
        if num_long_term > 32 {
            return None;
        }
        for _ in 0..num_long_term {
            r.skip(log2_max_poc_lsb)?; // lt_ref_pic_poc_lsb_sps
            r.skip(1)?; // used_by_curr_pic_lt_sps_flag
        }
    }
    r.skip(2)?; // sps_temporal_mvp_enabled_flag, strong_intra_smoothing_enabled_flag
    if r.flag()? {
        cfg.colour = vui_colour(r)?;
    }
    Some(())
}

/// `profile_tier_level(1, maxNumSubLayersMinus1)`: the general part is 96 bits.
fn hevc_profile_tier_level(r: &mut Bits<'_>, max_sub_layers_minus1: usize) -> Option<()> {
    // profile_space(2) tier(1) profile_idc(5) compatibility(32) progressive, interlaced,
    // non-packed, frame-only (4) + 43 constraint bits + 1 = 88, then level_idc(8).
    r.skip(96)?;
    hevc_sub_layer_ptl(r, max_sub_layers_minus1)
}

/// Sub-layer flags and optional profile/level payloads following the 96-bit general PTL.
fn hevc_sub_layer_ptl(r: &mut Bits<'_>, max_sub_layers_minus1: usize) -> Option<()> {
    if max_sub_layers_minus1 > 6 {
        return None;
    }
    let mut present = [(false, false); 6];
    for slot in present.iter_mut().take(max_sub_layers_minus1) {
        *slot = (r.flag()?, r.flag()?);
    }
    if max_sub_layers_minus1 > 0 {
        r.skip(2 * (8 - max_sub_layers_minus1 as u32))?; // reserved_zero_2bits
    }
    for &(profile, level) in present.iter().take(max_sub_layers_minus1) {
        if profile {
            r.skip(88)?;
        }
        if level {
            r.skip(8)?;
        }
    }
    Some(())
}

/// `scaling_list_data()`: only skipped, but every coefficient must be consumed.
fn skip_hevc_scaling_list_data(r: &mut Bits<'_>) -> Option<()> {
    for size_id in 0..4u32 {
        let step = if size_id == 3 { 3 } else { 1 };
        let mut matrix_id = 0;
        while matrix_id < 6 {
            if r.flag()? {
                // scaling_list_pred_mode_flag = 1: explicit coefficients
                let coef_num = 64.min(1u32 << (4 + (size_id << 1)));
                if size_id > 1 {
                    r.se()?; // scaling_list_dc_coef_minus8
                }
                for _ in 0..coef_num {
                    r.se()?; // scaling_list_delta_coef
                }
            } else {
                r.ue()?; // scaling_list_pred_matrix_id_delta
            }
            matrix_id += step;
        }
    }
    Some(())
}

/// One short-term reference picture set: its negative and positive POC deltas.
#[derive(Debug, Clone, Copy, Default)]
struct Rps {
    neg: usize,
    pos: usize,
    s0: [i32; 16],
    s1: [i32; 16],
}

impl Rps {
    fn push_s0(&mut self, d: i32) -> Option<()> {
        *self.s0.get_mut(self.neg)? = d;
        self.neg += 1;
        Some(())
    }

    fn push_s1(&mut self, d: i32) -> Option<()> {
        *self.s1.get_mut(self.pos)? = d;
        self.pos += 1;
        Some(())
    }
}

/// `st_ref_pic_set(stRpsIdx)` inside an SPS, where `RefRpsIdx = stRpsIdx - 1`. With
/// `inter_ref_pic_set_prediction_flag` the number of flags to read depends on the
/// previous set's delta POCs, so the derivation of H.265 equations 7-61/7-62 runs here.
fn st_ref_pic_set(r: &mut Bits<'_>, idx: u32, prev: &Rps) -> Option<Rps> {
    let mut out = Rps::default();
    if idx != 0 && r.flag()? {
        // delta_idx_minus1 only exists in slice headers (stRpsIdx == num_sets).
        let negative = r.flag()?; // delta_rps_sign
        let abs = r.ue()?; // abs_delta_rps_minus1, 0..=2^15-1
        if abs > 0x7FFF {
            return None;
        }
        let delta_rps = if negative {
            -(abs as i32 + 1)
        } else {
            abs as i32 + 1
        };
        let n = prev.neg + prev.pos; // NumDeltaPocs[RefRpsIdx] <= 16
        let mut use_delta = [true; 17];
        for flag in use_delta.iter_mut().take(n + 1) {
            if !r.flag()? {
                // used_by_curr_pic_flag = 0, so use_delta_flag is coded (else inferred 1)
                *flag = r.flag()?;
            }
        }
        for j in (0..prev.pos).rev() {
            let d = prev.s1[j] + delta_rps;
            if d < 0 && use_delta[prev.neg + j] {
                out.push_s0(d)?;
            }
        }
        if delta_rps < 0 && use_delta[n] {
            out.push_s0(delta_rps)?;
        }
        for (s0, &use_it) in prev.s0[..prev.neg].iter().zip(&use_delta) {
            let d = s0 + delta_rps;
            if d < 0 && use_it {
                out.push_s0(d)?;
            }
        }
        for j in (0..prev.neg).rev() {
            let d = prev.s0[j] + delta_rps;
            if d > 0 && use_delta[j] {
                out.push_s1(d)?;
            }
        }
        if delta_rps > 0 && use_delta[n] {
            out.push_s1(delta_rps)?;
        }
        for j in 0..prev.pos {
            let d = prev.s1[j] + delta_rps;
            if d > 0 && use_delta[prev.neg + j] {
                out.push_s1(d)?;
            }
        }
        if out.neg + out.pos > 16 {
            return None;
        }
    } else {
        let num_negative = r.ue()? as usize;
        let num_positive = r.ue()? as usize;
        if num_negative > 16 || num_positive > 16 || num_negative + num_positive > 16 {
            return None;
        }
        let mut poc = 0i32;
        for _ in 0..num_negative {
            let d = r.ue()?; // delta_poc_s0_minus1
            if d > 0x7FFF {
                return None;
            }
            poc -= d as i32 + 1;
            out.push_s0(poc)?;
            r.skip(1)?; // used_by_curr_pic_s0_flag
        }
        poc = 0;
        for _ in 0..num_positive {
            let d = r.ue()?; // delta_poc_s1_minus1
            if d > 0x7FFF {
                return None;
            }
            poc += d as i32 + 1;
            out.push_s1(poc)?;
            r.skip(1)?; // used_by_curr_pic_s1_flag
        }
    }
    Some(out)
}

/// The VUI prefix shared by H.264 and H.265 up to the colour description.
/// `Some(None)` means the VUI is present but carries no colour description.
fn vui_colour(r: &mut Bits<'_>) -> Option<Option<Colour>> {
    if r.flag()? && r.u(8)? == 255 {
        // aspect_ratio_info_present_flag, aspect_ratio_idc == EXTENDED_SAR
        r.skip(32)?; // sar_width, sar_height
    }
    if r.flag()? {
        r.skip(1)?; // overscan_appropriate_flag
    }
    if !r.flag()? {
        return Some(None); // video_signal_type_present_flag
    }
    r.skip(4)?; // video_format(3), video_full_range_flag(1)
    if !r.flag()? {
        return Some(None); // colour_description_present_flag
    }
    Some(Some(Colour {
        primaries: r.u8()?,
        transfer: r.u8()?,
        matrix: r.u8()?,
    }))
}

/// Walk `sei_message()`s in an H.265 SEI RBSP, noting HDR-relevant payloads.
fn sei_messages(r: &mut Bits<'_>, cfg: &mut VideoConfig) -> Option<()> {
    for _ in 0..32 {
        if r.bits_left() <= 8 {
            break; // rbsp_trailing_bits
        }
        let payload_type = sei_varint(r)?;
        let payload_size = sei_varint(r)?;
        let mut consumed = 0;
        match payload_type {
            // user_data_registered_itu_t_t35
            4 if payload_size >= HDR10PLUS_T35.len() => {
                let mut head = [0u8; 6];
                for byte in &mut head {
                    *byte = r.u8()?;
                }
                consumed = head.len();
                cfg.hdr10plus |= head == HDR10PLUS_T35;
            }
            // mastering_display_colour_volume, content_light_level_info
            137 | 144 => cfg.static_metadata = true,
            // alternative_transfer_characteristics
            147 if payload_size >= 1 => {
                cfg.alt_transfer = Some(r.u8()?);
                consumed = 1;
            }
            _ => {}
        }
        r.skip_bytes(payload_size - consumed)?;
    }
    Some(())
}

fn sei_varint(r: &mut Bits<'_>) -> Option<usize> {
    let mut value = 0usize;
    for _ in 0..64 {
        let byte = r.u8()?;
        value += usize::from(byte);
        if byte != 0xFF {
            return Some(value);
        }
    }
    None
}

// ---------------------------------------------------------------------------------------
// H.264 / AVC
// ---------------------------------------------------------------------------------------

/// Parse an `AVCDecoderConfigurationRecord` (`avcC`, Matroska `V_MPEG4/ISO/AVC`
/// `CodecPrivate`), or Annex B parameter sets.
///
/// ```text
/// 0 configurationVersion = 1   1 AVCProfileIndication   2 profile_compatibility
/// 3 AVCLevelIndication         4 reserved(6) lengthSizeMinusOne(2)
/// 5 reserved(3) numOfSequenceParameterSets(5), then u16 length + SPS NAL each
///   numOfPictureParameterSets(8), then u16 length + PPS NAL each
///   for profiles 100/110/122/144: reserved(6) chroma_format(2), reserved(5)
///   bit_depth_luma_minus8(3), reserved(5) bit_depth_chroma_minus8(3), ...
/// ```
///
/// The first SPS decides the bit depth (Hi10P is High 10 = profile 110 with
/// `bit_depth_luma_minus8` 2). The high-profile extension bytes are a fallback, honoured
/// only when their reserved bits are all ones.
pub fn parse_avcc(rec: &[u8]) -> Option<VideoConfig> {
    if is_annex_b(rec) {
        let sps = AnnexB::new(rec)
            .take(64)
            .find(|nal| nal.first().is_some_and(|b| b & 0x1F == 7))?;
        return Some(parse_avc_sps(sps));
    }
    if rec.len() < 7 || rec[0] != 1 {
        return None;
    }
    let profile = rec[1];
    let mut cfg = VideoConfig::default();
    avcc_body(rec, profile, &mut cfg);
    if cfg.bit_depth.is_none() && !AVC_HIGH_FAMILY.contains(&profile) {
        cfg.bit_depth = Some(8); // Baseline/Main/Extended are 8-bit only
    }
    Some(cfg)
}

fn avcc_body(rec: &[u8], profile: u8, cfg: &mut VideoConfig) -> Option<()> {
    let num_sps = *rec.get(5)? & 0x1F;
    let mut pos = 6usize;
    let mut sps_seen = false;
    for _ in 0..num_sps {
        let len = usize::from(be16(rec, pos)?);
        pos += 2;
        let nal = rec.get(pos..pos.checked_add(len)?)?;
        pos += len;
        if !sps_seen && nal.first().is_some_and(|b| b & 0x1F == 7) {
            sps_seen = true;
            *cfg = parse_avc_sps(nal);
        }
    }
    let num_pps = *rec.get(pos)?;
    pos += 1;
    for _ in 0..num_pps {
        pos = pos.checked_add(2 + usize::from(be16(rec, pos)?))?;
    }
    if matches!(profile, 100 | 110 | 122 | 144) && cfg.bit_depth.is_none() {
        let ext = rec.get(pos..pos.checked_add(3)?)?;
        if ext[0] & 0xFC == 0xFC && ext[1] & 0xF8 == 0xF8 && ext[2] & 0xF8 == 0xF8 {
            cfg.bit_depth = Some(8 + (ext[1] & 0x07));
        }
    }
    Some(())
}

/// Parse an H.264 SPS NAL unit (1-byte NAL header included) through the VUI colour
/// description.
pub fn parse_avc_sps(nal: &[u8]) -> VideoConfig {
    let mut cfg = VideoConfig::default();
    if nal.len() > 1 && nal[0] & 0x1F == 7 {
        let mut r = Bits::rbsp(&nal[1..]);
        avc_sps(&mut r, &mut cfg);
    }
    cfg
}

fn avc_sps(r: &mut Bits<'_>, cfg: &mut VideoConfig) -> Option<()> {
    let profile = r.u8()?;
    r.skip(16)?; // constraint_set flags + reserved, level_idc
    if r.ue()? > 31 {
        return None; // seq_parameter_set_id
    }
    let mut chroma_format_idc = 1;
    if AVC_HIGH_FAMILY.contains(&profile) {
        chroma_format_idc = r.ue()?;
        if chroma_format_idc > 3 {
            return None;
        }
        if chroma_format_idc == 3 {
            r.skip(1)?; // separate_colour_plane_flag (crop units match 4:4:4 either way)
        }
        let bit_depth_luma_minus8 = r.ue()?;
        if bit_depth_luma_minus8 > 6 {
            return None;
        }
        cfg.bit_depth = Some(8 + bit_depth_luma_minus8 as u8);
        r.ue()?; // bit_depth_chroma_minus8
        r.skip(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.flag()? {
            // seq_scaling_matrix_present_flag
            let lists = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..lists {
                if r.flag()? {
                    skip_avc_scaling_list(r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    } else {
        cfg.bit_depth = Some(8);
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            r.skip(1)?; // delta_pic_order_always_zero_flag
            r.se()?; // offset_for_non_ref_pic
            r.se()?; // offset_for_top_to_bottom_field
            let cycle = r.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                r.se()?; // offset_for_ref_frame
            }
        }
        2 => {}
        _ => return None,
    }
    r.ue()?; // max_num_ref_frames
    r.skip(1)?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = u64::from(r.ue()?) + 1;
    let height_map_units = u64::from(r.ue()?) + 1;
    let frame_mbs_only = r.flag()?;
    if !frame_mbs_only {
        r.skip(1)?; // mb_adaptive_frame_field_flag
    }
    r.skip(1)?; // direct_8x8_inference_flag
    let mut crop = [0u64; 4]; // left, right, top, bottom
    if r.flag()? {
        for side in &mut crop {
            *side = u64::from(r.ue()?);
        }
    }
    let field_factor = if frame_mbs_only { 1 } else { 2 };
    let (crop_x, crop_y) = match chroma_format_idc {
        1 => (2, 2 * field_factor),
        2 => (2, field_factor),
        _ => (1, field_factor),
    };
    cfg.width = (width_mbs * 16)
        .checked_sub(crop_x * (crop[0] + crop[1]))
        .and_then(|w| u32::try_from(w).ok())
        .filter(|w| *w > 0);
    cfg.height = (field_factor * height_map_units * 16)
        .checked_sub(crop_y * (crop[2] + crop[3]))
        .and_then(|h| u32::try_from(h).ok())
        .filter(|h| *h > 0);
    if r.flag()? {
        cfg.colour = vui_colour(r)?;
    }
    Some(())
}

fn skip_avc_scaling_list(r: &mut Bits<'_>, size: usize) -> Option<()> {
    let mut last = 8i64;
    let mut next = 8i64;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            if !(-128..=127).contains(&delta) {
                return None;
            }
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

// ---------------------------------------------------------------------------------------
// AV1
// ---------------------------------------------------------------------------------------

/// Parse an `AV1CodecConfigurationRecord` (`av1C`, Matroska `V_AV1` `CodecPrivate`) and
/// any sequence header / metadata OBUs in its `configOBUs`.
///
/// ```text
/// byte 0  marker(1) = 1, version(7) = 1
/// byte 1  seq_profile(3) seq_level_idx_0(5)
/// byte 2  seq_tier_0(1) high_bitdepth(1) twelve_bit(1) monochrome(1)
///         chroma_subsampling_x(1) chroma_subsampling_y(1) chroma_sample_position(2)
/// byte 3  reserved(3) initial_presentation_delay_present(1) delay_minus_one(4)
/// 4..     configOBUs
/// ```
pub fn parse_av1c(rec: &[u8]) -> Option<VideoConfig> {
    if rec.len() < 4 || rec[0] & 0x80 == 0 {
        return None;
    }
    let seq_profile = rec[1] >> 5;
    let high_bitdepth = rec[2] & 0x40 != 0;
    let twelve_bit = rec[2] & 0x20 != 0;
    let mut cfg = VideoConfig {
        bit_depth: Some(av1_bit_depth(seq_profile, high_bitdepth, twelve_bit)),
        ..VideoConfig::default()
    };
    av1_obus(&rec[4..], &mut cfg);
    Some(cfg)
}

fn av1_bit_depth(seq_profile: u8, high_bitdepth: bool, twelve_bit: bool) -> u8 {
    match (seq_profile, high_bitdepth, twelve_bit) {
        (2, true, true) => 12,
        (_, true, _) => 10,
        _ => 8,
    }
}

fn av1_obus(mut data: &[u8], cfg: &mut VideoConfig) -> Option<()> {
    for _ in 0..16 {
        let &header = data.first()?;
        if header & 0x80 != 0 {
            return None; // obu_forbidden_bit
        }
        let obu_type = (header >> 3) & 0x0F;
        let mut pos = 1 + usize::from(header & 0x04 != 0); // obu_extension_flag
        let size = if header & 0x02 != 0 {
            let (size, used) = leb128(data.get(pos..)?)?;
            pos += used;
            usize::try_from(size).ok()?
        } else {
            data.len().checked_sub(pos)?
        };
        let end = pos.checked_add(size)?;
        let payload = data.get(pos..end)?;
        match obu_type {
            1 => {
                av1_sequence_header(payload, cfg);
            }
            5 => av1_metadata(payload, cfg),
            _ => {}
        }
        data = &data[end..];
    }
    Some(())
}

fn av1_metadata(payload: &[u8], cfg: &mut VideoConfig) {
    let Some((metadata_type, used)) = leb128(payload) else {
        return;
    };
    let body = &payload[used..];
    match metadata_type {
        1 | 2 => cfg.static_metadata = true, // METADATA_TYPE_HDR_CLL / HDR_MDCV
        4 => cfg.hdr10plus |= body.starts_with(&HDR10PLUS_T35), // METADATA_TYPE_ITUT_T35
        _ => {}
    }
}

/// AV1 `sequence_header_obu()` through `color_config()`'s colour description.
fn av1_sequence_header(payload: &[u8], cfg: &mut VideoConfig) -> Option<()> {
    let mut r = Bits::plain(payload);
    let seq_profile = r.u(3)? as u8;
    r.skip(1)?; // still_picture
    let reduced_still_picture_header = r.flag()?;
    if reduced_still_picture_header {
        r.skip(5)?; // seq_level_idx[0]
    } else {
        let mut decoder_model_info_present = false;
        let mut buffer_delay_length = 0;
        if r.flag()? {
            // timing_info_present_flag: timing_info()
            r.skip(64)?; // num_units_in_display_tick, time_scale
            if r.flag()? {
                av1_uvlc(&mut r)?; // num_ticks_per_picture_minus_1
            }
            decoder_model_info_present = r.flag()?;
            if decoder_model_info_present {
                buffer_delay_length = r.u(5)? + 1;
                r.skip(32)?; // num_units_in_decoding_tick
                // buffer_removal_time_length_minus_1, frame_presentation_time_length_minus_1
                r.skip(10)?;
            }
        }
        let initial_display_delay_present = r.flag()?;
        let operating_points = r.u(5)? + 1;
        for _ in 0..operating_points {
            r.skip(12)?; // operating_point_idc
            if r.u(5)? > 7 {
                r.skip(1)?; // seq_tier
            }
            if decoder_model_info_present && r.flag()? {
                // operating_parameters_info()
                r.skip(2 * buffer_delay_length + 1)?;
            }
            if initial_display_delay_present && r.flag()? {
                r.skip(4)?; // initial_display_delay_minus_1
            }
        }
    }
    let width_bits = r.u(4)? + 1;
    let height_bits = r.u(4)? + 1;
    r.skip(width_bits + height_bits)?; // max_frame_width_minus_1, max_frame_height_minus_1
    let frame_id_numbers_present = !reduced_still_picture_header && r.flag()?;
    if frame_id_numbers_present {
        r.skip(7)?; // delta_frame_id_length_minus_2, additional_frame_id_length_minus_1
    }
    r.skip(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
    if !reduced_still_picture_header {
        r.skip(4)?; // interintra_compound, masked_compound, warped_motion, dual_filter
        let enable_order_hint = r.flag()?;
        if enable_order_hint {
            r.skip(2)?; // enable_jnt_comp, enable_ref_frame_mvs
        }
        // seq_choose_screen_content_tools ? SELECT : seq_force_screen_content_tools
        let force_screen_content_tools = if r.flag()? { 2 } else { r.u(1)? };
        if force_screen_content_tools > 0 && !r.flag()? {
            r.skip(1)?; // seq_force_integer_mv
        }
        if enable_order_hint {
            r.skip(3)?; // order_hint_bits_minus_1
        }
    }
    r.skip(3)?; // enable_superres, enable_cdef, enable_restoration
    // color_config()
    let high_bitdepth = r.flag()?;
    let twelve_bit = seq_profile == 2 && high_bitdepth && r.flag()?;
    cfg.bit_depth = Some(av1_bit_depth(seq_profile, high_bitdepth, twelve_bit));
    if seq_profile != 1 {
        r.skip(1)?; // mono_chrome
    }
    if r.flag()? {
        cfg.colour = Some(Colour {
            primaries: r.u8()?,
            transfer: r.u8()?,
            matrix: r.u8()?,
        });
    }
    Some(())
}

fn av1_uvlc(r: &mut Bits<'_>) -> Option<()> {
    let mut leading_zeros = 0;
    while !r.flag()? {
        leading_zeros += 1;
        if leading_zeros >= 32 {
            return Some(());
        }
    }
    r.skip(leading_zeros)
}

fn leb128(data: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, &byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

// ---------------------------------------------------------------------------------------
// VP9
// ---------------------------------------------------------------------------------------

/// Parse an MP4 `vpcC` box payload (FullBox header included).
///
/// ```text
/// v1: version(8) flags(24) profile(8) level(8) bitDepth(4) chromaSubsampling(3)
///     videoFullRangeFlag(1) colourPrimaries(8) transferCharacteristics(8)
///     matrixCoefficients(8) codecInitializationDataSize(16) ...
/// v0: ... bitDepth(4) colorSpace(4) ...  (bit depth only)
/// ```
pub fn parse_vpcc(rec: &[u8]) -> Option<VideoConfig> {
    let bit_depth = rec.get(6)? >> 4;
    let mut cfg = VideoConfig {
        bit_depth: matches!(bit_depth, 8 | 10 | 12).then_some(bit_depth),
        ..VideoConfig::default()
    };
    if rec[0] >= 1
        && let Some(c) = rec.get(7..10)
    {
        cfg.colour = Some(Colour {
            primaries: c[0],
            transfer: c[1],
            matrix: c[2],
        });
    }
    Some(cfg)
}

/// Parse Matroska `V_VP9` `CodecPrivate` (codec feature metadata: repeated
/// `ID(8) length(8) value` triples; ID 3 is the bit depth).
pub fn parse_vp9_private(rec: &[u8]) -> Option<VideoConfig> {
    let mut pos = 0usize;
    for _ in 0..16 {
        let id = *rec.get(pos)?;
        let len = usize::from(*rec.get(pos + 1)?);
        let value = rec.get(pos + 2..pos + 2 + len)?;
        if id == 3 && len == 1 && matches!(value[0], 8 | 10 | 12) {
            return Some(VideoConfig {
                bit_depth: Some(value[0]),
                ..VideoConfig::default()
            });
        }
        pos += 2 + len;
    }
    None
}

// ---------------------------------------------------------------------------------------
// Audio helpers
// ---------------------------------------------------------------------------------------

/// Channel count from an MPEG-4 `AudioSpecificConfig` (`channelConfiguration`). Zero
/// (layout in a program config element) and reserved values return `None`. Explicitly
/// signalled Parametric Stereo (object type 29) over a mono core outputs stereo.
pub fn aac_channels(asc: &[u8]) -> Option<u8> {
    let mut r = Bits::plain(asc);
    let mut object_type = r.u(5)?;
    if object_type == 31 {
        object_type = 32 + r.u(6)?;
    }
    if r.u(4)? == 15 {
        r.skip(24)?; // explicit samplingFrequency
    }
    let channels = match r.u(4)? {
        1 if object_type == 29 => 2,
        c @ 1..=6 => c as u8,
        7 | 12 | 14 => 8,
        11 => 7,
        13 => 24,
        _ => return None,
    };
    Some(channels)
}

// ---------------------------------------------------------------------------------------
// Frame rate
// ---------------------------------------------------------------------------------------

/// An exact frame rate from `frames` frames lasting `ticks` ticks of a `timescale`-Hz
/// clock. Rates within rounding of a standard rate snap to it (Matroska writes 23.976
/// fps as 41708333 or 41708334 ns; MP4 at 90 kHz as 3754 ticks); otherwise the exact
/// ratio is reduced. Rates outside 0.01..=1000 fps, or not representable in `u32`, are
/// `None`.
pub fn frame_rate(timescale: u64, ticks: u128, frames: u128) -> Option<(u32, u32)> {
    if timescale == 0 || ticks == 0 || frames == 0 {
        return None;
    }
    let ticks_per_frame = ticks as f64 / frames as f64;
    let seconds_per_frame = ticks_per_frame / timescale as f64;
    if !seconds_per_frame.is_finite() || !(0.001..=100.0).contains(&seconds_per_frame) {
        return None;
    }
    // Rounding: a single duration is off by up to half a tick; an average over a span
    // by up to one tick across the whole span (both ends rounded). Plus 50 ppm of
    // slack, never wider than 450 ppm: neighbouring standard rates (24 vs 24000/1001,
    // 30 vs 30000/1001, ...) sit 1000 ppm apart, so a snap is always to the nearest.
    let rounding = if frames > 1 {
        1.0 / ticks as f64
    } else {
        0.5 / ticks as f64
    };
    let tolerance = (50e-6 + rounding).min(450e-6);
    for (num, den) in STANDARD_RATES {
        let ideal = f64::from(den) / f64::from(num);
        if ((seconds_per_frame - ideal) / ideal).abs() <= tolerance {
            return Some((num, den));
        }
    }
    let num = u128::from(timescale).checked_mul(frames)?;
    let g = gcd(num, ticks);
    Some((u32::try_from(num / g).ok()?, u32::try_from(ticks / g).ok()?))
}

pub fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

// ---------------------------------------------------------------------------------------
// Bit reading
// ---------------------------------------------------------------------------------------

/// MSB-first bit reader. In RBSP mode it drops H.264/H.265 emulation prevention bytes
/// (`0x000003` -> `0x0000`) on the fly, so no de-escaped copy is ever allocated.
pub struct Bits<'a> {
    data: &'a [u8],
    idx: usize,
    zeros: u8,
    rbsp: bool,
    cache: u64,
    cached: u32,
}

impl<'a> Bits<'a> {
    /// Over raw bytes (AV1, MP4 bit fields).
    pub fn plain(data: &'a [u8]) -> Self {
        Self {
            data,
            idx: 0,
            zeros: 0,
            rbsp: false,
            cache: 0,
            cached: 0,
        }
    }

    /// Over an H.264/H.265 NAL unit payload with emulation prevention bytes in place.
    pub fn rbsp(data: &'a [u8]) -> Self {
        Self {
            rbsp: true,
            ..Self::plain(data)
        }
    }

    fn next_byte(&mut self) -> Option<u8> {
        let mut byte = *self.data.get(self.idx)?;
        self.idx += 1;
        if self.rbsp && self.zeros >= 2 && byte == 0x03 {
            self.zeros = 0;
            byte = *self.data.get(self.idx)?;
            self.idx += 1;
        }
        self.zeros = if byte == 0 {
            self.zeros.saturating_add(1)
        } else {
            0
        };
        Some(byte)
    }

    fn refill(&mut self) {
        while self.cached <= 56 {
            let Some(byte) = self.next_byte() else { break };
            self.cache |= u64::from(byte) << (56 - self.cached);
            self.cached += 8;
        }
    }

    /// Read `n <= 32` bits.
    pub fn u(&mut self, n: u32) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if n > 32 {
            return None;
        }
        if self.cached < n {
            self.refill();
            if self.cached < n {
                return None;
            }
        }
        let value = (self.cache >> (64 - n)) as u32;
        self.cache <<= n;
        self.cached -= n;
        Some(value)
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.u(8).map(|v| v as u8)
    }

    pub fn flag(&mut self) -> Option<bool> {
        self.u(1).map(|v| v == 1)
    }

    /// Upper bound on the bits left (emulation prevention bytes still counted).
    pub fn bits_left(&self) -> usize {
        self.cached as usize + 8 * (self.data.len() - self.idx)
    }

    pub fn skip(&mut self, mut n: u32) -> Option<()> {
        if n as usize > self.bits_left() {
            return None;
        }
        while n > 0 {
            let step = n.min(32);
            self.u(step)?;
            n -= step;
        }
        Some(())
    }

    pub fn skip_bytes(&mut self, n: usize) -> Option<()> {
        self.skip(u32::try_from(n.checked_mul(8)?).ok()?)
    }

    /// Unsigned Exp-Golomb, up to 2^32 - 2.
    pub fn ue(&mut self) -> Option<u32> {
        let mut leading_zeros = 0;
        while !self.flag()? {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return None;
            }
        }
        let rest = self.u(leading_zeros)?;
        Some(((1u64 << leading_zeros) - 1 + u64::from(rest)) as u32)
    }

    /// Signed Exp-Golomb.
    pub fn se(&mut self) -> Option<i64> {
        let k = i64::from(self.ue()?);
        Some(if k & 1 == 1 { (k + 1) / 2 } else { -(k / 2) })
    }
}

// ---------------------------------------------------------------------------------------
// Annex B
// ---------------------------------------------------------------------------------------

fn is_annex_b(rec: &[u8]) -> bool {
    rec.starts_with(&[0, 0, 1]) || rec.starts_with(&[0, 0, 0, 1])
}

/// NAL units between `0x000001` start codes.
struct AnnexB<'a> {
    data: &'a [u8],
}

impl<'a> AnnexB<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }
}

impl<'a> Iterator for AnnexB<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let start = find_start_code(self.data)? + 3;
        let rest = &self.data[start..];
        let end = find_start_code(rest).unwrap_or(rest.len());
        let mut nal = &rest[..end];
        while let [head @ .., 0] = nal {
            nal = head; // trailing zero of a 4-byte start code / trailing_zero_8bits
        }
        self.data = &rest[end..];
        Some(nal)
    }
}

fn find_start_code(data: &[u8]) -> Option<usize> {
    data.windows(3).position(|w| w == [0, 0, 1])
}

fn be16(data: &[u8], pos: usize) -> Option<u16> {
    let bytes = data.get(pos..pos.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// MSB-first bit writer that emits an H.264/H.265 NAL payload with emulation
    /// prevention bytes inserted, independently of the reader above.
    #[derive(Default)]
    pub struct BitWriter {
        bits: Vec<bool>,
    }

    impl BitWriter {
        pub fn u(&mut self, n: u32, v: u64) -> &mut Self {
            for i in (0..n).rev() {
                self.bits.push(i < 64 && (v >> i) & 1 == 1);
            }
            self
        }
        pub fn flag(&mut self, b: bool) -> &mut Self {
            self.u(1, u64::from(b))
        }
        pub fn ue(&mut self, v: u64) -> &mut Self {
            let x = v + 1;
            let len = 64 - x.leading_zeros();
            self.u(len - 1, 0).u(len, x)
        }
        pub fn se(&mut self, v: i64) -> &mut Self {
            let mapped = if v > 0 {
                2 * v as u64 - 1
            } else {
                (-2 * v) as u64
            };
            self.ue(mapped)
        }
        /// rbsp_trailing_bits, then bytes with emulation prevention.
        pub fn finish_rbsp(&mut self) -> Vec<u8> {
            self.flag(true);
            while !self.bits.len().is_multiple_of(8) {
                self.flag(false);
            }
            let raw: Vec<u8> = self
                .bits
                .chunks(8)
                .map(|c| c.iter().fold(0u8, |acc, b| (acc << 1) | u8::from(*b)))
                .collect();
            let mut out = Vec::with_capacity(raw.len() + 8);
            let mut zeros = 0;
            for byte in raw {
                if zeros >= 2 && byte <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                out.push(byte);
                zeros = if byte == 0 { zeros + 1 } else { 0 };
            }
            out
        }
    }

    pub fn hex(s: &str) -> Vec<u8> {
        let clean: Vec<u8> = s.bytes().filter(u8::is_ascii_hexdigit).collect();
        clean
            .chunks(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect()
    }

    /// A Main 10 HEVC SPS shaped like real encoder output, with every hard path on:
    /// three temporal sub-layers with sub-layer profile/level, a conformance window
    /// (1920x1088 coded, 1920x1080 shown), explicit scaling lists mixing prediction and
    /// coefficients, PCM, four short-term RPSs of which three use inter-RPS prediction,
    /// long-term pictures, and a VUI with an extended SAR and a colour description.
    pub fn crafted_hevc_sps(primaries: u8, transfer: u8, matrix: u8) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.u(4, 0).u(3, 2).flag(true); // vps id, max_sub_layers_minus1 = 2, nesting
        // profile_tier_level: Main 10, zero-heavy compatibility/constraint bits so the
        // payload needs emulation prevention.
        w.u(2, 0)
            .flag(false)
            .u(5, 2)
            .u(32, 0x2000_0000)
            .u(4, 0b1001)
            .u(43, 0)
            .u(1, 0)
            .u(8, 153);
        w.flag(true).flag(true).flag(false).flag(true); // sub-layer 0: P+L, 1: L only
        w.u(2, 0).u(2, 0).u(2, 0).u(2, 0).u(2, 0).u(2, 0); // reserved_zero_2bits x6
        w.u(88, 0).u(8, 120).u(8, 123); // sub-layer 0 profile + level, sub-layer 1 level
        w.ue(0).ue(1); // sps id, chroma 4:2:0
        w.ue(1920).ue(1088).flag(true).ue(0).ue(0).ue(0).ue(4); // window: bottom 4*2 rows
        w.ue(2).ue(2).ue(4); // bit depths 10/10, log2_max_poc_lsb = 8
        w.flag(true); // sub-layer ordering for all three layers
        for _ in 0..3 {
            w.ue(4).ue(2).ue(5);
        }
        w.ue(0).ue(3).ue(0).ue(3).ue(1).ue(1);
        w.flag(true).flag(true); // scaling lists enabled + explicit data
        for size_id in 0..4u32 {
            let step = if size_id == 3 { 3 } else { 1 };
            let mut matrix_id = 0;
            while matrix_id < 6 {
                if (size_id + matrix_id) % 2 == 0 {
                    w.flag(true);
                    if size_id > 1 {
                        w.se(8);
                    }
                    let coef_num = 64.min(1u32 << (4 + (size_id << 1)));
                    for i in 0..coef_num {
                        w.se(if i % 3 == 0 { -3 } else { 2 });
                    }
                } else {
                    w.flag(false).ue(u64::from(matrix_id.min(1)));
                }
                matrix_id += step;
            }
        }
        w.flag(true).flag(true); // amp, sao
        w.flag(true).u(4, 7).u(4, 7).ue(0).ue(1).flag(false); // pcm
        // Four short-term RPSs (NumDeltaPocs worked by hand, H.265 7-61/7-62):
        //   RPS0 explicit: S0 = {-1, -3}, S1 = {2}                      -> 3 deltas
        //   RPS1 inter, deltaRps = -1 from RPS0: candidates j=0..3 are
        //        -2 (S0[0]-1), -4 (S0[1]-1), +1 (S1[0]-1), -1 (deltaRps); all used
        //        -> S0 = {-1, -2, -4}, S1 = {1}                          -> 4 deltas
        //   RPS2 inter, deltaRps = +2 from RPS1: candidates j=0..4 are
        //        +1, 0, -2, +3, +2; j=1 (0) never counts, j=2 dropped (use_delta=0)
        //        -> S0 = {}, S1 = {1, 2, 3}                              -> 3 deltas
        //   RPS3 inter, deltaRps = -4 from RPS2 (reads 3 + 1 = 4 flag groups):
        //        candidates -3, -2, -1, -4; all used -> S0 = {-1,-2,-3,-4} -> 4 deltas
        w.ue(4);
        w.ue(2).ue(1); // RPS0: two negative, one positive
        w.ue(0).flag(true).ue(1).flag(true); // -1, -3
        w.ue(1).flag(true); // +2
        w.flag(true).flag(true).ue(0); // RPS1: inter, sign -, abs-1 = 0
        for _ in 0..4 {
            w.flag(true);
        }
        w.flag(true).flag(false).ue(1); // RPS2: inter, sign +, abs-1 = 1 (deltaRps 2)
        w.flag(true)
            .flag(true)
            .flag(false)
            .flag(false)
            .flag(true)
            .flag(true);
        w.flag(true).flag(true).ue(3); // RPS3: inter, sign -, abs-1 = 3 (deltaRps -4)
        for _ in 0..4 {
            w.flag(true);
        }
        w.flag(true).ue(2).u(8, 17).flag(true).u(8, 200).flag(false); // 2 long-term refs
        w.flag(true).flag(true); // temporal mvp, strong intra smoothing
        w.flag(true); // vui_parameters_present_flag
        w.flag(true).u(8, 255).u(16, 4).u(16, 3); // extended SAR
        w.flag(true).flag(false); // overscan info
        w.flag(true).u(3, 5).flag(false).flag(true); // video signal type + colour
        w.u(8, u64::from(primaries))
            .u(8, u64::from(transfer))
            .u(8, u64::from(matrix));
        w.flag(false)
            .flag(false)
            .flag(false)
            .flag(false)
            .flag(false)
            .flag(false);
        let mut nal = vec![0x42, 0x01]; // nal_unit_type 33, layer 0, tid 1
        nal.extend(w.finish_rbsp());
        nal
    }

    pub fn hvcc_with_sps(sps: &[u8], extra_nals: &[(u8, Vec<u8>)]) -> Vec<u8> {
        // 23-byte header: Main 10, level 153, 4:2:0, bitDepthLumaMinus8 = 2 at byte 17.
        let mut rec = vec![
            1, 0x02, 0x20, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x99, 0xF0, 0x00, 0xFC, 0xFD,
        ];
        rec.extend([0xFA, 0xFA, 0x00, 0x00, 0x0F, 1 + extra_nals.len() as u8]);
        rec.extend([0xA1, 0x00, 0x01]);
        rec.extend((sps.len() as u16).to_be_bytes());
        rec.extend_from_slice(sps);
        for (nal_type, nal) in extra_nals {
            rec.extend([0x80 | nal_type, 0x00, 0x01]);
            rec.extend((nal.len() as u16).to_be_bytes());
            rec.extend_from_slice(nal);
        }
        rec
    }

    /// The hvcC of a real x265 4.3 HDR10 encode (640x360 Main 10, BT.2020/PQ/BT.2020nc
    /// VUI, mastering display and MaxCLL SEIs) with the 2.4 KB x265 version SEI dropped
    /// from its SEI array. Ground truth from `ffmpeg -bsf:v trace_headers`.
    pub const X265_HDR10_HVCC: &str = "0102200000009000000000003ff000fcfdfafa00000f04\
        200001 0018 40010c01ffff02200000030090000003000003003f959809\
        210001 002c 42010102200000030090000003000003003fa005020169365959a4932bc05a84880482000007d20000bb8010\
        220001 0007 4401c172b46240\
        270002 0009 4e01900403e8019080 001e 4e01891833c286c41d4c0bb884d03e803d13404200989680000003000180";

    /// A real x265 4.3 HLG encode: 642x364 (648x368 coded, conformance window 3/2),
    /// three temporal sub-layers, default scaling lists, full range, BT.2020/HLG.
    pub const X265_HLG_SUBLAYERS_SPS: &str = "42010402200000030090000003000003005a0000a005120171c96d965652b2959649395e02dc244824100000030010000003032080";

    #[test]
    fn real_x265_hdr10_hvcc() {
        let cfg = parse_hvcc(&hex(X265_HDR10_HVCC)).expect("hvcC");
        assert_eq!(cfg.bit_depth, Some(10));
        assert_eq!((cfg.width, cfg.height), (Some(640), Some(360)));
        assert_eq!(
            cfg.colour,
            Some(Colour {
                primaries: 9,
                transfer: 16,
                matrix: 9
            })
        );
        assert!(cfg.static_metadata, "mastering display + MaxCLL SEIs");
        assert!(!cfg.hdr10plus);
    }

    #[test]
    fn real_x265_hlg_sublayers_sps() {
        let cfg = parse_hevc_sps(&hex(X265_HLG_SUBLAYERS_SPS));
        assert_eq!(cfg.bit_depth, Some(10));
        assert_eq!((cfg.width, cfg.height), (Some(642), Some(364)));
        assert_eq!(
            cfg.colour,
            Some(Colour {
                primaries: 9,
                transfer: 18,
                matrix: 9
            })
        );
    }

    #[test]
    fn crafted_sps_with_inter_rps_scaling_lists_pcm_and_long_term() {
        let nal = crafted_hevc_sps(9, 16, 9);
        assert!(
            nal.windows(3).any(|w| w == [0, 0, 3]),
            "fixture exercises emulation prevention"
        );
        let cfg = parse_hevc_sps(&nal);
        assert_eq!(cfg.bit_depth, Some(10));
        assert_eq!((cfg.width, cfg.height), (Some(1920), Some(1080)));
        assert_eq!(
            cfg.colour,
            Some(Colour {
                primaries: 9,
                transfer: 16,
                matrix: 9
            })
        );
    }

    #[test]
    fn inter_rps_derivation_matches_hand_worked_sets() {
        // Re-derive the sets from the crafted SPS's RPS bits in isolation.
        let mut w = BitWriter::default();
        w.ue(2)
            .ue(1)
            .ue(0)
            .flag(true)
            .ue(1)
            .flag(true)
            .ue(1)
            .flag(true);
        w.flag(true).flag(true).ue(0);
        for _ in 0..4 {
            w.flag(true);
        }
        w.flag(true).flag(false).ue(1);
        w.flag(true)
            .flag(true)
            .flag(false)
            .flag(false)
            .flag(true)
            .flag(true);
        let bytes = w.finish_rbsp();
        let mut r = Bits::rbsp(&bytes);
        let rps0 = st_ref_pic_set(&mut r, 0, &Rps::default()).unwrap();
        assert_eq!(
            (&rps0.s0[..rps0.neg], &rps0.s1[..rps0.pos]),
            (&[-1, -3][..], &[2][..])
        );
        let rps1 = st_ref_pic_set(&mut r, 1, &rps0).unwrap();
        assert_eq!(
            (&rps1.s0[..rps1.neg], &rps1.s1[..rps1.pos]),
            (&[-1, -2, -4][..], &[1][..])
        );
        let rps2 = st_ref_pic_set(&mut r, 2, &rps1).unwrap();
        assert_eq!(
            (&rps2.s0[..rps2.neg], &rps2.s1[..rps2.pos]),
            (&[][..], &[1, 2, 3][..])
        );
    }

    #[test]
    fn truncated_sps_keeps_what_it_learned() {
        let nal = crafted_hevc_sps(9, 16, 9);
        let full = parse_hevc_sps(&nal);
        let mut saw_depth_without_colour = false;
        for cut in 0..nal.len() {
            let cfg = parse_hevc_sps(&nal[..cut]);
            if cfg.colour.is_some() {
                assert_eq!(cfg.colour, full.colour);
            } else if cfg.bit_depth == Some(10) {
                saw_depth_without_colour = true;
            }
        }
        assert!(saw_depth_without_colour);
    }

    fn avc_sps(profile: u8, bit_depth_minus8: u64, colour: Option<(u8, u8, u8)>) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.u(8, u64::from(profile)).u(8, 0).u(8, 41).ue(0);
        if AVC_HIGH_FAMILY.contains(&profile) {
            w.ue(1)
                .ue(bit_depth_minus8)
                .ue(bit_depth_minus8)
                .flag(false);
            w.flag(true); // scaling matrices present
            for i in 0..8 {
                w.flag(i == 1 || i == 6);
                if i == 1 {
                    // a 4x4 list that ends early with nextScale == 0
                    w.se(5).se(-13);
                } else if i == 6 {
                    for j in 0..64 {
                        w.se(if j % 2 == 0 { 1 } else { -1 });
                    }
                }
            }
        }
        w.ue(0).ue(0).ue(4).ue(4).flag(false); // frame_num, poc type 0, refs, gaps
        w.ue(119).ue(67).flag(true).flag(true); // 1920x1088, frame_mbs_only, direct8x8
        w.flag(true).ue(0).ue(0).ue(0).ue(4); // crop 8 rows -> 1080
        match colour {
            Some((p, t, m)) => {
                w.flag(true)
                    .flag(false)
                    .flag(false)
                    .flag(true)
                    .u(3, 5)
                    .flag(false)
                    .flag(true);
                w.u(8, u64::from(p))
                    .u(8, u64::from(t))
                    .u(8, u64::from(m))
                    .u(6, 0);
            }
            None => {
                w.flag(false);
            }
        }
        let mut nal = vec![0x67];
        nal.extend(w.finish_rbsp());
        nal
    }

    fn avcc(profile: u8, sps: &[u8], ext_depth_minus8: Option<u8>) -> Vec<u8> {
        let mut rec = vec![1, profile, 0, 41, 0xFF, 0xE1];
        rec.extend((sps.len() as u16).to_be_bytes());
        rec.extend_from_slice(sps);
        rec.extend([1, 0, 4, 0x68, 0xEB, 0xE3, 0xCB]);
        if let Some(d) = ext_depth_minus8 {
            rec.extend([0xFD, 0xF8 | d, 0xF8 | d, 0x00]);
        }
        rec
    }

    #[test]
    fn avcc_high10_is_hi10p_and_high_is_8bit() {
        let hi10 = parse_avcc(&avcc(110, &avc_sps(110, 2, Some((1, 1, 1))), Some(2))).unwrap();
        assert_eq!(hi10.bit_depth, Some(10));
        assert_eq!((hi10.width, hi10.height), (Some(1920), Some(1080)));
        assert_eq!(
            hi10.colour,
            Some(Colour {
                primaries: 1,
                transfer: 1,
                matrix: 1
            })
        );
        let high = parse_avcc(&avcc(100, &avc_sps(100, 0, None), None)).unwrap();
        assert_eq!(high.bit_depth, Some(8));
        assert_eq!(high.colour, None);
        // A truncated SPS falls back to the high-profile extension bytes.
        let sps = avc_sps(110, 2, None);
        let fallback = parse_avcc(&avcc(110, &sps[..4], Some(2))).unwrap();
        assert_eq!(fallback.bit_depth, Some(10));
        // Main profile: 8-bit by definition.
        assert_eq!(
            parse_avcc(&avcc(77, &avc_sps(77, 0, None), None))
                .unwrap()
                .bit_depth,
            Some(8)
        );
    }

    /// Real x264 Hi10P and 8-bit High avcC bodies (640x360) from libx264 via ffmpeg.
    pub const X264_HI10P_AVCC: &str = "016e001effe10019676e001ea6cd940a02ff97011000003e90000bb800f162d96001000668ebe3cb22c0fdfafa00";
    pub const X264_HIGH_AVCC: &str = "0164001effe1001a6764001eacd940a02ff97011000003000100000300320f162d9601000668ebe3cb22c0fdf8f800";

    #[test]
    fn real_x264_avcc() {
        let hi10 = parse_avcc(&hex(X264_HI10P_AVCC)).unwrap();
        assert_eq!(
            (hi10.bit_depth, hi10.width, hi10.height),
            (Some(10), Some(640), Some(360))
        );
        let high = parse_avcc(&hex(X264_HIGH_AVCC)).unwrap();
        assert_eq!(
            (high.bit_depth, high.width, high.height),
            (Some(8), Some(640), Some(360))
        );
    }

    #[test]
    fn annex_b_codec_private_is_accepted() {
        let sps = crafted_hevc_sps(9, 18, 9);
        let mut annex_b = vec![0, 0, 0, 1];
        annex_b.extend(&sps);
        annex_b.extend([0, 0, 1, 0x44, 0x01, 0xC1]);
        let cfg = parse_hvcc(&annex_b).unwrap();
        assert_eq!(cfg.colour.map(|c| c.transfer), Some(TRANSFER_HLG));
    }

    #[test]
    fn hvcc_sei_arrays_detect_hdr10plus_and_alt_transfer() {
        let sps = crafted_hevc_sps(9, 14, 9);
        // prefix SEI: T.35 HDR10+ (type 4) then alternative transfer (147) = HLG
        let mut sei = vec![0x4E, 0x01, 0x04, 0x08];
        sei.extend(HDR10PLUS_T35);
        sei.extend([0x01, 0x00, 0x93, 0x01, 18, 0x80]);
        let cfg = parse_hvcc(&hvcc_with_sps(&sps, &[(39, sei)])).unwrap();
        assert!(cfg.hdr10plus);
        assert_eq!(cfg.alt_transfer, Some(18));
        let class = classify_hdr(&HdrEvidence {
            bitstream: cfg.colour,
            alt_transfer: cfg.alt_transfer,
            ..HdrEvidence::default()
        });
        assert_eq!(class.hdr, HdrFormat::Hlg);
    }

    #[test]
    fn dovi_record_layout() {
        // Profile 8, level 6, rpu+bl, compat 1 (8.1): byte2 = 8<<1 | (6>>5), byte3 = (6&31)<<3 | 0b101
        let p81 = parse_dovi(&[1, 0, 0x10, 0x35, 0x10, 0, 0, 0]).unwrap();
        assert_eq!(
            p81,
            DoviConfig {
                profile: 8,
                rpu_present: true,
                el_present: false,
                bl_present: true,
                bl_compat_id: 1
            }
        );
        // Profile 7, level 6, rpu+el+bl, compat 6
        let p7 = parse_dovi(&[1, 0, 0x0E, 0x37, 0x60]).unwrap();
        assert_eq!((p7.profile, p7.el_present, p7.bl_compat_id), (7, true, 6));
        // Level 32+ sets the low bit of byte 2 without disturbing the profile.
        assert_eq!(parse_dovi(&[1, 0, 0x0B, 0x05, 0x00]).unwrap().profile, 5);
        // Pre-2.1 four-byte record: compatibility id reads 0.
        assert_eq!(parse_dovi(&[1, 0, 0x0A, 0x35]).unwrap().bl_compat_id, 0);
        assert_eq!(
            parse_dovi(&[1, 0, 0x10, 0x30, 0x10]),
            None,
            "no layer present"
        );
        assert_eq!(parse_dovi(&[1, 0, 0x10]), None);
    }

    fn dv(profile: u8, compat: u8, el: bool) -> DoviConfig {
        DoviConfig {
            profile,
            rpu_present: true,
            el_present: el,
            bl_present: true,
            bl_compat_id: compat,
        }
    }

    #[test]
    fn classification_rules() {
        let pq = Some(Colour {
            primaries: 9,
            transfer: 16,
            matrix: 9,
        });
        let cases = [
            (
                HdrEvidence {
                    dovi: Some(dv(5, 0, false)),
                    ..HdrEvidence::default()
                },
                HdrFormat::Dv,
            ),
            (
                HdrEvidence {
                    dovi: Some(dv(7, 6, true)),
                    bitstream: pq,
                    ..HdrEvidence::default()
                },
                HdrFormat::DvHdr10,
            ),
            (
                HdrEvidence {
                    dovi: Some(dv(8, 1, false)),
                    ..HdrEvidence::default()
                },
                HdrFormat::DvHdr10,
            ),
            (
                HdrEvidence {
                    dovi: Some(dv(8, 2, false)),
                    ..HdrEvidence::default()
                },
                HdrFormat::Dv,
            ),
            (
                HdrEvidence {
                    dovi: Some(dv(8, 4, false)),
                    ..HdrEvidence::default()
                },
                HdrFormat::Dv,
            ),
            (
                HdrEvidence {
                    bitstream: pq,
                    hdr10plus: true,
                    ..HdrEvidence::default()
                },
                HdrFormat::Hdr10Plus,
            ),
            (
                HdrEvidence {
                    container: pq,
                    ..HdrEvidence::default()
                },
                HdrFormat::Hdr10,
            ),
            (
                HdrEvidence {
                    bitstream: Some(Colour {
                        primaries: 1,
                        transfer: 1,
                        matrix: 1,
                    }),
                    hdr10plus: true,
                    ..HdrEvidence::default()
                },
                HdrFormat::Sdr,
            ),
        ];
        for (evidence, expected) in cases {
            let class = classify_hdr(&evidence);
            assert_eq!(class.hdr, expected, "{evidence:?}");
            assert!(class.evidence);
        }
        let p7 = classify_hdr(&HdrEvidence {
            dovi: Some(dv(7, 6, true)),
            ..HdrEvidence::default()
        });
        assert_eq!(
            (p7.dv_profile, p7.dv_bl_compat, p7.dv_has_el),
            (Some(7), Some(6), true)
        );
        // A DV record without an RPU is not Dolby Vision: the base layer decides.
        let no_rpu = DoviConfig {
            rpu_present: false,
            ..dv(8, 1, false)
        };
        let base = classify_hdr(&HdrEvidence {
            dovi: Some(no_rpu),
            container: pq,
            ..HdrEvidence::default()
        });
        assert_eq!((base.hdr, base.dv_profile), (HdrFormat::Hdr10, None));
        // Unknown vs verified SDR.
        assert!(
            !classify_hdr(&HdrEvidence {
                bit_depth: Some(10),
                ..HdrEvidence::default()
            })
            .evidence
        );
        assert!(
            classify_hdr(&HdrEvidence {
                bit_depth: Some(8),
                ..HdrEvidence::default()
            })
            .evidence
        );
        let mastered_8bit = HdrEvidence {
            bit_depth: Some(8),
            static_metadata: true,
            ..HdrEvidence::default()
        };
        assert!(
            !classify_hdr(&mastered_8bit).evidence,
            "HDR metadata vetoes inferred SDR"
        );
        let unspecified = HdrEvidence {
            bitstream: Some(Colour::UNSPECIFIED),
            ..HdrEvidence::default()
        };
        assert!(!classify_hdr(&unspecified).evidence);
    }

    #[test]
    fn av1c_bit_depth_and_sequence_header_colour() {
        // seq_profile 0, high_bitdepth -> 10-bit; no config OBUs.
        assert_eq!(
            parse_av1c(&[0x81, 0x08, 0x4C, 0x00]).unwrap().bit_depth,
            Some(10)
        );
        assert_eq!(
            parse_av1c(&[0x81, 0x48, 0x60, 0x00]).unwrap().bit_depth,
            Some(12)
        );
        assert_eq!(
            parse_av1c(&[0x81, 0x08, 0x0C, 0x00]).unwrap().bit_depth,
            Some(8)
        );
        assert_eq!(parse_av1c(&[0x01, 0x08, 0x4C, 0x00]), None, "marker bit");
        // Sequence header OBU: profile 0, not reduced, no timing, 1 operating point,
        // 16-bit dimensions, order hints, then color_config with BT.2020/PQ.
        let mut w = BitWriter::default();
        w.u(3, 0)
            .flag(false)
            .flag(false)
            .flag(false)
            .flag(false)
            .u(5, 0);
        w.u(12, 0).u(5, 8).flag(false); // op 0: level 8 (> 7) reads seq_tier
        w.u(4, 15).u(4, 15).u(16, 3839).u(16, 2159).flag(false);
        w.flag(false).flag(true).flag(true);
        w.flag(true)
            .flag(true)
            .flag(true)
            .flag(true)
            .flag(true)
            .flag(true)
            .flag(true);
        w.flag(true).flag(true).u(3, 6); // choose screen content + integer mv, order hint bits
        w.flag(false).flag(true).flag(true);
        w.flag(true)
            .flag(false)
            .flag(true)
            .u(8, 9)
            .u(8, 16)
            .u(8, 9)
            .flag(false);
        let mut payload: Vec<u8> = Vec::new();
        let bits = std::mem::take(&mut w.bits);
        for chunk in bits.chunks(8) {
            let mut byte = 0u8;
            for (i, b) in chunk.iter().enumerate() {
                byte |= u8::from(*b) << (7 - i);
            }
            payload.push(byte);
        }
        let mut rec = vec![0x81, 0x08, 0x4C, 0x00, 0x0A, payload.len() as u8];
        rec.extend(&payload);
        // metadata OBU: ITU-T T.35 HDR10+
        rec.extend([0x2A, 0x08, 0x04]);
        rec.extend(HDR10PLUS_T35);
        rec.push(0x01);
        let cfg = parse_av1c(&rec).unwrap();
        assert_eq!(cfg.bit_depth, Some(10));
        assert_eq!(
            cfg.colour,
            Some(Colour {
                primaries: 9,
                transfer: 16,
                matrix: 9
            })
        );
        assert!(cfg.hdr10plus);
    }

    /// A real SVT-AV1 4.2 av1C (10-bit, BT.2020/PQ/BT.2020nc in the sequence header OBU).
    const SVTAV1_PQ_AV1C: &str = "81014c000a0f0200000d2627fb3805f0a122012080";

    #[test]
    fn real_svtav1_av1c() {
        let cfg = parse_av1c(&hex(SVTAV1_PQ_AV1C)).unwrap();
        assert_eq!(cfg.bit_depth, Some(10));
        assert_eq!(
            cfg.colour,
            Some(Colour {
                primaries: 9,
                transfer: 16,
                matrix: 9
            })
        );
    }

    #[test]
    fn vp9_records() {
        let v1 = parse_vpcc(&[1, 0, 0, 0, 2, 40, 0xA2, 9, 16, 9, 0, 0]).unwrap();
        assert_eq!(v1.bit_depth, Some(10));
        assert_eq!(v1.colour.map(|c| c.transfer), Some(16));
        assert_eq!(
            parse_vp9_private(&[1, 1, 2, 3, 1, 10]).unwrap().bit_depth,
            Some(10)
        );
        assert_eq!(parse_vp9_private(&[1, 1, 0]), None);
    }

    #[test]
    fn frame_rate_snapping() {
        let ns = |d: u128| frame_rate(1_000_000_000, d, 1);
        assert_eq!(ns(41_708_333), Some((24000, 1001)));
        assert_eq!(ns(41_708_334), Some((24000, 1001)));
        assert_eq!(ns(41_666_667), Some((24, 1)));
        assert_eq!(ns(40_000_000), Some((25, 1)));
        assert_eq!(ns(33_366_667), Some((30000, 1001)));
        assert_eq!(ns(33_366_666), Some((30000, 1001)));
        assert_eq!(ns(16_683_333), Some((60000, 1001)));
        assert_eq!(ns(20_000_000), Some((50, 1)));
        assert_eq!(ns(41_708_000), Some((24000, 1001)), "microsecond-rounded");
        assert_eq!(ns(80_000_000), Some((25, 2)), "12.5 fps reduces exactly");
        assert_eq!(ns(0), None);
        assert_eq!(ns(1), None, "absurd rate");
        assert_eq!(frame_rate(90_000, 3754, 1), Some((24000, 1001)));
        assert_eq!(frame_rate(24_000, 1001, 1), Some((24000, 1001)));
        assert_eq!(
            frame_rate(1000, 42, 1),
            Some((500, 21)),
            "coarse ms clock does not snap"
        );
        assert_eq!(
            frame_rate(1000, 41_708, 1000),
            Some((24000, 1001)),
            "averaged"
        );
        // A 1 s ms-clock clip: 23 intervals over 959 ms (ffmpeg remux of a 23.976 MKV).
        assert_eq!(
            frame_rate(1000, 959, 23),
            Some((24000, 1001)),
            "span rounding"
        );
        assert_eq!(frame_rate(1000, 1000, 24), Some((24, 1)));
    }

    #[test]
    fn aac_asc_channels() {
        assert_eq!(aac_channels(&[0x12, 0x10]), Some(2)); // AAC-LC 44.1k stereo
        assert_eq!(aac_channels(&[0x11, 0xB0]), Some(6)); // AAC-LC 48k 5.1
        assert_eq!(aac_channels(&[0x11, 0xB8]), Some(8)); // 7.1
        assert_eq!(aac_channels(&[0xEB, 0x09, 0x88]), Some(2)); // PS (29) over mono
        assert_eq!(aac_channels(&[0x11, 0x80]), None); // PCE layout
    }

    #[test]
    fn bit_reader_never_panics_on_garbage() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut buf = [0u8; 96];
        for _ in 0..4000 {
            for byte in &mut buf {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *byte = state as u8;
            }
            let len = (state % 97) as usize;
            let data = &buf[..len];
            let _ = parse_hvcc(data);
            let _ = parse_avcc(data);
            let _ = parse_av1c(data);
            let _ = parse_hevc_sps(data);
            let _ = parse_avc_sps(data);
            let _ = parse_dovi(data);
            let _ = parse_vpcc(data);
            let _ = parse_vp9_private(data);
            let _ = aac_channels(data);
        }
    }
}
