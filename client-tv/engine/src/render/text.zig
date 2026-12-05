const std = @import("std");
const lz4 = @import("../atlas_lz4.zig");
const eac_r11 = @import("../eac_r11.zig");
const gl = @import("gl.zig").c;
const clay = @import("../ui/clay_c.zig").c;

// The glyph atlas is rasterized at build time on the host by `src/bake_atlas.zig` (stb_truetype) and
// embedded as the `baked_atlas` module: no .ttf bytes and no rasterizer run on the TV.

pub const FONT_ID_REGULAR: u16 = 0; // Plus Jakarta Sans Regular 400 (body, metadata, synopsis)
pub const FONT_ID_BOLD: u16 = 1; // Plus Jakarta Sans Bold 700 (buttons, active tabs, emphasis)
pub const FONT_ID_TITLE: u16 = 2; // Fraunces Soft SemiBold 600 (SOFT=100, opsz=72; titles, headers, drawer, episodes)
pub const FONT_ID_MONO: u16 = 3; // JetBrains Mono Medium 500 (clock, timecodes, specs, optical, pair code)
pub const FONT_ID_BRAND: u16 = 4; // Fraunces Soft SemiBold 600 (lowercase "velvet" wordmark ONLY)
pub const FONT_ID_SERIF: u16 = FONT_ID_TITLE; // compatibility alias while migrating call sites
pub const FONT_COUNT: usize = 5;

// 2048x2048 R8 (4 MB): ASCII + Latin-1 + Latin Extended-A + typographic punctuation for every bake.
pub const ATLAS_W: usize = 2048;
pub const ATLAS_H: usize = 2048;

// -----------------------------------------------------------------------------
// Font-id encoding for tracking (letter-spacing) that Clay passes through untouched:
//   bits 0..5  base font id
//   bit  6     explicit tracking flag (0 = automatic optical tracking)
//   bits 8..15 signed tracking in quarter pixels (i8)
// Clay's own `letterSpacing` is u16 and feeds its width math, so negative tracking cannot travel there.
// -----------------------------------------------------------------------------
const FONT_BASE_MASK: u16 = 0x3F;
const FONT_TRACK_FLAG: u16 = 0x40;

/// Encodes an explicit per-glyph tracking (in pixels, rounded to 1/4 px) into a font id.
pub fn trackedPx(base: u16, px: f32) u16 {
    const q_f = std.math.clamp(@round(px * 4.0), -128.0, 127.0);
    const q: i8 = @intFromFloat(q_f);
    const qb: u8 = @bitCast(q);
    return (base & FONT_BASE_MASK) | FONT_TRACK_FLAG | (@as(u16, qb) << 8);
}

/// Encodes tracking as a fraction of the em (e.g. +0.10 for micro-caps, -0.02 for display serif).
pub fn trackedEm(base: u16, size: u16, em: f32) u16 {
    return trackedPx(base, em * @as(f32, @floatFromInt(size)));
}

pub const DecodedFont = struct { base: u16, tracking_px: ?f32 };

pub fn decodeFont(fid: u16) DecodedFont {
    const base = fid & FONT_BASE_MASK;
    if (fid & FONT_TRACK_FLAG == 0) return .{ .base = base, .tracking_px = null };
    const qb: u8 = @truncate(fid >> 8);
    const q: i8 = @bitCast(qb);
    return .{ .base = base, .tracking_px = @as(f32, @floatFromInt(q)) * 0.25 };
}

/// Automatic optical tracking: Fraunces Title tightens at large sizes; brand wordmark locks at -0.028em.
fn autoTrackingPx(base: u16, size: u16) f32 {
    if (base == FONT_ID_BRAND) {
        return -0.028 * @as(f32, @floatFromInt(size));
    }
    if (base == FONT_ID_TITLE) {
        if (size >= 40) return -0.025 * @as(f32, @floatFromInt(size));
        if (size >= 30) return -0.015 * @as(f32, @floatFromInt(size));
    }
    return 0.0;
}

// -----------------------------------------------------------------------------
// Glyph coverage
// -----------------------------------------------------------------------------
pub const ASCII_FIRST: u21 = 32;
const ASCII_COUNT: usize = 95; // 32..126
const LATIN_FIRST: u21 = 0xA0;
const LATIN_LAST: u21 = 0x17F; // Latin-1 Supplement + Latin Extended-A
const LATIN_COUNT: usize = LATIN_LAST - LATIN_FIRST + 1; // 224

const EXTRA_CODEPOINTS = [_]u21{
    0x2013, // – en dash
    0x2014, // — em dash
    0x2018, // ‘
    0x2019, // ’
    0x201C, // “
    0x201D, // ”
    0x2022, // • bullet
    0x2026, // … ellipsis
    0x20AC, // €
    0x2122, // ™
};

pub const GLYPHS_PER_FACE: usize = ASCII_COUNT + LATIN_COUNT + EXTRA_CODEPOINTS.len;
pub const FALLBACK_INDEX: usize = '?' - ASCII_FIRST; // visible fallback for unbaked codepoints

pub fn glyphIndexForCodepoint(cp: u21) ?usize {
    if (cp >= ASCII_FIRST and cp < ASCII_FIRST + ASCII_COUNT) return @intCast(cp - ASCII_FIRST);
    if (cp >= LATIN_FIRST and cp <= LATIN_LAST) return ASCII_COUNT + @as(usize, cp - LATIN_FIRST);
    for (EXTRA_CODEPOINTS, 0..) |extra, idx| {
        if (cp == extra) return ASCII_COUNT + LATIN_COUNT + idx;
    }
    return null;
}

pub fn codepointForIndex(idx: usize) u21 {
    if (idx < ASCII_COUNT) return @intCast(ASCII_FIRST + idx);
    if (idx < ASCII_COUNT + LATIN_COUNT) return @intCast(LATIN_FIRST + (idx - ASCII_COUNT));
    return EXTRA_CODEPOINTS[idx - ASCII_COUNT - LATIN_COUNT];
}

// Kerning folds accented Latin letters onto their ASCII base so "Té", "Āv" etc. kern like "Te", "Av".
const LATIN1_FOLD = "AAAAAAACEEEEIIII" ++ "DNOOOOO\x00OUUUUY\x00s" ++ "aaaaaaaceeeeiiii" ++ "dnooooo\x00ouuuuy\x00y"; // U+00C0..U+00FF
const LATIN_EXT_A_FOLD = "AaAaAaCcCcCcCcDd" ++ "DdEeEeEeEeEeGgGg" ++ "GgGgHhHhIiIiIiIi" ++ "IiIiJjKkkLlLlLlL" ++
    "lLlNnNnNnnNnOoOo" ++ "OoOoRrRrRrSsSsSs" ++ "SsTtTtTtUuUuUuUu" ++ "UuUuWwYyYZzZzZzs"; // U+0100..U+017F

/// ASCII kerning class (0..94) for a glyph index, or null when the glyph never kerns.
pub fn kernClass(gi: usize) ?usize {
    if (gi < ASCII_COUNT) return gi;
    const cp = codepointForIndex(gi);
    const base: u8 = if (cp >= 0xC0 and cp <= 0xFF)
        LATIN1_FOLD[cp - 0xC0]
    else if (cp >= 0x100 and cp <= 0x17F)
        LATIN_EXT_A_FOLD[cp - 0x100]
    else switch (cp) {
        0x2018, 0x2019 => '\'',
        0x201C, 0x201D => '"',
        0x2013, 0x2014 => '-',
        0x2026 => '.',
        else => 0,
    };
    if (base == 0) return null;
    return base - ASCII_FIRST;
}

// Exact bakes for the Velvet v3 10-foot scale so common sizes render 1:1 with zero resample blur.
pub const BAKED_SPECS = [_]struct { font_id: u16, px: f32 }{
    // Plus Jakarta Sans Regular 400
    .{ .font_id = FONT_ID_REGULAR, .px = 18.0 },
    .{ .font_id = FONT_ID_REGULAR, .px = 20.0 },
    .{ .font_id = FONT_ID_REGULAR, .px = 22.0 },
    .{ .font_id = FONT_ID_REGULAR, .px = 23.0 },
    .{ .font_id = FONT_ID_REGULAR, .px = 25.0 },
    .{ .font_id = FONT_ID_REGULAR, .px = 26.0 },
    .{ .font_id = FONT_ID_REGULAR, .px = 30.0 },
    // Plus Jakarta Sans Bold 700
    .{ .font_id = FONT_ID_BOLD, .px = 18.0 },
    .{ .font_id = FONT_ID_BOLD, .px = 20.0 },
    .{ .font_id = FONT_ID_BOLD, .px = 22.0 },
    .{ .font_id = FONT_ID_BOLD, .px = 24.0 },
    .{ .font_id = FONT_ID_BOLD, .px = 25.0 },
    .{ .font_id = FONT_ID_BOLD, .px = 26.0 },
    .{ .font_id = FONT_ID_BOLD, .px = 32.0 },
    // Fraunces Soft SemiBold 600 (titles, headers, episodes)
    .{ .font_id = FONT_ID_TITLE, .px = 26.0 },
    .{ .font_id = FONT_ID_TITLE, .px = 30.0 },
    .{ .font_id = FONT_ID_TITLE, .px = 36.0 },
    .{ .font_id = FONT_ID_TITLE, .px = 40.0 },
    .{ .font_id = FONT_ID_TITLE, .px = 44.0 },
    .{ .font_id = FONT_ID_TITLE, .px = 48.0 },
    .{ .font_id = FONT_ID_TITLE, .px = 64.0 },
    // JetBrains Mono Medium 500 (clock, timecodes, specs, optical, 64px pair code)
    .{ .font_id = FONT_ID_MONO, .px = 20.0 },
    .{ .font_id = FONT_ID_MONO, .px = 22.0 },
    .{ .font_id = FONT_ID_MONO, .px = 24.0 },
    .{ .font_id = FONT_ID_MONO, .px = 64.0 },
    // Fraunces Soft SemiBold 600 (wordmark "velvet" only, glyphs v/e/l/t)
    .{ .font_id = FONT_ID_BRAND, .px = 36.0 },
};

const FACE_LOOKUP_MAX = blk: {
    var max_px: usize = 0;
    for (BAKED_SPECS) |spec| max_px = @max(max_px, @as(usize, @intFromFloat(@ceil(spec.px))));
    break :blk max_px;
};

pub const GlyphMetric = struct {
    u0: f32 = 0,
    v0: f32 = 0,
    u1: f32 = 0,
    v1: f32 = 0,
    xoff: f32 = 0,
    yoff: f32 = 0,
    w: f32 = 0,
    h: f32 = 0,
    xadvance: f32 = 0,
};

pub const BakedFace = struct {
    font_id: u16,
    px: f32,
    unit_scale: f32, // font units -> px at this face's bake size
    ascent: f32,
    descent: f32,
    line_gap: f32,
    glyphs: [GLYPHS_PER_FACE]GlyphMetric = [_]GlyphMetric{.{}} ** GLYPHS_PER_FACE,
};

pub const KERN_N: usize = ASCII_COUNT;

// -----------------------------------------------------------------------------
// Pre-baked atlas blob (`velvet_atlas.bin`, generated by `src/bake_atlas.zig` during `zig build`)
//   header   : "VLA5" + AtlasHeader (little-endian u32s)
//   metadata : LZ4 block containing each face's font_id and 5 f32 scalars,
//              then glyph records {u16 x, y; u8 w, h; i8 xoff, yoff; i16 advance_units},
//              followed by FONT_COUNT x KERN_N x KERN_N i16 kerning values
//   bitmap   : chunked LZ4 stream of GL_COMPRESSED_R11_EAC 4x4 blocks + Wyhash (eac_r11.zig)
// -----------------------------------------------------------------------------
const ATLAS_MAGIC = "VLA5";
const FACE_RECORD_LEN: usize = 2 + 5 * 4 + GLYPHS_PER_FACE * 10;
const METADATA_LEN = BAKED_SPECS.len * FACE_RECORD_LEN + FONT_COUNT * KERN_N * KERN_N * 2;

pub const AtlasHeader = struct {
    atlas_w: u32,
    atlas_h: u32,
    used_rows: u32,
    overflow_glyphs: u32,
    missing_glyphs: u32,
    face_count: u32,
    compressed_metadata_len: u32 = 0,
    compressed_bitmap_len: u32,
};

fn packInt(comptime T: type, value: f32) !T {
    const v = @round(value);
    if (!(v >= @as(f32, @floatFromInt(std.math.minInt(T))) and v <= @as(f32, @floatFromInt(std.math.maxInt(T)))))
        return error.AtlasMetricOutOfRange;
    return @intFromFloat(v);
}

/// Serializes header + compressed metadata (the baker appends the bitmap stream).
pub fn writeAtlasPrefix(allocator: std.mem.Allocator, writer: anytype, geometry: AtlasHeader, faces: []const BakedFace, kern: *const [FONT_COUNT][KERN_N * KERN_N]i16) !void {
    var metadata = try std.ArrayList(u8).initCapacity(allocator, METADATA_LEN);
    defer metadata.deinit();
    const out = metadata.writer();
    const aw: f32 = @floatFromInt(geometry.atlas_w);
    const ah: f32 = @floatFromInt(geometry.atlas_h);
    for (faces) |*face| {
        try out.writeInt(u16, face.font_id, .little);
        for ([_]f32{ face.px, face.unit_scale, face.ascent, face.descent, face.line_gap }) |v| try out.writeInt(u32, @bitCast(v), .little);
        for (&face.glyphs) |*g| {
            const advance = try packInt(i16, g.xadvance / face.unit_scale);
            if (@as(u32, @bitCast(@as(f32, @floatFromInt(advance)) * face.unit_scale)) != @as(u32, @bitCast(g.xadvance)))
                return error.AtlasMetricNotExact;
            try out.writeInt(u16, try packInt(u16, g.u0 * aw), .little);
            try out.writeInt(u16, try packInt(u16, g.v0 * ah), .little);
            try out.writeInt(u8, try packInt(u8, g.w), .little);
            try out.writeInt(u8, try packInt(u8, g.h), .little);
            try out.writeInt(i8, try packInt(i8, g.xoff), .little);
            try out.writeInt(i8, try packInt(i8, g.yoff), .little);
            try out.writeInt(i16, advance, .little);
        }
    }
    for (kern) |*table| for (table) |k| try out.writeInt(i16, k, .little);
    if (metadata.items.len != METADATA_LEN) return error.BadTextAtlas;
    var compressed = try lz4.compress(allocator, metadata.items);
    defer compressed.deinit();
    var hdr = geometry;
    hdr.compressed_metadata_len = @intCast(compressed.items.len);
    try writer.writeAll(ATLAS_MAGIC);
    inline for (std.meta.fields(AtlasHeader)) |f| try writer.writeInt(u32, @field(hdr, f.name), .little);
    try writer.writeAll(compressed.items);
}

const BlobReader = struct {
    bytes: []const u8,
    pos: usize = 0,

    fn take(self: *BlobReader, n: usize) ![]const u8 {
        if (self.bytes.len - self.pos < n) return error.BadTextAtlas;
        const s = self.bytes[self.pos .. self.pos + n];
        self.pos += n;
        return s;
    }
    fn int(self: *BlobReader, comptime T: type) !T {
        return std.mem.readInt(T, (try self.take(@sizeOf(T)))[0..@sizeOf(T)], .little);
    }
    fn float(self: *BlobReader) !f32 {
        return @bitCast(try self.int(u32));
    }
};

pub const ParsedAtlas = struct {
    header: AtlasHeader,
    metadata: []const u8,
    compressed: []const u8,
};

/// Validates the blob layout against this build's atlas geometry (never trusts lengths blindly).
pub fn parseAtlasBlob(blob: []const u8) !ParsedAtlas {
    var r = BlobReader{ .bytes = blob };
    if (!std.mem.eql(u8, try r.take(4), ATLAS_MAGIC)) return error.BadTextAtlas;
    var hdr: AtlasHeader = undefined;
    inline for (std.meta.fields(AtlasHeader)) |f| @field(hdr, f.name) = try r.int(u32);
    if (hdr.atlas_w != ATLAS_W or hdr.atlas_h > ATLAS_H or hdr.atlas_h % 8 != 0 or hdr.used_rows >= hdr.atlas_h or
        hdr.face_count != BAKED_SPECS.len or hdr.compressed_metadata_len == 0)
        return error.BadTextAtlas;
    const metadata = try r.take(hdr.compressed_metadata_len);
    const compressed = try r.take(hdr.compressed_bitmap_len);
    if (r.pos != blob.len) return error.BadTextAtlas;
    return .{ .header = hdr, .metadata = metadata, .compressed = compressed };
}

/// Inflates and decodes face metrics + kerning from a parsed atlas blob (CPU-only, no GL).
pub fn decodeAtlasMetadata(
    allocator: std.mem.Allocator,
    parsed: ParsedAtlas,
    faces: *[BAKED_SPECS.len]BakedFace,
    kern: *[FONT_COUNT][KERN_N * KERN_N]i16,
) !void {
    const metadata = try allocator.alloc(u8, METADATA_LEN);
    defer allocator.free(metadata);
    try lz4.decompress(parsed.metadata, metadata);
    var r = BlobReader{ .bytes = metadata };
    const aw: f32 = @floatFromInt(ATLAS_W);
    const ah: f32 = @floatFromInt(parsed.header.atlas_h);
    for (faces) |*face| {
        const font_id = try r.int(u16);
        if (font_id >= FONT_COUNT) return error.BadTextAtlas;
        face.* = .{
            .font_id = font_id,
            .px = try r.float(),
            .unit_scale = try r.float(),
            .ascent = try r.float(),
            .descent = try r.float(),
            .line_gap = try r.float(),
            .glyphs = undefined,
        };
        for (&face.glyphs) |*g| {
            const x: usize = try r.int(u16);
            const y: usize = try r.int(u16);
            const w: usize = try r.int(u8);
            const h: usize = try r.int(u8);
            g.* = .{
                .xoff = @floatFromInt(try r.int(i8)),
                .yoff = @floatFromInt(try r.int(i8)),
                .w = @floatFromInt(w),
                .h = @floatFromInt(h),
                .xadvance = @as(f32, @floatFromInt(try r.int(i16))) * face.unit_scale,
            };
            if (w != 0 and h != 0) {
                if (x + w > ATLAS_W or y + h > parsed.header.used_rows) return error.BadTextAtlas;
                g.u0 = @as(f32, @floatFromInt(x)) / aw;
                g.v0 = @as(f32, @floatFromInt(y)) / ah;
                g.u1 = @as(f32, @floatFromInt(x + w)) / aw;
                g.v1 = @as(f32, @floatFromInt(y + h)) / ah;
            }
        }
    }
    for (kern) |*table| for (table) |*k| {
        k.* = try r.int(i16);
    };
}

/// Inflates directly into the final GL_COMPRESSED_R11_EAC 4x4 block buffer (4 bpp, 50% of GL_R8).
pub fn inflateAtlasEac(allocator: std.mem.Allocator, parsed: ParsedAtlas) ![]u8 {
    const eac = try allocator.alloc(u8, eac_r11.byteSize(ATLAS_W, @as(usize, parsed.header.atlas_h)));
    errdefer allocator.free(eac);
    try eac_r11.decompressStream(parsed.compressed, eac);
    return eac;
}

/// Decodes the EAC atlas back to 8-bit R8 pixels (used by host verification and unit tests).
pub fn inflateAtlasBitmap(allocator: std.mem.Allocator, parsed: ParsedAtlas) ![]u8 {
    const eac = try inflateAtlasEac(allocator, parsed);
    defer allocator.free(eac);
    const bitmap = try allocator.alloc(u8, ATLAS_W * @as(usize, parsed.header.atlas_h));
    errdefer allocator.free(bitmap);
    try eac_r11.decodeImage(eac, bitmap, ATLAS_W, @as(usize, parsed.header.atlas_h));
    return bitmap;
}

const bitmap_allocator = std.heap.page_allocator;
var preload_mutex: std.Thread.Mutex = .{};
var preload_started = false;
var preloaded: ?struct { bitmap: []u8, used_rows: u32 } = null;

/// Safe to call before an EGL context exists, from any native thread.
pub fn preloadAtlas() !void {
    preload_mutex.lock();
    defer preload_mutex.unlock();
    if (preload_started) return;
    const parsed = try parseAtlasBlob(embeddedAtlasBlob());
    preloaded = .{
        .bitmap = try inflateAtlasEac(bitmap_allocator, parsed),
        .used_rows = parsed.header.used_rows,
    };
    preload_started = true;
}

fn takePreloaded(parsed: ParsedAtlas) ?[]u8 {
    preload_mutex.lock();
    defer preload_mutex.unlock();
    preload_started = true;
    const ready = preloaded orelse return null;
    std.debug.assert(ready.used_rows == parsed.header.used_rows);
    preloaded = null;
    return ready.bitmap;
}

fn releasePreloadClaim() void {
    preload_mutex.lock();
    defer preload_mutex.unlock();
    preload_started = false;
}

/// The atlas generated for this build (see `build.zig`: `velvet-bake-atlas` -> `baked_atlas`).
pub fn embeddedAtlasBlob() []const u8 {
    return @embedFile("baked_atlas");
}

pub const ColoredVertex = extern struct { pos: [2]f32, uv: [2]f32, color: [4]u8 };

pub const TextAtlas = struct {
    allocator: std.mem.Allocator,
    tex_id: gl.GLuint = 0,
    faces: [BAKED_SPECS.len]BakedFace = undefined,
    /// Per-font ASCII kerning pairs in font units (GPOS/kern via stb_truetype), [left * 95 + right].
    kern: [FONT_COUNT][KERN_N * KERN_N]i16 = undefined,
    used_rows: usize = 0,
    height: usize,
    bitmap: ?[]u8 = null,
    embedded: bool,
    face_indices: [FONT_COUNT][FACE_LOOKUP_MAX + 1]u8 = undefined,
    overflow_glyphs: usize = 0,
    missing_glyphs: usize = 0,
    /// Startup cost of the last `initEx` (inflate and GL upload), for logcat timing.
    inflate_ns: u64 = 0,
    upload_ns: u64 = 0,

    /// Loads the build-time atlas and creates the GL_R8 texture.
    pub fn init(allocator: std.mem.Allocator) !*TextAtlas {
        return initEx(allocator, true);
    }

    /// `upload == false` (CPU-only tests) loads metrics + kerning and skips inflating the bitmap.
    pub fn initEx(allocator: std.mem.Allocator, upload: bool) !*TextAtlas {
        return load(allocator, embeddedAtlasBlob(), upload, true);
    }

    pub fn initFromBlob(allocator: std.mem.Allocator, blob: []const u8, upload: bool) !*TextAtlas {
        return load(allocator, blob, upload, false);
    }

    fn load(allocator: std.mem.Allocator, blob: []const u8, upload: bool, embedded: bool) !*TextAtlas {
        const parsed = try parseAtlasBlob(blob);
        const self = try allocator.create(TextAtlas);
        errdefer allocator.destroy(self);
        self.* = .{
            .allocator = allocator,
            .used_rows = parsed.header.used_rows,
            .height = parsed.header.atlas_h,
            .embedded = embedded,
            .overflow_glyphs = parsed.header.overflow_glyphs,
            .missing_glyphs = parsed.header.missing_glyphs,
        };

        try decodeAtlasMetadata(allocator, parsed, &self.faces, &self.kern);

        for (&self.face_indices, 0..) |*indices, font| {
            for (indices, 0..) |*idx, size| idx.* = @intCast(self.nearestFace(font, @floatFromInt(size)));
        }

        if (upload) {
            var timer: ?std.time.Timer = std.time.Timer.start() catch null;
            if (embedded) self.bitmap = takePreloaded(parsed);
            errdefer if (embedded) releasePreloadClaim();
            if (self.bitmap == null) {
                self.bitmap = try inflateAtlasEac(bitmap_allocator, parsed);
                if (timer) |*t| self.inflate_ns = t.read();
            }
            try self.uploadGl();
        }
        return self;
    }

    /// Uploads the GL_COMPRESSED_R11_EAC glyph texture and releases the transient CPU buffer
    /// for embedded atlases so the decoded image never stays resident in RSS after GL upload.
    /// On EGL context loss (`recreateGl`), the embedded blob is re-inflated on demand (< 1 ms).
    pub fn uploadGl(self: *TextAtlas) !void {
        if (comptime @import("builtin").is_test) return;
        var transient_reinflated = false;
        if (self.bitmap == null) {
            if (!self.embedded) return;
            var inflate_timer: ?std.time.Timer = std.time.Timer.start() catch null;
            const parsed = try parseAtlasBlob(embeddedAtlasBlob());
            self.bitmap = try inflateAtlasEac(bitmap_allocator, parsed);
            if (inflate_timer) |*t| self.inflate_ns = t.read();
            transient_reinflated = true;
        }
        const eac_bytes = self.bitmap.?;
        defer if (self.embedded or transient_reinflated) {
            if (self.bitmap) |buf| {
                bitmap_allocator.free(buf);
                self.bitmap = null;
            }
        };

        var timer: ?std.time.Timer = std.time.Timer.start() catch null;
        gl.glGenTextures(1, &self.tex_id);
        gl.glBindTexture(gl.GL_TEXTURE_2D, self.tex_id);
        // Set non-mipmapped sampler state and immutable 1-level GL_COMPRESSED_R11_EAC storage
        // (4 bpp, core GLES 3.0) so Mali-G52 takes pre-tiled 4x4 blocks with 50% VRAM and no CPU R8 swizzle.
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_BASE_LEVEL, 0);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAX_LEVEL, 0);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
        gl.glTexStorage2D(gl.GL_TEXTURE_2D, 1, gl.GL_COMPRESSED_R11_EAC, @intCast(ATLAS_W), @intCast(self.height));
        gl.glCompressedTexSubImage2D(
            gl.GL_TEXTURE_2D,
            0,
            0,
            0,
            @intCast(ATLAS_W),
            @intCast(self.height),
            gl.GL_COMPRESSED_R11_EAC,
            @intCast(eac_bytes.len),
            eac_bytes.ptr,
        );
        if (timer) |*t| self.upload_ns = t.read();
    }

    /// `gl_valid == false` skips GL deletes (EGL context already lost/replaced).
    pub fn deinitEx(self: *TextAtlas, gl_valid: bool) void {
        if (comptime !@import("builtin").is_test) {
            if (self.tex_id != 0 and gl_valid) gl.glDeleteTextures(1, &self.tex_id);
        }
        self.tex_id = 0;
        if (self.bitmap) |bitmap| {
            bitmap_allocator.free(bitmap);
            self.bitmap = null;
        }
        if (self.embedded) releasePreloadClaim();
        self.allocator.destroy(self);
    }

    pub fn deinit(self: *TextAtlas) void {
        self.deinitEx(true);
    }

    pub const Picked = struct { face: *const BakedFace, scale: f32, tracking: f32, kern_font: usize };

    pub fn pickFace(self: *const TextAtlas, font_id: u16, font_size: u16) Picked {
        const dec = decodeFont(font_id);
        const size = @max(font_size, 10);
        const target_px: f32 = @floatFromInt(size);
        const want_fid: u16 = if (dec.base < FONT_COUNT) dec.base else FONT_ID_REGULAR;
        const idx = self.face_indices[want_fid][@min(size, self.face_indices[0].len - 1)];
        const chosen = &self.faces[idx];
        return .{
            .face = chosen,
            .scale = target_px / chosen.px,
            .tracking = dec.tracking_px orelse autoTrackingPx(want_fid, size),
            .kern_font = chosen.font_id,
        };
    }

    fn nearestFace(self: *const TextAtlas, want_fid: usize, target_px: f32) usize {
        var best_idx: usize = 0;
        var best_diff: f32 = 1e9;
        for (&self.faces, 0..) |*f, idx| {
            if (f.font_id != want_fid) continue;
            // Prefer downsampling a larger bake over upsampling a smaller one (crisper stems).
            const raw = f.px - target_px;
            const diff = if (raw >= 0) raw else -raw * 1.6;
            if (diff < best_diff) {
                best_diff = diff;
                best_idx = idx;
            }
        }
        return best_idx;
    }

    fn nextCodepointSafe(bytes: []const u8, idx: *usize) ?u21 {
        if (idx.* >= bytes.len) return null;
        const b0 = bytes[idx.*];
        const seq_len = std.unicode.utf8ByteSequenceLength(b0) catch {
            idx.* += 1;
            return '?';
        };
        if (idx.* + seq_len > bytes.len) {
            idx.* = bytes.len;
            return '?';
        }
        const cp = std.unicode.utf8Decode(bytes[idx.* .. idx.* + seq_len]) catch {
            idx.* += 1;
            return '?';
        };
        idx.* += seq_len;
        return cp;
    }

    fn glyphIndex(cp: u21) usize {
        return glyphIndexForCodepoint(cp) orelse FALLBACK_INDEX;
    }

    const no_kern_row = [_]i16{0} ** KERN_N;

    // Printable ASCII maps directly onto both the glyph and kerning indices.
    inline fn nextGlyph(bytes: []const u8, idx: *usize) usize {
        const ascii = bytes[idx.*] -% @as(u8, ASCII_FIRST);
        if (ascii < ASCII_COUNT) {
            idx.* += 1;
            return ascii;
        }
        return glyphIndex(nextCodepointSafe(bytes, idx).?);
    }

    /// Kerning between two glyph indices in output pixels.
    pub fn kernPx(self: *const TextAtlas, picked: Picked, prev_gi: usize, gi: usize) f32 {
        const a = kernClass(prev_gi) orelse return 0.0;
        const b = kernClass(gi) orelse return 0.0;
        const units = self.kern[picked.kern_font][a * KERN_N + b];
        if (units == 0) return 0.0;
        return @as(f32, @floatFromInt(units)) * picked.face.unit_scale * picked.scale;
    }

    pub const LineMeasure = struct {
        picked: Picked,
        table: *const [KERN_N * KERN_N]i16,
        spacing: f32,
        row: *const [KERN_N]i16 = &no_kern_row,
        advance: f32 = 0,
        truncated: bool = false,

        /// Append bytes ending on a glyph boundary. Keep the unrounded pen and
        /// previous kerning row, including when crossing spaces between words.
        pub fn extend(line: *LineMeasure, bytes: []const u8) void {
            const face = line.picked.face;
            const scale = line.picked.scale;
            var pen = line.advance;
            var row = line.row;
            var i: usize = 0;
            var last: usize = 0;
            while (i < bytes.len) {
                last = i;
                const gi = nextGlyph(bytes, &i);
                if (kernClass(gi)) |class| {
                    const units = row[class];
                    if (units != 0) pen += @as(f32, @floatFromInt(units)) * face.unit_scale * scale;
                    row = line.table[class * KERN_N ..][0..KERN_N];
                } else row = &no_kern_row;
                pen += face.glyphs[gi].xadvance * scale + line.spacing;
            }
            line.advance = pen;
            line.row = row;
            if (bytes.len != 0) {
                const seq_len = std.unicode.utf8ByteSequenceLength(bytes[last]) catch 1;
                line.truncated = seq_len > bytes.len - last;
            }
        }

        pub fn width(line: LineMeasure) f32 {
            return @ceil(@max(line.advance, 0.0));
        }
    };

    pub fn lineMeasure(self: *const TextAtlas, font_id: u16, font_size: u16, letter_spacing: u16) LineMeasure {
        const picked = self.pickFace(font_id, font_size);
        return .{ .picked = picked, .table = &self.kern[picked.kern_font], .spacing = @as(f32, @floatFromInt(letter_spacing)) + picked.tracking };
    }

    pub fn measureText(
        self: *const TextAtlas,
        text: []const u8,
        font_id: u16,
        font_size: u16,
        letter_spacing: u16,
    ) clay.Clay_Dimensions {
        var line = self.lineMeasure(font_id, font_size, letter_spacing);
        line.extend(text);
        const face = line.picked.face;
        const height = (face.ascent - face.descent) * line.picked.scale;
        return .{ .width = line.width(), .height = @ceil(@max(height, @as(f32, @floatFromInt(font_size)))) };
    }

    /// Callback adapter compatible with `ui.MeasureTextFn`.
    pub fn measureCallback(
        text: []const u8,
        font_id: u16,
        font_size: u16,
        letter_spacing: u16,
        user_data: ?*anyopaque,
    ) clay.Clay_Dimensions {
        const self: *const TextAtlas = @ptrCast(@alignCast(user_data orelse return .{ .width = 0, .height = 20 }));
        return self.measureText(text, font_id, font_size, letter_spacing);
    }

    /// Appends textured glyph triangles `(x, y, u, v)` into `verts` for a single line of text.
    /// Pen advances fractionally (kerning + tracking), but every glyph origin snaps to whole pixels.
    pub fn appendQuads(
        self: *const TextAtlas,
        verts: *std.ArrayList(f32),
        text: []const u8,
        x: f32,
        y: f32,
        box_h: f32,
        font_id: u16,
        font_size: u16,
        letter_spacing: u16,
    ) void {
        self.appendGlyphs(verts, text, x, y, box_h, font_id, font_size, letter_spacing, undefined);
    }

    pub fn appendColoredQuads(
        self: *const TextAtlas,
        verts: *std.ArrayList(ColoredVertex),
        text: []const u8,
        x: f32,
        y: f32,
        box_h: f32,
        font_id: u16,
        font_size: u16,
        letter_spacing: u16,
        color: [4]f32,
    ) void {
        var rgba: [4]u8 = undefined;
        for (&rgba, color) |*byte, channel| byte.* = @intFromFloat(@round(std.math.clamp(channel, 0.0, 1.0) * 255.0));
        self.appendGlyphs(verts, text, x, y, box_h, font_id, font_size, letter_spacing, rgba);
    }

    fn appendGlyphs(
        self: *const TextAtlas,
        verts: anytype,
        text: []const u8,
        x: f32,
        y: f32,
        box_h: f32,
        font_id: u16,
        font_size: u16,
        letter_spacing: u16,
        color: [4]u8,
    ) void {
        const picked = self.pickFace(font_id, font_size);
        const face = picked.face;
        const scale = picked.scale;
        const ls: f32 = @as(f32, @floatFromInt(letter_spacing)) + picked.tracking;

        const glyph_h = (face.ascent - face.descent) * scale;
        const top_pad = (box_h - glyph_h) * 0.5;
        const baseline_y = @round(y + top_pad + face.ascent * scale);
        var pen_x = @round(x);

        const colored = @TypeOf(verts.*) == std.ArrayList(ColoredVertex);
        const per_glyph = if (colored) 4 else 24;
        const table = &self.kern[picked.kern_font];
        var row = &no_kern_row;
        const reserved = if (std.math.mul(usize, text.len, per_glyph)) |capacity| blk: {
            verts.ensureUnusedCapacity(capacity) catch break :blk false;
            break :blk true;
        } else |_| false;
        var i: usize = 0;
        while (i < text.len) {
            const gi = nextGlyph(text, &i);
            if (kernClass(gi)) |class| {
                const units = row[class];
                if (units != 0) pen_x += @as(f32, @floatFromInt(units)) * face.unit_scale * scale;
                row = table[class * KERN_N ..][0..KERN_N];
            } else row = &no_kern_row;
            const g = &face.glyphs[gi];
            if (g.w > 0.0 and g.h > 0.0) {
                const gx0 = @round(pen_x + g.xoff * scale);
                const gy0 = baseline_y + @round(g.yoff * scale);
                const gx1 = gx0 + g.w * scale;
                const gy1 = gy0 + g.h * scale;
                const corners = [4][4]f32{
                    .{ gx0, gy0, g.u0, g.v0 },
                    .{ gx1, gy0, g.u1, g.v0 },
                    .{ gx1, gy1, g.u1, g.v1 },
                    .{ gx0, gy1, g.u0, g.v1 },
                };
                if (!reserved) verts.ensureUnusedCapacity(per_glyph) catch return;
                const indices = if (colored) .{ 0, 1, 2, 3 } else .{ 0, 1, 2, 0, 2, 3 };
                inline for (indices) |corner| {
                    const v = corners[corner];
                    if (colored) {
                        verts.appendAssumeCapacity(.{ .pos = .{ v[0], v[1] }, .uv = .{ v[2], v[3] }, .color = color });
                    } else {
                        verts.appendSliceAssumeCapacity(&v);
                    }
                }
            }
            pen_x += g.xadvance * scale + ls;
        }
    }
};
