//! Deterministic `VET2` / ETC2 encoder benchmark: speed, quality and burst
//! throughput from one release binary, on a pinned synthetic artwork corpus.
//!
//! ```sh
//! nice -n 10 cargo run -q --release -p velvet-artwork --example etc2_bench
//! nice -n 10 cargo run -q --release -p velvet-artwork --example etc2_bench -- --scalar
//! ```
//!
//! Flags: `--scalar` (force the portable encoder), `--samples N` (timed
//! repetitions, default 9), `--no-burst`, `--per-image`, `--legacy` (the
//! frozen-baseline exhaustive search), `--tune k=v,...`
//! (override [`Etc2Tuning`] fields), `--sweep` (vary each tuning field on its
//! own, one row per value) and `--compare "k=v,..;k=v,.."` (one row per spec).
//!
//! The corpus is generated with integer arithmetic only, so it is identical on
//! every platform; both corpora are pinned by FNV-1a and the run aborts if
//! either drifts. 20 primary images (7 posters 300x450, 7 landscapes 640x360,
//! 6 backdrops 1280x720) cover four archetypes: typography, film grain,
//! anime/cel and gradient/bokeh. 8 held-out images use disjoint seeds,
//! palettes, orientations and frequencies and are never used for tuning.
//!
//! `METRIC name=value` lines:
//!
//! * `corpus_ms`           one pass over the primary corpus (median)
//! * `corpus_min_ms`       fastest pass (the steadier number on a busy machine)
//! * `median_encode_ms`    median per-image container build
//! * `poster_ms` / `landscape_ms` / `backdrop_ms`  median per-image, by variant
//! * `noise_pct`           MAD / median of the corpus samples
//! * `mean_psnr_db` / `p5_psnr_db` / `min_psnr_db`  level-0 RGB PSNR, primary
//! * `smooth_mean_psnr_db` / `smooth_min_psnr_db`   grain + bokeh subset
//! * `heldout_mean_psnr_db` / `heldout_p5_psnr_db`  held-out corpus
//! * `max_block_mse` / `p999_block_mse`             worst 4x4 blocks, primary
//! * `heldout_max_block_mse` / `heldout_p999_block_mse`
//! * `burst20_k2_ms` / `burst20_k4_ms` / `burst20_best_ms` / `burst20_best_k`
//!   wall time to encode 20 posters on K worker threads
//! * `backend_id`          0 = scalar, 1 = avx2, 2 = neon
//! * `pair_evals` / `th_blocks`  deterministic search-work counters
//! * `container_fnv`       FNV-1a over every container (primary, then held-out)

use std::hint::black_box;
use std::time::Instant;

use velvet_artwork::etc2::{
    ETC2_HEADER_BYTES, Etc2Stats, Etc2Tuning, build_container, build_container_tuned, decode_level,
    etc2_backend_id, etc2_level_bytes, parse_container_header,
};

const PRIMARY_FNV: u64 = 0xcc82_d7e9_f0ae_ef2c;
const HELDOUT_FNV: u64 = 0x86bc_df56_0980_8c42;

// ---------------------------------------------------------------------------
// Corpus
// ---------------------------------------------------------------------------

const POSTER: (u32, u32) = (300, 450);
const LANDSCAPE: (u32, u32) = (640, 360);
const BACKDROP: (u32, u32) = (1280, 720);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arch {
    Type,
    Grain,
    Anime,
    Bokeh,
}

#[derive(Clone, Copy, Debug)]
struct Spec {
    name: &'static str,
    arch: Arch,
    dim: (u32, u32),
    seed: u32,
    /// Orientation as a fixed-point unit vector (cos, sin) * 256.
    dir: (i32, i32),
    /// Archetype-specific frequency / density knob.
    freq: u32,
    pal: usize,
    /// Soften passes 0..=2 (mimics Lanczos presize + JPEG q84 4:2:0).
    soft: u8,
}

#[allow(clippy::too_many_arguments)]
const fn s(
    name: &'static str,
    arch: Arch,
    dim: (u32, u32),
    seed: u32,
    dir: (i32, i32),
    freq: u32,
    pal: usize,
    soft: u8,
) -> Spec {
    Spec {
        name,
        arch,
        dim,
        seed,
        dir,
        freq,
        pal,
        soft,
    }
}

const PRIMARY: [Spec; 20] = [
    s(
        "type_p_ivory_obsidian",
        Arch::Type,
        POSTER,
        101,
        (256, 0),
        3,
        0,
        1,
    ),
    s(
        "type_p_red_black",
        Arch::Type,
        POSTER,
        102,
        (0, 256),
        2,
        1,
        0,
    ),
    s(
        "type_p_yellow_blue",
        Arch::Type,
        POSTER,
        103,
        (181, 181),
        4,
        2,
        1,
    ),
    s(
        "type_l_white_teal",
        Arch::Type,
        LANDSCAPE,
        104,
        (256, 0),
        3,
        3,
        1,
    ),
    s(
        "type_b_title_card",
        Arch::Type,
        BACKDROP,
        105,
        (222, 128),
        2,
        0,
        2,
    ),
    s("grain_p_noir", Arch::Grain, POSTER, 201, (256, 0), 5, 0, 1),
    s(
        "grain_l_teal_orange",
        Arch::Grain,
        LANDSCAPE,
        202,
        (181, 181),
        8,
        1,
        0,
    ),
    s(
        "grain_l_sodium",
        Arch::Grain,
        LANDSCAPE,
        203,
        (0, 256),
        3,
        2,
        0,
    ),
    s(
        "grain_b_night",
        Arch::Grain,
        BACKDROP,
        204,
        (222, 128),
        6,
        0,
        1,
    ),
    s(
        "grain_b_fog",
        Arch::Grain,
        BACKDROP,
        205,
        (256, 0),
        10,
        3,
        1,
    ),
    s(
        "anime_p_primaries",
        Arch::Anime,
        POSTER,
        301,
        (181, 181),
        5,
        0,
        1,
    ),
    s(
        "anime_p_pastel",
        Arch::Anime,
        POSTER,
        302,
        (0, 256),
        7,
        1,
        1,
    ),
    s(
        "anime_l_action",
        Arch::Anime,
        LANDSCAPE,
        303,
        (222, -128),
        6,
        2,
        0,
    ),
    s(
        "anime_l_sunset",
        Arch::Anime,
        LANDSCAPE,
        304,
        (256, 0),
        4,
        3,
        1,
    ),
    s(
        "anime_b_keyart",
        Arch::Anime,
        BACKDROP,
        305,
        (128, 222),
        5,
        0,
        2,
    ),
    s("bokeh_p_amber", Arch::Bokeh, POSTER, 401, (0, 256), 6, 0, 1),
    s(
        "bokeh_l_city",
        Arch::Bokeh,
        LANDSCAPE,
        402,
        (181, 181),
        9,
        1,
        1,
    ),
    s(
        "bokeh_l_dawn",
        Arch::Bokeh,
        LANDSCAPE,
        403,
        (256, 0),
        3,
        2,
        0,
    ),
    s(
        "bokeh_b_neon_rain",
        Arch::Bokeh,
        BACKDROP,
        404,
        (222, 128),
        12,
        3,
        2,
    ),
    s("bokeh_b_sky", Arch::Bokeh, BACKDROP, 405, (0, 256), 2, 2, 1),
];

/// Held-out: disjoint seeds, palettes 4..=5, orientations and frequencies not used above.
const HELDOUT: [Spec; 8] = [
    s(
        "ho_type_p_mint_plum",
        Arch::Type,
        POSTER,
        9101,
        (111, 231),
        5,
        4,
        1,
    ),
    s(
        "ho_type_l_orange_ink",
        Arch::Type,
        LANDSCAPE,
        9102,
        (-181, 181),
        2,
        5,
        0,
    ),
    s(
        "ho_grain_p_green",
        Arch::Grain,
        POSTER,
        9201,
        (-128, 222),
        7,
        4,
        0,
    ),
    s(
        "ho_grain_b_magenta",
        Arch::Grain,
        BACKDROP,
        9202,
        (111, 231),
        2,
        5,
        2,
    ),
    s(
        "ho_anime_l_cyber",
        Arch::Anime,
        LANDSCAPE,
        9301,
        (-222, 128),
        8,
        4,
        1,
    ),
    s(
        "ho_anime_b_forest",
        Arch::Anime,
        BACKDROP,
        9302,
        (64, 248),
        3,
        5,
        1,
    ),
    s(
        "ho_bokeh_p_violet",
        Arch::Bokeh,
        POSTER,
        9401,
        (248, 64),
        14,
        4,
        0,
    ),
    s(
        "ho_bokeh_l_ember",
        Arch::Bokeh,
        LANDSCAPE,
        9402,
        (-111, 231),
        5,
        5,
        1,
    ),
];

type C = [i32; 3];

fn h2(x: u32, y: u32, sd: u32) -> u32 {
    let mut v = u64::from(x).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(y).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ u64::from(sd).wrapping_mul(0x1656_67B1_9E37_79F9);
    v ^= v >> 32;
    v = v.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    v ^= v >> 32;
    v = v.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    v ^= v >> 32;
    v as u32
}

fn isqrt(v: i64) -> i64 {
    if v <= 0 { 0 } else { v.isqrt() }
}

/// Smooth value noise, 0..=255.
fn vnoise(x: i32, y: i32, cell: i32, sd: u32) -> i32 {
    let cell = cell.max(1);
    let (gx, gy) = (x.div_euclid(cell), y.div_euclid(cell));
    let fx = x.rem_euclid(cell) * 256 / cell;
    let fy = y.rem_euclid(cell) * 256 / cell;
    let sm = |t: i32| t * t * (768 - 2 * t) / 65536;
    let (sx, sy) = (sm(fx), sm(fy));
    let c = |ix: i32, iy: i32| (h2(ix as u32, iy as u32, sd) & 255) as i32;
    let a = c(gx, gy) * (256 - sx) + c(gx + 1, gy) * sx;
    let b = c(gx, gy + 1) * (256 - sx) + c(gx + 1, gy + 1) * sx;
    (a * (256 - sy) + b * sy) >> 16
}

fn fbm(x: i32, y: i32, cell: i32, oct: u32, sd: u32) -> i32 {
    let (mut sum, mut wsum) = (0, 0);
    for o in 0..oct {
        let w = 1 << (oct - 1 - o);
        sum += vnoise(x, y, (cell >> o).max(1), sd + o * 7919) * w;
        wsum += w;
    }
    sum / wsum
}

fn mix(a: C, b: C, t: i32) -> C {
    let t = t.clamp(0, 256);
    std::array::from_fn(|i| (a[i] * (256 - t) + b[i] * t) >> 8)
}

struct Img {
    w: i32,
    h: i32,
    px: Vec<C>,
}

impl Img {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w: w as i32,
            h: h as i32,
            px: vec![[0; 3]; (w * h) as usize],
        }
    }

    fn at(&mut self, x: i32, y: i32) -> &mut C {
        &mut self.px[(y * self.w + x) as usize]
    }

    /// Blend `c` with 0..=256 coverage.
    fn blend(&mut self, x: i32, y: i32, c: C, cov: i32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || cov <= 0 {
            return;
        }
        let p = self.at(x, y);
        *p = mix(*p, c, cov);
    }

    fn soften(&mut self, strength: u8) {
        for _ in 0..strength {
            let src = self.px.clone();
            let (w, h) = (self.w, self.h);
            let g = |x: i32, y: i32| src[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize];
            for y in 0..h {
                for x in 0..w {
                    let mut acc = [0i32; 3];
                    for (dy, wy) in [(-1, 1), (0, 2), (1, 1)] {
                        for (dx, wx) in [(-1, 1), (0, 2), (1, 1)] {
                            let p = g(x + dx, y + dy);
                            for c in 0..3 {
                                acc[c] += p[c] * wx * wy;
                            }
                        }
                    }
                    // 50% blend of the 1-2-1 binomial with the original.
                    let o = src[(y * w + x) as usize];
                    self.px[(y * w + x) as usize] =
                        std::array::from_fn(|c| (acc[c] + 16 * o[c] + 16) >> 5);
                }
            }
        }
    }

    fn into_rgb(self) -> Vec<u8> {
        self.px
            .iter()
            .flat_map(|p| p.map(|v| v.clamp(0, 255) as u8))
            .collect()
    }
}

/// Anti-aliased thick segment in 1/16 px fixed-point (3x3 supersampling).
fn stroke(img: &mut Img, a: (i32, i32), b: (i32, i32), r: i32, c: C) {
    let (x0, x1) = ((a.0.min(b.0) - r) >> 4, (a.0.max(b.0) + r + 15) >> 4);
    let (y0, y1) = ((a.1.min(b.1) - r) >> 4, (a.1.max(b.1) + r + 15) >> 4);
    let (dx, dy) = (i64::from(b.0 - a.0), i64::from(b.1 - a.1));
    let len2 = dx * dx + dy * dy;
    let r2 = i64::from(r) * i64::from(r);
    for y in y0.max(0)..=y1.min(img.h - 1) {
        for x in x0.max(0)..=x1.min(img.w - 1) {
            let mut hit = 0;
            for sy in [3, 8, 13] {
                for sx in [3, 8, 13] {
                    let (px, py) = (i64::from(x * 16 + sx - a.0), i64::from(y * 16 + sy - a.1));
                    let t = px * dx + py * dy;
                    let inside = if t <= 0 || len2 == 0 {
                        px * px + py * py <= r2
                    } else if t >= len2 {
                        let (qx, qy) = (px - dx, py - dy);
                        qx * qx + qy * qy <= r2
                    } else {
                        let cr = px * dy - py * dx;
                        cr * cr <= r2 * len2
                    };
                    hit += i32::from(inside);
                }
            }
            img.blend(x, y, c, hit * 256 / 9);
        }
    }
}

type Seg = ((i32, i32), (i32, i32));

/// Stroke font on a 4x6 grid.
fn glyph(ch: u8) -> &'static [Seg] {
    match ch {
        b'V' => &[((0, 0), (2, 6)), ((4, 0), (2, 6))],
        b'E' => &[
            ((0, 0), (0, 6)),
            ((0, 0), (4, 0)),
            ((0, 3), (3, 3)),
            ((0, 6), (4, 6)),
        ],
        b'L' => &[((0, 0), (0, 6)), ((0, 6), (4, 6))],
        b'T' => &[((0, 0), (4, 0)), ((2, 0), (2, 6))],
        b'A' => &[((0, 6), (2, 0)), ((2, 0), (4, 6)), ((1, 4), (3, 4))],
        b'N' => &[((0, 6), (0, 0)), ((0, 0), (4, 6)), ((4, 6), (4, 0))],
        b'X' => &[((0, 0), (4, 6)), ((4, 0), (0, 6))],
        b'K' => &[((0, 0), (0, 6)), ((4, 0), (0, 3)), ((0, 3), (4, 6))],
        b'M' => &[
            ((0, 6), (0, 0)),
            ((0, 0), (2, 3)),
            ((2, 3), (4, 0)),
            ((4, 0), (4, 6)),
        ],
        b'H' => &[((0, 0), (0, 6)), ((4, 0), (4, 6)), ((0, 3), (4, 3))],
        b'I' => &[((2, 0), (2, 6)), ((1, 0), (3, 0)), ((1, 6), (3, 6))],
        b'Z' => &[((0, 0), (4, 0)), ((4, 0), (0, 6)), ((0, 6), (4, 6))],
        b'Y' => &[((0, 0), (2, 3)), ((4, 0), (2, 3)), ((2, 3), (2, 6))],
        b'O' => &[
            ((1, 0), (3, 0)),
            ((3, 0), (4, 1)),
            ((4, 1), (4, 5)),
            ((4, 5), (3, 6)),
            ((3, 6), (1, 6)),
            ((1, 6), (0, 5)),
            ((0, 5), (0, 1)),
            ((0, 1), (1, 0)),
        ],
        b'S' => &[
            ((4, 1), (3, 0)),
            ((3, 0), (1, 0)),
            ((1, 0), (0, 1)),
            ((0, 1), (0, 2)),
            ((0, 2), (4, 4)),
            ((4, 4), (4, 5)),
            ((4, 5), (3, 6)),
            ((3, 6), (1, 6)),
            ((1, 6), (0, 5)),
        ],
        b'R' => &[
            ((0, 0), (0, 6)),
            ((0, 0), (3, 0)),
            ((3, 0), (4, 1)),
            ((4, 1), (4, 2)),
            ((4, 2), (3, 3)),
            ((3, 3), (0, 3)),
            ((2, 3), (4, 6)),
        ],
        _ => &[],
    }
}

/// Draw text with cell size `u` (1/16 px per grid unit) and stroke radius `r`.
fn text(img: &mut Img, s: &[u8], x: i32, y: i32, u: i32, r: i32, c: C) {
    let mut pen = x;
    for &ch in s {
        for &(a, b) in glyph(ch) {
            stroke(
                img,
                (pen + a.0 * u, y + a.1 * u),
                (pen + b.0 * u, y + b.1 * u),
                r,
                c,
            );
        }
        pen += 6 * u;
    }
}

const WORDS: [&[u8]; 8] = [
    b"VELVET",
    b"NOIR",
    b"THE LAST ARK",
    b"SOLARIS",
    b"KINO",
    b"ZENITH",
    b"MARATHON",
    b"EXILE",
];

/// (ink, field A, field B, accent)
const TYPE_PAL: [[C; 4]; 6] = [
    [[242, 239, 234], [10, 9, 8], [28, 25, 23], [92, 20, 32]],
    [[214, 24, 30], [0, 0, 0], [22, 4, 6], [240, 240, 240]],
    [
        [250, 214, 40],
        [12, 32, 110],
        [30, 70, 170],
        [255, 255, 255],
    ],
    [[255, 255, 255], [8, 70, 78], [20, 120, 124], [250, 180, 60]],
    [[170, 240, 205], [48, 14, 56], [84, 30, 92], [255, 235, 160]],
    [[255, 140, 20], [14, 16, 30], [36, 40, 66], [230, 230, 250]],
];

fn gen_type(sp: Spec) -> Img {
    let (w, h) = sp.dim;
    let mut img = Img::new(w, h);
    let pal = TYPE_PAL[sp.pal % TYPE_PAL.len()];
    let span = (w as i32 * sp.dir.0.abs() + h as i32 * sp.dir.1.abs()) >> 8;
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let u = ((x * sp.dir.0 + y * sp.dir.1) >> 8).rem_euclid(span.max(1));
            let n = fbm(x, y, (w as i32 / 3).max(8), 3, sp.seed) - 128;
            *img.at(x, y) = mix(pal[1], pal[2], u * 256 / span.max(1) + n / 2);
        }
    }
    let unit = (w.min(h) as i32 * 16) / 90; // 1/16 px
    // Accent rule behind the title.
    let band_y = h as i32 * 16 * 3 / 10;
    stroke(
        &mut img,
        (unit * 4, band_y),
        (w as i32 * 16 - unit * 4, band_y),
        unit / 5,
        pal[3],
    );
    // Title line(s): large strokes.
    let mut y = h as i32 * 16 / 8;
    for line in 0..sp.freq.min(5) {
        let word = WORDS[((sp.seed + line) as usize) % WORDS.len()];
        let cell = (unit * (9 - 2 * line as i32).max(2)) / 2;
        let ink = if line % 3 == 2 { pal[3] } else { pal[0] };
        text(
            &mut img,
            word,
            unit * 4,
            y,
            cell,
            (cell * 2 / 5).max(8),
            ink,
        );
        y += cell * 8;
    }
    // Billing block: many rows of tiny condensed credits near the bottom.
    let rows = 3 + sp.freq as i32;
    for row in 0..rows {
        let yy = h as i32 * 16 * 8 / 10 + row * 34 * unit / 16;
        let mut xx = unit * 3;
        let mut k = 0;
        while xx < w as i32 * 16 - unit * 6 {
            let word = WORDS[(h2(row as u32, k, sp.seed) as usize) % WORDS.len()];
            text(
                &mut img,
                word,
                xx,
                yy,
                unit / 5,
                (unit / 14).max(5),
                mix(pal[0], pal[1], 70),
            );
            xx += (word.len() as i32 * 6 + 3) * unit / 5;
            k += 1;
        }
    }
    img.soften(sp.soft);
    img
}

/// (shadow tint, highlight tint)
const GRAIN_PAL: [[C; 2]; 6] = [
    [[6, 7, 9], [150, 150, 156]],
    [[4, 26, 34], [236, 150, 84]],
    [[10, 6, 2], [232, 170, 70]],
    [[30, 34, 40], [176, 186, 196]],
    [[4, 14, 6], [120, 190, 120]],
    [[16, 2, 20], [214, 80, 190]],
];

fn gen_grain(sp: Spec) -> Img {
    let (w, h) = sp.dim;
    let mut img = Img::new(w, h);
    let pal = GRAIN_PAL[sp.pal % GRAIN_PAL.len()];
    let amp = 2 + sp.freq as i32; // grain sigma in 8-bit levels
    let (cx, cy) = (w as i32 / 2, h as i32 / 2);
    let maxd2 = i64::from(cx) * i64::from(cx) + i64::from(cy) * i64::from(cy);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let u = (x * sp.dir.0 + y * sp.dir.1) >> 8;
            let v = (y * sp.dir.0 - x * sp.dir.1) >> 8;
            let base = fbm(u, v * 2, (w as i32 / 4).max(8), 4, sp.seed);
            // Dark-biased exposure curve and vignette.
            let d2 = i64::from(x - cx).pow(2) + i64::from(y - cy).pow(2);
            let vig = 256 - (d2 * 150 / maxd2.max(1)) as i32;
            let luma = (base * base / 255) * vig / 256;
            let mut p = mix(pal[0], pal[1], luma);
            let hh = h2(x as u32, y as u32, sp.seed ^ 0xA5A5);
            let g1 = (hh & 255) as i32
                + ((hh >> 8) & 255) as i32
                + ((hh >> 16) & 255) as i32
                + (hh >> 24) as i32
                - 510;
            let h3 = h2(x as u32 / 2, y as u32 / 2, sp.seed ^ 0x5A5A);
            let g2 = (h3 & 255) as i32 + ((h3 >> 8) & 255) as i32 - 255;
            // Luma grain (sigma ~= amp) is stronger in mid-tones; small chroma grain.
            let gain = amp * (96 + luma.min(160)) / 256;
            let g = (2 * g1 * gain / 148 + g2 * gain / 104) / 3;
            let hc = h2(x as u32, y as u32, sp.seed ^ 0x3C3C);
            for (c, ch) in p.iter_mut().enumerate() {
                let chroma = ((hc >> (8 * c)) & 255) as i32 - 128;
                *ch += g + chroma * gain / 512;
            }
            *img.at(x, y) = p;
        }
    }
    img.soften(sp.soft);
    img
}

const ANIME_PAL: [[C; 6]; 6] = [
    [
        [230, 30, 40],
        [20, 90, 230],
        [250, 220, 30],
        [30, 180, 90],
        [250, 250, 250],
        [250, 130, 20],
    ],
    [
        [250, 180, 200],
        [170, 210, 250],
        [250, 240, 190],
        [190, 240, 210],
        [220, 190, 250],
        [255, 255, 255],
    ],
    [
        [255, 60, 0],
        [10, 10, 40],
        [255, 220, 0],
        [0, 200, 255],
        [240, 240, 240],
        [150, 0, 200],
    ],
    [
        [255, 120, 60],
        [250, 80, 110],
        [80, 40, 120],
        [255, 200, 100],
        [40, 20, 70],
        [255, 240, 220],
    ],
    [
        [0, 255, 220],
        [255, 0, 150],
        [20, 10, 50],
        [120, 60, 255],
        [250, 250, 80],
        [10, 200, 120],
    ],
    [
        [40, 120, 50],
        [130, 190, 60],
        [20, 60, 40],
        [230, 220, 150],
        [90, 60, 30],
        [180, 230, 250],
    ],
];

fn gen_anime(sp: Spec) -> Img {
    let (w, h) = sp.dim;
    let mut img = Img::new(w, h);
    let pal = ANIME_PAL[sp.pal % ANIME_PAL.len()];
    let cell = (w.min(h) as i32 / sp.freq as i32).max(12); // px per Voronoi cell
    let line = 16 + cell / 6; // outline half-width, 1/16 px
    let site = |gx: i32, gy: i32| -> (i32, i32) {
        let hh = h2(gx as u32, gy as u32, sp.seed);
        (
            gx * cell * 16 + (hh & 0xFFFF) as i32 % (cell * 16),
            gy * cell * 16 + (hh >> 16) as i32 % (cell * 16),
        )
    };
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut acc = [0i32; 3];
            for (sx, sy) in [(4, 4), (12, 4), (4, 12), (12, 12)] {
                let (px, py) = (x * 16 + sx, y * 16 + sy);
                let (gx, gy) = (px.div_euclid(cell * 16), py.div_euclid(cell * 16));
                let (mut d1, mut d2, mut id, mut sxy) = (i64::MAX, i64::MAX, 0u32, (0, 0));
                for oy in -1..=1 {
                    for ox in -1..=1 {
                        let st = site(gx + ox, gy + oy);
                        let d = i64::from(px - st.0).pow(2) + i64::from(py - st.1).pow(2);
                        if d < d1 {
                            d2 = d1;
                            d1 = d;
                            id = h2((gx + ox) as u32, (gy + oy) as u32, sp.seed ^ 0x77);
                            sxy = st;
                        } else if d < d2 {
                            d2 = d;
                        }
                    }
                }
                let edge = isqrt(d2) - isqrt(d1);
                let mut c = pal[(id as usize) % pal.len()];
                // Two-tone cel shading split along the light direction.
                let lit = (px - sxy.0) * sp.dir.0 + (py - sxy.1) * sp.dir.1;
                if lit > ((id >> 8) & 0x3FF) as i32 * cell / 8 {
                    c = mix(c, [0, 0, 0], 70);
                }
                // Hard specular ellipse.
                let (hx, hy) = (
                    i64::from(px - sxy.0 + cell * 3),
                    i64::from(py - sxy.1 + cell * 3),
                );
                if (id >> 20) & 3 == 0 && hx * hx + 4 * hy * hy < i64::from(cell * 2).pow(2) {
                    c = [255, 255, 255];
                }
                // Speed lines across a quarter of the cells.
                if (id >> 24) & 3 == 1 {
                    let v = (py * sp.dir.0 - px * sp.dir.1) >> 8;
                    if v.rem_euclid(cell * 3) < 20 {
                        c = mix(c, [255, 255, 255], 200);
                    }
                }
                if edge < i64::from(line) {
                    c = [12, 10, 14];
                }
                for i in 0..3 {
                    acc[i] += c[i];
                }
            }
            *img.at(x, y) = acc.map(|v| v / 4);
        }
    }
    img.soften(sp.soft);
    img
}

/// (stop0, stop1, stop2, bokeh tint)
const BOKEH_PAL: [[C; 4]; 6] = [
    [[20, 8, 4], [120, 60, 14], [250, 190, 90], [255, 220, 150]],
    [[6, 10, 30], [30, 40, 100], [120, 60, 140], [255, 200, 240]],
    [
        [40, 60, 120],
        [250, 170, 130],
        [255, 240, 200],
        [255, 255, 255],
    ],
    [[2, 4, 12], [10, 40, 60], [200, 30, 120], [60, 230, 250]],
    [[14, 4, 40], [90, 30, 160], [220, 150, 250], [250, 230, 255]],
    [[8, 2, 0], [150, 30, 4], [250, 120, 20], [255, 210, 120]],
];

fn gen_bokeh(sp: Spec) -> Img {
    let (w, h) = sp.dim;
    let mut img = Img::new(w, h);
    let pal = BOKEH_PAL[sp.pal % BOKEH_PAL.len()];
    let span = ((w as i32 * sp.dir.0.abs() + h as i32 * sp.dir.1.abs()) >> 8).max(1);
    let off = if sp.dir.0 < 0 {
        -(w as i32 * sp.dir.0) >> 8
    } else {
        0
    } + if sp.dir.1 < 0 {
        -(h as i32 * sp.dir.1) >> 8
    } else {
        0
    };
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            // 3-stop gradient in 1/256 steps, evaluated at sub-level precision.
            let u = (((x * sp.dir.0 + y * sp.dir.1) >> 8) + off) * 512 / span;
            let c = if u < 256 {
                mix(pal[0], pal[1], u)
            } else {
                mix(pal[1], pal[2], u - 256)
            };
            let n = fbm(x, y, (w as i32 / 2).max(8), 2, sp.seed) - 128;
            *img.at(x, y) = c.map(|v| v + n / 10);
        }
    }
    let unit = w.min(h) as i32 / 30;
    for k in 0..sp.freq * 4 {
        let hh = h2(k, 17, sp.seed);
        let (cx, cy) = (
            (hh & 0xFFFF) as i32 % w as i32,
            (hh >> 16) as i32 % h as i32,
        );
        let hr = h2(k, 29, sp.seed);
        let r = unit + (hr & 0xFF) as i32 * unit * 3 / 255;
        let alpha = 40 + ((hr >> 8) & 0x7F) as i32;
        let tint = mix(pal[3], pal[2], ((hr >> 16) & 0xFF) as i32);
        for y in (cy - r - 2).max(0)..(cy + r + 3).min(h as i32) {
            for x in (cx - r - 2).max(0)..(cx + r + 3).min(w as i32) {
                // Distance in 1/16 px.
                let d = isqrt((i64::from(x - cx).pow(2) + i64::from(y - cy).pow(2)) * 256);
                let edge = (i64::from(r) * 16 - d).clamp(0, 32) as i32; // 2px soft falloff
                let rim = if (i64::from(r) * 16 - d).abs() < 24 {
                    40
                } else {
                    0
                };
                let cov = edge * (alpha + rim) / 32;
                let p = img.at(x, y);
                *p = std::array::from_fn(|i| p[i] + tint[i] * cov / 256);
            }
        }
    }
    img.soften(sp.soft);
    img
}

fn generate(sp: Spec) -> Vec<u8> {
    match sp.arch {
        Arch::Type => gen_type(sp),
        Arch::Grain => gen_grain(sp),
        Arch::Anime => gen_anime(sp),
        Arch::Bokeh => gen_bokeh(sp),
    }
    .into_rgb()
}

fn fnv1a<'a>(chunks: impl IntoIterator<Item = &'a Vec<u8>>) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for chunk in chunks {
        for &b in chunk {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3);
        }
    }
    hash
}

// ---------------------------------------------------------------------------
// Measurement
// ---------------------------------------------------------------------------

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn mad_pct(v: &[f64]) -> f64 {
    let m = median(v.to_vec());
    100.0 * median(v.iter().map(|x| (x - m).abs()).collect()) / m
}

/// One warmup call, then `reps` timed calls, in ms.
fn samples_ms(reps: usize, mut f: impl FnMut()) -> Vec<f64> {
    f();
    (0..reps)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed().as_secs_f64() * 1e3
        })
        .collect()
}

/// (median ms, MAD %) of `reps` timed calls.
fn time_ms(reps: usize, f: impl FnMut()) -> (f64, f64) {
    let samples = samples_ms(reps, f);
    (median(samples.clone()), mad_pct(&samples))
}

fn psnr(mse: f64) -> f64 {
    10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10()
}

struct Quality {
    psnr: f64,
    block_mse: Vec<f32>,
}

/// Level-0 quality: unweighted RGB MSE over in-bounds pixels and per 4x4 block.
fn quality(rgb: &[u8], (w, h): (u32, u32), container: &[u8]) -> Quality {
    let l0 = etc2_level_bytes(w, h).unwrap();
    let encoded = &container[ETC2_HEADER_BYTES..ETC2_HEADER_BYTES + l0];
    let decoded = decode_level(encoded, w, h).unwrap();
    let (w, h) = (w as usize, h as usize);
    let bx = w.div_ceil(4);
    let mut sse = vec![0u32; bx * h.div_ceil(4)];
    let mut count = vec![0u32; sse.len()];
    let mut total = 0u64;
    for y in 0..h {
        for x in 0..w {
            let o = (y * w + x) * 3;
            let e: u32 = (0..3)
                .map(|c| (i32::from(rgb[o + c]) - i32::from(decoded[o + c])).pow(2) as u32)
                .sum();
            sse[(y / 4) * bx + x / 4] += e;
            count[(y / 4) * bx + x / 4] += 3;
            total += u64::from(e);
        }
    }
    Quality {
        psnr: psnr(total as f64 / (w * h * 3) as f64),
        block_mse: sse
            .iter()
            .zip(&count)
            .map(|(&s, &c)| s as f32 / c as f32)
            .collect(),
    }
}

#[derive(Clone, Copy)]
struct Summary {
    mean: f64,
    p5: f64,
    min: f64,
    max_block: f64,
    p999_block: f64,
}

fn summarize<'a>(qs: impl IntoIterator<Item = &'a Quality>) -> Summary {
    let qs: Vec<&Quality> = qs.into_iter().collect();
    let mut ps: Vec<f64> = qs.iter().map(|q| q.psnr).collect();
    ps.sort_by(f64::total_cmp);
    let n = ps.len();
    // Linear-interpolated percentile (type 7), so p5 is not just the minimum at n = 20.
    let pos = 0.05 * (n - 1) as f64;
    let (lo, frac) = (pos.floor() as usize, pos.fract());
    let p5 = ps[lo] * (1.0 - frac) + ps[(lo + 1).min(n - 1)] * frac;
    let mut blocks: Vec<f32> = qs
        .iter()
        .flat_map(|q| q.block_mse.iter().copied())
        .collect();
    blocks.sort_by(f32::total_cmp);
    let nb = blocks.len();
    Summary {
        mean: ps.iter().sum::<f64>() / n as f64,
        p5,
        min: ps[0],
        max_block: f64::from(blocks[nb - 1]),
        p999_block: f64::from(blocks[(nb as f64 * 0.999) as usize]),
    }
}

struct Corpus {
    specs: &'static [Spec],
    images: Vec<Vec<u8>>,
}

impl Corpus {
    fn new(specs: &'static [Spec]) -> Self {
        Self {
            specs,
            images: specs.iter().map(|&sp| generate(sp)).collect(),
        }
    }

    fn iter(&self) -> impl Iterator<Item = (&Spec, &Vec<u8>)> {
        self.specs.iter().zip(&self.images)
    }
}

fn mips(sp: &Spec) -> bool {
    sp.dim != BACKDROP
}

fn encode(sp: &Spec, rgb: &[u8], tuning: &Etc2Tuning, stats: &mut Etc2Stats) -> Vec<u8> {
    build_container_tuned(rgb, sp.dim.0, sp.dim.1, mips(sp), tuning, stats).unwrap()
}

struct Evaluation {
    primary: Summary,
    smooth: Summary,
    heldout: Summary,
    stats: Etc2Stats,
    container_fnv: u64,
}

/// Encode both corpora once and score them (no timing).
fn evaluate(primary: &Corpus, heldout: &Corpus, tuning: &Etc2Tuning) -> Evaluation {
    let mut stats = Etc2Stats::default();
    let mut containers = Vec::new();
    let mut score = |corpus: &Corpus| -> Vec<Quality> {
        corpus
            .iter()
            .map(|(sp, rgb)| {
                let container = encode(sp, rgb, tuning, &mut stats);
                assert!(parse_container_header(&container).is_some());
                let q = quality(rgb, sp.dim, &container);
                containers.push(container);
                q
            })
            .collect()
    };
    let qp = score(primary);
    let qh = score(heldout);
    let smooth = primary
        .specs
        .iter()
        .zip(&qp)
        .filter(|(sp, _)| matches!(sp.arch, Arch::Grain | Arch::Bokeh))
        .map(|(_, q)| q);
    Evaluation {
        primary: summarize(&qp),
        smooth: summarize(smooth),
        heldout: summarize(&qh),
        stats,
        container_fnv: fnv1a(&containers),
    }
}

fn corpus_pass(corpus: &Corpus, tuning: &Etc2Tuning) {
    let mut stats = Etc2Stats::default();
    for (sp, rgb) in corpus.iter() {
        black_box(encode(sp, black_box(rgb), tuning, &mut stats));
    }
}

/// Wall time for 20 posters drained by `k` worker threads (encode only).
fn burst20(primary: &Corpus, tuning: &Etc2Tuning, k: usize, runs: usize) -> f64 {
    let distinct: Vec<(&Spec, &Vec<u8>)> =
        primary.iter().filter(|(sp, _)| sp.dim == POSTER).collect();
    let posters: Vec<(&Spec, &Vec<u8>)> = distinct.iter().copied().cycle().take(20).collect();
    let run = || {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let start = Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..k {
                scope.spawn(|| {
                    let mut stats = Etc2Stats::default();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((sp, rgb)) = posters.get(i) else {
                            break;
                        };
                        black_box(encode(sp, rgb, tuning, &mut stats));
                    }
                });
            }
        });
        start.elapsed().as_secs_f64() * 1e3
    };
    run();
    median((0..runs).map(|_| run()).collect())
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

fn apply_tune(tuning: &mut Etc2Tuning, spec: &str) {
    for pair in spec.split(',').filter(|p| !p.is_empty()) {
        let (key, value) = pair
            .split_once('=')
            .unwrap_or_else(|| panic!("--tune expects key=value, got `{pair}`"));
        let v: i64 = value
            .parse()
            .unwrap_or_else(|_| panic!("--tune {key}: `{value}` is not an integer"));
        set_field(tuning, key, v);
    }
}

fn set_field(tuning: &mut Etc2Tuning, key: &str, v: i64) {
    match key {
        "planar_exit" => tuning.planar_exit = v,
        "narrow_tier" => tuning.narrow_tier = v,
        "diff_exit" => tuning.diff_exit = v,
        "th_trigger" => tuning.th_trigger = v,
        "kmeans_iters" => tuning.kmeans_iters = v as u8,
        "skip_individual" => tuning.skip_individual = v as u8,
        "flip_margin_pct" => tuning.flip_margin_pct = v as u32,
        "flip_wide_only" => tuning.flip_wide_only = v != 0,
        "replicate_edges" => tuning.replicate_edges = v != 0,
        other => panic!("unknown tuning field `{other}`"),
    }
}

fn describe(t: &Etc2Tuning) -> String {
    format!(
        "planar_exit={} narrow_tier={} diff_exit={} th_trigger={} kmeans_iters={} \
         skip_individual={} flip_margin_pct={} flip_wide_only={} replicate_edges={}",
        t.planar_exit,
        t.narrow_tier,
        t.diff_exit,
        t.th_trigger,
        t.kmeans_iters,
        t.skip_individual,
        t.flip_margin_pct,
        u8::from(t.flip_wide_only),
        u8::from(t.replicate_edges)
    )
}

/// Print one comparison row per candidate; the first is the reference.
///
/// Timing passes are interleaved across candidates and the fastest pass of
/// each is reported, so a burst of background load cannot favour one row.
fn compare_rows(primary: &Corpus, heldout: &Corpus, rows: &[(String, Etc2Tuning)], samples: usize) {
    let mut best_ms = vec![f64::MAX; rows.len()];
    for round in 0..=samples {
        for ((_, tuning), best) in rows.iter().zip(&mut best_ms) {
            let start = Instant::now();
            corpus_pass(primary, tuning);
            // Round 0 is the warmup.
            if round > 0 {
                *best = best.min(start.elapsed().as_secs_f64() * 1e3);
            }
        }
    }
    let mut reference: Option<(Evaluation, f64)> = None;
    for ((label, tuning), &ms) in rows.iter().zip(&best_ms) {
        let e = evaluate(primary, heldout, tuning);
        let (dms, dmean, dho) = reference.as_ref().map_or((0.0, 0.0, 0.0), |(r, rms)| {
            (
                100.0 * (ms / rms - 1.0),
                e.primary.mean - r.primary.mean,
                e.heldout.mean - r.heldout.mean,
            )
        });
        println!(
            "{label:<24} min_ms={ms:>7.2} ({dms:+6.1}%) mean={:.3} ({dmean:+.3}) p5={:.3} \
             min={:.3} smooth={:.3}/{:.3} ho_mean={:.3} ({dho:+.3}) ho_p5={:.3} \
             maxblk={:.1}/{:.1} p999={:.1}/{:.1} pair_evals={} th_blocks={}",
            e.primary.mean,
            e.primary.p5,
            e.primary.min,
            e.smooth.mean,
            e.smooth.min,
            e.heldout.mean,
            e.heldout.p5,
            e.primary.max_block,
            e.heldout.max_block,
            e.primary.p999_block,
            e.heldout.p999_block,
            e.stats.pair_evals,
            e.stats.th_blocks,
        );
        reference.get_or_insert((e, ms));
    }
}

/// Coordinate sweep: each axis is varied on its own around `base`.
fn sweep(primary: &Corpus, heldout: &Corpus, base: &Etc2Tuning, samples: usize) {
    const AXES: [(&str, &[i64]); 9] = [
        ("planar_exit", &[30, 35, 40, 45, 50]),
        ("narrow_tier", &[160, 200, 260, 340, 420, 500]),
        ("diff_exit", &[40, 55, 70, 85, 100, 110]),
        ("th_trigger", &[4_000, 6_000, 8_000, 10_000, 12_000]),
        ("kmeans_iters", &[1, 2]),
        ("skip_individual", &[0, 1, 2]),
        ("flip_margin_pct", &[0, 1, 10, 25, 50, 100, 200, 300]),
        ("flip_wide_only", &[0, 1]),
        ("replicate_edges", &[0, 1]),
    ];
    println!("sweep base: {}", describe(base));
    let mut rows = vec![("BASE".to_string(), *base)];
    for (name, values) in AXES {
        for &v in values {
            let mut tuning = *base;
            set_field(&mut tuning, name, v);
            rows.push((format!("{name}={v}"), tuning));
        }
    }
    compare_rows(primary, heldout, &rows, samples);
}

/// Compare `;`-separated `--tune` specs, each applied on top of `base`.
fn compare(primary: &Corpus, heldout: &Corpus, base: &Etc2Tuning, specs: &str, samples: usize) {
    println!("compare base: {}", describe(base));
    let mut rows = vec![("BASE".to_string(), *base)];
    for (i, spec) in specs.split(';').enumerate() {
        let mut tuning = *base;
        apply_tune(&mut tuning, spec);
        println!("#{i}: {spec}");
        rows.push((format!("#{i}"), tuning));
    }
    compare_rows(primary, heldout, &rows, samples);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
    };
    let samples: usize = value("--samples")
        .and_then(|v| v.parse().ok())
        .unwrap_or(9)
        .max(1);
    let mut tuning = if flag("--legacy") {
        Etc2Tuning::LEGACY
    } else {
        Etc2Tuning::DEFAULT
    };
    tuning.force_scalar = flag("--scalar");
    if let Some(spec) = value("--tune") {
        apply_tune(&mut tuning, spec);
    }
    let overridden = flag("--legacy") || value("--tune").is_some();

    let primary = Corpus::new(&PRIMARY);
    let heldout = Corpus::new(&HELDOUT);
    let (fp, fh) = (fnv1a(&primary.images), fnv1a(&heldout.images));
    println!("corpus_fnv primary={fp:016x} heldout={fh:016x}");
    if (fp, fh) != (PRIMARY_FNV, HELDOUT_FNV) {
        eprintln!("corpus drifted from the pinned fingerprints; metrics are not comparable");
        std::process::exit(2);
    }

    if flag("--sweep") {
        sweep(&primary, &heldout, &tuning, samples);
        return;
    }
    if let Some(specs) = value("--compare") {
        compare(&primary, &heldout, &tuning, specs, samples);
        return;
    }

    let eval = evaluate(&primary, &heldout, &tuning);
    if !overridden {
        // The default tuning must be exactly what production callers get,
        // whichever backend encodes it.
        let public: Vec<Vec<u8>> = primary
            .iter()
            .chain(heldout.iter())
            .map(|(sp, rgb)| build_container(rgb, sp.dim.0, sp.dim.1, mips(sp)).unwrap())
            .collect();
        assert_eq!(
            fnv1a(&public),
            eval.container_fnv,
            "tuned default differs from build_container"
        );
    }

    // Per-image timings, grouped by artwork variant.
    let mut per_image = Vec::new();
    let mut noise = 0.0f64;
    for (sp, rgb) in primary.iter() {
        let reps = if sp.dim == BACKDROP {
            samples.div_ceil(2)
        } else {
            samples
        };
        let mut stats = Etc2Stats::default();
        let (ms, mad) = time_ms(reps, || {
            black_box(encode(sp, black_box(rgb), &tuning, &mut stats));
        });
        noise = noise.max(mad);
        per_image.push((sp, ms));
    }
    if flag("--per-image") {
        for (sp, ms) in &per_image {
            let blocks = (sp.dim.0.div_ceil(4) * sp.dim.1.div_ceil(4)) as f64;
            println!(
                "{:<26}{ms:>9.3} ms {:>7.1} ns/l0-block",
                sp.name,
                ms * 1e6 / blocks
            );
        }
    }
    let by_dim = |dim| {
        median(
            per_image
                .iter()
                .filter(|(sp, _)| sp.dim == dim)
                .map(|&(_, ms)| ms)
                .collect(),
        )
    };
    let corpus_samples = samples_ms(samples, || corpus_pass(&primary, &tuning));
    let (corpus_ms, corpus_noise) = (median(corpus_samples.clone()), mad_pct(&corpus_samples));
    let corpus_min_ms = corpus_samples.iter().copied().fold(f64::MAX, f64::min);

    println!("tuning: {}", describe(&tuning));
    println!(
        "primary  mean={:.3} p5={:.3} min={:.3} max_block_mse={:.1} p99.9={:.1}",
        eval.primary.mean,
        eval.primary.p5,
        eval.primary.min,
        eval.primary.max_block,
        eval.primary.p999_block
    );
    println!(
        "smooth   mean={:.3} min={:.3}   (grain + bokeh)",
        eval.smooth.mean, eval.smooth.min
    );
    println!(
        "held-out mean={:.3} p5={:.3} min={:.3} max_block_mse={:.1} p99.9={:.1}",
        eval.heldout.mean,
        eval.heldout.p5,
        eval.heldout.min,
        eval.heldout.max_block,
        eval.heldout.p999_block
    );
    println!("per-image noise max {noise:.2}%, corpus noise {corpus_noise:.2}%");

    println!("METRIC corpus_ms={corpus_ms:.2}");
    println!("METRIC corpus_min_ms={corpus_min_ms:.2}");
    println!(
        "METRIC median_encode_ms={:.3}",
        median(per_image.iter().map(|&(_, ms)| ms).collect())
    );
    println!("METRIC poster_ms={:.3}", by_dim(POSTER));
    println!("METRIC landscape_ms={:.3}", by_dim(LANDSCAPE));
    println!("METRIC backdrop_ms={:.3}", by_dim(BACKDROP));
    println!("METRIC noise_pct={corpus_noise:.2}");
    println!("METRIC mean_psnr_db={:.3}", eval.primary.mean);
    println!("METRIC p5_psnr_db={:.3}", eval.primary.p5);
    println!("METRIC min_psnr_db={:.3}", eval.primary.min);
    println!("METRIC smooth_mean_psnr_db={:.3}", eval.smooth.mean);
    println!("METRIC smooth_min_psnr_db={:.3}", eval.smooth.min);
    println!("METRIC heldout_mean_psnr_db={:.3}", eval.heldout.mean);
    println!("METRIC heldout_p5_psnr_db={:.3}", eval.heldout.p5);
    println!("METRIC max_block_mse={:.2}", eval.primary.max_block);
    println!("METRIC p999_block_mse={:.2}", eval.primary.p999_block);
    println!("METRIC heldout_max_block_mse={:.2}", eval.heldout.max_block);
    println!(
        "METRIC heldout_p999_block_mse={:.2}",
        eval.heldout.p999_block
    );
    if !flag("--no-burst") {
        let runs = samples.max(5);
        let mut best = (f64::MAX, 0);
        for k in [1usize, 2, 3, 4, 6, 8] {
            let ms = burst20(&primary, &tuning, k, runs);
            if ms < best.0 {
                best = (ms, k);
            }
            if matches!(k, 2 | 4) {
                println!("METRIC burst20_k{k}_ms={ms:.2}");
            } else {
                println!("burst20 k={k}: {ms:.2} ms");
            }
        }
        println!("METRIC burst20_best_ms={:.2}", best.0);
        println!("METRIC burst20_best_k={}", best.1);
    }
    println!("METRIC backend_id={}", etc2_backend_id(tuning.force_scalar));
    println!("METRIC pair_evals={}", eval.stats.pair_evals);
    println!("METRIC th_blocks={}", eval.stats.th_blocks);
    println!("METRIC container_fnv={:016x}", eval.container_fnv);
}
