//! Streaming separable resampling for packed 8-bit artwork. Only the requested
//! window of the scaled image is evaluated, with the full image's sampling grid
//! and edge weights intact.

use image::{DynamicImage, GenericImageView, ImageBuffer, imageops::FilterType};

#[cfg(target_arch = "x86_64")]
mod x86;

#[derive(Clone, Copy)]
struct Axis {
    size: u32,
    start: u32,
    count: u32,
}

impl Axis {
    fn full(size: u32) -> Self {
        Self {
            size,
            start: 0,
            count: size,
        }
    }
}

pub(crate) fn exact(
    img: &DynamicImage,
    width: u32,
    height: u32,
    filter: FilterType,
) -> DynamicImage {
    window(img, (width, height), (0, 0, width, height), filter)
}

pub(crate) fn fill(img: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    let Some((sw, sh)) = fill_size(img.dimensions(), (width, height)) else {
        return img.resize_to_fill(width, height, FilterType::Lanczos3);
    };
    window(
        img,
        (sw, sh),
        ((sw - width) / 2, (sh - height) / 2, width, height),
        FilterType::Lanczos3,
    )
}

pub(crate) fn fill_size((src_w, src_h): (u32, u32), (w, h): (u32, u32)) -> Option<(u32, u32)> {
    if w == 0 || h == 0 || src_w == 0 || src_h == 0 {
        return None;
    }
    let ratio = (f64::from(w) / f64::from(src_w)).max(f64::from(h) / f64::from(src_h));
    let sw = (f64::from(src_w) * ratio).round() as u64;
    let sh = (f64::from(src_h) * ratio).round() as u64;
    Some((u32::try_from(sw).ok()?, u32::try_from(sh).ok()?))
}

pub(crate) fn window(
    img: &DynamicImage,
    (sw, sh): (u32, u32),
    (x, y, w, h): (u32, u32, u32, u32),
    filter: FilterType,
) -> DynamicImage {
    let fallback = || {
        let scaled = img.resize_exact(sw, sh, filter);
        if (x, y, w, h) == (0, 0, sw, sh) {
            scaled
        } else {
            scaled.crop_imm(x, y, w, h)
        }
    };
    if img.width() == 0 || img.height() == 0 || w == 0 || h == 0 || img.dimensions() == (sw, sh) {
        return fallback();
    }
    let x = Axis {
        start: x,
        count: w,
        ..Axis::full(sw)
    };
    let y = Axis {
        start: y,
        count: h,
        ..Axis::full(sh)
    };
    let mut out = match img {
        DynamicImage::ImageRgb8(src) => DynamicImage::ImageRgb8(
            ImageBuffer::from_raw(w, h, sample::<3>(src, src.dimensions(), x, y, filter)).unwrap(),
        ),
        DynamicImage::ImageRgba8(src) => DynamicImage::ImageRgba8(
            ImageBuffer::from_raw(w, h, sample::<4>(src, src.dimensions(), x, y, filter)).unwrap(),
        ),
        _ => return fallback(),
    };
    if out.set_color_space(img.color_space()).is_err() {
        return fallback();
    }
    out
}

struct Tap {
    start: usize,
    weights: Vec<f32>,
}

fn taps(src: u32, axis: Axis, filter: FilterType) -> Vec<Tap> {
    fn sinc(x: f32) -> f32 {
        if x == 0.0 {
            1.0
        } else {
            let x = x * std::f32::consts::PI;
            // Through f64: libms disagree on the last bit of `f32::sin`, which
            // can move a cached pixel by one between platforms.
            f64::from(x).sin() as f32 / x
        }
    }

    let radius = match filter {
        FilterType::Lanczos3 => 3.0,
        FilterType::Triangle => 1.0,
        _ => unreachable!(),
    };
    let ratio = src as f32 / axis.size as f32;
    let scale = ratio.max(1.0);
    let support = radius * scale;
    (axis.start..axis.start + axis.count)
        .map(|dst| {
            let center = (dst as f32 + 0.5) * ratio;
            let left = ((center - support).floor() as u32).min(src - 1);
            let right = ((center + support).ceil() as u32).clamp(left + 1, src);
            let center = center - 0.5;
            let mut sum = 0.0;
            let mut weights: Vec<_> = (left..right)
                .map(|p| {
                    let x = (p as f32 - center) / scale;
                    let w = if x.abs() >= radius {
                        0.0
                    } else if radius == 1.0 {
                        1.0 - x.abs()
                    } else {
                        sinc(x) * sinc(x / radius)
                    };
                    sum += w;
                    w
                })
                .collect();
            // The bounding interval can include a zero sample outside the
            // kernel support at either end. Don't visit that pixel per row.
            let first = weights.iter().position(|&w| w != 0.0).unwrap_or(0);
            if let Some(last) = weights.iter().rposition(|&w| w != 0.0) {
                weights.truncate(last + 1);
                weights.drain(..first);
            }
            for w in &mut weights {
                *w /= sum;
            }
            Tap {
                start: left as usize + first,
                weights,
            }
        })
        .collect()
}

fn sample<const C: usize>(
    src: &[u8],
    (sw, sh): (u32, u32),
    x: Axis,
    y: Axis,
    filter: FilterType,
) -> Vec<u8> {
    let xt = taps(sw, x, filter);
    let yt = taps(sh, y, filter);
    let lo = xt.first().unwrap().start;
    let last = xt.last().unwrap();
    let hi = last.start + last.weights.len();
    let stride = sw as usize * C;
    let channels = (hi - lo) * C;
    // One extra float lets the SIMD horizontal kernel read a full vector at
    // the last RGB pixel. Its fourth lane is never written to the output.
    let mut row = vec![0.0; channels + 1];
    let mut out = vec![0; x.count as usize * y.count as usize * C];
    #[cfg(target_arch = "x86_64")]
    let avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(target_arch = "x86_64")]
    let two = if avx2 {
        x86::prepare_bilinear(&xt, lo, C)
    } else {
        None
    };
    for (out_row, v) in out.chunks_exact_mut(x.count as usize * C).zip(yt) {
        let src = &src[v.start * stride + lo * C..];
        #[cfg(target_arch = "x86_64")]
        if avx2 {
            // SAFETY: AVX2 was detected; the safe slices describe complete tap windows.
            unsafe {
                x86::vertical(&mut row[..channels], src, stride, &v.weights);
                if let Some(two) = &two {
                    x86::bilinear::<C>(out_row, &row, two);
                } else {
                    x86::horizontal::<C>(out_row, &row, lo, &xt);
                }
            }
            continue;
        }
        vertical(&mut row[..channels], src, stride, &v.weights);
        horizontal::<C>(out_row, &row, lo, &xt);
    }
    out
}

/// Row-at-a-time version of the same vertical-then-horizontal convolution.
/// The mirrored ring keeps each vertical tap window contiguous across wrap.
pub(crate) struct RgbStream {
    input_rows: usize,
    output_rows: usize,
    capacity: usize,
    src_stride: usize,
    direct: Option<(usize, usize)>,
    size: (u32, u32),
    lo: usize,
    xt: Vec<Tap>,
    yt: Vec<Tap>,
    fixed: Vec<Vec<i16>>,
    ring: Vec<u8>,
    row: Vec<f32>,
    out: Vec<u8>,
    #[cfg(target_arch = "x86_64")]
    avx2: bool,
}

impl RgbStream {
    pub(crate) fn new(
        (sw, sh): (u32, u32),
        scaled: (u32, u32),
        (x, y, w, h): (u32, u32, u32, u32),
        filter: FilterType,
        fixed: bool,
    ) -> Self {
        if (sw, sh) == scaled {
            return Self {
                input_rows: 0,
                output_rows: 0,
                capacity: 0,
                src_stride: sw as usize * 3,
                direct: Some((x as usize * 3, y as usize)),
                size: (w, h),
                lo: 0,
                xt: Vec::new(),
                yt: Vec::new(),
                fixed: Vec::new(),
                ring: Vec::new(),
                row: Vec::new(),
                out: vec![0; (w * h * 3) as usize],
                #[cfg(target_arch = "x86_64")]
                avx2: false,
            };
        }
        let xt = taps(
            sw,
            Axis {
                size: scaled.0,
                start: x,
                count: w,
            },
            filter,
        );
        let yt = taps(
            sh,
            Axis {
                size: scaled.1,
                start: y,
                count: h,
            },
            filter,
        );
        let lo = xt[0].start;
        let last = xt.last().unwrap();
        let channels = (last.start + last.weights.len() - lo) * 3;
        let capacity = yt.iter().map(|t| t.weights.len()).max().unwrap();
        let fixed = if fixed && sh >= scaled.1 {
            yt.iter()
                .map(|tap| {
                    let mut q: Vec<_> = tap
                        .weights
                        .iter()
                        .map(|&w| (w * VERTICAL_SCALE).round() as i16)
                        .collect();
                    let error =
                        VERTICAL_SCALE as i32 - q.iter().map(|&w| i32::from(w)).sum::<i32>();
                    if let Some(peak) = q.iter_mut().max() {
                        *peak = (i32::from(*peak) + error) as i16;
                    }
                    q
                })
                .collect()
        } else {
            Vec::new()
        };
        let src_stride = (sw as usize) * 3;
        Self {
            input_rows: 0,
            output_rows: 0,
            capacity,
            src_stride,
            direct: None,
            size: (w, h),
            lo,
            xt,
            yt,
            fixed,
            ring: vec![0; capacity * src_stride * 2],
            row: vec![0.0; channels + 1],
            out: vec![0; (w * h * 3) as usize],
            #[cfg(target_arch = "x86_64")]
            avx2: std::arch::is_x86_feature_detected!("avx2"),
        }
    }

    pub(crate) fn push(&mut self, src: &[u8]) {
        let stride = self.src_stride;
        if let Some((x, y)) = self.direct {
            let width = self.size.0 as usize * 3;
            for line in src.chunks_exact(stride) {
                if self.input_rows >= y && self.output_rows < self.size.1 as usize {
                    let start = self.output_rows * width;
                    self.out[start..start + width].copy_from_slice(&line[x..x + width]);
                    self.output_rows += 1;
                }
                self.input_rows += 1;
            }
            return;
        }
        let mirror = self.capacity * stride;
        let channels = self.row.len() - 1;
        for row in src.chunks_exact(stride) {
            let pos = self.input_rows % self.capacity * stride;
            self.ring[pos..pos + stride].copy_from_slice(row);
            self.ring[mirror + pos..mirror + pos + stride].copy_from_slice(row);
            self.input_rows += 1;
            while let Some(v) = self.yt.get(self.output_rows) {
                if v.start + v.weights.len() > self.input_rows {
                    break;
                }
                let src = &self.ring[(v.start % self.capacity * stride + self.lo * 3)..];
                let out_stride = self.size.0 as usize * 3;
                let start = self.output_rows * out_stride;
                let out = &mut self.out[start..start + out_stride];
                let fixed = self.fixed.get(self.output_rows);
                self.output_rows += 1;
                #[cfg(target_arch = "x86_64")]
                if self.avx2 {
                    // SAFETY: feature detected; the mirrored ring holds every tap row.
                    unsafe {
                        if let Some(fixed) = fixed {
                            x86::vertical_fixed(&mut self.row[..channels], src, stride, fixed);
                        } else {
                            x86::vertical(&mut self.row[..channels], src, stride, &v.weights);
                        }
                        x86::horizontal::<3>(out, &self.row, self.lo, &self.xt);
                    }
                    continue;
                }
                if let Some(fixed) = fixed {
                    vertical_fixed(&mut self.row[..channels], src, stride, fixed);
                } else {
                    vertical(&mut self.row[..channels], src, stride, &v.weights);
                }
                horizontal::<3>(out, &self.row, self.lo, &self.xt);
            }
        }
    }

    pub(crate) fn finish(self) -> image::RgbImage {
        debug_assert_eq!(self.output_rows, self.size.1 as usize);
        ImageBuffer::from_raw(self.size.0, self.size.1, self.out).unwrap()
    }
}

const VERTICAL_SCALE: f32 = 16384.0;

fn vertical_fixed(dst: &mut [f32], src: &[u8], stride: usize, weights: &[i16]) {
    for (x, dst) in dst.iter_mut().enumerate() {
        let sum: i32 = weights
            .iter()
            .enumerate()
            .map(|(j, &w)| i32::from(w) * i32::from(src[j * stride + x]))
            .sum();
        *dst = sum as f32 * (1.0 / VERTICAL_SCALE);
    }
}

fn vertical(dst: &mut [f32], src: &[u8], stride: usize, weights: &[f32]) {
    dst.fill(0.0);
    for (i, &w) in weights.iter().enumerate() {
        let off = i * stride;
        for (dst, &src) in dst.iter_mut().zip(&src[off..]) {
            *dst += f32::from(src) * w;
        }
    }
}

fn horizontal<const C: usize>(out: &mut [u8], row: &[f32], lo: usize, taps: &[Tap]) {
    for (pixel, h) in out.as_chunks_mut::<C>().0.iter_mut().zip(taps) {
        let mut acc = [0.0; C];
        let start = (h.start - lo) * C;
        for (tap, &w) in row[start..].as_chunks::<C>().0.iter().zip(&h.weights) {
            for c in 0..C {
                acc[c] += tap[c] * w;
            }
        }
        for (out, val) in pixel.iter_mut().zip(acc) {
            *out = (val.clamp(0.0, 255.0) + 0.5) as u8;
        }
    }
}
