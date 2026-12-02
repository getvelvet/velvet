use image::RgbImage;

use crate::AMBIENT_MAX_LUMA as MAX_LUMA;

/// Brightness of the blurred ambient canvas behind composed backdrops.
const BRIGHTNESS: f32 = 0.31;
const OBSIDIAN: [f32; 3] = [10.0, 9.0, 8.0];
const BIAS: f32 = 0.35;

pub(super) fn tint(img: &mut RgbImage) {
    let bytes: &mut [u8] = img.as_mut();
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        let (blocks, tail) = bytes.as_chunks_mut::<24>();
        // SAFETY: AVX2 was detected, and each block contains exactly 8 RGB pixels.
        unsafe { x86::tint(blocks) };
        tint_scalar(tail);
        return;
    }
    tint_scalar(bytes);
}

fn tint_scalar(bytes: &mut [u8]) {
    for px in bytes.as_chunks_mut::<3>().0 {
        let [r, g, b] = px.map(f32::from);
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let scale = if luma * BRIGHTNESS > MAX_LUMA {
            MAX_LUMA / luma
        } else {
            BRIGHTNESS
        };
        for (c, base) in px.iter_mut().zip(OBSIDIAN) {
            let dark = f32::from(*c) * scale;
            *c = (dark + (base - dark) * BIAS).round().clamp(0.0, 255.0) as u8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    use super::{BIAS, BRIGHTNESS, MAX_LUMA, OBSIDIAN};
    use crate::packed_rgb::{pack, unpack};

    #[target_feature(enable = "avx2")]
    pub(super) fn tint(blocks: &mut [[u8; 24]]) {
        let brightness = _mm256_set1_ps(BRIGHTNESS);
        let max_luma = _mm256_set1_ps(MAX_LUMA);
        let bias = _mm256_set1_ps(BIAS);
        let half = _mm256_set1_ps(0.5);
        let white = OBSIDIAN.map(|c| _mm256_set1_ps(c));
        for block in blocks {
            let rgb = unpack(block).map(|c| _mm256_cvtepi32_ps(c));
            let [r, g, b] = rgb;
            let rg = _mm256_add_ps(
                _mm256_mul_ps(r, _mm256_set1_ps(0.2126)),
                _mm256_mul_ps(g, _mm256_set1_ps(0.7152)),
            );
            let luma = _mm256_add_ps(rg, _mm256_mul_ps(b, _mm256_set1_ps(0.0722)));
            let clip = _mm256_cmp_ps::<_CMP_GT_OQ>(_mm256_mul_ps(luma, brightness), max_luma);
            let scale = if _mm256_movemask_ps(clip) != 0 {
                _mm256_blendv_ps(brightness, _mm256_div_ps(max_luma, luma), clip)
            } else {
                brightness
            };
            let ints = std::array::from_fn(|i| {
                let dark = _mm256_mul_ps(rgb[i], scale);
                let tone = _mm256_add_ps(dark, _mm256_mul_ps(_mm256_sub_ps(white[i], dark), bias));
                // For nonnegative values, round-to-nearest with ties away
                // from zero without a rounded `tone + 0.5` intermediate.
                let floor = _mm256_floor_ps(tone);
                let up = _mm256_cmp_ps::<_CMP_GE_OQ>(_mm256_sub_ps(tone, floor), half);
                let val = _mm256_sub_epi32(_mm256_cvttps_epi32(floor), _mm256_castps_si256(up));
                _mm256_min_epi32(
                    _mm256_max_epi32(val, _mm256_setzero_si256()),
                    _mm256_set1_epi32(255),
                )
            });
            pack(block, ints);
        }
    }
}

#[test]
fn tint_matches_scalar_with_mixed_luma_and_tail() {
    let mut img = RgbImage::from_fn(131, 113, |x, y| {
        let n = 0x85eb_ca6bu32.wrapping_mul(x) ^ 0x9e37_79b9u32.wrapping_mul(y);
        image::Rgb::from([n as u8, (n >> 13) as u8, (n >> 24) as u8])
    });
    let mut expected = img.clone();
    tint_scalar(expected.as_mut());
    tint(&mut img);
    assert_eq!(img, expected);
}
