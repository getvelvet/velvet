const core = @import("../core/core.zig");

/// Typed custom render payloads passed from Clay (`src/ui/`) to any swappable renderer (`src/render/`).
/// Allocated from a per-frame bump arena in `ui.zig` so there are zero heap allocations per frame.
pub const CustomKind = enum(u8) {
    ambient_backdrop,
    media_card,
    radial_progress,
    focus_pill,
    scrub_bar,
    nav_icon,
    scrim_gradient,
    clearlogo_image,
    video_hole,
    glass_panel,
    qr_code,
    caption_sample,
    brand_swatch,
};

pub const IconKind = enum(u8) {
    movies = 0,
    tv = 1,
    anime = 2,
    search = 3,
    settings = 4,
    play = 5,
    pause = 6,
    audio = 7,
    subtitles = 8,
    sources = 9,
    trailer = 10,
    check = 11,
    star = 12,
    menu = 13,
    arrow_left = 14,
    restart = 15,
    episodes = 16,
    speaker = 17,
    speaker_muted = 18,
    stop = 19,
    phone = 20,
    chevron_right = 21,
    remove = 22,
    undo = 23,
    chapters = 24,
    bookmark = 25,
    bookmark_filled = 26,
    lock = 27,
};

pub const CustomElement = struct {
    kind: CustomKind,
    // Keep tagged: Zig 0.14.1 ReleaseFast miscompiles comptime-constant bare-union
    // literals inside structs (dropping `kind` to 0 for `focus_pill` / `video_hole`).
    payload: union(CustomKind) {
        ambient_backdrop: AmbientBackdrop,
        media_card: MediaCard,
        radial_progress: RadialProgress,
        focus_pill: FocusPill,
        scrub_bar: ScrubBar,
        nav_icon: NavIcon,
        scrim_gradient: ScrimGradient,
        clearlogo_image: ClearlogoImage,
        video_hole: VideoHole,
        glass_panel: GlassPanel,
        qr_code: QrCode,
        caption_sample: CaptionSample,
        brand_swatch: BrandSwatch,
    },
};

/// Notched Swatch mark rendered via GPU SDF (two-tone diagonal nap split + pinking-shears bottom notch).
pub const BrandSwatch = struct {
    with_col: [4]f32,
    sheen_col: [4]f32,
    alpha: f32 = 1.0,
};

pub const BackdropMode = enum(u8) {
    hero = 0, // Browse: full-bleed sharp art right/top, obsidian fade left & bottom
    calm = 1, // Search / Detail: obsidian with a whisper of blurred art
    editorial = 2, // Seasons & Episodes: warm umber left column, faint art aura
    monolith = 3, // Settings: pure Mineral Obsidian with one quiet overhead champagne throw
};

pub const AmbientBackdrop = struct {
    prev_key: []const u8,
    curr_key: []const u8,
    prev_seed: u32,
    curr_seed: u32,
    crossfade: f32,
    ambient_rgb: core.Rgb,
    focus_rgb: core.Rgb,
    mode: BackdropMode,
    hero_height: f32,
};

pub const MediaCard = struct {
    art_key: []const u8,
    fallback_title: []const u8, // drawn in serif only while real artwork has not arrived
    fallback_title_size: u16, // 0 = never draw fallback title
    seed: u32,
    is_landscape: bool,
    portrait_matte: bool = false,
    scale: f32,
    luminance: f32,
    halo: f32, // 0..1 focus ring + warm lamp bloom
    focus_rgb: core.Rgb, // placeholder-art tint only (never used for chrome)
    ambient_rgb: core.Rgb,
    corner_radius: f32,
    reduced_motion: bool,
    bottom_scrim: f32, // 0 = none (posters), ~0.85 for Continue Watching overlays
    progress: f32, // <0 = none, else 0..1 slim champagne bar along the bottom edge
    hairline: bool, // subtle 1px ivory rim when unfocused
    anchor: ScaleAnchor = .center, // focus-scale origin (edge columns grow inward)
    bar_inset: f32 = 14.0, // progress pill side inset (px)
    alpha: f32 = 1.0, // unified overlay opacity (0..1)
    slate: bool = false, // editorial typographic numeral slate when episode still_path is null
    /// Textless poster art: set `fallback_title` over the bottom scrim once the art has arrived.
    title_caption: bool = false,
    /// Quiet top-right check: the title is watched (movie finished / show caught up).
    watched: bool = false,
    /// Spoiler veil: heavy GPU Gaussian blur on unwatched episode thumbnails.
    blur: bool = false,

    pub fn artWidth(self: MediaCard, w: f32, h: f32) f32 {
        return if (self.portrait_matte) @min(w, h * (2.0 / 3.0)) else w;
    }
};

pub const ScaleAnchor = enum(u8) { left, center, right };

/// Where a textless poster's caption sits on its (focus-scaled) card: the lower
/// 36% of the card, inset 16px per side, with the text's baseline area kept
/// clear of the 3px champagne progress pill (drawn 14..17px above the bottom
/// edge) whenever the card shows progress.
pub const CaptionBox = struct { x: f32, y: f32, w: f32, h: f32 };

pub fn posterCaptionBox(sx: f32, sy: f32, sw: f32, sh: f32, scale: f32, has_progress: bool) CaptionBox {
    const pad: f32 = 16.0 * scale;
    const bottom_pad: f32 = if (has_progress) 28.0 * scale else pad;
    const zone_h = sh * 0.36;
    return .{ .x = sx + pad, .y = sy + sh - zone_h, .w = sw - pad * 2.0, .h = zone_h - bottom_pad };
}

pub const RadialProgress = struct {
    fraction: f32, // 0..1
    watched: bool,
    accent_rgb: core.Rgb,
    alpha: f32,
};

pub const FocusPill = struct {
    fill_top: [4]f32,
    fill_bottom: [4]f32,
    border_color: [4]f32,
    border_width: f32,
    glow_color: [3]f32,
    glow_strength: f32,
    glow_spread: f32,
    corner_radius: f32,
    fill_fraction: f32, // 0..1 optional internal progress fill
    fill_accent: [4]f32,
    /// Calibrated Pressed Wool Felt surface texture strength (0 = flat SDF rect, 1 = felt).
    felt_strength: f32 = 0.0,
    felt_sheen: [3]f32 = .{ 0.0, 0.0, 0.0 },
    felt_deep: [3]f32 = .{ 0.0, 0.0, 0.0 },
};

pub const ScrubBar = struct {
    fraction: f32,
    focused: bool,
    accent_rgb: core.Rgb,
    alpha: f32,
    thin: bool, // 3px trailer scrub (no thumb)
    /// Normalized [start, end] spans (0..1) where the full scrub track thins to a 2px centreline.
    skip_spans: [core.types.MAX_SKIP_SEGMENTS][2]f32 = @splat(.{ 0.0, 0.0 }),
    /// Normalized chapter tick positions (0.02..0.98, 0 = unused) rendered as Fore-Edge notches.
    ticks: [core.types.MAX_CHAPTER_TICKS]f32 = @splat(0.0),
    /// Chapter Snap: the magnetized chapter's normalized start (0 = none), a taller Champagne
    /// detent notch that stands proud of the thumb.
    hot_tick: f32 = 0.0,
};

pub const NavIcon = struct {
    icon: IconKind,
    color: [4]f32,
};

pub const ScrimGradient = struct {
    color_top: [4]f32,
    color_bottom: [4]f32,
    horizontal: bool,
};

/// Real Clearlogo texture (aspect-preserving, left-aligned fit) with Newsreader serif fallback title.
pub const ClearlogoImage = struct {
    key: []const u8, // clearlogo_path ("" = always fallback)
    fallback_title: []const u8,
    font_size: u16, // serif px for fallback
    max_lines: u8,
    tint: bool, // multiply into warm ivory rgb(0.95, 0.94, 0.92) using texture alpha
    align_bottom: bool,
    color: [4]f32,
};

/// Smoked-espresso glass panel sampling the cached backdrop blur (drawer).
pub const GlassPanel = struct {
    tint: [4]f32, // rgb + mix amount toward the tint
    alpha: f32,
};

/// Punches transparent alpha=0 through the UI so the native SurfaceView trailer shows inside the frame.
pub const VideoHole = struct {
    active: bool,
};

/// Crisp QR matrix rendered directly via GPU texture with nearest-neighbor sampling.
pub const QrCode = struct {
    data: []const u8,
    alpha: f32,
};

/// Authentic Projection Glass subtitle sample (used for Projectionist Rail style specimen tiles
/// and Settings -> Subtitles live preview rows so Minimal / Glass / Cinema / High Contrast match playback).
pub const CaptionSample = struct {
    style: core.types.SubtitleStyle,
    opacity: core.types.SubtitleOpacity,
    tile_label: []const u8 = "",
    tile_note: []const u8 = "",
    speaker: []const u8 = "",
    text: []const u8,
    font_size: u16,
    speaker_font_size: u16 = 0,
    ink_color: [4]f32,
    speaker_color: [4]f32 = .{ 0, 0, 0, 0 },
    accent_rgb: [3]f32 = .{ 122.0 / 255.0, 30.0 / 255.0, 46.0 / 255.0 },
    draw_tile: bool = false,
    selected: bool = false,
    alpha: f32 = 1.0,
};
