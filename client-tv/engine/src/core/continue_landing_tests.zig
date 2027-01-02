//! The first Home of a viewer's session opens on the section they watched last.
const std = @import("std");
const t = std.testing;
const App = @import("state.zig").AppState;
const pointer = @import("pointer.zig");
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
        // Movies has a card too, so its own focus into the grid must hold back as well.
        try app.setHomeJson(home(OLD, NEW, null));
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

const LIBRARY_ONLY =
    \\{"categories":[{"id":"library:tv","label":"My Library","group":"list","section":"tv"}],
    \\"library":{"enabled":true,"library_only":true,"sections":["tv"]}}
;

test "the first live Home settles the landing a saved one picked, and only that one" {
    const cases = [_]struct { []const u8, types.Section, types.FocusZone, []const u8, types.Section, types.FocusZone }{
        // Nothing saved in progress, then something.
        .{ home(null, null, null), .movies, .top_tabs, home(OLD, null, null), .movies, .content_grid },
        .{ home(null, null, null), .movies, .top_tabs, home(OLD, NEW, null), .tv_shows, .content_grid },
        .{ "{\"rails\":[]}", .movies, .top_tabs, home(OLD, MID, NEW), .anime, .content_grid },
        // Something else was watched since.
        .{ home(MID, null, null), .movies, .content_grid, home(MID, NEW, null), .tv_shows, .content_grid },
        .{ home(MID, OLD, null), .movies, .content_grid, home(MID, OLD, NEW), .anime, .content_grid },
        .{ home(OLD, MID, null), .tv_shows, .content_grid, home(OLD, MID, NEW), .anime, .content_grid },
        .{ home(null, OLD, MID), .anime, .content_grid, home(null, NEW, MID), .tv_shows, .content_grid },
        .{ home(OLD, MID, null), .tv_shows, .content_grid, home(NEW, MID, null), .movies, .content_grid },
        // What the saved one landed on was finished.
        .{ home(OLD, NEW, null), .tv_shows, .content_grid, home(OLD, null, null), .movies, .content_grid },
        .{ home(null, NEW, null), .tv_shows, .content_grid, home(null, null, null), .movies, .top_tabs },
        .{ home(null, null, NEW), .anime, .content_grid, home(null, null, null), .movies, .top_tabs },
        .{ home(NEW, null, null), .movies, .content_grid, home(null, null, null), .movies, .top_tabs },
        // Nothing new.
        .{ home(OLD, NEW, null), .tv_shows, .content_grid, home(OLD, NEW, null), .tv_shows, .content_grid },
    };
    for (cases) |case| {
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setHomeJsonWithOrigin(case[0], true);
        try t.expect(app.initial_home_loaded and !app.live_home_loaded);
        try expectAt(&app, case[1], case[2]);
        try t.expectEqual(app.section, app.landing_section);

        try app.setHomeJson(case[3]);
        try t.expect(app.live_home_loaded and !app.user_navigated);
        try expectAt(&app, case[4], case[5]);
        try t.expectEqual(app.section, app.landing_section);
        try t.expectEqual(app.section, app.drawerSections()[app.drawer_idx]);
        try t.expectEqual(0, app.focused_item_idx);
        try t.expectEqual(0, app.grid_scroll_y.target);
        try expectNoFeed(&app);

        // Settled: no later Home moves the viewer to another section, saved or live.
        for ([_]bool{ true, false }) |cached| {
            try app.setHomeJsonWithOrigin(home(NEW, NEW, NEW), cached);
            try t.expectEqual(case[4], app.section);
        }
    }
}

test "landing on another section starts at its first card and ends a trailer from the last one" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJsonWithOrigin(home(null, MID, null), true);
    app.trailer_active = true;
    // The same title, now on the Anime rail behind a newer one.
    try app.setHomeJson(
        \\{"rails":[{"id":"continue-anime","section":"anime","title":"Continue Watching","card_style":"landscape","items":[
        \\{"id":"anime:9","kind":"series","title":"Newest","progress":{"percent":40,"last_played":"2026-12-31T20:00:00Z"}},
        \\{"id":"series:2","kind":"series","title":"Same","progress":{"percent":40,"last_played":"2026-12-20T20:00:00Z"}}]}]}
    );
    try expectAt(&app, .anime, .content_grid);
    try t.expectEqual(0, app.focused_item_idx);
    try t.expect(!app.trailer_active);
    const cmd = app.popCommand().?;
    defer app.allocator.free(cmd);
    try t.expectEqualStrings("{\"cmd\":\"stop_trailer\"}", cmd);
}

/// Continue Watching on one section: A, and the same with a newer B before it.
const ONE = home(null, MID, null);
const NEWER_FIRST =
    \\{"rails":[{"id":"continue-tv","section":"tv","title":"Continue Watching","card_style":"landscape","items":[
    \\{"id":"series:9","kind":"series","title":"B","progress":{"percent":40,"last_played":"2026-12-31T20:00:00Z"}},
    \\{"id":"series:2","kind":"series","title":"A","progress":{"percent":40,"last_played":"2026-12-20T20:00:00Z"}}]}]}
;

test "a newer card in the section the saved Home landed on takes the landing" {
    for ([_]bool{ false, true }) |library_only| {
        errdefer std.debug.print("library_only: {}\n", .{library_only});
        var app = App.init(t.allocator);
        defer app.deinit();
        if (library_only) try app.setDiscoveryJson(LIBRARY_ONLY);
        const section: types.Section = if (library_only) .library else .tv_shows;
        try app.setHomeJsonWithOrigin(ONE, true);
        try expectAt(&app, section, .content_grid);
        try t.expectEqualStrings("series:2", app.focusedItem().?.id);

        app.trailer_active = true;
        try app.setHomeJson(NEWER_FIRST);
        try expectAt(&app, section, .content_grid);
        try t.expectEqual(0, app.focused_item_idx);
        try t.expectEqualStrings("series:9", app.focusedItem().?.id);
        try t.expect(!app.trailer_active); // it was A's

        // Settled: from here on focus stays with its card.
        try app.setHomeJson(ONE);
        try app.setHomeJson(NEWER_FIRST);
        try t.expectEqualStrings("series:2", app.focusedItem().?.id);
    }
}

test "the live Home leaves the trailer of a card that is still first alone" {
    for ([_]bool{ false, true }) |library_only| {
        var app = App.init(t.allocator);
        defer app.deinit();
        if (library_only) try app.setDiscoveryJson(LIBRARY_ONLY);
        try app.setHomeJsonWithOrigin(ONE, true);
        app.trailer_active = true;
        try app.setHomeJson(ONE);
        try t.expect(app.trailer_active);
    }
}

/// A page of the wall a library-only session opens on with nothing to continue.
const WALL =
    \\{"feed":"library:all","section":"library","title":"All","page":1,"has_more":false,"items":[
    \\{"id":"series:5","kind":"series","title":"Wall"}]}
;

test "a library-only session moves from the wall to Continue Watching when the live Home fills it" {
    const Wall = enum { loading, loaded };
    const First = enum { discovery, home };
    for (std.enums.values(Wall)) |wall| for (std.enums.values(First)) |first| {
        errdefer std.debug.print("{t} wall, {t} first\n", .{ wall, first });
        var app = App.init(t.allocator);
        defer app.deinit();
        if (first == .discovery) try app.setDiscoveryJson(LIBRARY_ONLY);
        try app.setHomeJsonWithOrigin(home(null, null, null), true);
        if (first == .home) try app.setDiscoveryJson(LIBRARY_ONLY);
        try expectAt(&app, .library, .top_tabs);
        try t.expectEqual(.all, app.activeLibraryTabKind());
        try t.expect(app.feed_loading and !app.library_landing_applied);
        const gen = app.feed_gen;
        if (wall == .loaded) {
            try app.answerFeed(WALL, false, gen);
            try expectAt(&app, .library, .content_grid);
        }
        while (app.popCommand()) |cmd| app.allocator.free(cmd);

        try app.setHomeJson(home(OLD, NEW, null));
        try expectAt(&app, .library, .content_grid);
        try t.expectEqual(.continue_watching, app.activeLibraryTabKind());
        try t.expectEqual(0, app.focused_item_idx);
        try t.expectEqualStrings("series:2", app.focusedItem().?.id);
        try t.expect(app.library_landing_applied and !app.user_navigated);
        try t.expect(app.library_filter.pending == null);
        try expectNoFeed(&app);

        // The wall's answer, or its failure, is late.
        try app.answerFeed(WALL, false, gen);
        app.failFeed(gen);
        try t.expect(!app.feed_failed);
        try t.expectEqual(2, app.gridCount());

        // Settled: a later Home without anything to continue opens no wall.
        try app.setHomeJson(home(null, null, null));
        try t.expectEqual(.continue_watching, app.activeLibraryTabKind());
        try expectNoFeed(&app);
    };
}

test "a library-only landing the live Home does not change, or may not, stays" {
    const Case = enum { still_empty, finished, moved, playing };
    for (std.enums.values(Case)) |case| {
        errdefer std.debug.print("{t}\n", .{case});
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setDiscoveryJson(LIBRARY_ONLY);
        try app.setHomeJsonWithOrigin(if (case == .finished) ONE else home(null, null, null), true);
        if (case != .finished) try app.answerFeed(WALL, false, app.feed_gen);
        try expectAt(&app, .library, .content_grid);
        switch (case) {
            .still_empty, .finished => {},
            .moved => app.onDpad(.up),
            .playing => app.setPlaybackState(true, false, 10, 1600, "Night", "HD"),
        }
        const gen = app.feed_gen;
        const zone = app.focus_zone;
        try app.setHomeJson(if (case == .still_empty or case == .finished) home(null, null, null) else ONE);
        try t.expectEqual(.library, app.section);
        try t.expectEqual(.all, app.activeLibraryTabKind());
        if (case == .finished) {
            // Nothing is left to continue, so the wall opens as it does without a saved Home.
            try expectAt(&app, .library, .top_tabs);
            try t.expect(app.feedPendingForCurrent());
        } else {
            try t.expectEqual(zone, app.focus_zone);
            try t.expectEqual(gen, app.feed_gen);
        }
        if (case == .playing) app.setPlaybackState(false, false, 0, 0, "", "");
        try app.setHomeJson(ONE);
        try t.expectEqual(.all, app.activeLibraryTabKind());
    }
}

test "the wheel on a single row holds the landing back though focus has nowhere to go" {
    const Late = enum { discovery, live_home };
    for ([_]pointer.PointerKind{ .wheel_up, .wheel_down }) |wheel| for (std.enums.values(Late)) |late| {
        errdefer std.debug.print("{t}, then {t}\n", .{ wheel, late });
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setHomeJsonWithOrigin(ONE, true);
        try t.expect(!app.user_navigated);
        const before = app.captureFocus();
        try t.expect(pointer.handle(&app, wheel, .content_grid, 0));
        if (wheel == .wheel_down) try t.expectEqual(before, app.captureFocus());
        try t.expect(app.user_navigated);
        const zone = app.focus_zone;
        switch (late) {
            .discovery => try app.setDiscoveryJson(LIBRARY_ONLY),
            .live_home => try app.setHomeJson(home(NEW, MID, null)),
        }
        try expectAt(&app, .tv_shows, zone);
        try t.expectEqualStrings("series:2", app.focusedItem().?.id);
    };
}

test "the player open when the live Home arrives keeps the saved landing for good" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJsonWithOrigin(home(OLD, MID, null), true);
    app.setPlaybackState(true, false, 10, 1600, "Night", "HD");
    try app.setHomeJson(home(OLD, MID, NEW));
    app.setPlaybackState(false, false, 0, 0, "", "");
    try app.setHomeJson(home(OLD, MID, NEW));
    try t.expectEqual(.tv_shows, app.section);
}

/// Two cards in each of Movies and TV Shows, with TV Shows watched last.
const PAIRS =
    \\{"rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
    \\{"id":"movie:1","kind":"movie","title":"A","progress":{"percent":40,"last_played":"2026-12-01T20:00:00Z"}},
    \\{"id":"movie:2","kind":"movie","title":"B","progress":{"percent":40,"last_played":"2026-12-01T20:00:00Z"}}]},
    \\{"id":"continue-tv","section":"tv","title":"Continue Watching","card_style":"landscape","items":[
    \\{"id":"series:1","kind":"series","title":"C","progress":{"percent":40,"last_played":"2026-12-20T20:00:00Z"}},
    \\{"id":"series:2","kind":"series","title":"D","progress":{"percent":40,"last_played":"2026-12-20T20:00:00Z"}}]}]}
;

test "once the viewer moves, neither late discovery nor the live Home moves them" {
    const Move = enum { second_card, back_to_tabs, up_to_tabs, drawer_and_back, play, hover_card, click_card, hover_tab, wheel };
    const Late = enum { discovery, live_home };
    for (std.enums.values(Move)) |move| for (std.enums.values(Late)) |late| {
        errdefer std.debug.print("{t}, then {t}\n", .{ move, late });
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setHomeJsonWithOrigin(PAIRS, true);
        try expectAt(&app, .tv_shows, .content_grid);
        try t.expect(!app.user_navigated);
        switch (move) {
            .second_card => app.onDpad(.right),
            .back_to_tabs => app.onDpad(.back),
            .up_to_tabs => app.onDpad(.up),
            .drawer_and_back => for ([_]types.DpadAction{ .left, .back }) |key| app.onDpad(key),
            .play => app.onDpad(.select),
            .hover_card => try t.expect(pointer.handle(&app, .hover, .content_grid, 1)),
            .click_card => try t.expect(pointer.handle(&app, .click, .content_grid, 0)),
            .hover_tab => try t.expect(pointer.handle(&app, .hover, .top_tabs, 0)),
            .wheel => try t.expect(pointer.handle(&app, .wheel_up, .content_grid, 0)),
        }
        try t.expect(app.user_navigated);
        const zone = app.focus_zone;
        const idx = app.focused_item_idx;
        if (move == .second_card or move == .hover_card) try t.expectEqual(1, idx);
        if (move == .back_to_tabs) try t.expectEqual(.top_tabs, zone);
        switch (late) {
            .discovery => try app.setDiscoveryJson(LIBRARY_ONLY),
            // Anime is newest now. The rail the viewer is on is the same.
            .live_home => try app.setHomeJson(comptime PAIRS[0 .. PAIRS.len - 2] ++ "," ++ rail("anime", "anime:3", NEW) ++ "]}"),
        }
        try t.expectEqual(.tv_shows, app.section);
        try t.expectEqual(zone, app.focus_zone);
        try t.expectEqual(idx, app.focused_item_idx);
    };
}

test "moving on Movies holds back a late library-only landing too" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(home(NEW, OLD, null));
    try expectAt(&app, .movies, .content_grid);
    app.onDpad(.back);
    try app.setDiscoveryJson(LIBRARY_ONLY);
    try expectAt(&app, .movies, .top_tabs);
}

test "keys and hovers that change nothing leave the landing to come" {
    var app = App.init(t.allocator);
    defer app.deinit();
    for ([_]types.DpadAction{ .down, .up, .select }) |key| app.onDpad(key);
    _ = pointer.handle(&app, .hover, .top_tabs, 0);
    _ = pointer.handle(&app, .leave, .top_tabs, 0);
    try t.expect(!app.user_navigated);
    try app.setHomeJson(home(OLD, NEW, null));
    try expectAt(&app, .tv_shows, .content_grid);
}

test "Home goes back to the section the session opened on" {
    const From = enum { detail, other_section, other_tab };
    for ([_]struct { []const u8, types.Section }{
        .{ home(OLD, NEW, null), .tv_shows },
        .{ home(OLD, MID, NEW), .anime },
    }) |landing| for (std.enums.values(From)) |from| {
        errdefer std.debug.print("{t} from {t}\n", .{ landing[1], from });
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setHomeJson(landing[0]);
        switch (from) {
            .detail => {
                app.onDpad(.long_select);
                try t.expect(app.screen_mode != .browse);
            },
            .other_section => {
                for ([_]types.DpadAction{ .left, .up, .up, .up, .select }) |key| app.onDpad(key);
                try t.expectEqual(.movies, app.section);
            },
            .other_tab => {
                for ([_]types.DpadAction{ .up, .right }) |key| app.onDpad(key);
                try t.expect(app.tab != .continue_watching);
            },
        }
        app.drawer_idx = 0;
        app.onDpad(.home);
        try t.expectEqual(.browse, app.screen_mode);
        try expectAt(&app, landing[1], .content_grid);
        try t.expectEqual(landing[1], app.landing_section);
        try t.expectEqual(landing[1], app.drawerSections()[app.drawer_idx]);
    };
}

test "Home pressed before the first Home arrives holds the landing back" {
    var app = App.init(t.allocator);
    defer app.deinit();
    app.onDpad(.home);
    try t.expect(app.user_navigated);
    try app.setHomeJson(home(OLD, NEW, null));
    try expectAt(&app, .movies, .top_tabs);
    try t.expectEqual(.movies, app.landing_section);
}

test "a viewer switch starts over on Movies, and a saved Home may land again" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(profiles("household"));
    try app.setHomeJson(home(null, null, NEW));
    try expectAt(&app, .anime, .content_grid);
    app.onDpad(.home);

    try app.setHistoryActionJson(profiles("profile:kid"));
    try expectAt(&app, .movies, .top_tabs);
    try t.expectEqual(.movies, app.landing_section);
    try t.expectEqual(.movies, app.drawerSections()[app.drawer_idx]);
    try t.expect(!app.live_home_loaded and !app.user_navigated);

    try app.setHomeJsonWithOrigin(home(OLD, MID, null), true);
    try expectAt(&app, .tv_shows, .content_grid);
    try app.setHomeJson(home(NEW, MID, null));
    try expectAt(&app, .movies, .content_grid);
}
