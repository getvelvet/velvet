use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::{
    DynamicImage, ExtendedColorType, ImageEncoder, RgbImage, RgbaImage, imageops::FilterType,
};
use sha2::{Digest, Sha256};
/// Re-exported so dependents can build images for tests without their own dep.
pub use image;
use velvet_proto::AdaptivePalette;
use velvet_proto::net::is_public_ip;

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
        _ => img.resize_to_fill(width, height, FilterType::Lanczos3),
    }
}

/// Encode a pre-sized variant for the cache: baseline JPEG (q84) for opaque
/// variants, lossless WebP (alpha) for clearlogos. The cache filename stays
/// `{sha256}.webp` either way; serve with [`sniff_content_type`].
pub fn encode_artwork(img: &DynamicImage, variant: ArtworkVariant) -> Result<Vec<u8>> {
    if variant.is_opaque() {
        encode_jpeg(img, OPAQUE_JPEG_QUALITY)
    } else {
        encode_webp(img)
    }
}

pub fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut out = Vec::with_capacity((rgb.width() * rgb.height() / 8) as usize);
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8)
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

fn read_magic(path: &Path) -> Option<[u8; 12]> {
    use std::io::Read;
    let mut magic = [0u8; 12];
    std::fs::File::open(path).ok()?.read_exact(&mut magic).ok()?;
    Some(magic)
}

/// True when an opaque variant is still stored in the pre-JPEG lossless
/// format and should be transcoded once by [`upgrade_legacy_artwork`].
pub fn is_legacy_artwork(path: &Path, variant: ArtworkVariant) -> bool {
    variant.is_opaque()
        && read_magic(path)
            .is_some_and(|magic| matches!(sniff_content_type(&magic), "image/webp" | "image/png"))
}

/// One-time transcode of a legacy lossless opaque file to JPEG q84 in place
/// (atomic rename, same filename/URL). Returns the new dimensions, or `None`
/// when nothing needed doing.
pub fn upgrade_legacy_artwork(path: &Path, variant: ArtworkVariant) -> Result<Option<(u32, u32)>> {
    if !is_legacy_artwork(path, variant) {
        return Ok(None);
    }
    let img = open_cached(path)?;
    let encoded = encode_jpeg(&img, OPAQUE_JPEG_QUALITY)?;
    write_atomic(path, &encoded)?;
    Ok(Some((img.width(), img.height())))
}

pub fn encode_webp(img: &DynamicImage) -> Result<Vec<u8>> {
    let rgba = img.to_rgba8();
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

pub fn cache_image_bytes(
    data_dir: &Path,
    variant: ArtworkVariant,
    key: &[u8],
    bytes: &[u8],
) -> Result<CachedArtwork> {
    let img = decode_limited(bytes)?;
    cache_image(data_dir, variant, key, &img)
}

/// Fast O(1) integrity + header-dimension probe for a cached artwork file
/// stored under `.webp` (actual format is JPEG q84 for opaque variants or
/// lossless WebP for clearlogos). Rejects garbage and truncated files without
/// performing a full pixel decode.
fn probe_cached_artwork(path: &Path) -> Option<(u32, u32)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < 12 {
        return None;
    }
    let mut magic = [0u8; 12];
    file.read_exact(&mut magic).ok()?;
    match sniff_content_type(&magic) {
        "image/jpeg" => {
            // Require JPEG EOI (0xFF 0xD9) at EOF (ignoring any trailing NUL pad).
            let tail_len = file_len.min(16) as usize;
            file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
            let mut tail = [0u8; 16];
            file.read_exact(&mut tail[..tail_len]).ok()?;
            let trimmed = tail[..tail_len]
                .iter()
                .rposition(|&b| b != 0)
                .map(|end| &tail[..=end])
                .unwrap_or(&[]);
            if !trimmed.ends_with(&[0xFF, 0xD9]) {
                return None;
            }
        }
        "image/webp" => {
            // RIFF container header: bytes 4..8 are LE payload size; total file
            // size must be at least 8 + riff_size (catches truncated WebPs).
            let riff_size = u64::from(u32::from_le_bytes([
                magic[4], magic[5], magic[6], magic[7],
            ]));
            if riff_size < 4 || file_len < 8 + riff_size {
                return None;
            }
        }
        "image/png" => {
            const IEND: [u8; 12] = [
                0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
            ];
            file.seek(SeekFrom::End(-12)).ok()?;
            let mut tail = [0u8; 12];
            file.read_exact(&mut tail).ok()?;
            if tail != IEND {
                return None;
            }
        }
        _ => return None,
    }
    cached_dimensions(path).ok()
}

pub fn cache_image(
    data_dir: &Path,
    variant: ArtworkVariant,
    key: &[u8],
    img: &DynamicImage,
) -> Result<CachedArtwork> {
    let hash = sha256_hex(key);
    let path = artwork_cache_path(data_dir, variant, &hash);
    if !is_legacy_artwork(&path, variant)
        && let Some((width, height)) = probe_cached_artwork(&path)
    {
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
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create artwork cache directory {}", parent.display()))?;
    let resized = pre_size(img, variant);
    let encoded = encode_artwork(&resized, variant)?;
    write_atomic(&path, &encoded)?;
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

/// Write via a unique hidden temp file + rename so concurrent readers never see
/// a partial image.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("artwork cache path has no parent: {}", path.display()))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp-{}-{seq}.webp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("failed to create temporary artwork {}", tmp.display()))?;
    let mut guard = TempFileGuard(Some(tmp.clone()));
    file.write_all(bytes)
        .with_context(|| format!("failed to write temporary artwork {}", tmp.display()))?;
    drop(file);
    std::fs::rename(&tmp, path)
        .with_context(|| format!("failed to commit {}", path.display()))?;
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

/// HTTP client for artwork prewarming: public-IP-only DNS answers (no
/// loopback / RFC1918 / link-local / metadata / CGNAT / multicast /
/// IPv4-mapped tricks) and a redirect policy that re-validates every hop.
pub fn public_artwork_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("velvet-artwork/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(10))
        .dns_resolver(std::sync::Arc::new(PublicOnlyResolver))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if redirect_allowed(attempt.url(), attempt.previous().len()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .context("failed to build artwork HTTP client")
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

pub async fn fetch_and_cache(
    client: &reqwest::Client,
    data_dir: &Path,
    variant: ArtworkVariant,
    url: &str,
) -> Result<CachedArtwork> {
    let hash = sha256_hex(url.as_bytes());
    let path = artwork_cache_path(data_dir, variant, &hash);
    if path.exists() {
        // Header + container integrity check on the hot path (no full pixel
        // decode); legacy lossless opaque files get a one-time local transcode.
        // Corrupt or truncated files fall through to re-fetch.
        let probe_path = path.clone();
        let dims = tokio::task::spawn_blocking(move || {
            if is_legacy_artwork(&probe_path, variant) {
                upgrade_legacy_artwork(&probe_path, variant)
                    .ok()
                    .flatten()
            } else {
                probe_cached_artwork(&probe_path)
            }
        })
        .await
        .context("artwork cache probe task panicked")?;
        if let Some((width, height)) = dims {
            return Ok(CachedArtwork {
                variant,
                sha256: hash,
                path,
                width,
                height,
            });
        }
    }
    let parsed = validate_artwork_url(url)?;
    let bytes = download_capped(client, parsed, MAX_ARTWORK_BYTES).await?;
    let data_dir = data_dir.to_path_buf();
    let key = url.as_bytes().to_vec();
    tokio::task::spawn_blocking(move || cache_image_bytes(&data_dir, variant, &key, &bytes))
        .await
        .context("artwork decode task panicked")?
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
        .map_err(|err| anyhow!("artwork fetch returned an error status: {}", err.without_url()))?;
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

/// Public-IP-only DNS resolver backed by [`velvet_proto::net::is_public_ip`].
struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| is_public_ip(addr.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} resolved only to non-public addresses").into());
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
    write_atomic(&path, &encoded)?;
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
    let img = open_cached(path)
        .with_context(|| format!("failed to decode cached artwork {}", path.display()))?;
    Ok(extract_adaptive_palette(&img))
}

pub fn extract_adaptive_palette(img: &DynamicImage) -> AdaptivePalette {
    let rgba = img.to_rgba8();
    let width = rgba.width();
    let height = rgba.height();
    if width == 0 || height == 0 {
        return AdaptivePalette::default();
    }

    let sample_count = width as u64 * height as u64;
    let step = ((sample_count / 12_000).max(1) as f64).sqrt().ceil() as u32;
    let mut buckets: HashMap<(u8, u8, u8), Bucket> = HashMap::new();
    let mut total_weight = 0.0f32;
    let mut average = [0.0f32; 3];

    for y in (0..height).step_by(step as usize) {
        for x in (0..width).step_by(step as usize) {
            let px = rgba.get_pixel(x, y).0;
            if px[3] < 128 {
                continue;
            }
            let (h, s, l) = rgb_to_hsl(px[0], px[1], px[2]);
            let _ = h;
            let vibrance = (0.12 + s).powi(2) * (1.0 - (l - 0.52).abs() * 0.72).max(0.16);
            total_weight += vibrance;
            average[0] += f32::from(px[0]) * vibrance;
            average[1] += f32::from(px[1]) * vibrance;
            average[2] += f32::from(px[2]) * vibrance;
            let key = (px[0] >> 4, px[1] >> 4, px[2] >> 4);
            let bucket = buckets.entry(key).or_default();
            bucket.weight += vibrance;
            bucket.r += f32::from(px[0]) * vibrance;
            bucket.g += f32::from(px[1]) * vibrance;
            bucket.b += f32::from(px[2]) * vibrance;
        }
    }

    let dominant = buckets
        .values()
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
        .or_else(|| {
            (total_weight > 0.0).then(|| {
                [
                    (average[0] / total_weight).round() as u8,
                    (average[1] / total_weight).round() as u8,
                    (average[2] / total_weight).round() as u8,
                ]
            })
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
    let on_focus_rgb = if white_contrast >= black_contrast {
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
                let edge = if ((x / 37) + (y / 53)) % 5 == 0 { 50.0 } else { 0.0 };
                let px = |base: f32| (base + wave + edge + grain).clamp(0.0, 255.0) as u8;
                img.put_pixel(x, y, image::Rgb([px(40.0 + fx * 160.0), px(30.0 + fy * 120.0), px(90.0)]));
            }
        }
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn opaque_variants_encode_jpeg_q84_and_clearlogo_keeps_lossless_alpha_webp() {
        let source = photo_like(1600, 900);
        for variant in [ArtworkVariant::Poster, ArtworkVariant::Landscape, ArtworkVariant::Backdrop] {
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
            *px = if x % 3 == 0 { image::Rgba([250, 250, 250, 255]) } else { image::Rgba([0, 0, 0, 0]) };
        }
        let encoded = encode_artwork(&DynamicImage::ImageRgba8(logo), ArtworkVariant::Clearlogo).unwrap();
        assert_eq!(sniff_content_type(&encoded), "image/webp");
        let back = decode_limited(&encoded).unwrap().to_rgba8();
        assert_eq!(back.get_pixel(1, 0).0[3], 0, "clearlogo transparency survives");
        assert_eq!(back.get_pixel(0, 0).0, [250, 250, 250, 255], "clearlogo is lossless");
    }

    #[test]
    fn sniff_content_type_reads_magic_bytes() {
        assert_eq!(sniff_content_type(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(sniff_content_type(b"RIFF\x10\x00\x00\x00WEBPVP8L"), "image/webp");
        assert_eq!(sniff_content_type(b"\x89PNG\r\n\x1a\n...."), "image/png");
        assert_eq!(sniff_content_type(b"RIFF\x10\x00\x00\x00WAVE"), "application/octet-stream");
        assert_eq!(sniff_content_type(b""), "application/octet-stream");
    }

    #[tokio::test]
    async fn fetch_and_cache_hit_reads_header_only_and_upgrades_legacy_webp_once() {
        let dir = temp_dir("hit");
        let client = public_artwork_client().unwrap();
        let url = "https://image.tmdb.org/t/p/original/velvet-test-hit.jpg";
        // Warm JPEG hit: served from the header, no network (host never resolves in tests).
        let cached = cache_image(&dir, ArtworkVariant::Backdrop, url.as_bytes(), &photo_like(1600, 900)).unwrap();
        let started = std::time::Instant::now();
        for _ in 0..50 {
            let hit = fetch_and_cache(&client, &dir, ArtworkVariant::Backdrop, url).await.unwrap();
            assert_eq!((hit.width, hit.height), (1280, 720));
            assert_eq!(hit.path, cached.path);
        }
        let per_hit = started.elapsed() / 50;
        assert!(per_hit < std::time::Duration::from_millis(5), "cache hit took {per_hit:?}");

        // Legacy lossless WebP backdrop at the same path: transcoded to JPEG in place.
        let legacy = pre_size(&photo_like(1600, 900), ArtworkVariant::Backdrop);
        let legacy_bytes = encode_webp(&legacy).unwrap();
        std::fs::write(&cached.path, &legacy_bytes).unwrap();
        assert!(is_legacy_artwork(&cached.path, ArtworkVariant::Backdrop));
        let hit = fetch_and_cache(&client, &dir, ArtworkVariant::Backdrop, url).await.unwrap();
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
        let bad_path = artwork_cache_path(&dir, ArtworkVariant::Poster, &sha256_hex(bad_url.as_bytes()));
        std::fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
        std::fs::write(&bad_path, [0xFF, 0xD8, 0x00]).unwrap();
        let err = fetch_and_cache(&client, &dir, ArtworkVariant::Poster, bad_url).await.unwrap_err();
        assert!(err.to_string().contains("IP literal"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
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

        let repaired = cache_image_bytes(&dir, ArtworkVariant::Poster, b"corrupt-key", &buf).unwrap();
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
            let expected = if variant.is_opaque() { "image/jpeg" } else { "image/webp" };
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
        assert!(!redirect_allowed(&good, 4), "more than 3 redirect hops must stop");
        assert!(!redirect_allowed(&downgrade, 1));
        assert!(!redirect_allowed(&metadata, 1));
    }

    #[test]
    fn public_ip_filter_rejects_private_and_mapped_ranges() {
        for ip in [
            "127.0.0.1", "10.0.0.1", "172.16.5.4", "192.168.1.1", "169.254.169.254",
            "100.64.0.1", "100.127.255.1", "224.0.0.1", "0.0.0.0", "::1", "fe80::1",
            "fd12::1", "::ffff:10.0.0.1", "::ffff:169.254.169.254",
        ] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} must be rejected");
        }
        for ip in ["1.1.1.1", "151.101.1.1", "2606:4700::1111"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be allowed");
        }
    }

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
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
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
        let err = fetch_and_cache(&client, &dir, ArtworkVariant::Poster, "https://127.0.0.1/x.png")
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
}
