//! The high-volume wire schemas. Only returned data owns allocations; fields
//! are decoded as they arrive, in any order, and unrecognized values are skipped.
const std = @import("std");
const types = @import("types.zig");
const wire = @import("kiln-core").json.cursor;
const Cursor = wire.Cursor;
const Object = wire.Object;
const Array = wire.Array;
const Error = wire.Error;
const Allocator = std.mem.Allocator;

fn start(a: Allocator, bytes: []const u8, comptime invalid: anyerror) !Cursor {
    var r = Cursor{ .a = a, .rest = bytes };
    r.space();
    if (!try r.begin('{')) {
        try r.finish();
        return invalid;
    }
    return r;
}

// Element readers initialize the output before their first fallible operation.
// Building the array in place lets the list's cleanup own partial elements too.
fn objectList(r: *Cursor, comptime T: type, comptime read: fn (*Cursor, *T) Error!void, comptime limit: usize) Error![]T {
    if (!try r.begin('[')) return &.{};
    var arr = Array{};
    var list: std.ArrayList(T) = .empty;
    errdefer {
        for (list.items) |*item| item.deinit(r.a);
        list.deinit(r.a);
    }
    while (try r.nextElement(&arr)) {
        if (list.items.len == limit) {
            try r.skip();
        } else if (try r.begin('{')) {
            try read(r, try list.addOne(r.a));
        }
    }
    return list.toOwnedSlice(r.a);
}

fn enumText(r: *Cursor, comptime T: type, comptime max_len: usize) Error!T {
    const s = try r.text();
    var buf: [max_len]u8 = undefined;
    return T.fromStr(if (s.len <= buf.len) try s.view(&buf) else "");
}

fn defaultString(a: Allocator, s: *[]u8, fallback: []const u8) Error!void {
    if (s.len == 0) s.* = try a.dupe(u8, fallback);
}

const GenreText = struct {
    inline_items: [4]wire.String = undefined,
    overflow: std.ArrayList(wire.String) = .empty,
    len: usize = 0,

    fn read(self: *GenreText, r: *Cursor) Error!void {
        if (!try r.begin('[')) return;
        var arr = Array{};
        while (try r.nextElement(&arr)) {
            const s = try r.text();
            if (s.len == 0) continue;
            if (self.len < self.inline_items.len) {
                self.inline_items[self.len] = s;
            } else try self.overflow.append(r.a, s);
            self.len += 1;
        }
    }

    fn get(self: *const GenreText, i: usize) wire.String {
        return if (i < self.inline_items.len) self.inline_items[i] else self.overflow.items[i - self.inline_items.len];
    }
};

fn triplet(r: *Cursor, fallback: [3]u8) Error![3]u8 {
    if (!try r.begin('[')) return fallback;
    var arr = Array{};
    var out = fallback;
    for (&out) |*ch| {
        if (!try r.nextElement(&arr)) return fallback;
        ch.* = (try r.rgbByte()) orelse ch.*;
    }
    while (try r.nextElement(&arr)) try r.skip();
    return out;
}

fn palette(r: *Cursor) Error!types.AdaptivePalette {
    var out = types.AdaptivePalette.default;
    if (!try r.begin('{')) return out;
    var obj = Object{};
    defer obj.deinit(r.a);
    const Key = enum { focus_rgb, ambient_rgb, on_focus_rgb };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .focus_rgb => out.focus_rgb = try triplet(r, out.focus_rgb),
        .ambient_rgb => out.ambient_rgb = try triplet(r, out.ambient_rgb),
        .on_focus_rgb => out.on_focus_rgb = try triplet(r, out.on_focus_rgb),
    };
    return out;
}

// Keep short-lived decoded text out of the caller's retained allocation graph.
fn textView(s: wire.String, a: Allocator) Error![]const u8 {
    return if (s.raw.len == s.len) s.raw else try s.dupe(a);
}

pub fn progress(r: *Cursor) Error!?types.WatchProgress {
    if (!try r.begin('{')) return null;
    var obj = Object{};
    defer obj.deinit(r.a);
    var out = types.WatchProgress{};
    const Key = enum { season, episode, position_secs, duration_secs, percent, watched, last_played };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .season => out.season = try r.uint(u16, 65535),
        .episode => out.episode = try r.uint(u16, 65535),
        .position_secs => out.position_secs = types.sanitizePosSecs((try r.real()) orelse 0),
        .duration_secs => out.duration_secs = if (try r.real()) |d| types.sanitizeDurSecs(d) else null,
        .percent => out.percent = types.sanitizePercent((try r.real32()) orelse 0),
        .watched => out.watched = (try r.boolean()) orelse false,
        .last_played => {
            var scratch_buf: [64]u8 = undefined;
            var scratch: std.heap.BufferFirstAllocator = .init(&scratch_buf, r.a);
            const a = scratch.allocator();
            const s = try r.text();
            const text = try textView(s, a);
            defer if (s.raw.len != s.len) a.free(text);
            out.last_played_epoch = @import("json_parse.zig").parseRfc3339Epoch(text);
        },
    };
    return out;
}

fn upNext(r: *Cursor) Error!?types.UpNextRef {
    if (!try r.begin('{')) return null;
    var obj = Object{};
    defer obj.deinit(r.a);
    var out = types.UpNextRef{ .season = 0, .episode = 0 };
    var parsed_season: ?u16 = null;
    while (try r.field(enum { season, display_season, episode, work_id }, &obj)) |key| switch (key) {
        .work_id => out.work_id = try r.signed(i64),
        .season => parsed_season = try r.strictU16(),
        .display_season => out.display_season = try r.strictU16(),
        .episode => out.episode = (try r.strictU16()) orelse 0,
    };
    out.season = parsed_season orelse return null;
    return if (out.episode != 0) out else null;
}

fn seriesRun(r: *Cursor) Error!?types.SeriesRun {
    if (!try r.begin('{')) return null;
    var obj = Object{};
    defer obj.deinit(r.a);
    var out = types.SeriesRun{};
    while (try r.field(enum { episodes, total_mins, finished_year }, &obj)) |key| switch (key) {
        .episodes => out.episodes = (try r.uint(u16, 65535)) orelse 0,
        .total_mins => out.total_mins = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        .finished_year => out.finished_year = try r.uint(u16, 9999),
    };
    return if (out.episodes != 0) out else null;
}

fn endedStatus(r: *Cursor) Error!?bool {
    const value = try r.text();
    if (value.len == 0) return null;
    var buf: [16]u8 = undefined;
    if (value.len > buf.len) return false;
    const status = try value.view(&buf);
    for ([_][]const u8{ "ended", "canceled", "cancelled", "finished", "completed" }) |s| {
        if (std.ascii.eqlIgnoreCase(status, s)) return true;
    }
    return false;
}

fn airing(r: *Cursor) Error!?types.AnimeAiringInfo {
    if (!try r.begin('{')) return null;
    var obj = Object{};
    defer obj.deinit(r.a);
    var out = types.AnimeAiringInfo{};
    while (try r.field(enum { next_episode, next_airing_at, episode_count, status }, &obj)) |key| switch (key) {
        .status => out.ended = (try endedStatus(r)) orelse false,
        .next_episode => out.next_episode = try r.uint(u32, std.math.maxInt(u32)),
        .next_airing_at => out.next_airing_at = try r.signed(i64),
        .episode_count => out.episode_count = try r.uint(u32, std.math.maxInt(u32)),
    };
    return out;
}

fn externalIds(r: *Cursor, out: *types.ExternalIds) Error!void {
    if (!try r.begin('{')) return;
    var obj = Object{};
    defer obj.deinit(r.a);
    while (try r.field(enum { tmdb, imdb, trakt }, &obj)) |key| switch (key) {
        .tmdb => out.tmdb = try r.uint(u64, std.math.maxInt(u64)),
        .imdb => out.imdb = try r.optString(),
        .trakt => out.trakt = try r.uint(u64, std.math.maxInt(u64)),
    };
}

const MediaText = struct {
    id: wire.String = .{},
    title: wire.String = .{},
    overview: wire.String = .{},
    premiered: wire.String = .{},
    certification: wire.String = .{},
    director: wire.String = .{},
    poster_path: wire.String = .{},
    landscape_path: wire.String = .{},
    backdrop_path: wire.String = .{},
    clearlogo_path: wire.String = .{},
    trailer_youtube_key: wire.String = .{},
};

fn packItemText(a: Allocator, out: *types.MediaItem, texts: *const MediaText, genres: *const GenreText) Error![]align(@alignOf([]u8)) u8 {
    const fields = @typeInfo(MediaText).@"struct".field_names;
    const table_len = std.math.mul(usize, genres.len, @sizeOf([]u8)) catch return error.OutOfMemory;
    var n = table_len;
    inline for (fields) |f_name| {
        n = std.math.add(usize, n, @field(texts, f_name).len) catch return error.OutOfMemory;
    }
    for (0..genres.len) |i| {
        n = std.math.add(usize, n, genres.get(i).len) catch return error.OutOfMemory;
    }
    const storage = try a.alignedAlloc(u8, .of([]u8), n);
    const table: [*][]u8 = @ptrCast(storage.ptr);
    out.genres = table[0..genres.len];
    var tail = storage[table_len..];
    inline for (fields) |f_name| {
        const text = @field(texts, f_name);
        if (text.len != 0) {
            const dst = tail[0..text.len];
            text.copy(dst);
            @field(out, f_name) = dst;
            tail = tail[text.len..];
        }
    }
    for (out.genres, 0..) |*slot, i| {
        const text = genres.get(i);
        slot.* = tail[0..text.len];
        text.copy(slot.*);
        tail = tail[text.len..];
    }
    return storage;
}

fn withDefault(s: *wire.String, fallback: []const u8) void {
    if (s.len == 0) s.* = .{ .raw = fallback, .len = fallback.len };
}

fn mediaItem(r: *Cursor, out: *types.MediaItem) Error!void {
    out.* = .{ .id = &.{}, .title = &.{}, .overview = &.{} };
    var text = MediaText{};
    var status_ended: ?bool = null;
    var genres = GenreText{};
    defer genres.overflow.deinit(r.a);
    var obj = Object{};
    defer obj.deinit(r.a);
    const Key = enum {
        id,
        kind,
        title,
        year,
        overview,
        rating,
        mdblist_score,
        runtime_mins,
        palette,
        progress,
        up_next,
        work_id,
        poster_has_title,
        backdrop_is_composed,
        run,
        status,
        ended,
        owned,
        print_ready,
        saved,
        watched,
        airing,
        ids,
        premiered,
        certification,
        director,
        poster_path,
        landscape_path,
        backdrop_path,
        clearlogo_path,
        trailer_youtube_key,
        genres,
    };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .kind => out.kind = try enumText(r, types.MediaKind, 6),
        .year => out.year = try r.uint(u16, 9999),
        .rating => out.rating = if (try r.real32()) |score| (if (std.math.isFinite(score) and score >= 0.0 and score <= 10.0) score else null) else null,
        .mdblist_score => out.mdblist_score = try r.uint(u8, 100),
        .runtime_mins => out.runtime_mins = try r.uint(u16, 65535),
        .palette => out.palette = try palette(r),
        .progress => out.progress = try progress(r),
        .up_next => out.up_next = try upNext(r),
        .work_id => out.work_id = try r.signed(i64),
        .poster_has_title => out.poster_has_title = (try r.boolean()) orelse true,
        .backdrop_is_composed => out.backdrop_is_composed = (try r.boolean()) orelse false,
        .run => out.run = try seriesRun(r),
        .status => status_ended = try endedStatus(r),
        .ended => out.ended = try r.boolean(),
        .owned => out.owned = try r.boolean(),
        .print_ready => {
            const s = try r.text();
            var buf: [8]u8 = undefined;
            out.print_ready = s.len == buf.len and std.mem.eql(u8, try s.view(&buf), "4K ready");
        },
        .saved => out.saved = (try r.boolean()) orelse false,
        .watched => out.watched = (try r.boolean()) orelse false,
        .airing => out.airing = try airing(r),
        .ids => try externalIds(r, &out.ids),
        .genres => try genres.read(r),
        inline else => |k| @field(text, @tagName(k)) = try r.text(),
    };
    out.ended = out.ended orelse status_ended;
    withDefault(&text.id, "unknown");
    withDefault(&text.title, "Untitled");
    out.wire_text = try packItemText(r.a, out, &text, &genres);
}

pub fn items(r: *Cursor) Error![]types.MediaItem {
    return objectList(r, types.MediaItem, mediaItem, std.math.maxInt(usize));
}

const ConnectionFields = struct {
    role: ?types.ConnectionRole = null,
    kind: wire.String = .{},
    id: wire.String = .{},
    name: wire.String = .{},
    titles: u32 = 0,

    fn build(self: ConnectionFields, a: Allocator) Error!?types.ConnectionRef {
        const role = self.role orelse return null;
        if (self.kind.len == 0 or self.kind.len > 16 or self.id.len == 0 or self.id.len > 64 or self.name.len == 0) return null;
        var kind_buf: [16]u8 = undefined;
        var id_buf: [64]u8 = undefined;
        var scratch_buf: [96]u8 = undefined;
        var scratch: std.heap.BufferFirstAllocator = .init(&scratch_buf, a);
        const temp = scratch.allocator();
        const name = try textView(self.name, temp);
        defer if (self.name.raw.len != self.name.len) temp.free(name);
        return types.ConnectionRef.init(role, try self.kind.view(&kind_buf), try self.id.view(&id_buf), name, self.titles);
    }
};

fn roleValue(r: *Cursor) Error!?types.ConnectionRole {
    const s = try r.text();
    var buf: [16]u8 = undefined;
    return if (s.len <= buf.len) types.ConnectionRole.fromWire(try s.view(&buf)) else null;
}

fn connection(r: *Cursor) Error!?types.ConnectionRef {
    var obj = Object{};
    defer obj.deinit(r.a);
    var c = ConnectionFields{};
    while (try r.field(enum { role, kind, id, name, titles }, &obj)) |key| switch (key) {
        .role => c.role = try roleValue(r),
        .kind => c.kind = try r.text(),
        .id => c.id = try r.text(),
        .name => c.name = try r.text(),
        .titles => c.titles = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
    };
    return c.build(r.a);
}

fn connections(r: *Cursor, out: []types.ConnectionRef) Error!usize {
    if (!try r.begin('[')) return 0;
    var arr = Array{};
    var n: usize = 0;
    while (try r.nextElement(&arr)) {
        if (n == out.len) {
            try r.skip();
        } else if (try r.begin('{')) {
            if (try connection(r)) |c| {
                out[n] = c;
                n += 1;
            }
        }
    }
    return n;
}

fn rails(r: *Cursor, home: *types.HomeSnapshot) Error![]types.HomeRail {
    if (!try r.begin('[')) return &.{};
    var arr = Array{};
    var list: std.ArrayList(types.HomeRail) = .empty;
    errdefer {
        for (list.items) |*rail| rail.deinit(r.a);
        list.deinit(r.a);
    }
    while (try r.nextElement(&arr)) {
        if (!try r.begin('{')) continue;
        var obj = Object{};
        defer obj.deinit(r.a);
        const rail = try list.addOne(r.a);
        rail.* = .{ .id = &.{}, .section = &.{}, .title = &.{} };
        var hops: [types.MAX_SEARCH_HOPS]types.ConnectionRef = undefined;
        var hop_count: usize = 0;
        while (try r.field(enum { id, section, title, card_style, items, entities }, &obj)) |key| switch (key) {
            .id => rail.id = try r.string(),
            .section => rail.section = try r.string(),
            .title => rail.title = try r.string(),
            .card_style => rail.card_style = try enumText(r, types.CardStyle, 16),
            .items => rail.items = try items(r),
            .entities => if (home.search_hop_count == 0) {
                hop_count = try connections(r, &hops);
            } else try r.skip(),
        };
        try defaultString(r.a, &rail.id, "rail");
        try defaultString(r.a, &rail.section, "movies");
        try defaultString(r.a, &rail.title, "Browse");
        // Wait for the complete rail. JSON may put the items before the rail ID.
        if (std.mem.startsWith(u8, rail.id, "library:")) {
            for (rail.items) |*item| item.owned = item.owned orelse true;
        }
        if (std.mem.startsWith(u8, rail.id, "newly_ready_")) {
            for (rail.items) |*item| {
                if (!item.isEpisodic() or item.up_next == null) continue;
                item.newly_ready_episode = true;
                item.setProgress(item.progress);
            }
        }
        if (hop_count != 0 and std.mem.eql(u8, rail.id, "search")) {
            @memcpy(home.search_hops[0..hop_count], hops[0..hop_count]);
            home.search_hop_count = hop_count;
        }
    }
    return list.toOwnedSlice(r.a);
}

pub fn parseHomeSnapshot(a: Allocator, bytes: []const u8) !types.HomeSnapshot {
    var r = try start(a, bytes, error.InvalidHomeSnapshot);
    var out = types.HomeSnapshot{ .brain_name = &.{} };
    errdefer out.deinit(a);
    var obj = Object{};
    defer obj.deinit(a);
    while (try r.field(enum { brain_name, rails }, &obj)) |key| switch (key) {
        .brain_name => out.brain_name = try r.string(),
        .rails => out.rails = try rails(&r, &out),
    };
    try r.finish();
    try defaultString(a, &out.brain_name, "Velvet Brain");
    return out;
}

pub fn parseFeedPage(a: Allocator, bytes: []const u8) !types.FeedPage {
    var r = try start(a, bytes, error.InvalidFeedPage);
    var out = types.FeedPage{ .feed = &.{}, .title = &.{}, .section = &.{} };
    errdefer out.deinit(a);
    var obj = Object{};
    defer obj.deinit(a);
    while (try r.field(enum { feed, title, section, page, has_more, items }, &obj)) |key| switch (key) {
        .feed => out.feed = try r.string(),
        .title => out.title = try r.string(),
        .section => out.section = try r.string(),
        .page => out.page = (try r.uint(u32, std.math.maxInt(u32))) orelse 1,
        .has_more => out.has_more = (try r.boolean()) orelse false,
        .items => out.items = try items(&r),
    };
    try r.finish();
    try defaultString(a, &out.feed, "feed");
    if (std.mem.startsWith(u8, out.feed, "library:")) {
        for (out.items) |*item| item.owned = item.owned orelse true;
    }
    try defaultString(a, &out.section, "movies");
    return out;
}

fn parsedRelease(r: *Cursor, out: *types.ParsedRelease) Error!void {
    const is_obj = try r.begin('{');
    if (is_obj) {
        var obj = Object{};
        defer obj.deinit(r.a);
        const Key = enum { resolution, codec, hdr, audio, channels, is_remux, is_webdl, is_cam };
        while (try r.field(Key, &obj)) |key| switch (key) {
            .resolution => out.resolution = (try r.uint(u16, 8192)) orelse 0,
            .codec => out.codec = try r.string(),
            .hdr => out.hdr = try r.string(),
            .audio => out.audio = try r.string(),
            .channels => out.channels = try r.string(),
            .is_remux => out.is_remux = (try r.boolean()) orelse false,
            .is_webdl => out.is_webdl = (try r.boolean()) orelse false,
            .is_cam => out.is_cam = (try r.boolean()) orelse false,
        };
    }
    try defaultString(r.a, &out.codec, if (is_obj) "UNKNOWN" else "HEVC");
    try defaultString(r.a, &out.hdr, "SDR");
    try defaultString(r.a, &out.audio, if (is_obj) "UNKNOWN" else "AC3");
}

fn candidate(r: *Cursor, out: *types.StreamCandidate) Error!void {
    out.* = .{ .id = &.{}, .provider = &.{}, .raw_title = &.{}, .parsed = .{ .codec = &.{}, .hdr = &.{}, .audio = &.{}, .channels = &.{} } };
    var obj = Object{};
    defer obj.deinit(r.a);
    const Key = enum {
        id,
        provider,
        raw_title,
        size_bytes,
        seeders,
        cached,
        parsed,
        score,
        optical_badge,
        veto,
        why,
        debrid_provider,
        filename,
        direct_url,
        provenance,
        print,
        veto_line,
        season_line,
        release_group,
    };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .id => out.id = try r.string(),
        .provider => out.provider = try r.string(),
        .raw_title => out.raw_title = try r.string(),
        .size_bytes => out.size_bytes = (try r.uint(u64, std.math.maxInt(u64))) orelse 0,
        .seeders => out.seeders = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        .cached => out.cached = (try r.boolean()) orelse false,
        .parsed => try parsedRelease(r, &out.parsed),
        .score => out.score = (try r.signed(i32)) orelse 0,
        .optical_badge => out.optical_badge = try enumText(r, types.OpticalAudioBadge, 16),
        .veto => out.veto = (try r.uint(u32, std.math.maxInt(u32))) orelse 0,
        .why => out.why = (try r.uint(u64, std.math.maxInt(u64))) orelse 0,
        .debrid_provider => out.debrid_provider = try r.optString(),
        .filename => out.filename = try r.optString(),
        .direct_url => out.direct_url = try r.optString(),
        .provenance => out.provenance = try r.optString(),
        .print => out.print = try r.optString(),
        .veto_line => out.veto_line = try r.optString(),
        .season_line => out.season_line = try r.optString(),
        .release_group => out.release_group = try r.optString(),
    };
    try defaultString(r.a, &out.parsed.codec, "HEVC");
    try defaultString(r.a, &out.parsed.hdr, "SDR");
    try defaultString(r.a, &out.parsed.audio, "AC3");
    try defaultString(r.a, &out.id, "stream");
    try defaultString(r.a, &out.provider, "scraper");
    try defaultString(r.a, &out.raw_title, "Unknown Release");
}

pub fn parseStreamResolveResponse(a: Allocator, bytes: []const u8) !types.StreamResolveResponse {
    var r = try start(a, bytes, error.InvalidStreamsResponse);
    var out = types.StreamResolveResponse{};
    errdefer out.deinit(a);
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum {
        close,
        can_forget_print,
        degraded_providers,
        resolve_status,
        candidates,
        elapsed_ms,
        media_id,
        title,
        season,
        episode,
        request_id,
        resolve_id,
        unsolicited,
        resume_secs,
        duration_secs,
        percent,
    };
    while (try r.field(Key, &obj)) |key| {
        if (out.close) {
            try r.skip();
            continue;
        }
        switch (key) {
            .close => out.close = (try r.boolean()) orelse false,
            .resolve_status => out.offline = std.mem.eql(u8, try serviceTag(&r), "brain_offline"),
            .degraded_providers => if (try r.begin('[')) {
                var arr = Array{};
                while (try r.nextElement(&arr)) {
                    if (out.issue == null and try r.begin('{')) {
                        out.issue = try service(&r);
                    } else if (out.issue != null) try r.skip();
                }
            },
            .can_forget_print => out.can_forget_print = (try r.boolean()) orelse false,
            .candidates => out.candidates = try objectList(&r, types.StreamCandidate, candidate, 36),
            .elapsed_ms => out.elapsed_ms = (try r.uint(u64, std.math.maxInt(u64))) orelse 0,
            .media_id => out.media_id = try r.optString(),
            .title => out.title = try r.optString(),
            .season => out.season = try r.uint(u16, 65535),
            .episode => out.episode = try r.uint(u16, 65535),
            .request_id => out.request_id = try r.uint(u32, std.math.maxInt(u32)),
            .resolve_id => out.resolve_id = try r.uint(u64, std.math.maxInt(u64)),
            .unsolicited => out.unsolicited = try r.boolean(),
            .resume_secs => out.resume_secs = if (try r.real()) |v| (if (std.math.isFinite(v) and v >= 0.0) v else null) else null,
            .duration_secs => out.duration_secs = if (try r.real()) |d| types.sanitizeDurSecs(d) else null,
            .percent => out.percent = if (try r.real32()) |p| types.sanitizePercent(p) else null,
        }
    }
    try r.finish();
    if (out.close) {
        out.deinit(a);
        return .{ .close = true };
    }
    return out;
}

fn season(r: *Cursor, out: *types.SeasonSummary) Error!void {
    out.* = .{ .name = &.{}, .overview = &.{} };
    var obj = Object{};
    defer obj.deinit(r.a);
    const Key = enum { season_number, media_id, work_id, work_title, entity_kind, is_optional, name, overview, episode_count, watched_count, in_progress_episode, rating, poster_path };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .season_number => out.season_number = (try r.uint(u16, 65535)) orelse 1,
        .media_id => out.media_id = try r.optString(),
        .work_id => out.work_id = try r.signed(i64),
        .work_title => out.work_title = try r.optString(),
        .entity_kind => {
            const kind = try r.text();
            var buf: [5]u8 = undefined;
            out.is_movie = kind.len == buf.len and std.mem.eql(u8, try kind.view(&buf), "movie");
        },
        .is_optional => out.is_optional = (try r.boolean()) orelse false,
        .name => out.name = try r.string(),
        .overview => out.overview = try r.string(),
        .episode_count => out.episode_count = (try r.uint(u16, 65535)) orelse 0,
        .watched_count => out.watched_count = try r.uint(u16, 65535),
        .in_progress_episode => out.in_progress_episode = try r.uint(u16, 65535),
        .rating => if (try r.real()) |score| {
            if (score > 0 and score <= 10) out.rating = @floatCast(score);
        },
        .poster_path => out.poster_path = try r.optString(),
    };
    if (out.name.len == 0) {
        var buf: [32]u8 = undefined;
        out.name = try r.a.dupe(u8, std.fmt.bufPrint(&buf, "Season {d}", .{out.season_number}) catch unreachable);
    }
}

pub fn seasons(r: *Cursor) Error![]types.SeasonSummary {
    return objectList(r, types.SeasonSummary, season, std.math.maxInt(usize));
}

fn episode(r: *Cursor, out: *types.EpisodeItem) Error!void {
    out.* = .{ .title = &.{}, .overview = &.{} };
    var obj = Object{};
    defer obj.deinit(r.a);
    const Key = enum { season, display_season, work_id, episode, title, overview, runtime_mins, rating, progress, air_date, still_path };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .display_season => out.display_season = try r.strictU16(),
        .work_id => out.work_id = try r.signed(i64),
        .season => out.season = (try r.uint(u16, 65535)) orelse 1,
        .episode => out.episode = (try r.uint(u16, 65535)) orelse 1,
        .title => out.title = try r.string(),
        .overview => out.overview = try r.string(),
        .runtime_mins => out.runtime_mins = try r.uint(u16, 65535),
        .rating => if (try r.real()) |score| {
            if (score > 0.05 and score <= 10.0) out.rating = @floatCast(score);
        },
        .progress => out.progress = try progress(r),
        .air_date => out.air_date = try r.optString(),
        .still_path => out.still_path = try r.optString(),
    };
    try defaultString(r.a, &out.title, "Episode");
}

pub fn episodes(r: *Cursor) Error![]types.EpisodeItem {
    return objectList(r, types.EpisodeItem, episode, std.math.maxInt(usize));
}

fn nextUp(r: *Cursor) Error!?types.NextUpEpisode {
    if (!try r.begin('{')) return null;
    var obj = Object{};
    defer obj.deinit(r.a);
    var out = types.NextUpEpisode{ .title = &.{} };
    errdefer out.deinit(r.a);
    while (try r.field(enum { season, display_season, work_id, episode, title, resume_secs, is_resume }, &obj)) |key| switch (key) {
        .display_season => out.display_season = try r.strictU16(),
        .work_id => out.work_id = try r.signed(i64),
        .season => out.season = (try r.uint(u16, 65535)) orelse 1,
        .episode => out.episode = (try r.uint(u16, 65535)) orelse 1,
        .title => out.title = try r.string(),
        .resume_secs => out.resume_secs = types.sanitizePosSecs((try r.real()) orelse 0),
        .is_resume => out.is_resume = (try r.boolean()) orelse false,
    };
    return out;
}

pub fn parseSeriesPayload(a: Allocator, bytes: []const u8) !types.SeriesPayload {
    var r = try start(a, bytes, error.InvalidSeriesPayload);
    var detail = types.SeriesDetail{ .item = .{ .id = &.{}, .title = &.{}, .overview = &.{} } };
    errdefer detail.deinit(a);
    var season_out = types.SeasonEpisodes{ .media_id = &.{}, .name = &.{} };
    errdefer season_out.deinit(a);
    var has_item = false;
    var has_episodes = false;
    var owned: ?bool = null;
    var ended: ?bool = null;
    var status_ended: ?bool = null;
    var active_season: ?u16 = null;
    var obj = Object{};
    defer obj.deinit(a);
    const Key = enum { item, owned, ended, status, seasons, episodes, next_up, active_season, work_native, request_media_id, media_id, name, tmdb_id, season, extras };
    while (try r.field(Key, &obj)) |key| switch (key) {
        .extras => detail.extras = try @import("clips.zig").read(&r, true),
        .item => if (try r.begin('{')) {
            has_item = true;
            try mediaItem(&r, &detail.item);
        },
        .owned => owned = try r.boolean(),
        .ended => ended = try r.boolean(),
        .status => status_ended = try endedStatus(&r),
        .seasons => detail.seasons = try seasons(&r),
        .episodes => {
            has_episodes = true;
            detail.episodes = try episodes(&r);
        },
        .next_up => detail.next_up = try nextUp(&r),
        .active_season => active_season = try r.uint(u16, 65535),
        .work_native => detail.work_native = (try r.boolean()) orelse false,
        .request_media_id => detail.request_media_id = try r.optString(),
        .media_id => season_out.media_id = try r.string(),
        .name => season_out.name = try r.string(),
        .tmdb_id => season_out.tmdb_id = (try r.uint(u64, std.math.maxInt(u64))) orelse 0,
        .season => season_out.season = (try r.uint(u16, 65535)) orelse 1,
    };
    try r.finish();
    if (has_item) {
        season_out.deinit(a);
        detail.item.owned = owned orelse detail.item.owned;
        detail.item.ended = ended orelse detail.item.ended orelse status_ended;
        detail.active_season = active_season orelse if (detail.episodes.len != 0) detail.episodes[0].season else if (detail.seasons.len != 0) detail.seasons[0].season_number else 1;
        return .{ .detail = detail };
    }
    if (!has_episodes) return error.InvalidSeriesPayload;
    season_out.episodes = detail.episodes;
    detail.episodes = &.{};
    detail.deinit(a);
    return .{ .season = season_out };
}

test "streaming grammar is strict even in ignored values" {
    const a = std.testing.allocator;
    const bad = [_][]const u8{
        "{\"unused\":{\"same\":1,\"\\u0073ame\":2}}",
        "{\"feed\":null,\"f\\u0065ed\":false}",
        "{\"items\":[{\"x\":0,\"x\":1}]}",
        "{\"ignored\": [ {\"x\":\"\\ud800\"} ] }",
        "{\"ignored\":\"\xed\xa0\x80\"}",
        "{\"items\":[{\"id\":\"allocated\"}, {\"year\":01}]}",
        "{\"page\":1e}",
        "{\"page\":+1}",
        "{\"page\":1.}",
        "{\"items\": [null,]} ",
        "{\"feed\":\"\t\"}",
        "{\"feed\":\"bad\\q\"}",
        "{\"feed\":\"ok\",}",
        "{\"feed\" \"missing colon\"}",
        "{\"feed\":\"ok\"} {}",
        "{\"feed\":\"ok\"}\x00",
        "{\"ignored\":{\"a\":0,\"b\":0,\"c\":0,\"d\":0,\"e\":0,\"\\u0061\":0}}",
        "{\"ignored\":" ++ @as([64]u8, @splat('[')) ++ "{\"n\":0,\"n\":1}" ++ @as([64]u8, @splat(']')) ++ "}",
    };
    for (bad) |input| {
        if (parseFeedPage(a, input)) |page| {
            var owned = page;
            owned.deinit(a);
            return error.AcceptedMalformedJson;
        } else |_| {}
    }
    var deep = try parseFeedPage(a, "{\"ignored\":" ++ @as([128]u8, @splat('[')) ++ "{}" ++ @as([128]u8, @splat(']')) ++ "}");
    defer deep.deinit(a);
}

test "borrowed slices never escape the payload and packed item clones own their text" {
    const a = std.testing.allocator;
    const input = try a.dupe(u8,
        \\ { "items" : [null, { "t\u0069tle" : "Café\n\uD83D\uDE00", "overview":"a/b",
        \\   "year": 1e400, "work_id": -9223372036854775808, "rating": -0, "ids":{"tmdb":18446744073709551615},
        \\   "genres":["a",false,"\/b"], "up_next":{"season":1.0,"episode":2}}
        \\ ], "title" : "Feed" }
    );
    var page = blk: {
        defer a.free(input);
        break :blk try parseFeedPage(a, input);
    };
    defer page.deinit(a);
    try std.testing.expectEqual(@as(usize, 1), page.items.len);
    const item = &page.items[0];
    try std.testing.expectEqualStrings("Café\n😀", item.title);
    try std.testing.expectEqualStrings("unknown", item.id);
    try std.testing.expectEqualStrings("/b", item.genres[1]);
    try std.testing.expectEqual(@as(?u16, null), item.year);
    try std.testing.expectEqual(@as(?i64, std.math.minInt(i64)), item.work_id);
    try std.testing.expectEqual(@as(?u64, std.math.maxInt(u64)), item.ids.tmdb);
    try std.testing.expectEqual(@as(u32, 0x80000000), @as(u32, @bitCast(item.rating.?)));
    try std.testing.expectEqual(@as(?types.UpNextRef, null), item.up_next);
    var cloned = try item.clone(a);
    defer cloned.deinit(a);
    cloned.title[0] = 'c';
    try std.testing.expectEqualStrings("Café\n😀", item.title);
}

fn serviceTag(r: *Cursor) Error![]const u8 {
    const s = try r.text();
    return if (s.raw.len == s.len and s.len < 40) s.raw else "";
}
fn service(r: *Cursor) Error!types.Service {
    const eq = std.mem.eql;
    var row = types.Service{};
    var obj = Object{};
    defer obj.deinit(r.a);
    while (try r.field(enum { provider, kind, reason, runtime_health, subscription }, &obj)) |key| switch (key) {
        .provider => {
            const name = try serviceTag(r);
            const names = [_][2][]const u8{ .{ "premiumize", "Premiumize" }, .{ "realdebrid", "Real-Debrid" }, .{ "torbox", "TorBox" }, .{ "alldebrid", "AllDebrid" }, .{ "tmdb", "TMDb" }, .{ "trakt", "Trakt" }, .{ "mdblist", "MDBList" }, .{ "anilist", "AniList" }, .{ "scraper", "A source service" }, .{ "nyaa", "Nyaa" }, .{ "seadex", "SeaDex" } };
            for (names) |pair| {
                if (eq(u8, name, pair[0])) row.name = pair[1];
            }
            if (std.mem.startsWith(u8, name, "addon_")) row.name = "Custom addon";
            if (std.mem.startsWith(u8, name, "server_")) row.name = "Media server";
        },
        .kind => row.debrid = eq(u8, try serviceTag(r), "debrid"),
        .reason => {
            const reason = try serviceTag(r);
            row.reason = if (eq(u8, reason, "slow") or eq(u8, reason, "timeout")) "is slow. Some sources couldn’t be checked." else if (eq(u8, reason, "expired")) "subscription has expired." else if (eq(u8, reason, "quota_exceeded")) "has reached its download limit." else if (eq(u8, reason, "auth_failed")) "needs to be reconnected." else if (eq(u8, reason, "rate_limited")) "is limiting requests. Try again shortly." else if (eq(u8, reason, "unreachable")) "can’t be reached." else row.reason;
        },
        .runtime_health, .subscription => if (try r.begin('{')) {
            var sub = Object{};
            defer sub.deinit(r.a);
            while (try r.field(enum { state, days_remaining, quota_used_pct, stale }, &sub)) |k| switch (k) {
                .state => {
                    const tag = try serviceTag(r);
                    if (key == .runtime_health) {
                        const states = [_][2][]const u8{ .{ "healthy", "Healthy" }, .{ "slow", "Slow" }, .{ "degraded", "Degraded" }, .{ "auth_failed", "Reconnect account" }, .{ "expired", "Expired" }, .{ "unreachable", "Unreachable" }, .{ "rate_limited", "Rate limited" }, .{ "quota_exceeded", "Limit reached" } };
                        for (states, 0..) |pair, i| {
                            if (eq(u8, tag, pair[0])) {
                                row.state = pair[1];
                                row.warning = i > 0;
                                row.expired = eq(u8, tag, "expired");
                            }
                        }
                    }
                },
                .days_remaining => row.days = try r.uint(u32, 99999),
                .quota_used_pct => if (try r.real()) |pct| {
                    if (pct >= 0 and pct <= 100) row.quota = @intFromFloat(pct);
                },
                .stale => row.stale = try r.boolean() orelse false,
            };
        },
    };
    return row;
}

pub fn parseServiceStatus(a: Allocator, bytes: []const u8) !types.ServiceStatus {
    var out = types.ServiceStatus{};
    if (bytes.len == 0 or bytes.len > 65536) return out;
    var r = try start(a, bytes, error.InvalidServiceStatus);
    var obj = Object{};
    defer obj.deinit(a);
    while (try r.field(enum { summary, providers }, &obj)) |key| switch (key) {
        .summary => {
            const tag = try serviceTag(&r);
            const values = [_][2][]const u8{ .{ "healthy", "All healthy" }, .{ "unknown", "Checking…" }, .{ "attention", "Expiring soon" }, .{ "degraded", "Needs attention" }, .{ "offline", "Brain offline" } };
            for (values) |pair| {
                if (std.mem.eql(u8, tag, pair[0])) out.summary = pair[1];
            }
        },
        .providers => if (try r.begin('[')) {
            var arr = Array{};
            while (try r.nextElement(&arr)) {
                if (out.count == out.rows.len) {
                    try r.skip();
                    continue;
                }
                if (!try r.begin('{')) continue;
                const row = try service(&r);
                out.rows[out.count] = row;
                out.count += 1;
                if (row.debrid and (row.warning or (!row.stale and (row.days orelse 8) <= 7))) out.pip = true;
                if (row.expired) out.critical = true;
            }
        },
    };
    try r.finish();
    return out;
}

test "service feed owns labels, ignores stale deadlines and clears across viewers" {
    const a = std.testing.allocator;
    const warning = try parseServiceStatus(a,
        \\{"summary":"attention","providers":[{"kind":"debrid","provider":"torbox","runtime_health":{"state":"healthy"},"subscription":{"days_remaining":7,"quota_used_pct":66.5}}]}
    );
    try std.testing.expect(warning.pip);
    try std.testing.expectEqualStrings("TorBox", warning.rows[0].name);
    try std.testing.expectEqual(@as(?u8, 66), warning.rows[0].quota);
    const stale = try parseServiceStatus(a,
        \\{"summary":"unknown","providers":[{"kind":"debrid","provider":"private","subscription":{"stale":true,"days_remaining":1}}]}
    );
    try std.testing.expect(!stale.pip);
    try std.testing.expectEqualStrings("Provider", stale.rows[0].name);
    try std.testing.expectEqual(@as(usize, 0), (try parseServiceStatus(a, "{}")).count);
}
