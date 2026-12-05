//! Host-side tests for the webOS/Tizen Wasm ABI layer (`web/abi.zig`, `web/snapshot.zig`):
//! which regions an input dirties, what the split `hero` / `grid` regions carry, and that the
//! per-region cache never serves stale bytes.

const std = @import("std");
const abi = @import("web/abi.zig");
const fb = @import("web/frame_block.zig");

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

fn payload(ptr: [*]const u8) []const u8 {
    const len = std.mem.readInt(u32, ptr[0..4], .little);
    return ptr[4 .. 4 + len];
}

const Revs = struct {
    last: [fb.REGION_COUNT]u32 = [_]u32{0} ** fb.REGION_COUNT,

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
    var out = std.ArrayList(u8).init(allocator);
    errdefer out.deinit();
    const w = out.writer();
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
        if (std.mem.indexOf(u8, cmd, "\"load_feed\"") == null) continue;
        const key = "\"feed\":\"";
        const at = std.mem.indexOf(u8, cmd, key) orelse continue;
        const rest = cmd[at + key.len ..];
        const end = std.mem.indexOfScalar(u8, rest, '"') orelse continue;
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
    try feed(core, .feed, json, 0);
    _ = core.tick(0.016);
    core.onDpad(DPAD_DOWN, false);
    _ = core.tick(0.016);
    try t.expectEqual(FOCUS_CONTENT_GRID, core.frame.focus_zone);
    try t.expectEqual(@as(u32, @intCast(count)), core.frame.grid_count);
    return core;
}

test "ABI v2 appends hero and grid without renumbering the original regions" {
    try t.expectEqual(@as(u32, 2), abi.ABI_VERSION);
    try t.expectEqual(@as(u32, 2), (fb.FrameBlock{}).abi_version);
    try t.expectEqual(@as(usize, 12), fb.REGION_COUNT);
    const names = [_][]const u8{ "chrome", "browse", "detail", "series", "picker", "overlays", "playback", "settings", "search", "wall", "hero", "grid" };
    inline for (@typeInfo(fb.Region).@"enum".fields, 0..) |f, i| {
        try t.expectEqual(i, f.value);
        try t.expectEqualStrings(names[i], f.name);
    }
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
    try t.expect(std.mem.indexOf(u8, snap, "\"hero\":{\"item\":{\"id\":\"movie:101\"") != null);
    try t.expect(std.mem.indexOf(u8, snap, "\"ends_at\":\"") != null);
    try t.expect(std.mem.indexOf(u8, snap, "\"backdrop\":\"/api/v1/artwork/backdrop/b1.jpg\"") != null);
    try t.expect(std.mem.indexOf(u8, snap, "prev_backdrop") == null);

    // The wall itself is a separate region of slim cards (no overviews, genres or ratings).
    const grid = payload(core.snapshot(bit(.grid)));
    try t.expect(std.mem.startsWith(u8, grid, "{\"grid\":{\"landscape\":false,\"items\":[{\"id\":\"movie:100\",\"title\":\"Feature 0\""));
    try t.expect(std.mem.indexOf(u8, grid, "overview") == null);
    try t.expect(std.mem.indexOf(u8, grid, "genres") == null);
    try t.expectEqual(@as(usize, 120), std.mem.count(u8, grid, "\"poster_has_title\":"));

    const browse = payload(core.snapshot(bit(.browse)));
    try t.expect(std.mem.indexOf(u8, browse, "\"items\"") == null);
    try t.expect(std.mem.indexOf(u8, browse, "\"hero\"") == null);
    try t.expect(std.mem.indexOf(u8, browse, "\"ends_at\"") == null);
    try t.expect(std.mem.indexOf(u8, browse, "\"tabs\":[") != null);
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
    try t.expect(std.mem.indexOf(u8, payload(core.snapshot(bit(.browse))), "\"loading\":true") != null);

    core.feedFailed(.feed);
    _ = core.tick(0.016);
    const mask = revs.dirty(core);
    try t.expect((mask & bit(.browse)) != 0);
    try t.expectEqual(@as(u32, 0), mask & (bit(.grid) | bit(.hero)));
    const browse = payload(core.snapshot(bit(.browse)));
    try t.expect(std.mem.indexOf(u8, browse, "\"loading\":false") != null);
    try t.expect(std.mem.indexOf(u8, browse, "\"failed\":true") != null);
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
    try feed(core, .feed, same, 0);
    _ = core.tick(0.016);
    try t.expectEqual(@as(u32, 0), revs.dirty(core) & bit(.grid));

    // One retitled card must reach the shell.
    const edited = try trendingFeed(t.allocator, key, 24, false, 7);
    defer t.allocator.free(edited);
    try feed(core, .feed, edited, 0);
    _ = core.tick(0.016);
    try t.expect((revs.dirty(core) & bit(.grid)) != 0);
    try t.expect(std.mem.indexOf(u8, payload(core.snapshot(bit(.grid))), "\"title\":\"Recut 7\"") != null);
}

test "grid and hero are null outside browsable sections" {
    const core = try wallCore(12, false);
    defer core.deinit();

    // Drawer -> Search (row 3) and Settings (row 4).
    for ([_]struct { row: usize, section: u32 }{ .{ .row = 3, .section = SECTION_SEARCH }, .{ .row = 4, .section = SECTION_SETTINGS } }) |target| {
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
    try t.expect(std.mem.indexOf(u8, payload(core.snapshot(bit(.hero))), "\"id\":\"movie:100\"") != null);

    core.onDpad(DPAD_RIGHT, false);
    const hero = payload(core.snapshot(bit(.hero)));
    try t.expect(std.mem.indexOf(u8, hero, "\"id\":\"movie:101\"") != null);
    try t.expectEqual(@as(u32, 0), core.dirty_mask & bit(.hero));
    try t.expect((core.dirty_mask & bit(.chrome)) != 0);
}
