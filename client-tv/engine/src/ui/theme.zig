const std = @import("std");
const clay = @import("kiln").layout.clay.c;
const core = @import("../core/core.zig");

pub const VIRTUAL_WIDTH: f32 = 1920.0;
pub const VIRTUAL_HEIGHT: f32 = 1080.0;

// Unified Velvet v3 OFL font slots (baked at build time into velvet_atlas.bin)
pub const FONT_REGULAR: u16 = 0; // Plus Jakarta Sans Regular 400 (body, metadata, synopsis)
pub const FONT_BOLD: u16 = 1; // Plus Jakarta Sans Bold 700 (buttons, active tabs, emphasis)
pub const FONT_TITLE: u16 = 2; // Fraunces Soft SemiBold 600 (SOFT=100, opsz=72; titles, headers, drawer, episodes)
pub const FONT_MONO: u16 = 3; // JetBrains Mono Medium 500 (clock, timecodes, specs, optical, pair code)
pub const FONT_BRAND: u16 = 4; // Fraunces Soft SemiBold 600 (lowercase "velvet" wordmark ONLY)
pub const FONT_SERIF: u16 = FONT_TITLE; // compatibility alias

// -----------------------------------------------------------------------------
// Velvet v3 "Nap × Oxblood" + Quiet Champagne Lamplight —
// 2AM OLED Mineral Obsidian, five calibrated Swatch Book dyes for all velvet felt surfaces,
// and Quiet Champagne (#E9DABB) reserved for subtle lamplight highlight moments.
// -----------------------------------------------------------------------------
pub const COLOR_OBSIDIAN = rgba(10, 9, 8, 255); // #0A0908 Mineral Obsidian canvas
pub const COLOR_ESPRESSO = rgba(19, 17, 16, 255); // #131110 Smoked Espresso surfaces
pub const COLOR_BASALT = rgba(28, 25, 23, 255); // #1C1917 Warm Basalt controls/keys
pub const COLOR_PLATE = rgba(242, 239, 234, 17); // ivory plate (0.065)
pub const COLOR_INK = rgba(242, 239, 234, 255); // #F2EFEA Warm Ivory primary ink
pub const COLOR_BODY = rgba(220, 214, 204, 255); // #DCD6CC Body Ivory
pub const COLOR_STONE = rgba(184, 177, 167, 255); // #B8B1A7 Stone secondary ink
pub const COLOR_PEWTER = rgba(136, 129, 120, 255); // #888178 Pewter tertiary ink
pub const COLOR_DIVIDER = rgba(242, 239, 234, 36); // 0.14 hairline
pub const COLOR_LAMP = rgba(233, 218, 187, 255); // #E9DABB Quiet Champagne lamplight highlight
pub const COLOR_FOCUS_RING = COLOR_LAMP; // Quiet Champagne focus ring
pub const COLOR_CAPTION_SPEAKER = rgba(229, 208, 180, 255); // #E5D0B4 warm speaker-label ink
pub const COLOR_ONLINE = rgba(154, 200, 162, 255); // #9AC8A2 sage (online / connected)
pub const COLOR_WARN = rgba(230, 193, 132, 255); // #E6C184 warm amber (warning / armed reset)
pub const COLOR_ERROR = rgba(229, 160, 154, 255); // #E5A09A dusty rose (error / unreachable)
pub const COLOR_TRANSPARENT = rgba(0, 0, 0, 0);

// Normalized [4]f32 variants for GPU custom payloads
pub const N_CANVAS = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 1.0 };
pub const N_ESPRESSO = [4]f32{ 19.0 / 255.0, 17.0 / 255.0, 16.0 / 255.0, 1.0 };
pub const N_INK = [4]f32{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, 1.0 };
pub const N_STONE = [4]f32{ 184.0 / 255.0, 177.0 / 255.0, 167.0 / 255.0, 1.0 };
pub const N_PEWTER = [4]f32{ 136.0 / 255.0, 129.0 / 255.0, 120.0 / 255.0, 1.0 };
pub const N_LAMP = [4]f32{ 233.0 / 255.0, 218.0 / 255.0, 187.0 / 255.0, 1.0 };
pub const RGB_LAMP = [3]f32{ 233.0 / 255.0, 218.0 / 255.0, 187.0 / 255.0 };
pub const N_FOCUS_RING = N_LAMP;
pub const RGB_OXBLOOD_SHEEN = [3]f32{ 122.0 / 255.0, 30.0 / 255.0, 46.0 / 255.0 };

// 10-foot Velvet v3 type scale (px at 1920x1080)
pub const SIZE_WORDMARK: u16 = 36; // Fraunces Soft SemiBold 600 wordmark ("velvet" only)
pub const SIZE_HERO_TITLE: u16 = 64; // Fraunces Soft SemiBold 600 hero / detail title fallback
pub const SIZE_HERO_SERIF: u16 = SIZE_HERO_TITLE; // compatibility alias
pub const SIZE_OSD_TITLE: u16 = 44; // Fraunces Soft SemiBold 600 OSD title
pub const SIZE_DRAWER_MAJOR: u16 = 40; // Fraunces Soft SemiBold 600 drawer / series section title
pub const SIZE_DRAWER_MINOR: u16 = 26; // Jakarta Regular 400 drawer Search / Settings
pub const SIZE_SEASON: u16 = 36; // Fraunces Soft SemiBold 600 seasons / modal titles
pub const SIZE_EPISODE_TITLE: u16 = 30; // Fraunces Soft SemiBold 600 episode rows
pub const SIZE_EPISODE_TITLE_FOCUS: u16 = 36; // Fraunces Soft SemiBold 600 focused episode row
pub const SIZE_STRIP: u16 = 30; // Fraunces Soft SemiBold 600 genre/list word strip
pub const SIZE_NAV: u16 = 26; // Jakarta Regular 400 top-bar section label
pub const SIZE_TAB: u16 = 26; // Jakarta Regular/Bold tab bar
pub const SIZE_METADATA: u16 = 25; // Jakarta Regular metadata line
pub const SIZE_SYNOPSIS: u16 = 23; // Jakarta Regular synopsis
pub const SIZE_BUTTON: u16 = 24; // Jakarta Regular/Bold action buttons
pub const SIZE_BODY: u16 = 22; // Jakarta Regular body copy
pub const SIZE_HINT: u16 = 22; // readable couch hints at ten feet
pub const SIZE_CLOCK: u16 = 24; // JetBrains Mono Medium living-room clock
pub const SIZE_TELEMETRY: u16 = 22; // JetBrains Mono Medium timecodes, spec lines, Ends at
pub const SIZE_PAIR_CODE: u16 = 64; // JetBrains Mono Medium pair code ("482 913")
pub const SIZE_MICRO_CAPS: u16 = 20; // Jakarta Bold +0.12em micro-caps
pub const SIZE_OPTICAL: u16 = 20; // JetBrains Mono Medium optical/verdict/filename

/// Font id carrying explicit tracking in em (bit layout shared with `render/text.zig`):
/// bits 0..5 base font, bit 6 explicit-tracking flag, bits 8..15 signed quarter pixels.
pub fn tracked(base: u16, size: u16, em: f32) u16 {
    const q_f = std.math.clamp(@round(em * @as(f32, @floatFromInt(size)) * 4.0), -128.0, 127.0);
    const q: i8 = @intFromFloat(q_f);
    const qb: u8 = @bitCast(q);
    return (base & 0x3F) | 0x40 | (@as(u16, qb) << 8);
}

pub fn rgba(r: f32, g: f32, b: f32, a: f32) clay.Clay_Color {
    return .{ .r = r, .g = g, .b = b, .a = a };
}

pub fn rgbColor(c: core.Rgb, a: f32) clay.Clay_Color {
    return .{ .r = c.r * 255.0, .g = c.g * 255.0, .b = c.b * 255.0, .a = std.math.clamp(a, 0.0, 255.0) };
}

pub fn rgbNorm(c: core.Rgb, a: f32) [4]f32 {
    return .{ c.r, c.g, c.b, std.math.clamp(a, 0.0, 1.0) };
}

pub fn rgb3(c: core.Rgb) [3]f32 {
    return .{ c.r, c.g, c.b };
}

pub fn withAlpha(c: clay.Clay_Color, a: f32) clay.Clay_Color {
    return .{ .r = c.r, .g = c.g, .b = c.b, .a = std.math.clamp(a, 0.0, 255.0) };
}

/// Multiplies a color's alpha by `k` (0..1) — used for fades.
pub fn fade(c: clay.Clay_Color, k: f32) clay.Clay_Color {
    return .{ .r = c.r, .g = c.g, .b = c.b, .a = std.math.clamp(c.a * k, 0.0, 255.0) };
}

pub fn norm(c: clay.Clay_Color) [4]f32 {
    return .{ c.r / 255.0, c.g / 255.0, c.b / 255.0, c.a / 255.0 };
}
