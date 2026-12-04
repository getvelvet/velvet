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
    if width == 0 || height == 0 || width > MAX_ARTWORK_DIMENSION || height > MAX_ARTWORK_DIMENSION {
        return None;
    }
    let bx = usize::try_from(width.div_ceil(4)).ok()?;
    let by = usize::try_from(height.div_ceil(4)).ok()?;
    bx.checked_mul(by)?.checked_mul(8)
}

pub fn etc2_payload_len(width: u32, height: u32, levels: u8) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_ARTWORK_DIMENSION || height > MAX_ARTWORK_DIMENSION {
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

    // Fix bit 63 (hi bit 31) so R_base + dR is in 0..=31.
    let dr = sign_extend_3((hi >> 24) & 7);
    let r_lo4 = ((hi >> 27) & 15) as i32;
    if !(0..=31).contains(&(r_lo4 + dr)) {
        hi |= 1 << 31;
    }

    // Fix bit 55 (hi bit 23) so G_base + dG is in 0..=31.
    let dg = sign_extend_3((hi >> 16) & 7);
    let g_lo4 = ((hi >> 19) & 15) as i32;
    if !(0..=31).contains(&(g_lo4 + dg)) {
        hi |= 1 << 23;
    }

    // Fix bits 47..45 (hi bits 15..13) and bit 42 (hi bit 10) so B_base + dB is OUTSIDE 0..=31.
    // B_base is hi[15..11] = (b_hi3 << 2) | bo2, dB is hi[10..8] = (bit10 << 2) | (bo3 >> 1).
    let bo2 = (bo >> 3) & 3;
    let db_lo2 = (bo >> 1) & 3;
    // Try bit10 = 1 (negative dB in -4..-1) with b_hi3 = 0 -> B_base = bo2 (0..=3), dB = db_lo2 - 4 (-4..=-1).
    // If bo2 + (db_lo2 - 4) < 0, overflow! Otherwise set bit10 = 0 (positive dB in 0..=3) and b_hi3 = 7 -> B_base = 28..=31.
    let neg_db = (db_lo2 as i32) - 4;
    if (bo2 as i32) + neg_db < 0 {
        hi |= 1 << 10;
    } else if db_lo2 > 0 && (28 + bo2 as i32) + (db_lo2 as i32) > 31 {
        hi |= 7 << 13;
    } else {
        // bo2 == 3 && db_lo2 == 0 -> B_base=3, dB=-4 gives -1 < 0!
        // Always covered by the negative branch above unless bo2 + neg_db >= 0 (only when bo2 == 3 && db_lo2 >= 1 -> pos branch 31 + db_lo2 > 31!).
        hi |= 7 << 13;
    }

    let lo: u32 = ((gh & 127) << 25)
        | ((bh & 63) << 19)
        | ((rv & 63) << 13)
        | ((gv & 127) << 6)
        | (bv & 63);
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

#[cfg(target_arch = "x86_64")]
#[path = "etc2_simd.rs"]
mod simd;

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
    [(sum[0] + n / 2) / n, (sum[1] + n / 2) / n, (sum[2] + n / 2) / n]
}

fn try_planar_full(pixels: &[[u8; 3]; 16]) -> ([u8; 8], i64) {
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
    (pack_planar(o, h, v), err)
}

fn try_planar(pixels: &[[u8; 3]; 16], mask: u16) -> ([u8; 8], i64) {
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
    let det = s1 * (sxx * syy - sxy * sxy) - sx * (sx * syy - sxy * sy) + sy * (sx * sxy - sxx * sy);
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

    let blk = pack_planar([ro, go, bo], [rh, gh, bh], [rv, gv, bv]);
    let dec = decode_block(blk);
    let mut err = 0i64;
    for i in 0..16 {
        if (mask & (1u16 << i)) != 0 {
            let a = [i32::from(pixels[i][0]), i32::from(pixels[i][1]), i32::from(pixels[i][2])];
            let b = [i32::from(dec[i][0]), i32::from(dec[i][1]), i32::from(dec[i][2])];
            err += pixel_err(a, b);
        }
    }
    (blk, err)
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

fn th_endpoints(pixels: &[[u8; 3]; 16], mask: u16) -> [[u32; 3]; 2] {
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
    // 2 iterations of k-means to find the two dominant colors.
    for _ in 0..2 {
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
                for ch in 0..3 { s0[ch] += p[ch]; }
                n0 += 1;
            } else {
                for ch in 0..3 { s1[ch] += p[ch]; }
                n1 += 1;
            }
        }
        if n0 > 0 {
            c_lo = [s0[0] / n0, s0[1] / n0, s0[2] / n0];
        }
        if n1 > 0 {
            c_hi = [s1[0] / n1, s1[1] / n1, s1[2] / n1];
        }
    }

    [c_lo.map(quant_4), c_hi.map(quant_4)]
}

fn try_th_modes(pixels: &[[u8; 3]; 16], mask: u16, mut best_blk: [u8; 8], mut best_err: i64) -> ([u8; 8], i64) {
    let [q_lo, q_hi] = th_endpoints(pixels, mask);
    // Try T-mode with both (lo, hi) and (hi, lo) assignments across all 8 distances.
    for (p1, p2) in [(q_lo, q_hi), (q_hi, q_lo)] {
        let e1 = [extend_4to8(p1[0]), extend_4to8(p1[1]), extend_4to8(p1[2])];
        let e2 = [extend_4to8(p2[0]), extend_4to8(p2[1]), extend_4to8(p2[2])];
        for (d_idx, &d) in DISTANCE_TABLE.iter().enumerate() {
            let pal = [
                [clamp_u8(e1[0]), clamp_u8(e1[1]), clamp_u8(e1[2])],
                [clamp_u8(e2[0] + d), clamp_u8(e2[1] + d), clamp_u8(e2[2] + d)],
                [clamp_u8(e2[0]), clamp_u8(e2[1]), clamp_u8(e2[2])],
                [clamp_u8(e2[0] - d), clamp_u8(e2[1] - d), clamp_u8(e2[2] - d)],
            ];
            let (err, lo) = eval_palette_4(pixels, mask, pal);
            if err < best_err {
                best_err = err;
                best_blk = pack_t(p1, p2, d_idx, lo);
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
                [clamp_u8(e1[0] + d), clamp_u8(e1[1] + d), clamp_u8(e1[2] + d)],
                [clamp_u8(e1[0] - d), clamp_u8(e1[1] - d), clamp_u8(e1[2] - d)],
                [clamp_u8(e2[0] + d), clamp_u8(e2[1] + d), clamp_u8(e2[2] + d)],
                [clamp_u8(e2[0] - d), clamp_u8(e2[1] - d), clamp_u8(e2[2] - d)],
            ];
            let (err, lo) = eval_palette_4(pixels, mask, pal);
            if err < best_err {
                best_err = err;
                best_blk = pack_h(p1, p2, d_idx, lo);
            }
        }
    }

    (best_blk, best_err)
}

const SUB_LEFT: [(usize, usize); 8] = [(0, 0), (0, 1), (0, 2), (0, 3), (1, 0), (1, 1), (1, 2), (1, 3)];
const SUB_RIGHT: [(usize, usize); 8] = [(2, 0), (2, 1), (2, 2), (2, 3), (3, 0), (3, 1), (3, 2), (3, 3)];
const SUB_TOP: [(usize, usize); 8] = [(0, 0), (1, 0), (2, 0), (3, 0), (0, 1), (1, 1), (2, 1), (3, 1)];
const SUB_BOT: [(usize, usize); 8] = [(0, 2), (1, 2), (2, 2), (3, 2), (0, 3), (1, 3), (2, 3), (3, 3)];

/// Encode one 4x4 RGB block (row-major) into an 8-byte ETC2 RGB8 block.
/// `mask` has bit `y * 4 + x` set for in-bounds pixels (0xFFFF for interior blocks).
pub fn encode_block(pixels: &[[u8; 3]; 16], mask: u16) -> [u8; 8] {
    #[cfg(target_arch = "x86_64")]
    if mask == u16::MAX && std::is_x86_feature_detected!("avx2") {
        return encode_block_impl::<true>(pixels, mask);
    }
    encode_block_impl::<false>(pixels, mask)
}

#[cfg(target_arch = "x86_64")]
type SimdBlock = simd::Block;
#[cfg(not(target_arch = "x86_64"))]
type SimdBlock = ();

fn encode_block_impl<const AVX2: bool>(pixels: &[[u8; 3]; 16], mask: u16) -> [u8; 8] {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: this specialization is selected only on CPUs with AVX2.
    let simd_block = AVX2.then(|| unsafe { simd::Block::new(pixels) });
    let scalar_planar = || if mask == u16::MAX { try_planar_full(pixels) } else { try_planar(pixels, mask) };
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the AVX2 specialization constructed the SIMD block.
    let planar = simd_block.as_ref().map_or_else(scalar_planar, |b| unsafe { b.planar() });
    #[cfg(not(target_arch = "x86_64"))]
    let (planar, simd_block) = (scalar_planar(), None::<SimdBlock>);
    search_modes::<AVX2>(pixels, mask, planar, simd_block.as_ref())
}

fn search_modes<const AVX2: bool>(
    pixels: &[[u8; 3]; 16],
    mask: u16,
    (mut best_blk, mut best_err): ([u8; 8], i64),
    _simd_block: Option<&SimdBlock>,
) -> [u8; 8] {
    let n = i64::from(mask.count_ones());
    // On a full block, average weighted squared error <= 4 per sample.
    if best_err <= 40 * n {
        return best_blk;
    }

    // Near a good planar fit, keep searching the narrow intensity tables:
    // they encode low-amplitude residuals (e.g. grain) that a plane cannot.
    let narrow = best_err <= 160 * n;
    let tables = if narrow {
        &MODIFIER_TABLES[..2]
    } else {
        &MODIFIER_TABLES[..]
    };
    for (flip, (s0, s1)) in [(false, (&SUB_LEFT, &SUB_RIGHT)), (true, (&SUB_TOP, &SUB_BOT))] {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the AVX2 specialization constructed the SIMD block.
        let split = if AVX2 { _simd_block.map(|b| unsafe { b.split(flip) }) } else { None };
        let eval = |second, base| {
            #[cfg(target_arch = "x86_64")]
            if let Some((halves, _)) = &split {
                // SAFETY: the AVX2 specialization constructed these halves.
                return unsafe { simd::subblock(halves, flip, second, base, tables) };
            }
            eval_subblock(pixels, mask, if second { s1 } else { s0 }, base, tables)
        };
        let means = || [subblock_mean(pixels, mask, s0), subblock_mean(pixels, mask, s1)];
        #[cfg(target_arch = "x86_64")]
        let [m0, m1] = split.as_ref().map_or_else(means, |(_, means)| *means);
        #[cfg(not(target_arch = "x86_64"))]
        let [m0, m1] = means();
        let eval_pair = |a, b, limit| {
            #[cfg(target_arch = "x86_64")]
            if narrow && let Some((halves, _)) = &split {
                // SAFETY: only the AVX2 specialization constructs these halves.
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
        let dr = (quant_5(m1[0]) as i32 - r1).clamp(-4, 3);
        let dg = (quant_5(m1[1]) as i32 - g1).clamp(-4, 3);
        let db = (quant_5(m1[2]) as i32 - b1).clamp(-4, 3);
        let r2 = r1 + dr;
        let g2 = g1 + dg;
        let b2 = b1 + db;
        if (0..=31).contains(&r2) && (0..=31).contains(&g2) && (0..=31).contains(&b2) {
            let c1 = [extend_5to8(r1 as u32), extend_5to8(g1 as u32), extend_5to8(b1 as u32)];
            let c2 = [extend_5to8(r2 as u32), extend_5to8(g2 as u32), extend_5to8(b2 as u32)];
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
                best_blk = (((hi as u64) << 32) | u64::from(selectors)).to_be_bytes();
                // A good differential fit still models texture, unlike accepting
                // the plane alone. Skip additional trials below 3 RMS levels.
                if narrow && best_err <= 85 * n {
                    return best_blk;
                }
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
            best_blk = (((hi as u64) << 32) | u64::from(selectors)).to_be_bytes();
        }
    }

    // High-contrast blocks (text, sharp edges): refine with T and H modes.
    if best_err > 12_000 {
        #[cfg(target_arch = "x86_64")]
        if AVX2 && let Some(block) = _simd_block {
            // SAFETY: the AVX2 specialization constructed the full block.
            return unsafe { simd::th_modes(block, th_endpoints(pixels, mask), best_blk, best_err).0 };
        }
        best_blk = try_th_modes(pixels, mask, best_blk, best_err).0;
    }

    best_blk
}

/// Encodes one RGB8 level (`width * height * 3` bytes) into tightly packed ETC2 RGB8 blocks.
pub fn encode_level_into(rgb: &[u8], width: u32, height: u32, out: &mut Vec<u8>) -> Result<()> {
    let w = width as usize;
    let h = height as usize;
    if w.checked_mul(h).and_then(|px| px.checked_mul(3)) != Some(rgb.len()) {
        bail!("RGB buffer length mismatch for {width}x{height}");
    }
    if w != 0 && h != 0 {
        out.reserve(w.div_ceil(4) * h.div_ceil(4) * 8);
        let pixels = rgb.as_chunks::<3>().0;
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            encode_tiles::<true>(pixels, w, h, out);
            return Ok(());
        }
        encode_tiles::<false>(pixels, w, h, out);
    }
    Ok(())
}

fn encode_tiles<const AVX2: bool>(rgb: &[[u8; 3]], w: usize, h: usize, out: &mut Vec<u8>) {
    let append_edge = |x: usize, y: usize, out: &mut Vec<u8>| {
        let mut tile = [[0; 3]; 16];
        let mut mask = 0u16;
        let n = (w - x).min(4);
        for j in 0..(h - y).min(4) {
            let start = (y + j) * w + x;
            tile[j * 4..j * 4 + n].copy_from_slice(&rgb[start..start + n]);
            mask |= ((1 << n) - 1) << (4 * j);
        }
        out.extend_from_slice(&encode_block_impl::<false>(&tile, mask));
    };
    let full_h = h / 4 * 4;
    for y in (0..full_h).step_by(4) {
        let rows: [_; 4] = std::array::from_fn(|i| rgb[(y + i) * w..(y + i + 1) * w].as_chunks::<4>().0);
        let mut tiles = rows[0].iter().zip(rows[1]).zip(rows[2]).zip(rows[3])
            .map(|(((a, b), c), d)| [*a, *b, *c, *d]);
        #[cfg(target_arch = "x86_64")]
        if AVX2 {
            while let Some(a) = tiles.next() {
                let a = a.as_flattened().first_chunk::<16>().unwrap();
                let Some(b) = tiles.next() else {
                    out.extend_from_slice(&encode_block_impl::<true>(a, u16::MAX));
                    break;
                };
                let b = b.as_flattened().first_chunk::<16>().unwrap();
                // SAFETY: the caller selected this specialization after detecting AVX2.
                let [a, b] = unsafe { simd::encode_pair(a, b) };
                out.extend_from_slice(&a);
                out.extend_from_slice(&b);
            }
        }
        for tile in tiles.by_ref() {
            let tile = tile.as_flattened().first_chunk::<16>().unwrap();
            out.extend_from_slice(&encode_block_impl::<false>(tile, u16::MAX));
        }
        if !w.is_multiple_of(4) {
            append_edge(w / 4 * 4, y, out);
        }
    }
    if full_h != h {
        for x in (0..w).step_by(4) {
            append_edge(x, full_h, out);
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
fn downsample_2x2(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        return downsample_impl::<true>(src, w, h);
    }
    downsample_impl::<false>(src, w, h)
}

fn downsample_impl<const AVX2: bool>(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let stride = w as usize * 3;
    let mut dst = vec![0u8; nw as usize * nh as usize * 3];
    for (y, dst) in dst.chunks_exact_mut(nw as usize * 3).enumerate() {
        let row = |i| &src[i * stride..(i + 1) * stride];
        let top = row(y * 2);
        let bot = row((y * 2 + 1).min(h as usize - 1));
        let start = 0;
        #[cfg(target_arch = "x86_64")]
        let start = if AVX2 && w >= 8 {
            // SAFETY: AVX2 was detected by downsample_2x2, and each row
            // contains at least two source pixels per destination pixel.
            unsafe { simd::downsample_row(top, bot, dst) }
        } else {
            start
        };
        let filter = |a, b, c, d| ((u16::from(a) + u16::from(b) + u16::from(c) + u16::from(d) + 2) >> 2) as u8;
        for (x, pixel) in dst.as_chunks_mut::<3>().0.iter_mut().enumerate().skip(start) {
            let a = x * 6;
            let b = (a + 3).min(stride - 3);
            *pixel = std::array::from_fn(|c| filter(top[a + c], top[b + c], bot[a + c], bot[b + c]));
        }
    }
    (dst, nw, nh)
}

/// Build a complete `VET2` container from an RGB8 image (`mipmaps = false` for backdrops).
pub fn build_container(rgb: &[u8], width: u32, height: u32, mipmaps: bool) -> Result<Vec<u8>> {
    let levels = etc2_level_count(width, height, mipmaps);
    let payload_len = etc2_payload_len(width, height, levels).context("invalid ETC2 container size")?;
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

    encode_level_into(rgb, width, height, &mut out)?;
    if levels > 1 {
        let (mut cur, mut cw, mut ch) = downsample_2x2(rgb, width, height);
        for level in 1..levels {
            encode_level_into(&cur, cw, ch, &mut out)?;
            if level + 1 < levels {
                let next = downsample_2x2(&cur, cw, ch);
                cur = next.0;
                cw = next.1;
                ch = next.2;
            }
        }
    }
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

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_matches_scalar_blocks() {
        if !std::is_x86_feature_detected!("avx2") {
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
            let pixels = std::array::from_fn(|_| base.map(|c| {
                if i % 2 == 0 { next() } else { c.saturating_add_signed((next() % 21) as i8 - 10) }
            }));
            assert_eq!(encode_block_impl::<true>(&pixels, u16::MAX), encode_block_impl::<false>(&pixels, u16::MAX));
            if i % 7 == 0 {
                let other = std::array::from_fn(|_| [next(), next(), next()]);
                // SAFETY: AVX2 support was checked before entering the loop.
                let plans = unsafe {
                    simd::planar_pair(&simd::Block::new(&pixels), &simd::Block::new(&other))
                };
                assert_eq!(plans, [try_planar_full(&pixels), try_planar_full(&other)]);
                let endpoints = th_endpoints(&pixels, u16::MAX);
                // SAFETY: AVX2 support was checked before entering the loop.
                let block = unsafe { simd::Block::new(&pixels) };
                let incumbent = [0; 8];
                let (expected, err) = try_th_modes(&pixels, u16::MAX, incumbent, i64::MAX);
                // SAFETY: AVX2 support was checked before entering the loop.
                unsafe {
                    assert_eq!(simd::th_modes(&block, endpoints, incumbent, i64::MAX), (expected, err));
                    assert_eq!(simd::th_modes(&block, endpoints, incumbent, err), (incumbent, err));
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_paired_tables_match_scalar_scores_and_selectors() {
        if !std::is_x86_feature_detected!("avx2") {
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
            let pixels = std::array::from_fn(|_| center.map(|c| (c + next() % 63 - 31).clamp(0, 255) as u8));
            // SAFETY: AVX2 support was checked above.
            let block = unsafe { simd::Block::new(&pixels) };
            for (flip, s0, s1) in [(false, &SUB_LEFT, &SUB_RIGHT), (true, &SUB_TOP, &SUB_BOT)] {
                let tables = &MODIFIER_TABLES[..2];
                let (cw0, err0, sel0) = eval_subblock(&pixels, u16::MAX, s0, a, tables);
                let (cw1, err1, sel1) = eval_subblock(&pixels, u16::MAX, s1, b, tables);
                // SAFETY: AVX2 support was checked above.
                let got = unsafe { simd::narrow_pair(&block.split(flip).0, flip, a, b) };
                assert_eq!(got, Some((cw0, cw1, err0 + err1, sel0 | sel1)));
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_matches_scalar_mips_and_tile_edges() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        for w in 1..20 {
            for h in [1, 4, 5, 9] {
                let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 73 + i / 7) as u8).collect();
                assert_eq!(downsample_impl::<true>(&rgb, w, h), downsample_impl::<false>(&rgb, w, h));
                let mut scalar = Vec::new();
                encode_tiles::<false>(rgb.as_chunks::<3>().0, w as usize, h as usize, &mut scalar);
                assert_eq!(encode_level(&rgb, w, h).unwrap(), scalar);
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
                grad[y * 4 + x] = [(20 + x * 40) as u8, (40 + y * 45) as u8, (80 + x * 20 + y * 15) as u8];
            }
        }
        let (p_blk, p_err) = try_planar(&grad, 0xFFFF);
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
        assert!(!(0..=31).contains(&(b_base + db)), "planar must overflow B+dB");

        // T-mode bit-packing overflow invariant across all 4-bit color combinations (sampled)
        for r1 in [0u32, 3, 7, 12, 15] {
            for g1 in [0u32, 8, 15] {
                for b1 in [0u32, 9, 15] {
                    let t_blk = pack_t([r1, g1, b1], [15 - r1, 15 - g1, 15 - b1], 3, 0x000C_000A);
                    let thi = u32::from_be_bytes(t_blk[0..4].try_into().unwrap());
                    let tr = ((thi >> 27) & 31) as i32 + sign_extend_3((thi >> 24) & 7);
                    assert!(!(0..=31).contains(&tr), "T-mode must overflow R+dR for r1={r1}");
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
        assert_eq!((hdr.width, hdr.height, hdr.levels, hdr.payload_len), (300, 450, 9, 90_912));
        let l0_len = etc2_level_bytes(w, h).unwrap();
        let decoded = decode_level(&container[ETC2_HEADER_BYTES..ETC2_HEADER_BYTES + l0_len], w, h).unwrap();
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
        assert!(psnr > 42.0, "smooth gradient PSNR should exceed 42 dB, got {psnr:.2}");
        assert!(parse_container_header(&container[..container.len() - 1]).is_none());
    }
}
