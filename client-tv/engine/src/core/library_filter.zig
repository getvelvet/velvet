//! Quick Library filters: what the viewer asked for, what the open tab can be narrowed by
//! (`GET /api/v1/library/facets`), and the menu both renderers draw from the same rows.
//! The Brain does the filtering. The TV only keeps the picks and sends them with the feed.
const std = @import("std");
const wire = @import("kiln-core").json.cursor;
const types = @import("types.zig");
const Text = @import("household.zig").Text;
const Allocator = std.mem.Allocator;

/// A longer id would not fit the feed key whole. Such a tab or shelf is left out, never cut short.
pub const TAB_ID_BYTES = 128;

/// The Library tab a feed or a list of facets belongs to, as in `library:<scope>` and `section=<scope>`.
pub const Scope = union(enum) {
    all,
    movies,
    tv,
    anime,
    collections,
    /// A library with a tab of its own, by its id.
    custom: Text(TAB_ID_BYTES),
    /// A smart playlist under Collections, by its id.
    shelf: Text(TAB_ID_BYTES),

    const CUSTOM = "custom:";
    const SHELF = "shelf:";
    pub const WIRE_BYTES = CUSTOM.len + TAB_ID_BYTES; // the longer of the two

    pub fn wireName(self: *const Scope, buf: *[WIRE_BYTES]u8) []const u8 {
        return switch (self.*) {
            .custom => |*id| std.fmt.bufPrint(buf, CUSTOM ++ "{s}", .{id.get()}) catch unreachable,
            .shelf => |*id| std.fmt.bufPrint(buf, SHELF ++ "{s}", .{id.get()}) catch unreachable,
            else => @tagName(self.*),
        };
    }

    fn parse(s: []const u8) ?Scope {
        if (std.mem.startsWith(u8, s, CUSTOM)) {
            const id = s[CUSTOM.len..];
            return if (validTabId(id)) customTab(id) else null;
        }
        if (std.mem.startsWith(u8, s, SHELF)) {
            const id = s[SHELF.len..];
            return if (validTabId(id)) playlist(id) else null;
        }
        inline for (.{ .all, .movies, .tv, .anime, .collections }) |fixed| {
            if (std.mem.eql(u8, s, @tagName(fixed))) return fixed;
        }
        return null;
    }

    pub fn customTab(id: []const u8) Scope {
        var out = Scope{ .custom = .{} };
        out.custom.set(id);
        return out;
    }

    pub fn playlist(id: []const u8) Scope {
        var out = Scope{ .shelf = .{} };
        out.shelf.set(id);
        return out;
    }

    pub fn eql(a: ?Scope, b: ?Scope) bool {
        const x = &(a orelse return b == null);
        const y = &(b orelse return false);
        if (std.meta.activeTag(x.*) != std.meta.activeTag(y.*)) return false;
        return switch (x.*) {
            .custom => |*id| std.mem.eql(u8, id.get(), y.custom.get()),
            .shelf => |*id| std.mem.eql(u8, id.get(), y.shelf.get()),
            else => true,
        };
    }
};

/// An id with a colon would read as another feed.
pub fn validTabId(id: []const u8) bool {
    return id.len > 0 and id.len <= TAB_ID_BYTES and std.mem.findScalar(u8, id, ':') == null;
}

pub const Watch = enum {
    all,
    unwatched,
    in_progress,

    pub fn label(self: Watch) []const u8 {
        return switch (self) {
            .all => "All",
            .unwatched => "Unwatched",
            .in_progress => "In Progress",
        };
    }
};

/// A filter picked from one of the facet lists.
pub const Pick = enum { genre, tag, source };
const PICKS = std.enums.values(Pick);

/// The Brain keeps genres to 64 bytes and .nfo tags to 128. A longer value is never offered:
/// cut short, it would ask for something no title has.
pub const VALUE_BYTES = 256;
/// Far more than anyone walks through with a remote.
pub const OPTION_LIMIT = 256;

pub const Option = struct {
    value: []u8,
    /// Empty when the value is its own label.
    label: []u8 = &.{},

    fn text(self: *const Option) []const u8 {
        return if (self.label.len > 0) self.label else self.value;
    }
};

pub const Facets = struct {
    scope: ?Scope = null,
    lists: std.EnumArray(Pick, []Option) = .initFill(&.{}),

    pub fn deinit(self: *Facets, a: Allocator) void {
        for (&self.lists.values) |list| freeOptions(a, list);
        self.* = .{};
    }

    /// A list earns its row with something to choose: one source is the whole Library.
    fn offered(self: *const Facets, pick: Pick) []const Option {
        const list = self.lists.get(pick);
        return if (list.len > @as(usize, if (pick == .source) 1 else 0)) list else &.{};
    }
};

fn freeOptions(a: Allocator, list: []const Option) void {
    for (list) |opt| {
        a.free(opt.value);
        a.free(opt.label);
    }
    a.free(list);
}

fn optionText(r: *wire.Cursor) ![]u8 {
    const s = try r.text();
    return if (s.len > VALUE_BYTES) &.{} else s.dupe(r.a);
}

fn readOptions(r: *wire.Cursor, comptime keyed: bool) ![]Option {
    if (!try r.begin('[')) return &.{};
    var list: std.ArrayList(Option) = .empty;
    errdefer {
        for (list.items) |opt| {
            r.a.free(opt.value);
            r.a.free(opt.label);
        }
        list.deinit(r.a);
    }
    var arr = wire.Array{};
    while (try r.nextElement(&arr)) {
        if (list.items.len == OPTION_LIMIT) {
            try r.skip();
            continue;
        }
        // Appended before it is filled, so an error anywhere frees it with the list.
        try list.append(r.a, .{ .value = &.{} });
        const opt = &list.items[list.items.len - 1];
        if (!keyed) {
            opt.value = try optionText(r);
        } else if (try r.begin('{')) {
            var obj = wire.Object{};
            defer obj.deinit(r.a);
            while (try r.field(enum { id, label }, &obj)) |key| switch (key) {
                .id => opt.value = try optionText(r),
                .label => opt.label = try optionText(r),
            };
        }
        if (opt.value.len == 0) {
            r.a.free(opt.label);
            list.items.len -= 1;
        }
    }
    return list.toOwnedSlice(r.a);
}

pub fn parseFacets(a: Allocator, bytes: []const u8) !Facets {
    var r = wire.Cursor{ .a = a, .rest = bytes };
    r.space();
    if (!try r.begin('{')) return error.InvalidLibraryFacets;
    var out = Facets{};
    errdefer out.deinit(a);
    var obj = wire.Object{};
    defer obj.deinit(a);
    while (try r.field(enum { section, genres, tags, sources }, &obj)) |key| switch (key) {
        .section => {
            const s = try r.text();
            var buf: [Scope.WIRE_BYTES]u8 = undefined;
            out.scope = Scope.parse(if (s.len <= buf.len) try s.view(&buf) else "");
        },
        .genres => out.lists.set(.genre, try readOptions(&r, false)),
        .tags => out.lists.set(.tag, try readOptions(&r, false)),
        .sources => out.lists.set(.source, try readOptions(&r, true)),
    };
    try r.finish();
    if (out.scope == null) return error.InvalidLibraryFacets;
    return out;
}

/// Lowercases the scripts genres and tags are mostly written in: Latin, Greek and Cyrillic.
fn fold(c: u21) u21 {
    return switch (c) {
        'A'...'Z', 0xC0...0xD6, 0xD8...0xDE, 0x391...0x3A1, 0x3A3...0x3A9, 0x410...0x42F => c + 32,
        0x400...0x40F => c + 80,
        0x100...0x12F, 0x14A...0x177 => c | 1,
        else => c,
    };
}

/// The Brain matches genres and tags whatever their case, so tabs may spell one differently.
pub fn sameLabel(a: []const u8, b: []const u8) bool {
    if (std.mem.eql(u8, a, b)) return true;
    var left = (std.unicode.Utf8View.init(a) catch return false).iterator();
    var right = (std.unicode.Utf8View.init(b) catch return false).iterator();
    while (left.nextCodepoint()) |c| {
        if (fold(c) != fold(right.nextCodepoint() orelse return false)) return false;
    }
    return right.nextCodepoint() == null;
}

pub const Row = enum(u8) {
    status,
    genre,
    tag,
    source,
    clear,

    pub fn title(self: Row) []const u8 {
        return switch (self) {
            .status => "STATUS",
            .genre => "GENRE",
            .tag => "TAG",
            .source => "SOURCE",
            .clear => "Clear filters",
        };
    }

    fn pick(self: Row) ?Pick {
        return switch (self) {
            .genre => .genre,
            .tag => .tag,
            .source => .source,
            .status, .clear => null,
        };
    }
};
pub const ROWS = std.enums.values(Row);

/// One pointer index names both the row and the option: `row * ROW_STRIDE + option`.
pub const ROW_STRIDE = 1024;
comptime {
    // "All" and a pick the list does not have come on top of the list itself.
    std.debug.assert(OPTION_LIMIT + 2 <= ROW_STRIDE);
}

pub const LibraryFilter = struct {
    watch: Watch = .all,
    /// An empty value asks for nothing.
    picks: std.EnumArray(Pick, Text(VALUE_BYTES)) = .initFill(.{}),
    /// A source is picked by id and shown by name.
    source_label: Text(VALUE_BYTES) = .{},
    facets: Facets = .{},
    /// The tab whose facets are on their way.
    pending: ?Scope = null,
    pending_secs: f32 = 0,

    open: bool = false,
    row: Row = .status,
    cols: std.EnumArray(Row, usize) = .initFill(0),

    /// Forgets everything: another viewer may see neither the picks nor the lists.
    pub fn reset(self: *LibraryFilter, a: Allocator) void {
        self.facets.deinit(a);
        self.* = .{};
    }

    pub fn picked(self: *const LibraryFilter, pick: Pick) []const u8 {
        return self.picks.getPtrConst(pick).get();
    }

    pub fn hasPicks(self: *const LibraryFilter) bool {
        for (PICKS) |pick| {
            if (self.picked(pick).len > 0) return true;
        }
        return false;
    }

    pub fn count(self: *const LibraryFilter) usize {
        var n: usize = @intFromBool(self.watch != .all);
        for (PICKS) |pick| n += @intFromBool(self.picked(pick).len > 0);
        return n;
    }

    pub fn active(self: *const LibraryFilter) bool {
        return self.count() > 0;
    }

    fn pickLabel(self: *const LibraryFilter, pick: Pick) []const u8 {
        return if (pick == .source and self.source_label.len > 0) self.source_label.get() else self.picked(pick);
    }

    /// `Filter`, the one thing filtered by, or `2 filters`.
    pub fn pillLabel(self: *const LibraryFilter, buf: []u8) []const u8 {
        const n = self.count();
        if (n == 0) return "Filter";
        if (n > 1) return std.fmt.bufPrint(buf, "{d} filters", .{n}) catch "Filters";
        for (PICKS) |pick| {
            if (self.picked(pick).len > 0) return self.pickLabel(pick);
        }
        return self.watch.label();
    }

    pub fn clear(self: *LibraryFilter) void {
        self.watch = .all;
        self.picks = .initFill(.{});
        self.source_label = .{};
        self.row = .status;
        self.cols = .initFill(0);
    }

    // ---- Facets

    /// Takes the lists of the open tab and drops what it has none of. Returns whether a pick went.
    pub fn install(self: *LibraryFilter, a: Allocator, next: Facets) bool {
        self.facets.deinit(a);
        self.facets = next;
        self.pending = null;
        var dropped = false;
        for (PICKS) |pick| {
            const value = self.picks.getPtr(pick);
            if (value.len == 0) continue;
            for (self.facets.offered(pick)) |*opt| {
                const same = if (pick == .source) std.mem.eql(u8, opt.value, value.get()) else sameLabel(opt.value, value.get());
                if (!same) continue;
                value.set(opt.value);
                if (pick == .source) self.source_label.set(opt.text());
                break;
            } else {
                value.* = .{};
                if (pick == .source) self.source_label = .{};
                dropped = true;
            }
        }
        self.resettle();
        return dropped;
    }

    /// Lets go of the lists of a tab the viewer has left.
    pub fn dropFacets(self: *LibraryFilter, a: Allocator) void {
        self.facets.deinit(a);
        self.resettle();
    }

    // ---- Menu

    fn parkCursors(self: *LibraryFilter) void {
        for (ROWS) |row| self.cols.set(row, self.selected(row));
    }

    /// The lists moved under the cursors: each goes back to what its row has picked.
    fn resettle(self: *LibraryFilter) void {
        self.parkCursors();
        self.leaveEmptyRow();
    }

    fn leaveEmptyRow(self: *LibraryFilter) void {
        if (self.optionCount(self.row) == 0) self.row = .status;
    }

    pub fn openMenu(self: *LibraryFilter) void {
        self.open = true;
        self.row = .status;
        self.parkCursors();
    }

    /// Index of the picked value in its list, or null while the list does not have it
    /// (the facets of a new tab are still on their way, or never came).
    fn listedAt(self: *const LibraryFilter, pick: Pick) ?usize {
        for (self.facets.offered(pick), 0..) |*opt, i| {
            if (std.mem.eql(u8, opt.value, self.picked(pick))) return i;
        }
        return null;
    }

    /// Options in a row, `All` included. Zero hides the row.
    pub fn optionCount(self: *const LibraryFilter, row: Row) usize {
        const pick = row.pick() orelse return switch (row) {
            .status => std.enums.values(Watch).len,
            else => @intFromBool(self.active()),
        };
        const unlisted = self.picked(pick).len > 0 and self.listedAt(pick) == null;
        const n = self.facets.offered(pick).len + @intFromBool(unlisted);
        return if (n > 0) n + 1 else 0;
    }

    pub fn optionLabel(self: *const LibraryFilter, row: Row, i: usize) []const u8 {
        const pick = row.pick() orelse return if (row == .status) @as(Watch, @fromBackingInt(@intCast(i))).label() else row.title();
        if (i == 0) return "All";
        const list = self.facets.offered(pick);
        return if (i <= list.len) list[i - 1].text() else self.pickLabel(pick);
    }

    /// The option in effect.
    pub fn selected(self: *const LibraryFilter, row: Row) usize {
        const pick = row.pick() orelse return if (row == .status) @backingInt(self.watch) else 0;
        if (self.picked(pick).len == 0) return 0;
        return (self.listedAt(pick) orelse self.facets.offered(pick).len) + 1;
    }

    pub fn focusedIdx(self: *const LibraryFilter) usize {
        return self.cols.get(self.row);
    }

    pub fn focus(self: *LibraryFilter, row: Row, i: usize) bool {
        if (i >= self.optionCount(row)) return false;
        self.row = row;
        self.cols.set(row, i);
        return true;
    }

    pub fn moveRow(self: *LibraryFilter, down: bool) void {
        var at: usize = @backingInt(self.row);
        while (if (down) at + 1 < ROWS.len else at > 0) {
            if (down) at += 1 else at -= 1;
            if (self.optionCount(ROWS[at]) > 0) {
                self.row = ROWS[at];
                return;
            }
        }
    }

    pub fn moveOption(self: *LibraryFilter, right: bool) void {
        const at = self.focusedIdx();
        _ = self.focus(self.row, if (right) at + 1 else at -| 1);
    }

    /// OK on the focused option. Returns whether the filters changed.
    pub fn choose(self: *LibraryFilter) bool {
        const i = self.focusedIdx();
        if (self.row != .clear and i == self.selected(self.row)) return false;
        if (self.row.pick()) |pick| {
            const value = self.picks.getPtr(pick);
            value.* = .{};
            if (pick == .source) self.source_label = .{};
            const list = self.facets.offered(pick);
            if (i > 0 and i <= list.len) {
                value.set(list[i - 1].value);
                if (pick == .source) self.source_label.set(list[i - 1].text());
            }
        } else if (self.row == .status) {
            self.watch = @fromBackingInt(@intCast(i));
        } else {
            self.clear();
        }
        // A pick its list did not have was all that kept the row there.
        self.leaveEmptyRow();
        return true;
    }

    /// `,"watch":"unwatched","genre":"Noir"` for `load_feed`. What is not filtered by stays out.
    pub fn writeParams(self: *const LibraryFilter, w: *std.Io.Writer) !void {
        if (self.watch != .all) try w.print(",\"watch\":\"{s}\"", .{@tagName(self.watch)});
        for (PICKS) |pick| {
            if (self.picked(pick).len == 0) continue;
            try w.print(",\"{s}\":", .{@tagName(pick)});
            try std.json.Stringify.encodeJsonString(self.picked(pick), .{}, w);
        }
    }
};
