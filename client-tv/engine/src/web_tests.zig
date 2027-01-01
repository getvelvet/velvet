//! Host-side tests for the webOS/Tizen Wasm ABI layer (`web/abi.zig`, `web/snapshot.zig`):
//! which regions an input dirties, what the split `hero` / `grid` regions carry, and that the
//! per-region cache never serves stale bytes.

const std = @import("std");
const abi = @import("web/abi.zig");
const fb = @import("web/frame_block.zig");
const types = @import("core/types.zig");

const t = std.testing;

const DPAD_UP: i32 = 0;
const DPAD_DOWN: i32 = 1;
const DPAD_LEFT: i32 = 2;
const DPAD_RIGHT: i32 = 3;
const DPAD_SELECT: i32 = 4;
const FOCUS_CONTENT_GRID: u32 = 3;
const SECTION_SEARCH: u32 = 3;
const SECTION_SETTINGS: u32 = 4;

const HOME =
    \\{"generated_at":"2026-11-28T18:00:00Z","brain_name":"Test Brain","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
    \\{"id":"movie:1","kind":"movie","title":"Dune: Part Two","year":2024,"overview":"Paul Atreides unites with the Fremen.","runtime_mins":166,"poster_path":"/api/v1/artwork/poster/dune2.jpg","landscape_path":"/api/v1/artwork/landscape/dune2.jpg","backdrop_path":"/api/v1/artwork/backdrop/dune2.jpg","progress":{"position_secs":3600.0,"duration_secs":9960.0,"percent":36.25,"watched":false}}
    \\]}]}
;

fn bit(region: fb.Region) u32 {
    return region.bit();
}

fn feed(core: *abi.WasmCore, kind: abi.FeedKind, bytes: []const u8, arg: u32) !void {
    const ptr = core.ensureInputBuffer(bytes.len) orelse return error.InputBufferTooLarge;
    @memcpy(ptr[0..bytes.len], bytes);
    try t.expectEqual(@as(i32, 0), core.feed(kind, bytes.len, arg));
}

/// What a shell sends back with the page or failure of the newest `load_feed`.
fn feedArg(core: *const abi.WasmCore, append: bool) u32 {
    return @as(u32, core.state.feed_gen) << 1 | @intFromBool(append);
}

fn payload(ptr: [*]const u8) []const u8 {
    const len = std.mem.readInt(u32, ptr[0..4], .little);
    return ptr[4 .. 4 + len];
}

const Revs = struct {
    last: [fb.REGION_COUNT]u32 = @splat(0),

    fn dirty(self: *Revs, core: *abi.WasmCore) u32 {
        var mask: u32 = 0;
        for (0..fb.REGION_COUNT) |i| {
            if (core.frame.region_rev[i] != self.last[i]) {
                self.last[i] = core.frame.region_rev[i];
                mask |= @as(u32, 1) << @intCast(i);
            }
        }
        return mask;
    }
};

fn trendingFeed(allocator: std.mem.Allocator, key: []const u8, count: usize, has_more: bool, retitle: ?usize) ![]u8 {
    var out: std.Io.Writer.Allocating = .init(allocator);
    errdefer out.deinit();
    const w = &out.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"Trending Movies\",\"section\":\"movies\",\"page\":1,\"has_more\":{},\"items\":[", .{ key, has_more });
    for (0..count) |i| {
        if (i > 0) try w.writeByte(',');
        const title: []const u8 = if (retitle != null and retitle.? == i) "Recut" else "Feature";
        try w.print("{{\"id\":\"movie:{d}\",\"kind\":\"movie\",\"title\":\"{s} {d}\",\"year\":{d},\"overview\":\"A quiet story about wall number {d}, told in one unbroken evening.\",\"runtime_mins\":{d},\"rating\":7.{d},\"genres\":[\"Drama\"],\"poster_path\":\"/api/v1/artwork/poster/p{d}.jpg\",\"backdrop_path\":\"/api/v1/artwork/backdrop/b{d}.jpg\",\"clearlogo_path\":\"/api/v1/artwork/clearlogo/l{d}.svg\"}}", .{
            100 + i, title, i, 1990 + i % 30, i, 90 + i % 60, i % 10, i, i, i,
        });
    }
    try w.writeAll("]}");
    return out.toOwnedSlice();
}

fn feedKeyFromCommands(cmds: []const u8, buf: []u8) ?[]const u8 {
    var it = std.mem.splitScalar(u8, cmds, 0);
    while (it.next()) |cmd| {
        if (std.mem.find(u8, cmd, "\"load_feed\"") == null) continue;
        const key = "\"feed\":\"";
        const at = std.mem.find(u8, cmd, key) orelse continue;
        const rest = cmd[at + key.len ..];
        const end = std.mem.findScalar(u8, rest, '"') orelse continue;
        @memcpy(buf[0..end], rest[0..end]);
        return buf[0..end];
    }
    return null;
}

/// Core parked on card 0 of a Trending wall with `count` posters.
fn wallCore(count: usize, has_more: bool) !*abi.WasmCore {
    const core = try abi.WasmCore.init(t.allocator, 0);
    errdefer core.deinit();
    core.state.clock.setFixed(21, 15);
    try feed(core, .home, HOME, 0);
    _ = core.tick(0.016);
    _ = core.drainCommands();
    if (core.frame.focus_zone == FOCUS_CONTENT_GRID) core.onDpad(DPAD_UP, false);
    core.onDpad(DPAD_RIGHT, false);
    _ = core.tick(0.016);
    var key_buf: [96]u8 = undefined;
    const key = feedKeyFromCommands(payload(core.drainCommands()), &key_buf) orelse return error.NoFeedRequested;
    const json = try trendingFeed(t.allocator, key, count, has_more, null);
    defer t.allocator.free(json);
    try feed(core, .feed, json, feedArg(core, false));
    _ = core.tick(0.016);
    core.onDpad(DPAD_DOWN, false);
    _ = core.tick(0.016);
    try t.expectEqual(FOCUS_CONTENT_GRID, core.frame.focus_zone);
    try t.expectEqual(@as(u32, @intCast(count)), core.frame.grid_count);
    return core;
}

test "ABI v5 keeps the original regions and appends the collection one" {
    try t.expectEqual(@as(u32, 5), abi.ABI_VERSION);
    try t.expectEqual(@as(u32, 5), (fb.FrameBlock{}).abi_version);
    try t.expectEqual(@as(u32, 27), @backingInt(types.FocusZone.household));
    try t.expectEqual(@as(usize, 13), fb.REGION_COUNT);
    const names = [_][]const u8{ "chrome", "browse", "detail", "series", "picker", "overlays", "playback", "settings", "search", "wall", "hero", "grid", "collection" };
    inline for (@typeInfo(fb.Region).@"enum".field_names, @typeInfo(fb.Region).@"enum".field_values, 0..) |f_name, f_value, i| {
        try t.expectEqual(i, f_value);
        try t.expectEqualStrings(names[i], f_name);
    }
}

test "each web platform hides the rows its TV handles itself and names its own maker" {
    for ([_]struct { flags: u32, says: []const u8, never: []const u8 }{
        .{ .flags = 2, .says = "LG webOS", .never = "Samsung" },
        .{ .flags = 4, .says = "Samsung", .never = "LG " },
    }) |platform| {
        const core = try abi.WasmCore.init(t.allocator, platform.flags);
        defer core.deinit();
        var buf: [@import("core/state.zig").SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        for ([_]types.SettingsTab{ .audio, .playback }) |tab| {
            core.state.settings_tab = tab;
            for (core.state.settingsRows(&buf)) |row| {
                try t.expect(row != .volume_leveling and row != .match_frame_rate and row != .frame_rate_delay_secs and row != .audio_delay_ms);
            }
        }
        core.state.section = .settings;
        core.state.settings_tab = .system;
        core.state.library_enabled = true;
        core.state.owned_only = true;
        core.state.settings_reset_armed = true;
        for (core.state.settingsRows(&buf), 0..) |row, idx| {
            core.state.settings_idx = idx;
            core.dirty_mask = abi.ALL_REGIONS;
            _ = core.tick(0.016);
            const snap = payload(core.snapshot(bit(.settings)));
            try t.expect(std.mem.find(u8, snap, platform.never) == null);
            try t.expect(std.mem.find(u8, snap, "\"id\":\"owned_only\"") != null);
            if (row == .owned_only) try t.expect(std.mem.find(u8, snap, "In your library") != null);
            if (row == .device_codecs or row == .about_velvet) try t.expect(std.mem.find(u8, snap, platform.says) != null);
        }
    }
}

test "webOS personal snapshots expose the active controls and invalidate every old viewer region" {
    const core = try abi.WasmCore.init(t.allocator, 3);
    defer core.deinit();
    try feed(core, .history_action,
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
        \\{"id":"household","name":"Everyone"},{"id":"guest","name":"Guest night","color":"teal"}]}
    , 0);
    try feed(core, .home, HOME, 0);
    try feed(core, .history_action,
        \\{"action":"radar","ok":true,"items":[{"media_id":"movie:1","mode":"copy","summary":"Waiting for English audio"}]}
    , 0);
    core.onDpad(@backingInt(types.DpadAction.long_select), false);
    const detail = payload(core.snapshot(bit(.detail)));
    try t.expect(std.mem.find(u8, detail, "\"id\":\"radar\",\"label\":\"On Radar\"") != null);
    try t.expect(std.mem.find(u8, detail, "\"radar_summary\":\"Waiting for English audio\"") != null);

    core.onDpad(@backingInt(types.DpadAction.home), false);
    core.onDpad(DPAD_UP, false);
    core.onDpad(DPAD_LEFT, false);
    try t.expectEqual(1, core.onPointer(1, @backingInt(types.FocusZone.drawer), @intCast(core.state.drawerSections().len)));
    try t.expectEqual(1, core.onPointer(0, 27, 1));
    _ = core.tick(0.016);
    try t.expectEqual(27, core.frame.focus_zone);
    try t.expect(core.frame.overlay_mask & fb.OVERLAY_HOUSEHOLD != 0);
    const choice = payload(core.snapshot(bit(.chrome) | bit(.overlays)));
    try t.expect(std.mem.find(u8, choice, "\"id\":255,\"profile\":true,\"label\":\"Watching · Everyone\"") != null);
    try t.expect(std.mem.find(u8, choice, "\"choice\":{\"title\":\"Who’s watching?\"") != null);
    try t.expect(std.mem.find(u8, choice, "\"index\":1,\"label\":\"Guest night\",\"color\":\"teal\",\"selected\":false,\"focused\":true") != null);
    try t.expectEqual(0, core.onPointer(1, FOCUS_CONTENT_GRID, 0));
    try t.expectEqual(1, core.onPointer(1, 27, 1));
    try t.expect(std.mem.find(u8, payload(core.drainCommands()), "\"profile_id\":\"guest\"") != null);
    try feed(core, .playback_meta, "Old title\x00Old source", 0);
    var revs = Revs{};
    _ = revs.dirty(core);
    try feed(core, .history_action,
        \\{"action":"profiles","ok":true,"active_id":"guest","profiles":[{"id":"guest","name":"Guest night"}]}
    , 0);
    try t.expectEqual(abi.ALL_REGIONS, revs.dirty(core));
    const empty = payload(core.snapshot(abi.ALL_REGIONS));
    try t.expect(std.mem.find(u8, empty, "Watching · Guest night") != null);
    try t.expect(std.mem.find(u8, empty, "\"guest\":true") != null);
    try t.expect(std.mem.find(u8, empty, "\"choice\":null") != null);
    try t.expect(std.mem.find(u8, empty, "Dune") == null);
    try t.expect(std.mem.find(u8, empty, "Waiting for English audio") == null);
    core.setPlaybackClock(1, 0, 100);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.playback))), "Old ") == null);
}

test "LG pointer switches viewers during paused playback only after explicit confirmation" {
    const core = try abi.WasmCore.init(t.allocator, 3);
    defer core.deinit();
    const osd = @backingInt(types.FocusZone.playback_osd);
    const choice = @backingInt(types.FocusZone.household);
    const watching = 7;
    core.setPlaybackClock(3, 120, 1800);
    try t.expectEqual(0, core.onPointer(1, osd, watching)); // Legacy Brain without a roster.
    try feed(core, .history_action,
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
        \\{"id":"household","name":"Everyone"},{"id":"guest","name":"Guest night"}]}
    , 0);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.playback))), "\"has_profiles\":true") != null);
    try t.expectEqual(1, core.onPointer(0, osd, watching));
    try t.expectEqual(1, core.onPointer(1, osd, watching));
    try t.expectEqual(0, core.onPointer(1, osd, 5)); // No click-through to Stop.
    try t.expectEqual(1, core.onPointer(1, choice, 1));
    for (0..110) |_| _ = core.tick(0.25); // Past the paused player's House Lights timeout.
    try t.expect(!core.state.houseLightsLit());
    try t.expectEqual(choice, core.frame.focus_zone);
    const prompt = payload(core.snapshot(bit(.overlays)));
    try t.expect(std.mem.find(u8, prompt, "\"label\":\"Cancel\",\"selected\":false,\"focused\":true") != null);
    try t.expect(std.mem.find(u8, prompt, "\"label\":\"Stop and switch\"") != null);
    try t.expectEqual(1, core.onPointer(1, choice, 0));
    _ = core.tick(0.016);
    try t.expectEqual(osd, core.frame.focus_zone);
    try t.expectEqual(watching, core.frame.osd_control);
    try t.expectEqual(3, core.frame.playback_flags & 3);
    try t.expect(std.mem.find(u8, payload(core.drainCommands()), "select_profile") == null);
    try t.expectEqual(1, core.onPointer(1, osd, watching));
    try t.expectEqual(1, core.onPointer(1, choice, 1));
    try t.expectEqual(1, core.onPointer(1, choice, 1));
    try t.expectEqual(0, core.onPointer(1, choice, 1)); // A pending switch is single-shot.
    try t.expect(std.mem.find(u8, payload(core.drainCommands()),
        \\{"cmd":"select_profile","profile_id":"guest","expected_profile_id":"household","stop_playback":true}
    ) != null);
    try t.expect(core.state.playback.active);
    try feed(core, .history_action,
        \\{"action":"profiles","ok":true,"active_id":"guest","profiles":[{"id":"guest","name":"Guest night"}]}
    , 0);
    try t.expect(core.state.household.guest() and !core.state.playback.active and !core.state.household.open());
}

test "webOS PIN overlay reports counts only, accepts digit codes 12..21, and ticks the lockout" {
    const core = try abi.WasmCore.init(t.allocator, 3);
    defer core.deinit();
    const choice = @backingInt(types.FocusZone.household);
    try feed(core, .history_action,
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
        \\{"id":"household","name":"Everyone"},
        \\{"id":"person:2","name":"Dad","color":"rust","pin_required":true,"pin_length":4},
        \\{"id":"person:3","name":"Robin","color":"teal","is_kids":true}]}
    , 0);
    try feed(core, .home, HOME, 0);
    core.onDpad(@backingInt(types.DpadAction.digit_3), false); // Inert on Home.
    try t.expect(std.mem.find(u8, payload(core.drainCommands()), "select_profile") == null);
    core.onDpad(DPAD_UP, false);
    core.onDpad(DPAD_LEFT, false);
    try t.expectEqual(1, core.onPointer(1, @backingInt(types.FocusZone.drawer), @intCast(core.state.drawerSections().len)));
    const rows = payload(core.snapshot(bit(.overlays)));
    // Legacy row prefix is unchanged; badges are appended only when true.
    try t.expect(std.mem.find(u8, rows, "\"index\":0,\"label\":\"Everyone\",\"color\":\"oxblood\",\"selected\":true,\"focused\":true}") != null);
    try t.expect(std.mem.find(u8, rows, "\"index\":1,\"label\":\"Dad\",\"color\":\"rust\",\"selected\":false,\"focused\":false,\"locked\":true}") != null);
    try t.expect(std.mem.find(u8, rows, "\"index\":2,\"label\":\"Robin\",\"color\":\"teal\",\"selected\":false,\"focused\":false,\"kids\":true}") != null);
    try t.expect(std.mem.find(u8, rows, "\"pin\":null") != null);

    try t.expectEqual(1, core.onPointer(1, choice, 1));
    _ = core.tick(0.016);
    try t.expect(core.frame.overlay_mask & fb.OVERLAY_HOUSEHOLD != 0);
    try t.expectEqual(choice, core.frame.focus_zone);
    var revs = Revs{};
    _ = revs.dirty(core);
    const open = payload(core.snapshot(bit(.overlays)));
    try t.expect(std.mem.find(u8, open, "\"choice\":null,\"pin\":{\"title\":\"Enter PIN for Dad\",\"color\":\"rust\",\"need\":4,\"entered\":0,\"focused\":4,\"pending\":false,\"error\":null,\"error_text\":null") != null);

    core.onDpad(@backingInt(types.DpadAction.digit_9), false);
    core.onDpad(@backingInt(types.DpadAction.digit_8), false);
    core.onDpad(@backingInt(types.DpadAction.digit_7), false);
    const typed = payload(core.snapshot(bit(.overlays)));
    try t.expect(std.mem.find(u8, typed, "\"entered\":3") != null);
    try t.expect(std.mem.find(u8, typed, "987") == null);
    try t.expectEqual(1, core.onPointer(1, choice, 10)); // "0" completes the PIN.
    const cmds = payload(core.drainCommands());
    try t.expect(std.mem.find(u8, cmds,
        \\{"cmd":"select_profile","profile_id":"person:2","expected_profile_id":"household","stop_playback":false,"pin":"9870"}
    ) != null);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.overlays))), "\"entered\":4,\"focused\":10,\"pending\":true") != null);

    try feed(core, .history_action,
        \\{"action":"profiles","ok":false,"pin_error":"locked","retry_after":3,"attempts_left":0}
    , 0);
    const locked = payload(core.snapshot(bit(.overlays)));
    try t.expect(std.mem.find(u8, locked, "\"entered\":0,\"focused\":12,\"pending\":false,\"error\":\"locked\",\"error_text\":\"Too many tries. Try again in 0:03\"") != null);
    try t.expect(std.mem.find(u8, locked, "\"cooldown_s\":3,\"attempts_left\":0}") != null);
    try t.expect(std.mem.find(u8, locked, "9870") == null);
    _ = revs.dirty(core);
    _ = core.tick(0.25);
    _ = core.tick(0.25);
    _ = core.tick(0.25);
    _ = core.tick(0.25);
    try t.expectEqual(bit(.overlays), revs.dirty(core) & bit(.overlays)); // Countdown repaints itself.
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.overlays))), "\"cooldown_s\":2") != null);
    try t.expectEqual(0, core.onPointer(0, choice, 4)); // Only Cancel during a lockout.
    try t.expectEqual(1, core.onPointer(1, choice, 12));
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.overlays))), "\"pin\":null") != null);
}

test "hero ends_at uses playback seconds or null for an unknown duration" {
    const core = try abi.WasmCore.init(t.allocator, 0);
    defer core.deinit();
    core.state.clock.setFixed(21, 15);
    try feed(core, .home,
        \\{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"CW","card_style":"landscape","items":[
        \\ {"id":"movie:1","kind":"movie","title":"Known","runtime_mins":90,"progress":{"position_secs":299,"duration_secs":1380,"percent":22}},
        \\ {"id":"movie:2","kind":"movie","title":"Unknown","progress":{"position_secs":60,"percent":10}}
        \\]}]}
    , 0);
    _ = core.tick(0.016);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.hero))), "\"ends_at\":\"9:34 PM\"") != null);
    core.onDpad(DPAD_RIGHT, false);
    _ = core.tick(0.016);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.hero))), "\"ends_at\":null") != null);
}

test "a wall focus move dirties only hero and chrome, and the hero payload stays small" {
    const core = try wallCore(120, false);
    defer core.deinit();
    var revs = Revs{};
    _ = revs.dirty(core);

    core.onDpad(DPAD_RIGHT, false);
    _ = core.tick(0.016);
    const mask = revs.dirty(core);
    try t.expectEqual(bit(.hero) | bit(.chrome), mask);

    const snap = payload(core.snapshot(mask));
    try t.expect(snap.len < 2048);
    try t.expect(std.mem.find(u8, snap, "\"hero\":{\"item\":{\"id\":\"movie:101\"") != null);
    try t.expect(std.mem.find(u8, snap, "\"ends_at\":\"") != null);
    try t.expect(std.mem.find(u8, snap, "\"backdrop\":\"/api/v1/artwork/backdrop/b1.jpg\"") != null);
    try t.expect(std.mem.find(u8, snap, "prev_backdrop") == null);

    // The wall itself is a separate region of slim cards (no overviews, genres or ratings).
    const grid = payload(core.snapshot(bit(.grid)));
    try t.expect(std.mem.startsWith(u8, grid, "{\"grid\":{\"landscape\":false,\"items\":[{\"id\":\"movie:100\",\"title\":\"Feature 0\""));
    try t.expect(std.mem.find(u8, grid, "overview") == null);
    try t.expect(std.mem.find(u8, grid, "genres") == null);
    try t.expectEqual(@as(usize, 120), std.mem.count(u8, grid, "\"poster_has_title\":"));

    const browse = payload(core.snapshot(bit(.browse)));
    try t.expect(std.mem.find(u8, browse, "\"items\"") == null);
    try t.expect(std.mem.find(u8, browse, "\"hero\"") == null);
    try t.expect(std.mem.find(u8, browse, "\"ends_at\"") == null);
    try t.expect(std.mem.find(u8, browse, "\"tabs\":[") != null);
}

test "a feed loading flip dirties browse but never rebuilds the grid" {
    // A short page that reports more: the first move inside the wall asks for page 2.
    const core = try wallCore(12, true);
    defer core.deinit();
    core.onDpad(DPAD_RIGHT, false);
    _ = core.tick(0.016);
    try t.expect(core.state.feed_loading);
    var revs = Revs{};
    _ = revs.dirty(core);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.browse))), "\"loading\":true") != null);

    core.feedFailed(.feed, feedArg(core, true));
    _ = core.tick(0.016);
    const mask = revs.dirty(core);
    try t.expect((mask & bit(.browse)) != 0);
    try t.expectEqual(@as(u32, 0), mask & (bit(.grid) | bit(.hero)));
    const browse = payload(core.snapshot(bit(.browse)));
    try t.expect(std.mem.find(u8, browse, "\"loading\":false") != null);
    try t.expect(std.mem.find(u8, browse, "\"failed\":true") != null);
}

test "the grid key follows card content, not buffer identity" {
    const core = try wallCore(24, false);
    defer core.deinit();
    var revs = Revs{};
    _ = revs.dirty(core);
    var key_buf: [96]u8 = undefined;
    const key = core.state.desiredFeedKey(&key_buf);

    // Byte-identical page in fresh allocations: nothing for the shell to do.
    const same = try trendingFeed(t.allocator, key, 24, false, null);
    defer t.allocator.free(same);
    try feed(core, .feed, same, feedArg(core, false));
    _ = core.tick(0.016);
    try t.expectEqual(@as(u32, 0), revs.dirty(core) & bit(.grid));

    // One retitled card must reach the shell.
    const edited = try trendingFeed(t.allocator, key, 24, false, 7);
    defer t.allocator.free(edited);
    try feed(core, .feed, edited, feedArg(core, false));
    _ = core.tick(0.016);
    try t.expect((revs.dirty(core) & bit(.grid)) != 0);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.grid))), "\"title\":\"Recut 7\"") != null);
}

test "grid and hero are null outside browsable sections" {
    const core = try wallCore(12, false);
    defer core.deinit();

    // Drawer -> Search (row 4) and Settings (row 5).
    for ([_]struct { row: usize, section: u32 }{ .{ .row = 4, .section = SECTION_SEARCH }, .{ .row = 5, .section = SECTION_SETTINGS } }) |target| {
        core.onDpad(DPAD_LEFT, false);
        if (core.frame.focus_zone != 0) core.onDpad(DPAD_LEFT, false);
        while (core.state.drawer_idx > 0) core.onDpad(DPAD_UP, false);
        for (0..target.row) |_| core.onDpad(DPAD_DOWN, false);
        core.onDpad(DPAD_SELECT, false);
        _ = core.tick(0.016);
        try t.expectEqual(target.section, core.frame.section);
        const snap = payload(core.snapshot(bit(.grid) | bit(.hero)));
        try t.expectEqualStrings("{\"hero\":null,\"grid\":null}", snap);
    }
}

test "a position-only playback clock dirties only the playback region" {
    const core = try wallCore(12, false);
    defer core.deinit();
    _ = core.drainCommands();

    core.setPlaybackClock(1, 10.0, 6000.0);
    try t.expectEqual(abi.ALL_REGIONS, core.dirty_mask);
    _ = core.tick(0.016);
    try t.expectEqual(@as(u32, 0), core.dirty_mask);

    core.setPlaybackClock(1, 10.25, 6000.0);
    try t.expectEqual(bit(.playback), core.dirty_mask);
    core.setPlaybackClock(3, 10.25, 6000.0);
    try t.expectEqual(abi.ALL_REGIONS, core.dirty_mask);
}

test "an on-demand snapshot refreshes regions an input dirtied since the last tick" {
    const core = try wallCore(24, false);
    defer core.deinit();
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.hero))), "\"id\":\"movie:100\"") != null);

    core.onDpad(DPAD_RIGHT, false);
    const hero = payload(core.snapshot(bit(.hero)));
    try t.expect(std.mem.find(u8, hero, "\"id\":\"movie:101\"") != null);
    try t.expectEqual(@as(u32, 0), core.dirty_mask & bit(.hero));
    try t.expect((core.dirty_mask & bit(.chrome)) != 0);
}

test "D3-05 + V3-02: OOM command/snapshot headers stay 4-byte aligned and UTF-8 feeds never split codepoints" {
    const core = try abi.WasmCore.init(t.allocator, 0);
    defer core.deinit();

    // Trigger OOM on drainCommands and buildSnapshot via a failing allocator swap.
    const saved_alloc = core.allocator;
    const saved_snap_alloc = core.snapshots.allocator;
    var failing = std.testing.FailingAllocator.init(t.allocator, .{ .fail_index = 0 });
    core.cmd_buf.deinit(saved_alloc);
    core.cmd_buf = .empty;
    core.snapshots.out.deinit(saved_snap_alloc);
    core.snapshots.out = .empty;
    core.allocator = failing.allocator();
    core.snapshots.allocator = failing.allocator();
    const cmd_ptr = core.drainCommands();
    const snap_ptr = core.snapshots.buildSnapshot(bit(.chrome));
    core.allocator = saved_alloc;
    core.snapshots.allocator = saved_snap_alloc;

    try t.expectEqual(@as(usize, 0), @intFromPtr(cmd_ptr) % 4);
    try t.expectEqual(@as(u32, 0), std.mem.readInt(u32, cmd_ptr[0..4], .little));
    try t.expectEqual(@as(usize, 0), @intFromPtr(snap_ptr) % 4);
    try t.expectEqual(@as(u32, 0), std.mem.readInt(u32, snap_ptr[0..4], .little));

    // Multi-byte UTF-8 truncated across 160-byte playback_meta and 64-byte search_query buffers stays valid UTF-8.
    var meta: [400]u8 = undefined;
    var mi: usize = 0;
    meta[mi] = 'x';
    mi += 1;
    while (mi + 3 <= 165) : (mi += 3) @memcpy(meta[mi .. mi + 3], "漢");
    meta[mi] = 0;
    mi += 1;
    meta[mi] = 'y';
    mi += 1;
    while (mi + 4 <= 340) : (mi += 4) @memcpy(meta[mi .. mi + 4], "🎬");
    try feed(core, .playback_meta, meta[0..mi], 0);
    try t.expect(std.unicode.utf8ValidateSlice(core.pb_title_buf[0..core.pb_title_len]));
    try t.expect(std.unicode.utf8ValidateSlice(core.pb_badge_buf[0..core.pb_badge_len]));
    try t.expect(core.pb_title_len <= core.pb_title_buf.len and core.pb_title_len >= 157);
    try t.expect(core.pb_badge_len <= core.pb_badge_buf.len and core.pb_badge_len >= 157);

    var qbuf: [100]u8 = undefined;
    var qi: usize = 0;
    qbuf[qi] = 'a';
    qi += 1;
    while (qi + 3 <= 90) : (qi += 3) @memcpy(qbuf[qi .. qi + 3], "あ");
    try feed(core, .search_query, qbuf[0..qi], 0);
    try t.expect(std.unicode.utf8ValidateSlice(core.state.search_query_buf[0..core.state.search_query_len]));
    try t.expect(core.state.search_query_len <= core.state.search_query_buf.len and core.state.search_query_len >= 61);
}

test "D3-06 + D3-07: snapshot uses chaptersUsable/videoZoomable, canonical dye/sub hexes, and uncapped >300 grid" {
    // 1) Grid with 320 cards emits all 320 cards and keeps focus valid past card 299.
    const core = try wallCore(320, false);
    defer core.deinit();
    const grid = payload(core.snapshot(bit(.grid)));
    try t.expectEqual(@as(usize, 320), std.mem.count(u8, grid, "\"poster_has_title\":"));
    try t.expect(std.mem.find(u8, grid, "\"id\":\"movie:419\"") != null);
    for (0..51) |_| core.onDpad(DPAD_DOWN, false); // row 51 * 6 = 306
    _ = core.tick(0.016);
    try t.expectEqual(@as(u32, 306), core.frame.focused_index);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.hero))), "\"id\":\"movie:406\"") != null);

    // 2) Playback has_chapters matches chaptersUsable (false when disabled or <120s; true when enabled & >=2 & >=120s).
    core.state.setChaptersEnabled(true);
    core.setPlaybackClock(1, 10.0, 90.0);
    try feed(core, .playback_info, "{\"chapters\":[{\"title\":\"A\",\"start\":0},{\"title\":\"B\",\"start\":30}]}", 0);
    _ = core.tick(0.016);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.playback))), "\"has_chapters\":false") != null);
    core.setPlaybackClock(1, 10.0, 600.0);
    _ = core.tick(0.016);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.playback))), "\"has_chapters\":true") != null);

    // has_video_fit matches videoZoomable() (false for 16:9, true for 2.39:1).
    try feed(core, .video_geometry, "{\"aspect\":1.777,\"fit\":\"fit\"}", 0);
    _ = core.tick(0.016);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.playback))), "\"has_video_fit\":false") != null);
    try feed(core, .video_geometry, "{\"aspect\":2.39,\"fit\":\"fit\"}", 0);
    _ = core.tick(0.016);
    try t.expect(std.mem.find(u8, payload(core.snapshot(bit(.playback))), "\"has_video_fit\":true") != null);

    // 3) Settings default_felt & sub_color emit canonical SWATCH_BOOK sheen & SubtitleColor hexes.
    core.setPlaybackClock(0, 0.0, 0.0);
    core.state.section = .settings;
    core.state.settings_tab = .system;
    core.state.settings_idx = 0; // default_felt
    core.dirty_mask = abi.ALL_REGIONS;
    _ = core.tick(0.016);
    const felt_snap = payload(core.snapshot(bit(.settings)));
    for ([_][]const u8{ "#7A1E2E", "#337958", "#B36E1E", "#AE4328", "#266E83" }) |hex| {
        try t.expect(std.mem.find(u8, felt_snap, hex) != null);
    }

    core.state.settings_tab = .subtitles;
    // Focus sub_color row
    var rbuf: [@import("core/state.zig").SETTINGS_MAX_ROWS]@import("core/types.zig").SettingsRowId = undefined;
    const rows = core.state.settingsRows(&rbuf);
    for (rows, 0..) |r, idx| {
        if (r == .sub_color) core.state.settings_idx = idx;
    }
    core.dirty_mask = abi.ALL_REGIONS;
    _ = core.tick(0.016);
    const sub_snap = payload(core.snapshot(bit(.settings)));
    for ([_][]const u8{ "#F6F6F4", "#ECE6DC", "#F4D87B" }) |hex| {
        try t.expect(std.mem.find(u8, sub_snap, hex) != null);
    }
}

test "D3-01: snapshot JSON stays strictly parseable after 1e400/negative resume prompt, progress, and ratings" {
    const core = try abi.WasmCore.init(t.allocator, 0);
    defer core.deinit();
    try feed(core, .home,
        \\{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"CW","card_style":"landscape","items":[
        \\  {"id":"movie:1","kind":"movie","title":"Extreme","rating":1e400,"progress":{"position_secs":1e400,"duration_secs":1e400,"percent":1e400}}
        \\]}]}
    , 0);
    try feed(core, .resume_prompt,
        \\{"media_id":"movie:1","title":"Extreme","position_secs":1e400,"duration_secs":1e400,"percent":0}
    , 0);
    _ = core.tick(0.016);
    const snap = payload(core.snapshot(bit(.hero) | bit(.grid) | bit(.overlays)));
    // Must parse cleanly as strict JSON (no literal `inf` or `nan`).
    var parsed = try std.json.parseFromSlice(std.json.Value, t.allocator, snap, .{});
    defer parsed.deinit();
    try t.expect(std.mem.find(u8, snap, "inf") == null);
    try t.expect(std.mem.find(u8, snap, "nan") == null);

    // Also test position_secs > duration_secs with percent=0 -> clamped to 100.0 in JSON.
    try feed(core, .resume_prompt,
        \\{"media_id":"movie:1","title":"Extreme","position_secs":9000,"duration_secs":100,"percent":0}
    , 0);
    _ = core.tick(0.016);
    const snap2 = payload(core.snapshot(bit(.overlays)));
    var parsed2 = try std.json.parseFromSlice(std.json.Value, t.allocator, snap2, .{});
    defer parsed2.deinit();
    try t.expect(std.mem.find(u8, snap2, "\"percent\":100.0") != null);
}
