const std = @import("std");
const types = @import("types.zig");

fn getStr(obj: std.json.ObjectMap, key: []const u8) ?[]const u8 {
    const val = obj.get(key) orelse return null;
    return switch (val) {
        .string => |s| if (s.len > 0) s else null,
        else => null,
    };
}

fn getStrRaw(obj: std.json.ObjectMap, key: []const u8) []const u8 {
    const val = obj.get(key) orelse return "";
    return switch (val) {
        .string => |s| s,
        else => "",
    };
}

fn getU64(obj: std.json.ObjectMap, key: []const u8) ?u64 {
    const val = obj.get(key) orelse return null;
    return switch (val) {
        .integer => |n| if (n >= 0) @intCast(n) else null,
        .float => |f| if (f >= 0) @intFromFloat(f) else null,
        else => null,
    };
}

fn getI32(obj: std.json.ObjectMap, key: []const u8) ?i32 {
    const val = obj.get(key) orelse return null;
    return switch (val) {
        .integer => |n| @intCast(std.math.clamp(n, std.math.minInt(i32), std.math.maxInt(i32))),
        .float => |f| @intFromFloat(f),
        else => null,
    };
}

fn getF64(obj: std.json.ObjectMap, key: []const u8) ?f64 {
    const val = obj.get(key) orelse return null;
    return switch (val) {
        .float => |f| f,
        .integer => |n| @floatFromInt(n),
        else => null,
    };
}

fn getBool(obj: std.json.ObjectMap, key: []const u8) bool {
    const val = obj.get(key) orelse return false;
    return switch (val) {
        .bool => |b| b,
        else => false,
    };
}

fn parseRgbTriplet(val: ?std.json.Value, fallback: [3]u8) [3]u8 {
    const v = val orelse return fallback;
    if (v != .array or v.array.items.len < 3) return fallback;
    var out = fallback;
    for (0..3) |i| {
        out[i] = switch (v.array.items[i]) {
            .integer => |n| @intCast(std.math.clamp(n, 0, 255)),
            .float => |f| @intFromFloat(std.math.clamp(f, 0.0, 255.0)),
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
    };
}

fn dupOpt(allocator: std.mem.Allocator, s: ?[]const u8) !?[]u8 {
    const str = s orelse return null;
    return try allocator.dupe(u8, str);
}

fn parseMediaItem(allocator: std.mem.Allocator, obj: std.json.ObjectMap) !types.MediaItem {
    var item = types.MediaItem{
        .id = try allocator.dupe(u8, getStr(obj, "id") orelse "unknown"),
        .kind = types.MediaKind.fromStr(getStr(obj, "kind") orelse "movie"),
        .title = try allocator.dupe(u8, getStr(obj, "title") orelse "Untitled"),
        .year = if (getU64(obj, "year")) |n| @intCast(@min(n, 9999)) else null,
        .overview = try allocator.dupe(u8, getStrRaw(obj, "overview")),
        .rating = if (getF64(obj, "rating")) |f| @floatCast(f) else null,
        .mdblist_score = if (getU64(obj, "mdblist_score")) |n| @intCast(@min(n, 100)) else null,
        .runtime_mins = if (getU64(obj, "runtime_mins")) |n| @intCast(@min(n, 65535)) else null,
        .palette = parsePalette(obj.get("palette")),
        .progress = parseProgress(obj.get("progress")),
    };
    errdefer item.deinit(allocator);

    if (obj.get("ids")) |ids_val| {
        if (ids_val == .object) {
            item.ids.tmdb = getU64(ids_val.object, "tmdb");
            item.ids.imdb = try dupOpt(allocator, getStr(ids_val.object, "imdb"));
            item.ids.trakt = getU64(ids_val.object, "trakt");
        }
    }

    item.premiered = try dupOpt(allocator, getStr(obj, "premiered"));
    item.certification = try dupOpt(allocator, getStr(obj, "certification"));
    item.director = try dupOpt(allocator, getStr(obj, "director"));
    item.poster_path = try dupOpt(allocator, getStr(obj, "poster_path"));
    item.landscape_path = try dupOpt(allocator, getStr(obj, "landscape_path"));
    item.backdrop_path = try dupOpt(allocator, getStr(obj, "backdrop_path"));
    item.clearlogo_path = try dupOpt(allocator, getStr(obj, "clearlogo_path"));
    item.trailer_youtube_key = try dupOpt(allocator, getStr(obj, "trailer_youtube_key"));

    if (obj.get("genres")) |gv| {
        if (gv == .array and gv.array.items.len > 0) {
            var list = std.ArrayList([]u8).init(allocator);
            errdefer {
                for (list.items) |g| allocator.free(g);
                list.deinit();
            }
            for (gv.array.items) |elem| {
                if (elem == .string and elem.string.len > 0) {
                    try list.append(try allocator.dupe(u8, elem.string));
                }
            }
            item.genres = try list.toOwnedSlice();
        }
    }

    return item;
}

/// Parses `velvet_proto::HomeSnapshot` JSON cleanly with defensive defaults.
pub fn parseHomeSnapshot(allocator: std.mem.Allocator, json_bytes: []const u8) !types.HomeSnapshot {
    var parsed = try std.json.parseFromSlice(std.json.Value, allocator, json_bytes, .{});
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

    if (root.get("rails")) |rv| {
        if (rv == .array) {
            for (rv.array.items) |rail_val| {
                if (rail_val != .object) continue;
                const ro = rail_val.object;
                var rail = types.HomeRail{
                    .id = try allocator.dupe(u8, getStr(ro, "id") orelse "rail"),
                    .section = try allocator.dupe(u8, getStr(ro, "section") orelse "movies"),
                    .title = try allocator.dupe(u8, getStr(ro, "title") orelse "Browse"),
                    .card_style = types.CardStyle.fromStr(getStr(ro, "card_style") orelse "poster"),
                };
                errdefer rail.deinit(allocator);

                var items_list = std.ArrayList(types.MediaItem).init(allocator);
                errdefer {
                    for (items_list.items) |*it| it.deinit(allocator);
                    items_list.deinit();
                }

                if (ro.get("items")) |iv| {
                    if (iv == .array) {
                        for (iv.array.items) |item_val| {
                            if (item_val != .object) continue;
                            try items_list.append(try parseMediaItem(allocator, item_val.object));
                        }
                    }
                }
                rail.items = try items_list.toOwnedSlice();
                try rails_list.append(rail);
            }
        }
    }

    return .{
        .brain_name = brain_name,
        .rails = try rails_list.toOwnedSlice(),
    };
}

fn parseStreamCandidate(allocator: std.mem.Allocator, obj: std.json.ObjectMap) !types.StreamCandidate {
    var parsed_rel = types.ParsedRelease{
        .codec = try allocator.dupe(u8, "HEVC"),
        .hdr = try allocator.dupe(u8, "SDR"),
        .audio = try allocator.dupe(u8, "AC3"),
        .channels = try allocator.dupe(u8, ""),
    };
    errdefer parsed_rel.deinit(allocator);

    if (obj.get("parsed")) |pv| {
        if (pv == .object) {
            const po = pv.object;
            parsed_rel.resolution = if (getU64(po, "resolution")) |n| @intCast(@min(n, 8192)) else 0;
            allocator.free(parsed_rel.codec);
            parsed_rel.codec = try allocator.dupe(u8, getStr(po, "codec") orelse "UNKNOWN");
            allocator.free(parsed_rel.hdr);
            parsed_rel.hdr = try allocator.dupe(u8, getStr(po, "hdr") orelse "SDR");
            allocator.free(parsed_rel.audio);
            parsed_rel.audio = try allocator.dupe(u8, getStr(po, "audio") orelse "UNKNOWN");
            allocator.free(parsed_rel.channels);
            parsed_rel.channels = try allocator.dupe(u8, getStrRaw(po, "channels"));
            parsed_rel.is_remux = getBool(po, "is_remux");
            parsed_rel.is_webdl = getBool(po, "is_webdl");
            parsed_rel.is_cam = getBool(po, "is_cam");
        }
    }

    var cand = types.StreamCandidate{
        .id = try allocator.dupe(u8, getStr(obj, "id") orelse "stream"),
        .provider = try allocator.dupe(u8, getStr(obj, "provider") orelse "scraper"),
        .raw_title = try allocator.dupe(u8, getStr(obj, "raw_title") orelse "Unknown Release"),
        .size_bytes = getU64(obj, "size_bytes") orelse 0,
        .seeders = if (getU64(obj, "seeders")) |n| @intCast(@min(n, std.math.maxInt(u32))) else 0,
        .cached = getBool(obj, "cached"),
        .parsed = parsed_rel,
        .score = getI32(obj, "score") orelse 0,
        .optical_badge = types.OpticalAudioBadge.fromStr(getStr(obj, "optical_badge") orelse "unknown"),
    };
    errdefer cand.deinit(allocator);

    cand.debrid_provider = try dupOpt(allocator, getStr(obj, "debrid_provider"));
    cand.filename = try dupOpt(allocator, getStr(obj, "filename"));
    cand.direct_url = try dupOpt(allocator, getStr(obj, "direct_url"));
    return cand;
}

/// Parses `velvet_proto::StreamResolveResponse` JSON.
pub fn parseStreamResolveResponse(allocator: std.mem.Allocator, json_bytes: []const u8) !types.StreamResolveResponse {
    var parsed = try std.json.parseFromSlice(std.json.Value, allocator, json_bytes, .{});
    defer parsed.deinit();

    if (parsed.value != .object) return error.InvalidStreamsResponse;
    const root = parsed.value.object;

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
                try cands.append(try parseStreamCandidate(allocator, elem.object));
            }
        }
    }

    return .{
        .elapsed_ms = getU64(root, "elapsed_ms") orelse 0,
        .candidates = try cands.toOwnedSlice(),
    };
}
