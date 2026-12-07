const std = @import("std");
const dye = @import("dye.zig");
const types = @import("types.zig");
const clock = @import("clock.zig");

const JsonScanner = @import("kiln-core").json.scan.Scanner;
const payloads = @import("json_payloads.zig");

pub const parseHomeSnapshot = payloads.parseHomeSnapshot;
pub const parseFeedPage = payloads.parseFeedPage;
pub const parseSeriesPayload = payloads.parseSeriesPayload;
pub const parseStreamResolveResponse = payloads.parseStreamResolveResponse;

fn parseDocument(allocator: std.mem.Allocator, bytes: []const u8) !std.json.Parsed(std.json.Value) {
    var arena = try allocator.create(std.heap.ArenaAllocator);
    errdefer allocator.destroy(arena);
    arena.* = std.heap.ArenaAllocator.init(allocator);
    errdefer arena.deinit();
    var source = JsonScanner{ .bytes = bytes };
    const value = try std.json.Value.jsonParse(arena.allocator(), &source, .{ .max_value_len = bytes.len });
    if (try source.nextAllocMax(arena.allocator(), .alloc_if_needed, bytes.len) != .end_of_document) return error.SyntaxError;
    return .{ .arena = arena, .value = value };
}

test "complete-input tokenizer keeps JSON grammar and Unicode validation" {
    const a = std.testing.allocator;
    const invalid = [_][]const u8{
        "",         "{",           "[1,]",           "{\"a\": [],}",  "{\"a\" 1}",   "[{} {}]",             "{\"a\":falsex}",
        "[01]",     "[-01]",       "[+1]",           "[1.]",          "[1e+]",       "[tru]",               "false false",
        "null\x00", "[\"bad\t\"]", "[\"\xc0\xaf\"]", "[\"\\uD800\"]", "[\"\\x20\"]", "[\"no closing quote", "{\"a\":1,\"\\u0061\":2}",
    };
    for (invalid) |input| {
        if (parseDocument(a, input)) |parsed| {
            parsed.deinit();
            return error.AcceptedMalformedJson;
        } else |_| {}
    }
    var doc = try parseDocument(a, " { \"\\u0061\" : [ null, {}, [], -0, 1.5e+2, \"Café\\n\\uD83D\\uDE00\" ] } \t\r\n");
    defer doc.deinit();
    const items = doc.value.object.get("a").?.array.items;
    try std.testing.expectEqual(@as(usize, 6), items.len);
    try std.testing.expectEqual(@as(f64, 150), items[4].float);
    try std.testing.expectEqualStrings("Café\n😀", items[5].string);
    var deep = try parseDocument(a, "[" ** 64 ++ "{}" ++ "]" ** 64);
    defer deep.deinit();
}

fn getStr(obj: std.json.ObjectMap, key: []const u8) ?[]const u8 {
    const s = getStrRaw(obj, key);
    return if (s.len != 0) s else null;
}

// Share hash lookup and type checking between all field readers rather than
// expanding them into each JSON payload parser. Inspect map values in place.
noinline fn getStrRaw(obj: std.json.ObjectMap, key: []const u8) []const u8 {
    const val = obj.getPtr(key) orelse return "";
    return switch (val.*) {
        .string => |s| s,
        else => "",
    };
}

/// Non-finite / out-of-range JSON numbers never reach `@intFromFloat` (it would trap or be UB).
noinline fn getU64(obj: std.json.ObjectMap, key: []const u8) ?u64 {
    const val = obj.getPtr(key) orelse return null;
    return switch (val.*) {
        .integer => |n| if (n >= 0) @intCast(n) else null,
        .float => |f| if (f >= 0) types.floatToIntClamped(u64, f) else null,
        .number_string => |ns| std.fmt.parseInt(u64, ns, 10) catch null,
        else => null,
    };
}

noinline fn getI64(obj: std.json.ObjectMap, key: []const u8) ?i64 {
    const val = obj.getPtr(key) orelse return null;
    return switch (val.*) {
        .integer => |n| n,
        .float => |f| types.floatToIntClamped(i64, f),
        .number_string => |ns| std.fmt.parseInt(i64, ns, 10) catch null,
        else => null,
    };
}

noinline fn getI32(obj: std.json.ObjectMap, key: []const u8) ?i32 {
    const val = obj.getPtr(key) orelse return null;
    return switch (val.*) {
        .integer => |n| @intCast(std.math.clamp(n, std.math.minInt(i32), std.math.maxInt(i32))),
        .float => |f| types.floatToIntClamped(i32, f),
        else => null,
    };
}

noinline fn getF64(obj: std.json.ObjectMap, key: []const u8) ?f64 {
    const val = obj.getPtr(key) orelse return null;
    return switch (val.*) {
        .float => |f| if (std.math.isFinite(f)) f else null,
        .integer => |n| @floatFromInt(n),
        else => null,
    };
}

fn getBool(obj: std.json.ObjectMap, key: []const u8) bool {
    return getOptBool(obj, key) orelse false;
}

noinline fn getOptBool(obj: std.json.ObjectMap, key: []const u8) ?bool {
    const val = obj.getPtr(key) orelse return null;
    return switch (val.*) {
        .bool => |b| b,
        else => null,
    };
}

fn parseRgbTriplet(val: ?std.json.Value, fallback: [3]u8) [3]u8 {
    const v = val orelse return fallback;
    if (v != .array or v.array.items.len < 3) return fallback;
    var out = fallback;
    for (0..3) |i| {
        out[i] = switch (v.array.items[i]) {
            .integer => |n| @intCast(std.math.clamp(n, 0, 255)),
            .float => |f| types.floatToIntClamped(u8, f) orelse fallback[i],
            else => fallback[i],
        };
    }
    return out;
}

fn parsePalette(val: ?std.json.Value) types.AdaptivePalette {
    const v = val orelse return types.AdaptivePalette.default;
    if (v != .object) return types.AdaptivePalette.default;
    return .{
        .focus_rgb = parseRgbTriplet(v.object.get("focus_rgb"), types.AdaptivePalette.default.focus_rgb),
        .ambient_rgb = parseRgbTriplet(v.object.get("ambient_rgb"), types.AdaptivePalette.default.ambient_rgb),
        .on_focus_rgb = parseRgbTriplet(v.object.get("on_focus_rgb"), types.AdaptivePalette.default.on_focus_rgb),
    };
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

fn parseProgress(val: ?std.json.Value) ?types.WatchProgress {
    const v = val orelse return null;
    if (v != .object) return null;
    const obj = v.object;
    return .{
        .season = if (getU64(obj, "season")) |n| @intCast(@min(n, 65535)) else null,
        .episode = if (getU64(obj, "episode")) |n| @intCast(@min(n, 65535)) else null,
        .position_secs = getF64(obj, "position_secs") orelse 0.0,
        .duration_secs = getF64(obj, "duration_secs"),
        .percent = @floatCast(getF64(obj, "percent") orelse 0.0),
        .watched = getBool(obj, "watched"),
        .last_played_epoch = if (getStr(obj, "last_played")) |lp| parseRfc3339Epoch(lp) else null,
    };
}

/// Parses shell history remove/restore/external_remove notification JSON.
pub fn parseHistoryAction(allocator: std.mem.Allocator, json_bytes: []const u8) !types.HistoryActionPayload {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidHistoryAction;
    const root = parsed.value.object;

    const action_str = getStr(root, "action") orelse return error.InvalidHistoryAction;
    const action = types.HistoryActionKind.fromStr(action_str) orelse return error.InvalidHistoryAction;

    const media_id = try allocator.dupe(u8, getStrRaw(root, "media_id"));
    errdefer allocator.free(media_id);
    const removal_id = try types.dupeOpt(allocator, getStr(root, "removal_id"));
    errdefer if (removal_id) |s| allocator.free(s);

    return .{
        .action = action,
        .ok = getBool(root, "ok"),
        .media_id = media_id,
        .removal_id = removal_id,
        .removed_rows = if (getU64(root, "removed_rows")) |n| @intCast(@min(n, std.math.maxInt(u32))) else 0,
        .restored_rows = if (getU64(root, "restored_rows")) |n| @intCast(@min(n, std.math.maxInt(u32))) else 0,
        .latest_progress = parseProgress(root.get("latest_progress")),
        .watched = getBool(root, "watched"),
        .saved = getBool(root, "saved"),
        .scope = if (getStr(root, "scope")) |sc| (types.MarkWatchedScope.fromStr(sc) orelse .title) else .title,
        .season = if (getU64(root, "season")) |n| std.math.cast(u16, n) else null,
        .episode = if (getU64(root, "episode")) |n| std.math.cast(u16, n) else null,
    };
}

fn parseUpNext(value: ?std.json.Value) ?types.UpNextRef {
    const obj = value orelse return null;
    if (obj != .object) return null;
    const season = obj.object.get("season") orelse return null;
    const episode = obj.object.get("episode") orelse return null;
    if (season != .integer or episode != .integer) return null;
    const s = std.math.cast(u16, season.integer) orelse return null;
    const e = std.math.cast(u16, episode.integer) orelse return null;
    if (s == 0 or e == 0) return null;
    return .{ .season = s, .episode = e };
}

fn parseSeriesRun(val: ?std.json.Value) ?types.SeriesRun {
    const v = val orelse return null;
    if (v != .object) return null;
    const episodes = getU64(v.object, "episodes") orelse return null;
    if (episodes == 0) return null;
    return .{
        .episodes = @intCast(@min(episodes, std.math.maxInt(u16))),
        .total_mins = @intCast(@min(getU64(v.object, "total_mins") orelse 0, std.math.maxInt(u32))),
        .finished_year = if (getU64(v.object, "finished_year")) |y| @intCast(@min(y, 9999)) else null,
    };
}

/// `velvet_proto::WorkConnection` / `EntityHop` → a by-value ref; null when malformed.
pub fn parseConnectionRef(obj: std.json.ObjectMap) ?types.ConnectionRef {
    const role = types.ConnectionRole.fromWire(getStr(obj, "role") orelse return null) orelse return null;
    const titles: u32 = @intCast(@min(getU64(obj, "titles") orelse 0, std.math.maxInt(u32)));
    return types.ConnectionRef.init(
        role,
        getStr(obj, "kind") orelse return null,
        getStr(obj, "id") orelse return null,
        getStr(obj, "name") orelse return null,
        titles,
    );
}

/// Fills `out` from a JSON array of connections; returns how many were kept.
fn parseConnectionRefs(val: ?std.json.Value, out: []types.ConnectionRef) usize {
    const v = val orelse return 0;
    if (v != .array) return 0;
    var n: usize = 0;
    for (v.array.items) |elem| {
        if (n == out.len) break;
        if (elem != .object) continue;
        if (parseConnectionRef(elem.object)) |c| {
            out[n] = c;
            n += 1;
        }
    }
    return n;
}

/// `GET /api/v1/media/{id}/connections`, wrapped by the shell as `{media_id, connections}`.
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

pub fn parseConnectionsPayload(allocator: std.mem.Allocator, json_bytes: []const u8) !ConnectionsPayload {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidConnectionsPayload;
    const o = parsed.value.object;
    var out = ConnectionsPayload{};
    const id = getStr(o, "media_id") orelse return error.InvalidConnectionsPayload;
    if (id.len > out.media_id_buf.len) return error.InvalidConnectionsPayload;
    @memcpy(out.media_id_buf[0..id.len], id);
    out.media_id_len = id.len;
    out.count = parseConnectionRefs(o.get("connections"), &out.items);
    return out;
}

/// `GET /api/v1/connections/{kind}/{id}` (`velvet_proto::ConnectionWall`).
pub fn parseConnectionWall(allocator: std.mem.Allocator, json_bytes: []const u8) !types.ConnectionWallData {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidConnectionWall;
    const o = parsed.value.object;
    const conn = parseConnectionRef(o) orelse return error.InvalidConnectionWall;
    return .{
        .conn = conn,
        .total = @intCast(@min(getU64(o, "total") orelse 0, std.math.maxInt(u32))),
        .watched = @intCast(@min(getU64(o, "watched") orelse 0, std.math.maxInt(u32))),
        .enriched = getBoolOpt(o, "enriched") orelse false,
        .items = try parseItemsArray(allocator, o.get("items")),
    };
}

fn parseMediaItem(allocator: std.mem.Allocator, obj: std.json.ObjectMap) !types.MediaItem {
    // Owned fields start empty and cleanup is installed BEFORE the first allocation, so a failure on
    // any later allocation never leaks the earlier ones.
    var item = types.MediaItem{
        .id = &.{},
        .kind = types.MediaKind.fromStr(getStr(obj, "kind") orelse "movie"),
        .title = &.{},
        .year = if (getU64(obj, "year")) |n| @intCast(@min(n, 9999)) else null,
        .overview = &.{},
        .rating = if (getF64(obj, "rating")) |f| @floatCast(f) else null,
        .mdblist_score = if (getU64(obj, "mdblist_score")) |n| @intCast(@min(n, 100)) else null,
        .runtime_mins = if (getU64(obj, "runtime_mins")) |n| @intCast(@min(n, 65535)) else null,
        .palette = parsePalette(obj.get("palette")),
        .progress = parseProgress(obj.get("progress")),
        .up_next = parseUpNext(obj.get("up_next")),
        .work_id = getI64(obj, "work_id"),
        // Omitted means titled art (every TMDb poster); only explicit `false` asks for a scrim.
        .poster_has_title = getBoolOpt(obj, "poster_has_title") orelse true,
        // Omitted means a real 16:9 backdrop; only explicit `true` prefers the landscape framing.
        .backdrop_is_composed = getBoolOpt(obj, "backdrop_is_composed") orelse false,
        .saved = getBoolOpt(obj, "saved") orelse false,
        .run = parseSeriesRun(obj.get("run")),
        // Only the brain's exact per-TV label counts: a stray truthy value never claims 4K.
        .print_ready = if (getStr(obj, "print_ready")) |pr| std.mem.eql(u8, pr, "4K ready") else false,
    };
    if (obj.get("airing")) |av| {
        if (av == .object) {
            const ao = av.object;
            item.airing = .{
                .next_episode = if (getU64(ao, "next_episode")) |n| @intCast(@min(n, std.math.maxInt(u32))) else null,
                .next_airing_at = getI64(ao, "next_airing_at"),
                .episode_count = if (getU64(ao, "episode_count")) |n| @intCast(@min(n, std.math.maxInt(u32))) else null,
            };
        }
    }
    errdefer item.deinit(allocator);
    item.id = try allocator.dupe(u8, getStr(obj, "id") orelse "unknown");
    item.title = try allocator.dupe(u8, getStr(obj, "title") orelse "Untitled");
    item.overview = try allocator.dupe(u8, getStrRaw(obj, "overview"));

    if (obj.get("ids")) |ids_val| {
        if (ids_val == .object) {
            item.ids.tmdb = getU64(ids_val.object, "tmdb");
            item.ids.imdb = try types.dupeOpt(allocator, getStr(ids_val.object, "imdb"));
            item.ids.trakt = getU64(ids_val.object, "trakt");
        }
    }

    item.premiered = try types.dupeOpt(allocator, getStr(obj, "premiered"));
    item.certification = try types.dupeOpt(allocator, getStr(obj, "certification"));
    item.director = try types.dupeOpt(allocator, getStr(obj, "director"));
    item.poster_path = try types.dupeOpt(allocator, getStr(obj, "poster_path"));
    item.landscape_path = try types.dupeOpt(allocator, getStr(obj, "landscape_path"));
    item.backdrop_path = try types.dupeOpt(allocator, getStr(obj, "backdrop_path"));
    item.clearlogo_path = try types.dupeOpt(allocator, getStr(obj, "clearlogo_path"));
    item.trailer_youtube_key = try types.dupeOpt(allocator, getStr(obj, "trailer_youtube_key"));

    if (obj.get("genres")) |gv| {
        if (gv == .array and gv.array.items.len > 0) {
            var list = std.ArrayList([]u8).init(allocator);
            errdefer {
                for (list.items) |g| allocator.free(g);
                list.deinit();
            }
            for (gv.array.items) |elem| {
                if (elem == .string and elem.string.len > 0) {
                    try list.ensureUnusedCapacity(1);
                    list.appendAssumeCapacity(try allocator.dupe(u8, elem.string));
                }
            }
            item.genres = try list.toOwnedSlice();
        }
    }

    return item;
}

/// Parses `velvet_proto::HomeSnapshot` JSON cleanly with defensive defaults.
fn legacyHomeSnapshot(allocator: std.mem.Allocator, json_bytes: []const u8) !types.HomeSnapshot {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();

    if (parsed.value != .object) return error.InvalidHomeSnapshot;
    const root = parsed.value.object;

    const brain_name = try allocator.dupe(u8, getStr(root, "brain_name") orelse "Velvet Brain");
    errdefer allocator.free(brain_name);

    var rails_list = std.ArrayList(types.HomeRail).init(allocator);
    errdefer {
        for (rails_list.items) |*r| r.deinit(allocator);
        rails_list.deinit();
    }
    var hops: [types.MAX_SEARCH_HOPS]types.ConnectionRef = undefined;
    var hop_count: usize = 0;

    if (root.get("rails")) |rv| {
        if (rv == .array) {
            for (rv.array.items) |rail_val| {
                if (rail_val != .object) continue;
                const ro = rail_val.object;
                try rails_list.ensureUnusedCapacity(1);
                var rail = types.HomeRail{
                    .id = &.{},
                    .section = &.{},
                    .title = &.{},
                    .card_style = types.CardStyle.fromStr(getStr(ro, "card_style") orelse "poster"),
                };
                errdefer rail.deinit(allocator);
                rail.id = try allocator.dupe(u8, getStr(ro, "id") orelse "rail");
                rail.section = try allocator.dupe(u8, getStr(ro, "section") orelse "movies");
                rail.title = try allocator.dupe(u8, getStr(ro, "title") orelse "Browse");
                rail.items = try parseItemsArray(allocator, ro.get("items"));
                if (hop_count == 0 and std.mem.eql(u8, rail.id, "search")) {
                    hop_count = parseConnectionRefs(ro.get("entities"), &hops);
                }
                rails_list.appendAssumeCapacity(rail);
            }
        }
    }

    return .{
        .brain_name = brain_name,
        .rails = try rails_list.toOwnedSlice(),
        .search_hops = hops,
        .search_hop_count = hop_count,
    };
}

fn parseStreamCandidate(allocator: std.mem.Allocator, obj: std.json.ObjectMap) !types.StreamCandidate {
    // Pick each parsed-release string once (payload or default) and allocate it exactly once:
    // the old free-then-dupe sequence double-freed when the dupe failed.
    const po: ?std.json.ObjectMap = if (obj.get("parsed")) |pv| (if (pv == .object) pv.object else null) else null;
    var cand = types.StreamCandidate{
        .id = &.{},
        .provider = &.{},
        .raw_title = &.{},
        .size_bytes = getU64(obj, "size_bytes") orelse 0,
        .seeders = if (getU64(obj, "seeders")) |n| @intCast(@min(n, std.math.maxInt(u32))) else 0,
        .cached = getBool(obj, "cached"),
        .parsed = .{ .codec = &.{}, .hdr = &.{}, .audio = &.{}, .channels = &.{} },
        .score = getI32(obj, "score") orelse 0,
        .optical_badge = types.OpticalAudioBadge.fromStr(getStr(obj, "optical_badge") orelse "unknown"),
        .veto = if (getU64(obj, "veto")) |n| @intCast(@min(n, std.math.maxInt(u32))) else 0,
        .why = getU64(obj, "why") orelse 0,
    };
    errdefer cand.deinit(allocator);

    if (po) |o| {
        cand.parsed.resolution = if (getU64(o, "resolution")) |n| @intCast(@min(n, 8192)) else 0;
        cand.parsed.is_remux = getBool(o, "is_remux");
        cand.parsed.is_webdl = getBool(o, "is_webdl");
        cand.parsed.is_cam = getBool(o, "is_cam");
    }
    cand.parsed.codec = try allocator.dupe(u8, if (po) |o| getStr(o, "codec") orelse "UNKNOWN" else "HEVC");
    cand.parsed.hdr = try allocator.dupe(u8, if (po) |o| getStr(o, "hdr") orelse "SDR" else "SDR");
    cand.parsed.audio = try allocator.dupe(u8, if (po) |o| getStr(o, "audio") orelse "UNKNOWN" else "AC3");
    cand.parsed.channels = try allocator.dupe(u8, if (po) |o| getStrRaw(o, "channels") else "");
    cand.id = try allocator.dupe(u8, getStr(obj, "id") orelse "stream");
    cand.provider = try allocator.dupe(u8, getStr(obj, "provider") orelse "scraper");
    cand.raw_title = try allocator.dupe(u8, getStr(obj, "raw_title") orelse "Unknown Release");

    cand.debrid_provider = try types.dupeOpt(allocator, getStr(obj, "debrid_provider"));
    cand.filename = try types.dupeOpt(allocator, getStr(obj, "filename"));
    cand.direct_url = try types.dupeOpt(allocator, getStr(obj, "direct_url"));
    cand.provenance = try types.dupeOpt(allocator, getStr(obj, "provenance"));
    cand.print = try types.dupeOpt(allocator, getStr(obj, "print"));
    cand.veto_line = try types.dupeOpt(allocator, getStr(obj, "veto_line"));
    cand.release_group = try types.dupeOpt(allocator, getStr(obj, "release_group"));
    return cand;
}

/// Parses `velvet_proto::StreamResolveResponse` JSON (plus optional shell-added target/control fields).
fn legacyStreamResolveResponse(allocator: std.mem.Allocator, json_bytes: []const u8) !types.StreamResolveResponse {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();

    if (parsed.value != .object) return error.InvalidStreamsResponse;
    const root = parsed.value.object;

    if (getBool(root, "close")) {
        return .{ .close = true };
    }

    const media_id = try types.dupeOpt(allocator, getStr(root, "media_id"));
    errdefer if (media_id) |s| allocator.free(s);

    const title = try types.dupeOpt(allocator, getStr(root, "title"));
    errdefer if (title) |s| allocator.free(s);

    var cands = std.ArrayList(types.StreamCandidate).init(allocator);
    errdefer {
        for (cands.items) |*c| c.deinit(allocator);
        cands.deinit();
    }

    if (root.get("candidates")) |cv| {
        if (cv == .array) {
            const max_cands: usize = 36;
            for (cv.array.items) |elem| {
                if (cands.items.len >= max_cands) break;
                if (elem != .object) continue;
                try cands.ensureUnusedCapacity(1);
                cands.appendAssumeCapacity(try parseStreamCandidate(allocator, elem.object));
            }
        }
    }

    const owned_cands = try cands.toOwnedSlice();
    return .{
        .elapsed_ms = getU64(root, "elapsed_ms") orelse 0,
        .candidates = owned_cands,
        .media_id = media_id,
        .title = title,
        .season = if (getU64(root, "season")) |n| @intCast(@min(n, std.math.maxInt(u16))) else null,
        .episode = if (getU64(root, "episode")) |n| @intCast(@min(n, std.math.maxInt(u16))) else null,
        .request_id = if (getU64(root, "request_id")) |n| @intCast(@min(n, std.math.maxInt(u32))) else null,
        .resolve_id = getU64(root, "resolve_id"),
        .unsolicited = getOptBool(root, "unsolicited"),
        .resume_secs = getF64(root, "resume_secs"),
        .duration_secs = getF64(root, "duration_secs"),
        .percent = if (getF64(root, "percent")) |p| @floatCast(p) else null,
        .close = false,
    };
}

/// Parses a shell-triggered Resume / Start Fresh prompt payload (or `{"close":true}`).
pub fn parseResumePrompt(allocator: std.mem.Allocator, json_bytes: []const u8) !types.ResumePromptPayload {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();

    if (parsed.value != .object) return error.InvalidResumePrompt;
    const root = parsed.value.object;

    if (getBool(root, "close")) {
        return .{ .close = true };
    }

    const media_id = try types.dupeOpt(allocator, getStr(root, "media_id"));
    errdefer if (media_id) |s| allocator.free(s);
    const title = try types.dupeOpt(allocator, getStr(root, "title"));
    errdefer if (title) |s| allocator.free(s);
    const subtitle = try types.dupeOpt(allocator, getStr(root, "subtitle"));
    errdefer if (subtitle) |s| allocator.free(s);
    const stream_id = try types.dupeOpt(allocator, getStr(root, "stream_id"));
    errdefer if (stream_id) |s| allocator.free(s);

    return .{
        .close = false,
        .media_id = media_id,
        .title = title,
        .subtitle = subtitle,
        .season = if (getU64(root, "season")) |n| @intCast(@min(n, std.math.maxInt(u16))) else null,
        .episode = if (getU64(root, "episode")) |n| @intCast(@min(n, std.math.maxInt(u16))) else null,
        .stream_id = stream_id,
        .position_secs = getF64(root, "position_secs") orelse 0.0,
        .duration_secs = getF64(root, "duration_secs"),
        .percent = if (getF64(root, "percent")) |p| @floatCast(p) else 0.0,
    };
}

fn parseItemsArray(allocator: std.mem.Allocator, val: ?std.json.Value) ![]types.MediaItem {
    var list = std.ArrayList(types.MediaItem).init(allocator);
    errdefer {
        for (list.items) |*it| it.deinit(allocator);
        list.deinit();
    }
    if (val) |iv| {
        if (iv == .array) {
            for (iv.array.items) |item_val| {
                if (item_val != .object) continue;
                try list.ensureUnusedCapacity(1);
                list.appendAssumeCapacity(try parseMediaItem(allocator, item_val.object));
            }
        }
    }
    return try list.toOwnedSlice();
}

/// Parses `velvet_proto::FeedPageResponse` (infinite Browse / Genre / List walls).
fn legacyFeedPage(allocator: std.mem.Allocator, json_bytes: []const u8) !types.FeedPage {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidFeedPage;
    const root = parsed.value.object;

    var page = types.FeedPage{
        .feed = try allocator.dupe(u8, getStr(root, "feed") orelse "feed"),
        .title = &.{},
        .section = &.{},
        .page = if (getU64(root, "page")) |n| @intCast(@min(n, std.math.maxInt(u32))) else 1,
        .has_more = getBool(root, "has_more"),
    };
    errdefer page.deinit(allocator);
    page.title = try allocator.dupe(u8, getStr(root, "title") orelse "");
    page.section = try allocator.dupe(u8, getStr(root, "section") orelse "movies");
    page.items = try parseItemsArray(allocator, root.get("items"));
    return page;
}

/// Parses `velvet_proto::DiscoveryCatalog` (Genres & curated Lists per section).
pub fn parseDiscovery(allocator: std.mem.Allocator, json_bytes: []const u8) !types.DiscoveryCatalog {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidDiscovery;
    const root = parsed.value.object;

    var list = std.ArrayList(types.DiscoveryCategory).init(allocator);
    errdefer {
        for (list.items) |*c| c.deinit(allocator);
        list.deinit();
    }
    if (root.get("categories")) |cv| {
        if (cv == .array) {
            for (cv.array.items) |elem| {
                if (elem != .object) continue;
                const o = elem.object;
                const id = getStr(o, "id") orelse continue;
                const label = getStr(o, "label") orelse id;
                var cat = types.DiscoveryCategory{
                    .id = try allocator.dupe(u8, id),
                    .label = &.{},
                    .group = &.{},
                    .section = &.{},
                };
                errdefer cat.deinit(allocator);
                cat.label = try allocator.dupe(u8, label);
                cat.group = try allocator.dupe(u8, getStr(o, "group") orelse "genre");
                cat.section = try allocator.dupe(u8, getStr(o, "section") orelse "movies");
                try list.append(cat);
            }
        }
    }
    return .{ .categories = try list.toOwnedSlice() };
}

/// Per-episode score on the 0–10 scale (TMDB episodes and anime work units adapted by the shell).
/// Missing, zero/near-zero ("unrated") and out-of-range values are dropped.
fn parseEpisodeRating(o: std.json.ObjectMap) ?f32 {
    const f = getF64(o, "rating") orelse return null;
    if (!(f > 0.05 and f <= 10.0)) return null;
    return @floatCast(f);
}

fn parseEpisodes(allocator: std.mem.Allocator, val: ?std.json.Value) ![]types.EpisodeItem {
    var list = std.ArrayList(types.EpisodeItem).init(allocator);
    errdefer {
        for (list.items) |*e| e.deinit(allocator);
        list.deinit();
    }
    const v = val orelse return try list.toOwnedSlice();
    if (v != .array) return try list.toOwnedSlice();
    for (v.array.items) |elem| {
        if (elem != .object) continue;
        const o = elem.object;
        var ep = types.EpisodeItem{
            .season = if (getU64(o, "season")) |n| @intCast(@min(n, 65535)) else 1,
            .episode = if (getU64(o, "episode")) |n| @intCast(@min(n, 65535)) else 1,
            .title = try allocator.dupe(u8, getStr(o, "title") orelse "Episode"),
            .overview = &.{},
            .runtime_mins = if (getU64(o, "runtime_mins")) |n| @intCast(@min(n, 65535)) else null,
            .rating = parseEpisodeRating(o),
            .progress = parseProgress(o.get("progress")),
        };
        errdefer ep.deinit(allocator);
        ep.overview = try allocator.dupe(u8, getStrRaw(o, "overview"));
        ep.air_date = try types.dupeOpt(allocator, getStr(o, "air_date"));
        ep.still_path = try types.dupeOpt(allocator, getStr(o, "still_path"));
        try list.append(ep);
    }
    return try list.toOwnedSlice();
}

fn parseSeasons(allocator: std.mem.Allocator, val: ?std.json.Value) ![]types.SeasonSummary {
    var list = std.ArrayList(types.SeasonSummary).init(allocator);
    errdefer {
        for (list.items) |*s| s.deinit(allocator);
        list.deinit();
    }
    const v = val orelse return try list.toOwnedSlice();
    if (v != .array) return try list.toOwnedSlice();
    for (v.array.items) |elem| {
        if (elem != .object) continue;
        const o = elem.object;
        const num: u16 = if (getU64(o, "season_number")) |n| @intCast(@min(n, 65535)) else 1;
        var name_buf: [32]u8 = undefined;
        const fallback_name = std.fmt.bufPrint(&name_buf, "Season {d}", .{num}) catch "Season";
        var s = types.SeasonSummary{
            .season_number = num,
            .name = try allocator.dupe(u8, getStr(o, "name") orelse fallback_name),
            .overview = &.{},
            .episode_count = if (getU64(o, "episode_count")) |n| @intCast(@min(n, 65535)) else 0,
            .watched_count = if (getU64(o, "watched_count")) |n| @intCast(@min(n, 65535)) else 0,
            .in_progress_episode = if (getU64(o, "in_progress_episode")) |n| @intCast(@min(n, 65535)) else null,
            .rating = if (getF64(o, "rating")) |score|
                if (score > 0 and score <= 10) @floatCast(score) else null
            else
                null,
        };
        errdefer s.deinit(allocator);
        s.overview = try allocator.dupe(u8, getStrRaw(o, "overview"));
        s.poster_path = try types.dupeOpt(allocator, getStr(o, "poster_path"));
        try list.append(s);
    }
    return try list.toOwnedSlice();
}

/// Parses EITHER `SeriesDetailResponse` (has `item`/`seasons`) OR `SeasonEpisodesResponse` (has `season` + `episodes`).
fn legacySeriesPayload(allocator: std.mem.Allocator, json_bytes: []const u8) !types.SeriesPayload {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidSeriesPayload;
    const root = parsed.value.object;

    const item_val = root.get("item");
    if (item_val != null and item_val.? == .object) {
        var item = try parseMediaItem(allocator, item_val.?.object);
        errdefer item.deinit(allocator);
        const seasons = try parseSeasons(allocator, root.get("seasons"));
        errdefer {
            for (seasons) |*s| s.deinit(allocator);
            if (seasons.len > 0) allocator.free(seasons);
        }
        const episodes = try parseEpisodes(allocator, root.get("episodes"));
        errdefer types.freeEpisodes(allocator, episodes);

        var next_up: ?types.NextUpEpisode = null;
        if (root.get("next_up")) |nv| {
            if (nv == .object) {
                const o = nv.object;
                next_up = .{
                    .season = if (getU64(o, "season")) |n| @intCast(@min(n, 65535)) else 1,
                    .episode = if (getU64(o, "episode")) |n| @intCast(@min(n, 65535)) else 1,
                    .title = try allocator.dupe(u8, getStr(o, "title") orelse ""),
                    .resume_secs = getF64(o, "resume_secs") orelse 0.0,
                    .is_resume = getBool(o, "is_resume"),
                };
            }
        }
        const active: u16 = if (getU64(root, "active_season")) |n|
            @intCast(@min(n, 65535))
        else if (episodes.len > 0) episodes[0].season else if (seasons.len > 0) seasons[0].season_number else 1;
        errdefer if (next_up) |*n| n.deinit(allocator);
        const request_media_id = try types.dupeOpt(allocator, getStr(root, "request_media_id"));
        return .{ .detail = .{
            .item = item,
            .seasons = seasons,
            .active_season = active,
            .episodes = episodes,
            .next_up = next_up,
            .work_native = getBool(root, "work_native"),
            .request_media_id = request_media_id,
        } };
    }

    if (root.get("episodes") != null) {
        var out = types.SeasonEpisodes{
            .media_id = try allocator.dupe(u8, getStr(root, "media_id") orelse ""),
            .name = &.{},
            .tmdb_id = getU64(root, "tmdb_id") orelse 0,
            .season = if (getU64(root, "season")) |n| @intCast(@min(n, 65535)) else 1,
        };
        errdefer out.deinit(allocator);
        out.name = try allocator.dupe(u8, getStr(root, "name") orelse "");
        out.episodes = try parseEpisodes(allocator, root.get("episodes"));
        return .{ .season = out };
    }
    return error.InvalidSeriesPayload;
}

/// Parses `velvet_proto::PairingInfo` JSON.
pub fn parsePairingInfo(allocator: std.mem.Allocator, json_bytes: []const u8) !types.PairingInfo {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidPairingInfo;
    const root = parsed.value.object;

    var info = types.PairingInfo{
        .brain_name = &.{},
        .lan_url = &.{},
        .pair_code = &.{},
        .remote_url = &.{},
    };
    errdefer info.deinit(allocator);
    info.brain_name = try allocator.dupe(u8, getStrRaw(root, "brain_name"));
    info.lan_url = try allocator.dupe(u8, getStrRaw(root, "lan_url"));
    info.tailscale_url = try types.dupeOpt(allocator, getStr(root, "tailscale_url"));
    info.pair_code = try allocator.dupe(u8, getStrRaw(root, "pair_code"));
    info.remote_url = try allocator.dupe(u8, getStrRaw(root, "remote_url"));
    return info;
}

/// Parses active episodic playback queue + tray state from the Android shell.
pub fn parsePlaybackQueuePayload(allocator: std.mem.Allocator, json_bytes: []const u8) !types.PlaybackQueuePayload {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();

    if (parsed.value != .object) return error.InvalidPlaybackQueuePayload;
    const root = parsed.value.object;

    const current_season: u16 = if (getU64(root, "current_season")) |n| @intCast(@min(n, 65535)) else 1;
    var payload = types.PlaybackQueuePayload{
        .active = getBool(root, "active"),
        .series_id = &.{},
        .show_title = &.{},
        .is_anime = getBool(root, "is_anime"),
        .is_wrestling = getBool(root, "is_wrestling"),
        .current_season = current_season,
        .current_episode = if (getU64(root, "current_episode")) |n| @intCast(@min(n, 65535)) else 1,
        .episode_title = &.{},
        .credits_window_secs = if (getF64(root, "credits_window_secs")) |f| @max(0.0, @as(f32, @floatCast(f))) else 0.0,
        .credits_exact = getBool(root, "credits_exact"),
        .suppress_up_next = getBool(root, "suppress_up_next"),
        .buffering = getBool(root, "buffering"),
        .ended = getBool(root, "ended"),
        .segments_settled = getBool(root, "segments_settled"),
        .seekable = getBoolOpt(root, "seekable") orelse true,
        .suppress_auto_skip = getBool(root, "suppress_auto_skip"),
        .loaded_season = if (getU64(root, "loaded_season")) |n| @intCast(@min(n, 65535)) else current_season,
    };
    errdefer payload.deinit(allocator);

    if (getStr(root, "playback_id")) |pid| {
        const n = @min(pid.len, payload.playback_id_buf.len);
        @memcpy(payload.playback_id_buf[0..n], pid[0..n]);
        payload.playback_id_len = n;
    }

    if (root.get("segments")) |sv| {
        if (sv == .array) {
            var count: usize = 0;
            for (sv.array.items) |entry| {
                if (count >= types.MAX_SKIP_SEGMENTS) break;
                if (entry != .object) continue;
                const eo = entry.object;
                const kind_str = getStr(eo, "kind") orelse continue;
                const kind = types.SegmentKind.fromWire(kind_str) orelse continue;
                const start_raw = getF64(eo, "start") orelse continue;
                const end_raw = getF64(eo, "end") orelse continue;
                if (!std.math.isFinite(start_raw) or !std.math.isFinite(end_raw)) continue;
                if (start_raw < 0.0 or end_raw <= start_raw) continue;
                const start_s: f32 = types.sanitizeSecs(@floatCast(start_raw));
                const end_s: f32 = types.sanitizeSecs(@floatCast(end_raw));
                if (end_s - start_s < 2.0) continue;
                const seg = types.SkipSegment{
                    .kind = kind,
                    .start_secs = start_s,
                    .end_secs = end_s,
                    .exact = getBool(eo, "exact"),
                };
                // Insertion-sort by start_secs so segments are always chronological.
                var idx = count;
                while (idx > 0 and payload.segments[idx - 1].start_secs > seg.start_secs) : (idx -= 1) {
                    payload.segments[idx] = payload.segments[idx - 1];
                }
                payload.segments[idx] = seg;
                count += 1;
            }
            payload.segment_count = @intCast(count);
        }
    }

    if (root.get("ticks")) |tv| {
        if (tv == .array) {
            var tc: usize = 0;
            for (tv.array.items) |entry| {
                if (tc >= types.MAX_CHAPTER_TICKS) break;
                const v_opt: ?f64 = switch (entry) {
                    .float => |f| if (std.math.isFinite(f)) f else null,
                    .integer => |n| @floatFromInt(n),
                    else => null,
                };
                const v = v_opt orelse continue;
                if (v < 0.02 or v > 0.98) continue;
                payload.ticks[tc] = @floatCast(v);
                tc += 1;
            }
            payload.tick_count = @intCast(tc);
        }
    }

    payload.series_id = try allocator.dupe(u8, getStrRaw(root, "series_id"));
    payload.show_title = try allocator.dupe(u8, getStrRaw(root, "show_title"));
    payload.episode_title = try allocator.dupe(u8, getStrRaw(root, "episode_title"));
    payload.current_still_path = try types.dupeOpt(allocator, getStr(root, "current_still_path"));
    payload.backdrop_path = try types.dupeOpt(allocator, getStr(root, "backdrop_path"));
    payload.seasons = try parseSeasons(allocator, root.get("seasons"));
    payload.episodes = try parseEpisodes(allocator, root.get("episodes"));

    if (root.get("next_episode")) |nv| {
        if (nv == .object) {
            const no = nv.object;
            var next = types.NextEpisodeInfo{
                .season = if (getU64(no, "season")) |n| @intCast(@min(n, 65535)) else 1,
                .episode = if (getU64(no, "episode")) |n| @intCast(@min(n, 65535)) else 1,
                .title = &.{},
                .overview = &.{},
                .runtime_mins = if (getU64(no, "runtime_mins")) |n| @intCast(@min(n, 65535)) else null,
                .pre_resolved = getBool(no, "pre_resolved"),
            };
            errdefer next.deinit(allocator);
            next.title = try allocator.dupe(u8, getStr(no, "title") orelse "Next Episode");
            next.overview = try allocator.dupe(u8, getStrRaw(no, "overview"));
            next.still_path = try types.dupeOpt(allocator, getStr(no, "still_path"));
            payload.next_episode = next;
        }
    }

    return payload;
}

pub const SettingsPatch = struct {
    audio_output: ?types.AudioOutputSetting = null,
    resolved_audio_output: ?types.AudioOutputSetting = null,
    volume_leveling: ?bool = null,
    match_frame_rate: ?bool = null,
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

fn getBoolOpt(obj: std.json.ObjectMap, key: []const u8) ?bool {
    const val = obj.get(key) orelse return null;
    return switch (val) {
        .bool => |b| b,
        else => null,
    };
}

/// Parses the Brain's `GET /api/v1/system/update` body (`velvet_proto::UpdateStatus`) verbatim.
/// Only `current_version`, `latest_version` and `update_available` matter to the TV; `status`,
/// `enabled`, `release_url`, `checked_at` and `install_kind` are deliberately ignored (the TV has
/// no browser to open a release page, and the Brain already folds every state into
/// `update_available`). An empty body clears the notice.
pub fn parseBrainUpdate(allocator: std.mem.Allocator, json_bytes: []const u8) !types.BrainUpdate {
    var out = types.BrainUpdate{};
    if (std.mem.trim(u8, json_bytes, " \t\r\n").len == 0) return out;
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidBrainUpdatePayload;
    const o = parsed.value.object;
    out.setCurrent(getStrRaw(o, "current_version"));
    out.setLatest(getStrRaw(o, "latest_version"));
    out.update_available = getBoolOpt(o, "update_available") orelse false;
    return out;
}

pub const VideoGeometry = struct {
    aspect: ?f32 = null,
    fit: ?types.VideoFit = null,
};

/// `nativeSetVideoGeometryJson`: `{"aspect":2.39,"fit":"fill"}` (either key optional).
pub fn parseVideoGeometry(allocator: std.mem.Allocator, json_bytes: []const u8) !VideoGeometry {
    var parsed = try std.json.parseFromSlice(std.json.Value, allocator, json_bytes, .{});
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidVideoGeometry;
    const o = parsed.value.object;
    var g = VideoGeometry{};
    if (getF64(o, "aspect")) |a| {
        // 0 clears; anything outside a sane 0.5..4.0 band is noise from a broken stream.
        if (a == 0.0) {
            g.aspect = 0.0;
        } else if (std.math.isFinite(a) and a >= 0.5 and a <= 4.0) {
            g.aspect = @floatCast(a);
        }
    }
    if (getStr(o, "fit")) |s| g.fit = types.VideoFit.fromWire(s);
    return g;
}

/// Parses a partial or full Settings + Runtime JSON payload from the Android shell.
pub fn parseSettingsPatch(allocator: std.mem.Allocator, json_bytes: []const u8) !SettingsPatch {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidSettingsPayload;
    const o = parsed.value.object;

    var patch = SettingsPatch{};
    if (getStr(o, "audio_output")) |s| patch.audio_output = types.AudioOutputSetting.fromWire(s);
    if (getStr(o, "resolved_audio_output")) |s| {
        if (types.AudioOutputSetting.fromWire(s)) |a| {
            if (a != .auto) patch.resolved_audio_output = a;
        }
    }
    patch.volume_leveling = getBoolOpt(o, "volume_leveling");
    patch.match_frame_rate = getBoolOpt(o, "match_frame_rate");
    if (getStr(o, "audio_lang")) |s| patch.audio_lang = types.AudioLanguagePref.fromWire(s);
    if (getStr(o, "nav_sound")) |s| patch.nav_sound = types.NavSound.fromWire(s);
    if (getU64(o, "seek_step_secs")) |n| patch.seek_step = types.SeekStep.fromSecs(n);
    patch.instant_trailer = getBoolOpt(o, "instant_trailer");
    patch.trailer_sound = getBoolOpt(o, "trailer_sound");
    patch.auto_play_next = getBoolOpt(o, "auto_play_next");
    if (getStr(o, "skip_segments")) |s| patch.skip_segments = types.SkipSegmentsMode.fromWire(s);
    patch.chapters_enabled = getBoolOpt(o, "chapters_enabled");
    if (getU64(o, "tray_hint_uses")) |n| patch.tray_hint_uses = @intCast(@min(n, 255));
    patch.reduced_motion = getBoolOpt(o, "reduced_motion");
    if (getStr(o, "default_felt")) |s| patch.default_felt = dye.DyeId.fromWire(s);
    patch.adaptive_color = getBoolOpt(o, "adaptive_color");
    patch.wrestling_enabled = getBoolOpt(o, "wrestling_enabled");
    // `null` is Off (distinct from a missing key, which leaves Lights out unchanged); a number
    // must be a plausible bedtime (17:00..24:00 or 00:00..04:00, 1440 -> 0).
    if (o.get("lights_out_mins")) |v| switch (v) {
        .null => patch.lights_out = types.LightsOut.off,
        .integer => |n| patch.lights_out = types.LightsOut.fromWireMins(n),
        else => {},
    };

    if (getStr(o, "sub_default")) |s| patch.sub_default = types.SubtitleDefaultMode.fromWire(s);
    if (getStr(o, "sub_lang")) |s| patch.sub_lang = types.SubtitleLanguagePref.fromWire(s);
    if (getStr(o, "sub_style")) |s| patch.sub_style = types.SubtitleStyle.fromWire(s);
    if (getStr(o, "sub_color")) |s| patch.sub_color = types.SubtitleColor.fromWire(s);
    if (getStr(o, "sub_opacity")) |s| patch.sub_opacity = types.SubtitleOpacity.fromWire(s);
    if (getStr(o, "sub_size")) |s| patch.sub_size = types.SubtitleSize.fromWire(s);
    if (getStr(o, "sub_position")) |s| patch.sub_position = types.SubtitlePosition.fromWire(s);
    if (getStr(o, "sub_stream_styling")) |s| patch.sub_stream_styling = types.StreamStyling.fromWire(s);
    patch.sub_speaker_sfx = getBoolOpt(o, "sub_speaker_sfx");
    patch.sub_translate_foreign = getBoolOpt(o, "translate_foreign");

    if (o.get("brain_url") != null or o.get("brain_reachable") != null or o.get("brain_source") != null or o.get("device_model") != null or o.get("app_version") != null) {
        patch.has_runtime = true;
        if (o.get("brain_url") != null) patch.runtime.setBrainUrl(getStrRaw(o, "brain_url"));
        if (o.get("brain_error") != null) patch.runtime.setBrainError(getStrRaw(o, "brain_error"));
        if (getStr(o, "brain_source")) |s| {
            if (types.BrainSourceKind.fromWire(s)) |k| patch.runtime.brain_source = k;
        }
        if (getBoolOpt(o, "brain_reachable")) |b| {
            patch.runtime.brain_reachable = b;
            patch.runtime.brain_status_known = true;
        }
        if (getBoolOpt(o, "brain_socket_open")) |b| {
            patch.runtime.brain_socket_open = b;
            patch.runtime.brain_status_known = true;
        }
        if (getStr(o, "device_name")) |s| patch.runtime.setDeviceName(s);
        if (getStr(o, "device_model")) |s| patch.runtime.setDeviceModel(s);
        if (getStr(o, "device_id")) |s| patch.runtime.setDeviceId(s);
        if (getStr(o, "max_resolution")) |s| patch.runtime.setMaxResolution(s);
        if (getStr(o, "codecs")) |s| patch.runtime.setCodecs(s);
        if (getStr(o, "app_version")) |s| patch.runtime.setAppVersion(s);
        if (getU64(o, "max_bitrate_mbps")) |n| patch.runtime.max_bitrate_mbps = @intCast(@min(n, 65535));
        if (patch.resolved_audio_output) |r| patch.runtime.resolved_audio_output = r;
    }
    return patch;
}

/// Parses `PlaybackTracksJson` pushed from Android (`VelvetPlaybackController`) whenever
/// tracks load, selection changes, or external subtitles arrive.
pub fn parsePlaybackTracks(allocator: std.mem.Allocator, json_bytes: []const u8) !types.PlaybackTracksPayload {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidPlaybackTracksPayload;
    const o = parsed.value.object;

    const audio_label = try allocator.dupe(u8, getStrRaw(o, "audio_label"));
    errdefer allocator.free(audio_label);
    const subtitle_label = try allocator.dupe(u8, getStrRaw(o, "subtitle_label"));
    errdefer allocator.free(subtitle_label);
    const preferred_lang_label = try allocator.dupe(u8, getStr(o, "preferred_lang_label") orelse "English");
    errdefer allocator.free(preferred_lang_label);
    const external_message = try allocator.dupe(u8, getStrRaw(o, "external_message"));
    errdefer allocator.free(external_message);

    var sub_list = std.ArrayList(types.SubtitleTrackInfo).init(allocator);
    errdefer {
        for (sub_list.items) |*t| t.deinit(allocator);
        sub_list.deinit();
    }
    if (o.get("subtitle_tracks")) |sv| {
        if (sv == .array) {
            for (sv.array.items) |item| {
                if (item != .object) continue;
                const to = item.object;
                const id_raw = getStr(to, "id") orelse continue;
                const id = try allocator.dupe(u8, id_raw);
                errdefer allocator.free(id);
                const label = try allocator.dupe(u8, getStr(to, "label") orelse "Unknown");
                errdefer allocator.free(label);
                const detail = try allocator.dupe(u8, getStrRaw(to, "detail"));
                errdefer allocator.free(detail);
                const format = try allocator.dupe(u8, getStrRaw(to, "format"));
                errdefer allocator.free(format);
                const lang = try allocator.dupe(u8, getStrRaw(to, "lang"));
                errdefer allocator.free(lang);
                const lang_name = try allocator.dupe(u8, getStrRaw(to, "lang_name"));
                errdefer allocator.free(lang_name);
                try sub_list.append(.{
                    .id = id,
                    .label = label,
                    .detail = detail,
                    .format = format,
                    .lang = lang,
                    .lang_name = lang_name,
                    .preferred = getBoolOpt(to, "preferred") orelse false,
                    .selected = getBoolOpt(to, "selected") orelse false,
                    .forced = getBoolOpt(to, "forced") orelse false,
                    .sdh = getBoolOpt(to, "sdh") orelse false,
                    .external = getBoolOpt(to, "external") orelse false,
                    .is_bitmap = getBoolOpt(to, "is_bitmap") orelse false,
                });
            }
        }
    }

    var aud_list = std.ArrayList(types.AudioTrackInfo).init(allocator);
    errdefer {
        for (aud_list.items) |*t| t.deinit(allocator);
        aud_list.deinit();
    }
    if (o.get("audio_tracks")) |av| {
        if (av == .array) {
            for (av.array.items) |item| {
                if (item != .object) continue;
                const to = item.object;
                const id_raw = getStr(to, "id") orelse continue;
                const id = try allocator.dupe(u8, id_raw);
                errdefer allocator.free(id);
                const label = try allocator.dupe(u8, getStr(to, "label") orelse "Unknown");
                errdefer allocator.free(label);
                const codec = try allocator.dupe(u8, getStrRaw(to, "codec"));
                errdefer allocator.free(codec);
                const detail = try allocator.dupe(u8, getStrRaw(to, "detail"));
                errdefer allocator.free(detail);
                const lang = try allocator.dupe(u8, getStrRaw(to, "lang"));
                errdefer allocator.free(lang);
                try aud_list.append(.{
                    .id = id,
                    .label = label,
                    .codec = codec,
                    .detail = detail,
                    .lang = lang,
                    .selected = getBoolOpt(to, "selected") orelse false,
                });
            }
        }
    }

    const unsup = getU64(o, "unsupported_sub_count") orelse 0;
    var sync_available = false;
    var sync_original = false;
    if (o.get("sync_timing")) |sv| {
        if (sv == .object) {
            sync_available = getBoolOpt(sv.object, "available") orelse false;
            sync_original = getBoolOpt(sv.object, "original") orelse false;
        }
    }
    return .{
        .audio_label = audio_label,
        .subtitle_label = subtitle_label,
        .text_disabled = getBoolOpt(o, "text_disabled") orelse false,
        .active_is_bitmap = getBoolOpt(o, "active_is_bitmap") orelse false,
        .unsupported_sub_count = @intCast(@min(unsup, 65535)),
        .has_preferred_sub = getBoolOpt(o, "has_preferred_sub") orelse false,
        .preferred_lang_label = preferred_lang_label,
        .external_status = types.ExternalSubStatus.fromWire(getStrRaw(o, "external_status")),
        .external_message = external_message,
        .subtitle_tracks = try sub_list.toOwnedSlice(),
        .audio_tracks = try aud_list.toOwnedSlice(),
        .sync_available = sync_available,
        .sync_original = sync_original,
    };
}

/// Parses `nativeSetPlaybackInfoJson` (Wave 2A contract §1):
/// `{"chapters":[{"start":0.0,"title":"Prologue"},...],"print":"4K · …"|null,"print_verified":bool}`.
/// Chapters are kept ascending, deduped within 0.5 s, capped at 128, with display-ready titles.
pub fn parsePlaybackInfo(allocator: std.mem.Allocator, json_bytes: []const u8) !types.PlaybackInfoPayload {
    var parsed = try parseDocument(allocator, json_bytes);
    defer parsed.deinit();
    if (parsed.value != .object) return error.InvalidPlaybackInfoPayload;
    const root = parsed.value.object;

    var out = types.PlaybackInfoPayload{ .print_verified = getBool(root, "print_verified") };
    errdefer out.deinit(allocator);

    var list = std.ArrayList(types.PlaybackChapter).init(allocator);
    errdefer {
        for (list.items) |c| {
            if (c.title.len > 0) allocator.free(c.title);
        }
        list.deinit();
    }
    if (root.get("chapters")) |cv| {
        if (cv == .array) {
            var last_start: f32 = -1.0;
            for (cv.array.items) |entry| {
                if (list.items.len >= types.MAX_PLAYBACK_CHAPTERS) break;
                if (entry != .object) continue;
                const eo = entry.object;
                const start_raw = getF64(eo, "start") orelse continue;
                if (start_raw < 0.0) continue;
                const start: f32 = types.sanitizeSecs(@floatCast(start_raw));
                if (list.items.len > 0 and start < last_start + 0.5) continue;
                const title = try types.chapterDisplayTitle(allocator, getStrRaw(eo, "title"));
                list.append(.{ .start_secs = start, .title = title }) catch |err| {
                    if (title.len > 0) allocator.free(title);
                    return err;
                };
                last_start = start;
            }
        }
    }
    out.chapters = try list.toOwnedSlice();
    if (getStr(root, "print")) |p| {
        const trimmed = std.mem.trim(u8, p, " \t\r\n");
        if (trimmed.len > 0) out.print = try allocator.dupe(u8, trimmed);
    }
    return out;
}
