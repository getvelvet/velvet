//! Region-partitioned JSON snapshot serializer with per-region cached bytes.
//!
//! Each region is serialized at most once per refresh into its own cached buffer and compared
//! against the previous bytes; `buildSnapshot` then copies cached bytes verbatim, so a region
//! is never serialized twice and steady-state frames allocate nothing. `AppState` stays the
//! single source of truth for copy, badges, focus, menus, settings, and QR codes.
//!
//! The poster wall (`grid`) is keyed structurally: a focus move hashes the cards' raw fields
//! and skips JSON formatting entirely when the wall itself did not change.

const std = @import("std");
const types = @import("../core/types.zig");
const state_mod = @import("../core/state.zig");
const fb = @import("frame_block.zig");
const AppState = state_mod.AppState;

/// Cards the shell mounts for one wall; `FrameBlock.grid_count` still reports the full count.
pub const GRID_CARD_LIMIT: usize = 120;
pub const SEARCH_CARD_LIMIT: usize = 60;

const EMPTY_SNAPSHOT = [4]u8{ 0, 0, 0, 0 };

pub const SnapshotTracker = struct {
    allocator: std.mem.Allocator,
    /// Last serialized JSON per region (empty until the first refresh).
    cache: [fb.REGION_COUNT]std.ArrayList(u8) = @splat(.empty),
    grid_key: ?u64 = null,
    scratch: std.ArrayList(u8) = .empty,
    out: std.ArrayList(u8) = .empty,

    pub fn init(allocator: std.mem.Allocator) SnapshotTracker {
        return .{ .allocator = allocator };
    }

    pub fn deinit(self: *SnapshotTracker) void {
        for (&self.cache) |*slot| slot.deinit(self.allocator);
        self.scratch.deinit(self.allocator);
        self.out.deinit(self.allocator);
    }

    /// Re-serialize the regions in `mask` and bump `block.region_rev[r]` for each whose bytes
    /// changed. Returns the mask of bumped regions.
    pub fn refresh(self: *SnapshotTracker, s: *const AppState, block: *fb.FrameBlock, mask: u32) u32 {
        var bumped: u32 = 0;
        inline for (0..fb.REGION_COUNT) |r_idx| {
            const region: fb.Region = @fromBackingInt(@intCast(r_idx));
            if ((mask & region.bit()) != 0 and self.refreshRegion(region, s)) {
                block.region_rev[r_idx] +%= 1;
                bumped |= region.bit();
            }
        }
        return bumped;
    }

    fn refreshRegion(self: *SnapshotTracker, comptime region: fb.Region, s: *const AppState) bool {
        var next_grid_key: u64 = 0;
        if (region == .grid) {
            next_grid_key = gridKey(s);
            if (self.grid_key) |prev| {
                if (prev == next_grid_key) return false;
            }
        }
        self.scratch.clearRetainingCapacity();
        // Out of memory keeps the previous bytes (and grid key) so the next refresh retries.
        var aw: std.Io.Writer.Allocating = .fromArrayList(self.allocator, &self.scratch);
        const written = writeRegion(region, s, &aw.writer);
        self.scratch = aw.toArrayList();
        written catch return false;
        if (region == .grid) self.grid_key = next_grid_key;
        const slot = &self.cache[@backingInt(region)];
        if (std.mem.eql(u8, slot.items, self.scratch.items)) return false;
        std.mem.swap(std.ArrayList(u8), slot, &self.scratch);
        return true;
    }

    /// Build length-prefixed JSON `{"chrome":...,"hero":...}` for all bits in `mask` by copying
    /// the cached region bytes. First 4 bytes are the little-endian `u32` payload length.
    pub fn buildSnapshot(self: *SnapshotTracker, mask: u32) [*]const u8 {
        var total: usize = 4 + 2;
        inline for (0..fb.REGION_COUNT) |r_idx| {
            const region: fb.Region = @fromBackingInt(@intCast(r_idx));
            if ((mask & region.bit()) != 0) total += @tagName(region).len + 4 + @max(self.cache[r_idx].items.len, 4);
        }
        self.out.clearRetainingCapacity();
        self.out.ensureTotalCapacity(self.allocator, total) catch return &EMPTY_SNAPSHOT;
        self.out.appendNTimesAssumeCapacity(0, 4);
        self.out.appendAssumeCapacity('{');
        var first = true;
        inline for (0..fb.REGION_COUNT) |r_idx| {
            const region: fb.Region = @fromBackingInt(@intCast(r_idx));
            if ((mask & region.bit()) != 0) {
                if (!first) self.out.appendAssumeCapacity(',');
                first = false;
                self.out.appendSliceAssumeCapacity("\"" ++ @tagName(region) ++ "\":");
                const bytes = self.cache[r_idx].items;
                self.out.appendSliceAssumeCapacity(if (bytes.len > 0) bytes else "null");
            }
        }
        self.out.appendAssumeCapacity('}');
        const payload_len: u32 = @intCast(self.out.items.len - 4);
        std.mem.writeInt(u32, self.out.items[0..4], payload_len, .little);
        return self.out.items.ptr;
    }
};

fn jstr(w: anytype, s: []const u8) !void {
    try std.json.Stringify.encodeJsonString(s, .{}, w);
}

fn jopt(w: anytype, opt: ?[]const u8) !void {
    if (opt) |s| {
        try jstr(w, s);
    } else {
        try w.writeAll("null");
    }
}

fn writeMediaItem(w: anytype, it: *const types.MediaItem) !void {
    try w.writeAll("{\"id\":");
    try jstr(w, it.id);
    try w.writeAll(",\"title\":");
    try jstr(w, it.title);
    try w.writeAll(",\"kind\":");
    try jstr(w, @tagName(it.kind));
    try w.writeAll(",\"year\":");
    if (it.year) |y| try w.print("{d}", .{y}) else try w.writeAll("null");
    try w.writeAll(",\"overview\":");
    try jstr(w, it.overview);
    try w.writeAll(",\"rating\":");
    if (it.rating) |r| try w.print("{d:.1}", .{r}) else try w.writeAll("null");
    try w.writeAll(",\"runtime_mins\":");
    if (it.runtime_mins) |m| try w.print("{d}", .{m}) else try w.writeAll("null");
    try w.writeAll(",\"certification\":");
    try jopt(w, it.certification);
    try w.writeAll(",\"director\":");
    try jopt(w, it.director);
    try w.writeAll(",\"poster\":");
    try jopt(w, it.poster_path);
    try w.writeAll(",\"landscape\":");
    try jopt(w, it.landscape_path);
    try w.writeAll(",\"backdrop\":");
    try jopt(w, it.backdrop_path);
    try w.writeAll(",\"clearlogo\":");
    try jopt(w, it.clearlogo_path);
    try w.writeAll(",\"poster_has_title\":");
    try w.writeAll(if (it.poster_has_title) "true" else "false");
    try w.writeAll(",\"print_ready\":");
    try w.writeAll(if (it.print_ready) "true" else "false");
    try w.writeAll(",\"saved\":");
    try w.writeAll(if (it.saved) "true" else "false");
    try w.writeAll(",\"genres\":[");
    for (it.genres, 0..) |g, i| {
        if (i > 0) try w.writeByte(',');
        try jstr(w, g);
    }
    try w.writeAll("],\"progress\":");
    try writeProgress(w, it.progress);
    try w.writeByte('}');
}

fn writeProgress(w: anytype, progress: ?types.WatchProgress) !void {
    const p = progress orelse return w.writeAll("null");
    try w.print("{{\"percent\":{d:.1},\"pos\":{d:.0},\"dur\":", .{ p.percent, p.position_secs });
    if (p.duration_secs) |d| try w.print("{d:.0}", .{d}) else try w.writeAll("null");
    try w.writeAll(",\"season\":");
    if (p.season) |sn| try w.print("{d}", .{sn}) else try w.writeAll("null");
    try w.writeAll(",\"episode\":");
    if (p.episode) |ep| try w.print("{d}", .{ep}) else try w.writeAll("null");
    try w.writeAll(",\"watched\":");
    try w.writeAll(if (p.watched) "true" else "false");
    try w.writeByte('}');
}

/// One field list for wall cards, shared by the JSON formatter and the structural key so the
/// two can never disagree about what makes a card "the same".
fn emitCard(sink: anytype, it: *const types.MediaItem) !void {
    try sink.text("id", it.id);
    try sink.text("title", it.title);
    try sink.optText("poster", it.poster_path);
    try sink.optText("landscape", it.landscape_path);
    try sink.optText("backdrop", it.backdrop_path);
    try sink.flag("poster_has_title", it.poster_has_title);
    try sink.progress(it.progress);
}

fn JsonCardSink(comptime W: type) type {
    return struct {
        w: W,
        first: bool = true,

        const Self = @This();

        fn key(self: *Self, comptime name: []const u8) !void {
            try self.w.writeAll((if (self.first) "{\"" else ",\"") ++ name ++ "\":");
            self.first = false;
        }
        fn text(self: *Self, comptime name: []const u8, value: []const u8) !void {
            try self.key(name);
            try jstr(self.w, value);
        }
        fn optText(self: *Self, comptime name: []const u8, value: ?[]const u8) !void {
            try self.key(name);
            try jopt(self.w, value);
        }
        fn flag(self: *Self, comptime name: []const u8, value: bool) !void {
            try self.key(name);
            try self.w.writeAll(if (value) "true" else "false");
        }
        fn progress(self: *Self, value: ?types.WatchProgress) !void {
            try self.key("progress");
            try writeProgress(self.w, value);
        }
    };
}

/// Structural key sink: mixes raw field bytes a 64-bit word at a time (FNV-1a style xor then
/// multiply, with a rotate so high bits keep moving) instead of formatting JSON. Each step
/// is a bijection of the incoming word, so any single-field change always changes the key.
const KeyCardSink = struct {
    h: u64 = 0xcbf29ce484222325,

    fn word(self: *KeyCardSink, v: u64) void {
        self.h = (std.math.rotl(u64, self.h, 27) ^ v) *% 0x100000001b3;
    }
    fn bytes(self: *KeyCardSink, b: []const u8) void {
        if (b.len >= 8) {
            var i: usize = 0;
            while (i + 8 < b.len) : (i += 8) self.word(std.mem.readInt(u64, b[i..][0..8], .little));
            // Overlapping last word covers the tail without a per-byte loop.
            self.word(std.mem.readInt(u64, b[b.len - 8 ..][0..8], .little));
        } else {
            var tail: u64 = 0;
            for (b, 0..) |c, k| tail |= @as(u64, c) << @intCast(8 * k);
            self.word(tail);
        }
        // The length frames the field so "ab","c" and "a","bc" never mix to the same key.
        self.word(b.len);
    }
    fn final(self: *const KeyCardSink) u64 {
        var x = self.h;
        x ^= x >> 32;
        x *%= 0xd6e8feb86659fd93;
        x ^= x >> 32;
        return x;
    }
    fn text(self: *KeyCardSink, comptime _: []const u8, value: []const u8) !void {
        self.bytes(value);
    }
    fn optText(self: *KeyCardSink, comptime _: []const u8, value: ?[]const u8) !void {
        if (value) |v| self.bytes(v) else self.word(std.math.maxInt(u64));
    }
    fn flag(self: *KeyCardSink, comptime _: []const u8, value: bool) !void {
        self.word(@intFromBool(value));
    }
    fn progress(self: *KeyCardSink, value: ?types.WatchProgress) !void {
        const p = value orelse return self.word(std.math.maxInt(u64));
        self.word(@as(u64, @bitCast(p.position_secs)));
        self.word(if (p.duration_secs) |d| @as(u64, @bitCast(d)) else std.math.maxInt(u64));
        self.word(@as(u32, @bitCast(p.percent)));
        self.word((@as(u64, p.season orelse 0xffff) << 16) | (p.episode orelse 0xffff));
        self.word(@intFromBool(p.watched));
    }
};

fn writeCard(w: anytype, it: *const types.MediaItem) !void {
    var sink = JsonCardSink(@TypeOf(w)){ .w = w };
    try emitCard(&sink, it);
    try w.writeByte('}');
}

fn gridKey(s: *const AppState) u64 {
    var sink = KeyCardSink{};
    if (!s.section.isBrowsable()) return sink.final();
    const rail = s.activeRail();
    sink.word(1 + @as(u64, @intFromBool(s.usesLandscapeRail(rail))));
    if (rail) |r| {
        const limit = @min(r.items.len, GRID_CARD_LIMIT);
        sink.word(limit);
        for (r.items[0..limit]) |*it| emitCard(&sink, it) catch unreachable;
    }
    return sink.final();
}

fn writeRegion(region: fb.Region, s: *const AppState, w: anytype) !void {
    switch (region) {
        .chrome => try writeChrome(s, w),
        .browse => try writeBrowse(s, w),
        .detail => try writeDetail(s, w),
        .series => try writeSeries(s, w),
        .picker => try writePicker(s, w),
        .overlays => try writeOverlays(s, w),
        .playback => try writePlayback(s, w),
        .settings => try writeSettings(s, w),
        .search => try writeSearch(s, w),
        .wall => try writeWall(s, w),
        .hero => try writeHero(s, w),
        .grid => try writeGrid(s, w),
    }
}

fn writeChrome(s: *const AppState, w: anytype) !void {
    const sections = types.Section.drawerSections(s.wrestling_enabled);
    var clock_buf: [16]u8 = undefined;
    const clock_str = s.clock.formatNow(&clock_buf);
    try w.writeAll("{\"section_label\":");
    try jstr(w, s.section.label());
    try w.writeAll(",\"clock\":");
    try jstr(w, clock_str);
    try w.writeAll(",\"drawer_open\":");
    try w.writeAll(if (s.drawer.open) "true" else "false");
    try w.writeAll(",\"drawer_idx\":");
    try w.print("{d}", .{s.drawer_idx});
    try w.writeAll(",\"wrestling_enabled\":");
    try w.writeAll(if (s.wrestling_enabled) "true" else "false");
    try w.writeAll(",\"backdrop\":");
    const curr_bd = s.curr_backdrop_key_buf[0..s.curr_backdrop_key_len];
    try jopt(w, if (curr_bd.len > 0) curr_bd else null);
    try w.writeAll(",\"drawer_items\":[");
    for (sections, 0..) |sec, i| {
        if (i > 0) try w.writeByte(',');
        try w.print("{{\"id\":{d},\"label\":", .{@backingInt(sec)});
        try jstr(w, sec.label());
        try w.writeAll(",\"active\":");
        try w.writeAll(if (sec == s.section) "true" else "false");
        try w.writeByte('}');
    }
    try w.writeAll("]}");
}

fn writeBrowse(s: *const AppState, w: anytype) !void {
    try w.writeAll("{\"initial_loaded\":");
    try w.writeAll(if (s.initial_home_loaded) "true" else "false");
    try w.writeAll(",\"loading\":");
    try w.writeAll(if (s.feed_loading) "true" else "false");
    try w.writeAll(",\"failed\":");
    try w.writeAll(if (s.feed_failed) "true" else "false");
    try w.writeAll(",\"landscape\":");
    try w.writeAll(if (s.isLandscapeMode()) "true" else "false");
    try w.writeAll(",\"cols\":");
    try w.print("{d}", .{s.gridColumns()});
    try w.writeAll(",\"tab\":");
    try w.print("{d}", .{s.activeTopTabIndex()});
    try w.writeAll(",\"tabs\":[");
    for (0..s.topTabCount()) |i| {
        if (i > 0) try w.writeByte(',');
        try w.print("{{\"id\":{d},\"label\":", .{i});
        try jstr(w, s.topTabLabelAt(i));
        try w.writeByte('}');
    }
    try w.writeAll("],\"strip_idx\":");
    const strip_idx: usize = switch (s.tab) {
        .genres => s.genre_idx,
        .lists => s.list_idx,
        .trending => s.trending_strip_idx,
        .popular => s.popular_strip_idx,
        else => 0,
    };
    try w.print("{d},\"strip\":[", .{strip_idx});
    const cat_count = s.categoryCount(s.tab);
    for (0..cat_count) |i| {
        if (i > 0) try w.writeByte(',');
        if (s.categoryAt(s.tab, i)) |cat| {
            try w.writeAll("{\"id\":");
            try jstr(w, cat.id);
            try w.writeAll(",\"label\":");
            try jstr(w, cat.label);
            try w.writeByte('}');
        } else {
            try w.writeAll("{\"id\":\"\",\"label\":\"\"}");
        }
    }
    try w.writeAll("]}");
}

/// Focused title for the browse hero plus its WallClock "Ends at" string. Null outside
/// browsable sections, where the hero is not on screen.
fn writeHero(s: *const AppState, w: anytype) !void {
    if (!s.section.isBrowsable()) return w.writeAll("null");
    const hero = s.focusedItem();
    try w.writeAll("{\"item\":");
    if (hero) |it| try writeMediaItem(w, it) else try w.writeAll("null");
    try w.writeAll(",\"ends_at\":");
    var eb: [24]u8 = undefined;
    const ends: []const u8 = if (hero) |it| (if (it.runtime_mins) |mins| s.clock.formatEndsAt12(mins, &eb) else "") else "";
    try jopt(w, if (ends.len > 0) ends else null);
    try w.writeByte('}');
}

/// Slim cards for the poster wall. Null outside browsable sections so Search results (which
/// share `gridItem`) never rebuild the hidden wall.
fn writeGrid(s: *const AppState, w: anytype) !void {
    if (!s.section.isBrowsable()) return w.writeAll("null");
    const rail = s.activeRail();
    try w.writeAll("{\"landscape\":");
    try w.writeAll(if (s.usesLandscapeRail(rail)) "true" else "false");
    try w.writeAll(",\"items\":[");
    if (rail) |r| {
        const limit = @min(r.items.len, GRID_CARD_LIMIT);
        for (r.items[0..limit], 0..) |*it, i| {
            if (i > 0) try w.writeByte(',');
            try writeCard(w, it);
        }
    }
    try w.writeAll("]}");
}

fn writeDetail(s: *const AppState, w: anytype) !void {
    if (s.screen_mode != .detail) {
        try w.writeAll("null");
        return;
    }
    try w.writeAll("{\"item\":");
    if (s.detail_item) |*it| {
        try writeMediaItem(w, it);
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"action_idx\":");
    try w.print("{d},\"actions\":[", .{s.detail_action_idx});
    var act_buf: [7]types.DetailAction = undefined;
    const actions = s.detailActions(&act_buf);
    for (actions, 0..) |act, i| {
        if (i > 0) try w.writeByte(',');
        try w.writeAll("{\"id\":");
        try jstr(w, @tagName(act));
        try w.writeAll(",\"label\":");
        try jstr(w, detailActionLabel(s, act));
        try w.writeByte('}');
    }
    try w.writeAll("],\"conn_idx\":");
    try w.print("{d},\"connections\":[", .{s.detail_conn_idx});
    for (0..s.detail_conn_count) |i| {
        if (i > 0) try w.writeByte(',');
        const c = &s.detail_conns[i];
        try w.writeAll("{\"role\":");
        try jstr(w, c.role.caption());
        try w.writeAll(",\"name\":");
        try jstr(w, c.name());
        try w.writeByte('}');
    }
    try w.writeAll("]}");
}

fn detailActionLabel(s: *const AppState, act: types.DetailAction) []const u8 {
    return switch (act) {
        .play => if (s.detail_item) |it| (if (it.progress) |p| (if (p.isResumable()) "Resume" else "Play") else "Play") else "Play",
        .play_from_beginning => "Start Fresh",
        .choose_source => "Sources",
        .episodes => "Episodes",
        .trailer_audio => if (s.trailer_muted) "Unmute Trailer" else "Mute Trailer",
        .mark_watched => if (s.detail_item) |it| (if (it.progress) |p| (if (p.watched) "Mark Unwatched" else "Mark Watched") else "Mark Watched") else "Mark Watched",
        .toggle_saved => if (s.detail_item) |it| (if (it.saved) "Saved" else "Save") else "Save",
        .remove_history => "Remove from History",
    };
}

fn writeSeries(s: *const AppState, w: anytype) !void {
    if (s.screen_mode != .series_detail and !s.episode_tray.open) {
        try w.writeAll("null");
        return;
    }
    try w.writeAll("{\"loading\":");
    try w.writeAll(if (s.series.loading) "true" else "false");
    try w.writeAll(",\"failed\":");
    try w.writeAll(if (s.series.load_failed) "true" else "false");
    try w.writeAll(",\"season_idx\":");
    try w.print("{d},\"episode_idx\":{d},\"item\":", .{ s.season_idx, s.episode_idx });
    if (s.series.item) |*it| {
        try writeMediaItem(w, it);
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"seasons\":[");
    for (s.series.seasons, 0..) |sn, i| {
        if (i > 0) try w.writeByte(',');
        try w.print("{{\"number\":{d},\"name\":", .{sn.season_number});
        try jstr(w, sn.name);
        try w.print(",\"episode_count\":{d}}}", .{sn.episode_count});
    }
    try w.writeAll("],\"episodes\":[");
    for (s.series.episodes, 0..) |ep, i| {
        if (i > 0) try w.writeByte(',');
        try w.print("{{\"season\":{d},\"episode\":{d},\"title\":", .{ ep.season, ep.episode });
        try jstr(w, ep.title);
        try w.writeAll(",\"overview\":");
        try jstr(w, ep.overview);
        try w.writeAll(",\"still\":");
        try jopt(w, ep.still_path);
        try w.writeAll(",\"runtime_mins\":");
        if (ep.runtime_mins) |m| try w.print("{d}", .{m}) else try w.writeAll("null");
        try w.writeAll(",\"watched\":");
        try w.writeAll(if (ep.isWatched()) "true" else "false");
        try w.writeAll(",\"percent\":");
        if (ep.progress) |p| try w.print("{d:.1}", .{p.percent}) else try w.writeAll("0");
        try w.writeByte('}');
    }
    try w.writeAll("]}");
}

fn writePicker(s: *const AppState, w: anytype) !void {
    if (!s.source_picker.open) {
        try w.writeAll("null");
        return;
    }
    try w.writeAll("{\"loading\":");
    try w.writeAll(if (s.source_picker.loading) "true" else "false");
    try w.writeAll(",\"failed\":");
    try w.writeAll(if (s.source_picker.load_failed) "true" else "false");
    try w.writeAll(",\"selected_idx\":");
    try w.print("{d},\"title\":", .{s.source_picker.selected_idx});
    try jstr(w, s.source_picker.title_buf[0..s.source_picker.title_len]);
    try w.writeAll(",\"subtitle\":");
    try jstr(w, s.source_picker.subtitle_buf[0..s.source_picker.subtitle_len]);
    try w.writeAll(",\"candidates\":[");
    if (s.source_picker.response) |*resp| {
        for (resp.candidates, 0..) |*c, i| {
            if (i > 0) try w.writeByte(',');
            var sz_buf: [24]u8 = undefined;
            const sz_str = if (c.size_bytes > 0) @import("../core/clock.zig").formatFileSize(c.size_bytes, &sz_buf) else "";
            try w.writeAll("{\"id\":");
            try jstr(w, c.id);
            try w.writeAll(",\"title\":");
            try jstr(w, c.raw_title);
            try w.writeAll(",\"res\":");
            try w.print("{d}", .{c.parsed.resolution});
            try w.writeAll(",\"codec\":");
            try jstr(w, c.parsed.codec);
            try w.writeAll(",\"hdr\":");
            try jstr(w, c.parsed.hdr);
            try w.writeAll(",\"audio\":");
            try jstr(w, c.parsed.audio);
            try w.writeAll(",\"channels\":");
            try jstr(w, c.parsed.channels);
            try w.writeAll(",\"is_remux\":");
            try w.writeAll(if (c.parsed.is_remux) "true" else "false");
            try w.writeAll(",\"size\":");
            try jstr(w, sz_str);
            try w.writeAll(",\"cached\":");
            try w.writeAll(if (c.cached) "true" else "false");
            try w.writeAll(",\"provider\":");
            try jstr(w, c.debrid_provider orelse c.provider);
            try w.writeAll(",\"optical_badge\":");
            try jstr(w, c.optical_badge.label());
            try w.writeAll(",\"print\":");
            try jopt(w, c.print);
            try w.writeAll(",\"provenance\":");
            try jopt(w, c.provenance);
            try w.writeAll(",\"veto_line\":");
            try jopt(w, c.veto_line);
            try w.writeAll(",\"score\":");
            try w.print("{d}", .{c.score});
            try w.writeByte('}');
        }
    }
    try w.writeAll("]}");
}

fn writeOverlays(s: *const AppState, w: anytype) !void {
    try w.writeAll("{\"pairing\":");
    if (s.pairing.open) {
        try w.writeAll("{\"loading\":");
        try w.writeAll(if (s.pairing.loading) "true" else "false");
        try w.writeAll(",\"action_idx\":");
        try w.print("{d}", .{s.pairing.action_idx});
        if (s.pairing.info) |*info| {
            try w.writeAll(",\"pair_code\":");
            try jstr(w, info.pair_code);
            try w.writeAll(",\"url\":");
            try jstr(w, info.remote_url);
        }
        try w.writeByte('}');
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"resume\":");
    if (s.resume_prompt.open) {
        try w.writeAll("{\"title\":");
        try jstr(w, s.resume_prompt.title());
        try w.writeAll(",\"subtitle\":");
        try jstr(w, s.resume_prompt.subtitle());
        try w.writeAll(",\"choice\":");
        try w.print("{d},\"pos\":{d:.0},\"percent\":{d:.1}}}", .{
            @backingInt(s.resume_prompt.choice),
            s.resume_prompt.position_secs,
            s.resume_prompt.percent,
        });
    } else {
        try w.writeAll("null");
    }
    try w.writeByte('}');
}

fn writePlayback(s: *const AppState, w: anytype) !void {
    if (!s.playback.active and !s.post_episode.active) {
        try w.writeAll("null");
        return;
    }
    var rem_mins: u16 = 0;
    if (s.playback.dur_secs > s.playback.pos_secs) {
        rem_mins = @intFromFloat(@ceil((s.playback.dur_secs - s.playback.pos_secs) / 60.0));
    }
    var ends_buf: [24]u8 = undefined;
    const ends_str = if (rem_mins > 0) s.clock.formatEndsAt12(rem_mins, &ends_buf) else "";

    try w.writeAll("{\"title\":");
    try jstr(w, s.playback.title());
    try w.writeAll(",\"badge\":");
    try jstr(w, s.playback.badge());
    try w.writeAll(",\"ends_at\":");
    try jopt(w, if (ends_str.len > 0) ends_str else null);
    try w.writeAll(",\"audio_label\":");
    try jstr(w, s.playback.audioLabel());
    try w.writeAll(",\"subtitle_label\":");
    try jstr(w, s.playback.subtitleLabel());
    try w.writeAll(",\"rail_open\":");
    try w.writeAll(if (s.playback_rail.open) "true" else "false");
    try w.writeAll(",\"rail_tab\":");
    try w.print("{d},\"rail_idx\":{d}", .{ @backingInt(s.playback_rail.tab), s.playback_rail.selected_idx });
    try w.writeAll(",\"sub_style\":");
    try jstr(w, s.subtitle_style.wire());
    try w.writeAll(",\"sub_size\":");
    try jstr(w, s.subtitle_size.wire());
    try w.writeAll(",\"sub_color\":");
    try jstr(w, s.subtitle_color.wire());
    try w.writeAll(",\"sub_tracks\":[");
    for (s.playback.subtitle_tracks, 0..) |t, i| {
        if (i > 0) try w.writeByte(',');
        try w.writeAll("{\"id\":");
        try jstr(w, t.id);
        try w.writeAll(",\"label\":");
        try jstr(w, t.label);
        try w.writeAll(",\"detail\":");
        try jstr(w, t.detail);
        try w.writeAll(",\"selected\":");
        try w.writeAll(if (t.selected) "true" else "false");
        try w.writeAll(",\"external\":");
        try w.writeAll(if (t.external) "true" else "false");
        try w.writeByte('}');
    }
    try w.writeAll("],\"audio_tracks\":[");
    for (s.playback.audio_tracks, 0..) |t, i| {
        if (i > 0) try w.writeByte(',');
        try w.writeAll("{\"id\":");
        try jstr(w, t.id);
        try w.writeAll(",\"label\":");
        try jstr(w, t.label);
        try w.writeAll(",\"detail\":");
        try jstr(w, t.detail);
        try w.writeAll(",\"selected\":");
        try w.writeAll(if (t.selected) "true" else "false");
        try w.writeByte('}');
    }
    try w.writeAll("],\"skip_kind\":");
    if (s.seg_pill_kind) |k| try jstr(w, @tagName(k)) else try w.writeAll("null");
    try w.writeAll(",\"up_next\":");
    if (s.up_next_tween.open or s.post_episode.active) {
        try w.writeAll("{\"season\":");
        try w.print("{d},\"episode\":{d},\"countdown\":{d:.0}}}", .{
            s.up_next_episode_season,
            s.up_next_episode_number,
            @ceil(s.up_next_countdown_secs),
        });
    } else {
        try w.writeAll("null");
    }
    try w.writeByte('}');
}

fn writeSettings(s: *const AppState, w: anytype) !void {
    if (s.section != .settings) {
        try w.writeAll("null");
        return;
    }
    try w.print("{{\"tab\":{d},\"row_idx\":{d},\"tabs\":[", .{ @backingInt(s.settings_tab), s.settings_idx });
    for (0..types.SettingsTab.count) |i| {
        if (i > 0) try w.writeByte(',');
        const tab: types.SettingsTab = @fromBackingInt(@intCast(i));
        try w.print("{{\"id\":{d},\"label\":", .{i});
        try jstr(w, tab.label());
        try w.writeByte('}');
    }
    try w.writeAll("],\"rows\":[");
    var row_buf: [state_mod.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    const rows = s.settingsRows(&row_buf);
    for (rows, 0..) |row, i| {
        if (i > 0) try w.writeByte(',');
        try w.writeAll("{\"id\":");
        try jstr(w, @tagName(row));
        try w.writeAll(",\"label\":");
        try jstr(w, settingsRowLabel(row));
        try w.writeAll(",\"group\":");
        try jopt(w, row.groupHeader());
        try w.writeAll(",\"value\":");
        try jstr(w, settingsRowValue(s, row));
        try w.writeByte('}');
    }
    // Brain release status for the About inspector; `latest` is non-null only when the Brain
    // reports a newer release (same rule as the Clay About row).
    try w.writeAll("],\"brain_update\":{\"current\":");
    try jopt(w, if (s.brain_update.current().len > 0) s.brain_update.current() else null);
    try w.writeAll(",\"latest\":");
    try jopt(w, s.brain_update.notice());
    try w.writeAll("}}");
}

fn settingsRowLabel(row: types.SettingsRowId) []const u8 {
    return switch (row) {
        .audio_output => "Audio Output",
        .volume_leveling => "Volume Leveling",
        .audio_lang => "Audio Language",
        .nav_sound => "Interface Sound",
        .seek_step => "Seek Step",
        .auto_play_next => "Auto-Play Next",
        .skip_segments => "Skip Intros & Recaps",
        .chapters => "Chapters",
        .match_frame_rate => "Match Frame Rate",
        .instant_trailer => "Browse Trailers",
        .trailer_sound => "Trailer Sound",
        .reduced_motion => "Reduced Motion",
        .lights_out => "Lights Out",
        .sub_default => "Subtitles",
        .sub_lang => "Subtitle Language",
        .sub_style => "Caption Style",
        .sub_opacity => "Backdrop Opacity",
        .sub_color => "Text Color",
        .sub_size => "Text Size",
        .sub_position => "Position",
        .sub_translate_foreign => "Foreign Parts",
        .sub_stream_styling => "Stream Styling",
        .sub_speaker_sfx => "Speaker & SFX Styling",
        .phone_pairing => "Phone Remote Pairing",
        .brain_address => "Velvet Brain",
        .reconnect_brain => "Reconnect to Brain",
        .default_felt => "Default Felt",
        .adaptive_color => "Adaptive Color",
        .wrestling_section => "Pro Wrestling",
        .device_codecs => "Hardware Capabilities",
        .clear_cache => "Clear Artwork Cache",
        .refresh_library => "Refresh Library",
        .reset_settings => "Reset Settings",
        .about_velvet => "About Velvet",
    };
}

fn settingsRowValue(s: *const AppState, row: types.SettingsRowId) []const u8 {
    return switch (row) {
        .audio_output => s.audio_output.label(),
        .volume_leveling => if (s.volume_leveling_enabled) "On" else "Off",
        .audio_lang => s.audio_lang.label(),
        .nav_sound => s.nav_sound.label(),
        .seek_step => s.seek_step.label(),
        .auto_play_next => if (s.auto_play_next_enabled) "On" else "Off",
        .skip_segments => s.skip_segments_mode.label(),
        .chapters => if (s.chapters_enabled) "On" else "Off",
        .match_frame_rate => if (s.match_frame_rate) "On" else "Off",
        .instant_trailer => if (s.instant_trailer_enabled) "On" else "Off",
        .trailer_sound => if (s.trailer_sound_enabled) "On" else "Off",
        .reduced_motion => if (s.reduced_motion) "On" else "Off",
        .lights_out => s.lights_out_lens_buf[0..s.lights_out_lens_len],
        .sub_style => s.subtitle_style.label(),
        .sub_color => s.subtitle_color.label(),
        .sub_size => s.subtitle_size.label(),
        .default_felt => s.default_felt_dye.label(),
        .adaptive_color => if (s.adaptive_color) "On" else "Off",
        .wrestling_section => if (s.wrestling_enabled) "On" else "Off",
        .about_velvet => if (s.brain_update.notice() != null) "Update available" else "",
        else => "",
    };
}

fn writeSearch(s: *const AppState, w: anytype) !void {
    if (s.section != .search) {
        try w.writeAll("null");
        return;
    }
    try w.writeAll("{\"query\":");
    try jstr(w, s.search_query_buf[0..s.search_query_len]);
    try w.print(",\"key_idx\":{d},\"filter\":{d},\"results\":[", .{ s.search_key_idx, @backingInt(s.search_filter) });
    if (s.activeRail()) |rail| {
        var n: usize = 0;
        for (rail.items) |*it| {
            if (!s.search_filter.matches(it.kind)) continue;
            if (n == SEARCH_CARD_LIMIT) break;
            if (n > 0) try w.writeByte(',');
            try writeCard(w, it);
            n += 1;
        }
    }
    try w.writeAll("]}");
}

fn writeWall(s: *const AppState, w: anytype) !void {
    if (s.screen_mode != .connection_wall) {
        try w.writeAll("null");
        return;
    }
    try w.writeAll("{\"title\":");
    try jstr(w, s.wall.origin_title.get());
    try w.print(",\"focus_idx\":{d},\"items\":[", .{s.wall.focus_idx});
    for (s.wall.items(), 0..) |*it, i| {
        if (i > 0) try w.writeByte(',');
        try writeCard(w, it);
    }
    try w.writeAll("]}");
}
