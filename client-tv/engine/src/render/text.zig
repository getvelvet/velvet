const std = @import("std");
const gl = @import("gl.zig").c;
const clay = @import("../ui/clay_c.zig").c;

const stb = @cImport({
    @cInclude("stddef.h");
    @cInclude("stb_truetype.h");
});

const FONT_REGULAR_BYTES = @embedFile("font_regular");
const FONT_BOLD_BYTES = @embedFile("font_bold");
const FONT_SERIF_BYTES = @embedFile("font_serif");
const FONT_DISPLAY_BYTES = @embedFile("font_display");

pub const FONT_ID_REGULAR: u16 = 0;
pub const FONT_ID_BOLD: u16 = 1;
pub const FONT_ID_SERIF: u16 = 2; // Newsreader (16pt text cut <= 30px, opsz=72 display cut >= 34px)
pub const FONT_SERIF: u16 = FONT_ID_SERIF;
/// Internal: Newsreader static `opsz=72` display instance, auto-selected for serif text >= 34px.
pub const FONT_ID_DISPLAY: u16 = 3;
const FONT_COUNT: usize = 4;

/// Serif sizes at or above this use the high-contrast opsz=72 display cut.
pub const DISPLAY_MIN_PX: u16 = 34;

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

/// Automatic optical tracking: display serif tightens to about -0.022em (editorial titles).
fn autoTrackingPx(base: u16, size: u16) f32 {
    if ((base == FONT_ID_SERIF or base == FONT_ID_DISPLAY) and size >= 40) {
        return -0.022 * @as(f32, @floatFromInt(size));
    }
    return 0.0;
}

// -----------------------------------------------------------------------------
// Glyph coverage
// -----------------------------------------------------------------------------
const ASCII_FIRST: u21 = 32;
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
const FALLBACK_INDEX: usize = '?' - ASCII_FIRST; // visible fallback for unbaked codepoints

pub fn glyphIndexForCodepoint(cp: u21) ?usize {
    if (cp >= ASCII_FIRST and cp < ASCII_FIRST + ASCII_COUNT) return @intCast(cp - ASCII_FIRST);
    if (cp >= LATIN_FIRST and cp <= LATIN_LAST) return ASCII_COUNT + @as(usize, cp - LATIN_FIRST);
    for (EXTRA_CODEPOINTS, 0..) |extra, idx| {
        if (cp == extra) return ASCII_COUNT + LATIN_COUNT + idx;
    }
    return null;
}

fn codepointForIndex(idx: usize) u21 {
    if (idx < ASCII_COUNT) return @intCast(ASCII_FIRST + idx);
    if (idx < ASCII_COUNT + LATIN_COUNT) return @intCast(LATIN_FIRST + (idx - ASCII_COUNT));
    return EXTRA_CODEPOINTS[idx - ASCII_COUNT - LATIN_COUNT];
}

// Kerning folds accented Latin letters onto their ASCII base so "Té", "Āv" etc. kern like "Te", "Av".
const LATIN1_FOLD = "AAAAAAACEEEEIIII" ++ "DNOOOOO\x00OUUUUY\x00s" ++ "aaaaaaaceeeeiiii" ++ "dnooooo\x00ouuuuy\x00y"; // U+00C0..U+00FF
const LATIN_EXT_A_FOLD = "AaAaAaCcCcCcCcDd" ++ "DdEeEeEeEeEeGgGg" ++ "GgGgHhHhIiIiIiIi" ++ "IiIiJjKkkLlLlLlL" ++
    "lLlNnNnNnnNnOoOo" ++ "OoOoRrRrRrSsSsSs" ++ "SsTtTtTtUuUuUuUu" ++ "UuUuWwYyYZzZzZzs"; // U+0100..U+017F

/// ASCII kerning class (0..94) for a glyph index, or null when the glyph never kerns.
fn kernClass(gi: usize) ?usize {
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

// Exact bakes for the v2 10-foot scale so common sizes render 1:1 with zero resample blur.
// Serif <= 30px uses the 16pt text cut; serif >= 34px is served by the opsz=72 display cut (font 3).
const BAKED_SPECS = [_]struct { font_id: u16, px: f32 }{
    .{ .font_id = 0, .px = 18.0 },
    .{ .font_id = 0, .px = 20.0 },
    .{ .font_id = 0, .px = 22.0 },
    .{ .font_id = 0, .px = 23.0 },
    .{ .font_id = 0, .px = 25.0 },
    .{ .font_id = 0, .px = 26.0 },
    .{ .font_id = 0, .px = 30.0 },
    .{ .font_id = 1, .px = 18.0 },
    .{ .font_id = 1, .px = 20.0 },
    .{ .font_id = 1, .px = 22.0 },
    .{ .font_id = 1, .px = 24.0 },
    .{ .font_id = 1, .px = 25.0 },
    .{ .font_id = 1, .px = 26.0 },
    .{ .font_id = 1, .px = 32.0 },
    .{ .font_id = 2, .px = 26.0 },
    .{ .font_id = 2, .px = 30.0 },
    .{ .font_id = 3, .px = 34.0 },
    .{ .font_id = 3, .px = 40.0 },
    .{ .font_id = 3, .px = 44.0 },
    .{ .font_id = 3, .px = 48.0 },
    .{ .font_id = 3, .px = 56.0 },
    .{ .font_id = 3, .px = 72.0 },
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

const KERN_N: usize = ASCII_COUNT;

pub const TextAtlas = struct {
    allocator: std.mem.Allocator,
    tex_id: gl.GLuint = 0,
    faces: [BAKED_SPECS.len]BakedFace = undefined,
    /// Per-font ASCII kerning pairs in font units (GPOS/kern via stb_truetype), [left * 95 + right].
    kern: [FONT_COUNT][KERN_N * KERN_N]i16 = undefined,
    used_rows: usize = 0,
    overflow_glyphs: usize = 0,
    missing_glyphs: usize = 0,

    /// Bakes the atlas on the CPU and (when `upload`) creates the GL_R8 texture.
    pub fn init(allocator: std.mem.Allocator) !*TextAtlas {
        return initEx(allocator, true);
    }

    pub fn initEx(allocator: std.mem.Allocator, upload: bool) !*TextAtlas {
        const self = try allocator.create(TextAtlas);
        errdefer allocator.destroy(self);
        self.* = .{ .allocator = allocator };

        var infos: [FONT_COUNT]stb.stbtt_fontinfo = undefined;
        const blobs = [FONT_COUNT][]const u8{ FONT_REGULAR_BYTES, FONT_BOLD_BYTES, FONT_SERIF_BYTES, FONT_DISPLAY_BYTES };
        for (blobs, 0..) |blob, i| {
            if (stb.stbtt_InitFont(&infos[i], blob.ptr, 0) == 0) return error.FontInitFailed;
        }

        // ---- Kerning tables (ASCII pairs; accented letters fold onto these)
        for (0..FONT_COUNT) |fi| {
            var ids: [KERN_N]c_int = undefined;
            for (0..KERN_N) |a| ids[a] = stb.stbtt_FindGlyphIndex(&infos[fi], @intCast(ASCII_FIRST + a));
            for (0..KERN_N) |a| {
                for (0..KERN_N) |b| {
                    // Space never kerns in our faces; skip the lookups for speed on ARM.
                    const k: c_int = if (a == 0 or b == 0 or ids[a] == 0 or ids[b] == 0)
                        0
                    else
                        stb.stbtt_GetGlyphKernAdvance(&infos[fi], ids[a], ids[b]);
                    self.kern[fi][a * KERN_N + b] = @intCast(std.math.clamp(k, -32768, 32767));
                }
            }
        }

        // ---- Collect every glyph rect, then shelf-pack tallest-first for a dense atlas
        const Rect = struct { face: u16, gi: u16, glyph_id: c_int, w: u16, h: u16, x: u16 = 0, y: u16 = 0, placed: bool = false };
        var rects = std.ArrayList(Rect).init(allocator);
        defer rects.deinit();

        for (BAKED_SPECS, 0..) |spec, face_idx| {
            const info = &infos[spec.font_id];
            const scale = stb.stbtt_ScaleForMappingEmToPixels(info, spec.px);
            var asc: c_int = 0;
            var desc: c_int = 0;
            var lg: c_int = 0;
            stb.stbtt_GetFontVMetrics(info, &asc, &desc, &lg);
            self.faces[face_idx] = .{
                .font_id = spec.font_id,
                .px = spec.px,
                .unit_scale = scale,
                .ascent = @as(f32, @floatFromInt(asc)) * scale,
                .descent = @as(f32, @floatFromInt(desc)) * scale,
                .line_gap = @as(f32, @floatFromInt(lg)) * scale,
            };
            for (0..GLYPHS_PER_FACE) |gi| {
                const cp = codepointForIndex(gi);
                var glyph_id = stb.stbtt_FindGlyphIndex(info, @intCast(cp));
                if (glyph_id == 0) {
                    if (cp != 0xA0 and cp != 0xAD) self.missing_glyphs += 1;
                    glyph_id = stb.stbtt_FindGlyphIndex(info, if (cp == 0xA0) ' ' else '?');
                }
                var adv: c_int = 0;
                var lsb: c_int = 0;
                stb.stbtt_GetGlyphHMetrics(info, glyph_id, &adv, &lsb);
                var x0: c_int = 0;
                var y0: c_int = 0;
                var x1: c_int = 0;
                var y1: c_int = 0;
                stb.stbtt_GetGlyphBitmapBox(info, glyph_id, scale, scale, &x0, &y0, &x1, &y1);
                const gw: usize = @intCast(@max(0, x1 - x0));
                const gh: usize = @intCast(@max(0, y1 - y0));
                self.faces[face_idx].glyphs[gi] = .{
                    .xoff = @floatFromInt(x0),
                    .yoff = @floatFromInt(y0),
                    .w = @floatFromInt(gw),
                    .h = @floatFromInt(gh),
                    .xadvance = @as(f32, @floatFromInt(adv)) * scale,
                };
                if (gw > 0 and gh > 0) {
                    try rects.append(.{ .face = @intCast(face_idx), .gi = @intCast(gi), .glyph_id = glyph_id, .w = @intCast(gw), .h = @intCast(gh) });
                }
            }
        }

        std.mem.sort(Rect, rects.items, {}, struct {
            fn lt(_: void, a: Rect, b: Rect) bool {
                if (a.h != b.h) return a.h > b.h;
                return a.w > b.w;
            }
        }.lt);

        var pen_x: usize = 1;
        var pen_y: usize = 1;
        var row_h: usize = 0;
        for (rects.items) |*r| {
            if (pen_x + r.w + 1 > ATLAS_W) {
                pen_x = 1;
                pen_y += row_h + 1;
                row_h = 0;
            }
            if (pen_y + r.h + 1 > ATLAS_H) {
                self.overflow_glyphs += 1;
                continue;
            }
            r.x = @intCast(pen_x);
            r.y = @intCast(pen_y);
            r.placed = true;
            pen_x += r.w + 1;
            row_h = @max(row_h, r.h);
        }
        self.used_rows = pen_y + row_h;

        const bitmap = try allocator.alloc(u8, ATLAS_W * ATLAS_H);
        defer allocator.free(bitmap);
        @memset(bitmap, 0);
        const aw: f32 = @floatFromInt(ATLAS_W);
        const ah: f32 = @floatFromInt(ATLAS_H);
        for (rects.items) |r| {
            const face = &self.faces[r.face];
            const g = &face.glyphs[r.gi];
            if (!r.placed) {
                // Never leave invisible ink with an advance: route to the visible fallback glyph.
                g.* = face.glyphs[FALLBACK_INDEX];
                continue;
            }
            const info = &infos[face.font_id];
            stb.stbtt_MakeGlyphBitmap(info, bitmap.ptr + @as(usize, r.y) * ATLAS_W + r.x, r.w, r.h, @intCast(ATLAS_W), face.unit_scale, face.unit_scale, r.glyph_id);
            g.u0 = @as(f32, @floatFromInt(r.x)) / aw;
            g.v0 = @as(f32, @floatFromInt(r.y)) / ah;
            g.u1 = @as(f32, @floatFromInt(@as(usize, r.x) + r.w)) / aw;
            g.v1 = @as(f32, @floatFromInt(@as(usize, r.y) + r.h)) / ah;
        }
        if (self.overflow_glyphs > 0) std.log.warn("Velvet text atlas overflow: {d} glyphs routed to fallback", .{self.overflow_glyphs});

        if (upload) {
            var tid: gl.GLuint = 0;
            gl.glGenTextures(1, &tid);
            gl.glBindTexture(gl.GL_TEXTURE_2D, tid);
            gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 1);
            gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_R8, @intCast(ATLAS_W), @intCast(ATLAS_H), 0, gl.GL_RED, gl.GL_UNSIGNED_BYTE, bitmap.ptr);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
            gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 4);
            self.tex_id = tid;
        }
        return self;
    }

    /// `gl_valid == false` skips GL deletes (EGL context already lost/replaced).
    pub fn deinitEx(self: *TextAtlas, gl_valid: bool) void {
        if (self.tex_id != 0 and gl_valid) gl.glDeleteTextures(1, &self.tex_id);
        self.tex_id = 0;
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
        var want_fid: u16 = if (dec.base < FONT_COUNT) dec.base else FONT_ID_REGULAR;
        if (want_fid == FONT_ID_SERIF and size >= DISPLAY_MIN_PX) want_fid = FONT_ID_DISPLAY;
        if (want_fid == FONT_ID_DISPLAY and size < DISPLAY_MIN_PX) want_fid = FONT_ID_SERIF;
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
        const chosen = &self.faces[best_idx];
        return .{
            .face = chosen,
            .scale = target_px / chosen.px,
            .tracking = dec.tracking_px orelse autoTrackingPx(want_fid, size),
            .kern_font = chosen.font_id,
        };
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

    /// Kerning between two glyph indices in output pixels.
    pub fn kernPx(self: *const TextAtlas, picked: Picked, prev_gi: usize, gi: usize) f32 {
        const a = kernClass(prev_gi) orelse return 0.0;
        const b = kernClass(gi) orelse return 0.0;
        const units = self.kern[picked.kern_font][a * KERN_N + b];
        if (units == 0) return 0.0;
        return @as(f32, @floatFromInt(units)) * picked.face.unit_scale * picked.scale;
    }

    pub fn measureText(
        self: *const TextAtlas,
        text: []const u8,
        font_id: u16,
        font_size: u16,
        letter_spacing: u16,
    ) clay.Clay_Dimensions {
        const picked = self.pickFace(font_id, font_size);
        const face = picked.face;
        const scale = picked.scale;
        const ls: f32 = @as(f32, @floatFromInt(letter_spacing)) + picked.tracking;

        var width: f32 = 0.0;
        var i: usize = 0;
        var prev: ?usize = null;
        while (nextCodepointSafe(text, &i)) |cp| {
            const gi = glyphIndex(cp);
            if (prev) |p| width += self.kernPx(picked, p, gi);
            width += face.glyphs[gi].xadvance * scale + ls;
            prev = gi;
        }
        const height = (face.ascent - face.descent) * scale;
        return .{
            .width = @ceil(@max(width, 0.0)),
            .height = @ceil(@max(height, @as(f32, @floatFromInt(font_size)))),
        };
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
        const picked = self.pickFace(font_id, font_size);
        const face = picked.face;
        const scale = picked.scale;
        const ls: f32 = @as(f32, @floatFromInt(letter_spacing)) + picked.tracking;

        const glyph_h = (face.ascent - face.descent) * scale;
        const top_pad = (box_h - glyph_h) * 0.5;
        const baseline_y = @round(y + top_pad + face.ascent * scale);
        var pen_x = @round(x);

        var i: usize = 0;
        var prev: ?usize = null;
        while (nextCodepointSafe(text, &i)) |cp| {
            const gi = glyphIndex(cp);
            if (prev) |p| pen_x += self.kernPx(picked, p, gi);
            const g = face.glyphs[gi];
            if (g.w > 0.0 and g.h > 0.0) {
                const gx0 = @round(pen_x + g.xoff * scale);
                const gy0 = baseline_y + @round(g.yoff * scale);
                const gx1 = gx0 + g.w * scale;
                const gy1 = gy0 + g.h * scale;
                const quad = [_]f32{
                    gx0, gy0, g.u0, g.v0,
                    gx1, gy0, g.u1, g.v0,
                    gx1, gy1, g.u1, g.v1,
                    gx0, gy0, g.u0, g.v0,
                    gx1, gy1, g.u1, g.v1,
                    gx0, gy1, g.u0, g.v1,
                };
                verts.appendSlice(&quad) catch {};
            }
            pen_x += g.xadvance * scale + ls;
            prev = gi;
        }
    }
};
