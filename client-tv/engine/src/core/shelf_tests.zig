//! Library 2.0 on the TV: the household's smart playlists, as shelves in Collections.
const std = @import("std");
const state = @import("state.zig");
const types = @import("types.zig");
const pointer = @import("pointer.zig");
const Scope = @import("library_filter.zig").Scope;

const AppState = state.AppState;
const t = std.testing;

fn discovery(comptime library: []const u8) []const u8 {
    return "{\"categories\":[],\"library\":{\"enabled\":true,\"sections\":[\"movies\",\"tv\"]," ++ library ++ "}}";
}

/// The same answer, read again because something was watched.
fn afterWatching(comptime library: []const u8) []const u8 {
    return "{\"after_watching\":true," ++ (comptime discovery(library))[1..];
}

const NEW = "{\"id\":\"new\",\"label\":\"New to You\",\"feed\":\"library:shelf:new\"}";
const NOIR = "{\"id\":\"noir\",\"label\":\"Noir Nights\",\"feed\":\"library:shelf:noir\"}";
const BOTH = "\"has_collections\":true,\"shelves\":[" ++ NEW ++ "," ++ NOIR ++ "]";
const SHELVES = "\"shelves\":[" ++ NEW ++ "," ++ NOIR ++ "]";

fn feed(comptime key: []const u8) []const u8 {
    return "{\"feed\":\"" ++ key ++ "\",\"section\":\"library\",\"page\":1,\"has_more\":false,\"items\":[" ++
        "{\"id\":\"movie:1\",\"kind\":\"movie\",\"title\":\"One\"},{\"id\":\"movie:2\",\"kind\":\"movie\",\"title\":\"Two\"}]}";
}

fn drain(app: *AppState) void {
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
}

/// The commands of this kind that are queued, oldest first. Everything queued is gone afterwards.
fn expectSent(app: *AppState, comptime cmd: []const u8, want: []const []const u8) !void {
    var n: usize = 0;
    while (app.popCommand()) |sent| {
        defer app.allocator.free(sent);
        if (std.mem.find(u8, sent, "{\"cmd\":\"" ++ cmd ++ "\"") == null) continue;
        if (n >= want.len or std.mem.find(u8, sent, want[n]) == null) {
            std.debug.print("unexpected: {s}\n", .{sent});
            return error.TestUnexpectedResult;
        }
        n += 1;
    }
    try t.expectEqual(want.len, n);
}

fn expectTabs(app: *const AppState, want: []const []const u8) !void {
    try t.expectEqual(want.len, app.topTabCount());
    for (want, 0..) |label, i| try t.expectEqualStrings(label, app.topTabLabelAt(i));
}

fn expectPlaces(app: *const AppState, want: []const []const u8, open: usize) !void {
    try t.expectEqual(want.len, app.categoryCount(app.tab));
    for (want, 0..) |label, i| try t.expectEqualStrings(label, app.categoryAt(app.tab, i).?.label);
    try t.expectEqual(open, app.categoryIndex(app.tab));
}

/// Library > Collections, as the D-pad gets there, with nothing queued.
fn openCollections(app: *AppState, json: []const u8) !void {
    try app.setDiscoveryJson(json);
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(types.Section, app.drawerSections(), .library).?;
    app.onDpad(.select);
    while (app.activeLibraryTabKind() != .collections) app.onDpad(.right);
}

test "Collections is one tab for folders and smart playlists, and has no row without playlists" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery("\"has_collections\":true"));
    try expectTabs(&app, &.{ "All", "Movies", "TV Shows", "Collections" });
    try t.expect(!app.tabHasCategoryStrip(app.tab));
    try expectPlaces(&app, &.{}, 0);
    try t.expect(Scope.eql(app.libraryScope(), .collections));
    // As before there were any: Down goes into the wall, and Up from it back onto the tab.
    try app.setFeedJson(feed("library:collections"), false);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Next to folders, the folders stay open.
    drain(&app);
    try app.setDiscoveryJson(discovery(BOTH));
    try expectTabs(&app, &.{ "All", "Movies", "TV Shows", "Collections" });
    try expectPlaces(&app, &.{ "Folders", "New to You", "Noir Nights" }, 0);
    try t.expect(Scope.eql(app.libraryScope(), .collections));
    try t.expectEqualStrings("Recent", app.librarySortLabel());

    // Without folders the tab is there for the playlists alone, and the first one opens.
    var only = AppState.init(t.allocator);
    defer only.deinit();
    try openCollections(&only, discovery(SHELVES));
    try expectTabs(&only, &.{ "All", "Movies", "TV Shows", "Collections" });
    try expectPlaces(&only, &.{ "New to You", "Noir Nights" }, 0);
    try t.expect(Scope.eql(only.libraryScope(), .playlist("new")));
    // No other tab has the row.
    only.onDpad(.left);
    try t.expect(!only.tabHasCategoryStrip(only.tab));
    try expectPlaces(&only, &.{}, 0);
}

test "the D-pad walks tabs, places and wall one step at a time, and opens a place on the way" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    try app.setFeedJson(feed("library:collections"), false);
    const older = app.feed_gen;
    drain(&app);

    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try expectSent(&app, "load_feed", &.{});

    app.onDpad(.right);
    try expectPlaces(&app, &.{ "Folders", "New to You", "Noir Nights" }, 1);
    try t.expect(Scope.eql(app.libraryScope(), .playlist("new")));
    try t.expectEqual(@as(usize, 0), app.gridCount()); // the folders never stand under a playlist
    try t.expect(app.browseWaiting());
    const first = app.feed_gen;
    app.onDpad(.right);
    app.onDpad(.right); // the last one
    try expectPlaces(&app, &.{ "Folders", "New to You", "Noir Nights" }, 2);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);

    // Answers to what was asked for on the way here are late.
    try app.answerFeed(feed("library:collections"), false, older);
    try app.answerFeed(feed("library:shelf:new"), false, first);
    try t.expectEqual(@as(usize, 0), app.gridCount());
    try app.answerFeed(feed("library:shelf:noir"), false, app.feed_gen);
    try t.expectEqual(@as(usize, 2), app.gridCount());

    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try t.expectEqual(@as(usize, 2), app.libraryPlaceIndex());
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try t.expect(!app.libraryControlFocused());
    app.onDpad(.up);
    try t.expect(app.library_sort_focused);
    app.onDpad(.right);
    try t.expect(app.library_filter_focused);
    app.onDpad(.down);
    try t.expect(!app.libraryControlFocused());

    // Back climbs the same way.
    app.onDpad(.down);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.back);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    app.onDpad(.back);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try t.expect(!app.drawer.open);

    // The place is kept from tab to tab. Left of the first one is the menu, as on every row.
    app.onDpad(.left);
    try t.expect(Scope.eql(app.libraryScope(), .tv));
    app.onDpad(.right);
    try t.expect(Scope.eql(app.libraryScope(), .playlist("noir")));
    app.onDpad(.down);
    app.onDpad(.left);
    app.onDpad(.left);
    try t.expect(Scope.eql(app.libraryScope(), .collections));
    app.onDpad(.left);
    try t.expect(app.drawer.open);
}

test "moving along the places makes the same sound as moving along the tabs" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    app.onDpad(.down);
    app.setNavSound("velvet_felt");
    _ = app.pollNavSound();
    app.onDpad(.right);
    try t.expectEqual(types.NavSound.velvet_felt, app.pollNavSound());
    app.onDpad(.right);
    _ = app.pollNavSound();
    app.onDpad(.right); // nowhere to go
    try t.expectEqual(types.NavSound.off, app.pollNavSound());
}

test "a smart playlist keeps its own order until another is picked, and the Library keeps its own" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    app.setLibrarySort(.az);
    try openCollections(&app, discovery(BOTH));
    try expectSent(&app, "load_feed", &.{ "library:all:az", "library:movies:az", "library:tv:az", "library:collections:az\"" });
    app.onDpad(.down);
    app.onDpad(.right);
    {
        const sent = app.popCommand().?;
        defer t.allocator.free(sent);
        try t.expect(std.mem.find(u8, sent, "\"feed\":\"library:shelf:new\"") != null);
        try t.expect(std.mem.find(u8, sent, "sort") == null);
    }
    try expectSent(&app, "fetch_library_facets", &.{"\"section\":\"shelf:new\""});
    try t.expectEqualStrings("Playlist", app.librarySortLabel());
    try t.expectEqualStrings("playlist", app.librarySortWire());

    app.onDpad(.up);
    app.onDpad(.up);
    for ([_][]const u8{ "library:shelf:new:recent\"", "library:shelf:new:az\"", "library:shelf:new\"", "library:shelf:new:recent\"" }) |want| {
        app.onDpad(.select);
        try expectSent(&app, "load_feed", &.{want});
    }
    try t.expectEqualStrings("Recent", app.librarySortLabel());
    try t.expectEqual(types.LibrarySort.az, app.library_sort);
    // The stored order of the Library arriving late is not this wall's.
    try app.setFeedJson(feed("library:shelf:new:recent"), false);
    app.setLibrarySort(.recent);
    try t.expectEqual(@as(usize, 2), app.gridCount());
    try expectSent(&app, "load_feed", &.{});

    // The next playlist starts in its own order, and filters go by its own lists.
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.right);
    try expectSent(&app, "load_feed", &.{"library:shelf:noir\""});
    try app.setLibraryFacetsJson("{\"section\":\"shelf:new\",\"genres\":[\"Family\"]}");
    try t.expectEqual(@as(usize, 0), app.library_filter.optionCount(.genre));
    try app.setLibraryFacetsJson("{\"section\":\"shelf:noir\",\"genres\":[\"Crime\"]}");
    app.openLibraryFilters();
    app.onDpad(.down);
    app.onDpad(.right);
    app.onDpad(.select);
    try expectSent(&app, "load_feed", &.{"\"feed\":\"library:shelf:noir\",\"page\":1,\"append\":false,\"gen\":"});
    app.onDpad(.back);
    try t.expectEqualStrings("Crime", app.library_filter.picked(.genre));

    // Nothing matches: OK clears the filters from the row as well as from the tab.
    try app.setFeedJson("{\"feed\":\"library:shelf:noir\",\"items\":[]}", false);
    app.onDpad(.down);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try t.expectEqualStrings("Press OK to clear filters.", app.libraryEmptySub());
    app.onDpad(.select);
    try t.expect(!app.library_filter.active());
    try app.setFeedJson("{\"feed\":\"library:shelf:noir\",\"items\":[]}", false);
    try t.expectEqualStrings("Nothing on this shelf right now", app.libraryEmptyHeadline());

    // A pick the next place has none of goes with its lists.
    try app.setLibraryFacetsJson("{\"section\":\"shelf:noir\",\"genres\":[\"Crime\"]}");
    app.library_filter.picks.getPtr(.genre).set("Crime");
    app.onDpad(.left);
    try app.setLibraryFacetsJson("{\"section\":\"shelf:new\",\"genres\":[\"Family\"]}");
    try t.expect(!app.library_filter.active());
}

test "a playlist that is gone gives way to the folders, the next playlist, or the next tab" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    app.onDpad(.down);
    app.onDpad(.right);
    try app.setFeedJson(feed("library:shelf:new"), false);
    app.onDpad(.down);
    app.onDpad(.right);
    drain(&app);

    // One that arrives before it, and a new name for it, leave it open.
    try app.setDiscoveryJson(afterWatching("\"has_collections\":true,\"shelves\":[" ++ NOIR ++ ",{\"id\":\"new\",\"label\":\"Fresh\"}]"));
    try expectPlaces(&app, &.{ "Folders", "Noir Nights", "Fresh" }, 2);
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try t.expectEqual(@as(usize, 1), app.focused_item_idx);
    try expectSent(&app, "load_feed", &.{});

    try app.setDiscoveryJson(afterWatching("\"has_collections\":true,\"shelves\":[" ++ NOIR ++ "]"));
    try expectPlaces(&app, &.{ "Folders", "Noir Nights" }, 0);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try expectSent(&app, "load_feed", &.{"library:collections\""});
    // Back again, it takes nobody away from the folders.
    try app.setDiscoveryJson(afterWatching(BOTH));
    try expectPlaces(&app, &.{ "Folders", "New to You", "Noir Nights" }, 0);

    // The folders go: the first playlist is next. Then it stays, wherever it is in the row.
    try app.setDiscoveryJson(discovery("\"shelves\":[" ++ NOIR ++ "]"));
    try expectPlaces(&app, &.{"Noir Nights"}, 0);
    drain(&app);
    try app.setDiscoveryJson(discovery(BOTH));
    try expectPlaces(&app, &.{ "Folders", "New to You", "Noir Nights" }, 2);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);

    // Only the folders are left: the row goes, and focus with it.
    try app.setDiscoveryJson(discovery("\"has_collections\":true"));
    try t.expect(Scope.eql(app.libraryScope(), .collections));
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

    // Nothing is left.
    try app.setDiscoveryJson(discovery(SHELVES));
    app.onDpad(.down);
    drain(&app);
    try app.setDiscoveryJson(afterWatching("\"has_collections\":false"));
    try t.expect(Scope.eql(app.libraryScope(), .all));
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try expectSent(&app, "load_feed", &.{"library:all\""});
}

test "another viewer starts without the playlist, its order or its titles" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    app.onDpad(.down);
    app.onDpad(.right);
    app.toggleLibrarySort();
    try app.setFeedJson(feed("library:shelf:new:recent"), false);
    try t.expectEqual(@as(usize, 2), app.gridCount());

    try app.setHistoryActionJson("{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"profile:b\",\"profiles\":[{\"id\":\"profile:b\",\"name\":\"B\"}]}");
    try t.expectEqual(@as(usize, 0), app.library_shelf.len);
    try t.expectEqual(@as(?types.LibrarySort, null), app.library_shelf_sort);
    try t.expectEqual(@as(usize, 0), app.gridCount());
    // The same playlists: still not the one the last viewer had open.
    try openCollections(&app, discovery(BOTH));
    try expectPlaces(&app, &.{ "Folders", "New to You", "Noir Nights" }, 0);

    // A kids profile with no playlists has no row at all.
    app.onDpad(.down);
    app.onDpad(.right);
    try app.setHistoryActionJson("{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"profile:c\",\"profiles\":[{\"id\":\"profile:c\",\"name\":\"C\"}]}");
    try openCollections(&app, discovery("\"has_collections\":true"));
    try expectPlaces(&app, &.{}, 0);

    // Another section, or Home, forgets it too.
    try app.setDiscoveryJson(discovery(BOTH));
    app.openLibraryPlace(2);
    app.openDrawer();
    app.drawer_idx = 0;
    app.onDpad(.select);
    try openCollections(&app, discovery(BOTH));
    try t.expectEqual(@as(usize, 0), app.libraryPlaceIndex());
}

test "watching something reads the open playlist and the list of playlists again" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    app.onDpad(.down);
    app.onDpad(.right);
    try app.setFeedJson(feed("library:shelf:new"), false);
    const changes = [_][]const u8{
        "{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"series:1\"}",
        "{\"action\":\"external_watched\",\"ok\":true,\"media_id\":\"movie:1\",\"scope\":\"title\",\"watched\":true}",
        "{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"movie:1\",\"watched\":true}",
        "{\"action\":\"external_remove\",\"ok\":true,\"media_id\":\"movie:1\"}",
    };
    for (changes) |json| {
        drain(&app);
        try app.setHistoryActionJson(json);
        try t.expect(app.gridCount() > 0); // the wall stays until the new page is here
        var asked = [_]bool{ false, false, false };
        while (app.popCommand()) |sent| {
            defer t.allocator.free(sent);
            if (std.mem.eql(u8, sent, "{\"cmd\":\"load_discovery\",\"after_watching\":true}")) asked[0] = true;
            if (std.mem.find(u8, sent, "\"feed\":\"library:shelf:new\",\"page\":1") != null) asked[1] = true;
            if (std.mem.find(u8, sent, "\"section\":\"shelf:new\"") != null) asked[2] = true;
        }
        try t.expectEqual([_]bool{ true, true, true }, asked);
        try app.setFeedJson(feed("library:shelf:new"), false);
    }
    // A refused mark changed nothing.
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"movie:1\"}");
    try expectSent(&app, "load_discovery", &.{});

    // While something plays it all waits for the end.
    app.onDpad(.down);
    app.setPlaybackState(true, false, 0, 100, "One", "");
    drain(&app);
    try app.setHistoryActionJson(changes[0]);
    try t.expectEqual(@as(?[:0]u8, null), app.popCommand());
    app.setPlaybackState(false, false, 0, 0, "", "");
    try expectSent(&app, "load_discovery", &.{"after_watching"});
    try t.expect(app.feedPendingForCurrent());

    // Its last title was the one just watched: the empty page is here before the list of playlists is.
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try app.setFeedJson("{\"feed\":\"library:shelf:new\",\"items\":[]}", false);
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    drain(&app);
    try app.setDiscoveryJson(afterWatching("\"has_collections\":true,\"shelves\":[" ++ NOIR ++ "]"));
    try t.expect(Scope.eql(app.libraryScope(), .collections));
    try expectSent(&app, "load_feed", &.{"library:collections\""});

    // Under Details the playlist waits for the way back.
    app.onDpad(.right);
    try app.setFeedJson(feed("library:shelf:noir"), false);
    app.onDpad(.down);
    app.onDpad(.long_select);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    drain(&app);
    try app.setHistoryActionJson(changes[0]);
    try expectSent(&app, "load_feed", &.{});
    app.onDpad(.back);
    try expectSent(&app, "load_feed", &.{"library:shelf:noir\""});
}

test "a playlist that comes or goes leaves the other tabs alone, a catalog read for another reason does not" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    app.setTopTabIndex(0);
    try app.setFeedJson(feed("library:all"), false);
    app.onDpad(.down);
    app.onDpad(.right);
    drain(&app);
    try app.setDiscoveryJson(afterWatching("\"has_collections\":true,\"shelves\":[" ++ NOIR ++ "]"));
    try t.expectEqual(@as(?[:0]u8, null), app.popCommand());
    try t.expectEqual(@as(usize, 1), app.focused_item_idx);
    // Titles moved as well: a scan gave a library a tab of its own meanwhile.
    try app.setDiscoveryJson(afterWatching("\"has_collections\":true,\"custom_tabs\":[{\"id\":\"kids\",\"label\":\"Kids\"}]"));
    try expectSent(&app, "load_feed", &.{"library:all\""});
    // The viewer may now see less, whatever the tabs say.
    try app.setDiscoveryJson(discovery(BOTH));
    try expectSent(&app, "load_feed", &.{"library:all\""});

    // Home stops what plays, and with it may empty a playlist.
    app.setPlaybackState(true, false, 0, 100, "One", "");
    drain(&app);
    app.onDpad(.home);
    try expectSent(&app, "load_discovery", &.{"after_watching"});

    // Without a Library there are no playlists to ask about.
    var plain = AppState.init(t.allocator);
    defer plain.deinit();
    try plain.setDiscoveryJson("{\"categories\":[]}");
    drain(&plain);
    try plain.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"series:1\"}");
    try expectSent(&plain, "load_discovery", &.{});
}

test "the pointer opens a place with a click, and hover only moves focus" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    try app.setFeedJson(feed("library:collections"), false);
    drain(&app);
    try t.expect(pointer.handle(&app, .hover, .category_strip, 2));
    try t.expectEqual(types.FocusZone.category_strip, app.focus_zone);
    try t.expectEqual(@as(usize, 0), app.libraryPlaceIndex());
    try expectSent(&app, "load_feed", &.{});
    try t.expect(pointer.handle(&app, .click, .category_strip, 2));
    try t.expectEqual(@as(usize, 2), app.libraryPlaceIndex());
    try expectSent(&app, "load_feed", &.{"library:shelf:noir\""});
    try t.expect(!pointer.handle(&app, .click, .category_strip, 3));
    // A click on the open one goes into its wall.
    try app.setFeedJson(feed("library:shelf:noir"), false);
    try t.expect(pointer.handle(&app, .click, .category_strip, 2));
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
}

fn page(app: *AppState, n: u32, ids: []const u8, more: bool) !void {
    var json: std.Io.Writer.Allocating = .init(t.allocator);
    defer json.deinit();
    try json.writer.print("{{\"feed\":\"library:shelf:new\",\"page\":{d},\"has_more\":{},\"items\":[", .{ n, more });
    for (ids, 0..) |id, i| try json.writer.print("{s}{{\"id\":\"movie:{d}\",\"kind\":\"movie\",\"title\":\"T\"}}", .{ if (i > 0) "," else "", id });
    try json.writer.writeAll("]}");
    try app.answerFeed(json.written(), n > 1, app.feed_gen);
}

test "a playlist read again after watching is back on the title, however far down it was" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(SHELVES));
    try page(&app, 1, &.{ 1, 2, 3, 4, 5, 6, 7, 8 }, true);
    try page(&app, 2, &.{ 11, 12, 13, 14, 15, 16, 17, 18 }, true);
    try page(&app, 3, &.{ 21, 22, 23 }, false);
    const at = struct {
        fn at(a: *AppState, idx: usize) void {
            a.focus_zone = .content_grid;
            a.focused_item_idx = idx;
            a.setPlaybackState(true, false, 0, 100, "T", "");
            drain(a);
            a.setPlaybackState(false, false, 0, 0, "", "");
        }
    }.at;

    at(&app, 17); // movie:22
    // The Brain's word on it comes as well, once it has the report. It starts over, for the same title.
    try page(&app, 1, &.{ 1, 2, 3, 4, 5, 6, 7, 8 }, true);
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"movie:22\"}");
    drain(&app);
    try page(&app, 1, &.{ 2, 3, 4, 5, 6, 7, 8, 11 }, true); // another one left the playlist
    try expectSent(&app, "load_feed", &.{"\"page\":2,\"append\":true"});
    try page(&app, 2, &.{ 12, 13, 14, 15, 16, 17, 18, 21 }, true);
    try expectSent(&app, "load_feed", &.{"\"page\":3,\"append\":true"});
    try page(&app, 3, &.{ 22, 23 }, false);
    try t.expectEqualStrings("movie:22", app.focusedItem().?.id);
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    try t.expectEqual(@as(?[:0]u8, null), app.popCommand());

    // It was watched to the end and left the playlist itself: the next one is in its place.
    at(&app, 2); // movie:4
    try page(&app, 1, &.{ 2, 3, 5, 6, 7, 8, 11, 12 }, true);
    try t.expectEqualStrings("movie:5", app.focusedItem().?.id);
    try page(&app, 2, &.{ 13, 14, 15, 16 }, false);
    try t.expectEqualStrings("movie:5", app.focusedItem().?.id);
    try t.expectEqual(@as(?AppState.LibraryReturn, null), app.library_return);

    // Whoever moves meanwhile is not taken back.
    at(&app, 10);
    try page(&app, 1, &.{ 2, 3, 5, 6, 7, 8, 11, 12 }, true);
    app.onDpad(.left);
    const here = app.focused_item_idx;
    try page(&app, 2, &.{ 13, 14, 15, 16 }, false);
    try t.expectEqual(here, app.focused_item_idx);

    // Nor does another order, or another playlist, look for it.
    at(&app, 10);
    app.toggleLibrarySort();
    try app.answerFeed(feed("library:shelf:new:recent"), false, app.feed_gen);
    try t.expectEqual(@as(usize, 0), app.focused_item_idx);

    // From Details the way back finds it too.
    app.focused_item_idx = 1;
    app.onDpad(.long_select);
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"movie:2\",\"watched\":true}");
    app.onDpad(.back);
    try app.answerFeed("{\"feed\":\"library:shelf:new:recent\",\"items\":[{\"id\":\"movie:9\",\"kind\":\"movie\",\"title\":\"Nine\"}," ++
        "{\"id\":\"movie:1\",\"kind\":\"movie\",\"title\":\"One\"},{\"id\":\"movie:2\",\"kind\":\"movie\",\"title\":\"Two\"}]}", false, app.feed_gen);
    try t.expectEqual(@as(usize, 2), app.focused_item_idx);
}

/// On this title of the open playlist, with its reload after watching asked for.
fn watchAt(app: *AppState, idx: usize) void {
    app.focus_zone = .content_grid;
    app.focused_item_idx = idx;
    app.setPlaybackState(true, false, 0, 100, "T", "");
    drain(app);
    app.setPlaybackState(false, false, 0, 0, "", "");
    drain(app);
}

test "a title pushed onto the next page is found there, and one that is gone costs one page more" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(SHELVES));
    try page(&app, 1, &.{ 1, 2, 3, 4, 5, 6, 7, 8 }, true);

    // Something new came in before the last one of the page.
    watchAt(&app, 7);
    try page(&app, 1, &.{ 9, 1, 2, 3, 4, 5, 6, 7 }, true);
    try expectSent(&app, "load_feed", &.{"\"page\":2,\"append\":true"});
    try page(&app, 2, &.{ 8, 11, 12, 13, 14, 15, 16, 17 }, true);
    try t.expectEqualStrings("movie:8", app.focusedItem().?.id);
    try t.expectEqual(@as(?AppState.LibraryReturn, null), app.library_return);
    try expectSent(&app, "load_feed", &.{});

    // Gone altogether, with any number of pages left to look on.
    watchAt(&app, 8);
    try page(&app, 1, &.{ 9, 1, 2, 3, 4, 5, 6, 7 }, true);
    try expectSent(&app, "load_feed", &.{"\"page\":2,\"append\":true"});
    try page(&app, 2, &.{ 11, 12, 13, 14, 15, 16, 17, 18 }, true);
    try expectSent(&app, "load_feed", &.{"\"page\":3,\"append\":true"});
    // Reported again while that page is on its way: the count starts over with the reload.
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"movie:8\"}");
    drain(&app);
    for ([_][]const u8{ &.{ 9, 1, 2, 3 }, &.{ 4, 5, 6, 7 }, &.{ 11, 12, 13, 14 } }, 1..) |ids, n| {
        var want: [32]u8 = undefined;
        try page(&app, @intCast(n), ids, true);
        try expectSent(&app, "load_feed", &.{try std.fmt.bufPrint(&want, "\"page\":{d},\"append\":true", .{n + 1})});
    }
    try page(&app, 4, &.{ 15, 16, 17, 18 }, true);
    try expectSent(&app, "load_feed", &.{});
    try t.expectEqual(@as(?AppState.LibraryReturn, null), app.library_return);
    try t.expectEqualStrings("movie:11", app.focusedItem().?.id);
}

test "a whole catalog that arrives on the way back to a title starts the search over, unless the playlist is gone" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(SHELVES));
    const first = [_]u8{ 1, 2, 3, 4, 5, 6, 7, 8 };
    const second = [_]u8{ 11, 12, 13, 14, 15, 16, 17, 18 };
    try page(&app, 1, &first, true);
    try page(&app, 2, &second, true);

    watchAt(&app, 10); // movie:13
    try page(&app, 1, &first, true);
    try page(&app, 2, &.{ 9, 10, 19, 20 }, true); // pushed on: page 3 is the last one to look on
    try t.expectEqual(@as(?u32, 3), app.library_return.?.last_page);
    drain(&app);
    try app.setDiscoveryJson(discovery(SHELVES));
    try expectSent(&app, "load_feed", &.{"\"page\":1,\"append\":false"});
    try page(&app, 1, &first, true);
    try expectSent(&app, "load_feed", &.{"\"page\":2,\"append\":true"});
    try t.expectEqual(@as(?u32, null), app.library_return.?.last_page);
    try page(&app, 2, &second, true);
    try t.expectEqualStrings("movie:13", app.focusedItem().?.id);
    try t.expectEqual(@as(?AppState.LibraryReturn, null), app.library_return);

    // The playlist itself is gone: the next one starts at its first title.
    watchAt(&app, 10);
    try t.expect(app.library_return != null);
    try app.setDiscoveryJson(discovery("\"shelves\":[" ++ NOIR ++ "]"));
    try t.expectEqual(@as(?AppState.LibraryReturn, null), app.library_return);
    try t.expectEqual(@as(usize, 0), app.focused_item_idx);

    // Another order gave the search up, and a new catalog does not take it up again.
    try app.answerFeed(feed("library:shelf:noir"), false, app.feed_gen);
    watchAt(&app, 1);
    app.toggleLibrarySort();
    try app.setDiscoveryJson(discovery("\"shelves\":[" ++ NOIR ++ "]"));
    try app.answerFeed(feed("library:shelf:noir:recent"), false, app.feed_gen);
    try t.expectEqual(@as(usize, 0), app.focused_item_idx);
}

test "the wheel ends the way back to a title, a pointer at rest does not" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(SHELVES));
    const first = [_]u8{ 1, 2, 3, 4, 5, 6, 7, 8 };
    const second = [_]u8{ 11, 12, 13, 14, 15, 16, 17, 18 };
    for ([_]pointer.PointerKind{ .wheel_up, .wheel_down }) |wheel| {
        try page(&app, 1, &first, true);
        try page(&app, 2, &second, false);
        watchAt(&app, 10);
        try page(&app, 1, &first, true);
        _ = pointer.handle(&app, wheel, .content_grid, 0);
        try t.expectEqual(@as(?AppState.LibraryReturn, null), app.library_return);
        const here = app.focused_item_idx;
        try page(&app, 2, &second, false);
        try t.expectEqual(here, app.focused_item_idx);
    }

    watchAt(&app, 10);
    try page(&app, 1, &first, true);
    try t.expect(pointer.handle(&app, .hover, .content_grid, app.focused_item_idx));
    try t.expect(!pointer.handle(&app, .hover, .content_grid, 99)); // nothing is there
    try page(&app, 2, &second, false);
    try t.expectEqualStrings("movie:13", app.focusedItem().?.id);

    watchAt(&app, 10);
    try page(&app, 1, &first, true);
    try t.expect(pointer.handle(&app, .hover, .content_grid, 1));
    try page(&app, 2, &second, false);
    try t.expectEqual(@as(usize, 1), app.focused_item_idx);
}

test "Sort and Filter let go of focus when the pointer or another place takes it" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(BOTH));
    try app.setFeedJson(feed("library:collections"), false);
    for ([_]types.FocusZone{ .category_strip, .content_grid }) |zone| {
        for (0..2) |control| {
            try t.expect(pointer.handle(&app, .hover, .top_tabs, app.topTabCount() + control));
            try t.expect(app.libraryControlFocused());
            try t.expect(pointer.handle(&app, .hover, zone, 1));
            try t.expectEqual(zone, app.focus_zone);
            try t.expect(!app.libraryControlFocused());
        }
    }
    app.focusLibraryFilterPill();
    app.openLibraryPlace(2);
    try t.expect(!app.libraryControlFocused());
}

test "what a guest watches asks for no playlists" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson("{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"guest\",\"profiles\":[{\"id\":\"guest\",\"name\":\"Guest\"}]}");
    try openCollections(&app, discovery(SHELVES));
    try page(&app, 1, &.{ 1, 2, 3 }, false);
    app.focus_zone = .content_grid;
    app.setPlaybackState(true, false, 0, 100, "T", "");
    drain(&app);
    app.setPlaybackState(false, false, 0, 0, "", "");
    while (app.popCommand()) |sent| {
        defer t.allocator.free(sent);
        for ([_][]const u8{ "load_discovery", "load_feed", "fetch_library_facets" }) |cmd|
            try t.expect(std.mem.find(u8, sent, cmd) == null);
    }
    app.setPlaybackState(true, false, 0, 100, "T", "");
    drain(&app);
    app.onDpad(.home);
    try expectSent(&app, "load_discovery", &.{});
}

test "filters that change on the way back from Details start the wall at its first title" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openCollections(&app, discovery(SHELVES));
    try app.setLibraryFacetsJson("{\"section\":\"shelf:new\",\"genres\":[\"Family\"]}");
    app.library_filter.picks.getPtr(.genre).set("Family");
    try page(&app, 1, &.{ 1, 2, 3 }, false);
    app.focus_zone = .content_grid;
    app.focused_item_idx = 2;
    app.onDpad(.long_select);
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"movie:3\",\"watched\":true}");
    try t.expect(app.library_return != null);
    // The last title of that genre was the one just watched.
    try app.setLibraryFacetsJson("{\"section\":\"shelf:new\",\"genres\":[\"Crime\"]}");
    try t.expect(!app.library_filter.active());
    app.onDpad(.back);
    try page(&app, 1, &.{ 1, 2, 3 }, false);
    try t.expectEqual(@as(usize, 0), app.focused_item_idx);
}
