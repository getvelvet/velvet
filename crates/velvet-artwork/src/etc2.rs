//! Hardware-native ETC2 (`GL_COMPRESSED_RGB8_ETC2`) texture encoder, spec-exact
//! 5-mode decoder, and compact `VET2` mip-chain container for TV clients.
//!
//! Container layout (16-byte little-endian header, 8-byte aligned payload):
//! - `0..4`:   magic `b"VET2"`
//! - `4`:      `version` (`ETC2_CONTAINER_VERSION`)
//! - `5`:      `format` (`ETC2_FORMAT_RGB8_ETC2`, maps to `GL_COMPRESSED_RGB8_ETC2 = 0x9274`)
//! - `6`:      `levels` (`1..=13`; `1` for backdrops, full chain to `1x1` otherwise)
//! - `7`:      `flags` (`0`, reserved)
//! - `8..10`:  `width` (`u16`, `1..=4096`)
//! - `10..12`: `height` (`u16`, `1..=4096`)
//! - `12..16`: `payload_len` (`u32`, exact sum of all mip level byte sizes)
//! - `16..`:   concatenated ETC2 RGB8 mip levels, level 0 first.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use image::RgbImage;

use crate::{ArtworkVariant, MAX_ARTWORK_DIMENSION};

pub const ETC2_MAGIC: [u8; 4] = *b"VET2";
pub const ETC2_CONTAINER_VERSION: u8 = 1;
pub const ETC2_FORMAT_RGB8_ETC2: u8 = 1;
pub const ETC2_HEADER_BYTES: usize = 16;
pub const GL_COMPRESSED_RGB8_ETC2: u32 = 0x9274;
pub const ETC2_CONTENT_TYPE: &str = "application/vnd.velvet.etc2";

/// ETC1/ETC2 Individual & Differential luminance modifier tables (Khronos ES 3.0 Table C.2).
/// Indexed by `(msb, lsb)`: `0 => +small`, `1 => +large`, `2 => -small`, `3 => -large`.
pub const MODIFIER_TABLES: [[i32; 4]; 8] = [
    [2, 8, -2, -8],
    [5, 17, -5, -17],
    [9, 29, -9, -29],
    [13, 42, -13, -42],
    [18, 60, -18, -60],
    [24, 80, -24, -80],
    [33, 106, -33, -106],
    [47, 183, -47, -183],
];

/// ETC2 T-mode and H-mode distance table (Khronos ES 3.0 Table C.3).
pub const DISTANCE_TABLE: [i32; 8] = [3, 6, 11, 16, 23, 32, 41, 64];

/// Tempered luma-leaning RGB error weights (keeps red saturation crisp while prioritizing luma).
const W_R: i64 = 3;
const W_G: i64 = 5;
const W_B: i64 = 2;

/// Block-search thresholds, exposed so `examples/etc2_bench.rs` can sweep them
/// in-process. Production callers always get [`Etc2Tuning::DEFAULT`]; the
/// fields are not a stable API.
///
/// Error thresholds are in the encoder's weighted squared-error units
/// (`3R + 5G + 2B`). The `*_exit` / `*_tier` values are per in-bounds pixel.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Etc2Tuning {
    /// Accept the planar fit outright at or below this error per pixel.
    pub planar_exit: i64,
    /// At or below this planar error per pixel, search only the two narrowest
    /// modifier tables.
    pub narrow_tier: i64,
    /// In the narrow tier, stop at a differential fit at or below this error
    /// per pixel.
    pub diff_exit: i64,
    /// Try T and H modes when the best block error (not per pixel) exceeds this.
    pub th_trigger: i64,
    /// 2-means refinement passes for the T/H endpoints.
    pub kmeans_iters: u8,
    /// Skip the individual-mode trial when the differential deltas were not
    /// clamped: `0` never, `1` always, `2` only outside the narrow tier.
    pub skip_individual: u8,
    /// Try only one flip orientation when its sub-block means are separated
    /// by more than this percentage over the other orientation's (`0` = off).
    pub flip_margin_pct: u32,
    /// Apply `flip_margin_pct` only outside the narrow tier.
    pub flip_wide_only: bool,
    /// Replicate edge pixels into the padding of border blocks, so they take
    /// the full-block (SIMD-capable) path.
    pub replicate_edges: bool,
    /// Use the portable encoder even when a SIMD backend is available.
    pub force_scalar: bool,
}

impl Etc2Tuning {
    /// Pareto pick from the `etc2_bench` sweeps: against [`Self::LEGACY`] it is
    /// faster and at least as good on every quality metric of both corpora.
    /// Skipping the individual trial and one flip orientation on high-error
    /// blocks pays for a much lower T/H trigger, which is where the PSNR comes
    /// from; low-error (grain) blocks keep the full flip search.
    pub const DEFAULT: Self = Self {
        planar_exit: 45,
        narrow_tier: 340,
        diff_exit: 70,
        th_trigger: 4_000,
        kmeans_iters: 2,
        skip_individual: 2,
        flip_margin_pct: 300,
        flip_wide_only: true,
        replicate_edges: true,
        force_scalar: false,
    };

    /// The exhaustive search this encoder shipped with: the frozen baseline.
    pub const LEGACY: Self = Self {
        planar_exit: 40,
        narrow_tier: 160,
        diff_exit: 85,
        th_trigger: 12_000,
        kmeans_iters: 2,
        skip_individual: 0,
        flip_margin_pct: 0,
        flip_wide_only: false,
        replicate_edges: false,
        force_scalar: false,
    };
}

/// Deterministic search-work counters. They depend only on the input and the
/// tuning, never on the backend, so scalar and SIMD runs must agree.
#[doc(hidden)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Etc2Stats {
    /// Sub-block pair scorings (one per differential or individual trial).
    pub pair_evals: u64,
    /// Blocks that went on to the T/H search.
    pub th_blocks: u64,
}

/// Search state shared by every block of one encode.
struct Ctx<'a> {
    tuning: &'a Etc2Tuning,
    stats: &'a mut Etc2Stats,
}

/// Backend used for full blocks: `0` scalar, `1` AVX2, `2` NEON.
#[doc(hidden)]
pub fn etc2_backend_id(force_scalar: bool) -> u8 {
    if !force_scalar && simd::available() {
        simd::BACKEND_ID
    } else {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Etc2Header {
    pub version: u8,
    pub format: u8,
    pub levels: u8,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub payload_len: u32,
}

/// Sibling `.etc2` cache path alongside the `.webp`-named JPEG cache file.
pub fn etc2_cache_path(jpeg_cache_path: &Path) -> PathBuf {
    jpeg_cache_path.with_extension("etc2")
}

/// Delete any stale `.etc2` sibling when its source artwork file is rewritten.
pub fn invalidate_etc2_sibling(jpeg_cache_path: &Path) {
    let _ = std::fs::remove_file(etc2_cache_path(jpeg_cache_path));
}

/// Atomically persist a `VET2` sibling next to `jpeg_cache_path` only if the
/// source file on disk still matches `expected_source` (prevents an in-flight
/// encode from restoring a stale `.etc2` after source replacement).
pub fn publish_etc2_sibling_if_unchanged(
    jpeg_cache_path: &Path,
    expected_source: &[u8],
    bytes: &[u8],
) -> Result<bool> {
    let _guard = crate::artwork_path_lock(jpeg_cache_path);
    match std::fs::read(jpeg_cache_path) {
        Ok(current) if current == expected_source => {
            crate::write_atomic(&etc2_cache_path(jpeg_cache_path), bytes)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Atomically persist a `VET2` sibling next to `jpeg_cache_path`.
pub fn write_etc2_sibling(jpeg_cache_path: &Path, bytes: &[u8]) -> Result<()> {
    let _guard = crate::artwork_path_lock(jpeg_cache_path);
    crate::write_atomic(&etc2_cache_path(jpeg_cache_path), bytes)
}

pub fn etc2_level_count(width: u32, height: u32, mipmaps: bool) -> u8 {
    if !mipmaps || width == 0 || height == 0 {
        return 1;
    }
    let max_dim = width.max(height);
    (32 - max_dim.leading_zeros()) as u8
}

pub fn etc2_level_bytes(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_ARTWORK_DIMENSION || height > MAX_ARTWORK_DIMENSION
    {
        return None;
    }
    let bx = usize::try_from(width.div_ceil(4)).ok()?;
    let by = usize::try_from(height.div_ceil(4)).ok()?;
    bx.checked_mul(by)?.checked_mul(8)
}

pub fn etc2_payload_len(width: u32, height: u32, levels: u8) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_ARTWORK_DIMENSION || height > MAX_ARTWORK_DIMENSION
    {
        return None;
    }
    let max_levels = etc2_level_count(width, height, true);
    if levels == 0 || levels > max_levels {
        return None;
    }
    let mut total: usize = 0;
    let mut w = width;
    let mut h = height;
    for _ in 0..levels {
        total = total.checked_add(etc2_level_bytes(w, h)?)?;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    Some(total)
}

pub fn parse_container_header(bytes: &[u8]) -> Option<Etc2Header> {
    if bytes.len() < ETC2_HEADER_BYTES || bytes[0..4] != ETC2_MAGIC {
        return None;
    }
    let version = bytes[4];
    let format = bytes[5];
    let levels = bytes[6];
    let flags = bytes[7];
    let width = u16::from_le_bytes([bytes[8], bytes[9]]);
    let height = u16::from_le_bytes([bytes[10], bytes[11]]);
    let payload_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if version != ETC2_CONTAINER_VERSION || format != ETC2_FORMAT_RGB8_ETC2 || flags != 0 {
        return None;
    }
    let expected = etc2_payload_len(u32::from(width), u32::from(height), levels)?;
    if usize::try_from(payload_len).ok()? != expected || bytes.len() != ETC2_HEADER_BYTES + expected
    {
        return None;
    }
    Some(Etc2Header {
        version,
        format,
        levels,
        flags,
        width,
        height,
        payload_len,
    })
}

/// Validates a cached `.etc2` container file on disk.
pub fn is_valid_container(bytes: &[u8]) -> bool {
    parse_container_header(bytes).is_some()
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn extend_4to8(v: u32) -> i32 {
    ((v << 4) | v) as i32
}

#[inline]
fn extend_5to8(v: u32) -> i32 {
    ((v << 3) | (v >> 2)) as i32
}

#[inline]
fn extend_6to8(v: u32) -> i32 {
    ((v << 2) | (v >> 4)) as i32
}

#[inline]
fn extend_7to8(v: u32) -> i32 {
    ((v << 1) | (v >> 6)) as i32
}

#[inline]
fn sign_extend_3(v: u32) -> i32 {
    let v = (v & 7) as i32;
    if v >= 4 { v - 8 } else { v }
}

/// Spec-exact Khronos OpenGL ES 3.0 ETC2 RGB8 block decoder (all 5 modes).
/// Returns 16 RGB pixels in row-major order (`y * 4 + x`).
pub fn decode_block(block: [u8; 8]) -> [[u8; 3]; 16] {
    let bits = u64::from_be_bytes(block);
    let hi = (bits >> 32) as u32;
    let lo = bits as u32;
    let diff = (hi & 2) != 0;
    let flip = (hi & 1) != 0;

    if !diff {
        let r1 = extend_4to8((hi >> 28) & 15);
        let r2 = extend_4to8((hi >> 24) & 15);
        let g1 = extend_4to8((hi >> 20) & 15);
        let g2 = extend_4to8((hi >> 16) & 15);
        let b1 = extend_4to8((hi >> 12) & 15);
        let b2 = extend_4to8((hi >> 8) & 15);
        let cw1 = ((hi >> 5) & 7) as usize;
        let cw2 = ((hi >> 2) & 7) as usize;
        return decode_etc1([r1, g1, b1], [r2, g2, b2], cw1, cw2, flip, lo);
    }

    let r_base = ((hi >> 27) & 31) as i32;
    let dr = sign_extend_3((hi >> 24) & 7);
    let g_base = ((hi >> 19) & 31) as i32;
    let dg = sign_extend_3((hi >> 16) & 7);
    let b_base = ((hi >> 11) & 31) as i32;
    let db = sign_extend_3((hi >> 8) & 7);

    if !(0..=31).contains(&(r_base + dr)) {
        // T-mode
        let r1 = extend_4to8((((hi >> 27) & 3) << 2) | ((hi >> 24) & 3));
        let g1 = extend_4to8((hi >> 20) & 15);
        let b1 = extend_4to8((hi >> 16) & 15);
        let r2 = extend_4to8((hi >> 12) & 15);
        let g2 = extend_4to8((hi >> 8) & 15);
        let b2 = extend_4to8((hi >> 4) & 15);
        let d_idx = ((((hi >> 2) & 3) << 1) | (hi & 1)) as usize;
        let d = DISTANCE_TABLE[d_idx];
        let palette = [
            [clamp_u8(r1), clamp_u8(g1), clamp_u8(b1)],
            [clamp_u8(r2 + d), clamp_u8(g2 + d), clamp_u8(b2 + d)],
            [clamp_u8(r2), clamp_u8(g2), clamp_u8(b2)],
            [clamp_u8(r2 - d), clamp_u8(g2 - d), clamp_u8(b2 - d)],
        ];
        return decode_palette(palette, lo);
    }

    if !(0..=31).contains(&(g_base + dg)) {
        // H-mode
        let r1 = extend_4to8((hi >> 27) & 15);
        let g1 = extend_4to8((((hi >> 24) & 7) << 1) | ((hi >> 20) & 1));
        let b1 = extend_4to8((((hi >> 19) & 1) << 3) | ((hi >> 15) & 7));
        let r2 = extend_4to8((hi >> 11) & 15);
        let g2 = extend_4to8((hi >> 7) & 15);
        let b2 = extend_4to8((hi >> 3) & 15);
        let c1_val = (r1 << 16) | (g1 << 8) | b1;
        let c2_val = (r2 << 16) | (g2 << 8) | b2;
        let dc = u32::from(c1_val >= c2_val);
        let d_idx = ((((hi >> 2) & 1) << 2) | ((hi & 1) << 1) | dc) as usize;
        let d = DISTANCE_TABLE[d_idx];
        let palette = [
            [clamp_u8(r1 + d), clamp_u8(g1 + d), clamp_u8(b1 + d)],
            [clamp_u8(r1 - d), clamp_u8(g1 - d), clamp_u8(b1 - d)],
            [clamp_u8(r2 + d), clamp_u8(g2 + d), clamp_u8(b2 + d)],
            [clamp_u8(r2 - d), clamp_u8(g2 - d), clamp_u8(b2 - d)],
        ];
        return decode_palette(palette, lo);
    }

    if !(0..=31).contains(&(b_base + db)) {
        // Planar mode
        let ro = extend_6to8(((bits >> 57) & 63) as u32);
        let go = extend_7to8(((((bits >> 56) & 1) << 6) | ((bits >> 49) & 63)) as u32);
        let bo = extend_6to8(
            ((((bits >> 48) & 1) << 5) | (((bits >> 43) & 3) << 3) | ((bits >> 39) & 7)) as u32,
        );
        let rh = extend_6to8(((((bits >> 34) & 31) << 1) | ((bits >> 32) & 1)) as u32);
        let gh = extend_7to8(((bits >> 25) & 127) as u32);
        let bh = extend_6to8(((bits >> 19) & 63) as u32);
        let rv = extend_6to8(((bits >> 13) & 63) as u32);
        let gv = extend_7to8(((bits >> 6) & 127) as u32);
        let bv = extend_6to8((bits & 63) as u32);

        let mut out = [[0u8; 3]; 16];
        for y in 0..4usize {
            let yi = y as i32;
            for x in 0..4usize {
                let xi = x as i32;
                let r = (xi * (rh - ro) + yi * (rv - ro) + 4 * ro + 2) >> 2;
                let g = (xi * (gh - go) + yi * (gv - go) + 4 * go + 2) >> 2;
                let b = (xi * (bh - bo) + yi * (bv - bo) + 4 * bo + 2) >> 2;
                out[y * 4 + x] = [clamp_u8(r), clamp_u8(g), clamp_u8(b)];
            }
        }
        return out;
    }

    // Differential mode
    let r1 = extend_5to8(r_base as u32);
    let g1 = extend_5to8(g_base as u32);
    let b1 = extend_5to8(b_base as u32);
    let r2 = extend_5to8((r_base + dr) as u32);
    let g2 = extend_5to8((g_base + dg) as u32);
    let b2 = extend_5to8((b_base + db) as u32);
    let cw1 = ((hi >> 5) & 7) as usize;
    let cw2 = ((hi >> 2) & 7) as usize;
    decode_etc1([r1, g1, b1], [r2, g2, b2], cw1, cw2, flip, lo)
}

#[inline]
fn decode_etc1(
    c1: [i32; 3],
    c2: [i32; 3],
    cw1: usize,
    cw2: usize,
    flip: bool,
    lo: u32,
) -> [[u8; 3]; 16] {
    let mut out = [[0u8; 3]; 16];
    for y in 0..4usize {
        for x in 0..4usize {
            let sub2 = if flip { y >= 2 } else { x >= 2 };
            let base = if sub2 { c2 } else { c1 };
            let cw = if sub2 { cw2 } else { cw1 };
            let bit = x * 4 + y;
            let lsb = (lo >> bit) & 1;
            let msb = (lo >> (bit + 16)) & 1;
            let idx = ((msb << 1) | lsb) as usize;
            let m = MODIFIER_TABLES[cw][idx];
            out[y * 4 + x] = [
                clamp_u8(base[0] + m),
                clamp_u8(base[1] + m),
                clamp_u8(base[2] + m),
            ];
        }
    }
    out
}

#[inline]
fn decode_palette(palette: [[u8; 3]; 4], lo: u32) -> [[u8; 3]; 16] {
    let mut out = [[0u8; 3]; 16];
    for y in 0..4usize {
        for x in 0..4usize {
            let bit = x * 4 + y;
            let lsb = (lo >> bit) & 1;
            let msb = (lo >> (bit + 16)) & 1;
            out[y * 4 + x] = palette[((msb << 1) | lsb) as usize];
        }
    }
    out
}

/// Decodes an entire ETC2 RGB8 mip level into tightly packed RGB8 bytes.
pub fn decode_level(encoded: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let expected = etc2_level_bytes(width, height)?;
    if encoded.len() != expected {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let bx = w.div_ceil(4);
    let by = h.div_ceil(4);
    let mut out = vec![0u8; w * h * 3];
    for ty in 0..by {
        for tx in 0..bx {
            let off = (ty * bx + tx) * 8;
            let blk: [u8; 8] = encoded[off..off + 8].try_into().ok()?;
            let pix = decode_block(blk);
            for py in 0..4 {
                let y = ty * 4 + py;
                if y >= h {
                    break;
                }
                for px in 0..4 {
                    let x = tx * 4 + px;
                    if x >= w {
                        break;
                    }
                    let dst = (y * w + x) * 3;
                    out[dst..dst + 3].copy_from_slice(&pix[py * 4 + px]);
                }
            }
        }
    }
    Some(out)
}

#[inline]
fn pixel_err(a: [i32; 3], b: [i32; 3]) -> i64 {
    let dr = i64::from(a[0] - b[0]);
    let dg = i64::from(a[1] - b[1]);
    let db = i64::from(a[2] - b[2]);
    W_R * dr * dr + W_G * dg * dg + W_B * db * db
}

#[inline]
fn quant_4(v: i32) -> u32 {
    ((v.clamp(0, 255) * 15 + 128) / 255) as u32
}

#[inline]
fn quant_5(v: i32) -> u32 {
    ((v.clamp(0, 255) * 31 + 128) / 255) as u32
}

#[inline]
fn quant_6(v: i32) -> u32 {
    ((v.clamp(0, 255) * 63 + 128) / 255) as u32
}

#[inline]
fn quant_7(v: i32) -> u32 {
    ((v.clamp(0, 255) * 127 + 128) / 255) as u32
}

/// Pack a Planar block, ensuring `B + dB` overflows `0..=31` while `R + dR` and `G + dG` stay in `0..=31`.
fn pack_planar(o: [u32; 3], h: [u32; 3], v: [u32; 3]) -> [u8; 8] {
    let [ro, go, bo] = o;
    let [rh, gh, bh] = h;
    let [rv, gv, bv] = v;
    // Choose valid non-overflowing R+dR and G+dG bits, and force B+dB overflow via bit 47..40.
    // Planar layout in hi (bits 63..32):
    //   63:     unused (must keep R+dR in 0..=31)
    //   62..57: RO (6b)
    //   56:     GO1 (1b)
    //   55:     unused (must keep G+dG in 0..=31)
    //   54..49: GO2 (6b)
    //   48:     BO1 (1b)
    //   47..45: unused (must cause B+dB overflow!)
    //   44..43: BO2 (2b)
    //   42:     unused (part of B_base / dB)
    //   41..39: BO3 (3b)
    //   38..34: RH1 (5b)
    //   33:     diff = 1
    //   32:     RH2 (1b)
    let mut hi: u32 = ((ro & 63) << 25)
        | (((go >> 6) & 1) << 24)
        | ((go & 63) << 17)
        | (((bo >> 5) & 1) << 16)
        | (((bo >> 3) & 3) << 11)
        | ((bo & 7) << 7)
        | (((rh >> 1) & 31) << 2)
        | 2
        | (rh & 1);

    // Branchless fix-ups (the conditions are data-dependent and mispredict).
    // Bit 63 (hi bit 31) keeps R_base + dR in 0..=31: the 4-bit base plus a
    // 3-bit signed delta can only underflow, and the extra 16 repairs it.
    let dr = (((hi >> 24) & 7) ^ 4) as i32 - 4;
    let r_lo4 = ((hi >> 27) & 15) as i32;
    hi |= u32::from(r_lo4 + dr < 0) << 31;
    // Bit 55 (hi bit 23) likewise keeps G_base + dG in 0..=31.
    let dg = (((hi >> 16) & 7) ^ 4) as i32 - 4;
    let g_lo4 = ((hi >> 19) & 15) as i32;
    hi |= u32::from(g_lo4 + dg < 0) << 23;
    // Bits 47..45 (hi bits 15..13) or bit 42 (hi bit 10) force B_base + dB
    // outside 0..=31: a negative dB below a small base, else a base of 28..=31
    // with a non-negative dB (bo2 + db_lo2 >= 4 implies db_lo2 >= 1).
    let bo2 = (bo >> 3) & 3;
    let db_lo2 = (bo >> 1) & 3;
    let neg = u32::from(bo2 + db_lo2 < 4);
    hi |= (neg << 10) | ((neg ^ 1) * (7 << 13));

    let lo: u32 =
        ((gh & 127) << 25) | ((bh & 63) << 19) | ((rv & 63) << 13) | ((gv & 127) << 6) | (bv & 63);
    (((hi as u64) << 32) | (lo as u64)).to_be_bytes()
}

/// Pack a T-mode block (overflowing R+dR).
fn pack_t(c1: [u32; 3], c2: [u32; 3], d_idx: usize, lo: u32) -> [u8; 8] {
    let [r1, g1, b1] = c1;
    let [r2, g2, b2] = c2;
    let r1a = (r1 >> 2) & 3;
    let r1b = r1 & 3;
    // Choose unused bits 63..61 (hi[31..29]) and bit 58 (hi[26]) so R_base + dR overflows 0..=31!
    // R_base = (u3 << 2) | r1a, dR = sign_extend_3((bit26 << 2) | r1b).
    let (u3, bit26) = if (r1a as i32) + (r1b as i32 - 4) < 0 {
        (0u32, 1u32)
    } else {
        (7u32, 0u32)
    };
    let hi: u32 = (u3 << 29)
        | (r1a << 27)
        | (bit26 << 26)
        | (r1b << 24)
        | ((g1 & 15) << 20)
        | ((b1 & 15) << 16)
        | ((r2 & 15) << 12)
        | ((g2 & 15) << 8)
        | ((b2 & 15) << 4)
        | ((((d_idx as u32) >> 1) & 3) << 2)
        | 2
        | ((d_idx as u32) & 1);
    (((hi as u64) << 32) | (lo as u64)).to_be_bytes()
}

/// Pack an H-mode block (keeping R+dR valid, overflowing G+dG).
fn pack_h(c1: [u32; 3], c2: [u32; 3], d_idx: usize, lo: u32) -> [u8; 8] {
    let [r1, g1, b1] = c1;
    let [r2, g2, b2] = c2;
    let g1a = (g1 >> 1) & 7;
    let g1b = g1 & 1;
    let b1a = (b1 >> 3) & 1;
    let b1b = b1 & 7;
    // R_base = (bit31 << 4) | r1, dR = sign_extend_3(g1a)
    let dr = sign_extend_3(g1a);
    let bit31 = u32::from(!(0..=31).contains(&((r1 as i32) + dr)));
    // G_base = (u3 << 2) | (g1b << 1) | b1a, dG = sign_extend_3(b1b)
    // Wait: G_base is hi[23..19] = (hi[23..21] << 2) | (g1b << 1) | b1a; dG is hi[18..16] = (hi[18] << 2) | (b1b >> 1).
    let g_lo2 = (g1b << 1) | b1a;
    let dg_lo2 = (b1b >> 1) & 3;
    // Force G_base + dG outside 0..=31 using hi[23..21] (3b) and hi[18] (1b):
    let (u3, bit18) = if (g_lo2 as i32) + (dg_lo2 as i32 - 4) < 0 {
        (0u32, 1u32)
    } else {
        (7u32, 0u32)
    };
    let hi: u32 = (bit31 << 31)
        | ((r1 & 15) << 27)
        | (g1a << 24)
        | (u3 << 21)
        | (g1b << 20)
        | (b1a << 19)
        | (bit18 << 18)
        | (b1b << 15)
        | ((r2 & 15) << 11)
        | ((g2 & 15) << 7)
        | ((b2 & 15) << 3)
        | ((((d_idx as u32) >> 2) & 1) << 2)
        | 2
        | (((d_idx as u32) >> 1) & 1);
    (((hi as u64) << 32) | (lo as u64)).to_be_bytes()
}

fn eval_subblock(
    pixels: &[[u8; 3]; 16],
    mask: u16,
    coords: &[(usize, usize); 8],
    base: [i32; 3],
    tables: &[[i32; 4]],
) -> (usize, i64, u32) {
    let mut best_cw = 0usize;
    let mut best_err = i64::MAX;
    let mut best_lo = 0u32;

    let mut samples = [([0; 3], 0i32, 0); 8];
    let mut n = 0;
    for &(x, y) in coords {
        let index = 4 * y + x;
        if mask & (1 << index) != 0 {
            let p = pixels[index].map(i32::from);
            let l = 3 * (p[0] - base[0]) + 5 * (p[1] - base[1]) + 2 * (p[2] - base[2]);
            samples[n] = (p, l, 4 * x + y);
            n += 1;
        }
    }
    let samples = &samples[..n];
    let base_err: i64 = samples.iter().map(|&(p, _, _)| pixel_err(p, base)).sum();
    let headroom = base.iter().map(|&c| c.min(255 - c)).min().unwrap_or(0);
    let max_l = samples.iter().map(|&(_, l, _)| l.abs()).max().unwrap_or(0);

    for (cw, table) in tables.iter().enumerate() {
        let [small, large, _, _] = *table;
        if large <= headroom {
            // The selector-dependent term is 10*m*m - 2*m*l. Compare
            // against the three midpoints, preferring the lower index on ties.
            let midpoint = (small + large) * 5;
            let mut adjustment = 0;
            let mut lo = 0;
            for &(_, l, bit) in samples {
                let wide = l.abs() > midpoint;
                let m = if wide { large } else { small };
                adjustment += m * (10 * m - 2 * l.abs());
                lo |= u32::from(wide) << bit;
                lo |= u32::from(l < 0) << (bit + 16);
            }
            let err = base_err + i64::from(adjustment);
            if err < best_err {
                (best_cw, best_err, best_lo) = (cw, err, lo);
            }
            // Subsequent unclipped tables move every selector farther away.
            if small * 10 >= max_l && headroom >= tables.last().unwrap()[1] {
                break;
            }
            continue;
        }
        let cand: [[i32; 3]; 4] = std::array::from_fn(|k| {
            [
                (base[0] + table[k]).clamp(0, 255),
                (base[1] + table[k]).clamp(0, 255),
                (base[2] + table[k]).clamp(0, 255),
            ]
        });
        let mut err = 0i64;
        let mut lo = 0u32;
        for &(pi, _, bit) in samples {
            let mut b_idx = 0u32;
            let mut b_e = pixel_err(pi, cand[0]);
            for k in 1..4u32 {
                let e = pixel_err(pi, cand[k as usize]);
                if e < b_e {
                    b_e = e;
                    b_idx = k;
                }
            }
            err += b_e;
            if err >= best_err {
                break;
            }
            lo |= (b_idx & 1) << bit;
            lo |= ((b_idx >> 1) & 1) << (bit + 16);
        }
        if err < best_err {
            best_err = err;
            best_cw = cw;
            best_lo = lo;
        }
    }
    (best_cw, best_err, best_lo)
}

// SIMD backends. Each one is a `simd` module with the interface documented at
// the top of `etc2_simd.rs`; the shared code below picks it per level through
// `const SIMD: bool` and contains no architecture-specific code.
//
// To add a backend, declare it here with its own `#[cfg]` + `#[path]`
// and exclude that configuration from the portable placeholder below.
#[cfg(target_arch = "x86_64")]
#[path = "etc2_simd.rs"]
mod simd;

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[path = "etc2_neon.rs"]
mod simd;

/// Placeholder with the backend interface for targets that have none.
/// `available()` is `false`, so nothing else here is ever called.
#[cfg(not(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
)))]
mod simd {
    type Scored = ([u8; 8], i64);

    pub(super) const BACKEND_ID: u8 = 0;

    pub(super) fn available() -> bool {
        false
    }

    pub(super) struct Block;
    pub(super) struct Split;

    impl Block {
        pub(super) unsafe fn new(_: &[[u8; 3]; 16]) -> Self {
            unreachable!()
        }
        pub(super) unsafe fn pair(_: [&[[u8; 3]; 8]; 4]) -> [Self; 2] {
            unreachable!()
        }
        pub(super) unsafe fn planar(&self) -> (super::Planar, i64) {
            unreachable!()
        }
        pub(super) unsafe fn split(&self, _: bool) -> (Split, [[i32; 3]; 2]) {
            unreachable!()
        }
    }

    pub(super) unsafe fn planar_pair(_: &Block, _: &Block) -> [(super::Planar, i64); 2] {
        unreachable!()
    }
    // The two entry points have the shape every backend gives them.
    pub(super) unsafe fn search(
        block: &Block,
        planar: (super::Planar, i64),
        ctx: &mut super::Ctx,
    ) -> [u8; 8] {
        super::search_modes(super::Tile::Simd(block), planar, ctx)
    }
    pub(super) unsafe fn encode_pair(
        rows: [&[[u8; 3]; 8]; 4],
        ctx: &mut super::Ctx,
    ) -> [[u8; 8]; 2] {
        // SAFETY: never called, because `available()` is `false`.
        unsafe {
            let [first, second] = Block::pair(rows);
            let [pa, pb] = planar_pair(&first, &second);
            [search(&first, pa, ctx), search(&second, pb, ctx)]
        }
    }
    pub(super) unsafe fn narrow_pair(
        _: &Split,
        _: bool,
        _: [i32; 3],
        _: [i32; 3],
    ) -> Option<(usize, usize, i64, u32)> {
        unreachable!()
    }
    pub(super) unsafe fn subblock(
        _: &Split,
        _: bool,
        _: bool,
        _: [i32; 3],
        _: usize,
    ) -> (usize, i64, u32) {
        unreachable!()
    }
    pub(super) unsafe fn th_endpoints(_: &Block, _: u8) -> [[u32; 3]; 2] {
        unreachable!()
    }
    pub(super) unsafe fn th_modes(_: &Block, _: [[u32; 3]; 2], _: i64) -> Option<Scored> {
        unreachable!()
    }
    pub(super) unsafe fn downsample_row(_: &[u8], _: &[u8], _: &mut [u8]) -> usize {
        unreachable!()
    }
}

fn subblock_mean(pixels: &[[u8; 3]; 16], mask: u16, coords: &[(usize, usize); 8]) -> [i32; 3] {
    let mut sum = [0i32; 3];
    let mut n = 0i32;
    for &(x, y) in coords {
        let idx = y * 4 + x;
        if (mask & (1u16 << idx)) != 0 {
            sum[0] += i32::from(pixels[idx][0]);
            sum[1] += i32::from(pixels[idx][1]);
            sum[2] += i32::from(pixels[idx][2]);
            n += 1;
        }
    }
    if n == 0 {
        return [0, 0, 0];
    }
    [
        (sum[0] + n / 2) / n,
        (sum[1] + n / 2) / n,
        (sum[2] + n / 2) / n,
    ]
}

/// Quantized planar endpoints `[origin, horizontal, vertical]`, each `[R6, G7, B6]`.
type Planar = [[u32; 3]; 3];

fn try_planar_full(pixels: &[[u8; 3]; 16]) -> (Planar, i64) {
    let mut sum = [0; 3];
    let mut dx = [0; 3];
    let mut dy = [0; 3];
    for (y, row) in pixels.as_chunks::<4>().0.iter().enumerate() {
        for (x, p) in row.iter().enumerate() {
            for c in 0..3 {
                let value = i32::from(p[c]);
                sum[c] += value;
                dx[c] += (2 * x as i32 - 3) * value;
                dy[c] += (2 * y as i32 - 3) * value;
            }
        }
    }
    // Centered coordinates are orthogonal; slope is the dot product with
    // [-3,-1,1,3] divided by 40. Endpoint numerators use denominator 80.
    let origin: [i32; 3] = std::array::from_fn(|c| 5 * sum[c] - 3 * (dx[c] + dy[c]));
    let quantize = |nums: [i32; 3]| {
        let [r, g, b] = nums.map(|n| ((n + 40) / 80).max(0));
        [quant_6(r), quant_7(g), quant_6(b)]
    };
    let o = quantize(origin);
    let h = quantize(std::array::from_fn(|c| origin[c] + 8 * dx[c]));
    let v = quantize(std::array::from_fn(|c| origin[c] + 8 * dy[c]));
    let expand = |[r, g, b]: [u32; 3]| [extend_6to8(r), extend_7to8(g), extend_6to8(b)];
    let origin = expand(o);
    let h_rgb = expand(h);
    let v_rgb = expand(v);
    let dx: [i32; 3] = std::array::from_fn(|c| h_rgb[c] - origin[c]);
    let dy: [i32; 3] = std::array::from_fn(|c| v_rgb[c] - origin[c]);
    let mut err = 0;
    for (y, row) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let start: [i32; 3] = std::array::from_fn(|c| 4 * origin[c] + y as i32 * dy[c] + 2);
        for (x, p) in row.iter().enumerate() {
            let rgb = std::array::from_fn(|c| ((start[c] + x as i32 * dx[c]) >> 2).clamp(0, 255));
            err += pixel_err(p.map(i32::from), rgb);
        }
    }
    ([o, h, v], err)
}

fn try_planar(pixels: &[[u8; 3]; 16], mask: u16) -> (Planar, i64) {
    // Closed-form least-squares plane fit C(x, y) = c0 + cx * x + cy * y over active pixels.
    let mut s1 = 0.0f64;
    let mut sx = 0.0f64;
    let mut sy = 0.0f64;
    let mut sxx = 0.0f64;
    let mut syy = 0.0f64;
    let mut sxy = 0.0f64;
    let mut sc = [0.0f64; 3];
    let mut sxc = [0.0f64; 3];
    let mut syc = [0.0f64; 3];

    for y in 0..4usize {
        for x in 0..4usize {
            let idx = y * 4 + x;
            if (mask & (1u16 << idx)) == 0 {
                continue;
            }
            let xf = x as f64;
            let yf = y as f64;
            s1 += 1.0;
            sx += xf;
            sy += yf;
            sxx += xf * xf;
            syy += yf * yf;
            sxy += xf * yf;
            for ch in 0..3 {
                let v = f64::from(pixels[idx][ch]);
                sc[ch] += v;
                sxc[ch] += xf * v;
                syc[ch] += yf * v;
            }
        }
    }

    let mut co = [0i32; 3];
    let mut ch_v = [0i32; 3];
    let mut cv_v = [0i32; 3];
    let det =
        s1 * (sxx * syy - sxy * sxy) - sx * (sx * syy - sxy * sy) + sy * (sx * sxy - sxx * sy);
    if det.abs() > 1e-6 {
        let inv = 1.0 / det;
        let a00 = (sxx * syy - sxy * sxy) * inv;
        let a01 = (sxy * sy - sx * syy) * inv;
        let a02 = (sx * sxy - sxx * sy) * inv;
        let a11 = (s1 * syy - sy * sy) * inv;
        let a12 = (sx * sy - s1 * sxy) * inv;
        let a22 = (s1 * sxx - sx * sx) * inv;
        for ch in 0..3 {
            let c0 = a00 * sc[ch] + a01 * sxc[ch] + a02 * syc[ch];
            let cx = a01 * sc[ch] + a11 * sxc[ch] + a12 * syc[ch];
            let cy = a02 * sc[ch] + a12 * sxc[ch] + a22 * syc[ch];
            co[ch] = c0.round() as i32;
            ch_v[ch] = (c0 + 4.0 * cx).round() as i32;
            cv_v[ch] = (c0 + 4.0 * cy).round() as i32;
        }
    } else if s1 > 0.0 {
        for ch in 0..3 {
            let m = (sc[ch] / s1).round() as i32;
            co[ch] = m;
            ch_v[ch] = m;
            cv_v[ch] = m;
        }
    }

    let ro = quant_6(co[0]);
    let go = quant_7(co[1]);
    let bo = quant_6(co[2]);
    let rh = quant_6(ch_v[0]);
    let gh = quant_7(ch_v[1]);
    let bh = quant_6(ch_v[2]);
    let rv = quant_6(cv_v[0]);
    let gv = quant_7(cv_v[1]);
    let bv = quant_6(cv_v[2]);

    let planar = [[ro, go, bo], [rh, gh, bh], [rv, gv, bv]];
    let dec = decode_block(pack_planar(planar[0], planar[1], planar[2]));
    let mut err = 0i64;
    for i in 0..16 {
        if (mask & (1u16 << i)) != 0 {
            let a = [
                i32::from(pixels[i][0]),
                i32::from(pixels[i][1]),
                i32::from(pixels[i][2]),
            ];
            let b = [
                i32::from(dec[i][0]),
                i32::from(dec[i][1]),
                i32::from(dec[i][2]),
            ];
            err += pixel_err(a, b);
        }
    }
    (planar, err)
}

fn eval_palette_4(pixels: &[[u8; 3]; 16], mask: u16, pal: [[u8; 3]; 4]) -> (i64, u32) {
    let pal_i: [[i32; 3]; 4] = pal.map(|c| [i32::from(c[0]), i32::from(c[1]), i32::from(c[2])]);
    let mut err = 0i64;
    let mut lo = 0u32;
    for y in 0..4usize {
        for x in 0..4usize {
            let idx = y * 4 + x;
            if (mask & (1u16 << idx)) == 0 {
                continue;
            }
            let pi = [
                i32::from(pixels[idx][0]),
                i32::from(pixels[idx][1]),
                i32::from(pixels[idx][2]),
            ];
            let mut bi = 0u32;
            let mut be = pixel_err(pi, pal_i[0]);
            for k in 1..4u32 {
                let e = pixel_err(pi, pal_i[k as usize]);
                if e < be {
                    be = e;
                    bi = k;
                }
            }
            err += be;
            let bit = x * 4 + y;
            lo |= (bi & 1) << bit;
            lo |= ((bi >> 1) & 1) << (bit + 16);
        }
    }
    (err, lo)
}

/// `sum / count` (truncating) for the channel sum of `count` pixels,
/// `1..=16`, as a multiply: twelve divisions per T/H block add up.
#[inline]
fn mean_of(sum: i32, count: i32) -> i32 {
    // ceil(2^16 / count) is exact for sums below 2^16 / 15.
    const RECIPROCAL: [i32; 17] = {
        let mut out = [0; 17];
        let mut n = 1;
        while n <= 16 {
            out[n] = (65_536 + n as i32 - 1) / n as i32;
            n += 1;
        }
        out
    };
    (sum * RECIPROCAL[count as usize]) >> 16
}

fn th_endpoints(pixels: &[[u8; 3]; 16], mask: u16, iterations: u8) -> [[u32; 3]; 2] {
    // 2-means seed from min/max luma pixels.
    let mut min_l = i32::MAX;
    let mut max_l = i32::MIN;
    let mut c_lo = [0i32; 3];
    let mut c_hi = [255i32; 3];
    for (i, &px) in pixels.iter().enumerate() {
        if (mask & (1u16 << i)) == 0 {
            continue;
        }
        let p = [i32::from(px[0]), i32::from(px[1]), i32::from(px[2])];
        let l = p[0] * 3 + p[1] * 5 + p[2] * 2;
        if l < min_l {
            min_l = l;
            c_lo = p;
        }
        if l > max_l {
            max_l = l;
            c_hi = p;
        }
    }
    // k-means passes to find the two dominant colors.
    for _ in 0..iterations {
        let mut s0 = [0i32; 3];
        let mut n0 = 0i32;
        let mut s1 = [0i32; 3];
        let mut n1 = 0i32;
        for (i, &px) in pixels.iter().enumerate() {
            if (mask & (1u16 << i)) == 0 {
                continue;
            }
            let p = [i32::from(px[0]), i32::from(px[1]), i32::from(px[2])];
            if pixel_err(p, c_lo) <= pixel_err(p, c_hi) {
                for ch in 0..3 {
                    s0[ch] += p[ch];
                }
                n0 += 1;
            } else {
                for ch in 0..3 {
                    s1[ch] += p[ch];
                }
                n1 += 1;
            }
        }
        if n0 > 0 {
            c_lo = s0.map(|sum| mean_of(sum, n0));
        }
        if n1 > 0 {
            c_hi = s1.map(|sum| mean_of(sum, n1));
        }
    }

    [c_lo.map(quant_4), c_hi.map(quant_4)]
}

/// Best T/H encoding strictly below `limit`, if any.
fn try_th_modes(
    pixels: &[[u8; 3]; 16],
    mask: u16,
    [q_lo, q_hi]: [[u32; 3]; 2],
    limit: i64,
) -> Option<([u8; 8], i64)> {
    let mut best_blk = None;
    let mut best_err = limit;
    // Try T-mode with both (lo, hi) and (hi, lo) assignments across all 8 distances.
    for (p1, p2) in [(q_lo, q_hi), (q_hi, q_lo)] {
        let e1 = [extend_4to8(p1[0]), extend_4to8(p1[1]), extend_4to8(p1[2])];
        let e2 = [extend_4to8(p2[0]), extend_4to8(p2[1]), extend_4to8(p2[2])];
        for (d_idx, &d) in DISTANCE_TABLE.iter().enumerate() {
            let pal = [
                [clamp_u8(e1[0]), clamp_u8(e1[1]), clamp_u8(e1[2])],
                [
                    clamp_u8(e2[0] + d),
                    clamp_u8(e2[1] + d),
                    clamp_u8(e2[2] + d),
                ],
                [clamp_u8(e2[0]), clamp_u8(e2[1]), clamp_u8(e2[2])],
                [
                    clamp_u8(e2[0] - d),
                    clamp_u8(e2[1] - d),
                    clamp_u8(e2[2] - d),
                ],
            ];
            let (err, lo) = eval_palette_4(pixels, mask, pal);
            if err < best_err {
                best_err = err;
                best_blk = Some(pack_t(p1, p2, d_idx, lo));
            }
        }
    }

    // Try H-mode across all 8 distances (matching order of c1 vs c2 to parity of d_idx).
    let (mut p1, mut p2) = (q_lo, q_hi);
    let mut v1 = (p1[0] << 8) | (p1[1] << 4) | p1[2];
    let mut v2 = (p2[0] << 8) | (p2[1] << 4) | p2[2];
    if v1 != v2 {
        for (d_idx, &d) in DISTANCE_TABLE.iter().enumerate() {
            let want_ge = (d_idx & 1) == 1;
            if (v1 >= v2) != want_ge {
                std::mem::swap(&mut p1, &mut p2);
                std::mem::swap(&mut v1, &mut v2);
            }
            let e1 = [extend_4to8(p1[0]), extend_4to8(p1[1]), extend_4to8(p1[2])];
            let e2 = [extend_4to8(p2[0]), extend_4to8(p2[1]), extend_4to8(p2[2])];
            let pal = [
                [
                    clamp_u8(e1[0] + d),
                    clamp_u8(e1[1] + d),
                    clamp_u8(e1[2] + d),
                ],
                [
                    clamp_u8(e1[0] - d),
                    clamp_u8(e1[1] - d),
                    clamp_u8(e1[2] - d),
                ],
                [
                    clamp_u8(e2[0] + d),
                    clamp_u8(e2[1] + d),
                    clamp_u8(e2[2] + d),
                ],
                [
                    clamp_u8(e2[0] - d),
                    clamp_u8(e2[1] - d),
                    clamp_u8(e2[2] - d),
                ],
            ];
            let (err, lo) = eval_palette_4(pixels, mask, pal);
            if err < best_err {
                best_err = err;
                best_blk = Some(pack_h(p1, p2, d_idx, lo));
            }
        }
    }

    best_blk.map(|blk| (blk, best_err))
}

const SUB_LEFT: [(usize, usize); 8] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (1, 0),
    (1, 1),
    (1, 2),
    (1, 3),
];
const SUB_RIGHT: [(usize, usize); 8] = [
    (2, 0),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 0),
    (3, 1),
    (3, 2),
    (3, 3),
];
const SUB_TOP: [(usize, usize); 8] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (0, 1),
    (1, 1),
    (2, 1),
    (3, 1),
];
const SUB_BOT: [(usize, usize); 8] = [
    (0, 2),
    (1, 2),
    (2, 2),
    (3, 2),
    (0, 3),
    (1, 3),
    (2, 3),
    (3, 3),
];

/// Encode one 4x4 RGB block (row-major) into an 8-byte ETC2 RGB8 block.
/// `mask` has bit `y * 4 + x` set for in-bounds pixels (0xFFFF for interior blocks).
pub fn encode_block(pixels: &[[u8; 3]; 16], mask: u16) -> [u8; 8] {
    let ctx = &mut Ctx {
        tuning: &Etc2Tuning::DEFAULT,
        stats: &mut Etc2Stats::default(),
    };
    if simd::available() {
        return encode_block_impl::<true>(pixels, mask, ctx);
    }
    encode_block_impl::<false>(pixels, mask, ctx)
}

/// `SIMD` may only be `true` after `simd::available()` returned `true`.
/// Partially masked blocks always take the portable path.
fn encode_block_impl<const SIMD: bool>(
    pixels: &[[u8; 3]; 16],
    mask: u16,
    ctx: &mut Ctx,
) -> [u8; 8] {
    if mask != u16::MAX {
        return search_scalar(pixels, mask, try_planar(pixels, mask), ctx);
    }
    if SIMD {
        // SAFETY: the caller selected this specialization after `simd::available()`.
        return unsafe {
            let block = simd::Block::new(pixels);
            simd::search(&block, block.planar(), ctx)
        };
    }
    search_scalar(pixels, mask, try_planar_full(pixels), ctx)
}

/// What the mode search reads a tile from.
#[derive(Clone, Copy)]
enum Tile<'a> {
    /// Row-major pixels and their in-bounds mask.
    Portable(&'a [[u8; 3]; 16], u16),
    /// A full tile held by the SIMD backend.
    Simd(&'a simd::Block),
}

/// The one portable instance of the search. The SIMD instance is
/// `simd::search`, compiled with the backend's CPU features enabled.
#[inline(never)]
fn search_scalar(
    pixels: &[[u8; 3]; 16],
    mask: u16,
    planar: (Planar, i64),
    ctx: &mut Ctx,
) -> [u8; 8] {
    search_modes(Tile::Portable(pixels, mask), planar, ctx)
}

/// Mode search after the planar fit.
///
/// Always inlined into its two callers, `search_scalar` and `simd::search`:
/// each passes a fixed `Tile` variant, so the other variant's arms fold away,
/// and inside `simd::search` the body is compiled with the backend's CPU
/// features so its kernels can inline too. Do not call it from anywhere else.
#[inline(always)]
fn search_modes(
    tile: Tile,
    ([origin, horizontal, vertical], mut best_err): (Planar, i64),
    ctx: &mut Ctx,
) -> [u8; 8] {
    // `None` is the planar fit, which is only packed if it survives.
    let mut best_blk = None;
    let pack_best =
        |blk: Option<[u8; 8]>| blk.unwrap_or_else(|| pack_planar(origin, horizontal, vertical));
    let tuning = ctx.tuning;
    let n = match tile {
        Tile::Portable(_, mask) => i64::from(mask.count_ones()),
        Tile::Simd(_) => 16,
    };
    // A plane within ~2 RMS levels per channel is visually exact.
    if best_err <= tuning.planar_exit * n {
        return pack_best(best_blk);
    }

    // Near a good planar fit, keep searching the narrow intensity tables:
    // they encode low-amplitude residuals (e.g. grain) that a plane cannot.
    let narrow = best_err <= tuning.narrow_tier * n;
    let tables = if narrow {
        &MODIFIER_TABLES[..2]
    } else {
        &MODIFIER_TABLES[..]
    };
    let orientations = [
        (false, (&SUB_LEFT, &SUB_RIGHT)),
        (true, (&SUB_TOP, &SUB_BOT)),
    ];
    let splits = orientations.map(|(flip, (s0, s1))| match tile {
        Tile::Portable(pixels, mask) => (
            None,
            [
                subblock_mean(pixels, mask, s0),
                subblock_mean(pixels, mask, s1),
            ],
        ),
        Tile::Simd(block) => {
            // SAFETY: a `Tile::Simd` only exists after `simd::available()`.
            let (halves, means) = unsafe { block.split(flip) };
            (Some(halves), means)
        }
    });
    // The split whose halves differ more is the likelier fit: with a margin
    // configured, a clearly better-separated orientation is the only one tried.
    let only_flip = (tuning.flip_margin_pct != 0 && !(narrow && tuning.flip_wide_only))
        .then(|| {
            let [across, down] = [&splits[0].1, &splits[1].1].map(|[a, b]| pixel_err(*a, *b));
            let scale = 100 + i64::from(tuning.flip_margin_pct);
            if across * 100 > down * scale {
                Some(false)
            } else if down * 100 > across * scale {
                Some(true)
            } else {
                None
            }
        })
        .flatten();
    for ((flip, (s0, s1)), (split, [m0, m1])) in orientations.into_iter().zip(&splits) {
        if only_flip.is_some_and(|only| only != flip) {
            continue;
        }
        let eval = |second, base| match (tile, split) {
            // SAFETY: halves only exist after `simd::available()`.
            (_, Some(halves)) => unsafe {
                simd::subblock(halves, flip, second, base, tables.len())
            },
            (Tile::Portable(pixels, mask), None) => {
                eval_subblock(pixels, mask, if second { s1 } else { s0 }, base, tables)
            }
            (Tile::Simd(_), None) => unreachable!("SIMD tiles always carry their halves"),
        };
        let eval_pair = |a, b, limit| {
            if narrow && let Some(halves) = split {
                // SAFETY: halves only exist after `simd::available()`.
                if let Some(pair) = unsafe { simd::narrow_pair(halves, flip, a, b) } {
                    return pair;
                }
            }
            let (cw1, e1, lo1) = eval(false, a);
            if e1 >= limit {
                return (0, 0, limit, 0);
            }
            let (cw2, e2, lo2) = eval(true, b);
            (cw1, cw2, e1 + e2, lo1 | lo2)
        };

        // Differential mode (5+3 bits)
        let r1 = quant_5(m0[0]) as i32;
        let g1 = quant_5(m0[1]) as i32;
        let b1 = quant_5(m0[2]) as i32;
        let want = [
            quant_5(m1[0]) as i32 - r1,
            quant_5(m1[1]) as i32 - g1,
            quant_5(m1[2]) as i32 - b1,
        ];
        let [dr, dg, db] = want.map(|d| d.clamp(-4, 3));
        let r2 = r1 + dr;
        let g2 = g1 + dg;
        let b2 = b1 + db;
        if (0..=31).contains(&r2) && (0..=31).contains(&g2) && (0..=31).contains(&b2) {
            let c1 = [
                extend_5to8(r1 as u32),
                extend_5to8(g1 as u32),
                extend_5to8(b1 as u32),
            ];
            let c2 = [
                extend_5to8(r2 as u32),
                extend_5to8(g2 as u32),
                extend_5to8(b2 as u32),
            ];
            ctx.stats.pair_evals += 1;
            let (cw1, cw2, total, selectors) = eval_pair(c1, c2, best_err);
            if total < best_err {
                best_err = total;
                let hi: u32 = ((r1 as u32) << 27)
                    | (((dr & 7) as u32) << 24)
                    | ((g1 as u32) << 19)
                    | (((dg & 7) as u32) << 16)
                    | ((b1 as u32) << 11)
                    | (((db & 7) as u32) << 8)
                    | ((cw1 as u32) << 5)
                    | ((cw2 as u32) << 2)
                    | 2
                    | u32::from(flip);
                let blk = (((hi as u64) << 32) | u64::from(selectors)).to_be_bytes();
                best_blk = Some(blk);
                // A good differential fit still models texture, unlike accepting
                // the plane alone, so it may stop the search at a higher error.
                if narrow && best_err <= tuning.diff_exit * n {
                    return blk;
                }
            }
            // Unclamped 5-bit endpoints are at least as fine as the 4-bit pair.
            let unclamped = want == [dr, dg, db];
            if unclamped
                && (tuning.skip_individual == 1 || (tuning.skip_individual == 2 && !narrow))
            {
                continue;
            }
        }

        // Individual mode (4+4 bits)
        let ir1 = quant_4(m0[0]);
        let ig1 = quant_4(m0[1]);
        let ib1 = quant_4(m0[2]);
        let ir2 = quant_4(m1[0]);
        let ig2 = quant_4(m1[1]);
        let ib2 = quant_4(m1[2]);
        let ic1 = [extend_4to8(ir1), extend_4to8(ig1), extend_4to8(ib1)];
        let ic2 = [extend_4to8(ir2), extend_4to8(ig2), extend_4to8(ib2)];
        ctx.stats.pair_evals += 1;
        let (cw1, cw2, total, selectors) = eval_pair(ic1, ic2, best_err);
        if total < best_err {
            best_err = total;
            let hi: u32 = (ir1 << 28)
                | (ir2 << 24)
                | (ig1 << 20)
                | (ig2 << 16)
                | (ib1 << 12)
                | (ib2 << 8)
                | ((cw1 as u32) << 5)
                | ((cw2 as u32) << 2)
                | u32::from(flip);
            best_blk = Some((((hi as u64) << 32) | u64::from(selectors)).to_be_bytes());
        }
    }

    // High-contrast blocks (text, sharp edges): refine with T and H modes.
    if best_err > tuning.th_trigger {
        ctx.stats.th_blocks += 1;
        let better = match tile {
            // SAFETY: a `Tile::Simd` only exists after `simd::available()`.
            Tile::Simd(block) => unsafe {
                let endpoints = simd::th_endpoints(block, tuning.kmeans_iters);
                simd::th_modes(block, endpoints, best_err)
            },
            Tile::Portable(pixels, mask) => {
                let endpoints = th_endpoints(pixels, mask, tuning.kmeans_iters);
                try_th_modes(pixels, mask, endpoints, best_err)
            }
        };
        if let Some((blk, _)) = better {
            return blk;
        }
    }

    pack_best(best_blk)
}

/// Encodes one RGB8 level (`width * height * 3` bytes) into tightly packed ETC2 RGB8 blocks.
pub fn encode_level_into(rgb: &[u8], width: u32, height: u32, out: &mut Vec<u8>) -> Result<()> {
    let ctx = &mut Ctx {
        tuning: &Etc2Tuning::DEFAULT,
        stats: &mut Etc2Stats::default(),
    };
    encode_level_ctx(rgb, width, height, out, ctx)
}

fn encode_level_ctx(
    rgb: &[u8],
    width: u32,
    height: u32,
    out: &mut Vec<u8>,
    ctx: &mut Ctx,
) -> Result<()> {
    let w = width as usize;
    let h = height as usize;
    if w.checked_mul(h).and_then(|px| px.checked_mul(3)) != Some(rgb.len()) {
        bail!("RGB buffer length mismatch for {width}x{height}");
    }
    if w != 0 && h != 0 {
        encode_levels_parallel(rgb, w, h, 1, out, ctx);
    }
    Ok(())
}

/// Target number of 4x4 blocks per parallel job. Wide rows are split into
/// segments of about this size, so the slowest last job stays short.
const JOB_BLOCKS: usize = 48;

/// How one mip level is cut into parallel jobs.
#[derive(Clone, Copy, Default)]
struct LevelJobs {
    /// Index of this level's first job.
    first: usize,
    /// Byte offset of the level in the new data.
    offset: usize,
    /// Blocks per row.
    bx: usize,
    /// Block rows.
    by: usize,
    /// Columns per row segment (`bx` when whole rows are grouped); even.
    seg: usize,
    /// Segments per row (`1` when whole rows are grouped).
    segs: usize,
    /// Rows per job when whole rows are grouped (`1` otherwise).
    rows: usize,
}

impl LevelJobs {
    /// `(y0, y1, x0, x1)` in blocks for this level's job `k`.
    #[inline]
    fn area(&self, k: usize) -> (usize, usize, usize, usize) {
        if self.segs > 1 {
            let (y, s) = (k / self.segs, k % self.segs);
            let x0 = s * self.seg;
            (y, y + 1, x0, (x0 + self.seg).min(self.bx))
        } else {
            let y0 = k * self.rows;
            (y0, (y0 + self.rows).min(self.by), 0, self.bx)
        }
    }
}

/// Encode level 0 (`rgb`, `w` x `h`) and `levels - 1` box-filtered mips in
/// order, appending to `out`. Row bands (or segments of wide rows) are
/// spread over the shared worker pool; each block is encoded exactly as the
/// sequential encoder would, so the output never depends on scheduling. The
/// mip chain itself is built by the first job while the others encode level 0.
fn encode_levels_parallel(
    rgb: &[u8],
    w: usize,
    h: usize,
    levels: usize,
    out: &mut Vec<u8>,
    ctx: &mut Ctx,
) {
    let mip_job = usize::from(levels > 1);
    let mut plan = [LevelJobs::default(); 16];
    assert!(levels <= plan.len(), "ETC2 mip chain exceeds max levels");
    let mut jobs = 0usize;
    let mut total = 0usize;
    let (mut lw, mut lh) = (w, h);
    for level in plan.iter_mut().take(levels) {
        let bx = lw.div_ceil(4);
        let by = lh.div_ceil(4);
        let (seg, segs, rows) = if bx > JOB_BLOCKS {
            // Even-sized segments keep SIMD tile pairs aligned.
            let seg = bx.div_ceil(bx.div_ceil(JOB_BLOCKS)).next_multiple_of(2);
            (seg, bx.div_ceil(seg), 1)
        } else {
            (bx, 1, (JOB_BLOCKS / bx).max(1))
        };
        *level = LevelJobs {
            first: jobs,
            offset: total,
            bx,
            by,
            seg,
            segs,
            rows,
        };
        jobs += if segs > 1 {
            by * segs
        } else {
            by.div_ceil(rows)
        };
        total += bx * by * 8;
        lw = (lw / 2).max(1);
        lh = (lh / 2).max(1);
    }
    let plan = &plan[..levels];
    out.reserve(total);
    let base = out.len();
    let tuning = ctx.tuning;
    let simd = !tuning.force_scalar && simd::available();
    type MipChain = Vec<(Vec<u8>, usize, usize)>;
    let mips: std::sync::OnceLock<Option<MipChain>> = std::sync::OnceLock::new();
    let build_mips = || {
        let mut chain: Vec<(Vec<u8>, usize, usize)> = Vec::with_capacity(levels - 1);
        for _ in 1..levels {
            let (src, sw, sh) = chain
                .last()
                .map_or((rgb, w, h), |(v, w, h)| (v.as_slice(), *w, *h));
            let (next, nw, nh) = downsample_2x2(src, sw as u32, sh as u32, tuning.force_scalar);
            chain.push((next, nw as usize, nh as usize));
        }
        chain
    };
    let pair_evals = std::sync::atomic::AtomicU64::new(0);
    let th_blocks = std::sync::atomic::AtomicU64::new(0);
    // SAFETY: `reserve` made room for `total` bytes past `base`.
    let dst = SyncPtr(unsafe { out.as_mut_ptr().add(base) });
    // Encode jobs `range`, accumulating the search counters once per claim.
    let run = |range: std::ops::Range<usize>| {
        let mut stats = Etc2Stats::default();
        for j in range {
            if j < mip_job {
                let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build_mips));
                match built {
                    Ok(chain) => {
                        let _ = mips.set(Some(chain));
                        continue;
                    }
                    Err(payload) => {
                        let _ = mips.set(None);
                        std::panic::resume_unwind(payload);
                    }
                }
            }
            let j = j - mip_job;
            let level = plan.iter().rposition(|l| l.first <= j).unwrap_or(0);
            let lj = &plan[level];
            let (y0, y1, x0, x1) = lj.area(j - lj.first);
            let (rgb, w, h) = if level == 0 {
                (rgb, w, h)
            } else {
                // Job 0 was claimed before this one and is running or done.
                let mut spins = 0u32;
                let chain = loop {
                    if let Some(entry) = mips.get() {
                        break entry.as_ref().expect("ETC2 mip builder failed");
                    }
                    spins = spins.wrapping_add(1);
                    if spins.is_multiple_of(64) {
                        std::thread::yield_now();
                    } else {
                        std::hint::spin_loop();
                    }
                };
                let (v, w, h) = &chain[level - 1];
                (v.as_slice(), *w, *h)
            };
            let pixels = rgb.as_chunks::<3>().0;
            let len = (x1 - x0) * (y1 - y0) * 8;
            let offset = lj.offset + (y0 * lj.bx + x0) * 8;
            // SAFETY: jobs cover disjoint byte ranges of the reserved tail
            // of `out`, which outlives the pool run.
            let mut sink = unsafe { Sink::new(dst.get().add(offset), len) };
            let ctx = &mut Ctx {
                tuning,
                stats: &mut stats,
            };
            let area = (y0, y1, x0, x1);
            if simd {
                encode_rows::<true>(pixels, w, h, area, &mut sink, ctx);
            } else {
                encode_rows::<false>(pixels, w, h, area, &mut sink, ctx);
            }
            assert_eq!(sink.pos, len);
        }
        use std::sync::atomic::Ordering::Relaxed;
        if stats.pair_evals != 0 {
            pair_evals.fetch_add(stats.pair_evals, Relaxed);
        }
        if stats.th_blocks != 0 {
            th_blocks.fetch_add(stats.th_blocks, Relaxed);
        }
    };
    let count = jobs + mip_job;
    if total / 8 < 4 * JOB_BLOCKS || jobs < 2 {
        run(0..count);
    } else {
        pool::run(count, &run);
    }
    // SAFETY: every job wrote its whole range (asserted above, and a panic
    // in any job propagates before this point), so all `total` bytes are
    // initialized.
    unsafe { out.set_len(base + total) };
    ctx.stats.pair_evals += pair_evals.into_inner();
    ctx.stats.th_blocks += th_blocks.into_inner();
}

#[derive(Clone, Copy)]
struct SyncPtr(*mut u8);
// SAFETY: only used to hand disjoint output ranges to pool jobs.
unsafe impl Sync for SyncPtr {}
unsafe impl Send for SyncPtr {}
impl SyncPtr {
    #[inline]
    fn get(self) -> *mut u8 {
        self.0
    }
}

/// Fixed-size output cursor for one job, over possibly uninitialized bytes.
struct Sink {
    ptr: *mut u8,
    len: usize,
    pos: usize,
}

impl Sink {
    /// # Safety
    /// `ptr..ptr + len` must be valid for writes and not otherwise accessed
    /// while the sink is in use.
    unsafe fn new(ptr: *mut u8, len: usize) -> Self {
        Self { ptr, len, pos: 0 }
    }

    #[inline]
    fn put(&mut self, bytes: &[u8]) {
        assert!(
            bytes.len() <= self.len - self.pos,
            "ETC2 job output overflow"
        );
        // SAFETY: bounds checked above; see `new`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(self.pos), bytes.len());
        }
        self.pos += bytes.len();
    }
}

/// Minimal persistent worker pool (std only). One run at a time; a caller
/// that finds it busy just encodes on its own thread.
mod pool {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type Task = dyn Fn(std::ops::Range<usize>) + Sync;

    struct Job {
        task: *const Task,
        count: usize,
        /// Guided scheduling: each claim takes `remaining / divisor` indices.
        divisor: usize,
        next: AtomicUsize,
        done: AtomicUsize,
        panicked: AtomicBool,
    }

    impl Job {
        fn work(&self) {
            // SAFETY: the task outlives every claimed index (see `run`).
            let task = unsafe { &*self.task };
            loop {
                let seen = self.next.load(Ordering::Relaxed);
                if seen >= self.count {
                    return;
                }
                let want = ((self.count - seen) / self.divisor).max(1);
                let start = self.next.fetch_add(want, Ordering::Relaxed);
                if start >= self.count {
                    return;
                }
                let end = (start + want).min(self.count);
                if catch_unwind(AssertUnwindSafe(|| task(start..end))).is_err() {
                    self.panicked.store(true, Ordering::Relaxed);
                }
                self.done.fetch_add(end - start, Ordering::Release);
            }
        }
    }

    struct Shared {
        generation: AtomicU64,
        /// The current job, published without a lock. Workers announce
        /// themselves in `users` before reading it, and `run` clears it and
        /// waits for `users == 0` before the job goes out of scope.
        slot: AtomicPtr<Job>,
        users: AtomicUsize,
        lock: Mutex<()>,
        wake: Condvar,
        sleepers: AtomicUsize,
    }

    struct Pool {
        shared: &'static Shared,
        workers: usize,
        submit: Mutex<()>,
    }

    /// How long an idle worker keeps polling before it parks.
    const SPIN: Duration = Duration::from_micros(400);
    /// Upper bound on pool size (main thread included).
    const MAX_THREADS: usize = 32;

    fn worker(shared: &'static Shared) {
        let mut seen = 0u64;
        loop {
            let start = Instant::now();
            let mut spins = 0u32;
            loop {
                let g = shared.generation.load(Ordering::Acquire);
                if g != seen {
                    seen = g;
                    break;
                }
                spins = spins.wrapping_add(1);
                if !spins.is_multiple_of(64) {
                    std::hint::spin_loop();
                    continue;
                }
                if start.elapsed() < SPIN {
                    // Yield so a preempted job holder can get a core back.
                    std::thread::yield_now();
                    continue;
                }
                let guard = shared.lock.lock().unwrap_or_else(|e| e.into_inner());
                shared.sleepers.fetch_add(1, Ordering::SeqCst);
                let guard = shared
                    .wake
                    .wait_while(guard, |_| shared.generation.load(Ordering::SeqCst) == seen)
                    .unwrap_or_else(|e| e.into_inner());
                shared.sleepers.fetch_sub(1, Ordering::SeqCst);
                drop(guard);
            }
            shared.users.fetch_add(1, Ordering::SeqCst);
            let job = shared.slot.load(Ordering::SeqCst);
            if !job.is_null() {
                // SAFETY: a non-null slot stays alive while `users` counts us.
                unsafe { (*job).work() };
            }
            shared.users.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn get() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        POOL.get_or_init(|| {
            let shared: &'static Shared = Box::leak(Box::new(Shared {
                generation: AtomicU64::new(0),
                slot: AtomicPtr::new(std::ptr::null_mut()),
                users: AtomicUsize::new(0),
                lock: Mutex::new(()),
                wake: Condvar::new(),
                sleepers: AtomicUsize::new(0),
            }));
            // Guided scheduling keeps the last claims short, so a preempted
            // worker delays little and every core can take part.
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            let threads = cores.min(MAX_THREADS);
            let mut workers = 0;
            for i in 1..threads {
                let spawned = std::thread::Builder::new()
                    .name(format!("etc2-{i}"))
                    .spawn(move || worker(shared));
                if spawned.is_ok() {
                    workers += 1;
                }
            }
            Pool {
                shared,
                workers,
                submit: Mutex::new(()),
            }
        })
    }

    /// Claims per thread in the guided schedule's geometric decay.
    const DIVISOR: usize = 4;

    /// Call `task` on ranges covering every index below `count` once,
    /// possibly in parallel.
    pub(super) fn run<'a>(count: usize, task: &'a (dyn Fn(std::ops::Range<usize>) + Sync + 'a)) {
        let pool = get();
        let guard = match pool.submit.try_lock() {
            Ok(guard) if pool.workers > 0 => guard,
            _ => {
                task(0..count);
                return;
            }
        };
        // SAFETY: lifetime erasure only; every dereference happens before
        // this function returns (it waits for `done == count` and `users == 0`).
        let task: *const Task = unsafe {
            std::mem::transmute::<&'a (dyn Fn(std::ops::Range<usize>) + Sync + 'a), &'static Task>(
                task,
            )
        };
        let job = Job {
            task,
            count,
            divisor: (pool.workers + 1) * DIVISOR,
            next: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            panicked: AtomicBool::new(false),
        };
        let shared = pool.shared;
        shared
            .slot
            .store(std::ptr::from_ref(&job).cast_mut(), Ordering::SeqCst);
        {
            // Bumped under the lock so a parking worker cannot miss it.
            let _lock = shared.lock.lock().unwrap_or_else(|e| e.into_inner());
            shared.generation.fetch_add(1, Ordering::SeqCst);
        }
        if shared.sleepers.load(Ordering::SeqCst) > 0 {
            shared.wake.notify_all();
        }
        job.work();
        let mut spins = 0u32;
        while job.done.load(Ordering::Acquire) < count {
            spins = spins.wrapping_add(1);
            if spins.is_multiple_of(64) {
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
        shared.slot.store(std::ptr::null_mut(), Ordering::SeqCst);
        while shared.users.load(Ordering::SeqCst) != 0 {
            std::hint::spin_loop();
        }
        drop(guard);
        assert!(
            !job.panicked.load(Ordering::Relaxed),
            "ETC2 encode job panicked"
        );
    }
}

/// `SIMD` may only be `true` after `simd::available()` returned `true`.
#[cfg(test)]
fn encode_tiles<const SIMD: bool>(
    rgb: &[[u8; 3]],
    w: usize,
    h: usize,
    out: &mut Vec<u8>,
    ctx: &mut Ctx,
) {
    let base = out.len();
    let len = w.div_ceil(4) * h.div_ceil(4) * 8;
    out.resize(base + len, 0);
    // SAFETY: the resized tail holds `len` bytes and is only written here.
    let mut sink = unsafe { Sink::new(out[base..].as_mut_ptr(), len) };
    encode_rows::<SIMD>(
        rgb,
        w,
        h,
        (0, h.div_ceil(4), 0, w.div_ceil(4)),
        &mut sink,
        ctx,
    );
}

/// Encode block rows `y0..y1`, block columns `x0..x1` (`x0` even).
/// `SIMD` may only be `true` after `simd::available()` returned `true`.
fn encode_rows<const SIMD: bool>(
    rgb: &[[u8; 3]],
    w: usize,
    h: usize,
    (y0, y1, x0, x1): (usize, usize, usize, usize),
    out: &mut Sink,
    ctx: &mut Ctx,
) {
    let append_edge = |x: usize, y: usize, out: &mut Sink, ctx: &mut Ctx| {
        let mut tile = [[0; 3]; 16];
        let (nx, ny) = ((w - x).min(4), (h - y).min(4));
        if ctx.tuning.replicate_edges {
            // Clamp-to-edge padding makes this an ordinary full block.
            for (i, pixel) in tile.iter_mut().enumerate() {
                *pixel = rgb[(y + (i / 4).min(ny - 1)) * w + x + (i % 4).min(nx - 1)];
            }
            out.put(&encode_block_impl::<SIMD>(&tile, u16::MAX, ctx));
            return;
        }
        let mut mask = 0u16;
        for j in 0..ny {
            let start = (y + j) * w + x;
            tile[j * 4..j * 4 + nx].copy_from_slice(&rgb[start..start + nx]);
            mask |= ((1 << nx) - 1) << (4 * j);
        }
        out.put(&encode_block_impl::<false>(&tile, mask, ctx));
    };
    let (start, stop) = (x0 * 4, (x1 * 4).min(w));
    // Full tiles end here; a partial tile may follow.
    let full = stop.min(w / 4 * 4).max(start);
    for by in y0..y1 {
        let y = by * 4;
        if y + 4 > h {
            for x in (start..stop).step_by(4) {
                append_edge(x, y, out, ctx);
            }
            continue;
        }
        let rows: [&[[u8; 3]]; 4] = std::array::from_fn(|i| &rgb[(y + i) * w..(y + i + 1) * w]);
        let mut x = start;
        if SIMD {
            // Two tiles at a time, loaded straight from the image rows.
            while x + 8 <= full {
                let pair = rows.map(|row| row[x..x + 8].as_array::<8>().unwrap());
                // SAFETY: the caller selected this specialization after `simd::available()`.
                let pair = unsafe { simd::encode_pair(pair, ctx) };
                out.put(pair.as_flattened());
                x += 8;
            }
        }
        while x + 4 <= full {
            let mut tile = [[0; 3]; 16];
            for (dst, row) in tile.as_chunks_mut::<4>().0.iter_mut().zip(rows) {
                dst.copy_from_slice(&row[x..x + 4]);
            }
            out.put(&encode_block_impl::<SIMD>(&tile, u16::MAX, ctx));
            x += 4;
        }
        if x < stop {
            append_edge(x, y, out, ctx);
        }
    }
}

pub fn encode_level(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let cap = etc2_level_bytes(width, height).context("invalid ETC2 level dimensions")?;
    let mut out = Vec::with_capacity(cap);
    encode_level_into(rgb, width, height, &mut out)?;
    Ok(out)
}

/// 2x2 gamma-space box downsample matching `glGenerateMipmap` behavior (flooring odd dimensions).
fn downsample_2x2(src: &[u8], w: u32, h: u32, force_scalar: bool) -> (Vec<u8>, u32, u32) {
    if !force_scalar && simd::available() {
        return downsample_impl::<true>(src, w, h);
    }
    downsample_impl::<false>(src, w, h)
}

/// `SIMD` may only be `true` after `simd::available()` returned `true`.
fn downsample_impl<const SIMD: bool>(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let stride = w as usize * 3;
    let mut dst = vec![0u8; nw as usize * nh as usize * 3];
    for (y, dst) in dst.chunks_exact_mut(nw as usize * 3).enumerate() {
        let row = |i| &src[i * stride..(i + 1) * stride];
        let top = row(y * 2);
        let bot = row((y * 2 + 1).min(h as usize - 1));
        let start = if SIMD && w >= 8 {
            // SAFETY: the caller checked `simd::available()`, and each row
            // contains at least two source pixels per destination pixel.
            unsafe { simd::downsample_row(top, bot, dst) }
        } else {
            0
        };
        let filter = |a, b, c, d| {
            ((u16::from(a) + u16::from(b) + u16::from(c) + u16::from(d) + 2) >> 2) as u8
        };
        for (x, pixel) in dst
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .enumerate()
            .skip(start)
        {
            let a = x * 6;
            let b = (a + 3).min(stride - 3);
            *pixel =
                std::array::from_fn(|c| filter(top[a + c], top[b + c], bot[a + c], bot[b + c]));
        }
    }
    (dst, nw, nh)
}

/// Build a complete `VET2` container from an RGB8 image (`mipmaps = false` for backdrops).
pub fn build_container(rgb: &[u8], width: u32, height: u32, mipmaps: bool) -> Result<Vec<u8>> {
    let stats = &mut Etc2Stats::default();
    build_container_tuned(rgb, width, height, mipmaps, &Etc2Tuning::DEFAULT, stats)
}

/// [`build_container`] with explicit search tuning, accumulating into `stats`.
#[doc(hidden)]
pub fn build_container_tuned(
    rgb: &[u8],
    width: u32,
    height: u32,
    mipmaps: bool,
    tuning: &Etc2Tuning,
    stats: &mut Etc2Stats,
) -> Result<Vec<u8>> {
    let ctx = &mut Ctx { tuning, stats };
    let levels = etc2_level_count(width, height, mipmaps);
    let payload_len =
        etc2_payload_len(width, height, levels).context("invalid ETC2 container size")?;
    let w16 = u16::try_from(width).context("ETC2 width exceeds u16")?;
    let h16 = u16::try_from(height).context("ETC2 height exceeds u16")?;
    let payload_u32 = u32::try_from(payload_len).context("ETC2 payload exceeds u32")?;

    let mut out = Vec::with_capacity(ETC2_HEADER_BYTES + payload_len);
    out.extend_from_slice(&ETC2_MAGIC);
    out.push(ETC2_CONTAINER_VERSION);
    out.push(ETC2_FORMAT_RGB8_ETC2);
    out.push(levels);
    out.push(0); // flags
    out.extend_from_slice(&w16.to_le_bytes());
    out.extend_from_slice(&h16.to_le_bytes());
    out.extend_from_slice(&payload_u32.to_le_bytes());

    let (w0, h0) = (width as usize, height as usize);
    if w0 * h0 * 3 != rgb.len() {
        bail!("RGB buffer length mismatch for {width}x{height}");
    }
    encode_levels_parallel(rgb, w0, h0, usize::from(levels), &mut out, ctx);
    debug_assert_eq!(out.len(), ETC2_HEADER_BYTES + payload_len);
    Ok(out)
}

pub fn build_container_image(img: &RgbImage, mipmaps: bool) -> Result<Vec<u8>> {
    build_container(img.as_raw(), img.width(), img.height(), mipmaps)
}

/// Decode a cached opaque artwork file (JPEG/WebP/PNG) and encode a `VET2` ETC2 container.
pub fn container_from_artwork_bytes(bytes: &[u8], variant: ArtworkVariant) -> Result<Vec<u8>> {
    if !variant.is_opaque() {
        bail!("ETC2 compression is only supported for opaque artwork variants");
    }
    let rgb = crate::decode_rgb8_for_etc2(bytes)?;
    let mipmaps = !matches!(variant, ArtworkVariant::Backdrop);
    build_container_image(&rgb, mipmaps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_with<const SIMD: bool>(
        pixels: &[[u8; 3]; 16],
        tuning: &Etc2Tuning,
    ) -> ([u8; 8], Etc2Stats) {
        let mut stats = Etc2Stats::default();
        let ctx = &mut Ctx {
            tuning,
            stats: &mut stats,
        };
        (encode_block_impl::<SIMD>(pixels, u16::MAX, ctx), stats)
    }

    // The `avx2_*` parity tests only use the shared backend interface, so they
    // cover whichever `simd` backend this target has.
    #[test]
    fn avx2_matches_scalar_blocks() {
        if !simd::available() {
            return;
        }
        let mut seed = 1234567u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 24) as u8
        };
        for i in 0..2048 {
            let base: [u8; 3] = std::array::from_fn(|_| next());
            let pixels = std::array::from_fn(|_| {
                base.map(|c| {
                    if i % 2 == 0 {
                        next()
                    } else {
                        c.saturating_add_signed((next() % 21) as i8 - 10)
                    }
                })
            });
            for tuning in [Etc2Tuning::DEFAULT, Etc2Tuning::LEGACY] {
                assert_eq!(
                    encode_with::<true>(&pixels, &tuning),
                    encode_with::<false>(&pixels, &tuning)
                );
            }
            if i % 7 == 0 {
                let other = std::array::from_fn(|_| [next(), next(), next()]);
                // SAFETY: backend support was checked before entering the loop.
                let plans = unsafe {
                    simd::planar_pair(&simd::Block::new(&pixels), &simd::Block::new(&other))
                };
                assert_eq!(plans, [try_planar_full(&pixels), try_planar_full(&other)]);
                // SAFETY: backend support was checked before entering the loop.
                let block = unsafe { simd::Block::new(&pixels) };
                for iterations in 0..=3 {
                    let expected = th_endpoints(&pixels, u16::MAX, iterations);
                    // SAFETY: backend support was checked before entering the loop.
                    assert_eq!(unsafe { simd::th_endpoints(&block, iterations) }, expected);
                }
                let endpoints = th_endpoints(&pixels, u16::MAX, 2);
                let expected = try_th_modes(&pixels, u16::MAX, endpoints, i64::MAX);
                let (_, err) = expected.expect("an unbounded search always finds a block");
                assert_eq!(try_th_modes(&pixels, u16::MAX, endpoints, err), None);
                // SAFETY: backend support was checked before entering the loop.
                unsafe {
                    assert_eq!(simd::th_modes(&block, endpoints, i64::MAX), expected);
                    assert_eq!(simd::th_modes(&block, endpoints, err), None);
                }
            }
        }
    }

    #[test]
    fn avx2_paired_tables_match_scalar_scores_and_selectors() {
        if !simd::available() {
            return;
        }
        let mut seed = 7349u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as i32
        };
        for i in 0..256 {
            let mut center: [i32; 3] = std::array::from_fn(|_| 45 + next() % 160);
            if i % 4 != 0 {
                // Exercise saturated colors in each channel and both clipping directions.
                center[i % 3] = if i % 2 == 0 { 4 } else { 251 };
            }
            let a = center.map(|c| (c + next() % 17 - 8).clamp(0, 255));
            let b = center.map(|c| (c + next() % 17 - 8).clamp(0, 255));
            let pixels =
                std::array::from_fn(|_| center.map(|c| (c + next() % 63 - 31).clamp(0, 255) as u8));
            // SAFETY: backend support was checked above.
            let block = unsafe { simd::Block::new(&pixels) };
            for (flip, s0, s1) in [(false, &SUB_LEFT, &SUB_RIGHT), (true, &SUB_TOP, &SUB_BOT)] {
                let tables = &MODIFIER_TABLES[..2];
                let (cw0, err0, sel0) = eval_subblock(&pixels, u16::MAX, s0, a, tables);
                let (cw1, err1, sel1) = eval_subblock(&pixels, u16::MAX, s1, b, tables);
                // SAFETY: backend support was checked above.
                let got = unsafe { simd::narrow_pair(&block.split(flip).0, flip, a, b) };
                assert_eq!(got, Some((cw0, cw1, err0 + err1, sel0 | sel1)));
                // The general scorer must agree on any table range and any
                // base, including ones far from the pixels and clipped ones.
                for count in [2, 5, 8] {
                    for base in [
                        a,
                        b,
                        a.map(|c| 255 - c),
                        [next(), next(), next()],
                        [0, 255, next()],
                    ] {
                        for (second, coords) in [(false, s0), (true, s1)] {
                            let expected = eval_subblock(
                                &pixels,
                                u16::MAX,
                                coords,
                                base,
                                &MODIFIER_TABLES[..count],
                            );
                            // SAFETY: backend support was checked above.
                            let got = unsafe {
                                simd::subblock(&block.split(flip).0, flip, second, base, count)
                            };
                            assert_eq!(got, expected, "{base:?} first {count} tables");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn avx2_matches_scalar_mips_and_tile_edges() {
        if !simd::available() {
            return;
        }
        for w in 1..20 {
            for h in [1, 4, 5, 9] {
                let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 73 + i / 7) as u8).collect();
                assert_eq!(
                    downsample_impl::<true>(&rgb, w, h),
                    downsample_impl::<false>(&rgb, w, h)
                );
                for replicate_edges in [false, true] {
                    let tuning = Etc2Tuning {
                        replicate_edges,
                        ..Etc2Tuning::DEFAULT
                    };
                    let (mut simd_stats, mut scalar_stats) =
                        (Etc2Stats::default(), Etc2Stats::default());
                    let (mut vector, mut scalar) = (Vec::new(), Vec::new());
                    let pixels = rgb.as_chunks::<3>().0;
                    let ctx = &mut Ctx {
                        tuning: &tuning,
                        stats: &mut simd_stats,
                    };
                    encode_tiles::<true>(pixels, w as usize, h as usize, &mut vector, ctx);
                    let ctx = &mut Ctx {
                        tuning: &tuning,
                        stats: &mut scalar_stats,
                    };
                    encode_tiles::<false>(pixels, w as usize, h as usize, &mut scalar, ctx);
                    assert_eq!(vector, scalar);
                    assert_eq!(simd_stats, scalar_stats);
                    if replicate_edges == Etc2Tuning::DEFAULT.replicate_edges {
                        assert_eq!(encode_level(&rgb, w, h).unwrap(), scalar);
                    }
                }
            }
        }
    }

    #[test]
    fn mean_of_matches_integer_division() {
        for count in 1..=16 {
            for sum in 0..=count * 255 {
                assert_eq!(mean_of(sum, count), sum / count, "{sum} / {count}");
            }
        }
    }

    #[test]
    fn border_blocks_pad_by_replication_not_black() {
        // 5x6 flat colour: every block but the first is partial. Zero padding
        // would drag the fitted plane towards black inside the image.
        let (w, h) = (5u32, 6u32);
        let colour = [200u8, 120, 40];
        let rgb: Vec<u8> = colour
            .iter()
            .copied()
            .cycle()
            .take((w * h * 3) as usize)
            .collect();
        let decoded = decode_level(&encode_level(&rgb, w, h).unwrap(), w, h).unwrap();
        for pixel in decoded.as_chunks::<3>().0 {
            for c in 0..3 {
                assert!(pixel[c].abs_diff(colour[c]) <= 2, "{pixel:?} vs {colour:?}");
            }
        }
    }

    #[test]
    fn container_sizes_match_spec_for_all_velvet_variants() {
        assert_eq!(etc2_level_count(300, 450, true), 9);
        assert_eq!(etc2_payload_len(300, 450, 9), Some(90_912));
        assert_eq!(etc2_level_count(640, 360, true), 10);
        assert_eq!(etc2_payload_len(640, 360, 10), Some(153_960));
        assert_eq!(etc2_level_count(1280, 720, false), 1);
        assert_eq!(etc2_payload_len(1280, 720, 1), Some(460_800));
    }

    #[test]
    fn all_five_etc2_modes_pack_and_decode_validly() {
        // Planar gradient
        let mut grad = [[0u8; 3]; 16];
        for y in 0..4 {
            for x in 0..4 {
                grad[y * 4 + x] = [
                    (20 + x * 40) as u8,
                    (40 + y * 45) as u8,
                    (80 + x * 20 + y * 15) as u8,
                ];
            }
        }
        let ([o, h, v], p_err) = try_planar(&grad, 0xFFFF);
        let p_blk = pack_planar(o, h, v);
        assert!(p_err < 2500, "planar gradient error too high: {p_err}");
        let hi = u32::from_be_bytes(p_blk[0..4].try_into().unwrap());
        assert_ne!(hi & 2, 0, "planar must set diff bit");
        let r_base = ((hi >> 27) & 31) as i32;
        let dr = sign_extend_3((hi >> 24) & 7);
        let g_base = ((hi >> 19) & 31) as i32;
        let dg = sign_extend_3((hi >> 16) & 7);
        let b_base = ((hi >> 11) & 31) as i32;
        let db = sign_extend_3((hi >> 8) & 7);
        assert!((0..=31).contains(&(r_base + dr)));
        assert!((0..=31).contains(&(g_base + dg)));
        assert!(
            !(0..=31).contains(&(b_base + db)),
            "planar must overflow B+dB"
        );

        // T-mode bit-packing overflow invariant across all 4-bit color combinations (sampled)
        for r1 in [0u32, 3, 7, 12, 15] {
            for g1 in [0u32, 8, 15] {
                for b1 in [0u32, 9, 15] {
                    let t_blk = pack_t([r1, g1, b1], [15 - r1, 15 - g1, 15 - b1], 3, 0x000C_000A);
                    let thi = u32::from_be_bytes(t_blk[0..4].try_into().unwrap());
                    let tr = ((thi >> 27) & 31) as i32 + sign_extend_3((thi >> 24) & 7);
                    assert!(
                        !(0..=31).contains(&tr),
                        "T-mode must overflow R+dR for r1={r1}"
                    );
                    let dec = decode_block(t_blk);
                    let d = DISTANCE_TABLE[3];
                    // bit 0 = (0,0): msb=0, lsb=0 -> palette[0] = c1
                    assert_eq!(dec[0][0], clamp_u8(extend_4to8(r1)));
                    // bit 1 = (0,1): msb=0, lsb=1 -> palette[1] = c2 + d
                    assert_eq!(dec[4][0], clamp_u8(extend_4to8(15 - r1) + d));
                    // bit 2 = (0,2): msb=1, lsb=0 -> palette[2] = c2
                    assert_eq!(dec[8][0], clamp_u8(extend_4to8(15 - r1)));
                    // bit 3 = (0,3): msb=1, lsb=1 -> palette[3] = c2 - d
                    assert_eq!(dec[12][0], clamp_u8(extend_4to8(15 - r1) - d));

                    let h_blk = pack_h([r1, g1, b1], [15 - r1, 15 - g1, 15 - b1], 2, 0x0000_0000);
                    let hhi = u32::from_be_bytes(h_blk[0..4].try_into().unwrap());
                    let hr = ((hhi >> 27) & 31) as i32 + sign_extend_3((hhi >> 24) & 7);
                    let hg = ((hhi >> 19) & 31) as i32 + sign_extend_3((hhi >> 16) & 7);
                    assert!((0..=31).contains(&hr), "H-mode must keep R+dR valid");
                    assert!(!(0..=31).contains(&hg), "H-mode must overflow G+dG");
                }
            }
        }
    }

    #[test]
    fn container_round_trip_and_psnr_on_non_multiple_of_4_poster() {
        let w = 300u32;
        let h = 450u32;
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 3) as usize;
                rgb[o] = ((x * 255) / w) as u8;
                rgb[o + 1] = ((y * 255) / h) as u8;
                rgb[o + 2] = (((x + y) * 127) / (w + h)) as u8;
            }
        }
        let container = build_container(&rgb, w, h, true).unwrap();
        let hdr = parse_container_header(&container).expect("valid VET2 header");
        assert_eq!(
            (hdr.width, hdr.height, hdr.levels, hdr.payload_len),
            (300, 450, 9, 90_912)
        );
        let l0_len = etc2_level_bytes(w, h).unwrap();
        let decoded = decode_level(
            &container[ETC2_HEADER_BYTES..ETC2_HEADER_BYTES + l0_len],
            w,
            h,
        )
        .unwrap();
        let mse: f64 = rgb
            .iter()
            .zip(decoded.iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / (rgb.len() as f64);
        let psnr = 10.0 * (255.0_f64 * 255.0 / mse.max(1e-9)).log10();
        assert!(
            psnr > 42.0,
            "smooth gradient PSNR should exceed 42 dB, got {psnr:.2}"
        );
        assert!(parse_container_header(&container[..container.len() - 1]).is_none());
    }
}
