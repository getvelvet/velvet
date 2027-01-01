const std = @import("std");
const text = @import("render/text.zig");
const textures = @import("render/textures.zig");
const core_types = @import("core/types.zig");
const core_dye = @import("core/dye.zig");

test {
    _ = @import("dpad_oracle_tests.zig");
    _ = @import("cpu_layout_tests.zig");
    _ = textures;
    _ = core_dye;
}

fn atlas() !*text.TextAtlas {
    return text.initAtlas(std.testing.allocator, false, true);
}

test "atlas bakes ASCII + Latin-1 + Latin Extended-A for every face with zero dropped glyphs" {
    const a = try atlas();
    defer a.deinit();
    std.debug.print("\n[text] atlas rows used {d}/{d}, overflow {d}, missing {d}\n", .{ a.used_rows, a.height, a.overflow_glyphs, a.missing_glyphs });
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
    const f = text.trackedPx(text.FONT_ID_TITLE, 0); // explicit zero tracking isolates kerning
    const av = a.measureText("AV", f, 64, 0).width;
    const sep = a.measureText("A", f, 64, 0).width + a.measureText("V", f, 64, 0).width;
    try std.testing.expect(av < sep - 2.0);
    const to = a.measureText("To", text.trackedPx(text.FONT_ID_REGULAR, 0), 26, 0).width;
    const to_sep = a.measureText("T", text.trackedPx(text.FONT_ID_REGULAR, 0), 26, 0).width + a.measureText("o", text.trackedPx(text.FONT_ID_REGULAR, 0), 26, 0).width;
    try std.testing.expect(to < to_sep);

    // Render instances use the same pen: the 'V' glyph starts strictly left of where an unkerned pen places it.
    var insts: std.ArrayList(text.GlyphInstance) = .empty;
    defer insts.deinit(std.testing.allocator);
    _ = a.appendGlyphInstancesBounded(std.testing.allocator, &insts, "AV", 0, 0, 80, f, 64, 0, .{ 255, 255, 255, 255 });
    try std.testing.expectEqual(@as(usize, 2), insts.items.len);
    for (insts.items) |g| {
        try std.testing.expectEqual(@round(g.pos[0]), g.pos[0]); // glyph x origins snap to whole pixels
    }
    const kerned_v_x = insts.items[1].pos[0]; // x0 of the 2nd glyph ('V')
    const unkerned_a_adv = a.measureText("A", f, 64, 0).width;
    var single_v: std.ArrayList(text.GlyphInstance) = .empty;
    defer single_v.deinit(std.testing.allocator);
    _ = a.appendGlyphInstancesBounded(std.testing.allocator, &single_v, "V", unkerned_a_adv, 0, 80, f, 64, 0, .{ 255, 255, 255, 255 });
    const unkerned_v_x = single_v.items[0].pos[0];
    try std.testing.expect(kerned_v_x < unkerned_v_x - 1.5);
}

test "tracking encodes through the font id and title/brand faces tighten automatically" {
    const a = try atlas();
    defer a.deinit();
    const caps_wide = a.measureText("SEASONS", text.trackedEm(text.FONT_ID_BOLD, 18, 0.12), 18, 0).width;
    const caps = a.measureText("SEASONS", text.FONT_ID_BOLD, 18, 0).width;
    try std.testing.expect(caps_wide >= caps + 7.0 * 18.0 * 0.12 - 2.0);
    const auto = a.measureText("Velvet Nights", text.FONT_ID_TITLE, 64, 0).width;
    const none = a.measureText("Velvet Nights", text.trackedPx(text.FONT_ID_TITLE, 0), 64, 0).width;
    try std.testing.expect(auto < none - 8.0);
    const d = text.decodeFont(text.trackedPx(text.FONT_ID_TITLE, -1.5));
    try std.testing.expectEqual(text.FONT_ID_TITLE, d.base);
    try std.testing.expectEqual(@as(f32, -1.5), d.tracking_px.?);
    try std.testing.expectEqual(text.FONT_ID_TITLE, a.pickFace(text.FONT_ID_TITLE, 44).face.font_id);
    try std.testing.expectEqual(text.FONT_ID_MONO, a.pickFace(text.FONT_ID_MONO, 22).face.font_id);
    try std.testing.expectEqual(text.FONT_ID_BRAND, a.pickFace(text.FONT_ID_BRAND, 36).face.font_id);
    // Fraunces Soft SemiBold wordmark width guard (36px at -0.028em tracking).
    const wm_w = a.measureText("velvet", text.FONT_ID_BRAND, 36, 0).width;
    try std.testing.expect(wm_w >= 82.0 and wm_w <= 106.0);
    // Non-wordmark characters in FONT_ID_BRAND intentionally render as '?'.
    const stray = a.measureText("A", text.FONT_ID_BRAND, 36, 0).width;
    const qmark = a.measureText("?", text.FONT_ID_BRAND, 36, 0).width;
    try std.testing.expectEqual(qmark, stray);
}

test "unbaked codepoints render a visible fallback glyph" {
    const a = try atlas();
    defer a.deinit();
    const cjk = a.measureText("鬼", text.FONT_ID_REGULAR, 22, 0).width;
    const q = a.measureText("?", text.FONT_ID_REGULAR, 22, 0).width;
    try std.testing.expectEqual(q, cjk);
    var cjk_insts: std.ArrayList(text.GlyphInstance) = .empty;
    defer cjk_insts.deinit(std.testing.allocator);
    var q_insts: std.ArrayList(text.GlyphInstance) = .empty;
    defer q_insts.deinit(std.testing.allocator);
    _ = a.appendGlyphInstancesBounded(std.testing.allocator, &cjk_insts, "鬼", 0, 0, 32, text.FONT_ID_REGULAR, 22, 0, .{ 255, 255, 255, 255 });
    _ = a.appendGlyphInstancesBounded(std.testing.allocator, &q_insts, "?", 0, 0, 32, text.FONT_ID_REGULAR, 22, 0, .{ 255, 255, 255, 255 });
    try std.testing.expectEqual(@as(usize, 1), cjk_insts.items.len);
    try std.testing.expectEqualSlices(text.GlyphInstance, q_insts.items, cjk_insts.items);
}

// -----------------------------------------------------------------------------
// Clay-level UI regressions (no GL needed: layout only)
// -----------------------------------------------------------------------------
const core = @import("core/core.zig");
const CpuHarness = @import("cpu_harness.zig").CpuHarness;
const clay = @import("kiln").layout.clay.c;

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
    var list: std.Io.Writer.Allocating = .init(alloc);
    errdefer list.deinit();
    const w = &list.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"F\",\"section\":\"movies\",\"page\":1,\"has_more\":false,\"items\":[", .{feed});
    for (0..n) |i| {
        if (i > 0) try w.writeAll(",");
        try w.print("{{\"id\":\"movie:{d}\",\"kind\":\"movie\",\"title\":\"Movie {d}\",\"overview\":\"\\nSecond line\\n\\nfourth\"}}", .{ i, i });
    }
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

test "UI survives a stale deep scroll over a short grid, prunes clip records, and balances scissors" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    // Create/destroy twice: the next init must not reuse the freed Clay context.
    const first = try CpuHarness.init(alloc, &app);
    first.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson("{\"brain_name\":\"b\",\"rails\":[{\"id\":\"continue-movies\",\"section\":\"movies\",\"title\":\"CW\",\"card_style\":\"landscape\",\"items\":[]}]}");
    app.onDpad(.up);
    app.onDpad(.right);
    const long = try feedJson(alloc, "trending_movies", 120);
    defer alloc.free(long);
    try app.setFeedJson(long, false);
    app.onDpad(.down);
    try scissorBalance(cpu.commands());
    // The second poster row peeks over the grid edge. Its visible hit target ends at the clip,
    // well above the footer and the bottom of the logical viewport.
    const peek = cpu.driver.find("browse.item.6") orelse return error.MissingGridItem;
    try std.testing.expect(peek.visible and peek.clipped);
    try std.testing.expect(peek.visible_bounds.h > 0 and peek.visible_bounds.h < peek.bounds.h);
    try std.testing.expectApproxEqAbs(@as(f32, 992), peek.visible_bounds.y + peek.visible_bounds.h, 0.01);
    try std.testing.expect(cpu.driver.find("browse.item.119") == null);

    // Animated value still deep in the old grid while a 1-row dataset is installed (worst case).
    const short = try feedJson(alloc, "trending_movies", 3);
    defer alloc.free(short);
    try app.setFeedJson(short, false);
    app.grid_scroll_y.value = 50_000.0;
    try scissorBalance(cpu.commands()); // Debug safety would trap on an inverted row range

    // Cycle through many screens (each declares its own clip containers) far beyond Clay's old
    // 10-record table, then confirm explicit offsets still apply (no crash, balanced scissors).
    for (0..20) |_| {
        app.onDpad(.left); // drawer
        app.onDpad(.down);
        app.onDpad(.select);
        try scissorBalance(cpu.commands());
        app.openSourcePicker("movie:1", "M", null, null);
        try scissorBalance(cpu.commands());
        app.onDpad(.back);
        try scissorBalance(cpu.commands());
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

test "baked atlas blob inflates to glyph ink exactly where the UVs point" {
    const parsed = try text.parseAtlasBlob(text.embeddedAtlasBlob());
    const bitmap = try text.inflateAtlasBitmap(std.testing.allocator, parsed);
    defer std.testing.allocator.free(bitmap);
    const a = try atlas();
    defer a.deinit();

    // Every visible glyph of every face has ink inside its rect (catches metric/bitmap drift).
    for (a.faces) |*face| {
        for (face.glyphs) |g| {
            if (g.w == 0 or g.h == 0) continue;
            const x0: usize = @intFromFloat(@round(g.u0 * text.ATLAS_W));
            const y0: usize = @intFromFloat(@round(g.v0 * @as(f32, @floatFromInt(a.height))));
            const w: usize = @intFromFloat(g.w);
            const h: usize = @intFromFloat(g.h);
            try std.testing.expect(y0 + h <= a.used_rows);
            var ink: u32 = 0;
            for (y0..y0 + h) |y| {
                for (bitmap[y * text.ATLAS_W + x0 ..][0..w]) |p| ink += p;
            }
            try std.testing.expect(ink > 0);
        }
    }
    // Rows past `used_rows` are zero-filled at runtime.
    for (bitmap[a.used_rows * text.ATLAS_W ..]) |p| try std.testing.expectEqual(@as(u8, 0), p);
}

test "corrupt or truncated atlas blobs are rejected, never half-loaded" {
    const blob = text.embeddedAtlasBlob();
    try std.testing.expectError(error.BadTextAtlas, text.initAtlasFromBlob(std.testing.allocator, blob[0 .. blob.len - 1], false, true));
    try std.testing.expectError(error.BadTextAtlas, text.initAtlasFromBlob(std.testing.allocator, blob[0..16], false, true));

    const bad = try std.testing.allocator.dupe(u8, blob);
    defer std.testing.allocator.free(bad);
    bad[0] = 'X';
    try std.testing.expectError(error.BadTextAtlas, text.parseAtlasBlob(bad));
    bad[0] = 'K';
    bad[bad.len - 8] ^= 0xFF; // flip bits inside the compressed stream: inflate must fail cleanly
    const parsed = try text.parseAtlasBlob(bad);
    if (text.inflateAtlasBitmap(std.testing.allocator, parsed)) |bm| {
        std.testing.allocator.free(bm);
        return error.TestExpectedError;
    } else |_| {}
}

const custom_mod = @import("ui/custom.zig");

const SeriesScan = struct { bottom_scrims: usize = 0, overview_ellipsis: bool = false, overview_has_tail: bool = false };

fn scanSeries(cmds: clay.Clay_RenderCommandArray) SeriesScan {
    var arr = cmds;
    var out = SeriesScan{};
    var i: i32 = 0;
    while (i < cmds.length) : (i += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&arr, i);
        const bb = c.*.boundingBox;
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
            const el: *const custom_mod.CustomElement = @ptrCast(@alignCast(c.*.renderData.custom.customData orelse continue));
            // Episode-list bottom fade: right column, from EP_LIST_BOTTOM - 64 down.
            if (el.kind == .scrim_gradient and bb.x > 650 and bb.y >= 900) out.bottom_scrims += 1;
        } else if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_TEXT and bb.x < 700) {
            const t = c.*.renderData.text.stringContents;
            const s = t.chars[0..@intCast(t.length)];
            if (std.mem.endsWith(u8, s, "…")) out.overview_ellipsis = true;
            if (std.mem.find(u8, s, "THE-END") != null) out.overview_has_tail = true;
        }
    }
    return out;
}

test "series screen: long synopsis ends on an ellipsis and the bottom fade waits for episodes" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();

    const long_overview = "Nick, a bartender who dropped out of law school, shares a Los Angeles loft with a former cop, " ++
        "a womanizing trust-fund kid and a model, until an offbeat teacher answers their roommate ad after a breakup " ++
        "and turns the apartment upside down with her songs, her friends, her questionable cooking, endless board games " ++
        "and a decade of increasingly complicated romances that none of them saw coming THE-END";
    var item = core.types.MediaItem{
        .id = @constCast("series:1100"),
        .ids = .{ .tmdb = 1100 },
        .kind = .series,
        .title = @constCast("New Girl"),
        .overview = @constCast(long_overview),
    };
    app.openSeries(&item, .browse);
    try std.testing.expectEqual(core.types.ScreenMode.series_detail, app.screen_mode);
    try std.testing.expect(app.series.loading and app.series.episodes.len == 0);

    const loading = scanSeries(cpu.commands());
    try std.testing.expect(loading.overview_ellipsis);
    try std.testing.expect(!loading.overview_has_tail);
    try std.testing.expectEqual(@as(usize, 0), loading.bottom_scrims); // "Loading episodes…" has no fade box

    try app.setSeriesJson(
        \\{"item":{"id":"series:1100","ids":{"tmdb":1100},"kind":"series","title":"New Girl","overview":"Short.","year":2011},
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","air_date":null,"episode_count":2,"poster_path":null,"watched_count":0,"in_progress_episode":null}],
        \\ "active_season":1,
        \\ "episodes":[
        \\  {"season":1,"episode":1,"title":"Pilot","overview":"o","air_date":null,"runtime_mins":22,"rating":null,"still_path":null,"progress":null},
        \\  {"season":1,"episode":2,"title":"Kryptonite","overview":"o","air_date":null,"runtime_mins":22,"rating":null,"still_path":null,"progress":null}
        \\ ],
        \\ "next_up":null}
    );
    try std.testing.expectEqual(@as(usize, 2), app.series.episodes.len);
    try std.testing.expectEqual(@as(usize, 2), scanSeries(cpu.commands()).bottom_scrims);
}

test "shader binary cache: key sensitivity and wire format validation" {
    const shaders = @import("render/shaders.zig");
    const alloc = std.testing.allocator;

    const k1 = shaders.programCacheKey("ARM|Mali-G52|3.2", "v1", "f1");
    const k2 = shaders.programCacheKey("ARM|Mali-G52|3.2", "v1", "f2");
    const k3 = shaders.programCacheKey("ARM|Mali-G52|3.3", "v1", "f1");
    try std.testing.expect(k1 != k2);
    try std.testing.expect(k1 != k3);

    const payload = "mali-shader-binary-bytes-0123456789";
    const enc = try shaders.encodeCachedBinary(alloc, 0x8E51, payload);
    defer alloc.free(enc);

    const dec = shaders.decodeCachedBinary(enc) orelse return error.TestUnexpectedResult;
    try std.testing.expectEqual(@as(u32, 0x8E51), dec.format);
    try std.testing.expectEqualStrings(payload, dec.bytes);

    // Truncated or bad magic must be rejected cleanly
    try std.testing.expect(shaders.decodeCachedBinary(enc[0 .. enc.len - 1]) == null);
    var bad = try alloc.dupe(u8, enc);
    defer alloc.free(bad);
    bad[0] = 'X';
    try std.testing.expect(shaders.decodeCachedBinary(bad) == null);
}

test "settings screen and pairing modal emit balanced layout and QR element" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();

    // Open Settings via the dynamic Drawer section lookup and open Phone Pairing modal.
    app.onDpad(.left);
    const settings_idx = std.mem.findScalar(core.types.Section, app.drawerSections(), .settings) orelse return error.TestUnexpectedResult;
    while (app.drawer_idx < settings_idx) app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(core.types.Section.settings, app.section);
    app.openPairingModal();
    for (0..20) |_| app.update(0.05);

    const loading = cpu.commands();
    try scissorBalance(loading);
    try std.testing.expect(cpu.driver.find("pairing.qr") == null);
    try expectQrPayload(loading, null);

    // Populated pairing info renders spaced code + QR custom element with exact URL.
    try app.setPairingJson(
        \\{"brain_name":"Velvet Brain","lan_url":"http://192.168.1.50:7420","tailscale_url":null,"pair_code":"482913","remote_url":"http://192.168.1.50:7420/remote"}
    );
    for (0..10) |_| app.update(0.05);
    const ready = cpu.commands();
    try scissorBalance(ready);
    try expectQrPayload(ready, "http://192.168.1.50:7420/remote#pair=482913");
    var buf: [256][]const u8 = undefined;
    try std.testing.expect(hasText(layoutTexts(ready, &buf), "482 913"));
    const reload = cpu.driver.find("pairing.reload") orelse return error.MissingReloadAction;
    try std.testing.expectEqualStrings("Reload", reload.label);
}

/// The snapshot masks the QR. Inspect its paint payload here to catch generation regressions.
fn expectQrPayload(cmds: clay.Clay_RenderCommandArray, expected: ?[]const u8) !void {
    var count: usize = 0;
    for (cmds.internalArray[0..@intCast(cmds.length)]) |cmd| {
        if (cmd.commandType != clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) continue;
        const el: *const custom_mod.CustomElement = @ptrCast(@alignCast(cmd.renderData.custom.customData orelse continue));
        if (el.kind != .qr_code) continue;
        count += 1;
        try std.testing.expectEqualStrings(expected orelse return error.UnexpectedQr, el.payload.qr_code.data);
    }
    try std.testing.expectEqual(@as(usize, @intFromBool(expected != null)), count);
}

test "detail sheet worst-case 6-action episodic layout fits cleanly within left column vertical budget" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.clock.setFixedDate(20, 42, 2026, 11, 29, 0);

    var genres = [_][]u8{ @constCast("Drama"), @constCast("Mystery"), @constCast("Sci-Fi") };
    var ep_item = core.types.MediaItem{
        .id = @constCast("series:77001"),
        .ids = .{ .tmdb = 77001 },
        .kind = .series,
        .title = @constCast("The Glass Coast"),
        .year = 2024,
        .certification = @constCast("TV-MA"),
        .overview = @constCast("A lighthouse keeper's daughter returns to a coastal town where every low tide uncovers another piece of a decades-old mystery."),
        .genres = &genres,
        .director = @constCast("Elena Vance"),
        .trailer_youtube_key = @constCast("yt1"),
        .progress = .{ .season = 1, .episode = 6, .position_secs = 1200, .duration_secs = 2880, .percent = 41.0, .watched = false },
    };
    app.openDetail(&ep_item);
    app.onDpad(.down); // From Beginning
    app.onDpad(.down); // Trailer Sound
    app.onDpad(.down); // Remove from History (index 5)

    const cmds = cpu.commands();
    try scissorBalance(cmds);

    // Every left-column text element (above hints y=1004) must sit cleanly inside y <= 980.
    var arr = cmds;
    var i: i32 = 0;
    var saw_remove_btn = false;
    var saw_caption = false;
    var saw_ok_remove_hint = false;
    while (i < cmds.length) : (i += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&arr, i);
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_TEXT) {
            const bb = c.*.boundingBox;
            const t = c.*.renderData.text.stringContents;
            const s = t.chars[0..@intCast(t.length)];
            if (bb.x < 650 and bb.y < 1000) {
                try std.testing.expect(bb.y + bb.height <= 982.0);
            }
            if (std.mem.eql(u8, s, "Remove from History")) saw_remove_btn = true;
            if (std.mem.find(u8, s, "Continue Watching") != null) saw_caption = true;
            if (bb.y >= 1000 and std.mem.eql(u8, s, "Remove")) saw_ok_remove_hint = true;
        }
    }
    try std.testing.expect(saw_remove_btn);
    try std.testing.expect(saw_caption);
    try std.testing.expect(saw_ok_remove_hint);

    // Transition to in-place Undo state and verify balanced layout + Undo button + Champagne status line.
    app.onDpad(.select);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"series:77001\",\"removal_id\":\"rm-7\",\"removed_rows\":12}");
    const undo_cmds = cpu.commands();
    try scissorBalance(undo_cmds);
    var uarr = undo_cmds;
    var j: i32 = 0;
    var saw_undo = false;
    var saw_removed_rows = false;
    while (j < undo_cmds.length) : (j += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&uarr, j);
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_TEXT) {
            const t = c.*.renderData.text.stringContents;
            const s = t.chars[0..@intCast(t.length)];
            if (std.mem.eql(u8, s, "Undo")) saw_undo = true;
            if (std.mem.eql(u8, s, "Removed from History · 12 episodes cleared")) saw_removed_rows = true;
        }
    }
    try std.testing.expect(saw_undo);
    try std.testing.expect(saw_removed_rows);
    while (app.popCommand()) |cmd| alloc.free(cmd);
}

const PosterScan = struct { cards: usize = 0, captioned: usize = 0, scrimmed: usize = 0, captioned_title: []const u8 = "" };

fn scanPosters(cmds: clay.Clay_RenderCommandArray) PosterScan {
    var arr = cmds;
    var out = PosterScan{};
    var i: i32 = 0;
    while (i < cmds.length) : (i += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&arr, i);
        if (c.*.commandType != clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) continue;
        const el: *const custom_mod.CustomElement = @ptrCast(@alignCast(c.*.renderData.custom.customData orelse continue));
        if (el.kind != .media_card) continue;
        const card = el.payload.media_card;
        if (card.is_landscape) continue;
        out.cards += 1;
        if (card.bottom_scrim > 0.0) out.scrimmed += 1;
        if (card.title_caption) {
            out.captioned += 1;
            out.captioned_title = card.fallback_title;
        }
    }
    return out;
}

test "poster wall sets a title scrim only on textless (poster_has_title == false) art" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson("{\"brain_name\":\"b\",\"rails\":[{\"id\":\"continue-movies\",\"section\":\"movies\",\"title\":\"CW\",\"card_style\":\"landscape\",\"items\":[]}]}");
    app.onDpad(.up);
    app.onDpad(.right); // Trending
    try app.setFeedJson(
        \\{"feed":"trending_movies","title":"F","section":"movies","page":1,"has_more":false,"items":[
        \\ {"id":"movie:1","kind":"movie","title":"Titled Art","overview":"","poster_path":"/api/v1/artwork/poster/a.webp"},
        \\ {"id":"al:2","kind":"anime","title":"Sousou no Frieren","overview":"","poster_path":"/api/v1/artwork/poster/b.webp","poster_has_title":false},
        \\ {"id":"movie:3","kind":"movie","title":"Also Titled","overview":"","poster_path":"/api/v1/artwork/poster/c.webp","poster_has_title":true}
        \\]}
    , false);
    const scan = scanPosters(cpu.commands());
    try std.testing.expectEqual(@as(usize, 3), scan.cards);
    try std.testing.expectEqual(@as(usize, 1), scan.captioned);
    // Titled posters stay pure artwork: only the textless card carries a scrim.
    try std.testing.expectEqual(@as(usize, 1), scan.scrimmed);
    try std.testing.expectEqualStrings("Sousou no Frieren", scan.captioned_title);
    while (app.popCommand()) |c| alloc.free(c);
}

test "textless poster captions clear the champagne progress pill" {
    // Pill: 3px tall, 14..17px above the card's bottom edge (render/shaders.zig card shader).
    for ([_]f32{ 1.0, 1.06 }) |scale| {
        const sw: f32 = 256.0 * scale;
        const sh: f32 = 384.0 * scale;
        const plain = custom_mod.posterCaptionBox(100.0, 200.0, sw, sh, scale, false);
        try std.testing.expectApproxEqAbs(200.0 + sh - 16.0 * scale, plain.y + plain.h, 0.01);
        const playing = custom_mod.posterCaptionBox(100.0, 200.0, sw, sh, scale, true);
        const pill_top = 200.0 + sh - 17.0 * scale;
        try std.testing.expect(playing.y + playing.h <= pill_top - 10.0 * scale);
        try std.testing.expect(playing.h >= 2.0 * 20.0 * 1.1); // two 20px-floor lines still fit
        try std.testing.expectEqual(plain.y, playing.y);
        try std.testing.expectApproxEqAbs(sw - 32.0 * scale, playing.w, 0.01);
    }
}

fn hintTexts(cmds: clay.Clay_RenderCommandArray, buf: [][]const u8) [][]const u8 {
    var arr = cmds;
    var n: usize = 0;
    var i: i32 = 0;
    while (i < cmds.length and n < buf.len) : (i += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&arr, i);
        if (c.*.commandType != clay.CLAY_RENDER_COMMAND_TYPE_TEXT) continue;
        if (c.*.boundingBox.y < 995.0) continue;
        const t = c.*.renderData.text.stringContents;
        buf[n] = t.chars[0..@intCast(t.length)];
        n += 1;
    }
    return buf[0..n];
}

fn hasPair(texts: []const []const u8, a: []const u8, b: []const u8) bool {
    if (texts.len < 2) return false;
    for (texts[0 .. texts.len - 1], 0..) |t, i| {
        if (std.mem.eql(u8, t, a) and std.mem.eql(u8, texts[i + 1], b)) return true;
    }
    return false;
}

test "browse footer names where Back steps out to at every tier" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson("{\"brain_name\":\"b\",\"rails\":[{\"id\":\"continue-movies\",\"section\":\"movies\",\"title\":\"CW\",\"card_style\":\"landscape\",\"items\":[]}]}");
    app.onDpad(.up); // tabs
    for (0..3) |_| app.onDpad(.right); // Genres (category strip)
    app.onDpad(.down); // strip
    app.onDpad(.right); // second genre
    var key_buf: [96]u8 = undefined;
    const key = app.desiredFeedKey(&key_buf);
    const feed = try feedJson(alloc, key, 8);
    defer alloc.free(feed);
    try app.setFeedJson(feed, false);
    const genre = app.selectedCategory(app.tab).?.label;
    app.onDpad(.down); // grid
    try std.testing.expectEqual(core.types.FocusZone.content_grid, app.focus_zone);
    var buf: [16][]const u8 = undefined;
    try std.testing.expect(hasPair(hintTexts(cpu.commands(), &buf), "Back", genre));
    app.onDpad(.back); // strip
    try std.testing.expect(hasPair(hintTexts(cpu.commands(), &buf), "Back", "Tabs"));
    app.onDpad(.back); // tabs
    try std.testing.expect(hasPair(hintTexts(cpu.commands(), &buf), "Back", "Menu"));

    // A tab without a strip: the grid steps straight out to the tabs.
    app.onDpad(.left);
    app.onDpad(.left); // Trending
    const trending = try feedJson(alloc, "trending_movies", 8);
    defer alloc.free(trending);
    try app.setFeedJson(trending, false);
    app.onDpad(.down);
    try std.testing.expectEqual(core.types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expect(hasPair(hintTexts(cpu.commands(), &buf), "Back", "Tabs"));
    while (app.popCommand()) |c| alloc.free(c);
}

test "chapter-title atlas check matches the baked glyph set exactly" {
    // types.atlasHasCodepoint decides generic chapter titles in core (which cannot import the
    // renderer); it must agree with the real atlas or a named title could render as '?'.
    var cp: u21 = 0;
    while (cp < 0x2200) : (cp += 1) {
        const baked = text.glyphIndexForCodepoint(cp) != null;
        if (core_types.atlasHasCodepoint(cp) != baked) {
            std.debug.print("atlas parity mismatch at U+{X:0>4}\n", .{cp});
            return error.AtlasParityMismatch;
        }
    }
    // The sub-sync escape row relies on U+2019 being baked.
    try std.testing.expect(text.glyphIndexForCodepoint(0x2019) != null);
}

fn layoutTexts(cmds: clay.Clay_RenderCommandArray, buf: [][]const u8) [][]const u8 {
    var arr = cmds;
    var n: usize = 0;
    var i: i32 = 0;
    while (i < cmds.length and n < buf.len) : (i += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&arr, i);
        if (c.*.commandType != clay.CLAY_RENDER_COMMAND_TYPE_TEXT) continue;
        const t = c.*.renderData.text.stringContents;
        buf[n] = t.chars[0..@intCast(t.length)];
        n += 1;
    }
    return buf[0..n];
}

fn hasText(texts: []const []const u8, needle: []const u8) bool {
    for (texts) |t| if (std.mem.eql(u8, t, needle)) return true;
    return false;
}

test "Continue Watching shows the episode time and omits unknown time without a dangling separator" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
        \\ {"id":"movie:1","kind":"movie","title":"Movie","progress":{"position_secs":60,"percent":10}},
        \\ {"id":"series:2","kind":"series","title":"Series","progress":{"season":1,"episode":2,"position_secs":30,"duration_secs":1380,"percent":2.2}},
        \\ {"id":"series:3","kind":"series","title":"Unknown","progress":{"season":1,"episode":3,"position_secs":60,"percent":10}}
        \\]}]}
    );
    var buf: [128][]const u8 = undefined;
    const texts = layoutTexts(cpu.commands(), &buf);
    try std.testing.expect(hasText(texts, "S1 · E2 · 23m left"));
    try std.testing.expect(hasText(texts, "S1 · E3"));
    for (texts) |s| try std.testing.expect(!std.mem.startsWith(u8, s, "Ends at "));
}

test "Settings › About shows a quiet Brain update plate only when a newer release exists" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();

    app.onDpad(.left);
    const settings_idx = std.mem.findScalar(core.types.Section, app.drawerSections(), .settings) orelse return error.TestUnexpectedResult;
    while (app.drawer_idx < settings_idx) app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(core.types.Section.settings, app.section);
    app.onDpad(.left); // rows -> category rail
    try std.testing.expectEqual(core.types.FocusZone.settings_tabs, app.focus_zone);
    var guard: usize = 0;
    while (app.settings_tab != .system and guard < 12) : (guard += 1) app.onDpad(.down);
    try std.testing.expectEqual(core.types.SettingsTab.system, app.settings_tab);
    app.onDpad(.right);
    guard = 0;
    while (app.focusedSettingsRow() != .about_velvet and guard < 12) : (guard += 1) app.onDpad(.down);
    try std.testing.expectEqual(core.types.SettingsRowId.about_velvet, app.focusedSettingsRow());
    for (0..10) |_| app.update(0.05);

    var buf: [512][]const u8 = undefined;
    // Pending / offline: no notice, no Brain version row.
    try app.setBrainUpdateJson("{\"current_version\":\"0.2.0\",\"update_available\":false,\"status\":\"pending\",\"enabled\":true,\"install_kind\":\"tarball\"}");
    var texts = layoutTexts(cpu.commands(), &buf);
    try std.testing.expect(!hasText(texts, "UPDATE AVAILABLE"));
    try std.testing.expect(!hasText(texts, "Update available"));
    try std.testing.expect(!hasText(texts, "velvet-brain update"));
    try std.testing.expect(hasText(texts, "v0.2.0")); // Brain version spec row

    try app.setBrainUpdateJson("{\"current_version\":\"0.2.0\",\"latest_version\":\"9.9.0\",\"update_available\":true,\"status\":\"ok\",\"release_url\":\"https://github.com/getvelvet/velvet/releases/tag/v9.9.0\",\"enabled\":true,\"install_kind\":\"tarball\"}");
    for (0..4) |_| app.update(0.05);
    texts = layoutTexts(cpu.commands(), &buf);
    try std.testing.expect(hasText(texts, "Update available"));
    try std.testing.expect(hasText(texts, "UPDATE AVAILABLE"));
    try std.testing.expect(hasText(texts, "v9.9.0"));
    try std.testing.expect(hasText(texts, "velvet-brain update"));

    // Leaving About keeps the row pip but folds the plate away.
    app.onDpad(.up);
    texts = layoutTexts(cpu.commands(), &buf);
    try std.testing.expect(hasText(texts, "Update available"));
    try std.testing.expect(!hasText(texts, "UPDATE AVAILABLE"));
    while (app.popCommand()) |c| alloc.free(c);
}

test "brand lockup swatch follows Default Felt and Adaptive Color, and detail Play drops highlight when unfocused" {
    const theme_mod = @import("ui/theme.zig");
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();

    // Adaptive color defaults Off, so switching Default Felt to Bottle Green unifies chrome + brand swatch.
    try std.testing.expect(!app.adaptive_color);
    app.setDefaultFeltDye(.bottle, true);
    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
        \\ {"id":"movie:1","kind":"movie","title":"Arrival","year":2016,"overview":"First contact.","palette":{"focus_rgb":[28,126,178],"ambient_rgb":[10,16,24],"on_focus_rgb":[242,239,234]}}
        \\]}]}
    );
    try std.testing.expectEqual(core.types.FocusZone.content_grid, app.focus_zone);

    const bottle = core.DyeColors.fromId(.bottle);
    const expect_with = theme_mod.rgbNorm(bottle.with, 1.0);
    const expect_sheen = theme_mod.rgbNorm(bottle.sheen, 1.0);

    // Browse top bar brand_swatch renders Bottle Green (never hardcoded Oxblood).
    var browse_cmds = cpu.commands();
    var saw_swatch = false;
    var bi: i32 = 0;
    while (bi < browse_cmds.length) : (bi += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&browse_cmds, bi);
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM and c.*.renderData.custom.customData != null) {
            const elem: *const custom_mod.CustomElement = @ptrCast(@alignCast(c.*.renderData.custom.customData));
            if (elem.kind == .brand_swatch) {
                saw_swatch = true;
                try std.testing.expectApproxEqAbs(expect_with[0], elem.payload.brand_swatch.with_col[0], 0.002);
                try std.testing.expectApproxEqAbs(expect_with[1], elem.payload.brand_swatch.with_col[1], 0.002);
                try std.testing.expectApproxEqAbs(expect_with[2], elem.payload.brand_swatch.with_col[2], 0.002);
                try std.testing.expectApproxEqAbs(expect_sheen[0], elem.payload.brand_swatch.sheen_col[0], 0.002);
                try std.testing.expectApproxEqAbs(expect_sheen[1], elem.payload.brand_swatch.sheen_col[1], 0.002);
                try std.testing.expectApproxEqAbs(expect_sheen[2], elem.payload.brand_swatch.sheen_col[2], 0.002);
            }
        }
    }
    try std.testing.expect(saw_swatch);

    // Long-press into Detail sheet, then move focus off Play onto Choose Source.
    app.onDpad(.long_select);
    try std.testing.expectEqual(core.types.ScreenMode.detail, app.screen_mode);
    try std.testing.expectEqual(@as(usize, 0), app.detail_action_idx);
    app.onDpad(.right); // move from Play (idx 0) to Choose Source (idx 1)
    try std.testing.expectEqual(@as(usize, 1), app.detail_action_idx);

    var det_cmds = cpu.commands();
    var focus_pills: usize = 0;
    var dyed_rects: usize = 0;
    var lamp_borders: usize = 0;
    var det_swatch = false;
    const bottle_with = theme_mod.rgbColor(bottle.with, 238);
    var di: i32 = 0;
    while (di < det_cmds.length) : (di += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&det_cmds, di);
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM and c.*.renderData.custom.customData != null) {
            const elem: *const custom_mod.CustomElement = @ptrCast(@alignCast(c.*.renderData.custom.customData));
            if (elem.kind == .focus_pill) {
                focus_pills += 1;
                const fp = elem.payload.focus_pill;
                try std.testing.expectApproxEqAbs(@as(f32, 1.0), fp.felt_strength, 0.001);
                try std.testing.expectApproxEqAbs(bottle.sheen.r, fp.felt_sheen[0], 0.002);
                try std.testing.expectApproxEqAbs(bottle.sheen.g, fp.felt_sheen[1], 0.002);
                try std.testing.expectApproxEqAbs(bottle.sheen.b, fp.felt_sheen[2], 0.002);
                try std.testing.expectApproxEqAbs(bottle.deep.r, fp.felt_deep[0], 0.002);
                try std.testing.expectApproxEqAbs(bottle.deep.g, fp.felt_deep[1], 0.002);
                try std.testing.expectApproxEqAbs(bottle.deep.b, fp.felt_deep[2], 0.002);
            }
            if (elem.kind == .brand_swatch) {
                det_swatch = true;
                // Adaptive color is Off, so Detail top-bar swatch stays Bottle Green (not Teal from poster).
                try std.testing.expectApproxEqAbs(expect_with[0], elem.payload.brand_swatch.with_col[0], 0.002);
                try std.testing.expectApproxEqAbs(expect_sheen[1], elem.payload.brand_swatch.sheen_col[1], 0.002);
            }
        } else if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_RECTANGLE) {
            const bg = c.*.renderData.rectangle.backgroundColor;
            if (@abs(bg.r - bottle_with.r) < 1.0 and @abs(bg.g - bottle_with.g) < 1.0 and @abs(bg.b - bottle_with.b) < 1.0 and bg.a > 200.0) {
                dyed_rects += 1;
            }
        } else if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_BORDER) {
            const bc = c.*.renderData.border.color;
            if (@abs(bc.r - theme_mod.COLOR_LAMP.r) < 1.0 and @abs(bc.g - theme_mod.COLOR_LAMP.g) < 1.0 and @abs(bc.b - theme_mod.COLOR_LAMP.b) < 1.0) {
                lamp_borders += 1;
            }
        }
    }
    try std.testing.expect(det_swatch);
    // Exactly one focused action pill (Choose Source); unfocused Play has neither a dyed rect nor a champagne lamp border.
    try std.testing.expectEqual(@as(usize, 1), focus_pills);
    try std.testing.expectEqual(@as(usize, 0), dyed_rects);
    try std.testing.expectEqual(@as(usize, 0), lamp_borders);

    // Turning Adaptive Color ON syncs the Detail top-bar brand swatch to the focused film's Teal dye (never stuck in Oxblood/Bottle).
    app.setDefaultFeltDye(.oxblood, true);
    app.setAdaptiveColor(true, true);
    const teal = core.DyeColors.fromId(.teal);
    const teal_with = theme_mod.rgbNorm(teal.with, 1.0);
    const teal_sheen = theme_mod.rgbNorm(teal.sheen, 1.0);
    var adaptive_cmds = cpu.commands();
    var adaptive_swatch = false;
    var adaptive_felt_pills: usize = 0;
    var ai: i32 = 0;
    while (ai < adaptive_cmds.length) : (ai += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&adaptive_cmds, ai);
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM and c.*.renderData.custom.customData != null) {
            const elem: *const custom_mod.CustomElement = @ptrCast(@alignCast(c.*.renderData.custom.customData));
            if (elem.kind == .focus_pill) {
                adaptive_felt_pills += 1;
                const fp = elem.payload.focus_pill;
                try std.testing.expectApproxEqAbs(@as(f32, 1.0), fp.felt_strength, 0.001);
                try std.testing.expectApproxEqAbs(teal.sheen.r, fp.felt_sheen[0], 0.002);
                try std.testing.expectApproxEqAbs(teal.sheen.g, fp.felt_sheen[1], 0.002);
                try std.testing.expectApproxEqAbs(teal.sheen.b, fp.felt_sheen[2], 0.002);
                try std.testing.expectApproxEqAbs(teal.deep.r, fp.felt_deep[0], 0.002);
                try std.testing.expectApproxEqAbs(teal.deep.g, fp.felt_deep[1], 0.002);
                try std.testing.expectApproxEqAbs(teal.deep.b, fp.felt_deep[2], 0.002);
            }
            if (elem.kind == .brand_swatch) {
                adaptive_swatch = true;
                try std.testing.expectApproxEqAbs(teal_with[0], elem.payload.brand_swatch.with_col[0], 0.002);
                try std.testing.expectApproxEqAbs(teal_with[1], elem.payload.brand_swatch.with_col[1], 0.002);
                try std.testing.expectApproxEqAbs(teal_with[2], elem.payload.brand_swatch.with_col[2], 0.002);
                try std.testing.expectApproxEqAbs(teal_sheen[0], elem.payload.brand_swatch.sheen_col[0], 0.002);
                try std.testing.expectApproxEqAbs(teal_sheen[1], elem.payload.brand_swatch.sheen_col[1], 0.002);
                try std.testing.expectApproxEqAbs(teal_sheen[2], elem.payload.brand_swatch.sheen_col[2], 0.002);
            }
        }
    }
    try std.testing.expect(adaptive_swatch);
    try std.testing.expectEqual(@as(usize, 1), adaptive_felt_pills);
    while (app.popCommand()) |c| alloc.free(c);
}

test "detail trailer audio button shows action label (Mute Trailer / Unmute Trailer)" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();

    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
        \\ {"id":"movie:901","kind":"movie","title":"Arrival","year":2016,"overview":"o",
        \\  "trailer_youtube_key":"tFMo3UJ4B4g"}
        \\]}]}
    );
    app.onDpad(.long_select); // Detail sheet (default trailer_sound_enabled = true -> unmuted)
    try std.testing.expectEqual(core.types.ScreenMode.detail, app.screen_mode);
    try std.testing.expect(!app.trailer_muted);

    const cmds = cpu.commands();
    const mute = cpu.driver.find("detail.action.trailer_audio") orelse return error.MissingTrailerAction;
    try std.testing.expectEqualStrings("Mute Trailer", mute.label);
    var buf: [192][]const u8 = undefined;
    const labels = layoutTexts(cmds, &buf);
    try std.testing.expect(hasText(labels, mute.label));
    try std.testing.expect(!hasText(labels, "Trailer Sound On"));
    for (cmds.internalArray[0..@intCast(cmds.length)]) |cmd| {
        if (cmd.commandType != clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) continue;
        const elem: *const custom_mod.CustomElement = @ptrCast(@alignCast(cmd.renderData.custom.customData orelse continue));
        if (elem.kind == .nav_icon and elem.payload.nav_icon.icon == .speaker_muted) break;
    } else return error.MissingMuteIcon;

    app.onDpad(.trailer);
    try std.testing.expect(app.trailer_muted);
    const updated = cpu.commands();
    const unmute = cpu.driver.find("detail.action.trailer_audio") orelse return error.MissingTrailerAction;
    try std.testing.expectEqualStrings("Unmute Trailer", unmute.label);
    try std.testing.expect(hasText(layoutTexts(updated, &buf), unmute.label));
    while (app.popCommand()) |c| alloc.free(c);
}

test "playback episode tray season tabs use surrounding felt pill without lamp or dye underlines" {
    const alloc = std.testing.allocator;
    const theme_mod = @import("ui/theme.zig");
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();

    app.setPlaybackState(true, false, 120.0, 1440.0, "Test Show", "4K");
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"tv:77","show_title":"Test Show","current_season":1,"current_episode":1,
        \\ "episode_title":"Pilot","loaded_season":1,
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":10},
        \\            {"season_number":2,"name":"Season 2","episode_count":10}],
        \\ "episodes":[{"season":1,"episode":1,"title":"Pilot","overview":"","runtime_mins":24},
        \\             {"season":1,"episode":2,"title":"Second","overview":"","runtime_mins":24}]}
    );
    app.onDpad(.down); // wake OSD
    app.onDpad(.down); // open Episode Tray (episodes focus)
    app.onDpad(.up); // move up to Season tabs (Season 1 focused)
    app.onDpad(.right); // focus Season 2 while Season 1 remains loaded
    app.update(0.5); // let tray tween finish
    try std.testing.expectEqual(core.types.FocusZone.playback_tray_seasons, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 1), app.episode_tray.season_idx);

    const oxblood = core.DyeColors.fromId(.oxblood);
    const ox_line = theme_mod.rgbColor(oxblood.line, 255.0);
    const ox_against = theme_mod.rgbColor(oxblood.against, 255.0);

    var cmds = cpu.commands();
    var focus_pills: usize = 0;
    var bad_underlines: usize = 0;
    var against_rects: usize = 0;
    var i: i32 = 0;
    while (i < cmds.length) : (i += 1) {
        const c = clay.Clay_RenderCommandArray_Get(&cmds, i);
        if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM and c.*.renderData.custom.customData != null) {
            const elem: *const custom_mod.CustomElement = @ptrCast(@alignCast(c.*.renderData.custom.customData));
            if (elem.kind == .focus_pill) focus_pills += 1;
        } else if (c.*.commandType == clay.CLAY_RENDER_COMMAND_TYPE_RECTANGLE) {
            const bg = c.*.renderData.rectangle.backgroundColor;
            const h = c.*.boundingBox.height;
            const is_lamp = @abs(bg.r - theme_mod.COLOR_FOCUS_RING.r) < 1.5 and
                @abs(bg.g - theme_mod.COLOR_FOCUS_RING.g) < 1.5 and
                @abs(bg.b - theme_mod.COLOR_FOCUS_RING.b) < 1.5 and bg.a > 10.0;
            const is_dye_line = @abs(bg.r - ox_line.r) < 1.5 and
                @abs(bg.g - ox_line.g) < 1.5 and
                @abs(bg.b - ox_line.b) < 1.5 and bg.a > 10.0;
            const is_against = @abs(bg.r - ox_against.r) < 1.5 and
                @abs(bg.g - ox_against.g) < 1.5 and
                @abs(bg.b - ox_against.b) < 1.5 and bg.a > 10.0;
            if (h <= 4.0 and (is_lamp or is_dye_line)) bad_underlines += 1;
            if (is_against) against_rects += 1;
        }
    }
    try std.testing.expectEqual(@as(usize, 1), focus_pills);
    try std.testing.expectEqual(@as(usize, 0), bad_underlines);
    try std.testing.expectEqual(@as(usize, 0), against_rects);
    while (app.popCommand()) |c| alloc.free(c);
}

test "D3-02: clampLines preserves trailing multi-byte UTF-8 letters near wrap boundaries" {
    const ui_mod = @import("ui/ui.zig");
    // Direct check: trailing bytes 0x80/0x94 (from '—' = E2 80 94) inside À/Ô/Д/р/一 must stay intact.
    for ([_][]const u8{ "À", "Ô", "Д", "р", "一", "Привет мир", "Café À", "Hôtel Ô", "世界一" }) |s| {
        const out = ui_mod.VelvetUi.trimClauseEnd(s);
        try std.testing.expectEqualStrings(s, out);
        try std.testing.expect(std.unicode.utf8ValidateSlice(out));
    }
    try std.testing.expectEqualStrings("Café À", ui_mod.VelvetUi.trimClauseEnd("Café À — , "));
    try std.testing.expectEqualStrings("мир", ui_mod.VelvetUi.trimClauseEnd("мир–—:"));

    // Full clampLines wrap boundary check across Cyrillic, accented Latin, and CJK.
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    for ([_][]const u8{
        "Первая строка текста заканчивается на букву Д и продолжается длинным хвостом за границей",
        "Короткий мир р и ещё много слов которые точно переполняют первую строку обзора",
        "Un voyage vers le nord À et le grand hôtel Ô avec encore beaucoup de mots pour déborder",
        "これは長い文章で境界の近くに文字 一 がありさらに後ろの言葉が続いて折り返されます",
    }) |sample| {
        const clamped = cpu.ui.clampLines(sample, text.FONT_ID_REGULAR, 23, 280.0, 1);
        try std.testing.expect(std.unicode.utf8ValidateSlice(clamped));
        try std.testing.expect(std.mem.endsWith(u8, clamped, "…"));
    }
}

test "clampLines joins paragraphs so a synopsis never renders more lines than asked for" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    const long = "The crew returns to the harbor.\n\nNobody is waiting.\r\n\r\nA light burns in the tower, as it has every night since the storm.\n\n\tThe keeper's log ends mid-sentence.\n\nMara reads it aloud, and then reads it again, because the handwriting on the last page is her own and the date is tomorrow.";
    const clamped = cpu.ui.clampLines(long, text.FONT_ID_REGULAR, 28, 880.0, 3);
    try std.testing.expect(std.mem.endsWith(u8, clamped, "…"));
    try std.testing.expect(std.mem.startsWith(u8, clamped, "The crew returns to the harbor. Nobody is waiting. A light"));
    try std.testing.expect(std.mem.findAny(u8, clamped, "\r\n\t") == null);
    // Text that fits is normalized too, and left alone when it already is.
    try std.testing.expectEqualStrings("One. Two. Three.", cpu.ui.clampLines(" One.\n\nTwo.\r\n Three.\n", text.FONT_ID_REGULAR, 28, 880.0, 3));
    const plain: []const u8 = "One. Two.";
    try std.testing.expectEqual(plain.ptr, cpu.ui.clampLines(plain, text.FONT_ID_REGULAR, 28, 880.0, 3).ptr);
    try std.testing.expectEqualStrings("", cpu.ui.clampLines(" \n\n ", text.FONT_ID_REGULAR, 28, 880.0, 3));

    // The Up Next slate, as Clay lays it out: at most three overview lines, all above the buttons.
    try app.setHomeJson("{\"rails\":[]}");
    var json: std.Io.Writer.Allocating = .init(alloc);
    defer json.deinit();
    try json.writer.writeAll(
        \\{"active":true,"series_id":"series:7","show_title":"Show","loaded_season":1,"current_season":1,"current_episode":1,"ended":true,
        \\"seasons":[{"season_number":1,"episode_count":2}],"episodes":[{"season":1,"episode":1,"title":"A"},{"season":1,"episode":2,"title":"B"}],
        \\"next_episode":{"season":1,"episode":2,"title":"B","runtime_mins":50,"overview":
    );
    try std.json.Stringify.encodeJsonString(long, .{}, &json.writer);
    try json.writer.writeAll("}}");
    try app.setPlaybackQueueJson(json.written());
    try std.testing.expect(app.post_episode.active);
    app.post_episode.tween.snap(true);
    cpu.driver.stepOne();
    const button = cpu.driver.find("post_episode.play_next") orelse return error.MissingSemanticNode;
    const cmds = cpu.commands();
    var lines: usize = 0;
    for (0..@intCast(cmds.length)) |i| {
        const cmd = cmds.internalArray[i];
        if (cmd.commandType != clay.CLAY_RENDER_COMMAND_TYPE_TEXT) continue;
        const t = cmd.renderData.text;
        if (t.fontSize != @import("ui/theme.zig").SIZE_SYNOPSIS or cmd.boundingBox.width < 1) continue;
        lines += 1;
        try std.testing.expect(cmd.boundingBox.y + cmd.boundingBox.height <= button.bounds.y);
    }
    try std.testing.expectEqual(@as(usize, 3), lines);
}

test "D3-09: Saved footer hints never leak Continue Watching or History labels" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();

    // Leave Movies on Continue Watching, then open Saved with a movie card.
    try app.setHomeJson("{\"brain_name\":\"b\",\"rails\":[{\"id\":\"continue-movies\",\"section\":\"movies\",\"title\":\"CW\",\"card_style\":\"landscape\",\"items\":[]}]}");
    app.onDpad(.left);
    const saved_idx = std.mem.findScalar(core.types.Section, app.drawerSections(), .saved) orelse return error.TestUnexpectedResult;
    while (app.drawer_idx < saved_idx) app.onDpad(.down);
    app.onDpad(.select);
    try app.setFeedJson(
        \\{"feed":"saved_all","title":"Saved","section":"saved","page":1,"has_more":false,"items":[
        \\  {"id":"movie:1","kind":"movie","title":"Arrival","overview":""}
        \\]}
    , false);
    app.onDpad(.down);
    try std.testing.expectEqual(core.types.Section.saved, app.section);
    try std.testing.expectEqual(core.types.FilterTab.continue_watching, app.tab);
    try std.testing.expectEqual(core.types.FocusZone.content_grid, app.focus_zone);

    var buf: [16][]const u8 = undefined;
    const hints = hintTexts(cpu.commands(), &buf);
    try std.testing.expect(hasText(hints, "Play"));
    try std.testing.expect(!hasText(hints, "Resume"));
    try std.testing.expect(hasText(hints, "Hold OK for details"));
    try std.testing.expect(!hasText(hints, "Hold OK  Details · Remove"));

    // Even if app.tab was left on .history, Saved must not advertise History removal.
    app.tab = .history;
    const hints2 = hintTexts(cpu.commands(), &buf);
    try std.testing.expect(hasText(hints2, "Hold OK for details"));
    try std.testing.expect(!hasText(hints2, "Hold OK  Details · Remove"));
    while (app.popCommand()) |c| alloc.free(c);
}
