const std = @import("std");
const dye = @import("dye.zig");
const types = @import("types.zig");
const motion = @import("motion.zig");
const clock = @import("clock.zig");
const json_parse = @import("json_parse.zig");
const state = @import("state.zig");

const SAMPLE_HOME_JSON =
    \\{
    \\  "generated_at": "2026-11-28T02:27:00Z",
    \\  "brain_name": "Velvet Brain",
    \\  "rails": [
    \\    {
    \\      "id": "continue_watching",
    \\      "section": "continue",
    \\      "title": "Continue Watching",
    \\      "card_style": "landscape",
    \\      "items": [
    \\        {
    \\          "id": "movie:9001",
    \\          "ids": { "tmdb": 9001, "imdb": "tt0009001" },
    \\          "kind": "movie",
    \\          "title": "Constantine",
    \\          "year": 2005,
    \\          "premiered": "02/18/2005",
    \\          "overview": "Supernatural exorcist John Constantine investigates a demon conspiracy.",
    \\          "rating": 7.6,
    \\          "runtime_mins": 121,
    \\          "certification": "R",
    \\          "genres": ["Fantasy", "Action"],
    \\          "landscape_path": "/api/v1/artwork/landscape/constantine.webp",
    \\          "palette": { "focus_rgb": [232, 155, 79], "ambient_rgb": [42, 24, 14], "on_focus_rgb": [12, 10, 16] },
    \\          "progress": { "media_id": "movie:9001", "kind": "movie", "title": "Constantine", "position_secs": 3100, "duration_secs": 7260, "percent": 42.7, "watched": false, "last_played": "2026-11-28T01:00:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:9002",
    \\          "ids": { "tmdb": 9002 },
    \\          "kind": "movie",
    \\          "title": "The Sea Beast",
    \\          "year": 2022,
    \\          "overview": "A legendary sea monster hunter finds a stowaway on his ship.",
    \\          "runtime_mins": 115,
    \\          "genres": ["Animation", "Adventure"],
    \\          "palette": { "focus_rgb": [72, 198, 224], "ambient_rgb": [12, 32, 42], "on_focus_rgb": [8, 12, 16] },
    \\          "progress": { "media_id": "movie:9002", "kind": "movie", "title": "The Sea Beast", "position_secs": 4500, "duration_secs": 6900, "percent": 65.2, "watched": false, "last_played": "2026-11-28T01:10:00Z" }
    \\        }
    \\      ]
    \\    },
    \\    {
    \\      "id": "movies_trending",
    \\      "section": "movies",
    \\      "title": "Trending Movies",
    \\      "card_style": "poster",
    \\      "items": [
    \\        {
    \\          "id": "movie:1001",
    \\          "ids": { "tmdb": 1001 },
    \\          "kind": "movie",
    \\          "title": "You Can See Everything",
    \\          "year": 2026,
    \\          "premiered": "10/16/2026",
    \\          "overview": "Thirty-four days before she is sent to prison, a Silicon Valley founder invites a film crew.",
    \\          "rating": 8.4,
    \\          "runtime_mins": 175,
    \\          "certification": "R",
    \\          "director": "Nathan Fielder",
    \\          "genres": ["Documentary"],
    \\          "trailer_youtube_key": "abc123",
    \\          "palette": { "focus_rgb": [232, 155, 79], "ambient_rgb": [40, 26, 16], "on_focus_rgb": [12, 10, 14] }
    \\        },
    \\        {
    \\          "id": "movie:1002",
    \\          "ids": { "tmdb": 1002 },
    \\          "kind": "movie",
    \\          "title": "The Odyssey",
    \\          "year": 2026,
    \\          "overview": "Odysseus battles mythic forces on his decade-long voyage home.",
    \\          "runtime_mins": 162,
    \\          "certification": "PG-13",
    \\          "genres": ["Epic", "Adventure"],
    \\          "palette": { "focus_rgb": [186, 98, 92], "ambient_rgb": [36, 16, 18], "on_focus_rgb": [248, 247, 252] }
    \\        }
    \\      ]
    \\    }
    \\  ]
    \\}
;

const SAMPLE_STREAMS_JSON =
    \\{
    \\  "elapsed_ms": 284,
    \\  "candidates": [
    \\    {
    \\      "id": "st-1",
    \\      "provider": "torrentio",
    \\      "debrid_provider": "realdebrid",
    \\      "raw_title": "The.Odyssey.2026.2160p.WEB-DL.DV.HDR10.HEVC.AC3.5.1.mkv",
    \\      "direct_url": "velvet-stream:st-1",
    \\      "size_bytes": 24800000000,
    \\      "seeders": 412,
    \\      "cached": true,
    \\      "parsed": { "resolution": 2160, "codec": "HEVC", "hdr": "DV", "audio": "AC3", "channels": "5.1", "is_remux": false, "is_webdl": true, "is_cam": false },
    \\      "score": 980,
    \\      "optical_badge": "optical_native"
    \\    },
    \\    {
    \\      "id": "st-2",
    \\      "provider": "comet",
    \\      "debrid_provider": "realdebrid",
    \\      "raw_title": "The.Odyssey.2026.2160p.REMUX.DV.TrueHD.7.1.mkv",
    \\      "direct_url": "velvet-stream:st-2",
    \\      "size_bytes": 68400000000,
    \\      "seeders": 95,
    \\      "cached": true,
    \\      "parsed": { "resolution": 2160, "codec": "HEVC", "hdr": "DV", "dv_profile": "likely_profile7", "audio": "TRUEHD", "channels": "7.1", "is_remux": true, "is_webdl": false, "is_cam": false },
    \\      "score": 740,
    \\      "optical_badge": "optical_heavy"
    \\    }
    \\  ]
    \\}
;

test "critically damped spring converges smoothly and supports interruption" {
    var s = motion.Spring.init(1.0);
    s.setTarget(1.065, false);

    // Step 90ms (halfway): should be smoothly moving towards target
    for (0..6) |_| s.step(1.0 / 60.0, false);
    try std.testing.expect(s.value > 1.02 and s.value < 1.065);

    // Interrupt mid-flight back to 1.0; ~180ms should be mostly settled, 500ms fully settled
    s.setTarget(1.0, false);
    for (0..11) |_| s.step(1.0 / 60.0, false);
    try std.testing.expectApproxEqAbs(@as(f32, 1.0), s.value, 0.008);
    for (0..25) |_| s.step(1.0 / 60.0, false);
    try std.testing.expectApproxEqAbs(@as(f32, 1.0), s.value, 0.001);
    try std.testing.expect(s.isSettled());
}

test "reduced motion snaps spring immediately" {
    var s = motion.Spring.init(1.0);
    s.setTarget(1.065, true);
    try std.testing.expectApproxEqAbs(@as(f32, 1.065), s.value, 0.0001);
    try std.testing.expect(s.isSettled());
}

test "wall clock Ends at wraps midnight and formats 12h and 24h" {
    var clk = clock.WallClock{};
    clk.setFixed(2, 27); // 2:27 AM
    var buf1: [32]u8 = undefined;
    try std.testing.expectEqualStrings("2:27 AM", clk.formatNow(&buf1));

    var buf2: [32]u8 = undefined;
    // 2:27 AM + 175 mins (2h 55m) = 5:22 AM
    try std.testing.expectEqualStrings("5:22 AM", clk.formatEndsAt12(175, &buf2));

    clk.setFixed(23, 10);
    var buf3: [32]u8 = undefined;
    try std.testing.expectEqualStrings("01:05", clk.formatEndsAt24(115, &buf3));
}

test "JSON parsing for HomeSnapshot and StreamResolveResponse" {
    const alloc = std.testing.allocator;
    var snap = try json_parse.parseHomeSnapshot(alloc, SAMPLE_HOME_JSON);
    defer snap.deinit(alloc);

    try std.testing.expectEqualStrings("Velvet Brain", snap.brain_name);
    try std.testing.expectEqual(@as(usize, 2), snap.rails.len);
    try std.testing.expectEqual(types.CardStyle.landscape, snap.rails[0].card_style);
    try std.testing.expectEqual(@as(usize, 2), snap.rails[0].items.len);
    try std.testing.expectEqual(@as(u8, 232), snap.rails[0].items[0].palette.focus_rgb[0]);

    var streams = try json_parse.parseStreamResolveResponse(alloc, SAMPLE_STREAMS_JSON);
    defer streams.deinit(alloc);

    try std.testing.expectEqual(@as(u64, 284), streams.elapsed_ms);
    try std.testing.expectEqual(@as(usize, 2), streams.candidates.len);
    try std.testing.expectEqual(types.OpticalAudioBadge.optical_native, streams.candidates[0].optical_badge);
    try std.testing.expectEqual(types.OpticalAudioBadge.optical_heavy, streams.candidates[1].optical_badge);
    try std.testing.expectEqualStrings("DV", streams.candidates[1].parsed.hdr);
    try std.testing.expect(streams.candidates[1].parsed.is_remux);
}

test "D-pad spatial focus, trailer dwell, source picker, and command queue" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    try app.setHomeJson(SAMPLE_HOME_JSON);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 0), app.focused_item_idx);

    // Move right to second Continue Watching card
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.focused_item_idx);

    // Move up to top tabs, switch to Trending (FlixInfo poster mode)
    app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.right);
    try std.testing.expectEqual(types.FilterTab.trending, app.tab);
    const feed_cmd = app.popCommand() orelse return error.ExpectedLoadFeed;
    defer alloc.free(feed_cmd);
    try std.testing.expectEqualStrings("{\"cmd\":\"load_feed\",\"feed\":\"trending_movies\",\"page\":1,\"append\":false,\"gen\":1}", feed_cmd);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expect(!app.isLandscapeMode());

    // By default, auto-dwell trailers are OFF so rapid tile browsing stays instant
    try std.testing.expect(!app.instant_trailer_enabled);
    for (0..40) |_| app.update(0.05);
    try std.testing.expect(!app.trailer_active);
    try expectCmd(&app, "\"cmd\":\"prefetch_focus\"");

    // When opt-in instant trailers are enabled, dwelling 2.0s triggers play_trailer
    app.instant_trailer_enabled = true;
    app.trailer_dwell_secs = 0.0;
    for (0..40) |_| app.update(0.05);
    try std.testing.expect(app.trailer_active);
    const trailer_cmd = app.popCommand() orelse return error.ExpectedTrailerCommand;
    defer alloc.free(trailer_cmd);
    try std.testing.expect(std.mem.find(u8, trailer_cmd, "\"cmd\":\"play_trailer\"") != null);

    // LongSelect opens the Detail sheet (stopping the dwell preview, starting the framed trailer,
    // and pre-warming the default Play stream resolve); "Choose Source" then opens the Source Picker.
    app.onDpad(.long_select);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try expectCmd(&app, "\"cmd\":\"stop_trailer\"");
    try expectCmd(&app, "\"rect\":[750,150,1080,608]");
    try expectCmd(&app, "\"cmd\":\"prepare_play\"");
    app.onDpad(.right);
    app.onDpad(.select);
    try std.testing.expect(app.source_picker.open);
    try expectCmd(&app, "\"cmd\":\"stop_trailer\"");
    try expectCmd(&app, "\"cmd\":\"fetch_streams\"");

    // Feed resolved streams and select first candidate
    try app.setStreamsJson(SAMPLE_STREAMS_JSON);
    app.onDpad(.select);
    try std.testing.expect(!app.source_picker.open);
    const play_cmd = app.popCommand() orelse return error.ExpectedPlayStream;
    defer alloc.free(play_cmd);
    try std.testing.expect(std.mem.find(u8, play_cmd, "\"cmd\":\"play_stream\"") != null);
    try std.testing.expect(std.mem.find(u8, play_cmd, "\"stream_id\":\"st-1\"") != null);
    // Picker closes back onto the Detail sheet actions
    try std.testing.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
}

test "Playback OSD wakes on input and auto-hides after 4 seconds" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 1200.0, 7200.0, "The Odyssey", "4K · DV · HEVC · AC3 5.1");
    for (0..20) |_| app.update(0.05); // 1.0s
    try std.testing.expect(app.osd_alpha.value > 0.85);

    for (0..80) |_| app.update(0.05); // +4.0s -> auto-hide triggered & faded
    try std.testing.expect(app.osd_alpha.value < 0.05);
}

const MULTI_SECTION_JSON =
    \\{
    \\  "generated_at": "2026-11-28T05:00:00Z",
    \\  "brain_name": "test-brain",
    \\  "rails": [
    \\    { "id": "continue-movies", "section": "movies", "title": "Continue Watching", "card_style": "landscape", "items": [
    \\      { "id": "movie:1", "ids": { "tmdb": 1 }, "kind": "movie", "title": "Movie One", "genres": [],
    \\        "progress": { "position_secs": 1800, "duration_secs": 6000, "percent": 30.0, "watched": false } }
    \\    ]},
    \\    { "id": "continue-tv", "section": "tv", "title": "Continue Watching", "card_style": "landscape", "items": [
    \\      { "id": "series:105248", "ids": { "tmdb": 105248 }, "kind": "series", "title": "Edgerunners", "genres": [],
    \\        "progress": { "season": 2, "episode": 1, "position_secs": 600, "duration_secs": 1560, "percent": 38.0, "watched": false } }
    \\    ]},
    \\    { "id": "continue-anime", "section": "anime", "title": "Continue Watching", "card_style": "landscape", "items": [] },
    \\    { "id": "movies", "section": "movies", "title": "Movies", "card_style": "poster", "items": [
    \\      { "id": "movie:10", "ids": { "tmdb": 10 }, "kind": "movie", "title": "M0", "genres": [] },
    \\      { "id": "movie:11", "ids": { "tmdb": 11 }, "kind": "movie", "title": "M1", "genres": [] },
    \\      { "id": "movie:12", "ids": { "tmdb": 12 }, "kind": "movie", "title": "M2", "genres": [] },
    \\      { "id": "movie:13", "ids": { "tmdb": 13 }, "kind": "movie", "title": "M3", "genres": [] },
    \\      { "id": "movie:14", "ids": { "tmdb": 14 }, "kind": "movie", "title": "M4", "genres": [] },
    \\      { "id": "movie:15", "ids": { "tmdb": 15 }, "kind": "movie", "title": "M5", "genres": [] },
    \\      { "id": "movie:16", "ids": { "tmdb": 16 }, "kind": "movie", "title": "M6", "genres": [] },
    \\      { "id": "movie:17", "ids": { "tmdb": 17 }, "kind": "movie", "title": "M7", "genres": [] },
    \\      { "id": "movie:18", "ids": { "tmdb": 18 }, "kind": "movie", "title": "M8", "genres": [] },
    \\      { "id": "movie:19", "ids": { "tmdb": 19 }, "kind": "movie", "title": "M9", "genres": [] },
    \\      { "id": "movie:20", "ids": { "tmdb": 20 }, "kind": "movie", "title": "M10", "genres": [] },
    \\      { "id": "movie:21", "ids": { "tmdb": 21 }, "kind": "movie", "title": "M11", "genres": [] },
    \\      { "id": "movie:22", "ids": { "tmdb": 22 }, "kind": "movie", "title": "M12", "genres": [] },
    \\      { "id": "movie:23", "ids": { "tmdb": 23 }, "kind": "movie", "title": "M13", "genres": [] }
    \\    ]}
    \\  ]
    \\}
;

fn expectCmd(app: *state.AppState, needle: []const u8) !void {
    const cmd = app.popCommand() orelse {
        std.debug.print("expected command containing {s}, queue empty\n", .{needle});
        return error.ExpectedCommand;
    };
    defer app.allocator.free(cmd);
    if (std.mem.find(u8, cmd, needle) == null) {
        std.debug.print("expected command containing {s}, got {s}\n", .{ needle, cmd });
        return error.UnexpectedCommand;
    }
}

fn drainCmds(app: *state.AppState) void {
    while (app.popCommand()) |c| app.allocator.free(c);
}

fn feedJson(alloc: std.mem.Allocator, feed: []const u8, page: u32, has_more: bool, first: usize, n: usize, kind: []const u8) ![]u8 {
    var list: std.Io.Writer.Allocating = .init(alloc);
    errdefer list.deinit();
    const w = &list.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"Feed\",\"section\":\"movies\",\"page\":{d},\"has_more\":{s},\"items\":[", .{ feed, page, if (has_more) "true" else "false" });
    for (0..n) |i| {
        if (i > 0) try w.writeAll(",");
        try w.print("{{\"id\":\"{s}:{d}\",\"ids\":{{\"tmdb\":{d}}},\"kind\":\"{s}\",\"title\":\"T{d}\",\"overview\":\"\"}}", .{ kind, first + i, first + i, kind, first + i });
    }
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

test "Continue Watching filters by drawer section and poster grid scrolls one row per step" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    try std.testing.expectEqual(types.FilterTab.continue_watching, app.tab);
    try std.testing.expectEqualStrings("continue-movies", app.activeRail().?.id);

    // Left from column 0 opens the drawer; Down + OK picks TV Shows and lands on top tabs.
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.drawer, app.focus_zone);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.tv_shows, app.section);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try std.testing.expectEqualStrings("continue-tv", app.activeRail().?.id);

    // Anime has its own (empty) Continue Watching and also lands on top tabs.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.anime, app.section);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try std.testing.expectEqualStrings("continue-anime", app.activeRail().?.id);
    try std.testing.expectEqual(@as(usize, 0), app.activeRail().?.items.len);

    // Back to Movies -> Trending (falls back to the home rail until the feed arrives)
    app.onDpad(.left);
    app.onDpad(.up);
    app.onDpad(.up);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.movies, app.section);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.right); // trending
    app.onDpad(.down); // grid row 0
    drainCmds(&app);
    try std.testing.expectEqualStrings("movies", app.activeRail().?.id);
    try std.testing.expectApproxEqAbs(@as(f32, 0.0), app.grid_scroll_y.target, 0.01);

    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 6), app.focused_item_idx);
    try std.testing.expectApproxEqAbs(state.POSTER_ROW_PITCH, app.grid_scroll_y.target, 0.01);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 12), app.focused_item_idx);
    try std.testing.expectApproxEqAbs(state.POSTER_ROW_PITCH * 2.0, app.grid_scroll_y.target, 0.01);
}

test "drawer slides 240ms in / 180ms out and Right, Back, MENU all close or open it" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    try std.testing.expect(!app.drawerOpen());
    app.onDpad(.left);
    try std.testing.expect(app.drawerOpen());
    try std.testing.expectEqual(@as(usize, 0), app.drawer_idx);
    app.update(0.06);
    app.update(0.06);
    try std.testing.expect(app.drawerT() > 0.6 and app.drawerT() < 1.0);
    app.update(0.06);
    app.update(0.07);
    try std.testing.expectApproxEqAbs(@as(f32, 1.0), app.drawerT(), 0.0001);

    // Right closes, focus lands on top tabs (category-first), slides out within 180ms
    app.onDpad(.right);
    try std.testing.expect(!app.drawerOpen());
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.update(0.09);
    try std.testing.expect(app.drawerT() > 0.0);
    app.update(0.095);
    try std.testing.expectApproxEqAbs(@as(f32, 0.0), app.drawerT(), 0.0001);

    // Down enters the grid; Up returns to top tabs; Left from first tab opens it; Back closes to top tabs
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.left);
    try std.testing.expect(app.drawerOpen());
    app.onDpad(.back);
    try std.testing.expect(!app.drawerOpen());
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // MENU (mapped to long_select by the shell) on the tab bar opens it
    app.onDpad(.long_select);
    try std.testing.expect(app.drawerOpen());

    // Reduced motion snaps
    app.setReducedMotion(true);
    app.onDpad(.right);
    app.update(0.016);
    try std.testing.expectApproxEqAbs(@as(f32, 0.0), app.drawerT(), 0.0001);
}

test "paged feeds replace on tab switch and infinite scroll appends within 2 rows of the bottom" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    app.onDpad(.up);
    app.onDpad(.right); // trending
    app.onDpad(.right); // popular
    drainCmds(&app); // trending load + popular load
    try std.testing.expectEqual(types.FilterTab.popular, app.tab);
    try std.testing.expect(app.feed_loading);

    // A stale page for another feed is ignored
    const stale = try feedJson(alloc, "trending_movies", 1, true, 100, 6, "movie");
    defer alloc.free(stale);
    try app.setFeedJson(stale, false);
    try std.testing.expect(!app.isFeedActive());

    const page1 = try feedJson(alloc, "popular_movies", 1, true, 0, 18, "movie");
    defer alloc.free(page1);
    try app.setFeedJson(page1, false);
    try std.testing.expect(app.isFeedActive());
    try std.testing.expect(!app.feed_loading);
    try std.testing.expectEqual(@as(usize, 18), app.gridCount());

    app.onDpad(.down); // grid row 0 (3 rows total -> row 0 is already within 2 rows of the bottom)
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());
    app.onDpad(.down); // row 1 -> triggers next page
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"popular_movies\",\"page\":2,\"append\":true,");
    try std.testing.expect(app.feed_loading);
    app.onDpad(.down); // already loading -> no duplicate request
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Page 2 overlaps one id -> dedup
    const page2 = try feedJson(alloc, "popular_movies", 2, false, 17, 7, "movie");
    defer alloc.free(page2);
    try app.setFeedJson(page2, true);
    try std.testing.expectEqual(@as(usize, 24), app.gridCount());
    try std.testing.expectEqual(@as(u32, 2), app.feed_page);
    try std.testing.expect(!app.feed_has_more);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand()); // has_more == false
}

test "Hide watched drops Brain-stamped watched titles from browse feeds and keeps paging" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.up);
    app.onDpad(.right); // trending
    app.onDpad(.right); // popular
    drainCmds(&app);

    // Setting off: watched titles stay and carry the badge flag.
    const mixed =
        \\{"feed":"popular_movies","title":"Feed","section":"movies","page":1,"has_more":true,"items":[
        \\{"id":"movie:1","ids":{"tmdb":1},"kind":"movie","title":"A","overview":"","watched":true},
        \\{"id":"movie:2","ids":{"tmdb":2},"kind":"movie","title":"B","overview":""},
        \\{"id":"movie:3","ids":{"tmdb":3},"kind":"movie","title":"C","overview":"","watched":true},
        \\{"id":"movie:4","ids":{"tmdb":4},"kind":"movie","title":"D","overview":""}]}
    ;
    try app.setFeedJson(mixed, false);
    try std.testing.expectEqual(@as(usize, 4), app.gridCount());
    try std.testing.expect(app.gridItem(0).?.watched);
    try std.testing.expect(!app.gridItem(1).?.watched);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Turning it on refetches the open feed; the thin filtered page pages on by itself.
    try app.setSettingsJson("{\"hide_watched\":true}");
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"popular_movies\",\"page\":1,\"append\":false,");
    try app.setFeedJson(mixed, false);
    try std.testing.expectEqual(@as(usize, 2), app.gridCount());
    try std.testing.expectEqualStrings("movie:2", app.gridItem(0).?.id);
    try std.testing.expectEqualStrings("movie:4", app.gridItem(1).?.id);
    try std.testing.expect(!app.feed_ids.contains("movie:1"));
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"popular_movies\",\"page\":2,\"append\":true,");

    const page2 = try feedJson(alloc, "popular_movies", 2, true, 10, 18, "movie");
    defer alloc.free(page2);
    try app.setFeedJson(page2, true);
    try std.testing.expectEqual(@as(usize, 20), app.gridCount());
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand()); // enough rows now

    // A filtered ID can reappear unwatched. A hidden duplicate must not mask it.
    try app.setFeedJson(
        \\{"feed":"popular_movies","page":3,"items":[{"id":"movie:1","watched":true},
        \\{"id":"movie:1","title":"Available"},{"id":"movie:2"},{"id":"movie:3","watched":true}]}
    , true);
    try std.testing.expectEqual(@as(usize, 21), app.gridCount());
    try std.testing.expectEqualStrings("Available", app.gridItem(20).?.title);

    // History and Saved feeds always keep every title.
    try std.testing.expect(app.hidesWatchedIn("popular_movies"));
    try std.testing.expect(!app.hidesWatchedIn("history_movies"));
    try std.testing.expect(!app.hidesWatchedIn("saved_all"));

    // Toggled while the wall is off screen: coming back must refetch, never reuse the
    // cached page whose feed id still matches.
    app.onDpad(.up); // grid -> top tabs
    app.onDpad(.left); // trending
    app.onDpad(.left); // continue watching
    try std.testing.expectEqual(types.FilterTab.continue_watching, app.tab);
    drainCmds(&app);
    try app.setSettingsJson("{\"hide_watched\":false}");
    try std.testing.expectEqual(@as(u32, 0), app.feed_ids.count());
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());
    app.onDpad(.right); // trending
    drainCmds(&app);
    app.onDpad(.right); // popular
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"popular_movies\",\"page\":1,\"append\":false,");
}

test "Genres and Lists use discovery categories with built-in defaults" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    app.onDpad(.up);
    for (0..3) |_| app.onDpad(.right); // genres
    try std.testing.expectEqual(types.FilterTab.genres, app.tab);
    drainCmds(&app);
    try std.testing.expectEqualStrings("Thriller", app.selectedCategory(.genres).?.label);
    try std.testing.expect(app.activeRail() == null); // awaiting feed

    try app.setDiscoveryJson(
        \\{"categories":[
        \\ {"id":"genre:movie:27","label":"Horror","group":"genre","section":"movies"},
        \\ {"id":"genre:movie:878","label":"Sci-Fi","group":"genre","section":"movies"},
        \\ {"id":"boxoffice_movies","label":"Box Office Top 10","group":"list","section":"movies"},
        \\ {"id":"genre:tv:18","label":"Drama","group":"genre","section":"tv"}
        \\]}
    );
    try std.testing.expectEqual(@as(usize, 2), app.categoryCount(.genres));
    try std.testing.expectEqual(@as(usize, 1), app.categoryCount(.lists));

    app.onDpad(.down); // category strip
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    app.onDpad(.right);
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"genre:movie:878\",\"page\":1,\"append\":false,");

    app.onDpad(.up);
    app.onDpad(.right); // lists
    try expectCmd(&app, "\"feed\":\"boxoffice_movies\"");
}

const SERIES_DETAIL_JSON =
    \\{"item":{"id":"series:105248","ids":{"tmdb":105248},"kind":"series","title":"Cyberpunk: Edgerunners","overview":"A street kid tries to survive.","year":2022,"certification":"TV-MA","rating":8.5},
    \\ "seasons":[
    \\  {"season_number":1,"name":"Season 1","overview":"","air_date":"2022-09-13","episode_count":10,"poster_path":null,"watched_count":10,"in_progress_episode":null},
    \\  {"season_number":2,"name":"Season 2","overview":"","air_date":"2026-09-13","episode_count":3,"poster_path":null,"watched_count":0,"in_progress_episode":2}
    \\ ],
    \\ "active_season":2,
    \\ "episodes":[
    \\  {"season":2,"episode":1,"title":"Ep One","overview":"o","air_date":null,"runtime_mins":26,"rating":8.8,"still_path":"/api/v1/artwork/landscape/s2e1.webp","progress":{"percent":100.0,"watched":true}},
    \\  {"season":2,"episode":2,"title":"Ep Two","overview":"o","air_date":null,"runtime_mins":28,"rating":8.1,"still_path":null,"progress":{"percent":40.0,"watched":false}},
    \\  {"season":2,"episode":3,"title":"Ep Three","overview":"o","air_date":null,"runtime_mins":27,"rating":null,"still_path":null,"progress":null}
    \\ ],
    \\ "next_up":{"season":2,"episode":2,"title":"Ep Two","resume_secs":672.0,"is_resume":true}}
;

const SEASON_ONE_JSON =
    \\{"media_id":"series:105248","tmdb_id":105248,"season":1,"name":"Season 1","episodes":[
    \\  {"season":1,"episode":1,"title":"Let You Down","overview":"","runtime_mins":25,"progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":2,"title":"Like A Boy","overview":"","runtime_mins":24,"progress":{"percent":100.0,"watched":true}}
    \\]}
;

test "series detail, season switching, and episode playback commands" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    // TV Shows -> Trending feed with a series item -> short OK opens Seasons & Episodes
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.right);
    drainCmds(&app);
    const tv_feed = try feedJson(alloc, "trending_tv", 1, false, 105248, 1, "series");
    defer alloc.free(tv_feed);
    try app.setFeedJson(tv_feed, false);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    try expectCmd(&app, "{\"cmd\":\"load_series\",\"tmdb_id\":105248,\"media_id\":\"series:105248\"}");
    try std.testing.expect(app.series.loading);

    try app.setSeriesJson(SERIES_DETAIL_JSON);
    try std.testing.expect(!app.series.loading);
    try std.testing.expectEqual(@as(usize, 2), app.series.seasons.len);
    try std.testing.expectEqual(@as(u16, 2), app.series.active_season);
    try std.testing.expectEqual(@as(usize, 1), app.season_idx);
    try std.testing.expectEqual(@as(usize, 1), app.episode_idx); // next_up = S2E2
    try std.testing.expectApproxEqAbs(@as(f32, 1.0), app.episode_expand[1].value, 0.001);
    try std.testing.expectEqualStrings("Cyberpunk: Edgerunners", app.series.item.?.title);

    // Expanding row animates to the next episode
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 2), app.episode_idx);
    for (0..20) |_| app.update(0.016);
    try std.testing.expect(app.episode_expand[2].value > 0.95);
    try std.testing.expect(app.episode_expand[1].value < 0.05);

    // Seasons: Left -> Up -> OK loads Season 1
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.series_seasons, app.focus_zone);
    app.onDpad(.up);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_season\",\"tmdb_id\":105248,\"season\":1}");
    try std.testing.expectEqual(@as(usize, 0), app.series.episodes.len);
    try std.testing.expectEqual(types.FocusZone.series_episodes, app.focus_zone);

    try app.setSeriesJson(SEASON_ONE_JSON);
    try std.testing.expectEqual(@as(usize, 2), app.series.episodes.len);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"series:105248\",\"season\":1,\"episode\":1}");

    // Back returns to Browse with the grid focused
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expect(app.series.item == null);
}

test "detail sheet auto-trailer rect, actions, mute toggle, and Continue Watching resume" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    // Continue Watching short OK opens The Cue (and emits prepare_play); confirming default Resume enters resolving & emits play_media
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(!app.resume_prompt.resolving);
    try std.testing.expectEqual(types.FocusZone.resume_prompt, app.focus_zone);
    try std.testing.expectEqual(state.ResumePromptChoice.resume_play, app.resume_prompt.choice);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.resume_prompt.resolving);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"movie:1\",\"resume_confirmed\":true}");
    // Shell closes The Cue once launch completes or cancels
    try app.setResumePromptJson("{\"close\":true}");
    try std.testing.expect(!app.resume_prompt.open);
    drainCmds(&app);

    // Long-press opens the Detail & Trailer sheet with sound on by default (`trailer_sound_enabled == true`)
    app.onDpad(.long_select);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    try std.testing.expect(!app.trailer_muted);
    try expectCmd(&app, "{\"cmd\":\"play_trailer\",\"media_id\":\"movie:1\",\"muted\":false,\"rect\":[750,150,1080,608]}");
    try expectCmd(&app, "{\"cmd\":\"prepare_play\",\"media_id\":\"movie:1\"}");

    var abuf: types.DetailActions = undefined;
    const acts = app.detailActions(&abuf);
    try std.testing.expectEqual(@as(usize, 7), acts.len);
    try std.testing.expectEqual(types.DetailAction.play_from_beginning, acts[2]);
    try std.testing.expectEqual(types.DetailAction.trailer_audio, acts[3]);
    try std.testing.expectEqual(types.DetailAction.mark_watched, acts[4]);
    try std.testing.expectEqual(types.DetailAction.toggle_saved, acts[5]);
    try std.testing.expectEqual(types.DetailAction.remove_history, acts[6]);

    // Shell reports the trailer surface live -> stage punches through
    app.setPlaybackState(false, false, 12.0, 138.0, "", "TRAILER");
    try std.testing.expect(app.trailer_surface_ready);

    // Down-right -> Trailer Audio toggles mute (On -> Off)
    app.onDpad(.down);
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 3), app.detail_action_idx);
    app.onDpad(.select);
    try std.testing.expect(app.trailer_muted);
    try expectCmd(&app, "{\"cmd\":\"set_trailer_muted\",\"muted\":true}");

    // Play from Beginning stops the trailer and starts at 0.0
    app.onDpad(.left);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"stop_trailer\"}");
    try expectCmd(&app, "\"start_from_beginning\":true");
    try std.testing.expect(!app.trailer_surface_ready);

    // Back returns to Browse; turning trailer_sound off starts subsequent long-press trailers muted
    app.onDpad(.back);
    drainCmds(&app);
    try app.setSettingsJson("{\"trailer_sound\":false}");
    try std.testing.expect(!app.trailer_sound_enabled);
    app.onDpad(.long_select);
    try std.testing.expect(app.trailer_muted);
    try expectCmd(&app, "{\"cmd\":\"play_trailer\",\"media_id\":\"movie:1\",\"muted\":true,\"rect\":[750,150,1080,608]}");
    drainCmds(&app);
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // TV Continue Watching: OK prompts Resume vs From Beginning for S2 · E1; detail "Episodes" opens the series and Back returns to the sheet
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    drainCmds(&app);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expectEqualStrings("S2 · E1", app.resume_prompt.subtitle());
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.resume_prompt.resolving);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"series:105248\",\"season\":2,\"episode\":1,\"resume_confirmed\":true}");
    try app.setResumePromptJson("{\"close\":true}");
    drainCmds(&app);
    app.onDpad(.long_select);
    drainCmds(&app);
    const tv_acts = app.detailActions(&abuf);
    try std.testing.expectEqual(types.DetailAction.episodes, tv_acts[3]);
    app.detail_action_idx = 3;
    app.onDpad(.select);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
}

test "on-screen search keyboard edits the query, emits search, and hands focus to results" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    app.onDpad(.left);
    for (0..4) |_| app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.search, app.section);
    try std.testing.expectEqual(types.FocusZone.search_keyboard, app.focus_zone);

    app.onDpad(.select); // A
    try std.testing.expectEqualStrings("a", app.searchQuery());
    try expectCmd(&app, "{\"cmd\":\"search\",\"query\":\"a\"}");
    app.onDpad(.right);
    app.onDpad(.select); // B
    try expectCmd(&app, "{\"cmd\":\"search\",\"query\":\"ab\"}");

    // Down x6 from row 0 col 1 -> action row (SPACE), Right -> DEL
    for (0..6) |_| app.onDpad(.down);
    try std.testing.expectEqual(state.KEYBOARD_GRID_KEYS, app.search_key_idx);
    app.onDpad(.select); // SPACE
    try std.testing.expectEqualStrings("ab ", app.searchQuery());
    app.onDpad(.right);
    app.onDpad(.select); // DEL
    app.onDpad(.select); // DEL
    try std.testing.expectEqualStrings("a", app.searchQuery());
    drainCmds(&app);
    app.onDpad(.right);
    app.onDpad(.select); // CLEAR
    try expectCmd(&app, "{\"cmd\":\"search\",\"query\":\"\"}");

    // Results arrive as a lead "search" rail (Phone Remote typing syncs the query too)
    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"search","section":"search","title":"Search: dune","card_style":"poster","items":[
        \\ {"id":"movie:438631","kind":"movie","title":"Dune"},
        \\ {"id":"series:90228","kind":"series","title":"Dune: Prophecy"}
        \\]}]}
    );
    try std.testing.expectEqualStrings("dune", app.searchQuery());
    try std.testing.expectEqual(types.FocusZone.search_keyboard, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 2), app.gridCount());

    // Filter row: Down from action row, Right -> Movies filter
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.search_filters, app.focus_zone);
    app.onDpad(.right);
    try std.testing.expectEqual(types.SearchFilter.movies, app.search_filter);
    try std.testing.expectEqual(@as(usize, 1), app.gridCount());
    app.onDpad(.left);
    app.onDpad(.up);

    // Right from the rightmost key column enters the results grid; Left from col 0 returns
    app.search_key_idx = 5;
    app.onDpad(.right);
    try std.testing.expectEqual(types.FocusZone.search_results, app.focus_zone);
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.focused_item_idx);
    app.onDpad(.select); // series -> Seasons & Episodes
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.search_results, app.focus_zone);
    app.onDpad(.left);
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.search_keyboard, app.focus_zone);
    app.search_key_idx = 0;
    app.onDpad(.left);
    try std.testing.expect(app.drawerOpen());
}

test "card minutes prefer the playing episode or movie over catalog runtime" {
    var item = types.MediaItem{
        .id = @constCast("series:1"),
        .kind = .series,
        .title = @constCast("Series"),
        .overview = @constCast(""),
        .progress = .{ .position_secs = 30, .duration_secs = 1380, .percent = 2.2 },
    };
    try std.testing.expect(!item.hasResume()); // The card can show time before resume is offered.
    try std.testing.expectEqual(@as(?u16, 23), item.remainingMins());

    item.runtime_mins = 90;
    item.progress = .{ .position_secs = 299, .duration_secs = 1380, .percent = 22 };
    try std.testing.expectEqual(@as(?u16, 19), item.remainingMins());
    item.kind = .movie;
    try std.testing.expectEqual(@as(?u16, 19), item.remainingMins());
    var ep = types.EpisodeItem{ .title = item.title, .overview = item.overview, .progress = item.progress };
    try std.testing.expectEqual(@as(?u16, 19), ep.remainingMins());
    ep.progress.?.duration_secs = null;
    try std.testing.expectEqual(@as(?u16, null), ep.remainingMins());

    item.progress.?.watched = true;
    try std.testing.expectEqual(@as(?u16, 90), item.remainingMins());
    item.progress = .{ .position_secs = 1355, .duration_secs = 1380, .percent = 98 };
    try std.testing.expectEqual(@as(?u16, 90), item.remainingMins());
    item.progress = .{ .percent = 22 };
    try std.testing.expectEqual(@as(?u16, 70), item.remainingMins()); // Nearest minute, as before.
}

test "card minutes omit unknown times and bound malformed progress" {
    var item = types.MediaItem{ .id = @constCast("movie:1"), .title = @constCast("Movie"), .overview = @constCast("") };
    try std.testing.expectEqual(@as(?u16, null), item.remainingMins());
    item.progress = .{ .position_secs = 60, .percent = 50 };
    try std.testing.expectEqual(@as(?u16, null), item.remainingMins());
    for ([_]f64{ std.math.nan(f64), std.math.inf(f64), -1, 60 }) |invalid| {
        item.progress = .{ .position_secs = 60, .duration_secs = invalid, .percent = 50 };
        try std.testing.expectEqual(@as(?u16, null), item.remainingMins());
        item.progress = .{ .position_secs = invalid, .duration_secs = 60, .percent = 50 };
        try std.testing.expectEqual(@as(?u16, null), item.remainingMins());
    }
    item.progress = .{ .position_secs = 60, .duration_secs = 1e308, .percent = 0 };
    try std.testing.expectEqual(@as(?u16, 65535), item.remainingMins());
    item.runtime_mins = 100;
    item.progress = .{ .duration_secs = std.math.inf(f64), .position_secs = 60, .percent = 25 };
    try std.testing.expectEqual(@as(?u16, 75), item.remainingMins());
    for ([_]f32{ std.math.nan(f32), std.math.inf(f32), 1e38 }) |invalid| {
        item.progress = .{ .percent = invalid };
        try std.testing.expectEqual(@as(?u16, 100), item.remainingMins());
    }
}

test "feed, discovery and series JSON parsing" {
    const alloc = std.testing.allocator;
    const fj = try feedJson(alloc, "popular_tv", 3, true, 1, 2, "series");
    defer alloc.free(fj);
    var page = try json_parse.parseFeedPage(alloc, fj);
    defer page.deinit(alloc);
    try std.testing.expectEqualStrings("popular_tv", page.feed);
    try std.testing.expectEqual(@as(u32, 3), page.page);
    try std.testing.expect(page.has_more);
    try std.testing.expectEqual(types.MediaKind.series, page.items[1].kind);

    var detail = try json_parse.parseSeriesPayload(alloc, SERIES_DETAIL_JSON);
    defer detail.deinit(alloc);
    try std.testing.expect(detail == .detail);
    try std.testing.expectEqual(@as(?u16, 2), detail.detail.seasons[1].in_progress_episode);
    try std.testing.expect(detail.detail.episodes[0].isWatched());
    try std.testing.expect(detail.detail.episodes[1].inProgress());
    try std.testing.expectEqual(@as(u16, 17), detail.detail.episodes[1].remainingMins());
    try std.testing.expect(detail.detail.next_up.?.is_resume);

    var season = try json_parse.parseSeriesPayload(alloc, SEASON_ONE_JSON);
    defer season.deinit(alloc);
    try std.testing.expect(season == .season);
    try std.testing.expectEqual(@as(u64, 105248), season.season.tmdb_id);

    var buf: [16]u8 = undefined;
    try std.testing.expectEqualStrings("2h 53m", clock.formatRuntimeShort(173, &buf));
    try std.testing.expectEqualStrings("2h 01m", clock.formatRuntimeShort(121, &buf));
    try std.testing.expectEqualStrings("55m left", clock.formatLeft(55, &buf));
    try std.testing.expectEqual(@as(u64, 105248), state.parseTrailingId("series:105248"));
}

// =============================================================================
// Round 2 hardening regressions
// =============================================================================

/// Movies -> Trending with an `n`-item feed loaded; focus in the grid.
fn appWithTrending(alloc: std.mem.Allocator, n: usize) !state.AppState {
    var app = state.AppState.init(alloc);
    errdefer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.up); // tabs
    app.onDpad(.right); // Trending -> load_feed
    drainCmds(&app);
    const feed = try feedJson(alloc, "trending_movies", 1, true, 100, n, "movie");
    defer alloc.free(feed);
    try app.setFeedJson(feed, false);
    app.onDpad(.down);
    return app;
}

test "grid scroll snaps and clamps when a deep-scrolled wall is replaced by a shorter dataset" {
    const alloc = std.testing.allocator;
    var app = try appWithTrending(alloc, 60);
    defer app.deinit();
    // Deep scroll: 8 rows down
    for (0..8) |_| app.onDpad(.down);
    for (0..120) |_| app.update(1.0 / 60.0);
    try std.testing.expect(app.grid_scroll_y.value > state.POSTER_ROW_PITCH * 5.0);

    // Switch to Popular, whose reply is a 4-item (single row) wall.
    app.onDpad(.back); // grid -> tabs
    app.onDpad(.right); // Popular -> load_feed
    drainCmds(&app);
    const short = try feedJson(alloc, "popular_movies", 1, false, 500, 4, "movie");
    defer alloc.free(short);
    try app.setFeedJson(short, false);
    // Scroll is snapped (not animating from 3000px) and inside the new grid's range.
    try std.testing.expect(app.grid_scroll_y.value <= app.gridMaxScroll());
    try std.testing.expectEqual(@as(f32, 0.0), app.grid_scroll_y.value);
    app.update(1.0 / 60.0);
    try std.testing.expect(app.grid_scroll_y.value <= app.gridMaxScroll());
}

test "TRAILER_STOPPED / trailer end clears trailer_active and trailer_surface_ready" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    app.onDpad(.long_select); // Detail on Constantine -> play_trailer
    try std.testing.expect(app.trailer_active);
    app.setPlaybackState(false, false, 10, 120, "", "TRAILER");
    try std.testing.expect(app.trailer_surface_ready);
    app.setPlaybackState(false, false, 0, 0, "", "TRAILER_STOPPED");
    try std.testing.expect(!app.trailer_active);
    try std.testing.expect(!app.trailer_surface_ready);

    // A live trailer that simply ends (shell goes IDLE: empty badge) also releases the stage.
    app.onDpad(.back);
    app.onDpad(.long_select);
    app.setPlaybackState(false, false, 10, 120, "", "TRAILER");
    app.setPlaybackState(false, false, 0, 0, "", "");
    try std.testing.expect(!app.trailer_active);

    // A trailer that never goes live stops showing "Loading trailer…" after the deadline.
    app.onDpad(.back);
    app.onDpad(.long_select);
    try std.testing.expect(app.trailer_active);
    for (0..@as(usize, @intFromFloat(state.REQUEST_TIMEOUT_SECS * 10.0)) + 2) |_| app.update(0.1);
    try std.testing.expect(!app.trailer_active);
}

test "play_stream carries a signed Debrid URL longer than 1 KB untruncated" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    const url = try alloc.alloc(u8, 3000);
    defer alloc.free(url);
    @memset(url, 'a');
    @memcpy(url[0..8], "https://");
    const body = try std.fmt.allocPrint(alloc,
        \\{{"elapsed_ms":1,"candidates":[{{"id":"s1","provider":"p","raw_title":"r","direct_url":"{s}","parsed":{{"resolution":2160}}}}]}}
    , .{url});
    defer alloc.free(body);
    app.openSourcePicker("movie:9001", "Constantine", null, null);
    drainCmds(&app);
    try app.setStreamsJson(body);
    app.onDpad(.select);
    const cmd = app.popCommand().?;
    defer alloc.free(cmd);
    try std.testing.expect(std.mem.find(u8, cmd, url) != null);
    try std.testing.expect(std.mem.endsWith(u8, cmd, "}"));
}

test "JSON numbers that are huge, negative or fractional never trap" {
    const alloc = std.testing.allocator;
    const json =
        \\{"brain_name":"b","rails":[{"id":"r","section":"movies","title":"t","card_style":"poster","items":[
        \\ {"id":"movie:1","title":"Big","year":1e300,"runtime_mins":4.2e12,"mdblist_score":-3.5,"rating":7.5,
        \\  "ids":{"tmdb":1.8446744073709552e19,"trakt":-1},
        \\  "palette":{"focus_rgb":[1e9,-20,127.6],"ambient_rgb":[0,0,0]},
        \\  "progress":{"season":7e40,"episode":2.0,"percent":50,"position_secs":1e308}}
        \\]}]}
    ;
    var home = try json_parse.parseHomeSnapshot(alloc, json);
    defer home.deinit(alloc);
    const it = home.rails[0].items[0];
    try std.testing.expectEqual(@as(u16, 9999), it.year.?);
    try std.testing.expectEqual(@as(u16, 65535), it.runtime_mins.?);
    try std.testing.expect(it.mdblist_score == null);
    try std.testing.expectEqual(std.math.maxInt(u64), it.ids.tmdb.?);
    try std.testing.expectEqual(@as(u8, 255), it.palette.focus_rgb[0]);
    try std.testing.expectEqual(@as(u8, 0), it.palette.focus_rgb[1]);
    try std.testing.expectEqual(@as(u16, 65535), it.progress.?.season.?);

    const streams =
        \\{"elapsed_ms":2e30,"candidates":[{"id":"s","score":1e20,"seeders":9e18,"size_bytes":-1}]}
    ;
    var resp = try json_parse.parseStreamResolveResponse(alloc, streams);
    defer resp.deinit(alloc);
    try std.testing.expectEqual(std.math.maxInt(i32), resp.candidates[0].score);
    try std.testing.expectEqual(std.math.maxInt(u32), resp.candidates[0].seeders);

    try std.testing.expectEqual(@as(?u16, null), types.floatToIntClamped(u16, std.math.nan(f64)));
    try std.testing.expectEqual(@as(?i32, std.math.minInt(i32)), types.floatToIntClamped(i32, -1e30));
    var buf: [24]u8 = undefined;
    try std.testing.expectEqualStrings("1111111:06:40", clock.formatDurationSecs(1e30, &buf));
    var pb = types.PlaybackState{ .pos_secs = 0, .dur_secs = 3.0e38 };
    try std.testing.expectEqual(@as(u16, 65535), pb.remainingMins());
}

test "parsers never leak or double-free under any single allocation failure" {
    const home_json =
        \\{"brain_name":"b","rails":[{"id":"r","section":"movies","title":"t","card_style":"poster","items":[
        \\ {"id":"movie:1","title":"A","overview":"o","genres":["x","y"],"poster_path":"/p","ids":{"imdb":"tt1"}},
        \\ {"id":"movie:2","title":"B","overview":"o2","clearlogo_path":"/c"}]},
        \\ {"id":"r2","section":"tv","title":"t2","items":[{"id":"series:3","title":"C"}]}]}
    ;
    try std.testing.checkAllAllocationFailures(std.testing.allocator, struct {
        fn run(a: std.mem.Allocator, j: []const u8) !void {
            var h = try json_parse.parseHomeSnapshot(a, j);
            h.deinit(a);
        }
    }.run, .{home_json});
    const full_streams =
        \\{"media_id":"series:95479","title":"Jujutsu Kaisen · S1 E59","season":1,"episode":59,
        \\ "request_id":3,"resolve_id":42,"unsolicited":false,"elapsed_ms":120,
        \\ "candidates":[{"id":"c1","provider":"torrentio","raw_title":"JJK.mkv","parsed":{"resolution":1080,"codec":"HEVC"}}]}
    ;
    try std.testing.checkAllAllocationFailures(std.testing.allocator, struct {
        fn run(a: std.mem.Allocator, j: []const u8) !void {
            var r = try json_parse.parseStreamResolveResponse(a, j);
            r.deinit(a);
        }
    }.run, .{full_streams});
}

test "commands are pure-ASCII JSON: emoji and 4-byte characters escape as UTF-16 surrogate pairs" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.pushCommand("{\"cmd\":\"play_stream\",\"title\":\"Amélie 🎬 Shōgun\"}");
    const cmd = app.popCommand().?;
    defer alloc.free(cmd);
    for (cmd) |b| try std.testing.expect(b < 0x80);
    try std.testing.expect(std.mem.find(u8, cmd, "\\ud83c\\udfac") != null);
    try std.testing.expect(std.mem.find(u8, cmd, "Am\\u00e9lie") != null);
    // Round-trips through a JSON parser back to the original text.
    var parsed = try std.json.parseFromSlice(std.json.Value, alloc, cmd, .{});
    defer parsed.deinit();
    try std.testing.expectEqualStrings("Amélie 🎬 Shōgun", parsed.value.object.get("title").?.string);

    // Inbound JNI Modified UTF-8 (CESU-8 surrogates, C0 80 NUL) normalises to standard UTF-8.
    const cesu = "{\"t\":\"\xED\xA0\xBC\xED\xBE\xAC x\xC0\x80y\"}";
    const fixed = (try state.modifiedUtf8ToUtf8(alloc, cesu)).?;
    defer alloc.free(fixed);
    try std.testing.expectEqualStrings("{\"t\":\"🎬 x y\"}", fixed);
    try std.testing.expect((try state.modifiedUtf8ToUtf8(alloc, "plain ascii é")) == null);

    // Playback titles truncate on a codepoint boundary.
    var pb = types.PlaybackState{};
    var long_title: [200]u8 = undefined;
    @memset(long_title[0..158], 'a');
    @memcpy(long_title[158..162], "🎬");
    pb.setTitle(long_title[0..162]);
    try std.testing.expectEqual(@as(usize, 158), pb.title().len);
}

test "episode expansion tracks absolute rows beyond 64 (no aliasing for long seasons)" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select); // TV Shows (lands on top_tabs)
    app.onDpad(.right); // Trending
    drainCmds(&app);
    const tv_feed = try feedJson(alloc, "trending_tv", 1, false, 37854, 1, "series");
    defer alloc.free(tv_feed);
    try app.setFeedJson(tv_feed, false);
    app.onDpad(.down);
    app.onDpad(.select); // open series
    drainCmds(&app);

    var list: std.Io.Writer.Allocating = .init(alloc);
    defer list.deinit();
    const w = &list.writer;
    try w.writeAll("{\"item\":{\"id\":\"series:37854\",\"ids\":{\"tmdb\":37854},\"kind\":\"series\",\"title\":\"One Piece\"},\"seasons\":[{\"season_number\":1,\"episode_count\":70}],\"active_season\":1,\"episodes\":[");
    for (0..70) |i| {
        if (i > 0) try w.writeAll(",");
        try w.print("{{\"season\":1,\"episode\":{d},\"title\":\"E{d}\"}}", .{ i + 1, i + 1 });
    }
    try w.writeAll("]}");
    try app.setSeriesJson(list.written());
    try std.testing.expectEqual(@as(usize, 0), app.episode_idx);
    for (0..64) |_| app.onDpad(.down);
    for (0..90) |_| app.update(1.0 / 60.0);
    try std.testing.expectEqual(@as(usize, 64), app.episode_idx);
    try std.testing.expect(app.episodeExpand(64) > 0.99);
    try std.testing.expectEqual(@as(f32, 0.0), app.episodeExpand(0)); // same slot, different row
    try std.testing.expect(app.episodeExpand(63) < 0.01);
}

test "dropped feed / series replies never deadlock paging or the episode pane" {
    const alloc = std.testing.allocator;
    var app = try appWithTrending(alloc, 12);
    defer app.deinit();
    // Page 2 request goes out, then the network drops it.
    app.onDpad(.down);
    try expectCmd(&app, "\"page\":2");
    try std.testing.expect(app.feed_loading);
    for (0..@as(usize, @intFromFloat(state.REQUEST_TIMEOUT_SECS * 10.0)) + 2) |_| app.update(0.1);
    try std.testing.expect(!app.feed_loading);
    try expectCmd(&app, "\"cmd\":\"prefetch_focus\"");
    // The next move retries the same page.
    app.onDpad(.up);
    app.onDpad(.down);
    try expectCmd(&app, "\"page\":2");

    // An error / empty body also releases the flag immediately.
    try std.testing.expectError(error.UnexpectedEndOfInput, app.setFeedJson("", true));
    try std.testing.expect(!app.feed_loading);

    // Series: load_series dropped -> timeout -> failed state -> OK retries.
    var app2 = state.AppState.init(alloc);
    defer app2.deinit();
    try app2.setHomeJson(MULTI_SECTION_JSON);
    app2.onDpad(.left);
    app2.onDpad(.down);
    app2.onDpad(.select); // TV Shows (lands on top_tabs)
    app2.onDpad(.right); // Trending
    drainCmds(&app2);
    const tv_feed = try feedJson(alloc, "trending_tv", 1, false, 105248, 1, "series");
    defer alloc.free(tv_feed);
    try app2.setFeedJson(tv_feed, false);
    app2.onDpad(.down);
    app2.onDpad(.select);
    try expectCmd(&app2, "load_series");
    try std.testing.expect(app2.series.loading);
    for (0..@as(usize, @intFromFloat(state.REQUEST_TIMEOUT_SECS * 10.0)) + 2) |_| app2.update(0.1);
    try std.testing.expect(!app2.series.loading);
    try std.testing.expect(app2.series.load_failed);
    app2.onDpad(.select);
    try expectCmd(&app2, "load_series");
    try std.testing.expect(app2.series.loading);
}

test "source picker: Back while resolving drops the late reply; playback ending closes it" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    const before = app.focus_zone;
    app.openSourcePicker("movie:9001", "Constantine", null, null);
    try std.testing.expect(app.source_picker.loading);
    app.onDpad(.back);
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expect(!app.source_picker.loading);
    try app.setStreamsJson(SAMPLE_STREAMS_JSON); // late reply for the dismissed request
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expectEqual(before, app.focus_zone);

    // An unsolicited "choose a source" reply (autoplay found no pick) still opens the picker.
    try app.setStreamsJson(SAMPLE_STREAMS_JSON);
    try std.testing.expect(app.source_picker.open);
    app.onDpad(.back);

    // Picker opened from the OSD, then playback stops underneath: picker closes, focus returns.
    drainCmds(&app);
    app.setPlaybackState(true, false, 10, 100, "Constantine", "4K");
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\"");
    app.onDpad(.long_select); // OSD long-press -> Sources
    try std.testing.expect(app.source_picker.open);
    try expectCmd(&app, "\"hidden\":true");
    try expectCmd(&app, "fetch_streams");
    app.setPlaybackState(false, false, 0, 0, "", "");
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expect(app.focus_zone != .playback_osd and app.focus_zone != .source_picker);
}

test "OSD Sources resolves the title that is actually playing, not the browse focus" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    app.onDpad(.right); // focus The Sea Beast
    drainCmds(&app);
    // Playing S2E5 of a series started elsewhere (e.g. episode row)
    app.rememberPlayForTest("series:105248", 2, 5);
    app.setPlaybackState(true, false, 10, 100, "Cyberpunk: Edgerunners", "4K");
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\"");
    app.onDpad(.long_select);
    try expectCmd(&app, "\"hidden\":true");
    try expectCmd(&app, "\"media_id\":\"series:105248\",\"season\":2,\"episode\":5");
}

test "search backspace removes a whole UTF-8 codepoint" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson("{\"brain_name\":\"b\",\"rails\":[{\"id\":\"search\",\"section\":\"search\",\"title\":\"Search: shō\",\"items\":[]}]}");
    try std.testing.expectEqualStrings("shō", app.searchQuery());
    app.pressSearchKey(state.KEYBOARD_GRID_KEYS + 1); // DEL
    try std.testing.expectEqualStrings("sh", app.searchQuery());
    drainCmds(&app);
}

test "playback Back dismisses visible OSD without stopping, then second Back stops playback" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    app.setPlaybackState(true, false, 120.0, 7200.0, "Constantine", "4K");
    for (0..20) |_| app.update(0.05);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expect(app.osd_alpha.value > 0.85);
    drainCmds(&app);

    // Move to Subtitles pill, then press Back -> hides OSD, resets control to .scrub, keeps playing.
    app.onDpad(.down);
    app.onDpad(.right); // .subtitles
    try std.testing.expectEqual(types.OsdControl.subtitles, app.playback.osd_control);
    app.onDpad(.back);
    try std.testing.expect(app.playback.active);
    try std.testing.expectEqual(@as(f32, 0.0), app.osd_alpha.target);
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.osd_timer);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    try std.testing.expect(!app.isOsdVisible());
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":96,\"right\":1920,\"bottom\":980,\"osd_visible\":false,\"hidden\":false");
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Immediately pressing Back again (even before fade completes) stops playback.
    app.onDpad(.back);
    try expectCmd(&app, "{\"cmd\":\"stop\"}");
    try std.testing.expect(!app.playback.active);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
}

test "playback Back during auto-hide fade dismisses OSD instead of stopping" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 60.0, 3600.0, "Constantine", "4K");
    for (0..80) |_| app.update(0.05); // 4.0s -> osd_timer hits 0, target -> 0
    app.update(0.02); // still visibly fading out (value > 0.05)
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.osd_timer);
    try std.testing.expectEqual(@as(f32, 0.0), app.osd_alpha.target);
    try std.testing.expect(app.osd_alpha.value > 0.05);
    try std.testing.expect(!app.osd_dismissed_by_back);
    try std.testing.expect(app.isOsdVisible());
    drainCmds(&app);

    app.onDpad(.back);
    try std.testing.expect(app.playback.active);
    try std.testing.expect(app.osd_dismissed_by_back);
    try std.testing.expect(!app.isOsdVisible());
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":96,\"right\":1920,\"bottom\":980,\"osd_visible\":false,\"hidden\":false");
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Second Back with nothing on screen stops playback.
    app.onDpad(.back);
    try expectCmd(&app, "{\"cmd\":\"stop\"}");
    try std.testing.expect(!app.playback.active);
}

test "playback Back while paused resumes full-screen video and ignores stale pause ticks" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, true, 300.0, 7200.0, "Constantine", "4K");
    for (0..20) |_| app.update(0.05);
    try std.testing.expect(app.playback.paused);
    try std.testing.expect(app.isOsdVisible());
    drainCmds(&app);

    app.onDpad(.back);
    try std.testing.expect(app.playback.active);
    try std.testing.expect(!app.playback.paused);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expectEqual(@as(f32, 0.0), app.osd_alpha.target);
    try expectCmd(&app, "{\"cmd\":\"playback_play\"}");

    // Stale ticker frame reporting paused=true before shell processes playback_play is ignored.
    app.setPlaybackState(true, true, 300.0, 7200.0, "Constantine", "4K");
    try std.testing.expect(!app.playback.paused);
    try std.testing.expect(!app.isOsdVisible());

    // Matching ticker frame reporting paused=false completes handoff without re-waking OSD.
    app.setPlaybackState(true, false, 301.0, 7200.0, "Constantine", "4K");
    try std.testing.expect(!app.playback.paused);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expect(!app.osd_resume_pending);

    // A later genuine pause still wakes the OSD.
    app.setPlaybackState(true, true, 305.0, 7200.0, "Constantine", "4K");
    try std.testing.expect(app.playback.paused);
    try std.testing.expect(app.isOsdVisible());
}

test "OSD explicit Stop pill navigation, execution, and stale tick guard" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    app.setPlaybackState(true, false, 400.0, 7200.0, "Constantine", "4K");
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    // Down from scrub lands on Pause/Resume (not Stop); Right steps Pause -> Subtitles -> Audio -> Sources -> Stop.
    app.onDpad(.down);
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);
    app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.subtitles, app.playback.osd_control);
    app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.audio, app.playback.osd_control);
    app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.sources, app.playback.osd_control);
    app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.stop, app.playback.osd_control);
    app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.stop, app.playback.osd_control);

    // Stop is already focused at the far right; press Select.
    try std.testing.expectEqual(types.OsdControl.stop, app.playback.osd_control);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"stop\"}");
    try std.testing.expect(!app.playback.active);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Stale playing=true tick before shell stops is ignored.
    app.setPlaybackState(true, false, 400.0, 7200.0, "Constantine", "4K");
    try std.testing.expect(!app.playback.active);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Once shell reports IDLE, a new playback session enters normally.
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    app.setPlaybackState(true, false, 10.0, 7200.0, "The Sea Beast", "4K");
    try std.testing.expect(app.playback.active);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expect(app.isOsdVisible());
}

test "OSD 4-second auto-hide resets osd_control to scrub so blind Select pauses instead of stopping" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 500.0, 7200.0, "Constantine", "4K");
    app.onDpad(.down);
    app.onDpad(.right); // .subtitles
    app.onDpad(.right); // .audio
    app.onDpad(.right); // .sources
    app.onDpad(.right); // .stop
    try std.testing.expectEqual(types.OsdControl.stop, app.playback.osd_control);

    for (0..82) |_| app.update(0.05); // > 4.0s auto-hide
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.osd_timer);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"playback_toggle\"}");
    try std.testing.expect(app.playback.active);
}

test "source picker over video closes on Back, then next Back hides OSD, then third Back stops" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    app.setPlaybackState(true, false, 100.0, 7200.0, "Constantine", "4K");
    for (0..20) |_| app.update(0.05);
    app.onDpad(.long_select);
    try std.testing.expect(app.source_picker.open);
    drainCmds(&app);

    // 1st Back: closes source picker only; playback & OSD remain active.
    app.onDpad(.back);
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expect(app.playback.active);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":196,\"right\":1920,\"bottom\":868,\"osd_visible\":true,\"hidden\":false");
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // 2nd Back: hides OSD; playback still active.
    app.onDpad(.back);
    try std.testing.expect(app.playback.active);
    try std.testing.expect(!app.isOsdVisible());
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":96,\"right\":1920,\"bottom\":980,\"osd_visible\":false,\"hidden\":false");
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // 3rd Back: stops playback.
    app.onDpad(.back);
    try expectCmd(&app, "{\"cmd\":\"stop\"}");
    try std.testing.expect(!app.playback.active);
}

test "settings row 0 opens phone pairing modal while rows 1..3 keep toggle behavior" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    // Move focus to Drawer and select Settings (drawer_idx == 5).
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.drawer, app.focus_zone);
    while (app.drawer_idx < 5) app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.settings, app.section);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 0), app.settings_idx);

    // Settings starts on Audio category, row 0 (Audio output).
    try std.testing.expectEqual(types.SettingsTab.audio, app.settings_tab);
    try std.testing.expectEqual(types.SettingsRowId.audio_output, app.focusedSettingsRow());
    drainCmds(&app);

    // Row 0: Audio output cycles via OK (auto -> optical_spdif -> hdmi_earc -> stereo_pcm -> auto)
    // and supports bidirectional selection in Column 3 (.settings_options) via Right.
    app.onDpad(.select);
    try std.testing.expectEqual(types.AudioOutputSetting.optical_spdif, app.audio_output);
    try expectCmd(&app, "\"cmd\":\"set_playback_settings\",\"audio_output\":\"optical_spdif\"");
    app.onDpad(.right); // enter Column 3 option ladder
    try std.testing.expectEqual(types.FocusZone.settings_options, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 1), app.settings_option_idx);
    app.onDpad(.down); // optical_spdif -> hdmi_earc
    try std.testing.expectEqual(types.AudioOutputSetting.hdmi_earc, app.audio_output);
    try expectCmd(&app, "\"audio_output\":\"hdmi_earc\"");
    app.onDpad(.down); // hdmi_earc -> stereo_pcm
    try std.testing.expectEqual(types.AudioOutputSetting.stereo_pcm, app.audio_output);
    try expectCmd(&app, "\"audio_output\":\"stereo_pcm\"");
    app.onDpad(.up); // bidirectional step back: stereo_pcm -> hdmi_earc
    try std.testing.expectEqual(types.AudioOutputSetting.hdmi_earc, app.audio_output);
    try expectCmd(&app, "\"audio_output\":\"hdmi_earc\"");
    app.onDpad(.left); // exit Column 3 back to row 0
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.select); // hdmi_earc -> stereo_pcm
    app.onDpad(.select); // stereo_pcm -> auto
    try std.testing.expectEqual(types.AudioOutputSetting.auto, app.audio_output);
    drainCmds(&app);

    // Row 1: Volume leveling (opt-in default false -> true). Right is a safe no-op on toggles.
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.volume_leveling, app.focusedSettingsRow());
    try std.testing.expect(!app.volume_leveling_enabled);
    app.onDpad(.right);
    try std.testing.expect(!app.volume_leveling_enabled);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.select);
    try std.testing.expect(app.volume_leveling_enabled);
    try expectCmd(&app, "\"volume_leveling\":true");

    // Row 2: Preferred audio (default original -> device_default); Row 3: Audio delay.
    app.onDpad(.down);
    try std.testing.expectEqual(types.AudioLanguagePref.original, app.audio_lang);
    app.onDpad(.select);
    try std.testing.expectEqual(types.AudioLanguagePref.device_default, app.audio_lang);
    try expectCmd(&app, "\"audio_lang\":\"device_default\"");

    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.audio_delay_ms, app.focusedSettingsRow());
    app.onDpad(.right);
    app.onDpad(.up);
    try expectCmd(&app, "\"audio_delay_ms\":-25");
    app.onDpad(.down);
    try expectCmd(&app, "\"audio_delay_ms\":0");
    app.onDpad(.down);
    try expectCmd(&app, "\"audio_delay_ms\":25");
    app.onDpad(.back);

    // Step left to Category Rail -> Playback category (index 1)
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.settings_tabs, app.focus_zone);
    app.onDpad(.down); // Playback
    try std.testing.expectEqual(types.SettingsTab.playback, app.settings_tab);
    app.onDpad(.right); // enter Playback list
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Playback rows keep watching, picture, and browsing controls in order.
    try std.testing.expectEqual(types.SettingsRowId.seek_step, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.SeekStep.s30, app.seek_step);
    try expectCmd(&app, "\"seek_step_secs\":30");

    app.onDpad(.down); // auto_play_next (default true -> false)
    try std.testing.expectEqual(types.SettingsRowId.auto_play_next, app.focusedSettingsRow());
    try std.testing.expect(app.auto_play_next_enabled);
    app.onDpad(.select);
    try std.testing.expect(!app.auto_play_next_enabled);
    try expectCmd(&app, "\"auto_play_next\":false");

    app.onDpad(.down); // skip_segments (default ask -> auto_intros)
    try std.testing.expectEqual(types.SettingsRowId.skip_segments, app.focusedSettingsRow());
    try std.testing.expectEqual(types.SkipSegmentsMode.ask, app.skip_segments_mode);
    app.onDpad(.select);
    try std.testing.expectEqual(types.SkipSegmentsMode.auto_intros, app.skip_segments_mode);
    try expectCmd(&app, "\"skip_segments\":\"auto_intros\"");

    app.onDpad(.down); // chapters (default Off -> On)
    try std.testing.expectEqual(types.SettingsRowId.chapters, app.focusedSettingsRow());
    try std.testing.expect(!app.chapters_enabled);
    app.onDpad(.select);
    try std.testing.expect(app.chapters_enabled);
    try expectCmd(&app, "\"chapters_enabled\":true");

    app.onDpad(.down); // match_frame_rate
    try std.testing.expectEqual(types.SettingsRowId.match_frame_rate, app.focusedSettingsRow());
    try std.testing.expect(!app.match_frame_rate);
    app.onDpad(.right);
    try std.testing.expect(!app.match_frame_rate);
    app.onDpad(.select);
    try std.testing.expect(app.match_frame_rate);
    try expectCmd(&app, "\"match_frame_rate\":true");

    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.frame_rate_delay_secs, app.focusedSettingsRow());
    for ([_]u8{ 2, 4, 5, 6, 8, 10, 0 }) |secs| {
        app.onDpad(.select);
        try std.testing.expectEqual(secs, app.frame_rate_delay_secs);
        try expectCmd(&app, "\"frame_rate_delay_secs\":");
    }
    app.onDpad(.down); // instant_trailer
    try std.testing.expectEqual(types.SettingsRowId.instant_trailer, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expect(app.instant_trailer_enabled);
    try expectCmd(&app, "\"instant_trailer\":true");

    app.onDpad(.down); // trailer_sound (default On -> Off)
    try std.testing.expectEqual(types.SettingsRowId.trailer_sound, app.focusedSettingsRow());
    try std.testing.expect(app.trailer_sound_enabled);
    app.onDpad(.select);
    try std.testing.expect(!app.trailer_sound_enabled);
    try expectCmd(&app, "\"trailer_sound\":false");

    app.onDpad(.down); // reduced_motion
    try std.testing.expectEqual(types.SettingsRowId.reduced_motion, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expect(app.reduced_motion);
    try expectCmd(&app, "\"cmd\":\"set_playback_settings\"");
    try expectCmd(&app, "\"cmd\":\"set_subtitle_settings\"");

    // Navigate via Category Rail to Remote & Brain (index 3) and open Phone Pairing modal from row 0.
    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.settings_tabs, app.focus_zone);
    app.onDpad(.down); // Subtitles
    app.onDpad(.down); // Remote & Brain
    try std.testing.expectEqual(types.SettingsTab.remote, app.settings_tab);
    app.onDpad(.right);
    try std.testing.expectEqual(types.SettingsRowId.phone_pairing, app.focusedSettingsRow());
    drainCmds(&app);

    app.onDpad(.select);
    try std.testing.expect(app.pairing.open);
    try std.testing.expect(app.pairing.loading);
    try std.testing.expectEqual(types.FocusZone.pairing_modal, app.focus_zone);
    try expectCmd(&app, "{\"cmd\":\"fetch_pairing\"}");

    // Back returns focus to Remote & Brain row 0.
    app.onDpad(.back);
    try std.testing.expect(!app.pairing.open);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 0), app.settings_idx);

    // Brain address opens the shell's address dialog; Reconnect & Refresh emit dedicated commands.
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.brain_address, app.focusedSettingsRow());
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"edit_brain_url\"}");
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"reconnect_brain\"}");
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"refresh_home\"}");

    // System category: APPEARANCE (Default felt + Adaptive color), LIBRARY (Wrestling), THIS TV, MAINTENANCE.
    app.onDpad(.back);
    app.onDpad(.down); // System
    try std.testing.expectEqual(types.SettingsTab.system, app.settings_tab);
    app.onDpad(.right);
    try std.testing.expectEqual(types.SettingsRowId.default_felt, app.focusedSettingsRow());
    try std.testing.expectEqual(dye.DyeId.oxblood, app.default_felt_dye);
    app.onDpad(.select); // oxblood -> bottle
    try std.testing.expectEqual(dye.DyeId.bottle, app.default_felt_dye);
    try std.testing.expectEqual(dye.DyeId.bottle, app.activeUiDyeId());
    try expectCmd(&app, "\"default_felt\":\"bottle\"");
    // Column 3 Swatch Book option ladder: Right -> Down -> Left
    app.onDpad(.right);
    try std.testing.expectEqual(types.FocusZone.settings_options, app.focus_zone);
    app.onDpad(.down); // bottle -> ochre
    try std.testing.expectEqual(dye.DyeId.ochre, app.default_felt_dye);
    try expectCmd(&app, "\"default_felt\":\"ochre\"");
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Adaptive color toggle: defaults Off (locks dye resolution to default_felt_dye).
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.adaptive_color, app.focusedSettingsRow());
    try std.testing.expect(!app.adaptive_color);
    // Chromatic emerald poster resolves to default_felt_dye (ochre) while adaptive color is off.
    try std.testing.expectEqual(dye.DyeId.ochre, app.resolveDyeForRgb(.{ 40, 152, 92 }));
    // Turning adaptive color on enables film-adaptive quantization.
    app.onDpad(.select);
    try std.testing.expect(app.adaptive_color);
    try expectCmd(&app, "\"adaptive_color\":true");
    try std.testing.expectEqual(dye.DyeId.bottle, app.resolveDyeForRgb(.{ 40, 152, 92 }));
    // Neutral posters still fall back to default_felt_dye (ochre).
    try std.testing.expectEqual(dye.DyeId.ochre, app.resolveDyeForRgb(.{ 120, 120, 120 }));
    // Turning adaptive color back off restores default_felt_dye lock.
    app.onDpad(.select);
    try std.testing.expect(!app.adaptive_color);
    try expectCmd(&app, "\"adaptive_color\":false");
    try std.testing.expectEqual(dye.DyeId.ochre, app.resolveDyeForRgb(.{ 40, 152, 92 }));
    // Turn back on before reset to verify resetAllSettings restores adaptive_color to Off.
    app.onDpad(.select);
    try std.testing.expect(app.adaptive_color);
    drainCmds(&app);

    // APPEARANCE: Poster size defaults to Regular (6 per row) and cycles to Compact (8 per row).
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.poster_size, app.focusedSettingsRow());
    try std.testing.expectEqual(types.PosterSize.regular, app.poster_size);
    app.onDpad(.select);
    try std.testing.expectEqual(types.PosterSize.compact, app.poster_size);
    try expectCmd(&app, "\"poster_size\":\"compact\"");
    drainCmds(&app);

    // LIBRARY: Hide watched is a per-TV playback setting (left on to verify reset clears it).
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.hide_watched, app.focusedSettingsRow());
    try std.testing.expect(!app.hide_watched);
    app.onDpad(.select);
    try std.testing.expect(app.hide_watched);
    try expectCmd(&app, "\"hide_watched\":true");
    drainCmds(&app);

    // LIBRARY: Blur unwatched episodes toggles spoiler blur (left on to verify reset clears it).
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.blur_unwatched, app.focusedSettingsRow());
    try std.testing.expect(!app.blur_unwatched_episodes);
    app.onDpad(.select);
    try std.testing.expect(app.blur_unwatched_episodes);
    try expectCmd(&app, "\"blur_unwatched_episodes\":true");
    drainCmds(&app);

    // LIBRARY: the household Wrestling opt-in toggles and asks the shell to store it.
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.wrestling_section, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expect(app.wrestling_enabled);
    try expectCmd(&app, "{\"cmd\":\"set_wrestling_enabled\",\"enabled\":true}");
    app.onDpad(.select);
    try std.testing.expect(!app.wrestling_enabled);
    try expectCmd(&app, "{\"cmd\":\"set_wrestling_enabled\",\"enabled\":false}");

    // THIS TV read-only rows.
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.device_codecs, app.focusedSettingsRow());
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.service_status, app.focusedSettingsRow());
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.about_velvet, app.focusedSettingsRow());

    app.onDpad(.down); // clear_cache
    try std.testing.expectEqual(types.SettingsRowId.clear_cache, app.focusedSettingsRow());
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"clear_cache\"}");

    app.onDpad(.down); // reset_settings
    try std.testing.expectEqual(types.SettingsRowId.reset_settings, app.focusedSettingsRow());
    app.onDpad(.select); // arm
    try std.testing.expect(app.settings_reset_armed);
    try std.testing.expectEqual(@as(?[]u8, null), app.popCommand());
    app.onDpad(.up); // moving away disarms
    try std.testing.expect(!app.settings_reset_armed);
    app.onDpad(.down);
    app.onDpad(.select); // arm again
    app.onDpad(.select); // confirm reset
    try std.testing.expect(!app.settings_reset_armed);
    try std.testing.expect(!app.volume_leveling_enabled);
    try std.testing.expect(!app.match_frame_rate);
    try std.testing.expectEqual(0, app.audio_delay_ms);
    try std.testing.expect(!app.reduced_motion);
    try std.testing.expectEqual(dye.DyeId.oxblood, app.default_felt_dye);
    try std.testing.expect(!app.adaptive_color);
    try std.testing.expectEqual(types.PosterSize.regular, app.poster_size);
    try std.testing.expect(!app.hide_watched);
    try std.testing.expect(!app.blur_unwatched_episodes);
    try std.testing.expect(!app.instant_trailer_enabled);
    try std.testing.expect(app.trailer_sound_enabled);
    try std.testing.expect(app.auto_play_next_enabled);
    try std.testing.expectEqual(types.SeekStep.s15, app.seek_step);
    try expectCmd(&app, "{\"cmd\":\"reset_settings\"}");
    drainCmds(&app);
}

test "pairing modal parses payload, builds QR URL, refreshes, handles errors and auto-closes" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    app.openPairingModal();
    drainCmds(&app);

    const payload =
        \\{"brain_name":"Theater Brain","lan_url":"http://192.168.1.50:7420","tailscale_url":"http://theater.ts.net:7420","pair_code":"482913","remote_url":"http://192.168.1.50:7420/remote"}
    ;
    try app.setPairingJson(payload);
    try std.testing.expect(!app.pairing.loading);
    try std.testing.expect(!app.pairing.load_failed);
    const info = app.pairing.info orelse return error.TestUnexpectedResult;
    try std.testing.expectEqualStrings("Theater Brain", info.brain_name);
    try std.testing.expectEqualStrings("482913", info.pair_code);
    try std.testing.expectEqualStrings("http://theater.ts.net:7420", info.tailscale_url.?);

    var qr_buf: [512]u8 = undefined;
    try std.testing.expectEqualStrings("http://192.168.1.50:7420/remote#pair=482913", app.pairingQrUrl(&qr_buf));

    // Default focus is Action 1 (Close) so accidental OK does not reload; left selects Action 0 (Reload).
    try std.testing.expectEqual(@as(usize, 1), app.pairing.action_idx);
    app.onDpad(.left);
    try std.testing.expectEqual(@as(usize, 0), app.pairing.action_idx);
    app.onDpad(.select);
    try std.testing.expect(app.pairing.loading);
    try expectCmd(&app, "{\"cmd\":\"fetch_pairing\"}");

    // Failed fetch stops spinner, marks load_failed, and preserves prior info.
    try std.testing.expectError(error.UnexpectedEndOfInput, app.setPairingJson(""));
    try std.testing.expect(!app.pairing.loading);
    try std.testing.expect(app.pairing.load_failed);
    try std.testing.expect(app.pairing.info != null);

    // Timeout stops spinning cleanly (AppState.update clamps dt to 0.1s).
    app.onDpad(.select);
    drainCmds(&app);
    var t: usize = 0;
    while (t < 125) : (t += 1) app.update(0.1);
    try std.testing.expect(!app.pairing.loading);
    try std.testing.expect(app.pairing.load_failed);

    // Action 1 is Close; right -> select closes modal.
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.pairing.action_idx);
    app.onDpad(.select);
    try std.testing.expect(!app.pairing.open);

    // Clearing with empty JSON drops cached pairing info.
    try app.setPairingJson("{}");
    try std.testing.expect(app.pairing.info == null);
    try std.testing.expect(!app.pairing.load_failed);

    // Playback auto-closes an open pairing modal.
    app.openPairingModal();
    drainCmds(&app);
    app.setPlaybackState(true, false, 10.0, 100.0, "Movie", "4K");
    try std.testing.expect(!app.pairing.open);
}

test "Settings subtitle controls cycle all options, tuck child rows dynamically, and hydrate via JSON" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Hydrate persisted state silently via legacy setter & unified JSON setter
    app.setSubtitleSettings("cinema", "large", "as_authored");
    try std.testing.expectEqual(types.SubtitleStyle.cinema, app.subtitle_style);
    try std.testing.expectEqual(types.SubtitleSize.large, app.subtitle_size);
    try std.testing.expectEqual(types.StreamStyling.as_authored, app.stream_styling);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    try app.setSettingsJson(
        \\{"audio_output":"hdmi_earc","resolved_audio_output":"hdmi_earc","volume_leveling":true,"audio_lang":"ja","nav_sound":"smoked_glass","seek_step_secs":30,"instant_trailer":true,"auto_play_next":false,"reduced_motion":true,"sub_default":"forced_only","sub_lang":"en","sub_style":"glass","sub_color":"gold","sub_opacity":"solid","sub_size":"default","sub_position":"raised","sub_stream_styling":"velvet","sub_speaker_sfx":false,"brain_url":"http://192.168.1.50:7420","brain_reachable":true,"brain_socket_open":true,"device_name":"Living Room Fire TV","device_model":"AFTDCT31","app_version":"0.2.0"}
    );
    try std.testing.expectEqual(types.AudioOutputSetting.hdmi_earc, app.audio_output);
    try std.testing.expect(app.volume_leveling_enabled);
    try std.testing.expectEqual(types.AudioLanguagePref.ja, app.audio_lang);
    try std.testing.expectEqual(types.NavSound.smoked_glass, app.nav_sound);
    try std.testing.expectEqual(types.SeekStep.s30, app.seek_step);
    try std.testing.expect(app.instant_trailer_enabled);
    try std.testing.expect(!app.auto_play_next_enabled);
    try std.testing.expect(app.reduced_motion);
    try std.testing.expectEqual(types.SubtitleDefaultMode.forced_only, app.subtitle_default);
    try std.testing.expectEqual(types.SubtitleColor.gold, app.subtitle_color);
    try std.testing.expectEqual(types.SubtitleOpacity.solid, app.subtitle_opacity);
    try std.testing.expectEqual(types.SubtitlePosition.raised, app.subtitle_position);
    try std.testing.expect(!app.speaker_sfx_styling);
    try std.testing.expectEqualStrings("AFTDCT31", app.runtime.deviceModel());
    try std.testing.expectEqualStrings("0.2.0", app.runtime.appVersion());
    drainCmds(&app);

    // Reset back to defaults (Minimal + Crisp White + Velvet) for interactive tab test
    try app.setSettingsJson(
        \\{"reduced_motion":false,"sub_default":"on","sub_lang":"device_default","sub_style":"minimal","sub_color":"white","sub_opacity":"default","sub_size":"default","sub_position":"default","sub_stream_styling":"velvet","sub_speaker_sfx":true}
    );
    drainCmds(&app);

    // Navigate to Settings -> Subtitles category via Left Rail
    app.onDpad(.left);
    for (0..5) |_| app.onDpad(.down);
    app.onDpad(.select);
    app.onDpad(.left); // focus Category Rail (settings_tabs)
    app.onDpad(.down); // Playback
    app.onDpad(.down); // Subtitles
    app.onDpad(.right); // enter Subtitles rows
    try std.testing.expectEqual(types.SettingsTab.subtitles, app.settings_tab);
    drainCmds(&app);

    // With defaults (On + Minimal + White + Velvet), 9 rows are visible (sub_opacity tucked under Glass).
    var rbuf: [state.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    try std.testing.expectEqual(@as(usize, 9), app.settingsRows(&rbuf).len);

    // Row 0: Default subtitles on -> forced_only -> off (tucks Preferred language!) -> on
    try std.testing.expectEqual(types.SettingsRowId.sub_default, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleDefaultMode.forced_only, app.subtitle_default);
    try std.testing.expectEqual(@as(usize, 9), app.settingsRows(&rbuf).len);
    try expectCmd(&app, "\"default_mode\":\"forced_only\"");

    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleDefaultMode.off, app.subtitle_default);
    try std.testing.expectEqual(@as(usize, 8), app.settingsRows(&rbuf).len); // sub_lang tucked!
    try expectCmd(&app, "\"default_mode\":\"off\"");

    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleDefaultMode.on, app.subtitle_default);
    try std.testing.expectEqual(@as(usize, 9), app.settingsRows(&rbuf).len);
    drainCmds(&app);

    // Row 3: Subtitle style minimal -> glass (reveals Plate opacity -> 10 rows!) -> cinema -> high_contrast -> minimal -> glass
    app.onDpad(.down); // sub_lang
    app.onDpad(.down); // sub_translate_foreign
    try std.testing.expectEqual(types.SettingsRowId.sub_translate_foreign, app.focusedSettingsRow());
    app.onDpad(.down); // sub_style
    try std.testing.expectEqual(types.SettingsRowId.sub_style, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleStyle.glass, app.subtitle_style);
    try std.testing.expectEqual(@as(usize, 10), app.settingsRows(&rbuf).len); // sub_opacity shown!
    try expectCmd(&app, "\"style\":\"glass\"");

    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleStyle.cinema, app.subtitle_style);
    try std.testing.expectEqual(@as(usize, 9), app.settingsRows(&rbuf).len); // sub_opacity tucked!
    try expectCmd(&app, "\"style\":\"cinema\"");

    app.onDpad(.right); // enter Column 3 option ladder on Subtitle style
    try std.testing.expectEqual(types.FocusZone.settings_options, app.focus_zone);
    app.onDpad(.down); // cinema -> high_contrast
    try std.testing.expectEqual(types.SubtitleStyle.high_contrast, app.subtitle_style);
    try expectCmd(&app, "\"style\":\"high_contrast\"");
    app.onDpad(.left); // exit back to Subtitle style row
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleStyle.minimal, app.subtitle_style);
    try expectCmd(&app, "\"style\":\"minimal\"");

    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleStyle.glass, app.subtitle_style);
    try std.testing.expectEqual(@as(usize, 10), app.settingsRows(&rbuf).len);
    drainCmds(&app);

    // Row 3 (tucked): Plate opacity; Row 4: Text color; Row 5: Subtitle size; Row 6: Vertical position
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.sub_opacity, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleOpacity.solid, app.subtitle_opacity);
    try expectCmd(&app, "\"opacity\":\"solid\"");

    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.sub_color, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleColor.ivory, app.subtitle_color);
    try expectCmd(&app, "\"color\":\"ivory\"");

    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.sub_size, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitleSize.large, app.subtitle_size);
    try expectCmd(&app, "\"size\":\"large\"");

    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.sub_position, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.SubtitlePosition.raised, app.subtitle_position);
    try expectCmd(&app, "\"position\":\"raised\"");
    try expectCmd(&app, "\"bottom\":936");

    // Row 7: Stream styling velvet -> as_authored (tucks Speaker & SFX styling!)
    app.onDpad(.down);
    try std.testing.expectEqual(types.SettingsRowId.sub_stream_styling, app.focusedSettingsRow());
    app.onDpad(.select);
    try std.testing.expectEqual(types.StreamStyling.as_authored, app.stream_styling);
    try std.testing.expectEqual(@as(usize, 9), app.settingsRows(&rbuf).len); // sub_speaker_sfx tucked!
    try expectCmd(&app, "\"stream_styling\":\"as_authored\"");

    // Left steps from rows to Category Rail; second Left opens the Velvet Drawer
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.settings_tabs, app.focus_zone);
    try std.testing.expect(!app.drawerOpen());
    app.onDpad(.left);
    try std.testing.expect(app.drawerOpen());
}

test "navigation sound defaults to velvet_felt, fires only on real focus moves, and cycles with audition in Settings" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    // Default is Velvet Felt and starts with no pending cue.
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.nav_sound);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());

    // Moving right across tiles queues Velvet Felt once and clears on poll.
    app.onDpad(.right);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());
    // Does not pollute the JSON command queue.
    try std.testing.expectEqual(@as(?[]u8, null), app.popCommand());

    // Hitting the right wall (item 1 is last in SAMPLE_HOME_JSON Continue Watching) stays silent.
    app.onDpad(.right);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());

    // Hydration updates preference silently (no command, no audio cue).
    app.setNavSound("warm_marimba");
    try std.testing.expectEqual(types.NavSound.warm_marimba, app.nav_sound);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());
    try std.testing.expectEqual(@as(?[]u8, null), app.popCommand());

    // Legacy wire aliases map cleanly to their v3 rebranded cues.
    app.setNavSound("curtain_whisper");
    try std.testing.expectEqual(types.NavSound.linen_brush, app.nav_sound);
    app.setNavSound("champagne_pluck");
    try std.testing.expectEqual(types.NavSound.oxblood_kalimba, app.nav_sound);

    // Unknown wire values are ignored cleanly.
    app.setNavSound("bogus_sound");
    try std.testing.expectEqual(types.NavSound.oxblood_kalimba, app.nav_sound);

    // Reset back to default and navigate to Settings row 4 (Navigation sound).
    app.setNavSound("velvet_felt");
    app.onDpad(.left); // grid item 1 -> 0
    _ = app.pollNavSound();
    app.onDpad(.left); // open drawer
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
    for (0..5) |_| app.onDpad(.down);
    _ = app.pollNavSound();
    app.onDpad(.select); // enter Settings (select does not fire a move tick)
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());
    drainCmds(&app);

    for (0..4) |_| app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 4), app.settings_idx);
    try std.testing.expectEqual(types.SettingsRowId.nav_sound, app.focusedSettingsRow());
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());

    // Cycle through all 10 audible sounds + Off via OK: each audible selection persists AND triggers an audition cue.
    const expected = [_]types.NavSound{
        .suede_tap,
        .linen_brush,
        .walnut_detent,
        .projection_click,
        .smoked_glass,
        .warm_marimba,
        .oxblood_kalimba,
        .felt_piano,
        .amber_chime,
        .off,
        .velvet_felt,
    };
    for (expected) |want| {
        app.onDpad(.select);
        try std.testing.expectEqual(want, app.nav_sound);
        var needle_buf: [64]u8 = undefined;
        const needle = std.fmt.bufPrint(&needle_buf, "\"cmd\":\"set_nav_sound\",\"sound\":\"{s}\"", .{want.wire()}) catch unreachable;
        try expectCmd(&app, needle);
        try std.testing.expectEqual(want, app.pollNavSound());
    }

    // Bidirectional audition in Column 3 option ladder (Right -> Down -> Up -> Left).
    app.onDpad(.right);
    try std.testing.expectEqual(types.FocusZone.settings_options, app.focus_zone);
    _ = app.pollNavSound();
    app.onDpad(.down); // velvet_felt -> suede_tap
    try std.testing.expectEqual(types.NavSound.suede_tap, app.nav_sound);
    try expectCmd(&app, "\"cmd\":\"set_nav_sound\",\"sound\":\"suede_tap\"");
    try std.testing.expectEqual(types.NavSound.suede_tap, app.pollNavSound());
    app.onDpad(.up); // suede_tap -> velvet_felt
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.nav_sound);
    try expectCmd(&app, "\"cmd\":\"set_nav_sound\",\"sound\":\"velvet_felt\"");
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
    app.onDpad(.left); // return to list
    _ = app.pollNavSound();

    // Setting Off keeps directional navigation completely silent.
    app.setNavSound("off");
    app.onDpad(.up);
    try std.testing.expectEqual(types.SettingsRowId.audio_delay_ms, app.focusedSettingsRow());
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());

    // Active movie playback suppresses navigation ticks even when a sound is enabled.
    app.setNavSound("velvet_felt");
    app.setPlaybackState(true, false, 30.0, 3600.0, "Movie", "4K");
    drainCmds(&app);
    app.onDpad(.down);
    app.onDpad(.right);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());
}

test "caption_safe_rect emits only on state transitions across OSD, auto-hide, and Source Picker" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    // Steady idle frames emit nothing
    for (0..5) |_| app.update(0.05);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Starting playback wakes OSD -> emits OSD_OPEN safe rect once
    app.setPlaybackState(true, false, 10.0, 3600.0, "Constantine", "4K");
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":196,\"right\":1920,\"bottom\":868,\"osd_visible\":true,\"hidden\":false");
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Steady frames while OSD visible emit zero duplicates
    for (0..10) |_| app.update(0.05);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Auto-hide timer expiring returns to RESTING safe rect once
    for (0..80) |_| app.update(0.05);
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":96,\"right\":1920,\"bottom\":980,\"osd_visible\":false,\"hidden\":false");
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Opening Source Picker emits hidden=true; closing restores OSD open rect
    app.onDpad(.long_select);
    try expectCmd(&app, "\"hidden\":true");
    try expectCmd(&app, "fetch_streams");
    app.onDpad(.back);
    try expectCmd(&app, "\"osd_visible\":true,\"hidden\":false");
}

test "trailer key opens framed Detail cinema trailer stage unmuted and restores caller screen" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    // 1. From content_grid -> Detail with unmuted framed trailer, Back restores Browse.
    app.onDpad(.down); // top_tabs -> content_grid
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    drainCmds(&app);
    app.onDpad(.trailer);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    try std.testing.expect(!app.trailer_muted);
    try expectCmd(&app, "\"cmd\":\"play_trailer\"");
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // 2. From top_tabs -> Detail with unmuted framed trailer, Back restores top_tabs.
    app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    drainCmds(&app);
    app.onDpad(.trailer);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try std.testing.expect(!app.trailer_muted);
    try expectCmd(&app, "\"muted\":false");
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // 3. From Genres category_strip -> Detail, Back restores category_strip.
    while (app.tab != .genres) app.onDpad(.right);
    const genre_feed = try feedJson(alloc, app.pendingFeedKey(), 1, false, 0, 4, "movie");
    defer alloc.free(genre_feed);
    try app.setFeedJson(genre_feed, false);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    drainCmds(&app);
    app.onDpad(.trailer);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);

    // 4. From series_episodes -> Detail, Back returns cleanly to series_episodes.
    app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    while (app.tab != .popular) app.onDpad(.left);
    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"popular","section":"tv","title":"Shows","items":[
        \\  {"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show","overview":"o"}
        \\]}]}
    );
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.select);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    drainCmds(&app);
    app.onDpad(.trailer);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try std.testing.expect(!app.trailer_muted);
    try expectCmd(&app, "\"cmd\":\"play_trailer\"");
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
}

const SAMPLE_QUEUE_JSON =
    \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
    \\ "current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
    \\ "credits_window_secs":300.0,"ended":false,
    \\ "current_still_path":"/sim/still/6","backdrop_path":"/sim/backdrop/glasscoast",
    \\ "seasons":[
    \\  {"season_number":1,"name":"Season 1","overview":"","episode_count":8,"poster_path":null},
    \\  {"season_number":2,"name":"Season 2","overview":"","episode_count":6,"poster_path":null}
    \\ ],
    \\ "loaded_season":1,
    \\ "episodes":[
    \\  {"season":1,"episode":4,"title":"Foghorn","overview":"","runtime_mins":50,"still_path":"/sim/still/4","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":5,"title":"Undertow","overview":"","runtime_mins":49,"still_path":"/sim/still/5","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":6,"title":"What the Water Keeps","overview":"","runtime_mins":51,"still_path":"/sim/still/6","progress":{"percent":45.0,"watched":false}},
    \\  {"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","runtime_mins":53,"still_path":"/sim/still/7","progress":null},
    \\  {"season":1,"episode":8,"title":"High Water Mark","overview":"","runtime_mins":58,"still_path":"/sim/still/8","progress":null}
    \\ ],
    \\ "next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","still_path":"/sim/still/7","runtime_mins":53,"pre_resolved":true}}
;

const SAMPLE_QUEUE_S2_JSON =
    \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
    \\ "current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
    \\ "credits_window_secs":300.0,"ended":false,
    \\ "seasons":[
    \\  {"season_number":1,"name":"Season 1","overview":"","episode_count":8,"poster_path":null},
    \\  {"season_number":2,"name":"Season 2","overview":"","episode_count":6,"poster_path":null}
    \\ ],
    \\ "loaded_season":2,
    \\ "episodes":[
    \\  {"season":2,"episode":1,"title":"New Harbor","overview":"","runtime_mins":50,"still_path":"/sim/still/1","progress":null},
    \\  {"season":2,"episode":2,"title":"Low Shoals","overview":"","runtime_mins":48,"still_path":"/sim/still/2","progress":null}
    \\ ],
    \\ "next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"","still_path":"/sim/still/7","runtime_mins":53,"pre_resolved":true}}
;

const SAMPLE_QUEUE_ENDED_JSON =
    \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
    \\ "current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
    \\ "credits_window_secs":300.0,"ended":true,
    \\ "current_still_path":"/sim/still/6","backdrop_path":"/sim/backdrop/glasscoast",
    \\ "seasons":[
    \\  {"season_number":1,"name":"Season 1","overview":"","episode_count":8,"poster_path":null},
    \\  {"season_number":2,"name":"Season 2","overview":"","episode_count":6,"poster_path":null}
    \\ ],
    \\ "loaded_season":1,
    \\ "episodes":[
    \\  {"season":1,"episode":6,"title":"What the Water Keeps","overview":"","runtime_mins":51,"still_path":"/sim/still/6","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","runtime_mins":53,"still_path":"/sim/still/7","progress":null}
    \\ ],
    \\ "next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","still_path":"/sim/still/7","runtime_mins":53,"pre_resolved":true}}
;

const SAMPLE_QUEUE_FINALE_JSON =
    \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
    \\ "current_season":2,"current_episode":6,"episode_title":"Last Light",
    \\ "credits_window_secs":300.0,"ended":true,
    \\ "current_still_path":"/sim/still/8","backdrop_path":"/sim/backdrop/glasscoast",
    \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":8,"poster_path":null},{"season_number":2,"name":"Season 2","overview":"","episode_count":6,"poster_path":null}],
    \\ "loaded_season":2,
    \\ "episodes":[{"season":2,"episode":6,"title":"Last Light","overview":"","runtime_mins":55,"still_path":"/sim/still/8","progress":{"percent":100.0,"watched":true}}],
    \\ "next_episode":null}
;

test "the focused tray card keeps its highlight in a season longer than the animation slots" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    var json: std.Io.Writer.Allocating = .init(alloc);
    defer json.deinit();
    try json.writer.writeAll(
        \\{"active":true,"series_id":"series:7","show_title":"Show","loaded_season":1,"current_season":1,"current_episode":1,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":26}],"episodes":[
    );
    for (1..27) |episode| {
        if (episode > 1) try json.writer.writeByte(',');
        // Watched cards are dimmed, so a later episode sharing a visible card's slot would show.
        try json.writer.print("{{\"season\":1,\"episode\":{d},\"title\":\"E\",\"progress\":{{\"percent\":{d},\"watched\":{}}}}}", .{
            episode, @as(u8, if (episode > 16) 100 else 0), episode > 16,
        });
    }
    try json.writer.writeAll("]}");
    app.setReducedMotion(true);
    app.setPlaybackState(true, false, 100.0, 3000.0, "Show", "4K");
    try app.setPlaybackQueueJson(json.written());
    app.openEpisodeTray();
    try std.testing.expectEqual(@as(usize, 0), app.episode_tray.episode_idx);

    for (0..26) |idx| {
        try std.testing.expectEqual(idx, app.episode_tray.episode_idx);
        // Every card that can be on screen with this one focused.
        for (idx -| 5..@min(idx + 6, 26)) |ei| {
            const anim = &app.episode_tray.card_anims[state.AppState.trayAnimSlot(ei)];
            const lum: f32 = if (ei == idx) 1.0 else if (ei == 0) 0.88 else if (ei >= 16) 0.58 else 0.78;
            try std.testing.expectEqual(@as(f32, if (ei == idx) 1.0 else 0.0), anim.halo.value);
            try std.testing.expectEqual(@as(f32, if (ei == idx) state.FOCUS_SCALE_LANDSCAPE else 1.0), anim.scale.value);
            try std.testing.expectEqual(lum, anim.luminance.value);
        }
        app.onDpad(.right);
    }
    drainCmds(&app);
}

test "episodic OSD shares 5-pill row, uses 3-step Down ladder to open tray, and retires hint after 2 uses" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    app.setPlaybackState(true, false, 100.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    drainCmds(&app);

    // 5-pill transport row matches movies (play_pause .. stop; no Episodes pill)
    app.onDpad(.down); // scrub -> play_pause
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);
    var steps: usize = 0;
    while (steps < 8) : (steps += 1) app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.stop, app.playback.osd_control);

    // Pressing Down from Tier 1 OSD control row opens Tier 2 Episode Tray
    app.onDpad(.down);
    try std.testing.expect(app.episode_tray.open);
    try std.testing.expectEqual(@as(u8, 1), app.tray_hint_uses);
    try std.testing.expectEqual(types.FocusZone.playback_tray_episodes, app.focus_zone);
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":96,\"right\":1920,\"bottom\":672");
    try expectCmd(&app, "\"cmd\":\"playback_overlay_state\",\"tray_open\":true");

    // Back from tray escapes straight to bare video (OSD stays hidden and control resets to scrub)
    app.onDpad(.back);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    // 3-step Down ladder when OSD is hidden:
    // 1st Down wakes Tier 1 OSD on scrub bar (progress bar)
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.onDpad(.down);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    // 2nd Down steps onto control pills (play_pause)
    app.onDpad(.down);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);

    // 3rd Down opens Tier 2 Episode Tray and retires the onboarding hint (uses == 2)
    app.onDpad(.down);
    try std.testing.expect(app.episode_tray.open);
    try std.testing.expectEqual(@as(u8, 2), app.tray_hint_uses);
    try std.testing.expectEqual(types.FocusZone.playback_tray_episodes, app.focus_zone);

    // Hydrating tray_hint_uses from settings and resetting restores 0
    try app.setSettingsJson("{\"tray_hint_uses\":2}");
    try std.testing.expectEqual(@as(u8, 2), app.tray_hint_uses);
    app.resetAllSettings();
    try std.testing.expectEqual(@as(u8, 0), app.tray_hint_uses);
}

test "peripheral Up Next appears in credits window, guards OK for 0.6s, yields to OSD on Down/Left, and plays on OK" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 1200.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    for (0..90) |_| app.update(0.05); // OSD auto-hides after 4s
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expect(!app.isUpNextVisible());

    // Heartbeat entering credits window (3000 - 2850 = 150s <= 300s) wakes Up Next
    app.setPlaybackState(true, false, 2850.0, 3000.0, "The Glass Coast", "4K");
    for (0..4) |_| app.update(0.05); // 0.20s < 0.60s guard
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);

    // Pressing OK within the 0.6s grace window pauses & wakes Tier 1 OSD instead of skipping
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.playback.paused);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    var saw_playback_toggle = false;
    var saw_play_next = false;
    while (app.popCommand()) |cmd| {
        defer alloc.free(cmd);
        if (std.mem.find(u8, cmd, "\"cmd\":\"playback_toggle\"") != null) saw_playback_toggle = true;
        if (std.mem.find(u8, cmd, "\"cmd\":\"play_next_episode\"") != null) saw_play_next = true;
    }
    try std.testing.expect(saw_playback_toggle);
    try std.testing.expect(!saw_play_next);
    // Unpause and let OSD hide again
    app.onDpad(.play_pause);
    for (0..90) |_| app.update(0.05);
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);

    // Heartbeat ticks while in Up Next never steal focus back to OSD or wake OSD
    app.setPlaybackState(true, false, 2852.0, 3000.0, "The Glass Coast", "4K");
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);
    try std.testing.expect(!app.isOsdVisible());

    // Pressing Down from Up Next yields to Tier 1 OSD on scrub bar (not straight to tray)
    app.onDpad(.down);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expect(!app.isUpNextVisible());

    // Let OSD hide again -> Up Next returns; Left also yields to OSD
    for (0..90) |_| app.update(0.05);
    try std.testing.expect(app.isUpNextVisible());
    app.onDpad(.left);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expect(!app.isUpNextVisible());

    // Let tap-skip commit (0.75s) + OSD auto-hide (4.0s) complete -> Up Next returns; Back dismisses Up Next without stopping playback
    for (0..110) |_| app.update(0.05);
    try std.testing.expect(app.isUpNextVisible());
    drainCmds(&app);
    app.onDpad(.back);
    try std.testing.expect(app.playback.active);
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expect(app.up_next_dismissed);

    // Same episode keeps dismissal; advancing to a new episode resets dismissal automatically
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    try std.testing.expect(app.up_next_dismissed);
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","current_season":1,"current_episode":7,"episode_title":"Lamp Room","credits_window_secs":300.0,"seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":8}],"loaded_season":1,"episodes":[],"next_episode":{"season":1,"episode":8,"title":"High Water Mark","overview":""}}
    );
    try std.testing.expect(!app.up_next_dismissed);
    // Old episode timestamps were zeroed on episode change, so Up Next waits until E7 reaches its own credits window
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    app.setPlaybackState(true, false, 2850.0, 3000.0, "The Glass Coast", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncUpNextVisibility(true);
    for (0..15) |_| app.update(0.05); // 0.75s > 0.60s guard
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":1,\"episode\":8,\"mark_current_watched\":true");
}

test "Episode Tray handles season switching, source picker handoff, Up-to-Tier-1 OSD, and transparent render policy" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 600.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try std.testing.expect(app.transparentPlayback());

    // 3-step Down opens tray anchored on E6 (idx 2 in SAMPLE_QUEUE_JSON)
    app.onDpad(.down); // Tier 1 OSD (scrub)
    try std.testing.expect(!app.episode_tray.open);
    app.onDpad(.down); // Control pills (play_pause)
    try std.testing.expect(!app.episode_tray.open);
    app.onDpad(.down); // Tier 2 Episode Tray
    try std.testing.expect(app.episode_tray.open);
    try std.testing.expectEqual(@as(usize, 2), app.episode_tray.episode_idx);
    app.update(0.25);
    try std.testing.expect(!app.transparentPlayback());

    // Pause while tray is open does NOT force OSD open over tray
    app.onDpad(.play_pause);
    try std.testing.expect(app.playback.paused);
    app.update(0.05);
    try std.testing.expect(!app.isOsdVisible());
    app.onDpad(.play_pause);

    // Select on current episode closes tray straight to video
    app.onDpad(.select);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(!app.isOsdVisible());

    // Reopen via 3-step Down, switch season (Up -> Right emits load_playback_season)
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    drainCmds(&app);
    app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.playback_tray_seasons, app.focus_zone);
    app.onDpad(.right);
    try std.testing.expectEqual(@as(?u16, 2), app.episode_tray.loading_season);
    try expectCmd(&app, "{\"cmd\":\"load_playback_season\",\"media_id\":\"series:77001\",\"season\":2}");

    try app.setPlaybackQueueJson(SAMPLE_QUEUE_S2_JSON);
    try std.testing.expectEqual(@as(?u16, null), app.episode_tray.loading_season);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.playback_tray_episodes, app.focus_zone);

    // Hold OK opens Source Picker for S2E2 and Back returns to tray
    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.long_select);
    try std.testing.expect(app.source_picker.open);
    try expectCmd(&app, "\"hidden\":true");
    try expectCmd(&app, "\"cmd\":\"fetch_streams\",\"media_id\":\"series:77001\",\"season\":2,\"episode\":2");
    app.onDpad(.back);
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expect(app.episode_tray.open);
    try std.testing.expectEqual(types.FocusZone.playback_tray_episodes, app.focus_zone);

    // Select S2E2 emits play_next_episode with mark_current_watched=false
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.episode_tray.open);
    {
        // A tray pick is never a binge commit: it always starts fresh on the shell side.
        const cmd = app.popCommand() orelse return error.ExpectedCommand;
        defer app.allocator.free(cmd);
        try std.testing.expect(std.mem.find(u8, cmd, "\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":2,\"episode\":2,\"mark_current_watched\":false") != null);
        try std.testing.expect(std.mem.find(u8, cmd, "binge") == null);
    }

    // Multi-season tray: Up from seasons strip returns to Tier 1 OSD on play_pause
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    try std.testing.expect(app.episode_tray.open);
    app.onDpad(.up); // episodes -> seasons
    try std.testing.expectEqual(types.FocusZone.playback_tray_seasons, app.focus_zone);
    app.onDpad(.up); // seasons -> Tier 1 OSD
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);

    // Single-season tray: Up directly from episodes returns to Tier 1 OSD on play_pause
    const single_season_queue =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":1,"episode_title":"Pilot","credits_window_secs":75.0,"ended":false,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":2}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":1,"title":"Pilot"},{"season":1,"episode":2,"title":"Second"}]}
    ;
    try app.setPlaybackQueueJson(single_season_queue);
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    try std.testing.expect(app.episode_tray.open);
    app.onDpad(.up);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
}

test "Up from Tier 1 OSD scrub bar dismisses overlay back to video without strobing on repeat" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    // 1. Full round-trip on multi-season episodic show (3-step Down ladder + Up dismiss):
    //    bare video -> Down (scrub) -> Down (play_pause) -> Down (Tier 2 episodes)
    //    -> Up (seasons) -> Up (Tier 1 play_pause) -> Up (Tier 1 scrub) -> Up (bare video)
    app.setPlaybackState(true, false, 600.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    drainCmds(&app);

    app.onDpad(.down); // Tier 1 (scrub)
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    app.onDpad(.down); // Tier 1 (play_pause)
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);
    app.onDpad(.down); // Tier 2 (episodes)
    try std.testing.expect(app.episode_tray.open);
    app.onDpad(.up); // episodes -> seasons
    try std.testing.expectEqual(types.FocusZone.playback_tray_seasons, app.focus_zone);
    app.onDpad(.up); // seasons -> Tier 1 (play_pause)
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);
    app.onDpad(.up); // Tier 1 (play_pause) -> Tier 1 (scrub)
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    // Repeat while holding Up from play_pause stops on scrub instead of overshooting into dismiss.
    app.onDpadRepeat(.up, true);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    drainCmds(&app);
    app.onDpad(.up); // Tier 1 (scrub) -> bare video
    try std.testing.expect(app.playback.active);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expectEqual(@as(f32, 0.0), app.osd_alpha.target);
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.osd_timer);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":96,\"right\":1920,\"bottom\":980,\"osd_visible\":false,\"hidden\":false");

    // Held repeat after Up-dismiss stays on bare video (never strobes OSD or overshoots into rail).
    app.onDpadRepeat(.up, true);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expect(!app.playback_rail.open);

    // Immediately pressing Down during the fade tail wakes Tier 1 OSD on scrub (not Tier 2 tray).
    app.onDpad(.down);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    // 2. Bare video -> Up opens Projectionist Rail (not OSD); holding Up does not walk rail rows; Back closes.
    app.onDpad(.up); // scrub -> bare video
    for (0..20) |_| app.update(0.05);
    try std.testing.expect(!app.isOsdVisible());

    app.onDpad(.up); // bare video -> Projectionist Rail (Subtitles)
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expect(!app.isOsdVisible());
    app.onDpadRepeat(.up, true); // latched repeat stays put inside rail
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    app.onDpad(.back); // close rail back to bare video
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expect(app.playback.active);

    // 3. Pending tap-skip commits cleanly when dismissed with Up.
    app.onDpad(.right); // wakes OSD on scrub + queues default +15s tap-skip
    try std.testing.expect(app.playback.skip_active);
    drainCmds(&app);
    app.onDpad(.up);
    try std.testing.expect(!app.playback.skip_active);
    try std.testing.expect(!app.isOsdVisible());
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":615.00,\"relative\":false");

    // 4. Paused playback: Up from scrub resumes full-screen video (matching Back).
    app.setPlaybackState(true, true, 615.0, 3000.0, "The Glass Coast", "4K");
    for (0..20) |_| app.update(0.05);
    try std.testing.expect(app.playback.paused);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    drainCmds(&app);
    app.onDpad(.up);
    try std.testing.expect(app.playback.active);
    try std.testing.expect(!app.playback.paused);
    try std.testing.expect(!app.isOsdVisible());
    try expectCmd(&app, "{\"cmd\":\"playback_play\"}");

    // Immediately pressing Back after Up-dismiss stops playback without waiting out the fade tail.
    drainCmds(&app);
    app.onDpad(.back);
    try expectCmd(&app, "{\"cmd\":\"stop\"}");
    try std.testing.expect(!app.playback.active);
}

test "Post-episode countdown binge carries the ended episode's playback id (the shell drops any other)" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 2990.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson("{\"playback_id\":\"pb-ended\"," ++ SAMPLE_QUEUE_ENDED_JSON[1..]);
    drainCmds(&app);
    app.setPlaybackState(false, false, 3000.0, 3000.0, "", "");
    try std.testing.expect(app.post_episode.countdown_active);
    for (0..200) |_| app.update(0.05);
    try std.testing.expect(app.post_episode.countdown_emitted);
    try std.testing.expect(drainHas(&app, "\"episode\":7,\"mark_current_watched\":true,\"binge\":true,\"playback_id\":\"pb-ended\""));
}

test "Post-Episode Waiting Slate counts down 8s, cancels on input, handles finale, and skips manual stop" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    app.focus_zone = .content_grid;

    app.setPlaybackState(true, false, 2990.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_ENDED_JSON);
    drainCmds(&app);
    app.setPlaybackState(false, false, 3000.0, 3000.0, "", "");
    try std.testing.expect(app.post_episode.active);
    try std.testing.expect(app.post_episode.countdown_active);
    try std.testing.expectEqual(types.FocusZone.post_episode_actions, app.focus_zone);
    try std.testing.expect(app.needsNextFrame());

    // Any directional key cancels countdown without leaving slate
    app.onDpad(.right);
    try std.testing.expect(!app.post_episode.countdown_active);
    try std.testing.expectEqual(state.PostEpisodeAction.episodes, app.post_episode.action);

    // Episodes opens tray over waiting slate and Back returns to slate
    app.onDpad(.select);
    try std.testing.expect(app.episode_tray.open);
    app.onDpad(.back);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expectEqual(types.FocusZone.post_episode_actions, app.focus_zone);

    // Natural countdown expiration auto-fires play_next_episode once
    app.post_episode.countdown_active = true;
    app.post_episode.countdown_secs = 0.25;
    app.post_episode.countdown_emitted = false;
    drainCmds(&app);
    app.update(0.5); // one hitched frame is real elapsed time, not a 0.1 s animation step
    try std.testing.expect(!app.post_episode.countdown_active);
    try std.testing.expect(app.post_episode.countdown_emitted);
    try expectCmd(&app, "\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":1,\"episode\":7,\"mark_current_watched\":true");
    // Extra frames must not emit a duplicate play_next_episode command
    drainCmds(&app);
    for (0..10) |_| app.update(0.05);
    while (app.popCommand()) |cmd| {
        defer alloc.free(cmd);
        try std.testing.expect(std.mem.find(u8, cmd, "play_next_episode") == null);
    }

    // First Back stops countdown; second Back returns to pre-playback browse zone
    app.post_episode.countdown_active = true;
    app.onDpad(.back);
    try std.testing.expect(app.post_episode.active);
    try std.testing.expect(!app.post_episode.countdown_active);
    app.onDpad(.back);
    try std.testing.expect(!app.post_episode.active);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Series finale omits Play Next and countdown
    app.setPlaybackState(true, false, 3000.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_FINALE_JSON);
    app.setPlaybackState(false, false, 3000.0, 3000.0, "", "");
    try std.testing.expect(app.post_episode.active);
    try std.testing.expect(!app.post_episode.has_next);
    try std.testing.expect(!app.post_episode.countdown_active);
    try std.testing.expectEqual(state.PostEpisodeAction.episodes, app.post_episode.action);

    // Manual stop never shows Post-Episode Slate
    app.setPlaybackState(true, false, 100.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    app.onDpad(.down); // play_pause
    app.onDpad(.right); // subtitles
    app.onDpad(.right); // audio
    app.onDpad(.right); // sources
    app.onDpad(.right); // stop pill
    app.onDpad(.select);
    try std.testing.expect(!app.post_episode.active);
}

test "accepting Up Next and advancing to next episode clears popup and zeroes stale episode timestamps" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    // Episode 6 enters credits window -> Up Next becomes visible and focused
    app.setPlaybackState(true, false, 2960.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    app.onDpad(.back); // dismiss OSD
    for (0..30) |_| app.update(0.05); // 1.5s > 0.6s OK guard
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);

    // Accepting Up Next immediately snaps Up Next tween to 0 and emits play_next_episode
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expectEqual(@as(f32, 0.0), app.up_next_tween.progress);
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try expectCmd(&app, "\"cmd\":\"play_next_episode\"");

    // Episode 7 queue arrives BEFORE Episode 7 playback timestamps arrive:
    // stale Episode 6 timestamps (2960/3000) must be zeroed so Up Next does not reappear on Episode 7.
    const ep7_queue =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":7,"episode_title":"Lamp Room",
        \\"credits_window_secs":75.0,"ended":false,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":8}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":7,"title":"Lamp Room"}],
        \\"next_episode":{"season":1,"episode":8,"title":"High Water Mark"}}
    ;
    try app.setPlaybackQueueJson(ep7_queue);
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.pos_secs);
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.dur_secs);
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expectEqual(@as(f32, 0.0), app.up_next_tween.progress);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);

    // Even after the 4s OSD auto-hides during Episode 7, Up Next stays hidden
    for (0..100) |_| app.update(0.05);
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expect(app.transparentPlayback());
}

test "Up Next 8s auto-countdown: confidence-gated for exact MKV chapters vs heuristic tail, yields on input, honors setting" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    const exact_queue =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
        \\"credits_window_secs":90.0,"credits_exact":true,"ended":false,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":8}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":6,"title":"What the Water Keeps"}],
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","runtime_mins":53}}
    ;

    // 1. Exact MKV credits chapter: arms 8s countdown immediately and auto-triggers once at 0s
    app.setPlaybackState(true, false, 2920.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(exact_queue);
    app.onDpad(.back); // dismiss OSD
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 8.0), app.up_next_countdown_secs, 0.001);

    // Playback position heartbeats must not reset the active countdown
    for (0..40) |_| app.update(0.05); // 2.0s elapsed -> 6.0s left
    app.setPlaybackState(true, false, 2922.0, 3000.0, "The Glass Coast", "4K");
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 6.0), app.up_next_countdown_secs, 0.05);
    // A hitched frame still counts its real elapsed time (wall clock, capped at 1 s).
    app.update(0.5);
    try std.testing.expectApproxEqAbs(@as(f32, 5.5), app.up_next_countdown_secs, 0.05);

    drainCmds(&app);
    for (0..122) |_| app.update(0.05); // >5.5s remaining -> hits 0 and fires once
    try std.testing.expect(!app.up_next_countdown_active);
    try std.testing.expect(app.up_next_countdown_emitted);
    try std.testing.expect(!app.isUpNextVisible());
    try expectCmd(&app, "\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":1,\"episode\":7,\"mark_current_watched\":true");
    // Extra frames must not emit a duplicate play_next_episode command
    drainCmds(&app);
    for (0..10) |_| app.update(0.05);
    while (app.popCommand()) |cmd| {
        defer alloc.free(cmd);
        try std.testing.expect(std.mem.find(u8, cmd, "play_next_episode") == null);
    }

    // 2. Heuristic credits (no MKV chapter): manual early in window, arms 8s countdown inside final 18s
    const heuristic_ep7 =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":7,"episode_title":"Lamp Room",
        \\"credits_window_secs":75.0,"credits_exact":false,"ended":false,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":8}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":7,"title":"Lamp Room"}],
        \\"next_episode":{"season":1,"episode":8,"title":"High Water Mark","runtime_mins":58}}
    ;
    try app.setPlaybackQueueJson(heuristic_ep7);
    try std.testing.expect(!app.up_next_countdown_cancelled);
    try std.testing.expect(!app.up_next_countdown_emitted);

    app.setPlaybackState(true, false, 2945.0, 3000.0, "The Glass Coast", "4K"); // 55s left
    app.onDpad(.back); // dismiss OSD
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active); // still manual outside final 18s

    app.setPlaybackState(true, false, 2983.0, 3000.0, "The Glass Coast", "4K"); // 17s left <= 18s
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 8.0), app.up_next_countdown_secs, 0.001);

    // Directional input immediately yields and cancels auto-play without re-arming
    app.onDpad(.down);
    try std.testing.expect(!app.up_next_countdown_active);
    try std.testing.expect(app.up_next_countdown_cancelled);
    for (0..100) |_| app.update(0.05); // OSD auto-hides, Up Next returns manual only
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active);

    // Back dismisses Up Next and keeps Post-Episode Slate manual (no second ambush)
    app.onDpad(.back);
    try std.testing.expect(!app.isUpNextVisible());
    const heuristic_ep7_ended =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":7,"episode_title":"Lamp Room",
        \\"credits_window_secs":75.0,"credits_exact":false,"ended":true,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":8}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":7,"title":"Lamp Room"}],
        \\"next_episode":{"season":1,"episode":8,"title":"High Water Mark","runtime_mins":58}}
    ;
    try app.setPlaybackQueueJson(heuristic_ep7_ended);
    app.setPlaybackState(false, false, 3000.0, 3000.0, "", "");
    try std.testing.expect(app.post_episode.active);
    try std.testing.expect(!app.post_episode.countdown_active);

    // 3. Auto-Play setting Off keeps exact-chapter Up Next strictly manual
    app.auto_play_next_enabled = false;
    try app.setPlaybackQueueJson(exact_queue);
    app.setPlaybackState(true, false, 2920.0, 3000.0, "The Glass Coast", "4K");
    app.onDpad(.back); // dismiss OSD
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active);
}

test "up next: buffering pauses countdown without hiding or resetting, and tolerates boundary jitter" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);

    const exact_playing =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"current_season":1,"current_episode":6,"episode_title":"Kill Denji",
        \\"credits_window_secs":90.0,"credits_exact":true,"buffering":false,"ended":false,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":12}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":6,"title":"Kill Denji"}],
        \\"next_episode":{"season":1,"episode":7,"title":"The Taste of a Kiss","runtime_mins":24}}
    ;
    const exact_buffering =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"current_season":1,"current_episode":6,"episode_title":"Kill Denji",
        \\"credits_window_secs":90.0,"credits_exact":true,"buffering":true,"ended":false,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":12}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":6,"title":"Kill Denji"}],
        \\"next_episode":{"season":1,"episode":7,"title":"The Taste of a Kiss","runtime_mins":24}}
    ;

    // 1. Buffering before Up Next opens delays initial presentation until playback resumes.
    app.setPlaybackState(true, false, 1351.0, 1440.0, "Chainsaw Man", "1080p");
    try app.setPlaybackQueueJson(exact_buffering);
    app.onDpad(.back); // dismiss OSD
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active);

    // Resuming playback opens Up Next and arms the 8s countdown.
    try app.setPlaybackQueueJson(exact_playing);
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 8.0), app.up_next_countdown_secs, 0.001);

    // 2. Repeated play / rebuffer cycles pause progress without resetting, hiding, or flickering Credit Dark.
    for (0..60) |_| app.update(0.05); // 3.0s elapsed -> 5.0s remaining; Credit Dark settled at 1.0
    try std.testing.expectApproxEqAbs(@as(f32, 5.0), app.up_next_countdown_secs, 0.05);
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);
    const visible_before_stall = app.up_next_visible_secs;
    try std.testing.expect(visible_before_stall > state.UP_NEXT_OK_GUARD_SECS);

    // Stall #1 with retrograde timestamp jitter (< 2s before the credits boundary).
    try app.setPlaybackQueueJson(exact_buffering);
    app.setPlaybackState(true, false, 1349.0, 1440.0, "Chainsaw Man", "1080p");
    for (0..100) |_| app.update(0.05); // 5.0s stalled
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 5.0), app.up_next_countdown_secs, 0.05);
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);
    try std.testing.expect(app.up_next_visible_secs >= visible_before_stall);
    try std.testing.expect(!app.up_next_countdown_emitted);

    // Brief 2.0s play burst -> 3.0s remaining.
    try app.setPlaybackQueueJson(exact_playing);
    app.setPlaybackState(true, false, 1353.0, 1440.0, "Chainsaw Man", "1080p");
    for (0..40) |_| app.update(0.05);
    try std.testing.expectApproxEqAbs(@as(f32, 3.0), app.up_next_countdown_secs, 0.05);

    // Stall #2 with transient duration=0 (C.TIME_UNSET during rebuffer) must still hold progress.
    try app.setPlaybackQueueJson(exact_buffering);
    app.setPlaybackState(true, false, 0.0, 0.0, "Chainsaw Man", "1080p");
    for (0..60) |_| app.update(0.05); // 3.0s stalled
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 3.0), app.up_next_countdown_secs, 0.05);

    // Resume playback (state before queue, matching MainActivity.syncPlayback ordering) ->
    // finishes the remaining 3.0s and emits play_next_episode once.
    drainCmds(&app);
    app.setPlaybackState(true, false, 1355.0, 1440.0, "Chainsaw Man", "1080p");
    try app.setPlaybackQueueJson(exact_playing);
    for (0..65) |_| app.update(0.05); // 3.25s elapsed -> expires
    try std.testing.expect(!app.up_next_countdown_active);
    try std.testing.expect(app.up_next_countdown_emitted);
    try expectCmd(&app, "\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":1,\"episode\":7,\"mark_current_watched\":true");

    // 3. Pressing OK during a buffering stall still triggers Play Next immediately.
    const ep7_playing =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"current_season":1,"current_episode":7,"episode_title":"The Taste of a Kiss",
        \\"credits_window_secs":90.0,"credits_exact":true,"buffering":false,"ended":false,
        \\"next_episode":{"season":1,"episode":8,"title":"Gunfire","runtime_mins":24}}
    ;
    const ep7_buffering =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"current_season":1,"current_episode":7,"episode_title":"The Taste of a Kiss",
        \\"credits_window_secs":90.0,"credits_exact":true,"buffering":true,"ended":false,
        \\"next_episode":{"season":1,"episode":8,"title":"Gunfire","runtime_mins":24}}
    ;
    try app.setPlaybackQueueJson(ep7_playing);
    app.setPlaybackState(true, false, 1360.0, 1440.0, "Chainsaw Man", "1080p");
    app.onDpad(.back);
    for (0..20) |_| app.update(0.05); // 1.0s visible (> OK guard)
    try app.setPlaybackQueueJson(ep7_buffering);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":1,\"episode\":8,\"mark_current_watched\":true");

    // 4. A real rewind well before the credits boundary (> 2s hysteresis) closes Up Next and resets countdown.
    const ep8_playing =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"playback_id":"pb-ep8-a","current_season":1,"current_episode":8,"episode_title":"Gunfire",
        \\"credits_window_secs":90.0,"credits_exact":true,"buffering":false,"ended":false,
        \\"next_episode":{"season":1,"episode":9,"title":"From Kyoto","runtime_mins":24}}
    ;
    const ep8_switch_buffering =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"playback_id":"pb-ep8-b","current_season":1,"current_episode":8,"episode_title":"Gunfire",
        \\"credits_window_secs":90.0,"credits_exact":true,"buffering":true,"ended":false,
        \\"next_episode":{"season":1,"episode":9,"title":"From Kyoto","runtime_mins":24}}
    ;
    try app.setPlaybackQueueJson(ep8_playing);
    app.setPlaybackState(true, false, 1360.0, 1440.0, "Chainsaw Man", "1080p");
    app.onDpad(.back);
    for (0..40) |_| app.update(0.05);
    try std.testing.expect(app.up_next_countdown_active);
    app.setPlaybackState(true, false, 1340.0, 1440.0, "Chainsaw Man", "1080p"); // 100s left > 90 + 2
    try std.testing.expect(!app.up_next_tween.open);
    try std.testing.expect(!app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 8.0), app.up_next_countdown_secs, 0.001);

    // 5. Same-episode source switch (!same_pid) with buffering=true must NOT carry over Up Next, countdown, or Credit Dark.
    app.setPlaybackState(true, false, 1360.0, 1440.0, "Chainsaw Man", "1080p");
    for (0..40) |_| app.update(0.05);
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);

    try app.setPlaybackQueueJson(ep8_switch_buffering);
    for (0..20) |_| app.update(0.05);
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 8.0), app.up_next_countdown_secs, 0.001);
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level);

    // 6. Heuristic credits (credits_exact=false): waits for !buffering to arm at 18s and applies 2s exit hysteresis.
    const ep9_playing =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"current_season":1,"current_episode":9,"episode_title":"From Kyoto",
        \\"credits_window_secs":75.0,"credits_exact":false,"buffering":false,"ended":false,
        \\"next_episode":{"season":1,"episode":10,"title":"Bruised & Battered","runtime_mins":24}}
    ;
    const ep9_buffering =
        \\{"active":true,"series_id":"series:77001","show_title":"Chainsaw Man","is_anime":true,
        \\"current_season":1,"current_episode":9,"episode_title":"From Kyoto",
        \\"credits_window_secs":75.0,"credits_exact":false,"buffering":true,"ended":false,
        \\"next_episode":{"season":1,"episode":10,"title":"Bruised & Battered","runtime_mins":24}}
    ;
    try app.setPlaybackQueueJson(ep9_playing);
    app.setPlaybackState(true, false, 1390.0, 1440.0, "Chainsaw Man", "1080p"); // 50s left (manual)
    app.onDpad(.back);
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active);

    // Entering final 18s while buffering keeps card open without arming countdown until unbuffered.
    try app.setPlaybackQueueJson(ep9_buffering);
    app.setPlaybackState(true, false, 1423.0, 1440.0, "Chainsaw Man", "1080p"); // 17s left
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active);

    try app.setPlaybackQueueJson(ep9_playing);
    try std.testing.expect(app.up_next_countdown_active);
    for (0..40) |_| app.update(0.05); // 2.0s elapsed -> 6.0s left
    // Retrograde jitter to 19.5s remaining (within 18 + 2s hysteresis) holds countdown; 21s resets to manual.
    app.setPlaybackState(true, false, 1420.5, 1440.0, "Chainsaw Man", "1080p");
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 6.0), app.up_next_countdown_secs, 0.05);
    app.setPlaybackState(true, false, 1419.0, 1440.0, "Chainsaw Man", "1080p"); // 21s left > 18 + 2
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expect(!app.up_next_countdown_active);
    try std.testing.expectApproxEqAbs(@as(f32, 8.0), app.up_next_countdown_secs, 0.001);
}

test "source picker: unsolicited play_media fallback replaces stale title, target, and play_stream context" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    drainCmds(&app);

    // 1. Long-press Jujutsu Kaisen S1 E59 -> 0 candidates -> Back.
    app.openSourcePicker("anime:95479", "Jujutsu Kaisen · S1 E59", 1, 59);
    try expectCmd(&app, "\"request_id\":1");
    try app.setStreamsJson(
        \\{"media_id":"anime:95479","title":"Jujutsu Kaisen · S1 E59","season":1,"episode":59,"request_id":1,"unsolicited":false,"elapsed_ms":50,"candidates":[]}
    );
    try std.testing.expectEqualStrings("Jujutsu Kaisen · S1 E59", app.source_picker.title());
    app.onDpad(.back);
    try std.testing.expect(!app.source_picker.open);

    // 2. Single-click Whale Fall -> brain returns candidates with auto_play=null -> unsolicited setStreamsJson.
    try app.setStreamsJson(
        \\{"media_id":"movie:55","title":"Whale Fall","resolve_id":7,"unsolicited":true,"elapsed_ms":88,
        \\ "candidates":[{"id":"wf1","provider":"torrentio","raw_title":"Whale.Fall.2026.2160p.mkv","direct_url":"velvet-stream:wf1","parsed":{"resolution":2160,"codec":"HEVC","hdr":"SDR","audio":"AC3","channels":"5.1"}}]}
    );
    try std.testing.expect(app.source_picker.open);
    try std.testing.expectEqualStrings("Whale Fall", app.source_picker.title());
    try std.testing.expectEqualStrings("movie:55", app.source_picker.mediaId());
    try std.testing.expectEqual(@as(?u16, null), app.source_picker.season);
    try std.testing.expectEqual(@as(?u16, null), app.source_picker.episode);

    // 3. Picking row 0 emits Whale Fall + resolve_id=7 and records Whale Fall in last_play_*.
    drainCmds(&app);
    app.onDpad(.select);
    const cmd = app.popCommand() orelse return error.ExpectedPlayStream;
    defer alloc.free(cmd);
    try std.testing.expect(std.mem.find(u8, cmd, "\"title\":\"Whale Fall\"") != null);
    try std.testing.expect(std.mem.find(u8, cmd, "\"resolve_id\":7") != null);
    try std.testing.expectEqualStrings("movie:55", app.lastPlayMediaId());
    try std.testing.expectEqual(@as(?u16, null), app.last_play_season);
    try std.testing.expectEqual(@as(?u16, null), app.last_play_episode);
}

test "source picker: request_id rejects stale replies, unsolicited bypasses dismissed_pending, close is idempotent" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    drainCmds(&app);

    // Open A (req 1), Back while loading, open B (req 2).
    app.openSourcePicker("movie:1", "Title A", null, null);
    try expectCmd(&app, "\"request_id\":1");
    app.onDpad(.back);
    try std.testing.expect(!app.source_picker.open);

    // An unsolicited play_media fallback right after Back-while-loading must NOT be dropped by dismissed_pending.
    try app.setStreamsJson(
        \\{"media_id":"movie:9","title":"Remote Pick","resolve_id":11,"unsolicited":true,"elapsed_ms":10,"candidates":[{"id":"r1","provider":"p","raw_title":"Remote.mkv"}]}
    );
    try std.testing.expect(app.source_picker.open);
    try std.testing.expectEqualStrings("Remote Pick", app.source_picker.title());

    // Idempotent close closes the open picker; calling it again when closed does not touch focus or screen.
    const return_zone = app.source_picker.return_zone;
    try app.setStreamsJson("{\"close\":true}");
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expectEqual(return_zone, app.focus_zone);
    try app.setStreamsJson("{\"close\":true}");
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expectEqual(return_zone, app.focus_zone);

    // Reopen B (req 2): late reply for req 1 is dropped; reply for req 2 is accepted.
    drainCmds(&app);
    app.openSourcePicker("movie:2", "Title B", null, null);
    try expectCmd(&app, "\"request_id\":2");
    try app.setStreamsJson(
        \\{"media_id":"movie:1","title":"Title A","request_id":1,"unsolicited":false,"elapsed_ms":20,"candidates":[{"id":"a1","provider":"p","raw_title":"A.mkv"}]}
    );
    try std.testing.expect(app.source_picker.loading);
    try std.testing.expectEqualStrings("Title B", app.source_picker.title());
    try std.testing.expect(app.source_picker.response == null);

    try app.setStreamsJson(
        \\{"media_id":"movie:2","title":"Title B","request_id":2,"resolve_id":12,"unsolicited":false,"elapsed_ms":20,"candidates":[{"id":"b1","provider":"p","raw_title":"B.mkv"}]}
    );
    try std.testing.expect(!app.source_picker.loading);
    try std.testing.expectEqualStrings("Title B", app.source_picker.title());
    try std.testing.expectEqual(@as(usize, 1), app.source_picker.response.?.candidates.len);

    // Legacy reply without request_id/title on a closed picker never leaks the previous title.
    app.onDpad(.back);
    try app.setStreamsJson(SAMPLE_STREAMS_JSON);
    try std.testing.expect(app.source_picker.open);
    try std.testing.expectEqualStrings("", app.source_picker.title());
}

test "source picker: OSD Sources without remembered play, idle->playing auto-close, fade retention, parse error" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    drainCmds(&app);

    // 1. Fresh boot phone-remote playback (last_play_media_len == 0): OSD Sources uses playing title, not focused card.
    app.setPlaybackState(true, false, 10, 100, "Playing Show", "4K");
    drainCmds(&app);
    app.onDpad(.long_select);
    try std.testing.expect(app.source_picker.open);
    try std.testing.expectEqualStrings("Playing Show", app.source_picker.title());
    try expectCmd(&app, "\"hidden\":true");
    try expectCmd(&app, "\"request_id\":1");
    try app.setStreamsJson(
        \\{"media_id":"series:1","title":"Playing Show · S3 E5","season":3,"episode":5,"request_id":1,"resolve_id":3,"unsolicited":false,"elapsed_ms":15,"candidates":[{"id":"p1","provider":"p","raw_title":"Show.S03E05.mkv"}]}
    );
    try std.testing.expectEqualStrings("Playing Show · S3 E5", app.source_picker.title());
    try std.testing.expectEqualStrings("series:1", app.source_picker.mediaId());
    try std.testing.expectEqual(@as(?u16, 3), app.source_picker.season);
    try std.testing.expectEqual(@as(?u16, 5), app.source_picker.episode);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try std.testing.expect(!app.source_picker.open);

    // 2. Open loaded browse picker from detail_actions, then playback starts (e.g. phone auto-play):
    // picker closes cleanly and playback_return_zone captures detail_actions.
    app.screen_mode = .detail;
    app.focus_zone = .detail_actions;
    app.openSourcePicker("movie:9001", "Constantine", null, null);
    try app.setStreamsJson(
        \\{"media_id":"movie:9001","title":"Constantine","request_id":2,"resolve_id":4,"unsolicited":false,"elapsed_ms":10,"candidates":[{"id":"c1","provider":"p","raw_title":"Constantine.mkv"}]}
    );
    try std.testing.expect(app.source_picker.open);
    app.setPlaybackState(true, false, 5, 100, "Remote Film", "4K");
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expectEqual(types.FocusZone.detail_actions, app.playback_return_zone);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try std.testing.expectEqual(types.FocusZone.detail_actions, app.focus_zone);

    // 3. Fade-out keeps title & response while overlay_alpha > 0.02, then releases once settled.
    app.openSourcePicker("movie:9001", "Constantine", null, null);
    app.update(0.5);
    try app.setStreamsJson(
        \\{"media_id":"movie:9001","title":"Constantine","request_id":3,"resolve_id":5,"unsolicited":false,"elapsed_ms":10,"candidates":[{"id":"c1","provider":"p","raw_title":"Constantine.mkv"}]}
    );
    app.onDpad(.back);
    app.update(0.05);
    try std.testing.expect(app.source_picker.overlay_alpha.value > 0.02);
    try std.testing.expectEqualStrings("Constantine", app.source_picker.title());
    try std.testing.expect(app.source_picker.response != null);
    for (0..40) |_| app.update(0.05);
    try std.testing.expect(app.source_picker.overlay_alpha.value <= 0.02);
    try std.testing.expectEqualStrings("", app.source_picker.title());
    try std.testing.expect(app.source_picker.response == null);

    // 4. Parse error while loading stops the spinner and sets load_failed instead of hanging.
    app.openSourcePicker("movie:9001", "Constantine", null, null);
    try std.testing.expectError(error.SyntaxError, app.setStreamsJson("{not json"));
    try std.testing.expect(app.source_picker.open);
    try std.testing.expect(!app.source_picker.loading);
    try std.testing.expect(app.source_picker.load_failed);
    app.onDpad(.back);
    try std.testing.expect(!app.source_picker.open);
}

test "SeekStep progressive tap ladder and delta formatting" {
    // 10s base matches Kodi's exact default <seeksteps>
    try std.testing.expectEqual(@as(i32, 0), types.SeekStep.s10.tapDeltaSecs(0));
    try std.testing.expectEqual(@as(i32, 10), types.SeekStep.s10.tapDeltaSecs(1));
    try std.testing.expectEqual(@as(i32, 30), types.SeekStep.s10.tapDeltaSecs(2));
    try std.testing.expectEqual(@as(i32, 60), types.SeekStep.s10.tapDeltaSecs(3));
    try std.testing.expectEqual(@as(i32, 180), types.SeekStep.s10.tapDeltaSecs(4));
    try std.testing.expectEqual(@as(i32, 300), types.SeekStep.s10.tapDeltaSecs(5));
    try std.testing.expectEqual(@as(i32, 600), types.SeekStep.s10.tapDeltaSecs(6));
    try std.testing.expectEqual(@as(i32, 1800), types.SeekStep.s10.tapDeltaSecs(7));
    try std.testing.expectEqual(@as(i32, 3600), types.SeekStep.s10.tapDeltaSecs(8));
    try std.testing.expectEqual(@as(i32, -180), types.SeekStep.s10.tapDeltaSecs(-4));

    // 15s default Velvet base
    try std.testing.expectEqual(@as(i32, 15), types.SeekStep.s15.tapDeltaSecs(1));
    try std.testing.expectEqual(@as(i32, 30), types.SeekStep.s15.tapDeltaSecs(2));
    try std.testing.expectEqual(@as(i32, 60), types.SeekStep.s15.tapDeltaSecs(3));
    try std.testing.expectEqual(@as(i32, 1800), types.SeekStep.s15.tapDeltaSecs(7));
    try std.testing.expectEqual(@as(i32, 5400), types.SeekStep.s15.tapDeltaSecs(9));

    // 30s base omits duplicate 30s rung
    try std.testing.expectEqual(@as(i32, 30), types.SeekStep.s30.tapDeltaSecs(1));
    try std.testing.expectEqual(@as(i32, 60), types.SeekStep.s30.tapDeltaSecs(2));
    try std.testing.expectEqual(@as(i32, 1800), types.SeekStep.s30.tapDeltaSecs(6));

    var buf: [24]u8 = undefined;
    try std.testing.expectEqualStrings("0s", types.SeekStep.formatDelta(0, &buf));
    try std.testing.expectEqualStrings("+15s", types.SeekStep.formatDelta(15, &buf));
    try std.testing.expectEqualStrings("-30s", types.SeekStep.formatDelta(-30, &buf));
    try std.testing.expectEqualStrings("+1m", types.SeekStep.formatDelta(60, &buf));
    try std.testing.expectEqualStrings("-3m", types.SeekStep.formatDelta(-180, &buf));
    try std.testing.expectEqualStrings("+10m", types.SeekStep.formatDelta(600, &buf));
    try std.testing.expectEqualStrings("+30m", types.SeekStep.formatDelta(1800, &buf));
    try std.testing.expectEqualStrings("+1h", types.SeekStep.formatDelta(3600, &buf));
    try std.testing.expectEqualStrings("-1h 30m", types.SeekStep.formatDelta(-5400, &buf));
}

test "Projectionist Rail hydrates live tracks, shifts caption_safe_rect left, and supports bidirectional overshoot recovery" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 120.0, 7200.0, "Constantine", "4K DV · AC-3 5.1");
    // Never hardcoded "English (CC)" before hydration.
    try std.testing.expectEqualStrings("…", app.playback.subtitleLabel());
    try std.testing.expectEqualStrings("…", app.playback.audioLabel());

    const TRACKS_JSON =
        \\{"audio_label":"English · AC-3 5.1","subtitle_label":"English","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":1,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"English","detail":"Full dialogue · Track 1","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":true,"forced":false,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:1","label":"English · Forced","detail":"Signs & Songs · Track 2","format":"ASS","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":true,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:2","label":"English · SDH","detail":"Hearing impaired · Track 3","format":"PGS","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":true,"external":false,"is_bitmap":true},
        \\  {"id":"0:3","label":"Chinese (Simplified)","detail":"Track 4","format":"SRT","lang":"zh","lang_name":"Chinese (Simplified)","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false}
        \\],"audio_tracks":[
        \\  {"id":"1:0","label":"English","codec":"AC-3 5.1","detail":"Optical native · Track 1","lang":"en","selected":true},
        \\  {"id":"1:1","label":"Japanese","codec":"AAC 2.0","detail":"Optical native · Track 2","lang":"ja","selected":false}
        \\]}
    ;
    try app.setPlaybackTracksJson(TRACKS_JSON);
    try std.testing.expectEqualStrings("English", app.playback.subtitleLabel());
    try std.testing.expectEqualStrings("English · AC-3 5.1", app.playback.audioLabel());
    try std.testing.expectEqual(@as(u16, 1), app.playback.unsupported_sub_count);

    // Open Rail from OSD Subtitles pill -> focuses active English track (index 1, after Off) and shifts safe_rect to [48..1280].
    drainCmds(&app);
    app.onDpad(.down); // play_pause
    app.onDpad(.right); // subtitles
    app.onDpad(.select);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 1), app.playback_rail.selected_idx);
    try std.testing.expect(!app.transparentPlayback());
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":48,\"top\":96,\"right\":1280,\"bottom\":980,\"osd_visible\":true,\"hidden\":false");

    // Advance past 4s: Rail never auto-hides!
    for (0..100) |_| app.update(0.05);
    try std.testing.expect(app.playback_rail.open);

    // Overshoot to English · SDH (idx 3), apply live (Rail stays open!), then immediately step UP to Forced (idx 2) and apply!
    drainCmds(&app);
    app.onDpad(.down); // idx 2 (Forced)
    app.onDpad(.down); // idx 3 (SDH)
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"select_subtitle\",\"id\":\"0:2\"}");
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqualStrings("English · SDH", app.playback.subtitleLabel());
    try std.testing.expect(app.playback.active_is_bitmap);

    app.onDpad(.up); // idx 2 (Forced)
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"select_subtitle\",\"id\":\"0:1\"}");
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqualStrings("English · Forced", app.playback.subtitleLabel());

    // Selecting the already-active track closes the Rail and restores full-width caption_safe_rect.
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.playback_rail.open);
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":0,\"top\":96,\"right\":1920,\"bottom\":980,\"osd_visible\":false,\"hidden\":false");

    // Reopen via 3-step OSD path (Down -> scrub, Down -> play_pause, Right -> subtitles, Select), switch to Off (idx 0) -> emits select_subtitle "off" and auto-closes.
    app.onDpad(.down); // wake OSD on scrub
    app.onDpad(.down); // pills (play_pause)
    app.onDpad(.right); // subtitles
    app.onDpad(.select);
    app.onDpad(.up); // idx 1
    app.onDpad(.up); // idx 0 (Off)
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"select_subtitle\",\"id\":\"off\"}");
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expect(app.playback.text_disabled);
    try std.testing.expectEqualStrings("Off", app.playback.subtitleLabel());

    // Reloading tracks frees previous slices without leaking under testing.allocator; zero-English auto-expands & supports online search.
    const CHINESE_ONLY_JSON =
        \\{"audio_label":"English · AC-3 5.1","subtitle_label":"Chinese (Simplified)","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":false,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"Chinese (Simplified)","detail":"Track 1","format":"SRT","lang":"zh","lang_name":"Chinese (Simplified)","preferred":false,"selected":true,"forced":false,"sdh":false,"external":false,"is_bitmap":false}
        \\],"audio_tracks":[]}
    ;
    try app.setPlaybackTracksJson(CHINESE_ONLY_JSON);
    app.openPlaybackRail(.subtitles);
    try std.testing.expect(app.playback_rail.other_langs_expanded);
    // Rows: 0=Off, 1=Chinese (Simplified), 2=Search online subtitles, 3=Switch video source
    app.onDpad(.down); // idx 2 (Search online subtitles)
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"fetch_external_subtitles\"}");
    try std.testing.expectEqual(types.ExternalSubStatus.loading, app.playback.external_status);

    // Tab to Style and cycle Position live -> updates caption_safe_rect bottom immediately!
    app.onDpad(.up); // idx 1
    app.onDpad(.up); // idx 0
    app.onDpad(.up); // tabs
    app.onDpad(.right); // audio
    app.onDpad(.right); // style
    app.onDpad(.down); // style row 0 (Style)
    app.onDpad(.down); // row 1 (Text color)
    app.onDpad(.down); // row 2 (Size)
    app.onDpad(.down); // row 3 (Position: default -> raised=936)
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"set_subtitle_settings\"");
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":48,\"top\":96,\"right\":1280,\"bottom\":936,\"osd_visible\":true,\"hidden\":false");
}

test "playback tray navigation: bare Up opens right rail, bare Down descends scrub -> pills -> tray, and OSD Up/Right never leak into rail" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 600.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    // Let OSD hide so we start on bare video
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try std.testing.expect(!app.isOsdVisible());
    drainCmds(&app);

    // 1. Bare video + Up opens Projectionist Rail directly on Subtitles without waking OSD
    app.onDpad(.up);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqual(types.PlaybackRailTab.subtitles, app.playback_rail.tab);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    try std.testing.expect(!app.isOsdVisible());
    try expectCmd(&app, "\"cmd\":\"caption_safe_rect\",\"left\":48,\"top\":96,\"right\":1280,\"bottom\":980,\"osd_visible\":true,\"hidden\":false");

    // Left from rail closes cleanly to bare video (osd_control = .scrub, OSD hidden)
    app.onDpad(.left);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    // Key repeat on bare Up does not spuriously open the rail
    app.onDpadRepeat(.up, true);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expect(!app.isOsdVisible());

    // 2. Bare video + Down wakes Tier 1 OSD on scrub bar; Right immediately seeks
    app.onDpad(.down);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expect(!app.episode_tray.open);

    app.onDpad(.right);
    try std.testing.expect(app.playback.skip_active);
    try std.testing.expectEqual(@as(i32, 15), app.playback.pendingDeltaSecs(app.seek_step));
    try std.testing.expect(!app.playback_rail.open);

    // Up while OSD is visible on scrub bar dismisses OSD back to bare video (commits pending skip)
    // and NEVER leaks directly into the right rail.
    app.onDpad(.up);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expect(!app.playback.skip_active);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    // Wake OSD (scrub) then 2nd Down steps onto control pills; stepping past Stop NEVER opens the rail.
    app.onDpad(.down); // scrub
    app.onDpad(.down); // play_pause
    try std.testing.expectEqual(types.OsdControl.play_pause, app.playback.osd_control);
    for (0..6) |_| app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.stop, app.playback.osd_control);
    try std.testing.expect(!app.playback_rail.open);

    app.onDpad(.up); // pills -> scrub
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    app.onDpad(.up); // scrub -> dismiss OSD (never opens rail on the dismiss press)
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);

    // Down -> Down to pills, then Audio pill opens the right rail on the Audio tab
    app.onDpad(.down); // scrub
    app.onDpad(.down); // play_pause
    app.onDpad(.right); // subtitles
    app.onDpad(.right); // audio
    app.onDpad(.select);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqual(types.PlaybackRailTab.audio, app.playback_rail.tab);
    app.onDpad(.back);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expect(!app.isOsdVisible());

    // 3. Back from Episode Tray resets osd_control to .scrub so bare-video Right seeks
    app.onDpad(.down); // scrub
    app.onDpad(.down); // pills
    app.onDpad(.down); // episode tray
    try std.testing.expect(app.episode_tray.open);
    app.onDpad(.back);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    app.onDpad(.right);
    try std.testing.expect(app.playback.skip_active);
    try std.testing.expectEqual(@as(i32, 15), app.playback.pendingDeltaSecs(app.seek_step));
    try std.testing.expect(!app.playback_rail.open);

    // 4. Up during credits Up Next dismisses Up Next and opens the right rail directly
    app.playback.clearSkip();
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.setPlaybackState(true, false, 2850.0, 3000.0, "The Glass Coast", "4K");
    for (0..15) |_| app.update(0.05);
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);
    app.onDpad(.up);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
}

test "projectionist rail subtitle style status distinguishes loading, text, bitmap, off, and burned-in/no-tracks" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 90.0, 1440.0, "Frieren", "1080p · AAC 2.0");
    // Before Media3 hydrates tracks: loading (never falsely claim burned-in/no tracks yet).
    try std.testing.expectEqual(state.SubtitleStyleStatus.loading, app.railSubtitleStyleStatus());
    try std.testing.expect(!app.railStyleRowAppliesLive(.style));

    // Hydrated stream with zero selectable tracks (e.g. burned-in anime subtitles).
    const NO_TRACKS_JSON =
        \\{"audio_label":"Japanese · AAC 2.0","subtitle_label":"None","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":false,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[],"audio_tracks":[]}
    ;
    try app.setPlaybackTracksJson(NO_TRACKS_JSON);
    try std.testing.expectEqual(state.SubtitleStyleStatus.no_tracks, app.railSubtitleStyleStatus());
    try std.testing.expectEqualStrings("", app.railActiveSubtitleFormat());
    try std.testing.expect(!app.railStyleRowAppliesLive(.style));
    try std.testing.expect(!app.railStyleRowAppliesLive(.position));

    // Hydrated stream with active PGS bitmap track + selectable ASS text track.
    const MIXED_TRACKS_JSON =
        \\{"audio_label":"Japanese · FLAC 2.0","subtitle_label":"English","text_disabled":false,"active_is_bitmap":true,"unsupported_sub_count":0,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"English #1","detail":"Full dialogue · Track 1","format":"PGS","lang":"en","lang_name":"English","preferred":true,"selected":true,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:1","label":"English #2","detail":"Full dialogue · Track 2","format":"ASS","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false}
        \\],"audio_tracks":[]}
    ;
    try app.setPlaybackTracksJson(MIXED_TRACKS_JSON);
    try std.testing.expectEqual(state.SubtitleStyleStatus.bitmap_limited, app.railSubtitleStyleStatus());
    try std.testing.expectEqualStrings("PGS", app.railActiveSubtitleFormat());
    // On image tracks, only Position and Stream styling (HDR dimming) apply live; plate/size/speaker don't.
    try std.testing.expect(!app.railStyleRowAppliesLive(.style));
    try std.testing.expect(!app.railStyleRowAppliesLive(.opacity));
    try std.testing.expect(!app.railStyleRowAppliesLive(.size));
    try std.testing.expect(!app.railStyleRowAppliesLive(.speaker_sfx));
    try std.testing.expect(app.railStyleRowAppliesLive(.position));
    try std.testing.expect(app.railStyleRowAppliesLive(.stream_styling));

    // Switch live in Rail to the ASS text track -> full live preview unlocks immediately.
    app.openPlaybackRail(.subtitles);
    app.onDpad(.down); // idx 2 (English #2 ASS)
    app.onDpad(.select);
    try std.testing.expectEqual(state.SubtitleStyleStatus.live_text, app.railSubtitleStyleStatus());
    try std.testing.expectEqualStrings("ASS", app.railActiveSubtitleFormat());
    try std.testing.expect(app.railStyleRowAppliesLive(.style));
    try std.testing.expect(app.railStyleRowAppliesLive(.opacity));
    try std.testing.expect(app.railStyleRowAppliesLive(.size));
    try std.testing.expect(app.railStyleRowAppliesLive(.speaker_sfx));

    // Turn subtitles Off -> status flips to subtitles_off (no live preview).
    app.onDpad(.up); // idx 1
    app.onDpad(.up); // idx 0 (Off)
    app.onDpad(.select);
    try std.testing.expectEqual(state.SubtitleStyleStatus.subtitles_off, app.railSubtitleStyleStatus());
    try std.testing.expectEqualStrings("", app.railActiveSubtitleFormat());
    try std.testing.expect(!app.railStyleRowAppliesLive(.style));
    try std.testing.expect(!app.railStyleRowAppliesLive(.position));
}

test "Projectionist Rail Left/Right switches directly between Subtitles, Audio, and Style lists" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 120.0, 7200.0, "Heat", "4K DV · AC-3 5.1");
    const TRACKS_JSON =
        \\{"audio_label":"Japanese · AAC 2.0","subtitle_label":"Spanish","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"English","detail":"Full dialogue · Track 1","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:1","label":"Spanish","detail":"Track 2","format":"SRT","lang":"es","lang_name":"Spanish","preferred":false,"selected":true,"forced":false,"sdh":false,"external":false,"is_bitmap":false}
        \\],"audio_tracks":[
        \\  {"id":"1:0","label":"English","codec":"AC-3 5.1","detail":"Track 1","lang":"en","selected":false},
        \\  {"id":"1:1","label":"Japanese","codec":"AAC 2.0","detail":"Track 2","lang":"ja","selected":true}
        \\]}
    ;
    try app.setPlaybackTracksJson(TRACKS_JSON);

    // Open Rail directly on Audio (like pressing OK on the Audio OSD pill):
    // active Audio track is idx 1 (Japanese).
    app.openPlaybackRail(.audio);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqual(types.PlaybackRailTab.audio, app.playback_rail.tab);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 1), app.playback_rail.selected_idx);

    // Left from Audio list switches straight to Subtitles list, auto-expands Other languages,
    // and focuses the active Spanish track (0=Off, 1=English, 2=Other languages, 3=Spanish).
    app.onDpad(.left);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expectEqual(types.PlaybackRailTab.subtitles, app.playback_rail.tab);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    try std.testing.expect(app.playback_rail.other_langs_expanded);
    try std.testing.expectEqual(@as(usize, 3), app.playback_rail.selected_idx);

    // Right from Subtitles list -> Audio list (active idx 1).
    app.onDpad(.right);
    try std.testing.expectEqual(types.PlaybackRailTab.audio, app.playback_rail.tab);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 1), app.playback_rail.selected_idx);

    // Right from Audio list -> Style list (row 0 = Style).
    app.onDpad(.right);
    try std.testing.expectEqual(types.PlaybackRailTab.style, app.playback_rail.tab);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 0), app.playback_rail.selected_idx);

    // Extra Right at the rightmost Style tab does NOT mutate the focused style row; OK cycles it.
    const initial_style = app.subtitle_style;
    app.onDpad(.right);
    try std.testing.expectEqual(types.PlaybackRailTab.style, app.playback_rail.tab);
    try std.testing.expectEqual(initial_style, app.subtitle_style);
    app.onDpad(.select);
    try std.testing.expectEqual(initial_style.next(), app.subtitle_style);

    // Left steps back Style -> Audio -> Subtitles -> closes the rail from the leftmost tab.
    app.onDpad(.left);
    try std.testing.expectEqual(types.PlaybackRailTab.audio, app.playback_rail.tab);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    app.onDpad(.left);
    try std.testing.expectEqual(types.PlaybackRailTab.subtitles, app.playback_rail.tab);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    app.onDpad(.left);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
}

test "progressive tap-to-skip climbs ladder, recovers overshoot, and commits once after delay" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 600.0, 7200.0, "Heat", "4K");
    drainCmds(&app);

    // 5 rapid taps forward: +15s -> +30s -> +1m -> +3m -> +5m (preview live, no seek yet)
    for (0..5) |_| {
        app.onDpad(.right);
        app.update(0.15);
    }
    try std.testing.expect(app.playback.skip_active);
    try std.testing.expectEqual(@as(i32, 300), app.playback.pendingDeltaSecs(app.seek_step));
    try std.testing.expectApproxEqAbs(@as(f32, 900.0), app.playback.displayPosSecs(app.seek_step), 0.01);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Overshot: tap Left once -> steps back down from +5m to +3m (+180s -> 780s)
    app.onDpad(.left);
    try std.testing.expectEqual(@as(i32, 180), app.playback.pendingDeltaSecs(app.seek_step));
    try std.testing.expectApproxEqAbs(@as(f32, 780.0), app.playback.displayPosSecs(app.seek_step), 0.01);

    // Stale player position tick while pending must not overwrite the live preview
    app.setPlaybackState(true, false, 601.2, 7200.0, "Heat", "4K");
    try std.testing.expectApproxEqAbs(@as(f32, 780.0), app.playback.displayPosSecs(app.seek_step), 0.01);

    // Wait out the 0.75s commit window -> emits ONE single absolute seek to 780.00
    for (0..16) |_| app.update(0.05);
    try std.testing.expect(!app.playback.skip_active);
    try std.testing.expect(app.playback.skip_linger_secs > 0.0);
    try std.testing.expectEqual(@as(i32, 180), app.playback.skip_last_delta_secs);
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":780.00,\"relative\":false");
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // Tapping right then back left to 0 cancels without emitting a seek command
    app.onDpad(.right);
    app.onDpad(.left);
    try std.testing.expectEqual(@as(i32, 0), app.playback.pendingDeltaSecs(app.seek_step));
    for (0..16) |_| app.update(0.05);
    try std.testing.expect(!app.playback.skip_active);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());
}

test "hold-to-scrub preserves continuous seek_step scrubbing without escalating to tap ladder" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 600.0, 7200.0, "Heat", "4K");
    drainCmds(&app);

    // Initial keydown (repeat=false) starts preview at +15s (615s)
    app.onDpadRepeat(.right, false);
    try std.testing.expect(app.playback.skip_active);
    try std.testing.expectApproxEqAbs(@as(f32, 615.0), app.playback.displayPosSecs(app.seek_step), 0.01);

    // Hold repeat engages (repeat=true): converts smoothly into continuous +15s scrub (630s, 645s, 660s)
    app.onDpadRepeat(.right, true);
    try std.testing.expect(!app.playback.skip_active);
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":630.00,\"relative\":false");

    app.onDpadRepeat(.right, true);
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":645.00,\"relative\":false");

    app.onDpadRepeat(.right, true);
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":660.00,\"relative\":false");
}

test "dedicated onSeekInput focuses scrub bar, clamps boundary rungs, and works while paused" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Start paused near the end of a 100s clip
    app.setPlaybackState(true, true, 50.0, 100.0, "Short", "HD");
    app.onDpad(.down); // move focus off scrub onto play_pause pill
    app.onDpad(.right); // stop
    app.onDpad(.right); // audio
    try std.testing.expectEqual(types.OsdControl.audio, app.playback.osd_control);
    drainCmds(&app);

    // Dedicated FF key pulls focus back to scrub and climbs +15s (65), +30s (80), +1m (100 clamped)
    app.onSeekInput(1, false);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    try std.testing.expect(app.needsNextFrame()); // dirty-mode loop stays awake even while paused!
    app.onSeekInput(1, false);
    app.onSeekInput(1, false);
    try std.testing.expectEqual(@as(i32, 60), app.playback.pendingDeltaSecs(app.seek_step));
    try std.testing.expectApproxEqAbs(@as(f32, 100.0), app.playback.displayPosSecs(app.seek_step), 0.01);

    // Extra forward taps past end of video do not stack invisible rungs
    app.onSeekInput(1, false);
    app.onSeekInput(1, false);
    try std.testing.expectEqual(@as(i32, 60), app.playback.pendingDeltaSecs(app.seek_step));

    // One backward tap steps immediately back to +30s (80s)
    app.onSeekInput(-1, false);
    try std.testing.expectEqual(@as(i32, 30), app.playback.pendingDeltaSecs(app.seek_step));
    try std.testing.expectApproxEqAbs(@as(f32, 80.0), app.playback.displayPosSecs(app.seek_step), 0.01);

    // Pressing Back hides OSD and commits the pending seek immediately so it is not dropped
    app.onDpad(.back);
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":80.00,\"relative\":false");
}

test "exiting drawer lands on top tabs across Movies, TV Shows, and Anime (category-first)" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    // Boot with populated Movies Continue Watching starts in the grid.
    try std.testing.expectEqual(types.Section.movies, app.section);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Movies: exiting drawer with Select, Right, or Back lands on top_tabs.
    app.onDpad(.left);
    app.onDpad(.select);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.left);
    app.onDpad(.right);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    app.onDpad(.down);
    app.onDpad(.left);
    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // TV Shows: Select and Right both land on top_tabs.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.tv_shows, app.section);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.left);
    app.onDpad(.right);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Anime: lands on top_tabs.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.anime, app.section);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Saved: lands on top_tabs.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.saved, app.section);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Search -> search_keyboard; Settings -> content_grid.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.search, app.section);
    try std.testing.expectEqual(types.FocusZone.search_keyboard, app.focus_zone);

    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.settings, app.section);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
}

test "empty Continue Watching and empty category grids keep focus on visible controls with sound feedback" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    // Move to Anime where Continue Watching is empty.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.anime, app.section);
    try std.testing.expectEqual(types.FilterTab.continue_watching, app.tab);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 0), app.gridCount());
    _ = app.pollNavSound();
    drainCmds(&app);

    // Down / Select into an empty Continue Watching grid stays anchored on top_tabs and emits no move sound.
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());

    app.onDpad(.select);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());

    // Right moves visibly to Trending and plays the navigation cue.
    app.onDpad(.right);
    try std.testing.expectEqual(types.FilterTab.trending, app.tab);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
    try expectCmd(&app, "\"feed\":\"trending_anime\"");

    // Genres -> Down enters the category strip.
    app.onDpad(.right); // popular
    app.onDpad(.right); // genres
    try std.testing.expectEqual(types.FilterTab.genres, app.tab);
    drainCmds(&app);
    _ = app.pollNavSound();

    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());

    // Pending genre feed: Down/Select stay on category_strip without a bogus move sound.
    try std.testing.expect(app.feedPendingForCurrent());
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());

    // Failed genre feed: Down retries load_feed while keeping focus on category_strip.
    app.onFeedFailed();
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try expectCmd(&app, "\"cmd\":\"load_feed\"");

    // Empty genre feed: Down/Select stay on category_strip and emit no move sound.
    const empty_genre = try feedJson(alloc, app.pendingFeedKey(), 1, false, 0, 0, "anime");
    defer alloc.free(empty_genre);
    try app.setFeedJson(empty_genre, false);
    try std.testing.expectEqual(@as(usize, 0), app.gridCount());
    _ = app.pollNavSound();
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqual(types.NavSound.off, app.pollNavSound());
    app.onDpad(.select);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);

    // Switching category and receiving items allows Down to enter the grid.
    app.onDpad(.right);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
    const pop_genre = try feedJson(alloc, app.pendingFeedKey(), 1, false, 1, 2, "anime");
    defer alloc.free(pop_genre);
    try app.setFeedJson(pop_genre, false);
    drainCmds(&app);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
}

test "empty Continue Watching at boot, on background refresh, on goHome, and after playback never strands focus" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Before home arrives, focus starts visibly on top_tabs.
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    const empty_home =
        \\{"brain_name":"b","rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[]}]}
    ;
    const populated_home =
        \\{"brain_name":"b","rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
        \\ {"id":"movie:1","ids":{"tmdb":1},"kind":"movie","title":"One","overview":"","progress":{"position_secs":600,"duration_secs":6000,"percent":10.0,"watched":false}}
        \\]}]}
    ;

    // Empty Continue Watching on initial home keeps focus on top_tabs.
    try app.setHomeJson(empty_home);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // A later background refresh that populates Continue Watching must not steal focus off top_tabs.
    try app.setHomeJson(populated_home);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Enter grid, then a background refresh clears Continue Watching -> focus returns to top_tabs.
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try app.setHomeJson(empty_home);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // goHome() stays on top_tabs when Continue Watching is empty, and lands on content_grid when populated.
    app.onDpad(.home);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try app.setHomeJson(populated_home);
    app.onDpad(.home);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Finishing playback after the last Continue Watching item disappears returns focus to top_tabs.
    app.setPlaybackState(true, false, 100.0, 6000.0, "One", "4K");
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try app.setHomeJson(empty_home);
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Same guard for stopPlayback via double Back, and for Detail / Source Picker exits over an emptied grid.
    try app.setHomeJson(populated_home);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.setPlaybackState(true, false, 100.0, 6000.0, "One", "4K");
    try app.setHomeJson(empty_home);
    app.onDpad(.back); // dismiss OSD
    app.onDpad(.back); // stop playback
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    try app.setHomeJson(populated_home);
    app.onDpad(.down);
    app.onDpad(.long_select); // detail
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try app.setHomeJson(empty_home);
    app.onDpad(.back); // close detail
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
}

test "shared velvet-proto contract goldens parse cleanly" {
    const alloc = std.testing.allocator;
    const home_raw = @embedFile("contract_home");
    var home = try json_parse.parseHomeSnapshot(alloc, home_raw);
    defer home.deinit(alloc);
    try std.testing.expectEqualStrings("Contract Brain", home.brain_name);
    try std.testing.expectEqual(@as(usize, 1), home.rails.len);
    try std.testing.expectEqualStrings("movie:693134", home.rails[0].items[0].id);

    const feed_raw = @embedFile("contract_feed");
    var feed = try json_parse.parseFeedPage(alloc, feed_raw);
    defer feed.deinit(alloc);
    try std.testing.expectEqualStrings("popular_movies", feed.feed);
    try std.testing.expect(feed.has_more);
    try std.testing.expectEqual(@as(usize, 1), feed.items.len);

    const series_raw = @embedFile("contract_series");
    var series_payload = try json_parse.parseSeriesPayload(alloc, series_raw);
    defer series_payload.deinit(alloc);
    const series = switch (series_payload) {
        .detail => |d| d,
        else => return error.TestUnexpectedResult,
    };
    try std.testing.expectEqualStrings("series:105248", series.item.id);
    try std.testing.expectEqual(@as(u16, 1), series.active_season);
    try std.testing.expectEqual(@as(usize, 1), series.episodes.len);
    try std.testing.expect(series.next_up != null);

    const streams_raw = @embedFile("contract_streams");
    var streams = try json_parse.parseStreamResolveResponse(alloc, streams_raw);
    defer streams.deinit(alloc);
    try std.testing.expectEqual(@as(usize, 1), streams.candidates.len);
    try std.testing.expectEqual(types.OpticalAudioBadge.optical_native, streams.candidates[0].optical_badge);

    const pairing_raw = @embedFile("contract_pairing");
    var pairing = try json_parse.parsePairingInfo(alloc, pairing_raw);
    defer pairing.deinit(alloc);
    try std.testing.expectEqualStrings("482913", pairing.pair_code);
}

test "resume prompt: Browse/Continue Watching supports Resume, Start Fresh, Back, and skips non-resumable items" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const home =
        \\{
        \\  "brain_name": "Test",
        \\  "rails": [
        \\    {"id":"continue_watching","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
        \\      {"id":"movie:1","ids":{"tmdb":1},"kind":"movie","title":"In Progress","overview":"","runtime_mins":120,
        \\        "progress":{"position_secs":1846,"duration_secs":7200,"percent":25.6,"watched":false}},
        \\      {"id":"movie:2","ids":{"tmdb":2},"kind":"movie","title":"Barely Started","overview":"","runtime_mins":100,
        \\        "progress":{"position_secs":20,"duration_secs":6000,"percent":0.3,"watched":false}},
        \\      {"id":"movie:3","ids":{"tmdb":3},"kind":"movie","title":"Already Watched","overview":"","runtime_mins":100,
        \\        "progress":{"position_secs":5800,"duration_secs":6000,"percent":96.6,"watched":true}}
        \\    ]}
        \\  ]
        \\}
    ;
    try app.setHomeJson(home);

    // 1. In-progress movie: OK opens The Cue and emits prepare_play; Back cancels and emits cancel_prepare_play without play_media
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(!app.resume_prompt.resolving);
    try std.testing.expectEqual(types.FocusZone.resume_prompt, app.focus_zone);
    try std.testing.expectEqual(state.ResumePromptChoice.resume_play, app.resume_prompt.choice);
    try std.testing.expectEqualStrings("In Progress", app.resume_prompt.title());
    try std.testing.expectEqual(@as(f64, 1846.0), app.resume_prompt.position_secs);
    var saw_prepare = false;
    while (app.popCommand()) |cmd| {
        defer alloc.free(cmd);
        if (std.mem.find(u8, cmd, "{\"cmd\":\"prepare_play\",\"media_id\":\"movie:1\"}") != null) saw_prepare = true;
    }
    try std.testing.expect(saw_prepare);

    app.onDpad(.back);
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    var saw_cancel_prepare = false;
    while (app.popCommand()) |cmd| {
        defer alloc.free(cmd);
        try std.testing.expect(std.mem.find(u8, cmd, "\"cmd\":\"play_media\"") == null);
        if (std.mem.find(u8, cmd, "{\"cmd\":\"cancel_prepare_play\"}") != null) saw_cancel_prepare = true;
    }
    try std.testing.expect(saw_cancel_prepare);

    // 2. Re-open, timeline-true Left -> From Beginning (Up/Down ignored), Rewind/FF work; OK enters resolving & emits start_from_beginning:true
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    app.onDpad(.up);
    app.onDpad(.down);
    try std.testing.expectEqual(state.ResumePromptChoice.resume_play, app.resume_prompt.choice);
    app.onDpad(.left);
    try std.testing.expectEqual(state.ResumePromptChoice.start_fresh, app.resume_prompt.choice);
    app.onSeekInput(1, false); // FF -> Resume
    try std.testing.expectEqual(state.ResumePromptChoice.resume_play, app.resume_prompt.choice);
    app.onSeekInput(-1, false); // Rewind -> From Beginning
    try std.testing.expectEqual(state.ResumePromptChoice.start_fresh, app.resume_prompt.choice);
    drainCmds(&app);
    // Held repeat on Select is ignored so accidental key repeat never confirms
    app.onDpadRepeat(.select, true);
    try std.testing.expect(!app.resume_prompt.resolving);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.resume_prompt.resolving);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"movie:1\",\"start_from_beginning\":true}");
    // Playback starting hands off cleanly and closes The Cue
    app.setPlaybackState(true, false, 1.0, 6000.0, "In Progress", "4K");
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // 3. Re-open via play_pause, confirm default Resume -> emits resume_confirmed:true; Back during resolving cancels cleanly
    app.onDpad(.play_pause);
    try std.testing.expect(app.resume_prompt.open);
    drainCmds(&app);
    app.onDpad(.play_pause);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.resume_prompt.resolving);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"movie:1\",\"resume_confirmed\":true}");
    app.onDpad(.back);
    try std.testing.expect(!app.resume_prompt.open);
    try expectCmd(&app, "{\"cmd\":\"cancel_prepare_play\"}");
    drainCmds(&app);

    // 4. Barely started (<= 30s) skips prompt and plays immediately
    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.resume_prompt.open);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"movie:2\"}");

    // 5. Already watched skips prompt and plays immediately
    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.resume_prompt.open);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"movie:3\"}");
}

test "resume prompt: Series episodes prompt for in-progress episode and skip watched/unwatched" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select); // TV Shows
    app.onDpad(.right); // Trending
    drainCmds(&app);
    const tv_feed = try feedJson(alloc, "trending_tv", 1, false, 105248, 1, "series");
    defer alloc.free(tv_feed);
    try app.setFeedJson(tv_feed, false);
    app.onDpad(.down);
    app.onDpad(.select); // open series
    drainCmds(&app);
    try app.setSeriesJson(SERIES_DETAIL_JSON);
    // pickInitialEpisode selects S2 E2 (40% in progress)
    try std.testing.expectEqual(@as(usize, 1), app.episode_idx);

    // Selecting S2 E2 opens The Cue with canonical episode subtitle and emits prepare_play
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expectEqualStrings("S2 · E2  ·  Ep Two", app.resume_prompt.subtitle());
    app.onDpad(.left); // Timeline-true Left -> From Beginning
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.resume_prompt.resolving);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"series:105248\",\"season\":2,\"episode\":2,\"start_from_beginning\":true}");
    // Shell closes The Cue (e.g. after playback ends or fails) -> focus returns to series_episodes
    try app.setResumePromptJson("{\"close\":true}");
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.series_episodes, app.focus_zone);

    // Moving to unwatched S2 E3 plays directly without prompting
    app.onDpad(.down);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.resume_prompt.open);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"series:105248\",\"season\":2,\"episode\":3}");
}

test "resume prompt: Source Picker uses inline two-stop cue row instead of stacking a second modal" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    // 1. Detail -> Choose Source for in-progress movie:1
    app.onDpad(.long_select);
    drainCmds(&app);
    app.onDpad(.right); // Choose Source
    app.onDpad(.select);
    try std.testing.expect(app.source_picker.open);
    drainCmds(&app);
    try app.setStreamsJson(
        \\{"media_id":"movie:1","title":"Continue Film","request_id":1,"resolve_id":11,"unsolicited":false,"resume_secs":1800.0,"duration_secs":6000.0,"percent":30.0,"elapsed_ms":120,
        \\ "candidates":[{"id":"s-1","provider":"t","raw_title":"Film 4K","direct_url":"https://cdn/a.mkv","size_bytes":1000,"seeders":50,"cached":true,"parsed":{"resolution":2160,"codec":"HEVC","hdr":"DV","audio":"AC3","channels":"5.1"},"score":900,"optical_badge":"optical_native"}]}
    );

    // Inline cue row is active (defaulting to Resume); Left toggles to From Beginning, Right back to Resume
    try std.testing.expect(app.source_picker.hasInlineCue());
    try std.testing.expect(!app.source_picker.start_fresh);
    app.onDpad(.left);
    try std.testing.expect(app.source_picker.start_fresh);
    app.onDpad(.right);
    try std.testing.expect(!app.source_picker.start_fresh);
    app.onDpad(.left);
    try std.testing.expect(app.source_picker.start_fresh);

    // Selecting the source plays immediately with start_from_beginning:true (NO second modal stacked over picker)
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(!app.source_picker.open);
    const cmd = app.popCommand() orelse return error.ExpectedPlayStream;
    defer alloc.free(cmd);
    try std.testing.expect(std.mem.find(u8, cmd, "\"cmd\":\"play_stream\"") != null);
    try std.testing.expect(std.mem.find(u8, cmd, "\"start_from_beginning\":true") != null);
    try std.testing.expect(std.mem.find(u8, cmd, "\"resolve_id\":11") != null);

    // 2. Unsolicited play_media fallback picker hides inline cue and silently closes a resolving Cue
    app.onDpad(.back); // close Detail
    app.onDpad(.select); // open The Cue on movie:1
    app.onDpad(.select); // confirm -> resolving
    try std.testing.expect(app.resume_prompt.open and app.resume_prompt.resolving);
    try app.setStreamsJson(
        \\{"media_id":"movie:1","title":"Continue Film","resolve_id":12,"unsolicited":true,"resume_secs":1800.0,"elapsed_ms":100,
        \\ "candidates":[{"id":"s-2","provider":"t","raw_title":"Film 4K","direct_url":"https://cdn/b.mkv","size_bytes":1000,"seeders":50,"cached":true,"parsed":{"resolution":2160,"codec":"HEVC","hdr":"SDR","audio":"AC3","channels":"5.1"},"score":800,"optical_badge":"optical_native"}]}
    );
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(app.source_picker.open);
    try std.testing.expect(!app.source_picker.hasInlineCue());
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(!app.source_picker.open);
    try expectCmd(&app, "\"cmd\":\"play_stream\"");

    // 3. Switching sources from Playback OSD hides inline cue
    app.setPlaybackState(true, false, 1800.0, 6000.0, "Continue Film", "4K");
    app.onDpad(.down); // play_pause
    app.onDpad(.right); // subtitles
    app.onDpad(.right); // audio
    app.onDpad(.right); // sources
    app.onDpad(.select);
    try std.testing.expect(app.source_picker.open);
    try std.testing.expect(app.source_picker.is_playback_switch);
    try app.setStreamsJson(
        \\{"media_id":"movie:1","title":"Continue Film","request_id":2,"resolve_id":13,"unsolicited":false,"resume_secs":1800.0,"elapsed_ms":90,
        \\ "candidates":[{"id":"s-3","provider":"t","raw_title":"Film 4K Alt","direct_url":"https://cdn/c.mkv","size_bytes":1000,"seeders":50,"cached":true,"parsed":{"resolution":2160,"codec":"HEVC","hdr":"SDR","audio":"AC3","channels":"5.1"},"score":800,"optical_badge":"optical_native"}]}
    );
    try std.testing.expect(!app.source_picker.hasInlineCue());
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(!app.source_picker.open);
    try expectCmd(&app, "\"cmd\":\"play_stream\"");
}

test "resume prompt: Episode Tray slides out for The Cue, restores on Back, and hands off on new episode" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 120.0, 3000.0, "The Salt Line", "4K");
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:77","show_title":"The Salt Line","is_anime":false,
        \\ "current_season":1,"current_episode":7,"episode_title":"Lamp Room","credits_window_secs":75.0,"ended":false,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":2}],
        \\ "loaded_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":6,"title":"What the Water Keeps","overview":"","runtime_mins":51,"progress":{"position_secs":1200,"duration_secs":3060,"percent":39.2,"watched":false}},
        \\   {"season":1,"episode":7,"title":"Lamp Room","overview":"","runtime_mins":53,"progress":null}
        \\ ],
        \\ "next_episode":null}
    );

    // Open Episode Tray -> move left to Ep 6 (in progress) -> OK slides Episode Tray out and opens The Cue
    app.onDpad(.down); // scrub -> play_pause
    app.onDpad(.down); // play_pause -> Episode Tray
    try std.testing.expect(app.episode_tray.open);
    app.onDpad(.left); // focus Ep 6
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expectEqual(types.FocusZone.resume_prompt, app.focus_zone);
    try std.testing.expect(!app.transparentPlayback());

    // Back restores Episode Tray cleanly
    app.onDpad(.back);
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(app.episode_tray.open);
    try std.testing.expectEqual(types.FocusZone.playback_tray_episodes, app.focus_zone);

    // Re-open The Cue on Ep 6: periodic ExoPlayer ticks must NOT hijack focus; FF/Rewind switch stops
    app.onDpad(.select);
    app.setPlaybackState(true, false, 122.0, 3000.0, "The Salt Line", "4K");
    app.onSeekInput(-1, false);
    try std.testing.expectEqual(state.ResumePromptChoice.start_fresh, app.resume_prompt.choice);
    app.onSeekInput(1, false);
    try std.testing.expectEqual(state.ResumePromptChoice.resume_play, app.resume_prompt.choice);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.resume_prompt, app.focus_zone);

    // Confirm Resume -> enters resolving and emits play_next_episode with start_from_beginning:false, resume_confirmed:true
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.resume_prompt.resolving);
    try std.testing.expect(!app.episode_tray.open);
    try expectCmd(&app, "{\"cmd\":\"play_next_episode\",\"media_id\":\"series:77\",\"season\":1,\"episode\":6,\"mark_current_watched\":false,\"start_from_beginning\":false,\"resume_confirmed\":true}");

    // Periodic tick of old Ep 7 does NOT prematurely dismiss resolving Cue
    app.setPlaybackState(true, false, 124.0, 3000.0, "The Salt Line", "4K");
    try std.testing.expect(app.resume_prompt.open and app.resume_prompt.resolving);

    // New Ep 6 queue arrives -> hands off cleanly and closes The Cue
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:77","show_title":"The Salt Line","is_anime":false,
        \\ "current_season":1,"current_episode":6,"episode_title":"What the Water Keeps","credits_window_secs":75.0,"ended":false,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":2}],
        \\ "loaded_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":6,"title":"What the Water Keeps","overview":"","runtime_mins":51,"progress":{"position_secs":1200,"duration_secs":3060,"percent":39.2,"watched":false}},
        \\   {"season":1,"episode":7,"title":"Lamp Room","overview":"","runtime_mins":53,"progress":null}
        \\ ],
        \\ "next_episode":null}
    );
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
}

test "resume prompt: shell setResumePromptJson preserves stream_id and closes idempotently" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    try app.setResumePromptJson(
        \\{"media_id":"movie:99","title":"Remote Film","stream_id":"st-remote-7","position_secs":2400.0,"duration_secs":7200.0,"percent":33.3}
    );
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.resume_prompt, app.focus_zone);

    // Idempotent close
    try app.setResumePromptJson("{\"close\":true}");
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Reopen and confirm From Beginning (Left) -> echoes stream_id back to shell and stays resolving until closed
    try app.setResumePromptJson(
        \\{"media_id":"movie:99","title":"Remote Film","stream_id":"st-remote-7","position_secs":2400.0,"duration_secs":7200.0,"percent":33.3}
    );
    app.onDpad(.left);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open and app.resume_prompt.resolving);
    try expectCmd(&app, "{\"cmd\":\"play_media\",\"media_id\":\"movie:99\",\"stream_id\":\"st-remote-7\",\"start_from_beginning\":true}");
}

test "integration hardening: repeat_latch blocks overshoot on rail Left-close, bare Up, and Up-dismiss during credits" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 600.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackTracksJson(
        \\{"audio_label":"English · 5.1","subtitle_label":"English (SDH)","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"English","detail":"Track 1","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:1","label":"English (SDH)","detail":"Track 2","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":true,"forced":false,"sdh":true,"external":false,"is_bitmap":false}
        \\],"audio_tracks":[
        \\  {"id":"1:0","label":"English","codec":"AC-3 5.1","detail":"Track 1","lang":"en","selected":true}
        \\]}
    );
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);

    // 1. Holding Up on bare video opens rail on active subtitle row (idx 2: Off=0, English=1, SDH=2)
    //    and latched repeats must NOT walk selection upward or into tabs.
    app.onDpad(.up);
    try std.testing.expect(app.playback_rail.open);
    const start_idx = app.playback_rail.selected_idx;
    try std.testing.expect(start_idx >= 1);
    app.onDpadRepeat(.up, true);
    app.onDpadRepeat(.up, true);
    try std.testing.expectEqual(start_idx, app.playback_rail.selected_idx);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);

    // 2. Holding Left past Subtitles closes the rail cleanly and must NOT rewind playback on repeats.
    app.onDpad(.right); // Subtitles -> Audio
    try std.testing.expectEqual(types.PlaybackRailTab.audio, app.playback_rail.tab);
    app.onDpad(.left); // Audio -> Subtitles
    try std.testing.expectEqual(types.PlaybackRailTab.subtitles, app.playback_rail.tab);
    app.onDpadRepeat(.left, true); // closes rail and latches .left
    try std.testing.expect(!app.playback_rail.open);
    app.onDpadRepeat(.left, true); // latched: must NOT start skip/rewind!
    app.onDpadRepeat(.left, true);
    try std.testing.expect(!app.playback.skip_active);
    try std.testing.expect(!app.isOsdVisible());
    // Fresh non-repeat Left still seeks normally.
    app.onDpad(.left);
    try std.testing.expect(app.playback.skip_active);
    app.playback.clearSkip();
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);

    // 3. Up-dismiss from scrub bar during exact credits brings back Up Next countdown,
    //    and latched Up repeats must NOT cancel the countdown or open the rail.
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\ "current_season":1,"current_episode":6,"episode_title":"Tide","credits_window_secs":200.0,"credits_exact":true,"ended":false,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":7}],
        \\ "loaded_season":1,"episodes":[],
        \\ "next_episode":{"season":1,"episode":7,"title":"Finale","overview":"","runtime_mins":50}}
    );
    app.setPlaybackState(true, false, 2860.0, 3000.0, "The Glass Coast", "4K");
    app.onDpad(.down); // wake OSD on scrub
    try std.testing.expect(app.isOsdVisible());
    app.up_next_countdown_cancelled = false;
    app.onDpad(.up); // dismiss OSD and latch .up
    try std.testing.expect(!app.isOsdVisible());
    app.update(0.05);
    try std.testing.expect(app.up_next_countdown_active);
    app.onDpadRepeat(.up, true); // latched: must NOT cancel countdown or open rail!
    try std.testing.expect(app.up_next_countdown_active);
    try std.testing.expect(!app.up_next_countdown_cancelled);
    try std.testing.expect(!app.playback_rail.open);
}

test "integration hardening: EOF after credits countdown dispatch suppresses duplicate Post-Episode Slate countdown" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\ "current_season":1,"current_episode":6,"episode_title":"Tide","credits_window_secs":200.0,"credits_exact":true,"ended":false,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":7}],
        \\ "loaded_season":1,"episodes":[],
        \\ "next_episode":{"season":1,"episode":7,"title":"Finale","overview":"","runtime_mins":50}}
    );
    app.setPlaybackState(true, false, 2860.0, 3000.0, "The Glass Coast", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.update(0.05);
    try std.testing.expect(app.up_next_countdown_active);

    // Expire the 8s credits countdown -> emits play_next_episode once and marks up_next_countdown_emitted.
    drainCmds(&app);
    app.up_next_countdown_secs = 0.05;
    app.update(0.10);
    try std.testing.expect(app.up_next_countdown_emitted);
    try expectCmd(&app, "{\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":1,\"episode\":7,\"mark_current_watched\":true,\"binge\":true");

    // Old episode hits EOF before the next episode starts playing -> Post-Episode Slate must NOT start a second countdown.
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_ENDED_JSON);
    app.setPlaybackState(false, false, 3000.0, 3000.0, "", "");
    try std.testing.expect(app.post_episode.active);
    try std.testing.expect(!app.post_episode.countdown_active);
}

test "integration hardening: Cue from Episode Tray resets osd_control to scrub and phone Cue closes open rail" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 600.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\ "current_season":1,"current_episode":6,"episode_title":"Tide","credits_window_secs":75.0,"ended":false,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":2}],
        \\ "loaded_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":5,"title":"Salt","overview":"","runtime_mins":50,"progress":{"position_secs":1200,"duration_secs":3000,"percent":40.0,"watched":false}},
        \\   {"season":1,"episode":6,"title":"Tide","overview":"","runtime_mins":50,"progress":null}
        \\ ],"next_episode":null}
    );
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);

    // 3-step Down into Episode Tray, select Ep 5 (in-progress) -> opens The Cue and resets osd_control to .scrub
    app.onDpad(.down); // scrub
    app.onDpad(.down); // pills
    app.onDpad(.down); // tray (focuses Ep 6)
    try std.testing.expect(app.episode_tray.open);
    app.onDpad(.left); // Ep 5
    app.onDpad(.select); // opens The Cue
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    // Confirm, then Back while resolving -> bare video with osd_control = .scrub so Right seeks cleanly
    app.onDpad(.select);
    app.onDpad(.back);
    try std.testing.expect(!app.resume_prompt.open);
    app.onDpad(.right);
    try std.testing.expect(app.playback.skip_active);
    app.playback.clearSkip();
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);

    // Phone remote Cue arriving while Projectionist Rail is open closes the rail cleanly
    app.onDpad(.up); // open Projectionist Rail
    try std.testing.expect(app.playback_rail.open);
    try app.setResumePromptJson(
        \\{"media_id":"movie:99","title":"Remote Film","position_secs":900.0,"duration_secs":3600.0,"percent":25.0}
    );
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(!app.playback_rail.open);
    app.onDpad(.back);
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
}

test "integration hardening: Settings option ladder drops back to list if external sync hides focused row" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);

    // Navigate to Settings -> Subtitles -> Glass -> Plate opacity -> open Column 3 option ladder
    app.section = .settings;
    app.settings_tab = .subtitles;
    app.subtitle_style = .glass;
    app.focus_zone = .content_grid;
    var rows_buf: [state.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    const rows = app.settingsRows(&rows_buf);
    var opacity_idx: ?usize = null;
    for (rows, 0..) |r, i| {
        if (r == .sub_opacity) opacity_idx = i;
    }
    try std.testing.expect(opacity_idx != null);
    app.settings_idx = opacity_idx.?;
    app.onDpad(.right); // enters Column 3 option ladder for sub_opacity
    try std.testing.expectEqual(types.FocusZone.settings_options, app.focus_zone);

    // External settings sync switches style to minimal, hiding sub_opacity -> ladder must exit cleanly
    try app.setSettingsJson("{\"sub_style\":\"minimal\"}");
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expect(app.focusedSettingsRow() != .sub_opacity);
}

test "skip segments: parsing truncates to 4, drops invalid, and sorts chronologically" {
    const alloc = std.testing.allocator;
    const raw =
        \\{"active":true,"series_id":"series:42","show_title":"Show","current_season":1,"current_episode":1,"episode_title":"Ep 1",
        \\ "segments":[
        \\   {"kind":"intro","start":90.0,"end":180.0,"exact":true},
        \\   {"kind":"unknown","start":10.0,"end":20.0,"exact":true},
        \\   {"kind":"recap","start":10.0,"end":10.5,"exact":true},
        \\   {"kind":"recap","start":50.0,"end":40.0,"exact":true},
        \\   {"kind":"recap","start":0.0,"end":32.5,"exact":false}
        \\ ],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    var q = try json_parse.parsePlaybackQueuePayload(alloc, raw);
    defer q.deinit(alloc);
    try std.testing.expectEqual(@as(u8, 2), q.segment_count);
    try std.testing.expectEqual(types.SegmentKind.recap, q.segments[0].kind);
    try std.testing.expect(!q.segments[0].exact);
    try std.testing.expectEqual(types.SegmentKind.intro, q.segments[1].kind);
    try std.testing.expect(q.segments[1].exact);
    try std.testing.expect(q.segments_settled);
    try std.testing.expect(q.seekable);
    try std.testing.expect(!q.suppress_auto_skip);
}

test "skip segments: manual pill guard, 3-decimal seek, snap protection, back dismiss & retire guard" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const q_json =
        \\{"active":true,"series_id":"series:77","show_title":"Glass","current_season":1,"current_episode":2,"episode_title":"E2",
        \\ "playback_id":"pb-77-a","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"recap","start":0.0,"end":35.0,"exact":true},{"kind":"intro","start":90.0,"end":180.0,"exact":false}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    app.setPlaybackState(true, false, 95.0, 2400.0, "Glass", "4K");
    try app.setPlaybackQueueJson(q_json);
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncSkipSegmentVisibility(false);
    drainCmds(&app);

    try std.testing.expectEqual(types.FocusZone.playback_skip_segment, app.focus_zone);
    try std.testing.expect(app.seg_pill_tween.open);
    try std.testing.expectEqual(types.SegmentKind.intro, app.seg_pill_kind.?);

    // OK during 0.6s grace guard pauses instead of skipping
    app.update(0.1);
    app.update(0.1);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"playback_overlay_state\"");
    try expectCmd(&app, "\"cmd\":\"playback_toggle\"");
    try std.testing.expect((app.seg_consumed_mask & types.SegmentKind.intro.bit()) == 0);

    // Resume and hide OSD -> pill returns; after 0.7s OK executes 3-decimal seek >= 180.25 + press flash
    app.setPlaybackState(true, false, 96.0, 2400.0, "Glass", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncSkipSegmentVisibility(false);
    for (0..8) |_| app.update(0.1);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":180.250,\"relative\":false,\"playback_id\":\"pb-77-a\"");
    try std.testing.expect(app.seg_press_flash_secs > 0.0);
    try std.testing.expect((app.seg_consumed_mask & types.SegmentKind.intro.bit()) != 0);

    // Snap-back slightly before end (179.7) or unseekable reset to 0 never re-shows consumed intro
    app.setPlaybackState(true, false, 179.7, 2400.0, "Glass", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncSkipSegmentVisibility(false);
    try std.testing.expect(!app.seg_pill_tween.open);

    // Deliberate rewind into intro re-arms manual pill (never auto_fired)
    app.onDpad(.left); // wakes OSD + tap skip -15s -> 164.7s (< 180 - 5)
    for (0..8) |_| app.update(0.1); // commits tap skip
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncSkipSegmentVisibility(false);
    try std.testing.expect(app.seg_pill_tween.open);
    try std.testing.expectEqual(types.FocusZone.playback_skip_segment, app.focus_zone);

    // Pill stays open past the old 8s window, then 16s auto-retire activates 0.6s Back guard so a late Back never stops playback
    for (0..82) |_| app.update(0.1);
    try std.testing.expect(app.seg_pill_tween.open);
    try std.testing.expectEqual(types.FocusZone.playback_skip_segment, app.focus_zone);
    for (0..80) |_| app.update(0.1);
    try std.testing.expect(!app.seg_pill_tween.open);
    try std.testing.expect(app.seg_back_retire_guard_secs > 0.0);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    drainCmds(&app);
    app.onDpad(.back); // swallowed by post-retire guard!
    try std.testing.expect(app.playback.active);

    // Stale playback_id or offer_id is rejected; matching offer_id skips even after 16s TV auto-retire
    try std.testing.expect(!app.triggerRemoteSkipSegment("pb-wrong", "seg:intro:90000:180000"));
    try std.testing.expect(!app.triggerRemoteSkipSegment("pb-77-a", "seg:recap:0:35000"));
    try std.testing.expect(app.triggerRemoteSkipSegment("pb-77-a", "seg:intro:90000:180000"));
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":180.250,\"relative\":false,\"playback_id\":\"pb-77-a\"");

    // Same-episode source switch (new playback_id) resets consumed masks cleanly
    const q_switched =
        \\{"active":true,"series_id":"series:77","show_title":"Glass","current_season":1,"current_episode":2,"episode_title":"E2",
        \\ "playback_id":"pb-77-b","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":90.0,"end":180.0,"exact":false}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    try app.setPlaybackQueueJson(q_switched);
    try std.testing.expectEqual(@as(u8, 0), app.seg_consumed_mask);
}

test "skip segments: auto-skip gates on exact MKV chapters, chains adjacent recap+intro, and offers 5s Undo" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Exact MKV recap (0..30) + exact MKV intro (31..120) -> auto_all chains both into single seek to 120.250
    const q_exact =
        \\{"active":true,"series_id":"series:88","show_title":"Anime","current_season":1,"current_episode":3,"episode_title":"E3",
        \\ "credits_window_secs":90.0,"ended":false,
        \\ "segments":[{"kind":"recap","start":0.0,"end":30.0,"exact":true},{"kind":"intro","start":31.0,"end":120.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    app.skip_segments_mode = .auto_all;
    app.setPlaybackState(true, false, 2.0, 1440.0, "Anime", "1080p");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    drainCmds(&app);
    try app.setPlaybackQueueJson(q_exact);

    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":120.250,\"relative\":false");
    try std.testing.expect(app.seg_undo_active);
    try std.testing.expectEqual(types.SegmentKind.recap, app.seg_undo_kind.?);
    try std.testing.expectEqual(types.FocusZone.playback_skip_segment, app.focus_zone);
    try expectCmd(&app, "\"skip_undo_kind\":\"recap\"");

    // OK after 0.6s guard triggers Undo back to 2.000 and keeps auto_fired set so it never loops
    for (0..8) |_| app.update(0.1);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"seek\",\"secs\":2.000,\"relative\":false");
    try std.testing.expect(!app.seg_undo_active);
    for (0..6) |_| app.update(0.1);
    try std.testing.expect(!app.seg_undo_active);
    try std.testing.expect(!app.seg_pill_tween.open);

    // External DB (exact=false) NEVER auto-skips even in auto_all mode; shows manual pill instead
    const q_db =
        \\{"active":true,"series_id":"series:89","show_title":"Drama","current_season":1,"current_episode":1,"episode_title":"Pilot",
        \\ "credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":60.0,"end":130.0,"exact":false}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    try app.setPlaybackQueueJson(q_db);
    app.setPlaybackState(true, false, 65.0, 2700.0, "Drama", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncSkipSegmentVisibility(false);
    try std.testing.expect(!app.seg_undo_active);
    try std.testing.expect(app.seg_pill_tween.open);

    // PR #37 Resume mid-intro (`suppress_auto_skip:true`) NEVER auto-skips exact chapter, offers manual pill instead
    const q_resumed =
        \\{"active":true,"series_id":"series:90","show_title":"SciFi","current_season":1,"current_episode":2,"episode_title":"E2",
        \\ "credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":60.0,"end":130.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":true}
    ;
    try app.setPlaybackQueueJson(q_resumed);
    app.setPlaybackState(true, false, 70.0, 2700.0, "SciFi", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncSkipSegmentVisibility(false);
    try std.testing.expect(!app.seg_undo_active);
    try std.testing.expect(app.seg_pill_tween.open);

    // Unseekable stream (`seekable:false`) never shows pill or auto-skips
    const q_unseekable =
        \\{"active":true,"series_id":"series:91","show_title":"Raw","current_season":1,"current_episode":1,"episode_title":"E1",
        \\ "credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":60.0,"end":130.0,"exact":true}],
        \\ "segments_settled":true,"seekable":false,"suppress_auto_skip":false}
    ;
    try app.setPlaybackQueueJson(q_unseekable);
    app.setPlaybackState(true, false, 70.0, 2700.0, "Raw", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.syncSkipSegmentVisibility(false);
    try std.testing.expect(!app.seg_pill_tween.open);
    try std.testing.expect(!app.seg_undo_active);
}

test "skip segments: PR #32/#35 D-pad parity (Down -> scrub bar, Up -> rail) and Settings Column 3 ladder" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const q_json =
        \\{"active":true,"series_id":"series:95","show_title":"Coast","current_season":1,"current_episode":1,"episode_title":"E1",
        \\ "credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":40.0,"end":120.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    app.setPlaybackState(true, false, 50.0, 2400.0, "Coast", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try app.setPlaybackQueueJson(q_json);
    try std.testing.expectEqual(types.FocusZone.playback_skip_segment, app.focus_zone);

    // Down wakes Tier 1 OSD on scrub bar (PR #35 3-step ladder) and hides skip pill
    app.onDpad(.down);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    try std.testing.expect(!app.seg_pill_tween.open);

    // Up from scrub bar dismisses OSD (PR #32 intact), restoring Skip pill cleanly
    app.onDpad(.up);
    try std.testing.expect(!app.isOsdVisible());
    try std.testing.expect(app.seg_pill_tween.open);
    try std.testing.expectEqual(types.FocusZone.playback_skip_segment, app.focus_zone);

    // Up while Skip pill is visible on bare video opens Projectionist Rail (PR #35)
    app.onDpad(.up);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expect(!app.seg_pill_tween.open);

    // Settings Column 3 ladder for skip_segments (4 options: ask, auto_intros, auto_all, off)
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    app.section = .settings;
    app.settings_tab = .playback;
    app.focus_zone = .content_grid;
    app.settings_idx = 2; // skip_segments
    try std.testing.expectEqual(types.SettingsRowId.skip_segments, app.focusedSettingsRow());
    app.onDpad(.right);
    try std.testing.expectEqual(types.FocusZone.settings_options, app.focus_zone);
    app.onDpad(.down); // auto_intros
    try std.testing.expectEqual(types.SkipSegmentsMode.auto_intros, app.skip_segments_mode);
    app.onDpad(.down); // auto_all
    try std.testing.expectEqual(types.SkipSegmentsMode.auto_all, app.skip_segments_mode);
    app.onDpad(.down); // off
    try std.testing.expectEqual(types.SkipSegmentsMode.off, app.skip_segments_mode);
    app.resetAllSettings();
    try std.testing.expectEqual(types.SkipSegmentsMode.ask, app.skip_segments_mode);
}

test "skip segments: Undo deadline ticks monotonically under OSD, cancels on external scrub, and retracts failed seeks" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const q_exact =
        \\{"active":true,"series_id":"series:99","show_title":"Beacon","current_season":1,"current_episode":1,"episode_title":"E1",
        \\ "playback_id":"pb-99","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":10.0,"end":90.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    app.skip_segments_mode = .auto_intros;
    app.setPlaybackState(true, false, 12.0, 1440.0, "Beacon", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try app.setPlaybackQueueJson(q_exact);
    try std.testing.expect(app.seg_undo_active);
    try std.testing.expectEqual(@as(u32, 1), app.seg_undo_seq);

    // Remote undo rejects wrong seq and accepts exact undo:intro:1
    try std.testing.expect(!app.triggerRemoteSkipSegment("pb-99", "undo:intro:99"));
    // Open OSD and advance 5.2s: Undo deadline expires monotonically even while OSD hides the badge
    app.onDpad(.down);
    try std.testing.expect(app.isOsdVisible());
    for (0..52) |_| app.update(0.1);
    try std.testing.expect(!app.seg_undo_active);

    // New playback_id re-arms auto-skip; land past intro, then external forward scrub cancels Undo
    const q_exact2 =
        \\{"active":true,"series_id":"series:99","show_title":"Beacon","current_season":1,"current_episode":1,"episode_title":"E1",
        \\ "playback_id":"pb-99-b","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":10.0,"end":90.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.setPlaybackState(true, false, 12.0, 1440.0, "Beacon", "4K");
    try app.setPlaybackQueueJson(q_exact2);
    try std.testing.expect(app.seg_undo_active);
    // Player lands at 90.3s (clears seek_settle), normal progress at 91.5s keeps Undo alive
    app.setPlaybackState(true, false, 90.3, 1440.0, "Beacon", "4K");
    for (0..10) |_| app.update(0.1);
    app.setPlaybackState(true, false, 91.5, 1440.0, "Beacon", "4K");
    try std.testing.expect(app.seg_undo_active);
    // External phone scrub forward to 160s cancels Undo immediately
    app.setPlaybackState(true, false, 160.0, 1440.0, "Beacon", "4K");
    try std.testing.expect(!app.seg_undo_active);

    // Third session: auto-skip seek is ignored (player stays at 13s past settle window) -> retracts Undo & clears consumed mask
    const q_exact3 =
        \\{"active":true,"series_id":"series:99","show_title":"Beacon","current_season":1,"current_episode":1,"episode_title":"E1",
        \\ "playback_id":"pb-99-c","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":10.0,"end":90.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false}
    ;
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.setPlaybackState(true, false, 12.0, 1440.0, "Beacon", "4K");
    try app.setPlaybackQueueJson(q_exact3);
    try std.testing.expect(app.seg_undo_active);
    // Expire seek settle (1.5s) while player stays at 13.5s
    for (0..16) |_| app.update(0.1);
    app.setPlaybackState(true, false, 13.5, 1440.0, "Beacon", "4K");
    try std.testing.expect(!app.seg_undo_active);
    try std.testing.expectEqual(@as(u8, 0), app.seg_consumed_mask & types.SegmentKind.intro.bit());
}

test "RFC3339 parsing and WallClock.formatRelativeDate cover all boundaries and timezones" {
    // Civil epoch checks (1970-01-01 = 0, 2026-11-29T00:00:00Z = 20786 * 86400)
    const nov29_midnight = clock.daysFromCivil(2026, 11, 29) * 86400;
    try std.testing.expectEqual(@as(?i64, 0), json_parse.parseRfc3339Epoch("1970-01-01T00:00:00Z"));
    try std.testing.expectEqual(@as(?i64, nov29_midnight + 12 * 3600 + 34 * 60 + 56), json_parse.parseRfc3339Epoch("2026-11-29T12:34:56Z"));
    try std.testing.expectEqual(@as(?i64, nov29_midnight + 12 * 3600 + 34 * 60 + 56), json_parse.parseRfc3339Epoch("2026-11-29T12:34:56.789123Z"));
    // Positive & negative timezone offsets convert cleanly to UTC epoch
    try std.testing.expectEqual(@as(?i64, nov29_midnight + 10 * 3600), json_parse.parseRfc3339Epoch("2026-11-29T12:00:00+02:00"));
    try std.testing.expectEqual(@as(?i64, nov29_midnight + 20 * 3600), json_parse.parseRfc3339Epoch("2026-11-29T12:00:00-08:00"));
    // Invalid timestamps rejected cleanly
    try std.testing.expectEqual(@as(?i64, null), json_parse.parseRfc3339Epoch(""));
    try std.testing.expectEqual(@as(?i64, null), json_parse.parseRfc3339Epoch("not-a-date"));
    try std.testing.expectEqual(@as(?i64, null), json_parse.parseRfc3339Epoch("2026-13-01T00:00:00Z"));
    try std.testing.expectEqual(@as(?i64, null), json_parse.parseRfc3339Epoch("2026-11-29T12:00:00"));

    // Relative date formatting against Sunday 2026-11-29 UTC
    var clk = clock.WallClock{};
    clk.setFixedDate(20, 42, 2026, 11, 29, 0);
    var buf: [32]u8 = undefined;

    try std.testing.expectEqualStrings("", clk.formatRelativeDate(0, &buf));
    try std.testing.expectEqualStrings("", clk.formatRelativeDate(-100, &buf));
    // Future / same day -> "today"
    try std.testing.expectEqualStrings("today", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-30T05:00:00Z").?, &buf));
    try std.testing.expectEqualStrings("today", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-29T00:05:00Z").?, &buf));
    // 1 day ago -> "yesterday"
    try std.testing.expectEqualStrings("yesterday", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-28T23:59:59Z").?, &buf));
    // 2..6 days ago -> weekday name (2026-11-27 is Friday, 2026-11-23 is Monday)
    try std.testing.expectEqualStrings("Friday", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-27T18:00:00Z").?, &buf));
    try std.testing.expectEqualStrings("Monday", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-23T18:00:00Z").?, &buf));
    // >= 7 days same year -> "Nov 22" / "Nov 12"
    try std.testing.expectEqualStrings("Nov 22", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-22T18:00:00Z").?, &buf));
    try std.testing.expectEqualStrings("Nov 12", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-12T18:00:00Z").?, &buf));
    // Prior year -> "Nov 12, 2024"
    try std.testing.expectEqualStrings("Nov 12, 2024", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2024-11-12T18:00:00Z").?, &buf));

    // Local timezone offset: UTC-8 shifts 2026-11-29T02:00:00Z into local Nov 28 -> "yesterday"
    clk.utc_offset_secs = -8 * 3600;
    try std.testing.expectEqualStrings("yesterday", clk.formatRelativeDate(json_parse.parseRfc3339Epoch("2026-11-29T02:00:00Z").?, &buf));

    // Progress JSON parses last_played into last_played_epoch
    const feed = try json_parse.parseFeedPage(std.testing.allocator,
        \\{"feed":"history_movies","title":"History","section":"movies","page":1,"has_more":false,"items":[
        \\  {"id":"movie:1","kind":"movie","title":"One","overview":"","progress":{"percent":100.0,"watched":true,"last_played":"2026-11-28T21:15:00Z"}}
        \\]}
    );
    defer {
        var f = feed;
        f.deinit(std.testing.allocator);
    }
    try std.testing.expect(feed.items[0].progress != null);
    try std.testing.expectEqual(json_parse.parseRfc3339Epoch("2026-11-28T21:15:00Z"), feed.items[0].progress.?.last_played_epoch);
    try std.testing.expect(feed.items[0].hasHistory());
    try std.testing.expect(feed.items[0].isWatched());
}

test "History tab never flashes warm Trending rails, always refreshes on re-entry and playback end" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    drainCmds(&app);

    // Move to top_tabs and right to History (index 5)
    app.onDpad(.up);
    for (0..4) |_| app.onDpad(.right); // trending, popular, genres, lists
    drainCmds(&app);
    app.onDpad(.right); // history
    try std.testing.expectEqual(types.FilterTab.history, app.tab);
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"history_movies\",\"page\":1,\"append\":false,");

    // CRITICAL: while history_movies is loading, activeRail() MUST be null (never warm Trending/Popular from home!)
    try std.testing.expect(app.activeRail() == null);
    try std.testing.expectEqual(@as(usize, 0), app.gridCount());

    // Deliver history_movies feed
    const hist_movies =
        \\{"feed":"history_movies","title":"History","section":"movies","page":1,"has_more":false,"items":[
        \\  {"id":"movie:1","kind":"movie","title":"Arrival","overview":"","runtime_mins":116,"progress":{"percent":100.0,"watched":true,"last_played":"2026-11-28T20:00:00Z"}}
        \\]}
    ;
    try app.setFeedJson(hist_movies, false);
    try std.testing.expect(app.activeRail() != null);
    try std.testing.expectEqual(@as(usize, 1), app.gridCount());

    // Leave to Lists and return to History while self.feed STILL holds history_movies: MUST re-request!
    app.onDpad(.left); // lists
    drainCmds(&app);
    app.onDpad(.right); // history
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"history_movies\",\"page\":1,\"append\":false,");
    try app.setFeedJson(hist_movies, false);
    drainCmds(&app);

    // Playback start -> end while on History MUST refresh history_movies
    app.setPlaybackState(true, false, 100.0, 6000.0, "Arrival", "4K");
    drainCmds(&app);
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"history_movies\",\"page\":1,\"append\":false,");

    // Switching section to TV Shows while on History requests history_tv and never falls back to home TV rails
    drainCmds(&app);
    app.openDrawer();
    app.onDpad(.down); // TV Shows
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"history_tv\",\"page\":1,\"append\":false,");
    try std.testing.expect(app.activeRail() == null);

    // Switching section to Anime while on History requests history_anime
    app.openDrawer();
    app.onDpad(.down); // Anime
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"history_anime\",\"page\":1,\"append\":false,");
    try std.testing.expect(app.activeRail() == null);
}

test "6-action Detail D-pad navigation isolates full-width Remove row below 2-column playback grid" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Case 1: 5 playback buttons + Remove (in-progress episodic show with trailer) = 6 total actions
    // Grid: [0:play, 1:choose_source], [2:play_from_beginning, 3:episodes], [4:trailer_audio] | Bottom: [5:remove_history]
    var ep_item = types.MediaItem{
        .id = @constCast("series:77001"),
        .ids = .{ .tmdb = 77001 },
        .kind = .series,
        .title = @constCast("The Glass Coast"),
        .overview = @constCast("Overview"),
        .trailer_youtube_key = @constCast("yt1"),
        .progress = .{ .season = 1, .episode = 4, .percent = 45.0, .watched = false },
    };
    app.openDetail(&ep_item);
    drainCmds(&app);

    var abuf: types.DetailActions = undefined;
    const acts = app.detailActions(&abuf);
    try std.testing.expectEqual(@as(usize, 7), acts.len);
    try std.testing.expectEqual(types.DetailAction.toggle_saved, acts[5]);
    try std.testing.expectEqual(types.DetailAction.remove_history, acts[6]);

    // Walk right column: 0 -> 1 -> 3 -> 5 (toggle_saved) -> Right stays 5 -> Down lands on 6 (remove)
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.detail_action_idx);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 3), app.detail_action_idx);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 5), app.detail_action_idx);
    app.onDpad(.right); // MUST NOT jump sideways onto bottom Remove row!
    try std.testing.expectEqual(@as(usize, 5), app.detail_action_idx);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 6), app.detail_action_idx);
    // Left/Right/Down on Remove row are no-ops
    app.onDpad(.left);
    try std.testing.expectEqual(@as(usize, 6), app.detail_action_idx);
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 6), app.detail_action_idx);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 6), app.detail_action_idx);
    // Up returns to last playback row (index 4)
    app.onDpad(.up);
    try std.testing.expectEqual(@as(usize, 4), app.detail_action_idx);
    app.closeDetail();

    // Case 2: 6 playback buttons (3 balanced rows) + Remove (in-progress movie with trailer):
    // Down from right col (3) drops onto toggle_saved (5), then the Remove row (6); Up -> last playback row (4)
    var mov_item = types.MediaItem{
        .id = @constCast("movie:50"),
        .ids = .{ .tmdb = 50 },
        .kind = .movie,
        .title = @constCast("Arrival"),
        .overview = @constCast("Overview"),
        .trailer_youtube_key = @constCast("yt2"),
        .progress = .{ .percent = 30.0, .watched = false },
    };
    app.openDetail(&mov_item);
    drainCmds(&app);
    try std.testing.expectEqual(@as(usize, 7), app.detailActions(&abuf).len);
    app.onDpad(.right); // 1
    app.onDpad(.down); // 3 (trailer_audio)
    app.onDpad(.down); // 5 (toggle_saved)
    try std.testing.expectEqual(@as(usize, 5), app.detail_action_idx);
    app.onDpad(.down); // 6 (remove_history)
    try std.testing.expectEqual(@as(usize, 6), app.detail_action_idx);
    app.onDpad(.up); // returns to last playback row (4)
    try std.testing.expectEqual(@as(usize, 4), app.detail_action_idx);
    app.closeDetail();

    // Case 3: Unwatched movie without progress has NO remove_history action
    var unwatched = types.MediaItem{
        .id = @constCast("movie:51"),
        .kind = .movie,
        .title = @constCast("Unwatched"),
        .overview = @constCast(""),
    };
    app.openDetail(&unwatched);
    const uw_acts = app.detailActions(&abuf);
    try std.testing.expectEqual(@as(usize, 4), uw_acts.len);
    try std.testing.expectEqual(types.DetailAction.mark_watched, uw_acts[2]);
    try std.testing.expectEqual(types.DetailAction.toggle_saved, uw_acts[3]);
    try std.testing.expect(uw_acts[uw_acts.len - 1] != .remove_history);
}

test "Detail remove/undo re-targets action index on in-progress items, handles errors, timeouts, and canonical aliases" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Canonical alias helper checks
    try std.testing.expect(state.mediaIdsMatch("movie:42", "movie:42"));
    try std.testing.expect(!state.mediaIdsMatch("movie:42", "series:42"));
    try std.testing.expect(state.mediaIdsMatch("series:105248", "anime:105248"));
    try std.testing.expect(state.mediaIdsMatch("anime:105248", "series:105248"));

    try app.setHomeJson(MULTI_SECTION_JSON);
    drainCmds(&app);

    // Open Detail on Continue Watching movie:1 (in-progress 40%, has trailer -> 7 actions)
    app.onDpad(.long_select);
    drainCmds(&app);
    var abuf: types.DetailActions = undefined;
    try std.testing.expectEqual(@as(usize, 7), app.detailActions(&abuf).len);

    // Move focus to index 6 (.remove_history)
    app.onDpad(.down); // 2 (play_from_beginning)
    app.onDpad(.down); // 4 (mark_watched)
    app.onDpad(.down); // 6 (remove_history)
    try std.testing.expectEqual(@as(usize, 6), app.detail_action_idx);

    // Select Remove -> .removing + emit remove_history; second OK is ignored while in-flight
    app.onDpad(.select);
    try std.testing.expectEqual(state.DetailHistoryState.removing, app.detail_history_state);
    try expectCmd(&app, "{\"cmd\":\"remove_history\",\"media_id\":\"movie:1\"}");
    app.onDpad(.select);
    try std.testing.expect(app.popCommand() == null);

    // Failure reverts to .idle with .remove_failed and preserves progress
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":false,\"media_id\":\"movie:1\"}");
    try std.testing.expectEqual(state.DetailHistoryState.idle, app.detail_history_state);
    try std.testing.expectEqual(@as(?state.DetailHistoryError, .remove_failed), app.detail_history_error);
    try std.testing.expect(app.detail_item.?.hasResume());

    // Retry Remove -> succeed -> .play_from_beginning disappears (len 6 -> 5), focus re-targets to 4 (.remove_history = Undo!)
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:1\",\"removal_id\":\"rm-42\",\"removed_rows\":1}");
    try std.testing.expectEqual(state.DetailHistoryState.removed, app.detail_history_state);
    try std.testing.expectEqual(@as(?state.DetailHistoryError, null), app.detail_history_error);
    try std.testing.expectEqualStrings("rm-42", app.detailHistoryRemovalId());
    try std.testing.expect(app.detail_item.?.progress == null);
    const after_rm = app.detailActions(&abuf);
    try std.testing.expectEqual(@as(usize, 6), after_rm.len);
    try std.testing.expectEqual(@as(usize, 5), app.detail_action_idx);
    try std.testing.expectEqual(types.DetailAction.remove_history, after_rm[app.detail_action_idx]);
    // movie:1 was also spliced out of Continue Watching rail in self.home
    try std.testing.expectEqual(@as(usize, 0), app.home.?.rails[0].items.len);

    // Press OK to Undo -> .restoring + emit restore_history
    app.onDpad(.select);
    try std.testing.expectEqual(state.DetailHistoryState.restoring, app.detail_history_state);
    try expectCmd(&app, "{\"cmd\":\"restore_history\",\"removal_id\":\"rm-42\",\"media_id\":\"movie:1\"}");

    // Restore failure reverts to .removed with .restore_failed
    try app.setHistoryActionJson("{\"action\":\"restore\",\"ok\":false,\"media_id\":\"movie:1\",\"removal_id\":\"rm-42\"}");
    try std.testing.expectEqual(state.DetailHistoryState.removed, app.detail_history_state);
    try std.testing.expectEqual(@as(?state.DetailHistoryError, .restore_failed), app.detail_history_error);

    // Retry Undo -> succeed with latest_progress: null -> falls back to saved progress, focus re-targets back to 6!
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"restore\",\"ok\":true,\"media_id\":\"movie:1\",\"removal_id\":\"rm-42\",\"restored_rows\":1,\"latest_progress\":null}");
    try std.testing.expectEqual(state.DetailHistoryState.idle, app.detail_history_state);
    try std.testing.expectEqual(@as(?state.DetailHistoryError, null), app.detail_history_error);
    try std.testing.expect(app.detail_item.?.hasResume());
    const after_undo = app.detailActions(&abuf);
    try std.testing.expectEqual(@as(usize, 7), after_undo.len);
    try std.testing.expectEqual(@as(usize, 6), app.detail_action_idx);
    try std.testing.expectEqual(types.DetailAction.remove_history, after_undo[app.detail_action_idx]);

    // Timeout guard for .removing -> .idle + .remove_failed
    app.onDpad(.select);
    drainCmds(&app);
    try std.testing.expectEqual(state.DetailHistoryState.removing, app.detail_history_state);
    try std.testing.expect(app.needsNextFrame());
    for (0..130) |_| app.update(0.1);
    try std.testing.expectEqual(state.DetailHistoryState.idle, app.detail_history_state);
    try std.testing.expectEqual(@as(?state.DetailHistoryError, .remove_failed), app.detail_history_error);

    // Timeout guard for .restoring -> .removed + .restore_failed
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:1\",\"removal_id\":\"rm-99\",\"removed_rows\":1}");
    app.onDpad(.select); // restoring
    drainCmds(&app);
    try std.testing.expectEqual(state.DetailHistoryState.restoring, app.detail_history_state);
    for (0..130) |_| app.update(0.1);
    try std.testing.expectEqual(state.DetailHistoryState.removed, app.detail_history_state);
    try std.testing.expectEqual(@as(?state.DetailHistoryError, .restore_failed), app.detail_history_error);
}

test "History removal splices middle, last, sole items with clean focus clamping and handles external_remove" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Navigate to Movies -> History with 3 items
    app.onDpad(.right); // trending
    app.onDpad(.right); // popular
    app.onDpad(.right); // genres
    app.onDpad(.right); // lists
    app.onDpad(.right); // history
    drainCmds(&app);
    const three_items =
        \\{"feed":"history_movies","title":"History","section":"movies","page":1,"has_more":false,"items":[
        \\  {"id":"movie:10","kind":"movie","title":"First","overview":"","progress":{"percent":100.0,"watched":true,"last_played":"2026-11-29T10:00:00Z"}},
        \\  {"id":"movie:20","kind":"movie","title":"Second","overview":"","progress":{"percent":100.0,"watched":true,"last_played":"2026-11-28T10:00:00Z"}},
        \\  {"id":"movie:30","kind":"movie","title":"Third","overview":"","progress":{"percent":100.0,"watched":true,"last_played":"2026-11-27T10:00:00Z"}}
        \\]}
    ;
    try app.setFeedJson(three_items, false);
    app.onDpad(.down); // focus index 0 (First)
    app.onDpad(.right); // focus index 1 (Second)
    try std.testing.expectEqual(@as(usize, 1), app.focused_item_idx);

    // 1. Remove middle item (movie:20) from Detail -> close Detail -> focus stays at index 1 (Third)
    app.onDpad(.long_select);
    app.onDpad(.down); // remove_history (idx 2)
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:20\",\"removal_id\":\"rm-20\",\"removed_rows\":1}");
    app.onDpad(.back);
    try std.testing.expectEqual(@as(usize, 2), app.gridCount());
    try std.testing.expectEqual(@as(usize, 1), app.focused_item_idx);
    try std.testing.expectEqualStrings("movie:30", app.focusedItem().?.id);

    // 2. External removal of earlier item (movie:10) while focused on index 1 (movie:30) -> focus shifts to 0 (still movie:30!)
    try app.setHistoryActionJson("{\"action\":\"external_remove\",\"ok\":true,\"media_id\":\"movie:10\"}");
    try std.testing.expectEqual(@as(usize, 1), app.gridCount());
    try std.testing.expectEqual(@as(usize, 0), app.focused_item_idx);
    try std.testing.expectEqualStrings("movie:30", app.focusedItem().?.id);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // 3. Re-populate 2 items, focus last item (index 1), remove via external_remove -> clamps to index 0
    try app.setFeedJson(
        \\{"feed":"history_movies","title":"History","section":"movies","page":1,"has_more":false,"items":[
        \\  {"id":"movie:10","kind":"movie","title":"First","overview":"","progress":{"percent":100.0,"watched":true}},
        \\  {"id":"movie:30","kind":"movie","title":"Third","overview":"","progress":{"percent":100.0,"watched":true}}
        \\]}
    , false);
    app.focused_item_idx = 1;
    try app.setHistoryActionJson("{\"action\":\"external_remove\",\"ok\":true,\"media_id\":\"movie:30\"}");
    try std.testing.expectEqual(@as(usize, 1), app.gridCount());
    try std.testing.expectEqual(@as(usize, 0), app.focused_item_idx);
    try std.testing.expectEqualStrings("movie:10", app.focusedItem().?.id);

    // 4. Remove sole remaining item from Detail -> close Detail -> focus returns safely to top_tabs
    app.onDpad(.long_select);
    app.onDpad(.down);
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:10\",\"removal_id\":\"rm-10\",\"removed_rows\":1}");
    app.onDpad(.back);
    try std.testing.expectEqual(@as(usize, 0), app.gridCount());
    try std.testing.expectEqual(@as(usize, 0), app.focused_item_idx);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
}

test "remove_history with removed_rows == 0 clears progress without offering a broken Undo" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(SAMPLE_HOME_JSON);
    app.onDpad(.long_select);
    var abuf: types.DetailActions = undefined;
    const before = app.detailActions(&abuf);
    try std.testing.expectEqual(types.DetailAction.remove_history, before[before.len - 1]);
    app.detail_action_idx = before.len - 1;
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:9001\",\"removal_id\":\"rm-empty\",\"removed_rows\":0}");
    try std.testing.expectEqual(state.DetailHistoryState.idle, app.detail_history_state);
    try std.testing.expect(app.detail_item.?.progress == null);
    const after = app.detailActions(&abuf);
    try std.testing.expect(app.detail_action_idx < after.len);
    for (after) |act| try std.testing.expect(act != .remove_history);
}

test "cross-PR: cold-open resume still auto-skips later intro and fallback dur=0 suppresses phantom skip chip" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const q_cold_open =
        \\{"active":true,"series_id":"series:42","show_title":"Beacon","current_season":1,"current_episode":2,"episode_title":"E2",
        \\ "playback_id":"pb-cold","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":120.0,"end":210.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":true}
    ;
    app.skip_segments_mode = .auto_intros;
    // Resumed at 40s in a cold open (before intro at 120s).
    app.setPlaybackState(true, false, 40.0, 1440.0, "Beacon", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try app.setPlaybackQueueJson(q_cold_open);
    drainCmds(&app);

    // Advancing into the 120s intro MUST still auto-skip and tag the seek with source="skip_segment".
    app.setPlaybackState(true, false, 122.0, 1440.0, "Beacon", "4K");
    try std.testing.expect(app.seg_undo_active);
    try expectCmd(&app, "\"source\":\"skip_segment\"");

    // Fallback hold pushes pos=0, dur=0: must NOT show a phantom chip, keep Undo tween open, or re-arm consumed segments.
    app.setPlaybackState(true, false, 0.0, 0.0, "Beacon", "4K");
    try std.testing.expect(app.activeSkipSegment(true) == null);
    try std.testing.expect(!app.isSkipUndoVisible());
    try std.testing.expect(!app.seg_undo_tween.open and app.seg_undo_tween.progress == 0.0);
    try std.testing.expect((app.seg_consumed_mask & types.SegmentKind.intro.bit()) != 0);
}

test "cross-PR: late MKV chapter never auto-skips mid-intro resume and startup OSD preserves cold-open origin" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Case 1: Resume mid-intro at 30s; segments initially settle empty (2.5s timeout), then late MKV chapter arrives.
    app.skip_segments_mode = .auto_intros;
    app.setPlaybackState(true, false, 30.0, 1440.0, "Beacon", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:42","show_title":"Beacon","current_season":1,"current_episode":3,"episode_title":"E3",
        \\ "playback_id":"pb-late","credits_window_secs":75.0,"ended":false,
        \\ "segments":[],"segments_settled":true,"seekable":true,"suppress_auto_skip":true}
    );
    drainCmds(&app);
    // Late MKV chapter [10..90] arrives at 34s -> resume origin was 30s (>= 10s), so auto-skip MUST NOT fire!
    app.setPlaybackState(true, false, 34.0, 1440.0, "Beacon", "4K");
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:42","show_title":"Beacon","current_season":1,"current_episode":3,"episode_title":"E3",
        \\ "playback_id":"pb-late","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":10.0,"end":90.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":true}
    );
    try std.testing.expect(!app.seg_undo_active);
    try std.testing.expect(app.activeSkipSegment(false) != null); // manual chip still offered!

    // Case 2: Resume at 119s (1s before intro [120..210]) with startup OSD open; OSD clears at 123s -> MUST auto-skip!
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try app.setPlaybackQueueJson("{\"active\":false}");
    app.setPlaybackState(true, false, 119.0, 1440.0, "Beacon", "4K");
    try std.testing.expect(app.isOsdVisible());
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:42","show_title":"Beacon","current_season":1,"current_episode":4,"episode_title":"E4",
        \\ "playback_id":"pb-osd","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":120.0,"end":210.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":true}
    );
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    app.setPlaybackState(true, false, 123.0, 1440.0, "Beacon", "4K");
    try std.testing.expect(app.seg_undo_active);

    // Case 3: Provisional IntroDB intro at 40s (when resumed at 45s) must NOT taint mask when exact MKV arrives at 60s.
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try app.setPlaybackQueueJson("{\"active\":false}");
    app.setPlaybackState(true, false, 45.0, 1440.0, "Beacon", "4K");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:42","show_title":"Beacon","current_season":1,"current_episode":5,"episode_title":"E5",
        \\ "playback_id":"pb-prov","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":40.0,"end":110.0,"exact":false}],
        \\ "segments_settled":false,"seekable":true,"suppress_auto_skip":true}
    );
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:42","show_title":"Beacon","current_season":1,"current_episode":5,"episode_title":"E5",
        \\ "playback_id":"pb-prov","credits_window_secs":75.0,"ended":false,
        \\ "segments":[{"kind":"intro","start":60.0,"end":140.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":true}
    );
    app.setPlaybackState(true, false, 62.0, 1440.0, "Beacon", "4K");
    try std.testing.expect(app.seg_undo_active);
}

test "cross-PR: Detail Undo defers History refresh until close and local removal reloads page 1 on scroll" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.onDpad(.right); // trending
    app.onDpad(.right); // popular
    app.onDpad(.right); // genres
    app.onDpad(.right); // lists
    app.onDpad(.right); // history
    drainCmds(&app);

    try app.setFeedJson(
        \\{"feed":"history_movies","title":"History","section":"movies","page":1,"has_more":true,"items":[
        \\  {"id":"movie:10","kind":"movie","title":"First","overview":"","progress":{"percent":100.0,"watched":true}},
        \\  {"id":"movie:20","kind":"movie","title":"Second","overview":"","progress":{"percent":100.0,"watched":true}}
        \\]}
    , false);
    app.onDpad(.down);
    app.onDpad(.long_select);
    app.onDpad(.down); // remove_history
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:10\",\"removal_id\":\"rm-10\",\"removed_rows\":1}");
    try std.testing.expect(app.history_spliced_dirty);
    try std.testing.expect(!app.feed_ids.contains("movie:10"));
    try std.testing.expect(app.feed_ids.contains("movie:20"));

    // Undo while Detail is open must NOT fire load_feed mid-Detail; it fires when Detail closes.
    app.onDpad(.select);
    drainCmds(&app);
    try app.setHistoryActionJson("{\"action\":\"restore\",\"ok\":true,\"media_id\":\"movie:10\",\"removal_id\":\"rm-10\",\"restored_rows\":1}");
    try std.testing.expect(app.popCommand() == null);
    try std.testing.expect(app.history_needs_refresh_on_detail_close);

    app.onDpad(.back);
    try expectCmd(&app, "{\"cmd\":\"cancel_prepare_play\"}");
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"history_movies\",\"page\":1,\"append\":false,");
}

test "cross-PR: external_remove closes Resume Cue atomically only when media_id matches" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Open The Cue for series:42.
    try app.setResumePromptJson(
        \\{"media_id":"series:42","title":"Beacon","season":1,"episode":2,"position_secs":420.0,"duration_secs":1800.0,"percent":23.3}
    );
    try std.testing.expect(app.resume_prompt.open);
    drainCmds(&app);

    // Removal of a DIFFERENT title (movie:9001) MUST leave series:42's Cue untouched.
    try app.setHistoryActionJson("{\"action\":\"external_remove\",\"ok\":true,\"media_id\":\"movie:9001\"}");
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.popCommand() == null);

    // Removal of a matching episodic alias (tv:42) MUST close series:42's Cue without emitting an
    // unscoped cancel_prepare_play (Kotlin cancels matching preparedPlay synchronously).
    try app.setHistoryActionJson("{\"action\":\"external_remove\",\"ok\":true,\"media_id\":\"tv:42\"}");
    try std.testing.expect(!app.resume_prompt.open);
    try expectCmd(&app, "{\"cmd\":\"playback_overlay_state\",\"tray_open\":false,\"up_next_visible\":false,\"post_episode_active\":false,\"resume_prompt_open\":false,\"skip_visible\":false,\"skip_undo_kind\":null,\"skip_undo_seq\":0,\"skip_consumed_mask\":0}");
    try std.testing.expect(app.popCommand() == null);
}

test "resume prompt playback exit after Up Next Back never strands focus on stale series zone" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const anime_home =
        \\{"rails":[
        \\  {"id":"continue-anime","section":"anime","title":"Continue Watching","card_style":"landscape","items":[
        \\    {"id":"series:101","kind":"series","title":"Frieren","year":2023,"progress":{"season":1,"episode":12,"position_secs":720.0,"duration_secs":1440.0,"percent":50.0,"watched":false}},
        \\    {"id":"series:102","kind":"series","title":"Dungeon Meshi","year":2024,"progress":{"season":1,"episode":4,"position_secs":300.0,"duration_secs":1440.0,"percent":20.8,"watched":false}}
        \\  ]}
        \\]}
    ;
    try app.setHomeJson(anime_home);

    // Switch to Anime -> Continue Watching -> content_grid.
    app.openDrawer();
    app.drawer_idx = @backingInt(types.Section.anime);
    app.onDpad(.select); // lands on top_tabs
    app.onDpad(.down); // enters content_grid
    try std.testing.expectEqual(types.Section.anime, app.section);
    try std.testing.expectEqual(types.FilterTab.continue_watching, app.tab);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Earlier in the session: play directly from Series Detail (without The Cue), which records
    // playback_return_zone = .series_episodes, then stop and back out to Browse -> Continue Watching.
    const item = app.focusedItem().?;
    app.openSeries(item, .browse);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    app.setPlaybackState(true, false, 10.0, 1440.0, "Frieren", "1080p");
    try std.testing.expectEqual(types.FocusZone.series_episodes, app.playback_return_zone);
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try std.testing.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    app.onDpad(.back); // closeSeries -> back to Anime Continue Watching content_grid
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Now launch the in-progress anime from Continue Watching -> opens The Cue (Resume Prompt).
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.resume_prompt, app.focus_zone);
    app.onDpad(.select); // confirm Resume -> resolving
    try std.testing.expect(app.resume_prompt.open and app.resume_prompt.resolving);

    // Stream starts: The Cue closes BEFORE playback.active flips so playback_return_zone captures
    // .content_grid instead of staying stuck on stale .series_episodes.
    app.setPlaybackState(true, false, 720.0, 1440.0, "Frieren · S1 E12", "1080p");
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.playback_return_zone);

    // Mid-playback home refresh drives card_anims unfocused while focus_zone is in playback.
    try app.setHomeJson(anime_home);
    try std.testing.expectApproxEqAbs(@as(f32, 0.0), app.card_anims[state.AppState.cardSlot(0)].halo.target, 0.001);

    // Let OSD auto-hide, hydrate episodic queue, and enter credits window so Up Next appears.
    app.onDpad(.back); // dismiss initial wake OSD
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:101","show_title":"Frieren","is_anime":true,
        \\ "current_season":1,"current_episode":12,"episode_title":"A Real Hero","credits_window_secs":90.0,"ended":false,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":28}],
        \\ "loaded_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":12,"title":"A Real Hero","overview":"","runtime_mins":24,"progress":null},
        \\   {"season":1,"episode":13,"title":"Aversion to One's Own Kind","overview":"","runtime_mins":24,"progress":null}
        \\ ],
        \\ "next_episode":{"season":1,"episode":13,"title":"Aversion to One's Own Kind","overview":"","runtime_mins":24}}
    );
    app.setPlaybackState(true, false, 1380.0, 1440.0, "Frieren · S1 E12", "1080p");
    try std.testing.expect(app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_up_next, app.focus_zone);

    // Back #1 cancels the Next Episode prompt.
    app.onDpad(.back);
    try std.testing.expect(!app.isUpNextVisible());
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expect(app.playback.active);

    // Back #2 exits playback back to Anime Continue Watching with live, visible grid focus.
    app.onDpad(.back);
    try std.testing.expect(!app.playback.active);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expectApproxEqAbs(@as(f32, 1.0), app.card_anims[state.AppState.cardSlot(0)].halo.target, 0.001);

    // Arrows work immediately — no extra Back press needed to escape a ghost zone.
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.focused_item_idx);
    app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
}

test "unsolicited fallback source picker after The Cue preserves underlying browse return zone" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const home_json =
        \\{"rails":[
        \\  {"id":"continue-anime","section":"anime","title":"Continue Watching","card_style":"landscape","items":[
        \\    {"id":"movie:77","kind":"movie","title":"Spirited Away","year":2001,"progress":{"position_secs":900.0,"duration_secs":7500.0,"percent":12.0,"watched":false}}
        \\  ]}
        \\]}
    ;
    try app.setHomeJson(home_json);
    app.openDrawer();
    app.drawer_idx = @backingInt(types.Section.anime);
    app.onDpad(.select);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Record a prior Detail Sheet playback_return_zone, then return to Browse -> content_grid.
    app.onDpad(.long_select);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    app.setPlaybackState(true, false, 10.0, 7500.0, "Spirited Away", "1080p");
    try std.testing.expectEqual(types.FocusZone.detail_actions, app.playback_return_zone);
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    app.onDpad(.back); // closeDetail -> browse content_grid
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    // Open The Cue from Continue Watching, confirm, then receive an unsolicited fallback Source Picker.
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    app.onDpad(.select);
    try app.setStreamsJson(
        \\{"media_id":"movie:77","title":"Spirited Away","resolve_id":9,"unsolicited":true,"elapsed_ms":12,"candidates":[{"id":"s1","provider":"p","raw_title":"Spirited.Away.mkv"}]}
    );
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(app.source_picker.open);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.source_picker.return_zone);

    // Backing out of the fallback picker must return to content_grid, never stale detail_actions.
    app.onDpad(.back);
    try std.testing.expect(!app.source_picker.open);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
}

test "focus validation repairs mismatched playback_return_zone and empty post-episode exit" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    try app.setHomeJson("{\"rails\":[{\"id\":\"continue-anime\",\"section\":\"anime\",\"title\":\"Continue Watching\",\"card_style\":\"landscape\",\"items\":[]}]}");
    app.openDrawer();
    app.drawer_idx = @backingInt(types.Section.anime);
    app.onDpad(.select);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Even if a stale non-browse zone was somehow stored, exiting playback or post-episode never strands.
    app.playback_return_zone = .series_episodes;
    app.setPlaybackState(true, false, 10.0, 1440.0, "Frieren", "1080p");
    app.playback_return_zone = .series_episodes;
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Post-episode exit into an emptied Continue Watching grid lands on top_tabs, not empty content_grid.
    app.playback_return_zone = .content_grid;
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:101","show_title":"Frieren","is_anime":true,
        \\ "current_season":1,"current_episode":12,"episode_title":"A Real Hero","credits_window_secs":90.0,"ended":true,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":12}],
        \\ "loaded_season":1,"episodes":[],"next_episode":null}
    );
    try std.testing.expect(app.post_episode.active);
    try std.testing.expectEqual(types.FocusZone.post_episode_actions, app.focus_zone);
    app.onDpad(.back); // exitPostEpisode
    try std.testing.expect(!app.post_episode.active);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Even if focus_zone is externally out of sync with screen_mode, dispatchDpad self-heals before handling input.
    app.focus_zone = .detail_actions;
    app.onDpad(.right); // heals to top_tabs and switches from Continue Watching -> Trending
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try std.testing.expectEqual(types.FilterTab.trending, app.tab);
}

test "Continue Watching Up Next plays directly, survives detail Undo, and anchors refreshed focus" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    app.section = .tv_shows;
    const lead =
        \\{"brain_name":"b","rails":[{"id":"continue-tv","section":"tv","card_style":"landscape","items":[
    ;
    const target =
        \\{"id":"series:7","kind":"series","title":"The Show","progress":{"season":1,"episode":3,"watched":true,"percent":100},"up_next":{"season":1,"episode":4}}
    ;
    const invalid =
        \\{"id":"series:8","kind":"series","title":"Invalid","up_next":{"season":0,"episode":1.5}}
    ;
    try app.setHomeJson(lead ++ target ++ "]}]}");
    app.focus_zone = .content_grid;
    drainCmds(&app);
    const resurfaced =
        \\{"id":"series:9","kind":"series","title":"Resurfaced","up_next":{"season":2,"episode":1}}
    ;
    try app.setHomeJson(lead ++ resurfaced ++ "," ++ target ++ "," ++ invalid ++ "]}]}");
    try std.testing.expectEqual(@as(usize, 1), app.focused_item_idx);
    try std.testing.expect(app.gridItem(2).?.up_next == null);
    try std.testing.expectEqualStrings("series:7", app.focusedItem().?.id);
    const next = types.UpNextRef{ .season = 1, .episode = 4 };
    try std.testing.expectEqual(next, app.focusedItem().?.up_next.?);
    const play = "{\"cmd\":\"play_media\",\"media_id\":\"series:7\",\"season\":1,\"episode\":4,\"start_from_beginning\":true}";
    app.onDpad(.select);
    try expectCmd(&app, play);
    try std.testing.expect(!app.resume_prompt.open);
    try std.testing.expect(app.popCommand() == null);

    app.onDpad(.long_select);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try expectCmd(&app, "{\"cmd\":\"prepare_play\",\"media_id\":\"series:7\",\"season\":1,\"episode\":4}");
    app.onDpad(.select);
    try expectCmd(&app, play);
    app.onDpad(.right);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"fetch_streams\"");
    try std.testing.expectEqual(@as(?u16, 1), app.source_picker.season);
    try std.testing.expectEqual(@as(?u16, 4), app.source_picker.episode);
    try std.testing.expect(app.source_picker.progress == null);
    app.onDpad(.back);
    drainCmds(&app);

    var actions: types.DetailActions = undefined;
    app.detail_action_idx = app.detailActions(&actions).len - 1;
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"remove_history\"");
    // Keep up_next intact while `.removing` is in flight so the primary button doesn't flicker.
    try std.testing.expectEqual(next, app.detail_item.?.up_next.?);
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"series:7\",\"removed_rows\":1,\"removal_id\":\"undo\"}");
    try std.testing.expect(app.detail_item.?.up_next == null);
    try std.testing.expect(app.detail_item.?.progress == null);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"restore_history\"");
    try app.setHistoryActionJson("{\"action\":\"restore\",\"ok\":true,\"media_id\":\"series:7\",\"restored_rows\":1,\"removal_id\":\"undo\"}");
    try std.testing.expectEqual(next, app.detail_item.?.up_next.?);
    try std.testing.expect(app.detail_item.?.progress.?.watched);
    try app.setHistoryActionJson("{\"action\":\"external_remove\",\"ok\":true,\"media_id\":\"series:7\"}");
    try std.testing.expect(app.detail_item.?.up_next == null);
}

test "anime airing clock formats living-room relative 12-hour times" {
    var clk = clock.WallClock{};
    // Sunday 2026-11-29 14:00 UTC
    clk.setFixedDate(14, 0, 2026, 11, 29, 0);
    const base_day = clock.daysFromCivil(2026, 11, 29) * 86400;
    const now_epoch = base_day + 14 * 3600;
    var buf: [48]u8 = undefined;

    try std.testing.expectEqualStrings("In 25 min", clk.formatAiring(now_epoch + 25 * 60, &buf));
    try std.testing.expectEqualStrings("In 59 min", clk.formatAiring(now_epoch + 3560, &buf));
    // 59m 40s must roll over to wall clock time rather than printing "In 60 min".
    try std.testing.expectEqualStrings("Today 2:59 PM", clk.formatAiring(now_epoch + 3580, &buf));
    try std.testing.expectEqualStrings("Today 3:30 PM", clk.formatAiring(base_day + 15 * 3600 + 30 * 60, &buf));
    try std.testing.expectEqualStrings("Tonight 11:30 PM", clk.formatAiring(base_day + 23 * 3600 + 30 * 60, &buf));
    try std.testing.expectEqualStrings("Tomorrow 11:30 PM", clk.formatAiring(base_day + 86400 + 23 * 3600 + 30 * 60, &buf));
    try std.testing.expectEqualStrings("Sat 11:30 PM", clk.formatAiring(base_day + 6 * 86400 + 23 * 3600 + 30 * 60, &buf));
    try std.testing.expectEqualStrings("Dec 13", clk.formatAiring(base_day + 14 * 86400 + 12 * 3600, &buf));
    try std.testing.expectEqualStrings("Aired yesterday", clk.formatAiring(base_day - 86400 + 20 * 3600, &buf));
    // Stale past (> 6 days) and corrupt out-of-range epochs hide cleanly.
    try std.testing.expectEqualStrings("", clk.formatAiring(base_day - 10 * 86400, &buf));
    try std.testing.expectEqualStrings("", clk.formatAiring(0, &buf));
    try std.testing.expectEqualStrings("", clk.formatAiring(5_000_000_000, &buf));
}

test "goose v2 candidate provenance, veto_line, and anime timeline ticks parse cleanly" {
    const alloc = std.testing.allocator;
    const streams_json =
        \\{"elapsed_ms":42,"candidates":[
        \\  {"id":"c1","provider":"seadex","debrid_provider":"premiumize","raw_title":"[Judas] Frieren - 08.mkv","size_bytes":1400000000,"seeders":120,"cached":true,"score":950,"optical_badge":"optical_native","veto":0,"why":134217729,"provenance":"1080p HEVC · Dual audio · Community pick","release_group":"Judas","parsed":{"resolution":1080,"codec":"HEVC","hdr":"SDR","audio":"AAC","channels":"2.0","is_remux":false,"is_webdl":false,"is_cam":false}},
        \\  {"id":"c2","provider":"nyaa","raw_title":"[OldSub] Frieren Hi10P.mkv","size_bytes":700000000,"seeders":40,"cached":true,"score":-500,"optical_badge":"unknown","veto":8,"why":0,"provenance":"1080p Hi10P","veto_line":"Not supported on this TV (Hi10P)","parsed":{"resolution":0,"codec":"H264","hdr":"SDR","audio":"UNKNOWN","channels":"","is_remux":false,"is_webdl":false,"is_cam":false}}
        \\]}
    ;
    var resp = try json_parse.parseStreamResolveResponse(alloc, streams_json);
    defer resp.deinit(alloc);
    try std.testing.expectEqual(@as(usize, 2), resp.candidates.len);
    try std.testing.expectEqualStrings("1080p HEVC · Dual audio · Community pick", resp.candidates[0].provenance.?);
    try std.testing.expectEqualStrings("Judas", resp.candidates[0].release_group.?);
    try std.testing.expectEqual(@as(u32, 0), resp.candidates[0].veto);
    try std.testing.expect((resp.candidates[0].why & 1) != 0);
    try std.testing.expect((resp.candidates[0].why & (@as(u64, 1) << 27)) != 0);
    try std.testing.expectEqual(@as(u32, 8), resp.candidates[1].veto);
    try std.testing.expectEqualStrings("Not supported on this TV (Hi10P)", resp.candidates[1].veto_line.?);

    try std.testing.expectEqualStrings("Skip Opening", types.SegmentKind.intro.skipLabelFor(true));
    try std.testing.expectEqualStrings("Skip Intro", types.SegmentKind.intro.skipLabelFor(false));
    try std.testing.expectEqualStrings("Skip Credits", types.SegmentKind.credits.skipLabelFor(true));
    try std.testing.expectEqualStrings("Skip Preview", types.SegmentKind.preview.skipLabelFor(true));
    try std.testing.expect(!types.SkipSegmentsMode.auto_all.allowsAutoSkip(.credits));
    try std.testing.expect(!types.SkipSegmentsMode.auto_all.allowsAutoSkip(.preview));

    const queue_json =
        \\{"active":true,"series_id":"al:154587","show_title":"Frieren","is_anime":true,
        \\"current_season":1,"current_episode":8,"episode_title":"The Slayer",
        \\"credits_window_secs":90.0,"credits_exact":true,"suppress_up_next":true,
        \\"segments":[{"kind":"opening","start":95.0,"end":185.0,"exact":true},{"kind":"credits","start":1300.0,"end":1390.0,"exact":false}],
        \\"ticks":[0.066,0.128,0.500,0.903],"segments_settled":true,"seekable":true,
        \\"next_episode":{"season":1,"episode":9,"title":"Aura","overview":"","runtime_mins":24,"pre_resolved":true}}
    ;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setPlaybackQueueJson(queue_json);
    app.setPlaybackState(true, false, 1320.0, 1440.0, "Frieren", "1080p");
    try std.testing.expect(!app.inCreditsWindow());
    const q = app.playback_queue.payload.?;
    try std.testing.expect(q.suppress_up_next);
    try std.testing.expectEqual(@as(usize, 4), q.activeTicks().len);
    try std.testing.expectEqual(types.SegmentKind.credits, q.activeSegments()[1].kind);
}

test "anime discovery promotes This Season and Studios tabs and falls back cleanly when empty" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.section = .anime;

    // Without anime season/studio categories, slots stay Trending / Popular (no empty shells).
    try std.testing.expectEqualStrings("Trending", app.tabLabel(.trending));
    try std.testing.expectEqualStrings("Popular", app.tabLabel(.popular));
    try std.testing.expect(!app.tabHasCategoryStrip(.trending));

    const disc =
        \\{"categories":[
        \\  {"id":"lens:on_air","label":"On Air","group":"season","section":"anime"},
        \\  {"id":"lens:season:2026:fall","label":"Fall 2026","group":"season","section":"anime"},
        \\  {"id":"lens:studio:anilist:11","label":"Madhouse","group":"studio","section":"anime"},
        \\  {"id":"lens:tag:fantasy","label":"Fantasy","group":"genre","section":"anime"},
        \\  {"id":"lens:films","label":"Films","group":"list","section":"anime"}
        \\]}
    ;
    try app.setDiscoveryJson(disc);
    try std.testing.expectEqualStrings("This Season", app.tabLabel(.trending));
    try std.testing.expectEqualStrings("Studios", app.tabLabel(.popular));
    try std.testing.expect(app.tabHasCategoryStrip(.trending));
    try std.testing.expect(app.tabHasCategoryStrip(.popular));

    app.tab = .trending;
    var buf: [96]u8 = undefined;
    try std.testing.expectEqualStrings("lens:on_air", app.desiredFeedKey(&buf));
    app.tab = .popular;
    try std.testing.expectEqualStrings("lens:studio:anilist:11", app.desiredFeedKey(&buf));

    // Movies remains untouched.
    app.section = .movies;
    try std.testing.expectEqualStrings("Trending", app.tabLabel(.trending));
    try std.testing.expect(!app.tabHasCategoryStrip(.trending));
}

test "native al: and work: anime cards emit load_work / load_work_season instead of TMDb load_series" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // parseTrailingId must refuse non-TMDb prefixes so al:154587 never hits /api/v1/series/154587!
    try std.testing.expectEqual(@as(u64, 0), state.parseTrailingId("al:154587"));
    try std.testing.expectEqual(@as(u64, 0), state.parseTrailingId("work:42"));
    try std.testing.expectEqual(@as(u64, 209867), state.parseTrailingId("anime:209867"));
    try std.testing.expectEqual(@as(u64, 1396), state.parseTrailingId("series:1396"));

    const home_json =
        \\{"brain_name":"b","rails":[{"id":"trending","section":"anime","title":"Anime","items":[
        \\  {"id":"al:154587","kind":"anime","title":"Frieren","work_id":42,"year":2023,"overview":"Journey"}
        \\]}]}
    ;
    app.section = .anime;
    app.tab = .trending;
    try app.setHomeJson(home_json);
    drainCmds(&app);

    if (app.focus_zone != .content_grid) app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.select);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try std.testing.expectEqual(@as(u64, 0), app.series.tmdb_id);
    try std.testing.expectEqual(@as(?i64, 42), app.series.work_id);
    try expectCmd(&app, "\"cmd\":\"load_work\",\"media_id\":\"al:154587\",\"work_id\":42");

    // Even when a native work detail carries a confirmed TMDb alias in `item.ids.tmdb`,
    // `series.tmdb_id` must remain 0 so switching parts emits `load_work_season` (never `load_season`).
    try app.setSeriesJson(
        \\{"item":{"id":"al:154587","ids":{"tmdb":209867},"kind":"anime","title":"Frieren","overview":"Journey","year":2023,"work_id":42},
        \\ "active_season":1,
        \\ "next_up":{"season":1,"episode":2,"title":"Episode 2","resume_secs":0.0,"is_resume":false},
        \\ "seasons":[
        \\   {"season_number":1,"name":"Cour 1","overview":"","episode_count":28},
        \\   {"season_number":2,"name":"Cour 2","overview":"","episode_count":12}
        \\ ],
        \\ "episodes":[{"season":1,"episode":1,"title":"Episode 1","overview":""}]}
    );
    try std.testing.expectEqual(@as(u64, 0), app.series.tmdb_id);
    drainCmds(&app);
    app.onDpad(.left); // episodes -> seasons
    app.onDpad(.down); // season 1 -> season 2
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"load_work_season\",\"media_id\":\"al:154587\",\"season\":2");
    try std.testing.expect(app.series.loading);

    // Feed the exact adapted Part-2 SeasonEpisodesResponse JSON back in and verify it resolves cleanly!
    try app.setSeriesJson(
        \\{"media_id":"al:154587","tmdb_id":0,"season":2,"name":"Cour 2","overview":"",
        \\ "episodes":[
        \\   {"season":2,"episode":1,"title":"Episode 1","overview":"","runtime_mins":24}
        \\ ]}
    );
    try std.testing.expectEqual(@as(u16, 2), app.series.active_season);
    try std.testing.expectEqual(@as(usize, 1), app.series.episodes.len);
    try std.testing.expect(!app.series.loading);
    try std.testing.expect(!app.series.load_failed);

    // Selecting Part 2 Episode 1 from native Series Detail emits `"season_is_spine":true`!
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"season_is_spine\":true");
}

test "inline native work special plays season zero on its display cour" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    app.openSeries(&.{ .id = @constCast("work:42"), .kind = .anime, .title = @constCast("Show"), .work_id = 42, .overview = @constCast("") }, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"work:42","kind":"anime","title":"Show","work_id":42},"work_native":true,
        \\ "active_season":1,"seasons":[{"season_number":1,"name":"Cour 1","episode_count":1}],
        \\ "episodes":[{"season":1,"episode":1,"title":"Episode"},
        \\ {"season":0,"episode":1,"display_season":1,"unit_kind":"special","title":"Extra"}]}
    );
    drainCmds(&app);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "\"season\":0,\"episode\":1,\"display_season\":1,\"season_is_spine\":true");
    app.series_ep_focus = .mark_episode;
    app.onDpad(.select);
    try expectCmd(&app, "\"season\":0,\"episode\":1,\"work_id\":42,\"display_season\":1");
}

test "playback overlay wire emits distinct credits and preview skip_undo_kind values" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    const queue_json =
        \\{"active":true,"series_id":"al:154587","show_title":"Frieren","is_anime":true,
        \\"current_season":1,"current_episode":8,"episode_title":"The Slayer",
        \\"segments":[{"kind":"credits","start":1300.0,"end":1390.0,"exact":true},{"kind":"preview","start":1400.0,"end":1430.0,"exact":true}],
        \\"segments_settled":true,"seekable":true}
    ;
    app.setPlaybackState(true, false, 1310.0, 1440.0, "Frieren", "1080p");
    app.playback.osd_timer = 0.0;
    app.osd_alpha.snap(0.0);
    try app.setPlaybackQueueJson(queue_json);
    drainCmds(&app);

    app.seg_undo_active = true;
    app.seg_undo_kind = .credits;
    app.seg_undo_seq = 1;
    app.seg_undo_remaining_secs = 4.0;
    app.update(0.05);
    try expectCmd(&app, "\"skip_undo_kind\":\"credits\"");

    drainCmds(&app);
    app.seg_undo_kind = .preview;
    app.seg_undo_seq = 2;
    app.update(0.05);
    try expectCmd(&app, "\"skip_undo_kind\":\"preview\"");
}

// =============================================================================
// Anime live-testing polish (Fire TV + Linux Host)
// =============================================================================

test "poster_has_title defaults to true and only an explicit false asks for a title scrim" {
    const alloc = std.testing.allocator;
    var page = try json_parse.parseFeedPage(alloc,
        \\{"feed":"lens:season:2026:summer","title":"Summer 2026","section":"anime","page":1,"has_more":false,"items":[
        \\ {"id":"movie:603","kind":"movie","title":"TMDb poster","overview":"","poster_path":"/api/v1/artwork/poster/a.webp"},
        \\ {"id":"al:2","kind":"anime","title":"Textless","overview":"","poster_path":"/api/v1/artwork/poster/b.webp","poster_has_title":false},
        \\ {"id":"al:3","kind":"anime","title":"Explicit","overview":"","poster_path":"/api/v1/artwork/poster/c.webp","poster_has_title":true},
        \\ {"id":"al:4","kind":"anime","title":"No art yet","overview":"","poster_has_title":false},
        \\ {"id":"al:5","kind":"anime","title":"Garbage flag","overview":"","poster_path":"/p.webp","poster_has_title":"no"}
        \\]}
    );
    defer page.deinit(alloc);
    const items = page.items;
    try std.testing.expect(items[0].poster_has_title and !items[0].needsPosterCaption());
    try std.testing.expect(!items[1].poster_has_title and items[1].needsPosterCaption());
    try std.testing.expect(items[2].poster_has_title and !items[2].needsPosterCaption());
    // No art yet: the placeholder already draws the serif title, never a second caption.
    try std.testing.expect(!items[3].poster_has_title and !items[3].needsPosterCaption());
    try std.testing.expect(items[4].poster_has_title);
    // Detail/Series screens deep-copy the flag.
    var copy = try items[1].clone(alloc);
    defer copy.deinit(alloc);
    try std.testing.expect(!copy.poster_has_title);
}

test "detail stage prefers landscape framing only for composed AniList backdrops" {
    const alloc = std.testing.allocator;
    var page = try json_parse.parseFeedPage(alloc,
        \\{"feed":"lens:season:2026:summer","title":"Summer 2026","section":"anime","page":1,"has_more":false,"items":[
        \\ {"id":"al:2","kind":"anime","title":"Banner","overview":"","backdrop_path":"/api/v1/artwork/backdrop/raw.webp","landscape_path":"/api/v1/artwork/landscape/framed.webp","backdrop_is_composed":true},
        \\ {"id":"al:3","kind":"anime","title":"TMDb art","overview":"","backdrop_path":"/api/v1/artwork/backdrop/tmdb.webp","landscape_path":"/api/v1/artwork/landscape/tmdb.webp"},
        \\ {"id":"series:9","kind":"series","title":"Series","overview":"","backdrop_path":"/api/v1/artwork/backdrop/s.webp","landscape_path":"/api/v1/artwork/landscape/s.webp"},
        \\ {"id":"al:4","kind":"anime","title":"Composed, no landscape","overview":"","backdrop_path":"/api/v1/artwork/backdrop/only.webp","backdrop_is_composed":true}
        \\]}
    );
    defer page.deinit(alloc);
    const items = page.items;
    try std.testing.expectEqualStrings("/api/v1/artwork/landscape/framed.webp", items[0].stageArtKey());
    // Anime with TMDb art (not composed) keeps the sharper backdrop, like any series.
    try std.testing.expect(!items[1].backdrop_is_composed);
    try std.testing.expectEqualStrings("/api/v1/artwork/backdrop/tmdb.webp", items[1].stageArtKey());
    try std.testing.expectEqualStrings("/api/v1/artwork/backdrop/s.webp", items[2].stageArtKey());
    try std.testing.expectEqualStrings("/api/v1/artwork/backdrop/only.webp", items[3].stageArtKey());
    var copy = try items[0].clone(alloc);
    defer copy.deinit(alloc);
    try std.testing.expect(copy.backdrop_is_composed);
}

fn animeFeedJson(alloc: std.mem.Allocator, feed: []const u8, n: usize) ![]u8 {
    var list: std.Io.Writer.Allocating = .init(alloc);
    errdefer list.deinit();
    const w = &list.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"F\",\"section\":\"anime\",\"page\":1,\"has_more\":false,\"items\":[", .{feed});
    for (0..n) |i| {
        if (i > 0) try w.writeAll(",");
        try w.print("{{\"id\":\"al:{d}\",\"kind\":\"anime\",\"title\":\"A{d}\",\"overview\":\"\"}}", .{ 100 + i, i });
    }
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

test "Back climbs one tier at a time: anime This Season grid -> season strip -> tabs" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    // Drawer -> Anime (lands on the top tabs).
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.anime, app.section);
    try app.setDiscoveryJson(
        \\{"categories":[
        \\  {"id":"lens:on_air","label":"On Air","group":"season","section":"anime"},
        \\  {"id":"lens:season:2026:summer","label":"Summer 2026","group":"season","section":"anime"},
        \\  {"id":"lens:studio:anilist:studio:569","label":"MAPPA","group":"studio","section":"anime"}
        \\]}
    );
    app.onDpad(.right); // This Season
    try std.testing.expectEqualStrings("This Season", app.tabLabel(app.tab));
    app.onDpad(.down); // tier 2: season strip
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    app.onDpad(.right); // Summer 2026
    try std.testing.expectEqual(@as(usize, 1), app.trending_strip_idx);
    drainCmds(&app);
    var key_buf: [96]u8 = undefined;
    try std.testing.expectEqualStrings("lens:season:2026:summer", app.desiredFeedKey(&key_buf));
    const feed = try animeFeedJson(alloc, "lens:season:2026:summer", 14);
    defer alloc.free(feed);
    try app.setFeedJson(feed, false);
    app.onDpad(.down); // tier 3: grid
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.down); // second row, so the strip return must not reset the grid
    const focused_before = app.focused_item_idx;

    app.onDpad(.back); // 3 -> 2
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 1), app.trending_strip_idx); // still Summer 2026
    try std.testing.expectEqual(focused_before, app.focused_item_idx);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand()); // no feed reload
    try std.testing.expect(app.feed != null);

    app.onDpad(.back); // 2 -> 1
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.back); // top level: the drawer
    try std.testing.expectEqual(types.FocusZone.drawer, app.focus_zone);
}

test "Back climbs one tier at a time: Movies Genres grid -> genre strip -> tabs, and plain tabs skip the strip" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.up);
    for (0..3) |_| app.onDpad(.right); // Genres
    try std.testing.expectEqual(types.FilterTab.genres, app.tab);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    app.onDpad(.right); // second genre
    const genre = app.genre_idx;
    drainCmds(&app);
    var key_buf: [96]u8 = undefined;
    const key = app.desiredFeedKey(&key_buf);
    const feed = try feedJson(alloc, key, 1, false, 500, 12, "movie");
    defer alloc.free(feed);
    try app.setFeedJson(feed, false);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);

    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqual(genre, app.genre_idx);
    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // A tab without a category strip (Trending) goes 2 -> 1 straight to the tabs.
    var plain = try appWithTrending(alloc, 12);
    defer plain.deinit();
    try std.testing.expectEqual(types.FocusZone.content_grid, plain.focus_zone);
    try std.testing.expect(!plain.tabHasCategoryStrip(plain.tab));
    plain.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.top_tabs, plain.focus_zone);
}

test "legacy anime:<tmdb> cards open the AniList spine first and fall back to TMDb seasons on 404" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    const home_json =
        \\{"brain_name":"b","rails":[{"id":"trending","section":"anime","title":"Anime","items":[
        \\  {"id":"anime:209867","ids":{"tmdb":209867},"kind":"anime","title":"Frieren","work_id":42,"overview":""},
        \\  {"id":"anime:5114","ids":{"tmdb":5114},"kind":"anime","title":"Obscure","overview":""}
        \\]}]}
    ;
    app.section = .anime;
    app.tab = .trending;
    try app.setHomeJson(home_json);
    drainCmds(&app);
    if (app.focus_zone != .content_grid) app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try std.testing.expectEqual(@as(u64, 0), app.series.tmdb_id);
    try std.testing.expectEqual(@as(u64, 209867), app.series.fallback_tmdb_id);
    try expectCmd(&app, "{\"cmd\":\"load_work\",\"media_id\":\"anime:209867\",\"work_id\":42,\"tmdb_id\":209867}");

    // The shell answers with the adapted AniList spine (item = the cour's native id).
    try app.setSeriesJson(
        \\{"item":{"id":"al:154587","ids":{"tmdb":209867},"kind":"anime","title":"Frieren","overview":"","work_id":42},
        \\ "work_native":true,"request_media_id":"anime:209867","active_season":2,
        \\ "seasons":[{"season_number":1,"name":"Frieren","overview":"","episode_count":28},
        \\            {"season_number":2,"name":"Frieren Season 2","overview":"","episode_count":10}],
        \\ "episodes":[{"season":2,"episode":2,"title":"Episode 2","overview":"","progress":{"percent":40.0,"watched":false,"position_secs":600}}],
        \\ "next_up":{"season":2,"episode":2,"title":"Episode 2","resume_secs":600.0,"is_resume":true}}
    );
    try std.testing.expectEqual(@as(usize, 2), app.series.seasons.len);
    try std.testing.expectEqualStrings("al:154587", app.series.mediaId());
    try std.testing.expectEqual(@as(u64, 0), app.series.tmdb_id);
    try std.testing.expectEqual(@as(?i64, 42), app.series.work_id);
    try std.testing.expectEqual(@as(u16, 2), app.series.active_season);
    drainCmds(&app);
    app.onDpad(.left);
    app.onDpad(.up);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"load_work_season\",\"media_id\":\"al:154587\",\"season\":1");
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);

    // No AniList match: the shell falls back to the legacy TMDb series (answering as series:).
    drainCmds(&app);
    app.onDpad(.right);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_work\",\"media_id\":\"anime:5114\",\"tmdb_id\":5114}");
    try app.setSeriesJson(
        \\{"item":{"id":"series:5114","ids":{"tmdb":5114},"kind":"series","title":"Obscure","overview":""},
        \\ "active_season":1,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":12},
        \\            {"season_number":2,"name":"Season 2","overview":"","episode_count":12}],
        \\ "episodes":[{"season":1,"episode":1,"title":"Pilot","overview":""}]}
    );
    try std.testing.expectEqual(@as(usize, 2), app.series.seasons.len);
    try std.testing.expectEqual(@as(u64, 5114), app.series.tmdb_id);
    try std.testing.expectEqualStrings("anime:5114", app.series.mediaId());
    drainCmds(&app);
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_season\",\"tmdb_id\":5114,\"season\":2}");
}

test "IMDb-only addon shows load by IMDb id and continue under the TMDb id the Brain found" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    for ([_]struct { []const u8, ?[]const u8 }{
        .{ "series:tt0944947", "tt0944947" }, .{ "anime:tt1", "tt1" }, .{ "series:1399", null },
        .{ "movie:tt0133093", null },         .{ "al:1", null },       .{ "series:tt", null },
        .{ "series:tt12x", null },            .{ "tt0944947", null },
    }) |case| {
        const got = state.parseImdbId(case[0]);
        if (case[1]) |want| try std.testing.expectEqualStrings(want, got.?) else try std.testing.expect(got == null);
    }
    const home_json =
        \\{"brain_name":"b","rails":[{"id":"trending","section":"tv","title":"TV","items":[
        \\  {"id":"series:tt0944947","ids":{"tmdb":null,"imdb":"tt0944947"},"kind":"series","title":"Thrones","overview":""},
        \\  {"id":"anime:tt0388629","ids":{"tmdb":null,"imdb":"tt0388629"},"kind":"anime","title":"One Piece","overview":""}
        \\]}]}
    ;
    app.section = .tv_shows;
    app.tab = .trending;
    try app.setHomeJson(home_json);
    if (app.focus_zone != .content_grid) app.onDpad(.down);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try expectCmd(&app, "{\"cmd\":\"load_series\",\"imdb_id\":\"tt0944947\",\"media_id\":\"series:tt0944947\"}");

    // Someone else's answer is not this show's.
    try app.setSeriesJson(
        \\{"item":{"id":"series:7","ids":{"tmdb":7,"imdb":"tt7"},"kind":"series","title":"Other","overview":""},
        \\ "active_season":1,"seasons":[],"episodes":[]}
    );
    try std.testing.expect(app.series.loading);
    try app.setSeriesJson(
        \\{"item":{"id":"series:1399","ids":{"tmdb":1399,"imdb":"tt0944947"},"kind":"series","title":"Thrones","overview":"","watched":true},
        \\ "active_season":1,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":1},
        \\            {"season_number":2,"name":"Season 2","overview":"","episode_count":1}],
        \\ "episodes":[{"season":1,"episode":1,"title":"Winter","overview":""}]}
    );
    try std.testing.expect(!app.series.loading);
    try std.testing.expectEqual(@as(usize, 1), app.series.episodes.len);
    try std.testing.expectEqualStrings("series:1399", app.series.mediaId());
    drainCmds(&app);
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_season\",\"tmdb_id\":1399,\"season\":2}");
    app.onDpad(.back);
    try std.testing.expect(app.home.?.rails[0].items[0].watched);

    // Without TMDb the show keeps its IMDb id, seasons included.
    drainCmds(&app);
    app.onDpad(.select);
    try app.setSeriesJson(
        \\{"item":{"id":"series:tt0944947","ids":{"tmdb":null,"imdb":"tt0944947"},"kind":"series","title":"Thrones","overview":""},
        \\ "active_season":1,
        \\ "seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":1},
        \\            {"season_number":2,"name":"Season 2","overview":"","episode_count":1}],
        \\ "episodes":[{"season":1,"episode":1,"title":"Winter","overview":""}]}
    );
    drainCmds(&app);
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_season\",\"imdb_id\":\"tt0944947\",\"season\":2}");
    try app.setSeriesJson(
        \\{"media_id":"series:tt0944947","tmdb_id":0,"season":2,"name":"Season 2",
        \\ "episodes":[{"season":2,"episode":1,"title":"North","overview":""}]}
    );
    try std.testing.expectEqualStrings("North", app.series.episodes[0].title);
    app.onDpad(.back);

    // Anime tries the franchise spine first, with the IMDb id to fall back on.
    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_work\",\"media_id\":\"anime:tt0388629\",\"imdb_id\":\"tt0388629\"}");
}

test "a local-only show loads by its own id, anime included, never through works" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    for ([_]struct { []const u8, ?[]const u8 }{
        .{ "series:lshow_0123456789abcdef", "lshow_0123456789abcdef" },
        .{ "anime:lshow_0123456789abcdef", "lshow_0123456789abcdef" },
        .{ "series:lshow_0123456789ABCDEF", null },
        .{ "series:lshow_0123", null },
        .{ "movie:lshow_0123456789abcdef", null },
        .{ "lshow_0123456789abcdef", null },
        .{ "series:1399", null },
    }) |case| {
        const got = state.parseLocalShowId(case[0]);
        if (case[1]) |want| try std.testing.expectEqualStrings(want, got.?) else try std.testing.expect(got == null);
    }
    app.section = .tv_shows;
    app.tab = .trending;
    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"trending","section":"tv","title":"TV","items":[
        \\  {"id":"series:lshow_0123456789abcdef","ids":{},"kind":"series","title":"Looney Tunes","overview":""},
        \\  {"id":"anime:lshow_fedcba9876543210","ids":{},"kind":"anime","title":"Shorts","overview":""}
        \\]}]}
    );
    if (app.focus_zone != .content_grid) app.onDpad(.down);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_series\",\"show_id\":\"lshow_0123456789abcdef\",\"media_id\":\"series:lshow_0123456789abcdef\"}");
    try app.setSeriesJson(
        \\{"item":{"id":"series:lshow_0123456789abcdef","ids":{},"kind":"series","title":"Looney Tunes","overview":""},
        \\ "active_season":1930,
        \\ "seasons":[{"season_number":1930,"name":"1930","overview":"","episode_count":1},
        \\            {"season_number":1932,"name":"1932","overview":"","episode_count":1}],
        \\ "episodes":[{"season":1930,"episode":1,"title":"Sinkin' in the Bathtub","overview":""}]}
    );
    try std.testing.expect(!app.series.loading);
    drainCmds(&app);
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_season\",\"show_id\":\"lshow_0123456789abcdef\",\"season\":1932}");
    app.onDpad(.back);

    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_series\",\"show_id\":\"lshow_fedcba9876543210\",\"media_id\":\"anime:lshow_fedcba9876543210\"}");

    try app.setSeriesJson(
        \\{"item":{"id":"anime:lshow_fedcba9876543210","ids":{},"kind":"anime","title":"Shorts","overview":""},
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":1},{"season_number":2,"name":"Season 2","episode_count":1}],
        \\ "active_season":1,
        \\ "episodes":[{"season":1,"episode":1,"title":"One","overview":""}],
        \\ "next_up":null}
    );
    drainCmds(&app);
    // Both spellings of a season's answer end the wait for it.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_season\",\"show_id\":\"lshow_fedcba9876543210\",\"season\":2}");
    try std.testing.expect(app.series.loading);
    try app.setSeriesJson(
        \\{"media_id":"anime:lshow_fedcba9876543210","tmdb_id":0,"season":2,"name":"Season 2","episodes":[{"season":2,"episode":1,"title":"Two","overview":""}]}
    );
    try std.testing.expect(!app.series.loading);
    try std.testing.expectEqualStrings("Two", app.series.episodes[0].title);
    app.onDpad(.left);
    app.onDpad(.up);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"load_season\",\"show_id\":\"lshow_fedcba9876543210\",\"season\":1}");
    // Another show's late answer doesn't.
    try app.setSeriesJson(
        \\{"media_id":"anime:lshow_0123456789abcdef","tmdb_id":0,"season":1,"name":"Season 1","episodes":[]}
    );
    try std.testing.expect(app.series.loading);
    try app.setSeriesJson(
        \\{"media_id":"series:lshow_fedcba9876543210","tmdb_id":0,"season":1,"name":"Season 1","episodes":[{"season":1,"episode":1,"title":"One","overview":""}]}
    );
    try std.testing.expect(!app.series.loading);
    try std.testing.expectEqualStrings("One", app.series.episodes[0].title);
}

/// A Brain with TMDb: Movies Studios + Series Networks alongside their Lists (Popular kept there).
const STUDIOS_NETWORKS_DISCOVERY =
    \\{"categories":[
    \\  {"id":"trending_movies","label":"Trending Now","group":"list","section":"movies"},
    \\  {"id":"popular_movies","label":"Popular Movies","group":"list","section":"movies"},
    \\  {"id":"genre:movie:53","label":"Thriller","group":"genre","section":"movies"},
    \\  {"id":"studio:movie:41077","label":"A24","group":"studio","section":"movies"},
    \\  {"id":"studio:movie:90733","label":"NEON","group":"studio","section":"movies"},
    \\  {"id":"studio:movie:127929|43","label":"Searchlight","group":"studio","section":"movies"},
    \\  {"id":"trending_tv","label":"Trending Shows","group":"list","section":"tv"},
    \\  {"id":"popular_tv","label":"Popular Shows","group":"list","section":"tv"},
    \\  {"id":"genre:tv:18","label":"Drama","group":"genre","section":"tv"},
    \\  {"id":"network:tv:49|3186","label":"HBO","group":"network","section":"tv"},
    \\  {"id":"network:tv:2552","label":"Apple TV","group":"network","section":"tv"}
    \\]}
;

/// The same Brain without TMDb: it serves no Studios / Networks groups.
const NO_TMDB_DISCOVERY =
    \\{"categories":[
    \\  {"id":"popular_movies","label":"Popular Movies","group":"list","section":"movies"},
    \\  {"id":"popular_tv","label":"Popular Shows","group":"list","section":"tv"}
    \\]}
;

test "Movies promote Studios and Series promote Networks in slot 3, with Popular kept in Lists" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setDiscoveryJson(STUDIOS_NETWORKS_DISCOVERY);
    var buf: [96]u8 = undefined;

    app.section = .movies;
    const movie_tabs = [_][]const u8{ "Continue Watching", "Trending", "Studios", "Genres", "Lists", "History" };
    for (movie_tabs, 0..) |want, i| try std.testing.expectEqualStrings(want, app.tabLabel(@fromBackingInt(@intCast(i))));
    try std.testing.expect(app.tabHasCategoryStrip(.popular));
    try std.testing.expect(!app.tabHasCategoryStrip(.trending));
    try std.testing.expectEqual(@as(usize, 3), app.categoryCount(.popular));
    try std.testing.expectEqualStrings("studio", app.categoryNoun(.popular));
    app.tab = .popular;
    try std.testing.expectEqualStrings("studio:movie:41077", app.desiredFeedKey(&buf));
    try std.testing.expectEqualStrings("A24", app.selectedCategory(.popular).?.label);
    try std.testing.expectEqualStrings("Left / Right  Switch studio", app.browseCopy(.popular).switch_hint);
    try std.testing.expectEqualStrings("This studio’s films arrive from your Velvet Brain in a moment.", app.browseCopy(.popular).waiting_sub);
    try std.testing.expectEqualStrings("Try another studio.", app.browseCopy(.popular).empty_sub);
    app.tab = .trending;
    try std.testing.expectEqualStrings("trending_movies", app.desiredFeedKey(&buf));
    var has_popular_movies = false;
    var lists = app.categories(.lists);
    while (lists.next()) |c| has_popular_movies = has_popular_movies or std.mem.eql(u8, c.id, "popular_movies");
    try std.testing.expect(has_popular_movies);

    app.section = .tv_shows;
    const series_tabs = [_][]const u8{ "Continue Watching", "Trending", "Networks", "Genres", "Lists", "History" };
    for (series_tabs, 0..) |want, i| try std.testing.expectEqualStrings(want, app.tabLabel(@fromBackingInt(@intCast(i))));
    try std.testing.expectEqual(@as(usize, 2), app.categoryCount(.popular));
    app.tab = .popular;
    try std.testing.expectEqualStrings("network:tv:49|3186", app.desiredFeedKey(&buf));
    try std.testing.expectEqualStrings("HBO", app.selectedCategory(.popular).?.label);
    try std.testing.expectEqualStrings("Left / Right  Switch network", app.browseCopy(.popular).switch_hint);
    try std.testing.expectEqualStrings("This network’s shows arrive from your Velvet Brain in a moment.", app.browseCopy(.popular).waiting_sub);
    try std.testing.expectEqualStrings("Try another network.", app.browseCopy(.popular).empty_sub);
    var has_popular_tv = false;
    lists = app.categories(.lists);
    while (lists.next()) |c| has_popular_tv = has_popular_tv or std.mem.eql(u8, c.id, "popular_tv");
    try std.testing.expect(has_popular_tv);

    // Genres / Lists name their own tier too; plain tabs keep the generic copy.
    try std.testing.expectEqualStrings("Left / Right  Switch genre", app.browseCopy(.genres).switch_hint);
    try std.testing.expectEqualStrings("Try another list.", app.browseCopy(.lists).empty_sub);
    try std.testing.expectEqualStrings("Try another tab, genre or list.", app.browseCopy(.trending).empty_sub);

    // Anime keeps its own promotions (no studio/season data here: plain tabs).
    app.section = .anime;
    try std.testing.expectEqualStrings("Trending", app.tabLabel(.trending));
    try std.testing.expectEqualStrings("Popular", app.tabLabel(.popular));
}

test "Studios / Networks fall back to Popular when the Brain has no TMDb shelves" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    var buf: [96]u8 = undefined;
    // Before discovery: built-in defaults carry the shelves, but tabs promote only from a Brain's catalog.
    for ([_]types.Section{ .movies, .tv_shows }) |sec| {
        app.section = sec;
        app.tab = .popular;
        try std.testing.expectEqualStrings("Popular", app.tabLabel(.popular));
        try std.testing.expect(!app.tabHasCategoryStrip(.popular));
    }
    try app.setDiscoveryJson(NO_TMDB_DISCOVERY);
    app.section = .movies;
    try std.testing.expectEqualStrings("Popular", app.tabLabel(.popular));
    try std.testing.expectEqualStrings("popular_movies", app.desiredFeedKey(&buf));
    app.section = .tv_shows;
    try std.testing.expectEqualStrings("Popular", app.tabLabel(.popular));
    try std.testing.expectEqualStrings("popular_tv", app.desiredFeedKey(&buf));
    try std.testing.expectEqualStrings("Left / Right  Switch category", app.browseCopy(.popular).switch_hint);
}

test "late discovery swaps an open Popular tab to its Studios shelf and back without stale feeds" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.up);
    app.onDpad(.right);
    app.onDpad(.right); // Popular (no discovery yet)
    try std.testing.expectEqual(types.FilterTab.popular, app.tab);
    try expectCmd(&app, "\"feed\":\"trending_movies\"");
    try expectCmd(&app, "\"feed\":\"popular_movies\"");
    drainCmds(&app);

    try app.setDiscoveryJson(STUDIOS_NETWORKS_DISCOVERY);
    try std.testing.expectEqualStrings("Studios", app.tabLabel(app.tab));
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"studio:movie:41077\",\"page\":1,\"append\":false,");

    // A Brain without TMDb (e.g. after switching brains) restores Popular and its feed.
    try app.setDiscoveryJson(NO_TMDB_DISCOVERY);
    try std.testing.expectEqualStrings("Popular", app.tabLabel(app.tab));
    try std.testing.expect(app.focus_zone != .category_strip);
    try expectCmd(&app, "\"feed\":\"popular_movies\"");
}

test "the longest addon catalog feed id the Brain sends (96 bytes) is requested and matched whole" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    // `MAX_ADDON_CATALOG_FEED_BYTES` in crates/velvet-plugins/src/addon_catalogs.rs.
    const head = "addoncat:lists:movie:";
    const longest = head ++ @as([96 - head.len - 1]u8, @splat('x')) ++ "1";
    const digested = "addoncat:lists:movie:~0123456789abcdef0123456789abcdef";
    try app.setDiscoveryJson("{\"categories\":[" ++
        "{\"id\":\"" ++ longest ++ "\",\"label\":\"Long\",\"group\":\"list\",\"section\":\"movies\"}," ++
        "{\"id\":\"" ++ digested ++ "\",\"label\":\"Digest\",\"group\":\"list\",\"section\":\"movies\"}]}");
    app.onDpad(.up);
    for (0..8) |_| {
        if (app.tab == .lists) break;
        drainCmds(&app);
        app.onDpad(.right);
    }
    try std.testing.expectEqual(types.FilterTab.lists, app.tab);
    try expectCmd(&app, "\"feed\":\"" ++ longest ++ "\"");
    const page = try feedJson(alloc, longest, 1, false, 900, 4, "movie");
    defer alloc.free(page);
    try app.setFeedJson(page, false);
    try std.testing.expect(!app.feedPendingForCurrent());
    try std.testing.expectEqualStrings(longest, app.feed.?.id);

    app.onDpad(.down);
    app.onDpad(.right);
    try expectCmd(&app, "\"feed\":\"" ++ digested ++ "\"");
}

test "a selected addon list stays selected when an earlier addon's shelves arrive or leave" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    const trending = "{\"id\":\"trending_movies\",\"label\":\"Trending\",\"group\":\"list\",\"section\":\"movies\"}";
    const early = ",{\"id\":\"addoncat:early:movie:top\",\"label\":\"Early\",\"group\":\"list\",\"section\":\"movies\"}";
    const late = ",{\"id\":\"addoncat:late:movie:top\",\"label\":\"Late\",\"group\":\"list\",\"section\":\"movies\"}";
    try app.setDiscoveryJson("{\"categories\":[" ++ trending ++ late ++ "]}");
    app.onDpad(.up);
    for (0..8) |_| {
        if (app.tab == .lists) break;
        app.onDpad(.right);
    }
    try std.testing.expectEqual(types.FilterTab.lists, app.tab);
    app.onDpad(.down);
    drainCmds(&app);
    app.onDpad(.right);
    try expectCmd(&app, "\"feed\":\"addoncat:late:movie:top\"");
    const page = try feedJson(alloc, "addoncat:late:movie:top", 1, false, 900, 4, "movie");
    defer alloc.free(page);
    try app.setFeedJson(page, false);
    try std.testing.expectEqual(@as(usize, 1), app.list_idx);

    // The earlier addon warms up: same shelf, one place further, nothing to load.
    drainCmds(&app);
    try app.setDiscoveryJson("{\"categories\":[" ++ trending ++ early ++ late ++ "]}");
    try std.testing.expectEqual(@as(usize, 2), app.list_idx);
    try std.testing.expectEqualStrings("addoncat:late:movie:top", app.activeRail().?.id);
    try std.testing.expect(app.popCommand() == null);

    // And back again when it goes.
    try app.setDiscoveryJson("{\"categories\":[" ++ trending ++ late ++ "]}");
    try std.testing.expectEqual(@as(usize, 1), app.list_idx);
    try std.testing.expectEqualStrings("addoncat:late:movie:top", app.activeRail().?.id);
    try std.testing.expect(app.popCommand() == null);

    // Its own addon goes: the last list left is selected and loaded.
    try app.setDiscoveryJson("{\"categories\":[" ++ trending ++ "]}");
    try std.testing.expectEqual(@as(usize, 0), app.list_idx);
    try expectCmd(&app, "\"feed\":\"trending_movies\"");
}

test "Back climbs one tier at a time on Movies Studios (A24) and Series Networks (HBO)" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    try app.setDiscoveryJson(STUDIOS_NETWORKS_DISCOVERY);
    var key_buf: [96]u8 = undefined;

    // ---- Movies -> Studios: NEON, then grid.
    app.onDpad(.up);
    app.onDpad(.right);
    app.onDpad(.right);
    try std.testing.expectEqualStrings("Studios", app.tabLabel(app.tab));
    app.onDpad(.down); // tier 2: the studio strip
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqualStrings("A24", app.selectedCategory(app.tab).?.label);
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.popular_strip_idx);
    try std.testing.expectEqualStrings("NEON", app.selectedCategory(app.tab).?.label);
    drainCmds(&app);
    try std.testing.expectEqualStrings("studio:movie:90733", app.desiredFeedKey(&key_buf));
    const films = try feedJson(alloc, "studio:movie:90733", 1, false, 700, 14, "movie");
    defer alloc.free(films);
    try app.setFeedJson(films, false);
    app.onDpad(.down); // tier 3: the grid
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.down);
    const focused_before = app.focused_item_idx;
    app.onDpad(.back); // 3 -> 2: back on NEON, nothing reloads
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 1), app.popular_strip_idx);
    try std.testing.expectEqual(focused_before, app.focused_item_idx);
    try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());
    app.onDpad(.back); // 2 -> 1
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.back); // 1 -> drawer
    try std.testing.expectEqual(types.FocusZone.drawer, app.focus_zone);

    // ---- Drawer -> TV Shows: the strip selection resets to HBO, slot 3 is Networks.
    app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.tv_shows, app.section);
    try std.testing.expectEqual(@as(usize, 0), app.popular_strip_idx);
    try std.testing.expectEqual(types.FilterTab.popular, app.tab);
    try std.testing.expectEqualStrings("Networks", app.tabLabel(app.tab));
    try expectCmd(&app, "{\"cmd\":\"load_feed\",\"feed\":\"network:tv:49|3186\",\"page\":1,\"append\":false,");
    drainCmds(&app);
    if (app.focus_zone != .top_tabs) app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.down); // tier 2: network strip on HBO
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqualStrings("HBO", app.selectedCategory(app.tab).?.label);
    const shows = try feedJson(alloc, "network:tv:49|3186", 1, false, 900, 14, "series");
    defer alloc.free(shows);
    try app.setFeedJson(shows, false);
    app.onDpad(.down); // tier 3
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try std.testing.expectEqualStrings("HBO", app.selectedCategory(app.tab).?.label);
    app.onDpad(.back);
    try std.testing.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
}

fn drainCount(app: *state.AppState, needle: []const u8) usize {
    var n: usize = 0;
    while (app.popCommand()) |c| {
        if (std.mem.find(u8, c, needle) != null) n += 1;
        app.allocator.free(c);
    }
    return n;
}

fn drainHas(app: *state.AppState, needle: []const u8) bool {
    var found = false;
    while (app.popCommand()) |c| {
        if (std.mem.find(u8, c, needle) != null) found = true;
        app.allocator.free(c);
    }
    return found;
}

test "discovery that promotes Studios while Details is open reloads the shelf on Back" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.up);
    app.onDpad(.right);
    app.onDpad(.right); // Popular, before any discovery
    const popular = try feedJson(alloc, "popular_movies", 1, false, 300, 12, "movie");
    defer alloc.free(popular);
    try app.setFeedJson(popular, false);
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.long_select); // Details over Browse
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    drainCmds(&app);

    try app.setDiscoveryJson(STUDIOS_NETWORKS_DISCOVERY);
    try std.testing.expect(!drainHas(&app, "load_feed")); // nothing loads under Details
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);

    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expectEqualStrings("Studios", app.tabLabel(app.tab));
    try std.testing.expect(drainHas(&app, "\"feed\":\"studio:movie:41077\""));
    // Consumed once: the next Details round-trip doesn't reload again.
    try std.testing.expect(!app.browse_feed_stale);
}

// =============================================================================
// Wave 2A: Living-Room Cinema Craft
// =============================================================================

const WAVE2A_CHAPTERS_JSON =
    \\{"chapters":[{"start":0.0,"title":"Prologue"},{"start":312.5,"title":""},{"start":620.0,"title":"Chapter 03"},
    \\{"start":640.0,"title":"The Heist"},{"start":905.0,"title":"00:15:05.000"},{"start":1800.0,"title":"Night Drive"},
    \\{"start":3600.0,"title":"Dawn"}],
    \\"print":"4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux","print_verified":true}
;

const WAVE2A_EMPTY_INFO_JSON = "{\"chapters\":[],\"print\":null,\"print_verified\":false}";

/// Pops queued commands, skipping non-seek ones (caption rects, overlay state), until the next
/// seek command; it must contain `needle`. Keeps seek ordering strict.
fn expectNextSeek(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"cmd\":\"seek\"") == null) continue;
        if (std.mem.find(u8, cmd, needle) == null) {
            std.debug.print("expected seek containing {s}, got {s}\n", .{ needle, cmd });
            return error.UnexpectedCommand;
        }
        return;
    }
    std.debug.print("expected seek containing {s}, queue empty\n", .{needle});
    return error.ExpectedCommand;
}

/// Drives the exact tap-ladder, hold-scrub and FF/RW sequences and records every displayed
/// position and every seek command, so runs with and without chapters can be compared byte for byte.
fn wave2aSeekTranscript(alloc: std.mem.Allocator, info_json: []const u8, dur_secs: f32) ![]u8 {
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 600.0, dur_secs, "Heat", "4K");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(info_json);
    // Only ever called for files where Chapter Snap must stay out of the way.
    try std.testing.expect(!app.chapterSnapEnabled());
    drainCmds(&app);

    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(alloc);
    const Rec = struct {
        fn step(a: *state.AppState, o: *std.ArrayList(u8)) !void {
            try o.print(a.allocator, "pos={d:.3} pending={d}\n", .{ a.playback.displayPosSecs(a.seek_step), a.playback.pendingDeltaSecs(a.seek_step) });
            while (a.popCommand()) |c| {
                defer a.allocator.free(c);
                if (std.mem.find(u8, c, "\"cmd\":\"seek\"") != null) try o.print(a.allocator, "{s}\n", .{c});
            }
        }
    };

    // D-pad tap ladder: five taps forward, one back, then the commit window.
    for (0..5) |_| {
        app.onDpad(.right);
        app.update(0.15);
        try Rec.step(&app, &out);
    }
    app.onDpad(.left);
    try Rec.step(&app, &out);
    for (0..16) |_| app.update(0.05);
    try Rec.step(&app, &out);

    // D-pad hold: continuous fixed seek_step scrubbing in both directions.
    app.onDpadRepeat(.right, false);
    try Rec.step(&app, &out);
    for (0..4) |_| {
        app.onDpadRepeat(.right, true);
        try Rec.step(&app, &out);
    }
    for (0..30) |_| app.update(0.05);
    app.onDpadRepeat(.left, false);
    try Rec.step(&app, &out);
    for (0..3) |_| {
        app.onDpadRepeat(.left, true);
        try Rec.step(&app, &out);
    }
    for (0..30) |_| app.update(0.05);

    // Dedicated FF / RW: taps, then a hold, then rewind taps.
    for (0..2) |_| {
        app.onSeekInput(1, false);
        try Rec.step(&app, &out);
    }
    for (0..3) |_| {
        app.onSeekInput(1, true);
        try Rec.step(&app, &out);
    }
    for (0..30) |_| app.update(0.05);
    for (0..3) |_| {
        app.onSeekInput(-1, false);
        try Rec.step(&app, &out);
    }
    for (0..20) |_| app.update(0.05);
    try Rec.step(&app, &out);
    return out.toOwnedSlice(alloc);
}

/// `n` evenly spaced chapters (`every` seconds apart) as a playback-info payload.
fn denseChaptersJson(alloc: std.mem.Allocator, n: usize, every: f32) ![]u8 {
    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(alloc);
    try out.appendSlice(alloc, "{\"chapters\":[");
    for (0..n) |i| {
        if (i > 0) try out.append(alloc, ',');
        try out.print(alloc, "{{\"start\":{d:.1},\"title\":\"\"}}", .{@as(f32, @floatFromInt(i)) * every});
    }
    try out.appendSlice(alloc, "],\"print\":null,\"print_verified\":false}");
    return out.toOwnedSlice(alloc);
}

test "Chapter Snap guardrail: dense auto-chapters never snap (tap ladder, hold scrub, FF/RW byte-identical)" {
    const alloc = std.testing.allocator;
    const plain = try wave2aSeekTranscript(alloc, WAVE2A_EMPTY_INFO_JSON, 7200.0);
    defer alloc.free(plain);
    // More than 64 chapters (every 30 s), crossing 620 / 630 / ... on every scrub.
    const many_json = try denseChaptersJson(alloc, 240, 30.0);
    defer alloc.free(many_json);
    const many = try wave2aSeekTranscript(alloc, many_json, 7200.0);
    defer alloc.free(many);
    try std.testing.expectEqualStrings(plain, many);
    // 64 or fewer, but under 90 s on average (48 chapters over 7200 s is 150 s; 48 over 4000 s
    // is 83 s): no snapping either. The shorter runtime keeps every target well inside it.
    const sparse_json = try denseChaptersJson(alloc, 48, 83.0);
    defer alloc.free(sparse_json);
    const plain_short = try wave2aSeekTranscript(alloc, WAVE2A_EMPTY_INFO_JSON, 4000.0);
    defer alloc.free(plain_short);
    const short = try wave2aSeekTranscript(alloc, sparse_json, 4000.0);
    defer alloc.free(short);
    try std.testing.expectEqualStrings(plain_short, short);

    // ...and both are the existing fixed increments (never snapped to the 620 / 640 / 905 chapter starts).
    try std.testing.expect(std.mem.find(u8, plain, "\"secs\":780.00,\"relative\":false") != null);
    try std.testing.expect(std.mem.find(u8, plain, "\"secs\":810.00,\"relative\":false") != null);
    try std.testing.expect(std.mem.find(u8, plain, "\"secs\":855.00,\"relative\":false") != null);
    try std.testing.expect(std.mem.find(u8, plain, "\"secs\":620.00") == null);
    try std.testing.expect(std.mem.find(u8, plain, "\"secs\":905.00") == null);
    try std.testing.expect(std.mem.count(u8, plain, "\"cmd\":\"seek\"") >= 12);
}

test "Chapter Snap: no chapters (or one, or a short clip) means no chapter chrome anywhere" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 600.0, 7200.0, "Heat", "4K");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(WAVE2A_EMPTY_INFO_JSON);

    var ticks: [types.MAX_CHAPTER_TICKS]f32 = undefined;
    var order_buf: [types.OsdControl.count - 1]types.OsdControl = undefined;
    const Check = struct {
        fn none(a: *state.AppState, t: *[types.MAX_CHAPTER_TICKS]f32, ob: *[types.OsdControl.count - 1]types.OsdControl) !void {
            try std.testing.expect(!a.chaptersUsable());
            try std.testing.expectEqual(@as(usize, 0), a.scrubTicks(t));
            const order = a.osdControlOrder(ob);
            try std.testing.expectEqual(@as(usize, 5), order.len);
            for (order) |c| try std.testing.expect(c != .chapters);
        }
    };
    try Check.none(&app, &ticks, &order_buf);

    // OSD-open caption floor stays at 868 and Audio -> Right lands on Sources, exactly as before.
    app.onDpad(.down); // play_pause
    app.onDpad(.right); // subtitles
    app.onDpad(.right); // audio
    app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.sources, app.playback.osd_control);
    try std.testing.expectEqual(@as(u8, 1), app.last_caption_safe_state);
    try std.testing.expectEqual(@as(i32, 868), app.last_caption_safe_bottom);

    // Media keys do nothing without chapters.
    drainCmds(&app);
    app.onDpad(.media_next);
    app.onDpad(.media_prev);
    try std.testing.expect(!drainHas(&app, "\"cmd\":\"seek\""));

    // A single chapter is not a chapter list.
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson("{\"chapters\":[{\"start\":0.0,\"title\":\"Main\"}],\"print\":null,\"print_verified\":false}");
    try Check.none(&app, &ticks, &order_buf);

    // Chapters on a clip under two minutes stay hidden too.
    app.setPlaybackState(true, false, 10.0, 90.0, "Clip", "HD");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson("{\"chapters\":[{\"start\":0.0,\"title\":\"A\"},{\"start\":30.0,\"title\":\"B\"}]}");
    try Check.none(&app, &ticks, &order_buf);
}

test "Chapter Snap: ticks prefer playback-info chapters (<= 16), episodic queue ticks keep working without them" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    const queue_json =
        \\{"active":true,"series_id":"al:154587","show_title":"Frieren","is_anime":true,
        \\"current_season":1,"current_episode":8,"episode_title":"The Slayer","credits_window_secs":90.0,
        \\"ticks":[0.066,0.128,0.500,0.903],"segments_settled":true,"seekable":true}
    ;
    try app.setPlaybackQueueJson(queue_json);
    app.setPlaybackState(true, false, 300.0, 1440.0, "Frieren", "1080p");

    var ticks: [types.MAX_CHAPTER_TICKS]f32 = undefined;
    // Settings › Playback › Chapters is Off by default: no chapter ticks of either kind.
    try std.testing.expectEqual(@as(usize, 0), app.scrubTicks(&ticks));
    app.chapters_enabled = true;
    try std.testing.expectEqual(@as(usize, 4), app.scrubTicks(&ticks));
    try std.testing.expectApproxEqAbs(@as(f32, 0.5), ticks[2], 0.0001);

    try app.setPlaybackInfoJson("{\"chapters\":[{\"start\":0.0,\"title\":\"\"},{\"start\":360.0,\"title\":\"\"},{\"start\":720.0,\"title\":\"\"}]}");
    try std.testing.expectEqual(@as(usize, 2), app.scrubTicks(&ticks)); // the 0.0 start is filtered at the bar end
    try std.testing.expectApproxEqAbs(@as(f32, 0.25), ticks[0], 0.0001);
    try std.testing.expectApproxEqAbs(@as(f32, 0.5), ticks[1], 0.0001);

    // More than 16 chapters: the pill and list still work, but no ticks.
    var buf: std.ArrayList(u8) = .empty;
    defer buf.deinit(alloc);
    try buf.appendSlice(alloc, "{\"chapters\":[");
    for (0..20) |i| {
        if (i > 0) try buf.append(alloc, ',');
        try buf.print(alloc, "{{\"start\":{d}.0,\"title\":\"\"}}", .{i * 60});
    }
    try buf.appendSlice(alloc, "]}");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(buf.items);
    try std.testing.expect(app.chaptersUsable());
    try std.testing.expectEqual(@as(usize, 0), app.scrubTicks(&ticks));
    var label_buf: [64]u8 = undefined;
    try std.testing.expectEqualStrings("Chapter 6 of 20", app.chapterPillLabel(app.currentChapterIndex(), &label_buf));
}

test "Chapter Snap: Chapters control sits between Audio and Sources and opens a rail list focused on the current chapter" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 700.0, 7200.0, "Heat", "4K");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(WAVE2A_CHAPTERS_JSON);

    var order_buf: [types.OsdControl.count - 1]types.OsdControl = undefined;
    const order = app.osdControlOrder(&order_buf);
    const expected = [_]types.OsdControl{ .play_pause, .subtitles, .audio, .chapters, .sources, .stop };
    try std.testing.expectEqualSlices(types.OsdControl, &expected, order);
    try std.testing.expectEqual(@as(usize, 3), app.currentChapterIndex()); // "The Heist" (640 s)
    var label_buf: [64]u8 = undefined;
    try std.testing.expectEqualStrings("The Heist", app.chapterPillLabel(3, &label_buf));
    try std.testing.expectEqualStrings("Chapter 3 of 7", app.chapterPillLabel(2, &label_buf));
    try std.testing.expectEqualStrings("Chapter 2", app.chapterListLabel(1, &label_buf));

    // Chaptered files lift OSD-open captions clear of the pill.
    app.onDpad(.down); // play_pause
    app.onDpad(.right); // subtitles
    app.onDpad(.right); // audio
    app.onDpad(.right); // chapters
    try std.testing.expectEqual(types.OsdControl.chapters, app.playback.osd_control);
    try std.testing.expectEqual(@as(i32, 830), app.last_caption_safe_bottom);
    app.onDpad(.right);
    try std.testing.expectEqual(types.OsdControl.sources, app.playback.osd_control);
    app.onDpad(.left);
    try std.testing.expectEqual(types.OsdControl.chapters, app.playback.osd_control);

    // OK opens the chapters rail on the current chapter; Up/Down stop at the ends.
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expect(app.playback_rail.chapters);
    try std.testing.expectEqual(types.FocusZone.playback_rail_list, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 3), app.playback_rail.selected_idx);
    for (0..10) |_| app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 6), app.playback_rail.selected_idx);
    for (0..10) |_| app.onDpad(.up);
    try std.testing.expectEqual(@as(usize, 0), app.playback_rail.selected_idx);

    // Back closes without seeking and returns focus to the Chapters pill; so does Left.
    app.onDpad(.back);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expectEqual(types.FocusZone.playback_osd, app.focus_zone);
    try std.testing.expectEqual(types.OsdControl.chapters, app.playback.osd_control);
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expect(!drainHas(&app, "\"cmd\":\"seek\""));
    app.onDpad(.select);
    try std.testing.expect(app.playback_rail.open and app.playback_rail.chapters);
    app.onDpad(.left);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expectEqual(types.OsdControl.chapters, app.playback.osd_control);
    try std.testing.expect(!drainHas(&app, "\"cmd\":\"seek\""));

    // OK on a row jumps to its start, closes, and leaves the OSD awake on the scrub bar.
    app.onDpad(.select);
    app.onDpad(.down);
    app.onDpad(.down); // "Night Drive" (1800 s)
    app.onDpad(.select);
    try std.testing.expect(!app.playback_rail.open);
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    try std.testing.expect(app.isOsdVisible());
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":1800.000,\"relative\":false");
    try std.testing.expectEqual(@as(usize, 5), app.currentChapterIndex());

    // Chapters vanishing (item change reset) moves focus off the pill.
    app.playback.osd_control = .chapters;
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(WAVE2A_EMPTY_INFO_JSON);
    try std.testing.expectEqual(types.OsdControl.audio, app.playback.osd_control);
}

test "Chapter Snap: media Next/Prev hop chapters, ignore repeats, commit a pending tap first and stack" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 700.0, 7200.0, "Heat", "4K");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(WAVE2A_CHAPTERS_JSON);
    app.onDpad(.back); // OSD hidden: a hop wakes it on the scrub bar
    try std.testing.expect(!app.isOsdVisible());
    drainCmds(&app);

    app.onDpad(.media_next);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":905.000,\"relative\":false");
    try std.testing.expect(app.isOsdVisible());
    try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
    // Stacks from the settle target, not the stale player position.
    app.setPlaybackState(true, false, 702.0, 7200.0, "Heat", "4K");
    app.onDpad(.media_next);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":1800.000,\"relative\":false");
    // Repeats are ignored.
    app.onDpadRepeat(.media_next, true);
    try std.testing.expect(!drainHas(&app, "\"cmd\":\"seek\""));
    // Prev at 0 s into "Night Drive" goes to the previous chapter start.
    app.onDpad(.media_prev);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":905.000,\"relative\":false");

    // More than 3 s into a chapter, Prev restarts it.
    for (0..30) |_| app.update(0.05);
    app.setPlaybackState(true, false, 1000.0, 7200.0, "Heat", "4K");
    drainCmds(&app);
    app.onDpad(.media_prev);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":905.000,\"relative\":false");
    for (0..30) |_| app.update(0.05);
    app.setPlaybackState(true, false, 907.0, 7200.0, "Heat", "4K");
    drainCmds(&app);
    app.onDpad(.media_prev);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":640.000,\"relative\":false");

    // A pending tap-skip commits first, and the hop stacks from its target.
    for (0..30) |_| app.update(0.05);
    app.setPlaybackState(true, false, 880.0, 7200.0, "Heat", "4K");
    drainCmds(&app);
    app.onDpad(.right);
    app.onDpad(.right); // +30 s pending -> 910 (inside the 905 chapter)
    app.onDpad(.media_next);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":910.00,\"relative\":false");
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":1800.000,\"relative\":false");
    try std.testing.expect(!app.playback.skip_active);

    // Prev in the first chapter goes to 0; Next in the last chapter does nothing.
    for (0..30) |_| app.update(0.05);
    app.setPlaybackState(true, false, 1.0, 7200.0, "Heat", "4K");
    drainCmds(&app);
    app.onDpad(.media_prev);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":0.000,\"relative\":false");
    for (0..30) |_| app.update(0.05);
    app.setPlaybackState(true, false, 4000.0, 7200.0, "Heat", "4K");
    drainCmds(&app);
    app.onDpad(.media_next);
    try std.testing.expect(!drainHas(&app, "\"cmd\":\"seek\""));
    // ...but a pending tap there still lands where the viewer pointed, and nothing more.
    app.onDpad(.right);
    app.onDpad(.right); // +30 s pending -> 4030
    app.onDpad(.media_next);
    try expectNextSeek(&app, "\"cmd\":\"seek\",\"secs\":4030.00,\"relative\":false");
    try std.testing.expect(!drainHas(&app, "\"cmd\":\"seek\""));
    try std.testing.expect(!app.playback.skip_active);

    try std.testing.expectEqual(types.DpadAction.media_next, types.DpadAction.fromCode(10).?);
    try std.testing.expectEqual(types.DpadAction.media_prev, types.DpadAction.fromCode(11).?);
}

test "playback info parse: dedupe, cap at 128, generic titles, 48-char clamp, print" {
    const alloc = std.testing.allocator;
    var info = try json_parse.parsePlaybackInfo(alloc,
        \\{"chapters":[{"start":0.0,"title":"Prologue"},{"start":0.3,"title":"dup"},{"start":-5,"title":"neg"},
        \\{"start":312.5,"title":"Chapter 02"},{"start":400.0,"title":"00:06:40.000"},{"start":500.0,"title":"第三章"},
        \\{"start":600.0,"title":"  An Extraordinarily Long Chapter Title That Keeps Going Past The Limit  "},
        \\{"start":700.0,"title":"Chapter 7: The Return"}],
        \\"print":" 4K · HDR10 · DTS-HD MA 5.1 ","print_verified":true}
    );
    defer info.deinit(alloc);
    try std.testing.expectEqual(@as(usize, 6), info.chapters.len);
    try std.testing.expectEqualStrings("Prologue", info.chapters[0].title);
    try std.testing.expectEqual(@as(usize, 0), info.chapters[1].title.len); // "Chapter 02"
    try std.testing.expectEqual(@as(usize, 0), info.chapters[2].title.len); // timecode
    try std.testing.expectEqual(@as(usize, 0), info.chapters[3].title.len); // outside the Latin atlas
    const long = info.chapters[4].title;
    try std.testing.expect(std.mem.endsWith(u8, long, "…"));
    try std.testing.expectEqual(@as(usize, 48), try std.unicode.utf8CountCodepoints(long));
    try std.testing.expectEqualStrings("Chapter 7: The Return", info.chapters[5].title);
    try std.testing.expectEqualStrings("4K · HDR10 · DTS-HD MA 5.1", info.print.?);
    try std.testing.expect(info.print_verified);

    for ([_][]const u8{ "", "   ", "Chapter 1", "chapter 01", "Chapter", "Chapter #12", "00:12:30.000", "7", "1:02:03" }) |g| {
        try std.testing.expect(types.isGenericChapterTitle(g));
    }
    for ([_][]const u8{ "Prologue", "Chapter 7: The Return", "Chapters of Life", "1984", "Amélie’s Café" }) |n| {
        // "1984" is numeric-only and reads as generic by design; everything else is a name.
        if (std.mem.eql(u8, n, "1984")) continue;
        try std.testing.expect(!types.isGenericChapterTitle(n));
    }

    // Cap at 128 chapters.
    var buf: std.ArrayList(u8) = .empty;
    defer buf.deinit(alloc);
    try buf.appendSlice(alloc, "{\"chapters\":[");
    for (0..140) |i| {
        if (i > 0) try buf.append(alloc, ',');
        try buf.print(alloc, "{{\"start\":{d}.0}}", .{i * 10});
    }
    try buf.appendSlice(alloc, "],\"print\":null}");
    var capped = try json_parse.parsePlaybackInfo(alloc, buf.items);
    defer capped.deinit(alloc);
    try std.testing.expectEqual(@as(usize, types.MAX_PLAYBACK_CHAPTERS), capped.chapters.len);
    try std.testing.expectEqual(@as(?[]u8, null), capped.print);
}

test "playback info is cleared when playback stops" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 700.0, 7200.0, "Heat", "4K");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(WAVE2A_CHAPTERS_JSON);
    try std.testing.expect(app.chaptersUsable());
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try std.testing.expectEqual(@as(usize, 0), app.chapters().len);
    try std.testing.expectEqual(@as(?[]u8, null), app.playback_info.print);
}

fn wave2aLightHouse(app: *state.AppState) void {
    for (0..251) |_| app.update(0.1);
}

test "House Lights: arms after 25 s paused with no input, hides captions, fades on the spec curve" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
    drainCmds(&app);

    for (0..240) |_| app.update(0.1); // 24 s
    try std.testing.expect(!app.houseLightsLit());
    // The arm countdown needs only the shell's slow wall-clock tick, never 60 fps.
    try std.testing.expect(!app.needsNextFrame());
    try std.testing.expect(app.wantsLowRateFrames());
    app.onDpad(.down); // any input restarts the timer
    for (0..240) |_| app.update(0.1);
    try std.testing.expect(!app.houseLightsLit());
    var frames: usize = 0;
    while (!app.houseLightsLit() and frames < 20) : (frames += 1) app.update(0.1);
    try std.testing.expect(app.houseLightsLit());
    try std.testing.expect(frames >= 9 and frames <= 11); // 25 s after the last input
    try std.testing.expectEqual(@as(u8, 6), app.last_caption_safe_state);
    try std.testing.expect(drainHas(&app, "\"osd_visible\":false,\"hidden\":true"));

    // Veil 1200 ms cubic in-out; text over the last 800 ms; OSD chrome out in 200 ms.
    for (0..5) |_| app.update(0.1); // 0.6 s after lighting (lit frame + 5)
    try std.testing.expectApproxEqAbs(@as(f32, 0.5), app.house_veil.level, 0.01);
    try std.testing.expectApproxEqAbs(@as(f32, 0.0625), app.house_text.level, 0.01);
    try std.testing.expectEqual(@as(f32, 1.0), app.house_chrome.level);
    for (0..10) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 1.0), app.house_veil.level);
    try std.testing.expectEqual(@as(f32, 1.0), app.house_text.level);
    try std.testing.expect(!app.transparentPlayback());
    // Lit and settled: the drift rides the slow tick.
    try std.testing.expect(!app.needsNextFrame());
    try std.testing.expect(app.wantsLowRateFrames());
    const d0 = app.house_drift_secs;
    app.update(0.1);
    try std.testing.expect(app.house_drift_secs > d0);
}

test "House Lights: the slow tick arms on wall time and costs no full-rate frames" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
    drainCmds(&app);
    // The OSD settles, then the shell ticks every 250 ms with the real elapsed time.
    for (0..10) |_| app.update(0.1);
    var ticks: usize = 0;
    while (!app.houseLightsLit() and ticks < 200) : (ticks += 1) {
        try std.testing.expect(!app.needsNextFrame());
        try std.testing.expect(app.wantsLowRateFrames());
        app.update(0.25);
    }
    // 25 s of wall time, not 25 s of clamped 100 ms steps (which would take 250 ticks).
    try std.testing.expect(ticks >= 95 and ticks <= 97);
    // Lighting fades at full rate, then drops back to the slow tick.
    try std.testing.expect(app.needsNextFrame());
    for (0..20) |_| app.update(0.1);
    try std.testing.expect(!app.needsNextFrame());
    try std.testing.expect(app.wantsLowRateFrames());
    // Playing again: steady OSD auto-hide rides the 4 Hz slow tick (never 60 fps), then drops to 0 Hz once hidden.
    app.setPlaybackState(true, false, 1250.0, 3060.0, "Heat", "4K");
    for (0..10) |_| app.update(0.1);
    try std.testing.expect(!app.houseLightsLit());
    try std.testing.expect(!app.needsNextFrame());
    try std.testing.expect(app.wantsLowRateFrames());
    for (0..40) |_| app.update(0.1);
    try std.testing.expect(!app.needsNextFrame());
    try std.testing.expect(!app.wantsLowRateFrames());
    try std.testing.expect(app.transparentPlayback());
}

test "steady playback OSD rides the 4 Hz slow tick, fades out at full rate, then goes silent" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 120.0, 3600.0, "Arrival", "4K");
    // Settle the initial OSD fade-in.
    for (0..10) |_| app.update(0.05);
    try std.testing.expect(app.osd_alpha.isSettled());
    try std.testing.expect(app.playback.osd_timer > 0.0);
    // Steady OSD visible: low-rate 4 Hz tick, NOT 60 fps.
    try std.testing.expect(!app.needsNextFrame());
    try std.testing.expect(app.wantsLowRateFrames());

    // Advance on 250 ms slow ticks until the 4 s auto-hide timer expires and begins fading out.
    var ticks: usize = 0;
    while (app.playback.osd_timer > 0.0 and ticks < 20) : (ticks += 1) {
        app.update(0.25);
    }
    // 0.5 s elapsed during fade-in + 14 x 0.25 s = 4.0 s real wall time (not stretched by 100 ms clamp).
    try std.testing.expect(ticks >= 13 and ticks <= 15);
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.osd_timer);
    try std.testing.expectEqual(@as(f32, 0.0), app.osd_alpha.target);
    // Fade-out animates at full 60 fps until settled.
    try std.testing.expect(app.needsNextFrame());
    for (0..20) |_| app.update(0.05);
    try std.testing.expect(!app.needsNextFrame());
    try std.testing.expect(!app.wantsLowRateFrames());
    try std.testing.expect(app.transparentPlayback());
}

test "House Lights: never arms during skip, seek settle, rail, picker, or while playing" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.setPlaybackState(true, false, 1250.0, 3060.0, "Heat", "4K");
    wave2aLightHouse(&app);
    try std.testing.expect(!app.houseLightsLit()); // playing

    app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
    app.openPlaybackRail(.subtitles);
    wave2aLightHouse(&app);
    try std.testing.expect(!app.houseLightsLit());
    app.onDpad(.back);
    try std.testing.expect(!app.playback_rail.open);

    // A pending tap, its commit, linger and settle all hold the timer at zero.
    app.onDpad(.right);
    for (0..250) |_| app.update(0.1);
    try std.testing.expect(!app.houseLightsLit());
    for (0..30) |_| app.update(0.1);
    try std.testing.expect(app.houseLightsLit());
}

test "House Lights keys: OK resumes on scrub, Back lifts to paused OSD, Left/Right/FF/RW lift and seek on the first press, Up and media keys only lift" {
    const alloc = std.testing.allocator;
    {
        var app = state.AppState.init(alloc);
        defer app.deinit();
        app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
        app.playback.osd_control = .audio;
        wave2aLightHouse(&app);
        try std.testing.expect(app.houseLightsLit());
        drainCmds(&app);
        app.onDpad(.select);
        try std.testing.expect(!app.houseLightsLit());
        try std.testing.expect(!app.playback.paused);
        try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
        try std.testing.expectEqual(@as(u8, 1), app.last_caption_safe_state);
        try std.testing.expect(drainHas(&app, "\"cmd\":\"playback_play\""));
        app.onDpadRepeat(.select, true); // held OK repeats never toggle
        try std.testing.expect(!drainHas(&app, "playback_toggle"));
    }
    {
        var app = state.AppState.init(alloc);
        defer app.deinit();
        app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
        wave2aLightHouse(&app);
        drainCmds(&app);
        app.onDpad(.back);
        try std.testing.expect(!app.houseLightsLit());
        try std.testing.expect(app.playback.paused);
        try std.testing.expect(app.isOsdVisible());
        try std.testing.expect(app.playback.active);
        const cmds_have_play = drainHas(&app, "playback_play");
        try std.testing.expect(!cmds_have_play);
        // Lift is 180 ms ease-out.
        for (0..2) |_| app.update(0.1);
        try std.testing.expectEqual(@as(f32, 0.0), app.house_veil.level);
    }
    {
        var app = state.AppState.init(alloc);
        defer app.deinit();
        app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
        app.chapters_enabled = true;
        try app.setPlaybackInfoJson(WAVE2A_CHAPTERS_JSON);
        wave2aLightHouse(&app);
        drainCmds(&app);
        // The very first Right lifts the veil AND starts the ordinary tap ladder (+15 s rung).
        app.onDpad(.right);
        try std.testing.expect(!app.houseLightsLit());
        try std.testing.expectEqual(types.OsdControl.scrub, app.playback.osd_control);
        try std.testing.expect(app.playback.skip_active);
        try std.testing.expectEqual(@as(i32, 15), app.playback.pendingDeltaSecs(app.seek_step));
        // ...and holding it scans continuously at the fixed hold step, never swallowed.
        for (0..3) |_| app.onDpadRepeat(.right, true);
        try std.testing.expect(!app.playback.skip_active);
        try std.testing.expectEqual(@as(usize, 3), drainCount(&app, "\"cmd\":\"seek\""));

        // Left from House Lights: same thing, backwards.
        for (0..60) |_| app.update(0.1);
        wave2aLightHouse(&app);
        try std.testing.expect(app.houseLightsLit());
        drainCmds(&app);
        app.onDpad(.left);
        try std.testing.expect(!app.houseLightsLit());
        try std.testing.expect(app.playback.skip_active);
        try std.testing.expect(app.playback.pendingDeltaSecs(app.seek_step) < 0);
        for (0..2) |_| app.onDpadRepeat(.left, true);
        try std.testing.expectEqual(@as(usize, 2), drainCount(&app, "\"cmd\":\"seek\""));

        // FF / RW: the first press lifts and taps, the hold scrubs.
        for (0..60) |_| app.update(0.1);
        wave2aLightHouse(&app);
        try std.testing.expect(app.houseLightsLit());
        drainCmds(&app);
        app.onSeekInput(1, false);
        try std.testing.expect(!app.houseLightsLit());
        try std.testing.expect(app.playback.skip_active);
        app.onSeekInput(1, true);
        app.onSeekInput(1, true);
        try std.testing.expect(!app.playback.skip_active);
        try std.testing.expectEqual(@as(usize, 2), drainCount(&app, "\"cmd\":\"seek\""));
        for (0..60) |_| app.update(0.1);
        wave2aLightHouse(&app);
        try std.testing.expect(app.houseLightsLit());
        drainCmds(&app);
        app.onSeekInput(-1, false);
        try std.testing.expect(!app.houseLightsLit());
        try std.testing.expect(app.playback.skip_active);

        // Up only lifts, and its repeats stay swallowed until release.
        for (0..60) |_| app.update(0.1);
        wave2aLightHouse(&app);
        try std.testing.expect(app.houseLightsLit());
        drainCmds(&app);
        app.onDpad(.up);
        try std.testing.expect(!app.houseLightsLit());
        for (0..3) |_| app.onDpadRepeat(.up, true);
        try std.testing.expect(app.isOsdVisible());
        try std.testing.expect(!app.playback_rail.open);

        for (0..60) |_| app.update(0.1);
        wave2aLightHouse(&app);
        try std.testing.expect(app.houseLightsLit());
        drainCmds(&app);
        app.onDpad(.media_next);
        try std.testing.expect(!app.houseLightsLit());
        try std.testing.expect(!drainHas(&app, "\"cmd\":\"seek\""));
    }
    {
        // The shell resuming playback (remote Play) lifts it too.
        var app = state.AppState.init(alloc);
        defer app.deinit();
        app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
        wave2aLightHouse(&app);
        app.setPlaybackState(true, false, 1250.0, 3060.0, "Heat", "4K");
        try std.testing.expect(!app.houseLightsLit());
    }
}

test "House Lights: reduced motion uses 80 ms fades but keeps the drift" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.reduced_motion = true;
    app.setPlaybackState(true, true, 1250.0, 3060.0, "Heat", "4K");
    wave2aLightHouse(&app);
    try std.testing.expect(app.houseLightsLit());
    app.update(0.1);
    try std.testing.expectEqual(@as(f32, 1.0), app.house_veil.level);
    try std.testing.expectEqual(@as(f32, 1.0), app.house_text.level);
    const d0 = app.house_drift_secs;
    for (0..10) |_| app.update(0.1);
    try std.testing.expect(app.house_drift_secs > d0);
    app.onDpad(.back);
    app.update(0.1);
    try std.testing.expectEqual(@as(f32, 0.0), app.house_veil.level);
}

test "Credit Dark: only behind exact-credits Up Next, lifts on OSD wake / dismiss, snaps off on item change" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    const exact_queue =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
        \\"credits_window_secs":90.0,"credits_exact":true,"ended":false,
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":8}],
        \\"loaded_season":1,"episodes":[{"season":1,"episode":6,"title":"What the Water Keeps"}],
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","runtime_mins":53}}
    ;
    app.auto_play_next_enabled = false; // keep the card up without the countdown firing
    app.setPlaybackState(true, false, 2920.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(exact_queue);
    app.onDpad(.back);
    try std.testing.expect(app.isUpNextVisible());
    app.update(0.1);
    app.update(0.1);
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level); // starts 240 ms after the card
    for (0..10) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);
    try std.testing.expect(!app.transparentPlayback());

    // OSD wake lifts it within 160 ms.
    app.wakeOsd();
    app.update(0.1);
    app.update(0.1);
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level);

    // Back to the card, then Back dismisses it: lifts within 160 ms.
    app.onDpad(.back);
    try std.testing.expect(app.isUpNextVisible());
    for (0..12) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);
    app.focus_zone = .playback_up_next;
    app.onDpad(.back);
    app.update(0.1);
    app.update(0.1);
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level);

    // Item change snaps it off immediately.
    app.up_next_dismissed = false;
    app.syncUpNextVisibility(true);
    for (0..12) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);
    const ep7 =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":7,"episode_title":"Lamp Room",
        \\"credits_window_secs":90.0,"credits_exact":true,"ended":false,
        \\"next_episode":{"season":1,"episode":8,"title":"Undertow","runtime_mins":51}}
    ;
    try app.setPlaybackQueueJson(ep7);
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level);
}

test "Credit Dark: a new playback id for the same episode snaps it off" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    const queue_head =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
        \\"credits_window_secs":90.0,"credits_exact":true,"ended":false,
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","runtime_mins":53},
    ;
    app.auto_play_next_enabled = false;
    app.setPlaybackState(true, false, 2920.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(queue_head ++ "\"playback_id\":\"pb-1\"}");
    app.onDpad(.back);
    try std.testing.expect(app.isUpNextVisible());
    for (0..12) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);

    // The same playback id re-pushed (heartbeat) keeps it.
    try app.setPlaybackQueueJson(queue_head ++ "\"playback_id\":\"pb-1\"}");
    try std.testing.expectEqual(@as(f32, 1.0), app.credit_dark.level);
    // A source switch / restart of the same episode is a new playback: no carry-over.
    try app.setPlaybackQueueJson(queue_head ++ "\"playback_id\":\"pb-2\"}");
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level);
}

test "Credit Dark: heuristic credits and suppressed Up Next never dim" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    const heuristic =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":6,"episode_title":"Tide",
        \\"credits_window_secs":90.0,"credits_exact":false,"ended":false,
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","runtime_mins":53}}
    ;
    app.auto_play_next_enabled = false;
    app.setPlaybackState(true, false, 2920.0, 3000.0, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(heuristic);
    app.onDpad(.back);
    try std.testing.expect(app.isUpNextVisible());
    for (0..20) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level);

    const suppressed =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\"current_season":1,"current_episode":6,"episode_title":"Tide",
        \\"credits_window_secs":90.0,"credits_exact":true,"suppress_up_next":true,"ended":false,
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","runtime_mins":53}}
    ;
    try app.setPlaybackQueueJson(suppressed);
    for (0..20) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 0.0), app.credit_dark.level);
}

test "The Print: Source Picker slot fills after a 700 ms dwell and empties when focus moves" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setStreamsJson(
        \\{"media_id":"movie:55","title":"Whale Fall","resolve_id":7,"unsolicited":true,"elapsed_ms":88,"candidates":[
        \\ {"id":"wf1","provider":"torrentio","raw_title":"Whale.Fall.2026.2160p.REMUX.mkv","direct_url":"velvet-stream:wf1","why":1,
        \\  "print":"4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux","parsed":{"resolution":2160,"codec":"HEVC","hdr":"DV","audio":"TrueHD","channels":"7.1"}},
        \\ {"id":"wf2","provider":"torrentio","raw_title":"Whale.Fall.2026.1080p.WEB-DL.mkv","direct_url":"velvet-stream:wf2","why":2,
        \\  "print":"1080p · HDR10 · DTS 5.1 · WEB-DL","parsed":{"resolution":1080,"codec":"HEVC","hdr":"HDR10","audio":"DTS","channels":"5.1"}},
        \\ {"id":"wf3","provider":"torrentio","raw_title":"Whale.Fall.2026.720p.mkv","direct_url":"velvet-stream:wf3",
        \\  "parsed":{"resolution":720,"codec":"AVC","hdr":"SDR","audio":"AAC","channels":"2.0"}}
        \\]}
    );
    try std.testing.expect(app.source_picker.open);
    const resp = app.source_picker.response.?;
    try std.testing.expectEqualStrings("4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux", resp.candidates[0].print.?);
    try std.testing.expect(resp.candidates[0].printVerified());
    try std.testing.expect(!resp.candidates[1].printVerified());
    try std.testing.expectEqual(@as(?[]u8, null), resp.candidates[2].print);

    for (0..6) |_| app.update(0.1);
    try std.testing.expectEqual(@as(?*const types.StreamCandidate, null), app.source_picker.printCandidate());
    try std.testing.expect(app.needsNextFrame()); // the dwell is counting
    app.update(0.1);
    app.update(0.1);
    const shown = app.source_picker.printCandidate() orelse return error.ExpectedPrint;
    try std.testing.expect(shown.printVerified());
    for (0..3) |_| app.update(0.1);
    try std.testing.expectEqual(@as(f32, 1.0), app.source_picker.print_fade.level);

    // Moving focus empties the slot (100 ms out) and waits for a fresh dwell on the new row.
    app.onDpad(.down);
    app.update(0.1);
    try std.testing.expectEqual(@as(?*const types.StreamCandidate, null), app.source_picker.printCandidate());
    for (0..8) |_| app.update(0.1);
    const second = app.source_picker.printCandidate() orelse return error.ExpectedPrint;
    try std.testing.expect(!second.printVerified());
    try std.testing.expectEqualStrings("1080p · HDR10 · DTS 5.1 · WEB-DL", second.print.?);

    // A row without a Print never fills the slot.
    app.onDpad(.down);
    for (0..12) |_| app.update(0.1);
    try std.testing.expectEqual(@as(?*const types.StreamCandidate, null), app.source_picker.printCandidate());
}

test "Sub-sync: escape row sits beneath the active timed track and toggles original timing live" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 600.0, 3000.0, "Heat", "4K");
    const timed =
        \\{"audio_label":"English","subtitle_label":"English · Online","text_disabled":false,"active_is_bitmap":false,
        \\"unsupported_sub_count":0,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"loaded","external_message":"",
        \\"sync_timing":{"available":true,"original":false},"subtitle_tracks":[
        \\ {"id":"0:0","label":"English","detail":"Track 1","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false},
        \\ {"id":"ext:1","label":"English · Online","detail":"Timed to this file · +1.4s","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":true,"forced":false,"sdh":false,"external":true,"is_bitmap":false}
        \\],"audio_tracks":[{"id":"1:0","label":"English","codec":"AC-3 5.1","detail":"Track 1","lang":"en","selected":true}]}
    ;
    try app.setPlaybackTracksJson(timed);
    try std.testing.expect(app.playback.sync_timing_available);
    try std.testing.expect(!app.playback.sync_timing_original);

    var rows_buf: [state.RAIL_MAX_ROWS]state.RailSubRow = undefined;
    const rows = app.railSubtitleRows(&rows_buf);
    try std.testing.expectEqual(@as(usize, 5), rows.len);
    try std.testing.expect(rows[2] == .track and rows[2].track == 1);
    try std.testing.expect(rows[3] == .sync_timing);

    app.openPlaybackRail(.subtitles);
    try std.testing.expectEqual(@as(usize, 2), app.playback_rail.selected_idx);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 3), app.playback_rail.selected_idx);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"subtitle_timing\",\"original\":true}");
    try std.testing.expect(app.playback_rail.open);
    try std.testing.expect(app.playback.sync_timing_original);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"subtitle_timing\",\"original\":false}");
    try std.testing.expect(app.playback_rail.open);

    const embedded = try std.mem.replaceOwned(u8, alloc, timed, "\"external\":true", "\"external\":false");
    defer alloc.free(embedded);
    try app.setPlaybackTracksJson(embedded);
    try std.testing.expect(app.railTrackHasSyncRow(1));
    try std.testing.expect(!app.railTrackHasSyncRow(0));

    // Pending and unavailable tracks have no timing row.
    const untimed = try std.mem.replaceOwned(u8, alloc, timed, "\"available\":true", "\"available\":false");
    defer alloc.free(untimed);
    try app.setPlaybackTracksJson(untimed);
    const rows2 = app.railSubtitleRows(&rows_buf);
    for (rows2) |r| try std.testing.expect(r != .sync_timing);
}

test "spine scores parse and only appear when two entries can be compared" {
    const allocator = std.testing.allocator;
    var payload = try json_parse.parseSeriesPayload(allocator,
        \\{"item":{"id":"al:1","title":"Show","kind":"anime"},"work_native":true,
        \\"seasons":[{"season_number":1,"rating":8.6},{"season_number":2,"rating":9},
        \\{"season_number":3},{"season_number":4,"rating":11}]}
    );
    defer payload.deinit(allocator);
    const detail = &payload.detail;
    try std.testing.expectEqual(@as(?f32, 8.6), detail.seasons[0].rating);
    try std.testing.expectEqual(@as(?f32, 9), detail.seasons[1].rating);
    try std.testing.expectEqual(@as(?f32, null), detail.seasons[2].rating);
    try std.testing.expectEqual(@as(?f32, null), detail.seasons[3].rating);
    try std.testing.expect(types.showSpineRatings(detail.seasons, detail.work_native));
    detail.work_native = false;
    try std.testing.expect(!types.showSpineRatings(detail.seasons, detail.work_native));
    detail.work_native = true;
    detail.seasons[1].rating = null;
    try std.testing.expect(!types.showSpineRatings(detail.seasons, detail.work_native));
}

test "updateWithMotionCap prevents first-frame jump after 4 Hz idle while keeping wall time exact" {
    const allocator = std.testing.allocator;
    var app = state.AppState.init(allocator);
    defer app.deinit();
    app.grid_scroll_y.snap(0.0);
    app.grid_scroll_y.setTarget(100.0, false);
    app.updateWithMotionCap(0.25, 1.0 / 60.0);
    // Wall clock advances the full 0.25 s, while motion stays on a single 1/60 s step (~24%, not ~81%).
    try std.testing.expectApproxEqAbs(@as(f32, 0.25), app.elapsed_secs, 0.0001);
    try std.testing.expect(app.grid_scroll_y.value > 5.0 and app.grid_scroll_y.value < 35.0);
}

test "focus-dwell emits prefetch_focus once after threshold and resets on fast D-pad flinging" {
    const allocator = std.testing.allocator;
    var app = try appWithTrending(allocator, 6);
    defer app.deinit();
    drainCmds(&app);

    // Fast D-pad flinging (100 ms per card < 450 ms threshold) emits zero prefetch_focus commands.
    for (0..4) |_| {
        app.update(0.10);
        app.onDpad(.right);
    }
    while (app.popCommand()) |cmd| {
        defer allocator.free(cmd);
        try std.testing.expect(std.mem.find(u8, cmd, "\"cmd\":\"prefetch_focus\"") == null);
    }
    try std.testing.expect(!app.focus_prefetched);

    // Resting on the card for 0.50 s emits exactly one prefetch_focus and then settles idle.
    for (0..10) |_| app.update(0.05);
    try std.testing.expect(app.focus_prefetched);
    try std.testing.expect(!app.focus_dwelling);
    try expectCmd(&app, "\"cmd\":\"prefetch_focus\"");
    for (0..20) |_| app.update(0.05);
    try std.testing.expect(app.popCommand() == null);
}

test "brain update: parses system/update verbatim and stays quiet unless a newer release exists" {
    const a = std.testing.allocator;
    // Newer release reported by the Brain (exact `velvet_proto::UpdateStatus` shape).
    const avail = try json_parse.parseBrainUpdate(a,
        \\{"current_version":"0.2.0","latest_version":"9.9.0","update_available":true,"status":"ok",
        \\"release_url":"https://github.com/getvelvet/velvet/releases/tag/v9.9.0",
        \\"checked_at":"2026-12-01T00:00:00Z","enabled":true,"install_kind":"tarball"}
    );
    try std.testing.expectEqualStrings("0.2.0", avail.current());
    try std.testing.expectEqualStrings("9.9.0", avail.notice().?);

    // Pending / disabled / up-to-date / uncomparable all fold to update_available=false: silent.
    const quiet = [_][]const u8{
        \\{"current_version":"0.2.0","update_available":false,"status":"pending","enabled":true,"install_kind":"tarball"}
        ,
        \\{"current_version":"0.2.0","update_available":false,"status":"disabled","enabled":false,"install_kind":"tarball"}
        ,
        \\{"current_version":"0.2.0","latest_version":"0.2.0","update_available":false,"status":"ok","enabled":true,"install_kind":"tarball"}
        ,
        \\{"current_version":"dev","latest_version":"9.9.0","update_available":false,"status":"uncomparable","enabled":true,"install_kind":"source"}
        ,
        // Defensive: a claimed update that names no version, the same version, or junk.
        \\{"current_version":"0.2.0","update_available":true}
        ,
        \\{"current_version":"0.2.0","latest_version":"v0.2.0","update_available":true}
        ,
        \\{"current_version":"0.2.0","latest_version":"9.9.0 <script>","update_available":true}
        ,
        \\{"current_version":"0.2.0","latest_version":"9.9.0","update_available":"yes"}
        ,
        "",
    };
    for (quiet) |body| {
        const u = try json_parse.parseBrainUpdate(a, body);
        try std.testing.expect(u.notice() == null);
    }

    // A leading `v` is dropped once; oversize versions are rejected rather than truncated.
    const tagged = try json_parse.parseBrainUpdate(a, "{\"current_version\":\"v0.2.0\",\"latest_version\":\"v1.0.0-rc.1+build.7\",\"update_available\":true}");
    try std.testing.expectEqualStrings("0.2.0", tagged.current());
    try std.testing.expectEqualStrings("1.0.0-rc.1+build.7", tagged.notice().?);
    const huge = try json_parse.parseBrainUpdate(a, "{\"latest_version\":\"1.0.0-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"update_available\":true}");
    try std.testing.expect(huge.notice() == null);

    try std.testing.expectError(error.InvalidBrainUpdatePayload, json_parse.parseBrainUpdate(a, "[]"));
}

test "brain update: survives settings pushes, and a bad body clears instead of going stale" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    try std.testing.expect(app.brain_update.notice() == null);

    try app.setBrainUpdateJson("{\"current_version\":\"0.2.0\",\"latest_version\":\"0.3.0\",\"update_available\":true}");
    try std.testing.expectEqualStrings("0.3.0", app.brain_update.notice().?);

    // RuntimeInfo is replaced wholesale by settings pushes; the update notice is not.
    try app.setSettingsJson("{\"brain_url\":\"http://192.168.1.50:7420\",\"brain_reachable\":true,\"app_version\":\"0.2.0\"}");
    try std.testing.expectEqualStrings("0.3.0", app.brain_update.notice().?);

    try std.testing.expectError(error.SyntaxError, app.setBrainUpdateJson("{not json"));
    try std.testing.expect(app.brain_update.notice() == null);

    try app.setBrainUpdateJson("{\"current_version\":\"0.3.0\",\"latest_version\":\"0.3.0\",\"update_available\":false}");
    try std.testing.expect(app.brain_update.notice() == null);
    try std.testing.expectEqualStrings("0.3.0", app.brain_update.current());
}

test "D3-01: parseResumePrompt clamps percent and picker/resume mins never trap on huge or NaN floats" {
    const alloc = std.testing.allocator;
    {
        var p = try json_parse.parseResumePrompt(alloc, "{\"media_id\":\"movie:1\",\"percent\":1e300}");
        defer p.deinit(alloc);
        try std.testing.expect(std.math.isFinite(p.percent));
        try std.testing.expect(p.percent >= 0.0 and p.percent <= 100.0);
    }
    {
        var p = try json_parse.parseResumePrompt(alloc, "{\"media_id\":\"movie:1\",\"percent\":150.5}");
        defer p.deinit(alloc);
        try std.testing.expectEqual(@as(f32, 100.0), p.percent);
    }
    {
        var p = try json_parse.parseResumePrompt(alloc, "{\"media_id\":\"movie:1\",\"percent\":-12.5}");
        defer p.deinit(alloc);
        try std.testing.expectEqual(@as(f32, 0.0), p.percent);
    }
    {
        // Overflowed (1e400 -> +inf) and negative position_secs / duration_secs are sanitized.
        var p = try json_parse.parseResumePrompt(alloc, "{\"media_id\":\"movie:1\",\"position_secs\":1e400,\"duration_secs\":1e400,\"percent\":0}");
        defer p.deinit(alloc);
        try std.testing.expectEqual(@as(f64, 0.0), p.position_secs);
        try std.testing.expectEqual(@as(?f64, null), p.duration_secs);
    }
    {
        var p = try json_parse.parseResumePrompt(alloc, "{\"media_id\":\"movie:1\",\"position_secs\":-5,\"duration_secs\":-10,\"percent\":0}");
        defer p.deinit(alloc);
        try std.testing.expectEqual(@as(f64, 0.0), p.position_secs);
        try std.testing.expectEqual(@as(?f64, null), p.duration_secs);
    }
    {
        // setResumePromptJson clamps derived percent (never NaN/inf or >100).
        var app = state.AppState.init(alloc);
        defer app.deinit();
        try app.setResumePromptJson("{\"media_id\":\"movie:1\",\"title\":\"One\",\"position_secs\":1e400,\"duration_secs\":1e400,\"percent\":0}");
        try std.testing.expectEqual(@as(f64, 0.0), app.resume_prompt.position_secs);
        try std.testing.expectEqual(@as(?f64, null), app.resume_prompt.duration_secs);
        try std.testing.expectEqual(@as(f32, 0.0), app.resume_prompt.percent);

        try app.setResumePromptJson("{\"media_id\":\"movie:1\",\"title\":\"One\",\"position_secs\":9000,\"duration_secs\":100,\"percent\":0}");
        try std.testing.expectEqual(@as(f32, 100.0), app.resume_prompt.percent);
    }
    {
        // WatchProgress & MediaItem.rating sanitize 1e400/negative floats.
        var home = try json_parse.parseHomeSnapshot(alloc,
            \\{"brain_name":"b","rails":[{"id":"r","section":"movies","title":"t","card_style":"poster","items":[
            \\  {"id":"movie:1","title":"BadFloats","rating":1e400,"progress":{"position_secs":1e400,"duration_secs":-5,"percent":1e400}},
            \\  {"id":"movie:2","title":"NegRating","rating":-3.2,"progress":{"position_secs":-10,"duration_secs":1e400,"percent":-8}}
            \\]}]}
        );
        defer home.deinit(alloc);
        const it0 = home.rails[0].items[0];
        try std.testing.expectEqual(@as(?f32, null), it0.rating);
        try std.testing.expectEqual(@as(f64, 0.0), it0.progress.?.position_secs);
        try std.testing.expectEqual(@as(?f64, null), it0.progress.?.duration_secs);
        try std.testing.expectEqual(@as(f32, 0.0), it0.progress.?.percent);
        const it1 = home.rails[0].items[1];
        try std.testing.expectEqual(@as(?f32, null), it1.rating);
        try std.testing.expectEqual(@as(f64, 0.0), it1.progress.?.position_secs);
        try std.testing.expectEqual(@as(?f64, null), it1.progress.?.duration_secs);
        try std.testing.expectEqual(@as(f32, 0.0), it1.progress.?.percent);
    }
    {
        // parsePlaybackInfo skips non-finite (1e400, 1e40 -> f32 inf) and negative chapter starts.
        var info = try json_parse.parsePlaybackInfo(alloc,
            \\{"chapters":[{"title":"Inf64","start":1e400},{"title":"Inf32","start":1e40},{"title":"Neg","start":-5},{"title":"Real","start":120}]}
        );
        defer info.deinit(alloc);
        try std.testing.expectEqual(@as(usize, 1), info.chapters.len);
        try std.testing.expectEqualStrings("Real", info.chapters[0].title);
        try std.testing.expectEqual(@as(f32, 120.0), info.chapters[0].start_secs);
    }

    var sp = state.SourcePickerState{
        .progress = .{ .position_secs = 60.0, .duration_secs = 1e308, .percent = 50.0 },
    };
    try std.testing.expectEqual(@as(?u16, 65535), sp.remainingMins());
    try std.testing.expectEqual(@as(?u16, 65535), sp.totalMins());
    sp.progress = .{ .position_secs = 60.0, .duration_secs = std.math.inf(f64), .percent = std.math.nan(f32) };
    try std.testing.expectEqual(@as(?u16, null), sp.remainingMins());
    try std.testing.expectEqual(@as(?u16, null), sp.totalMins());
    try std.testing.expectEqual(@as(f32, 0.0), sp.progressFraction());

    var rp = state.ResumePromptState{
        .position_secs = 60.0,
        .duration_secs = 1e308,
        .percent = 50.0,
    };
    try std.testing.expectEqual(@as(?u16, 65535), rp.remainingMins());
    try std.testing.expectEqual(@as(?u16, 65535), rp.totalMins());
    rp.duration_secs = std.math.inf(f64);
    rp.percent = std.math.nan(f32);
    try std.testing.expectEqual(@as(?u16, null), rp.remainingMins());
    try std.testing.expectEqual(@as(?u16, null), rp.totalMins());
    try std.testing.expectEqual(@as(f32, 0.0), rp.progressFraction());
}

test "D3-08: goHome tears down chapters, geometry, House Lights, Credit Dark, chapter rail, and prepare_play" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Active playback with chapters, video geometry, House Lights, Credit Dark, and chapter rail open.
    app.setChaptersEnabled(true);
    app.setPlaybackState(true, true, 120.0, 5400.0, "Arrival", "4K");
    try app.setPlaybackInfoJson(
        \\{"print":"4K · DV · TrueHD","chapters":[{"title":"Opening","start":0},{"title":"Arrival","start":600}]}
    );
    try app.setVideoGeometryJson("{\"aspect\":2.39,\"fit\":\"fill\"}");
    app.openChapterRail();
    app.house_veil.snap(true);
    app.house_text.snap(true);
    app.house_chrome.snap(true);
    app.credit_dark.snap(true);
    while (app.popCommand()) |c| alloc.free(c);

    app.onDpad(.home);
    try std.testing.expect(!app.playback.active);
    try std.testing.expectEqual(@as(usize, 0), app.chapters().len);
    try std.testing.expectEqual(@as(f32, 0.0), app.playback.video_aspect);
    try std.testing.expectEqual(types.VideoFit.fit, app.playback.video_fit);
    try std.testing.expect(!app.house_veil.on and !app.house_veil.visible());
    try std.testing.expect(!app.credit_dark.on and !app.credit_dark.visible());
    try std.testing.expect(!app.playback_rail.open and !app.playback_rail.chapters);
    var saw_stop = false;
    while (app.popCommand()) |c| {
        defer alloc.free(c);
        if (std.mem.find(u8, c, "\"cmd\":\"stop\"") != null) saw_stop = true;
    }
    try std.testing.expect(saw_stop);

    // goHome from open Resume Prompt emits cancel_prepare_play.
    try app.setResumePromptJson("{\"media_id\":\"movie:9\",\"title\":\"Nine\",\"position_secs\":300,\"duration_secs\":3600,\"percent\":8.3}");
    try std.testing.expect(app.resume_prompt.open);
    while (app.popCommand()) |c| alloc.free(c);
    app.onDpad(.home);
    try std.testing.expect(!app.resume_prompt.open);
    var saw_cancel = false;
    while (app.popCommand()) |c| {
        defer alloc.free(c);
        if (std.mem.find(u8, c, "\"cmd\":\"cancel_prepare_play\"") != null) saw_cancel = true;
    }
    try std.testing.expect(saw_cancel);
}

test "D3-09: FocusSnapshot fires nav sound on saved_tab_idx, trending_strip_idx, and popular_strip_idx moves" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.setNavSound("velvet_felt");
    try app.setDiscoveryJson(
        \\{"categories":[
        \\  {"id":"studio:a24","label":"A24","group":"studio","section":"movies"},
        \\  {"id":"studio:neon","label":"NEON","group":"studio","section":"movies"},
        \\  {"id":"season:spring","label":"Spring 2026","group":"season","section":"anime"},
        \\  {"id":"season:summer","label":"Summer 2026","group":"season","section":"anime"}
        \\]}
    );
    while (app.popCommand()) |c| alloc.free(c);

    // Saved top tab move (saved_tab_idx 0 -> 1) emits nav sound.
    app.onDpad(.left);
    const saved_idx = std.mem.findScalar(types.Section, app.drawerSections(), .saved) orelse return error.TestUnexpectedResult;
    while (app.drawer_idx < saved_idx) app.onDpad(.down);
    app.onDpad(.select);
    try std.testing.expectEqual(types.Section.saved, app.section);
    app.focus_zone = .top_tabs;
    _ = app.pollNavSound();
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.saved_tab_idx);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());

    // Movies Popular (Studios) strip move (popular_strip_idx 0 -> 1) emits nav sound.
    app.onDpad(.home);
    app.focus_zone = .top_tabs;
    app.onDpad(.right); // trending
    app.onDpad(.right); // popular (Studios)
    app.onDpad(.down); // category_strip
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    _ = app.pollNavSound();
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.popular_strip_idx);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());

    // Anime Trending (This Season) strip move (trending_strip_idx 0 -> 1) emits nav sound.
    app.onDpad(.left); // back to 0
    app.onDpad(.left); // drawer
    const anime_idx = std.mem.findScalar(types.Section, app.drawerSections(), .anime) orelse return error.TestUnexpectedResult;
    while (app.drawer_idx < anime_idx) app.onDpad(.down);
    while (app.drawer_idx > anime_idx) app.onDpad(.up);
    app.onDpad(.select);
    app.focus_zone = .top_tabs;
    app.setTopTabIndex(@backingInt(types.FilterTab.trending)); // This Season
    app.onDpad(.down); // category_strip
    try std.testing.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    _ = app.pollNavSound();
    app.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 1), app.trending_strip_idx);
    try std.testing.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
    while (app.popCommand()) |c| alloc.free(c);
}

test "Episode Tray retries a superseded season and plays cached rows without waiting" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    app.setPlaybackState(true, false, 600, 3000, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    app.openEpisodeTray();
    app.onDpad(.up);
    drainCmds(&app);

    // Neither request completes. Each return must cancel its timer and unblock OK.
    for (0..2) |_| {
        app.onDpad(.right);
        try expectCmd(&app, "{\"cmd\":\"load_playback_season\",\"media_id\":\"series:77001\",\"season\":2}");
        app.update(0.25);
        try std.testing.expect(app.episode_tray.loading_secs > 0);
        app.onDpad(.left);
        try std.testing.expectEqual(@as(?u16, null), app.episode_tray.loading_season);
        try std.testing.expectEqual(@as(f32, 0), app.episode_tray.loading_secs);
        try std.testing.expectEqual(@as(?[:0]u8, null), app.popCommand());
    }

    app.onDpad(.down);
    app.onDpad(.right);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"play_next_episode\",\"media_id\":\"series:77001\",\"season\":1,\"episode\":7");
    try std.testing.expect(!app.episode_tray.open);
}

test "Episode Tray keeps episode focus after returning to the loaded season" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    app.setPlaybackState(true, false, 600, 3000, "The Glass Coast", "4K");
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_JSON);
    app.playback.osd_timer = 0;
    app.osd_alpha.snap(0);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.up);
    try std.testing.expectEqual(types.FocusZone.playback_tray_seasons, app.focus_zone);
    app.onDpad(.right);
    try std.testing.expectEqual(@as(?u16, 2), app.episode_tray.loading_season);
    app.onDpad(.left);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 0), app.episode_tray.season_idx);
    app.onDpad(.right);
    try app.setPlaybackQueueJson(SAMPLE_QUEUE_S2_JSON);
    try std.testing.expectEqual(types.FocusZone.playback_tray_episodes, app.focus_zone);
    try std.testing.expectEqual(@as(usize, 3), app.episode_tray.episode_idx);
    try std.testing.expectEqual(@as(?u16, null), app.episode_tray.loading_season);
    try std.testing.expectEqual(@as(usize, 0), app.episode_tray.season_idx);
    try std.testing.expectEqual(@as(u16, 1), app.playback_queue.payload.?.loaded_season);
}

fn trayQueue(comptime season: u16) []const u8 {
    const n = std.fmt.comptimePrint("{d}", .{season});
    return
    \\{"active":true,"series_id":"series:77001","current_season":1,"current_episode":6,
    \\"seasons":[{"season_number":1},{"season_number":2},{"season_number":3}],
    \\"loaded_season":
    ++ n ++ ",\"episodes\":[{\"season\":" ++ n ++ ",\"episode\":1,\"title\":\"First\"}]}";
}

test "Episode Tray accepts only the last requested season in either reply order" {
    for ([_]bool{ false, true }) |late| {
        var app = state.AppState.init(std.testing.allocator);
        defer app.deinit();
        app.setPlaybackState(true, false, 600, 3000, "The Glass Coast", "4K");
        try app.setPlaybackQueueJson(trayQueue(1));
        app.playback.osd_timer = 0;
        app.osd_alpha.snap(0);
        for (0..3) |_| app.onDpad(.down);
        app.onDpad(.up);
        app.onDpad(.right);
        app.onDpad(.right);
        app.onDpad(.down);
        try std.testing.expectEqual(@as(?u16, 3), app.episode_tray.loading_season);
        if (!late) {
            try app.setPlaybackQueueJson(trayQueue(2));
            try std.testing.expectEqual(@as(u16, 1), app.playback_queue.payload.?.loaded_season);
            try std.testing.expectEqual(@as(?u16, 3), app.episode_tray.loading_season);
        }
        try app.setPlaybackQueueJson(trayQueue(3));
        if (late) try app.setPlaybackQueueJson(trayQueue(2));
        try std.testing.expectEqual(@as(u16, 3), app.playback_queue.payload.?.loaded_season);
        try std.testing.expectEqual(@as(?u16, null), app.episode_tray.loading_season);
        try std.testing.expectEqual(types.FocusZone.playback_tray_episodes, app.focus_zone);
    }
}

test "Feed keeps the first occurrence across pages and forgets replaced IDs" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.up);
    app.onDpad(.right);
    app.onDpad(.right);
    drainCmds(&app);
    const first =
        \\{"feed":"popular_movies","page":1,"items":[{"id":"movie:1","title":"First"},{"id":"movie:1","title":"Duplicate"}]}
    ;
    const second =
        \\{"feed":"popular_movies","page":2,"items":[{"id":"movie:1"},{"id":"movie:2"},{"id":"movie:2"}]}
    ;
    try app.setFeedJson(first, false);
    try std.testing.expectEqual(@as(usize, 1), app.gridCount());
    try app.setFeedJson(second, true);
    try app.setFeedJson(second, true);
    try std.testing.expectEqual(@as(usize, 2), app.gridCount());
    try std.testing.expectEqualStrings("First", app.gridItem(0).?.title);
    try app.setFeedJson(first, false);
    try app.setFeedJson(second, true);
    try std.testing.expectEqualStrings("movie:2", app.gridItem(1).?.id);
}

test "Feed allocation failure preserves the previous page and its index" {
    try std.testing.checkAllAllocationFailures(std.testing.allocator, struct {
        fn run(a: std.mem.Allocator) !void {
            var app = state.AppState.init(a);
            defer app.deinit();
            app.section = .saved;
            const first =
                \\{"feed":"saved_all","items":[{"id":"movie:1"}]}
            ;
            const second =
                \\{"feed":"saved_all","page":2,"items":[{"id":"movie:2"},{"id":"movie:3"},{"id":"movie:4"},
                \\{"id":"movie:5"},{"id":"movie:6"},{"id":"movie:7"},{"id":"movie:8"}]}
            ;
            try app.setFeedJson(first, false);
            try std.testing.expectEqual(@as(usize, 1), app.gridCount());
            app.setFeedJson(second, true) catch |err| {
                try std.testing.expectEqual(@as(usize, 1), app.gridCount());
                try std.testing.expectEqual(@as(u32, 1), app.feed_ids.count());
                try std.testing.expect(app.feed_ids.contains("movie:1"));
                return err;
            };
            try std.testing.expectEqual(@as(usize, 8), app.gridCount());
            app.setFeedJson(first, false) catch |err| {
                try std.testing.expectEqual(@as(usize, 8), app.gridCount());
                try std.testing.expect(app.feed_ids.contains("movie:8"));
                return err;
            };
        }
    }.run, .{});
}

test "Feed keeps old IDs and page order across repeated buffer growth" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.section = .saved;
    for (0..100) |i| {
        const page = try feedJson(alloc, "saved_all", @intCast(i + 1), i < 99, 19 * i, 20, "movie");
        defer alloc.free(page);
        try app.setFeedJson(page, i != 0);
        try std.testing.expectEqual(19 * (i + 1) + 1, app.gridCount());
    }
    const replay = try feedJson(alloc, "saved_all", 101, false, 0, 20, "movie");
    defer alloc.free(replay);
    try app.setFeedJson(replay, true);
    try std.testing.expectEqual(@as(usize, 1901), app.gridCount());
    try std.testing.expectEqualStrings("movie:1900", app.gridItem(1900).?.id);
}

test "source picker keeps season evidence on its row and forgets only the displayed revision" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setStreamsJson(
        \\{"unsolicited":true,"media_id":"series:1","resolve_id":99,"can_forget_print":true,
        \\ "candidates":[{"id":"a","season_line":"Remembered · E2–E5 · 5/5 aired files"},{"id":"b","season_line":"E3 missing"}]}
    );
    try std.testing.expect(app.source_picker.hasSeasonLine());
    try std.testing.expect(app.source_picker.canForgetPrint());
    app.onDpad(.down);
    const idx = app.source_picker.selected_idx;
    try std.testing.expectEqualStrings("E3 missing", app.source_picker.response.?.candidates[idx].season_line.?);
    drainCmds(&app);
    app.onDpad(.long_select);
    const cmd = app.popCommand() orelse return error.ExpectedForget;
    defer alloc.free(cmd);
    try std.testing.expectEqualStrings("{\"cmd\":\"forget_print\",\"resolve_id\":99}", cmd);
    try std.testing.expect(!app.source_picker.open);
    try app.setStreamsJson(
        \\{"unsolicited":true,"resolve_id":100,"candidates":[{"id":"film"}]}
    );
    drainCmds(&app);
    app.onDpad(.long_select);
    try std.testing.expect(!app.source_picker.hasSeasonLine());
    try std.testing.expect(app.source_picker.open);
    try std.testing.expect(app.popCommand() == null);
}

test "Marking a movie watched, unwatched, or removed updates poster check immediately on Back and rolls back on failure" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(MULTI_SECTION_JSON);
    app.onDpad(.up);
    app.onDpad(.right); // trending
    app.onDpad(.right); // popular
    drainCmds(&app);

    try app.setFeedJson(
        \\{"feed":"popular_movies","title":"Popular Movies","section":"movies","page":1,"has_more":false,"items":[
        \\  {"id":"movie:1","ids":{"tmdb":1},"kind":"movie","title":"Arrival","overview":"","runtime_mins":116,"watched":false},
        \\  {"id":"movie:2","ids":{"tmdb":2},"kind":"movie","title":"Dune","overview":"","runtime_mins":155,"watched":false}
        \\]}
    , false);
    try std.testing.expect(!app.gridItem(0).?.watched);

    // Enter grid, open Detail on movie:1, move to Mark Watched, select it, and go Back.
    app.onDpad(.down);
    app.onDpad(.long_select);
    try std.testing.expectEqual(types.ScreenMode.detail, app.screen_mode);
    drainCmds(&app);

    var abuf: types.DetailActions = undefined;
    const acts = app.detailActions(&abuf);
    var mark_idx: ?usize = null;
    for (acts, 0..) |act, i| {
        if (act == .mark_watched) {
            mark_idx = i;
            break;
        }
    }
    try std.testing.expect(mark_idx != null);
    app.detail_action_idx = mark_idx.?;
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"mark_watched\"");

    // Optimistic mark flips both Detail and the cached Movies feed immediately.
    try std.testing.expect(app.detail_item.?.watched);
    try std.testing.expect(app.feed.?.items[0].watched);
    try std.testing.expect(!app.feed.?.items[1].watched);

    // Going Back keeps the checkmark on the poster without switching sections.
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expect(app.gridItem(0).?.watched);
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"movie:1\",\"scope\":\"title\",\"watched\":true}");
    try std.testing.expect(app.gridItem(0).?.watched);

    // Re-open Detail, mark unwatched, and verify rollback restores the checkmark on failure.
    app.onDpad(.long_select);
    drainCmds(&app);
    const acts2 = app.detailActions(&abuf);
    mark_idx = null;
    for (acts2, 0..) |act, i| {
        if (act == .mark_watched) {
            mark_idx = i;
            break;
        }
    }
    app.detail_action_idx = mark_idx.?;
    app.onDpad(.select);
    try std.testing.expect(!app.detail_item.?.watched);
    try std.testing.expect(!app.feed.?.items[0].watched);
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"movie:1\",\"scope\":\"title\",\"watched\":false}");
    try std.testing.expect(app.detail_item.?.watched);
    try std.testing.expect(app.feed.?.items[0].watched);

    // Remove from History clears the checkmark; Undo restores it.
    try app.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:1\",\"removal_id\":\"rm-1\",\"removed_rows\":1}");
    try std.testing.expect(!app.detail_item.?.watched);
    try std.testing.expect(!app.feed.?.items[0].watched);
    try app.setHistoryActionJson("{\"action\":\"restore\",\"ok\":true,\"media_id\":\"movie:1\",\"removal_id\":\"rm-1\",\"restored_rows\":1,\"latest_progress\":{\"percent\":100.0,\"watched\":true}}");
    try std.testing.expect(app.detail_item.?.watched);
    try std.testing.expect(app.feed.?.items[0].watched);

    // Cross-screen external_watched updates cached movie cards immediately, preserves an existing
    // watched progress timestamp on a follow-up bare watched_changed, and handles rewatch progress.
    app.onDpad(.back);
    try app.setHistoryActionJson("{\"action\":\"external_watched\",\"ok\":true,\"media_id\":\"movie:2\",\"scope\":\"title\",\"watched\":true,\"latest_progress\":{\"percent\":100.0,\"position_secs\":9300.0,\"duration_secs\":9300.0,\"watched\":true,\"last_played\":\"2026-12-13T18:00:00Z\"}}");
    try std.testing.expect(app.gridItem(1).?.watched);
    const saved_epoch = app.gridItem(1).?.progress.?.last_played_epoch;
    try std.testing.expect(saved_epoch != null);
    try app.setHistoryActionJson("{\"action\":\"external_watched\",\"ok\":true,\"media_id\":\"movie:2\",\"scope\":\"title\",\"watched\":true}");
    try std.testing.expectEqual(saved_epoch, app.gridItem(1).?.progress.?.last_played_epoch);
    try app.setHistoryActionJson("{\"action\":\"external_watched\",\"ok\":true,\"media_id\":\"movie:2\",\"scope\":\"title\",\"watched\":false,\"latest_progress\":{\"percent\":25.0,\"position_secs\":1500.0,\"duration_secs\":6000.0,\"watched\":false}}");
    try std.testing.expect(!app.gridItem(1).?.watched);
    try std.testing.expect(app.gridItem(1).?.hasResume());
    try app.setHistoryActionJson("{\"action\":\"external_watched\",\"ok\":true,\"media_id\":\"movie:2\",\"scope\":\"title\",\"watched\":false}");
    try std.testing.expect(!app.gridItem(1).?.watched);
    try std.testing.expect(app.gridItem(1).?.progress == null);
}

test "Marking a show's final season or episode updates poster check and syncs from SeriesDetailResponse" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();
    app.clock.setFixedDate(12, 0, 2026, 12, 13, 0);
    app.section = .tv_shows;
    app.tab = .popular;
    app.focus_zone = .content_grid;

    try app.setFeedJson(
        \\{"feed":"popular_tv","title":"Popular Shows","section":"tv","page":1,"has_more":false,"items":[
        \\  {"id":"series:10","ids":{"tmdb":10},"kind":"series","title":"Severance","overview":"","watched":false}
        \\]}
    , false);
    try std.testing.expect(!app.gridItem(0).?.watched);

    app.openSeries(app.gridItem(0).?, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"series:10","ids":{"tmdb":10},"kind":"series","title":"Severance","overview":"","progress":{"season":1,"episode":1,"percent":100.0,"watched":true}},
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":2,"watched_count":1}],
        \\ "active_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":1,"title":"Ep 1","overview":"","air_date":"2026-01-01","progress":{"season":1,"episode":1,"percent":100.0,"watched":true}},
        \\   {"season":1,"episode":2,"title":"Ep 2","overview":"","air_date":"2026-01-08"}
        \\ ]}
    );
    try std.testing.expect(!app.feed.?.items[0].watched);

    // Focus episode 2's inline Mark Watched chip and select it -> caught up on final season!
    app.episode_idx = 1;
    app.onDpad(.right); // inline mark chip
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"cmd\":\"mark_watched\"");
    try std.testing.expect(app.feed.?.items[0].watched);

    // Ack clears mark_undo, then a SeriesDetailResponse refetch from a new Brain preserves the check.
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"series:10\",\"scope\":\"episode\",\"season\":1,\"episode\":2,\"watched\":true}");
    try app.setSeriesJson(
        \\{"item":{"id":"series:10","ids":{"tmdb":10},"kind":"series","title":"Severance","overview":"","watched":true,"progress":{"season":1,"episode":2,"percent":100.0,"watched":true}},
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":2,"watched_count":2}],
        \\ "active_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":1,"title":"Ep 1","overview":"","air_date":"2026-01-01","progress":{"season":1,"episode":1,"percent":100.0,"watched":true}},
        \\   {"season":1,"episode":2,"title":"Ep 2","overview":"","air_date":"2026-01-08","progress":{"season":1,"episode":2,"percent":100.0,"watched":true}}
        \\ ]}
    );
    app.onDpad(.back);
    app.onDpad(.back);
    try std.testing.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try std.testing.expect(app.gridItem(0).?.watched);

    // Older Brain omitting item.watched and item.progress on SeriesDetailResponse must NOT wipe the check on open -> Back.
    app.openSeries(app.gridItem(0).?, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"series:10","ids":{"tmdb":10},"kind":"series","title":"Severance","overview":""},
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":2,"watched_count":2}],
        \\ "active_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":1,"title":"Ep 1","overview":"","air_date":"2026-01-01","progress":{"season":1,"episode":1,"percent":100.0,"watched":true}},
        \\   {"season":1,"episode":2,"title":"Ep 2","overview":"","air_date":"2026-01-08","progress":{"season":1,"episode":2,"percent":100.0,"watched":true}}
        \\ ]}
    );
    app.onDpad(.back);
    try std.testing.expect(app.gridItem(0).?.watched);

    // Rollback after closing Series restores the prior watched state.
    app.openSeries(app.gridItem(0).?, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"series:10","ids":{"tmdb":10},"kind":"series","title":"Severance","overview":"","watched":true,"progress":{"season":1,"episode":2,"percent":100.0,"watched":true}},
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":2,"watched_count":2}],
        \\ "active_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":1,"title":"Ep 1","overview":"","air_date":"2026-01-01","progress":{"season":1,"episode":1,"percent":100.0,"watched":true}},
        \\   {"season":1,"episode":2,"title":"Ep 2","overview":"","air_date":"2026-01-08","progress":{"season":1,"episode":2,"percent":100.0,"watched":true}}
        \\ ]}
    );
    app.episode_idx = 1;
    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.select); // optimistic unmark of finale
    try std.testing.expect(!app.feed.?.items[0].watched);
    app.onDpad(.back);
    app.onDpad(.back);
    try std.testing.expect(!app.gridItem(0).?.watched);
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"series:10\",\"scope\":\"episode\",\"season\":1,\"episode\":2,\"watched\":false}");
    try std.testing.expect(app.gridItem(0).?.watched);

    // Marking an earlier episode when an aired episode after it is unwatched must NOT set watched,
    // even if the finale was already watched (matching Brain's pick_up_next anchor rule).
    app.openSeries(app.gridItem(0).?, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"series:10","ids":{"tmdb":10},"kind":"series","title":"Severance","overview":"","progress":{"season":1,"episode":2,"percent":100.0,"watched":true}},
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":5,"watched_count":3}],
        \\ "active_season":1,
        \\ "episodes":[
        \\   {"season":1,"episode":1,"title":"Ep 1","overview":"","air_date":"2026-01-01","progress":{"season":1,"episode":1,"percent":100.0,"watched":true}},
        \\   {"season":1,"episode":2,"title":"Ep 2","overview":"","air_date":"2026-01-08","progress":{"season":1,"episode":2,"percent":100.0,"watched":true}},
        \\   {"season":1,"episode":3,"title":"Ep 3","overview":"","air_date":"2026-01-15"},
        \\   {"season":1,"episode":4,"title":"Ep 4","overview":"","air_date":"2026-01-22"},
        \\   {"season":1,"episode":5,"title":"Ep 5","overview":"","air_date":"2026-01-29","progress":{"season":1,"episode":5,"percent":100.0,"watched":true}}
        \\ ]}
    );
    try std.testing.expect(!app.feed.?.items[0].watched);
    app.episode_idx = 2; // Ep 3
    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(!app.feed.?.items[0].watched); // Ep 4 is aired & unwatched!
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"series:10\",\"scope\":\"episode\",\"season\":1,\"episode\":3,\"watched\":true}");

    // Marking Ep 4 now leaves only Ep 5 (already watched) after it -> caught up!
    app.onDpad(.back); // chip -> row
    app.episode_idx = 3; // Ep 4
    app.onDpad(.right);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.feed.?.items[0].watched);
}

test "poster size updates browse columns, row pitch, and wall navigation" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    app.section = .saved;
    const feed = try feedJson(alloc, "saved_all", 1, false, 0, 24, "movie");
    defer alloc.free(feed);
    try app.setFeedJson(feed, false);
    app.focus_zone = .content_grid;
    app.focused_item_idx = 0;

    // Default Regular = 6 columns
    try std.testing.expectEqual(@as(usize, 6), app.gridColumns());
    try std.testing.expectApproxEqAbs(@as(f32, 424.0), app.gridRowPitch(), 0.01);

    // Hydrate Compact = 8 columns + blur_unwatched_episodes
    try app.setSettingsJson("{\"poster_size\":\"compact\",\"blur_unwatched_episodes\":true}");
    try std.testing.expectEqual(@as(usize, 8), app.gridColumns());
    try std.testing.expectEqual(@as(usize, 8), app.wallColumns());
    try std.testing.expectApproxEqAbs(@as(f32, 319.0), app.gridRowPitch(), 0.01);
    try std.testing.expect(app.blur_unwatched_episodes);
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 8), app.focused_item_idx);

    // Back to Regular = 6 columns
    try app.setSettingsJson("{\"poster_size\":\"regular\"}");
    try std.testing.expectEqual(@as(usize, 6), app.gridColumns());
    try std.testing.expectEqual(@as(usize, 6), app.wallColumns());
    try std.testing.expectApproxEqAbs(@as(f32, 424.0), app.gridRowPitch(), 0.01);
    app.focused_item_idx = 0;
    app.onDpad(.down);
    try std.testing.expectEqual(@as(usize, 6), app.focused_item_idx);
}

test "next_episode watched flag survives switching Episode Tray seasons" {
    const alloc = std.testing.allocator;
    var app = state.AppState.init(alloc);
    defer app.deinit();

    // Even when loaded_season is Season 2 (so S1E7 is not in q.episodes),
    // next_episode.watched=true must remain authoritative.
    try app.setPlaybackQueueJson(
        \\{"active":true,"ended":true,"series_id":"series:77001","show_title":"The Glass Coast",
        \\"current_season":1,"current_episode":6,"episode_title":"Tide Line",
        \\"backdrop_path":"/backdrop/show.jpg","current_still_path":"/still/6.jpg",
        \\"seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":8},{"season_number":2,"name":"Season 2","overview":"","episode_count":8}],
        \\"loaded_season":2,"episodes":[{"season":2,"episode":1,"title":"Return","overview":""}],
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"","still_path":"/still/7.jpg","watched":true,"runtime_mins":53}}
    );
    try std.testing.expect(app.post_episode.has_next);
    try std.testing.expect(app.post_episode.still_is_next_episode);
    try std.testing.expect(app.post_episode.next_watched);
}

test "inline specials use canonical coordinates for Home, focus, play, and season edits" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    app.section = .tv_shows;
    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"continue-tv","section":"tv","card_style":"landscape","items":[
        \\{"id":"series:7","kind":"series","title":"Show","up_next":{"season":0,"episode":1,"display_season":2}},
        \\{"id":"series:8","kind":"series","title":"Missing","up_next":{"episode":1}}]}]}
    );
    app.focus_zone = .content_grid;
    const special = app.gridItem(0).?.up_next.?;
    try std.testing.expectEqual(@as(u16, 0), special.season);
    try std.testing.expectEqual(@as(?u16, 2), special.display_season);
    try std.testing.expect(app.gridItem(1).?.up_next == null);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"season\":0,\"episode\":1,\"display_season\":2");
    app.openSeries(app.gridItem(0).?, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Show"},
        \\"seasons":[{"season_number":2,"name":"Season 2","episode_count":1},{"season_number":0,"name":"Specials","episode_count":1}],
        \\"active_season":2,"next_up":{"season":0,"episode":1,"display_season":2,"title":"Bridge"},
        \\"episodes":[{"season":2,"episode":1,"title":"Regular"},{"season":0,"episode":1,"display_season":2,"title":"Bridge"}]}
    );
    try std.testing.expectEqual(@as(usize, 1), app.episode_idx);
    app.series_ep_focus = .mark_season;
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"scope\":\"season\"");
    try std.testing.expect(app.series.episodes[0].isWatched());
    try std.testing.expect(!app.series.episodes[1].isWatched());
    try std.testing.expect(app.seasonAllAiredWatched());
    try std.testing.expectEqual(@as(u16, 1), app.series.seasons[0].watched_count);
    app.series_ep_focus = .row;
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"season\":0,\"episode\":1,\"display_season\":2");
}

test "Home resumes an unhinted special while the Specials list explicitly selects zero" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    app.section = .tv_shows;
    try app.setHomeJson(
        \\{"brain_name":"b","rails":[{"id":"continue-tv","section":"tv","card_style":"landscape","items":[
        \\{"id":"series:7","kind":"series","title":"Show","progress":{"season":0,"episode":1,"position_secs":100,"duration_secs":1000,"percent":10}}]}]}
    );
    app.focus_zone = .content_grid;
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expect(app.resume_prompt.open);
    try std.testing.expect(app.resume_prompt.host.display_season == null);
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"season\":0,\"episode\":1,\"resume_confirmed\":true}");
    try app.setResumePromptJson("{\"close\":true}");
    app.openSeries(app.gridItem(0).?, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"series:7","kind":"series","title":"Show"},
        \\"seasons":[{"season_number":0,"name":"Specials","episode_count":1}],
        \\"active_season":0,"episodes":[{"season":0,"episode":1,"title":"Bridge"}]}
    );
    app.series_ep_focus = .row;
    drainCmds(&app);
    app.onDpad(.select);
    try expectCmd(&app, "\"season\":0,\"episode\":1,\"display_season\":0");
}

test "tray distinguishes an inline special from the playing regular episode with the same number" {
    var app = state.AppState.init(std.testing.allocator);
    defer app.deinit();
    app.setPlaybackState(true, false, 600, 3000, "Show", "HD");
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:7","show_title":"Show","loaded_season":2,"current_season":2,"current_episode":1,
        \\"seasons":[{"season_number":2,"name":"Season 2","episode_count":1}],
        \\"episodes":[{"season":0,"episode":1,"title":"Bridge","progress":{"position_secs":100,"duration_secs":1000,"percent":10}},
        \\{"season":2,"episode":1,"title":"Regular"}]}
    );
    app.openEpisodeTray();
    try std.testing.expectEqual(@as(usize, 1), app.episode_tray.episode_idx);
    app.onDpad(.left);
    drainCmds(&app);
    app.onDpad(.long_select);
    var fetched = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"cmd\":\"fetch_streams\"") != null) {
            fetched = std.mem.find(u8, cmd, "\"season\":0,\"episode\":1,\"display_season\":2") != null;
        }
    }
    try std.testing.expect(fetched);
    try std.testing.expectEqual(@as(?u16, 0), app.source_picker.season);
    try std.testing.expectEqualStrings("SP1  ·  Bridge", app.source_picker.subtitle());
    app.onDpad(.back);
    drainCmds(&app);
    app.onDpad(.select);
    try std.testing.expectEqual(@as(?u16, 0), app.resume_prompt.season);
    try std.testing.expectEqual(@as(?u16, 2), app.resume_prompt.host.display_season);
    try std.testing.expect(std.mem.startsWith(u8, app.resume_prompt.subtitle(), "Special · E1"));
    var prepared = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"cmd\":\"prepare_play\"") != null) {
            prepared = std.mem.find(u8, cmd, "\"season\":0,\"episode\":1,\"display_season\":2") != null;
        }
    }
    try std.testing.expect(prepared);
    app.onDpad(.select);
    try expectCmd(&app, "\"season\":0,\"episode\":1,\"mark_current_watched\":false,\"display_season\":2");
}
