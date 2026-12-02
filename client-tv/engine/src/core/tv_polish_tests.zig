//! TV polish: magnetic Chapter Snap (tap jumps and hold-scrub detents) and the Projectionist
//! Rail's Picture tab (Fit / Fill for non-16:9 video).
const std = @import("std");
const types = @import("types.zig");
const state = @import("state.zig");
const json_parse = @import("json_parse.zig");

const t = std.testing;

fn drain(app: *state.AppState) void {
    while (app.popCommand()) |c| app.allocator.free(c);
}

/// Pops until the next seek command; it must contain `needle`.
fn expectSeek(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.indexOf(u8, cmd, "\"cmd\":\"seek\"") == null) continue;
        if (std.mem.indexOf(u8, cmd, needle) == null) {
            std.debug.print("expected seek containing {s}, got {s}\n", .{ needle, cmd });
            return error.UnexpectedCommand;
        }
        return;
    }
    std.debug.print("expected seek containing {s}, queue empty\n", .{needle});
    return error.ExpectedCommand;
}

fn expectCmd(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.indexOf(u8, cmd, needle) != null) return;
    }
    std.debug.print("expected a command containing {s}\n", .{needle});
    return error.ExpectedCommand;
}

fn expectNoCmd(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.indexOf(u8, cmd, needle) != null) {
            std.debug.print("unexpected command {s}\n", .{cmd});
            return error.UnexpectedCommand;
        }
    }
}

fn approx(expected: f32, actual: f32) !void {
    try t.expectApproxEqAbs(expected, actual, 0.01);
}

/// Seven real chapters over a two-hour film (avg ~17 min): Chapter Snap is on.
const SPARSE_CHAPTERS =
    \\{"chapters":[{"start":0.0,"title":"Prologue"},{"start":312.5,"title":""},{"start":620.0,"title":"Chapter 03"},
    \\{"start":640.0,"title":"The Heist"},{"start":905.0,"title":"Night Drive"},{"start":1800.0,"title":"Dawn"},
    \\{"start":7100.0,"title":"Credits"}],"print":null,"print_verified":false}
;

fn playing(app: *state.AppState, pos: f32) !void {
    app.setPlaybackState(true, false, pos, 7200.0, "Heat", "4K");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(SPARSE_CHAPTERS);
    try t.expect(app.chapterSnapEnabled());
    app.seek_step = .s15;
    drain(app);
}

fn taps(app: *state.AppState, action: types.DpadAction, n: usize) void {
    for (0..n) |_| app.onDpad(action);
}

test "Chapter Snap: the first two tap rungs never snap, even beside a chapter start" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playing(&app, 600.0);
    app.onDpad(.right); // +15 → 615 (620 is 5 s away)
    try approx(615.0, app.playback.displayPosSecs(app.seek_step));
    try t.expect(app.playback.skip_snap_secs == null);
    app.onDpad(.right); // +30 → 630 (640 is 10 s away)
    try approx(630.0, app.playback.displayPosSecs(app.seek_step));
    try t.expect(app.playback.skip_snap_chapter == null);
    try t.expectEqual(@as(f32, 0.0), app.chapterSnapHotFraction());
}

test "Chapter Snap: a long tap jump lands on the nearest chapter start inside the window" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playing(&app, 600.0);
    taps(&app, .right, 3); // +60 → 660: 640 is 20 s away (> 15 s window) → no snap
    try approx(660.0, app.playback.displayPosSecs(app.seek_step));
    try t.expect(app.playback.skip_snap_secs == null);
    taps(&app, .right, 2); // +5m → 900: Night Drive at 905 (window 20 s) → snap
    try approx(905.0, app.playback.displayPosSecs(app.seek_step));
    try t.expectEqual(@as(?u16, 4), app.playback.skip_snap_chapter);
    try approx(905.0 / 7200.0, app.chapterSnapHotFraction());
    var buf: [96]u8 = undefined;
    try t.expectEqualStrings("Ch 5 · Night Drive", app.chapterSnapLabel(4, &buf));
    try t.expectEqualStrings("Ch 2", app.chapterSnapLabel(1, &buf));
    // The scrub pill and Chapters pill follow the snapped thumb.
    try t.expectEqual(@as(usize, 4), app.currentChapterIndex());

    // Never compounded: the next rung recomputes from the anchor (600 + 10m = 1200, no chapter).
    app.onDpad(.right);
    try approx(1200.0, app.playback.displayPosSecs(app.seek_step));
    try t.expect(app.playback.skip_snap_secs == null);
    // Stepping back down a rung snaps again to the same start.
    app.onDpad(.left);
    try approx(905.0, app.playback.displayPosSecs(app.seek_step));

    // The commit lands exactly on the chapter start, and the snap clears.
    for (0..20) |_| app.update(0.05);
    try t.expect(!app.playback.skip_active);
    try expectSeek(&app, "\"secs\":905.00,\"relative\":false");
    try t.expect(app.playback.skip_snap_secs == null);
    try t.expect(app.chapterSnapHot() == null);
}

test "Chapter Snap: backward jumps snap behind the anchor by at least one seek step" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playing(&app, 1210.0);
    taps(&app, .left, 5); // -5m → 910: Night Drive at 905
    try approx(905.0, app.playback.displayPosSecs(app.seek_step));
    // A chapter at the anchor itself is never a target: from 920, -5m → 620 snaps to 620
    // (exact), not to anything at/after the anchor.
    app.setPlaybackState(true, false, 920.0, 7200.0, "Heat", "4K");
    app.playback.clearSkip();
    taps(&app, .left, 5);
    try approx(620.0, app.playback.displayPosSecs(app.seek_step));
    try t.expectEqual(@as(?u16, 2), app.playback.skip_snap_chapter);
}

test "Chapter Snap: chapters past 98% of the runtime are never targets" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playing(&app, 6800.0);
    taps(&app, .right, 5); // +5m → 7100: the Credits chapter sits at 98.6%
    try approx(7100.0, app.playback.displayPosSecs(app.seek_step));
    try t.expect(app.playback.skip_snap_secs == null);
}

test "Chapter Snap: hold-scrub lands exactly on each chapter start with a 0.35 s detent" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playing(&app, 600.0);
    app.onDpadRepeat(.right, false); // fresh press: +15 pending
    app.onDpadRepeat(.right, true); // 615 → 630 crosses 620: land on 620
    try approx(620.0, app.playback.pos_secs);
    try expectSeek(&app, "\"secs\":620.00");
    try t.expectEqual(@as(?usize, 2), app.chapterSnapHot());
    try approx(620.0 / 7200.0, app.chapterSnapHotFraction());
    // Same-direction repeats inside the detent are swallowed.
    app.onDpadRepeat(.right, true);
    app.onDpadRepeat(.right, true);
    try approx(620.0, app.playback.displayPosSecs(app.seek_step));
    try expectNoCmd(&app, "\"cmd\":\"seek\"");
    try t.expect(app.needsNextFrame());
    // The detent expires and the scrub moves on, then catches The Heist at 640.
    app.update(0.36);
    try t.expect(app.chapterSnapHot() == null);
    app.onDpadRepeat(.right, true); // 620 → 635
    try approx(635.0, app.playback.displayPosSecs(app.seek_step));
    app.onDpadRepeat(.right, true); // 635 → 650 crosses 640
    try approx(640.0, app.playback.displayPosSecs(app.seek_step));
    try t.expectEqual(@as(?usize, 3), app.chapterSnapHot());
    // The opposite direction clears the detent at once and scrubs back past nothing new.
    app.onDpadRepeat(.left, true); // 640 → 625
    try approx(625.0, app.playback.displayPosSecs(app.seek_step));
    app.onDpadRepeat(.left, true); // 625 → 610 crosses 620
    try approx(620.0, app.playback.displayPosSecs(app.seek_step));
    try t.expectEqual(@as(i8, -1), app.playback.scrub_detent_dir);
    // A fresh press releases the detent too.
    app.onDpadRepeat(.left, false);
    try t.expectEqual(@as(f32, 0.0), app.playback.scrub_detent_secs);
}

test "Chapter Snap: FF / RW share the magnet (taps and hold)" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playing(&app, 600.0);
    for (0..5) |_| app.onSeekInput(1, false);
    try approx(905.0, app.playback.displayPosSecs(app.seek_step));
    for (0..20) |_| app.update(0.05);
    try expectSeek(&app, "\"secs\":905.00");
    for (0..30) |_| app.update(0.05);
    // Hold RW from 905: 890 ... crosses nothing until 640.
    app.onSeekInput(-1, false);
    for (0..17) |_| app.onSeekInput(-1, true);
    try approx(640.0, app.playback.displayPosSecs(app.seek_step));
}

test "Picture: Fit / Fill is offered only for video more than 4% away from 16:9" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    app.setPlaybackState(true, false, 10.0, 9000.0, "Dune", "4K");
    try t.expect(!app.videoZoomable()); // not reported yet
    const cases = [_]struct { a: []const u8, zoom: bool }{
        .{ .a = "1.7778", .zoom = false },
        .{ .a = "1.80", .zoom = false },
        .{ .a = "1.85", .zoom = true },
        .{ .a = "2.39", .zoom = true },
        .{ .a = "1.3333", .zoom = true },
        .{ .a = "1.70", .zoom = true },
    };
    for (cases) |c| {
        var buf: [64]u8 = undefined;
        try app.setVideoGeometryJson(try std.fmt.bufPrint(&buf, "{{\"aspect\":{s}}}", .{c.a}));
        try t.expectEqual(c.zoom, app.videoZoomable());
    }
    // Junk aspects are ignored (the last good one stands); 0 clears.
    try app.setVideoGeometryJson("{\"aspect\":2.39}");
    try app.setVideoGeometryJson("{\"aspect\":40.0}");
    try t.expectApproxEqAbs(@as(f32, 2.39), app.playback.video_aspect, 0.001);
    try app.setVideoGeometryJson("{\"aspect\":0}");
    try t.expect(!app.videoZoomable());
    try t.expectError(error.InvalidVideoGeometry, app.setVideoGeometryJson("[]"));
}

test "Picture: the rail's fourth tab appears for scope video and picks Fit or Fill" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    app.setPlaybackState(true, false, 10.0, 9000.0, "Dune", "4K");
    app.chapters_enabled = true;
    try app.setPlaybackInfoJson(SPARSE_CHAPTERS);
    app.openPlaybackRail(.style);
    // 16:9 (or unknown): Right on Style stays put.
    app.onDpad(.right);
    try t.expectEqual(types.PlaybackRailTab.style, app.playback_rail.tab);
    try t.expect(!app.railTabAvailable(.picture));

    // 2.39:1 arrives: Picture is the tab after Style, opened on the active choice (Fit).
    try app.setVideoGeometryJson("{\"aspect\":2.39,\"fit\":\"fit\"}");
    app.onDpad(.right);
    try t.expectEqual(types.PlaybackRailTab.picture, app.playback_rail.tab);
    try t.expectEqual(@as(usize, 0), app.playback_rail.selected_idx);
    drain(&app);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"set_video_fit\",\"mode\":\"fill\"}");
    try t.expectEqual(types.VideoFit.fill, app.playback.video_fit);
    try t.expect(app.playback_rail.open); // stays open to watch the picture change
    // OK on the active choice closes the rail.
    app.onDpad(.select);
    try t.expect(!app.playback_rail.open);
    try expectNoCmd(&app, "set_video_fit");

    // Reopening lands on Fill; Up / Fit switches back.
    app.openPlaybackRail(.picture);
    try t.expectEqual(@as(usize, 1), app.playback_rail.selected_idx);
    app.onDpad(.up);
    app.onDpad(.select);
    try expectCmd(&app, "\"mode\":\"fit\"");
    // Left steps back to Style.
    app.onDpad(.left);
    try t.expectEqual(types.PlaybackRailTab.style, app.playback_rail.tab);

    // The shell's remembered Fill (per film / series) arrives without echoing a command.
    drain(&app);
    try app.setVideoGeometryJson("{\"fit\":\"fill\"}");
    try t.expectEqual(types.VideoFit.fill, app.playback.video_fit);
    try expectNoCmd(&app, "set_video_fit");

    // Geometry never clobbers chapters.
    try t.expectEqual(@as(usize, 7), app.chapters().len);

    // Becoming 16:9 while on the Picture tab falls back to Style.
    app.onDpad(.right);
    try t.expectEqual(types.PlaybackRailTab.picture, app.playback_rail.tab);
    try app.setVideoGeometryJson("{\"aspect\":1.7778}");
    try t.expectEqual(types.PlaybackRailTab.style, app.playback_rail.tab);

    // Stopping playback forgets the geometry.
    try app.setVideoGeometryJson("{\"aspect\":2.39,\"fit\":\"fill\"}");
    app.setPlaybackState(false, false, 0.0, 0.0, "", "");
    try t.expectEqual(@as(f32, 0.0), app.playback.video_aspect);
    try t.expectEqual(types.VideoFit.fit, app.playback.video_fit);
}

// =============================================================================
// Settings › Playback › Chapters (default Off)
// =============================================================================

/// Same chaptered two-hour film as `playing`, but with the Chapters setting left as the user has it.
fn playingRaw(app: *state.AppState, pos: f32) !void {
    app.setPlaybackState(true, false, pos, 7200.0, "Heat", "4K");
    try app.setPlaybackInfoJson(SPARSE_CHAPTERS);
    app.seek_step = .s15;
    drain(app);
}

fn hasChaptersControl(app: *const state.AppState) bool {
    var buf: [types.OsdControl.count - 1]types.OsdControl = undefined;
    for (app.osdControlOrder(&buf)) |c| if (c == .chapters) return true;
    return false;
}

test "Chapters setting: Off by default hides ticks, pill, control, rail and snapping on a chaptered file" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try t.expect(!app.chapters_enabled);
    try playingRaw(&app, 600.0);

    var ticks: [types.MAX_CHAPTER_TICKS]f32 = undefined;
    try t.expect(!app.chaptersUsable());
    try t.expect(!app.chapterSnapEnabled());
    try t.expectEqual(@as(usize, 0), app.scrubTicks(&ticks));
    try t.expect(!hasChaptersControl(&app));
    app.openChapterRail();
    try t.expect(!app.playback_rail.open);

    // The same +5m jump that snaps to Night Drive (905) with Chapters on lands on the plain rung.
    taps(&app, .right, 5);
    try approx(900.0, app.playback.displayPosSecs(app.seek_step));
    try t.expect(app.playback.skip_snap_chapter == null);
    try t.expectEqual(@as(f32, 0.0), app.chapterSnapHotFraction());
}

test "Chapters setting: turning it On brings back ticks, the control and magnetic snapping" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playingRaw(&app, 600.0);
    try app.setSettingsJson("{\"chapters_enabled\":true}");
    try t.expect(app.chapters_enabled);

    var ticks: [types.MAX_CHAPTER_TICKS]f32 = undefined;
    try t.expect(app.chaptersUsable());
    try t.expect(app.chapterSnapEnabled());
    try t.expect(app.scrubTicks(&ticks) >= 4);
    try t.expect(hasChaptersControl(&app));
    taps(&app, .right, 5);
    try approx(905.0, app.playback.displayPosSecs(app.seek_step));
    try t.expectEqual(@as(?u16, 4), app.playback.skip_snap_chapter);
}

test "Chapters setting: turning it Off mid-playback closes the Chapters rail and drops the snap, leaving skip segments alone" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try playing(&app, 600.0);
    app.skip_segments_mode = .auto_all;
    app.auto_play_next_enabled = true;
    app.playback.osd_control = .chapters;
    app.openChapterRail();
    try t.expect(app.playback_rail.open and app.playback_rail.chapters);

    app.setChaptersEnabled(false);
    try t.expect(!app.playback_rail.open);
    try t.expect(app.playback.osd_control != .chapters);
    try t.expect(!hasChaptersControl(&app));
    try t.expect(app.chapterSnapHot() == null);
    try t.expectEqual(types.SkipSegmentsMode.auto_all, app.skip_segments_mode);
    try t.expect(app.auto_play_next_enabled);

    // A pending magnetized jump loses its snap the moment chapters go away.
    app.setChaptersEnabled(true);
    taps(&app, .right, 5);
    try t.expectEqual(@as(?u16, 4), app.playback.skip_snap_chapter);
    app.setChaptersEnabled(false);
    try t.expect(app.playback.skip_snap_chapter == null);
    try t.expect(app.playback.skip_snap_secs == null);
}

test "Chapters setting: persisted through set_playback_settings, the settings patch and Reset" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    var rows_buf: [state.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    app.settings_tab = .playback;
    const rows = app.settingsRows(&rows_buf);
    var chapters_at: ?usize = null;
    var skip_at: ?usize = null;
    for (rows, 0..) |r, i| {
        if (r == .chapters) chapters_at = i;
        if (r == .skip_segments) skip_at = i;
    }
    try t.expectEqual(skip_at.? + 1, chapters_at.?);
    try t.expect(types.SettingsRowId.chapters.isToggle());

    app.activateSettingsRow(.chapters, false);
    try t.expect(app.chapters_enabled);
    try expectCmd(&app, "\"chapters_enabled\":true");
    app.activateSettingsRow(.chapters, false);
    try t.expect(!app.chapters_enabled);
    try expectCmd(&app, "\"chapters_enabled\":false");

    const on = try json_parse.parseSettingsPatch(t.allocator, "{\"chapters_enabled\":true}");
    try t.expectEqual(@as(?bool, true), on.chapters_enabled);
    const absent = try json_parse.parseSettingsPatch(t.allocator, "{\"auto_play_next\":false}");
    try t.expectEqual(@as(?bool, null), absent.chapters_enabled);

    try app.setSettingsJson("{\"chapters_enabled\":true}");
    try t.expect(app.chapters_enabled);
    drain(&app);
    app.resetAllSettings();
    try t.expect(!app.chapters_enabled);
    try expectCmd(&app, "\"chapters_enabled\":false");
}

// =============================================================================
// Per-episode ratings on TV episode cards
// =============================================================================

test "Episode ratings: TV season episodes keep valid scores and drop unrated / out-of-range ones" {
    const raw =
        \\{"media_id":"series:1399","tmdb_id":1399,"season":1,"name":"Season 1","episodes":[
        \\ {"season":1,"episode":1,"title":"Winter Is Coming","overview":"","rating":8.6},
        \\ {"season":1,"episode":2,"title":"The Kingsroad","overview":"","rating":0.0},
        \\ {"season":1,"episode":3,"title":"Lord Snow","overview":"","rating":11.2},
        \\ {"season":1,"episode":4,"title":"Cripples","overview":"","rating":null},
        \\ {"season":1,"episode":5,"title":"The Wolf and the Lion","overview":"","rating":10}
        \\]}
    ;
    var payload = try json_parse.parseSeriesPayload(t.allocator, raw);
    defer payload.deinit(t.allocator);
    const eps = payload.season.episodes;
    try t.expectEqual(@as(usize, 5), eps.len);
    try t.expectApproxEqAbs(@as(f32, 8.6), eps[0].rating.?, 0.001);
    try t.expectApproxEqAbs(@as(f32, 8.6), eps[0].displayRating().?, 0.001);
    try t.expect(eps[1].rating == null);
    try t.expect(eps[2].rating == null);
    try t.expect(eps[3].rating == null);
    try t.expectApproxEqAbs(@as(f32, 10.0), eps[4].rating.?, 0.001);

    // A stray hand-built item is still guarded at render time.
    var odd = eps[0];
    odd.rating = 0.01;
    try t.expect(odd.displayRating() == null);
}

test "Episode ratings: anime work units (shell-adapted) carry scores into the episode list and the tray" {
    // The Android shell adapts `WorkUnitItem`s into `SeasonEpisodesResponse` episodes on the spine season.
    const season_raw =
        \\{"media_id":"anime:21","season":2,"name":"Cour 2","episodes":[
        \\ {"season":2,"episode":13,"title":"Unit 13","overview":"","air_date":"2026-10-04","runtime_mins":24,"rating":7.9,"still_path":null,"progress":null},
        \\ {"season":2,"episode":14,"title":"Unit 14","overview":"","air_date":"9999-12-31","runtime_mins":null,"rating":null,"still_path":null,"progress":null}
        \\]}
    ;
    var payload = try json_parse.parseSeriesPayload(t.allocator, season_raw);
    defer payload.deinit(t.allocator);
    try t.expectApproxEqAbs(@as(f32, 7.9), payload.season.episodes[0].displayRating().?, 0.001);
    try t.expect(payload.season.episodes[1].displayRating() == null);

    const queue_raw =
        \\{"active":true,"series_id":"anime:21","show_title":"Show","is_anime":true,"current_season":2,"current_episode":13,
        \\ "episode_title":"Unit 13","loaded_season":2,"episodes":[
        \\ {"season":2,"episode":13,"title":"Unit 13","overview":"","runtime_mins":24,"rating":7.9,"still_path":null,"progress":null},
        \\ {"season":2,"episode":14,"title":"Unit 14","overview":"","runtime_mins":24,"rating":-1,"still_path":null,"progress":null}
        \\]}
    ;
    var q = try json_parse.parsePlaybackQueuePayload(t.allocator, queue_raw);
    defer q.deinit(t.allocator);
    try t.expectEqual(@as(usize, 2), q.episodes.len);
    try t.expectApproxEqAbs(@as(f32, 7.9), q.episodes[0].rating.?, 0.001);
    try t.expect(q.episodes[1].rating == null);
}
