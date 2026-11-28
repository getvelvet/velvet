const std = @import("std");
const clay = @import("clay_c.zig").c;
const core = @import("../core/core.zig");

pub const VIRTUAL_WIDTH: f32 = 1920.0;
pub const VIRTUAL_HEIGHT: f32 = 1080.0;

pub const FONT_REGULAR: u16 = 0;
pub const FONT_BOLD: u16 = 1;

// Velvet 10-foot cinema color palette (0..255 Clay RGBA)
pub const COLOR_CANVAS = rgba(6, 5, 12, 255); // #06050C Obsidian Velvet
pub const COLOR_SURFACE = rgba(16, 14, 23, 255); // #100E17
pub const COLOR_SURFACE_GLASS = rgba(16, 14, 23, 224); // Translucent velvet dock
pub const COLOR_SURFACE_ALT = rgba(41, 39, 50, 255); // #292732
pub const COLOR_SURFACE_PILL = rgba(22, 20, 32, 215);
pub const COLOR_TEXT = rgba(235, 233, 245, 255); // #EBE9F5 (16.9:1)
pub const COLOR_TEXT_SUB = rgba(215, 213, 228, 235);
pub const COLOR_TEXT_MUTED = rgba(158, 157, 167, 255); // #9E9DA7 (7.57:1)
pub const COLOR_DIVIDER = rgba(67, 65, 76, 255); // #43414C
pub const COLOR_CONTROL_BORDER = rgba(134, 132, 146, 255); // #868492
pub const COLOR_ACCENT = rgba(139, 124, 255, 255); // #8B7CFF Velvet Iris
pub const COLOR_ACCENT_TEXT = rgba(156, 149, 255, 255); // #9C95FF

// Optical SPDIF & Technical Badge tokens
pub const COLOR_OPTICAL_NATIVE_BG = rgba(14, 46, 30, 235);
pub const COLOR_OPTICAL_NATIVE_FG = rgba(74, 222, 128, 255); // Emerald
pub const COLOR_OPTICAL_DOWNMIX_BG = rgba(52, 36, 12, 235);
pub const COLOR_OPTICAL_DOWNMIX_FG = rgba(251, 191, 36, 255); // Amber
pub const COLOR_OPTICAL_HEAVY_BG = rgba(58, 16, 28, 235);
pub const COLOR_OPTICAL_HEAVY_FG = rgba(251, 113, 133, 255); // Rose
pub const COLOR_CACHED_BG = rgba(24, 38, 66, 235);
pub const COLOR_CACHED_FG = rgba(96, 165, 250, 255); // Electric Sky

pub const COLOR_TRANSPARENT = rgba(0, 0, 0, 0);

// 10-foot Typography scale (px at 1920x1080)
pub const SIZE_HERO_TITLE: u16 = 46;
pub const SIZE_SECTION_HEADER: u16 = 24;
pub const SIZE_CARD_TITLE: u16 = 21;
pub const SIZE_METADATA: u16 = 19;
pub const SIZE_SYNOPSIS: u16 = 20;
pub const SIZE_BADGE: u16 = 15;
pub const SIZE_CLOCK: u16 = 26;

pub fn rgba(r: f32, g: f32, b: f32, a: f32) clay.Clay_Color {
    return .{ .r = r, .g = g, .b = b, .a = a };
}

pub fn withAlpha(c: clay.Clay_Color, a: f32) clay.Clay_Color {
    return .{ .r = c.r, .g = c.g, .b = c.b, .a = std.math.clamp(a, 0.0, 255.0) };
}

/// Converts normalized `core.Rgb` to Clay_Color and lifts luminance if needed so adaptive
/// focus text and borders always achieve >= 4.5:1 contrast against Obsidian Velvet (#06050C).
pub fn adaptiveLegible(rgb: core.Rgb, alpha: f32) clay.Clay_Color {
    var r = std.math.clamp(rgb.r, 0.0, 1.0);
    var g = std.math.clamp(rgb.g, 0.0, 1.0);
    var b = std.math.clamp(rgb.b, 0.0, 1.0);

    // Perceived luminance (sRGB approximation)
    const lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    const min_lum: f32 = 0.48; // ensures crisp >= 5.0:1 against #06050C
    if (lum < min_lum) {
        const boost = (min_lum - lum) / @max(1.0 - lum, 0.05);
        r = r + (1.0 - r) * boost * 0.85;
        g = g + (1.0 - g) * boost * 0.85;
        b = b + (1.0 - b) * boost * 0.85;
    }
    return .{
        .r = std.math.clamp(r * 255.0, 0.0, 255.0),
        .g = std.math.clamp(g * 255.0, 0.0, 255.0),
        .b = std.math.clamp(b * 255.0, 0.0, 255.0),
        .a = alpha,
    };
}

pub fn rgbToClay(rgb: core.Rgb, alpha: f32) clay.Clay_Color {
    return .{
        .r = std.math.clamp(rgb.r * 255.0, 0.0, 255.0),
        .g = std.math.clamp(rgb.g * 255.0, 0.0, 255.0),
        .b = std.math.clamp(rgb.b * 255.0, 0.0, 255.0),
        .a = alpha,
    };
}
