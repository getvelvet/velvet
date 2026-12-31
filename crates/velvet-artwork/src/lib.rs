use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, anyhow};
/// Re-exported so dependents can build images for tests without their own dep.
pub use image;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::{
    DynamicImage, ExtendedColorType, ImageEncoder, RgbImage, RgbaImage, imageops::FilterType,
};
use sha2::{Digest, Sha256};
use velvet_proto::AdaptivePalette;
use velvet_proto::net::is_public_ip;

mod ambient;
pub mod etc2;
mod fetch;
pub use fetch::{ArtworkCache, fetch_and_cache};
mod jpeg_encode;
mod jpeg_stream;
#[cfg(target_arch = "x86_64")]
mod packed_rgb;
mod resample;
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    not(target_feature = "crt-static")
))]
mod turbojpeg;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtworkVariant {
    Poster,
    Landscape,
    Backdrop,
    Clearlogo,
}

impl ArtworkVariant {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Poster => "poster",
            Self::Landscape => "landscape",
            Self::Backdrop => "backdrop",
            Self::Clearlogo => "clearlogo",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "poster" => Some(Self::Poster),
            "landscape" => Some(Self::Landscape),
            "backdrop" => Some(Self::Backdrop),
            "clearlogo" => Some(Self::Clearlogo),
            _ => None,
        }
    }

    pub fn target_size(self) -> (u32, u32) {
        match self {
            Self::Poster => (300, 450),
            Self::Landscape => (640, 360),
            Self::Backdrop => (1280, 720),
            Self::Clearlogo => (720, 240),
        }
    }

    /// Clearlogos need alpha; every other variant is a full-bleed opaque frame.
    pub fn is_opaque(self) -> bool {
        !matches!(self, Self::Clearlogo)
    }
}

/// JPEG quality for opaque artwork: visually clean on a 1080p TV while ~10x
/// smaller than lossless WebP, and decoded by Android's libjpeg-turbo.
pub const OPAQUE_JPEG_QUALITY: u8 = 84;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedArtwork {
    pub variant: ArtworkVariant,
    pub sha256: String,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Delete one cached artwork file and its texture sibling.
pub fn remove_cached(data_dir: &Path, variant: ArtworkVariant, sha256: &str) {
    let path = artwork_cache_path(data_dir, variant, sha256);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("etc2"));
    forget_cached(&path);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoArtworkSet {
    pub poster_hash: String,
    pub landscape_hash: String,
    pub backdrop_hash: String,
    pub clearlogo_hash: String,
}

impl DemoArtworkSet {
    pub fn paths(&self) -> DemoArtworkPaths {
        DemoArtworkPaths {
            poster_path: format!("/api/v1/artwork/poster/{}.webp", self.poster_hash),
            landscape_path: format!("/api/v1/artwork/landscape/{}.webp", self.landscape_hash),
            backdrop_path: format!("/api/v1/artwork/backdrop/{}.webp", self.backdrop_hash),
            clearlogo_path: format!("/api/v1/artwork/clearlogo/{}.webp", self.clearlogo_hash),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoArtworkPaths {
    pub poster_path: String,
    pub landscape_path: String,
    pub backdrop_path: String,
    pub clearlogo_path: String,
}

pub fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub fn artwork_cache_path(data_dir: &Path, variant: ArtworkVariant, sha256: &str) -> PathBuf {
    data_dir
        .join("artwork")
        .join(variant.as_str())
        .join(format!("{sha256}.webp"))
}

pub fn pre_size(img: &DynamicImage, variant: ArtworkVariant) -> DynamicImage {
    let (width, height) = variant.target_size();
    match variant {
        ArtworkVariant::Clearlogo => img.thumbnail(width, height),
        ArtworkVariant::Backdrop => frame_backdrop(img, width, height),
        ArtworkVariant::Landscape => frame_landscape(img, width, height),
        ArtworkVariant::Poster => resample::fill(img, width, height),
    }
}

/// Source aspect ratios (w / h) at or below this compose a portrait backdrop.
pub const BACKDROP_PORTRAIT_MAX_ASPECT: f32 = 1.15;
/// Source aspect ratios above this compose an ultra-wide banner backdrop.
pub const BACKDROP_ULTRAWIDE_MIN_ASPECT: f32 = 2.35;
/// Folded into the cache key of non-TMDb backdrops and landscapes whose
/// framing changed (see [`artwork_cache_key`]) so older crops regenerate.
pub const BACKDROP_FRAMING_VERSION: &str = "frame-v3";
/// Luma ceiling (0..255) of the blurred backdrop canvas.
const AMBIENT_MAX_LUMA: f32 = 15.0;
/// Portrait covers are scaled past full height so the upper body fills the
/// hero stage (the TV only shows the top ~half of the backdrop there).
const PORTRAIT_OVERSCALE: f32 = 1.12;
/// Landscape crops of portrait art keep this much of the spare height above
/// the crop (heads, not chests).
const LANDSCAPE_PORTRAIT_TOP_BIAS: f32 = 0.18;

/// Aspect-aware 1280×720 backdrop framing for the TV hero window.
///
/// The TV composites backdrops full screen but only shows them where the
/// hero lives: right of the title column (`x ≥ 0.40`, full from `0.66`) and
/// above the fade that starts at `0.70 × hero height` (`y ≈ 0.32` on strip
/// tabs, `0.41` on plain tabs; `render/shaders.zig` `BACKDROP_COMP_FRAG_SRC`).
///
/// - Standard landscape art (`1.15..=2.35`, every TMDb backdrop) keeps the
///   exact `resize_to_fill` path, so movies and series look identical.
/// - Ultra-wide banners (AniList `bannerImage`, ~4.75:1) are never zoomed and
///   chopped: the whole banner spans the full width, pinned to the top so the
///   faces sit inside the visible hero window, with only its bottom edge
///   feathered into the canvas (the shader's top vignette softens the top).
/// - Portrait art (AniList `coverImage` fallback) is never sliced through the
///   middle: it is scaled slightly past full height, top-anchored and pinned
///   flush right, with a soft left edge into the canvas, so the upper body
///   fills the hero stage.
///
/// Both compositions sit on a heavily blurred stretch of the art, darkened and
/// biased toward warm Mineral Obsidian.
pub fn frame_backdrop(img: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    let (src_w, src_h) = (img.width().max(1), img.height().max(1));
    let aspect = src_w as f32 / src_h as f32;
    let Some(layout) = BackdropLayout::new(aspect, (width, height)) else {
        return resample::fill(img, width, height);
    };
    let (fw, fh) = layout.foreground;
    let fg = resample::window(
        img,
        (fw, fh),
        (0, 0, fw, fh.min(height)),
        FilterType::Lanczos3,
    )
    .into_rgb8();
    let (sw, sh) = layout.ambient_source();
    let small = resample::exact(img, sw, sh, FilterType::Triangle).into_rgb8();
    layout.compose(&fg, &small)
}

struct BackdropLayout {
    canvas: (u32, u32),
    foreground: (u32, u32),
    ambient_window: (u32, u32, u32, u32),
    left: u32,
    feather: Feather,
}

impl BackdropLayout {
    fn new(aspect: f32, (width, height): (u32, u32)) -> Option<Self> {
        if (BACKDROP_PORTRAIT_MAX_ASPECT..=BACKDROP_ULTRAWIDE_MIN_ASPECT).contains(&aspect) {
            None
        } else if aspect > BACKDROP_ULTRAWIDE_MIN_ASPECT {
            let band_h = ((width as f32 / aspect).round() as u32).clamp(1, height);
            let bottom = (band_h as f32 * 0.22).clamp(8.0, 72.0);
            let hidden = band_h.saturating_sub(bottom.ceil() as u32);
            Some(Self {
                canvas: (width, height),
                foreground: (width, band_h),
                ambient_window: (0, hidden, width, height - hidden),
                left: 0,
                feather: Feather {
                    bottom,
                    ..Feather::NONE
                },
            })
        } else {
            let fg_h = ((height as f32 * PORTRAIT_OVERSCALE).round() as u32).max(1);
            let fg_w = ((fg_h as f32 * aspect).round() as u32).clamp(1, width);
            let left = width - fg_w;
            let soft = (fg_w as f32 * 0.16).clamp(16.0, 96.0);
            let visible = left + fg_w.min(soft.ceil() as u32);
            Some(Self {
                canvas: (width, height),
                foreground: (fg_w, fg_h),
                ambient_window: (0, 0, visible, height),
                left,
                feather: Feather {
                    left: soft,
                    ..Feather::NONE
                },
            })
        }
    }

    fn ambient_source(&self) -> (u32, u32) {
        ((self.canvas.0 / 10).max(2), (self.canvas.1 / 10).max(2))
    }

    fn compose(self, fg: &RgbImage, small: &RgbImage) -> DynamicImage {
        let mut canvas = ambient_canvas(small, self.canvas, self.ambient_window);
        composite_feathered(&mut canvas, fg, self.left, 0, self.feather);
        DynamicImage::ImageRgb8(canvas)
    }
}

/// 640×360 landscape framing (Continue Watching cards, the Detail stage, episode
/// stills): a centered full-bleed fill, except portrait art keeps its top
/// (faces) instead of a center slice through the chest.
pub fn frame_landscape(img: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    let aspect = img.width().max(1) as f32 / img.height().max(1) as f32;
    if aspect >= BACKDROP_PORTRAIT_MAX_ASPECT {
        return resample::fill(img, width, height);
    }
    let scale =
        (width as f32 / img.width().max(1) as f32).max(height as f32 / img.height().max(1) as f32);
    let scaled_w = ((img.width() as f32 * scale).ceil() as u32).max(width);
    let scaled_h = ((img.height() as f32 * scale).ceil() as u32).max(height);
    let x = (scaled_w - width) / 2;
    let y = ((scaled_h - height) as f32 * LANDSCAPE_PORTRAIT_TOP_BIAS).round() as u32;
    resample::window(
        img,
        (scaled_w, scaled_h),
        (x, y, width, height),
        FilterType::Lanczos3,
    )
}

/// Heavily blurred, darkened stretch of the source: the palette matches the
/// art organically and there are never hard letterbox bars. Luma is capped
/// and the result leans toward warm Mineral Obsidian, so pale art can never
/// read as a neutral gray band.
fn ambient_canvas(
    small: &RgbImage,
    (width, height): (u32, u32),
    (x, y, w, h): (u32, u32, u32, u32),
) -> RgbImage {
    // Heavy blur at 1/10 scale: a bright detail stretched to full height
    // must read as a soft glow, never a streak.
    let blurred = image::imageops::fast_blur(small, 9.0);
    let mut ambient = resample::window(
        &DynamicImage::ImageRgb8(blurred),
        (width, height),
        (x, y, w, h),
        FilterType::Triangle,
    )
    .into_rgb8();
    ambient::tint(&mut ambient);
    if (w, h) == (width, height) {
        return ambient;
    }
    let mut canvas = RgbImage::new(width, height);
    if w != 0 && h != 0 {
        let rows: &mut [u8] = canvas.as_mut();
        for (dst, src) in rows
            .chunks_exact_mut(width as usize * 3)
            .skip(y as usize)
            .zip(ambient.as_raw().chunks_exact(w as usize * 3))
        {
            let start = x as usize * 3;
            dst[start..start + src.len()].copy_from_slice(src);
        }
    }
    canvas
}

/// Per-edge smoothstep feather widths in pixels (0 = hard edge).
#[derive(Debug, Clone, Copy)]
struct Feather {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
}

impl Feather {
    const NONE: Feather = Feather {
        left: 0.0,
        right: 0.0,
        top: 0.0,
        bottom: 0.0,
    };
}

/// Alpha-composite `fg` onto `canvas` at (`left`, `top`), clipped to the
/// canvas, with a smoothstep feather on each edge.
fn composite_feathered(
    canvas: &mut RgbImage,
    fg: &RgbImage,
    left: u32,
    top: u32,
    feather: Feather,
) {
    fn ramp(dist: f32, width: f32) -> f32 {
        if width <= 0.0 {
            return 1.0;
        }
        let t = (dist / width).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }
    let (fw, fh) = fg.dimensions();
    let (cw, ch) = canvas.dimensions();
    let visible_w = fw.min(cw.saturating_sub(left)) as usize;
    let visible_h = fh.min(ch.saturating_sub(top)) as usize;
    if visible_w == 0 || visible_h == 0 {
        return;
    }
    let start = left as usize * 3;
    let canvas_rows: &mut [u8] = canvas.as_mut();
    let a_left = |x: usize| ramp(x as f32 + 0.5, feather.left);
    let a_right = |x: usize| ramp(fw as f32 - x as f32 - 0.5, feather.right);
    let horizontal_alpha: Vec<_> = (0..visible_w).map(|x| (a_left(x), a_right(x))).collect();
    let opaque_start = (0..visible_w)
        .find(|&x| a_left(x) == 1.0)
        .unwrap_or(visible_w);
    let opaque_end = (opaque_start..visible_w)
        .rev()
        .find(|&x| a_right(x) == 1.0)
        .map_or(opaque_start, |x| x + 1);
    for (y, (dst, src)) in canvas_rows
        .chunks_exact_mut(cw as usize * 3)
        .skip(top as usize)
        .zip(fg.as_raw().chunks_exact(fw as usize * 3))
        .take(visible_h)
        .enumerate()
    {
        let ay =
            ramp(y as f32 + 0.5, feather.top) * ramp(fh as f32 - y as f32 - 0.5, feather.bottom);
        let dst = &mut dst[start..start + visible_w * 3];
        let src = &src[..visible_w * 3];
        let mut blend = |lo: usize, hi: usize| {
            let dp = dst[lo * 3..hi * 3].as_chunks_mut::<3>().0;
            let sp = src[lo * 3..hi * 3].as_chunks::<3>().0;
            for (&(al, ar), (dp, sp)) in horizontal_alpha[lo..hi].iter().zip(dp.iter_mut().zip(sp))
            {
                let a = ay * al * ar;
                for (d, &s) in dp.iter_mut().zip(sp) {
                    let blended = f32::from(s) * a + f32::from(*d) * (1.0 - a);
                    *d = blended.round() as u8;
                }
            }
        };
        if ay == 1.0 {
            blend(0, opaque_start);
            blend(opaque_end, visible_w);
            let interior = opaque_start * 3..opaque_end * 3;
            dst[interior.clone()].copy_from_slice(&src[interior]);
        } else {
            blend(0, visible_w);
        }
    }
}

/// Content-addressed cache key (SHA-256 hex) for one artwork URL.
///
/// Backdrops and landscapes from sources other than TMDb's 16:9 image CDN
/// (AniList banners and cover fallbacks, streaming thumbnails) carry
/// [`BACKDROP_FRAMING_VERSION`], so files framed by an older build regenerate
/// instead of being served stale from disk. TMDb art (always 16:9, framing
/// unchanged), posters and clearlogos keep their existing keys and files.
pub fn artwork_cache_key(variant: ArtworkVariant, url: &str) -> String {
    sha256_hex(&artwork_cache_key_bytes(variant, url))
}

pub fn artwork_cache_key_bytes(variant: ArtworkVariant, url: &str) -> Vec<u8> {
    let mut key = url.as_bytes().to_vec();
    let reframed = matches!(
        variant,
        ArtworkVariant::Backdrop | ArtworkVariant::Landscape
    );
    if reframed && !is_tmdb_image_url(url) {
        key.extend_from_slice(if variant == ArtworkVariant::Backdrop {
            b"#velvet-backdrop-"
        } else {
            b"#velvet-landscape-"
        });
        key.extend_from_slice(BACKDROP_FRAMING_VERSION.as_bytes());
    }
    key
}

fn is_tmdb_image_url(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|u| {
        u.host_str().is_some_and(|h| {
            h.trim_end_matches('.')
                .eq_ignore_ascii_case("image.tmdb.org")
        })
    })
}

/// Encode a pre-sized variant for the cache: baseline JPEG (q84) for opaque
/// variants, lossless WebP (alpha) for clearlogos. The cache filename stays
/// `{sha256}.webp` either way; serve with [`sniff_content_type`].
pub fn encode_artwork(img: &DynamicImage, variant: ArtworkVariant) -> Result<Vec<u8>> {
    if variant.is_opaque() {
        #[cfg(all(
            target_os = "linux",
            target_env = "gnu",
            not(target_feature = "crt-static")
        ))]
        if let Some(rgb) = img.as_rgb8()
            && let Some(jpeg) = turbojpeg::encode420(rgb, OPAQUE_JPEG_QUALITY)
        {
            return Ok(jpeg);
        }
        if let Some(rgb) = img.as_rgb8()
            && let Some(jpeg) = jpeg_encode::encode_subsampled(rgb, OPAQUE_JPEG_QUALITY)
        {
            return Ok(jpeg);
        }
        encode_jpeg(img, OPAQUE_JPEG_QUALITY)
    } else {
        encode_webp(img)
    }
}

pub fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    if let Some(rgba) = img.as_rgba8()
        && let Some(bytes) = jpeg_encode::encode_rgba(rgba, quality)
    {
        return Ok(bytes);
    }
    let owned;
    let rgb = if let Some(rgb) = img.as_rgb8() {
        rgb
    } else {
        owned = img.to_rgb8();
        &owned
    };
    if let Some(bytes) = jpeg_encode::encode(rgb, quality) {
        return Ok(bytes);
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .context("failed to encode JPEG")?;
    Ok(out)
}

/// MIME type from magic bytes (cached files all end in `.webp`).
pub fn sniff_content_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "image/png"
    } else {
        "application/octet-stream"
    }
}

/// Header-only dimensions of a cached file (format sniffed from content, not
/// the `.webp` extension). No pixel decode.
pub fn cached_dimensions(path: &Path) -> Result<(u32, u32)> {
    image::ImageReader::open(path)
        .with_context(|| format!("failed to open {}", path.display()))?
        .with_guessed_format()
        .context("failed to sniff cached artwork format")?
        .into_dimensions()
        .with_context(|| format!("failed to read dimensions of {}", path.display()))
}

/// Full decode of a cached file, format sniffed from content.
pub fn open_cached(path: &Path) -> Result<DynamicImage> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    decode_limited(&bytes)
}

/// What a single open of a cached artwork file found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachedProbe {
    /// Final-format file with an intact container; header dimensions.
    Valid(u32, u32),
    /// Opaque variant still stored as lossless WebP/PNG (pre-JPEG cache).
    Legacy,
    /// Missing, truncated, or not an image.
    Invalid,
}

/// One open of a cached artwork file: magic sniff, legacy check, container
/// integrity (JPEG EOI / RIFF size / PNG IEND), and header-only dimensions.
pub fn inspect_cached_artwork(path: &Path, variant: ArtworkVariant) -> CachedProbe {
    use std::io::{BufReader, Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return CachedProbe::Invalid;
    };
    let Ok(file_len) = file.metadata().map(|m| m.len()) else {
        return CachedProbe::Invalid;
    };
    if file_len < 12 {
        return CachedProbe::Invalid;
    }
    let mut magic = [0u8; 12];
    if file.read_exact(&mut magic).is_err() {
        return CachedProbe::Invalid;
    }
    let kind = sniff_content_type(&magic);
    if variant.is_opaque() && matches!(kind, "image/webp" | "image/png") {
        return CachedProbe::Legacy;
    }
    let intact = match kind {
        "image/jpeg" => {
            // Require JPEG EOI (0xFF 0xD9) at EOF (ignoring any trailing NUL pad).
            let tail_len = file_len.min(16) as usize;
            let mut tail = [0u8; 16];
            file.seek(SeekFrom::End(-(tail_len as i64))).is_ok()
                && file.read_exact(&mut tail[..tail_len]).is_ok()
                && tail[..tail_len]
                    .iter()
                    .rposition(|&b| b != 0)
                    .is_some_and(|end| tail[..=end].ends_with(&[0xFF, 0xD9]))
        }
        "image/webp" => {
            // RIFF container header: bytes 4..8 are LE payload size; total file
            // size must be at least 8 + riff_size (catches truncated WebPs).
            let riff_size = u64::from(u32::from_le_bytes([magic[4], magic[5], magic[6], magic[7]]));
            riff_size >= 4 && file_len >= 8 + riff_size
        }
        "image/png" => {
            const IEND: [u8; 12] = [
                0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
            ];
            let mut tail = [0u8; 12];
            file.seek(SeekFrom::End(-12)).is_ok()
                && file.read_exact(&mut tail).is_ok()
                && tail == IEND
        }
        _ => false,
    };
    if !intact || file.seek(SeekFrom::Start(0)).is_err() {
        return CachedProbe::Invalid;
    }
    let dims = image::ImageReader::new(BufReader::with_capacity(4096, file))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());
    match dims {
        Some((w, h)) => CachedProbe::Valid(w, h),
        None => CachedProbe::Invalid,
    }
}

/// True when an opaque variant is still stored in the pre-JPEG lossless
/// format and should be transcoded once by [`upgrade_legacy_artwork`].
pub fn is_legacy_artwork(path: &Path, variant: ArtworkVariant) -> bool {
    variant.is_opaque() && read_magic(path).is_some_and(|magic| is_legacy_bytes(&magic, variant))
}

/// [`is_legacy_artwork`] for bytes already in memory.
pub fn is_legacy_bytes(bytes: &[u8], variant: ArtworkVariant) -> bool {
    variant.is_opaque() && matches!(sniff_content_type(bytes), "image/webp" | "image/png")
}

fn read_magic(path: &Path) -> Option<[u8; 12]> {
    use std::io::Read;
    let mut magic = [0u8; 12];
    std::fs::File::open(path)
        .ok()?
        .read_exact(&mut magic)
        .ok()?;
    Some(magic)
}

/// One-time transcode of a legacy lossless opaque file to JPEG q84 in place
/// (atomic rename, same filename/URL). Returns the new dimensions, or `None`
/// when nothing needed doing.
pub fn upgrade_legacy_artwork(path: &Path, variant: ArtworkVariant) -> Result<Option<(u32, u32)>> {
    if !is_legacy_artwork(path, variant) {
        return Ok(None);
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    upgrade_legacy_bytes(path, variant, &bytes).map(|out| out.map(|(dims, _)| dims))
}

/// `(width, height)` and JPEG bytes of a transcoded legacy artwork file.
pub type UpgradedArtwork = ((u32, u32), Vec<u8>);

/// Transcode legacy bytes (already read from `path`) to JPEG q84 and replace
/// the file atomically. Returns the new dimensions and JPEG bytes, or `None`
/// when `bytes` are not legacy.
pub fn upgrade_legacy_bytes(
    path: &Path,
    variant: ArtworkVariant,
    bytes: &[u8],
) -> Result<Option<UpgradedArtwork>> {
    if !is_legacy_bytes(bytes, variant) {
        return Ok(None);
    }
    let img = decode_limited(bytes)?;
    let encoded = encode_jpeg(&img, OPAQUE_JPEG_QUALITY)?;
    write_artwork_source_atomic(path, &encoded)?;
    let dims = (img.width(), img.height());
    remember_cached(path, dims);
    Ok(Some((dims, encoded)))
}

// ---------------------------------------------------------------------------
// Verified-artwork memo: warm `fetch_and_cache` hits and deferred-path checks
// answer from memory without any stat()/open().
// ---------------------------------------------------------------------------

const VERIFIED_MEMO_CAPACITY: usize = 32_768;

fn verified_memo() -> &'static Mutex<HashMap<u64, (u32, u32)>> {
    static MEMO: OnceLock<Mutex<HashMap<u64, (u32, u32)>>> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Compact memo key: 64 bits of SHA-256 over the full cache path (paths
/// embed the data dir, variant and content hash).
fn memo_key(path: &Path) -> u64 {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    u64::from_le_bytes(digest[..8].try_into().unwrap_or_default())
}

/// Dimensions of a cached file this process already verified (or wrote).
pub fn known_cached(path: &Path) -> Option<(u32, u32)> {
    verified_memo()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&memo_key(path))
        .copied()
}

fn remember_cached(path: &Path, dims: (u32, u32)) {
    let mut memo = verified_memo().lock().unwrap_or_else(|e| e.into_inner());
    if memo.len() >= VERIFIED_MEMO_CAPACITY {
        memo.clear();
    }
    memo.insert(memo_key(path), dims);
}

/// Drop a memo entry, e.g. when the artwork route finds the file missing
/// (someone cleared the cache dir) so the next prewarm re-downloads it.
pub fn forget_cached(path: &Path) {
    verified_memo()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&memo_key(path));
}

/// Outcome of [`sweep_legacy_artwork`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LegacySweepStats {
    pub scanned: u64,
    pub converted: u64,
    pub failed: u64,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

/// Transcode every legacy lossless opaque file under
/// `artwork/{poster,landscape,backdrop}` to JPEG q84 in place (temp file +
/// atomic rename; `clearlogo` is never touched). Runs on `workers` plain
/// threads, sleeping `pause` after each conversion so a live brain is not
/// starved, and stops early when `cancelled()` returns true.
pub fn sweep_legacy_artwork(
    data_dir: &Path,
    workers: usize,
    pause: std::time::Duration,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> LegacySweepStats {
    let mut queue = Vec::new();
    for variant in [
        ArtworkVariant::Poster,
        ArtworkVariant::Landscape,
        ArtworkVariant::Backdrop,
    ] {
        let dir = data_dir.join("artwork").join(variant.as_str());
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if name.ends_with(".webp")
                && !name.starts_with('.')
                && entry.file_type().is_ok_and(|t| t.is_file())
            {
                queue.push((variant, path));
            }
        }
    }
    let queue = Mutex::new(queue);
    let stats = Mutex::new(LegacySweepStats::default());
    std::thread::scope(|scope| {
        for _ in 0..workers.max(1) {
            scope.spawn(|| {
                loop {
                    if cancelled() {
                        return;
                    }
                    let Some((variant, path)) =
                        queue.lock().unwrap_or_else(|e| e.into_inner()).pop()
                    else {
                        return;
                    };
                    let outcome = if is_legacy_artwork(&path, variant) {
                        let before = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                        Some(
                            std::fs::read(&path)
                                .map_err(anyhow::Error::from)
                                .and_then(|bytes| upgrade_legacy_bytes(&path, variant, &bytes))
                                .map(|out| {
                                    (before, out.map_or(before, |(_, jpeg)| jpeg.len() as u64))
                                }),
                        )
                    } else {
                        None
                    };
                    let mut st = stats.lock().unwrap_or_else(|e| e.into_inner());
                    st.scanned += 1;
                    match outcome {
                        Some(Ok((before, after))) => {
                            st.converted += 1;
                            st.bytes_before += before;
                            st.bytes_after += after;
                        }
                        Some(Err(_)) => st.failed += 1,
                        None => continue,
                    }
                    drop(st);
                    std::thread::sleep(pause);
                }
            });
        }
    });
    stats.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Default on-disk artwork cache budget (1 GiB).
pub const DEFAULT_CACHE_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;

/// Controls which cached `.webp` files may be evicted when shrinking the on-disk
/// artwork cache. `.etc2` siblings are always evicted first in Tier 1 because
/// they can be rebuilt locally from their `.webp` source with zero network I/O.
#[derive(Debug, Default)]
pub struct EvictionPolicy {
    /// Relative keys (`"{variant}/{sha256}"`) that have a durable upstream
    /// source mapping and can be reconstructed on demand. When `Some`, `.webp`
    /// files not present in this set are skipped in Tier 2 so legacy/unmapped
    /// artwork is never permanently deleted before self-heal backfills it.
    pub reconstructable: Option<std::collections::HashSet<String>>,
    /// Relative keys (`"{variant}/{sha256}"`) actively pinned (e.g. Continue
    /// Watching, Saved items) — never evicted in Tier 2.
    pub protected: std::collections::HashSet<String>,
}

/// Refresh a cached artwork file's mtime if it is older than `stale_after`,
/// turning mtime-based eviction into true LRU with at most one metadata write
/// per file per `stale_after` window. Best-effort: errors are ignored.
pub fn touch_if_stale(path: &Path, stale_after: std::time::Duration) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let now = std::time::SystemTime::now();
    let stale = meta
        .modified()
        .ok()
        .and_then(|m| now.duration_since(m).ok())
        .is_none_or(|age| age >= stale_after);
    if !stale {
        return false;
    }
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
        return false;
    };
    file.set_modified(now).is_ok()
}

/// Outcome of [`evict_cache_to_budget`] / [`evict_cache_to_budget_with_policy`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CacheEvictionStats {
    pub files_scanned: u64,
    pub files_evicted: u64,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

fn cache_rel_key(cache_dir: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(cache_dir).ok()?;
    let stem = rel.file_stem()?.to_str()?;
    let variant = rel.parent()?.file_name()?.to_str()?;
    Some(format!("{variant}/{stem}"))
}

/// Evict cached artwork files under `cache_dir` until total disk usage is at or
/// below `max_bytes`, evicting regenerable `.etc2` siblings first (Tier 1) and
/// then oldest `.webp` files (Tier 2).
///
/// Ignores hidden temp files (`.`-prefixed), symlinks, and non-artwork files,
/// and removes evicted `.webp` paths from the in-memory verified memo via
/// [`forget_cached`].
pub fn evict_cache_to_budget(cache_dir: &Path, max_bytes: u64) -> CacheEvictionStats {
    evict_cache_to_budget_with_policy(cache_dir, max_bytes, &EvictionPolicy::default())
}

/// Policy-aware two-tier LRU eviction:
/// - **Tier 1:** `.etc2` siblings (oldest mtime first), because they can always
///   be re-encoded locally from their `.webp` source.
/// - **Tier 2:** `.webp` files (oldest mtime first) that are neither pinned in
///   `policy.protected` nor unmapped when `policy.reconstructable` is `Some`.
pub fn evict_cache_to_budget_with_policy(
    cache_dir: &Path,
    max_bytes: u64,
    policy: &EvictionPolicy,
) -> CacheEvictionStats {
    let mut dirs = vec![cache_dir.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(entry.path());
            }
        }
    }
    let mut etc2_files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let mut webp_files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let mut sizes: HashMap<PathBuf, u64> = HashMap::new();
    let mut total_bytes: u64 = 0;
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if name.starts_with('.') {
                continue;
            }
            let is_etc2 = name.ends_with(".etc2");
            let is_webp = name.ends_with(".webp");
            if !is_etc2 && !is_webp {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let len = meta.len();
            let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            total_bytes = total_bytes.saturating_add(len);
            sizes.insert(path.clone(), len);
            if is_etc2 {
                etc2_files.push((mtime, len, path));
            } else {
                webp_files.push((mtime, len, path));
            }
        }
    }
    let mut stats = CacheEvictionStats {
        files_scanned: (etc2_files.len() + webp_files.len()) as u64,
        files_evicted: 0,
        bytes_before: total_bytes,
        bytes_after: total_bytes,
    };
    if total_bytes <= max_bytes {
        return stats;
    }

    // Tier 1: evict regenerable .etc2 siblings first, oldest mtime first.
    etc2_files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (_, len, path) in etc2_files {
        if stats.bytes_after <= max_bytes {
            break;
        }
        if sizes.remove(&path).is_none() {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            stats.files_evicted += 1;
            stats.bytes_after = stats.bytes_after.saturating_sub(len);
        }
    }

    if stats.bytes_after <= max_bytes {
        return stats;
    }

    // Tier 2: evict oldest eligible .webp files.
    webp_files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (_, len, path) in webp_files {
        if stats.bytes_after <= max_bytes {
            break;
        }
        if let Some(rel_key) = cache_rel_key(cache_dir, &path) {
            if policy.protected.contains(&rel_key) {
                continue;
            }
            if let Some(reconstructable) = &policy.reconstructable
                && !reconstructable.contains(&rel_key)
            {
                continue;
            }
        }
        if sizes.remove(&path).is_none() {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            stats.files_evicted += 1;
            stats.bytes_after = stats.bytes_after.saturating_sub(len);
            forget_cached(&path);
            let sibling = path.with_extension("etc2");
            if let Some(sib_len) = sizes.remove(&sibling) {
                if std::fs::remove_file(&sibling).is_ok() {
                    stats.files_evicted += 1;
                    stats.bytes_after = stats.bytes_after.saturating_sub(sib_len);
                }
            } else {
                let _ = std::fs::remove_file(&sibling);
            }
        }
    }
    stats
}

pub fn encode_webp(img: &DynamicImage) -> Result<Vec<u8>> {
    let owned;
    let rgba = if let Some(rgba) = img.as_rgba8() {
        rgba
    } else {
        owned = img.to_rgba8();
        &owned
    };
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            ExtendedColorType::Rgba8,
        )
        .context("failed to encode WebP")?;
    Ok(out)
}

/// Decode untrusted image bytes and pre-size directly for `variant`.
///
/// Equivalent to `decode_limited(bytes)` followed by `pre_size(&img, variant)`,
/// allowing supported decoders to stream rows directly into the resampler.
pub fn decode_and_pre_size(bytes: &[u8], variant: ArtworkVariant) -> Result<DynamicImage> {
    if let Some(img) = jpeg_stream::pre_size(bytes, variant) {
        return Ok(img);
    }
    let img = decode_limited(bytes)?;
    Ok(pre_size(&img, variant))
}

/// Size of an untrusted image from its header alone, within the bounds every
/// source image must keep.
pub fn source_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_ARTWORK_DIMENSION);
    limits.max_image_height = Some(MAX_ARTWORK_DIMENSION);
    limits.max_alloc = Some(MAX_ARTWORK_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .context("failed to sniff source artwork format")?;
    reader.limits(limits);
    let (src_w, src_h) = reader
        .into_dimensions()
        .context("failed to decode source artwork")?;
    if src_w == 0 || src_h == 0 || src_w > MAX_ARTWORK_DIMENSION || src_h > MAX_ARTWORK_DIMENSION {
        return Err(anyhow!(
            "source artwork dimensions out of bounds: {src_w}x{src_h}"
        ));
    }
    Ok((src_w, src_h))
}

/// The bytes the cache stores for one image, and their size.
fn frame_image(bytes: &[u8], variant: ArtworkVariant) -> Result<(Vec<u8>, (u32, u32))> {
    if let Some(jpeg) = jpeg_stream::passthrough(bytes, variant) {
        return Ok((jpeg.into(), variant.target_size()));
    }
    let resized = decode_and_pre_size(bytes, variant)?;
    let encoded = encode_artwork(&resized, variant)?;
    Ok((encoded, (resized.width(), resized.height())))
}

/// Whether [`cache_image_bytes`] can work with this image at all. Tells a broken
/// file from a full or unwritable disk after it failed.
pub fn is_usable_image(bytes: &[u8], variant: ArtworkVariant) -> bool {
    frame_image(bytes, variant).is_ok()
}

pub fn cache_image_bytes(
    data_dir: &Path,
    variant: ArtworkVariant,
    key: &[u8],
    bytes: &[u8],
) -> Result<CachedArtwork> {
    let hash = sha256_hex(key);
    let path = artwork_cache_path(data_dir, variant, &hash);
    if let CachedProbe::Valid(width, height) = inspect_cached_artwork(&path, variant) {
        source_dimensions(bytes)?;
        remember_cached(&path, (width, height));
        return Ok(CachedArtwork {
            variant,
            sha256: hash,
            path,
            width,
            height,
        });
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("artwork cache path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| {
        format!(
            "failed to create artwork cache directory {}",
            parent.display()
        )
    })?;
    let (framed, (width, height)) = frame_image(bytes, variant)?;
    write_artwork_source_atomic(&path, &framed)?;
    remember_cached(&path, (width, height));
    Ok(CachedArtwork {
        variant,
        sha256: hash,
        path,
        width,
        height,
    })
}

/// Fast O(1) integrity + header-dimension probe for a cached artwork file
/// stored under `.webp` (actual format is JPEG q84 for opaque variants or
/// lossless WebP for clearlogos). Rejects garbage and truncated files without
/// performing a full pixel decode. Legacy files count as valid here.
#[cfg(test)]
fn probe_cached_artwork(path: &Path) -> Option<(u32, u32)> {
    match inspect_cached_artwork(path, ArtworkVariant::Clearlogo) {
        CachedProbe::Valid(w, h) => Some((w, h)),
        _ => None,
    }
}

pub fn cache_image(
    data_dir: &Path,
    variant: ArtworkVariant,
    key: &[u8],
    img: &DynamicImage,
) -> Result<CachedArtwork> {
    let hash = sha256_hex(key);
    let path = artwork_cache_path(data_dir, variant, &hash);
    if let CachedProbe::Valid(width, height) = inspect_cached_artwork(&path, variant) {
        remember_cached(&path, (width, height));
        return Ok(CachedArtwork {
            variant,
            sha256: hash,
            path,
            width,
            height,
        });
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("artwork cache path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| {
        format!(
            "failed to create artwork cache directory {}",
            parent.display()
        )
    })?;
    let resized = pre_size(img, variant);
    let encoded = encode_artwork(&resized, variant)?;
    write_artwork_source_atomic(&path, &encoded)?;
    remember_cached(&path, (resized.width(), resized.height()));
    Ok(CachedArtwork {
        variant,
        sha256: hash,
        path,
        width: resized.width(),
        height: resized.height(),
    })
}

struct TempFileGuard(Option<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(crate) fn artwork_path_lock(path: &Path) -> std::sync::MutexGuard<'static, ()> {
    static LOCKS: OnceLock<[Mutex<()>; 32]> = OnceLock::new();
    let shards = LOCKS.get_or_init(|| std::array::from_fn(|_| Mutex::new(())));
    let idx = (memo_key(path) as usize) & 31;
    shards[idx].lock().unwrap_or_else(|e| e.into_inner())
}

/// Atomically replaces a cached source artwork file and invalidates any `.etc2`
/// sibling under the shared per-path guard so an in-flight ETC2 encode cannot
/// publish stale output after the source changed.
fn write_artwork_source_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let _guard = artwork_path_lock(path);
    write_atomic(path, bytes)?;
    etc2::invalidate_etc2_sibling(path);
    Ok(())
}

/// Write via a unique hidden temp file + rename so concurrent readers never see
/// a partial image.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("artwork cache path has no parent: {}", path.display()))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp-{}-{seq}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("failed to create temporary artwork {}", tmp.display()))?;
    let mut guard = TempFileGuard(Some(tmp.clone()));
    file.write_all(bytes)
        .with_context(|| format!("failed to write temporary artwork {}", tmp.display()))?;
    drop(file);
    std::fs::rename(&tmp, path).with_context(|| format!("failed to commit {}", path.display()))?;
    guard.0 = None;
    Ok(())
}

/// Largest encoded artwork body we will download (image-bomb / disk guard).
pub const MAX_ARTWORK_BYTES: usize = 10 * 1024 * 1024;
/// Largest decoded dimension accepted from upstream artwork.
pub const MAX_ARTWORK_DIMENSION: u32 = 4096;
/// Decoder allocation ceiling.
pub const MAX_ARTWORK_ALLOC: u64 = 64 * 1024 * 1024;
const MAX_ARTWORK_REDIRECTS: usize = 3;

/// Decode untrusted image bytes with explicit dimension + allocation limits.
pub fn decode_limited(bytes: &[u8]) -> Result<DynamicImage> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_ARTWORK_DIMENSION);
    limits.max_image_height = Some(MAX_ARTWORK_DIMENSION);
    limits.max_alloc = Some(MAX_ARTWORK_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .context("failed to sniff source artwork format")?;
    reader.limits(limits);
    reader.decode().context("failed to decode source artwork")
}

/// Fast RGB8 decode for lazy ETC2 sibling generation (TurboJPEG on Linux GNU,
/// falling back to the bounded Rust decoder).
pub(crate) fn decode_rgb8_for_etc2(bytes: &[u8]) -> Result<RgbImage> {
    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        not(target_feature = "crt-static")
    ))]
    if bytes.starts_with(&[0xFF, 0xD8])
        && let Ok(reader) =
            image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()
        && let Ok((w, h)) = reader.into_dimensions()
        && let Some(raw) = turbojpeg::decode_rgb(bytes, (w, h), 1)
        && let Some(rgb) = RgbImage::from_raw(w, h, raw)
    {
        return Ok(rgb);
    }
    Ok(decode_limited(bytes)?.into_rgb8())
}

/// HTTP client for artwork prewarming: public-IP-only DNS answers (no
/// loopback / RFC1918 / link-local / metadata / CGNAT / multicast /
/// IPv4-mapped tricks) and a redirect policy that re-validates every hop.
pub fn public_artwork_client() -> Result<reqwest::Client> {
    public_client_builder()
        .user_agent(concat!("velvet-artwork/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .context("failed to build artwork HTTP client")
}

/// A client builder with the same public-IP-only resolver and per-hop
/// redirect validation as [`public_artwork_client`], for other outbound
/// fetches of untrusted URLs (byte-truth preflight Range probes).
pub fn public_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(std::sync::Arc::new(PublicOnlyResolver))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if redirect_allowed(attempt.url(), attempt.previous().len()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
}

/// A redirect hop is followed only while under the hop limit and only to a
/// URL that passes [`validate_artwork_url`].
pub fn redirect_allowed(next: &reqwest::Url, previous_hops: usize) -> bool {
    previous_hops <= MAX_ARTWORK_REDIRECTS && validate_artwork_url(next.as_str()).is_ok()
}

/// Artwork URLs must be `https`, on the default port, carry no userinfo, and
/// name a public DNS hostname (no IP literals or local suffixes).
pub fn validate_artwork_url(raw: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw).context("invalid artwork url")?;
    if url.scheme() != "https" {
        return Err(anyhow!("artwork url must use https"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(anyhow!("artwork url must not carry credentials"));
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err(anyhow!("artwork url must use port 443"));
    }
    let host = match url.host() {
        Some(url::Host::Domain(domain)) => domain.trim_end_matches('.').to_ascii_lowercase(),
        Some(_) => return Err(anyhow!("artwork url must not use an IP literal")),
        None => return Err(anyhow!("artwork url has no host")),
    };
    if velvet_proto::net::is_local_hostname(&host) {
        return Err(anyhow!("artwork host {host} is local"));
    }
    Ok(url)
}

/// GET `url`, streaming the body and aborting as soon as it exceeds `cap`.
pub async fn download_capped(
    client: &reqwest::Client,
    url: reqwest::Url,
    cap: usize,
) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|err| anyhow!("failed to fetch artwork: {}", err.without_url()))?
        .error_for_status()
        .map_err(|err| {
            anyhow!(
                "artwork fetch returned an error status: {}",
                err.without_url()
            )
        })?;
    if response
        .content_length()
        .is_some_and(|len| len > cap as u64)
    {
        return Err(anyhow!("artwork body exceeds {cap} bytes"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| anyhow!("failed to read artwork body: {}", err.without_url()))?
    {
        if body.len() + chunk.len() > cap {
            return Err(anyhow!("artwork body exceeds {cap} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Public-IP-only DNS resolver backed by [`velvet_proto::net::is_public_ip`] with a short
/// validated TTL cache so repeated probes, prefetches, and splices to the same Debrid CDN
/// hostname skip redundant blocking `lookup_host` syscalls while preserving SSRF guarantees.
struct PublicOnlyResolver;

const PUBLIC_DNS_TTL: std::time::Duration = std::time::Duration::from_secs(20);
const PUBLIC_DNS_MAX_ENTRIES: usize = 128;

type PublicDnsEntry = (std::time::Instant, Vec<std::net::SocketAddr>);
type PublicDnsMap = std::collections::HashMap<String, PublicDnsEntry>;

fn public_dns_cache() -> &'static std::sync::Mutex<PublicDnsMap> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<PublicDnsMap>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let key = host.to_ascii_lowercase();
            if let Some(cached) = public_dns_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .filter(|(at, _)| at.elapsed() < PUBLIC_DNS_TTL)
                .map(|(_, addrs)| addrs.clone())
            {
                let safe: Vec<std::net::SocketAddr> = cached
                    .into_iter()
                    .filter(|addr| is_public_ip(addr.ip()))
                    .collect();
                if !safe.is_empty() {
                    return Ok(Box::new(safe.into_iter()) as reqwest::dns::Addrs);
                }
            }
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| is_public_ip(addr.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} resolved only to non-public addresses").into());
            }
            {
                let mut cache = public_dns_cache().lock().unwrap_or_else(|e| e.into_inner());
                if cache.len() >= PUBLIC_DNS_MAX_ENTRIES {
                    cache.retain(|_, (at, _)| at.elapsed() < PUBLIC_DNS_TTL);
                    if cache.len() >= PUBLIC_DNS_MAX_ENTRIES {
                        cache.clear();
                    }
                }
                cache.insert(key, (std::time::Instant::now(), addrs.clone()));
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub fn write_demo_artwork_set(
    data_dir: &Path,
    seed: &str,
    hue_degrees: f32,
) -> Result<DemoArtworkSet> {
    Ok(DemoArtworkSet {
        poster_hash: write_one_demo(data_dir, ArtworkVariant::Poster, seed, hue_degrees)?,
        landscape_hash: write_one_demo(data_dir, ArtworkVariant::Landscape, seed, hue_degrees)?,
        backdrop_hash: write_one_demo(data_dir, ArtworkVariant::Backdrop, seed, hue_degrees)?,
        clearlogo_hash: write_one_demo(data_dir, ArtworkVariant::Clearlogo, seed, hue_degrees)?,
    })
}

fn write_one_demo(
    data_dir: &Path,
    variant: ArtworkVariant,
    seed: &str,
    hue: f32,
) -> Result<String> {
    let key = format!("velvet-demo:{seed}:{}", variant.as_str());
    let hash = sha256_hex(key.as_bytes());
    let path = artwork_cache_path(data_dir, variant, &hash);
    if path.exists() {
        return Ok(hash);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let (width, height) = variant.target_size();
    let (width, height) = if variant == ArtworkVariant::Clearlogo {
        (520, 160)
    } else {
        (width, height)
    };
    let img = paint_demo_image(
        width,
        height,
        seed,
        hue,
        variant == ArtworkVariant::Clearlogo,
    );
    let encoded = encode_artwork(&img, variant)?;
    write_artwork_source_atomic(&path, &encoded)?;
    Ok(hash)
}

fn paint_demo_image(
    width: u32,
    height: u32,
    seed: &str,
    hue: f32,
    transparent_logo: bool,
) -> DynamicImage {
    if transparent_logo {
        let mut img = RgbaImage::new(width, height);
        let accent = hsl_to_rgb(hue, 0.82, 0.64);
        let bright = hsl_to_rgb(hue + 18.0, 0.9, 0.78);
        for y in 0..height {
            for x in 0..width {
                let center = height as f32 * 0.5;
                let band = ((x as f32 * 0.035) + (y as f32 - center).abs() * 0.09).sin();
                let in_mark = y > height / 3 && y < height * 2 / 3 && x > 38 && x < width - 42;
                if in_mark {
                    let edge = ((x - 38)
                        .min(width - 42 - x)
                        .min(y - height / 3)
                        .min(height * 2 / 3 - y) as f32
                        / 14.0)
                        .clamp(0.0, 1.0);
                    let mixv = (x as f32 / width as f32 * 0.65 + band * 0.08).clamp(0.0, 1.0);
                    let rgb = mix_rgb(accent, bright, mixv);
                    img.put_pixel(
                        x,
                        y,
                        image::Rgba([rgb[0], rgb[1], rgb[2], (210.0 * edge) as u8]),
                    );
                }
            }
        }
        let seed_shift = seed
            .bytes()
            .fold(0u32, |acc, b| acc.wrapping_add(u32::from(b)))
            % 90;
        for i in 0..5 {
            let bar_x = 70 + i * (74 + seed_shift % 9);
            let bar_h = 42 + ((i * 23 + seed_shift) % 54);
            for y in (height / 2 - bar_h / 2)..(height / 2 + bar_h / 2) {
                for x in bar_x..(bar_x + 24) {
                    if x < width && y < height {
                        img.put_pixel(x, y, image::Rgba([248, 247, 252, 230]));
                    }
                }
            }
        }
        return DynamicImage::ImageRgba8(img);
    }

    let mut img = RgbImage::new(width, height);
    let base = hsl_to_rgb(hue, 0.68, 0.3);
    let glow = hsl_to_rgb(hue + 32.0, 0.86, 0.58);
    let deep = hsl_to_rgb(hue - 24.0, 0.72, 0.08);
    let seed_num = seed.bytes().fold(0u32, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(u32::from(b))
    });
    let cx = 0.24 + f32::from((seed_num % 38) as u8) / 100.0;
    let cy = 0.22 + f32::from(((seed_num / 7) % 28) as u8) / 100.0;
    for y in 0..height {
        let ny = y as f32 / height.max(1) as f32;
        let band = ((ny * 12.0) as u8 % 4) as f32 * 0.025;
        let row_base = mix_rgb(deep, base, (0.22 + ny * 0.58 + band).clamp(0.0, 1.0));
        for x in 0..width {
            let nx = x as f32 / width.max(1) as f32;
            let dx = nx - cx;
            let dy = ny - cy;
            let distance = (dx * dx * 2.4 + dy * dy * 3.2).sqrt();
            let glow_step = ((1.0 - distance).clamp(0.0, 1.0) * 5.0).floor() / 5.0;
            let mut rgb = mix_rgb(row_base, glow, glow_step * 0.68);
            let slash = nx * 0.72 + ny * 0.28;
            if slash > 0.68 && slash < 0.76 {
                rgb = mix_rgb(rgb, [248, 247, 252], 0.06);
            }
            if ny > 0.78 {
                rgb = mix_rgb(rgb, [6, 5, 12], (ny - 0.78) * 1.8);
            }
            img.put_pixel(x, y, image::Rgb(rgb));
        }
    }
    DynamicImage::ImageRgb8(img)
}

pub fn extract_adaptive_palette_from_path(path: &Path) -> Result<AdaptivePalette> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    if let Some(rgb) = jpeg_stream::dc_thumbnail(&bytes) {
        return Ok(palette_from_pixels(
            rgb.width(),
            rgb.height(),
            rgb.as_raw().as_chunks::<3>().0,
        ));
    }
    let img = decode_limited(&bytes)
        .with_context(|| format!("failed to decode cached artwork {}", path.display()))?;
    Ok(extract_adaptive_palette(&img))
}

pub fn extract_adaptive_palette(img: &DynamicImage) -> AdaptivePalette {
    match img {
        DynamicImage::ImageRgb8(rgb) => {
            palette_from_pixels(rgb.width(), rgb.height(), rgb.as_raw().as_chunks::<3>().0)
        }
        DynamicImage::ImageRgba8(rgba) => palette_from_pixels(
            rgba.width(),
            rgba.height(),
            rgba.as_raw().as_chunks::<4>().0,
        ),
        other => {
            let rgba = other.to_rgba8();
            palette_from_pixels(
                rgba.width(),
                rgba.height(),
                rgba.as_raw().as_chunks::<4>().0,
            )
        }
    }
}

fn palette_step(width: u32, height: u32) -> u32 {
    let sample_count = u64::from(width) * u64::from(height);
    ((sample_count / 12_000).max(1) as f64).sqrt().ceil() as u32
}

const VIBRANCE_SIZE: usize = 256 * 257 / 2;

fn vibrance_table() -> &'static [f32; VIBRANCE_SIZE] {
    static TABLE: OnceLock<Box<[f32; VIBRANCE_SIZE]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Box::new([0.0; VIBRANCE_SIZE]);
        let mut weights = table.iter_mut();
        for hi in 0..=255u8 {
            for lo in 0..=hi {
                let max = f32::from(hi) / 255.0;
                let min = f32::from(lo) / 255.0;
                let l = (max + min) / 2.0;
                let s = if hi == lo {
                    0.0
                } else if l > 0.5 {
                    (max - min) / (2.0 - max - min)
                } else {
                    (max - min) / (max + min)
                };
                *weights.next().unwrap() =
                    (0.12 + s).powi(2) * (1.0 - (l - 0.52).abs() * 0.72).max(0.16);
            }
        }
        table
    })
}

fn palette_from_pixels<const C: usize>(
    width: u32,
    height: u32,
    pixels: &[[u8; C]],
) -> AdaptivePalette {
    if width == 0 || height == 0 {
        return AdaptivePalette::default();
    }

    let step = palette_step(width, height);
    let weights = vibrance_table();
    // Dense lookup, sparse accumulators: zero denotes an untouched bin.
    let mut slots = [0u16; 4096];
    let mut buckets = Vec::<Bucket>::new();
    for row in pixels
        .chunks_exact(width as usize)
        .take(height as usize)
        .step_by(step as usize)
    {
        for px in row.iter().step_by(step as usize) {
            if C == 4 && px[3] < 128 {
                continue;
            }
            let (r, g, b) = (px[0], px[1], px[2]);
            let hi = usize::from(r.max(g).max(b));
            let lo = usize::from(r.min(g).min(b));
            let vibrance = weights[hi * (hi + 1) / 2 + lo];
            let key = (usize::from(r >> 4) << 8) | (usize::from(g >> 4) << 4) | usize::from(b >> 4);
            let slot = &mut slots[key];
            if *slot == 0 {
                buckets.push(Bucket::default());
                *slot = buckets.len() as u16;
            }
            let bucket = &mut buckets[usize::from(*slot - 1)];
            bucket.weight += vibrance;
            bucket.r += f32::from(r) * vibrance;
            bucket.g += f32::from(g) * vibrance;
            bucket.b += f32::from(b) * vibrance;
        }
    }

    let dominant = buckets
        .iter()
        .max_by(|a, b| {
            a.weight
                .partial_cmp(&b.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|bucket| {
            [
                (bucket.r / bucket.weight).round() as u8,
                (bucket.g / bucket.weight).round() as u8,
                (bucket.b / bucket.weight).round() as u8,
            ]
        })
        .unwrap_or([233, 218, 187]);

    let (mut hue, mut saturation, lightness) = rgb_to_hsl(dominant[0], dominant[1], dominant[2]);
    if saturation < 0.18 {
        hue = 40.0;
        saturation = 0.48;
    } else {
        saturation = saturation.clamp(0.46, 0.9);
    }

    let mut focus_lightness = lightness.clamp(0.5, 0.72);
    let mut focus_rgb = hsl_to_rgb(hue, saturation, focus_lightness);
    for _ in 0..80 {
        if contrast_ratio(focus_rgb, [10, 9, 8]) >= 4.5 {
            break;
        }
        focus_lightness = (focus_lightness + 0.008).min(1.0);
        focus_rgb = hsl_to_rgb(hue, saturation, focus_lightness);
    }
    if contrast_ratio(focus_rgb, [10, 9, 8]) < 4.5 {
        focus_rgb = hsl_to_rgb(hue, saturation * 0.35, 0.88);
    }

    let ambient_saturation = (saturation * 0.46).clamp(0.16, 0.42);
    let ambient_rgb = hsl_to_rgb(hue, ambient_saturation, 0.095);
    let white_contrast = contrast_ratio([242, 239, 234], focus_rgb);
    let black_contrast = contrast_ratio([18, 16, 14], focus_rgb);
    let on_focus_rgb = if white_contrast.max(black_contrast) < 4.5 {
        // The two tinted text colors leave a narrow WCAG contrast gap.
        if relative_luminance(focus_rgb) >= 0.179 {
            [0; 3]
        } else {
            [255; 3]
        }
    } else if white_contrast >= black_contrast {
        [242, 239, 234]
    } else {
        [18, 16, 14]
    };

    AdaptivePalette {
        focus_rgb,
        ambient_rgb,
        on_focus_rgb,
    }
}

#[derive(Default)]
struct Bucket {
    weight: f32,
    r: f32,
    g: f32,
    b: f32,
}

pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (light, dark) = if la >= lb { (la, lb) } else { (lb, la) };
    (light + 0.05) / (dark + 0.05)
}

fn relative_luminance(rgb: [u8; 3]) -> f32 {
    fn channel(v: u8) -> f32 {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(rgb[0]) + 0.7152 * channel(rgb[1]) + 0.0722 * channel(rgb[2])
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let r = f32::from(r) / 255.0;
    let g = f32::from(g) / 255.0;
    let b = f32::from(b) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) / 2.0;
    if (max - min).abs() < f32::EPSILON {
        return (0.0, 0.0, lightness);
    }
    let delta = max - min;
    let saturation = if lightness > 0.5 {
        delta / (2.0 - max - min)
    } else {
        delta / (max + min)
    };
    let hue = if max == r {
        60.0 * (((g - b) / delta) % 6.0)
    } else if max == g {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    (hue.rem_euclid(360.0), saturation, lightness)
}

fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> [u8; 3] {
    let hue = hue.rem_euclid(360.0) / 360.0;
    let saturation = saturation.clamp(0.0, 1.0);
    let lightness = lightness.clamp(0.0, 1.0);
    if saturation == 0.0 {
        let v = (lightness * 255.0).round() as u8;
        return [v, v, v];
    }
    let q = if lightness < 0.5 {
        lightness * (1.0 + saturation)
    } else {
        lightness + saturation - lightness * saturation
    };
    let p = 2.0 * lightness - q;
    fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 1.0 / 2.0 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    }
    [
        (hue_to_rgb(p, q, hue + 1.0 / 3.0) * 255.0).round() as u8,
        (hue_to_rgb(p, q, hue) * 255.0).round() as u8,
        (hue_to_rgb(p, q, hue - 1.0 / 3.0) * 255.0).round() as u8,
    ]
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], amount: f32) -> [u8; 3] {
    let amount = amount.clamp(0.0, 1.0);
    [
        (f32::from(a[0]) * (1.0 - amount) + f32::from(b[0]) * amount).round() as u8,
        (f32::from(a[1]) * (1.0 - amount) + f32::from(b[1]) * amount).round() as u8,
        (f32::from(a[2]) * (1.0 - amount) + f32::from(b[2]) * amount).round() as u8,
    ]
}

pub fn ensure_valid_hash_filename(filename: &str) -> Result<&str> {
    let hash = filename
        .strip_suffix(".webp")
        .ok_or_else(|| anyhow!("artwork filename must end in .webp"))?;
    if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hash)
    } else {
        Err(anyhow!("invalid artwork hash"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "velvet-artwork-test-{name}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn test_image(color: [u8; 3], width: u32, height: u32) -> DynamicImage {
        let mut img = RgbImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let variance = ((x + y) % 17) as u8;
                img.put_pixel(
                    x,
                    y,
                    image::Rgb([
                        color[0].saturating_sub(variance / 4),
                        color[1].saturating_sub(variance / 5),
                        color[2].saturating_sub(variance / 6),
                    ]),
                );
            }
        }
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn presizing_uses_exact_cinema_dimensions_and_clearlogo_bounds() {
        let img = test_image([180, 20, 20], 900, 900);
        let poster = pre_size(&img, ArtworkVariant::Poster);
        assert_eq!((poster.width(), poster.height()), (300, 450));
        let landscape = pre_size(&img, ArtworkVariant::Landscape);
        assert_eq!((landscape.width(), landscape.height()), (640, 360));
        let backdrop = pre_size(&img, ArtworkVariant::Backdrop);
        assert_eq!((backdrop.width(), backdrop.height()), (1280, 720));

        let wide = test_image([30, 30, 180], 1200, 300);
        let logo = pre_size(&wide, ArtworkVariant::Clearlogo);
        assert_eq!(ArtworkVariant::Clearlogo.target_size(), (720, 240));
        assert!(logo.width() <= 720);
        assert!(logo.height() <= 240);
        assert_eq!(logo.width(), 720, "wide logos fill the 720px hero box 1:1");
        assert!((logo.width() as f32 / logo.height() as f32 - 4.0).abs() < 0.05);
    }

    /// Source with saturated markers: red in the left (or top) 5%, green in the
    /// right (or bottom) 5%, mid-blue elsewhere.
    fn marked_image(width: u32, height: u32, horizontal: bool) -> DynamicImage {
        let mut img = RgbImage::new(width, height);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let (pos, len) = if horizontal { (x, width) } else { (y, height) };
            *px = if pos < len / 20 {
                image::Rgb([230, 20, 20])
            } else if pos >= len - len / 20 {
                image::Rgb([20, 220, 30])
            } else {
                image::Rgb([40, 60, 200])
            };
        }
        DynamicImage::ImageRgb8(img)
    }

    fn luma(px: image::Rgb<u8>) -> f32 {
        0.2126 * f32::from(px.0[0]) + 0.7152 * f32::from(px.0[1]) + 0.0722 * f32::from(px.0[2])
    }

    #[test]
    fn standard_backdrops_keep_the_exact_fill_path() {
        let src = photo_like(1920, 1080);
        let framed = pre_size(&src, ArtworkVariant::Backdrop).to_rgb8();
        let fill = src
            .resize_to_fill(1280, 720, FilterType::Lanczos3)
            .to_rgb8();
        assert_eq!(framed.dimensions(), (1280, 720));
        assert!(
            framed.as_raw() == fill.as_raw(),
            "16:9 backdrops must be byte-identical to resize_to_fill"
        );
        // 2.35:1 scope and 4:3 stay on the fill path too.
        for (w, h) in [(2350, 1000), (1600, 1200)] {
            let s = photo_like(w, h);
            let a = pre_size(&s, ArtworkVariant::Backdrop).to_rgb8();
            let b = s.resize_to_fill(1280, 720, FilterType::Lanczos3).to_rgb8();
            assert!(a.as_raw() == b.as_raw(), "{w}x{h}");
        }
    }

    /// The TV hero window (`BACKDROP_COMP_FRAG_SRC` mode 0) on strip tabs:
    /// art fades out from `0.70 × 500/1080` of the screen height.
    const STRIP_HERO_FADE_START: f32 = 0.70 * 500.0 / 1080.0;

    #[test]
    fn ultrawide_banners_pin_to_the_top_of_the_visible_hero_window() {
        // AniList bannerImage proportions (~4.75:1).
        let framed = pre_size(&marked_image(1900, 400, true), ArtworkVariant::Backdrop).to_rgb8();
        assert_eq!(framed.dimensions(), (1280, 720));
        let band_h = (1280.0_f32 / 4.75).round() as u32;
        let band_mid = band_h / 2;
        assert!(
            (band_mid as f32 / 720.0) < STRIP_HERO_FADE_START,
            "faces (band middle) sit above the strip-tab hero fade"
        );
        // Both edge markers survive: nothing was chopped off the sides.
        let left = framed.get_pixel(12, band_mid).0;
        let right = framed.get_pixel(1267, band_mid).0;
        assert!(left[0] > 180 && left[1] < 80, "left marker kept: {left:?}");
        assert!(
            right[1] > 170 && right[0] < 80,
            "right marker kept: {right:?}"
        );
        let center = framed.get_pixel(640, band_mid);
        assert!(
            center.0[2] > 160,
            "banner body at full strength: {:?}",
            center.0
        );
        // No top feather (the shader's top vignette handles it): row 1 is banner.
        assert!(
            framed.get_pixel(640, 1).0[2] > 160,
            "top row is banner, not canvas"
        );
        // The bottom edge feathers into the canvas; below it is deep obsidian ambient.
        let edge = luma(*framed.get_pixel(640, band_h - 2));
        assert!(edge < luma(*center), "bottom edge feathers ({edge})");
        for y in [band_h + 40, 500, 715] {
            let px = framed.get_pixel(640, y);
            assert!(
                luma(*px) <= AMBIENT_MAX_LUMA + 2.0,
                "ambient at y={y} is obsidian-dark: {:?}",
                px.0
            );
            assert!(
                px.0.iter().any(|&c| c > 2),
                "ambient is a tint, not a black bar: {:?}",
                px.0
            );
        }
    }

    #[test]
    fn pale_banners_fall_to_warm_obsidian_not_gray_bars() {
        let mut pale = RgbImage::new(1900, 400);
        for px in pale.pixels_mut() {
            *px = image::Rgb([236, 240, 246]);
        }
        let framed = pre_size(&DynamicImage::ImageRgb8(pale), ArtworkVariant::Backdrop).to_rgb8();
        for y in [500, 715] {
            let px = *framed.get_pixel(640, y);
            let l = luma(px);
            assert!(
                l <= AMBIENT_MAX_LUMA + 1.0,
                "y={y}: ambient luma {l} must stay near obsidian"
            );
            let [r, _, b] = px.0;
            assert!(
                i32::from(b) - i32::from(r) <= 2,
                "never a cool gray cast even from blue-white art: {:?}",
                px.0
            );
        }
        assert!(
            luma(*framed.get_pixel(640, 120)) > 200.0,
            "the banner itself is untouched"
        );
    }

    #[test]
    fn portrait_fallbacks_fill_the_right_hero_stage_from_the_top() {
        // AniList coverImage proportions (2:3).
        let framed = pre_size(&marked_image(460, 690, false), ArtworkVariant::Backdrop).to_rgb8();
        assert_eq!(framed.dimensions(), (1280, 720));
        let fg_h = (720.0 * PORTRAIT_OVERSCALE).round();
        let fg_w = (fg_h * 460.0 / 690.0).round() as u32;
        let left_edge = 1280 - fg_w;
        // Flush right: the art reaches the canvas edge (no dead gutter), head kept at the top.
        let head = framed.get_pixel(1270, 6).0;
        assert!(
            head[0] > 180 && head[1] < 80,
            "head kept at the top right: {head:?}"
        );
        let body = luma(*framed.get_pixel(1100, 360));
        // Scaled past full height: the very bottom of the cover is cropped, never the head.
        let bottom = framed.get_pixel(1100, 715).0;
        assert!(
            bottom[2] > 160,
            "lower body (not the green feet band) at the bottom: {bottom:?}"
        );
        // The hero's title column stays on the dark ambient canvas.
        for x in [40, 300, 520] {
            let px = framed.get_pixel(x, 360);
            assert!(
                luma(*px) < body * 0.5,
                "text zone x={x} is ambient: {:?}",
                px.0
            );
        }
        // Soft left edge into the canvas.
        assert!(luma(*framed.get_pixel(left_edge + 1, 360)) < body * 0.6);
        // Odd shapes never panic and always land at exactly 1280x720.
        for (w, h) in [(1, 1), (3, 4000), (4000, 3), (100, 99), (1000, 900)] {
            let out = pre_size(&test_image([90, 90, 90], w, h), ArtworkVariant::Backdrop);
            assert_eq!((out.width(), out.height()), (1280, 720), "{w}x{h}");
        }
    }

    #[test]
    fn landscape_crops_of_portrait_art_keep_the_faces() {
        // Portrait with a red "face" stripe at 15–25% height: a center crop misses it.
        let mut img = RgbImage::new(460, 690);
        for (_, y, px) in img.enumerate_pixels_mut() {
            *px = if (103..173).contains(&y) {
                image::Rgb([230, 20, 20])
            } else {
                image::Rgb([40, 60, 200])
            };
        }
        let img = DynamicImage::ImageRgb8(img);
        let framed = pre_size(&img, ArtworkVariant::Landscape).to_rgb8();
        assert_eq!(framed.dimensions(), (640, 360));
        assert!(
            (0..120).any(|y| framed.get_pixel(320, y).0[0] > 180),
            "face stripe in frame"
        );
        let centered = img.resize_to_fill(640, 360, FilterType::Lanczos3).to_rgb8();
        assert!(
            !(0..360).any(|y| centered.get_pixel(320, y).0[0] > 180),
            "a center crop would lose it"
        );
        // 16:9 stills keep the exact centered fill.
        let still = photo_like(1280, 720);
        assert!(
            pre_size(&still, ArtworkVariant::Landscape)
                .to_rgb8()
                .as_raw()
                == still
                    .resize_to_fill(640, 360, FilterType::Lanczos3)
                    .to_rgb8()
                    .as_raw()
        );
    }

    #[test]
    fn non_tmdb_backdrop_and_landscape_keys_carry_the_framing_version() {
        let tmdb = "https://image.tmdb.org/t/p/original/abc.jpg";
        let banner = "https://s4.anilist.co/file/anilistcdn/media/anime/banner/154587.jpg";
        assert_eq!(
            artwork_cache_key(ArtworkVariant::Backdrop, tmdb),
            sha256_hex(tmdb.as_bytes())
        );
        assert_eq!(
            artwork_cache_key(ArtworkVariant::Landscape, tmdb),
            sha256_hex(tmdb.as_bytes())
        );
        assert_eq!(
            artwork_cache_key(ArtworkVariant::Poster, banner),
            sha256_hex(banner.as_bytes())
        );
        let busted = artwork_cache_key(ArtworkVariant::Backdrop, banner);
        assert_ne!(
            busted,
            sha256_hex(banner.as_bytes()),
            "stale AniList crops regenerate"
        );
        assert_ne!(
            artwork_cache_key(ArtworkVariant::Landscape, banner),
            sha256_hex(banner.as_bytes())
        );
        assert_ne!(
            artwork_cache_key(ArtworkVariant::Landscape, banner),
            busted,
            "variants never share a key"
        );
        assert_eq!(
            busted,
            artwork_cache_key(ArtworkVariant::Backdrop, banner),
            "stable"
        );
        assert!(BACKDROP_FRAMING_VERSION.ends_with("v3"));
    }

    #[test]
    fn cache_writes_jpeg_under_stable_webp_hash_filename() {
        let dir = temp_dir("cache");
        let img = test_image([180, 30, 20], 600, 900);
        let mut buf = Vec::new();
        WebPEncoder::new_lossless(&mut buf)
            .write_image(img.to_rgba8().as_raw(), 600, 900, ExtendedColorType::Rgba8)
            .unwrap();
        let cached = cache_image_bytes(&dir, ArtworkVariant::Poster, b"test-key", &buf).unwrap();
        assert_eq!(cached.sha256, sha256_hex(b"test-key"));
        let expected_filename = format!("{}.webp", cached.sha256);
        assert_eq!(
            cached.path.file_name().and_then(|name| name.to_str()),
            Some(expected_filename.as_str())
        );
        assert!(cached.path.exists());
        let bytes = std::fs::read(&cached.path).unwrap();
        assert_eq!(sniff_content_type(&bytes), "image/jpeg");
        let decoded = open_cached(&cached.path).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (300, 450));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Photo-like content (gradients + texture + edges) so encoder sizes are
    /// representative rather than flat-color best cases.
    fn photo_like(width: u32, height: u32) -> DynamicImage {
        let mut img = RgbImage::new(width, height);
        let mut noise = 0x2545_f491u32;
        for y in 0..height {
            for x in 0..width {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                let grain = (noise % 23) as f32 - 11.0;
                let fx = x as f32 / width as f32;
                let fy = y as f32 / height as f32;
                let wave = ((fx * 18.0).sin() * (fy * 11.0).cos()) * 40.0;
                let edge = if ((x / 37) + (y / 53)) % 5 == 0 {
                    50.0
                } else {
                    0.0
                };
                let px = |base: f32| (base + wave + edge + grain).clamp(0.0, 255.0) as u8;
                img.put_pixel(
                    x,
                    y,
                    image::Rgb([px(40.0 + fx * 160.0), px(30.0 + fy * 120.0), px(90.0)]),
                );
            }
        }
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn opaque_variants_encode_jpeg_q84_and_clearlogo_keeps_lossless_alpha_webp() {
        let source = photo_like(1600, 900);
        for variant in [
            ArtworkVariant::Poster,
            ArtworkVariant::Landscape,
            ArtworkVariant::Backdrop,
        ] {
            let sized = pre_size(&source, variant);
            let jpeg = encode_artwork(&sized, variant).unwrap();
            let webp = encode_webp(&sized).unwrap();
            assert_eq!(sniff_content_type(&jpeg), "image/jpeg", "{variant:?}");
            assert!(
                jpeg.len() * 3 < webp.len(),
                "{variant:?}: jpeg {} vs lossless webp {}",
                jpeg.len(),
                webp.len()
            );
            let back = decode_limited(&jpeg).unwrap();
            assert_eq!((back.width(), back.height()), variant.target_size());
        }

        let mut logo = RgbaImage::new(600, 200);
        for (x, _, px) in logo.enumerate_pixels_mut() {
            *px = if x % 3 == 0 {
                image::Rgba([250, 250, 250, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            };
        }
        let encoded =
            encode_artwork(&DynamicImage::ImageRgba8(logo), ArtworkVariant::Clearlogo).unwrap();
        assert_eq!(sniff_content_type(&encoded), "image/webp");
        let back = decode_limited(&encoded).unwrap().to_rgba8();
        assert_eq!(
            back.get_pixel(1, 0).0[3],
            0,
            "clearlogo transparency survives"
        );
        assert_eq!(
            back.get_pixel(0, 0).0,
            [250, 250, 250, 255],
            "clearlogo is lossless"
        );
    }

    #[test]
    fn sniff_content_type_reads_magic_bytes() {
        assert_eq!(sniff_content_type(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(
            sniff_content_type(b"RIFF\x10\x00\x00\x00WEBPVP8L"),
            "image/webp"
        );
        assert_eq!(sniff_content_type(b"\x89PNG\r\n\x1a\n...."), "image/png");
        assert_eq!(
            sniff_content_type(b"RIFF\x10\x00\x00\x00WAVE"),
            "application/octet-stream"
        );
        assert_eq!(sniff_content_type(b""), "application/octet-stream");
    }

    #[tokio::test]
    async fn failed_artwork_download_is_shared_then_retried() {
        use ArtworkVariant::{Backdrop, Landscape};
        let dir = temp_dir("fetch-retry");
        let cache = ArtworkCache::new(&dir);
        let url = "https://example.org/artwork.png";
        let hits = AtomicUsize::new(0);
        let fail = |_| async {
            hits.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Err(anyhow!("origin unavailable"))
        };
        let (one, two, three) = tokio::join!(
            cache.fetch_with(Landscape, url, fail),
            cache.fetch_with(Backdrop, url, fail),
            cache.fetch_with(Landscape, url, fail),
        );
        for result in [one, two, three] {
            assert_eq!(result.unwrap_err().to_string(), "origin unavailable");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let image = encode_jpeg(&photo_like(400, 240), 80).unwrap();
        let load = |_| async {
            hits.fetch_add(1, Ordering::SeqCst);
            Ok(image.clone())
        };
        let (wide, hero) = tokio::join!(
            cache.fetch_with(Landscape, url, load),
            cache.fetch_with(Backdrop, url, load),
        );
        let (wide, hero) = (wide.unwrap(), hero.unwrap());
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_ne!(wide.sha256, hero.sha256);
        assert_eq!(
            cached_dimensions(&wide.path).unwrap(),
            Landscape.target_size()
        );
        assert_eq!(
            cached_dimensions(&hero.path).unwrap(),
            Backdrop.target_size()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cancelling_artwork_download_allows_a_waiter_to_finish() {
        let dir = temp_dir("fetch-cancel");
        let cache = ArtworkCache::new(&dir);
        let url = "https://example.org/poster.jpg";
        let started = tokio::sync::Notify::new();
        let mut first = Box::pin(cache.fetch_with(ArtworkVariant::Poster, url, |_| async {
            started.notify_one();
            std::future::pending().await
        }));
        tokio::select! {
            _ = &mut first => panic!("download should be pending"),
            _ = started.notified() => {}
        }
        let mut next = Box::pin(cache.fetch_with(ArtworkVariant::Poster, url, |_| async {
            encode_jpeg(&photo_like(300, 450), 80)
        }));
        // Poll the follower once before cancelling the initial request.
        tokio::select! {
            biased;
            _ = &mut next => panic!("waiter should be pending"),
            _ = std::future::ready(()) => {}
        }
        drop(first);
        let poster = tokio::time::timeout(std::time::Duration::from_secs(5), next)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(poster.variant, ArtworkVariant::Poster);
        assert!(poster.path.is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fetch_and_cache_hit_reads_header_only_and_upgrades_legacy_webp_once() {
        let dir = temp_dir("hit");
        let client = public_artwork_client().unwrap();
        let url = "https://image.tmdb.org/t/p/original/velvet-test-hit.jpg";
        // Warm JPEG hit: served from the header, no network (host never resolves in tests).
        let cached = cache_image(
            &dir,
            ArtworkVariant::Backdrop,
            url.as_bytes(),
            &photo_like(1600, 900),
        )
        .unwrap();
        let started = std::time::Instant::now();
        for _ in 0..50 {
            let hit = fetch_and_cache(&client, &dir, ArtworkVariant::Backdrop, url)
                .await
                .unwrap();
            assert_eq!((hit.width, hit.height), (1280, 720));
            assert_eq!(hit.path, cached.path);
        }
        let per_hit = started.elapsed() / 50;
        if std::env::var_os("VELVET_PERF_GATES").is_some() {
            assert!(
                per_hit < std::time::Duration::from_millis(5),
                "cache hit took {per_hit:?}"
            );
        }

        // Legacy lossless WebP backdrop at the same path: transcoded to JPEG in place.
        let legacy = pre_size(&photo_like(1600, 900), ArtworkVariant::Backdrop);
        let legacy_bytes = encode_webp(&legacy).unwrap();
        std::fs::write(&cached.path, &legacy_bytes).unwrap();
        // Legacy files only pre-date the process (an earlier brain version), so
        // they are never in the verified memo: model a fresh start.
        forget_cached(&cached.path);
        assert!(is_legacy_artwork(&cached.path, ArtworkVariant::Backdrop));
        let hit = fetch_and_cache(&client, &dir, ArtworkVariant::Backdrop, url)
            .await
            .unwrap();
        assert_eq!((hit.width, hit.height), (1280, 720));
        let upgraded = std::fs::read(&cached.path).unwrap();
        assert_eq!(sniff_content_type(&upgraded), "image/jpeg");
        assert!(upgraded.len() * 3 < legacy_bytes.len());
        assert!(!is_legacy_artwork(&cached.path, ArtworkVariant::Backdrop));
        // Clearlogos are never "legacy": WebP is their final format.
        std::fs::write(&cached.path, &legacy_bytes).unwrap();
        assert!(!is_legacy_artwork(&cached.path, ArtworkVariant::Clearlogo));

        // Corrupt cached file falls through to a (validated) re-fetch.
        let bad_url = "https://127.0.0.1/corrupt.png";
        let bad_path = artwork_cache_path(
            &dir,
            ArtworkVariant::Poster,
            &sha256_hex(bad_url.as_bytes()),
        );
        std::fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
        std::fs::write(&bad_path, [0xFF, 0xD8, 0x00]).unwrap();
        let err = fetch_and_cache(&client, &dir, ArtworkVariant::Poster, bad_url)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("IP literal"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn single_open_probe_classifies_valid_legacy_and_invalid_files() {
        let dir = temp_dir("inspect");
        let jpeg = cache_image(
            &dir,
            ArtworkVariant::Poster,
            b"inspect-poster",
            &photo_like(600, 900),
        )
        .unwrap();
        assert_eq!(
            inspect_cached_artwork(&jpeg.path, ArtworkVariant::Poster),
            CachedProbe::Valid(300, 450)
        );
        let logo = cache_image(
            &dir,
            ArtworkVariant::Clearlogo,
            b"inspect-logo",
            &photo_like(600, 200),
        )
        .unwrap();
        assert_eq!(
            inspect_cached_artwork(&logo.path, ArtworkVariant::Clearlogo),
            CachedProbe::Valid(logo.width, logo.height)
        );
        // The same lossless WebP stored for an opaque variant is legacy.
        assert_eq!(
            inspect_cached_artwork(&logo.path, ArtworkVariant::Backdrop),
            CachedProbe::Legacy
        );
        let bytes = std::fs::read(&jpeg.path).unwrap();
        std::fs::write(&jpeg.path, &bytes[..bytes.len() - 40]).unwrap();
        assert_eq!(
            inspect_cached_artwork(&jpeg.path, ArtworkVariant::Poster),
            CachedProbe::Invalid
        );
        assert_eq!(
            inspect_cached_artwork(&dir.join("missing.webp"), ArtworkVariant::Poster),
            CachedProbe::Invalid
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn warm_fetch_and_cache_hits_answer_from_memory_without_touching_disk() {
        let dir = temp_dir("memo");
        let client = public_artwork_client().unwrap();
        let url = "https://image.tmdb.org/t/p/w500/velvet-memo.jpg";
        let cached = cache_image(
            &dir,
            ArtworkVariant::Poster,
            url.as_bytes(),
            &photo_like(600, 900),
        )
        .unwrap();
        assert_eq!(known_cached(&cached.path), Some((300, 450)));
        // Remove the file behind the memo's back: a warm hit must not notice
        // (it performs no stat/open at all).
        std::fs::remove_file(&cached.path).unwrap();
        let hit = fetch_and_cache(&client, &dir, ArtworkVariant::Poster, url)
            .await
            .unwrap();
        assert_eq!((hit.width, hit.height), (300, 450));
        // Once forgotten (the artwork route does this on a 404), it re-validates.
        forget_cached(&cached.path);
        assert!(known_cached(&cached.path).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_sweep_converts_opaque_lossless_files_and_never_touches_clearlogos() {
        let dir = temp_dir("sweep");
        let frame = |v: ArtworkVariant| pre_size(&photo_like(1400, 900), v);
        let mut legacy_paths = Vec::new();
        for (i, variant) in [
            ArtworkVariant::Poster,
            ArtworkVariant::Landscape,
            ArtworkVariant::Backdrop,
        ]
        .into_iter()
        .enumerate()
        {
            let path =
                artwork_cache_path(&dir, variant, &sha256_hex(format!("legacy-{i}").as_bytes()));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, encode_webp(&frame(variant)).unwrap()).unwrap();
            legacy_paths.push((variant, path));
        }
        let png = artwork_cache_path(&dir, ArtworkVariant::Poster, &sha256_hex(b"legacy-png"));
        frame(ArtworkVariant::Poster)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        legacy_paths.push((ArtworkVariant::Poster, png));
        let jpeg = cache_image(
            &dir,
            ArtworkVariant::Poster,
            b"already-jpeg",
            &photo_like(600, 900),
        )
        .unwrap();
        let jpeg_before = std::fs::read(&jpeg.path).unwrap();
        let logo = artwork_cache_path(&dir, ArtworkVariant::Clearlogo, &sha256_hex(b"logo"));
        std::fs::create_dir_all(logo.parent().unwrap()).unwrap();
        let logo_bytes = encode_webp(&frame(ArtworkVariant::Clearlogo)).unwrap();
        std::fs::write(&logo, &logo_bytes).unwrap();

        let stats = sweep_legacy_artwork(&dir, 2, std::time::Duration::ZERO, &|| false);
        assert_eq!(stats.converted, 4, "{stats:?}");
        assert_eq!(stats.failed, 0);
        assert_eq!(stats.scanned, 5, "clearlogo dir is not scanned: {stats:?}");
        assert!(stats.bytes_after * 3 < stats.bytes_before, "{stats:?}");
        for (variant, path) in &legacy_paths {
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(sniff_content_type(&bytes), "image/jpeg", "{variant:?}");
            assert_eq!(
                inspect_cached_artwork(path, *variant),
                CachedProbe::Valid(variant.target_size().0, variant.target_size().1)
            );
        }
        assert_eq!(
            std::fs::read(&jpeg.path).unwrap(),
            jpeg_before,
            "JPEGs are left alone"
        );
        assert_eq!(
            std::fs::read(&logo).unwrap(),
            logo_bytes,
            "clearlogos are never transcoded"
        );
        for variant in ["poster", "landscape", "backdrop"] {
            let leftovers: Vec<_> = std::fs::read_dir(dir.join("artwork").join(variant))
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
                .collect();
            assert!(leftovers.is_empty(), "temp files left behind in {variant}");
        }
        // Second pass is a no-op; a cancelled sweep does nothing.
        assert_eq!(
            sweep_legacy_artwork(&dir, 2, std::time::Duration::ZERO, &|| false).converted,
            0
        );
        assert_eq!(
            sweep_legacy_artwork(&dir, 2, std::time::Duration::ZERO, &|| true).scanned,
            0
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn palette_from_rgb8_matches_rgba_path() {
        let img = photo_like(320, 480);
        let rgba = DynamicImage::ImageRgba8(img.to_rgba8());
        assert_eq!(
            extract_adaptive_palette(&img),
            extract_adaptive_palette(&rgba)
        );
        let luma = DynamicImage::ImageLuma8(img.to_luma8());
        assert_eq!(
            extract_adaptive_palette(&luma),
            extract_adaptive_palette(&DynamicImage::ImageRgba8(luma.to_rgba8()))
        );
    }

    #[test]
    fn corrupt_cached_artwork_is_atomically_repaired_on_rewrite() {
        let dir = temp_dir("corrupt-repair");
        let hash = sha256_hex(b"corrupt-key");
        let path = artwork_cache_path(&dir, ArtworkVariant::Poster, &hash);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not a valid webp").unwrap();

        let img = test_image([40, 120, 200], 600, 900);
        let mut buf = Vec::new();
        WebPEncoder::new_lossless(&mut buf)
            .write_image(img.to_rgba8().as_raw(), 600, 900, ExtendedColorType::Rgba8)
            .unwrap();

        let repaired =
            cache_image_bytes(&dir, ArtworkVariant::Poster, b"corrupt-key", &buf).unwrap();
        assert_eq!(repaired.path, path);
        let decoded = open_cached(&path).expect("corrupt cache entry should be replaced");
        assert_eq!((decoded.width(), decoded.height()), (300, 450));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn adaptive_palette_guarantees_wcag_contrast_on_velvet_canvas() {
        for color in [
            [4, 8, 30],
            [0, 0, 0],
            [190, 20, 18],
            [15, 80, 190],
            [240, 160, 40],
        ] {
            let img = test_image(color, 96, 96);
            let palette = extract_adaptive_palette(&img);
            assert!(
                contrast_ratio(palette.focus_rgb, [10, 9, 8]) >= 4.5,
                "color {color:?} produced {:?} with contrast {}",
                palette.focus_rgb,
                contrast_ratio(palette.focus_rgb, [10, 9, 8])
            );
            assert!(contrast_ratio(palette.on_focus_rgb, palette.focus_rgb) >= 3.0);
            assert!(palette.ambient_rgb.iter().all(|v| *v < 90));
        }
    }

    #[test]
    fn vibrant_dominant_color_wins_over_dark_background() {
        let mut img = RgbImage::new(120, 120);
        for y in 0..120 {
            for x in 0..120 {
                let px = if x > 45 && x < 100 && y > 35 && y < 105 {
                    image::Rgb([235, 80, 24])
                } else {
                    image::Rgb([10, 9, 8])
                };
                img.put_pixel(x, y, px);
            }
        }
        let palette = extract_adaptive_palette(&DynamicImage::ImageRgb8(img));
        assert!(palette.focus_rgb[0] > palette.focus_rgb[1]);
        assert!(palette.focus_rgb[0] > palette.focus_rgb[2]);
        assert!(contrast_ratio(palette.focus_rgb, [10, 9, 8]) >= 4.5);
    }

    #[test]
    fn demo_artwork_writes_all_variants() {
        let dir = temp_dir("demo");
        let set = write_demo_artwork_set(&dir, "movie:1", 260.0).unwrap();
        for (variant, hash) in [
            (ArtworkVariant::Poster, set.poster_hash),
            (ArtworkVariant::Landscape, set.landscape_hash),
            (ArtworkVariant::Backdrop, set.backdrop_hash),
            (ArtworkVariant::Clearlogo, set.clearlogo_hash),
        ] {
            let path = artwork_cache_path(&dir, variant, &hash);
            assert!(path.exists(), "missing {}", path.display());
            let bytes = std::fs::read(&path).unwrap();
            let expected = if variant.is_opaque() {
                "image/jpeg"
            } else {
                "image/webp"
            };
            assert_eq!(sniff_content_type(&bytes), expected, "{variant:?}");
            let decoded = open_cached(&path).unwrap();
            assert!(decoded.width() <= variant.target_size().0);
            assert!(decoded.height() <= variant.target_size().1);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn artwork_url_validation_blocks_ssrf_targets() {
        assert!(validate_artwork_url("https://image.tmdb.org/t/p/w500/x.jpg").is_ok());
        assert!(validate_artwork_url("https://image.tmdb.org:443/t/p/w500/x.jpg").is_ok());
        for bad in [
            "http://image.tmdb.org/x.jpg",
            "https://169.254.169.254/latest/meta-data",
            "https://127.0.0.1/x.png",
            "https://[::1]/x.png",
            "https://localhost/x.png",
            "https://nas.local/x.png",
            "https://image.tmdb.org:8443/x.jpg",
            "https://user:pw@image.tmdb.org/x.jpg",
            "https://intranet/x.jpg",
            "file:///etc/passwd",
        ] {
            assert!(validate_artwork_url(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn redirects_revalidate_every_hop_and_cap_hops() {
        let good = reqwest::Url::parse("https://cdn.example.com/a.jpg").unwrap();
        let downgrade = reqwest::Url::parse("http://cdn.example.com/a.jpg").unwrap();
        let metadata = reqwest::Url::parse("https://169.254.169.254/").unwrap();
        assert!(redirect_allowed(&good, 1));
        assert!(redirect_allowed(&good, 3));
        assert!(
            !redirect_allowed(&good, 4),
            "more than 3 redirect hops must stop"
        );
        assert!(!redirect_allowed(&downgrade, 1));
        assert!(!redirect_allowed(&metadata, 1));
    }

    // Full IP-range classification lives in `velvet_proto::tests::shared_ssrf_vectors_match_is_public_ip`.

    #[test]
    fn decoder_rejects_oversized_dimensions() {
        let img = DynamicImage::ImageRgb8(RgbImage::new(MAX_ARTWORK_DIMENSION + 1, 2));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        assert!(decode_limited(&buf).is_err());
        let ok = DynamicImage::ImageRgb8(RgbImage::new(64, 64));
        let mut buf = Vec::new();
        ok.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(decode_limited(&buf).unwrap().width(), 64);
    }

    async fn serve_body_once(body: Vec<u8>, advertise_length: bool) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 1024];
            let _ = sock.read(&mut req).await;
            let head = if advertise_length {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
            } else {
                "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_string()
            };
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&body).await;
            let _ = sock.shutdown().await;
        });
        format!("http://{addr}/art.png")
    }

    #[tokio::test]
    async fn download_cap_aborts_large_bodies_with_or_without_length() {
        let client = reqwest::Client::new();
        for advertise in [true, false] {
            let url = serve_body_once(vec![7u8; 4096], advertise).await;
            let err = download_capped(&client, reqwest::Url::parse(&url).unwrap(), 1024)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("exceeds"), "{err}");
        }
        let url = serve_body_once(vec![1u8; 512], true).await;
        let ok = download_capped(&client, reqwest::Url::parse(&url).unwrap(), 1024)
            .await
            .unwrap();
        assert_eq!(ok.len(), 512);
    }

    #[tokio::test]
    async fn fetch_and_cache_refuses_unsafe_urls_before_any_request() {
        let dir = temp_dir("ssrf");
        let client = public_artwork_client().unwrap();
        let err = fetch_and_cache(
            &client,
            &dir,
            ArtworkVariant::Poster,
            "https://127.0.0.1/x.png",
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("IP literal"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn truncated_artwork_with_valid_header_is_atomically_repaired() {
        let dir = temp_dir("truncated-repair");
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(420, 630, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        }));
        // 1. Opaque JPEG poster truncated mid-stream (header intact, EOI missing).
        let poster_key = b"https://example.invalid/truncated-poster.jpg";
        let cached = cache_image(&dir, ArtworkVariant::Poster, poster_key, &img).unwrap();
        let valid_jpeg = std::fs::read(&cached.path).unwrap();
        assert_eq!(sniff_content_type(&valid_jpeg), "image/jpeg");
        std::fs::write(&cached.path, &valid_jpeg[..valid_jpeg.len() / 2]).unwrap();
        assert!(cached_dimensions(&cached.path).is_ok());
        assert!(probe_cached_artwork(&cached.path).is_none());

        let repaired = cache_image(&dir, ArtworkVariant::Poster, poster_key, &img).unwrap();
        assert_eq!((repaired.width, repaired.height), (300, 450));
        assert!(probe_cached_artwork(&repaired.path).is_some());
        assert!(open_cached(&repaired.path).is_ok());

        // 2. Lossless WebP clearlogo truncated after RIFF header.
        let logo_key = b"https://example.invalid/truncated-logo.png";
        let cached_logo = cache_image(&dir, ArtworkVariant::Clearlogo, logo_key, &img).unwrap();
        let valid_webp = std::fs::read(&cached_logo.path).unwrap();
        assert_eq!(sniff_content_type(&valid_webp), "image/webp");
        assert!(valid_webp.len() > 64);
        std::fs::write(&cached_logo.path, &valid_webp[..64]).unwrap();
        assert!(cached_dimensions(&cached_logo.path).is_ok());
        assert!(probe_cached_artwork(&cached_logo.path).is_none());

        let repaired_logo = cache_image(&dir, ArtworkVariant::Clearlogo, logo_key, &img).unwrap();
        assert!(probe_cached_artwork(&repaired_logo.path).is_some());
        assert!(open_cached(&repaired_logo.path).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn evict_cache_to_budget_removes_oldest_artwork_and_clears_memo() {
        let dir = temp_dir("cache-evict");
        let cache_dir = dir.join("artwork");
        let poster_dir = cache_dir.join("poster");
        let backdrop_dir = cache_dir.join("backdrop");
        std::fs::create_dir_all(&poster_dir).unwrap();
        std::fs::create_dir_all(&backdrop_dir).unwrap();

        let p_old = poster_dir.join("aaa.webp");
        let p_etc2 = poster_dir.join("aaa.etc2");
        let p_new = backdrop_dir.join("bbb.webp");
        let hidden_tmp = poster_dir.join(".tmp-in-flight.webp");
        let non_artwork = cache_dir.join("readme.txt");

        let write_with_age = |path: &Path, len: usize, age_secs: u64| {
            let file = std::fs::File::create(path).unwrap();
            use std::io::Write;
            (&file).write_all(&vec![b'x'; len]).unwrap();
            let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
            file.set_modified(t).unwrap();
        };

        // Give p_etc2 a *newer* mtime than p_new so eviction of p_old MUST
        // remove its sibling p_etc2 together without leaving an orphan or
        // double-counting bytes.
        write_with_age(&p_old, 1000, 300);
        write_with_age(&p_new, 1000, 100);
        write_with_age(&p_etc2, 1000, 5);
        write_with_age(&hidden_tmp, 5000, 999);
        write_with_age(&non_artwork, 5000, 999);

        remember_cached(&p_old, (300, 450));
        remember_cached(&p_new, (1280, 720));
        assert_eq!(known_cached(&p_old), Some((300, 450)));

        // Within budget: nothing evicted.
        let under = evict_cache_to_budget(&cache_dir, 3000);
        assert_eq!(under.files_scanned, 3);
        assert_eq!(under.files_evicted, 0);
        assert_eq!((under.bytes_before, under.bytes_after), (3000, 3000));

        // Over budget (1500 bytes): evicting oldest p_old also evicts its newer
        // sibling p_etc2 (total -2000 bytes -> 1000 bytes), sparing p_new.
        let stats = evict_cache_to_budget(&cache_dir, 1500);
        assert_eq!(stats.files_scanned, 3);
        assert_eq!(stats.files_evicted, 2);
        assert_eq!((stats.bytes_before, stats.bytes_after), (3000, 1000));
        assert!(!p_old.exists());
        assert!(
            !p_etc2.exists(),
            "sibling .etc2 must be evicted with its .webp"
        );
        assert!(p_new.exists());
        assert!(
            hidden_tmp.exists(),
            "hidden temp files must never be evicted"
        );
        assert!(
            non_artwork.exists(),
            "non-artwork files must never be evicted"
        );
        assert_eq!(
            known_cached(&p_old),
            None,
            "evicted webp must be dropped from verified memo"
        );
        assert_eq!(known_cached(&p_new), Some((1280, 720)));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn evict_policy_prefers_etc2_and_protects_unmapped_and_pinned_webp() {
        let dir = temp_dir("cache-evict-policy");
        let cache_dir = dir.join("artwork");
        let poster_dir = cache_dir.join("poster");
        std::fs::create_dir_all(&poster_dir).unwrap();

        let write_with_age = |path: &Path, len: usize, age_secs: u64| {
            let file = std::fs::File::create(path).unwrap();
            use std::io::Write;
            (&file).write_all(&vec![b'x'; len]).unwrap();
            let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
            file.set_modified(t).unwrap();
        };

        let unmapped = poster_dir.join("unmapped.webp");
        let pinned = poster_dir.join("pinned.webp");
        let mapped_old = poster_dir.join("mapped_old.webp");
        let mapped_new = poster_dir.join("mapped_new.webp");
        let sibling_etc2 = poster_dir.join("mapped_new.etc2");

        // Unmapped and pinned are oldest; sibling_etc2 is newest.
        write_with_age(&unmapped, 1000, 500);
        write_with_age(&pinned, 1000, 400);
        write_with_age(&mapped_old, 1000, 300);
        write_with_age(&mapped_new, 1000, 100);
        write_with_age(&sibling_etc2, 1000, 5);

        let policy = EvictionPolicy {
            reconstructable: Some(
                [
                    "poster/pinned".to_string(),
                    "poster/mapped_old".to_string(),
                    "poster/mapped_new".to_string(),
                ]
                .into_iter()
                .collect(),
            ),
            protected: ["poster/pinned".to_string()].into_iter().collect(),
        };

        // Budget 4000 (need to free 1000): Tier 1 removes sibling_etc2 even though
        // it is newest, sparing every .webp file.
        let tier1 = evict_cache_to_budget_with_policy(&cache_dir, 4000, &policy);
        assert_eq!(tier1.files_evicted, 1);
        assert!(!sibling_etc2.exists());
        assert!(unmapped.exists() && pinned.exists() && mapped_old.exists() && mapped_new.exists());

        // Refresh mtime on mapped_old via touch_if_stale -> mapped_new is now oldest eligible.
        assert!(touch_if_stale(
            &mapped_old,
            std::time::Duration::from_secs(60)
        ));
        assert!(!touch_if_stale(
            &mapped_old,
            std::time::Duration::from_secs(60)
        ));

        // Budget 3000 (need to free 1000): unmapped and pinned are skipped,
        // mapped_old was just touched, so mapped_new is evicted.
        let tier2 = evict_cache_to_budget_with_policy(&cache_dir, 3000, &policy);
        assert_eq!(tier2.files_evicted, 1);
        assert!(unmapped.exists(), "unmapped legacy webp must be protected");
        assert!(pinned.exists(), "pinned webp must be protected");
        assert!(mapped_old.exists(), "recently touched webp must be spared");
        assert!(!mapped_new.exists());

        let _ = std::fs::remove_dir_all(dir);
    }
}
