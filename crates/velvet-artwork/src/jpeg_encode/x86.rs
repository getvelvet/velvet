use std::arch::x86_64::*;

use super::{Divisor, ODD, Writer};
use crate::packed_rgb::unpack;

type V = __m256i;

#[target_feature(enable = "avx2")]
pub(super) fn encode_blocks<const C: usize>(
    pixels: &[u8],
    size: (usize, usize),
    q: &[[Divisor; 64]; 2],
    writer: &mut Writer,
) {
    // SAFETY: this function is only entered with AVX2.
    unsafe { super::encode_blocks::<true, C>(pixels, size, q, writer) };
}

#[inline]
#[target_feature(enable = "avx2")]
pub(super) fn fill_row<const C: usize>(
    pixels: [[u8; C]; 8],
    planes: &mut [[[i32; 8]; 8]; 3],
    row: usize,
) {
    let [r, g, b] = if C == 4 {
        let raw = pixels.as_flattened().first_chunk::<32>().unwrap();
        // SAFETY: the RGBA row is exactly 32 bytes.
        let v = unsafe { _mm256_loadu_si256(raw.as_ptr().cast()) };
        let mask = _mm256_set1_epi32(255);
        [v, _mm256_srli_epi32::<8>(v), _mm256_srli_epi32::<16>(v)]
            .map(|c| _mm256_and_si256(c, mask))
    } else {
        unpack(pixels.as_flattened().first_chunk::<24>().unwrap())
    };
    let y = convert(r, g, b, 19595, 38469, 7471, 32767 - (128 << 16));
    let cb = convert(r, g, b, -11059, -21709, 32768, 32767);
    let cr = convert(r, g, b, 32768, -27439, -5329, 32767);
    for (dst, data) in planes.iter_mut().zip([y, cb, cr]) {
        // SAFETY: each plane row holds exactly eight i32s.
        unsafe { _mm256_storeu_si256(dst[row].as_mut_ptr().cast(), data) };
    }
}

#[target_feature(enable = "avx2")]
fn convert(r: V, g: V, b: V, cr: i32, cg: i32, cb: i32, bias: i32) -> V {
    let r = _mm256_mullo_epi32(r, _mm256_set1_epi32(cr));
    let g = _mm256_mullo_epi32(g, _mm256_set1_epi32(cg));
    let b = _mm256_mullo_epi32(b, _mm256_set1_epi32(cb));
    _mm256_srai_epi32::<16>(_mm256_add_epi32(
        _mm256_add_epi32(r, g),
        _mm256_add_epi32(b, _mm256_set1_epi32(bias)),
    ))
}

#[target_feature(enable = "avx2")]
fn transpose([a, b, c, d, e, f, g, h]: [V; 8]) -> [V; 8] {
    let a0 = _mm256_unpacklo_epi32(a, b);
    let a1 = _mm256_unpackhi_epi32(a, b);
    let a2 = _mm256_unpacklo_epi32(c, d);
    let a3 = _mm256_unpackhi_epi32(c, d);
    let a4 = _mm256_unpacklo_epi32(e, f);
    let a5 = _mm256_unpackhi_epi32(e, f);
    let a6 = _mm256_unpacklo_epi32(g, h);
    let a7 = _mm256_unpackhi_epi32(g, h);
    let b0 = _mm256_unpacklo_epi64(a0, a2);
    let b1 = _mm256_unpackhi_epi64(a0, a2);
    let b2 = _mm256_unpacklo_epi64(a1, a3);
    let b3 = _mm256_unpackhi_epi64(a1, a3);
    let b4 = _mm256_unpacklo_epi64(a4, a6);
    let b5 = _mm256_unpackhi_epi64(a4, a6);
    let b6 = _mm256_unpacklo_epi64(a5, a7);
    let b7 = _mm256_unpackhi_epi64(a5, a7);
    [
        _mm256_permute2x128_si256::<0x20>(b0, b4),
        _mm256_permute2x128_si256::<0x20>(b1, b5),
        _mm256_permute2x128_si256::<0x20>(b2, b6),
        _mm256_permute2x128_si256::<0x20>(b3, b7),
        _mm256_permute2x128_si256::<0x31>(b0, b4),
        _mm256_permute2x128_si256::<0x31>(b1, b5),
        _mm256_permute2x128_si256::<0x31>(b2, b6),
        _mm256_permute2x128_si256::<0x31>(b3, b7),
    ]
}

#[target_feature(enable = "avx2")]
fn line<const FIRST: bool>(p: [V; 8]) -> [V; 8] {
    let a = _mm256_add_epi32(p[0], p[7]);
    let b = _mm256_add_epi32(p[1], p[6]);
    let c = _mm256_add_epi32(p[2], p[5]);
    let d = _mm256_add_epi32(p[3], p[4]);
    let e = _mm256_sub_epi32(p[0], p[7]);
    let f = _mm256_sub_epi32(p[1], p[6]);
    let g = _mm256_sub_epi32(p[2], p[5]);
    let h = _mm256_sub_epi32(p[3], p[4]);
    // Local macros keep the fixed-point formula aligned with the scalar path.
    macro_rules! add {
        ($a:expr,$b:expr) => {
            _mm256_add_epi32($a, $b)
        };
    }
    macro_rules! sub {
        ($a:expr,$b:expr) => {
            _mm256_sub_epi32($a, $b)
        };
    }
    macro_rules! mul {
        ($a:expr,$b:expr) => {
            _mm256_mullo_epi32($a, _mm256_set1_epi32($b))
        };
    }
    macro_rules! even {
        ($x:expr) => {
            if FIRST {
                _mm256_slli_epi32::<2>($x)
            } else {
                _mm256_srai_epi32::<2>(add!($x, _mm256_set1_epi32(2)))
            }
        };
    }
    macro_rules! cosine {
        ($x:expr,$round:expr) => {
            if FIRST {
                _mm256_srai_epi32::<11>(add!($x, _mm256_set1_epi32(1024)))
            } else {
                _mm256_srai_epi32::<15>(add!($x, _mm256_set1_epi32($round)))
            }
        };
    }
    macro_rules! odd {
        ($i:literal) => {{
            let [ce, cf, cg, ch] = ODD[$i];
            cosine!(
                add!(
                    add!(mul!(e, ce), mul!(f, cf)),
                    add!(mul!(g, cg), mul!(h, ch))
                ),
                1024
            )
        }};
    }
    let ad = sub!(a, d);
    let bc = sub!(b, c);
    [
        even!(add!(add!(a, d), add!(b, c))),
        odd!(0),
        cosine!(add!(mul!(ad, 10703), mul!(bc, 4433)), 16384),
        odd!(1),
        even!(sub!(add!(a, d), add!(b, c))),
        odd!(2),
        cosine!(sub!(mul!(ad, 4433), mul!(bc, 10704)), 16384),
        odd!(3),
    ]
}

#[inline]
#[target_feature(enable = "avx2")]
pub(super) fn transform(plane: [[i32; 8]; 8], q: &QuantVectors) -> ([i16; 64], u64) {
    // SAFETY: each input row contains exactly one vector.
    let rows = plane
        .each_ref()
        .map(|row| unsafe { _mm256_loadu_si256(row.as_ptr().cast()) });
    let rows = line::<false>(transpose(line::<true>(transpose(rows))));
    let mut coeff = [0; 64];
    let mut nonzero = 0;
    for (i, ((dst, row), (half, recip))) in coeff
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(rows)
        .zip(q)
        .enumerate()
    {
        // SAFETY: both tables hold one full vector, and dst holds 8 i16 lanes.
        unsafe {
            let mag = _mm256_srli_epi32::<3>(_mm256_abs_epi32(row));
            let half = _mm256_loadu_si256(half.as_ptr().cast());
            let recip = _mm256_loadu_si256(recip.as_ptr().cast());
            let mag = _mm256_mullo_epi32(_mm256_add_epi32(mag, half), recip);
            let val = _mm256_sign_epi32(_mm256_srli_epi32::<20>(mag), row);
            let packed = _mm_packs_epi32(
                _mm256_castsi256_si128(val),
                _mm256_extracti128_si256::<1>(val),
            );
            _mm_storeu_si128(dst.as_mut_ptr().cast(), packed);
            let eq = _mm_cmpeq_epi8(_mm_packs_epi16(packed, packed), _mm_setzero_si128());
            nonzero |= ((!_mm_movemask_epi8(eq) as u64) & 255) << (i * 8);
        }
    }
    (coeff, nonzero)
}

pub(super) type QuantVectors = [([u32; 8], [u32; 8]); 8];

pub(super) fn quant_vectors(q: &[Divisor; 64]) -> QuantVectors {
    std::array::from_fn(|row| {
        (
            std::array::from_fn(|x| q[row * 8 + x].half),
            std::array::from_fn(|x| q[row * 8 + x].recip),
        )
    })
}

#[test]
fn vector_transform_matches_scalar() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    let (mut scalar, mut vector) = ([[[0; 8]; 8]; 3], [[[0; 8]; 8]; 3]);
    let mut state = 0x9e37_79b9u32;
    for block in 0..100 {
        for row in 0..8 {
            let pixels: [[u8; 3]; 8] = std::array::from_fn(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                std::array::from_fn(|i| (state >> (i * 8 + 8)) as u8)
            });
            super::fill_row(pixels, &mut scalar, row);
            // SAFETY: feature was detected above.
            unsafe { fill_row(pixels, &mut vector, row) };
        }
        assert_eq!(vector, scalar);
        for p in scalar {
            let q = super::quant_table(super::LUMA_Q, (block + 1) as u8).map(Divisor::new);
            let expected = super::transform(p, &q);
            // SAFETY: feature was detected above.
            let (actual, mask) = unsafe { transform(p, &quant_vectors(&q)) };
            assert_eq!(expected, actual);
            let expected_mask = expected
                .iter()
                .enumerate()
                .fold(0, |m, (i, &c)| m | (u64::from(c != 0) << i));
            assert_eq!(mask, expected_mask);
        }
    }
}
