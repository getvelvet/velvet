//! The first Home of a viewer's session opens on the section they watched last.
const std = @import("std");
const t = std.testing;
const App = @import("state.zig").AppState;
const types = @import("types.zig");

const OLD = "2026-12-01T20:00:00Z";
const MID = "2026-12-20T20:00:00Z";
const NEW = "2026-12-31T20:00:00Z";

/// The rails as the Brain names them. Null is an empty rail, "" an item without a timestamp.
fn home(comptime movies: ?[]const u8, comptime tv: ?[]const u8, comptime anime: ?[]const u8) []const u8 {
    return comptime "{\"rails\":[" ++ rail("movies", "movie:1", movies) ++ "," ++ rail("tv", "series:2", tv) ++ "," ++
        rail("anime", "anime:3", anime) ++ "]}";
}

fn rail(comptime section: []const u8, comptime id: []const u8, comptime played: ?[]const u8) []const u8 {
    comptime {
        const head = "{\"id\":\"continue-" ++ section ++ "\",\"section\":\"" ++ section ++
            "\",\"title\":\"Continue Watching\",\"card_style\":\"landscape\",\"items\":[";
        const at = played orelse return head ++ "]}";
        const last_played = if (at.len > 0) ",\"last_played\":\"" ++ at ++ "\"" else "";
        const kind = if (std.mem.eql(u8, section, "movies")) "movie" else "series";
        return head ++ "{\"id\":\"" ++ id ++ "\",\"kind\":\"" ++ kind ++ "\",\"title\":\"" ++ section ++
            "\",\"progress\":{\"percent\":40" ++ last_played ++ "}}]}";
    }
}

fn profiles(comptime active: []const u8) []const u8 {
    return "{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"" ++ active ++ "\",\"profiles\":[" ++
        "{\"id\":\"household\",\"name\":\"Everyone\"},{\"id\":\"profile:kid\",\"name\":\"Kid\",\"is_kids\":true}]}";
}

fn expectAt(app: *const App, section: types.Section, zone: types.FocusZone) !void {
    try t.expectEqual(section, app.section);
    try t.expectEqual(zone, app.focus_zone);
    try t.expectEqual(.continue_watching, app.tab);
}

/// Continue Watching comes with Home, so landing on it must not ask for a feed.
fn expectNoFeed(app: *App) !void {
    try t.expect(!app.feed_loading);
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        try t.expect(std.mem.find(u8, cmd, "\"load_feed\"") == null);
    }
}

test "the first Home lands on the section with the newest Continue Watching item" {
    const cases = [_]struct { []const u8, types.Section, types.FocusZone }{
        .{ home(null, OLD, null), .tv_shows, .content_grid },
        .{ home(null, "", null), .tv_shows, .content_grid },
        .{ home(null, null, OLD), .anime, .content_grid },
        .{ home(OLD, MID, NEW), .anime, .content_grid },
        .{ home(OLD, NEW, MID), .tv_shows, .content_grid },
        .{ home("", OLD, null), .tv_shows, .content_grid },
        // Movies keeps the landing when it is newest, tied or undated.
        .{ home(NEW, MID, OLD), .movies, .content_grid },
        .{ home(MID, MID, MID), .movies, .content_grid },
        .{ home("", "", ""), .movies, .content_grid },
        .{ home(null, MID, MID), .tv_shows, .content_grid },
        .{ home(null, null, null), .movies, .top_tabs },
        .{ "{\"rails\":[]}", .movies, .top_tabs },
    };
    for (cases) |case| {
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setHomeJson(case[0]);
        try expectAt(&app, case[1], case[2]);
        try t.expectEqual(0, app.focused_item_idx);
        try t.expectEqual(app.section, app.drawerSections()[app.drawer_idx]);
        try t.expectEqual(app.section, app.landing_section);
        if (case[2] == .content_grid) try t.expectEqualStrings(app.section.railSectionKey(), app.focusedItem().?.title);
        try expectNoFeed(&app);
    }
}

test "the newest item decides even when it is not the first card of its rail" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(comptime "{\"rails\":[" ++ rail("movies", "movie:1", MID) ++
        \\,{"id":"continue-tv","section":"tv","title":"Continue Watching","card_style":"landscape","items":[
        \\{"id":"series:2","kind":"series","title":"Older","progress":{"percent":40,"last_played":"2026-12-01T20:00:00Z"}},
        \\{"id":"series:3","kind":"series","title":"Newest","progress":{"percent":40,"last_played":"2026-12-31T20:00:00Z"}}]}]}
    );
    try expectAt(&app, .tv_shows, .content_grid);
    try t.expectEqual(0, app.focused_item_idx);
}

test "one rail shared by every section stays on Movies" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(comptime "{\"rails\":[" ++ rail("continue", "series:2", NEW) ++ "]}");
    try expectAt(&app, .movies, .content_grid);
}

test "a library-only Brain still lands on Library, whichever of Home and discovery comes first" {
    const discovery =
        \\{"categories":[{"id":"library:tv","label":"My Library","group":"list","section":"tv"}],
        \\"library":{"enabled":true,"library_only":true,"sections":["tv"]}}
    ;
    for ([_]bool{ true, false }) |discovery_first| {
        var app = App.init(t.allocator);
        defer app.deinit();
        if (discovery_first) try app.setDiscoveryJson(discovery);
        try app.setHomeJson(home(OLD, NEW, null));
        if (!discovery_first) {
            try expectAt(&app, .tv_shows, .content_grid);
            try app.setDiscoveryJson(discovery);
        }
        try expectAt(&app, .library, .content_grid);
        try t.expectEqual(.movies, app.landing_section);
        try t.expectEqual(2, app.gridCount());
    }
}

test "a viewer who moved, or has the drawer or player open, is left where they are" {
    const Before = enum { picked_anime, picked_movies, other_tab, drawer_open, playing };
    for (std.enums.values(Before)) |before| {
        var app = App.init(t.allocator);
        defer app.deinit();
        switch (before) {
            .picked_anime => for ([_]types.DpadAction{ .left, .down, .down, .select }) |key| app.onDpad(key),
            .picked_movies => for ([_]types.DpadAction{ .left, .select }) |key| app.onDpad(key),
            .other_tab => app.onDpad(.right),
            .drawer_open => app.openDrawer(),
            .playing => app.setPlaybackState(true, false, 10, 1600, "Night", "HD"),
        }
        const section = app.section;
        const tab = app.tab;
        const zone = app.focus_zone;
        try app.setHomeJson(home(null, NEW, null));
        try t.expectEqual(section, app.section);
        try t.expectEqual(tab, app.tab);
        try t.expectEqual(zone, app.focus_zone);
        try t.expectEqual(.movies, app.landing_section);
    }
}

test "a later Home never moves the viewer" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(home(OLD, MID, null));
    try expectAt(&app, .tv_shows, .content_grid);
    try app.setHomeJson(home(OLD, MID, NEW));
    try expectAt(&app, .tv_shows, .content_grid);

    var empty = App.init(t.allocator);
    defer empty.deinit();
    try empty.setHomeJson(home(null, null, null));
    try empty.setHomeJson(home(null, NEW, null));
    try expectAt(&empty, .movies, .top_tabs);
}

test "switching viewers lands on what the new viewer watched last" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(profiles("household"));
    try app.setHomeJson(home(NEW, OLD, null));
    try expectAt(&app, .movies, .content_grid);

    // Everyone's own navigation must not hold back the next viewer's landing.
    for ([_]types.DpadAction{ .left, .down, .select }) |key| app.onDpad(key);
    try t.expect(app.user_navigated);
    try app.setHistoryActionJson(profiles("profile:kid"));
    try expectAt(&app, .movies, .top_tabs);
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
    try app.setHomeJson(home(null, OLD, NEW));
    try expectAt(&app, .anime, .content_grid);
    try expectNoFeed(&app);

    try app.setHistoryActionJson(profiles("household"));
    try t.expectEqual(.movies, app.landing_section);
    try app.setHomeJson(home(null, NEW, OLD));
    try expectAt(&app, .tv_shows, .content_grid);

    try app.setHistoryActionJson(profiles("profile:kid"));
    try app.setHomeJson(home(null, null, null));
    try expectAt(&app, .movies, .top_tabs);
}
