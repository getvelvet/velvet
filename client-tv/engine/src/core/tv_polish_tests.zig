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

fn expectCmd(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, needle) != null) return;
    }
    std.debug.print("expected a command containing {s}\n", .{needle});
    return error.ExpectedCommand;
}

fn expectNoCmd(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, needle) != null) {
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

// =============================================================================
// Mark Watched / Unwatched (Detail, Seasons & Episodes) — Brain `POST /api/v1/watched`
// =============================================================================

/// Pops until the next `mark_watched` command; it must equal `want` exactly.
fn expectMarkCmd(app: *state.AppState, want: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"cmd\":\"mark_watched\"") == null) continue;
        try t.expectEqualStrings(want, cmd);
        return;
    }
    std.debug.print("expected {s}, queue empty\n", .{want});
    return error.ExpectedCommand;
}

const MARK_HOME_JSON =
    \\{"rails":[{"id":"trending_movies","section":"movies","title":"Trending","card_style":"poster","items":[
    \\ {"id":"movie:693134","ids":{"tmdb":693134},"kind":"movie","title":"Dune: Part Two","overview":"","runtime_mins":166,
    \\  "progress":{"percent":30.0,"position_secs":2988.0,"duration_secs":9960.0,"watched":false}},
    \\ {"id":"movie:1","kind":"movie","title":"Other","overview":""}
    \\]}]}
;

fn openDuneDetail(app: *state.AppState) !void {
    try app.setHomeJson(MARK_HOME_JSON);
    var item = try app.home.?.rails[0].items[0].clone(t.allocator);
    defer item.deinit(t.allocator);
    app.openDetail(&item);
    drain(app);
}

fn focusDetail(app: *state.AppState, act: types.DetailAction) !void {
    var abuf: [7]types.DetailAction = undefined;
    const acts = app.detailActions(&abuf);
    for (acts, 0..) |a, i| {
        if (a == act) {
            app.detail_action_idx = i;
            return;
        }
    }
    return error.ActionMissing;
}

test "Mark watched: Movie Detail emits the title mark, flips progress at once and mirrors cached cards" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openDuneDetail(&app);

    var abuf: [7]types.DetailAction = undefined;
    const acts = app.detailActions(&abuf);
    // Play · Choose Source · From Beginning · Trailer Audio · Mark Watched · Save · Remove
    try t.expectEqual(types.DetailAction.mark_watched, acts[acts.len - 3]);
    try t.expectEqual(types.DetailAction.toggle_saved, acts[acts.len - 2]);
    try t.expectEqual(types.DetailAction.remove_history, acts[acts.len - 1]);

    try focusDetail(&app, .mark_watched);
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"movie:693134","kind":"movie","title":"Dune: Part Two","scope":"title","watched":true}
    );
    const d = &app.detail_item.?;
    try t.expect(d.isWatched());
    try approx(100.0, d.progress.?.percent);
    try t.expect(!d.hasResume());
    // The Home card's badge follows without a network round trip; other cards are untouched.
    try t.expect(app.home.?.rails[0].items[0].isWatched());
    try t.expect(app.home.?.rails[0].items[1].progress == null);
    // `From Beginning` left the grid: OK is still on Mark Watched (now `Mark Unwatched`).
    const after = app.detailActions(&abuf);
    try t.expectEqual(types.DetailAction.mark_watched, after[app.detail_action_idx]);
    for (after) |a| try t.expect(a != .play_from_beginning);

    // OK again unmarks: progress clears everywhere.
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"movie:693134","kind":"movie","title":"Dune: Part Two","scope":"title","watched":false}
    );
    try t.expect(app.detail_item.?.progress == null);
    try t.expect(!app.home.?.rails[0].items[0].isWatched());
    const cleared = app.detailActions(&abuf);
    try t.expectEqual(types.DetailAction.mark_watched, cleared[app.detail_action_idx]);
    try t.expect(cleared[cleared.len - 1] != .remove_history);

    // A shell OK verdict keeps the mark; episodic items never get the movie button.
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"movie:693134\",\"scope\":\"title\",\"watched\":false}");
    try t.expect(app.detail_item.?.progress == null);
    try t.expect(!app.mark_undo.active);
}

test "Mark watched: a failed title mark rolls Detail and the cached cards back to the exact prior progress" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openDuneDetail(&app);
    try focusDetail(&app, .mark_watched);
    app.onDpad(.select);
    drain(&app);
    try t.expect(app.detail_item.?.isWatched());

    // A verdict for some other title is ignored.
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"movie:1\",\"scope\":\"title\",\"watched\":true}");
    try t.expect(app.detail_item.?.isWatched());

    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"movie:693134\",\"scope\":\"title\",\"watched\":true}");
    const d = &app.detail_item.?;
    try t.expect(!d.isWatched());
    try t.expect(d.hasResume());
    try approx(30.0, d.progress.?.percent);
    try t.expect(app.home.?.rails[0].items[0].hasResume());
    var abuf: [7]types.DetailAction = undefined;
    const acts = app.detailActions(&abuf);
    try t.expectEqual(types.DetailAction.mark_watched, acts[app.detail_action_idx]);
}

const MARK_SERIES_JSON =
    \\{"item":{"id":"series:777","ids":{"tmdb":777},"kind":"series","title":"Severance","overview":""},
    \\ "seasons":[
    \\  {"season_number":1,"name":"Season 1","overview":"","episode_count":4,"poster_path":null,"watched_count":1,"in_progress_episode":2},
    \\  {"season_number":2,"name":"Season 2","overview":"","episode_count":2,"poster_path":null,"watched_count":0,"in_progress_episode":null}
    \\ ],
    \\ "active_season":1,
    \\ "episodes":[
    \\  {"season":1,"episode":1,"title":"Good News About Hell","overview":"","air_date":"2022-02-18","runtime_mins":57,"progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":2,"title":"Half Loop","overview":"","air_date":"2022-02-18","runtime_mins":53,"progress":{"percent":40.0,"position_secs":1272.0,"watched":false}},
    \\  {"season":1,"episode":3,"title":"In Perpetuity","overview":"","air_date":null,"runtime_mins":49,"progress":null},
    \\  {"season":1,"episode":4,"title":"The You You Are","overview":"","air_date":"2099-01-01","runtime_mins":51,"progress":null}
    \\ ],
    \\ "next_up":null}
;

fn openSeverance(app: *state.AppState) !void {
    var item = types.MediaItem{
        .id = @constCast("series:777"),
        .ids = .{ .tmdb = 777 },
        .kind = .series,
        .title = @constCast("Severance"),
        .overview = @constCast(""),
    };
    app.openSeries(&item, .browse);
    try app.setSeriesJson(MARK_SERIES_JSON);
    drain(app);
}

test "Mark watched: Right on an episode row focuses its chip, OK toggles it, Long-OK still opens Sources" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openSeverance(&app);
    try t.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    try t.expectEqual(types.SeriesEpisodeFocus.row, app.series_ep_focus);
    // Up Next pick: E2 is in progress.
    try t.expectEqual(@as(usize, 1), app.episode_idx);

    // Long-OK on the row keeps opening the Source Picker for that episode (no mark emitted).
    app.onDpad(.long_select);
    try t.expect(app.source_picker.open);
    try expectNoCmd(&app, "mark_watched");
    app.onDpad(.back);
    try t.expect(!app.source_picker.open);
    try t.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    drain(&app);

    // Right → chip; OK marks E2 (in progress) watched at once.
    app.onDpad(.right);
    try t.expectEqual(types.SeriesEpisodeFocus.mark_episode, app.series_ep_focus);
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"series:777","kind":"series","title":"Severance","scope":"episode","watched":true,"season":1,"episode":2}
    );
    try t.expect(app.series.episodes[1].isWatched());
    try t.expect(!app.series.episodes[1].inProgress());
    try t.expectEqual(@as(u16, 2), app.series.seasons[0].watched_count);

    // Long-OK from the chip is still Sources, never a mark.
    app.onDpad(.long_select);
    try t.expect(app.source_picker.open);
    try expectNoCmd(&app, "mark_watched");
    app.onDpad(.back);
    drain(&app);

    // Down walks to E3 on the chip; OK marks it; OK again unmarks it.
    app.onDpad(.down);
    try t.expectEqual(@as(usize, 2), app.episode_idx);
    try t.expectEqual(types.SeriesEpisodeFocus.mark_episode, app.series_ep_focus);
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"series:777","kind":"series","title":"Severance","scope":"episode","watched":true,"season":1,"episode":3}
    );
    try t.expectEqual(@as(u16, 3), app.series.seasons[0].watched_count);
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"series:777","kind":"series","title":"Severance","scope":"episode","watched":false,"season":1,"episode":3}
    );
    try t.expect(app.series.episodes[2].progress == null);
    try t.expectEqual(@as(u16, 2), app.series.seasons[0].watched_count);

    // A failed unmark restores E3's watched state and the season count.
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"series:777\",\"scope\":\"episode\",\"watched\":false,\"season\":1,\"episode\":3}");
    try t.expect(app.series.episodes[2].isWatched());
    try t.expectEqual(@as(u16, 3), app.series.seasons[0].watched_count);

    // Left (or Back) returns to the row, where OK plays again.
    app.onDpad(.left);
    try t.expectEqual(types.SeriesEpisodeFocus.row, app.series_ep_focus);
    try t.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    app.onDpad(.left);
    try t.expectEqual(types.FocusZone.series_seasons, app.focus_zone);
}

test "Mark watched: Up from the first episode reaches Mark season watched; it completes aired episodes only" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openSeverance(&app);
    try t.expect(app.seasonHasAired());
    try t.expect(!app.seasonAllAiredWatched());

    app.onDpad(.up); // E2 → E1
    try t.expectEqual(@as(usize, 0), app.episode_idx);
    app.onDpad(.up); // E1 → season header chip
    try t.expectEqual(types.SeriesEpisodeFocus.mark_season, app.series_ep_focus);
    try t.expectEqual(types.FocusZone.series_episodes, app.focus_zone);

    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"series:777","kind":"series","title":"Severance","scope":"season","watched":true,"season":1}
    );
    // E1–E3 aired (E3 has no date) and are watched; E4 airs in 2099 and stays untouched.
    for (app.series.episodes[0..3]) |*e| try t.expect(e.isWatched());
    try t.expect(app.series.episodes[3].progress == null);
    try t.expect(app.seasonAllAiredWatched());
    try t.expectEqual(@as(u16, 3), app.series.seasons[0].watched_count);

    // The shell's re-sync of the same season keeps focus on the chip instead of jumping to Up Next.
    try app.setSeriesJson(MARK_SERIES_JSON);
    try t.expectEqual(types.SeriesEpisodeFocus.mark_season, app.series_ep_focus);
    try t.expectEqual(@as(usize, 0), app.episode_idx);
    drain(&app);

    // Server state came back (E1 only watched): OK marks again; then a failed verdict rolls it all back.
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"series:777","kind":"series","title":"Severance","scope":"season","watched":true,"season":1}
    );
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"series:777\",\"scope\":\"season\",\"watched\":true,\"season\":1}");
    try t.expect(app.series.episodes[0].isWatched());
    try t.expect(app.series.episodes[1].inProgress());
    try t.expect(app.series.episodes[2].progress == null);
    try t.expectEqual(@as(u16, 1), app.series.seasons[0].watched_count);

    // With every aired episode watched, the same chip unmarks the season.
    app.onDpad(.select);
    drain(&app);
    try t.expect(app.seasonAllAiredWatched());
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"series:777","kind":"series","title":"Severance","scope":"season","watched":false,"season":1}
    );
    for (app.series.episodes) |*e| try t.expect(!e.isWatched());
    try t.expectEqual(@as(u16, 0), app.series.seasons[0].watched_count);

    // Down returns to the first row; Left from Mark season watched steps to Save, then to the season stack.
    app.onDpad(.down);
    try t.expectEqual(types.SeriesEpisodeFocus.row, app.series_ep_focus);
    try t.expectEqual(@as(usize, 0), app.episode_idx);
    app.onDpad(.up);
    app.onDpad(.left);
    try t.expectEqual(types.SeriesEpisodeFocus.save_title, app.series_ep_focus);
    app.onDpad(.left);
    try t.expectEqual(types.FocusZone.series_seasons, app.focus_zone);
    try t.expectEqual(types.SeriesEpisodeFocus.row, app.series_ep_focus);
}

test "Mark watched: an anime franchise spine marks the part season with the work id" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    var item = types.MediaItem{
        .id = @constCast("al:117"),
        .kind = .anime,
        .title = @constCast("Frieren"),
        .overview = @constCast(""),
        .work_id = 117,
    };
    app.openSeries(&item, .browse);
    try expectCmd(&app, "\"cmd\":\"load_work\"");
    try app.setSeriesJson(
        \\{"item":{"id":"al:117","kind":"anime","title":"Frieren","overview":"","work_id":117},"work_native":true,
        \\ "seasons":[{"season_number":1,"name":"Part 1","overview":"","episode_count":2,"watched_count":0},
        \\            {"season_number":2,"name":"Part 2","overview":"","episode_count":2,"watched_count":0}],
        \\ "active_season":2,
        \\ "episodes":[{"season":2,"episode":1,"title":"A","overview":"","progress":null},
        \\             {"season":2,"episode":2,"title":"B","overview":"","progress":null}],
        \\ "next_up":null}
    );
    drain(&app);
    app.episode_idx = 0;
    app.onDpad(.up);
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"al:117","kind":"anime","title":"Frieren","scope":"season","watched":true,"season":2,"work_id":117}
    );
    app.onDpad(.down);
    app.onDpad(.right);
    app.onDpad(.select);
    try expectMarkCmd(&app,
        \\{"cmd":"mark_watched","media_id":"al:117","kind":"anime","title":"Frieren","scope":"episode","watched":false,"season":2,"episode":1,"work_id":117}
    );
}

test "Mark watched: history-action payload parses the mark verdict fields" {
    var p = try json_parse.parseHistoryAction(t.allocator,
        \\{"action":"mark_watched","ok":false,"media_id":"series:777","scope":"episode","watched":true,"season":1,"episode":4}
    );
    defer p.deinit(t.allocator);
    try t.expectEqual(types.HistoryActionKind.mark_watched, p.action);
    try t.expect(!p.ok);
    try t.expect(p.watched);
    try t.expectEqual(types.MarkWatchedScope.episode, p.scope);
    try t.expectEqual(@as(?u16, 1), p.season);
    try t.expectEqual(@as(?u16, 4), p.episode);
}

// =============================================================================
// Stage 3A: Translate foreign dialogue (Subtitles) + Brain address (Remote & Brain)
// =============================================================================

test "Translate foreign dialogue: fully expanded Subtitles is 10 rows, fits the buffer and the list without scrolling" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    app.settings_tab = .subtitles;
    app.subtitle_default = .on;
    app.subtitle_style = .glass; // reveals Plate opacity
    app.stream_styling = .velvet; // reveals Speaker & SFX
    var buf: [state.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    const rows = app.settingsRows(&buf);
    try t.expectEqual(@as(usize, 10), rows.len);
    try t.expect(rows.len <= state.SETTINGS_MAX_ROWS);
    try t.expectEqual(types.SettingsRowId.sub_lang, rows[1]);
    try t.expectEqual(types.SettingsRowId.sub_translate_foreign, rows[2]);
    try t.expectEqual(types.SettingsRowId.sub_speaker_sfx, rows[rows.len - 1]);
    // A two-option choice row under TRACK DEFAULTS, not an On/Off toggle and never tucked.
    const row = types.SettingsRowId.sub_translate_foreign;
    try t.expectEqual(@as(usize, 2), row.optionCount());
    try t.expect(row.isChoice());
    try t.expect(!row.isToggle());
    try t.expect(!row.isTucked());
    try t.expect(row.groupHeader() == null);
    try t.expect(app.settingsContentHeight() <= state.SETTINGS_LIST_HEIGHT);

    // Focusing the last row keeps the scroll window at rest (the content fits the list).
    app.settings_idx = rows.len - 1;
    try t.expectEqual(types.SettingsRowId.sub_speaker_sfx, app.focusedSettingsRow());
    try approx(0.0, app.settings_scroll_y.target);

    // Subtitles Off tucks Preferred language but keeps Translate foreign dialogue reachable.
    app.subtitle_default = .off;
    const off_rows = app.settingsRows(&buf);
    try t.expectEqual(@as(usize, 9), off_rows.len);
    try t.expectEqual(types.SettingsRowId.sub_translate_foreign, off_rows[1]);
}

test "Translate foreign dialogue: OK toggles, Column 3 selects, patch hydrates and Reset restores Auto" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try t.expect(app.sub_translate_foreign);
    try t.expectEqual(@as(usize, 0), app.settingsActiveOptionIndex(.sub_translate_foreign));

    app.activateSettingsRow(.sub_translate_foreign, false);
    try t.expect(!app.sub_translate_foreign);
    try t.expectEqual(@as(usize, 1), app.settingsActiveOptionIndex(.sub_translate_foreign));
    try expectCmd(&app, "\"translate_foreign\":false");

    app.selectSettingsOption(.sub_translate_foreign, 0);
    try t.expect(app.sub_translate_foreign);
    try expectCmd(&app, "\"translate_foreign\":true");
    // Re-selecting the active option emits nothing.
    app.selectSettingsOption(.sub_translate_foreign, 0);
    try t.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // The longest wire values still fit the 512-byte command buffer with the new key.
    app.subtitle_style = .high_contrast;
    app.subtitle_lang = .device_default;
    app.subtitle_default = .forced_only;
    app.stream_styling = .as_authored;
    app.reduced_motion = true;
    app.selectSettingsOption(.sub_translate_foreign, 1);
    const cmd = app.popCommand().?;
    defer t.allocator.free(cmd);
    try t.expect(std.mem.find(u8, cmd, "\"cmd\":\"set_subtitle_settings\"") != null);
    try t.expect(std.mem.endsWith(u8, cmd, "\"speaker_sfx\":true,\"translate_foreign\":false}"));

    const off = try json_parse.parseSettingsPatch(t.allocator, "{\"translate_foreign\":false}");
    try t.expectEqual(@as(?bool, false), off.sub_translate_foreign);
    const absent = try json_parse.parseSettingsPatch(t.allocator, "{\"sub_speaker_sfx\":false}");
    try t.expectEqual(@as(?bool, null), absent.sub_translate_foreign);
    const junk = try json_parse.parseSettingsPatch(t.allocator, "{\"translate_foreign\":\"off\"}");
    try t.expectEqual(@as(?bool, null), junk.sub_translate_foreign);

    try app.setSettingsJson("{\"translate_foreign\":true}");
    try t.expect(app.sub_translate_foreign);
    try app.setSettingsJson("{\"translate_foreign\":false}");
    try t.expect(!app.sub_translate_foreign);
    drain(&app);
    app.resetAllSettings();
    try t.expect(app.sub_translate_foreign);
    try expectCmd(&app, "\"translate_foreign\":true");
}

test "Brain address: sits under VELVET BRAIN before Reconnect and emits edit_brain_url only as an action" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    app.settings_tab = .remote;
    var buf: [state.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    const rows = app.settingsRows(&buf);
    try t.expectEqual(@as(usize, 4), rows.len);
    try t.expectEqual(types.SettingsRowId.phone_pairing, rows[0]);
    try t.expectEqual(types.SettingsRowId.brain_address, rows[1]);
    try t.expectEqual(types.SettingsRowId.reconnect_brain, rows[2]);
    try t.expectEqualStrings("VELVET BRAIN", types.SettingsRowId.brain_address.groupHeader().?);
    try t.expect(types.SettingsRowId.reconnect_brain.groupHeader() == null);
    try t.expect(types.SettingsRowId.brain_address.isAction());
    try t.expect(!types.SettingsRowId.brain_address.isChoice());

    app.activateSettingsRow(.brain_address, false);
    try t.expectEqual(@as(?[:0]u8, null), app.popCommand());
    app.activateSettingsRow(.brain_address, true);
    const cmd = app.popCommand().?;
    defer t.allocator.free(cmd);
    try t.expectEqualStrings("{\"cmd\":\"edit_brain_url\"}", cmd);

    // Reset never touches the Brain address: no edit/switch command, and runtime source persists.
    try app.setSettingsJson("{\"brain_url\":\"http://192.168.1.50:7420\",\"brain_source\":\"explicit\"}");
    drain(&app);
    app.resetAllSettings();
    try expectNoCmd(&app, "edit_brain_url");
    try t.expectEqual(types.BrainSourceKind.explicit, app.runtime.brain_source);
}

test "Brain address: brain_source runtime display state parses explicit, intent, discovered and default" {
    const explicit = try json_parse.parseSettingsPatch(t.allocator, "{\"brain_source\":\"explicit\"}");
    try t.expect(explicit.has_runtime);
    try t.expectEqual(types.BrainSourceKind.explicit, explicit.runtime.brain_source);
    const intent = try json_parse.parseSettingsPatch(t.allocator, "{\"brain_url\":\"http://a:7420\",\"brain_source\":\"intent\"}");
    try t.expectEqual(types.BrainSourceKind.explicit, intent.runtime.brain_source);
    const discovered = try json_parse.parseSettingsPatch(t.allocator, "{\"brain_url\":\"http://a:7420\",\"brain_source\":\"discovered\"}");
    try t.expectEqual(types.BrainSourceKind.discovered, discovered.runtime.brain_source);
    const unknown = try json_parse.parseSettingsPatch(t.allocator, "{\"brain_url\":\"http://a:7420\",\"brain_source\":\"martian\"}");
    try t.expectEqual(types.BrainSourceKind.default, unknown.runtime.brain_source);
    const missing = try json_parse.parseSettingsPatch(t.allocator, "{\"brain_url\":\"http://a:7420\"}");
    try t.expectEqual(types.BrainSourceKind.default, missing.runtime.brain_source);
    try t.expect(types.BrainSourceKind.explicit.isManual());
    try t.expect(!types.BrainSourceKind.discovered.isManual());

    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setSettingsJson("{\"brain_url\":\"http://192.168.1.50:7420\",\"brain_source\":\"explicit\",\"brain_reachable\":false}");
    try t.expect(app.runtime.brain_source.isManual());
    try app.setSettingsJson("{\"brain_url\":\"http://192.168.1.60:7420\",\"brain_source\":\"discovered\"}");
    try t.expectEqual(types.BrainSourceKind.discovered, app.runtime.brain_source);
}

test "Saved: left drawer section switches All / Movies / TV Shows / Anime feeds, optimistic Save rolls back on failure, and external_saved splices cleanly" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(MARK_HOME_JSON);
    drain(&app);

    // Drawer row 3 is Saved (Movies=0, TV Shows=1, Anime=2, Saved=3, Search=4, Settings=5).
    app.onDpad(.left);
    for (0..3) |_| app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(types.Section.saved, app.section);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try t.expectEqual(@as(usize, 4), app.topTabCount());
    try t.expectEqualStrings("All", app.topTabLabelAt(0));
    try t.expectEqualStrings("Movies", app.topTabLabelAt(1));
    try t.expectEqualStrings("TV Shows", app.topTabLabelAt(2));
    try t.expectEqualStrings("Anime", app.topTabLabelAt(3));
    try expectCmd(&app, "\"feed\":\"saved_all\"");

    // Load saved_all feed and step right to Movies -> saved_movies.
    try app.setFeedJson(
        \\{"feed":"saved_all","title":"Saved","section":"saved","page":1,"has_more":false,"items":[
        \\ {"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"overview":"","saved":true},
        \\ {"id":"series:777","kind":"series","title":"Severance","year":2022,"overview":"","saved":true}
        \\]}
    , false);
    try t.expectEqual(@as(usize, 2), app.gridCount());
    try t.expect(app.gridItem(0).?.saved);

    app.onDpad(.right);
    try t.expectEqual(@as(usize, 1), app.activeTopTabIndex());
    try expectCmd(&app, "\"feed\":\"saved_movies\"");
    app.onDpad(.left);
    try expectCmd(&app, "\"feed\":\"saved_all\"");
    try app.setFeedJson(
        \\{"feed":"saved_all","title":"Saved","section":"saved","page":1,"has_more":false,"items":[
        \\ {"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"overview":"","saved":true},
        \\ {"id":"series:777","kind":"series","title":"Severance","year":2022,"overview":"","saved":true}
        \\]}
    , false);

    // Open Detail on Dune: Part Two and toggle Save off (optimistic + splice from saved_all).
    app.onDpad(.down);
    app.onDpad(.long_select);
    drain(&app);
    try t.expect(app.detail_item.?.saved);
    try focusDetail(&app, .toggle_saved);
    app.onDpad(.select);
    try expectCmd(&app, "{\"cmd\":\"set_saved\",\"media_id\":\"movie:693134\",\"kind\":\"movie\",\"title\":\"Dune: Part Two\",\"saved\":false}");
    try t.expect(!app.detail_item.?.saved);
    try t.expectEqual(@as(usize, 1), app.feed.?.items.len);
    try t.expectEqualStrings("series:777", app.feed.?.items[0].id);

    try t.expect(!app.feed_ids.contains("movie:693134"));
    try t.expect(app.feed_ids.contains("series:777"));

    // Shell failure rolls saved state back and schedules refresh on Detail close.
    try app.setHistoryActionJson("{\"action\":\"set_saved\",\"ok\":false,\"media_id\":\"movie:693134\",\"saved\":false}");
    try t.expect(app.detail_item.?.saved);
    app.closeDetail();
    try expectCmd(&app, "\"feed\":\"saved_all\"");

    // Cross-screen external_saved unsaving splices series:777 out live.
    try app.setHistoryActionJson("{\"action\":\"external_saved\",\"ok\":true,\"media_id\":\"series:777\",\"saved\":false}");
    try t.expectEqual(@as(u32, 0), app.feed_ids.count());
    try t.expectEqual(@as(usize, 0), app.feed.?.items.len);
}
