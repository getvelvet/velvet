//! `zig build webos-bench -Doptimize=ReleaseFast`: host microbench for the webOS Wasm core's
//! D-pad hot path. Drives `abi.WasmCore` exactly the way `core-host.js` does (dpad, tick,
//! region-rev diff, snapshot of the dirty mask, command drain) over a lawnmower sweep of a
//! 120-poster Trending wall, and exits non-zero when a focus move does not reach the shell.
//!
//! No libc, EGL, or NDK. Prints `METRIC name=value` lines; the primary catalog is unprefixed.
//! Each catalog runs `ROUNDS` fresh cores and reports the round with the lowest median step
//! time, which is the usual way to keep a loaded host's scheduler out of a microbench.
//! `idle_tick_us` is the mean cost of an input-free animation frame (periodic refresh included),
//! swept over the periodic refresh interval when the core exposes it.

const std = @import("std");
const abi = @import("web/abi.zig");
const fb = @import("web/frame_block.zig");
const clock = @import("core/clock.zig");

const COLS: usize = 6;
const WARMUP_STEPS: usize = 48;
const ROUNDS: usize = 5;
const IDLE_TICKS: usize = 600;
const REFRESH_INTERVALS = [_]f32{ 0.25, 0.5, 1.0 };
const DPAD_UP: i32 = 0;
const DPAD_DOWN: i32 = 1;
const DPAD_LEFT: i32 = 2;
const DPAD_RIGHT: i32 = 3;
const FOCUS_CONTENT_GRID: u32 = 3;

/// ABI v1 carries the hero inside `browse`; ABI v2 splits it into its own region.
const HAS_HERO_REGION = @hasField(fb.Region, "hero");
const HAS_GRID_REGION = @hasField(fb.Region, "grid");

const Catalog = struct {
    prefix: []const u8,
    count: usize,
    steps: usize,
    long_overview: bool = false,
    missing_art: bool = false,
};

const CATALOGS = [_]Catalog{
    .{ .prefix = "", .count = 120, .steps = 500 },
    .{ .prefix = "alt40_", .count = 40, .steps = 200 },
    .{ .prefix = "longov_", .count = 120, .steps = 200, .long_overview = true, .missing_art = true },
};

const TITLES = [_][]const u8{
    "The Long Night of Saint Ambrose", "Ochre",                       "A Quiet Arrangement in Blue",
    "Northbound",                      "The Cartographer's Daughter", "Rust & Ivory",
    "Half Past the Hour of the Wolf",  "Teal",                        "Lanterns Over the Estuary",
    "What the River Kept",             "Basalt",                      "The Second Projectionist",
};

const DIRECTORS = [_][]const u8{ "Ines Varga", "Tomas Okonkwo-Reyes", "Hye-jin Sol", "Marguerite Delacroix-Ng", "Abel Thorne" };
const CERTS = [_][]const u8{ "PG", "PG-13", "R", "TV-MA", "NR" };
const GENRES = [_][]const u8{ "Drama", "Science Fiction", "Thriller", "Adventure", "Mystery", "Animation", "Romance" };

const OVERVIEW_SENTENCES = [_][]const u8{
    "A night-shift archivist finds a reel that should not exist, and the town that filmed it would rather she never threaded it.",
    "Two estranged siblings inherit a failing cinema and one last season to decide what it owes the street it stands on.",
    "When the tide charts stop agreeing with the sea, a harbor pilot follows the error upriver to its quiet source.",
    "An aging stunt double is hired to teach a rising star how to fall, and learns what she never got to land.",
};

fn writeOverview(w: anytype, i: usize, long: bool) !void {
    const reps: usize = if (long) 5 else 1;
    for (0..reps) |r| {
        if (r > 0) try w.writeByte(' ');
        try w.writeAll(OVERVIEW_SENTENCES[(i + r) % OVERVIEW_SENTENCES.len]);
        try w.print(" Chapter {d} of a longer winter.", .{i + r + 1});
    }
}

fn writeItem(w: anytype, i: usize, cat: Catalog) !void {
    const tmdb = 100000 + i * 37;
    try w.print("{{\"id\":\"movie:{d}\",\"ids\":{{\"tmdb\":{d},\"imdb\":\"tt{d:0>7}\",\"trakt\":null}},\"kind\":\"movie\"", .{ tmdb, tmdb, 1000000 + i * 91 });
    try w.print(",\"title\":\"{s} {d}\",\"year\":{d},\"premiered\":\"{d}-0{d}-1{d}\"", .{
        TITLES[i % TITLES.len], i + 1, 1984 + (i * 7) % 42, 1984 + (i * 7) % 42, 1 + i % 9, i % 10,
    });
    try w.writeAll(",\"overview\":\"");
    try writeOverview(w, i, cat.long_overview);
    try w.print("\",\"rating\":{d}.{d},\"mdblist_score\":{d},\"runtime_mins\":{d}", .{ 5 + i % 4, (i * 3) % 10, 55 + (i * 11) % 40, 84 + (i * 13) % 97 });
    try w.print(",\"certification\":\"{s}\",\"director\":\"{s}\",\"genres\":[\"{s}\",\"{s}\"]", .{
        CERTS[i % CERTS.len], DIRECTORS[i % DIRECTORS.len], GENRES[i % GENRES.len], GENRES[(i + 3) % GENRES.len],
    });
    const no_art = cat.missing_art and (i % 3 == 1);
    if (no_art) {
        try w.writeAll(",\"poster_path\":null,\"landscape_path\":null,\"backdrop_path\":null,\"clearlogo_path\":null");
    } else {
        try w.print(",\"poster_path\":\"/api/v1/artwork/poster/tmdb-{d}-w500.jpg\",\"landscape_path\":null", .{tmdb});
        try w.print(",\"backdrop_path\":\"/api/v1/artwork/backdrop/tmdb-{d}-w1280.jpg\"", .{tmdb});
        if (i % 5 == 4 or cat.missing_art) {
            try w.writeAll(",\"clearlogo_path\":null");
        } else {
            try w.print(",\"clearlogo_path\":\"/api/v1/artwork/clearlogo/tmdb-{d}-logo.svg\"", .{tmdb});
        }
    }
    try w.print(",\"trailer_youtube_key\":null,\"palette\":{{\"focus_rgb\":[{d},{d},{d}],\"ambient_rgb\":[{d},{d},{d}],\"on_focus_rgb\":[18,16,14]}}", .{
        120 + (i * 29) % 120, 60 + (i * 17) % 150, 40 + (i * 43) % 160, 14 + i % 22, 12 + (i * 3) % 20, 10 + (i * 5) % 18,
    });
    // 15% of the wall is partially watched.
    if (i % 20 < 3) {
        const dur: usize = (84 + (i * 13) % 97) * 60;
        try w.print(",\"progress\":{{\"media_id\":\"movie:{d}\",\"kind\":\"movie\",\"title\":\"{s} {d}\",\"season\":null,\"episode\":null,\"position_secs\":{d}.0,\"duration_secs\":{d}.0,\"percent\":15.0,\"watched\":false,\"last_played\":\"2026-11-28T17:45:00Z\"}}", .{
            tmdb, TITLES[i % TITLES.len], i + 1, dur * 15 / 100, dur,
        });
    } else {
        try w.writeAll(",\"progress\":null");
    }
    try w.writeByte('}');
}

fn buildHome(allocator: std.mem.Allocator, out: *std.ArrayList(u8)) !void {
    var aw: std.Io.Writer.Allocating = .fromArrayList(allocator, out);
    defer out.* = aw.toArrayList();
    const w = &aw.writer;
    try w.writeAll("{\"generated_at\":\"2026-11-28T18:00:00Z\",\"brain_name\":\"Bench Brain\",\"rails\":[{\"id\":\"continue_watching\",\"section\":\"movies\",\"title\":\"Continue Watching\",\"card_style\":\"landscape\",\"items\":[");
    try w.writeAll("{\"id\":\"movie:693134\",\"ids\":{\"tmdb\":693134,\"imdb\":\"tt15239678\",\"trakt\":725216},\"kind\":\"movie\",\"title\":\"Dune: Part Two\",\"year\":2024,\"premiered\":\"2024-02-27\",\"overview\":\"Follow the mythic journey of Paul Atreides as he unites with Chani and the Fremen while on a path of revenge against the conspirators who destroyed his family.\",\"rating\":8.5,\"mdblist_score\":88,\"runtime_mins\":166,\"certification\":\"PG-13\",\"director\":\"Denis Villeneuve\",\"genres\":[\"Science Fiction\",\"Adventure\"],\"poster_path\":\"/api/v1/artwork/poster/dune2.jpg\",\"landscape_path\":\"/api/v1/artwork/landscape/dune2.jpg\",\"backdrop_path\":\"/api/v1/artwork/backdrop/dune2.jpg\",\"clearlogo_path\":\"/api/v1/artwork/clearlogo/dune2.svg\",\"trailer_youtube_key\":null,\"palette\":{\"focus_rgb\":[233,218,187],\"ambient_rgb\":[24,19,16],\"on_focus_rgb\":[18,16,14]},\"progress\":{\"media_id\":\"movie:693134\",\"kind\":\"movie\",\"title\":\"Dune: Part Two\",\"season\":null,\"episode\":null,\"position_secs\":3600.0,\"duration_secs\":9960.0,\"percent\":36.25,\"watched\":false,\"last_played\":\"2026-11-28T17:45:00Z\"}}");
    try w.writeAll("]}]}");
}

fn buildFeed(allocator: std.mem.Allocator, out: *std.ArrayList(u8), feed_key: []const u8, cat: Catalog) !void {
    var aw: std.Io.Writer.Allocating = .fromArrayList(allocator, out);
    defer out.* = aw.toArrayList();
    const w = &aw.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"Trending Movies\",\"section\":\"movies\",\"page\":1,\"has_more\":false,\"items\":[", .{feed_key});
    for (0..cat.count) |i| {
        if (i > 0) try w.writeByte(',');
        try writeItem(w, i, cat);
    }
    try w.writeAll("]}");
}

fn feed(core: *abi.WasmCore, kind: abi.FeedKind, bytes: []const u8) !void {
    const ptr = core.ensureInputBuffer(bytes.len) orelse return error.InputBufferTooLarge;
    @memcpy(ptr[0..bytes.len], bytes);
    const arg: u32 = if (kind == .feed) @as(u32, core.state.feed_gen) << 1 else 0;
    if (core.feed(kind, bytes.len, arg) != 0) return error.FeedRejected;
}

fn snapshotPtr(core: *abi.WasmCore, mask: u32) [*]const u8 {
    if (@hasDecl(abi.WasmCore, "snapshot")) return core.snapshot(mask);
    return core.snapshots.buildSnapshot(&core.state, mask);
}

fn lenPrefixed(ptr: [*]const u8) []const u8 {
    const len = std.mem.readInt(u32, ptr[0..4], .little);
    return ptr[4 .. 4 + len];
}

const Revs = struct {
    last: [fb.REGION_COUNT]u32 = @splat(0),

    /// Same diff `CoreHost.dirtyRegionMask` performs against the FrameBlock.
    fn dirtyMask(self: *Revs, block: *const fb.FrameBlock) u32 {
        var mask: u32 = 0;
        for (0..fb.REGION_COUNT) |i| {
            if (block.region_rev[i] != self.last[i]) {
                self.last[i] = block.region_rev[i];
                mask |= @as(u32, 1) << @intCast(i);
            }
        }
        return mask;
    }
};

/// Serpentine walk over the full rows of the wall that never presses Left from column 0
/// (which would open the drawer) and never leaves the grid vertically.
const Lawnmower = struct {
    rows: usize,
    row: usize = 0,
    col: usize = 0,
    going_right: bool = true,
    going_down: bool = true,

    fn next(self: *Lawnmower) i32 {
        const at_row_end = if (self.going_right) self.col == COLS - 1 else self.col == 0;
        if (!at_row_end) {
            if (self.going_right) {
                self.col += 1;
                return DPAD_RIGHT;
            }
            self.col -= 1;
            return DPAD_LEFT;
        }
        self.going_right = !self.going_right;
        if (self.going_down and self.row == self.rows - 1) self.going_down = false;
        if (!self.going_down and self.row == 0) self.going_down = true;
        if (self.going_down) {
            self.row += 1;
            return DPAD_DOWN;
        }
        self.row -= 1;
        return DPAD_UP;
    }

    fn index(self: *const Lawnmower) usize {
        return self.row * COLS + self.col;
    }
};

fn fail(comptime fmt: []const u8, args: anytype) noreturn {
    std.debug.print("webos-bench FAILED: " ++ fmt ++ "\n", args);
    std.process.exit(1);
}

fn extractFeedKey(cmds: []const u8, buf: []u8) ?[]const u8 {
    var it = std.mem.splitScalar(u8, cmds, 0);
    while (it.next()) |cmd| {
        if (std.mem.find(u8, cmd, "\"load_feed\"") == null) continue;
        const key = "\"feed\":\"";
        const at = std.mem.find(u8, cmd, key) orelse continue;
        const rest = cmd[at + key.len ..];
        const end = std.mem.findScalar(u8, rest, '"') orelse continue;
        if (end > buf.len) continue;
        @memcpy(buf[0..end], rest[0..end]);
        return buf[0..end];
    }
    return null;
}

const Result = struct {
    tick_us_median: f64,
    tick_us_p95: f64,
    json_bytes_median: u64,
    dirty_browse: usize,
    dirty_grid: usize,
    dirty_hero: usize,
    dirty_chrome: usize,
};

/// Mean microseconds per input-free 60 Hz frame right after a focus move (springs running).
fn idleTickUs(allocator: std.mem.Allocator, refresh_interval: ?f32) !f64 {
    const core = try enterWall(allocator, CATALOGS[0]);
    defer core.deinit();
    if (refresh_interval) |secs| {
        if (@hasField(abi.WasmCore, "refresh_interval")) core.refresh_interval = secs;
    }
    var revs = Revs{};
    var best: u64 = std.math.maxInt(u64);
    var timer = clock.Stopwatch.start();
    for (0..ROUNDS) |_| {
        core.onDpad(DPAD_RIGHT, false);
        const t0 = timer.read();
        for (0..IDLE_TICKS) |_| {
            _ = core.tick(1.0 / 60.0);
            const mask = revs.dirtyMask(&core.frame);
            if (mask != 0) _ = snapshotPtr(core, mask);
            _ = core.drainCommands();
        }
        best = @min(best, timer.read() - t0);
        core.onDpad(DPAD_LEFT, false);
        _ = core.tick(1.0 / 60.0);
    }
    return @as(f64, @floatFromInt(best)) / 1000.0 / @as(f64, @floatFromInt(IDLE_TICKS));
}

/// Fresh core parked on card 0 of the catalog's Trending wall.
fn enterWall(allocator: std.mem.Allocator, cat: Catalog) !*abi.WasmCore {
    const core = try abi.WasmCore.init(allocator, 0);
    errdefer core.deinit();
    core.state.clock.setFixed(21, 15);

    var json: std.ArrayList(u8) = .empty;
    defer json.deinit(allocator);

    try buildHome(allocator, &json);
    try feed(core, .home, json.items);
    _ = core.tick(1.0 / 60.0);
    _ = core.drainCommands();

    // Continue Watching -> top tabs -> Trending, then answer the `load_feed` it asks for.
    if (core.frame.focus_zone == FOCUS_CONTENT_GRID) core.onDpad(DPAD_UP, false);
    core.onDpad(DPAD_RIGHT, false);
    _ = core.tick(1.0 / 60.0);
    var key_buf: [96]u8 = undefined;
    const feed_key = extractFeedKey(lenPrefixed(core.drainCommands()), &key_buf) orelse
        fail("{s}Trending tab did not request a feed", .{cat.prefix});

    json.clearRetainingCapacity();
    try buildFeed(allocator, &json, feed_key, cat);
    try feed(core, .feed, json.items);
    _ = core.tick(1.0 / 60.0);
    core.onDpad(DPAD_DOWN, false);
    _ = core.tick(1.0 / 60.0);
    _ = core.drainCommands();

    if (core.frame.focus_zone != FOCUS_CONTENT_GRID) fail("{s}focus did not enter the grid (zone {d})", .{ cat.prefix, core.frame.focus_zone });
    if (core.frame.grid_count != cat.count) fail("{s}grid_count {d} != {d}", .{ cat.prefix, core.frame.grid_count, cat.count });
    if (core.frame.grid_cols != COLS) fail("{s}grid_cols {d} != {d}", .{ cat.prefix, core.frame.grid_cols, COLS });
    if (core.frame.focused_index != 0) fail("{s}focused_index {d} != 0", .{ cat.prefix, core.frame.focused_index });

    return core;
}

fn runCatalog(allocator: std.mem.Allocator, cat: Catalog) !Result {
    const core = try enterWall(allocator, cat);
    defer core.deinit();

    var revs = Revs{};
    const settle_mask = revs.dirtyMask(&core.frame);
    if (settle_mask != 0) _ = snapshotPtr(core, settle_mask);

    const samples_ns = try allocator.alloc(u64, cat.steps);
    defer allocator.free(samples_ns);
    const samples_bytes = try allocator.alloc(u64, cat.steps);
    defer allocator.free(samples_bytes);

    var mower = Lawnmower{ .rows = cat.count / COLS };
    var prev_id_buf: [128]u8 = undefined;
    var prev_id_len: usize = 0;
    if (core.state.focusedItem()) |it| {
        prev_id_len = it.id.len;
        @memcpy(prev_id_buf[0..prev_id_len], it.id);
    }

    var res = Result{ .tick_us_median = 0, .tick_us_p95 = 0, .json_bytes_median = 0, .dirty_browse = 0, .dirty_grid = 0, .dirty_hero = 0, .dirty_chrome = 0 };
    const hero_region: fb.Region = if (HAS_HERO_REGION) @field(fb.Region, "hero") else .browse;
    var needle_buf: [192]u8 = undefined;

    var timer = clock.Stopwatch.start();
    for (0..WARMUP_STEPS + cat.steps) |step| {
        const code = mower.next();
        const t0 = timer.read();
        core.onDpad(code, false);
        _ = core.tick(1.0 / 60.0);
        const mask = revs.dirtyMask(&core.frame);
        var payload: []const u8 = "";
        if (mask != 0) payload = lenPrefixed(snapshotPtr(core, mask));
        _ = core.drainCommands();
        const t1 = timer.read();

        if (core.frame.focus_zone != FOCUS_CONTENT_GRID) fail("{s}step {d} left the grid (zone {d})", .{ cat.prefix, step, core.frame.focus_zone });
        if (core.frame.focused_index != mower.index()) fail("{s}step {d} focused_index {d} != {d}", .{ cat.prefix, step, core.frame.focused_index, mower.index() });
        const item = core.state.focusedItem() orelse fail("{s}step {d} has no focused item", .{ cat.prefix, step });
        if (std.mem.eql(u8, item.id, prev_id_buf[0..prev_id_len])) fail("{s}step {d} did not change the focused media id", .{ cat.prefix, step });
        prev_id_len = item.id.len;
        @memcpy(prev_id_buf[0..prev_id_len], item.id);

        if (step < WARMUP_STEPS) continue;
        const i = step - WARMUP_STEPS;
        samples_ns[i] = t1 - t0;
        samples_bytes[i] = payload.len;
        if ((mask & fb.Region.browse.bit()) != 0) res.dirty_browse += 1;
        if ((mask & fb.Region.chrome.bit()) != 0) res.dirty_chrome += 1;
        if (HAS_GRID_REGION and (mask & @field(fb.Region, "grid").bit()) != 0) res.dirty_grid += 1;
        if ((mask & hero_region.bit()) != 0) {
            const needle = std.fmt.bufPrint(&needle_buf, if (HAS_HERO_REGION) "\"hero\":{{\"item\":{{\"id\":\"{s}\"" else "\"hero\":{{\"id\":\"{s}\"", .{item.id}) catch unreachable;
            if (std.mem.find(u8, payload, needle) != null) res.dirty_hero += 1;
        }
    }

    if (res.dirty_hero != cat.steps) fail("{s}dirty_hero_steps {d} != {d}: a focus move did not deliver the new hero", .{ cat.prefix, res.dirty_hero, cat.steps });

    std.mem.sort(u64, samples_ns, {}, std.sort.asc(u64));
    std.mem.sort(u64, samples_bytes, {}, std.sort.asc(u64));
    res.tick_us_median = @as(f64, @floatFromInt(samples_ns[cat.steps / 2])) / 1000.0;
    res.tick_us_p95 = @as(f64, @floatFromInt(samples_ns[(cat.steps * 95) / 100])) / 1000.0;
    res.json_bytes_median = samples_bytes[cat.steps / 2];
    return res;
}

pub fn main(init: std.process.Init) !void {
    // Size-class free lists, like the `wasm_allocator` the shipped core uses.
    const allocator = std.heap.smp_allocator;

    var stdout_buf: [4096]u8 = undefined;
    var stdout = std.Io.File.stdout().writerStreaming(init.io, &stdout_buf);
    const out = &stdout.interface;
    defer out.flush() catch {};
    try out.print("webos-bench: abi_version={d} region_count={d} hero_region={} grid_region={} rounds={d}\n", .{ abi.ABI_VERSION, fb.REGION_COUNT, HAS_HERO_REGION, HAS_GRID_REGION, ROUNDS });
    for (CATALOGS) |cat| {
        var r = try runCatalog(allocator, cat);
        for (1..ROUNDS) |_| {
            const next = try runCatalog(allocator, cat);
            if (next.tick_us_median < r.tick_us_median) r = next;
        }
        try out.print("METRIC {s}wasm_tick_us={d:.2}\n", .{ cat.prefix, r.tick_us_median });
        try out.print("METRIC {s}wasm_tick_p95_us={d:.2}\n", .{ cat.prefix, r.tick_us_p95 });
        try out.print("METRIC {s}json_bytes_per_step={d}\n", .{ cat.prefix, r.json_bytes_median });
        try out.print("METRIC {s}dirty_browse_steps={d}\n", .{ cat.prefix, r.dirty_browse });
        try out.print("METRIC {s}dirty_grid_steps={d}\n", .{ cat.prefix, r.dirty_grid });
        try out.print("METRIC {s}dirty_hero_steps={d}\n", .{ cat.prefix, r.dirty_hero });
        try out.print("METRIC {s}dirty_chrome_steps={d}\n", .{ cat.prefix, r.dirty_chrome });
    }
    try out.print("METRIC idle_tick_us={d:.3}\n", .{try idleTickUs(allocator, null)});
    if (@hasField(abi.WasmCore, "refresh_interval")) {
        for (REFRESH_INTERVALS) |secs| {
            try out.print("METRIC idle_tick_us_accum_{d:.2}={d:.3}\n", .{ secs, try idleTickUs(allocator, secs) });
        }
    }
}
