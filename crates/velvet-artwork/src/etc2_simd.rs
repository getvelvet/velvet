//! AVX2 backend for ETC2 block search.
//!
//! # Backend interface
//!
//! `etc2.rs` mounts exactly one backend as `mod simd` and reaches it only
//! through the `pub(super)` items below. A backend for another architecture
//! (e.g. `etc2_neon.rs`) provides the same items with the same signatures:
//!
//! ```text
//! const BACKEND_ID: u8;       // 1 = AVX2, 2 = NEON (bench `backend_id`)
//! fn available() -> bool;     // runtime CPU check, safe to call anywhere
//! struct Rows;                // one full 4x4 tile as loaded from its image rows (`Copy`)
//! struct Plane;               // a tile's planar fit, still packed (`Copy`)
//! struct Block;               // a tile regrouped for the mode search
//! struct Split;               // a Block regrouped into its two sub-blocks
//!
//! // Entry point: owns the per-tile control flow. Encodes `out.len()`
//! // horizontally adjacent full tiles, the first at byte `at` of `rgb`.
//! encode_tiles(rgb: &[u8], at: usize, stride: usize, out: &mut [[u8; 8]], ctx: &mut Ctx)
//!
//! // Kernels called back by the shared batch loop
//! Rows::load(rgb: &[u8], at: usize, stride: usize) -> Rows
//! Rows::fit(&self) -> Plane
//! Plane::err(&self) -> i64
//! Plane::corners(&self) -> Planar
//! Rows::block(&self) -> Block
//!
//! // Kernels called back by the shared search
//! Block::split(&self, flip: bool) -> (Split, [[i32; 3]; 2])
//! subblock(split: &Split, flip: bool, second: bool, base: [i32; 3], tables: usize)
//!     -> (usize, i64, u32)
//! narrow_pair(split: &Split, flip: bool, a: [i32; 3], b: [i32; 3])
//!     -> Option<(usize, usize, i64, u32)>
//! th_endpoints(block: &Block, iterations: u8) -> [[u32; 3]; 2]
//! th_modes(block: &Block, endpoints: [[u32; 3]; 2], limit: i64) -> Option<([u8; 8], i64)>
//!
//! // Mip chain
//! downsample_row(top: &[u8], bot: &[u8], dst: &mut [u8]) -> usize
//! ```
//!
//! `Planar`, `Ctx` and `Tile` are `etc2.rs` items (`super::`).
//!
//! Contract:
//!
//! * Everything except `available()` requires the backend's CPU features and
//!   is called inside `unsafe {}` after `available()` returned `true`. Here
//!   that is implied by `#[target_feature]`; a backend whose functions would
//!   be safe to call must declare them `unsafe fn`.
//! * `encode_tiles` is a one-line trampoline,
//!   `super::encode_batches(rgb, at, stride, out, ctx)`. The shared batch loop
//!   and mode search are `#[inline(always)]`, so they are compiled here with
//!   the backend's CPU features and the kernels inline into them.
//! * `Rows::load` reads 16 bytes per 12-byte row: from 4 bytes before the tile,
//!   or from the tile itself when `at < 4`. It must bounds-check them.
//! * Results are **bit-exact** with the portable functions in `etc2.rs`,
//!   including tie-breaks (first minimum wins):
//!
//!   | backend            | portable reference                         |
//!   | ------------------ | ------------------------------------------ |
//!   | `Rows::fit`        | `try_planar_full`                          |
//!   | `Block::split` means | `subblock_mean`                          |
//!   | `subblock`         | `eval_subblock` over `MODIFIER_TABLES[..tables]` |
//!   | `narrow_pair`      | the best pair of two `eval_subblock` calls |
//!   | `th_endpoints`     | `th_endpoints`                             |
//!   | `th_modes`         | `try_th_modes`                             |
//!   | `downsample_row`   | the scalar tail of `downsample_impl`       |
//!
//!   The `avx2_matches_scalar_*` tests (backend-neutral despite the name) and
//!   the bench's `container_fnv` under `--scalar` enforce it.
//! * The shared search only needs the planar fit's error; its corners
//!   (`Planar`) are extracted and packed only if no other mode beats it.
//! * `subblock` returns `(table, error, selectors)` for the best of the first
//!   `tables` modifier tables (2 in the narrow tier, otherwise all 8).
//!   `selectors` is this sub-block's share of the block's 32-bit selector
//!   word: for the pixel at column `x`, row `y`, bit `4x + y` is the low
//!   selector bit and bit `4x + y + 16` the high one.
//! * `narrow_pair` may return `None` to defer to two `subblock` calls.
//! * `th_modes` returns `Some` only for an encoding with error below `limit`.
//! * `downsample_row` returns how many leading output pixels it wrote; the
//!   caller finishes the row.
use std::arch::x86_64::*;

pub(super) const BACKEND_ID: u8 = 1;

pub(super) fn available() -> bool {
    std::is_x86_feature_detected!("avx2")
}

#[target_feature(enable = "avx2")]
fn sum(v: __m256i) -> i32 {
    let halves = _mm_add_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
    let pairs = _mm_add_epi32(halves, _mm_shuffle_epi32::<0x4e>(halves));
    _mm_cvtsi128_si32(_mm_add_epi32(pairs, _mm_shuffle_epi32::<0xb1>(pairs)))
}

/// Box-filter four RGB outputs at a time, leaving the short tail to scalar.
#[target_feature(enable = "avx2")]
pub(super) fn downsample_row(top: &[u8], bot: &[u8], dst: &mut [u8]) -> usize {
    let (top, _) = top.as_chunks::<24>();
    let (bot, _) = bot.as_chunks::<24>();
    let (dst, _) = dst.as_chunks_mut::<12>();
    let key = _mm_setr_epi8(0, 3, 1, 4, 2, 5, 6, 9, 7, 10, 8, 11, -1, -1, -1, -1);
    let mut done = 0;
    for ((a, b), out) in top.iter().zip(bot).zip(dst) {
        let half = |off| {
            // SAFETY: off is 0 or 8, so both loads fit in the 24-byte input.
            let (mut a, mut b) = unsafe {
                (
                    _mm_loadu_si128(a.as_ptr().add(off).cast()),
                    _mm_loadu_si128(b.as_ptr().add(off).cast()),
                )
            };
            if off != 0 {
                a = _mm_srli_si128::<4>(a);
                b = _mm_srli_si128::<4>(b);
            }
            let a = _mm_maddubs_epi16(_mm_shuffle_epi8(a, key), _mm_set1_epi8(1));
            let b = _mm_maddubs_epi16(_mm_shuffle_epi8(b, key), _mm_set1_epi8(1));
            _mm_srli_epi16::<2>(_mm_add_epi16(_mm_add_epi16(a, b), _mm_set1_epi16(2)))
        };
        let packed = _mm_packus_epi16(half(0), half(8));
        let packed = _mm_shuffle_epi8(
            packed,
            _mm_setr_epi8(0, 1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13, -1, -1, -1, -1),
        );
        let mut data = [0u8; 16];
        // SAFETY: data holds exactly one unaligned SIMD store.
        unsafe { _mm_storeu_si128(data.as_mut_ptr().cast(), packed) };
        out.copy_from_slice(&data[..12]);
        done += 4;
    }
    done
}

/// Four image rows of a full tile, each as `RRRR GGGG BBBB 0000`.
#[derive(Clone, Copy)]
pub(super) struct Rows([__m128i; 4]);

/// `(a, b, c, d)` in every four 16-bit lanes: one weight per image column.
#[inline]
#[target_feature(enable = "avx2")]
fn columns(a: i16, b: i16, c: i16, d: i16) -> __m256i {
    _mm256_setr_epi16(a, b, c, d, a, b, c, d, a, b, c, d, a, b, c, d)
}

/// Even lanes: `a[2k] + a[2k + 1]`. Odd lanes: the same of `b`.
#[inline]
#[target_feature(enable = "avx2")]
fn pair_sums(a: __m256i, b: __m256i) -> __m256i {
    _mm256_add_epi32(
        _mm256_blend_epi32::<0b1010_1010>(a, _mm256_slli_epi64::<32>(b)),
        _mm256_blend_epi32::<0b1010_1010>(_mm256_srli_epi64::<32>(a), b),
    )
}

/// Corner numerators over 80 to `R6 G7 B6`, channels in lane pairs.
#[inline]
#[target_feature(enable = "avx2")]
fn quantize_corners(n: __m256i) -> __m256i {
    let rounded = _mm256_add_epi32(n, _mm256_set1_epi32(40));
    let rounded = _mm256_min_epi32(
        _mm256_max_epi32(rounded, _mm256_setzero_si256()),
        _mm256_set1_epi32(255 * 80),
    );
    // Exact division by 80 on [0, 20400], then an exact (t + 128) / 255. All
    // factors fit in i16, so `madd` stands in for the slower 32-bit multiply.
    let color = _mm256_srli_epi32::<21>(_mm256_madd_epi16(rounded, _mm256_set1_epi32(26_215)));
    let levels = _mm256_setr_epi32(63, 63, 127, 127, 63, 63, 0, 0);
    let t = _mm256_add_epi32(_mm256_madd_epi16(color, levels), _mm256_set1_epi32(128));
    _mm256_srli_epi32::<8>(_mm256_add_epi32(
        _mm256_add_epi32(t, _mm256_set1_epi32(1)),
        _mm256_srli_epi32::<8>(t),
    ))
}

/// `R6 G7 B6` back to 8 bits: `(q * 65) >> 4` and `(q * 129) >> 6` in one shift.
#[inline]
#[target_feature(enable = "avx2")]
fn expand_corners(q: __m256i) -> __m256i {
    let factors = _mm256_setr_epi32(260, 260, 129, 129, 260, 260, 0, 0);
    _mm256_srli_epi32::<6>(_mm256_madd_epi16(q, factors))
}

impl Rows {
    /// Every tile but an image's first is loaded from 4 bytes early, which
    /// keeps the image's last tile inside the buffer.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) fn load(rgb: &[u8], at: usize, stride: usize) -> Self {
        let (from, key) = if at < 4 {
            let key = _mm_setr_epi8(0, 3, 6, 9, 1, 4, 7, 10, 2, 5, 8, 11, -1, -1, -1, -1);
            (at, key)
        } else {
            let key = _mm_setr_epi8(4, 7, 10, 13, 5, 8, 11, 14, 6, 9, 12, 15, -1, -1, -1, -1);
            (at - 4, key)
        };
        Self(std::array::from_fn(|y| {
            let row: &[u8; 16] = rgb[from + y * stride..].first_chunk().unwrap();
            // SAFETY: one unaligned 16-byte load from a 16-byte array.
            _mm_shuffle_epi8(unsafe { _mm_loadu_si128(row.as_ptr().cast()) }, key)
        }))
    }

    /// Least-squares plane through the tile, all three channels at once.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) fn fit(&self) -> Plane {
        let rows = self.0.map(|row| _mm256_cvtepu8_epi16(row));
        let [a, b, c, d] = rows;
        // Each corner of `try_planar_full` is a dot product with the pixels.
        // Its x weights fall on the column sums and its y weights on the row
        // slope, so no channel needs a loop of its own.
        let sums = _mm256_add_epi16(_mm256_add_epi16(a, b), _mm256_add_epi16(c, d));
        let slope = _mm256_add_epi16(
            _mm256_mullo_epi16(_mm256_sub_epi16(d, a), _mm256_set1_epi16(3)),
            _mm256_sub_epi16(c, b),
        );
        let left = _mm256_madd_epi16(sums, columns(14, 8, 2, -4));
        let right = _mm256_madd_epi16(sums, columns(-10, 0, 10, 20));
        let upper = _mm256_madd_epi16(slope, _mm256_set1_epi16(-3));
        let lower = _mm256_madd_epi16(slope, _mm256_set1_epi16(5));
        let oh = quantize_corners(pair_sums(
            _mm256_add_epi32(left, upper),
            _mm256_add_epi32(right, upper),
        ));
        let v = _mm256_add_epi32(left, lower);
        let v = quantize_corners(pair_sums(v, v));

        // Rebuild the plane as the decoder will, one image row at a time.
        let (oh_rgb, v_rgb) = (expand_corners(oh), expand_corners(v));
        // The even or odd 32-bit lanes, each repeated over four 16-bit ones.
        let even = _mm256_broadcastsi128_si256(_mm_setr_epi8(
            0, 1, 0, 1, 0, 1, 0, 1, 8, 9, 8, 9, 8, 9, 8, 9,
        ));
        let odd = _mm256_add_epi8(even, _mm256_set1_epi8(4));
        let origin = _mm256_shuffle_epi8(oh_rgb, even);
        let across = _mm256_sub_epi16(_mm256_shuffle_epi8(oh_rgb, odd), origin);
        let down = _mm256_sub_epi16(_mm256_shuffle_epi8(v_rgb, even), origin);
        let mut fitted = _mm256_add_epi16(
            _mm256_add_epi16(_mm256_slli_epi16::<2>(origin), _mm256_set1_epi16(2)),
            _mm256_mullo_epi16(across, columns(0, 1, 2, 3)),
        );
        let weights = _mm256_setr_epi16(3, 3, 3, 3, 5, 5, 5, 5, 2, 2, 2, 2, 0, 0, 0, 0);
        let mut err = _mm256_setzero_si256();
        for row in rows {
            let color = _mm256_max_epi16(
                _mm256_setzero_si256(),
                _mm256_min_epi16(_mm256_set1_epi16(255), _mm256_srai_epi16::<2>(fitted)),
            );
            let diff = _mm256_sub_epi16(row, color);
            let weighted = _mm256_mullo_epi16(diff, weights);
            err = _mm256_add_epi32(err, _mm256_madd_epi16(diff, weighted));
            fitted = _mm256_add_epi16(fitted, down);
        }
        Plane {
            oh,
            v,
            err: sum(err),
        }
    }

    /// Row-major channel planes.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) fn block(&self) -> Block {
        let [a, b, c, d] = self.0;
        let (rg0, rg1) = (_mm_unpacklo_epi32(a, b), _mm_unpacklo_epi32(c, d));
        let (b0, b1) = (_mm_unpackhi_epi32(a, b), _mm_unpackhi_epi32(c, d));
        Block([
            _mm_unpacklo_epi64(rg0, rg1),
            _mm_unpackhi_epi64(rg0, rg1),
            _mm_unpacklo_epi64(b0, b1),
        ])
    }
}

/// A planar fit: the quantized origin and horizontal corners in the even and
/// odd lanes of `oh`, the vertical one in the even lanes of `v`.
#[derive(Clone, Copy)]
pub(super) struct Plane {
    oh: __m256i,
    v: __m256i,
    err: i32,
}

impl Plane {
    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) fn err(&self) -> i64 {
        i64::from(self.err)
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) fn corners(&self) -> super::Planar {
        let (oh, v) = (store8(self.oh), store8(self.v));
        [
            [oh[0], oh[2], oh[4]],
            [oh[1], oh[3], oh[5]],
            [v[0], v[2], v[4]],
        ]
        .map(|corner| corner.map(|q| q as u32))
    }
}

/// Encode adjacent full tiles. The shared batch loop and mode search are
/// inlined here, so they and the kernels are compiled with AVX2 enabled.
#[target_feature(enable = "avx2")]
pub(super) fn encode_tiles(
    rgb: &[u8],
    at: usize,
    stride: usize,
    out: &mut [[u8; 8]],
    ctx: &mut super::Ctx,
) {
    super::encode_batches(rgb, at, stride, out, ctx);
}

/// A full tile's row-major channel planes.
pub(super) struct Block([__m128i; 3]);

impl Block {
    #[target_feature(enable = "avx2")]
    pub(super) fn split(&self, flip: bool) -> (Split, [[i32; 3]; 2]) {
        let key = if flip {
            _mm_setr_epi8(0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15)
        } else {
            _mm_setr_epi8(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15)
        };
        let split = self.0.map(|c| _mm_shuffle_epi8(c, key));
        let sums = split.map(|c| _mm_sad_epu8(c, _mm_setzero_si128()));
        let m0 = sums.map(|s| (_mm_cvtsi128_si32(s) + 4) >> 3);
        let m1 = sums.map(|s| (_mm_extract_epi32::<2>(s) + 4) >> 3);
        (Split(split), [m0, m1])
    }
}

#[target_feature(enable = "avx2")]
fn sum_each_128(v: __m256i) -> __m256i {
    let pairs = _mm256_add_epi32(v, _mm256_shuffle_epi32::<0x4e>(v));
    _mm256_add_epi32(pairs, _mm256_shuffle_epi32::<0xb1>(pairs))
}

pub(super) struct Split([__m128i; 3]);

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
#[target_feature(enable = "avx2")]
fn narrow_score(error: __m256i, low: __m256i, high: __m256i) -> ([i32; 2], u32) {
    let sums = sum_each_128(_mm256_madd_epi16(error, _mm256_set1_epi16(1)));
    let selectors = _mm256_movemask_epi8(_mm256_packs_epi16(low, high)) as u32;
    (
        [
            _mm256_extract_epi32::<0>(sums),
            _mm256_extract_epi32::<4>(sums),
        ],
        selectors,
    )
}

#[inline]
fn finish_narrow_pair(
    flip: bool,
    ([a0, b0], m0): ([i32; 2], u32),
    ([a1, b1], m1): ([i32; 2], u32),
    base_err: i32,
) -> (usize, usize, i64, u32) {
    let (choose_a, choose_b) = (a1 < a0, b1 < b0);
    let first = if choose_a { m1 } else { m0 };
    let second = if choose_b { m1 } else { m0 };
    let low = deposit(first & 255, flip, false) | deposit((second >> 16) & 255, flip, true);
    let high = deposit((first >> 8) & 255, flip, false) | deposit(second >> 24, flip, true);
    (
        usize::from(choose_a),
        usize::from(choose_b),
        i64::from(base_err + a0.min(a1) + b0.min(b1)),
        low | (high << 16),
    )
}

/// A clipped palette cannot use luma projection. Score all four colors
/// directly in i16 when the inputs are close enough for bounded residuals.
#[target_feature(enable = "avx2")]
fn narrow_clipped_pair(
    split: &Split,
    flip: bool,
    a: [i32; 3],
    b: [i32; 3],
) -> Option<(usize, usize, i64, u32)> {
    let pixels = split.0.map(|p| _mm256_cvtepu8_epi16(p));
    let [r, g, b] = std::array::from_fn::<_, 3, _>(|i| {
        _mm256_set_m128i(_mm_set1_epi16(b[i] as i16), _mm_set1_epi16(a[i] as i16))
    });
    let [pr, pg, pb] = pixels;
    let abs = |p, v| _mm256_abs_epi16(_mm256_sub_epi16(p, v));
    let radius = _mm256_max_epi16(abs(pr, r), _mm256_max_epi16(abs(pg, g), abs(pb, b)));
    // Largest modifier is 17, so |p-base| <= 40 implies weighted SSE
    // <= (40+17)^2 * 10 = 32490 for each pixel, even before clamping.
    if _mm256_movemask_epi8(_mm256_cmpgt_epi16(radius, _mm256_set1_epi16(40))) != 0 {
        return None;
    }
    let error = |modifier: i32| {
        let m = _mm256_set1_epi16(modifier as i16);
        let sq = |p, base| {
            let color = _mm256_add_epi16(base, m);
            let color = if modifier >= 0 {
                _mm256_min_epi16(color, _mm256_set1_epi16(255))
            } else {
                _mm256_max_epi16(color, _mm256_setzero_si256())
            };
            let delta = _mm256_sub_epi16(p, color);
            _mm256_mullo_epi16(delta, delta)
        };
        let (rr, gg, bb) = (sq(pr, r), sq(pg, g), sq(pb, b));
        _mm256_add_epi16(
            _mm256_add_epi16(rr, _mm256_slli_epi16::<1>(rr)),
            _mm256_add_epi16(
                _mm256_add_epi16(gg, _mm256_slli_epi16::<2>(gg)),
                _mm256_slli_epi16::<1>(bb),
            ),
        )
    };
    let score = |[a, b, c, d]: [i32; 4]| {
        let (a, b, c, d) = (error(a), error(b), error(c), error(d));
        let (ab, cd) = (_mm256_min_epi16(a, b), _mm256_min_epi16(c, d));
        let high = _mm256_cmpgt_epi16(ab, cd);
        let low = _mm256_blendv_epi8(_mm256_cmpgt_epi16(a, b), _mm256_cmpgt_epi16(c, d), high);
        narrow_score(_mm256_min_epi16(ab, cd), low, high)
    };
    Some(finish_narrow_pair(
        flip,
        score(super::MODIFIER_TABLES[0]),
        score(super::MODIFIER_TABLES[1]),
        0,
    ))
}

/// Score both halves against the two narrow tables, in separate 128-bit lanes.
/// Return None if the residuals require the general wide scorer.
#[target_feature(enable = "avx2")]
pub(super) fn narrow_pair(
    split: &Split,
    flip: bool,
    a: [i32; 3],
    b: [i32; 3],
) -> Option<(usize, usize, i64, u32)> {
    let [small_wide, large_wide] = [super::MODIFIER_TABLES[0][1], super::MODIFIER_TABLES[1][1]];
    if a.into_iter()
        .chain(b)
        .any(|c| !(large_wide..=255 - large_wide).contains(&c))
    {
        return narrow_clipped_pair(split, flip, a, b);
    }
    let delta = |i: usize| {
        let base = _mm256_set_m128i(_mm_set1_epi16(b[i] as i16), _mm_set1_epi16(a[i] as i16));
        _mm256_sub_epi16(_mm256_cvtepu8_epi16(split.0[i]), base)
    };
    let (r, g, b) = (delta(0), delta(1), delta(2));
    let luma = _mm256_add_epi16(
        _mm256_add_epi16(r, _mm256_slli_epi16::<1>(r)),
        _mm256_add_epi16(
            _mm256_add_epi16(g, _mm256_slli_epi16::<2>(g)),
            _mm256_slli_epi16::<1>(b),
        ),
    );
    let abs = _mm256_abs_epi16(luma);
    // This keeps 2*m*abs and 10*m*m - 2*m*abs in signed 16-bit range.
    let bound = _mm256_set1_epi16(i16::MAX / (2 * large_wide as i16));
    if _mm256_movemask_epi8(_mm256_cmpgt_epi16(abs, bound)) != 0 {
        return None;
    }
    let squares = |v| _mm256_madd_epi16(v, v);
    let (rr, gg, bb) = (squares(r), squares(g), squares(b));
    let base_err = _mm256_add_epi32(
        _mm256_add_epi32(rr, _mm256_slli_epi32::<1>(rr)),
        _mm256_add_epi32(
            _mm256_add_epi32(gg, _mm256_slli_epi32::<2>(gg)),
            _mm256_slli_epi32::<1>(bb),
        ),
    );
    let adjust = |m: i32| {
        _mm256_sub_epi16(
            _mm256_set1_epi16((10 * m * m) as i16),
            _mm256_mullo_epi16(abs, _mm256_set1_epi16((2 * m) as i16)),
        )
    };
    let negative = _mm256_cmpgt_epi16(_mm256_setzero_si256(), luma);
    let table = |small, large| {
        let (s, l) = (adjust(small), adjust(large));
        narrow_score(_mm256_min_epi16(s, l), _mm256_cmpgt_epi16(s, l), negative)
    };
    Some(finish_narrow_pair(
        flip,
        table(super::MODIFIER_TABLES[0][0], small_wide),
        table(super::MODIFIER_TABLES[1][0], large_wide),
        sum(base_err),
    ))
}

/// `MODIFIER_TABLES` transposed: for each selector, its modifier in all eight tables.
static SELECTOR_MODIFIERS: [[i32; 8]; 4] = {
    let mut out = [[0; 8]; 4];
    let mut cw = 0;
    while cw < 8 {
        let mut k = 0;
        while k < 4 {
            out[k][cw] = super::MODIFIER_TABLES[cw][k];
            k += 1;
        }
        cw += 1;
    }
    out
};

/// The same two i16 values in every 32-bit lane.
#[inline]
#[target_feature(enable = "avx2")]
fn pair(low: i32, high: i32) -> __m256i {
    _mm256_set1_epi32((high << 16) | (low & 0xffff))
}

/// Pixels, one per 32-bit lane, as the i16 pairs `(R, G)` and `(B, 0)`.
#[derive(Clone, Copy)]
struct Pixels {
    rg: __m256i,
    b: __m256i,
}

impl Pixels {
    /// The first eight bytes of each channel plane.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn new([r, g, b]: [__m128i; 3]) -> Self {
        Self {
            rg: _mm256_or_si256(
                _mm256_cvtepu8_epi32(r),
                _mm256_slli_epi32::<16>(_mm256_cvtepu8_epi32(g)),
            ),
            b: _mm256_cvtepu8_epi32(b),
        }
    }

    /// `3R² + 5G² + 2B²` per pixel: the part of the weighted error that does
    /// not depend on the colour a pixel is compared with.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn energy(self) -> __m256i {
        _mm256_add_epi32(
            _mm256_madd_epi16(self.rg, _mm256_mullo_epi16(self.rg, pair(3, 5))),
            _mm256_madd_epi16(self.b, _mm256_mullo_epi16(self.b, pair(2, 0))),
        )
    }

    /// Call `f` with each of the eight pixels broadcast to every lane.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn for_each_broadcast(self, mut f: impl FnMut(usize, Pixels)) {
        let (mut rg, mut b) = ([0i32; 8], [0i32; 8]);
        // SAFETY: each is one unaligned 32-byte store into a 32-byte array.
        unsafe {
            _mm256_storeu_si256(rg.as_mut_ptr().cast(), self.rg);
            _mm256_storeu_si256(b.as_mut_ptr().cast(), self.b);
        }
        for (i, (&rg, &b)) in rg.iter().zip(&b).enumerate() {
            let pixel = Pixels {
                rg: _mm256_set1_epi32(rg),
                b: _mm256_set1_epi32(b),
            };
            f(i, pixel);
        }
    }
}

/// Colours, one per 32-bit lane, prepared for scoring against [`Pixels`].
///
/// `err(p, q) = energy(p) - 2 * dot(w * q, p) + energy(q)`, so a colour is
/// stored as the weights `-2 * w * q` and its own energy, and scoring it
/// against a pixel is two `madd`s. Either side may be the broadcast one: a
/// row of colours against one pixel, or one colour against a row of pixels.
struct Colours {
    rg: __m256i,
    b: __m256i,
    energy: __m256i,
}

impl Colours {
    /// One colour per lane; every channel must be in `0..=255`.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn new([r, g, b]: [__m256i; 3]) -> Self {
        let rg = _mm256_or_si256(r, _mm256_slli_epi32::<16>(g));
        let weights_rg = _mm256_mullo_epi16(rg, pair(-6, -10));
        let weights_b = _mm256_mullo_epi16(b, pair(-4, 0));
        // dot(colour, weights) is exactly -2 * energy.
        let minus_twice = _mm256_add_epi32(
            _mm256_madd_epi16(rg, weights_rg),
            _mm256_madd_epi16(b, weights_b),
        );
        Self {
            rg: weights_rg,
            b: weights_b,
            energy: _mm256_srai_epi32::<1>(_mm256_sub_epi32(_mm256_setzero_si256(), minus_twice)),
        }
    }

    /// The same colour in every lane.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn splat(colour: [i32; 3]) -> Self {
        Self::new(colour.map(|c| _mm256_set1_epi32(c)))
    }

    /// Lane `index` of each field, broadcast.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn lane(&self, index: usize) -> Self {
        let index = _mm256_set1_epi32(index as i32);
        Self {
            rg: _mm256_permutevar8x32_epi32(self.rg, index),
            b: _mm256_permutevar8x32_epi32(self.b, index),
            energy: _mm256_permutevar8x32_epi32(self.energy, index),
        }
    }

    /// Weighted squared error against `pixels`, minus `pixels.energy()`.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn error(&self, pixels: Pixels) -> __m256i {
        _mm256_add_epi32(
            self.energy,
            _mm256_add_epi32(
                _mm256_madd_epi16(pixels.rg, self.rg),
                _mm256_madd_epi16(pixels.b, self.b),
            ),
        )
    }
}

/// Selector planes for a four-colour palette over eight pixels: bit `i` of
/// the low/high byte is pixel `i`'s selector LSB/MSB. Ties prefer the lower
/// palette index, like the portable search.
#[inline]
#[target_feature(enable = "avx2")]
fn select([a, b, c, d]: [__m256i; 4]) -> (u32, u32) {
    let (front, back) = (_mm256_min_epi32(a, b), _mm256_min_epi32(c, d));
    let high = _mm256_cmpgt_epi32(front, back);
    let low = _mm256_blendv_epi8(_mm256_cmpgt_epi32(a, b), _mm256_cmpgt_epi32(c, d), high);
    let mask = |v| _mm256_movemask_ps(_mm256_castsi256_ps(v)) as u32;
    (mask(low), mask(high))
}

#[inline]
#[target_feature(enable = "avx2")]
fn clamp_u8(v: __m256i) -> __m256i {
    _mm256_min_epi32(
        _mm256_set1_epi32(255),
        _mm256_max_epi32(_mm256_setzero_si256(), v),
    )
}

#[inline]
#[target_feature(enable = "avx2")]
fn store8(v: __m256i) -> [i32; 8] {
    let mut out = [0; 8];
    // SAFETY: one unaligned 32-byte store into a 32-byte array.
    unsafe { _mm256_storeu_si256(out.as_mut_ptr().cast(), v) };
    out
}

/// 2-means endpoints for T/H, matching the portable `th_endpoints` exactly.
#[target_feature(enable = "avx2")]
pub(super) fn th_endpoints(block: &Block, iterations: u8) -> [[u32; 3]; 2] {
    let zero = _mm_setzero_si128();
    let mut planes = [[0u8; 16]; 3];
    for (plane, channel) in planes.iter_mut().zip(block.0) {
        // SAFETY: one unaligned 16-byte store into a 16-byte array.
        unsafe { _mm_storeu_si128(plane.as_mut_ptr().cast(), channel) };
    }
    let pixel = |i: usize| planes.map(|plane| i32::from(plane[i]));

    // Seed with the first darkest and first brightest pixel (row-major).
    let luma = |upper: bool| {
        let [r, g, b] = block.0.map(|c| {
            if upper {
                _mm_unpackhi_epi8(c, zero)
            } else {
                _mm_unpacklo_epi8(c, zero)
            }
        });
        _mm_add_epi16(
            _mm_add_epi16(
                _mm_mullo_epi16(r, _mm_set1_epi16(3)),
                _mm_slli_epi16::<1>(b),
            ),
            _mm_mullo_epi16(g, _mm_set1_epi16(5)),
        )
    };
    let halves = [luma(false), luma(true)];
    // `minpos` returns (value, first index) of the smallest u16.
    let first_min = |[low, high]: [__m128i; 2]| {
        let (low, high) = (
            _mm_cvtsi128_si32(_mm_minpos_epu16(low)) as u32,
            _mm_cvtsi128_si32(_mm_minpos_epu16(high)) as u32,
        );
        if low & 0xffff <= high & 0xffff {
            (low >> 16) as usize & 7
        } else {
            8 + ((high >> 16) as usize & 7)
        }
    };
    let ones = _mm_set1_epi16(-1);
    let mut lo = pixel(first_min(halves));
    let mut hi = pixel(first_min(halves.map(|v| _mm_xor_si128(v, ones))));

    let rows = [
        Pixels::new(block.0),
        Pixels::new(block.0.map(|c| _mm_srli_si128::<8>(c))),
    ];
    let totals = block.0.map(|c| {
        let sums = _mm_sad_epu8(c, zero);
        _mm_cvtsi128_si32(sums) + _mm_extract_epi32::<2>(sums)
    });
    for _ in 0..iterations {
        // err(p, lo) <= err(p, hi)  <=>  dot(2 * w * (hi - lo), p) <= energy(hi) - energy(lo)
        let delta: [i32; 3] = std::array::from_fn(|c| hi[c] - lo[c]);
        let energy = |c: [i32; 3]| 3 * c[0] * c[0] + 5 * c[1] * c[1] + 2 * c[2] * c[2];
        let threshold = _mm256_set1_epi32(energy(hi) - energy(lo));
        let nearer_hi = rows.map(|row| {
            let dot = _mm256_add_epi32(
                _mm256_madd_epi16(row.rg, pair(6 * delta[0], 10 * delta[1])),
                _mm256_madd_epi16(row.b, pair(4 * delta[2], 0)),
            );
            _mm256_cmpgt_epi32(dot, threshold)
        });
        // Narrow the two 8-lane masks to one byte per pixel, in pixel order.
        let words = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_packs_epi32(
            nearer_hi[0],
            nearer_hi[1],
        ));
        let bytes = _mm_packs_epi16(
            _mm256_castsi256_si128(words),
            _mm256_extracti128_si256::<1>(words),
        );
        let count_hi = (_mm_movemask_epi8(bytes) as u32).count_ones() as i32;
        let sum_hi = block.0.map(|c| {
            let sums = _mm_sad_epu8(_mm_and_si128(c, bytes), zero);
            _mm_cvtsi128_si32(sums) + _mm_extract_epi32::<2>(sums)
        });
        if count_hi < 16 {
            lo = std::array::from_fn(|c| super::mean_of(totals[c] - sum_hi[c], 16 - count_hi));
        }
        if count_hi > 0 {
            hi = sum_hi.map(|sum| super::mean_of(sum, count_hi));
        }
    }
    [lo.map(super::quant_4), hi.map(super::quant_4)]
}

/// All T/H candidates strictly below `limit`, scored with the eight
/// distances in SIMD lanes; ties resolve in the portable search's order
/// (both T assignments, then H, each by ascending distance).
#[target_feature(enable = "avx2")]
pub(super) fn th_modes(
    block: &Block,
    [q0, q1]: [[u32; 3]; 2],
    limit: i64,
) -> Option<([u8; 8], i64)> {
    // This order makes the two SIMD masks exactly the two ETC selector planes.
    let transpose = _mm_setr_epi8(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15);
    let planes = block.0.map(|c| _mm_shuffle_epi8(c, transpose));
    let rows = [
        Pixels::new(planes),
        Pixels::new(planes.map(|c| _mm_srli_si128::<8>(c))),
    ];
    let own = sum(_mm256_add_epi32(rows[0].energy(), rows[1].energy()));
    let c0 = q0.map(super::extend_4to8);
    let c1 = q1.map(super::extend_4to8);

    // SAFETY: loads the 32-byte distance table.
    let distances = unsafe { _mm256_loadu_si256(super::DISTANCE_TABLE.as_ptr().cast()) };
    let painted = |c: [i32; 3], negate: bool| {
        Colours::new(c.map(|c| {
            let c = _mm256_set1_epi32(c);
            clamp_u8(if negate {
                _mm256_sub_epi32(c, distances)
            } else {
                _mm256_add_epi32(c, distances)
            })
        }))
    };
    let around = [c0, c1].map(|c| [painted(c, false), painted(c, true)]);
    let (fixed0, fixed1) = (Colours::splat(c0), Colours::splat(c1));

    // Per distance lane: [T(base c0, paint c1), T(base c1, paint c0), H].
    let mut totals = [_mm256_setzero_si256(); 3];
    for row in rows {
        // Both T palettes contain c0 and c1 themselves, whatever the distance.
        let nearest_fixed = store8(_mm256_min_epi32(fixed0.error(row), fixed1.error(row)));
        row.for_each_broadcast(|i, pixel| {
            let [near0, near1] = around
                .each_ref()
                .map(|[plus, minus]| _mm256_min_epi32(plus.error(pixel), minus.error(pixel)));
            let fixed = _mm256_set1_epi32(nearest_fixed[i]);
            let scores = [
                _mm256_min_epi32(fixed, near1),
                _mm256_min_epi32(fixed, near0),
                _mm256_min_epi32(near0, near1),
            ];
            for (total, score) in totals.iter_mut().zip(scores) {
                *total = _mm256_add_epi32(*total, score);
            }
        });
    }

    let distance_count = super::DISTANCE_TABLE.len();
    // H needs two distinct colours to encode its distance LSB.
    let passes = if q0 == q1 { 2 } else { 3 };
    let mut best = (limit, None);
    for (pass, total) in totals.map(|v| store8(v)).iter().enumerate().take(passes) {
        for (d, &relative) in total.iter().enumerate() {
            let err = i64::from(own + relative);
            if err < best.0 {
                best = (err, Some((pass, d)));
            }
        }
    }
    let (err, Some((pass, d))) = best else {
        return None;
    };
    debug_assert!(d < distance_count);

    let distance = super::DISTANCE_TABLE[d];
    let paint = |c: [i32; 3], delta: i32| c.map(|c| (c + delta).clamp(0, 255));
    let h_first = (q0 > q1) == (d & 1 != 0);
    let palette = match pass {
        0 => [c0, paint(c1, distance), c1, paint(c1, -distance)],
        1 => [c1, paint(c0, distance), c0, paint(c0, -distance)],
        _ => {
            let (a, b) = if h_first { (c0, c1) } else { (c1, c0) };
            [
                paint(a, distance),
                paint(a, -distance),
                paint(b, distance),
                paint(b, -distance),
            ]
        }
    }
    .map(|colour| Colours::splat(colour));
    let mut selectors = 0;
    for (i, row) in rows.into_iter().enumerate() {
        let (low, high) = select(palette.each_ref().map(|colour| colour.error(row)));
        selectors |= (low | (high << 16)) << (8 * i);
    }
    let packed = match pass {
        0 => super::pack_t(q0, q1, d, selectors),
        1 => super::pack_t(q1, q0, d, selectors),
        _ if h_first => super::pack_h(q0, q1, d, selectors),
        _ => super::pack_h(q1, q0, d, selectors),
    };
    Some((packed, err))
}

/// Exact ETC palette scoring of one sub-block against the first `tables`
/// modifier tables, with eight pixels in ETC selector order.
///
/// All eight tables are scored at once, one per lane, while the pixels are
/// broadcast in turn; that needs no horizontal sums and makes clamped and
/// unclamped palettes cost the same.
#[target_feature(enable = "avx2")]
pub(super) fn subblock(
    split: &Split,
    flip: bool,
    second: bool,
    base: [i32; 3],
    tables: usize,
) -> (usize, i64, u32) {
    let pixels = Pixels::new(
        split
            .0
            .map(|c| if second { _mm_srli_si128::<8>(c) } else { c }),
    );
    let own = sum(pixels.energy());
    let base = base.map(|c| _mm256_set1_epi32(c));
    // candidates[k]: the colour selector `k` paints, for each table.
    let candidates: [Colours; 4] = std::array::from_fn(|k| {
        // SAFETY: loads one 32-byte row of the static table.
        let modifiers = unsafe { _mm256_loadu_si256(SELECTOR_MODIFIERS[k].as_ptr().cast()) };
        Colours::new(base.map(|c| clamp_u8(_mm256_add_epi32(c, modifiers))))
    });
    let mut totals = _mm256_setzero_si256();
    pixels.for_each_broadcast(|_, pixel| {
        let [a, b, c, d] = candidates.each_ref().map(|colour| colour.error(pixel));
        let nearest = _mm256_min_epi32(_mm256_min_epi32(a, b), _mm256_min_epi32(c, d));
        totals = _mm256_add_epi32(totals, nearest);
    });
    // First minimum, like the portable search.
    let totals = store8(totals);
    let mut best = 0;
    for cw in 1..tables {
        if totals[cw] < totals[best] {
            best = cw;
        }
    }
    let (low, high) = select(
        candidates
            .each_ref()
            .map(|colour| colour.lane(best).error(pixels)),
    );
    (
        best,
        i64::from(own + totals[best]),
        deposit(low, flip, second) | (deposit(high, flip, second) << 16),
    )
}
