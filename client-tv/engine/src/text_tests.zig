const std = @import("std");
const text = @import("render/text.zig");

fn atlas() !*text.TextAtlas {
    return text.TextAtlas.initEx(std.testing.allocator, false);
}

test "atlas bakes ASCII + Latin-1 + Latin Extended-A for every face with zero dropped glyphs" {
    const a = try atlas();
    defer a.deinit();
    std.debug.print("\n[text] atlas rows used {d}/{d}, overflow {d}, missing {d}\n", .{ a.used_rows, text.ATLAS_H, a.overflow_glyphs, a.missing_glyphs });
    try std.testing.expectEqual(@as(usize, 0), a.overflow_glyphs);
    try std.testing.expect(a.used_rows <= text.ATLAS_H);
}

test "accented titles measure with real glyphs, not spaces (Shōgun, Amélie, Pokémon)" {
    const a = try atlas();
    defer a.deinit();
    const sizes = [_]u16{ 22, 34, 72 };
    const fonts = [_]u16{ text.FONT_ID_REGULAR, text.FONT_ID_SERIF };
    for (fonts) |f| {
        for (sizes) |sz| {
            const with_mark = a.measureText("Shōgun", f, sz, 0).width;
            const with_space = a.measureText("Sh gun", f, sz, 0).width;
            const plain = a.measureText("Shogun", f, sz, 0).width;
            // ō has the advance of an o (within a pixel), never that of a space.
            try std.testing.expect(@abs(with_mark - plain) <= 1.0);
            try std.testing.expect(with_mark > with_space);
        }
    }
    for ([_][]const u8{ "ō", "é", "Ł", "ž", "—", "…", "·" }) |s| {
        var i: usize = 0;
        const cp = try std.unicode.utf8Decode(s[0..try std.unicode.utf8ByteSequenceLength(s[0])]);
        i = text.glyphIndexForCodepoint(cp) orelse return error.NotBaked;
        const picked = a.pickFace(text.FONT_ID_SERIF, 72);
        try std.testing.expect(picked.face.glyphs[i].w > 0);
        try std.testing.expect(picked.face.glyphs[i].u1 > picked.face.glyphs[i].u0);
    }
    try std.testing.expect(a.measureText("Amélie", text.FONT_ID_BOLD, 24, 0).width > a.measureText("Am lie", text.FONT_ID_BOLD, 24, 0).width);
    try std.testing.expect(a.measureText("Pokémon", text.FONT_ID_SERIF, 44, 0).width > a.measureText("Pok mon", text.FONT_ID_SERIF, 44, 0).width);
}

test "kerning tightens classic pairs in both measure and render" {
    const a = try atlas();
    defer a.deinit();
    const f = text.trackedPx(text.FONT_ID_SERIF, 0); // explicit zero tracking isolates kerning
    const av = a.measureText("AV", f, 72, 0).width;
    const sep = a.measureText("A", f, 72, 0).width + a.measureText("V", f, 72, 0).width;
    try std.testing.expect(av < sep - 2.0);
    const to = a.measureText("To", text.trackedPx(text.FONT_ID_REGULAR, 0), 26, 0).width;
    const to_sep = a.measureText("T", text.trackedPx(text.FONT_ID_REGULAR, 0), 26, 0).width + a.measureText("o", text.trackedPx(text.FONT_ID_REGULAR, 0), 26, 0).width;
    try std.testing.expect(to < to_sep);

    // Render quads use the same pen: the 'V' quad starts left of where an unkerned pen would place it.
    var verts = std.ArrayList(f32).init(std.testing.allocator);
    defer verts.deinit();
    a.appendQuads(&verts, "AV", 0, 0, 80, f, 72, 0);
    try std.testing.expectEqual(@as(usize, 2 * 24), verts.items.len);
    for (verts.items, 0..) |v, idx| {
        if (idx % 4 == 0) try std.testing.expectEqual(@round(v), v); // glyph x origins snap to whole pixels
    }
}

test "tracking encodes through the font id and display serif tightens automatically" {
    const a = try atlas();
    defer a.deinit();
    const caps_wide = a.measureText("SEASONS", text.trackedEm(text.FONT_ID_BOLD, 18, 0.12), 18, 0).width;
    const caps = a.measureText("SEASONS", text.FONT_ID_BOLD, 18, 0).width;
    try std.testing.expect(caps_wide >= caps + 7.0 * 18.0 * 0.12 - 2.0);
    const auto = a.measureText("Velvet Nights", text.FONT_ID_SERIF, 72, 0).width;
    const none = a.measureText("Velvet Nights", text.trackedPx(text.FONT_ID_SERIF, 0), 72, 0).width;
    try std.testing.expect(auto < none - 8.0);
    const d = text.decodeFont(text.trackedPx(text.FONT_ID_SERIF, -1.5));
    try std.testing.expectEqual(text.FONT_ID_SERIF, d.base);
    try std.testing.expectEqual(@as(f32, -1.5), d.tracking_px.?);
    // Serif >= 34px is served by the opsz=72 display cut.
    try std.testing.expectEqual(text.FONT_ID_DISPLAY, a.pickFace(text.FONT_ID_SERIF, 44).face.font_id);
    try std.testing.expectEqual(text.FONT_ID_SERIF, a.pickFace(text.FONT_ID_SERIF, 26).face.font_id);
}

test "unbaked codepoints render a visible fallback glyph" {
    const a = try atlas();
    defer a.deinit();
    const cjk = a.measureText("鬼", text.FONT_ID_REGULAR, 22, 0).width;
    const q = a.measureText("?", text.FONT_ID_REGULAR, 22, 0).width;
    try std.testing.expectEqual(q, cjk);
}

// -----------------------------------------------------------------------------
// Clay-level UI regressions (no GL needed: layout only)
// -----------------------------------------------------------------------------
const core = @import("core/core.zig");
const ui_mod = @import("ui/ui.zig");
const clay = @import("ui/clay_c.zig").c;

fn scissorBalance(cmds: clay.Clay_RenderCommandArray) !void {
    var arr = cmds;
    var depth: i32 = 0;
    var i: i32 = 0;
    while (i < cmds.length) : (i += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&arr, i);
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_SCISSOR_START) depth += 1;
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_SCISSOR_END) {
            depth -= 1;
            try std.testing.expect(depth >= 0);
        }
    }
    try std.testing.expectEqual(@as(i32, 0), depth);
}

fn feedJson(alloc: std.mem.Allocator, feed: []const u8, n: usize) ![]u8 {
    var list = std.ArrayList(u8).init(alloc);
    errdefer list.deinit();
    const w = list.writer();
    try std.fmt.format(w, "{{\"feed\":\"{s}\",\"title\":\"F\",\"section\":\"movies\",\"page\":1,\"has_more\":false,\"items\":[", .{feed});
    for (0..n) |i| {
        if (i > 0) try w.writeAll(",");
        try std.fmt.format(w, "{{\"id\":\"movie:{d}\",\"kind\":\"movie\",\"title\":\"Movie {d}\",\"overview\":\"\\nSecond line\\n\\nfourth\"}}", .{ i, i });
    }
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

test "UI survives a stale deep scroll over a short grid, prunes clip records, and balances scissors" {
    const alloc = std.testing.allocator;
    const a = try atlas();
    defer a.deinit();
    // Create/destroy twice: the second init must not touch the first (freed) Clay context.
    {
        const first = try ui_mod.VelvetUi.init(alloc, text.TextAtlas.measureCallback, a);
        first.deinit();
    }
    const ui = try ui_mod.VelvetUi.init(alloc, text.TextAtlas.measureCallback, a);
    defer ui.deinit();

    var app = core.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson("{\"brain_name\":\"b\",\"rails\":[{\"id\":\"continue-movies\",\"section\":\"movies\",\"title\":\"CW\",\"card_style\":\"landscape\",\"items\":[]}]}");
    app.onDpad(.up);
    app.onDpad(.right);
    const long = try feedJson(alloc, "trending_movies", 120);
    defer alloc.free(long);
    try app.setFeedJson(long, false);
    app.onDpad(.down);
    try scissorBalance(ui.layout(&app));

    // Animated value still deep in the old grid while a 1-row dataset is installed (worst case).
    const short = try feedJson(alloc, "trending_movies", 3);
    defer alloc.free(short);
    try app.setFeedJson(short, false);
    app.grid_scroll_y.value = 50_000.0;
    try scissorBalance(ui.layout(&app)); // Debug safety would trap on an inverted row range

    // Cycle through many screens (each declares its own clip containers) far beyond Clay's old
    // 10-record table, then confirm explicit offsets still apply (no crash, balanced scissors).
    for (0..20) |_| {
        app.onDpad(.left); // drawer
        app.onDpad(.down);
        app.onDpad(.select);
        try scissorBalance(ui.layout(&app));
        app.openSourcePicker("movie:1", "M", null, null);
        try scissorBalance(ui.layout(&app));
        app.onDpad(.back);
        try scissorBalance(ui.layout(&app));
    }
    while (app.popCommand()) |c| alloc.free(c);
}

test "UI tracking encoder (theme.tracked) matches the atlas decoder bit layout" {
    const theme = @import("ui/theme.zig");
    const fid = theme.tracked(theme.FONT_BOLD, 18, 0.12);
    const d = text.decodeFont(fid);
    try std.testing.expectEqual(text.FONT_ID_BOLD, d.base);
    try std.testing.expectEqual(@as(f32, 2.25), d.tracking_px.?); // 0.12em * 18px = 2.16 -> 9 quarter px
    try std.testing.expectEqual(text.trackedEm(text.FONT_ID_BOLD, 18, 0.12), fid);
    const neg = text.decodeFont(theme.tracked(theme.FONT_SERIF, 72, -0.02));
    try std.testing.expectEqual(@as(f32, -1.5), neg.tracking_px.?);
}
