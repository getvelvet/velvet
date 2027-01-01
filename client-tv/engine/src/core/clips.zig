//! Clips: single videos that are neither a film nor an episode of a show. They are the files
//! behind a `collection:*` folder card (`GET /api/v1/library/collection/{id}`) and the extras of a
//! title (`extras` of its detail). Both play under their own id, like a film.
const std = @import("std");
const wire = @import("kiln-core").json.cursor;
const types = @import("types.zig");
const json = @import("json_parse.zig");
const clock = @import("clock.zig");
const Allocator = std.mem.Allocator;

pub const COLLECTION_PREFIX = "collection:";

pub fn isCollection(id: []const u8) bool {
    return std.mem.startsWith(u8, id, COLLECTION_PREFIX);
}

/// What an extra is, as its folder names it. Null for the videos of a folder card.
pub const Kind = enum {
    featurette,
    deleted_scene,
    behind_the_scenes,
    interview,
    scene,
    short,
    trailer,
    extra,

    pub fn label(self: Kind) []const u8 {
        return switch (self) {
            .featurette => "Featurette",
            .deleted_scene => "Deleted Scene",
            .behind_the_scenes => "Behind the Scenes",
            .interview => "Interview",
            .scene => "Scene",
            .short => "Short",
            .trailer => "Trailer",
            .extra => "Extra",
        };
    }
};

pub const Clip = struct {
    id: []u8 = &.{},
    title: []u8 = &.{},
    still_path: ?[]u8 = null,
    kind: ?Kind = null,
    duration_secs: ?u32 = null,
    added_epoch: i64 = 0,
    progress: ?types.WatchProgress = null,
    /// Place in the Brain's own order, which counts numbers the way people do.
    place: u32 = 0,

    pub fn deinit(self: *Clip, a: Allocator) void {
        a.free(self.id);
        a.free(self.title);
        if (self.still_path) |s| a.free(s);
        self.* = .{};
    }

    pub fn isWatched(self: *const Clip) bool {
        return if (self.progress) |p| p.watched else false;
    }

    pub fn hasResume(self: *const Clip) bool {
        return if (self.progress) |p| p.isResumable() else false;
    }

    /// 0..1 for the filament of a clip that was started, or null.
    pub fn startedFraction(self: *const Clip) ?f32 {
        const p = self.progress orelse return null;
        if (p.watched or p.percent <= 1.0) return null;
        return std.math.clamp(p.percent / 100.0, 0.0, 1.0);
    }

    /// `Featurette · 12:34 · Watched`, or `12:34 · Stopped at 3:20`. Brief, for a slot of Detail, leaves the
    /// bookmark to the filament and the length of what was watched out.
    pub fn metaLine(self: *const Clip, buf: []u8, detail: enum { full, brief }) []const u8 {
        var w: std.Io.Writer = .fixed(buf);
        var sep: []const u8 = "";
        var time: [24]u8 = undefined;
        if (self.kind) |k| {
            w.writeAll(k.label()) catch return w.buffered();
            sep = " · ";
        }
        if (self.duration_secs) |secs| if (detail == .full or !self.isWatched()) {
            w.print("{s}{s}", .{ sep, clock.formatDurationSecs(@floatFromInt(secs), &time) }) catch return w.buffered();
            sep = " · ";
        };
        if (self.isWatched()) {
            w.print("{s}Watched", .{sep}) catch {};
        } else if (detail == .full and self.hasResume()) {
            const at = self.progress.?.position_secs;
            if (at > 0) w.print("{s}Stopped at {s}", .{ sep, clock.formatDurationSecs(@floatCast(at), &time) }) catch {};
        }
        return w.buffered();
    }

    /// The clip as a film card that borrows its text, for the play and resume paths.
    pub fn asMovie(self: *const Clip) types.MediaItem {
        var progress = self.progress;
        if (progress) |*p| {
            p.season = null;
            p.episode = null;
            if (p.duration_secs == null) {
                if (self.duration_secs) |secs| p.duration_secs = @floatFromInt(secs);
            }
        }
        return .{ .id = self.id, .title = self.title, .overview = &.{}, .kind = .movie, .progress = progress };
    }
};

pub fn free(a: Allocator, list: []Clip) void {
    for (list) |*clip| clip.deinit(a);
    a.free(list);
}

pub fn indexOf(list: []const Clip, id: []const u8) ?usize {
    for (list, 0..) |*clip, i| {
        if (std.mem.eql(u8, clip.id, id)) return i;
    }
    return null;
}

/// First of `visible` slots that keeps `focus` in view with its neighbours around it.
pub fn windowStart(count: usize, focus: usize, visible: usize) usize {
    if (count <= visible) return 0;
    return @min(focus -| (visible / 2), count - visible);
}

/// Reads a list of `CollectionEntry` or `ExtraItem`. An entry without an id cannot be played.
pub fn read(r: *wire.Cursor, comptime kinded: bool) wire.Error![]Clip {
    if (!try r.begin('[')) return &.{};
    var list: std.ArrayList(Clip) = .empty;
    errdefer {
        for (list.items) |*clip| clip.deinit(r.a);
        list.deinit(r.a);
    }
    var arr = wire.Array{};
    while (try r.nextElement(&arr)) {
        if (!try r.begin('{')) continue;
        // Appended before it is filled, so an error anywhere frees it with the list.
        const clip = try list.addOne(r.a);
        clip.* = .{ .place = @intCast(list.items.len) };
        if (kinded) clip.kind = .extra;
        var filename: wire.String = .{};
        var obj = wire.Object{};
        defer obj.deinit(r.a);
        const Key = enum { id, media_id, title, filename, kind, duration_secs, added_at, still_path, progress };
        while (try r.field(Key, &obj)) |key| switch (key) {
            .id, .media_id => {
                const id = try r.text();
                if (clip.id.len == 0 and id.len > 0) clip.id = try id.dupe(r.a);
            },
            .title => clip.title = try r.string(),
            .filename => filename = try r.text(),
            .kind => {
                const s = try r.text();
                var buf: [32]u8 = undefined;
                if (kinded and s.len <= buf.len) clip.kind = std.meta.stringToEnum(Kind, try s.view(&buf)) orelse .extra;
            },
            .duration_secs => clip.duration_secs = positive(try r.uint(u32, std.math.maxInt(u32))),
            .added_at => {
                const s = try r.text();
                var buf: [64]u8 = undefined;
                if (s.len <= buf.len) clip.added_epoch = json.parseRfc3339Epoch(try s.view(&buf)) orelse 0;
            },
            .still_path => clip.still_path = try r.optString(),
            .progress => clip.progress = try @import("json_payloads.zig").progress(r),
        };
        if (clip.id.len == 0) {
            clip.deinit(r.a);
            list.items.len -= 1;
        } else if (clip.title.len == 0) {
            r.a.free(clip.title);
            clip.title = &.{};
            clip.title = if (filename.len > 0) try filename.dupe(r.a) else try r.a.dupe(u8, "Untitled");
        }
    }
    return list.toOwnedSlice(r.a);
}

fn positive(v: ?u32) ?u32 {
    return if (v == 0) null else v;
}

/// The `extras` of any detail body. Everything else in it is skipped.
pub fn parseExtras(a: Allocator, bytes: []const u8) ![]Clip {
    var r = wire.Cursor{ .a = a, .rest = bytes };
    r.space();
    if (!try r.begin('{')) return error.InvalidExtras;
    var out: []Clip = &.{};
    errdefer free(a, out);
    var obj = wire.Object{};
    defer obj.deinit(a);
    while (try r.field(enum { extras }, &obj)) |key| switch (key) {
        .extras => out = try read(&r, true),
    };
    try r.finish();
    return out;
}

pub const Folder = struct {
    title: []u8 = &.{},
    clips: []Clip = &.{},
    /// The shell's word for a `404`: gone, or nothing in it this viewer may see.
    missing: bool = false,

    pub fn deinit(self: *Folder, a: Allocator) void {
        a.free(self.title);
        free(a, self.clips);
        self.* = .{};
    }
};

/// `velvet_proto::CollectionDetail`, or `{"missing":true}`.
pub fn parseFolder(a: Allocator, bytes: []const u8) !Folder {
    var r = wire.Cursor{ .a = a, .rest = bytes };
    r.space();
    if (!try r.begin('{')) return error.InvalidCollection;
    var out = Folder{};
    errdefer out.deinit(a);
    var listed = false;
    var obj = wire.Object{};
    defer obj.deinit(a);
    while (try r.field(enum { title, items, missing }, &obj)) |key| switch (key) {
        .title => out.title = try r.string(),
        .items => {
            out.clips = try read(&r, false);
            listed = true;
        },
        .missing => out.missing = (try r.boolean()) orelse false,
    };
    try r.finish();
    if (!listed and !out.missing) return error.InvalidCollection;
    return out;
}

pub const Order = enum {
    name,
    added,

    pub fn label(self: Order) []const u8 {
        return switch (self) {
            .name => "Name",
            .added => "Date Added",
        };
    }

    pub fn apply(self: Order, clips: []Clip) void {
        std.mem.sort(Clip, clips, self, struct {
            fn before(order: Order, x: Clip, y: Clip) bool {
                if (order == .added and x.added_epoch != y.added_epoch) return x.added_epoch > y.added_epoch;
                return x.place < y.place;
            }
        }.before);
    }
};

test "clips read what both wire shapes say, and skip what cannot play" {
    const t = std.testing;
    const list = try parseExtras(t.allocator,
        \\{"item":{"id":"movie:1"},"extras":[
        \\  {"id":"local:a","title":"Making Of","kind":"behind_the_scenes","duration_secs":754,
        \\   "progress":{"position_secs":200,"duration_secs":754,"percent":26.5,"watched":false}},
        \\  {"id":"","title":"No id","kind":"scene"},
        \\  null,
        \\  {"id":"local:b","title":"","kind":"blooper_reel","duration_secs":0,"progress":{"percent":100,"watched":true}}]}
    );
    defer free(t.allocator, list);
    try t.expectEqual(@as(usize, 2), list.len);
    var buf: [96]u8 = undefined;
    try t.expectEqualStrings("Behind the Scenes · 12:34 · Stopped at 3:20", list[0].metaLine(&buf, .full));
    try t.expectEqualStrings("Behind the Scenes · 12:34", list[0].metaLine(&buf, .brief));
    try t.expectApproxEqAbs(@as(f32, 0.265), list[0].startedFraction().?, 0.001);
    try t.expectEqualStrings("Untitled", list[1].title);
    try t.expectEqualStrings("Extra · Watched", list[1].metaLine(&buf, .full));
    list[1].duration_secs = 90;
    try t.expectEqualStrings("Extra · 1:30 · Watched", list[1].metaLine(&buf, .full));
    try t.expectEqualStrings("Extra · Watched", list[1].metaLine(&buf, .brief));
    try t.expectEqual(@as(?f32, null), list[1].startedFraction());

    var folder = try parseFolder(t.allocator,
        \\{"id":"collection:local:home:0011223344556677","title":"Beach","count":3,"items":[
        \\  {"media_id":"local:2","title":"Clip 2","filename":"Clip 2.mp4","added_at":"2026-05-01T10:00:00Z"},
        \\  {"media_id":"local:10","title":"","filename":"Clip 10.mp4","duration_secs":61,"added_at":"2026-07-01T10:00:00Z"},
        \\  {"media_id":"adapter:x","title":"Clip 11","filename":"Clip 11.mp4","added_at":"2026-05-01T10:00:00Z"}]}
    );
    defer folder.deinit(t.allocator);
    try t.expectEqualStrings("Clip 10.mp4", folder.clips[1].title);
    try t.expectEqualStrings("1:01", folder.clips[1].metaLine(&buf, .full));
    Order.added.apply(folder.clips);
    try t.expectEqualStrings("local:10", folder.clips[0].id);
    // The same day stays in the order of the names.
    try t.expectEqualStrings("local:2", folder.clips[1].id);
    Order.name.apply(folder.clips);
    try t.expectEqualStrings("local:2", folder.clips[0].id);

    try t.expectError(error.InvalidCollection, parseFolder(t.allocator, "{}"));
    try t.expect((try parseFolder(t.allocator, "{\"missing\":true}")).missing);
    try t.expect(if (parseFolder(t.allocator, "")) |_| false else |_| true);
}

test "a window of slots keeps the focused clip in view" {
    const t = std.testing;
    try t.expectEqual(@as(usize, 0), windowStart(3, 2, 3));
    try t.expectEqual(@as(usize, 0), windowStart(8, 1, 3));
    try t.expectEqual(@as(usize, 3), windowStart(8, 4, 3));
    try t.expectEqual(@as(usize, 5), windowStart(8, 7, 3));
}
