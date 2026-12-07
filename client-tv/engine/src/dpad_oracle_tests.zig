//! The same recorded checkpoints drive webOS's public Wasm ABI and Android's state + Clay layout.
//! A '-' focus ID means the screen is loading or only the video surface is visible.
const std = @import("std");
const core = @import("core/core.zig");
const sem = @import("kiln").layout.semantics;
const CpuHarness = @import("cpu_harness.zig").CpuHarness;
const t = std.testing;

const Feed = struct {
    kind: enum { home, feed, streams, pairing, connections, connection_wall, series },
    payload: std.json.Value,

    fn apply(self: Feed, app: *core.AppState) !void {
        const bytes = try std.json.Stringify.valueAlloc(t.allocator, self.payload, .{});
        defer t.allocator.free(bytes);
        switch (self.kind) {
            .home => try app.setHomeJson(bytes),
            .feed => try app.setFeedJson(bytes, false),
            .streams => try app.setStreamsJson(bytes),
            .pairing => try app.setPairingJson(bytes),
            .connections => try app.setConnectionsJson(bytes),
            .connection_wall => try app.setConnectionWallJson(bytes),
            .series => try app.setSeriesJson(bytes),
        }
    }
};

const Step = struct {
    feed: ?[]const u8 = null,
    key: ?core.DpadAction = null,
    is_repeat: bool = false,
    playback: ?struct { position: f32, duration: f32 } = null,
    expect: []const u8,
    commands: []const std.json.Value = &.{},
    geometry: ?enum { remember, restore } = null,
    covered: ?[]const u8 = null,
    private_pairing: bool = false,
    scrolled: ?enum { episode_scroll_y } = null,
};
const Journey = struct { name: []const u8, fixture: []const u8, clock: i64, steps: []const Step };
const Fixture = std.json.ArrayHashMap([]const u8);
const Recordings = struct {
    feeds: std.json.ArrayHashMap(Feed),
    fixtures: std.json.ArrayHashMap(Fixture),
    journeys: []const Journey,
};

fn fixedClock(app: *core.AppState, timestamp: i64) void {
    const date = core.clock.civilFromDays(@divFloor(timestamp, std.time.s_per_day));
    const minute = @mod(@divFloor(timestamp, std.time.s_per_min), 24 * 60);
    app.clock.setFixedDate(@intCast(@divTrunc(minute, 60)), @intCast(@mod(minute, 60)), date.year, date.month, date.day, date.wday);
}

// Full ordered commands; object field order and whitespace do not form part of the wire contract.
fn expectJson(expected: std.json.Value, actual: std.json.Value) !void {
    try t.expectEqual(std.meta.activeTag(expected), std.meta.activeTag(actual));
    switch (expected) {
        .object => |fields| {
            try t.expectEqual(fields.count(), actual.object.count());
            var it = fields.iterator();
            while (it.next()) |field| {
                try expectJson(field.value_ptr.*, actual.object.get(field.key_ptr.*) orelse return error.MissingCommandField);
            }
        },
        .array => |items| {
            try t.expectEqual(items.items.len, actual.array.items.len);
            for (items.items, actual.array.items) |e, a| try expectJson(e, a);
        },
        .string => |s| try t.expectEqualStrings(s, actual.string),
        .number_string => |s| try t.expectEqualStrings(s, actual.number_string),
        .integer => |n| try t.expectEqual(n, actual.integer),
        .float => |n| try t.expectEqual(n, actual.float),
        .bool => |b| try t.expectEqual(b, actual.bool),
        .null => {},
    }
}

fn checkCommands(app: *core.AppState, expected: []const std.json.Value) !void {
    errdefer {
        std.debug.print("expected commands {f}\nactual commands   ", .{std.json.fmt(expected, .{})});
        for (app.commands.items) |cmd| std.debug.print("{s} ", .{cmd});
        std.debug.print("\n", .{});
    }
    try t.expectEqual(expected.len, app.commands.items.len);
    for (expected, app.commands.items) |want, bytes| {
        const actual = try std.json.parseFromSlice(std.json.Value, t.allocator, bytes, .{});
        defer actual.deinit();
        try expectJson(want, actual.value);
    }
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
}

fn checkFocus(tree: *const sem.SemanticTree) !void {
    var ids: std.StringHashMapUnmanaged(void) = .empty;
    defer ids.deinit(t.allocator);
    var focus_count: usize = 0;
    for (tree.nodes.items) |node| {
        if (node.privacy == .hidden or !node.actions.any()) continue;
        const slot = try ids.getOrPut(t.allocator, node.id);
        if (slot.found_existing) {
            std.debug.print("duplicate actionable semantic ID: {s}\n", .{node.id});
            return error.DuplicateActionableId;
        }
        if (node.focused and node.visible and !node.disabled and !node.occluded) focus_count += 1;
    }
    try t.expectEqual(@as(usize, @intFromBool(tree.publicFocusId() != null)), focus_count);
}

fn checkPairing(app: *const core.AppState, tree: *const sem.SemanticTree) !void {
    const info = app.pairing.info orelse return error.MissingPairingInfo;
    const prefix = if (app.pairing.open) "pairing." else "settings.pairing.";
    var out: std.Io.Writer.Allocating = .init(t.allocator);
    defer out.deinit();
    try tree.writeNodesJson(&out.writer, true);
    const bytes = out.written();
    for ([_][]const u8{ info.pair_code, info.lan_url, info.remote_url, info.tailscale_url.? }) |secret| {
        try t.expect(secret.len > 0 and std.mem.indexOf(u8, bytes, secret) == null);
    }
    const parsed = try std.json.parseFromSlice([]const struct { id: []const u8, value: []const u8 }, t.allocator, bytes, .{ .ignore_unknown_fields = true });
    defer parsed.deinit();
    for ([_][]const u8{ "code", "qr", "url", "tailscale" }) |field| {
        if (!app.pairing.open and std.mem.eql(u8, field, "tailscale")) continue;
        var id_buf: [64]u8 = undefined;
        const id = try std.fmt.bufPrint(&id_buf, "{s}{s}", .{ prefix, field });
        const node = tree.find(id) orelse return error.MissingPrivateNode;
        try t.expect(node.visible and !node.occluded and node.privacy == .secret);
        for (parsed.value) |wire| {
            if (!std.mem.eql(u8, id, wire.id)) continue;
            try t.expectEqualStrings("[redacted]", wire.value);
            break;
        } else return error.MissingRedaction;
    }
}

fn replay(records: *const Recordings, journey: Journey) !void {
    var app = core.AppState.init(t.allocator);
    defer app.deinit();
    const harness = try CpuHarness.init(t.allocator, &app);
    defer harness.deinit();
    fixedClock(&app, journey.clock);
    app.setReducedMotion(true);
    const fixture = records.fixtures.map.get(journey.fixture) orelse return error.UnknownFixture;
    var remembered: ?struct { focus: []const u8, bounds: sem.Bounds } = null;
    for (journey.steps, 0..) |step, index| {
        const tree = harness.driver.semantics();
        errdefer {
            std.debug.print("\nClay D-pad divergence · {s} fixture={s} clock={d} step={d}\ntrace (* = repeat):", .{ journey.name, journey.fixture, journey.clock, index });
            for (journey.steps[0 .. index + 1], 0..) |input, i| {
                if (input.key) |key| {
                    std.debug.print(" {s}{s}", .{ @tagName(key), if (input.is_repeat) "*" else "" });
                } else if (input.feed) |name| {
                    std.debug.print(" feed({s})", .{name});
                } else if (i == 0) std.debug.print(" initial", .{}) else std.debug.print(" playback", .{});
            }
            const id = tree.publicFocusId() orelse "-";
            std.debug.print("\nexpected {s}\nactual   {s}/{s}/{s}/{s}", .{ step.expect, @tagName(app.section), @tagName(app.screen_mode), @tagName(app.focus_zone), id });
            if (tree.find(id)) |node| {
                std.debug.print(" visible_bounds={any} occluded={}\n", .{ node.visible_bounds, node.occluded });
            } else std.debug.print(" visible_bounds=null occluded=null\n", .{});
        }
        const response = if (index == 0) "initial" else step.feed;
        if (response) |alias| {
            const name = fixture.map.get(alias) orelse return error.UnknownFixtureResponse;
            const feed = records.feeds.map.get(name) orelse return error.UnknownFeed;
            try feed.apply(&app);
        } else if (step.playback) |p| {
            app.setPlaybackState(true, false, p.position, p.duration, "", "");
        } else {
            app.onDpadRepeat(step.key orelse return error.MissingInput, step.is_repeat);
        }
        harness.driver.stepOne();
        try t.expect(harness.peak_elements < 768);
        var buf: [200]u8 = undefined;
        const actual = try std.fmt.bufPrint(&buf, "{s}/{s}/{s}/{s}", .{
            @tagName(app.section), @tagName(app.screen_mode), @tagName(app.focus_zone), tree.publicFocusId() orelse "-",
        });
        try t.expectEqualStrings(step.expect, actual);
        try checkFocus(tree);
        try checkCommands(&app, step.commands);
        if (tree.publicFocusId()) |id| {
            const node = tree.find(id) orelse return error.MissingFocusedNode;
            try t.expect(node.visible and node.focused and !node.disabled and !node.occluded);
            try t.expect(node.visible_bounds.w > 0 and node.visible_bounds.h > 0);
            if (step.geometry) |op| switch (op) {
                .remember => remembered = .{ .focus = step.expect, .bounds = node.visible_bounds },
                .restore => {
                    const saved = remembered orelse return error.NoSavedFocus;
                    try t.expectEqualStrings(saved.focus, actual);
                    try t.expectEqual(saved.bounds, node.visible_bounds);
                },
            };
        }
        if (step.covered) |id| {
            const behind = tree.find(id) orelse return error.MissingBackgroundNode;
            try t.expect(behind.occluded);
        }
        if (step.private_pairing) try checkPairing(&app, tree);
        if (step.scrolled) |_| try t.expect(app.episode_scroll_y.value > 0);
    }
}

test "Android Clay and webOS share recorded TV focus and command journeys" {
    const records = try std.json.parseFromSlice(Recordings, t.allocator, @embedFile("dpad_journeys.json"), .{});
    defer records.deinit();
    for (records.value.journeys) |journey| try replay(&records.value, journey);
}
