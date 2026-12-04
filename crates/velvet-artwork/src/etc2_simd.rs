//! AVX2 backend for ETC2 block search. The caller checks CPU support.
use std::arch::x86_64::*;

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

pub(super) struct Block([__m128i; 3]);

impl Block {
    #[target_feature(enable = "avx2")]
    pub(super) fn new(pixels: &[[u8; 3]; 16]) -> Self {
        let p = pixels.as_ptr().cast::<u8>();
        // SAFETY: all four unaligned loads stay inside the 48-byte block.
        let (a, b, c, d) = unsafe {
            let load = |off| _mm_loadu_si128(p.add(off).cast());
            (load(0), load(12), load(24), _mm_srli_si128::<4>(load(32)))
        };
        let channel = |i| {
            let key = _mm_setr_epi8(
                i,
                i + 3,
                i + 6,
                i + 9,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
            );
            let row = |v| _mm_shuffle_epi8(v, key);
            _mm_unpacklo_epi64(
                _mm_unpacklo_epi32(row(a), row(b)),
                _mm_unpacklo_epi32(row(c), row(d)),
            )
        };
        Self([channel(0), channel(1), channel(2)])
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn planar(&self) -> ([u8; 8], i64) {
        let wx = _mm_setr_epi8(-3, -1, 1, 3, -3, -1, 1, 3, -3, -1, 1, 3, -3, -1, 1, 3);
        let wy = _mm_setr_epi8(-3, -3, -3, -3, -1, -1, -1, -1, 1, 1, 1, 1, 3, 3, 3, 3);
        let mut endpoints = [[0; 3]; 3];
        let mut err = 0;
        for (i, p) in self.0.into_iter().enumerate() {
            let dot = |w| {
                let v = _mm_madd_epi16(_mm_maddubs_epi16(p, w), _mm_set1_epi16(1));
                let v = _mm_add_epi32(v, _mm_shuffle_epi32::<0x4e>(v));
                _mm_cvtsi128_si32(_mm_add_epi32(v, _mm_shuffle_epi32::<0xb1>(v)))
            };
            let dx = dot(wx);
            let dy = dot(wy);
            let s = _mm_sad_epu8(p, _mm_setzero_si128());
            let total = _mm_cvtsi128_si32(s) + _mm_extract_epi32::<2>(s);
            let orig = 5 * total - 3 * (dx + dy);
            let endpoint = |n: i32| {
                let value = (n + 40) / 80;
                let q = if i == 1 {
                    super::quant_7(value)
                } else {
                    super::quant_6(value)
                };
                if i == 1 {
                    (q, super::extend_7to8(q))
                } else {
                    (q, super::extend_6to8(q))
                }
            };
            let (o, eo) = endpoint(orig);
            let (h, eh) = endpoint(orig + 8 * dx);
            let (v, ev) = endpoint(orig + 8 * dy);
            endpoints[0][i] = o;
            endpoints[1][i] = h;
            endpoints[2][i] = v;
            let x = _mm256_setr_epi16(0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3);
            let y = _mm256_setr_epi16(0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3);
            let a = _mm256_mullo_epi16(x, _mm256_set1_epi16((eh - eo) as i16));
            let b = _mm256_mullo_epi16(y, _mm256_set1_epi16((ev - eo) as i16));
            let fitted = _mm256_srai_epi16::<2>(_mm256_add_epi16(
                _mm256_add_epi16(a, b),
                _mm256_set1_epi16((4 * eo + 2) as i16),
            ));
            let bound = _mm256_max_epi16(
                _mm256_setzero_si256(),
                _mm256_min_epi16(_mm256_set1_epi16(255), fitted),
            );
            let diff = _mm256_sub_epi16(_mm256_cvtepu8_epi16(p), bound);
            err += [3, 5, 2][i] * sum(_mm256_madd_epi16(diff, diff));
        }
        let [o, h, v] = endpoints;
        (super::pack_planar(o, h, v), i64::from(err))
    }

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

/// Keep adjacent tiles in separate 128-bit lanes through the planar fit.
#[target_feature(enable = "avx2")]
pub(super) fn planar_pair(a: &Block, b: &Block) -> [([u8; 8], i64); 2] {
    let wx = _mm256_broadcastsi128_si256(_mm_setr_epi8(
        -3, -1, 1, 3, -3, -1, 1, 3, -3, -1, 1, 3, -3, -1, 1, 3,
    ));
    let wy = _mm256_broadcastsi128_si256(_mm_setr_epi8(
        -3, -3, -3, -3, -1, -1, -1, -1, 1, 1, 1, 1, 3, 3, 3, 3,
    ));
    let zero = _mm256_setzero_si256();
    let mut err = zero;
    let mut endpoints = [[[0; 3]; 3]; 2];
    for i in 0..3 {
        let src = _mm256_set_m128i(b.0[i], a.0[i]);
        let moment = |w| {
            sum_each_128(_mm256_madd_epi16(
                _mm256_maddubs_epi16(src, w),
                _mm256_set1_epi16(1),
            ))
        };
        let (dx, dy) = (moment(wx), moment(wy));
        let totals = _mm256_sad_epu8(src, zero);
        let totals = _mm256_add_epi32(totals, _mm256_shuffle_epi32::<0x4e>(totals));
        let totals = _mm256_shuffle_epi32::<0>(totals);
        let xy = _mm256_add_epi32(dx, dy);
        let o = _mm256_sub_epi32(
            _mm256_add_epi32(totals, _mm256_slli_epi32::<2>(totals)),
            _mm256_add_epi32(xy, _mm256_slli_epi32::<1>(xy)),
        );
        let h = _mm256_add_epi32(o, _mm256_slli_epi32::<3>(dx));
        let v = _mm256_add_epi32(o, _mm256_slli_epi32::<3>(dy));
        let n = _mm256_blend_epi32::<0x44>(_mm256_blend_epi32::<0x22>(o, h), v);
        let n = _mm256_min_epi32(
            _mm256_max_epi32(_mm256_add_epi32(n, _mm256_set1_epi32(40)), zero),
            _mm256_set1_epi32(255 * 80),
        );
        // Exact unsigned division by 80 on [0, 20400]. The following /255
        // identity is exact for t in [0, 65534].
        let color = _mm256_srli_epi32::<22>(_mm256_mullo_epi32(n, _mm256_set1_epi32(52429)));
        let t = _mm256_add_epi32(
            _mm256_mullo_epi32(color, _mm256_set1_epi32(if i == 1 { 127 } else { 63 })),
            _mm256_set1_epi32(128),
        );
        let q = _mm256_srli_epi32::<8>(_mm256_add_epi32(
            _mm256_add_epi32(t, _mm256_set1_epi32(1)),
            _mm256_srli_epi32::<8>(t),
        ));
        endpoints[0][0][i] = _mm256_extract_epi32::<0>(q) as u32;
        endpoints[0][1][i] = _mm256_extract_epi32::<1>(q) as u32;
        endpoints[0][2][i] = _mm256_extract_epi32::<2>(q) as u32;
        endpoints[1][0][i] = _mm256_extract_epi32::<4>(q) as u32;
        endpoints[1][1][i] = _mm256_extract_epi32::<5>(q) as u32;
        endpoints[1][2][i] = _mm256_extract_epi32::<6>(q) as u32;
        let expanded = if i == 1 {
            _mm256_or_si256(_mm256_slli_epi32::<1>(q), _mm256_srli_epi32::<6>(q))
        } else {
            _mm256_or_si256(_mm256_slli_epi32::<2>(q), _mm256_srli_epi32::<4>(q))
        };
        let expand_lanes = |v| _mm256_packs_epi32(v, v);
        let o = _mm256_shuffle_epi32::<0>(expanded);
        let dx = expand_lanes(_mm256_sub_epi32(_mm256_shuffle_epi32::<0x55>(expanded), o));
        let dy = expand_lanes(_mm256_sub_epi32(_mm256_shuffle_epi32::<0xaa>(expanded), o));
        let x = _mm256_setr_epi16(0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3);
        let y = _mm256_setr_epi16(0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1);
        let start = _mm256_add_epi16(
            expand_lanes(_mm256_slli_epi32::<2>(o)),
            _mm256_set1_epi16(2),
        );
        let top = _mm256_add_epi16(
            start,
            _mm256_add_epi16(_mm256_mullo_epi16(dx, x), _mm256_mullo_epi16(dy, y)),
        );
        let bottom = _mm256_add_epi16(top, _mm256_slli_epi16::<1>(dy));
        let residual = |p, fitted| {
            let fitted = _mm256_srai_epi16::<2>(fitted);
            let fitted = _mm256_max_epi16(zero, _mm256_min_epi16(_mm256_set1_epi16(255), fitted));
            let diff = _mm256_sub_epi16(p, fitted);
            _mm256_madd_epi16(diff, diff)
        };
        let rgb = _mm256_add_epi32(
            residual(_mm256_unpacklo_epi8(src, zero), top),
            residual(_mm256_unpackhi_epi8(src, zero), bottom),
        );
        err = _mm256_add_epi32(
            err,
            _mm256_mullo_epi32(rgb, _mm256_set1_epi32([3, 5, 2][i])),
        );
    }
    let err = sum_each_128(err);
    let [[ao, ah, av], [bo, bh, bv]] = endpoints;
    [
        (
            super::pack_planar(ao, ah, av),
            i64::from(_mm256_extract_epi32::<0>(err)),
        ),
        (
            super::pack_planar(bo, bh, bv),
            i64::from(_mm256_extract_epi32::<4>(err)),
        ),
    ]
}

#[target_feature(enable = "avx2")]
pub(super) fn encode_pair(a: &[[u8; 3]; 16], b: &[[u8; 3]; 16]) -> [[u8; 8]; 2] {
    let (first, second) = (Block::new(a), Block::new(b));
    let [pa, pb] = planar_pair(&first, &second);
    [
        super::search_modes::<true>(a, u16::MAX, pa, Some(&first)),
        super::search_modes::<true>(b, u16::MAX, pb, Some(&second)),
    ]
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

/// All T/H candidates, sharing the RGB errors for their overlapping palettes.
#[target_feature(enable = "avx2")]
pub(super) fn th_modes(
    block: &Block,
    [q0, q1]: [[u32; 3]; 2],
    incumbent: [u8; 8],
    limit: i64,
) -> ([u8; 8], i64) {
    // This order makes the two SIMD masks exactly the two ETC selector planes.
    let transpose = _mm_setr_epi8(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15);
    let pixels = block
        .0
        .map(|c| _mm256_cvtepu8_epi16(_mm_shuffle_epi8(c, transpose)));
    type Error = [__m256i; 2];
    let sq = |color: [i32; 3]| -> Error {
        let [rr, gg, bb] = std::array::from_fn(|c| {
            let diff = _mm256_sub_epi16(pixels[c], _mm256_set1_epi16(color[c] as i16));
            _mm256_mullo_epi16(diff, diff)
        });
        let weight = |r, g, b| {
            _mm256_add_epi32(
                _mm256_add_epi32(r, _mm256_slli_epi32::<1>(r)),
                _mm256_add_epi32(
                    _mm256_add_epi32(g, _mm256_slli_epi32::<2>(g)),
                    _mm256_slli_epi32::<1>(b),
                ),
            )
        };
        let low = |v| _mm256_cvtepu16_epi32(_mm256_castsi256_si128(v));
        let high = |v| _mm256_cvtepu16_epi32(_mm256_extracti128_si256::<1>(v));
        [
            weight(low(rr), low(gg), low(bb)),
            weight(high(rr), high(gg), high(bb)),
        ]
    };
    let c0 = q0.map(super::extend_4to8);
    let c1 = q1.map(super::extend_4to8);
    let (e0, e1) = (sq(c0), sq(c1));
    let mut best = (limit, 0, 0);
    let distances = super::DISTANCE_TABLE.len();
    let mut consider = |rank: usize, [a, b, c, d]: [&Error; 4]| {
        let front: Error = std::array::from_fn(|i| _mm256_min_epi32(a[i], b[i]));
        let back: Error = std::array::from_fn(|i| _mm256_min_epi32(c[i], d[i]));
        let err = i64::from(sum(_mm256_add_epi32(
            _mm256_min_epi32(front[0], back[0]),
            _mm256_min_epi32(front[1], back[1]),
        )));
        // Score in distance order for reuse, but break ties in the scalar
        // search's order: incumbent, both T passes, then H.
        if (err, rank) < (best.0, best.1) {
            let mask = |v| _mm256_movemask_ps(_mm256_castsi256_ps(v)) as u32;
            let mut selectors = 0;
            for i in 0..2 {
                let high = _mm256_cmpgt_epi32(front[i], back[i]);
                let low = _mm256_blendv_epi8(
                    _mm256_cmpgt_epi32(a[i], b[i]),
                    _mm256_cmpgt_epi32(c[i], d[i]),
                    high,
                );
                selectors |= (mask(low) | (mask(high) << 16)) << (8 * i);
            }
            best = (err, rank, selectors);
        }
    };
    for (i, d) in super::DISTANCE_TABLE.into_iter().enumerate() {
        let a = sq(c0.map(|c| (c + d).min(255)));
        let b = sq(c0.map(|c| (c - d).max(0)));
        let c = sq(c1.map(|c| (c + d).min(255)));
        let d = sq(c1.map(|c| (c - d).max(0)));
        consider(1 + i, [&e0, &c, &e1, &d]);
        consider(1 + distances + i, [&e1, &a, &e0, &b]);
        if q0 != q1 {
            let pal = if (q0 > q1) == (i & 1 != 0) {
                [&a, &b, &c, &d]
            } else {
                [&c, &d, &a, &b]
            };
            consider(1 + 2 * distances + i, pal);
        }
    }
    let (err, rank, selectors) = best;
    if rank == 0 {
        return (incumbent, err);
    }
    let d = (rank - 1) % distances;
    let packed = match (rank - 1) / distances {
        0 => super::pack_t(q0, q1, d, selectors),
        1 => super::pack_t(q1, q0, d, selectors),
        _ if (q0 > q1) == (d & 1 != 0) => super::pack_h(q0, q1, d, selectors),
        _ => super::pack_h(q1, q0, d, selectors),
    };
    (packed, err)
}

/// Exact ETC palette scoring with eight pixels in ETC selector order.
#[target_feature(enable = "avx2")]
pub(super) fn subblock(
    split: &Split,
    flip: bool,
    second: bool,
    base: [i32; 3],
    tables: &[[i32; 4]],
) -> (usize, i64, u32) {
    let [r, g, b] = split
        .0
        .map(|c| _mm256_cvtepu8_epi32(if second { _mm_srli_si128::<8>(c) } else { c }));
    let error = |m: i32| {
        let delta = |p, base: i32| _mm256_sub_epi32(p, _mm256_set1_epi32((base + m).clamp(0, 255)));
        let sq = |v| _mm256_mullo_epi32(v, v);
        let (r, g, b) = (
            sq(delta(r, base[0])),
            sq(delta(g, base[1])),
            sq(delta(b, base[2])),
        );
        _mm256_add_epi32(
            _mm256_add_epi32(r, _mm256_slli_epi32::<1>(r)),
            _mm256_add_epi32(
                _mm256_add_epi32(g, _mm256_slli_epi32::<2>(g)),
                _mm256_slli_epi32::<1>(b),
            ),
        )
    };
    let mut best = (0, i32::MAX);
    let mut low = _mm256_setzero_si256();
    let mut high = _mm256_setzero_si256();
    let headroom = base.into_iter().map(|c| c.min(255 - c)).min().unwrap_or(0);
    let unclipped = tables
        .iter()
        .take_while(|table| table[1] <= headroom)
        .count();
    if unclipped > 0 {
        let dr = _mm256_sub_epi32(r, _mm256_set1_epi32(base[0]));
        let dg = _mm256_sub_epi32(g, _mm256_set1_epi32(base[1]));
        let db = _mm256_sub_epi32(b, _mm256_set1_epi32(base[2]));
        let luma = _mm256_add_epi32(
            _mm256_add_epi32(dr, _mm256_slli_epi32::<1>(dr)),
            _mm256_add_epi32(
                _mm256_add_epi32(dg, _mm256_slli_epi32::<2>(dg)),
                _mm256_slli_epi32::<1>(db),
            ),
        );
        let abs = _mm256_abs_epi32(luma);
        let base_err = sum(error(0));
        high = _mm256_cmpgt_epi32(_mm256_setzero_si256(), luma);
        let adjust = |m| {
            _mm256_sub_epi32(
                _mm256_set1_epi32(10 * m * m),
                _mm256_mullo_epi32(abs, _mm256_set1_epi32(2 * m)),
            )
        };
        for (cw, &[small, large, _, _]) in tables[..unclipped].iter().enumerate() {
            let narrow = adjust(small);
            let wide = adjust(large);
            let err = sum(_mm256_min_epi32(narrow, wide)) + base_err;
            if err < best.1 {
                low = _mm256_cmpgt_epi32(narrow, wide);
                best = (cw, err);
            }
        }
    }
    for (cw, &[a, b, c, d]) in tables.iter().enumerate().skip(unclipped) {
        let (ea, eb, ec, ed) = (error(a), error(b), error(c), error(d));
        let ab = _mm256_min_epi32(ea, eb);
        let cd = _mm256_min_epi32(ec, ed);
        let err = sum(_mm256_min_epi32(ab, cd));
        if err < best.1 {
            high = _mm256_cmpgt_epi32(ab, cd);
            low = _mm256_blendv_epi8(_mm256_cmpgt_epi32(ea, eb), _mm256_cmpgt_epi32(ec, ed), high);
            best = (cw, err);
        }
    }
    let pack = |bits| {
        deposit(
            _mm256_movemask_ps(_mm256_castsi256_ps(bits)) as u32,
            flip,
            second,
        )
    };
    (best.0, i64::from(best.1), pack(low) | (pack(high) << 16))
}
