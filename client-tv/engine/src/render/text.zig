//! Thin Velvet typography shim over `kiln.text.atlas`.
//! Owns Velvet v3 font slot IDs (0–4), embedded `velvet_atlas.bin` (`KLA1`), and Fraunces optical tracking.
const std = @import("std");
const kiln_atlas = @import("kiln").text.atlas;

pub const FONT_ID_REGULAR: u16 = 0; // Plus Jakarta Sans Regular 400 (body, metadata, synopsis)
pub const FONT_ID_BOLD: u16 = 1; // Plus Jakarta Sans Bold 700 (buttons, active tabs, emphasis)
pub const FONT_ID_TITLE: u16 = 2; // Fraunces Soft SemiBold 600 (SOFT=100, opsz=72; titles, headers, drawer, episodes)
pub const FONT_ID_MONO: u16 = 3; // JetBrains Mono Medium 500 (clock, timecodes, specs, optical, pair code)
pub const FONT_ID_BRAND: u16 = 4; // Fraunces Soft SemiBold 600 (lowercase "velvet" wordmark ONLY)
pub const FONT_ID_SERIF: u16 = FONT_ID_TITLE; // compatibility alias
pub const FONT_COUNT: usize = 5;

pub const ATLAS_W: usize = kiln_atlas.DEFAULT_ATLAS_W;
pub const ATLAS_H: usize = 2048;

pub const trackedPx = kiln_atlas.trackedPx;
pub const trackedEm = kiln_atlas.trackedEm;
pub const decodeFont = kiln_atlas.decodeFont;
pub const DecodedFont = kiln_atlas.DecodedFont;

pub const ASCII_FIRST = kiln_atlas.ASCII_FIRST;
pub const GLYPHS_PER_FACE = kiln_atlas.GLYPHS_PER_FACE;
pub const FALLBACK_INDEX = kiln_atlas.FALLBACK_INDEX;
pub const glyphIndexForCodepoint = kiln_atlas.glyphIndexForCodepoint;
pub const codepointForIndex = kiln_atlas.codepointForIndex;
pub const kernClass = kiln_atlas.kernClass;

pub const GlyphMetric = kiln_atlas.GlyphMetric;
pub const BakedFace = kiln_atlas.BakedFace;
pub const ColoredVertex = kiln_atlas.ColoredVertex;
pub const GlyphInstance = kiln_atlas.GlyphInstance;
pub const InkBounds = kiln_atlas.InkBounds;
pub const ParsedAtlas = kiln_atlas.ParsedAtlas;
pub const parseAtlasBlob = kiln_atlas.parseAtlasBlob;
pub const inflateAtlasBitmap = kiln_atlas.inflateAtlasBitmap;
pub const TextAtlas = kiln_atlas.TextAtlas;

const BAKED_ATLAS_BYTES = @embedFile("baked_atlas");

pub fn embeddedAtlasBlob() []const u8 {
    return BAKED_ATLAS_BYTES;
}

/// Automatic optical tracking: Fraunces Title tightens at large sizes; brand wordmark locks at -0.028em.
pub fn autoTrackingPx(base: u16, size: u16) f32 {
    if (base == FONT_ID_BRAND) {
        return -0.028 * @as(f32, @floatFromInt(size));
    }
    if (base == FONT_ID_TITLE) {
        if (size >= 40) return -0.025 * @as(f32, @floatFromInt(size));
        if (size >= 30) return -0.015 * @as(f32, @floatFromInt(size));
    }
    return 0.0;
}

pub fn preloadAtlas() !void {
    try kiln_atlas.preloadAtlas(BAKED_ATLAS_BYTES);
}

/// `upload` is comptime so CPU-only callers (text/UI tests, `velvet-sim --mcp`) never analyze Kiln's
/// `uploadGl()` and link without a GL library.
pub fn initAtlas(allocator: std.mem.Allocator, comptime upload: bool, use_r11_eac: bool) !*TextAtlas {
    return initAtlasFromBlob(allocator, BAKED_ATLAS_BYTES, upload, use_r11_eac);
}

pub fn initAtlasFromBlob(allocator: std.mem.Allocator, blob: []const u8, comptime upload: bool, use_r11_eac: bool) !*TextAtlas {
    // Kiln drops `uploadGl()` only when its whole options struct is comptime-known, and `use_r11_eac`
    // comes from a live GL probe, so upload separately.
    const atlas = try kiln_atlas.TextAtlas.init(allocator, blob, .{
        .upload = false,
        .auto_tracking = autoTrackingPx,
        .min_space_em = 0.0,
    });
    errdefer atlas.deinitEx(false);
    if (upload) try atlas.uploadGl(use_r11_eac);
    return atlas;
}
