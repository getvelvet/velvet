//! Velvet v3 Nap × Oxblood — canonical 5-dye Swatch Book & OKLCH-hue quantizer.
//! Shared between the Zig/GLES TV engine and the Wasm32 LG webOS core so Android TV,
//! Fire TV, LG webOS, `/remote`, and `getvelvet.tv` resolve identical dyes for every film.

const std = @import("std");
const types = @import("types.zig");

pub const DyeId = enum(u8) {
    oxblood = 0,
    bottle = 1,
    ochre = 2,
    rust = 3,
    teal = 4,

    pub fn name(self: DyeId) []const u8 {
        return switch (self) {
            .oxblood => "oxblood",
            .bottle => "bottle",
            .ochre => "ochre",
            .rust => "rust",
            .teal => "teal",
        };
    }

    pub fn label(self: DyeId) []const u8 {
        return switch (self) {
            .oxblood => "Velvet Oxblood",
            .bottle => "Bottle Green",
            .ochre => "Warm Ochre",
            .rust => "Terracotta Rust",
            .teal => "Deep Teal",
        };
    }

    pub fn shortDetail(self: DyeId) []const u8 {
        return switch (self) {
            .oxblood => "Deep burgundy · Default",
            .bottle => "Rich forest upholstery",
            .ochre => "Burnished warm ochre",
            .rust => "Kiln-fired warm clay",
            .teal => "Midnight mineral teal",
        };
    }

    pub fn fromWire(s: []const u8) ?DyeId {
        if (std.mem.eql(u8, s, "oxblood")) return .oxblood;
        if (std.mem.eql(u8, s, "bottle")) return .bottle;
        if (std.mem.eql(u8, s, "ochre")) return .ochre;
        if (std.mem.eql(u8, s, "rust")) return .rust;
        if (std.mem.eql(u8, s, "teal")) return .teal;
        return null;
    }

    pub fn next(self: DyeId) DyeId {
        return switch (self) {
            .oxblood => .bottle,
            .bottle => .ochre,
            .ochre => .rust,
            .rust => .teal,
            .teal => .oxblood,
        };
    }

    pub fn prev(self: DyeId) DyeId {
        return switch (self) {
            .oxblood => .teal,
            .bottle => .oxblood,
            .ochre => .bottle,
            .rust => .ochre,
            .teal => .rust,
        };
    }

    pub fn spec(self: DyeId) DyeSpec {
        return SWATCH_BOOK[@backingInt(self)];
    }
};

pub const DyeSpec = struct {
    with: [3]u8,
    against: [3]u8,
    sheen: [3]u8,
    deep: [3]u8,
    ink: [3]u8,
    muted: [3]u8,
    line: [3]u8,
    hue: f32,
};

/// Exact canonical 5-dye Swatch Book values matching `web-remote/styles.css` & `site/public/assets/site.css`.
pub const SWATCH_BOOK = [5]DyeSpec{
    // Velvet Oxblood (lead / idle / neutral)
    .{
        .with = .{ 0x5C, 0x14, 0x20 },
        .against = .{ 0x3D, 0x0C, 0x15 },
        .sheen = .{ 0x7A, 0x1E, 0x2E },
        .deep = .{ 0x24, 0x07, 0x0D },
        .ink = .{ 0xF5, 0xEF, 0xEA },
        .muted = .{ 0xDE, 0xC6, 0xCA },
        .line = .{ 0xC4, 0x5C, 0x6C },
        .hue = 16.0,
    },
    // Bottle Green
    .{
        .with = .{ 0x24, 0x59, 0x40 },
        .against = .{ 0x18, 0x43, 0x32 },
        .sheen = .{ 0x33, 0x79, 0x58 },
        .deep = .{ 0x0F, 0x2B, 0x1F },
        .ink = .{ 0xF2, 0xF5, 0xF2 },
        .muted = .{ 0xB9, 0xD4, 0xC6 },
        .line = .{ 0x52, 0xA8, 0x7E },
        .hue = 160.5,
    },
    // Warm Ochre
    .{
        .with = .{ 0x8F, 0x56, 0x14 },
        .against = .{ 0x67, 0x3C, 0x0D },
        .sheen = .{ 0xB3, 0x6E, 0x1E },
        .deep = .{ 0x3E, 0x22, 0x06 },
        .ink = .{ 0xFA, 0xF5, 0xEC },
        .muted = .{ 0xE5, 0xD0, 0xB4 },
        .line = .{ 0xCF, 0x8A, 0x36 },
        .hue = 63.6,
    },
    // Terracotta Rust
    .{
        .with = .{ 0x8A, 0x32, 0x1C },
        .against = .{ 0x60, 0x20, 0x11 },
        .sheen = .{ 0xAE, 0x43, 0x28 },
        .deep = .{ 0x38, 0x11, 0x08 },
        .ink = .{ 0xFA, 0xF2, 0xEE },
        .muted = .{ 0xE2, 0xC0, 0xB6 },
        .line = .{ 0xD4, 0x69, 0x4E },
        .hue = 35.1,
    },
    // Deep Teal
    .{
        .with = .{ 0x1A, 0x52, 0x63 },
        .against = .{ 0x11, 0x39, 0x46 },
        .sheen = .{ 0x26, 0x6E, 0x83 },
        .deep = .{ 0x0A, 0x23, 0x2C },
        .ink = .{ 0xEF, 0xF5, 0xF7 },
        .muted = .{ 0xB3, 0xD0, 0xD9 },
        .line = .{ 0x49, 0x9E, 0xB8 },
        .hue = 221.9,
    },
};

const Oklch = struct { l: f64, c: f64, h: f64 };

fn srgbToLinear(v: u8) f64 {
    const s = @as(f64, @floatFromInt(v)) / 255.0;
    if (s <= 0.04045) return s / 12.92;
    return std.math.pow(f64, (s + 0.055) / 1.055, 2.4);
}

fn oklchOf(rgb: [3]u8) Oklch {
    const r = srgbToLinear(rgb[0]);
    const g = srgbToLinear(rgb[1]);
    const b = srgbToLinear(rgb[2]);
    const l = std.math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    const m = std.math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    const s = std.math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    const L = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    const a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    const b_lab = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    const C = std.math.hypot(a, b_lab);
    const deg = std.math.atan2(b_lab, a) * (180.0 / std.math.pi);
    const h = @mod(deg + 360.0, 360.0);
    return .{ .l = L, .c = C, .h = h };
}

/// Returns true when the poster's color is neutral / default (so ambient floor stays pure Obsidian).
pub fn isNeutralRgb(rgb: [3]u8) bool {
    if ((rgb[0] == 233 and rgb[1] == 218 and rgb[2] == 187) or // legacy champagne default
        (rgb[0] == 139 and rgb[1] == 124 and rgb[2] == 255) or // legacy iris default
        (rgb[0] == 0x7A and rgb[1] == 0x1E and rgb[2] == 0x2E)) // AdaptivePalette.default focus_rgb
    {
        return true;
    }
    return oklchOf(rgb).c < 0.06;
}

/// Quantize a poster's focus_rgb into one of the five calibrated Velvet dyes.
/// Mirrors `swatchFor()` in `web-remote/app.js` verbatim.
pub fn swatchFor(rgb: [3]u8) DyeId {
    // Legacy AdaptivePalette champagne and iris both resolve to Velvet Oxblood.
    if ((rgb[0] == 233 and rgb[1] == 218 and rgb[2] == 187) or
        (rgb[0] == 139 and rgb[1] == 124 and rgb[2] == 255))
    {
        return .oxblood;
    }
    const lch = oklchOf(rgb);
    if (lch.c < 0.06) return .oxblood;
    // Deep crimsons and violet/plum hues resolve cleanly to Velvet Oxblood rather than drifting to Rust or Teal.
    if (lch.h >= 265.0 or lch.h <= 28.5) return .oxblood;

    var best: DyeId = .oxblood;
    var best_dist: f64 = 1e9;
    inline for (@typeInfo(DyeId).@"enum".field_values) |f_value| {
        const id: DyeId = @fromBackingInt(@intCast(f_value));
        const diff = @abs(lch.h - @as(f64, SWATCH_BOOK[f_value].hue));
        const dist = @min(diff, 360.0 - diff);
        if (dist < best_dist) {
            best_dist = dist;
            best = id;
        }
    }
    return best;
}

/// Resolved live float RGBs for a dye (used by GLES shaders & Clay UI).
pub const DyeColors = struct {
    with: types.Rgb,
    against: types.Rgb,
    sheen: types.Rgb,
    deep: types.Rgb,
    ink: types.Rgb,
    muted: types.Rgb,
    line: types.Rgb,

    pub fn fromId(id: DyeId) DyeColors {
        const s = id.spec();
        return .{
            .with = types.Rgb.fromU8(s.with),
            .against = types.Rgb.fromU8(s.against),
            .sheen = types.Rgb.fromU8(s.sheen),
            .deep = types.Rgb.fromU8(s.deep),
            .ink = types.Rgb.fromU8(s.ink),
            .muted = types.Rgb.fromU8(s.muted),
            .line = types.Rgb.fromU8(s.line),
        };
    }
};

test "swatchFor matches shared web-remote OKLCH test vectors" {
    try std.testing.expectEqual(DyeId.oxblood, swatchFor(.{ 233, 218, 187 })); // legacy champagne
    try std.testing.expectEqual(DyeId.oxblood, swatchFor(.{ 139, 124, 255 })); // legacy iris
    try std.testing.expectEqual(DyeId.oxblood, swatchFor(.{ 120, 120, 120 })); // neutral grey
    try std.testing.expectEqual(DyeId.oxblood, swatchFor(.{ 150, 28, 48 })); // crimson -> oxblood
    try std.testing.expectEqual(DyeId.oxblood, swatchFor(.{ 140, 60, 180 })); // violet -> oxblood
    try std.testing.expectEqual(DyeId.bottle, swatchFor(.{ 40, 152, 92 })); // Matrix emerald -> bottle
    try std.testing.expectEqual(DyeId.ochre, swatchFor(.{ 218, 140, 32 })); // Dune sand -> ochre
    try std.testing.expectEqual(DyeId.rust, swatchFor(.{ 195, 76, 44 })); // Her terracotta -> rust
    try std.testing.expectEqual(DyeId.teal, swatchFor(.{ 28, 126, 178 })); // BR2049 cyan -> teal
    try std.testing.expect(isNeutralRgb(.{ 0x7A, 0x1E, 0x2E })); // AdaptivePalette.default focus_rgb
    try std.testing.expect(isNeutralRgb(.{ 120, 120, 120 })); // neutral grey
    try std.testing.expect(!isNeutralRgb(.{ 218, 140, 32 })); // chromatic Dune sand
}
