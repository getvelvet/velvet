use std::arch::x86_64::*;

use super::{BASIS, FINAL_BIAS};
use crate::packed_rgb::pack;

#[inline]
#[target_feature(enable = "avx2")]
fn transpose([a, b, c, d, e, f, g, h]: [__m128i; 8]) -> [__m128i; 8] {
    let p0 = _mm_unpacklo_epi16(a, b);
    let p1 = _mm_unpackhi_epi16(a, b);
    let p2 = _mm_unpacklo_epi16(c, d);
    let p3 = _mm_unpackhi_epi16(c, d);
    let p4 = _mm_unpacklo_epi16(e, f);
    let p5 = _mm_unpackhi_epi16(e, f);
    let p6 = _mm_unpacklo_epi16(g, h);
    let p7 = _mm_unpackhi_epi16(g, h);
    let q0 = _mm_unpacklo_epi32(p0, p2);
    let q1 = _mm_unpackhi_epi32(p0, p2);
    let q2 = _mm_unpacklo_epi32(p1, p3);
    let q3 = _mm_unpackhi_epi32(p1, p3);
    let q4 = _mm_unpacklo_epi32(p4, p6);
    let q5 = _mm_unpackhi_epi32(p4, p6);
    let q6 = _mm_unpacklo_epi32(p5, p7);
    let q7 = _mm_unpackhi_epi32(p5, p7);
    [
        _mm_unpacklo_epi64(q0, q4),
        _mm_unpackhi_epi64(q0, q4),
        _mm_unpacklo_epi64(q1, q5),
        _mm_unpackhi_epi64(q1, q5),
        _mm_unpacklo_epi64(q2, q6),
        _mm_unpackhi_epi64(q2, q6),
        _mm_unpacklo_epi64(q3, q7),
        _mm_unpackhi_epi64(q3, q7),
    ]
}

#[inline]
#[target_feature(enable = "avx2")]
fn transform<const SHIFT: i32>([a, b, c, d, e, f, g, h]: [__m128i; 8], bias: i32) -> [__m128i; 8] {
    let interleave = |a, b| _mm256_set_m128i(_mm_unpackhi_epi16(a, b), _mm_unpacklo_epi16(a, b));
    let ae = interleave(a, e);
    let cg = interleave(c, g);
    let bd = interleave(b, d);
    let fh = interleave(f, h);
    let bias = _mm256_set1_epi32(bias);
    let mul = |v, a: i16, b: i16| {
        _mm256_madd_epi16(
            v,
            _mm256_set1_epi32(i32::from(a as u16) | (i32::from(b) << 16)),
        )
    };
    let half = |pos| {
        let [a, b, c, d, e, f, g, h] = BASIS[pos];
        let even = _mm256_add_epi32(mul(ae, a, e), _mm256_add_epi32(mul(cg, c, g), bias));
        let odd = _mm256_add_epi32(mul(bd, b, d), mul(fh, f, h));
        let pack = |x| {
            let x = _mm256_srai_epi32::<SHIFT>(x);
            _mm_packs_epi32(_mm256_castsi256_si128(x), _mm256_extracti128_si256::<1>(x))
        };
        (
            pack(_mm256_add_epi32(even, odd)),
            pack(_mm256_sub_epi32(even, odd)),
        )
    };
    let (a, h) = half(0);
    let (b, g) = half(1);
    let (c, f) = half(2);
    let (d, e) = half(3);
    [a, b, c, d, e, f, g, h]
}

#[target_feature(enable = "avx2")]
pub(super) fn idct(coeff: &[i16; 64], out: &mut [u8; 64]) {
    let rows = std::array::from_fn(|i| {
        // SAFETY: every row contains 8 i16s.
        unsafe { _mm_loadu_si128(coeff.as_chunks::<8>().0[i].as_ptr().cast()) }
    });
    let rows = transpose(transform::<17>(
        transpose(transform::<10>(rows, 512)),
        FINAL_BIAS,
    ));
    for (out, row) in out.as_chunks_mut::<8>().0.iter_mut().zip(rows) {
        *out = _mm_cvtsi128_si64(_mm_packus_epi16(row, row)).to_le_bytes();
    }
}

#[target_feature(enable = "avx2")]
pub(super) fn rgb_strip(dst: &mut [u8], y: &[u8], cb: &[u8], cr: &[u8]) {
    let (blocks, tail) = dst.as_chunks_mut::<24>();
    let rows = y
        .as_chunks::<8>()
        .0
        .iter()
        .zip(cb.as_chunks::<8>().0)
        .zip(cr.as_chunks::<8>().0);
    let bias = _mm256_set1_epi32(8191);
    let zero = _mm256_setzero_si256();
    let max = _mm256_set1_epi32(255);
    for (out, ((y, cb), cr)) in blocks.iter_mut().zip(rows) {
        let load = |p: &[u8; 8]| _mm256_cvtepu8_epi32(_mm_cvtsi64_si128(i64::from_le_bytes(*p)));
        let y = _mm256_add_epi32(bias, _mm256_slli_epi32::<14>(load(y)));
        let cb = _mm256_sub_epi32(load(cb), _mm256_set1_epi32(128));
        let cr = _mm256_sub_epi32(load(cr), _mm256_set1_epi32(128));
        let mul = |c, p| _mm256_mullo_epi32(c, _mm256_set1_epi32(p));
        let round = |delta| {
            _mm256_min_epi32(
                max,
                _mm256_max_epi32(zero, _mm256_srai_epi32::<14>(_mm256_add_epi32(y, delta))),
            )
        };
        let r = round(mul(cr, 22970));
        let g = round(_mm256_add_epi32(mul(cb, -5638), mul(cr, -11700)));
        let b = round(mul(cb, 29032));
        pack(out, [r, g, b]);
    }
    let i = blocks.len() * 8;
    super::rgb_strip(tail, &y[i..], &cb[i..], &cr[i..]);
}

#[target_feature(enable = "avx2")]
pub(super) fn upsample_h(input: &[u8], output: &mut [u8]) {
    if input.len() < 34 {
        super::upsample_h(input, output);
        return;
    }
    assert_eq!(output.len(), input.len() * 2);
    output[0] = input[0];
    output[1] = super::triangle(input[0], input[1]);
    let weights = _mm256_set1_epi16(0x0103);
    let bias = _mm256_set1_epi16(2);
    let end = 1 + ((input.len() - 2) & !31);
    for i in (1..end).step_by(32) {
        // SAFETY: every 32-byte neighborhood has a left and right neighbor,
        // and the output has two bytes for every input sample.
        unsafe {
            let p = input.as_ptr().add(i);
            let cur = _mm256_loadu_si256(p.cast());
            let interp = |other| {
                let mix = |pair| {
                    _mm256_srli_epi16::<2>(_mm256_add_epi16(
                        _mm256_maddubs_epi16(pair, weights),
                        bias,
                    ))
                };
                _mm256_packus_epi16(
                    mix(_mm256_unpacklo_epi8(cur, other)),
                    mix(_mm256_unpackhi_epi8(cur, other)),
                )
            };
            let left = interp(_mm256_loadu_si256(p.sub(1).cast()));
            let right = interp(_mm256_loadu_si256(p.add(1).cast()));
            let lo = _mm256_unpacklo_epi8(left, right);
            let hi = _mm256_unpackhi_epi8(left, right);
            let dst = output.as_mut_ptr().add(2 * i);
            _mm256_storeu_si256(dst.cast(), _mm256_permute2x128_si256::<0x20>(lo, hi));
            _mm256_storeu_si256(
                dst.add(32).cast(),
                _mm256_permute2x128_si256::<0x31>(lo, hi),
            );
        }
    }
    for (dst, p) in output[2 * end..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(input[end - 1..].windows(3))
    {
        *dst = [super::triangle(p[1], p[0]), super::triangle(p[1], p[2])];
    }
    let [a, b] = *input.last_chunk::<2>().unwrap();
    *output.last_chunk_mut::<2>().unwrap() = [super::triangle(b, a), b];
}

#[test]
fn chroma_upsampling_matches_portable() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    for w in 1..172 {
        let a: Vec<_> = (0..w).map(|x| ((x * 179 + w * 77) % 253) as u8).collect();
        let mut expected = vec![0; 2 * w];
        let mut actual = expected.clone();
        super::upsample_h(&a, &mut expected);
        // SAFETY: AVX2 detected above.
        unsafe { upsample_h(&a, &mut actual) };
        assert_eq!(actual, expected);
    }
}

#[test]
fn idct_matches_portable() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    for n in 0..128 {
        let coeff = std::array::from_fn(|i| ((i * 1381 + n * 2371) % 1973) as i16 - 987);
        let mut expected = [0; 64];
        let mut actual = [0; 64];
        super::idct_portable(&coeff, &mut expected);
        // SAFETY: checked AVX2 above.
        unsafe { idct(&coeff, &mut actual) };
        assert_eq!(expected, actual);
    }
}
