//! Build-time host tool: rasterizes the Velvet text atlas with stb_truetype and writes `velvet_atlas.bin`
//! (format documented in `render/text.zig`). `zig build` runs it on the host and embeds the output as the
//! `baked_atlas` module, so the TV never ships .ttf bytes or runs GPOS lookups / glyph rasterization.
//!
//!   velvet-bake-atlas <out.bin>
const std = @import("std");
const text = @import("render/text.zig");

const stb = @cImport({
    @cInclude("stddef.h");
    @cInclude("stb_truetype.h");
});

const FONT_BLOBS = [text.FONT_COUNT][]const u8{
    @embedFile("font_regular"),
    @embedFile("font_bold"),
    @embedFile("font_serif"),
    @embedFile("font_display"),
};

const ATLAS_W = text.ATLAS_W;
const ATLAS_H = text.ATLAS_H;
const KERN_N = text.KERN_N;
const GLYPHS_PER_FACE = text.GLYPHS_PER_FACE;

const Baked = struct {
    faces: [text.BAKED_SPECS.len]text.BakedFace,
    kern: [text.FONT_COUNT][KERN_N * KERN_N]i16,
    bitmap: []u8, // ATLAS_W * ATLAS_H
    used_rows: usize,
    overflow_glyphs: usize,
    missing_glyphs: usize,
};

fn bake(allocator: std.mem.Allocator) !*Baked {
    const out = try allocator.create(Baked);
    errdefer allocator.destroy(out);
    out.used_rows = 0;
    out.overflow_glyphs = 0;
    out.missing_glyphs = 0;

    var infos: [text.FONT_COUNT]stb.stbtt_fontinfo = undefined;
    for (FONT_BLOBS, 0..) |blob, i| {
        if (stb.stbtt_InitFont(&infos[i], blob.ptr, 0) == 0) return error.FontInitFailed;
    }

    // ---- Kerning tables (ASCII pairs; accented letters fold onto these at runtime)
    for (0..text.FONT_COUNT) |fi| {
        var ids: [KERN_N]c_int = undefined;
        for (0..KERN_N) |a| ids[a] = stb.stbtt_FindGlyphIndex(&infos[fi], @intCast(text.ASCII_FIRST + a));
        for (0..KERN_N) |a| {
            for (0..KERN_N) |b| {
                // Space never kerns in our faces.
                const k: c_int = if (a == 0 or b == 0 or ids[a] == 0 or ids[b] == 0)
                    0
                else
                    stb.stbtt_GetGlyphKernAdvance(&infos[fi], ids[a], ids[b]);
                out.kern[fi][a * KERN_N + b] = @intCast(std.math.clamp(k, -32768, 32767));
            }
        }
    }

    // ---- Collect every glyph rect, then shelf-pack tallest-first for a dense atlas
    const Rect = struct { face: u16, gi: u16, glyph_id: c_int, w: u16, h: u16, x: u16 = 0, y: u16 = 0, placed: bool = false };
    var rects = std.ArrayList(Rect).init(allocator);
    defer rects.deinit();

    for (text.BAKED_SPECS, 0..) |spec, face_idx| {
        const info = &infos[spec.font_id];
        const scale = stb.stbtt_ScaleForMappingEmToPixels(info, spec.px);
        var asc: c_int = 0;
        var desc: c_int = 0;
        var lg: c_int = 0;
        stb.stbtt_GetFontVMetrics(info, &asc, &desc, &lg);
        out.faces[face_idx] = .{
            .font_id = spec.font_id,
            .px = spec.px,
            .unit_scale = scale,
            .ascent = @as(f32, @floatFromInt(asc)) * scale,
            .descent = @as(f32, @floatFromInt(desc)) * scale,
            .line_gap = @as(f32, @floatFromInt(lg)) * scale,
        };
        for (0..GLYPHS_PER_FACE) |gi| {
            const cp = text.codepointForIndex(gi);
            var glyph_id = stb.stbtt_FindGlyphIndex(info, @intCast(cp));
            if (glyph_id == 0) {
                if (cp != 0xA0 and cp != 0xAD) out.missing_glyphs += 1;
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
            out.faces[face_idx].glyphs[gi] = .{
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
            out.overflow_glyphs += 1;
            continue;
        }
        r.x = @intCast(pen_x);
        r.y = @intCast(pen_y);
        r.placed = true;
        pen_x += r.w + 1;
        row_h = @max(row_h, r.h);
    }
    out.used_rows = @min(pen_y + row_h, ATLAS_H);

    out.bitmap = try allocator.alloc(u8, ATLAS_W * ATLAS_H);
    @memset(out.bitmap, 0);
    const aw: f32 = @floatFromInt(ATLAS_W);
    const ah: f32 = @floatFromInt(ATLAS_H);
    for (rects.items) |r| {
        const face = &out.faces[r.face];
        const g = &face.glyphs[r.gi];
        if (!r.placed) {
            // Never leave invisible ink with an advance: route to the visible fallback glyph.
            g.* = face.glyphs[text.FALLBACK_INDEX];
            continue;
        }
        const info = &infos[face.font_id];
        stb.stbtt_MakeGlyphBitmap(info, out.bitmap.ptr + @as(usize, r.y) * ATLAS_W + r.x, r.w, r.h, @intCast(ATLAS_W), face.unit_scale, face.unit_scale, r.glyph_id);
        g.u0 = @as(f32, @floatFromInt(r.x)) / aw;
        g.v0 = @as(f32, @floatFromInt(r.y)) / ah;
        g.u1 = @as(f32, @floatFromInt(@as(usize, r.x) + r.w)) / aw;
        g.v1 = @as(f32, @floatFromInt(@as(usize, r.y) + r.h)) / ah;
    }
    return out;
}

pub fn main() !void {
    var arena_state = std.heap.ArenaAllocator.init(std.heap.page_allocator);
    defer arena_state.deinit();
    const arena = arena_state.allocator();

    const args = try std.process.argsAlloc(arena);
    if (args.len != 2) {
        std.debug.print("usage: velvet-bake-atlas <out.bin>\n", .{});
        return error.InvalidArguments;
    }

    const baked = try bake(arena);
    if (baked.overflow_glyphs > 0) std.debug.print("velvet-bake-atlas: warning: {d} glyphs overflowed the atlas (routed to fallback)\n", .{baked.overflow_glyphs});

    const used_bytes = baked.bitmap[0 .. ATLAS_W * baked.used_rows];
    var compressed = std.ArrayList(u8).init(arena);
    var src = std.io.fixedBufferStream(used_bytes);
    try std.compress.zlib.compress(src.reader(), compressed.writer(), .{ .level = .best });

    var blob = std.ArrayList(u8).init(arena);
    try text.writeAtlasPrefix(blob.writer(), .{
        .atlas_w = ATLAS_W,
        .atlas_h = ATLAS_H,
        .used_rows = @intCast(baked.used_rows),
        .overflow_glyphs = @intCast(baked.overflow_glyphs),
        .missing_glyphs = @intCast(baked.missing_glyphs),
        .face_count = text.BAKED_SPECS.len,
        .kern_bytes_len = text.KERN_BYTES_LEN,
        .compressed_bitmap_len = @intCast(compressed.items.len),
    }, &baked.faces, &baked.kern);
    try blob.appendSlice(compressed.items);

    // Round-trip the blob through the runtime parser + inflater before handing it to the build.
    const parsed = try text.parseAtlasBlob(blob.items);
    const check = try text.inflateAtlasBitmap(arena, parsed);
    if (!std.mem.eql(u8, check, baked.bitmap)) return error.AtlasRoundTripMismatch;

    var file = try std.fs.cwd().createFile(args[1], .{});
    defer file.close();
    try file.writeAll(blob.items);
}
