const std = @import("std");
const gl = @import("gl.zig").c;
const clay = @import("../ui/clay_c.zig").c;

const stb = @cImport({
    @cInclude("stddef.h");
    @cInclude("stb_truetype.h");
});

const FONT_REGULAR_BYTES = @embedFile("font_regular");
const FONT_BOLD_BYTES = @embedFile("font_bold");

pub const ATLAS_W: usize = 2048;
pub const ATLAS_H: usize = 1024;

// Extended symbols beyond ASCII 32..126
const EXTRA_CODEPOINTS = [_]u21{
    0x00B7, // · middle dot
    0x00BB, // » right guillemet
    0x2014, // — em dash
    0x2022, // • bullet
    0x2026, // … ellipsis
    0x2605, // ★ star
    0x2713, // ✓ check
};

const ASCII_FIRST: u21 = 32;
const ASCII_COUNT: usize = 95; // 32..126
const GLYPHS_PER_FACE: usize = ASCII_COUNT + EXTRA_CODEPOINTS.len;

const BAKED_SPECS = [_]struct { font_id: u16, px: f32 }{
    .{ .font_id = 0, .px = 16.0 },
    .{ .font_id = 0, .px = 19.0 },
    .{ .font_id = 0, .px = 21.0 },
    .{ .font_id = 0, .px = 24.0 },
    .{ .font_id = 1, .px = 15.0 },
    .{ .font_id = 1, .px = 18.0 },
    .{ .font_id = 1, .px = 21.0 },
    .{ .font_id = 1, .px = 26.0 },
    .{ .font_id = 1, .px = 34.0 },
    .{ .font_id = 1, .px = 46.0 },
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
    ascent: f32,
    descent: f32,
    line_gap: f32,
    glyphs: [GLYPHS_PER_FACE]GlyphMetric = [_]GlyphMetric{.{}} ** GLYPHS_PER_FACE,
};

fn glyphIndexForCodepoint(cp: u21) ?usize {
    if (cp >= ASCII_FIRST and cp < ASCII_FIRST + ASCII_COUNT) {
        return @intCast(cp - ASCII_FIRST);
    }
    for (EXTRA_CODEPOINTS, 0..) |extra, idx| {
        if (cp == extra) return ASCII_COUNT + idx;
    }
    return null;
}

fn codepointForIndex(idx: usize) u21 {
    if (idx < ASCII_COUNT) return @intCast(ASCII_FIRST + idx);
    return EXTRA_CODEPOINTS[idx - ASCII_COUNT];
}

pub const TextAtlas = struct {
    allocator: std.mem.Allocator,
    tex_id: gl.GLuint = 0,
    faces: [BAKED_SPECS.len]BakedFace = undefined,

    pub fn init(allocator: std.mem.Allocator) !*TextAtlas {
        const self = try allocator.create(TextAtlas);
        errdefer allocator.destroy(self);
        self.* = .{ .allocator = allocator };

        var info_reg: stb.stbtt_fontinfo = undefined;
        var info_bold: stb.stbtt_fontinfo = undefined;
        if (stb.stbtt_InitFont(&info_reg, FONT_REGULAR_BYTES.ptr, 0) == 0) return error.FontInitFailed;
        if (stb.stbtt_InitFont(&info_bold, FONT_BOLD_BYTES.ptr, 0) == 0) return error.FontInitFailed;

        const bitmap = try allocator.alloc(u8, ATLAS_W * ATLAS_H);
        defer allocator.free(bitmap);
        @memset(bitmap, 0);

        var pen_x: usize = 2;
        var pen_y: usize = 2;
        var row_h: usize = 0;

        for (BAKED_SPECS, 0..) |spec, face_idx| {
            const info = if (spec.font_id == 1) &info_bold else &info_reg;
            const scale = stb.stbtt_ScaleForPixelHeight(info, spec.px);

            var asc: c_int = 0;
            var desc: c_int = 0;
            var lg: c_int = 0;
            stb.stbtt_GetFontVMetrics(info, &asc, &desc, &lg);

            self.faces[face_idx] = .{
                .font_id = spec.font_id,
                .px = spec.px,
                .ascent = @as(f32, @floatFromInt(asc)) * scale,
                .descent = @as(f32, @floatFromInt(desc)) * scale,
                .line_gap = @as(f32, @floatFromInt(lg)) * scale,
            };

            for (0..GLYPHS_PER_FACE) |gi| {
                const cp = codepointForIndex(gi);
                const glyph_id = stb.stbtt_FindGlyphIndex(info, @intCast(cp));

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

                var metric = GlyphMetric{
                    .xoff = @floatFromInt(x0),
                    .yoff = @floatFromInt(y0),
                    .w = @floatFromInt(gw),
                    .h = @floatFromInt(gh),
                    .xadvance = @as(f32, @floatFromInt(adv)) * scale,
                };

                if (gw > 0 and gh > 0) {
                    if (pen_x + gw + 2 >= ATLAS_W) {
                        pen_x = 2;
                        pen_y += row_h + 2;
                        row_h = 0;
                    }
                    if (pen_y + gh + 2 < ATLAS_H) {
                        const dst = bitmap.ptr + pen_y * ATLAS_W + pen_x;
                        stb.stbtt_MakeGlyphBitmap(
                            info,
                            dst,
                            @intCast(gw),
                            @intCast(gh),
                            @intCast(ATLAS_W),
                            scale,
                            scale,
                            glyph_id,
                        );
                        metric.u0 = @as(f32, @floatFromInt(pen_x)) / @as(f32, @floatFromInt(ATLAS_W));
                        metric.v0 = @as(f32, @floatFromInt(pen_y)) / @as(f32, @floatFromInt(ATLAS_H));
                        metric.u1 = @as(f32, @floatFromInt(pen_x + gw)) / @as(f32, @floatFromInt(ATLAS_W));
                        metric.v1 = @as(f32, @floatFromInt(pen_y + gh)) / @as(f32, @floatFromInt(ATLAS_H));
                        pen_x += gw + 2;
                        row_h = @max(row_h, gh);
                    }
                }

                self.faces[face_idx].glyphs[gi] = metric;
            }
        }

        // Upload GL_R8 atlas texture to GPU
        var tid: gl.GLuint = 0;
        gl.glGenTextures(1, &tid);
        gl.glBindTexture(gl.GL_TEXTURE_2D, tid);
        gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 1);
        gl.glTexImage2D(
            gl.GL_TEXTURE_2D,
            0,
            gl.GL_R8,
            @intCast(ATLAS_W),
            @intCast(ATLAS_H),
            0,
            gl.GL_RED,
            gl.GL_UNSIGNED_BYTE,
            bitmap.ptr,
        );
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
        gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 4);
        self.tex_id = tid;

        return self;
    }

    pub fn deinit(self: *TextAtlas) void {
        if (self.tex_id != 0) {
            gl.glDeleteTextures(1, &self.tex_id);
            self.tex_id = 0;
        }
        self.allocator.destroy(self);
    }

    pub fn pickFace(self: *const TextAtlas, font_id: u16, font_size: u16) struct { face: *const BakedFace, scale: f32 } {
        const target_px: f32 = @floatFromInt(@max(font_size, 10));
        const want_fid: u16 = if (font_id == 1) 1 else 0;
        var best_idx: usize = 0;
        var best_diff: f32 = 1e9;
        for (&self.faces, 0..) |*f, idx| {
            if (f.font_id != want_fid) continue;
            const diff = @abs(f.px - target_px);
            if (diff < best_diff) {
                best_diff = diff;
                best_idx = idx;
            }
        }
        const chosen = &self.faces[best_idx];
        return .{ .face = chosen, .scale = target_px / chosen.px };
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
        const ls: f32 = @floatFromInt(letter_spacing);

        var width: f32 = 0.0;
        var i: usize = 0;
        while (nextCodepointSafe(text, &i)) |cp| {
            const gi = glyphIndexForCodepoint(cp) orelse glyphIndexForCodepoint(' ') orelse continue;
            width += face.glyphs[gi].xadvance * scale + ls;
        }
        const height = (face.ascent - face.descent) * scale;
        return .{
            .width = @ceil(width),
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
        const ls: f32 = @floatFromInt(letter_spacing);

        // Optically center baseline inside Clay's text bounding box
        const glyph_h = (face.ascent - face.descent) * scale;
        const top_pad = (box_h - glyph_h) * 0.5;
        const baseline_y = @floor(y + top_pad + face.ascent * scale);
        var pen_x = @floor(x);

        var i: usize = 0;
        while (nextCodepointSafe(text, &i)) |cp| {
            const gi = glyphIndexForCodepoint(cp) orelse glyphIndexForCodepoint(' ') orelse continue;
            const g = face.glyphs[gi];
            if (g.w > 0.0 and g.h > 0.0) {
                const gx0 = pen_x + g.xoff * scale;
                const gy0 = baseline_y + g.yoff * scale;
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
        }
    }
};
