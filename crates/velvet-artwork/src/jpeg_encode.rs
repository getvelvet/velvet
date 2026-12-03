//! Baseline interleaved 4:4:4 JPEG for packed RGB artwork. Keep all three
//! full-resolution planes; chroma subsampling would soften saturated edges.

mod tables;
#[cfg(target_arch = "x86_64")]
mod x86;
use tables::*;

use image::RgbImage;

pub(super) fn encode(img: &RgbImage, quality: u8) -> Option<Vec<u8>> {
    encode_packed::<3, false>(img.as_raw(), img.dimensions(), quality)
}

pub(super) fn encode_rgba(img: &image::RgbaImage, quality: u8) -> Option<Vec<u8>> {
    encode_packed::<4, false>(img.as_raw(), img.dimensions(), quality)
}

pub(super) fn encode_subsampled(img: &RgbImage, quality: u8) -> Option<Vec<u8>> {
    encode_packed::<3, true>(img.as_raw(), img.dimensions(), quality)
}

fn encode_packed<const C: usize, const SAMPLE: bool>(
    pixels: &[u8],
    (width, height): (u32, u32),
    quality: u8,
) -> Option<Vec<u8>> {
    let width = u16::try_from(width).ok()?;
    let height = u16::try_from(height).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let cap = usize::from(width) * usize::from(height) / 8;
    let quant = [quant_table(LUMA_Q, quality), quant_table(CHROMA_Q, quality)];
    let mut writer = Writer {
        out: Vec::with_capacity(cap),
        bits: 0,
        count: 0,
    };
    writer.out.extend([0xff, 0xd8]);
    writer.segment(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0");
    let [h0, h1] = height.to_be_bytes();
    let [w0, w1] = width.to_be_bytes();
    writer.segment(
        0xc0,
        &[
            8,
            h0,
            h1,
            w0,
            w1,
            3,
            1,
            if SAMPLE { 0x22 } else { 0x11 },
            0,
            2,
            0x11,
            1,
            3,
            0x11,
            1,
        ],
    );
    for (id, q) in quant.iter().enumerate() {
        let mut data = [0; 65];
        data[0] = id as u8;
        for (dst, &idx) in data[1..].iter_mut().zip(&ZIGZAG) {
            *dst = q[idx];
        }
        writer.segment(0xdb, &data);
    }
    write_huffman(&mut writer, 0x00, &DC_LUMA_COUNTS, &DC_VALUES);
    write_huffman(&mut writer, 0x10, &AC_LUMA_COUNTS, &AC_LUMA_VALUES);
    write_huffman(&mut writer, 0x01, &DC_CHROMA_COUNTS, &DC_VALUES);
    write_huffman(&mut writer, 0x11, &AC_CHROMA_COUNTS, &AC_CHROMA_VALUES);
    writer.segment(0xda, &[3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let divisors = quant.map(|q| q.map(Divisor::new));
    let size = (usize::from(width), usize::from(height));
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was detected above.
        unsafe { x86::encode_blocks::<C, SAMPLE>(pixels, size, &divisors, &mut writer) };
        return Some(finish(writer));
    }
    // SAFETY: the portable specialization does not call AVX2 kernels.
    unsafe { encode_blocks::<false, C, SAMPLE>(pixels, size, &divisors, &mut writer) };
    Some(finish(writer))
}

fn finish(mut writer: Writer) -> Vec<u8> {
    writer.finish();
    writer.out.extend([0xff, 0xd9]);
    writer.out
}

/// `AVX2 = true` requires this function to be called on an AVX2 CPU.
#[inline(always)]
unsafe fn encode_blocks<const AVX2: bool, const C: usize, const SAMPLE: bool>(
    pixels: &[u8],
    (width, height): (usize, usize),
    divisors: &[[Divisor; 64]; 2],
    writer: &mut Writer,
) {
    #[cfg(target_arch = "x86_64")]
    let vectors = AVX2.then(|| divisors.each_ref().map(x86::quant_vectors));
    let mut prev = [0i32; 3];
    let stride = width * C;
    if SAMPLE {
        for y in (0..height).step_by(16) {
            let rows: [&[[u8; C]]; 16] = std::array::from_fn(|i| {
                let off = (y + i).min(height - 1) * stride;
                pixels[off..off + stride].as_chunks::<C>().0
            });
            for x in (0..width).step_by(16) {
                let mut chroma = [[[0; 8]; 8]; 2];
                for (by, rows) in rows.as_chunks::<8>().0.iter().enumerate() {
                    for bx in 0..2 {
                        // SAFETY: feature selection is inherited from the caller.
                        let [y, u, v] = unsafe { load_planes::<AVX2, C>(rows, x + bx * 8, width) };
                        #[cfg(target_arch = "x86_64")]
                        if let Some(q) = &vectors {
                            // SAFETY: vectors is only set in the AVX2 specialization.
                            let (coeff, mask) = unsafe { x86::transform(y, &q[0]) };
                            writer.block_masked(coeff, mask, &mut prev[0], true);
                        } else {
                            writer.block(transform(y, &divisors[0]), &mut prev[0], true);
                        }
                        #[cfg(not(target_arch = "x86_64"))]
                        writer.block(transform(y, &divisors[0]), &mut prev[0], true);
                        for (src, dst) in [u, v].into_iter().zip(&mut chroma) {
                            for (row, &[a, b]) in src.as_chunks::<2>().0.iter().enumerate() {
                                for (col, (&[p, q], &[r, s])) in a
                                    .as_chunks::<2>()
                                    .0
                                    .iter()
                                    .zip(b.as_chunks::<2>().0)
                                    .enumerate()
                                {
                                    dst[by * 4 + row][bx * 4 + col] = (p + q + r + s + 2) >> 2;
                                }
                            }
                        }
                    }
                }
                for (plane, dc) in chroma.into_iter().zip(&mut prev[1..]) {
                    #[cfg(target_arch = "x86_64")]
                    if let Some(q) = &vectors {
                        // SAFETY: vectors is only set in the AVX2 specialization.
                        let (coeff, mask) = unsafe { x86::transform(plane, &q[1]) };
                        writer.block_masked(coeff, mask, dc, false);
                        continue;
                    }
                    writer.block(transform(plane, &divisors[1]), dc, false);
                }
            }
        }
        return;
    }
    for y in (0..height).step_by(8) {
        let rows: [&[[u8; C]]; 8] = std::array::from_fn(|i| {
            let off = (y + i).min(height - 1) * stride;
            pixels[off..off + stride].as_chunks::<C>().0
        });
        for x in (0..width).step_by(8) {
            // SAFETY: feature selection is inherited from the caller.
            let planes = unsafe { load_planes::<AVX2, C>(&rows, x, width) };
            for (i, (plane, dc)) in planes.into_iter().zip(&mut prev).enumerate() {
                let idx = usize::from(i != 0);
                #[cfg(target_arch = "x86_64")]
                if let Some(q) = &vectors {
                    // SAFETY: vectors is only set in the AVX2 specialization.
                    let (coeff, mask) = unsafe { x86::transform(plane, &q[idx]) };
                    writer.block_masked(coeff, mask, dc, i == 0);
                    continue;
                }
                writer.block(transform(plane, &divisors[idx]), dc, i == 0);
            }
        }
    }
}

#[inline(always)]
unsafe fn load_planes<const AVX2: bool, const C: usize>(
    rows: &[&[[u8; C]]; 8],
    x: usize,
    width: usize,
) -> [[[i32; 8]; 8]; 3] {
    let mut planes = [[[0; 8]; 8]; 3];
    for (i, row) in rows.iter().enumerate() {
        let pixels = if let Some(inside) = row.get(x..).and_then(|p| p.first_chunk::<8>()) {
            *inside
        } else {
            std::array::from_fn(|j| row[(x + j).min(width - 1)])
        };
        #[cfg(target_arch = "x86_64")]
        if AVX2 {
            // SAFETY: the caller guarantees AVX2 for this specialization.
            unsafe { x86::fill_row(pixels, &mut planes, i) };
            continue;
        }
        fill_row(pixels, &mut planes, i);
    }
    planes
}

#[inline]
fn fill_row<const C: usize>(pixels: [[u8; C]; 8], planes: &mut [[[i32; 8]; 8]; 3], row: usize) {
    for (x, p) in pixels.into_iter().enumerate() {
        let [r, g, b] = [p[0], p[1], p[2]].map(i32::from);
        planes[0][row][x] = ((19595 * r + 38469 * g + 7471 * b + 32767) >> 16) - 128;
        planes[1][row][x] = (32768 * b - 11059 * r - 21709 * g + 32767) >> 16;
        planes[2][row][x] = (32768 * r - 27439 * g - 5329 * b + 32767) >> 16;
    }
}

fn quant_table(base: [u8; 64], quality: u8) -> [u8; 64] {
    let q = u32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    base.map(|v| ((u32::from(v) * scale + 50) / 100).clamp(1, 255) as u8)
}

#[derive(Clone, Copy)]
struct Divisor {
    half: u32,
    recip: u32,
}

impl Divisor {
    fn new(q: u8) -> Self {
        let q = u32::from(q);
        Self {
            half: q / 2,
            recip: (1u32 << 20).div_ceil(q),
        }
    }

    #[inline]
    fn apply(self, scaled: i32) -> i16 {
        // After removing the DCT's 8x scale, coefficients have magnitude
        // at most 1024. The Q20 reciprocal exactly divides the adjusted
        // magnitude: its error is < (1024 + 127)/2^20, less than 1/q.
        let value = scaled / 8;
        let mag = (((value.unsigned_abs() + self.half) * self.recip) >> 20) as i16;
        if value < 0 { -mag } else { mag }
    }
}

// Q13 constants reproduce the reference encoder's rounded cosine factors.
// These are the four odd-frequency rows of the length-8 DCT after reflecting
// the input and taking the differences of the four symmetric pixel pairs.
const ODD: [[i32; 4]; 4] = [
    [11363, 9633, 6437, 2260],
    [9633, -2259, -11362, -6436],
    [6437, -11362, 2261, 9633],
    [2260, -6436, 9633, -11363],
];

// A length-8 DCT split by even/odd symmetry. The two passes scale by 8.
#[inline(always)]
fn line<const FIRST: bool>(p: [i32; 8]) -> [i32; 8] {
    let a = p[0] + p[7];
    let b = p[1] + p[6];
    let c = p[2] + p[5];
    let d = p[3] + p[4];
    let e = p[0] - p[7];
    let f = p[1] - p[6];
    let g = p[2] - p[5];
    let h = p[3] - p[4];
    let even = |x: i32| if FIRST { x << 2 } else { (x + 2) >> 2 };
    let cosine = |x: i32| {
        if FIRST {
            (x + 1024) >> 11
        } else {
            (x + 16384) >> 15
        }
    };
    // Preserve the reference encoder's asymmetric second-pass rounding for
    // the odd frequencies, before dropping the overall 8x scale.
    let odd = |[w0, w1, w2, w3]: [i32; 4]| {
        let x = w0 * e + w1 * f + w2 * g + w3 * h;
        (x + 1024) >> (if FIRST { 11 } else { 15 })
    };
    [
        even(a + b + c + d),
        odd(ODD[0]),
        cosine(10703 * (a - d) + 4433 * (b - c)),
        odd(ODD[1]),
        even(a - b - c + d),
        odd(ODD[2]),
        cosine(4433 * (a - d) - 10704 * (b - c)),
        odd(ODD[3]),
    ]
}

fn transform(plane: [[i32; 8]; 8], q: &[Divisor; 64]) -> [i16; 64] {
    let rows = plane.map(line::<true>);
    let mut coefficients = [0; 64];
    for j in 0..8 {
        let col = line::<false>(rows.map(|row| row[j]));
        for (i, v) in col.into_iter().enumerate() {
            coefficients[i * 8 + j] = q[i * 8 + j].apply(v);
        }
    }
    coefficients
}

fn write_huffman(writer: &mut Writer, id: u8, counts: &[u8; 16], symbols: &[u8]) {
    let mut data = [0; 17 + 162];
    data[0] = id;
    data[1..17].copy_from_slice(counts);
    data[17..17 + symbols.len()].copy_from_slice(symbols);
    writer.segment(0xc4, &data[..17 + symbols.len()]);
}

#[test]
fn full_chroma_and_partial_blocks_match_reference() {
    use image::{Rgb, codecs::jpeg::JpegEncoder};
    let pixels = RgbImage::from_fn(63, 45, |x, y| {
        let n = x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0xdf6e_f2e9);
        Rgb([n as u8, (n >> 12) as u8, (n >> 24) as u8])
    });
    for q in [0, 25, 50, 84, 100, 255] {
        let mut reference = Vec::new();
        JpegEncoder::new_with_quality(&mut reference, q)
            .encode_image(&pixels)
            .unwrap();
        let fast = encode(&pixels, q).unwrap();
        assert!(fast == reference, "JPEG bytes differ at q={q}");
        let rgba = image::RgbaImage::from_fn(63, 45, |x, y| {
            let [r, g, b] = pixels[(x, y)].0;
            image::Rgba([r, g, b, (x ^ y) as u8])
        });
        assert!(
            encode_rgba(&rgba, q).unwrap() == reference,
            "RGBA encoding differs at q={q}"
        );
    }
}

struct Writer {
    out: Vec<u8>,
    bits: u64,
    count: u32,
}

impl Writer {
    fn segment(&mut self, marker: u8, payload: &[u8]) {
        self.out.extend([0xff, marker]);
        self.out.extend(((payload.len() + 2) as u16).to_be_bytes());
        self.out.extend_from_slice(payload);
    }

    #[inline]
    fn put(&mut self, bits: u32, len: u32) {
        // At most 16 Huffman bits plus 11 amplitude bits are appended to
        // at most 31 pending bits, so a single 32-bit flush is sufficient.
        self.bits = (self.bits << len) | u64::from(bits);
        self.count += len;
        if self.count >= 32 {
            self.count -= 32;
            let word = (self.bits >> self.count) as u32;
            let inverted = !word;
            // Most words have no bytes that need JPEG byte stuffing.
            if inverted.wrapping_sub(0x0101_0101) & !inverted & 0x8080_8080 == 0 {
                self.out.extend_from_slice(&word.to_be_bytes());
            } else {
                for b in word.to_be_bytes() {
                    self.stuff(b);
                }
            }
        }
    }

    fn stuff(&mut self, b: u8) {
        self.out.push(b);
        if b == 0xff {
            self.out.push(0);
        }
    }

    fn finish(&mut self) {
        let padding = (8 - self.count % 8) % 8;
        if padding != 0 {
            self.put((1 << padding) - 1, padding);
        }
        while self.count != 0 {
            self.count -= 8;
            self.stuff((self.bits >> self.count) as u8);
        }
    }

    #[inline]
    fn symbol(&mut self, tables: &[Code; 256], run: usize, value: i32) {
        let size = 32 - value.unsigned_abs().leading_zeros();
        let bits = ((value - i32::from(value < 0)) as u32) & ((1 << size) - 1);
        let code = tables[run * 16 + size as usize];
        self.put(
            (u32::from(code.bits) << size) | bits,
            u32::from(code.len) + size,
        );
    }

    #[cfg(target_arch = "x86_64")]
    fn block_masked(&mut self, coeff: [i16; 64], mut natural: u64, prev: &mut i32, luma: bool) {
        natural &= !1;
        if natural.count_ones() > 15 {
            return self.block(coeff, prev, luma);
        }
        let ac = self.block_dc(coeff[0], prev, luma);
        const INVERSE: [usize; 64] = {
            let mut inverse = [0; 64];
            let mut i = 0;
            while i < 64 {
                inverse[ZIGZAG[i]] = i;
                i += 1;
            }
            inverse
        };
        let mut zigzag = 0u64;
        while natural != 0 {
            zigzag |= 1u64 << INVERSE[natural.trailing_zeros() as usize];
            natural &= natural - 1;
        }
        let mut last = 0;
        while zigzag != 0 {
            let i = zigzag.trailing_zeros() as usize;
            let mut run = i - last - 1;
            while run >= 16 {
                self.symbol(ac, 15, 0);
                run -= 16;
            }
            self.symbol(ac, run, i32::from(coeff[ZIGZAG[i]]));
            last = i;
            zigzag &= zigzag - 1;
        }
        if last != 63 {
            self.symbol(ac, 0, 0);
        }
    }

    fn block_dc(&mut self, coeff: i16, prev: &mut i32, luma: bool) -> &'static [Code; 256] {
        let (dc, ac) = if luma {
            (&DC_LUMA, &AC_LUMA)
        } else {
            (&DC_CHROMA, &AC_CHROMA)
        };
        let next = i32::from(coeff);
        self.symbol(dc, 0, next - *prev);
        *prev = next;
        ac
    }

    fn block(&mut self, coeff: [i16; 64], prev: &mut i32, luma: bool) {
        let ac = self.block_dc(coeff[0], prev, luma);
        let mut run = 0;
        for &i in &ZIGZAG[1..] {
            let value = coeff[i];
            if value == 0 {
                run += 1;
                continue;
            }
            while run >= 16 {
                self.symbol(ac, 15, 0);
                run -= 16;
            }
            self.symbol(ac, run, i32::from(value));
            run = 0;
        }
        if run != 0 {
            self.symbol(ac, 0, 0);
        }
    }
}
