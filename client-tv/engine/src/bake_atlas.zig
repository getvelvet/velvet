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
    @embedFile("font_title"),
    @embedFile("font_mono"),
    @embedFile("font_brand"),
};

const ATLAS_W = text.ATLAS_W;
const ATLAS_H = text.ATLAS_H;
const eac_r11 = @import("eac_r11.zig");
const KERN_N = text.KERN_N;
const GLYPHS_PER_FACE = text.GLYPHS_PER_FACE;

const Baked = struct {
    faces: [text.BAKED_SPECS.len]text.BakedFace,
    kern: [text.FONT_COUNT][KERN_N * KERN_N]i16,
    bitmap: []u8,
    eac: []u8,
    compressed: []u8,
    used_rows: usize,
    overflow_glyphs: usize,
    missing_glyphs: usize,
    rmse: f64,
    max_err: u8,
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

    // Rasterize once at the original scale, interning equal (dimensions, pixel bytes).
    // Metrics stay per glyph: sharing ink does not imply identical bearings or advance.
    const Rect = struct {
        w: u16,
        h: u16,
        pixels: []const u8,
        group: usize,
        x: u16 = 0,
        y: u16 = 0,
        parent: ?struct { index: usize, dx: u16, dy: u16 } = null,
    };
    var rects = std.ArrayList(Rect).init(allocator);
    defer rects.deinit();
    var raster_storage = std.heap.ArenaAllocator.init(allocator);
    defer raster_storage.deinit();
    var interned = std.StringHashMap(usize).init(allocator);
    defer interned.deinit();
    var glyph_rect = [_][GLYPHS_PER_FACE]?usize{[_]?usize{null} ** GLYPHS_PER_FACE} ** text.BAKED_SPECS.len;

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
            const allowed = switch (spec.font_id) {
                // Brand display (Fraunces Soft SemiBold) is strictly limited to the lowercase "velvet" wordmark glyphs.
                text.FONT_ID_BRAND => (cp == 'v' or cp == 'e' or cp == 'l' or cp == 't' or cp == '?'),
                // Large 64px Mono is used exclusively for pair codes ("482 913").
                text.FONT_ID_MONO => if (spec.px >= 48.0) ((cp >= '0' and cp <= '9') or cp == ' ' or cp == '-' or cp == '?') else true,
                else => true,
            };
            var glyph_id = if (allowed) stb.stbtt_FindGlyphIndex(info, @intCast(cp)) else 0;
            if (glyph_id == 0) {
                if (allowed and cp != 0xA0 and cp != 0xAD) out.missing_glyphs += 1;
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
                if (gw > std.math.maxInt(u8) or gh > std.math.maxInt(u8)) return error.AtlasMetricOutOfRange;
                const key = try raster_storage.allocator().alloc(u8, 2 + gw * gh);
                key[0] = @intCast(gw);
                key[1] = @intCast(gh);
                const pixels = key[2..];
                @memset(pixels, 0);
                stb.stbtt_MakeGlyphBitmap(info, pixels.ptr, @intCast(gw), @intCast(gh), @intCast(gw), scale, scale, glyph_id);
                const entry = try interned.getOrPut(key);
                if (!entry.found_existing) {
                    entry.value_ptr.* = rects.items.len;
                    const group = face_idx * GLYPHS_PER_FACE + (text.kernClass(gi) orelse gi);
                    try rects.append(.{ .w = @intCast(gw), .h = @intCast(gh), .pixels = pixels, .group = group });
                }
                glyph_rect[face_idx][gi] = entry.value_ptr.*;
            }
        }
    }

    // Index contiguous ink runs; a child's first run has to occur unchanged
    // somewhere in its parent. The hash is only a filter: compare every byte
    // in the proposed subrectangle and require a full transparent ring.
    const Span = struct { rect: usize, x: u8, y: u8, next: ?usize };
    var spans = std.ArrayList(Span).init(allocator);
    defer spans.deinit();
    var heads = std.AutoHashMap(u64, usize).init(allocator);
    defer heads.deinit();
    for (rects.items, 0..) |r, i| {
        for (0..r.h) |y| {
            const row = r.pixels[y * r.w ..][0..r.w];
            var x: usize = 0;
            while (std.mem.indexOfNonePos(u8, row, x, &.{0})) |start| {
                x = std.mem.indexOfScalarPos(u8, row, start, 0) orelse row.len;
                const hash = std.hash.Wyhash.hash(0, row[start..x]);
                const head = try heads.getOrPut(hash);
                try spans.append(.{ .rect = i, .x = @intCast(start), .y = @intCast(y), .next = if (head.found_existing) head.value_ptr.* else null });
                head.value_ptr.* = spans.items.len - 1;
            }
        }
    }
    for (rects.items) |*r| {
        const first = std.mem.indexOfNone(u8, r.pixels, &.{0}) orelse continue;
        const sx = first % r.w;
        const sy = first / r.w;
        const row = r.pixels[sy * r.w ..][0..r.w];
        const end = std.mem.indexOfScalarPos(u8, row, sx, 0) orelse row.len;
        var next = heads.get(std.hash.Wyhash.hash(0, row[sx..end]));
        candidates: while (next) |index| {
            const span = spans.items[index];
            next = span.next;
            const parent = &rects.items[span.rect];
            if (parent.h < r.h or parent.w < r.w or (parent.h == r.h and parent.w == r.w) or span.x < sx or span.y < sy) continue;
            const dx: usize = span.x - sx;
            const dy: usize = span.y - sy;
            const right = dx + r.w;
            const bottom = dy + r.h;
            if (right > parent.w or bottom > parent.h) continue;
            for (dy -| 1..@min(parent.h, bottom + 1)) |y| {
                const p = parent.pixels[y * parent.w ..][0..parent.w];
                if (y < dy or y >= bottom) {
                    if (std.mem.indexOfNone(u8, p[dx -| 1 .. @min(parent.w, right + 1)], &.{0}) != null) continue :candidates;
                } else {
                    if ((dx != 0 and p[dx - 1] != 0) or (right != parent.w and p[right] != 0)) continue :candidates;
                    if (!std.mem.eql(u8, p[dx..right], r.pixels[(y - dy) * r.w ..][0..r.w])) continue :candidates;
                }
            }
            r.parent = .{ .index = span.rect, .dx = @intCast(dx), .dy = @intCast(dy) };
            break;
        }
    }

    const order = try allocator.alloc(usize, rects.items.len);
    defer allocator.free(order);
    for (order, 0..) |*index, i| index.* = i;
    std.mem.sort(usize, order, rects.items, struct {
        fn lt(all: []const Rect, lhs: usize, rhs: usize) bool {
            const a = all[lhs];
            const b = all[rhs];
            if (a.h != b.h) return a.h > b.h;
            return a.w > b.w;
        }
    }.lt);

    // Bottom-left skyline with a one-pixel zero gutter (needed by GL_LINEAR).
    // Candidate starts are the left edge and height drops; moving right inside a
    // flat segment cannot lower the maximum unless a tall column leaves it.
    var skyline = [_]u16{1} ** ATLAS_W;
    for (order) |i| {
        const r = &rects.items[i];
        if (r.parent) |ref| {
            // The descending height/width order places containing rasters first.
            const parent = rects.items[ref.index];
            r.x = parent.x + ref.dx;
            r.y = parent.y + ref.dy;
            continue;
        }
        const span = @as(usize, r.w) + 1;
        var best_y: u16 = ATLAS_H;
        var best_x: usize = 0;
        var x: usize = 1;
        while (x + span <= ATLAS_W) : (x += 1) {
            if (x != 1 and skyline[x] >= skyline[x - 1]) continue;
            var y = skyline[x];
            for (skyline[x + 1 .. x + span]) |height| {
                y = @max(y, height);
                if (y >= best_y) break;
            }
            if (y < best_y) {
                best_y = y;
                best_x = x;
                if (y == 1) break;
            }
        }
        if (@as(usize, best_y) + r.h + 1 > ATLAS_H) return error.AtlasOverflow;
        r.x = @intCast(best_x);
        r.y = best_y;
        @memset(skyline[best_x..][0..span], best_y + r.h + 1);
        out.used_rows = @max(out.used_rows, @as(usize, best_y) + r.h);
    }

    const atlas_height = std.mem.alignForward(usize, out.used_rows + 1, 8);
    out.bitmap = try allocator.alloc(u8, ATLAS_W * atlas_height);
    @memset(out.bitmap, 0);
    for (rects.items) |r| {
        if (r.parent != null) continue;
        for (0..r.h) |y| {
            const dst = (@as(usize, r.y) + y) * ATLAS_W + r.x;
            @memcpy(out.bitmap[dst..][0..r.w], r.pixels[y * r.w ..][0..r.w]);
        }
    }
    const aw: f32 = @floatFromInt(ATLAS_W);
    const ah: f32 = @floatFromInt(atlas_height);
    for (&out.faces, &glyph_rect) |*face, *refs| {
        for (&face.glyphs, refs) |*g, ref| {
            const r = rects.items[ref orelse continue];
            g.u0 = @as(f32, @floatFromInt(r.x)) / aw;
            g.v0 = @as(f32, @floatFromInt(r.y)) / ah;
            g.u1 = @as(f32, @floatFromInt(@as(usize, r.x) + r.w)) / aw;
            g.v1 = @as(f32, @floatFromInt(@as(usize, r.y) + r.h)) / ah;
        }
    }
    out.eac = try eac_r11.encodeImage(allocator, out.bitmap, ATLAS_W, atlas_height);
    const decoded_r8 = try allocator.alloc(u8, out.bitmap.len);
    defer allocator.free(decoded_r8);
    try eac_r11.decodeImage(out.eac, decoded_r8, ATLAS_W, atlas_height);
    const stats = eac_r11.measureQuality(out.bitmap, decoded_r8);
    if (stats.zero_leaks != 0) {
        std.debug.print("[bake-atlas] EAC R11 zero leaks: {d}\n", .{stats.zero_leaks});
        return error.AtlasEacZeroLeak;
    }
    if (stats.rmse > 3.5) {
        std.debug.print("[bake-atlas] EAC R11 quality exceeded: rmse={d:.3} max_err={d}\n", .{ stats.rmse, stats.max_err });
        return error.AtlasEacQualityExceeded;
    }
    out.rmse = stats.rmse;
    out.max_err = stats.max_err;
    out.compressed = try eac_r11.compressStream(allocator, out.eac);
    std.debug.print("[bake-atlas] EAC R11: {d}x{d} ({d} KiB EAC -> {d} KiB LZ4, rmse={d:.3}/255, max_err={d}, zero_leaks={d})\n", .{
        ATLAS_W,
        atlas_height,
        out.eac.len / 1024,
        out.compressed.len / 1024,
        stats.rmse,
        stats.max_err,
        stats.zero_leaks,
    });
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

    var blob = std.ArrayList(u8).init(arena);
    try text.writeAtlasPrefix(arena, blob.writer(), .{
        .atlas_w = ATLAS_W,
        .atlas_h = @intCast(baked.bitmap.len / ATLAS_W),
        .used_rows = @intCast(baked.used_rows),
        .overflow_glyphs = @intCast(baked.overflow_glyphs),
        .missing_glyphs = @intCast(baked.missing_glyphs),
        .face_count = text.BAKED_SPECS.len,
        .compressed_bitmap_len = @intCast(baked.compressed.len),
    }, &baked.faces, &baked.kern);
    try blob.appendSlice(baked.compressed);

    // Round-trip the blob (EAC blocks + compressed metadata/kerning) through the runtime decoder before writing.
    const parsed = try text.parseAtlasBlob(blob.items);
    const check_eac = try text.inflateAtlasEac(arena, parsed);
    if (!std.mem.eql(u8, check_eac, baked.eac)) return error.AtlasRoundTripMismatch;
    var check_faces: [text.BAKED_SPECS.len]text.BakedFace = undefined;
    var check_kern: [text.FONT_COUNT][KERN_N * KERN_N]i16 = undefined;
    try text.decodeAtlasMetadata(arena, parsed, &check_faces, &check_kern);
    for (&check_faces, &baked.faces) |*lf, *bf| {
        if (lf.font_id != bf.font_id or
            @as(u32, @bitCast(lf.px)) != @as(u32, @bitCast(bf.px)) or
            @as(u32, @bitCast(lf.unit_scale)) != @as(u32, @bitCast(bf.unit_scale)) or
            @as(u32, @bitCast(lf.ascent)) != @as(u32, @bitCast(bf.ascent)) or
            @as(u32, @bitCast(lf.descent)) != @as(u32, @bitCast(bf.descent)) or
            @as(u32, @bitCast(lf.line_gap)) != @as(u32, @bitCast(bf.line_gap)))
        {
            return error.AtlasMetadataRoundTripMismatch;
        }
        for (&lf.glyphs, &bf.glyphs) |*lg, *bg| {
            if (@as(u32, @bitCast(lg.u0)) != @as(u32, @bitCast(bg.u0)) or
                @as(u32, @bitCast(lg.v0)) != @as(u32, @bitCast(bg.v0)) or
                @as(u32, @bitCast(lg.u1)) != @as(u32, @bitCast(bg.u1)) or
                @as(u32, @bitCast(lg.v1)) != @as(u32, @bitCast(bg.v1)) or
                @as(u32, @bitCast(lg.xoff)) != @as(u32, @bitCast(bg.xoff)) or
                @as(u32, @bitCast(lg.yoff)) != @as(u32, @bitCast(bg.yoff)) or
                @as(u32, @bitCast(lg.w)) != @as(u32, @bitCast(bg.w)) or
                @as(u32, @bitCast(lg.h)) != @as(u32, @bitCast(bg.h)) or
                @as(u32, @bitCast(lg.xadvance)) != @as(u32, @bitCast(bg.xadvance)))
            {
                return error.AtlasMetadataRoundTripMismatch;
            }
        }
    }
    for (&check_kern, &baked.kern) |*lt, *bt| {
        if (!std.mem.eql(i16, lt, bt)) return error.AtlasMetadataRoundTripMismatch;
    }

    var file = try std.fs.cwd().createFile(args[1], .{});
    defer file.close();
    try file.writeAll(blob.items);
}
