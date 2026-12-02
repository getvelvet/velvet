//! Streaming decode for single-scan, 4:4:4 baseline JFIF artwork. The full decoder owns
//! every format outside this subset, including metadata and recoverable errors.

use image::{DynamicImage, imageops::FilterType};

use crate::{
    ArtworkVariant, BACKDROP_PORTRAIT_MAX_ASPECT, BackdropLayout, MAX_ARTWORK_ALLOC,
    MAX_ARTWORK_DIMENSION, resample::RgbStream,
};
#[cfg(test)]
use image::RgbImage;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
const LOOK: u32 = 10;

// The packed entry holds length in the low five bits. Ordinary symbols
// contain (run, magnitude category) above that. If a whole nonzero AC
// coefficient fits, bit 5 is set and the signed value and run are in the
// upper bits, so the common case needs only one lookup and one shift.
struct Huffman {
    fast: [i32; 1 << LOOK],
    end: [u32; 16],
    base: [i32; 16],
    symbols: [u8; 256],
}

impl Huffman {
    fn parse(input: &[u8], ac: bool) -> Option<(Self, &[u8])> {
        let (counts, rest) = input.split_first_chunk::<16>()?;
        let count = counts.iter().map(|&n| n as usize).sum::<usize>();
        if count == 0 || count > 256 {
            return None;
        }
        let (values, rest) = rest.split_at_checked(count)?;
        let mut table = Self {
            fast: [0; 1 << LOOK],
            end: [0; 16],
            base: [0; 16],
            symbols: [0; 256],
        };
        table.symbols[..count].copy_from_slice(values);
        let (mut code, mut pos) = (0u32, 0usize);
        for (i, &n) in counts.iter().enumerate() {
            let len = i as u32 + 1;
            let end = code + u32::from(n);
            if end >= 1 << len {
                // All-ones codes are reserved for padding.
                return None;
            }
            table.end[i] = end;
            table.base[i] = pos as i32 - code as i32;
            for &sym in &values[pos..pos + n as usize] {
                let size = u32::from(sym & 15);
                if (!ac && sym > 11)
                    || (ac && (size > 10 || (size == 0 && sym != 0 && sym != 0xf0)))
                {
                    return None;
                }
                if len <= LOOK {
                    let suffix = LOOK - len;
                    let entries =
                        &mut table.fast[(code << suffix) as usize..((code + 1) << suffix) as usize];
                    if ac && size != 0 && size <= suffix {
                        for (magnitude, entries) in
                            entries.chunks_exact_mut(1 << (suffix - size)).enumerate()
                        {
                            let value = extend(magnitude as u32, size);
                            entries.fill(
                                ((value << 4 | i32::from(sym >> 4)) << 6)
                                    | 32
                                    | (len + size) as i32,
                            );
                        }
                    } else {
                        entries.fill((i32::from(sym) << 6) | len as i32);
                    }
                }
                code += 1;
            }
            pos += n as usize;
            code <<= 1;
        }
        Some((table, rest))
    }

    #[inline]
    fn read(&self, bits: &mut Bits<'_>) -> Option<i32> {
        if bits.n < 16 {
            bits.refill();
        }
        let entry = self.fast[bits.peek(LOOK) as usize];
        let len = entry as u32 & 31;
        if len != 0 && len <= bits.n {
            bits.drop(len);
            return Some(entry);
        }
        self.read_slow(bits)
    }

    #[cold]
    fn read_slow(&self, bits: &mut Bits<'_>) -> Option<i32> {
        for len in LOOK + 1..=bits.n.min(16) {
            let code = bits.peek(len);
            let i = len as usize - 1;
            if code >= self.end[i - 1] << 1 && code < self.end[i] {
                let sym = *self.symbols.get((code as i32 + self.base[i]) as usize)?;
                bits.drop(len);
                return Some(i32::from(sym) << 6);
            }
        }
        // The lookup can include zero padding at EOI. A combined entry may
        // require more bits than remain, in which case the scan is truncated.
        None
    }
}

#[inline]
fn extend(raw: u32, n: u32) -> i32 {
    if n != 0 && raw < (1 << (n - 1)) {
        raw as i32 + 1 - (1 << n)
    } else {
        raw as i32
    }
}

struct Bits<'a> {
    data: &'a [u8],
    word: u64,
    n: u32,
}

impl Bits<'_> {
    #[inline]
    fn refill(&mut self) {
        if let Some(bytes) = self.data.first_chunk::<8>() {
            let word = u64::from_be_bytes(*bytes);
            let inv = !word;
            // If none of the first six bytes is FF, append all six at once.
            // The low two bytes can only cause a conservative false positive.
            if ((inv.wrapping_sub(0x0101_0101_0101_0101) & !inv) & 0x8080_8080_8080_0000) == 0 {
                self.word |= (word & !0xffff) >> self.n;
                self.n += 48;
                self.data = &self.data[6..];
                return;
            }
        }
        self.refill_stuffed();
    }

    #[cold]
    fn refill_stuffed(&mut self) {
        while self.n < 56 {
            match self.data {
                [0xff, 0, rest @ ..] => {
                    self.data = rest;
                    self.word |= 255u64 << (56 - self.n);
                }
                [0xff, ..] | [] => break,
                [b, rest @ ..] => {
                    self.data = rest;
                    self.word |= u64::from(*b) << (56 - self.n);
                }
            }
            self.n += 8;
        }
    }

    #[inline]
    fn peek(&self, n: u32) -> u32 {
        (self.word >> (64 - n)) as u32
    }

    #[inline]
    fn drop(&mut self, n: u32) {
        self.word <<= n;
        self.n -= n;
    }

    #[inline]
    fn signed(&mut self, n: u32) -> Option<i32> {
        if n == 0 {
            return Some(0);
        }
        if self.n < n {
            self.refill();
            if self.n < n {
                return None;
            }
        }
        let value = extend(self.peek(n), n);
        self.drop(n);
        Some(value)
    }

    fn at_eoi(&self) -> bool {
        self.n <= 7
            && (self.n == 0 || self.peek(self.n) == (1 << self.n) - 1)
            && self.data.starts_with(&[0xff, 0xd9])
    }
}

#[derive(Clone, Copy)]
struct Component {
    table: usize,
    dc: usize,
    ac: usize,
}

struct Scan<'a> {
    size: (u32, u32),
    components: [Component; 3],
    quant: [Option<[u8; 64]>; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    data: &'a [u8],
}

impl<'a> Scan<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let mut input = bytes.strip_prefix(&[0xff, 0xd8])?;
        let mut scan = Self {
            size: (0, 0),
            components: [Component {
                table: 0,
                dc: 0,
                ac: 0,
            }; 3],
            quant: [None; 4],
            dc: std::array::from_fn(|_| None),
            ac: std::array::from_fn(|_| None),
            data: &[],
        };
        let mut jfif = false;
        loop {
            input = input.strip_prefix(&[0xff])?;
            while let Some(rest) = input.strip_prefix(&[0xff]) {
                input = rest;
            }
            let (&marker, rest) = input.split_first()?;
            let (len, rest) = rest.split_first_chunk::<2>()?;
            let (mut part, rest) =
                rest.split_at_checked(usize::from(u16::from_be_bytes(*len)).checked_sub(2)?)?;
            input = rest;
            match marker {
                0xe0 if part.starts_with(b"JFIF\0") && part.len() >= 14 => jfif = true,
                0xfe => (),
                0xc0 if scan.size == (0, 0) => {
                    let &[
                        8,
                        h1,
                        h2,
                        w1,
                        w2,
                        3,
                        1,
                        y_sampling,
                        q0,
                        2,
                        0x11,
                        q1,
                        3,
                        0x11,
                        q2,
                    ] = part
                    else {
                        return None;
                    };
                    if y_sampling != 0x11 {
                        return None;
                    }
                    let w = u32::from(u16::from_be_bytes([w1, w2]));
                    let h = u32::from(u16::from_be_bytes([h1, h2]));
                    if w == 0
                        || h == 0
                        || w > MAX_ARTWORK_DIMENSION
                        || h > MAX_ARTWORK_DIMENSION
                        || u64::from(w) * u64::from(h) * 3 > MAX_ARTWORK_ALLOC
                    {
                        return None;
                    }
                    scan.size = (w, h);
                    for (component, q) in scan.components.iter_mut().zip([q0, q1, q2]) {
                        component.table = usize::from(q);
                    }
                }
                0xdb => {
                    while let Some((&id, rest)) = part.split_first() {
                        let (q, tail) = rest.split_first_chunk::<64>()?;
                        if q.contains(&0) {
                            return None;
                        }
                        *scan.quant.get_mut(usize::from(id))? = Some(*q);
                        part = tail;
                    }
                }
                0xc4 => {
                    while let Some((&id, rest)) = part.split_first() {
                        let (tables, ac) = match id >> 4 {
                            0 => (&mut scan.dc, false),
                            1 => (&mut scan.ac, true),
                            _ => return None,
                        };
                        let (table, tail) = Huffman::parse(rest, ac)?;
                        *tables.get_mut(usize::from(id & 15))? = Some(table);
                        part = tail;
                    }
                }
                0xda if jfif && scan.size != (0, 0) => {
                    let &[3, 1, t0, 2, t1, 3, t2, 0, 63, 0] = part else {
                        return None;
                    };
                    for (c, id) in scan.components.iter_mut().zip([t0, t1, t2]) {
                        c.dc = usize::from(id >> 4);
                        c.ac = usize::from(id & 15);
                        scan.quant.get(c.table)?.as_ref()?;
                        scan.dc.get(c.dc)?.as_ref()?;
                        scan.ac.get(c.ac)?.as_ref()?;
                    }
                    scan.data = input;
                    return Some(scan);
                }
                _ => return None,
            }
        }
    }

    fn decode(&self, mut row_out: impl FnMut(&[u8])) -> Option<()> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let mut strip = vec![0; w * 3];
        let stride = w.next_multiple_of(8);
        let mut channels: [_; 3] = std::array::from_fn(|_| vec![0u8; stride * 8]);
        let mut bits = Bits {
            data: self.data,
            n: 0,
            word: 0,
        };
        let mut dc = [0; 3];
        let tables = self.components.map(|c| {
            (
                self.dc[c.dc].as_ref().unwrap(),
                self.ac[c.ac].as_ref().unwrap(),
                self.quant[c.table].as_ref().unwrap(),
            )
        });
        let mut block = [[0u8; 64]; 3];
        let (kernel, color): (Idct, Color) = (idct_portable, rgb_strip);
        #[cfg(target_arch = "x86_64")]
        let (kernel, color): (Idct, Color) = if std::arch::is_x86_feature_detected!("avx2") {
            (x86::idct, x86::rgb_strip)
        } else {
            (kernel, color)
        };
        for yy in (0..h).step_by(8) {
            for xx in (0..w).step_by(8) {
                for i in 0..3 {
                    decode_block(tables[i], &mut bits, &mut dc[i], &mut block[i], kernel)?;
                    for (dest, src) in channels[i]
                        .chunks_exact_mut(stride)
                        .zip(block[i].as_chunks::<8>().0)
                    {
                        dest[xx..xx + 8].copy_from_slice(src);
                    }
                }
            }
            for y in 0..(h - yy).min(8) {
                let [luma, cb, cr] = channels.each_ref().map(|v| &v[y * stride..y * stride + w]);
                // SAFETY: AVX2 was detected before selecting that kernel.
                unsafe { color(&mut strip, luma, cb, cr) };
                row_out(&strip);
            }
        }
        bits.at_eoi().then_some(())
    }
}

#[inline]
fn rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let y = i32::from(y);
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    [
        (y + ((22970 * cr + 8191) >> 14)).clamp(0, 255) as u8,
        (y + ((-5638 * cb - 11700 * cr + 8191) >> 14)).clamp(0, 255) as u8,
        (y + ((29032 * cb + 8191) >> 14)).clamp(0, 255) as u8,
    ]
}

fn rgb_strip(dst: &mut [u8], y: &[u8], cb: &[u8], cr: &[u8]) {
    for (out, ((&y, &cb), &cr)) in dst
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(y.iter().zip(cb).zip(cr))
    {
        *out = rgb(y, cb, cr);
    }
}

type Tables<'a> = (&'a Huffman, &'a Huffman, &'a [u8; 64]);
type Idct = unsafe fn(&[i16; 64], &mut [u8; 64]);
type Color = unsafe fn(&mut [u8], &[u8], &[u8], &[u8]);

fn decode_block(
    (dc_table, ac, quant): Tables<'_>,
    bits: &mut Bits<'_>,
    dc: &mut i32,
    out: &mut [u8; 64],
    idct: Idct,
) -> Option<()> {
    let category = (dc_table.read(bits)? >> 6) as u32;
    *dc += bits.signed(category)?;
    let mut coeff = [0; 64];
    let base = *dc * i32::from(quant[0]);
    if !(-1024..=1024).contains(&base) {
        return None;
    }
    coeff[0] = base as i16;
    let mut pos = 1;
    let mut nonzero = false;
    while pos < 64 {
        let entry = ac.read(bits)?;
        let (run, value) = if entry & 32 != 0 {
            (((entry >> 6) & 15) as usize, entry >> 10)
        } else {
            let sym = entry >> 6;
            if sym == 0 {
                break;
            }
            if sym == 0xf0 {
                pos += 16;
                if pos > 64 {
                    return None;
                }
                continue;
            }
            ((sym >> 4) as usize, bits.signed((sym & 15) as u32)?)
        };
        pos += run;
        let &i = ZIGZAG.get(pos)?;
        let value = value * i32::from(quant[pos]);
        if !(-1024..=1024).contains(&value) {
            return None;
        }
        coeff[i] = value as i16;
        nonzero = true;
        pos += 1;
    }
    if nonzero {
        // SAFETY: the SIMD kernel is selected only on supported CPUs. The
        // coefficient limits keep both passes within signed 32-bit range.
        unsafe { idct(&coeff, out) };
    } else {
        out.fill((128 + ((base + 4) >> 3)).clamp(0, 255) as u8);
    }
    Some(())
}

// Fixed-point Loeffler inverse DCT. Constants and rounding stages match
// zune-jpeg 0.5's reference decoder (MIT OR Apache-2.0 OR Zlib).
macro_rules! butterfly {
    ([$a:ident, $b:ident, $c:ident, $d:ident, $e:ident, $f:ident, $g:ident, $h:ident], $bias:expr) => {{
        let even0 = ($a + $e) * 4096;
        let even1 = ($a - $e) * 4096;
        let center = ($c + $g) * 2217;
        let even2 = center + $c * 3135;
        let even3 = center - $g * 7567;
        let x0 = (even0 + even2) + $bias;
        let x1 = (even1 + even3) + $bias;
        let x2 = (even1 - even3) + $bias;
        let x3 = (even0 - even2) + $bias;
        let bd = $b + $f;
        let ac = $d + $h;
        let mid = (bd + ac) * 4816;
        let s = mid - ($b + $h) * 3685;
        let t = mid - ($d + $f) * 10497;
        let u = ac * 8034;
        let v = bd * 1597;
        let y0 = $b * 6149 + s - v;
        let y1 = $d * 12586 + t - u;
        let y2 = $f * 8410 + t - v;
        let y3 = $h * 1223 + s - u;
        [
            x0 + y0,
            x1 + y1,
            x2 + y2,
            x3 + y3,
            x3 - y3,
            x2 - y2,
            x1 - y1,
            x0 - y0,
        ]
    }};
}

const FINAL_BIAS: i32 = 512 + 65536 + (128 << 17);

// Expanded even/odd contributions to the four symmetric output pairs.
#[cfg(target_arch = "x86_64")]
const BASIS: [[i16; 8]; 4] = [
    [4096, 5683, 5352, 4816, 4096, 3219, 2217, 1131],
    [4096, 4816, 2217, -1129, -4096, -5681, -5350, -3218],
    [4096, 3219, -2217, -5681, -4096, 1132, 5350, 4816],
    [4096, 1131, -5352, -3218, 4096, 4816, -2217, -5680],
];

fn idct_portable(coeff: &[i16; 64], out: &mut [u8; 64]) {
    let mut tmp = [[0; 8]; 8];
    for x in 0..8 {
        let [a, b, c, d, e, f, g, h] = std::array::from_fn(|y| i32::from(coeff[y * 8 + x]));
        for (row, value) in tmp
            .iter_mut()
            .zip(butterfly!([a, b, c, d, e, f, g, h], 512))
        {
            row[x] = value >> 10;
        }
    }
    for (out, [a, b, c, d, e, f, g, h]) in out.as_chunks_mut::<8>().0.iter_mut().zip(tmp) {
        *out =
            butterfly!([a, b, c, d, e, f, g, h], FINAL_BIAS).map(|v| (v >> 17).clamp(0, 255) as u8);
    }
}

#[cfg(target_arch = "x86_64")]
mod x86;

pub(crate) fn pre_size(bytes: &[u8], variant: ArtworkVariant) -> Option<DynamicImage> {
    if !variant.is_opaque() || !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return None;
    }
    let scan = Scan::parse(bytes)?;
    let (w, h) = scan.size;
    let (tw, th) = variant.target_size();
    let aspect = w as f32 / h as f32;
    if variant == ArtworkVariant::Backdrop
        && let Some(layout) = BackdropLayout::new(aspect, (tw, th))
    {
        let (fw, fh) = layout.foreground;
        let size = layout.ambient_source();
        let mut fg = RgbStream::new(
            scan.size,
            (fw, fh),
            (0, 0, fw, fh.min(th)),
            FilterType::Lanczos3,
        );
        let mut ambient = RgbStream::new(
            scan.size,
            size,
            (0, 0, size.0, size.1),
            FilterType::Triangle,
        );
        scan.decode(|row| {
            fg.push(row);
            ambient.push(row);
        })?;
        return Some(layout.compose(&fg.finish(), &ambient.finish()));
    }
    if variant == ArtworkVariant::Landscape && aspect < BACKDROP_PORTRAIT_MAX_ASPECT {
        return None;
    }
    let scaled = crate::resample::fill_size(scan.size, (tw, th))?;
    if scan.size == scaled {
        return None;
    }
    let clip = ((scaled.0 - tw) / 2, (scaled.1 - th) / 2, tw, th);
    let mut stream = RgbStream::new(scan.size, scaled, clip, FilterType::Lanczos3);
    scan.decode(|row| stream.push(row))?;
    Some(DynamicImage::ImageRgb8(stream.finish()))
}

#[test]
fn exact_jpeg_stream_matches_full_decode_and_handles_truncation() {
    // Non-MCU-aligned source dimensions exercise padded edge blocks. Produce
    // high and low JPEG entropy, including DC-only blocks and long codes.
    for quality in [17, 84, 100] {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(501, 741, |x, y| {
            let n = (x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b)).rotate_left(y % 24);
            image::Rgb(if x < 64 {
                [33, 31, 29]
            } else {
                [n as u8, (n >> 8) as u8, (n >> 16) as u8]
            })
        }));
        let bytes = crate::encode_jpeg(&img, quality).unwrap();
        let variant = ArtworkVariant::Poster;
        let expected = crate::pre_size(&crate::decode_limited(&bytes).unwrap(), variant);
        let actual = pre_size(&bytes, variant).expect("ordinary JFIF should use streaming decode");
        assert_eq!(actual.as_bytes(), expected.as_bytes());
        assert!(pre_size(&bytes[..bytes.len() - 1], variant).is_none());
    }
}

#[test]
fn jpeg_stream_preserves_composed_backdrop_pixels() {
    for (w, h) in [(715, 140), (353, 717)] {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, y| {
            let n = (x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b)).rotate_left(y % 24);
            image::Rgb([n as u8, (n >> 8) as u8, (n >> 16) as u8])
        }));
        let variant = ArtworkVariant::Backdrop;
        let bytes = crate::encode_jpeg(&img, 84).unwrap();
        let expected = crate::pre_size(&crate::decode_limited(&bytes).unwrap(), variant);
        assert_eq!(pre_size(&bytes, variant).unwrap(), expected);
    }
}
