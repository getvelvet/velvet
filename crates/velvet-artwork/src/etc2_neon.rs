//! AArch64 NEON backend for full ETC2 blocks and RGB mip rows.
//! See `etc2_simd.rs` for the shared backend interface.

use std::arch::aarch64::*;

use super::{Ctx, DISTANCE_TABLE, MODIFIER_TABLES, Planar};

pub(super) const BACKEND_ID: u8 = 2;

pub(super) fn available() -> bool {
    true
}

const TRANSPOSE: [u8; 16] = [0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15];
const FLIPPED: [u8; 16] = [0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15];
const SELECTOR_BITS: [u8; 8] = [1, 2, 4, 8, 16, 32, 64, 128];

type Rgb = [int16x8_t; 3];
type Error = [int32x4_t; 2];

#[inline]
#[target_feature(enable = "neon")]
fn load_bytes(bytes: &[u8; 16]) -> uint8x16_t {
    // SAFETY: the array has 16 readable bytes and the module requires NEON.
    unsafe { vld1q_u8(bytes.as_ptr()) }
}

#[inline]
#[target_feature(enable = "neon")]
fn widen(channels: [uint8x16_t; 3], second: bool) -> Rgb {
    channels.map(|c| {
        let half = if second {
            vget_high_u8(c)
        } else {
            vget_low_u8(c)
        };
        vreinterpretq_s16_u16(vmovl_u8(half))
    })
}

#[inline]
#[target_feature(enable = "neon")]
fn residual(pixels: Rgb, base: [i32; 3]) -> Rgb {
    std::array::from_fn(|c| vsubq_s16(pixels[c], vdupq_n_s16(base[c] as i16)))
}

#[inline]
#[target_feature(enable = "neon")]
fn luma([r, g, b]: Rgb) -> int16x8_t {
    vmlaq_n_s16(vmlaq_n_s16(vshlq_n_s16::<1>(b), r, 3), g, 5)
}

#[inline]
#[target_feature(enable = "neon")]
fn squared_error([r, g, b]: Rgb) -> Error {
    let weight = |r, g, b| vmlaq_n_s32(vmlaq_n_s32(vshlq_n_s32::<1>(b), r, 3), g, 5);
    [
        weight(
            vmull_s16(vget_low_s16(r), vget_low_s16(r)),
            vmull_s16(vget_low_s16(g), vget_low_s16(g)),
            vmull_s16(vget_low_s16(b), vget_low_s16(b)),
        ),
        weight(
            vmull_high_s16(r, r),
            vmull_high_s16(g, g),
            vmull_high_s16(b, b),
        ),
    ]
}

#[inline]
#[target_feature(enable = "neon")]
fn sum_error([a, b]: Error) -> i32 {
    vaddvq_s32(vaddq_s32(a, b))
}

#[inline]
#[target_feature(enable = "neon")]
fn mask_bits(mask: uint16x8_t) -> u32 {
    // SAFETY: the constant contains eight readable bytes and NEON is enabled.
    let bits = unsafe { vld1_u8(SELECTOR_BITS.as_ptr()) };
    u32::from(vaddv_u8(vand_u8(vmovn_u16(mask), bits)))
}

#[inline]
#[target_feature(enable = "neon")]
fn join_masks(a: uint32x4_t, b: uint32x4_t) -> uint16x8_t {
    vcombine_u16(vmovn_u32(a), vmovn_u32(b))
}

#[inline]
fn deposit(bits: u32, flip: bool, second: bool) -> u32 {
    if flip {
        let pairs = (bits | bits << 4) & 0x0f0f;
        ((pairs | pairs << 2) & 0x3333) << (2 * u32::from(second))
    } else {
        bits << (8 * u32::from(second))
    }
}

#[inline]
#[target_feature(enable = "neon")]
fn selectors(low: uint16x8_t, high: uint16x8_t, flip: bool, second: bool) -> u32 {
    deposit(mask_bits(low), flip, second) | (deposit(mask_bits(high), flip, second) << 16)
}

/// Box-filter eight RGB outputs at a time, leaving the short tail to scalar.
#[target_feature(enable = "neon")]
pub(super) unsafe fn downsample_row(top: &[u8], bot: &[u8], dst: &mut [u8]) -> usize {
    let (top, _) = top.as_chunks::<48>();
    let (bot, _) = bot.as_chunks::<48>();
    let (dst, _) = dst.as_chunks_mut::<24>();
    let mut done = 0;
    for ((a, b), out) in top.iter().zip(bot).zip(dst) {
        // SAFETY: each input chunk holds 16 RGB pixels (48 bytes). This module
        // is compiled with NEON.
        let (a, b) = unsafe { (vld3q_u8(a.as_ptr()), vld3q_u8(b.as_ptr())) };
        let average = |a, b| vrshrn_n_u16::<2>(vaddq_u16(vpaddlq_u8(a), vpaddlq_u8(b)));
        let rgb = uint8x8x3_t(average(a.0, b.0), average(a.1, b.1), average(a.2, b.2));
        // SAFETY: the output chunk holds all eight RGB pixels (24 bytes).
        unsafe { vst3_u8(out.as_mut_ptr(), rgb) };
        done += 8;
    }
    done
}

/// A full tile as loaded. The planar fit and the mode search both work on
/// channel planes here, so this is already the `Block`.
#[derive(Clone, Copy)]
pub(super) struct Rows(Block);

impl Rows {
    /// Every tile but an image's first is loaded from 4 bytes early, which
    /// keeps the image's last tile inside the buffer.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn load(rgb: &[u8], at: usize, stride: usize) -> Self {
        const AT_0: [u8; 16] = [0, 3, 6, 9, 1, 4, 7, 10, 2, 5, 8, 11, 255, 255, 255, 255];
        const AT_4: [u8; 16] = [4, 7, 10, 13, 5, 8, 11, 14, 6, 9, 12, 15, 255, 255, 255, 255];
        let (from, key) = if at < 4 { (at, &AT_0) } else { (at - 4, &AT_4) };
        let key = load_bytes(key);
        // Each row as [RRRR GGGG BBBB 0000].
        let [a, b, c, d]: [_; 4] = std::array::from_fn(|y| {
            let row: &[u8; 16] = rgb[from + y * stride..].first_chunk().unwrap();
            vreinterpretq_u32_u8(vqtbl1q_u8(load_bytes(row), key))
        });
        let (rg0, rg1) = (vzip1q_u32(a, b), vzip1q_u32(c, d));
        let (b0, b1) = (vzip2q_u32(a, b), vzip2q_u32(c, d));
        let halves = |a, b| (vreinterpretq_u64_u32(a), vreinterpretq_u64_u32(b));
        let (rg, b) = (halves(rg0, rg1), halves(b0, b1));
        Self(Block([
            vreinterpretq_u8_u64(vzip1q_u64(rg.0, rg.1)),
            vreinterpretq_u8_u64(vzip2q_u64(rg.0, rg.1)),
            vreinterpretq_u8_u64(vzip1q_u64(b.0, b.1)),
        ]))
    }

    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn fit(&self) -> Plane {
        let (corners, err) = self.0.planar();
        Plane { corners, err }
    }

    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn block(&self) -> Block {
        self.0
    }
}

#[derive(Clone, Copy)]
pub(super) struct Plane {
    corners: Planar,
    err: i64,
}

impl Plane {
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn err(&self) -> i64 {
        self.err
    }

    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn corners(&self) -> Planar {
        self.corners
    }
}

#[derive(Clone, Copy)]
pub(super) struct Block([uint8x16_t; 3]);

impl Block {
    #[inline]
    #[target_feature(enable = "neon")]
    fn planar(&self) -> (Planar, i64) {
        const WX: [i16; 8] = [-3, -1, 1, 3, -3, -1, 1, 3];
        const WY: [i16; 8] = [-3, -3, -3, -3, -1, -1, -1, -1];
        const X: [i16; 8] = [0, 1, 2, 3, 0, 1, 2, 3];
        const Y: [i16; 8] = [0, 0, 0, 0, 1, 1, 1, 1];
        const QUANT: [u32; 4] = [63, 127, 63, 63];
        const UP: [i32; 4] = [2, 1, 2, 2];
        const DOWN: [i32; 4] = [-4, -6, -4, -4];
        // SAFETY: each constant holds the lanes read, and NEON is enabled.
        let (wx, wy, x, y, quant, up, down) = unsafe {
            (
                vld1q_s16(WX.as_ptr()),
                vld1q_s16(WY.as_ptr()),
                vld1q_s16(X.as_ptr()),
                vld1q_s16(Y.as_ptr()),
                vld1q_u32(QUANT.as_ptr()),
                vld1q_s32(UP.as_ptr()),
                vld1q_s32(DOWN.as_ptr()),
            )
        };
        let wy_low = vaddq_s16(wy, vdupq_n_s16(4));
        // Per channel: pixel sum and the centered x / y moments, as i16x8
        // partials (every partial sum stays within +-8160).
        let parts = self.0.map(|p| {
            let lo = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(p)));
            let hi = vreinterpretq_s16_u16(vmovl_high_u8(p));
            let sum = vaddq_s16(lo, hi);
            (
                sum,
                vmulq_s16(sum, wx),
                vmlaq_s16(vmulq_s16(lo, wy), hi, wy_low),
            )
        });
        let [(sr, xr, yr), (sg, xg, yg), (sb, xb, yb)] = parts;
        let zero = vdupq_n_s16(0);
        let b1 = vpaddq_s16(vpaddq_s16(sr, sg), vpaddq_s16(sb, xr));
        let b2 = vpaddq_s16(vpaddq_s16(xg, xb), vpaddq_s16(yr, yg));
        let b3 = vpaddq_s16(vpaddq_s16(yb, zero), zero);
        // [Sr, Sg, Sb, DXr, DXg, DXb, DYr, DYg] and [DYb, 0, ...]
        let c1 = vpaddq_s16(b1, b2);
        let c2 = vpaddq_s16(b3, zero);
        let sum = vmovl_s16(vget_low_s16(c1));
        let dx = vmovl_s16(vget_low_s16(vextq_s16::<3>(c1, c1)));
        let dy = vmovl_s16(vget_low_s16(vextq_s16::<6>(c1, c2)));
        // Endpoint numerators over 80 (see `try_planar_full`).
        let origin = vmlsq_n_s32(vmulq_n_s32(sum, 5), vaddq_s32(dx, dy), 3);
        let fits = [
            origin,
            vmlaq_n_s32(origin, dx, 8),
            vmlaq_n_s32(origin, dy, 8),
        ];
        let quantized = fits.map(|n| {
            // max(n + 40, 0) / 80 as (t / 16) / 5; t / 16 < 2^14 here.
            let t = vreinterpretq_u32_s32(vmaxq_s32(vaddq_s32(n, vdupq_n_s32(40)), vdupq_n_s32(0)));
            let color = vshrq_n_u32::<18>(vmulq_n_u32(vshrq_n_u32::<4>(t), 52_429));
            let color = vminq_u32(color, vdupq_n_u32(255));
            // (color * {63, 127} + 128) / 255, exact below 2^15.
            let z = vmlaq_u32(vdupq_n_u32(128), color, quant);
            vshrq_n_u32::<23>(vmulq_n_u32(z, 32_897))
        });
        let mut endpoints = [[0u32; 3]; 3];
        for (dst, q) in endpoints.iter_mut().zip(quantized) {
            let mut lanes = [0u32; 4];
            // SAFETY: the array holds four u32 lanes.
            unsafe { vst1q_u32(lanes.as_mut_ptr(), q) };
            *dst = [lanes[0], lanes[1], lanes[2]];
        }
        let [o, h, v] = quantized.map(|q| {
            let e = vorrq_u32(vshlq_u32(q, up), vshlq_u32(q, down));
            vmovn_s32(vreinterpretq_s32_u32(e))
        });
        let dh = vsub_s16(h, o);
        let dv = vsub_s16(v, o);
        let start = vadd_s16(vshl_n_s16::<2>(o), vdup_n_s16(2));
        let y_low = vaddq_s16(y, vdupq_n_s16(2));
        macro_rules! channel {
            ($c:literal) => {{
                let top = vmlaq_lane_s16::<$c>(
                    vmlaq_lane_s16::<$c>(vdupq_lane_s16::<$c>(start), x, dh),
                    y,
                    dv,
                );
                let bottom = vmlaq_lane_s16::<$c>(
                    vmlaq_lane_s16::<$c>(vdupq_lane_s16::<$c>(start), x, dh),
                    y_low,
                    dv,
                );
                let fitted = vcombine_u8(vqshrun_n_s16::<2>(top), vqshrun_n_s16::<2>(bottom));
                let diff = vabdq_u8(self.0[$c], fitted);
                let sq_lo = vmull_u8(vget_low_u8(diff), vget_low_u8(diff));
                let sq_hi = vmull_high_u8(diff, diff);
                vpadalq_u16(vpaddlq_u16(sq_lo), sq_hi)
            }};
        }
        let total = vmlaq_n_u32(
            vmlaq_n_u32(vshlq_n_u32::<1>(channel!(2)), channel!(0), 3),
            channel!(1),
            5,
        );
        (endpoints, i64::from(vaddvq_u32(total)))
    }

    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn split(&self, flip: bool) -> (Split, [[i32; 3]; 2]) {
        let indices = load_bytes(if flip { &FLIPPED } else { &TRANSPOSE });
        let split = Split(self.0.map(|c| vqtbl1q_u8(c, indices)));
        let means = split.means();
        (split, means)
    }

    #[target_feature(enable = "neon")]
    fn th_endpoints(&self, iterations: u8) -> [[u32; 3]; 2] {
        // Seed from the first min/max luma samples in row-major order.
        let pixels = [widen(self.0, false), widen(self.0, true)];
        let [a, b] = pixels.map(|p| luma(p));
        let lo = vminvq_s16(vminq_s16(a, b));
        let hi = vmaxvq_s16(vmaxq_s16(a, b));
        let seed = |value| {
            let value = vdupq_n_s16(value);
            let matches = mask_bits(vceqq_s16(a, value)) | (mask_bits(vceqq_s16(b, value)) << 8);
            let index = vdup_n_u8(matches.trailing_zeros() as u8);
            self.0
                .map(|c| i32::from(vget_lane_u8::<0>(vqtbl1_u8(c, index))))
        };
        let mut centers = [seed(lo), seed(hi)];
        let total = self.0.map(|c| i32::from(vaddlvq_u8(c)));
        for _ in 0..iterations {
            let first = pixels.map(|p| {
                let a = squared_error(residual(p, centers[0]));
                let b = squared_error(residual(p, centers[1]));
                join_masks(vcgeq_s32(b[0], a[0]), vcgeq_s32(b[1], a[1]))
            });
            let mask = vcombine_u8(vmovn_u16(first[0]), vmovn_u16(first[1]));
            let n0 = i32::from(vaddvq_u8(vshrq_n_u8::<7>(mask)));
            let n1 = 16 - n0;
            let s0 = self.0.map(|c| i32::from(vaddlvq_u8(vandq_u8(c, mask))));
            if n0 > 0 {
                centers[0] = s0.map(|s| super::mean_of(s, n0));
            }
            if n1 > 0 {
                centers[1] = std::array::from_fn(|c| super::mean_of(total[c] - s0[c], n1));
            }
        }
        centers.map(|c| c.map(super::quant_4))
    }

    /// Score both T orders and the parity-compatible H order per distance.
    #[target_feature(enable = "neon")]
    fn th_modes(&self, [q0, q1]: [[u32; 3]; 2], limit: i64) -> Option<([u8; 8], i64)> {
        let indices = load_bytes(&TRANSPOSE);
        let data = self.0.map(|c| vqtbl1q_u8(c, indices));
        let pixels = [widen(data, false), widen(data, true)];
        let c0 = Endpoint::new(pixels, q0.map(super::extend_4to8));
        let c1 = Endpoint::new(pixels, q1.map(super::extend_4to8));
        let distances = DISTANCE_TABLE.len();
        let h_forward = |i| (q0 > q1) == (i & 1usize != 0);
        let mut best = (limit, 0);
        let mut consider = |rank, err: int32x4_t| {
            // The rank preserves scalar order on equal scores, including the incumbent.
            best = best.min((i64::from(vaddvq_s32(err)), rank));
        };
        // Per pixel, every T palette holds both base colors or one base and
        // its two offsets; factor the shared minimums out of the 4-way ones.
        let near = pair_min(c0.error, c1.error);
        let fold = |a: [Error; 2], b: [Error; 2]| {
            let m = pair_min(a, b);
            vaddq_s32(vaddq_s32(m[0][0], m[0][1]), vaddq_s32(m[1][0], m[1][1]))
        };
        for (i, distance) in DISTANCES.into_iter().enumerate() {
            let x0 = c0.offset_min(pixels, distance);
            let x1 = c1.offset_min(pixels, distance);
            consider(1 + i, fold(near, x1));
            consider(1 + distances + i, fold(near, x0));
            if q0 != q1 {
                consider(1 + 2 * distances + i, fold(x0, x1));
            }
        }
        let (error, rank) = best;
        if rank == 0 {
            return None;
        }

        // Rebuild only the winning palette in selector order. Reordering H
        // does not affect the score, but it does affect which selector wins ties.
        let i = (rank - 1) % distances;
        let [a, b] = c0.offsets(pixels, DISTANCES[i]);
        let [c, d] = c1.offsets(pixels, DISTANCES[i]);
        let mode = (rank - 1) / distances;
        let [pa, pb, pc, pd] = match mode {
            0 => [&c0.error, &c, &c1.error, &d],
            1 => [&c1.error, &a, &c0.error, &b],
            _ if h_forward(i) => [&a, &b, &c, &d],
            _ => [&c, &d, &a, &b],
        };
        let bits = |j, second| {
            let (lo, hi) = palette_masks(pa[j], pb[j], pc[j], pd[j]);
            selectors(lo, hi, false, second)
        };
        let lo = bits(0, false) | bits(1, true);
        let packed = match mode {
            0 => super::pack_t(q0, q1, i, lo),
            1 => super::pack_t(q1, q0, i, lo),
            _ if h_forward(i) => super::pack_h(q0, q1, i, lo),
            _ => super::pack_h(q1, q0, i, lo),
        };
        Some((packed, error))
    }
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn encode_tiles(
    rgb: &[u8],
    at: usize,
    stride: usize,
    out: &mut [[u8; 8]],
    ctx: &mut Ctx,
) {
    super::encode_batches(rgb, at, stride, out, ctx);
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn th_endpoints(block: &Block, iterations: u8) -> [[u32; 3]; 2] {
    block.th_endpoints(iterations)
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn th_modes(
    block: &Block,
    endpoints: [[u32; 3]; 2],
    limit: i64,
) -> Option<([u8; 8], i64)> {
    block.th_modes(endpoints, limit)
}

pub(super) struct Split([uint8x16_t; 3]);

impl Split {
    #[target_feature(enable = "neon")]
    fn means(&self) -> [[i32; 3]; 2] {
        [
            self.0
                .map(|c| (i32::from(vaddlv_u8(vget_low_u8(c))) + 4) >> 3),
            self.0
                .map(|c| (i32::from(vaddlv_u8(vget_high_u8(c))) + 4) >> 3),
        ]
    }

    /// Score both halves against the two narrow tables. Fall back to the
    /// general scorer when either half exceeds the 16-bit bounds.
    #[target_feature(enable = "neon")]
    fn narrow_pair(
        &self,
        flip: bool,
        a: [i32; 3],
        b: [i32; 3],
    ) -> Option<(usize, usize, i64, u32)> {
        let wide = TABLES[1][1].delta;
        let unclipped = headroom(a).min(headroom(b)) >= wide;
        let a = narrow_half(widen(self.0, false), a, unclipped, flip, false)?;
        let b = narrow_half(widen(self.0, true), b, unclipped, flip, true)?;
        Some((a.0, b.0, i64::from(a.1 + b.1), a.2 | b.2))
    }
}

impl Split {
    /// Exact scorer for every table, clipped or not.
    ///
    /// With `d = p - base` and `wd = (3, 5, 2) * d`, a candidate whose
    /// per-channel modifier after clamping is `m'` scores
    /// `A + K - 2 m' . wd`, where `A = d . wd` is shared by every candidate and
    /// `K = (3, 5, 2) . m'^2` is a per-candidate constant. Unclipped tables
    /// have `m' = (m, m, m)`, so only the luma projection `l = sum(wd)` and
    /// its magnitude are needed; clipped tables take the per-channel
    /// multipliers from vector lanes.
    #[target_feature(enable = "neon")]
    fn subblock(
        &self,
        flip: bool,
        second: bool,
        base: [i32; 3],
        tables: usize,
    ) -> (usize, i64, u32) {
        let pixels = widen(self.0, second);
        let d = residual(pixels, base);
        let wd = [
            vmulq_n_s16(d[0], 3),
            vmulq_n_s16(d[1], 5),
            vshlq_n_s16::<1>(d[2]),
        ];
        let own = {
            let lo = vmlal_s16(
                vmlal_s16(
                    vmull_s16(vget_low_s16(d[0]), vget_low_s16(wd[0])),
                    vget_low_s16(d[1]),
                    vget_low_s16(wd[1]),
                ),
                vget_low_s16(d[2]),
                vget_low_s16(wd[2]),
            );
            let hi = vmlal_high_s16(
                vmlal_high_s16(vmull_high_s16(d[0], wd[0]), d[1], wd[1]),
                d[2],
                wd[2],
            );
            vaddvq_s32(vaddq_s32(lo, hi))
        };
        let l = vaddq_s16(vaddq_s16(wd[0], wd[1]), wd[2]);
        let abs = vabsq_s16(l);
        let (abs_lo, abs_hi) = (vget_low_s16(abs), vget_high_s16(abs));
        let room = headroom(base);
        let clip = Clip::new(base);
        // (error << 3 | table): the minimum prefers the earlier table on ties.
        let mut packed = i64::MAX;
        macro_rules! table {
            ($t:literal) => {
                if $t < tables {
                    const SMALL: i32 = MODIFIER_TABLES[$t][0];
                    const LARGE: i32 = MODIFIER_TABLES[$t][1];
                    let err = if LARGE <= room {
                        let ks = vdupq_n_s32(10 * SMALL * SMALL);
                        let kl = vdupq_n_s32(10 * LARGE * LARGE);
                        let lo = vminq_s32(
                            vmlal_n_s16(ks, abs_lo, (-2 * SMALL) as i16),
                            vmlal_n_s16(kl, abs_lo, (-2 * LARGE) as i16),
                        );
                        let hi = vminq_s32(
                            vmlal_n_s16(ks, abs_hi, (-2 * SMALL) as i16),
                            vmlal_n_s16(kl, abs_hi, (-2 * LARGE) as i16),
                        );
                        vaddvq_s32(vaddq_s32(lo, hi))
                    } else {
                        let [a, b, c, e] = clip.candidates::<$t>(wd);
                        sum_error(palette_min(a, b, c, e))
                    };
                    packed = packed.min(i64::from(err) << 3 | $t);
                }
            };
        }
        table!(0);
        table!(1);
        table!(2);
        table!(3);
        table!(4);
        table!(5);
        table!(6);
        table!(7);
        let best = (packed & 7) as usize;
        let err = own + (packed >> 3) as i32;
        let [a, b, c, e] = MODIFIER_TABLES[best].map(|m| {
            // Per-channel clamped modifier: `K` and the `-2 m'` multipliers.
            let mc = base.map(|v| (v + m).clamp(0, 255) - v);
            let k = vdupq_n_s32(3 * mc[0] * mc[0] + 5 * mc[1] * mc[1] + 2 * mc[2] * mc[2]);
            let [r, g, bl] = mc.map(|v| (-2 * v) as i16);
            [
                vmlal_n_s16(
                    vmlal_n_s16(
                        vmlal_n_s16(k, vget_low_s16(wd[0]), r),
                        vget_low_s16(wd[1]),
                        g,
                    ),
                    vget_low_s16(wd[2]),
                    bl,
                ),
                vmlal_high_n_s16(
                    vmlal_high_n_s16(vmlal_high_n_s16(k, wd[0], r), wd[1], g),
                    wd[2],
                    bl,
                ),
            ]
        });
        let (low, high) = palette_masks(a, b, c, e);
        (best, i64::from(err), selectors(low, high, flip, second))
    }
}

/// Clamped per-channel modifiers of every table, as `-2 m'` lanes, and the
/// matching constants `K = (3, 5, 2) . m'^2`.
struct Clip {
    /// `[side][small/large][channel]`, side 0 for positive modifiers;
    /// lane `t` is table `t`.
    mult: [[[int16x8_t; 3]; 2]; 2],
    /// `[side][small/large][half]`: lane `t % 4` of half `t / 4`.
    k: [[[int32x4_t; 2]; 2]; 2],
}

/// `[small of tables 0..8]` and `[large of tables 0..8]` as u8 lanes.
const SMALL_LARGE: [[u8; 8]; 2] = {
    let mut out = [[0u8; 8]; 2];
    let mut i = 0;
    while i < 8 {
        out[0][i] = MODIFIER_TABLES[i][0] as u8;
        out[1][i] = MODIFIER_TABLES[i][1] as u8;
        i += 1;
    }
    out
};

impl Clip {
    #[inline]
    #[target_feature(enable = "neon")]
    fn new(base: [i32; 3]) -> Self {
        // SAFETY: each constant row holds eight bytes.
        let mags = SMALL_LARGE.map(|row| unsafe { vld1_u8(row.as_ptr()) });
        let room = |side: usize, c: usize| {
            let r = if side == 0 { 255 - base[c] } else { base[c] };
            vdup_n_u8(r.clamp(0, 255) as u8)
        };
        let mut mult = [[[vdupq_n_s16(0); 3]; 2]; 2];
        let mut k = [[[vdupq_n_s32(0); 2]; 2]; 2];
        for side in 0..2 {
            for class in 0..2 {
                // |m'| per channel.
                let m: [int16x8_t; 3] = std::array::from_fn(|c| {
                    vreinterpretq_s16_u16(vmovl_u8(vmin_u8(mags[class], room(side, c))))
                });
                let sq: [[int32x4_t; 2]; 3] = std::array::from_fn(|c| {
                    [
                        vmull_s16(vget_low_s16(m[c]), vget_low_s16(m[c])),
                        vmull_high_s16(m[c], m[c]),
                    ]
                });
                k[side][class] = std::array::from_fn(|h| {
                    vmlaq_n_s32(
                        vmlaq_n_s32(vshlq_n_s32::<1>(sq[2][h]), sq[0][h], 3),
                        sq[1][h],
                        5,
                    )
                });
                // -2 m' is -2 |m'| on the positive side and +2 |m'| below.
                mult[side][class] = m.map(|v| {
                    let twice = vshlq_n_s16::<1>(v);
                    if side == 0 { vnegq_s16(twice) } else { twice }
                });
            }
        }
        Self { mult, k }
    }

    /// Per-pixel `K - 2 m' . wd` (the error less `A`) for table `T`'s four
    /// selectors, in selector order `[+small, +large, -small, -large]`.
    #[inline(always)]
    fn candidates<const T: usize>(&self, wd: Rgb) -> [Error; 4] {
        // SAFETY: only reached from NEON-enabled callers.
        unsafe {
            let one = |side: usize, class: usize| -> Error {
                let mult = &self.mult[side][class];
                let kv = self.k[side][class][T / 4];
                let k = match T % 4 {
                    0 => vdupq_laneq_s32::<0>(kv),
                    1 => vdupq_laneq_s32::<1>(kv),
                    2 => vdupq_laneq_s32::<2>(kv),
                    _ => vdupq_laneq_s32::<3>(kv),
                };
                macro_rules! lanes {
                    ($l:literal) => {
                        [
                            vmlal_laneq_s16::<$l>(
                                vmlal_laneq_s16::<$l>(
                                    vmlal_laneq_s16::<$l>(k, vget_low_s16(wd[0]), mult[0]),
                                    vget_low_s16(wd[1]),
                                    mult[1],
                                ),
                                vget_low_s16(wd[2]),
                                mult[2],
                            ),
                            vmlal_high_laneq_s16::<$l>(
                                vmlal_high_laneq_s16::<$l>(
                                    vmlal_high_laneq_s16::<$l>(k, wd[0], mult[0]),
                                    wd[1],
                                    mult[1],
                                ),
                                wd[2],
                                mult[2],
                            ),
                        ]
                    };
                }
                match T {
                    0 => lanes!(0),
                    1 => lanes!(1),
                    2 => lanes!(2),
                    3 => lanes!(3),
                    4 => lanes!(4),
                    5 => lanes!(5),
                    6 => lanes!(6),
                    _ => lanes!(7),
                }
            };
            [one(0, 0), one(0, 1), one(1, 0), one(1, 1)]
        }
    }
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn narrow_pair(
    split: &Split,
    flip: bool,
    a: [i32; 3],
    b: [i32; 3],
) -> Option<(usize, usize, i64, u32)> {
    split.narrow_pair(flip, a, b)
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn subblock(
    split: &Split,
    flip: bool,
    second: bool,
    base: [i32; 3],
    tables: usize,
) -> (usize, i64, u32) {
    split.subblock(flip, second, base, tables)
}

#[inline]
fn headroom(base: [i32; 3]) -> i32 {
    let [r, g, b] = base;
    r.min(g).min(b).min(255 - r.max(g).max(b))
}

#[inline]
#[target_feature(enable = "neon")]
fn narrow_half(
    pixels: Rgb,
    base: [i32; 3],
    unclipped: bool,
    flip: bool,
    second: bool,
) -> Option<(usize, i32, u32)> {
    let delta = residual(pixels, base);
    let (a, b, base_error) = if unclipped {
        let l = luma(delta);
        let abs = vabsq_s16(l);
        // Keep the projection product and adjustment in signed i16.
        if vmaxvq_s16(abs) > i16::MAX / TABLES[1][1].slope as i16 {
            return None;
        }
        let negative = vcltzq_s16(l);
        let score = |[small, large, _, _]: [Modifier; 4]| {
            let s = small.project_narrow(abs);
            let l = large.project_narrow(abs);
            (vminq_s16(s, l), vcgtq_s16(s, l), negative)
        };
        (
            score(TABLES[0]),
            score(TABLES[1]),
            sum_error(squared_error(delta)),
        )
    } else {
        let [r, g, b] = delta.map(|d| vabsq_s16(d));
        // The largest modifier is 17. A radius of 40 keeps the weighted
        // squared error below i16::MAX: 10 * (40 + 17)^2 = 32490.
        if vmaxvq_s16(vmaxq_s16(r, vmaxq_s16(g, b))) > 40 {
            return None;
        }
        let score = |table: [i32; 4]| {
            let [a, b, c, d] = table.map(|m| {
                let [r, g, b] =
                    residual(pixels, base.map(|v| (v + m).clamp(0, 255))).map(|v| vmulq_s16(v, v));
                vmlaq_n_s16(vmlaq_n_s16(vshlq_n_s16::<1>(b), r, 3), g, 5)
            });
            let front = vminq_s16(a, b);
            let back = vminq_s16(c, d);
            let high = vcgtq_s16(front, back);
            let low = vbslq_u16(high, vcgtq_s16(c, d), vcgtq_s16(a, b));
            (vminq_s16(front, back), low, high)
        };
        (score(MODIFIER_TABLES[0]), score(MODIFIER_TABLES[1]), 0)
    };
    let a_error = vaddlvq_s16(a.0);
    let b_error = vaddlvq_s16(b.0);
    let (cw, error, low, high) = if b_error < a_error {
        (1, b_error, b.1, b.2)
    } else {
        (0, a_error, a.1, a.2)
    };
    Some((cw, base_error + error, selectors(low, high, flip, second)))
}

#[inline]
#[target_feature(enable = "neon")]
fn pair_min(a: [Error; 2], b: [Error; 2]) -> [Error; 2] {
    std::array::from_fn(|i| std::array::from_fn(|j| vminq_s32(a[i][j], b[i][j])))
}

#[inline]
#[target_feature(enable = "neon")]
fn palette_min(a: Error, b: Error, c: Error, d: Error) -> Error {
    std::array::from_fn(|i| vminq_s32(vminq_s32(a[i], b[i]), vminq_s32(c[i], d[i])))
}

#[inline]
#[target_feature(enable = "neon")]
fn palette_masks(a: Error, b: Error, c: Error, d: Error) -> (uint16x8_t, uint16x8_t) {
    let high: [_; 2] =
        std::array::from_fn(|i| vcgtq_s32(vminq_s32(a[i], b[i]), vminq_s32(c[i], d[i])));
    let low: [_; 2] =
        std::array::from_fn(|i| vbslq_u32(high[i], vcgtq_s32(c[i], d[i]), vcgtq_s32(a[i], b[i])));
    (join_masks(low[0], low[1]), join_masks(high[0], high[1]))
}

#[derive(Clone, Copy)]
struct Modifier {
    delta: i32,
    slope: i32,
    bias: i32,
}

impl Modifier {
    const fn new(delta: i32) -> Self {
        Self {
            delta,
            slope: 2 * delta,
            bias: 10 * delta * delta,
        }
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn project_narrow(self, luma: int16x8_t) -> int16x8_t {
        vmlsq_n_s16(vdupq_n_s16(self.bias as i16), luma, self.slope as i16)
    }
}

const TABLES: [[Modifier; 4]; MODIFIER_TABLES.len()] = {
    let mut tables = [[Modifier::new(0); 4]; MODIFIER_TABLES.len()];
    let mut i = 0;
    while i < tables.len() {
        let [a, b, c, d] = MODIFIER_TABLES[i];
        tables[i] = [
            Modifier::new(a),
            Modifier::new(b),
            Modifier::new(c),
            Modifier::new(d),
        ];
        i += 1;
    }
    tables
};

const DISTANCES: [Modifier; DISTANCE_TABLE.len()] = {
    let mut distances = [Modifier::new(0); DISTANCE_TABLE.len()];
    let mut i = 0;
    while i < distances.len() {
        distances[i] = Modifier::new(DISTANCE_TABLE[i]);
        i += 1;
    }
    distances
};

struct Endpoint {
    color: [i32; 3],
    error: [Error; 2],
    luma: [Error; 2],
    up: i32,
    down: i32,
}

impl Endpoint {
    #[inline]
    #[target_feature(enable = "neon")]
    fn new(pixels: [Rgb; 2], color: [i32; 3]) -> Self {
        let delta = pixels.map(|p| residual(p, color));
        let luma = delta.map(|p| {
            let l = luma(p);
            [vmovl_s16(vget_low_s16(l)), vmovl_high_s16(l)]
        });
        Self {
            color,
            error: delta.map(|p| squared_error(p)),
            luma,
            up: 255 - color.into_iter().max().unwrap(),
            down: color.into_iter().min().unwrap(),
        }
    }

    /// Per-pixel `min(e(c + d), e(c - d))`.
    #[inline(always)]
    fn offset_min(&self, pixels: [Rgb; 2], distance: Modifier) -> [Error; 2] {
        if distance.delta <= self.up.min(self.down) {
            // e(c +- d) = e(c) -+ 2*d*l + 10*d², so the closer one uses |l|.
            // SAFETY: this module requires NEON.
            unsafe {
                let bias = vdupq_n_s32(distance.bias);
                std::array::from_fn(|i| {
                    std::array::from_fn(|j| {
                        vmlsq_n_s32(
                            vaddq_s32(self.error[i][j], bias),
                            vabsq_s32(self.luma[i][j]),
                            distance.slope,
                        )
                    })
                })
            }
        } else {
            // SAFETY: this module requires NEON.
            unsafe {
                let [a, b] = self.offsets(pixels, distance);
                pair_min(a, b)
            }
        }
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn offsets(&self, pixels: [Rgb; 2], distance: Modifier) -> [[Error; 2]; 2] {
        // Expanding the weighted square yields e(c ± d) = e(c) ∓ 2*d*l
        // + 10*d². Score a clamped RGB color directly when it clips.
        let error = |sign: i32, room| {
            if distance.delta <= room {
                let slope = -sign * distance.slope;
                let bias = vdupq_n_s32(distance.bias);
                std::array::from_fn(|i| {
                    std::array::from_fn(|j| {
                        vmlaq_n_s32(vaddq_s32(self.error[i][j], bias), self.luma[i][j], slope)
                    })
                })
            } else {
                let color = self
                    .color
                    .map(|c| (c + sign * distance.delta).clamp(0, 255));
                pixels.map(|p| squared_error(residual(p, color)))
            }
        };
        [error(1, self.up), error(-1, self.down)]
    }
}
