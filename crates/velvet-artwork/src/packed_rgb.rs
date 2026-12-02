//! Eight packed RGB pixels to and from three full-width vectors.

use std::arch::x86_64::*;

const Z: i8 = -1;

#[target_feature(enable = "avx2")]
pub(crate) fn unpack(pixels: &[u8; 24]) -> [__m256i; 3] {
    let pick = |channel: i8| {
        let [a, b, c, d] = [channel, channel + 3, channel + 6, channel + 9];
        // The upper input lane starts at byte 8, so pixel four is at lane byte 4.
        [
            a,
            Z,
            Z,
            Z,
            b,
            Z,
            Z,
            Z,
            c,
            Z,
            Z,
            Z,
            d,
            Z,
            Z,
            Z,
            a + 4,
            Z,
            Z,
            Z,
            b + 4,
            Z,
            Z,
            Z,
            c + 4,
            Z,
            Z,
            Z,
            d + 4,
            Z,
            Z,
            Z,
        ]
    };
    // SAFETY: both unaligned loads fit in 24 bytes. The masks are 32 bytes.
    unsafe {
        let ptr = pixels.as_ptr();
        let data = _mm256_set_m128i(
            _mm_loadu_si128(ptr.add(8).cast()),
            _mm_loadu_si128(ptr.cast()),
        );
        [0, 1, 2].map(|c| _mm256_shuffle_epi8(data, _mm256_loadu_si256(pick(c).as_ptr().cast())))
    }
}

/// Each input lane must be in 0..=255.
#[target_feature(enable = "avx2")]
pub(crate) fn pack(out: &mut [u8; 24], [r, g, b]: [__m256i; 3]) {
    let r = _mm256_shuffle_epi8(
        r,
        _mm256_broadcastsi128_si256(_mm_setr_epi8(
            0, Z, Z, 4, Z, Z, 8, Z, Z, 12, Z, Z, Z, Z, Z, Z,
        )),
    );
    let g = _mm256_shuffle_epi8(
        g,
        _mm256_broadcastsi128_si256(_mm_setr_epi8(
            Z, 0, Z, Z, 4, Z, Z, 8, Z, Z, 12, Z, Z, Z, Z, Z,
        )),
    );
    let b = _mm256_shuffle_epi8(
        b,
        _mm256_broadcastsi128_si256(_mm_setr_epi8(
            Z, Z, 0, Z, Z, 4, Z, Z, 8, Z, Z, 12, Z, Z, Z, Z,
        )),
    );
    let rgb = _mm256_or_si256(_mm256_or_si256(r, g), b);
    // SAFETY: each 12-byte half is written with an 8-byte and a 4-byte store.
    unsafe {
        let lo = _mm256_castsi256_si128(rgb);
        let hi = _mm256_extracti128_si256::<1>(rgb);
        let p = out.as_mut_ptr();
        _mm_storel_epi64(p.cast(), lo);
        p.add(8)
            .cast::<i32>()
            .write_unaligned(_mm_extract_epi32::<2>(lo));
        _mm_storel_epi64(p.add(12).cast(), hi);
        p.add(20)
            .cast::<i32>()
            .write_unaligned(_mm_extract_epi32::<2>(hi));
    }
}
