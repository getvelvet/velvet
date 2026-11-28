const std = @import("std");
const types = @import("types.zig");
const motion = @import("motion.zig");
const clock = @import("clock.zig");
const json_parse = @import("json_parse.zig");
const state = @import("state.zig");

const SAMPLE_HOME_JSON =
    \\{
    \\  "generated_at": "2026-11-28T02:27:00Z",
    \\  "brain_name": "linux-host-linux-host-9320",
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
    \\      "parsed": { "resolution": 2160, "codec": "HEVC", "hdr": "DV", "audio": "TRUEHD", "channels": "7.1", "is_remux": true, "is_webdl": false, "is_cam": false },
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

    try std.testing.expectEqualStrings("linux-host-linux-host-9320", snap.brain_name);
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
    app.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try std.testing.expect(!app.isLandscapeMode());

    // Dwell 2.0s to trigger Instant Trailer
    for (0..40) |_| app.update(0.05);
    try std.testing.expect(app.trailer_active);
    const trailer_cmd = app.popCommand() orelse return error.ExpectedTrailerCommand;
    defer alloc.free(trailer_cmd);
    try std.testing.expect(std.mem.indexOf(u8, trailer_cmd, "\"cmd\":\"play_trailer\"") != null);

    // LongSelect opens Source Picker and queues stop_trailer + fetch_streams
    app.onDpad(.long_select);
    try std.testing.expect(app.source_picker.open);
    const stop_cmd = app.popCommand() orelse return error.ExpectedStopTrailer;
    defer alloc.free(stop_cmd);
    try std.testing.expect(std.mem.indexOf(u8, stop_cmd, "\"cmd\":\"stop_trailer\"") != null);

    const fetch_cmd = app.popCommand() orelse return error.ExpectedFetchStreams;
    defer alloc.free(fetch_cmd);
    try std.testing.expect(std.mem.indexOf(u8, fetch_cmd, "\"cmd\":\"fetch_streams\"") != null);

    // Feed resolved streams and select first candidate
    try app.setStreamsJson(SAMPLE_STREAMS_JSON);
    app.onDpad(.select);
    try std.testing.expect(!app.source_picker.open);
    const play_cmd = app.popCommand() orelse return error.ExpectedPlayStream;
    defer alloc.free(play_cmd);
    try std.testing.expect(std.mem.indexOf(u8, play_cmd, "\"cmd\":\"play_stream\"") != null);
    try std.testing.expect(std.mem.indexOf(u8, play_cmd, "\"stream_id\":\"st-1\"") != null);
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
