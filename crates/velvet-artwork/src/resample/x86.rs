use std::arch::x86_64::*;

use super::{Tap, VERTICAL_SCALE};

#[target_feature(enable = "avx2")]
pub(super) fn vertical_fixed(dst: &mut [f32], src: &[u8], stride: usize, weights: &[i16]) {
    let end = (weights.len() - 1) * stride + dst.len();
    let src = &src[..end];
    let wide = dst.len() & !15;
    let mut pairs = [_mm256_setzero_si256(); 32];
    if weights.len() > pairs.len() * 2 {
        return super::vertical_fixed(dst, src, stride, weights);
    }
    for (i, w) in weights.chunks(2).enumerate() {
        pairs[i] =
            _mm256_set1_epi32(i32::from(w[0] as u16) | (i32::from(*w.get(1).unwrap_or(&0)) << 16));
    }
    let scale = _mm256_set1_ps(1.0 / VERTICAL_SCALE);
    for (i, dst) in dst[..wide].as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let mut lo = _mm256_setzero_si256();
        let mut hi = lo;
        // SAFETY: the checked source range covers all tap rows and at least
        // 16 channels at this offset. The two stores cover the output chunk.
        unsafe {
            let start = src.as_ptr().add(16 * i);
            let (pair_groups, tail) = weights.as_chunks::<2>();
            for (j, &w) in pairs[..pair_groups.len()].iter().enumerate() {
                let a = _mm_loadu_si128(start.add(j * 2 * stride).cast());
                let b = _mm_loadu_si128(start.add((j * 2 + 1) * stride).cast());
                let dot = |p| _mm256_madd_epi16(_mm256_cvtepu8_epi16(p), w);
                lo = _mm256_add_epi32(lo, dot(_mm_unpacklo_epi8(a, b)));
                hi = _mm256_add_epi32(hi, dot(_mm_unpackhi_epi8(a, b)));
            }
            if !tail.is_empty() {
                let a = _mm_loadu_si128(start.add(pair_groups.len() * 2 * stride).cast());
                let w = _mm256_set1_epi32(i32::from(tail[0]));
                lo = _mm256_add_epi32(lo, _mm256_mullo_epi32(_mm256_cvtepu8_epi32(a), w));
                hi = _mm256_add_epi32(
                    hi,
                    _mm256_mullo_epi32(_mm256_cvtepu8_epi32(_mm_srli_si128::<8>(a)), w),
                );
            }
            _mm256_storeu_ps(
                dst.as_mut_ptr(),
                _mm256_mul_ps(_mm256_cvtepi32_ps(lo), scale),
            );
            _mm256_storeu_ps(
                dst.as_mut_ptr().add(8),
                _mm256_mul_ps(_mm256_cvtepi32_ps(hi), scale),
            );
        }
    }
    if wide != dst.len() {
        super::vertical_fixed(&mut dst[wide..], &src[wide..], stride, weights);
    }
}

#[target_feature(enable = "avx2")]
pub(super) fn vertical(dst: &mut [f32], src: &[u8], stride: usize, weights: &[f32]) {
    let end = (weights.len() - 1) * stride + dst.len();
    let src = &src[..end];
    let wide = dst.len() & !31;
    let mut weights_vec = [_mm256_setzero_ps(); 64];
    if weights.len() > weights_vec.len() {
        return super::vertical(dst, src, stride, weights);
    }
    for (lane, &w) in weights_vec.iter_mut().zip(weights) {
        *lane = _mm256_set1_ps(w);
    }
    for (i, dst) in dst[..wide].as_chunks_mut::<32>().0.iter_mut().enumerate() {
        let mut sums = [_mm256_setzero_ps(); 4];
        for (j, &w) in weights_vec[..weights.len()].iter().enumerate() {
            // SAFETY: the 32 channels starting at i * 32 are inside each source row;
            // the source slice was checked to contain the last row above.
            unsafe {
                let p = src.as_ptr().add(j * stride + i * 32);
                for (lane, sum) in sums.iter_mut().enumerate() {
                    let bytes = _mm_loadl_epi64(p.add(lane * 8).cast());
                    let floats = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(bytes));
                    *sum = _mm256_add_ps(*sum, _mm256_mul_ps(floats, w));
                }
            }
        }
        // SAFETY: dst contains four eight-element vectors.
        unsafe {
            for (chunk, sum) in dst.as_chunks_mut::<8>().0.iter_mut().zip(sums) {
                _mm256_storeu_ps(chunk.as_mut_ptr(), sum);
            }
        }
    }
    if wide != dst.len() {
        super::vertical(&mut dst[wide..], &src[wide..], stride, weights);
    }
}

pub(super) struct TwoTap {
    offset: usize,
    second: usize,
    a: f32,
    b: f32,
}

pub(super) fn prepare_bilinear(taps: &[Tap], lo: usize, channels: usize) -> Option<Vec<TwoTap>> {
    taps.iter()
        .map(|tap| {
            let offset = (tap.start - lo) * channels;
            let (second, a, b) = match tap.weights[..] {
                [a, b] => (offset + channels, a, b),
                [a] => (offset, a, 0.0),
                _ => return None,
            };
            Some(TwoTap {
                offset,
                second,
                a,
                b,
            })
        })
        .collect()
}

#[target_feature(enable = "avx2")]
pub(super) fn bilinear<const C: usize>(out: &mut [u8], row: &[f32], taps: &[TwoTap]) {
    assert!(C == 3 || C == 4);
    let half = _mm_set1_ps(0.5);
    for (pixel, tap) in out.as_chunks_mut::<C>().0.iter_mut().zip(taps) {
        let a = &row[tap.offset..tap.offset + 4];
        let b = &row[tap.second..tap.second + 4];
        // SAFETY: both neighbors were checked to have four readable channels.
        let sum = unsafe {
            _mm_add_ps(
                _mm_mul_ps(_mm_loadu_ps(a.as_ptr()), _mm_set1_ps(tap.a)),
                _mm_mul_ps(_mm_loadu_ps(b.as_ptr()), _mm_set1_ps(tap.b)),
            )
        };
        store(pixel, sum, half);
    }
}

#[target_feature(enable = "avx2")]
fn store<const C: usize>(pixel: &mut [u8; C], sum: __m128, half: __m128) {
    let ints = _mm_cvttps_epi32(_mm_add_ps(sum, half));
    let pairs = _mm_packs_epi32(ints, ints);
    let bytes = _mm_packus_epi16(pairs, pairs);
    pixel.copy_from_slice(&_mm_cvtsi128_si32(bytes).to_le_bytes()[..C]);
}

#[target_feature(enable = "avx2")]
pub(super) fn horizontal<const C: usize>(out: &mut [u8], row: &[f32], lo: usize, taps: &[Tap]) {
    assert!(C == 3 || C == 4);
    let half = _mm_set1_ps(0.5);
    for (pixel, h) in out.as_chunks_mut::<C>().0.iter_mut().zip(taps) {
        let start = (h.start - lo) * C;
        let data = &row[start..start + (h.weights.len() - 1) * C + 4];
        let mut sum = _mm_setzero_ps();
        let (groups, tail) = h.weights.as_chunks::<4>();
        let p = data.as_ptr();
        // SAFETY: data is checked to include 4 floats at every tap; the
        // groups and tail partition the range of taps without overlap.
        unsafe {
            for (i, weights) in groups.iter().enumerate() {
                let v = p.add(i * 4 * C);
                let w = _mm_loadu_ps(weights.as_ptr());
                let a = _mm_mul_ps(_mm_loadu_ps(v), _mm_shuffle_ps::<0>(w, w));
                let b = _mm_mul_ps(_mm_loadu_ps(v.add(C)), _mm_shuffle_ps::<0x55>(w, w));
                let c = _mm_mul_ps(_mm_loadu_ps(v.add(2 * C)), _mm_shuffle_ps::<0xaa>(w, w));
                let d = _mm_mul_ps(_mm_loadu_ps(v.add(3 * C)), _mm_shuffle_ps::<0xff>(w, w));
                sum = _mm_add_ps(_mm_add_ps(_mm_add_ps(_mm_add_ps(sum, a), b), c), d);
            }
            let p = p.add(groups.len() * 4 * C);
            for (i, &w) in tail.iter().enumerate() {
                sum = _mm_add_ps(sum, _mm_mul_ps(_mm_loadu_ps(p.add(i * C)), _mm_set1_ps(w)));
            }
        }
        store(pixel, sum, half);
    }
}

#[test]
fn kernels_match_portable() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    let src: Vec<_> = (0..567).map(|x| (x * 1597 % 251) as u8).collect();
    let weights = [-0.125, 0.33, 0.625, 0.17];
    let mut scalar = [0.0; 88];
    let mut simd = scalar;
    super::vertical(&mut scalar[..87], &src, 101, &weights);
    // SAFETY: feature detected above.
    unsafe { vertical(&mut simd[..87], &src, 101, &weights) };
    assert_eq!(scalar, simd);
    let fixed = [-318, 3304, 12576, 2123, -1301];
    super::vertical_fixed(&mut scalar[..87], &src, 101, &fixed);
    // SAFETY: AVX2 was detected above.
    unsafe { vertical_fixed(&mut simd[..87], &src, 101, &fixed) };
    assert_eq!(scalar, simd);
    let taps = [
        Tap {
            start: 1,
            weights: weights.to_vec(),
        },
        Tap {
            start: 26,
            weights: vec![1.0],
        },
    ];
    let mut scalar = [0; 6];
    let mut pixels = scalar;
    super::horizontal::<3>(&mut scalar, &simd, 0, &taps);
    // SAFETY: feature detected above.
    unsafe { horizontal::<3>(&mut pixels, &simd, 0, &taps) };
    assert_eq!(scalar, pixels);
}
