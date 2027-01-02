const std = @import("std");
const dye = @import("dye.zig");
const types = @import("types.zig");
const clock = @import("clock.zig");
const library_filter = @import("library_filter.zig");
const payloads = @import("json_payloads.zig");
const wire = @import("kiln-core").json.cursor;

const JsonScanner = @import("kiln-core").json.scan.Scanner;
const Cursor = wire.Cursor;
const Object = wire.Object;
const Array = wire.Array;
const Error = wire.Error;
const Allocator = std.mem.Allocator;

pub const parseHomeSnapshot = payloads.parseHomeSnapshot;
pub const parseFeedPage = payloads.parseFeedPage;
pub const parseSeriesPayload = payloads.parseSeriesPayload;
pub const parseStreamResolveResponse = payloads.parseStreamResolveResponse;

fn start(a: Allocator, bytes: []const u8, comptime invalid: anyerror) !Cursor {
    var r = Cursor{ .a = a, .rest = bytes };
    r.space();
    if (!try r.begin('{')) {
        try r.finish();
        return invalid;
    }
    return r;
}

fn optTag(r: *Cursor, comptime T: type, comptime parse: fn ([]const u8) ?T) Error!?T {
    const s = try r.text();
    if (s.len == 0 or s.len > 32) return null;
    var buf: [32]u8 = undefined;
    return parse(try s.view(&buf));
}

fn putBuf(r: *Cursor, rt: *types.RuntimeInfo, comptime set: fn (*types.RuntimeInfo, []const u8) void, skip_empty: bool) Error!void {
    const s = try r.text();
    if (skip_empty and s.len == 0) return;
    if (s.raw.len == s.len) {
        set(rt, s.raw);
        return;
    }
    const owned = try s.dupe(r.a);
    defer r.a.free(owned);
    set(rt, owned);
}

fn copyVersion(r: *Cursor, out: *types.BrainUpdate, current: bool) Error!void {
    const s = try r.text();
    if (s.raw.len == s.len) {
        if (current) out.setCurrent(s.raw) else out.setLatest(s.raw);
        return;
    }
    const owned = try s.dupe(r.a);
    defer r.a.free(owned);
    if (current) out.setCurrent(owned) else out.setLatest(owned);
}

/// `std.json` keeps `-0` as a float, so only a genuine integer updates Lights out.
fn jsonInt(r: *Cursor) Error!?i64 {
    const s = r.rest;
    var i: usize = 0;
    if (s.len != 0 and s[0] == '-') i = 1;
    if (i >= s.len or s[i] < '0' or s[i] > '9') {
        try r.skip();
        return null;
    }
    if (s[0] == '-' and s[i] == '0' and (i + 1 >= s.len or s[i + 1] < '0' or s[i + 1] > '9')) {
        try r.skip();
        return null;
    }
    var j = i + 1;
    while (j < s.len and s[j] >= '0' and s[j] <= '9') j += 1;
    if (j < s.len and (s[j] == '.' or s[j] == 'e' or s[j] == 'E')) {
        try r.skip();
        return null;
    }
    return r.signed(i64);
}

fn castU16(r: *Cursor) Error!?u16 {
    const n = try r.uint(u64, std.math.maxInt(u64)) orelse return null;
    return std.math.cast(u16, n);
}

fn fallback(a: Allocator, s: *[]u8, comptime lit: []const u8) Error!void {
    if (s.len == 0) s.* = try a.dupe(u8, lit);
}

fn acceptDocument(a: Allocator, bytes: []const u8) !void {
    var r = Cursor{ .a = a, .rest = bytes };
    r.space();
    try r.skip();
    try r.finish();
}

fn tokenize(a: Allocator, bytes: []const u8) !void {
    var arena = std.heap.ArenaAllocator.init(a);
    defer arena.deinit();
    const temp = arena.allocator();
    var scanner = JsonScanner{ .bytes = bytes };
    defer scanner.deinit(temp);
    while (true) {
        if (try scanner.nextAllocMax(temp, .alloc_if_needed, bytes.len) == .end_of_document) return;
    }
}

test "complete-input tokenizer keeps JSON grammar and Unicode validation" {
    const a = std.testing.allocator;
    const invalid = [_][]const u8{
        "",         "{",           "[1,]",           "{\"a\": [],}",  "{\"a\" 1}",   "[{} {}]",             "{\"a\":falsex}",
        "[01]",     "[-01]",       "[+1]",           "[1.]",          "[1e+]",       "[tru]",               "false false",
        "null\x00", "[\"bad\t\"]", "[\"\xc0\xaf\"]", "[\"\\uD800\"]", "[\"\\x20\"]", "[\"no closing quote", "{\"a\":1,\"\\u0061\":2}",
    };
    for (invalid) |input| {
        if (acceptDocument(a, input)) |_| return error.AcceptedMalformedJson else |_| {}
    }
    const valid = " { \"\\u0061\" : [ null, {}, [], -0, 1.5e+2, \"Café\\n\\uD83D\\uDE00\" ] } \t\r\n";
    try tokenize(a, valid);
    var r = Cursor{ .a = a, .rest = valid };
    r.space();
    try std.testing.expect(try r.begin('{'));
    var obj = Object{};
    defer obj.deinit(a);
    var saw = false;
    while (try r.field(enum { a }, &obj)) |_| {
        saw = true;
        try std.testing.expect(try r.begin('['));
        var arr = Array{};
        try std.testing.expect(try r.nextElement(&arr));
        try r.skip();
        try std.testing.expect(try r.nextElement(&arr));
        try r.skip();
        try std.testing.expect(try r.nextElement(&arr));
        try r.skip();
        try std.testing.expect(try r.nextElement(&arr));
        const neg0 = (try r.real()).?;
        try std.testing.expectEqual(@as(u64, @bitCast(@as(f64, -0.0))), @as(u64, @bitCast(neg0)));
        try std.testing.expect(try r.nextElement(&arr));
        try std.testing.expectEqual(@as(f64, 150), (try r.real()).?);
        try std.testing.expect(try r.nextElement(&arr));
        var buf: [16]u8 = undefined;
        try std.testing.expectEqualStrings("Café\n😀", try (try r.text()).view(&buf));
        try std.testing.expect(!try r.nextElement(&arr));
    }
    try r.finish();
    try std.testing.expect(saw);
    const nest = comptime blk: {
        const open: [64]u8 = @splat('[');
        const close: [64]u8 = @splat(']');
        break :blk open ++ "{}" ++ close;
    };
    try acceptDocument(a, nest);
    try tokenize(a, nest);
}

fn parseFixedDigits(s: []const u8) ?u32 {
    if (s.len == 0) return null;
    var acc: u32 = 0;
    for (s) |ch| {
        if (ch < '0' or ch > '9') return null;
        acc = acc * 10 + @as(u32, ch - '0');
    }
    return acc;
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|+HH:MM|-HH:MM)`) into UTC Unix epoch seconds.
pub fn parseRfc3339Epoch(s: []const u8) ?i64 {
    if (s.len < 20) return null;
    if (s[4] != '-' or s[7] != '-') return null;
    if (s[10] != 'T' and s[10] != 't' and s[10] != ' ') return null;
    if (s[13] != ':' or s[16] != ':') return null;

    const year_u = parseFixedDigits(s[0..4]) orelse return null;
    const month_u = parseFixedDigits(s[5..7]) orelse return null;
    const day_u = parseFixedDigits(s[8..10]) orelse return null;
    const hour_u = parseFixedDigits(s[11..13]) orelse return null;
    const min_u = parseFixedDigits(s[14..16]) orelse return null;
    const sec_u = parseFixedDigits(s[17..19]) orelse return null;

    if (month_u < 1 or month_u > 12) return null;
    if (day_u < 1 or day_u > 31) return null;
    if (hour_u > 23 or min_u > 59 or sec_u > 60) return null;

    var pos: usize = 19;
    if (pos < s.len and s[pos] == '.') {
        pos += 1;
        const frac_start = pos;
        while (pos < s.len and s[pos] >= '0' and s[pos] <= '9') : (pos += 1) {}
        if (pos == frac_start) return null;
    }

    if (pos >= s.len) return null;
    var tz_offset_secs: i64 = 0;
    if (s[pos] == 'Z' or s[pos] == 'z') {
        if (pos + 1 != s.len) return null;
    } else if (s[pos] == '+' or s[pos] == '-') {
        const sign: i64 = if (s[pos] == '+') 1 else -1;
        pos += 1;
        if (pos + 5 != s.len or s[pos + 2] != ':') return null;
        const tz_h = parseFixedDigits(s[pos .. pos + 2]) orelse return null;
        const tz_m = parseFixedDigits(s[pos + 3 .. pos + 5]) orelse return null;
        if (tz_h > 23 or tz_m > 59) return null;
        tz_offset_secs = sign * (@as(i64, tz_h) * 3600 + @as(i64, tz_m) * 60);
    } else {
        return null;
    }

    const days = clock.daysFromCivil(@intCast(year_u), @intCast(month_u), @intCast(day_u));
    const sec_clamped: i64 = @intCast(@min(sec_u, 59));
    return days * 86400 + @as(i64, hour_u) * 3600 + @as(i64, min_u) * 60 + sec_clamped - tz_offset_secs;
}

/// Parses shell history remove/restore/external_remove notification JSON.
pub fn parseHistoryAction(a: Allocator, bytes: []const u8) !types.HistoryActionPayload {
    var r = try start(a, bytes, error.InvalidHistoryAction);
    var out = types.HistoryActionPayload{ .action = .remove, .media_id = &.{} };
    errdefer out.deinit(a);
    var action: ?types.HistoryActionKind = null;
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum { action, ok, media_id, removal_id, removed_rows, restored_rows, latest_progress, watched, saved, scope, season, episode, work_id, profiles, items, coverage, outcome, active_id, mode, reset, confirm_stop, parental_pin_configured, parental_pin_length, active_restricted, pin_error, retry_after, attempts_left, pin_length };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .action => action = try optTag(&r, types.HistoryActionKind, types.HistoryActionKind.fromStr),
        .profiles => try out.household.readProfiles(&r),
        .items => try out.household.readItems(&r),
        .coverage => try out.household.readCoverage(&r),
        .outcome => try out.household.outcome.read(&r),
        .active_id => try out.household.active_id.read(&r),
        .mode => out.household.mode = try @import("household.zig").Mode.read(&r),
        .reset => out.household.reset = try r.boolean() orelse false,
        .confirm_stop => out.household.confirm_stop = try r.boolean() orelse false,
        .parental_pin_configured => out.household.parental_pin_configured = try r.boolean() orelse false,
        .parental_pin_length => out.household.parental_pin_length = @import("household.zig").pinLength(try r.uint(u8, 255) orelse 4),
        .active_restricted => out.household.active_restricted = try r.boolean() orelse false,
        .pin_error => out.household.pin_error = try @import("household.zig").PinError.read(&r),
        .retry_after => out.household.retry_after = try r.uint(u32, std.math.maxInt(u32)),
        .attempts_left => out.household.attempts_left = try r.uint(u8, 255),
        .pin_length => out.household.pin_length = if (try r.uint(u8, 255)) |n| @import("household.zig").pinLength(n) else null,
        .ok => out.ok = (try r.boolean()) orelse false,
        .media_id => out.media_id = try r.string(),
        .removal_id => out.removal_id = try r.optString(),
        .removed_rows => out.removed_rows = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        .restored_rows => out.restored_rows = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        .latest_progress => out.latest_progress = try payloads.progress(&r),
        .watched => out.watched = (try r.boolean()) orelse false,
        .saved => out.saved = (try r.boolean()) orelse false,
        .scope => if (try optTag(&r, types.MarkWatchedScope, types.MarkWatchedScope.fromStr)) |scope| {
            out.scope = scope;
        },
        .season => out.season = try castU16(&r),
        .episode => out.episode = try castU16(&r),
        .work_id => out.work_id = try r.signed(i64),
    };
    try r.finish();
    out.action = action orelse return error.InvalidHistoryAction;
    return out;
}

const ConnKey = enum { role, kind, id, name, titles };

const Conn = struct {
    role: ?types.ConnectionRole = null,
    kind: wire.String = .{},
    id: wire.String = .{},
    name: wire.String = .{},
    titles: u32 = 0,

    fn take(self: *Conn, r: *Cursor, key: ConnKey) Error!void {
        switch (key) {
            .role => self.role = try optTag(r, types.ConnectionRole, types.ConnectionRole.fromWire),
            .kind => self.kind = try r.text(),
            .id => self.id = try r.text(),
            .name => self.name = try r.text(),
            .titles => self.titles = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        }
    }

    fn build(self: Conn, a: Allocator) Error!?types.ConnectionRef {
        const role = self.role orelse return null;
        if (self.kind.len == 0 or self.kind.len > 16 or self.id.len == 0 or self.id.len > 64 or self.name.len == 0) return null;
        var kind_buf: [16]u8 = undefined;
        var id_buf: [64]u8 = undefined;
        const name = try self.name.dupe(a);
        defer a.free(name);
        return types.ConnectionRef.init(role, try self.kind.view(&kind_buf), try self.id.view(&id_buf), name, self.titles);
    }
};

fn readConnections(r: *Cursor, out: []types.ConnectionRef) Error!usize {
    if (!try r.begin('[')) return 0;
    var arr = Array{};
    var n: usize = 0;
    while (try r.nextElement(&arr)) {
        if (n == out.len) {
            try r.skip();
            continue;
        }
        if (!try r.begin('{')) continue;
        var obj = Object{};
        defer obj.deinit(r.a);
        var c = Conn{};
        while (try r.field(ConnKey, &obj)) |key| try c.take(r, key);
        if (try c.build(r.a)) |ref| {
            out[n] = ref;
            n += 1;
        }
    }
    return n;
}

pub const ConnectionsPayload = struct {
    media_id_len: usize = 0,
    media_id_buf: [128]u8 = undefined,
    items: [types.MAX_DETAIL_CONNECTIONS]types.ConnectionRef = undefined,
    count: usize = 0,

    pub fn mediaId(self: *const ConnectionsPayload) []const u8 {
        return self.media_id_buf[0..self.media_id_len];
    }

    pub fn slice(self: *const ConnectionsPayload) []const types.ConnectionRef {
        return self.items[0..self.count];
    }
};

/// `GET /api/v1/media/{id}/connections`, wrapped by the shell as `{media_id, connections}`.
pub fn parseConnectionsPayload(a: Allocator, bytes: []const u8) !ConnectionsPayload {
    var r = try start(a, bytes, error.InvalidConnectionsPayload);
    var out = ConnectionsPayload{};
    var id: wire.String = .{};
    var obj = Object{};
    defer obj.deinit(a);
    while (try r.field(enum { media_id, connections }, &obj)) |key| switch (key) {
        .media_id => id = try r.text(),
        .connections => out.count = try readConnections(&r, &out.items),
    };
    try r.finish();
    if (id.len == 0 or id.len > out.media_id_buf.len) return error.InvalidConnectionsPayload;
    id.copy(out.media_id_buf[0..id.len]);
    out.media_id_len = id.len;
    return out;
}

/// `GET /api/v1/connections/{kind}/{id}` (`velvet_proto::ConnectionWall`).
pub fn parseConnectionWall(a: Allocator, bytes: []const u8) !types.ConnectionWallData {
    var r = try start(a, bytes, error.InvalidConnectionWall);
    var out = types.ConnectionWallData{};
    errdefer out.deinit(a);
    var conn = Conn{};
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum { role, kind, id, name, titles, total, watched, enriched, items };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .role => try conn.take(&r, .role),
        .kind => try conn.take(&r, .kind),
        .id => try conn.take(&r, .id),
        .name => try conn.take(&r, .name),
        .titles => try conn.take(&r, .titles),
        .total => out.total = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        .watched => out.watched = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        .enriched => out.enriched = (try r.boolean()) orelse false,
        .items => out.items = try payloads.items(&r),
    };
    try r.finish();
    out.conn = try conn.build(a) orelse return error.InvalidConnectionWall;
    return out;
}

/// Parses a shell-triggered Resume / Start Fresh prompt payload (or `{"close":true}`).
pub fn parseResumePrompt(a: Allocator, bytes: []const u8) !types.ResumePromptPayload {
    var r = try start(a, bytes, error.InvalidResumePrompt);
    var out = types.ResumePromptPayload{};
    errdefer out.deinit(a);
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum { close, media_id, title, subtitle, season, display_season, work_id, episode, stream_id, position_secs, duration_secs, percent };
    while (try r.field(Key, &obj)) |key| {
        if (out.close) {
            try r.skip();
            continue;
        }
        switch (key) {
            .close => out.close = (try r.boolean()) orelse false,
            .media_id => out.media_id = try r.optString(),
            .title => out.title = try r.optString(),
            .subtitle => out.subtitle = try r.optString(),
            .display_season => out.host.display_season = try r.strictU16(),
            .work_id => out.host.work_id = try r.signed(i64),
            .season => out.season = try r.uint(u16, 65535),
            .episode => out.episode = try r.uint(u16, 65535),
            .stream_id => out.stream_id = try r.optString(),
            .position_secs => out.position_secs = types.sanitizePosSecs((try r.real()) orelse 0),
            .duration_secs => out.duration_secs = if (try r.real()) |d| types.sanitizeDurSecs(d) else null,
            .percent => if (try r.real32()) |p| {
                out.percent = types.sanitizePercent(p);
            },
        }
    }
    try r.finish();
    if (out.close) {
        out.deinit(a);
        return .{ .close = true };
    }
    return out;
}

/// `custom_tabs` or `shelves` of the Library summary. One whose feed the engine could not name is left out.
fn libraryPlaces(r: *Cursor) Error![]types.LibraryPlace {
    if (!try r.begin('[')) return &.{};
    var list: std.ArrayList(types.LibraryPlace) = .empty;
    errdefer {
        for (list.items) |*tab| tab.deinit(r.a);
        list.deinit(r.a);
    }
    var arr = Array{};
    while (try r.nextElement(&arr)) {
        if (!try r.begin('{')) continue;
        const tab = try list.addOne(r.a);
        tab.* = .{};
        var row = Object{};
        defer row.deinit(r.a);
        while (try r.field(enum { id, label }, &row)) |key| switch (key) {
            .id => tab.id = try r.string(),
            .label => tab.label = try r.string(),
        };
        if (!library_filter.validTabId(tab.id)) {
            tab.deinit(r.a);
            list.items.len -= 1;
        } else if (tab.label.len == 0) {
            tab.label = try r.a.dupe(u8, tab.id);
        }
    }
    return list.toOwnedSlice(r.a);
}

/// Parses `velvet_proto::DiscoveryCatalog` (Genres & curated Lists per section, plus optional Library summary).
pub fn parseDiscovery(a: Allocator, bytes: []const u8) !types.DiscoveryCatalog {
    var r = try start(a, bytes, error.InvalidDiscovery);
    var list: std.ArrayList(types.DiscoveryCategory) = .empty;
    errdefer {
        for (list.items) |*cat| cat.deinit(a);
        list.deinit(a);
    }
    var library = types.LibraryDiscovery{};
    errdefer library.deinit(a);
    var obj = Object{};
    defer obj.deinit(a);
    var after_watching = false;
    while (try r.field(enum { categories, library, after_watching }, &obj)) |top_key| switch (top_key) {
        .after_watching => after_watching = (try r.boolean()) orelse false,
        .categories => {
            if (!try r.begin('[')) continue;
            var arr = Array{};
            while (try r.nextElement(&arr)) {
                if (!try r.begin('{')) continue;
                var row = Object{};
                defer row.deinit(a);
                var id: wire.String = .{};
                var label: wire.String = .{};
                var group: wire.String = .{};
                var section: wire.String = .{};
                while (try r.field(enum { id, label, group, section }, &row)) |key| switch (key) {
                    .id => id = try r.text(),
                    .label => label = try r.text(),
                    .group => group = try r.text(),
                    .section => section = try r.text(),
                };
                if (id.len == 0) continue;
                const cat = try list.addOne(a);
                cat.* = .{ .id = &.{}, .label = &.{}, .group = &.{}, .section = &.{} };
                cat.id = try id.dupe(a);
                cat.label = if (label.len == 0) try id.dupe(a) else try label.dupe(a);
                cat.group = if (group.len == 0) try a.dupe(u8, "genre") else try group.dupe(a);
                cat.section = if (section.len == 0) try a.dupe(u8, "movies") else try section.dupe(a);
            }
        },
        .library => {
            if (!try r.begin('{')) continue;
            var lib_obj = Object{};
            defer lib_obj.deinit(a);
            while (try r.field(enum { enabled, library_only, sections, custom_tabs, has_collections, shelves }, &lib_obj)) |lk| switch (lk) {
                .enabled => library.enabled = (try r.boolean()) orelse false,
                .library_only => library.library_only = (try r.boolean()) orelse false,
                .has_collections => library.has_collections = (try r.boolean()) orelse false,
                .custom_tabs => library.custom_tabs = try libraryPlaces(&r),
                .shelves => library.shelves = try libraryPlaces(&r),
                .sections => {
                    if (!try r.begin('[')) continue;
                    var sarr = Array{};
                    while (try r.nextElement(&sarr)) {
                        const s = try r.text();
                        if (s.len == 0 or s.len > 16) continue;
                        var sbuf: [16]u8 = undefined;
                        const view = try s.view(&sbuf);
                        if (std.mem.eql(u8, view, "movies")) {
                            library.has_movies = true;
                        } else if (std.mem.eql(u8, view, "tv")) {
                            library.has_tv = true;
                        } else if (std.mem.eql(u8, view, "anime")) {
                            library.has_anime = true;
                        }
                    }
                },
            };
        },
    };
    try r.finish();
    return .{ .categories = try list.toOwnedSlice(a), .library = library, .after_watching = after_watching };
}

/// Parses `velvet_proto::PairingInfo` JSON.
pub fn parsePairingInfo(a: Allocator, bytes: []const u8) !types.PairingInfo {
    var r = try start(a, bytes, error.InvalidPairingInfo);
    var info = types.PairingInfo{ .brain_name = &.{}, .lan_url = &.{}, .pair_code = &.{}, .remote_url = &.{} };
    errdefer info.deinit(a);
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum { brain_name, lan_url, tailscale_url, pair_code, remote_url };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .brain_name => info.brain_name = try r.string(),
        .lan_url => info.lan_url = try r.string(),
        .tailscale_url => info.tailscale_url = try r.optString(),
        .pair_code => info.pair_code = try r.string(),
        .remote_url => info.remote_url = try r.string(),
    };
    try r.finish();
    return info;
}

fn readSegment(r: *Cursor) Error!?types.SkipSegment {
    if (!try r.begin('{')) return null;
    var obj = Object{};
    defer obj.deinit(r.a);
    var kind: ?types.SegmentKind = null;
    var start_secs: ?f64 = null;
    var end_secs: ?f64 = null;
    var exact = false;
    while (try r.field(enum { kind, start, end, exact }, &obj)) |key| switch (key) {
        .kind => kind = try optTag(r, types.SegmentKind, types.SegmentKind.fromWire),
        .start => start_secs = try r.real(),
        .end => end_secs = try r.real(),
        .exact => exact = (try r.boolean()) orelse false,
    };
    const start_raw = start_secs orelse return null;
    const end_raw = end_secs orelse return null;
    const seg_kind = kind orelse return null;
    if (!std.math.isFinite(start_raw) or !std.math.isFinite(end_raw) or start_raw < 0.0 or end_raw <= start_raw) return null;
    const start_s: f32 = types.sanitizeSecs(@floatCast(start_raw));
    const end_s: f32 = types.sanitizeSecs(@floatCast(end_raw));
    if (end_s - start_s < 2.0) return null;
    return .{ .kind = seg_kind, .start_secs = start_s, .end_secs = end_s, .exact = exact };
}

fn readTicks(r: *Cursor, ticks: *[types.MAX_CHAPTER_TICKS]f32) Error!u8 {
    if (!try r.begin('[')) return 0;
    var arr = Array{};
    var n: usize = 0;
    while (try r.nextElement(&arr)) {
        if (n >= ticks.len) {
            try r.skip();
            continue;
        }
        const v = (try r.real()) orelse continue;
        if (v < 0.02 or v > 0.98) continue;
        ticks[n] = @floatCast(v);
        n += 1;
    }
    return @intCast(n);
}

fn putPlaybackId(r: *Cursor, payload: *types.PlaybackQueuePayload) Error!void {
    const s = try r.text();
    if (s.len == 0) return;
    const n = @min(s.len, payload.playback_id_buf.len);
    if (s.raw.len == s.len) {
        @memcpy(payload.playback_id_buf[0..n], s.raw[0..n]);
    } else {
        const owned = try s.dupe(r.a);
        defer r.a.free(owned);
        @memcpy(payload.playback_id_buf[0..n], owned[0..n]);
    }
    payload.playback_id_len = n;
}

/// Parses active episodic playback queue + tray state from the Android shell.
pub fn parsePlaybackQueuePayload(a: Allocator, bytes: []const u8) !types.PlaybackQueuePayload {
    var r = try start(a, bytes, error.InvalidPlaybackQueuePayload);
    var payload = types.PlaybackQueuePayload{ .series_id = &.{}, .show_title = &.{}, .episode_title = &.{} };
    errdefer payload.deinit(a);
    var current_season: ?u16 = null;
    var loaded_season: ?u16 = null;
    var segment_count: usize = 0;
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum {
        active,
        series_id,
        show_title,
        is_anime,
        is_wrestling,
        current_season,
        container_season,
        current_episode,
        current_work_id,
        episode_title,
        credits_window_secs,
        credits_exact,
        suppress_up_next,
        buffering,
        ended,
        segments_settled,
        seekable,
        suppress_auto_skip,
        loaded_season,
        playback_id,
        segments,
        ticks,
        current_still_path,
        backdrop_path,
        seasons,
        episodes,
        next_episode,
    };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .active => payload.active = (try r.boolean()) orelse false,
        .series_id => payload.series_id = try r.string(),
        .show_title => payload.show_title = try r.string(),
        .is_anime => payload.is_anime = (try r.boolean()) orelse false,
        .is_wrestling => payload.is_wrestling = (try r.boolean()) orelse false,
        .container_season => payload.container_season = try r.strictU16(),
        .current_season => current_season = try r.uint(u16, 65535),
        .current_episode => payload.current_episode = (try r.uint(u16, 65535)) orelse 1,
        .current_work_id => payload.current_work_id = try r.signed(i64),
        .episode_title => payload.episode_title = try r.string(),
        .credits_window_secs => if (try r.real()) |f| {
            const v: f32 = @floatCast(f);
            payload.credits_window_secs = if (std.math.isFinite(v)) @max(0, v) else 0;
        },
        .credits_exact => payload.credits_exact = (try r.boolean()) orelse false,
        .suppress_up_next => payload.suppress_up_next = (try r.boolean()) orelse false,
        .buffering => payload.buffering = (try r.boolean()) orelse false,
        .ended => payload.ended = (try r.boolean()) orelse false,
        .segments_settled => payload.segments_settled = (try r.boolean()) orelse false,
        .seekable => payload.seekable = (try r.boolean()) orelse true,
        .suppress_auto_skip => payload.suppress_auto_skip = (try r.boolean()) orelse false,
        .loaded_season => loaded_season = try r.uint(u16, 65535),
        .playback_id => try putPlaybackId(&r, &payload),
        .segments => if (try r.begin('[')) {
            var arr = Array{};
            while (try r.nextElement(&arr)) {
                if (segment_count >= types.MAX_SKIP_SEGMENTS) {
                    try r.skip();
                    continue;
                }
                if (try readSegment(&r)) |seg| {
                    var idx = segment_count;
                    while (idx > 0 and payload.segments[idx - 1].start_secs > seg.start_secs) : (idx -= 1) {
                        payload.segments[idx] = payload.segments[idx - 1];
                    }
                    payload.segments[idx] = seg;
                    segment_count += 1;
                }
            }
        },
        .ticks => payload.tick_count = try readTicks(&r, &payload.ticks),
        .current_still_path => payload.current_still_path = try r.optString(),
        .backdrop_path => payload.backdrop_path = try r.optString(),
        .seasons => payload.seasons = try payloads.seasons(&r),
        .episodes => payload.episodes = try payloads.episodes(&r),
        .next_episode => if (try r.begin('{')) {
            payload.next_episode = .{ .title = &.{}, .overview = &.{} };
            const next = &payload.next_episode.?;
            var row = Object{};
            defer row.deinit(a);
            const Next = enum { season, display_season, work_id, episode, title, overview, runtime_mins, pre_resolved, still_path, watched };
            while (try r.field(Next, &row)) |nk| switch (nk) {
                .display_season => next.display_season = try r.strictU16(),
                .work_id => next.work_id = try r.signed(i64),
                .season => next.season = (try r.uint(u16, 65535)) orelse 1,
                .episode => next.episode = (try r.uint(u16, 65535)) orelse 1,
                .title => next.title = try r.string(),
                .overview => next.overview = try r.string(),
                .runtime_mins => next.runtime_mins = try r.uint(u16, 65535),
                .pre_resolved => next.pre_resolved = (try r.boolean()) orelse false,
                .still_path => next.still_path = try r.optString(),
                .watched => next.watched = try r.boolean(),
            };
            try fallback(a, &next.title, "Next Episode");
        },
    };
    try r.finish();
    payload.current_season = current_season orelse 1;
    payload.loaded_season = loaded_season orelse payload.current_season;
    payload.segment_count = @intCast(segment_count);
    return payload;
}

pub const SettingsPatch = struct {
    audio_output: ?types.AudioOutputSetting = null,
    resolved_audio_output: ?types.AudioOutputSetting = null,
    volume_leveling: ?bool = null,
    match_frame_rate: ?bool = null,
    frame_rate_delay_secs: ?u8 = null,
    audio_delay_ms: ?i16 = null,
    owned_only: ?bool = null,
    audio_lang: ?types.AudioLanguagePref = null,
    nav_sound: ?types.NavSound = null,
    seek_step: ?types.SeekStep = null,
    instant_trailer: ?bool = null,
    trailer_sound: ?bool = null,
    auto_play_next: ?bool = null,
    skip_segments: ?types.SkipSegmentsMode = null,
    chapters_enabled: ?bool = null,
    tray_hint_uses: ?u8 = null,
    reduced_motion: ?bool = null,
    default_felt: ?dye.DyeId = null,
    adaptive_color: ?bool = null,
    poster_size: ?types.PosterSize = null,
    library_sort: ?types.LibrarySort = null,
    hide_watched: ?bool = null,
    blur_unwatched_episodes: ?bool = null,
    lights_out: ?types.LightsOut = null,
    wrestling_enabled: ?bool = null,

    sub_default: ?types.SubtitleDefaultMode = null,
    sub_lang: ?types.SubtitleLanguagePref = null,
    sub_style: ?types.SubtitleStyle = null,
    sub_color: ?types.SubtitleColor = null,
    sub_opacity: ?types.SubtitleOpacity = null,
    sub_size: ?types.SubtitleSize = null,
    sub_position: ?types.SubtitlePosition = null,
    sub_stream_styling: ?types.StreamStyling = null,
    sub_speaker_sfx: ?bool = null,
    sub_translate_foreign: ?bool = null,

    has_runtime: bool = false,
    runtime: types.RuntimeInfo = .{},
};

/// Parses a partial or full Settings + Runtime JSON payload from the Android shell.
pub fn parseSettingsPatch(a: Allocator, bytes: []const u8) !SettingsPatch {
    var r = try start(a, bytes, error.InvalidSettingsPayload);
    var patch = SettingsPatch{};
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum {
        audio_output,
        resolved_audio_output,
        volume_leveling,
        match_frame_rate,
        frame_rate_delay_secs,
        audio_delay_ms,
        owned_only,
        audio_lang,
        nav_sound,
        seek_step_secs,
        instant_trailer,
        trailer_sound,
        auto_play_next,
        skip_segments,
        chapters_enabled,
        tray_hint_uses,
        reduced_motion,
        default_felt,
        adaptive_color,
        poster_size,
        library_sort,
        hide_watched,
        blur_unwatched_episodes,
        lights_out_mins,
        wrestling_enabled,
        sub_default,
        sub_lang,
        sub_style,
        sub_color,
        sub_opacity,
        sub_size,
        sub_position,
        sub_stream_styling,
        sub_speaker_sfx,
        translate_foreign,
        brain_url,
        brain_error,
        brain_source,
        brain_reachable,
        brain_socket_open,
        device_name,
        device_model,
        device_id,
        max_resolution,
        codecs,
        app_version,
        max_bitrate_mbps,
    };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .audio_output => patch.audio_output = try optTag(&r, types.AudioOutputSetting, types.AudioOutputSetting.fromWire),
        .resolved_audio_output => if (try optTag(&r, types.AudioOutputSetting, types.AudioOutputSetting.fromWire)) |audio| {
            if (audio != .auto) patch.resolved_audio_output = audio;
        },
        .volume_leveling => patch.volume_leveling = try r.boolean(),
        .match_frame_rate => patch.match_frame_rate = try r.boolean(),
        .owned_only => patch.owned_only = try r.boolean(),
        .frame_rate_delay_secs => if (try r.uint(u8, 255)) |secs| {
            patch.frame_rate_delay_secs = if (std.mem.findScalar(u8, &types.frame_rate_delays, secs) != null) secs else 0;
        },
        .audio_delay_ms => if (try r.signed(i64)) |ms| {
            patch.audio_delay_ms = @intCast(@divTrunc(std.math.clamp(ms, -500, 500), 25) * 25);
        },
        .audio_lang => patch.audio_lang = try optTag(&r, types.AudioLanguagePref, types.AudioLanguagePref.fromWire),
        .nav_sound => patch.nav_sound = try optTag(&r, types.NavSound, types.NavSound.fromWire),
        .seek_step_secs => if (try r.uint(u64, std.math.maxInt(u64))) |n| {
            patch.seek_step = types.SeekStep.fromSecs(n);
        },
        .instant_trailer => patch.instant_trailer = try r.boolean(),
        .trailer_sound => patch.trailer_sound = try r.boolean(),
        .auto_play_next => patch.auto_play_next = try r.boolean(),
        .skip_segments => patch.skip_segments = try optTag(&r, types.SkipSegmentsMode, types.SkipSegmentsMode.fromWire),
        .chapters_enabled => patch.chapters_enabled = try r.boolean(),
        .tray_hint_uses => patch.tray_hint_uses = try r.uint(u8, 255),
        .reduced_motion => patch.reduced_motion = try r.boolean(),
        .default_felt => patch.default_felt = try optTag(&r, dye.DyeId, dye.DyeId.fromWire),
        .adaptive_color => patch.adaptive_color = try r.boolean(),
        .poster_size => patch.poster_size = try optTag(&r, types.PosterSize, types.PosterSize.fromWire),
        .library_sort => patch.library_sort = try optTag(&r, types.LibrarySort, types.LibrarySort.fromWire),
        .hide_watched => patch.hide_watched = try r.boolean(),
        .blur_unwatched_episodes => patch.blur_unwatched_episodes = try r.boolean(),
        .lights_out_mins => if (r.rest.len != 0 and r.rest[0] == 'n') {
            try r.skip();
            patch.lights_out = types.LightsOut.off;
        } else if (try jsonInt(&r)) |n| {
            patch.lights_out = types.LightsOut.fromWireMins(n);
        },
        .wrestling_enabled => patch.wrestling_enabled = try r.boolean(),
        .sub_default => patch.sub_default = try optTag(&r, types.SubtitleDefaultMode, types.SubtitleDefaultMode.fromWire),
        .sub_lang => patch.sub_lang = try optTag(&r, types.SubtitleLanguagePref, types.SubtitleLanguagePref.fromWire),
        .sub_style => patch.sub_style = try optTag(&r, types.SubtitleStyle, types.SubtitleStyle.fromWire),
        .sub_color => patch.sub_color = try optTag(&r, types.SubtitleColor, types.SubtitleColor.fromWire),
        .sub_opacity => patch.sub_opacity = try optTag(&r, types.SubtitleOpacity, types.SubtitleOpacity.fromWire),
        .sub_size => patch.sub_size = try optTag(&r, types.SubtitleSize, types.SubtitleSize.fromWire),
        .sub_position => patch.sub_position = try optTag(&r, types.SubtitlePosition, types.SubtitlePosition.fromWire),
        .sub_stream_styling => patch.sub_stream_styling = try optTag(&r, types.StreamStyling, types.StreamStyling.fromWire),
        .sub_speaker_sfx => patch.sub_speaker_sfx = try r.boolean(),
        .translate_foreign => patch.sub_translate_foreign = try r.boolean(),
        .brain_url => {
            patch.has_runtime = true;
            try putBuf(&r, &patch.runtime, types.RuntimeInfo.setBrainUrl, false);
        },
        .brain_error => try putBuf(&r, &patch.runtime, types.RuntimeInfo.setBrainError, false),
        .brain_source => {
            patch.has_runtime = true;
            if (try optTag(&r, types.BrainSourceKind, types.BrainSourceKind.fromWire)) |kind| patch.runtime.brain_source = kind;
        },
        .brain_reachable => {
            patch.has_runtime = true;
            if (try r.boolean()) |b| {
                patch.runtime.brain_reachable = b;
                patch.runtime.brain_status_known = true;
            }
        },
        .brain_socket_open => if (try r.boolean()) |b| {
            patch.runtime.brain_socket_open = b;
            patch.runtime.brain_status_known = true;
        },
        .device_name => try putBuf(&r, &patch.runtime, types.RuntimeInfo.setDeviceName, true),
        .device_model => {
            patch.has_runtime = true;
            try putBuf(&r, &patch.runtime, types.RuntimeInfo.setDeviceModel, true);
        },
        .device_id => try putBuf(&r, &patch.runtime, types.RuntimeInfo.setDeviceId, true),
        .max_resolution => try putBuf(&r, &patch.runtime, types.RuntimeInfo.setMaxResolution, true),
        .codecs => try putBuf(&r, &patch.runtime, types.RuntimeInfo.setCodecs, true),
        .app_version => {
            patch.has_runtime = true;
            try putBuf(&r, &patch.runtime, types.RuntimeInfo.setAppVersion, true);
        },
        .max_bitrate_mbps => if (try r.uint(u16, 65535)) |n| {
            patch.runtime.max_bitrate_mbps = n;
        },
    };
    try r.finish();
    if (patch.has_runtime) if (patch.resolved_audio_output) |audio| {
        patch.runtime.resolved_audio_output = audio;
    };
    return patch;
}

/// Parses the Brain's `GET /api/v1/system/update` body (`velvet_proto::UpdateStatus`) verbatim.
/// Only `current_version`, `latest_version` and `update_available` matter to the TV; `status`,
/// `enabled`, `release_url`, `checked_at` and `install_kind` are deliberately ignored (the TV has
/// no browser to open a release page, and the Brain already folds every state into
/// `update_available`). An empty body clears the notice.
pub fn parseBrainUpdate(a: Allocator, bytes: []const u8) !types.BrainUpdate {
    var out = types.BrainUpdate{};
    if (std.mem.trim(u8, bytes, " \t\r\n").len == 0) return out;
    var r = try start(a, bytes, error.InvalidBrainUpdatePayload);
    var obj = Object{};
    defer obj.deinit(a);
    while (try r.field(enum { current_version, latest_version, update_available }, &obj)) |key| switch (key) {
        .current_version => try copyVersion(&r, &out, true),
        .latest_version => try copyVersion(&r, &out, false),
        .update_available => out.update_available = (try r.boolean()) orelse false,
    };
    try r.finish();
    return out;
}

pub const VideoGeometry = struct {
    aspect: ?f32 = null,
    fit: ?types.VideoFit = null,
};

/// `nativeSetVideoGeometryJson`: `{"aspect":2.39,"fit":"fill"}` (either key optional).
pub fn parseVideoGeometry(a: Allocator, bytes: []const u8) !VideoGeometry {
    var r = try start(a, bytes, error.InvalidVideoGeometry);
    var g = VideoGeometry{};
    var obj = Object{};
    defer obj.deinit(a);
    while (try r.field(enum { aspect, fit }, &obj)) |key| switch (key) {
        .aspect => if (try r.real()) |aspect| {
            if (aspect == 0.0) g.aspect = 0 else if (aspect >= 0.5 and aspect <= 4.0) g.aspect = @floatCast(aspect);
        },
        .fit => if (try optTag(&r, types.VideoFit, types.VideoFit.fromWire)) |fit| {
            g.fit = fit;
        },
    };
    try r.finish();
    return g;
}

fn subtitleTrack(r: *Cursor, out: *types.SubtitleTrackInfo) Error!bool {
    out.* = .{ .id = &.{}, .label = &.{}, .detail = &.{}, .format = &.{}, .lang = &.{}, .lang_name = &.{} };
    var obj = Object{};
    defer obj.deinit(r.a);
    var id: wire.String = .{};
    var label: wire.String = .{};
    var detail: wire.String = .{};
    var format: wire.String = .{};
    var lang: wire.String = .{};
    var lang_name: wire.String = .{};
    const Key = enum { id, label, detail, format, lang, lang_name, preferred, selected, forced, sdh, external, is_bitmap };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .id => id = try r.text(),
        .label => label = try r.text(),
        .detail => detail = try r.text(),
        .format => format = try r.text(),
        .lang => lang = try r.text(),
        .lang_name => lang_name = try r.text(),
        .preferred => out.preferred = (try r.boolean()) orelse false,
        .selected => out.selected = (try r.boolean()) orelse false,
        .forced => out.forced = (try r.boolean()) orelse false,
        .sdh => out.sdh = (try r.boolean()) orelse false,
        .external => out.external = (try r.boolean()) orelse false,
        .is_bitmap => out.is_bitmap = (try r.boolean()) orelse false,
    };
    if (id.len == 0) return false;
    out.id = try id.dupe(r.a);
    out.label = if (label.len == 0) try r.a.dupe(u8, "Unknown") else try label.dupe(r.a);
    out.detail = try own(r.a, detail);
    out.format = try own(r.a, format);
    out.lang = try own(r.a, lang);
    out.lang_name = try own(r.a, lang_name);
    return true;
}

fn own(a: Allocator, s: wire.String) Error![]u8 {
    if (s.len == 0) return &.{};
    return s.dupe(a);
}

fn audioTrack(r: *Cursor, out: *types.AudioTrackInfo) Error!bool {
    out.* = .{ .id = &.{}, .label = &.{}, .codec = &.{}, .detail = &.{}, .lang = &.{} };
    var obj = Object{};
    defer obj.deinit(r.a);
    var id: wire.String = .{};
    var label: wire.String = .{};
    var codec: wire.String = .{};
    var detail: wire.String = .{};
    var lang: wire.String = .{};
    while (try r.field(enum { id, label, codec, detail, lang, selected }, &obj)) |key| switch (key) {
        .id => id = try r.text(),
        .label => label = try r.text(),
        .codec => codec = try r.text(),
        .detail => detail = try r.text(),
        .lang => lang = try r.text(),
        .selected => out.selected = (try r.boolean()) orelse false,
    };
    if (id.len == 0) return false;
    out.id = try id.dupe(r.a);
    out.label = if (label.len == 0) try r.a.dupe(u8, "Unknown") else try label.dupe(r.a);
    out.codec = try own(r.a, codec);
    out.detail = try own(r.a, detail);
    out.lang = try own(r.a, lang);
    return true;
}

fn trackList(r: *Cursor, comptime T: type, comptime read: fn (*Cursor, *T) Error!bool) Error![]T {
    if (!try r.begin('[')) return &.{};
    var arr = Array{};
    var list: std.ArrayList(T) = .empty;
    errdefer {
        for (list.items) |*item| item.deinit(r.a);
        list.deinit(r.a);
    }
    while (try r.nextElement(&arr)) {
        if (!try r.begin('{')) continue;
        const row = try list.addOne(r.a);
        if (!try read(r, row)) {
            row.deinit(r.a);
            list.items.len -= 1;
        }
    }
    return list.toOwnedSlice(r.a);
}

/// Parses `PlaybackTracksJson` pushed from Android (`VelvetPlaybackController`) whenever
/// tracks load, selection changes, or external subtitles arrive.
pub fn parsePlaybackTracks(a: Allocator, bytes: []const u8) !types.PlaybackTracksPayload {
    var r = try start(a, bytes, error.InvalidPlaybackTracksPayload);
    var out = types.PlaybackTracksPayload{
        .audio_label = &.{},
        .subtitle_label = &.{},
        .preferred_lang_label = &.{},
        .external_message = &.{},
    };
    errdefer out.deinit(a);
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum {
        audio_label,
        subtitle_label,
        text_disabled,
        active_is_bitmap,
        unsupported_sub_count,
        has_preferred_sub,
        preferred_lang_label,
        external_status,
        external_message,
        subtitle_tracks,
        audio_tracks,
        sync_timing,
    };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .audio_label => out.audio_label = try r.string(),
        .subtitle_label => out.subtitle_label = try r.string(),
        .text_disabled => out.text_disabled = (try r.boolean()) orelse false,
        .active_is_bitmap => out.active_is_bitmap = (try r.boolean()) orelse false,
        .unsupported_sub_count => out.unsupported_sub_count = (try r.uint(u16, 65535)) orelse 0,
        .has_preferred_sub => out.has_preferred_sub = (try r.boolean()) orelse false,
        .preferred_lang_label => out.preferred_lang_label = try r.string(),
        .external_status => {
            const s = try r.text();
            if (s.len == 0 or s.len > 16) {
                out.external_status = .idle;
            } else {
                var buf: [16]u8 = undefined;
                out.external_status = types.ExternalSubStatus.fromWire(try s.view(&buf));
            }
        },
        .external_message => out.external_message = try r.string(),
        .subtitle_tracks => out.subtitle_tracks = try trackList(&r, types.SubtitleTrackInfo, subtitleTrack),
        .audio_tracks => out.audio_tracks = try trackList(&r, types.AudioTrackInfo, audioTrack),
        .sync_timing => if (try r.begin('{')) {
            var row = Object{};
            defer row.deinit(a);
            while (try r.field(enum { available, original }, &row)) |sk| switch (sk) {
                .available => out.sync_available = (try r.boolean()) orelse false,
                .original => out.sync_original = (try r.boolean()) orelse false,
            };
        },
    };
    try r.finish();
    try fallback(a, &out.preferred_lang_label, "English");
    return out;
}

fn chapterTitle(a: Allocator, s: wire.String) Error![]u8 {
    if (s.len == 0) return &.{};
    if (s.raw.len == s.len) return types.chapterDisplayTitle(a, s.raw);
    const owned = try s.dupe(a);
    defer a.free(owned);
    return types.chapterDisplayTitle(a, owned);
}

fn trimmedPrint(a: Allocator, s: wire.String) Error!?[]u8 {
    if (s.len == 0) return null;
    const owned = try s.dupe(a);
    const trimmed = std.mem.trim(u8, owned, " \t\r\n");
    if (trimmed.len == 0) {
        a.free(owned);
        return null;
    }
    if (trimmed.ptr == owned.ptr and trimmed.len == owned.len) return owned;
    defer a.free(owned);
    return try a.dupe(u8, trimmed);
}

/// Parses `nativeSetPlaybackInfoJson` (Wave 2A contract §1):
/// `{"chapters":[{"start":0.0,"title":"Prologue"},...],"print":"4K · …"|null,"print_verified":bool}`.
/// Chapters are kept ascending, deduped within 0.5 s, capped at 128, with display-ready titles.
pub fn parsePlaybackInfo(a: Allocator, bytes: []const u8) !types.PlaybackInfoPayload {
    var r = try start(a, bytes, error.InvalidPlaybackInfoPayload);
    var out = types.PlaybackInfoPayload{};
    errdefer out.deinit(a);
    var list: std.ArrayList(types.PlaybackChapter) = .empty;
    errdefer {
        for (list.items) |chapter| if (chapter.title.len > 0) a.free(chapter.title);
        list.deinit(a);
    }
    var obj = Object{};
    defer obj.deinit(a);
    while (try r.field(enum { chapters, print, print_verified }, &obj)) |key| switch (key) {
        .print_verified => out.print_verified = (try r.boolean()) orelse false,
        .print => out.print = try trimmedPrint(a, try r.text()),
        .chapters => if (try r.begin('[')) {
            var arr = Array{};
            var last_start: f32 = -1.0;
            while (try r.nextElement(&arr)) {
                if (list.items.len >= types.MAX_PLAYBACK_CHAPTERS) {
                    try r.skip();
                    continue;
                }
                if (!try r.begin('{')) continue;
                var row = Object{};
                defer row.deinit(a);
                var start_raw: ?f64 = null;
                var title = wire.String{};
                while (try r.field(enum { start, title }, &row)) |ck| switch (ck) {
                    .start => start_raw = try r.real(),
                    .title => title = try r.text(),
                };
                const raw = start_raw orelse continue;
                if (!std.math.isFinite(raw) or raw < 0.0) continue;
                const raw_f32: f32 = @floatCast(raw);
                if (!std.math.isFinite(raw_f32)) continue;
                const start_secs: f32 = types.sanitizeSecs(raw_f32);
                if (list.items.len > 0 and start_secs < last_start + 0.5) continue;
                const display = try chapterTitle(a, title);
                list.append(a, .{ .start_secs = start_secs, .title = display }) catch |err| {
                    if (display.len > 0) a.free(display);
                    return err;
                };
                last_start = start_secs;
            }
        },
    };
    try r.finish();
    out.chapters = try list.toOwnedSlice(a);
    return out;
}
