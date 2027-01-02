//! CPU regressions for Android frame pacing and Velvet's semantic layout in TV coordinates.
const std = @import("std");
const core = @import("core/core.zig");
const CpuHarness = @import("cpu_harness.zig").CpuHarness;
const VelvetEngine = @import("platform/engine.zig").VelvetEngine;
const sem = @import("kiln").layout.semantics;

const expect = std.testing.expect;
const expectEqual = std.testing.expectEqual;
const expectEqualStrings = std.testing.expectEqualStrings;

fn node(cpu: *CpuHarness, id: []const u8) !*const sem.ResolvedNode {
    return cpu.driver.find(id) orelse {
        std.debug.print("missing semantic node '{s}' in {s}/{s}\n", .{ id, @tagName(cpu.app.screen_mode), @tagName(cpu.app.focus_zone) });
        return error.MissingSemanticNode;
    };
}

fn settle(cpu: *CpuHarness) !void {
    // kiln#39: the return count can be zero if the first update already settled.
    _ = cpu.driver.settle(180);
    try expect(cpu.driver.session.settled);
}

fn expectModal(cpu: *CpuHarness, modal: []const u8, background: []const u8, child: []const u8) !void {
    const root = try node(cpu, modal);
    const behind = try node(cpu, background);
    const control = try node(cpu, child);
    try expect(root.modal and root.visible and !root.occluded);
    try expect(behind.occluded);
    try expect(control.visible and !control.occluded and control.focused);
    try expectEqualStrings(child, cpu.driver.semantics().publicFocusId() orelse return error.MissingFocus);
}

const movie_home =
    \\{"brain_name":"B","rails":[{"id":"continue-movies","section":"movies","title":"Films","card_style":"landscape","items":[
    \\{"id":"movie:1","kind":"movie","title":"North","overview":""},{"id":"movie:2","kind":"movie","title":"South","overview":""}]}]}
;

test "Newly Ready detail names Resume and the requested episode is visibly focused after the season fetch" {
    var app = core.AppState.init(std.testing.allocator);
    defer app.deinit();
    const cpu = try CpuHarness.init(std.testing.allocator, &app);
    defer cpu.deinit();
    app.setReducedMotion(true);
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[{"id":"household","name":"Everyone"}]}
    );
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"series:30","mode":"season","season":2,"newly_ready":true}]}
    );
    // Navigate to Saved -> TV Shows and load the graduated show card.
    for ([_]core.DpadAction{ .left, .down, .down, .down, .select, .right, .right }) |key| app.onDpad(key);
    try app.setFeedJson(
        \\{"feed":"saved_tv","title":"Saved TV Shows","section":"tv","page":1,"has_more":false,
        \\"items":[{"id":"series:30","kind":"series","title":"Field Notes","saved":true,
        \\"up_next":{"season":2,"episode":8},"progress":{"season":2,"episode":8,"position_secs":400,"percent":25}}]}
    , false);
    for ([_]core.DpadAction{ .down, .long_select }) |key| app.onDpad(key);
    cpu.driver.stepOne();
    try expectEqualStrings("Resume", (try node(cpu, "detail.action.play")).label);
    app.onDpad(.back);
    app.onDpad(.select);
    try app.setSeriesJson(
        \\{"item":{"id":"series:30","kind":"series","title":"Field Notes"},"seasons":[{"season_number":1},{"season_number":2}],
        \\"active_season":1,"episodes":[{"season":1,"episode":1}]}
    );
    cpu.driver.stepOne();
    try expect(cpu.driver.semantics().publicFocusId() == null);
    try app.setSeriesJson(
        \\{"media_id":"series:30","season":2,"episodes":[{"season":2,"episode":1},{"season":2,"episode":2},{"season":2,"episode":3},
        \\{"season":2,"episode":4},{"season":2,"episode":5},{"season":2,"episode":6},{"season":2,"episode":7},{"season":2,"episode":8}]}
    );
    cpu.driver.stepOne();
    try expectEqualStrings("series.episode.2.8", cpu.driver.semantics().publicFocusId() orelse return error.MissingFocus);
    const row = try node(cpu, "series.episode.2.8");
    try expect(row.visible and !row.occluded and row.focused and app.episode_scroll_y.value > 0);
}

test "Watching is reachable from bare video and Cancel restores the player without a transport command" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.setReducedMotion(true);
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
        \\{"id":"household","name":"Everyone"},{"id":"profile:alex","name":"Alex"}]}
    );
    app.setPlaybackState(true, false, 400, 7200, "North", "4K");
    app.onDpad(.back);
    try expect(app.transparentPlayback());
    app.onDpad(.down); // Wake the scrub bar.
    app.onDpad(.down); // Pause
    for (0..4) |_| app.onDpad(.right); // Subtitles, Audio, Sources, Watching
    try settle(cpu);
    try expect((try node(cpu, "osd.watching")).focused);
    app.onDpad(.select);
    app.onDpad(.down);
    try settle(cpu);
    try expectModal(cpu, "household.menu", "osd.watching", "household.profiles.1");
    app.onDpad(.select);
    for (1..8) |i| {
        app.setPlaybackState(true, false, @floatFromInt(400 + i), 7200, "North", "4K");
        app.update(1); // Outlive the OSD timeout while the video continues.
    }
    try settle(cpu);
    try expectEqual(.household, app.focus_zone);
    try expect(!app.transparentPlayback());
    try expectModal(cpu, "household.menu", "osd.watching", "household.confirm.0");
    try expectEqualStrings("Cancel", (try node(cpu, "household.confirm.0")).label);
    try expectEqualStrings("Stop and switch", (try node(cpu, "household.confirm.1")).label);
    app.onDpad(.select);
    try settle(cpu);
    try expect(!app.household.open() and app.playback.active and !app.playback.paused);
    try expectEqual(407, app.playback.pos_secs);
    try expect((try node(cpu, "osd.watching")).focused);
    while (app.popCommand()) |cmd| {
        defer alloc.free(cmd);
        try expect(std.mem.startsWith(u8, cmd, "{\"cmd\":\"caption_safe_rect\""));
    }
    app.onDpad(.select);
    app.onDpad(.back);
    try expectEqual(.playback_osd, app.focus_zone);
    app.onDpad(.right);
    try expectEqual(.stop, app.playback.osd_control);
}

test "layoutInto uses the caller's frame arena and preserves the production context" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(movie_home);
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    const ui = try @import("ui/ui.zig").VelvetUi.init(alloc, cpu.driver.atlas.?);
    defer ui.deinit();

    const owned = ui.ctx;
    const borrowed = cpu.driver.layout_ctx;
    var tree = sem.SemanticTree.init(alloc);
    defer tree.deinit();
    const capacity = owned.frame_arena.queryCapacity();
    borrowed.beginLayout();
    ui.layoutInto(borrowed, &app, &tree);
    _ = borrowed.endLayout();
    tree.resolve(borrowed);
    try expectEqualStrings("browse.item.0", tree.publicFocusId() orelse return error.MissingFocus);
    try expect(tree.find("browse.item.0").?.visible);
    try expectEqual(capacity, owned.frame_arena.queryCapacity());
    try expect(borrowed.frame_arena.queryCapacity() > 0);
    try expectEqual(owned, ui.ctx);
    try expect(ui.layout(&app).length > 0);
}

test "source picker clips and scrolls 36 rows within half the Clay budget and restores exact browse focus" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson(movie_home);
    app.onDpad(.right);
    try settle(cpu);
    const focus = "browse.item.1";
    const before = try node(cpu, focus);
    try expect(before.focused and before.visible and !before.occluded);
    const original = before.visible_bounds;

    app.openSourcePicker("movie:2", "South", null, null);
    var list: std.Io.Writer.Allocating = .init(alloc);
    defer list.deinit();
    try list.writer.writeAll("{\"elapsed_ms\":10,\"candidates\":[");
    for (0..36) |i| {
        if (i > 0) try list.writer.writeByte(',');
        const title = if (i == 0) "https://source.invalid/private" else "4K Dolby Vision example source";
        try list.writer.print("{{\"id\":\"stream-{d}\",\"provider\":\"demo\",\"raw_title\":\"{s}\",\"direct_url\":\"velvet-stream:{d}\",\"cached\":true}}", .{ i, title, i });
    }
    try list.writer.writeAll("]}");
    try app.setStreamsJson(list.written());
    try settle(cpu);
    try expectModal(cpu, "picker", focus, "picker.source.0");
    const details = try node(cpu, "picker.details.0");
    try expect(details.visible and details.privacy == .hidden);
    const snapshot = try cpu.driver.snapshotAlloc(alloc, true);
    defer alloc.free(snapshot);
    try expect(std.mem.find(u8, snapshot, "picker.details.0") == null);
    try expect(std.mem.find(u8, snapshot, "source.invalid") == null);

    // Virtualized overscan rows still have full geometry but zero hit area outside the list.
    var offscreen = false;
    for (cpu.driver.semantics().nodes.items) |row| {
        if (std.mem.startsWith(u8, row.id, "picker.source.") and row.bounds.h > 0 and row.clipped and !row.visible and row.visible_bounds.h == 0)
            offscreen = true;
    }
    try expect(offscreen);
    // Measure every frame of the scrolling stress journey, including animated intermediates.
    for (1..36) |_| {
        app.onDpad(.down);
        cpu.driver.stepOne();
    }
    try settle(cpu);
    try expect(cpu.peak_elements > 0 and cpu.peak_elements < 768);
    try expectEqual(@as(usize, 35), app.source_picker.selected_idx);
    try expectModal(cpu, "picker", focus, "picker.source.35");
    try expect(cpu.driver.find("picker.source.0") == null);
    app.onDpad(.back);
    try settle(cpu);
    const after = try node(cpu, focus);
    try expect(after.focused and after.visible and !after.occluded);
    try expectEqual(original, after.visible_bounds);
}

test "drawer and resume prompt occlude only earlier nodes and return focus to the browse card" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson(movie_home);

    app.onDpad(.left);
    try settle(cpu);
    try expectModal(cpu, "drawer", "browse.item.0", "drawer.movies");
    app.onDpad(.back);
    try settle(cpu);
    try expect(!(try node(cpu, "browse.item.0")).occluded);
    app.onDpad(.down); // Drawer Back returns to the top tabs. Re-enter the grid.
    try settle(cpu);
    try expect((try node(cpu, "browse.item.0")).focused);

    try app.setResumePromptJson(
        \\{"media_id":"movie:1","title":"North","position_secs":60,"duration_secs":120,"percent":50}
    );
    try settle(cpu);
    try expectModal(cpu, "resume", "browse.item.0", "resume.continue");
    app.onDpad(.back);
    try settle(cpu);
    const restored = try node(cpu, "browse.item.0");
    try expect(restored.focused and !restored.occluded);
}

fn expectSecrets(cpu: *CpuHarness, comptime prefix: []const u8, comptime fields: anytype) !void {
    const alloc = std.testing.allocator;
    const snapshot = try cpu.driver.snapshotAlloc(alloc, true);
    defer alloc.free(snapshot);
    for ([_][]const u8{ "482913", "482 913", "paired-tv.invalid", "tail-tv.invalid" }) |secret| {
        try expect(std.mem.find(u8, snapshot, secret) == null);
    }
    const parsed = try std.json.parseFromSlice(std.json.Value, alloc, snapshot, .{});
    defer parsed.deinit();
    const nodes = parsed.value.object.get("nodes").?.array.items;
    inline for (fields) |field| {
        const id = prefix ++ field;
        const sensitive = try node(cpu, id);
        try expect(sensitive.visible and sensitive.privacy == .secret);
        try expect(sensitive.visible_bounds.w > 0 and sensitive.visible_bounds.h > 0);
        for (nodes) |item| {
            if (std.mem.eql(u8, item.object.get("id").?.string, id)) {
                try expectEqualStrings("[redacted]", item.object.get("value").?.string);
                break;
            }
        } else return error.MissingRedactedNode;
    }
}

test "both phone pairing surfaces redact the code, QR image, and links in actual AgentSession snapshots" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.section = .settings;
    app.settings_tab = .remote;
    app.focus_zone = .content_grid;
    try expectEqual(core.types.SettingsRowId.phone_pairing, app.focusedSettingsRow());
    try app.setPairingJson(
        \\{"brain_name":"B","lan_url":"http://paired-tv.invalid","remote_url":"http://paired-tv.invalid/remote","tailscale_url":"https://tail-tv.invalid","pair_code":"482913"}
    );
    try settle(cpu);
    try expectSecrets(cpu, "settings.pairing.", .{ "code", "qr", "url" });
    app.onDpad(.select);
    try settle(cpu);
    try expectModal(cpu, "pairing", "settings.row.phone_pairing", "pairing.close");
    try expectSecrets(cpu, "pairing.", .{ "code", "qr", "url", "tailscale" });
    app.onDpad(.back);
    cpu.driver.stepOne();
    // Back releases focus immediately. Mask the fading code and links until their last frame.
    try expect(app.pairing.overlay_alpha.value > core.state.OVERLAY_VISIBLE_EPS);
    try expectSecrets(cpu, "pairing.", .{ "code", "qr", "url", "tailscale" });
    try expect(!(try node(cpu, "pairing")).modal);
    try expect((try node(cpu, "pairing.close")).disabled);
    try expect((try node(cpu, "settings.row.phone_pairing")).focused);
    try settle(cpu);
    const restored = try node(cpu, "settings.row.phone_pairing");
    try expect(restored.focused and !restored.occluded);
}

fn settingsFrame(engine: *VelvetEngine, cpu: *CpuHarness) void {
    cpu.driver.stepOne();
    const moving = engine.state.needsNextFrame();
    engine.finishFrame(false, null, moving, !moving and engine.state.wantsLowRateFrames(), false, false);
}

test "Settings hydration, tab movement, reset arming and scrolling honor production Android frame status" {
    const alloc = std.testing.allocator;
    // The shell setters and finishFrame use state and pacer. The CPU driver supplies every layout.
    var engine = VelvetEngine{ .state = core.AppState.init(alloc), .allocator = alloc, .ui = undefined, .renderer = undefined };
    defer engine.state.deinit();
    const cpu = try CpuHarness.init(alloc, &engine.state);
    defer cpu.deinit();
    engine.ui = &cpu.ui;
    engine.state.section = .settings;
    engine.state.settings_tab = .system;
    engine.state.focus_zone = .content_grid;
    settingsFrame(&engine, cpu);
    try expect(engine.frame_status & 1 == 0);

    engine.setNavSound("projection_click");
    try expect(engine.frame_status & 1 != 0);
    settingsFrame(&engine, cpu);
    engine.setSettingsJson("{\"nav_sound\":\"velvet_felt\"}");
    try expect(engine.frame_status & 1 != 0);
    settingsFrame(&engine, cpu);

    for (0..12) |_| {
        if (engine.state.focusedSettingsRow() == .reset_settings) break;
        engine.onDpad(@backingInt(core.DpadAction.down));
    }
    try expectEqual(core.types.SettingsRowId.reset_settings, engine.state.focusedSettingsRow());
    settingsFrame(&engine, cpu);
    engine.onDpad(@backingInt(core.DpadAction.select));
    try expect(engine.frame_status & 1 != 0 and engine.state.settings_reset_armed);
    settingsFrame(&engine, cpu);
    for ([_]core.DpadAction{ .back, .up, .up }) |key| engine.onDpad(@backingInt(key));
    try expect(engine.frame_status & 1 != 0 and engine.state.settings_tab == .subtitles);
    engine.onDpad(@backingInt(core.DpadAction.right));
    settingsFrame(&engine, cpu);

    // This tab fits at 1080p. Seed an offset and drive the return solely by the scheduler bit.
    engine.mutableState().settings_scroll_y.snap(32.0);
    engine.onDpad(@backingInt(core.DpadAction.down));
    settingsFrame(&engine, cpu);
    try expect(!engine.state.settings_scroll_y.isSettled() and engine.frame_status & 1 != 0);
    for (0..120) |_| {
        if (engine.frame_status & 1 == 0) break;
        settingsFrame(&engine, cpu);
    }
    try expect(engine.state.settings_scroll_y.isSettled() and engine.frame_status & 1 == 0);
}

test "an external track URL stays masked while its Audio control and rail row remain focusable" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.reduced_motion = true;
    app.setPlaybackState(true, true, 10, 7200, "North", "4K");
    try app.setPlaybackTracksJson(
        \\{"audio_label":"https://track.invalid/private","subtitle_tracks":[],"audio_tracks":[
        \\{"id":"0:0","label":"https://track.invalid/private","detail":"Track 1","codec":"AAC","selected":true}]}
    );
    app.wakeOsd();
    cpu.driver.stepOne();
    try expectEqualStrings("", (try node(cpu, "osd.audio")).value);
    const osd_snapshot = try cpu.driver.snapshotAlloc(alloc, true);
    defer alloc.free(osd_snapshot);
    try expect(std.mem.find(u8, osd_snapshot, "track.invalid") == null);

    app.openPlaybackRail(.audio);
    cpu.driver.stepOne();
    const track = try node(cpu, "rail.audio.0");
    try expect(track.focused and track.actions.click);
    try expectEqualStrings("Track", track.label);
    const mask = try node(cpu, "rail.name.0");
    try expect(mask.visible and mask.privacy == .hidden);
    const rail_snapshot = try cpu.driver.snapshotAlloc(alloc, true);
    defer alloc.free(rail_snapshot);
    try expect(std.mem.find(u8, rail_snapshot, "track.invalid") == null);
}

test "Specials between regular episodes are numbered SP in both row sizes, with and without a still" {
    const alloc = std.testing.allocator;
    for ([_][]const u8{ "null", "\"/still.jpg\"" }) |still| {
        var app = core.AppState.init(alloc);
        defer app.deinit();
        const cpu = try CpuHarness.init(alloc, &app);
        defer cpu.deinit();
        try app.setHomeJson(
            \\{"rails":[{"id":"continue-tv","section":"tv","title":"Fixtures","items":[{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Fixture"}]}]}
        );
        app.openSeries(&app.home.?.rails[0].items[0], .browse);
        while (app.popCommand()) |cmd| alloc.free(cmd);
        var detail: std.Io.Writer.Allocating = .init(alloc);
        defer detail.deinit();
        try detail.writer.print(
            \\{{"item":{{"id":"series:7","ids":{{"tmdb":7}},"kind":"series","title":"Fixture"}},"seasons":[{{"season_number":1,"episode_count":3}}],"active_season":1,"episodes":[
            \\{{"season":0,"episode":3,"display_season":1,"title":"Session Zero","still_path":{s}}},
            \\{{"season":1,"episode":1,"title":"One","still_path":{s}}},{{"season":1,"episode":2,"title":"Two","still_path":{s}}},{{"season":1,"episode":3,"title":"Three","still_path":{s}}}]}}
        , .{ still, still, still, still });
        try app.setSeriesJson(detail.written());
        // The focused row is the expanded one, so this covers the special in both sizes.
        for (0..2) |_| {
            try settle(cpu);
            try expectRowNumbers(cpu, &.{ "SP3", "1", "2", "3" });
            app.onDpad(.down);
        }
    }
}

test "a row shows the number its viewer knows, not the one the Brain made up" {
    const alloc = std.testing.allocator;
    for ([_][]const u8{ "2005,\"title\":\"S02E05 · Lost\"", "60015,\"title\":\"Episode 15 · Lost\"" }) |unmatched| {
        var app = core.AppState.init(alloc);
        defer app.deinit();
        const cpu = try CpuHarness.init(alloc, &app);
        defer cpu.deinit();
        app.openSeries(&.{ .id = @constCast("al:1"), .kind = .anime, .title = @constCast("Fixture"), .overview = @constCast("") }, .browse);
        while (app.popCommand()) |cmd| alloc.free(cmd);
        var detail: std.Io.Writer.Allocating = .init(alloc);
        defer detail.deinit();
        try detail.writer.print(
            \\{{"item":{{"id":"al:1","kind":"anime","title":"Fixture"}},"work_native":true,"seasons":[{{"season_number":1,"episode_count":3}}],"active_season":1,"episodes":[
            \\{{"season":1,"episode":1100,"title":"Powers on a Different Level!","still_path":"/still.jpg"}},
            \\{{"season":0,"episode":10001,"work_id":7,"display_season":1,"title":"Other show","still_path":"/still.jpg"}},
            \\{{"season":1,"episode":{s},"still_path":"/still.jpg"}}]}}
        , .{unmatched});
        try app.setSeriesJson(detail.written());
        // Each row is once the expanded one.
        for (0..3) |_| {
            try settle(cpu);
            try expectRowNumbers(cpu, &.{ "1100", "SP1" });
            app.onDpad(.down);
        }
    }
}

test "a long title makes room for a Specials number in the collapsed row" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson(
        \\{"rails":[{"id":"continue-tv","section":"tv","title":"Fixtures","items":[{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Fixture"}]}]}
    );
    app.openSeries(&app.home.?.rails[0].items[0], .browse);
    while (app.popCommand()) |cmd| alloc.free(cmd);
    const tail: [160]u8 = @splat('e');
    var detail: std.Io.Writer.Allocating = .init(alloc);
    defer detail.deinit();
    try detail.writer.print(
        \\{{"item":{{"id":"series:7","ids":{{"tmdb":7}},"kind":"series","title":"Fixture"}},"seasons":[{{"season_number":1,"episode_count":2}}],"active_season":1,"episodes":[
        \\{{"season":1,"episode":1,"title":"First","still_path":"/still.jpg"}},{{"season":1,"episode":2,"title":"Rr{s}","still_path":"/still.jpg"}},
        \\{{"season":0,"episode":128,"display_season":1,"title":"Ss{s}","still_path":"/still.jpg"}}]}}
    , .{ &tail, &tail });
    try app.setSeriesJson(detail.written());
    try settle(cpu);
    const regular = try titleBounds(cpu, "Rree");
    const special = try titleBounds(cpu, "Ssee");
    try expect(special.x > regular.x + 20);
    // Both end within the 560 that a regular episode's title gets.
    try expect(regular.width <= 560);
    try expect(special.x + special.width <= regular.x + 560);
}

fn titleBounds(cpu: *CpuHarness, prefix: []const u8) !clay.Clay_BoundingBox {
    const cmds = cpu.commands();
    for (0..@intCast(cmds.length)) |i| {
        const cmd = cmds.internalArray[i];
        if (cmd.commandType != clay.CLAY_RENDER_COMMAND_TYPE_TEXT) continue;
        const t = cmd.renderData.text.stringContents;
        if (std.mem.startsWith(u8, t.chars[0..@intCast(t.length)], prefix)) return cmd.boundingBox;
    }
    return error.MissingTitle;
}

/// Row numbers from the top, drawn as text beside a still or on the placeholder instead of one.
fn expectRowNumbers(cpu: *CpuHarness, expected: []const []const u8) !void {
    const cmds = cpu.commands();
    var found: usize = 0;
    for (0..@intCast(cmds.length)) |i| {
        const cmd = cmds.internalArray[i];
        const label = switch (cmd.commandType) {
            clay.CLAY_RENDER_COMMAND_TYPE_TEXT => cmd.renderData.text.stringContents.chars[0..@intCast(cmd.renderData.text.stringContents.length)],
            clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM => blk: {
                const ptr = cmd.renderData.custom.customData orelse continue;
                const elem: *const @import("ui/custom.zig").CustomElement = @ptrCast(@alignCast(ptr));
                if (elem.kind != .media_card) continue;
                break :blk elem.payload.media_card.fallback_title;
            },
            else => continue,
        };
        const digits = if (std.mem.startsWith(u8, label, "SP")) label[2..] else label;
        if (digits.len == 0 or std.mem.findNone(u8, digits, "0123456789") != null) continue;
        try expect(found < expected.len);
        try expectEqualStrings(expected[found], label);
        found += 1;
    }
    try expectEqual(expected.len, found);
}

test "Long Specials season keeps the focused episode and watched action visible" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson(
        \\{"rails":[{"id":"continue-tv","section":"tv","title":"Fixtures","items":[{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Fixture"}]}]}
    );
    app.openSeries(&app.home.?.rails[0].items[0], .browse);
    while (app.popCommand()) |cmd| alloc.free(cmd);
    var detail: std.Io.Writer.Allocating = .init(alloc);
    defer detail.deinit();
    try detail.writer.writeAll(
        \\{"item":{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Fixture"},"seasons":[{"season_number":0,"name":"Specials","episode_count":129}],"active_season":0,"episodes":[
    );
    for (1..130) |episode| {
        if (episode > 1) try detail.writer.writeByte(',');
        try detail.writer.print("{{\"season\":0,\"episode\":{d},\"title\":\"Bonus {d}\",\"air_date\":\"2020-02-12\"}}", .{ episode, episode });
    }
    try detail.writer.writeAll("]}");
    try app.setSeriesJson(detail.written());
    try settle(cpu);
    _ = try pickerTextBounds(cpu, "Special 1");
    try expectEqual(@as(u16, 0), app.series.active_season);
    for (1..130) |episode| {
        if (episode > 1) {
            app.onDpad(.down);
            cpu.driver.stepOne();
        }
        if (episode == 1 or episode == 65 or episode == 129) {
            try settle(cpu);
            var buf: [64]u8 = undefined;
            const expected_id = try std.fmt.bufPrint(&buf, "series.episode.0.{d}", .{episode});
            const row = try node(cpu, expected_id);
            try expect(row.visible and row.focused and !row.occluded);
            try expectEqualStrings(expected_id, cpu.driver.semantics().publicFocusId() orelse return error.MissingFocus);
            try expect(row.visible_bounds.h >= row.bounds.h - 1);
        }
    }
    app.onDpad(.right);
    try settle(cpu);
    const chip = try node(cpu, "series.mark_episode");
    try expect(chip.visible and chip.focused and !chip.occluded);
    app.onDpad(.left);
    app.onDpad(.select);
    const cmd = app.popCommand() orelse return error.NoCommand;
    defer alloc.free(cmd);
    try expect(std.mem.find(u8, cmd, "\"season\":0,\"episode\":129") != null);
}

const clay = @import("kiln").layout.clay.c;

fn pickerTextBounds(cpu: *CpuHarness, expected: []const u8) !clay.Clay_BoundingBox {
    var list = cpu.commands();
    var i: i32 = 0;
    while (i < list.length) : (i += 1) {
        const cmd = clay.Clay_RenderCommandArray_Get(&list, i);
        if (cmd.*.commandType != clay.CLAY_RENDER_COMMAND_TYPE_TEXT) continue;
        const t = cmd.*.renderData.text.stringContents;
        if (std.mem.eql(u8, t.chars[0..@intCast(t.length)], expected)) return cmd.*.boundingBox;
    }
    std.debug.print("missing picker text '{s}'\n", .{expected});
    return error.MissingPickerText;
}

test "a retained library copy shows the refresh warning and only plays on explicit selection" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson(movie_home);
    try app.setStreamsJson(
        \\{"unsolicited":true,"media_id":"movie:1","title":"North","auto_fallback_indices":[],
        \\ "candidates":[{"id":"retained","provider":"Jellyfin","raw_title":"North.mkv",
        \\ "cached":true,"score":0,"veto":0,"veto_line":"Library refresh failed. Try this copy manually."}]}
    );
    try settle(cpu);
    const row = try node(cpu, "picker.source.0");
    try expect(row.visible and row.focused);
    const warning = try pickerTextBounds(cpu, "Library refresh failed. Try this copy manually.");
    try expect(warning.y >= row.bounds.y and warning.y + warning.height <= row.bounds.y + row.bounds.h);
    try expect(app.popCommand() == null);
    app.onDpad(.select);
    const cmd = app.popCommand() orelse return error.ExpectedPlayStream;
    defer alloc.free(cmd);
    try expect(std.mem.find(u8, cmd, "\"cmd\":\"play_stream\"") != null);
    try expect(std.mem.find(u8, cmd, "\"stream_id\":\"retained\"") != null);
}

test "season run stays between the scroll viewport and the delayed Print with a resume cue" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    try app.setHomeJson(movie_home);
    app.openSourcePicker("series:1", "Story", 1, 2);
    try app.setStreamsJson(
        \\{"unsolicited":false,"media_id":"series:1","season":1,"episode":2,"title":"Story","resolve_id":91,
        \\ "resume_secs":240.0,"duration_secs":1440.0,"can_forget_print":true,
        \\ "candidates":[
        \\ {"id":"a","cached":true,"season_line":"Remembered · E2–E8 · 10/12 aired files · E9 missing tracks · Tracks unverified","print":"1080p · Web · AAC 5.1"},
        \\ {"id":"b"},{"id":"c"},{"id":"d"},{"id":"e"},{"id":"f"},{"id":"g"},
        \\ {"id":"h","cached":true,"season_line":"Season files unknown","print":"720p · SDR"}]}
    );
    try settle(cpu);
    try expect(app.source_picker.hasInlineCue() and app.source_picker.canForgetPrint());
    const first = try pickerTextBounds(cpu, app.source_picker.response.?.candidates[0].season_line.?);
    const detail = try pickerTextBounds(cpu, "1080p · Web · AAC 5.1");
    const forget = try pickerTextBounds(cpu, "Forget print");
    const close = try pickerTextBounds(cpu, "Close");
    try expect(detail.y + detail.height < forget.y and forget.y == close.y);
    try expect(close.x + close.width < 1630 and close.y + close.height < 966);
    try expect(first.height > 0 and first.y + first.height <= detail.y);
    try expect(first.x + first.width <= 1630 and detail.y + detail.height < 936);
    try expect((try node(cpu, "picker.start")).visible);
    for (1..8) |_| {
        app.onDpad(.down);
        cpu.driver.stepOne();
    }
    try settle(cpu);
    const last = try pickerTextBounds(cpu, "Season files unknown");
    const row = try node(cpu, "picker.source.7");
    try expect(row.focused and row.visible and row.visible_bounds.y + row.visible_bounds.h <= last.y);
    try expectEqual(first.y, last.y);
    try expectEqual(detail.y, (try pickerTextBounds(cpu, "720p · SDR")).y);
}

test "PIN keypad lays out 13 keys inside the modal, reports counts, and never labels a typed digit" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.setReducedMotion(true);
    try app.setHomeJson(movie_home);
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
        \\{"id":"household","name":"Everyone"},
        \\{"id":"profile:dad","name":"Dad","color":"rust","pin_required":true,"pin_length":4},
        \\{"id":"profile:kid","name":"Robin","color":"teal","is_kids":true}]}
    );
    app.openDrawer();
    for (0..app.drawerSections().len) |_| app.onDpad(.down);
    app.onDpad(.select);
    try settle(cpu);
    try expectEqualStrings("PIN required", (try node(cpu, "household.profiles.1")).value);
    try expectEqualStrings("Kids", (try node(cpu, "household.profiles.2")).value);
    app.onDpad(.down);
    app.onDpad(.select);
    try settle(cpu);
    try expectEqual(core.household.Menu.pin, app.household.menu);
    const dialog = try node(cpu, "household.menu");
    try expect(dialog.modal and dialog.visible);
    try expectEqualStrings("Enter PIN for Dad", dialog.label);
    try expectEqualStrings("0 of 4 digits entered", dialog.value);
    try expectEqualStrings("household.pin.4", cpu.driver.semantics().publicFocusId() orelse return error.MissingFocus);
    var buf: [32]u8 = undefined;
    for (0..core.household.PIN_KEYS) |i| {
        const key = try node(cpu, try std.fmt.bufPrint(&buf, "household.pin.{d}", .{i}));
        try expect(key.visible and !key.clipped and !key.occluded);
        try expectEqualStrings(core.household.pinKeyName(i), key.label);
    }
    try expect((try node(cpu, "household.pin.11")).disabled); // ✓ waits for four digits.
    const cancel = try node(cpu, "household.pin.12");
    const zero = try node(cpu, "household.pin.10");
    try expect(cancel.bounds.y > zero.bounds.y and cancel.bounds.w > zero.bounds.w * 2);

    app.onDpad(.digit_8);
    app.onDpad(.digit_6);
    try settle(cpu);
    const dots = try node(cpu, "household.pin.dots");
    try expectEqualStrings("2 of 4 digits entered", dots.value);
    try expectEqualStrings("2 of 4 digits entered", (try node(cpu, "household.menu")).value);
    for (cpu.driver.semantics().nodes.items) |n| {
        try expect(std.mem.find(u8, n.label, "86") == null and std.mem.find(u8, n.value, "86") == null);
    }
    app.onDpad(.back);
    app.onDpad(.back);
    app.onDpad(.back);
    try settle(cpu);
    try expect(!app.household.open());
    try expect(app.household.pin_len == 0 and std.mem.allEqual(u8, &app.household.pin, 0));
}

test "Library drawer entry, tabs, and right-aligned sort pill render unoccluded without overlap" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.setReducedMotion(true);

    try app.setDiscoveryJson(
        \\{"categories":[
        \\  {"id":"library:movies","label":"My Library","group":"list","section":"movies"},
        \\  {"id":"library:tv","label":"My Library","group":"list","section":"tv"}
        \\],"library":{"enabled":true,"library_only":false,"sections":["movies","tv"]}}
    );
    app.openDrawer();
    try settle(cpu);
    const saved_row = try node(cpu, "drawer.saved");
    const lib_row = try node(cpu, "drawer.library");
    try expect(lib_row.visible and !lib_row.clipped and !lib_row.occluded);
    try expect(lib_row.bounds.y > saved_row.bounds.y);

    // Select Library from the drawer.
    app.drawer_idx = std.mem.findScalar(core.types.Section, app.drawerSections(), .library).?;
    app.onDpad(.select);
    try app.setFeedJson(
        \\{"feed":"library:all","title":"My Library","section":"library","page":1,"has_more":false,"items":[
        \\  {"id":"movie:438631","kind":"movie","title":"Dune","year":2021,"overview":"Desert world."},
        \\  {"id":"series:95396","kind":"series","title":"Severance","year":2022,"overview":"Macrodata."}
        \\]}
    , false);
    try settle(cpu);

    const tab_all = try node(cpu, "library.tab.0");
    const tab_movies = try node(cpu, "library.tab.1");
    const tab_tv = try node(cpu, "library.tab.2");
    const sort_pill = try node(cpu, "library.sort");
    try expect(tab_all.visible and !tab_all.clipped);
    try expect(tab_movies.visible and !tab_movies.clipped);
    try expect(tab_tv.visible and !tab_tv.clipped);
    try expect(sort_pill.visible and !sort_pill.clipped and !sort_pill.occluded);
    try expectEqualStrings("Sort: Recent", sort_pill.label);
    try expectEqualStrings("recent", sort_pill.value);
    // Right-aligned sort pill must sit cleanly to the right of the last media tab with zero overlap.
    try expect(sort_pill.bounds.x > tab_tv.bounds.x + tab_tv.bounds.w + 20.0);
    try expect(sort_pill.bounds.x + sort_pill.bounds.w <= 1920.0);

    // Focus and toggle the sort pill via D-pad.
    app.focus_zone = .top_tabs;
    app.onDpad(.right); // Movies
    app.onDpad(.right); // TV Shows
    app.onDpad(.right); // Sort pill
    try settle(cpu);
    try expectEqualStrings("library.sort", cpu.driver.semantics().publicFocusId() orelse return error.MissingFocus);
    app.onDpad(.select);
    try settle(cpu);
    const flipped = try node(cpu, "library.sort");
    try expectEqualStrings("Sort: A–Z", flipped.label);
    try expectEqualStrings("az", flipped.value);
}

test "Filter pill and menu lay out beside Sort, trap focus, and keep the focused word whole in a long row" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.setReducedMotion(true);
    try app.setDiscoveryJson(
        \\{"categories":[],"library":{"enabled":true,"library_only":false,"sections":["movies","tv","anime"]}}
    );
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(core.types.Section, app.drawerSections(), .library).?;
    app.onDpad(.select);

    var facets: std.Io.Writer.Allocating = .init(alloc);
    defer facets.deinit();
    try facets.writer.writeAll("{\"section\":\"all\",\"tags\":[");
    for (0..300) |i| try facets.writer.print("{s}\"A rather long tag {d}\"", .{ if (i > 0) "," else "", i });
    try facets.writer.writeAll("]}");
    try app.setLibraryFacetsJson(facets.written());
    try settle(cpu);
    const sort = try node(cpu, "library.sort");
    const pill = try node(cpu, "library.filter");
    try expectEqualStrings("Filter", pill.label);
    try expect(pill.visible and !pill.clipped and pill.bounds.x >= sort.bounds.x + sort.bounds.w + 10);
    try expect(pill.bounds.x + pill.bounds.w <= 1920 - 80);

    app.focusLibraryFilterPill();
    app.onDpad(.select);
    try settle(cpu);
    try expectModal(cpu, "library.filters", "library.filter", "library.filter.status.0");
    try expect((try node(cpu, "library.filter.tag.1")).visible);
    try expect(cpu.driver.find("library.filter.genre.0") == null);

    // Only what fits is laid out, and the last of 256 tags ends up whole on screen.
    app.onDpad(.down);
    for (0..400) |_| app.onDpad(.right);
    try settle(cpu);
    const last = try node(cpu, "library.filter.tag.256");
    try expect(last.focused and last.visible and !last.clipped);
    try expect(cpu.driver.find("library.filter.tag.1") == null);

    app.onDpad(.select);
    try settle(cpu);
    try expectEqualStrings("Selected", (try node(cpu, "library.filter.tag.256")).value);
    try expect((try node(cpu, "library.filter.clear.0")).visible);
    app.onDpad(.back);
    try settle(cpu);
    try expectEqualStrings("library.filter", cpu.driver.semantics().publicFocusId() orelse return error.MissingFocus);
    try expectEqualStrings("A rather long tag 255", (try node(cpu, "library.filter")).label);
}

test "the tabs that fit never push Sort and Filter out of the bar, however wide they are" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.setReducedMotion(true);
    // One more letter at a time, so that some width leaves less than a gap to spare.
    for (1..20) |letters| {
        var json: std.Io.Writer.Allocating = .init(alloc);
        defer json.deinit();
        try json.writer.writeAll("{\"categories\":[],\"library\":{\"enabled\":true,\"sections\":[\"movies\",\"tv\"],\"custom_tabs\":[");
        for (0..12) |i| {
            try json.writer.print("{s}{{\"id\":\"t{d}\",\"label\":\"", .{ if (i > 0) "," else "", i });
            try json.writer.splatByteAll('n', letters);
            try json.writer.writeAll("\"}");
        }
        try json.writer.writeAll("]}}");
        try app.setDiscoveryJson(json.written());
        if (app.section != .library) {
            app.openDrawer();
            app.drawer_idx = std.mem.findScalar(core.types.Section, app.drawerSections(), .library).?;
            app.onDpad(.select);
        }
        try settle(cpu);
        const pill = try node(cpu, "library.filter");
        // The bar is 1744 wide and starts at 88.
        try expect(pill.bounds.x + pill.bounds.w <= 88 + 1744 + 0.5);
    }
}

test "the places in Collections are one row of whole pills around the open one, clear of the wall" {
    const alloc = std.testing.allocator;
    var app = core.AppState.init(alloc);
    defer app.deinit();
    const cpu = try CpuHarness.init(alloc, &app);
    defer cpu.deinit();
    app.setReducedMotion(true);
    var json: std.Io.Writer.Allocating = .init(alloc);
    defer json.deinit();
    try json.writer.writeAll("{\"categories\":[],\"library\":{\"enabled\":true,\"has_collections\":true,\"shelves\":[");
    for (0..20) |i| try json.writer.print("{s}{{\"id\":\"s{d}\",\"label\":\"Smart playlist number {d}, with a name that goes on\"}}", .{ if (i > 0) "," else "", i, i });
    try json.writer.writeAll("]}}");
    try app.setDiscoveryJson(json.written());
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(core.types.Section, app.drawerSections(), .library).?;
    app.onDpad(.select);
    app.onDpad(.down);
    for (0..21) |at| {
        if (at > 0) app.onDpad(.right);
        try expectEqual(at, app.libraryPlaceIndex());
        try app.setFeedJson(try std.fmt.bufPrint(&feed_buf, "{{\"feed\":\"library:{s}{s}\",\"items\":[{{\"id\":\"movie:1\",\"kind\":\"movie\",\"title\":\"One\"}}]}}", .{
            if (at == 0) "collections" else "shelf:", if (at == 0) "" else app.categoryAt(app.tab, at).?.id,
        }), false);
        try settle(cpu);
        var shown: usize = 0;
        var open_seen = false;
        var next_seen = at == 20;
        for (0..21) |i| {
            var id: [32]u8 = undefined;
            const pill = cpu.driver.find(try std.fmt.bufPrint(&id, "library.place.{d}", .{i})) orelse continue;
            shown += 1;
            try expect(pill.bounds.x >= 88 - 0.5 and pill.bounds.x + pill.bounds.w <= 88 + 1744 + 0.5);
            try expect(pill.bounds.y > 479 and pill.bounds.y + pill.bounds.h < 592);
            if (i == at) {
                open_seen = true;
                try expect(pill.focused);
                try expectEqualStrings("selected", pill.value);
            }
            if (i == at + 1) next_seen = true;
        }
        try expect(open_seen and next_seen and shown >= 3 and shown < 21);
    }
    try expectEqualStrings("Sort: Playlist", (try node(cpu, "library.sort")).label);
}

var feed_buf: [256]u8 = undefined;
