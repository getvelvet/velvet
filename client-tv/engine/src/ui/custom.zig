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
};

pub const IconKind = enum(u8) {
    movies,
    tv,
    anime,
    search,
    settings,
    play,
    pause,
    audio,
    subtitles,
    sources,
    trailer,
    check,
    star,
};

pub const CustomElement = struct {
    kind: CustomKind,
    payload: union {
        ambient_backdrop: AmbientBackdrop,
        media_card: MediaCard,
        radial_progress: RadialProgress,
        focus_pill: FocusPill,
        scrub_bar: ScrubBar,
        nav_icon: NavIcon,
        scrim_gradient: ScrimGradient,
    },
};

pub const AmbientBackdrop = struct {
    prev_key: []const u8,
    curr_key: []const u8,
    prev_seed: u32,
    curr_seed: u32,
    crossfade: f32,
    ambient_rgb: core.Rgb,
    focus_rgb: core.Rgb,
    full_bleed_hero: bool,
    hero_height: f32,
    elapsed_secs: f32,
};

pub const MediaCard = struct {
    art_key: []const u8,
    title: []const u8,
    seed: u32,
    is_landscape: bool,
    scale: f32,
    luminance: f32,
    halo: f32,
    focus_rgb: core.Rgb,
    ambient_rgb: core.Rgb,
    corner_radius: f32,
    elapsed_secs: f32,
    reduced_motion: bool,
    progress_percent: f32, // -1 if none
    watched: bool,
    season: u16,
    episode: u16,
    year: u16,
};

pub const RadialProgress = struct {
    fraction: f32, // 0..1
    watched: bool,
    accent_rgb: core.Rgb,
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
    fill_fraction: f32, // 0..1 optional internal progress fill (e.g., trailer dwell bar)
    fill_accent: [4]f32,
};

pub const ScrubBar = struct {
    fraction: f32,
    focused: bool,
    accent_rgb: core.Rgb,
    alpha: f32,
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
