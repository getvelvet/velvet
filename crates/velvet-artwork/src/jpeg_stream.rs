//! Streaming decode for interleaved YCbCr JPEG artwork. Unsupported metadata,
//! sampling, and recoverable errors go to the general decoder.

use std::{borrow::Cow, cell::RefCell, collections::VecDeque, rc::Rc};

use image::{DynamicImage, imageops::FilterType};

use crate::{
    ArtworkVariant, BACKDROP_PORTRAIT_MAX_ASPECT, BackdropLayout, LANDSCAPE_PORTRAIT_TOP_BIAS,
    MAX_ARTWORK_ALLOC, MAX_ARTWORK_DIMENSION, resample::RgbStream,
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
// contain (run, magnitude category) above that. If a whole nonzero
// coefficient fits, bit 5 is set and the signed value and run are in the
// upper bits, so the common case needs only one lookup and one shift.
struct Huffman {
    fast: [i32; 1 << LOOK],
    long: Vec<i32>,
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
            long: Vec::new(),
        };
        let (mut code, mut pos) = (0u32, 0usize);
        for (i, &n) in counts.iter().enumerate() {
            let len = i as u32 + 1;
            let end = code + u32::from(n);
            if end >= 1 << len {
                // All-ones codes are reserved for padding.
                return None;
            }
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
                    if size != 0 && size <= suffix {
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
                } else {
                    const STRIDE: usize = 1 << (16 - LOOK);
                    let prefix = &mut table.fast[(code >> (len - LOOK)) as usize];
                    if *prefix == 0 {
                        let base = table.long.len();
                        table.long.resize(base + STRIDE, 0);
                        *prefix = ((base + STRIDE) as i32) << 6;
                    }
                    let suffix = 16 - len;
                    let base = (*prefix >> 6) as usize - STRIDE;
                    let slot = base + (((code << suffix) as usize) & (STRIDE - 1));
                    table.long[slot..slot + (1 << suffix)].fill((i32::from(sym) << 6) | len as i32);
                }
                code += 1;
            }
            pos += n as usize;
            code <<= 1;
        }
        Some((table, rest))
    }

    #[inline]
    fn read_dc(&self, bits: &mut Bits<'_>) -> Option<i32> {
        let entry = self.read(bits)?;
        if entry & 32 != 0 {
            Some(entry >> 10)
        } else {
            bits.signed((entry >> 6) as u32)
        }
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
        if len != 0 || entry == 0 {
            return None;
        }
        const STRIDE: usize = 1 << (16 - LOOK);
        let slot = ((entry >> 6) as usize - STRIDE) + (bits.peek(16) as usize & (STRIDE - 1));
        let entry = self.long[slot];
        let len = entry as u32 & 31;
        if len == 0 || len > bits.n {
            return None;
        }
        bits.drop(len);
        Some(entry)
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

    fn marker(&mut self, expected: u8) -> Option<()> {
        if self.n > 7 || (self.n != 0 && self.peek(self.n) != (1 << self.n) - 1) {
            return None;
        }
        let (marker, tail) = marker(self.data)?;
        if marker != expected {
            return None;
        }
        self.data = tail;
        self.word = 0;
        self.n = 0;
        Some(())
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
    sampling: (usize, usize),
    restart: usize,
    progressive: bool,
    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        not(target_feature = "crt-static")
    ))]
    source: &'a [u8],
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
            sampling: (1, 1),
            restart: 0,
            progressive: false,
            #[cfg(all(
                target_os = "linux",
                target_env = "gnu",
                not(target_feature = "crt-static")
            ))]
            source: bytes,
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
        loop {
            let (marker, rest) = marker(input)?;
            let (len, rest) = rest.split_first_chunk::<2>()?;
            let (mut part, rest) =
                rest.split_at_checked(usize::from(u16::from_be_bytes(*len)).checked_sub(2)?)?;
            input = rest;
            match marker {
                0xe1 if part.starts_with(b"Exif\0\0") => exif_upright(&part[6..])?,
                0xee if part.starts_with(b"Adobe") && part.get(11) != Some(&1) => return None,
                0xe0..=0xef | 0xfe => (),
                0xdd => scan.restart = usize::from(u16::from_be_bytes(part.try_into().ok()?)),
                0xc0 | 0xc2 if scan.size == (0, 0) => {
                    scan.progressive = marker == 0xc2;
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
                    scan.sampling = match y_sampling {
                        0x11 => (1, 1),
                        0x21 => (2, 1),
                        0x12 => (1, 2),
                        0x22 => (2, 2),
                        _ => return None,
                    };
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
                0xdb if !part.is_empty() => {
                    while let Some((&id, rest)) = part.split_first() {
                        let (q, tail) = rest.split_first_chunk::<64>()?;
                        if q.contains(&0) {
                            return None;
                        }
                        *scan.quant.get_mut(usize::from(id))? = Some(*q);
                        part = tail;
                    }
                }
                0xc4 if !part.is_empty() => {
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
                0xda if scan.size != (0, 0) => {
                    scan.data = input;
                    if scan.progressive {
                        return Some(scan);
                    }
                    let &[3, 1, t0, 2, t1, 3, t2, 0, 63, 0] = part else {
                        return None;
                    };
                    for (c, id) in scan.components.iter_mut().zip([t0, t1, t2]) {
                        c.dc = usize::from(id >> 4);
                        c.ac = usize::from(id & 15);
                        // ITU T.81 Table B.3 restricts baseline (SOF0) scans to
                        // Huffman table selectors 0..=1.
                        if c.dc > 1 || c.ac > 1 {
                            return None;
                        }
                        scan.quant.get(c.table)?.as_ref()?;
                        scan.dc.get(c.dc)?.as_ref()?;
                        scan.ac.get(c.ac)?.as_ref()?;
                    }
                    return Some(scan);
                }
                _ => return None,
            }
        }
    }

    fn read_dc_blocks<const SAMPLE: bool>(
        &self,
        mut emit: impl FnMut(usize, [u8; 6]),
    ) -> Option<()> {
        if self.progressive {
            return None;
        }
        let (sx, sy) = self.sampling;
        let cols = (self.size.0 as usize).div_ceil(8 * sx);
        let rows = (self.size.1 as usize).div_ceil(8 * sy);
        let mut bits = Bits {
            data: self.data,
            n: 0,
            word: 0,
        };
        let mut restart = Restart::new(self.restart);
        let mut pred = [0; 3];
        let tables = self.components.map(|c| {
            (
                self.dc[c.dc].as_ref().unwrap(),
                self.ac[c.ac].as_ref().unwrap(),
                self.quant[c.table].as_ref().unwrap(),
            )
        });
        let skip = tables.map(|(dc, ac, q)| AcSkip::for_table(dc, ac, q));
        for mcu in 0..cols * rows {
            if restart.begin(&mut bits)? {
                pred = [0; 3];
            }
            let mut samples = [0; 6];
            let (y, chroma) = samples.split_at_mut(sx * sy);
            for sample in y {
                *sample =
                    read_dc_block::<SAMPLE>(tables[0], &skip[0].skip, &mut bits, &mut pred[0])?;
            }
            for (i, sample) in chroma[..2].iter_mut().enumerate() {
                *sample = read_dc_block::<SAMPLE>(
                    tables[i + 1],
                    &skip[i + 1].skip,
                    &mut bits,
                    &mut pred[i + 1],
                )?;
            }
            emit(mcu, samples);
        }
        bits.marker(0xd9)?;
        bits.data.is_empty().then_some(())
    }

    fn reduction(&self, (w, h): (u32, u32)) -> u32 {
        if self.sampling == (1, 1) {
            return 1;
        }
        // Use a half-size reconstruction for a single octave. For stronger
        // reduction we still integrate the full-resolution signal: ringing,
        // clipping, and subtle dominant-color shifts can compound when a
        // reduced block is filtered again at very small output footprints.
        let (sw, sh) = self.size;
        if sw.is_multiple_of(2)
            && sh.is_multiple_of(2)
            && sw / 2 >= w
            && sh / 2 >= h
            && (sw < 4 * w || sh < 4 * h)
        {
            2
        } else {
            1
        }
    }

    fn shapes(&self, reduction: u32) -> [(usize, usize); 3] {
        let n = 8 / reduction as usize;
        let (sx, sy) = self.sampling;
        let chroma = ((n * sx).min(8), (n * sy).min(8));
        [(n, n), chroma, chroma]
    }

    fn decode(&self, reduction: u32, mut row_out: impl FnMut(&[u8])) -> Option<()> {
        #[cfg(all(
            target_os = "linux",
            target_env = "gnu",
            not(target_feature = "crt-static")
        ))]
        if (self.progressive || self.sampling != (1, 1))
            && tail_metadata_safe(self.data, self.progressive)
        {
            if reduction != 1 {
                if let Some(rgb) = crate::turbojpeg::decode_rgb(self.source, self.size, reduction) {
                    let stride = (self.size.0 / reduction * 3) as usize;
                    for row in rgb.chunks_exact(stride) {
                        row_out(row);
                    }
                    return Some(());
                }
            } else if let Some(planes) =
                crate::turbojpeg::decode_planes(self.source, self.size, self.sampling)
            {
                let mut color = RowColor::new(self.size.0 as usize, planes.stride, self.sampling);
                let sy = self.sampling.1;
                for y in 0..self.size.1 as usize {
                    let cy = y / sy;
                    let fy = if sy == 1 {
                        cy
                    } else if y.is_multiple_of(2) {
                        cy.saturating_sub(1)
                    } else {
                        (cy + 1).min(planes.height[1] - 1)
                    };
                    color.row(&planes.data, &planes.data, y, fy, &mut row_out);
                }
                return Some(());
            }
        }
        if self.progressive {
            return None;
        }
        self.decode_baseline(reduction, &mut row_out)
    }

    fn decode_baseline(&self, reduction: u32, row_out: impl FnMut(&[u8])) -> Option<()> {
        let mut bits = Bits {
            data: self.data,
            n: 0,
            word: 0,
        };
        let mut dc = [0; 3];
        let mut restart = Restart::new(self.restart);
        let tables = self.components.map(|c| {
            (
                self.dc[c.dc].as_ref().unwrap(),
                self.ac[c.ac].as_ref().unwrap(),
                self.quant[c.table].as_ref().unwrap(),
            )
        });
        let shapes = self.shapes(reduction);
        let kernels = shapes.map(|(w, h)| scaled::select(w, h));
        let masks = shapes.map(|(w, h)| scaled::mask(w, h, &ZIGZAG));
        let mut block = [0; 64];
        let (sx, sy) = self.sampling;
        self.render(
            reduction,
            |i, bx, by, dst, stride| {
                if self.restart != 0
                    && i == 0
                    && bx.is_multiple_of(sx)
                    && by.is_multiple_of(sy)
                    && restart.begin(&mut bits)?
                {
                    dc = [0; 3];
                }
                decode_block(
                    tables[i], &mut bits, &mut dc[i], &mut block, kernels[i], masks[i],
                )?;
                copy_block(&block, dst, stride, shapes[i]);
                Some(())
            },
            row_out,
        )?;
        bits.marker(0xd9)
    }

    fn render(
        &self,
        reduction: u32,
        mut block: impl FnMut(usize, usize, usize, &mut [u8], usize) -> Option<()>,
        mut row_out: impl FnMut(&[u8]),
    ) -> Option<()> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let (sx, sy) = self.sampling;
        let cols = w.div_ceil(8 * sx);
        let rows = h.div_ceil(8 * sy);
        let shapes = self.shapes(reduction);
        let (w, h) = (w / reduction as usize, h / reduction as usize);
        let strides = [
            cols * sx * shapes[0].0,
            cols * shapes[1].0,
            cols * shapes[2].0,
        ];
        let heights = [sy * shapes[0].1, shapes[1].1, shapes[2].1];
        let mut strips = [(); 2].map(|_| [0, 1, 2].map(|i| vec![0; strides[i] * heights[i]]));
        let upsampling = if reduction == 1 {
            self.sampling
        } else {
            (1, 1)
        };
        let mut output = RowColor::new(w, strides, upsampling);
        let vy = upsampling.1;
        for my in 0..rows {
            for mx in 0..cols {
                for (i, (dst, stride)) in strips[1].iter_mut().zip(strides).enumerate() {
                    let (nx, ny) = if i == 0 { (sx, sy) } else { (1, 1) };
                    for by in my * ny..(my + 1) * ny {
                        for bx in mx * nx..(mx + 1) * nx {
                            block(
                                i,
                                bx,
                                by,
                                &mut dst[(by % ny) * shapes[i].1 * stride + bx * shapes[i].0..],
                                stride,
                            )?;
                        }
                    }
                }
            }
            let [prev, curr] = &strips;
            // Odd luma rows use the following chroma row. Defer the last
            // one of a strip until its neighbor has been decoded.
            if vy == 2 && my > 0 {
                output.row(prev, curr, heights[0] - 1, 0, &mut row_out);
            }
            let count = (h - my * heights[0]).min(heights[0]);
            let defer = usize::from(vy == 2 && my + 1 < rows);
            let chroma_rows = count.div_ceil(vy);
            for y in 0..count - defer {
                let near = y / vy;
                let far = if vy == 1 {
                    near
                } else if y.is_multiple_of(2) {
                    near.saturating_sub(1)
                } else {
                    (near + 1).min(chroma_rows - 1)
                };
                if vy == 2 && my > 0 && y == 0 {
                    output.row(curr, prev, y, heights[1] - 1, &mut row_out);
                } else {
                    output.row(curr, curr, y, far, &mut row_out);
                }
            }
            if vy == 2 {
                strips.swap(0, 1);
            }
        }
        Some(())
    }
}

fn copy_block(block: &[u8; 64], dst: &mut [u8], stride: usize, (bw, bh): (usize, usize)) {
    for (dest, src) in dst.chunks_mut(stride).zip(block[..bw * bh].chunks(bw)) {
        dest[..bw].copy_from_slice(src);
    }
}

fn marker(input: &[u8]) -> Option<(u8, &[u8])> {
    let mut input = input.strip_prefix(&[0xff])?;
    while let Some(rest) = input.strip_prefix(&[0xff]) {
        input = rest;
    }
    let (&id, rest) = input.split_first()?;
    Some((id, rest))
}

/// Preflight the remaining marker envelope so late metadata cannot bypass the
/// upright YCbCr restrictions, and a missing EOI cannot be silently repaired.
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    not(target_feature = "crt-static")
))]
fn tail_metadata_safe(mut input: &[u8], progressive: bool) -> bool {
    while let Some(pos) = crate::turbojpeg::find_marker(input) {
        let Some((id, rest)) = marker(&input[pos..]) else {
            return false;
        };
        match id {
            0xd9 => return true,
            0 | 0xd0..=0xd7 => input = rest,
            0xda | 0xc4 | 0xdd if progressive => {
                let Some(len) = rest.first_chunk::<2>() else {
                    return false;
                };
                let len = usize::from(u16::from_be_bytes(*len));
                if len < 2 {
                    return false;
                }
                let Some(tail) = rest.get(len..) else {
                    return false;
                };
                input = tail;
            }
            _ => return false,
        }
    }
    false
}

fn exif_upright(tiff: &[u8]) -> Option<()> {
    let little = match tiff.get(..4)? {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return None,
    };
    let u16 = |b| {
        if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let u32 = |b| {
        if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let offset = usize::try_from(u32(tiff.get(4..8)?.try_into().ok()?)).ok()?;
    let (count, entries) = tiff.get(offset..)?.split_first_chunk::<2>()?;
    for entry in entries
        .get(..usize::from(u16(*count)) * 12)?
        .as_chunks::<12>()
        .0
    {
        if u16(entry[..2].try_into().ok()?) == 0x112
            && (u16(entry[2..4].try_into().ok()?) != 3
                || u32(entry[4..8].try_into().ok()?) != 1
                || u16(entry[8..10].try_into().ok()?) != 1)
        {
            return None;
        }
    }
    Some(())
}

struct Restart {
    interval: usize,
    left: usize,
    next: u8,
}

impl Restart {
    fn new(interval: usize) -> Self {
        Self {
            interval,
            left: interval,
            next: 0xd0,
        }
    }

    #[inline]
    fn begin(&mut self, bits: &mut Bits<'_>) -> Option<bool> {
        if self.interval == 0 {
            return Some(false);
        }
        let reset = self.left == 0;
        if reset {
            bits.marker(self.next)?;
            self.next = 0xd0 | ((self.next + 1) & 7);
            self.left = self.interval;
        }
        self.left -= 1;
        Some(reset)
    }
}

fn kernels() -> (Idct, Color) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        return (x86::idct, x86::rgb_strip);
    }
    (idct_portable, rgb_strip)
}

struct RowColor {
    w: usize,
    strides: [usize; 3],
    sampling: (usize, usize),
    rgb: Vec<u8>,
    chroma: [Vec<u8>; 2],
    blend: Vec<u8>,
    kernel: Color,
    upsample: unsafe fn(&[u8], &mut [u8]),
}

impl RowColor {
    fn new(w: usize, strides: [usize; 3], sampling: (usize, usize)) -> Self {
        let upsample: unsafe fn(&[u8], &mut [u8]) = upsample_h;
        #[cfg(target_arch = "x86_64")]
        let upsample = if std::arch::is_x86_feature_detected!("avx2") {
            x86::upsample_h
        } else {
            upsample
        };
        Self {
            w,
            strides,
            sampling,
            rgb: vec![0; w * 3],
            chroma: [(); 2].map(|_| vec![0; strides[0]]),
            blend: vec![0; strides[1]],
            kernel: kernels().1,
            upsample,
        }
    }

    fn row(
        &mut self,
        near: &[Vec<u8>; 3],
        far: &[Vec<u8>; 3],
        y: usize,
        fy: usize,
        out: &mut impl FnMut(&[u8]),
    ) {
        let (sx, sy) = self.sampling;
        let row = |i: usize, y: usize| y * self.strides[i]..(y + 1) * self.strides[i];
        let [cb, cr] = if (sx, sy) == (1, 1) {
            [&near[1][row(1, y)], &near[2][row(2, y)]]
        } else {
            let cw = self.w.div_ceil(sx);
            for (i, dst) in (1..3).zip(&mut self.chroma) {
                let a = &near[i][row(i, y / sy)][..cw];
                let a = if sy == 2 {
                    let b = &far[i][row(i, fy)][..cw];
                    let blend = &mut self.blend[..cw];
                    for ((d, &a), &b) in blend.iter_mut().zip(a).zip(b) {
                        *d = triangle(a, b);
                    }
                    &*blend
                } else {
                    a
                };
                if sx == 2 {
                    // SAFETY: AVX2 was detected before selecting that kernel.
                    unsafe { (self.upsample)(a, &mut dst[..cw * 2]) };
                } else {
                    dst[..cw].copy_from_slice(a);
                }
            }
            self.chroma.each_ref().map(Vec::as_slice)
        };
        // SAFETY: AVX2 was detected before selecting that kernel.
        unsafe {
            (self.kernel)(
                &mut self.rgb,
                &near[0][row(0, y)][..self.w],
                &cb[..self.w],
                &cr[..self.w],
            )
        };
        out(&self.rgb);
    }
}

#[inline]
fn triangle(a: u8, b: u8) -> u8 {
    ((3 * u16::from(a) + u16::from(b) + 2) >> 2) as u8
}

fn upsample_h(input: &[u8], output: &mut [u8]) {
    if input.len() == 1 {
        output.fill(input[0]);
        return;
    }
    let (first, middle) = output.as_chunks_mut::<2>().0.split_first_mut().unwrap();
    *first = [input[0], triangle(input[0], input[1])];
    for (out, p) in middle.iter_mut().zip(input.windows(3)) {
        *out = [triangle(p[1], p[0]), triangle(p[1], p[2])];
    }
    let [a, b] = *input.last_chunk::<2>().unwrap();
    *middle.last_mut().unwrap() = [triangle(b, a), b];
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

// Several small coefficients often fit in one peek. Prevalidate their
// amplitudes against the largest quantizer so the common path moves only
// the bit cursor and the zigzag position. Large coefficients use the exact
// per-position validation below.
const SKIP_LOOK: u32 = 14;
const START_LOOK: u32 = 13;
struct AcSkip {
    next: Box<[u16; 1 << SKIP_LOOK]>,
    start: Box<[i32; 1 << START_LOOK]>,
}

struct SkipPlan {
    short_codes: [[i32; 1 << LOOK]; 2],
    limit: i32,
    skip: AcSkip,
}

impl AcSkip {
    fn for_table(dc: &Huffman, ac: &Huffman, quant: &[u8; 64]) -> Rc<SkipPlan> {
        thread_local! {
            static PLANS: RefCell<VecDeque<Rc<SkipPlan>>> = const { RefCell::new(VecDeque::new()) };
        }
        let max_quant = i32::from(*quant[1..].iter().max().unwrap());
        let limit = 1024 / max_quant;
        // Round down so nearby quantizers can share a plan. Large values
        // still take the exact path and use the original quantizer.
        let limit = 1 << (31 - limit.leading_zeros());
        PLANS.with_borrow_mut(|plans| {
            let pos = plans.iter().position(|p| {
                p.limit == limit && p.short_codes[0] == dc.fast && p.short_codes[1] == ac.fast
            });
            let plan = if let Some(pos) = pos {
                plans.remove(pos).unwrap()
            } else {
                if plans.len() == 8 {
                    plans.pop_back();
                }
                Rc::new(SkipPlan {
                    short_codes: [dc.fast, ac.fast],
                    limit,
                    skip: Self::new(dc, ac, limit),
                })
            };
            plans.push_front(Rc::clone(&plan));
            plan
        })
    }

    fn new(dc: &Huffman, ac: &Huffman, limit: i32) -> Self {
        let mut next = Box::new([0; 1 << SKIP_LOOK]);
        for (prefix, packed) in next.iter_mut().enumerate() {
            *packed = Self::pack_ac::<SKIP_LOOK>(ac, limit, prefix, 0);
        }
        let mut start = Box::new([0; 1 << START_LOOK]);
        for (prefix, packed) in start.iter_mut().enumerate() {
            let entry = dc.fast[prefix >> (START_LOOK - LOOK)];
            let mut n = entry as u32 & 31;
            if n == 0 {
                continue;
            }
            let delta = if entry & 32 != 0 {
                entry >> 10
            } else {
                let size = (entry >> 6) as u32;
                n += size;
                if n > START_LOOK {
                    continue;
                }
                extend(
                    (prefix >> (START_LOOK - n)) as u32 & ((1 << size) - 1),
                    size,
                )
            };
            *packed = (delta << 11) | i32::from(Self::pack_ac::<START_LOOK>(ac, limit, prefix, n));
        }
        Self { next, start }
    }

    fn pack_ac<const WIDTH: u32>(ac: &Huffman, limit: i32, prefix: usize, mut n: u32) -> u16 {
        let mut advance = 0;
        let mut eob = 0;
        while n < WIDTH {
            let code = (prefix << n >> (WIDTH - LOOK)) & ((1 << LOOK) - 1);
            let entry = ac.fast[code];
            let mut len = entry as u32 & 31;
            if len == 0 || n + len > WIDTH {
                break;
            }
            if entry >> 5 == 0 {
                if advance < 63 {
                    n += len;
                    eob = 16;
                }
                break;
            }
            let symbol = entry as u32 >> 6;
            let (run, value) = if entry & 32 != 0 {
                (symbol & 15, entry >> 10)
            } else {
                let size = symbol & 15;
                len += size;
                if size == 0 || n + len > WIDTH {
                    break;
                }
                let magnitude = (prefix >> (WIDTH - n - len)) as u32;
                (symbol >> 4, extend(magnitude & ((1 << size) - 1), size))
            };
            let next = advance + run + 1;
            if next > 63 || value.abs() > limit {
                break;
            }
            advance = next;
            n += len;
        }
        (advance << 5 | eob | n) as u16
    }
}

// Parse every entropy symbol without a coefficient buffer or inverse
// transform. A marker search cannot detect a truncated MCU before EOI.
#[inline(always)]
fn read_dc_block<const SAMPLE: bool>(
    (dc, ac, quant): Tables<'_>,
    skip: &AcSkip,
    bits: &mut Bits<'_>,
    pred: &mut i32,
) -> Option<u8> {
    if bits.n < START_LOOK {
        bits.refill();
    }
    let entry = skip.start[bits.peek(START_LOOK) as usize];
    let len = entry as u32 & 15;
    let mut pos = 1;
    let started = len != 0 && len <= bits.n;
    let delta = if started {
        bits.drop(len);
        pos += ((entry >> 5) & 63) as usize;
        entry >> 11
    } else {
        dc.read_dc(bits)?
    };
    // Keep the predictor in dequantized units. Scaling the delta doesn't
    // depend on the previous block's predictor.
    let base = *pred + delta * i32::from(quant[0]);
    if !(-1024..=1024).contains(&base) {
        return None;
    }
    *pred = base;
    let sample = if SAMPLE {
        (128 + ((base + 4) >> 3)).clamp(0, 255) as u8
    } else {
        0
    };
    if started && entry & 16 != 0 {
        return Some(sample);
    }
    while pos < 64 {
        if bits.n < SKIP_LOOK {
            bits.refill();
        }
        let entry = u32::from(skip.next[bits.peek(SKIP_LOOK) as usize]);
        let len = entry & 15;
        let end = (pos << 1) + (entry >> 4) as usize;
        if end <= 128 && len != 0 && len <= bits.n {
            bits.drop(len);
            if end & 1 != 0 {
                break;
            }
            pos = end >> 1;
            continue;
        }
        pos = read_ac_skip_slow(ac, quant, bits, pos)?;
    }
    Some(sample)
}

#[cold]
fn read_ac_skip_slow(
    ac: &Huffman,
    quant: &[u8; 64],
    bits: &mut Bits<'_>,
    pos: usize,
) -> Option<usize> {
    let entry = ac.read(bits)?;
    let (run, value) = if entry & 32 != 0 {
        (((entry >> 6) & 15) as usize, entry >> 10)
    } else {
        let sym = entry >> 6;
        if sym == 0 {
            return Some(64);
        }
        if sym == 0xf0 {
            return (pos + 16 <= 64).then_some(pos + 16);
        }
        ((sym >> 4) as usize, bits.signed((sym & 15) as u32)?)
    };
    let pos = pos + run;
    let value = value * i32::from(*quant.get(pos)?);
    (-1024..=1024).contains(&value).then_some(pos + 1)
}

fn decode_block(
    (dc_table, ac, quant): Tables<'_>,
    bits: &mut Bits<'_>,
    dc: &mut i32,
    out: &mut [u8; 64],
    idct: Idct,
    mask: u64,
) -> Option<()> {
    *dc += dc_table.read_dc(bits)?;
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
        if mask & (1 << pos) != 0 {
            coeff[i] = value as i16;
            nonzero = true;
        }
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

mod scaled;
#[cfg(target_arch = "x86_64")]
mod x86;

pub(crate) fn passthrough(bytes: &[u8], variant: ArtworkVariant) -> Option<Cow<'_, [u8]>> {
    // Keep the opaque cache compact, even for very high quality uploads.
    if !variant.is_opaque() || bytes.len() > 400 * 1024 || !bytes.ends_with(&[0xff, 0xd9]) {
        return None;
    }
    let scan = Scan::parse(bytes)?;
    if scan.size != variant.target_size() {
        return None;
    }
    scan.read_dc_blocks::<false>(|_, _| {})?;

    // Keep only coding segments and plain JFIF (no embedded thumbnail).
    // The validated scan bytes are retained unchanged through EOI.
    let mut output = None;
    let mut offset = 2;
    let mut keep_from = 0;
    loop {
        let (id, rest) = marker(&bytes[offset..])?;
        if id == 0xda {
            break;
        }
        let len = usize::from(u16::from_be_bytes(*rest.first_chunk::<2>()?));
        let next = bytes.len() - rest.len() + len;
        if matches!(id, 0xe0..=0xef | 0xfe)
            && !(id == 0xe0
                && len == 16
                && rest[2..].starts_with(b"JFIF\0")
                && rest[14..16] == [0, 0])
        {
            output
                .get_or_insert_with(|| Vec::with_capacity(bytes.len()))
                .extend_from_slice(&bytes[keep_from..offset]);
            keep_from = next;
        }
        offset = next;
    }
    Some(if let Some(mut output) = output {
        output.extend_from_slice(&bytes[keep_from..]);
        Cow::Owned(output)
    } else {
        Cow::Borrowed(bytes)
    })
}

pub(crate) fn dc_thumbnail(bytes: &[u8]) -> Option<image::RgbImage> {
    if !bytes.ends_with(&[0xff, 0xd9]) {
        return None;
    }
    let scan = Scan::parse(bytes)?;
    // Retain the original pixel histogram when the DC thumbnail would
    // undersample it by a factor of two or more on each axis.
    if crate::palette_step(scan.size.0, scan.size.1) <= 4 {
        return None;
    }
    dc_thumbnail_rust(&scan)
}

fn dc_thumbnail_rust(scan: &Scan<'_>) -> Option<image::RgbImage> {
    let (w, h) = (scan.size.0.div_ceil(8), scan.size.1.div_ceil(8));
    let (sx, sy) = scan.sampling;
    let (width, height) = (w as usize, h as usize);
    let cols = width.div_ceil(sx);
    let mut pixels = vec![0; width * height * 3];
    let dst = pixels.as_chunks_mut::<3>().0;
    scan.read_dc_blocks::<true>(|mcu, samples| {
        let (x, y) = (mcu % cols * sx, mcu / cols * sy);
        let (cb, cr) = (samples[sx * sy], samples[sx * sy + 1]);
        for dy in 0..sy.min(height - y) {
            for dx in 0..sx.min(width - x) {
                dst[(y + dy) * width + x + dx] = rgb(samples[dy * sx + dx], cb, cr);
            }
        }
    })?;
    image::RgbImage::from_raw(w, h, pixels)
}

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
        let reduction = scan.reduction((fw, fh));
        let input = (w / reduction, h / reduction);
        let size = layout.ambient_source();
        let mut fg = RgbStream::new(
            input,
            (fw, fh),
            (0, 0, fw, fh.min(th)),
            FilterType::Lanczos3,
            scan.sampling != (1, 1),
        );
        let mut ambient = RgbStream::new(
            input,
            size,
            (0, 0, size.0, size.1),
            FilterType::Triangle,
            scan.sampling != (1, 1),
        );
        scan.decode(reduction, |row| {
            fg.push(row);
            ambient.push(row);
        })?;
        return Some(layout.compose(&fg.finish(), &ambient.finish()));
    }
    let (scaled, top) =
        if variant == ArtworkVariant::Landscape && aspect < BACKDROP_PORTRAIT_MAX_ASPECT {
            let scale = (tw as f32 / w as f32).max(th as f32 / h as f32);
            let scaled = (
                ((w as f32 * scale).ceil() as u32).max(tw),
                ((h as f32 * scale).ceil() as u32).max(th),
            );
            (
                scaled,
                ((scaled.1 - th) as f32 * LANDSCAPE_PORTRAIT_TOP_BIAS).round() as u32,
            )
        } else {
            let scaled = crate::resample::fill_size(scan.size, (tw, th))?;
            (scaled, (scaled.1 - th) / 2)
        };
    let clip = ((scaled.0 - tw) / 2, top, tw, th);
    let reduction = scan.reduction(scaled);
    let input = (w / reduction, h / reduction);
    if input == scaled && clip == (0, 0, input.0, input.1) {
        let mut pixels = Vec::with_capacity((input.0 * input.1 * 3) as usize);
        scan.decode(reduction, |row| pixels.extend_from_slice(row))?;
        return image::RgbImage::from_raw(input.0, input.1, pixels).map(DynamicImage::ImageRgb8);
    }
    let mut stream = RgbStream::new(
        input,
        scaled,
        clip,
        FilterType::Lanczos3,
        scan.sampling != (1, 1),
    );
    scan.decode(reduction, |row| stream.push(row))?;
    Some(DynamicImage::ImageRgb8(stream.finish()))
}

#[test]
fn passthrough_strips_metadata_and_rejects_ineligible_jpegs() {
    let variant = ArtworkVariant::Poster;
    let (w, h) = variant.target_size();
    let rgb = RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, (x ^ y) as u8]));
    for jpg in [
        crate::jpeg_encode::encode(&rgb, 84).unwrap(),
        crate::jpeg_encode::encode_subsampled(&rgb, 84).unwrap(),
    ] {
        // Big-endian TIFF with one orientation entry. Include a fake EOI
        // inside an APP2 segment to exercise length-based metadata handling.
        let mut source = jpg[..2].to_vec();
        source.extend_from_slice(b"\xff\xe1\x00\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0");
        source.extend_from_slice(b"\xff\xe2\x00\x05\xff\xd9x\xff\xfe\x00\x05tag");
        source.extend_from_slice(&jpg[2..]);
        assert_eq!(passthrough(&source, variant).unwrap().as_ref(), jpg);
        source[31] = 6;
        assert!(passthrough(&source, variant).is_none());
        assert!(passthrough(&jpg, ArtworkVariant::Backdrop).is_none());
        assert!(passthrough(&jpg, ArtworkVariant::Clearlogo).is_none());

        let scan = Scan::parse(&jpg).unwrap();
        let mut truncated = jpg[..jpg.len() - scan.data.len() / 2].to_vec();
        truncated.extend_from_slice(&[0xff, 0xd9]);
        assert!(passthrough(&truncated, variant).is_none());
        assert!(passthrough(&jpg[..jpg.len() - 2], variant).is_none());
        assert_eq!(dc_thumbnail_rust(&scan).unwrap().dimensions(), (38, 57));
    }
}

#[test]
fn dc_decode_checks_restart_sequence_and_padding() {
    let mut jpg = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
    jpg.extend([1; 64]); // quantization table
    jpg.extend([
        0xff, 0xc0, 0, 17, 8, 0, 9, 0, 17, 3, 1, 0x22, 0, 2, 0x11, 0, 3, 0x11, 0,
    ]);
    jpg.extend([0xff, 0xc4, 0, 38]);
    for id in [0, 0x10] {
        jpg.extend([id, 1]);
        jpg.extend([0; 16]); // sole DC category or AC symbol is 0 with code 0
    }
    jpg.extend([0xff, 0xdd, 0, 4, 0, 1]); // restart after each MCU
    jpg.extend([0xff, 0xda, 0, 12, 3, 1, 0, 2, 0, 3, 0, 0, 63, 0]);
    let entropy = jpg.len();
    // Each MCU: six blocks, two bits per block, four set padding bits.
    jpg.extend([0, 0x0f, 0xff, 0xd0, 0, 0x0f, 0xff, 0xd9]);
    let dc = dc_thumbnail_rust(&Scan::parse(&jpg).unwrap()).unwrap();
    assert_eq!(dc.dimensions(), (3, 2));
    assert!(dc.pixels().all(|&p| p == image::Rgb([128; 3])));

    jpg[entropy + 3] = 0xd1;
    assert!(dc_thumbnail_rust(&Scan::parse(&jpg).unwrap()).is_none());
    jpg[entropy + 3] = 0xd0;
    jpg[entropy + 1] = 0x0e;
    assert!(dc_thumbnail_rust(&Scan::parse(&jpg).unwrap()).is_none());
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
