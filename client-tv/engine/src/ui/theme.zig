const std = @import("std");
const clay = @import("clay_c.zig").c;
const core = @import("../core/core.zig");

pub const VIRTUAL_WIDTH: f32 = 1920.0;
pub const VIRTUAL_HEIGHT: f32 = 1080.0;

pub const FONT_REGULAR: u16 = 0; // Noto Sans Regular (body / metadata)
pub const FONT_BOLD: u16 = 1; // Noto Sans Bold (emphasis, buttons)
pub const FONT_SERIF: u16 = 2; // Newsreader (editorial display)

// -----------------------------------------------------------------------------
// Velvet v2 "Projection Room x Monolith" — warm mineral obsidian, ivory ink, one champagne accent.
// Zero neon: the films bring all the color. (0..255 Clay RGBA)
// -----------------------------------------------------------------------------
pub const COLOR_CANVAS = rgba(10, 9, 8, 255); // #0A0908
pub const COLOR_SURFACE = rgba(18, 16, 14, 255); // #12100E
pub const COLOR_BASALT = rgba(28, 24, 21, 255); // #1C1815 warm basalt (inputs, keys)
pub const COLOR_GLASS = rgba(24, 19, 16, 219); // smoked espresso glass (0.86)
pub const COLOR_PLATE = rgba(242, 239, 234, 17); // ivory plate (0.065)
pub const COLOR_PLATE_HI = rgba(242, 239, 234, 30);
pub const COLOR_INK = rgba(242, 239, 234, 255); // #F2EFEA warm ivory ink
pub const COLOR_BODY = rgba(220, 214, 204, 255); // #DCD6CC body ivory
pub const COLOR_STONE = rgba(189, 182, 171, 255); // #BDB6AB
pub const COLOR_PEWTER = rgba(142, 135, 125, 255); // #8E877D
pub const COLOR_DIVIDER = rgba(242, 239, 234, 36); // 0.14
pub const COLOR_HAIRLINE = rgba(242, 239, 234, 24);
pub const COLOR_ACCENT = rgba(233, 218, 187, 255); // #E9DABB quiet champagne
pub const COLOR_LAMP = rgba(233, 218, 187, 46); // 0.18 warm lamp bloom
pub const COLOR_ON_ACCENT = rgba(18, 16, 14, 255);
pub const N_CANVAS = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 1.0 };
pub const COLOR_TRANSPARENT = rgba(0, 0, 0, 0);

// Normalized [4]f32 variants for custom payloads
pub const N_ACCENT = [4]f32{ 233.0 / 255.0, 218.0 / 255.0, 187.0 / 255.0, 1.0 };
pub const N_INK = [4]f32{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, 1.0 };
pub const N_STONE = [4]f32{ 189.0 / 255.0, 182.0 / 255.0, 171.0 / 255.0, 1.0 };
pub const N_PEWTER = [4]f32{ 142.0 / 255.0, 135.0 / 255.0, 125.0 / 255.0, 1.0 };
pub const RGB_ACCENT = [3]f32{ 233.0 / 255.0, 218.0 / 255.0, 187.0 / 255.0 };

// 10-foot type scale (px at 1920x1080)
pub const SIZE_WORDMARK: u16 = 44;
pub const SIZE_HERO_SERIF: u16 = 72;
pub const SIZE_DRAWER_MAJOR: u16 = 44;
pub const SIZE_DRAWER_MINOR: u16 = 30;
pub const SIZE_SEASON: u16 = 40;
pub const SIZE_EPISODE_TITLE: u16 = 34;
pub const SIZE_EPISODE_TITLE_FOCUS: u16 = 40;
pub const SIZE_STRIP: u16 = 34;
pub const SIZE_NAV: u16 = 26;
pub const SIZE_TAB: u16 = 26;
pub const SIZE_METADATA: u16 = 25;
pub const SIZE_SYNOPSIS: u16 = 23;
pub const SIZE_BUTTON: u16 = 24;
pub const SIZE_BODY: u16 = 22;
pub const SIZE_HINT: u16 = 22; // readable couch hints at ten feet
pub const SIZE_CLOCK: u16 = 26;
pub const SIZE_MICRO_CAPS: u16 = 18;
pub const SIZE_OPTICAL: u16 = 20;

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

pub fn rgbToClay(rgb: core.Rgb, alpha: f32) clay.Clay_Color {
    return .{
        .r = std.math.clamp(rgb.r * 255.0, 0.0, 255.0),
        .g = std.math.clamp(rgb.g * 255.0, 0.0, 255.0),
        .b = std.math.clamp(rgb.b * 255.0, 0.0, 255.0),
        .a = alpha,
    };
}
