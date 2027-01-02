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
const dye = @import("../core/dye.zig");
const qr = @import("../core/qr.zig");
const clock = @import("../core/clock.zig");
const library_filter = @import("../core/library_filter.zig");
const clips = @import("../core/clips.zig");
const state_mod = @import("../core/state.zig");
const fb = @import("frame_block.zig");
const AppState = state_mod.AppState;

pub const SEARCH_CARD_LIMIT: usize = 120;

/// 4-byte aligned zero-length header returned on OOM so JS `Uint32Array` reads stay valid.
pub const EMPTY_HEADER: [4]u8 align(4) = .{ 0, 0, 0, 0 };

pub const SnapshotTracker = struct {
    allocator: std.mem.Allocator,
    /// Last serialized JSON per region (empty until the first refresh).
    cache: [fb.REGION_COUNT]std.ArrayList(u8) = @splat(.empty),
    grid_key: ?u64 = null,
    scratch: std.ArrayList(u8) = .empty,
    out: std.array_list.Aligned(u8, .@"4") = .empty,

    pub fn init(allocator: std.mem.Allocator) SnapshotTracker {
        return .{ .allocator = allocator };
    }

    pub fn deinit(self: *SnapshotTracker) void {
        for (&self.cache) |*slot| slot.deinit(self.allocator);
        self.scratch.deinit(self.allocator);
        self.out.deinit(self.allocator);
    }

    /// A failed allocation during refresh normally keeps the previous bytes.
    /// At a viewer boundary, only an empty region is safe to reuse.
    pub fn invalidateViewer(self: *SnapshotTracker, block: *fb.FrameBlock) void {
        self.grid_key = null;
        for (&self.cache, &block.region_rev) |*slot, *rev| {
            slot.clearRetainingCapacity();
            rev.* +%= 1;
        }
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
        self.out.ensureTotalCapacity(self.allocator, total) catch return &EMPTY_HEADER;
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

fn jbool(w: anytype, v: bool) !void {
    try w.writeAll(if (v) "true" else "false");
}

fn writeQrPayload(w: anytype, url: []const u8) !void {
    if (url.len == 0) {
        try w.writeAll("null");
        return;
    }
    const mat = qr.encode(url) orelse {
        try w.writeAll("null");
        return;
    };
    const sz: usize = mat.size;
    try w.print("{{\"size\":{d},\"bits\":\"", .{sz});
    const hex = "0123456789abcdef";
    var nibble: u8 = 0;
    var bit_pos: u3 = 0;
    for (0..sz) |y| {
        for (0..sz) |x| {
            if (mat.get(x, y)) nibble |= (@as(u8, 1) << (3 - bit_pos));
            if (bit_pos == 3) {
                try w.writeByte(hex[nibble]);
                nibble = 0;
                bit_pos = 0;
            } else {
                bit_pos += 1;
            }
        }
    }
    if (bit_pos != 0) try w.writeByte(hex[nibble]);
    try w.writeAll("\"}");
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
    try jbool(w, it.poster_has_title);
    try w.writeAll(",\"print_ready\":");
    try jbool(w, it.print_ready);
    try w.writeAll(",\"saved\":");
    try jbool(w, it.saved);
    try w.writeAll(",\"watched\":");
    try jbool(w, it.watched);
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
    try jbool(w, p.watched);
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
    try sink.flag("watched", it.watched);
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
        sink.word(r.items.len);
        for (r.items) |*it| emitCard(&sink, it) catch unreachable;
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
        .collection => try writeCollection(s, w),
    }
}

fn brainName(s: *const AppState) []const u8 {
    if (s.pairing.info) |*p| {
        if (p.brain_name.len > 0) return p.brain_name;
    }
    if (s.home) |*h| {
        if (h.brain_name.len > 0) return h.brain_name;
    }
    return "Velvet Brain";
}

fn brainStatusLabel(s: *const AppState) []const u8 {
    if (s.runtime.brain_status_known) {
        if (s.runtime.brain_reachable and s.runtime.brain_socket_open) return "Connected";
        if (s.runtime.brain_reachable) return "Catalog only";
        if (s.home != null) return "Cached offline";
        return "Disconnected";
    }
    return if (s.home != null) "Ready" else "Connecting…";
}

fn writeChrome(s: *const AppState, w: anytype) !void {
    const sections = s.drawerSections();
    var clock_buf: [16]u8 = undefined;
    const clock_str = s.clock.formatNow(&clock_buf);
    try w.writeAll("{\"section_label\":");
    try jstr(w, s.section.label());
    try w.print(",\"landing_section\":{d}", .{@backingInt(s.landing_section)});
    try w.writeAll(",\"brain_name\":");
    try jstr(w, brainName(s));
    try w.writeAll(",\"clock\":");
    try jstr(w, clock_str);
    if (s.household.savedToast()) |message| {
        try w.writeAll(",\"saved_toast\":");
        try jstr(w, message);
    }
    try w.writeAll(",\"drawer_open\":");
    try jbool(w, s.drawer.open);
    try w.writeAll(",\"drawer_idx\":");
    try w.print("{d}", .{s.drawer_idx});
    try w.writeAll(",\"wrestling_enabled\":");
    try jbool(w, s.wrestling_enabled);
    try w.writeAll(",\"backdrop\":");
    const curr_bd = s.curr_backdrop_key_buf[0..s.curr_backdrop_key_len];
    try jopt(w, if (curr_bd.len > 0) curr_bd else null);
    try w.writeAll(",\"trail_back\":");
    try jopt(w, s.trailBackLabel());
    try w.writeAll(",\"drawer_items\":[");
    for (sections, 0..) |sec, i| {
        if (i > 0) try w.writeByte(',');
        try w.print("{{\"id\":{d},\"label\":", .{@backingInt(sec)});
        try jstr(w, if (sec == .saved and s.household.hasNewlyReady()) "Saved •" else sec.label());
        try w.writeAll(",\"active\":");
        try jbool(w, sec == s.section);
        try w.writeByte('}');
    }
    if (s.household.available()) {
        var buf: [192]u8 = undefined;
        try w.print(",{{\"id\":{d},\"profile\":true,\"label\":", .{types.Section.DRAWER_PROFILE_ID});
        try jstr(w, std.fmt.bufPrint(&buf, "Watching · {s}", .{s.household.activeName()}) catch "Profiles");
        try w.writeAll(",\"active\":false}");
    }
    try w.writeAll("]}");
}

fn writeBrowse(s: *const AppState, w: anytype) !void {
    try w.writeAll("{\"initial_loaded\":");
    try jbool(w, s.initial_home_loaded);
    try w.writeAll(",\"guest\":");
    try jbool(w, s.household.guest());
    try w.writeAll(",\"blur_unwatched\":");
    try jbool(w, s.blur_unwatched_episodes);
    try w.writeAll(",\"loading\":");
    try jbool(w, s.feed_loading or (s.libraryScope() != null and s.browseWaiting()));
    try w.writeAll(",\"failed\":");
    try jbool(w, s.feed_failed);
    try w.writeAll(",\"landscape\":");
    try jbool(w, s.isLandscapeMode());
    try w.writeAll(",\"cols\":");
    try w.print("{d}", .{s.gridColumns()});
    try w.writeAll(",\"poster_size\":");
    try jstr(w, s.poster_size.wire());
    try w.writeAll(",\"tab\":");
    try w.print("{d}", .{s.activeTopTabIndex()});
    try w.writeAll(",\"tonight_lens\":");
    try jstr(w, @tagName(s.tonightLens()));
    try w.writeAll(",\"lights_out_empty\":");
    try jstr(w, s.lightsOutEmptyLabel());
    try w.writeAll(",\"tabs\":[");
    for (0..s.topTabCount()) |i| {
        if (i > 0) try w.writeByte(',');
        try w.print("{{\"id\":{d},\"label\":", .{i});
        try jstr(w, s.topTabLabelAt(i));
        try w.writeByte('}');
    }
    try w.writeAll("],\"library_sort\":");
    try jopt(w, if (s.hasLibrarySortControl()) s.librarySortWire() else null);
    try w.writeAll(",\"library_sort_label\":");
    try jopt(w, if (s.hasLibrarySortControl()) s.librarySortLabel() else null);
    try w.writeAll(",\"library_sort_focused\":");
    try jbool(w, s.hasLibrarySortControl() and s.library_sort_focused and s.focus_zone == .top_tabs and !s.drawerOpen());
    try w.writeAll(",\"library_filter\":");
    if (s.hasLibrarySortControl()) {
        var label_buf: [32]u8 = undefined;
        try w.writeAll("{\"label\":");
        try jstr(w, s.library_filter.pillLabel(&label_buf));
        try w.writeAll(",\"active\":");
        try jbool(w, s.library_filter.active());
        try w.writeAll(",\"focused\":");
        try jbool(w, s.library_filter_focused and s.focus_zone == .top_tabs and !s.drawerOpen());
        try w.writeByte('}');
    } else try w.writeAll("null");
    try w.writeAll(",\"library_no_match\":");
    if (s.libraryFilteredEmpty()) {
        try w.writeAll("{\"title\":");
        try jstr(w, s.libraryEmptyHeadline());
        try w.writeAll(",\"body\":");
        try jstr(w, s.libraryEmptySub());
        try w.writeByte('}');
    } else try w.writeAll("null");
    try w.writeAll(",\"strip_idx\":");
    const strip_idx = s.categoryIndex(s.tab);
    try w.print("{d},\"strip\":[", .{strip_idx});
    const cat_count = s.categoryCount(s.tab);
    for (0..cat_count) |i| {
        if (i > 0) try w.writeByte(',');
        if (s.categoryAt(s.tab, i)) |cat| {
            try w.writeAll("{\"id\":");
            try jstr(w, cat.id);
            try w.writeAll(",\"label\":");
            try jstr(w, s.categoryLabel(cat));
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
    const ends: []const u8 = if (hero) |it| blk: {
        if (it.isEpisodic()) break :blk "";
        const mins: ?u16 = if (it.progress) |p|
            (if (p.isResumable()) it.remainingMins() else it.runtime_mins)
        else
            it.runtime_mins;
        break :blk if (mins) |m| (if (m > 0) s.clock.formatEndsAt12(m, &eb) else "") else "";
    } else "";
    try jopt(w, if (ends.len > 0) ends else null);
    try w.writeAll(",\"up_next_label\":");
    var tag_buf: [32]u8 = undefined;
    var un_buf: [40]u8 = undefined;
    const un_str: ?[]const u8 = if (hero) |it| (if (it.up_next) |un|
        std.fmt.bufPrint(&un_buf, "Up Next · {s}", .{types.episodeTag(&tag_buf, un.season, un.episode)}) catch null
    else
        null) else null;
    try jopt(w, un_str);
    try w.writeAll(",\"ok_label\":");
    try jopt(w, if (hero) |it| AppState.browseOkLabel(it, s.isContinueWatchingTab()) else null);
    try w.writeAll(",\"has_details\":");
    try jbool(w, if (hero) |it| !clips.isCollection(it.id) else false);
    try w.writeByte('}');
}

/// `items[i]` is clip `first + i`, which is its pointer index.
fn writeClips(w: anytype, list: []const clips.Clip, first: usize, brief: bool) !void {
    try w.writeByte('[');
    for (list, first..) |*clip, i| {
        if (i > first) try w.writeByte(',');
        var buf: [96]u8 = undefined;
        try w.print("{{\"index\":{d},\"title\":", .{i});
        try jstr(w, clip.title);
        try w.writeAll(",\"meta\":");
        try jstr(w, if (brief) clip.metaLine(&buf, .brief) else clip.metaLine(&buf, .full));
        try w.writeAll(",\"still\":");
        try jopt(w, clip.still_path);
        try w.writeAll(",\"watched\":");
        try jbool(w, clip.isWatched());
        try w.writeAll(",\"resume\":");
        try jbool(w, clip.hasResume());
        try w.print(",\"percent\":{d:.1}}}", .{(clip.startedFraction() orelse 0) * 100});
    }
    try w.writeByte(']');
}

fn writeCollection(s: *const AppState, w: anytype) !void {
    if (s.screen_mode != .collection) return w.writeAll("null");
    const c = &s.collection;
    try w.writeAll("{\"title\":");
    try jstr(w, c.title());
    try w.writeAll(",\"status\":");
    try jopt(w, c.status());
    try w.writeAll(",\"can_retry\":");
    try jbool(w, c.load_failed and c.folder.clips.len == 0);
    try w.writeAll(",\"sort_label\":");
    try jopt(w, if (c.sortable()) c.order.label() else null);
    try w.writeAll(",\"items\":");
    try writeClips(w, c.folder.clips, 0, false);
    try w.writeByte('}');
}

/// Slim cards for the poster wall. Null outside browsable sections so Search results (which
/// share `gridItem`) never rebuild the hidden wall.
fn writeGrid(s: *const AppState, w: anytype) !void {
    if (!s.section.isBrowsable()) return w.writeAll("null");
    const rail = s.activeRail();
    try w.writeAll("{\"landscape\":");
    try jbool(w, s.usesLandscapeRail(rail));
    try w.writeAll(",\"items\":[");
    if (rail) |r| {
        for (r.items, 0..) |*it, i| {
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
        try w.writeAll(",\"radar_summary\":");
        try jopt(w, s.radarSummary(it));
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"stage_art\":");
    if (s.detail_item) |*it| {
        const key = it.stageArtKey();
        try jopt(w, if (key.len > 0) key else null);
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"history_state\":");
    try jstr(w, @tagName(s.detail_history_state));
    try w.writeAll(",\"history_removed_rows\":");
    try w.print("{d}", .{s.detail_history_removed_rows});
    try w.writeAll(",\"history_error\":");
    if (s.detail_history_error) |e| try jstr(w, @tagName(e)) else try w.writeAll("null");
    try w.writeAll(",\"trailer_active\":");
    try jbool(w, s.trailer_active);
    try w.writeAll(",\"trailer_muted\":");
    try jbool(w, s.trailer_muted);
    try w.writeAll(",\"trail_back\":");
    try jopt(w, s.trailBackLabel());
    try w.writeAll(",\"action_idx\":");
    try w.print("{d},\"actions\":[", .{s.detail_action_idx});
    var act_buf: types.DetailActions = undefined;
    const actions = s.detailActions(&act_buf);
    for (actions, 0..) |act, i| {
        if (i > 0) try w.writeByte(',');
        var lbl_buf: [48]u8 = undefined;
        try w.writeAll("{\"id\":");
        try jstr(w, @tagName(act));
        try w.writeAll(",\"label\":");
        try jstr(w, detailActionLabel(s, act, i == s.detail_action_idx and s.focus_zone == .detail_actions, &lbl_buf));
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
    // The slots on screen, out of `extra_count`.
    const in_extras = s.focus_zone == .detail_extras;
    const first = clips.windowStart(s.detail_extras.len, if (in_extras) s.extra_idx else 0, state_mod.DETAIL_EXTRAS_VISIBLE);
    const last = @min(s.detail_extras.len, first + state_mod.DETAIL_EXTRAS_VISIBLE);
    try w.print("],\"extra_idx\":{d},\"extra_count\":{d},\"extras\":", .{ s.extra_idx, s.detail_extras.len });
    try writeClips(w, s.detail_extras[first..last], first, true);
    try w.writeByte('}');
}

fn detailActionLabel(s: *const AppState, act: types.DetailAction, focused: bool, buf: *[48]u8) []const u8 {
    return switch (act) {
        .play => if (s.detail_item) |it| blk: {
            if (it.progress) |p| {
                if (p.isResumable()) break :blk "Resume";
            }
            if (it.up_next) |un| {
                var tag_buf: [32]u8 = undefined;
                break :blk std.fmt.bufPrint(buf, "Play {s}", .{types.episodeTag(&tag_buf, un.season, un.episode)}) catch "Play";
            }
            break :blk "Play";
        } else "Play",
        .play_from_beginning => "From Beginning",
        .choose_source => "Choose Source",
        .episodes => "Episodes",
        .trailer_audio => if (s.trailer_muted) "Trailer Sound Off" else "Trailer Sound On",
        .mark_watched => if (s.detail_item) |it| (if (it.progress) |p| (if (p.watched) (if (focused) "Mark Unwatched" else "Watched") else "Mark Watched") else "Mark Watched") else "Mark Watched",
        .toggle_saved => if (s.detail_item) |it| (if (it.saved) "Saved" else "Save") else "Save",
        .radar => if (s.detail_item) |*it| s.radarLabel(it) else "Radar",
        .remove_history => switch (s.detail_history_state) {
            .idle => "Remove from History",
            .removing => "Removing…",
            .removed => "Undo Remove",
            .restoring => "Restoring…",
        },
    };
}

fn writeSeries(s: *const AppState, w: anytype) !void {
    if (s.screen_mode != .series_detail) {
        try w.writeAll("null");
        return;
    }
    try w.writeAll("{\"loading\":");
    try jbool(w, s.series.loading);
    try w.writeAll(",\"failed\":");
    try jbool(w, s.series.load_failed);
    try w.writeAll(",\"work_native\":");
    try jbool(w, s.series.work_native);
    try w.writeAll(",\"active_season\":");
    try w.print("{d},\"active_season_idx\":{d}", .{ s.series.active_season, s.series.activeSeasonIndex() });
    try w.writeAll(",\"season_idx\":");
    try w.print("{d},\"episode_idx\":{d},\"ep_focus\":", .{ s.season_idx, s.episode_idx });
    try jstr(w, @tagName(s.series_ep_focus));
    try w.writeAll(",\"guest\":");
    try jbool(w, s.household.guest());
    try w.writeAll(",\"can_mark_season\":");
    try jbool(w, s.canMarkSeason());
    try w.writeAll(",\"season_all_watched\":");
    try jbool(w, s.seasonAllAiredWatched());
    try w.writeAll(",\"blur_unwatched\":");
    try jbool(w, s.blur_unwatched_episodes);
    try w.writeAll(",\"item\":");
    if (s.series.item) |*it| {
        try writeMediaItem(w, it);
        if (s.canMonitorSeries()) {
            try w.writeAll(",\"radar_label\":");
            try jstr(w, s.radarLabel(it));
            try w.writeAll(",\"radar_summary\":");
            try jopt(w, s.radarSummary(it));
        }
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"seasons\":[");
    for (s.series.seasons, 0..) |sn, i| {
        if (i > 0) try w.writeByte(',');
        try w.print("{{\"number\":{d},\"name\":", .{sn.season_number});
        try jstr(w, sn.name);
        try w.print(",\"episode_count\":{d},\"watched_count\":{d},\"rating\":", .{ sn.episode_count, sn.watched_count orelse 0 });
        if (sn.rating) |r| try w.print("{d:.1}", .{r}) else try w.writeAll("null");
        try w.writeByte('}');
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
        try w.writeAll(",\"air_date\":");
        try jopt(w, ep.air_date);
        try w.writeAll(",\"runtime_mins\":");
        if (ep.runtime_mins) |m| try w.print("{d}", .{m}) else try w.writeAll("null");
        try w.writeAll(",\"rating\":");
        if (ep.displayRating()) |r| try w.print("{d:.1}", .{r}) else try w.writeAll("null");
        try w.writeAll(",\"watched\":");
        try jbool(w, ep.isWatched());
        try w.writeAll(",\"percent\":");
        if (ep.progress) |p| try w.print("{d:.1}", .{p.percent}) else try w.writeAll("0");
        try w.writeByte('}');
    }
    try w.print("],\"extra_idx\":{d},\"extras\":", .{s.extra_idx});
    try writeClips(w, s.series.extras, 0, false);
    try w.writeByte('}');
}

fn writePicker(s: *const AppState, w: anytype) !void {
    if (!s.source_picker.open) {
        try w.writeAll("null");
        return;
    }
    const has_cue = s.source_picker.hasInlineCue();
    var eb: [24]u8 = undefined;
    const cue_ends: ?[]const u8 = if (has_cue) blk: {
        const mins = if (s.source_picker.start_fresh) s.source_picker.totalMins() else s.source_picker.remainingMins();
        break :blk if (mins) |m| s.clock.formatEndsAt12(m, &eb) else null;
    } else null;

    try w.writeAll("{\"loading\":");
    try jbool(w, s.source_picker.loading);
    try w.writeAll(",\"failed\":");
    try jbool(w, s.source_picker.load_failed);
    try w.writeAll(",\"selected_idx\":");
    try w.print("{d},\"title\":", .{s.source_picker.selected_idx});
    try jstr(w, s.source_picker.title_buf[0..s.source_picker.title_len]);
    try w.writeAll(",\"subtitle\":");
    try jstr(w, s.source_picker.subtitle_buf[0..s.source_picker.subtitle_len]);
    if (s.source_picker.response) |*resp| {
        var buf: [128]u8 = undefined;
        if (resp.notice(&buf)) |notice| {
            try w.writeAll(",\"notice\":");
            try jstr(w, notice);
        }
    }
    try w.writeAll(",\"has_inline_cue\":");
    try jbool(w, has_cue);
    try w.writeAll(",\"start_fresh\":");
    try jbool(w, s.source_picker.start_fresh);
    try w.writeAll(",\"resume_pos\":");
    if (s.source_picker.progress) |p| try w.print("{d:.0}", .{p.position_secs}) else try w.writeAll("0");
    try w.writeAll(",\"resume_frac\":");
    try w.print("{d:.3}", .{s.source_picker.progressFraction()});
    try w.writeAll(",\"resume_ends_at\":");
    try jopt(w, cue_ends);
    try w.writeAll(",\"elapsed_ms\":");
    if (s.source_picker.response) |*resp| try w.print("{d}", .{resp.elapsed_ms}) else try w.writeAll("0");
    try w.writeAll(",\"optical_room\":");
    try jbool(w, s.effectiveAudioOutput() == .optical_spdif);
    try w.writeAll(",\"can_forget_print\":");
    try jbool(w, s.source_picker.canForgetPrint());
    try w.writeAll(",\"candidates\":[");
    if (s.source_picker.response) |*resp| {
        for (resp.candidates, 0..) |*c, i| {
            if (i > 0) try w.writeByte(',');
            var sz_buf: [24]u8 = undefined;
            const sz_str = if (c.size_bytes > 0) clock.formatFileSize(c.size_bytes, &sz_buf) else "";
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
            try jbool(w, c.parsed.is_remux);
            try w.writeAll(",\"is_webdl\":");
            try jbool(w, c.parsed.is_webdl);
            try w.writeAll(",\"size\":");
            try jstr(w, sz_str);
            try w.writeAll(",\"cached\":");
            try jbool(w, c.cached);
            try w.writeAll(",\"seeders\":");
            try w.print("{d}", .{c.seeders});
            try w.writeAll(",\"provider\":");
            try jstr(w, c.debrid_provider orelse c.provider);
            try w.writeAll(",\"optical_badge\":");
            try jstr(w, c.optical_badge.label());
            try w.writeAll(",\"season_line\":");
            try jopt(w, c.season_line);
            try w.writeAll(",\"print\":");
            try jopt(w, c.print);
            try w.writeAll(",\"provenance\":");
            try jopt(w, c.provenance);
            try w.writeAll(",\"veto_line\":");
            try jopt(w, c.veto_line);
            try w.writeAll(",\"vetoed\":");
            try jbool(w, c.veto_line != null);
            try w.writeAll(",\"score\":");
            try w.print("{d}", .{c.score});
            try w.writeByte('}');
        }
    }
    try w.writeAll("]}");
}

/// PIN keypad state for the webOS shell. Counts only: the digits never leave the engine.
fn writePin(h: *const @import("../core/household.zig").Household, w: anytype) !void {
    var title_buf: [200]u8 = undefined;
    try w.writeAll("{\"title\":");
    try jstr(w, h.pinTitle(&title_buf));
    try w.writeAll(",\"color\":");
    try jopt(w, if (h.pinTarget()) |p| p.color.name() else null);
    try w.print(",\"need\":{d},\"entered\":{d},\"focused\":{d},\"pending\":", .{ h.pin_need, h.pinEntered(), h.index });
    try jbool(w, h.pending);
    var status_buf: [96]u8 = undefined;
    const st = h.pinStatus(&status_buf);
    try w.writeAll(",\"error\":");
    try jopt(w, if (h.locked()) "locked" else if (h.pin_error == .invalid) "invalid" else if (h.failed) "failed" else null);
    try w.writeAll(",\"error_text\":");
    try jopt(w, if (st.tone == .hint) null else st.text);
    try w.writeAll(",\"hint\":");
    try jstr(w, if (st.tone == .hint) st.text else "");
    try w.print(",\"cooldown_s\":{d},\"attempts_left\":", .{h.cooldownSecs()});
    if (h.attempts_left) |n| try w.print("{d}", .{n}) else try w.writeAll("null");
    try w.writeByte('}');
}

/// The filter menu, one entry per visible row. `base + i` is the pointer index of option `i`.
fn writeLibraryFilters(s: *const AppState, w: anytype) !void {
    const f = &s.library_filter;
    try w.writeAll("{\"pointer\":");
    try jbool(w, s.focus_from_pointer);
    try w.writeAll(",\"rows\":[");
    var first = true;
    for (library_filter.ROWS) |row| {
        const count = f.optionCount(row);
        if (count == 0) continue;
        if (!first) try w.writeByte(',');
        first = false;
        try w.writeAll("{\"id\":");
        try jstr(w, @tagName(row));
        try w.writeAll(",\"title\":");
        try jstr(w, row.title());
        try w.print(",\"base\":{d},\"cursor\":{d},\"selected\":{d},\"focused\":", .{
            @as(u32, @backingInt(row)) * library_filter.ROW_STRIDE, f.cols.get(row), f.selected(row),
        });
        try jbool(w, f.row == row);
        try w.writeAll(",\"options\":[");
        for (0..count) |i| {
            if (i > 0) try w.writeByte(',');
            try jstr(w, f.optionLabel(row, i));
        }
        try w.writeAll("]}");
    }
    try w.writeAll("]}");
}

fn writeOverlays(s: *const AppState, w: anytype) !void {
    const h = &s.household;
    try w.writeAll("{\"choice\":");
    if (h.open() and h.menu != .pin) {
        try w.writeAll("{\"title\":");
        try jstr(w, h.title());
        try w.writeAll(",\"subtitle\":");
        try jstr(w, h.subtitle());
        try w.writeAll(",\"pending\":");
        try jbool(w, h.pending);
        try w.print(",\"total\":{d},\"rows\":[", .{h.count()});
        for (h.windowStart()..h.windowEnd()) |i| {
            const row = h.row(i);
            if (i != h.windowStart()) try w.writeByte(',');
            try w.print("{{\"index\":{d},\"label\":", .{i});
            try jstr(w, row.label);
            if (row.color) |color| {
                try w.writeAll(",\"color\":");
                try jstr(w, color.name());
            }
            try w.writeAll(",\"selected\":");
            try jbool(w, row.selected);
            try w.writeAll(",\"focused\":");
            try jbool(w, h.index == i);
            // Additive badges: absent means false, so older shells read the same rows.
            if (row.locked) try w.writeAll(",\"locked\":true");
            if (row.kids) try w.writeAll(",\"kids\":true");
            try w.writeByte('}');
        }
        try w.writeAll("]}");
    } else try w.writeAll("null");
    try w.writeAll(",\"pin\":");
    if (h.menu == .pin) try writePin(h, w) else try w.writeAll("null");
    try w.writeAll(",\"library_filter\":");
    if (s.libraryFiltersOpen()) try writeLibraryFilters(s, w) else try w.writeAll("null");
    try w.writeAll(",\"pairing\":");
    if (s.pairing.open) {
        try w.writeAll("{\"loading\":");
        try jbool(w, s.pairing.loading);
        try w.writeAll(",\"load_failed\":");
        try jbool(w, s.pairing.load_failed);
        try w.writeAll(",\"action_idx\":");
        try w.print("{d}", .{s.pairing.action_idx});
        if (s.pairing.info) |*info| {
            var qr_buf: [256]u8 = undefined;
            const qr_url = s.pairingQrUrl(&qr_buf);
            try w.writeAll(",\"pair_code\":");
            try jstr(w, info.pair_code);
            try w.writeAll(",\"url\":");
            try jstr(w, info.remote_url);
            try w.writeAll(",\"brain_name\":");
            try jstr(w, info.brain_name);
            try w.writeAll(",\"lan_url\":");
            try jopt(w, if (info.lan_url.len > 0) info.lan_url else null);
            try w.writeAll(",\"tailscale_url\":");
            const ts_url: ?[]const u8 = if (info.tailscale_url) |u| (if (u.len > 0) u else null) else null;
            try jopt(w, ts_url);
            try w.writeAll(",\"qr\":");
            try writeQrPayload(w, qr_url);
        }
        try w.writeByte('}');
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"resume\":");
    if (s.resume_prompt.open) {
        var eb: [24]u8 = undefined;
        const mins = if (s.resume_prompt.choice == .start_fresh)
            s.resume_prompt.totalMins()
        else
            s.resume_prompt.remainingMins();
        const ends: ?[]const u8 = if (mins) |m| s.clock.formatEndsAt12(m, &eb) else null;
        try w.writeAll("{\"title\":");
        try jstr(w, s.resume_prompt.title());
        try w.writeAll(",\"subtitle\":");
        try jstr(w, s.resume_prompt.subtitle());
        try w.writeAll(",\"choice\":");
        try w.print("{d},\"pos\":{d:.0},\"dur\":", .{
            @backingInt(s.resume_prompt.choice),
            s.resume_prompt.position_secs,
        });
        if (s.resume_prompt.duration_secs) |d| try w.print("{d:.0}", .{d}) else try w.writeAll("null");
        try w.print(",\"percent\":{d:.1},\"frac\":{d:.3},\"resolving\":", .{
            s.resume_prompt.percent,
            s.resume_prompt.progressFraction(),
        });
        try jbool(w, s.resume_prompt.resolving);
        try w.writeAll(",\"ends_at\":");
        try jopt(w, ends);
        try w.writeByte('}');
    } else {
        try w.writeAll("null");
    }
    try w.writeByte('}');
}

fn segmentSkipLabel(kind: types.SegmentKind, is_anime: bool) []const u8 {
    return switch (kind) {
        .intro => if (is_anime) "Skip Opening" else "Skip Intro",
        .recap => "Skip Recap",
        .credits => "Skip Credits",
        .preview => "Skip Preview",
    };
}

fn segmentUndoLabel(kind: types.SegmentKind, is_anime: bool) []const u8 {
    return switch (kind) {
        .intro => if (is_anime) "Watch Opening" else "Watch Intro",
        .recap => "Watch Recap",
        .credits => "Watch Credits",
        .preview => "Watch Preview",
    };
}

fn railStyleValue(s: *const AppState, row: state_mod.RailStyleRow) []const u8 {
    return switch (row) {
        .style => s.subtitle_style.label(),
        .opacity => s.subtitle_opacity.label(),
        .color => s.subtitle_color.label(),
        .size => s.subtitle_size.label(),
        .position => s.subtitle_position.label(),
        .stream_styling => s.stream_styling.label(),
        .speaker_sfx => if (s.speaker_sfx_styling) "On" else "Off",
    };
}

fn writePlayback(s: *const AppState, w: anytype) !void {
    if (!s.playback.active and !s.post_episode.active) {
        try w.writeAll("null");
        return;
    }
    const rem_mins = s.playback.displayRemainingMins(s.seek_step);
    var ends_buf: [24]u8 = undefined;
    const ends_str = if (rem_mins > 0) s.clock.formatEndsAt12(rem_mins, &ends_buf) else "";

    const is_anime = if (s.playback_queue.payload) |*q| q.is_anime else false;
    const has_fit = s.videoZoomable();
    const has_chapters = s.chaptersUsable();

    try w.writeAll("{\"title\":");
    try jstr(w, s.playback.title());
    try w.writeAll(",\"badge\":");
    try jstr(w, s.playback.badge());
    try w.writeAll(",\"paused\":");
    try jbool(w, s.playback.paused);
    try w.writeAll(",\"buffering\":");
    try jbool(w, if (s.playback_queue.payload) |*q| q.buffering else false);
    try w.writeAll(",\"osd_control\":");
    try w.print("{d}", .{@backingInt(s.playback.osd_control)});
    try w.writeAll(",\"ends_at\":");
    try jopt(w, if (ends_str.len > 0) ends_str else null);
    try w.writeAll(",\"audio_label\":");
    try jstr(w, s.playback.audioLabel());
    try w.writeAll(",\"subtitle_label\":");
    try jstr(w, s.playback.subtitleLabel());
    try w.writeAll(",\"has_chapters\":");
    try jbool(w, has_chapters);
    try w.writeAll(",\"has_profiles\":");
    try jbool(w, s.osdControlAvailable(.watching));
    try w.writeAll(",\"has_video_fit\":");
    try jbool(w, has_fit);
    try w.writeAll(",\"video_fit\":");
    try jstr(w, s.playback.video_fit.wire());
    try w.writeAll(",\"tap_skip_secs\":");
    const delta = if (s.playback.skip_active)
        s.playback.pendingDeltaSecs(s.seek_step)
    else if (s.playback.skip_linger_secs > 0.0)
        s.playback.skip_last_delta_secs
    else
        0;
    try w.print("{d}", .{delta});
    try w.writeAll(",\"rail_open\":");
    try jbool(w, s.playback_rail.open);
    try w.writeAll(",\"rail_chapters\":");
    try jbool(w, s.playback_rail.chapters);
    try w.writeAll(",\"rail_tab\":");
    try w.print("{d},\"rail_idx\":{d}", .{ @backingInt(s.playback_rail.tab), s.playback_rail.selected_idx });
    try w.writeAll(",\"sub_style\":");
    try jstr(w, s.subtitle_style.wire());
    try w.writeAll(",\"sub_opacity\":");
    try jstr(w, s.subtitle_opacity.wire());
    try w.writeAll(",\"sub_size\":");
    try jstr(w, s.subtitle_size.wire());
    try w.writeAll(",\"sub_color\":");
    try jstr(w, s.subtitle_color.wire());
    try w.writeAll(",\"sub_position\":");
    try jstr(w, s.subtitle_position.wire());
    try w.writeAll(",\"sub_stream_styling\":");
    try jstr(w, s.stream_styling.wire());
    try w.writeAll(",\"sub_speaker_sfx\":");
    try jbool(w, s.speaker_sfx_styling);

    // Exact Zig-indexed rail rows for the active tab (guarantees 1:1 D-pad & pointer alignment)
    try w.writeAll(",\"rail_rows\":[");
    if (s.playback_rail.open) {
        if (s.playback_rail.chapters) {
            for (s.playback_info.chapters, 0..) |ch, i| {
                if (i > 0) try w.writeByte(',');
                var tb: [16]u8 = undefined;
                const total_s: u32 = types.floatToIntClamped(u32, @max(0.0, ch.start_secs)) orelse 0;
                const hrs = total_s / 3600;
                const mins = (total_s % 3600) / 60;
                const secs = total_s % 60;
                const tstr = if (hrs > 0)
                    std.fmt.bufPrint(&tb, "{d}:{d:0>2}:{d:0>2}", .{ hrs, mins, secs }) catch ""
                else
                    std.fmt.bufPrint(&tb, "{d}:{d:0>2}", .{ mins, secs }) catch "";
                try w.writeAll("{\"kind\":\"chapter\",\"label\":");
                try jstr(w, if (ch.title.len > 0) ch.title else "Chapter");
                try w.writeAll(",\"detail\":");
                try jstr(w, tstr);
                try w.writeAll(",\"active\":false,\"tucked\":false}");
            }
        } else switch (s.playback_rail.tab) {
            .subtitles => {
                var rbuf: [state_mod.RAIL_MAX_ROWS]state_mod.RailSubRow = undefined;
                const rrows = s.railSubtitleRows(&rbuf);
                for (rrows, 0..) |rrow, i| {
                    if (i > 0) try w.writeByte(',');
                    switch (rrow) {
                        .off => {
                            try w.writeAll("{\"kind\":\"off\",\"label\":\"Off\",\"detail\":");
                            try jstr(w, if (s.playback.text_disabled) "Active" else "");
                            try w.writeAll(",\"active\":");
                            try jbool(w, s.playback.text_disabled);
                            try w.writeAll(",\"tucked\":false}");
                        },
                        .track => |ti| {
                            const t = s.playback.subtitle_tracks[ti];
                            try w.writeAll("{\"kind\":\"track\",\"label\":");
                            try jstr(w, t.label);
                            try w.writeAll(",\"detail\":");
                            try jstr(w, if (t.selected and t.detail.len == 0) "Active" else t.detail);
                            try w.writeAll(",\"active\":");
                            try jbool(w, t.selected);
                            try w.writeAll(",\"tucked\":false}");
                        },
                        .sync_timing => {
                            try w.writeAll("{\"kind\":\"sync_timing\",\"label\":");
                            try jstr(w, if (s.playback.sync_timing_original) "Time to this file" else "Original timing");
                            try w.writeAll(",\"detail\":");
                            try jstr(w, if (s.playback.sync_timing_original) "Original timing" else "Timed to this file");
                            try w.writeAll(",\"active\":false,\"tucked\":true}");
                        },
                        .toggle_other => {
                            try w.writeAll("{\"kind\":\"toggle_other\",\"label\":");
                            try jstr(w, if (s.playback_rail.other_langs_expanded) "Hide other languages" else "Other languages");
                            try w.writeAll(",\"detail\":\"\",\"active\":false,\"tucked\":false}");
                        },
                        .fetch_external => {
                            const lbl: []const u8 = switch (s.playback.external_status) {
                                .loading => "Searching online subtitles…",
                                else => "Find Online Subtitles",
                            };
                            try w.writeAll("{\"kind\":\"fetch_external\",\"label\":");
                            try jstr(w, lbl);
                            try w.writeAll(",\"detail\":");
                            try jstr(w, s.playback.externalMessage());
                            try w.writeAll(",\"active\":false,\"tucked\":false}");
                        },
                        .switch_source => {
                            try w.writeAll("{\"kind\":\"switch_source\",\"label\":\"Switch video source…\",\"detail\":\"\",\"active\":false,\"tucked\":false}");
                        },
                    }
                }
            },
            .audio => {
                for (s.playback.audio_tracks, 0..) |t, i| {
                    if (i > 0) try w.writeByte(',');
                    try w.writeAll("{\"kind\":\"audio\",\"label\":");
                    try jstr(w, t.label);
                    try w.writeAll(",\"detail\":");
                    try jstr(w, if (t.selected) "Active" else t.detail);
                    try w.writeAll(",\"active\":");
                    try jbool(w, t.selected);
                    try w.writeAll(",\"tucked\":false}");
                }
                if (s.playback.audio_tracks.len > 0) try w.writeByte(',');
                try w.writeAll("{\"kind\":\"switch_source\",\"label\":\"Switch video source…\",\"detail\":\"\",\"active\":false,\"tucked\":false}");
            },
            .style => {
                var sbuf: [state_mod.RAIL_STYLE_MAX_ROWS]state_mod.RailStyleRow = undefined;
                const srows = s.railStyleRows(&sbuf);
                for (srows, 0..) |sr, i| {
                    if (i > 0) try w.writeByte(',');
                    try w.writeAll("{\"kind\":\"style\",\"label\":");
                    try jstr(w, sr.label());
                    try w.writeAll(",\"detail\":");
                    try jstr(w, railStyleValue(s, sr));
                    try w.writeAll(",\"active\":false,\"tucked\":");
                    try jbool(w, sr.isTucked());
                    try w.writeByte('}');
                }
            },
            .picture => {
                try w.writeAll("{\"kind\":\"fit\",\"label\":\"Fit (Original)\",\"detail\":\"No cropping\",\"active\":");
                try jbool(w, s.playback.video_fit == .fit);
                try w.writeAll(",\"tucked\":false},{\"kind\":\"fill\",\"label\":\"Fill Screen\",\"detail\":\"Crop letterbox bars\",\"active\":");
                try jbool(w, s.playback.video_fit == .fill);
                try w.writeAll(",\"tucked\":false}");
            },
        }
    }

    try w.writeAll("],\"sub_tracks\":[");
    for (s.playback.subtitle_tracks, 0..) |t, i| {
        if (i > 0) try w.writeByte(',');
        try w.writeAll("{\"id\":");
        try jstr(w, t.id);
        try w.writeAll(",\"label\":");
        try jstr(w, t.label);
        try w.writeAll(",\"detail\":");
        try jstr(w, t.detail);
        try w.writeAll(",\"selected\":");
        try jbool(w, t.selected);
        try w.writeAll(",\"external\":");
        try jbool(w, t.external);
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
        try jbool(w, t.selected);
        try w.writeByte('}');
    }

    // Skip chip (gated on actual visibility) + Skip Undo badge
    try w.writeAll("],\"skip_kind\":");
    if (s.isSkipChipVisible()) {
        if (s.seg_pill_kind) |k| try jstr(w, @tagName(k)) else try w.writeAll("null");
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"skip_label\":");
    if (s.isSkipChipVisible()) {
        if (s.seg_pill_kind) |k| try jstr(w, segmentSkipLabel(k, is_anime)) else try w.writeAll("null");
    } else {
        try w.writeAll("null");
    }
    try w.writeAll(",\"skip_undo_label\":");
    if (s.seg_undo_active) {
        if (s.seg_undo_kind) |k| try jstr(w, segmentUndoLabel(k, is_anime)) else try w.writeAll("null");
    } else {
        try w.writeAll("null");
    }

    // Up Next card (uses next_episode from playback_queue, NOT current episode)
    try w.writeAll(",\"blur_unwatched\":");
    try jbool(w, s.blur_unwatched_episodes);
    try w.writeAll(",\"up_next\":");
    if (s.up_next_tween.open) {
        if (s.playback_queue.payload) |*q| {
            if (q.next_episode) |*ne| {
                try w.print("{{\"season\":{d},\"episode\":{d},\"title\":", .{ ne.season, ne.episode });
                try jstr(w, ne.title);
                try w.writeAll(",\"still\":");
                try jopt(w, ne.still_path);
                try w.writeAll(",\"watched\":");
                try jbool(w, ne.watched orelse s.isQueueEpisodeWatched(ne.unit()));
                try w.writeAll(",\"runtime_mins\":");
                if (ne.runtime_mins) |m| try w.print("{d}", .{m}) else try w.writeAll("null");
                try w.writeAll(",\"countdown_active\":");
                try jbool(w, s.up_next_countdown_active);
                try w.print(",\"countdown\":{d:.0}}}", .{@ceil(@max(0.0, s.up_next_countdown_secs))});
            } else {
                try w.writeAll("null");
            }
        } else {
            try w.writeAll("null");
        }
    } else {
        try w.writeAll("null");
    }

    // Episode Tray
    try w.writeAll(",\"tray\":");
    if (s.episode_tray.open) {
        if (s.playback_queue.payload) |*q| {
            try w.print("{{\"season_idx\":{d},\"episode_idx\":{d},\"loaded_season\":{d},\"seasons\":[", .{
                s.episode_tray.season_idx,
                s.episode_tray.episode_idx,
                q.loaded_season,
            });
            for (q.seasons, 0..) |sn, i| {
                if (i > 0) try w.writeByte(',');
                try w.print("{{\"number\":{d},\"name\":", .{sn.season_number});
                try jstr(w, sn.name);
                try w.writeByte('}');
            }
            try w.writeAll("],\"episodes\":[");
            for (q.episodes, 0..) |ep, i| {
                if (i > 0) try w.writeByte(',');
                try w.print("{{\"season\":{d},\"episode\":{d},\"title\":", .{ ep.season, ep.episode });
                try jstr(w, ep.title);
                try w.writeAll(",\"still\":");
                try jopt(w, ep.still_path);
                try w.writeAll(",\"watched\":");
                try jbool(w, ep.isWatched());
                try w.writeAll(",\"current\":");
                try jbool(w, ep.unit().eql(q.currentUnit()));
                try w.writeByte('}');
            }
            try w.writeAll("]}");
        } else {
            try w.writeAll("null");
        }
    } else {
        try w.writeAll("null");
    }

    // Post-Episode Slate
    try w.writeAll(",\"post_episode\":");
    if (s.post_episode.active) {
        try w.writeAll("{\"show_title\":");
        try jstr(w, s.post_episode.showTitle());
        try w.print(",\"completed_season\":{d},\"completed_episode\":{d},\"completed_title\":", .{
            s.post_episode.completed_season,
            s.post_episode.completed_episode,
        });
        try jstr(w, s.post_episode.completedTitle());
        try w.writeAll(",\"still\":");
        try jopt(w, s.post_episode.stillPath());
        try w.writeAll(",\"backdrop\":");
        try jopt(w, s.post_episode.backdropPath());
        try w.writeAll(",\"has_next\":");
        try jbool(w, s.post_episode.has_next);
        try w.writeAll(",\"still_is_next\":");
        try jbool(w, s.post_episode.still_is_next_episode);
        try w.writeAll(",\"next_watched\":");
        try jbool(w, s.post_episode.next_watched);
        try w.print(",\"next_season\":{d},\"next_episode\":{d},\"next_title\":", .{
            s.post_episode.next_season,
            s.post_episode.next_episode,
        });
        try jstr(w, s.post_episode.nextTitle());
        try w.writeAll(",\"next_overview\":");
        try jstr(w, s.post_episode.nextOverview());
        try w.writeAll(",\"countdown_active\":");
        try jbool(w, s.post_episode.countdown_active);
        try w.print(",\"countdown\":{d:.0},\"action_idx\":{d}}}", .{
            @ceil(@max(0.0, s.post_episode.countdown_secs)),
            @backingInt(s.post_episode.action),
        });
    } else {
        try w.writeAll("null");
    }

    try w.writeByte('}');
}

fn settingsRowToggleState(s: *const AppState, row: types.SettingsRowId) ?bool {
    return switch (row) {
        .volume_leveling => s.volume_leveling_enabled,
        .match_frame_rate => s.match_frame_rate,
        .instant_trailer => s.instant_trailer_enabled,
        .trailer_sound => s.trailer_sound_enabled,
        .auto_play_next => s.auto_play_next_enabled,
        .chapters => s.chapters_enabled,
        .reduced_motion => s.reduced_motion,
        .sub_speaker_sfx => s.speaker_sfx_styling,
        .adaptive_color => s.adaptive_color,
        .hide_watched => s.hide_watched,
        .owned_only => s.owned_only,
        .blur_unwatched => s.blur_unwatched_episodes,
        .wrestling_section => s.wrestling_enabled,
        else => null,
    };
}

fn settingsRowTucked(row: types.SettingsRowId) bool {
    return row == .sub_lang or row == .sub_opacity or row == .sub_speaker_sfx;
}

fn settingsRowKind(row: types.SettingsRowId) []const u8 {
    if (row.isChoice()) return "choice";
    if (row.isToggle()) return "toggle";
    if (row.isReadOnly()) return "info";
    return "action";
}

fn fmtRgbHex(rgb: [3]u8, buf: *[7]u8) []const u8 {
    return std.fmt.bufPrint(buf, "#{X:0>2}{X:0>2}{X:0>2}", .{ rgb[0], rgb[1], rgb[2] }) catch "#000000";
}

fn writeSettingOption(w: anytype, first: *bool, label: []const u8, detail: []const u8, active: bool, swatch: ?[]const u8) !void {
    if (!first.*) try w.writeByte(',');
    first.* = false;
    try w.writeAll("{\"label\":");
    try jstr(w, label);
    try w.writeAll(",\"detail\":");
    try jstr(w, detail);
    try w.writeAll(",\"active\":");
    try jbool(w, active);
    if (swatch) |hex| {
        try w.writeAll(",\"swatch\":");
        try jstr(w, hex);
    }
    try w.writeByte('}');
}

fn writeSettingSpec(w: anytype, first: *bool, label: []const u8, value: []const u8, accent: bool) !void {
    if (!first.*) try w.writeByte(',');
    first.* = false;
    try w.writeAll("{\"label\":");
    try jstr(w, label);
    try w.writeAll(",\"value\":");
    try jstr(w, value);
    try w.writeAll(",\"accent\":");
    try jbool(w, accent);
    try w.writeByte('}');
}

fn writeSettingsInspector(s: *const AppState, row: types.SettingsRowId, w: anytype) !void {
    var eyebrow: []const u8 = "SETTINGS";
    var title: []const u8 = settingsRowLabel(row);
    var desc: []const u8 = "";
    var footer: []const u8 = "";
    var show_sub_preview = false;
    var show_pairing_qr = false;
    var show_brain_form = false;

    switch (row) {
        .audio_output => {
            eyebrow = "SIGNAL PATH";
            title = "Audio output";
            desc = s.audio_output.description();
            footer = "Updates playback track ranking and syncs with your Velvet Brain immediately.";
        },
        .volume_leveling => {
            eyebrow = "DYNAMIC RANGE";
            title = "Volume leveling";
            desc = "Evens out loudness between quiet theatrical films and louder shows, boosts center dialogue on downmix, and softens sudden peaks.";
            footer = "Leave off to preserve untouched AC-3, DTS, and TrueHD passthrough.";
        },
        .audio_lang => {
            eyebrow = "TRACK SELECTION";
            title = "Preferred audio";
            desc = s.audio_lang.description();
            footer = "Applies automatically when starting films and episodes.";
        },
        .nav_sound => {
            eyebrow = "INTERFACE SOUND";
            title = "Navigation sound";
            desc = s.nav_sound.description();
            footer = "Step through each sound to audition it live on this TV.";
        },
        .seek_step => {
            eyebrow = "PLAYBACK CONTROLS";
            title = "Seek step";
            desc = "First tap distance when stepping backward or forward during playback. Rapid taps escalate smoothly.";
            footer = "Applies to D-pad Left/Right and remote FF/RW buttons.";
        },
        .auto_play_next => {
            eyebrow = "EPISODE FLOW";
            title = "Auto-play next episode";
            desc = "Automatically starts the next episode after a brief Up Next countdown at the end of an episode.";
            footer = "Turn off to stay on the Post-Episode slate until you press OK.";
        },
        .skip_segments => {
            eyebrow = "EPISODE FLOW";
            title = "Skip intros & recaps";
            desc = "Controls how Velvet handles opening titles, recaps, and credits when chapter or IntroDB timings are available.";
            footer = "Auto-skipped intros always offer a 5-second Watch Intro undo badge.";
        },
        .chapters => {
            eyebrow = "NAVIGATION";
            title = "Chapters";
            desc = "Shows chapter ticks on the scrub bar, Chapter Snap magnetization, and the Chapters list in the playback bar.";
            footer = "Skip intros and Up Next still work when Chapters is off.";
        },
        .audio_delay_ms, .frame_rate_delay_secs => {
            eyebrow = "PLAYBACK";
            title = settingsRowLabel(row);
            desc = "Adjust timing on this TV.";
        },
        .match_frame_rate => {
            eyebrow = "DISPLAY REFRESH";
            title = "Match frame rate";
            desc = "Uses a matching refresh rate during playback when your TV supports it.";
            footer = "Handled by the TV itself.";
        },
        .instant_trailer => {
            eyebrow = "TRAILERS";
            title = "Instant trailer previews";
            desc = "Automatically previews trailers after pausing on a title in the browse wall.";
            footer = "Leave off for a quiet, still browse wall.";
        },
        .trailer_sound => {
            eyebrow = "TRAILERS";
            title = "Trailer sound";
            desc = "Starts Detail screen trailers with sound unmuted automatically.";
            footer = "You can always mute or unmute a trailer from the Detail actions.";
        },
        .reduced_motion => {
            eyebrow = "ACCESSIBILITY";
            title = "Reduced motion";
            desc = "Replaces focus springs, drawer slides, and caption safe-area lifts with crisp instant snaps.";
            footer = "Persists across restarts for both the TV interface and captions.";
        },
        .lights_out => {
            eyebrow = "TONIGHT";
            title = "Lights out";
            desc = "When your evening ends. The Ends Before list keeps films that finish ten minutes before it.";
            footer = "Shared with your household through your Velvet Brain. Off hides Ends Before from Tonight.";
        },
        .sub_default => {
            eyebrow = "SUBTITLE DEFAULTS";
            title = "Default subtitles";
            desc = s.subtitle_default.description();
            show_sub_preview = true;
        },
        .sub_lang => {
            eyebrow = "SUBTITLE DEFAULTS";
            title = "Preferred language";
            desc = "Language Velvet picks first when matching embedded MKV or online subtitle tracks.";
            show_sub_preview = true;
        },
        .sub_translate_foreign => {
            eyebrow = "SUBTITLE DEFAULTS";
            title = "Translate foreign dialogue";
            desc = if (s.sub_translate_foreign)
                "When subtitles are on, Velvet adds translations for foreign-language lines and signs."
            else
                "Shows only the subtitle track you choose.";
            show_sub_preview = true;
        },
        .sub_style => {
            eyebrow = "PROJECTION GLASS";
            title = "Subtitle style";
            desc = s.subtitle_style.description();
            show_sub_preview = true;
        },
        .sub_opacity => {
            eyebrow = "PROJECTION GLASS";
            title = "Plate opacity";
            desc = s.subtitle_opacity.description();
            show_sub_preview = true;
        },
        .sub_color => {
            eyebrow = "PROJECTION GLASS";
            title = "Text color";
            desc = s.subtitle_color.description();
            show_sub_preview = true;
        },
        .sub_size => {
            eyebrow = "PROJECTION GLASS";
            title = "Subtitle size";
            desc = "Scales living-room caption typography from compact 40px to bold 54px.";
            show_sub_preview = true;
        },
        .sub_position => {
            eyebrow = "PROJECTION GLASS";
            title = "Vertical position";
            desc = s.subtitle_position.description();
            show_sub_preview = true;
        },
        .sub_stream_styling => {
            eyebrow = "FORMATTING";
            title = "Stream styling";
            desc = "Choose Velvet's calibrated typography or preserve authored ASS/VTT styling where available.";
            show_sub_preview = true;
        },
        .sub_speaker_sfx => {
            eyebrow = "FORMATTING";
            title = "Speaker & SFX styling";
            desc = "Subtly dims sound cues like [distant rain] and distinguishes dialogue speakers.";
            show_sub_preview = true;
        },
        .phone_pairing => {
            eyebrow = "PHONE REMOTE";
            title = "Phone Remote & pairing";
            desc = "Control playback, search from your phone keyboard, and manage Velvet from any browser on your network.";
            footer = "Press OK to open the full-screen QR pairing card.";
            show_pairing_qr = true;
        },
        .brain_address => {
            eyebrow = "SERVER";
            title = "Brain address";
            desc = "Connect to your Velvet Brain over LAN or Tailscale. Enter a new address or scan your network.";
            footer = "Press OK to edit the Brain address or pair this TV.";
            show_brain_form = true;
        },
        .reconnect_brain => {
            eyebrow = "SERVER";
            title = "Reconnect to Brain";
            desc = "Re-verifies health, hardware profile registration, and the live WebSocket remote link.";
            footer = "Press OK to reconnect immediately.";
        },
        .refresh_library => {
            eyebrow = "SERVER";
            title = "Refresh library";
            desc = "Clears cached catalog pages and reloads Home, discovery rails, and household lists from your Brain.";
            footer = "Press OK to refresh now.";
        },
        .default_felt => {
            eyebrow = "VELVET SWATCH BOOK";
            title = "Default felt";
            desc = "Sets the tactile felt dye across Velvet's buttons, focus highlights, and brand swatch.";
            footer = "Always active on resting chrome and whenever Adaptive color is off.";
        },
        .adaptive_color => {
            eyebrow = "VELVET SWATCH BOOK";
            title = "Adaptive color";
            desc = "Subtly shifts room accents and detail dye toward the focused title's poster palette.";
            footer = "Leave off to keep your chosen Default felt across every screen.";
        },
        .poster_size => {
            eyebrow = "APPEARANCE";
            title = "Poster Size";
            desc = "Adjust how many posters fit across browse and connection walls. Smaller sizes show more titles at once.";
            footer = "Applies to browse walls and connection walls on this TV.";
        },
        .owned_only => {
            eyebrow = "LIBRARY";
            title = "Owned Only";
            desc = "Show only episodes in your library when browsing seasons and episodes.";
            footer = "Applies to shows and anime on this TV.";
        },
        .hide_watched => {
            eyebrow = "LIBRARY";
            title = "Hide Watched";
            desc = "Takes films you've finished and shows you're caught up on off the browse walls. A quiet check marks them everywhere else.";
            footer = "A show comes back the moment a new episode airs.";
        },
        .blur_unwatched => {
            eyebrow = "LIBRARY";
            title = "Blur Unwatched Episodes";
            desc = "Softly blurs episode thumbnails until you finish watching them so key frames don't spoil plot turns.";
            footer = "Synced to your profile across TV and Phone Remote.";
        },
        .wrestling_section => {
            eyebrow = "LIBRARY";
            title = "Wrestling";
            desc = "Adds a dedicated Wrestling section to the drawer with promotions, weekly shows, and PPV events.";
            footer = "Synced across your household via Velvet Brain.";
        },
        .device_codecs => {
            eyebrow = "THIS TV";
            title = "Device & codecs";
            desc = "Hardware profile reported to your Velvet Brain for direct-play stream ranking.";
            footer = switch (s.web_platform) {
                .tizen => "Probed live from Samsung TV services and AVPlay codec support.",
                else => "Probed live from LG webOS Luna services and Starfish codec support.",
            };
        },
        .service_status => {
            eyebrow = "SYSTEM";
            title = "Service status";
            desc = s.service_status.summary;
            footer = s.service_status.footer();
        },
        .about_velvet => {
            eyebrow = "THIS TV";
            title = "About Velvet";
            desc = switch (s.web_platform) {
                .tizen => "Zero-transcode living-room cinema for Samsung TVs, driven by the shared Velvet Zig core.",
                else => "Zero-transcode living-room cinema for LG webOS, driven by the shared Velvet Zig core.",
            };
            footer = if (s.brain_update.notice() != null)
                "A newer Velvet Brain release is available. Run `velvet-brain update` on the Brain host."
            else
                "Your Velvet Brain is up to date.";
        },
        .clear_cache => {
            eyebrow = "MAINTENANCE";
            title = "Clear local cache";
            desc = "Clears locally cached Home snapshots and decoded artwork lookup history on this TV.";
            footer = "Does not sign out or erase your TV settings.";
        },
        .reset_settings => {
            eyebrow = "MAINTENANCE";
            title = "Reset settings";
            desc = if (s.settings_reset_armed)
                "Press OK a second time to restore default settings on this TV."
            else
                "Restores audio, playback, subtitle, and appearance settings on this TV to defaults.";
            footer = if (s.settings_reset_armed)
                "Armed — press OK again to confirm, or navigate away to cancel."
            else
                "Household Lights out and Brain pairing stay intact.";
        },
    }

    try w.writeAll("{\"row_id\":");
    try jstr(w, @tagName(row));
    try w.writeAll(",\"eyebrow\":");
    try jstr(w, eyebrow);
    try w.writeAll(",\"title\":");
    try jstr(w, title);
    try w.writeAll(",\"description\":");
    try jstr(w, desc);
    try w.writeAll(",\"footer\":");
    try jstr(w, footer);
    try w.writeAll(",\"show_sub_preview\":");
    try jbool(w, show_sub_preview);
    try w.writeAll(",\"show_pairing_qr\":");
    try jbool(w, show_pairing_qr);
    try w.writeAll(",\"show_brain_form\":");
    try jbool(w, show_brain_form);

    // Column 3 Option Ladder (for choice rows)
    try w.writeAll(",\"options\":[");
    var opt_first = true;
    switch (row) {
        .audio_output => {
            const opts = [_]types.AudioOutputSetting{ .auto, .optical_spdif, .hdmi_earc, .stereo_pcm };
            for (opts) |o| {
                const detail: []const u8 = switch (o) {
                    .auto => "Follow TV sound output automatically",
                    .optical_spdif => "AC-3 5.1 / stereo optical TOSLINK",
                    .hdmi_earc => "Dolby Digital+, Atmos & multichannel",
                    .stereo_pcm => "TV speakers or stereo receiver",
                };
                try writeSettingOption(w, &opt_first, o.label(), detail, s.audio_output == o, null);
            }
        },
        .audio_lang => {
            const opts = [_]types.AudioLanguagePref{ .original, .device_default, .en, .ja, .es, .fr };
            for (opts) |o| {
                const detail: []const u8 = switch (o) {
                    .original => "Native original track",
                    .device_default => "TV system language",
                    .en => "Prefer English dubs",
                    .ja => "Anime & Japanese cinema",
                    .es => "Prefer Spanish tracks",
                    .fr => "Prefer French tracks",
                };
                try writeSettingOption(w, &opt_first, o.label(), detail, s.audio_lang == o, null);
            }
        },
        .nav_sound => {
            for (types.NavSound.LADDER_ORDER) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.description(), s.nav_sound == o, null);
            }
        },
        .seek_step => {
            const opts = [_]types.SeekStep{ .s10, .s15, .s30 };
            for (opts) |o| {
                const detail: []const u8 = switch (o) {
                    .s10 => "Tight dialogue rewinds",
                    .s15 => "Balanced living-room default",
                    .s30 => "Quick commercial & recap jumps",
                };
                try writeSettingOption(w, &opt_first, o.label(), detail, s.seek_step == o, null);
            }
        },
        .skip_segments => {
            const opts = [_]types.SkipSegmentsMode{ .ask, .auto_intros, .auto_all, .off };
            for (opts) |o| {
                const detail: []const u8 = switch (o) {
                    .ask => "Show a quiet Skip button",
                    .auto_intros => "Skip intros automatically, ask for recaps",
                    .auto_all => "Skip intros & recaps automatically",
                    .off => "Never show skip prompts",
                };
                try writeSettingOption(w, &opt_first, o.label(), detail, s.skip_segments_mode == o, null);
            }
        },
        .lights_out => {
            for (0..types.LightsOut.LADDER_LEN) |idx| {
                const lo = types.LightsOut.fromIndex(idx);
                var vb: [24]u8 = undefined;
                const detail: []const u8 = if (lo.isOff()) "Hide Ends Before lens" else "Films finish 10m before";
                try writeSettingOption(w, &opt_first, lo.formatValue(&vb), detail, s.lights_out.index() == idx, null);
            }
        },
        .sub_default => {
            const opts = [_]types.SubtitleDefaultMode{ .on, .forced_only, .off };
            for (opts) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.description(), s.subtitle_default == o, null);
            }
        },
        .sub_lang => {
            const opts = [_]types.SubtitleLanguagePref{ .device_default, .en, .ja, .es, .fr };
            for (opts) |o| {
                try writeSettingOption(w, &opt_first, o.label(), "", s.subtitle_lang == o, null);
            }
        },
        .sub_translate_foreign => {
            try writeSettingOption(w, &opt_first, "Auto", "Show forced foreign-dialogue & sign lines", s.sub_translate_foreign, null);
            try writeSettingOption(w, &opt_first, "Off", "Only show explicitly selected track", !s.sub_translate_foreign, null);
        },
        .sub_style => {
            const opts = [_]types.SubtitleStyle{ .minimal, .glass, .cinema, .high_contrast };
            for (opts) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.description(), s.subtitle_style == o, null);
            }
        },
        .sub_opacity => {
            const opts = [_]types.SubtitleOpacity{ .subtle, .default, .solid };
            for (opts) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.description(), s.subtitle_opacity == o, null);
            }
        },
        .sub_color => {
            const opts = [_]types.SubtitleColor{ .white, .ivory, .gold };
            var hex_buf: [7]u8 = undefined;
            for (opts) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.description(), s.subtitle_color == o, fmtRgbHex(o.rgb(), &hex_buf));
            }
        },
        .sub_size => {
            const opts = [_]types.SubtitleSize{ .small, .default, .large };
            for (opts) |o| {
                const detail: []const u8 = switch (o) {
                    .small => "40px · Compact",
                    .default => "46px · Balanced",
                    .large => "54px · High legibility",
                };
                try writeSettingOption(w, &opt_first, o.label(), detail, s.subtitle_size == o, null);
            }
        },
        .sub_position => {
            const opts = [_]types.SubtitlePosition{ .low, .default, .raised };
            for (opts) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.description(), s.subtitle_position == o, null);
            }
        },
        .sub_stream_styling => {
            try writeSettingOption(w, &opt_first, "Velvet", "Calibrated Projection Glass typography", s.stream_styling == .velvet, null);
            try writeSettingOption(w, &opt_first, "As authored", "Keep source cue positioning & styling", s.stream_styling == .as_authored, null);
        },
        .default_felt => {
            const opts = [_]dye.DyeId{ .oxblood, .bottle, .ochre, .rust, .teal };
            var hex_buf: [7]u8 = undefined;
            for (opts) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.shortDetail(), s.default_felt_dye == o, fmtRgbHex(o.spec().sheen, &hex_buf));
            }
        },
        .poster_size => {
            for (types.PosterSize.ALL) |o| {
                try writeSettingOption(w, &opt_first, o.label(), o.shortDetail(), s.poster_size == o, null);
            }
        },
        else => {},
    }

    // Spec rows for toggles / hardware / server info
    try w.writeAll("],\"specs\":[");
    var spec_first = true;
    switch (row) {
        .device_codecs => {
            try writeSettingSpec(w, &spec_first, "TV Model", s.runtime.deviceModel(), false);
            try writeSettingSpec(w, &spec_first, "Resolution", s.runtime.maxResolution(), false);
            try writeSettingSpec(w, &spec_first, "Codecs", s.runtime.codecs(), false);
            var br_buf: [24]u8 = undefined;
            const br = std.fmt.bufPrint(&br_buf, "{d} Mbps", .{s.runtime.max_bitrate_mbps}) catch "65 Mbps";
            try writeSettingSpec(w, &spec_first, "Bitrate cap", br, false);
            try writeSettingSpec(w, &spec_first, "Audio route", s.effectiveAudioOutput().label(), false);
            try writeSettingSpec(w, &spec_first, "Device ID", s.runtime.deviceId(), false);
        },
        .service_status => {
            for (s.service_status.visible()) |service| {
                var buf: [64]u8 = undefined;
                try writeSettingSpec(w, &spec_first, service.name, service.detail(&buf), false);
            }
        },
        .about_velvet => {
            try writeSettingSpec(w, &spec_first, "TV Client", s.runtime.appVersion(), false);
            if (s.brain_update.current().len > 0) {
                try writeSettingSpec(w, &spec_first, "Velvet Brain", s.brain_update.current(), false);
            }
            if (s.brain_update.notice()) |latest| {
                try writeSettingSpec(w, &spec_first, "Update available", latest, true);
            }
            try writeSettingSpec(w, &spec_first, "Engine", "Path A2 · Wasm32 Core", false);
        },
        .reconnect_brain, .brain_address => {
            try writeSettingSpec(w, &spec_first, "Status", brainStatusLabel(s), s.runtime.brain_reachable and s.runtime.brain_socket_open);
            try writeSettingSpec(w, &spec_first, "Brain", brainName(s), false);
            if (s.runtime.brainUrl().len > 0) {
                try writeSettingSpec(w, &spec_first, "Address", s.runtime.brainUrl(), false);
            }
            try writeSettingSpec(w, &spec_first, "Live remote", if (s.runtime.brain_socket_open) "WebSocket open" else "Offline", s.runtime.brain_socket_open);
        },
        .adaptive_color => {
            try writeSettingSpec(w, &spec_first, "Resting chrome", s.default_felt_dye.label(), false);
            try writeSettingSpec(w, &spec_first, "Title accents", if (s.adaptive_color) "Follows artwork" else "Locked to default felt", s.adaptive_color);
        },
        .owned_only => try writeSettingSpec(w, &spec_first, "Episodes", if (s.owned_only) "In your library" else "All episodes", s.owned_only),
        .hide_watched => {
            try writeSettingSpec(w, &spec_first, "Browse walls", if (s.hide_watched) "Unwatched only" else "Everything", s.hide_watched);
            try writeSettingSpec(w, &spec_first, "Watched titles", "Marked with a check", false);
            try writeSettingSpec(w, &spec_first, "History & Saved", "Always complete", false);
        },
        .blur_unwatched => {
            try writeSettingSpec(w, &spec_first, "Episode lists & tray", if (s.blur_unwatched_episodes) "Unwatched blurred" else "Sharp thumbnails", s.blur_unwatched_episodes);
            try writeSettingSpec(w, &spec_first, "Up Next card", if (s.blur_unwatched_episodes) "Blurred until watched" else "Sharp thumbnail", s.blur_unwatched_episodes);
            try writeSettingSpec(w, &spec_first, "Watched episodes", "Always sharp", false);
        },
        .reduced_motion => {
            try writeSettingSpec(w, &spec_first, "Focus & drawer", if (s.reduced_motion) "Instant snap" else "Spring physics", s.reduced_motion);
            try writeSettingSpec(w, &spec_first, "Subtitle lift", if (s.reduced_motion) "Instant" else "Smooth safe-area lift", s.reduced_motion);
        },
        else => {},
    }

    // Inline subtitle preview state (for Subtitles tab)
    try w.writeAll("],\"sub_preview\":");
    if (show_sub_preview) {
        try w.writeAll("{\"style\":");
        try jstr(w, s.subtitle_style.wire());
        try w.writeAll(",\"opacity\":");
        try jstr(w, s.subtitle_opacity.wire());
        try w.writeAll(",\"color\":");
        try jstr(w, s.subtitle_color.wire());
        try w.writeAll(",\"size\":");
        try jstr(w, s.subtitle_size.wire());
        try w.writeAll(",\"position\":");
        try jstr(w, s.subtitle_position.wire());
        try w.writeAll(",\"stream_styling\":");
        try jstr(w, s.stream_styling.wire());
        try w.writeAll(",\"speaker_sfx\":");
        try jbool(w, s.speaker_sfx_styling);
        try w.writeByte('}');
    } else {
        try w.writeAll("null");
    }

    // Inline QR preview when focused on Phone Remote & pairing
    try w.writeAll(",\"pairing_qr\":");
    if (show_pairing_qr) {
        var qr_buf: [256]u8 = undefined;
        const qr_url = s.pairingQrUrl(&qr_buf);
        try writeQrPayload(w, qr_url);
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
    var row_buf: [state_mod.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    const rows = s.settingsRows(&row_buf);
    const focused_row = s.focusedSettingsRow();
    const opt_idx = if (s.focus_zone == .settings_options)
        s.settings_option_idx
    else
        s.settingsActiveOptionIndex(focused_row);

    try w.print("{{\"tab\":{d},\"row_idx\":{d},\"option_idx\":{d},\"options_focused\":", .{
        @backingInt(s.settings_tab),
        s.settings_idx,
        opt_idx,
    });
    try jbool(w, s.focus_zone == .settings_options);
    try w.writeAll(",\"reset_armed\":");
    try jbool(w, s.settings_reset_armed);
    try w.writeAll(",\"tabs\":[");
    for (0..types.SettingsTab.count) |i| {
        if (i > 0) try w.writeByte(',');
        const tab: types.SettingsTab = @fromBackingInt(@intCast(i));
        try w.print("{{\"id\":{d},\"label\":", .{i});
        try jstr(w, tab.label());
        try w.writeByte('}');
    }
    try w.writeAll("],\"rows\":[");
    for (rows, 0..) |row, i| {
        if (i > 0) try w.writeByte(',');
        var vbuf: [48]u8 = undefined;
        try w.writeAll("{\"id\":");
        try jstr(w, @tagName(row));
        try w.writeAll(",\"label\":");
        try jstr(w, settingsRowLabel(row));
        try w.writeAll(",\"group\":");
        try jopt(w, row.groupHeader());
        try w.writeAll(",\"kind\":");
        try jstr(w, settingsRowKind(row));
        try w.writeAll(",\"tucked\":");
        try jbool(w, settingsRowTucked(row));
        try w.writeAll(",\"toggled\":");
        if (settingsRowToggleState(s, row)) |on| try jbool(w, on) else try w.writeAll("null");
        try w.writeAll(",\"armed\":");
        try jbool(w, row == .reset_settings and s.settings_reset_armed);
        if (row == .service_status and s.service_status.pip) {
            try w.writeAll(",\"warning\":");
            try jstr(w, if (s.service_status.critical) "expired" else "attention");
        }
        try w.writeAll(",\"value\":");
        try jstr(w, settingsRowValue(s, row, &vbuf));
        try w.writeByte('}');
    }
    try w.writeAll("],\"inspector\":");
    try writeSettingsInspector(s, focused_row, w);
    // Brain release status for the About inspector; `latest` is non-null only when the Brain
    // reports a newer release (same rule as the Clay About row).
    try w.writeAll(",\"brain_update\":{\"current\":");
    try jopt(w, if (s.brain_update.current().len > 0) s.brain_update.current() else null);
    try w.writeAll(",\"latest\":");
    try jopt(w, s.brain_update.notice());
    try w.writeAll("}}");
}

fn settingsRowLabel(row: types.SettingsRowId) []const u8 {
    return switch (row) {
        .audio_output => "Audio output",
        .volume_leveling => "Volume leveling",
        .audio_lang => "Preferred audio",
        .nav_sound => "Navigation sound",
        .seek_step => "Seek step",
        .auto_play_next => "Auto-play next episode",
        .skip_segments => "Skip intros & recaps",
        .chapters => "Chapters",
        .match_frame_rate => "Match frame rate",
        .audio_delay_ms => "Audio delay",
        .frame_rate_delay_secs => "Pause after switch",
        .owned_only => "Owned only",
        .instant_trailer => "Instant trailer previews",
        .trailer_sound => "Trailer sound",
        .reduced_motion => "Reduced motion",
        .lights_out => "Lights out",
        .sub_default => "Default subtitles",
        .sub_lang => "Preferred language",
        .sub_translate_foreign => "Translate foreign dialogue",
        .sub_style => "Subtitle style",
        .sub_opacity => "Plate opacity",
        .sub_color => "Text color",
        .sub_size => "Subtitle size",
        .sub_position => "Vertical position",
        .sub_stream_styling => "Stream styling",
        .sub_speaker_sfx => "Speaker & SFX styling",
        .phone_pairing => "Phone Remote & pairing",
        .brain_address => "Brain address",
        .reconnect_brain => "Reconnect to Brain",
        .refresh_library => "Refresh library",
        .default_felt => "Default felt",
        .adaptive_color => "Adaptive color",
        .poster_size => "Poster size",
        .hide_watched => "Hide watched",
        .blur_unwatched => "Blur unwatched episodes",
        .wrestling_section => "Wrestling",
        .device_codecs => "Device & codecs",
        .service_status => "Service status",
        .about_velvet => "About Velvet",
        .clear_cache => "Clear local cache",
        .reset_settings => "Reset settings",
    };
}

fn settingsRowValue(s: *const AppState, row: types.SettingsRowId, buf: *[48]u8) []const u8 {
    return switch (row) {
        .audio_output => if (s.audio_output == .auto and s.runtime.resolved_audio_output != .auto)
            std.fmt.bufPrint(buf, "Auto · {s}", .{s.runtime.resolved_audio_output.shortLabel()}) catch "Auto"
        else
            s.audio_output.label(),
        .volume_leveling => if (s.volume_leveling_enabled) "On" else "Off",
        .audio_lang => s.audio_lang.label(),
        .nav_sound => s.nav_sound.label(),
        .seek_step => s.seek_step.label(),
        .auto_play_next => if (s.auto_play_next_enabled) "On" else "Off",
        .skip_segments => s.skip_segments_mode.label(),
        .chapters => if (s.chapters_enabled) "On" else "Off",
        .owned_only => if (s.owned_only) "On" else "Off",
        .audio_delay_ms => std.fmt.bufPrint(buf, "{d} ms", .{s.audio_delay_ms}) catch "",
        .frame_rate_delay_secs => if (s.frame_rate_delay_secs == 0) "Off" else std.fmt.bufPrint(buf, "{d} s", .{s.frame_rate_delay_secs}) catch "",
        .match_frame_rate => if (s.match_frame_rate) "On" else "Off",
        .instant_trailer => if (s.instant_trailer_enabled) "On" else "Off",
        .trailer_sound => if (s.trailer_sound_enabled) "On" else "Off",
        .reduced_motion => if (s.reduced_motion) "On" else "Off",
        .lights_out => s.lights_out.formatValue(buf),
        .sub_default => s.subtitle_default.label(),
        .sub_lang => s.subtitle_lang.label(),
        .sub_translate_foreign => if (s.sub_translate_foreign) "Auto" else "Off",
        .sub_style => s.subtitle_style.label(),
        .sub_opacity => s.subtitle_opacity.label(),
        .sub_color => s.subtitle_color.label(),
        .sub_size => s.subtitle_size.label(),
        .sub_position => s.subtitle_position.label(),
        .sub_stream_styling => s.stream_styling.label(),
        .sub_speaker_sfx => if (s.speaker_sfx_styling) "On" else "Off",
        .phone_pairing => "Open pairing",
        .brain_address => if (s.runtime.brain_source.isManual()) "Set by hand" else "Automatic",
        .reconnect_brain => brainStatusLabel(s),
        .refresh_library => "Refresh",
        .default_felt => s.default_felt_dye.label(),
        .adaptive_color => if (s.adaptive_color) "On" else "Off",
        .poster_size => s.poster_size.label(),
        .hide_watched => if (s.hide_watched) "On" else "Off",
        .blur_unwatched => if (s.blur_unwatched_episodes) "On" else "Off",
        .wrestling_section => if (s.wrestling_enabled) "On" else "Off",
        .device_codecs => s.runtime.deviceModel(),
        .service_status => s.service_status.summary,
        .about_velvet => if (s.brain_update.notice() != null)
            "Update available"
        else
            std.fmt.bufPrint(buf, "v{s}", .{s.runtime.appVersion()}) catch "",
        .clear_cache => "Clear",
        .reset_settings => if (s.settings_reset_armed) "Confirm reset" else "Restore",
    };
}

fn writeSearch(s: *const AppState, w: anytype) !void {
    if (s.section != .search) {
        try w.writeAll("null");
        return;
    }
    try w.writeAll("{\"query\":");
    try jstr(w, s.search_query_buf[0..s.search_query_len]);
    try w.print(",\"key_idx\":{d},\"filter\":{d},\"hop_idx\":{d},\"hops\":[", .{
        s.search_key_idx,
        @backingInt(s.search_filter),
        s.search_hop_idx,
    });
    for (s.searchHops(), 0..) |hop, i| {
        if (i > 0) try w.writeByte(',');
        try w.writeAll("{\"role\":");
        try jstr(w, hop.role.caption());
        try w.writeAll(",\"name\":");
        try jstr(w, hop.name());
        try w.writeByte('}');
    }
    try w.writeAll("],\"results\":[");
    var total_count: usize = 0;
    if (s.activeRail()) |rail| {
        var n: usize = 0;
        for (rail.items) |*it| {
            if (!s.search_filter.matches(it.kind)) continue;
            total_count += 1;
            if (n == SEARCH_CARD_LIMIT) continue;
            if (n > 0) try w.writeByte(',');
            try writeCard(w, it);
            n += 1;
        }
    }
    try w.print("],\"total_count\":{d}}}", .{total_count});
}

fn writeWall(s: *const AppState, w: anytype) !void {
    if (s.screen_mode != .connection_wall) {
        try w.writeAll("null");
        return;
    }
    const conn_name = s.wall.want.name();
    const title = if (conn_name.len > 0) conn_name else s.wall.origin_title.get();
    try w.writeAll("{\"title\":");
    try jstr(w, title);
    try w.writeAll(",\"role\":");
    try jstr(w, s.wall.want.role.caption());
    try w.writeAll(",\"origin_title\":");
    try jstr(w, s.wall.origin_title.get());
    try w.writeAll(",\"origin_id\":");
    try jstr(w, s.wall.origin.get());
    try w.writeAll(",\"has_data\":");
    try jbool(w, s.wall.data != null);
    try w.print(",\"cols\":{d},\"poster_size\":", .{s.wallColumns()});
    try jstr(w, s.poster_size.wire());
    try w.print(",\"focus_idx\":{d},\"strip_active\":{d},\"strip_focus\":{d},\"strip\":[", .{
        s.wall.focus_idx,
        s.wall.strip_active,
        s.wall.strip_focus,
    });
    for (0..s.wall.strip_count) |i| {
        if (i > 0) try w.writeByte(',');
        const c = &s.wall.strip[i];
        try w.writeAll("{\"role\":");
        try jstr(w, c.role.caption());
        try w.writeAll(",\"name\":");
        try jstr(w, c.name());
        try w.writeByte('}');
    }
    try w.writeAll("],\"items\":[");
    for (s.wall.items(), 0..) |*it, i| {
        if (i > 0) try w.writeByte(',');
        try writeCard(w, it);
    }
    try w.writeAll("]}");
}
