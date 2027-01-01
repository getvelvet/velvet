//! Library 2.0 on the TV: libraries with a tab of their own, Collections, folder cards and extras.
const std = @import("std");
const state = @import("state.zig");
const types = @import("types.zig");
const pointer = @import("pointer.zig");
const clips = @import("clips.zig");
const Scope = @import("library_filter.zig").Scope;

const AppState = state.AppState;
const t = std.testing;

fn discovery(comptime library: []const u8) []const u8 {
    return "{\"categories\":[],\"library\":{\"enabled\":true," ++ library ++ "}}";
}

const TWO_TABS = discovery(
    \\"sections":["movies","tv"],"has_collections":true,"custom_tabs":[
    \\ {"id":"kids","label":"Kids","feed":"library:custom:kids"},
    \\ {"id":"jf.home-videos","label":"Home Videos","feed":"library:custom:jf.home-videos"}]
);
const PLAIN = discovery("\"sections\":[\"movies\",\"tv\"]");

const FOLDER_ID = "collection:local:home:0011223344556677";
const KIDS_FEED =
    \\{"feed":"library:custom:kids","title":"Kids","section":"library","page":1,"has_more":false,"items":[
    \\ {"id":"movie:1","kind":"movie","title":"Paddington","year":2014},
    \\ {"id":"collection:local:home:0011223344556677","kind":"movie","title":"Beach 2026","overview":"3 videos","backdrop_path":"/api/v1/artwork/backdrop/beach.jpg"},
    \\ {"id":"local:loose","kind":"movie","title":"Loose Clip"}]}
;
const FOLDER =
    \\{"id":"collection:local:home:0011223344556677","title":"Beach 2026","count":3,"items":[
    \\ {"media_id":"local:a","title":"Clip 2","filename":"Clip 2.mp4","duration_secs":754,"added_at":"2026-05-01T10:00:00Z",
    \\  "progress":{"media_id":"local:a","kind":"movie","title":"Clip 2","position_secs":200,"duration_secs":754,"percent":26.5,"watched":false,"last_played":"2026-06-01T10:00:00Z"}},
    \\ {"media_id":"local:b","title":"Clip 10","filename":"Clip 10.mp4","added_at":"2026-07-01T10:00:00Z"},
    \\ {"media_id":"adapter:jf:c","title":"Clip 11","filename":"Clip 11.mp4","added_at":"2026-04-01T10:00:00Z","progress":{"percent":100,"watched":true}}]}
;

fn openLibrary(app: *AppState) void {
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(types.Section, app.drawerSections(), .library).?;
    app.onDpad(.select);
}

fn drain(app: *AppState) void {
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
}

/// The newest queued command `cmd`, or null. Everything queued is gone afterwards.
fn take(app: *AppState, comptime cmd: []const u8) ?[:0]u8 {
    var last: ?[:0]u8 = null;
    while (app.popCommand()) |next| {
        if (std.mem.find(u8, next, "{\"cmd\":\"" ++ cmd ++ "\"") == null) {
            app.allocator.free(next);
            continue;
        }
        if (last) |old| app.allocator.free(old);
        last = next;
    }
    return last;
}

fn expectSent(app: *AppState, comptime cmd: []const u8, wants: []const []const u8) !void {
    const sent = take(app, cmd) orelse return error.NothingSent;
    defer app.allocator.free(sent);
    for (wants) |want| {
        if (std.mem.find(u8, sent, want) != null) continue;
        std.debug.print("{s} lacks {s}\n", .{ sent, want });
        return error.TestUnexpectedResult;
    }
}

fn expectTabs(app: *const AppState, want: []const []const u8) !void {
    try t.expectEqual(want.len, app.topTabCount());
    for (want, 0..) |label, i| try t.expectEqualStrings(label, app.topTabLabelAt(i));
}

/// Library > Kids with its wall, focus on the folder card.
fn kidsWall(app: *AppState) !void {
    try app.setDiscoveryJson(TWO_TABS);
    openLibrary(app);
    app.setTopTabIndex(3);
    try app.setFeedJson(KIDS_FEED, false);
    app.focus_zone = .content_grid;
    app.focused_item_idx = 1;
    app.syncFocusTargets(true);
    drain(app);
}

fn openFolder(app: *AppState) !void {
    try kidsWall(app);
    app.onDpad(.select);
    try app.answerCollection(FOLDER, app.collection.gen);
    drain(app);
}

test "libraries with a tab of their own follow the standard ones, Collections comes last, and nothing changes without them" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try app.setDiscoveryJson(PLAIN);
    openLibrary(&app);
    try expectTabs(&app, &.{ "All", "Movies", "TV Shows" });

    try app.setDiscoveryJson(TWO_TABS);
    try expectTabs(&app, &.{ "All", "Movies", "TV Shows", "Kids", "Home Videos", "Collections" });

    // Everything has a tab of its own: the standard ones would all be empty.
    try app.setDiscoveryJson(discovery("\"library_only\":true,\"custom_tabs\":[{\"id\":\"kids\",\"label\":\"Kids\"}]"));
    try expectTabs(&app, &.{ "Continue Watching", "Kids" });
    try t.expectEqual(@as(usize, 1), app.activeTopTabIndex()); // never on an empty Continue Watching
    try t.expectEqualStrings("Start something from another Library tab.", blk: {
        app.setTopTabIndex(0);
        break :blk app.libraryEmptySub();
    });
    try app.setDiscoveryJson(discovery("\"has_collections\":true"));
    try expectTabs(&app, &.{"Collections"});

    // An id the feed key cannot carry whole would ask for another library. A missing name shows the id.
    const long: [200]u8 = @splat('x');
    const json = try std.fmt.allocPrint(t.allocator, "{{\"categories\":[],\"library\":{{\"enabled\":true,\"sections\":[\"movies\"],\"custom_tabs\":[{{\"id\":\"{s}\",\"label\":\"Long\"}},{{\"id\":\"a:az\",\"label\":\"Colon\"}},{{\"label\":\"No id\"}},7,{{\"id\":\"clips\"}}]}}}}", .{long});
    defer t.allocator.free(json);
    try app.setDiscoveryJson(json);
    try expectTabs(&app, &.{ "All", "Movies", "clips" });
}

test "custom tabs and Collections load, sort and filter like the standard tabs" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try app.setDiscoveryJson(TWO_TABS);
    openLibrary(&app);
    drain(&app);

    app.setTopTabIndex(4);
    try t.expect(app.hasLibrarySortControl());
    {
        var feed = false;
        var facets = false;
        while (app.popCommand()) |cmd| {
            defer t.allocator.free(cmd);
            if (std.mem.find(u8, cmd, "\"feed\":\"library:custom:jf.home-videos\"") != null) feed = true;
            if (std.mem.eql(u8, cmd, "{\"cmd\":\"fetch_library_facets\",\"section\":\"custom:jf.home-videos\"}")) facets = true;
        }
        try t.expect(feed and facets);
    }
    try t.expect(app.feedPendingForCurrent());

    // Facets of the library next door are not this one's.
    try app.setLibraryFacetsJson("{\"section\":\"custom:kids\",\"genres\":[\"Family\"]}");
    try t.expectEqual(@as(usize, 0), app.library_filter.optionCount(.genre));
    try app.setLibraryFacetsJson("{\"section\":\"custom:jf.home-videos\",\"genres\":[\"Holiday\"]}");
    try t.expectEqual(@as(usize, 2), app.library_filter.optionCount(.genre));
    app.openLibraryFilters();
    app.onDpad(.down);
    app.onDpad(.right);
    app.onDpad(.select);
    try expectSent(&app, "load_feed", &.{ "\"feed\":\"library:custom:jf.home-videos\"", "\"genre\":\"Holiday\"" });
    app.onDpad(.back);
    app.toggleLibrarySort();
    try expectSent(&app, "load_feed", &.{ "\"feed\":\"library:custom:jf.home-videos:az\"", "\"genre\":\"Holiday\"" });

    app.setTopTabIndex(5);
    try expectSent(&app, "load_feed", &.{"\"feed\":\"library:collections:az\""});
    try app.setLibraryFacetsJson("{\"section\":\"collections\",\"sources\":[{\"id\":\"local:a\",\"label\":\"A\"},{\"id\":\"adapter:b\",\"label\":\"B\"}]}");
    try t.expectEqual(@as(usize, 3), app.library_filter.optionCount(.source));
    try t.expectEqualStrings("", app.library_filter.picked(.genre));
    try app.setFeedJson("{\"feed\":\"library:collections:az\",\"items\":[]}", false);
    try t.expectEqualStrings("No collections in your library", app.libraryEmptyHeadline());
}

test "a refreshed catalog keeps the open tab wherever it moved, and leaves one that is gone" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try kidsWall(&app);
    app.focus_zone = .top_tabs;

    // Anime arrives before it, and the library next to it goes.
    try app.setDiscoveryJson(discovery(
        \\"sections":["movies","tv","anime"],"has_collections":true,"custom_tabs":[{"id":"kids","label":"Children"}]
    ));
    try t.expectEqual(@as(usize, 4), app.activeTopTabIndex());
    try t.expectEqualStrings("Children", app.topTabLabelAt(4));
    try t.expect(Scope.eql(app.libraryScope(), Scope.customTab("kids")));
    try expectSent(&app, "load_feed", &.{"\"feed\":\"library:custom:kids\""});

    app.setTopTabIndex(5);
    try t.expectEqual(AppState.LibraryTabKind.collections, app.activeLibraryTabKind());
    drain(&app);
    try app.setDiscoveryJson(PLAIN);
    try t.expectEqual(AppState.LibraryTabKind.all, app.activeLibraryTabKind());
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try expectSent(&app, "load_feed", &.{"\"feed\":\"library:all\""});

    // Another viewer starts without the tabs of the last one.
    try kidsWall(&app);
    try app.setHistoryActionJson("{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"profile:b\",\"profiles\":[{\"id\":\"profile:b\",\"name\":\"B\"}]}");
    try app.setDiscoveryJson(PLAIN);
    openLibrary(&app);
    try expectTabs(&app, &.{ "All", "Movies", "TV Shows" });
}

test "a folder card opens its videos from every key, and Back is on the card again" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try kidsWall(&app);
    try t.expectEqualStrings("Open", AppState.browseOkLabel(app.focusedItem().?, false));
    // Nothing plays, resolves or is prefetched under a folder's id.
    for (0..60) |_| app.update(0.05);
    try t.expectEqual(@as(?[:0]u8, null), take(&app, "prefetch_focus"));

    for ([_]types.DpadAction{ .select, .play_pause, .long_select, .trailer }) |key| {
        app.onDpad(key);
        try t.expectEqual(types.ScreenMode.collection, app.screen_mode);
        try t.expectEqual(types.FocusZone.collection_list, app.focus_zone);
        try t.expectEqualStrings("Beach 2026", app.collection.title());
        try t.expectEqualStrings("Gathering videos…", app.collection.status().?);
        var gen: [24]u8 = undefined;
        try expectSent(&app, "load_collection", &.{ "\"id\":\"" ++ FOLDER_ID ++ "\"", try std.fmt.bufPrint(&gen, "\"gen\":{d}}}", .{app.collection.gen}) });
        app.onDpad(.back);
        try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
        try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
        try t.expectEqual(@as(usize, 1), app.focused_item_idx);
        try t.expectEqual(@as(?[:0]u8, null), take(&app, "load_feed")); // the wall is still there
    }
}

test "the videos of a folder sort, play under their own id, and resume where they were left" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openFolder(&app);
    const c = &app.collection;
    try t.expectEqual(@as(?[]const u8, null), c.status());
    try t.expectEqualStrings("local:a", c.folder.clips[0].id);

    // A video that was started asks where to begin.
    app.onDpad(.select);
    try t.expect(app.resume_prompt.open);
    try t.expectEqualStrings("local:a", app.resume_prompt.mediaId());
    try t.expectEqual(@as(f64, 200), app.resume_prompt.position_secs);
    app.onDpad(.select);
    try expectSent(&app, "play_media", &.{ "\"media_id\":\"local:a\"", "\"resume_confirmed\":true" });
    app.setPlaybackState(true, false, 200, 754, "Clip 2", "");
    drain(&app);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try t.expectEqual(types.ScreenMode.collection, app.screen_mode);
    try t.expectEqual(types.FocusZone.collection_list, app.focus_zone);
    // Its progress moved, so the list is read again. The rows stay until the answer.
    try t.expectEqual(@as(usize, 3), c.folder.clips.len);
    try expectSent(&app, "load_collection", &.{FOLDER_ID});

    // Up from the first row is the sort pill. OK turns the order around and starts at its top.
    app.onDpad(.down);
    try t.expectEqual(@as(usize, 1), c.idx);
    app.onDpad(.up);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.collection_sort, app.focus_zone);
    app.onDpad(.select);
    try t.expectEqualStrings("Date Added", c.order.label());
    try t.expectEqualStrings("local:b", c.folder.clips[0].id);
    app.onDpad(.down);
    app.onDpad(.select);
    // A phone play of another title can end up here too: a fresh video starts at once.
    try expectSent(&app, "play_media", &.{"\"media_id\":\"local:b\""});
    try t.expect(!app.resume_prompt.open);

    // A new answer keeps the order and the video under the cursor, wherever that is now.
    try app.answerCollection(
        \\{"title":"Beach 2026","items":[
        \\ {"media_id":"local:a","title":"Clip 2","filename":"a","added_at":"2026-05-01T10:00:00Z"},
        \\ {"media_id":"local:b","title":"Clip 10","filename":"b","added_at":"2026-07-01T10:00:00Z"},
        \\ {"media_id":"local:new","title":"New","filename":"n","added_at":"2026-08-01T10:00:00Z"}]}
    , c.gen);
    try t.expectEqualStrings("local:new", c.folder.clips[0].id);
    try t.expectEqualStrings("local:b", c.folder.clips[c.idx].id);

    // Hover and click reach both, and nothing of the wall underneath.
    try t.expect(!pointer.handle(&app, .hover, .content_grid, 0));
    try t.expect(!pointer.handle(&app, .hover, .collection_list, 3));
    try t.expect(pointer.handle(&app, .click, .collection_sort, 0));
    try t.expectEqual(clips.Order.name, c.order);
    drain(&app);
    try t.expect(pointer.handle(&app, .click, .collection_list, 2));
    try expectSent(&app, "play_media", &.{"\"media_id\":\"local:new\""});
}

test "only the newest answer for the folder on screen counts, and never another viewer's" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try kidsWall(&app);
    app.onDpad(.select);
    const first = app.collection.gen;
    app.onDpad(.back);
    try app.answerCollection(FOLDER, first);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
    app.onDpad(.select);
    try app.answerCollection(FOLDER, first);
    app.failCollection(first);
    try t.expect(app.collection.loading and !app.collection.loaded);

    // No answer at all, and one that says nothing, are retried with OK.
    for (0..13) |_| app.update(1.0);
    try t.expectEqualStrings("Couldn’t load this folder. Press OK to try again.", app.collection.status().?);
    drain(&app);
    app.onDpad(.select);
    try expectSent(&app, "load_collection", &.{FOLDER_ID});
    try t.expectError(error.InvalidCollection, app.answerCollection("{}", app.collection.gen));
    try t.expect(app.collection.load_failed);
    app.onDpad(.select);

    // The viewer changes while the answer is on its way: it must not show, now or in their own visit.
    const before = app.collection.gen;
    try app.setHistoryActionJson("{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"profile:b\",\"profiles\":[{\"id\":\"profile:b\",\"name\":\"B\"}]}");
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try app.answerCollection(FOLDER, before);
    try t.expectEqual(@as(usize, 0), app.collection.folder.clips.len);
    try kidsWall(&app);
    app.onDpad(.select);
    try app.answerCollection(FOLDER, before);
    try t.expect(!app.collection.loaded);
}

test "a folder that is gone says so, and the wall is read again on the way back" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openFolder(&app);
    // What the viewer may see can have changed.
    try app.setDiscoveryJson(TWO_TABS);
    try expectSent(&app, "load_collection", &.{FOLDER_ID});
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.collection_sort, app.focus_zone);
    try app.answerCollection("{\"missing\":true}", app.collection.gen);
    try t.expectEqualStrings("This folder isn’t in your library any more.", app.collection.status().?);
    try t.expectEqual(types.FocusZone.collection_list, app.focus_zone);
    drain(&app);
    app.onDpad(.select);
    try t.expectEqual(@as(usize, 0), app.commands.items.len);
    app.onDpad(.back);
    try expectSent(&app, "load_feed", &.{"\"feed\":\"library:custom:kids\""});
}

test "a folder reads its videos again when another screen watched one of them" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openFolder(&app);
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"movie:9\"}");
    try t.expectEqual(@as(?[:0]u8, null), take(&app, "load_collection"));
    try app.setHistoryActionJson("{\"action\":\"external_watched\",\"ok\":true,\"media_id\":\"local:b\",\"scope\":\"title\",\"watched\":true}");
    try expectSent(&app, "load_collection", &.{FOLDER_ID});
    // Home leaves nothing of it behind.
    app.onDpad(.home);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try t.expectEqual(@as(?types.MediaItem, null), app.collection.card);
}

// =============================================================================
// Extras
// =============================================================================

const EXTRAS =
    \\{"id":"movie:1","title":"Paddington","extras":[
    \\ {"id":"local:x1","title":"Making Of","kind":"behind_the_scenes","duration_secs":1200,"progress":{"position_secs":300,"percent":25,"watched":false}},
    \\ {"id":"local:x2","title":"Cut Scene","kind":"deleted_scene","duration_secs":90},
    \\ {"id":"local:x3","title":"Interview","kind":"interview"},
    \\ {"id":"local:x4","title":"Gag Reel","kind":"extra"}]}
;
const SHOW_EXTRAS =
    \\"extras":[{"id":"local:s1","title":"Set Tour","kind":"featurette","duration_secs":600},{"id":"local:s2","title":"Short","kind":"short"}]
;
const SHOW =
    \\{"item":{"id":"series:95396","kind":"series","title":"Severance","ids":{"tmdb":95396}},
    \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":2}],"active_season":1,
    \\ "episodes":[{"season":1,"episode":1,"title":"One"},{"season":1,"episode":2,"title":"Two"}],
++ SHOW_EXTRAS ++ "}";

/// Details of a film on Library > Kids, with its first frame drawn.
fn openFilm(app: *AppState) !void {
    try kidsWall(app);
    app.focused_item_idx = 0;
    app.onDpad(.long_select);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    app.update(0.016);
}

test "extras of a film are one line below the details, reached with Down and left with Up" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openFilm(&app);
    var gen: [24]u8 = undefined;
    try expectSent(&app, "load_extras", &.{ "\"media_id\":\"movie:1\"", try std.fmt.bufPrint(&gen, "\"gen\":{d}}}", .{app.extras_gen}) });

    // Without extras Down stops at the last button, as ever.
    for (0..6) |_| app.onDpad(.down);
    try t.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    const last = app.detail_action_idx;
    try app.answerExtras(EXTRAS, app.extras_gen);
    try t.expectEqual(types.FocusZone.detail_actions, app.focus_zone); // a late answer never moves focus
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.detail_extras, app.focus_zone);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    try t.expectEqual(last, app.detail_action_idx);

    // Connections sit in between.
    try app.setConnectionsJson("{\"media_id\":\"movie:1\",\"connections\":[{\"kind\":\"person\",\"id\":\"tmdb:person:1\",\"role\":\"directed_by\",\"name\":\"Paul King\",\"titles\":4}]}");
    try t.expectEqual(@as(usize, 1), app.detail_conn_count);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.detail_connections, app.focus_zone);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.detail_extras, app.focus_zone);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.detail_connections, app.focus_zone);
    app.onDpad(.down);

    for (0..9) |_| app.onDpad(.right);
    try t.expectEqual(@as(usize, 3), app.extra_idx);
    drain(&app);
    app.onDpad(.select);
    try expectSent(&app, "play_media", &.{"\"media_id\":\"local:x4\""});
    app.setPlaybackState(true, false, 0, 60, "Gag Reel", "");
    drain(&app);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try t.expectEqual(types.FocusZone.detail_extras, app.focus_zone);
    try expectSent(&app, "load_extras", &.{"\"media_id\":\"movie:1\""});
    // The one that was played stays under the cursor; when all are gone focus goes back up.
    try app.answerExtras("{\"extras\":[{\"id\":\"local:x4\",\"title\":\"Gag Reel\",\"kind\":\"extra\",\"progress\":{\"percent\":100,\"watched\":true}},{\"id\":\"local:x1\",\"title\":\"Making Of\"}]}", app.extras_gen);
    try t.expectEqual(@as(usize, 0), app.extra_idx);
    try t.expect(app.detail_extras[0].isWatched());
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"local:x1\"}");
    try expectSent(&app, "load_extras", &.{"\"media_id\":\"movie:1\""});
    try app.answerExtras("{\"id\":\"movie:1\"}", app.extras_gen);
    try t.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    try t.expectEqual(@as(usize, 0), app.detail_extras.len);
}

test "extras resume, belong to the title on screen, and are not asked for without a Library" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openFilm(&app);
    try app.answerExtras(EXTRAS, app.extras_gen);
    for (0..8) |_| app.onDpad(.down);
    try t.expectEqual(types.FocusZone.detail_extras, app.focus_zone);
    app.onDpad(.select);
    try t.expect(app.resume_prompt.open);
    try t.expectEqual(@as(?f64, 1200), app.resume_prompt.duration_secs);
    app.onDpad(.back);
    try t.expectEqual(types.FocusZone.detail_extras, app.focus_zone);

    // The answer for one title is nothing to the next.
    const old = app.extras_gen;
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
    app.focused_item_idx = 2;
    app.onDpad(.long_select);
    try t.expectEqual(@as(usize, 0), app.detail_extras.len);
    try app.answerExtras(EXTRAS, old);
    try t.expectEqual(@as(usize, 0), app.detail_extras.len);

    var streaming = AppState.init(t.allocator);
    defer streaming.deinit();
    try streaming.setHomeJson("{\"rails\":[{\"id\":\"continue\",\"section\":\"movies\",\"title\":\"CW\",\"card_style\":\"landscape\",\"items\":[{\"id\":\"movie:1\",\"kind\":\"movie\",\"title\":\"One\"}]}]}");
    streaming.onDpad(.long_select);
    try t.expectEqual(types.ScreenMode.detail, streaming.screen_mode);
    streaming.update(0.016);
    try t.expectEqual(@as(?[:0]u8, null), take(&streaming, "load_extras"));
}

test "extras of a show follow its last episode and are read again after one played" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try app.setDiscoveryJson(PLAIN);
    openLibrary(&app);
    try app.setFeedJson("{\"feed\":\"library:all\",\"items\":[{\"id\":\"series:95396\",\"kind\":\"series\",\"title\":\"Severance\",\"ids\":{\"tmdb\":95396}}]}", false);
    app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try app.setSeriesJson(SHOW);
    try t.expectEqual(@as(usize, 2), app.series.extras.len);
    app.onDpad(.down);
    try t.expectEqual(@as(usize, 1), app.episode_idx);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.series_extras, app.focus_zone);
    app.onDpad(.down);
    app.onDpad(.down);
    try t.expectEqual(@as(usize, 1), app.extra_idx);
    app.onDpad(.up);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    try t.expectEqual(@as(usize, 1), app.episode_idx);
    app.onDpad(.down);
    app.onDpad(.left);
    try t.expectEqual(types.FocusZone.series_seasons, app.focus_zone);
    app.onDpad(.right);

    // Another season has the same extras.
    try app.setSeriesJson("{\"tmdb_id\":95396,\"season\":1,\"name\":\"Season 1\",\"episodes\":[{\"season\":1,\"episode\":1,\"title\":\"One\"}]}");
    try t.expectEqual(@as(usize, 2), app.series.extras.len);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.series_extras, app.focus_zone);
    drain(&app);
    app.onDpad(.select);
    try expectSent(&app, "play_media", &.{"\"media_id\":\"local:s1\""});
    app.setPlaybackState(true, false, 0, 60, "Set Tour", "");
    drain(&app);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try t.expectEqual(types.FocusZone.series_extras, app.focus_zone);
    try expectSent(&app, "load_extras", &.{ "\"media_id\":\"series:95396\"", "\"show_id\":\"95396\"" });
    try app.answerExtras("{\"item\":{},\"extras\":[{\"id\":\"local:s1\",\"title\":\"Set Tour\",\"progress\":{\"percent\":100,\"watched\":true}}]}", app.extras_gen);
    try t.expect(app.series.extras[0].isWatched());
    try app.answerExtras("{\"item\":{}}", app.extras_gen);
    try t.expectEqual(types.FocusZone.series_episodes, app.focus_zone);
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
}

test "extras of an anime work come with its spine, and are asked for by its work" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try app.setDiscoveryJson(discovery("\"sections\":[\"anime\"]"));
    openLibrary(&app);
    try app.setFeedJson("{\"feed\":\"library:all\",\"items\":[{\"id\":\"al:154587\",\"kind\":\"anime\",\"title\":\"Frieren\",\"work_id\":77}]}", false);
    app.onDpad(.down);
    app.onDpad(.select);
    try app.setSeriesJson("{\"work_native\":true,\"item\":{\"id\":\"al:154587\",\"kind\":\"anime\",\"title\":\"Frieren\",\"work_id\":77},\"seasons\":[{\"season_number\":1,\"name\":\"Season 1\",\"work_id\":77}],\"active_season\":1,\"episodes\":[{\"season\":1,\"episode\":1,\"title\":\"One\"}]," ++ SHOW_EXTRAS ++ "}");
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.series_extras, app.focus_zone);
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"local:s2\"}");
    try expectSent(&app, "load_extras", &.{ "\"media_id\":\"al:154587\"", "\"work_id\":77" });

    // Hover lights an extra, a click plays it.
    try t.expect(pointer.handle(&app, .hover, .series_extras, 1));
    try t.expect(!pointer.handle(&app, .hover, .series_extras, 2));
    try t.expect(!pointer.handle(&app, .hover, .detail_extras, 0));
    drain(&app);
    try t.expect(pointer.handle(&app, .click, .series_extras, 1));
    try expectSent(&app, "play_media", &.{"\"media_id\":\"local:s2\""});
}

/// Seasons & Episodes of a show on Library > All, with its extras.
fn openShow(app: *AppState) !void {
    try app.setDiscoveryJson(PLAIN);
    openLibrary(app);
    try app.setFeedJson("{\"feed\":\"library:all\",\"items\":[{\"id\":\"series:95396\",\"kind\":\"series\",\"title\":\"Severance\",\"ids\":{\"tmdb\":95396}}]}", false);
    app.onDpad(.down);
    app.onDpad(.select);
    try app.setSeriesJson(SHOW);
    drain(app);
}

test "extras are read again on the way back between Detail and Episodes, and not for a show that was left" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openShow(&app);

    // Episodes, Detail over it, and back.
    app.onDpad(.trailer);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    app.update(0.016);
    drain(&app);
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
    try expectSent(&app, "load_extras", &.{"\"show_id\":\"95396\""});
    try app.answerExtras("{\"extras\":[{\"id\":\"local:s1\",\"title\":\"Set Tour\",\"progress\":{\"position_secs\":300,\"percent\":50}}]}", app.extras_gen);
    try t.expectEqual(@as(usize, 1), app.series.extras.len);
    try t.expectEqual(@as(f64, 300), app.series.extras[0].progress.?.position_secs);

    // The show is left with an answer on its way.
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"local:s1\"}");
    const late = app.extras_gen;
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try app.answerExtras(EXTRAS, late);
    try t.expectEqual(@as(usize, 0), app.series.extras.len);

    // Detail, Episodes over it, and back: the late answer of Episodes is not for Detail either.
    try openFilm(&app);
    try app.answerExtras(EXTRAS, app.extras_gen);
    const show = types.MediaItem{ .id = @constCast("series:95396"), .title = @constCast("Severance"), .overview = &.{}, .kind = .series };
    app.openSeries(&show, .detail);
    try app.setSeriesJson(SHOW);
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"local:s1\"}");
    const other = app.extras_gen;
    drain(&app);
    app.closeSeries();
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try expectSent(&app, "load_extras", &.{"\"media_id\":\"movie:1\""});
    try app.answerExtras("{\"extras\":[{\"id\":\"local:s9\",\"title\":\"Theirs\"}]}", other);
    try t.expectEqual(@as(usize, 4), app.detail_extras.len);
    try app.answerExtras("{\"extras\":[{\"id\":\"local:x1\",\"title\":\"Making Of\",\"progress\":{\"percent\":100,\"watched\":true}}]}", app.extras_gen);
    try t.expect(app.detail_extras[0].isWatched());
    try t.expectEqual(@as(usize, 0), app.series.extras.len);
}

test "another screen's place in a clip shows and resumes at once, without a request or a reload of the wall" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try openFolder(&app);
    app.library_filter.watch = .in_progress;
    try app.setHistoryActionJson("{\"action\":\"clip_progress\",\"ok\":true,\"media_id\":\"local:a\",\"latest_progress\":{\"position_secs\":452,\"duration_secs\":754,\"percent\":60,\"watched\":false}}");
    try t.expectEqual(@as(usize, 0), app.commands.items.len);
    try t.expect(!app.browse_feed_stale);
    app.library_filter.watch = .all;
    try t.expectEqual(@as(f32, 60), app.collection.folder.clips[0].progress.?.percent);
    app.onDpad(.select);
    try t.expect(app.resume_prompt.open);
    try t.expectEqual(@as(f64, 452), app.resume_prompt.position_secs);

    var film = AppState.init(t.allocator);
    defer film.deinit();
    try openFilm(&film);
    try film.answerExtras(EXTRAS, film.extras_gen);
    try film.setHistoryActionJson("{\"action\":\"clip_progress\",\"ok\":true,\"media_id\":\"local:x1\",\"latest_progress\":{\"position_secs\":720,\"percent\":60}}");
    try t.expectEqual(@as(f64, 720), film.detail_extras[0].progress.?.position_secs);

    var show = AppState.init(t.allocator);
    defer show.deinit();
    try openShow(&show);
    try show.setHistoryActionJson("{\"action\":\"clip_progress\",\"ok\":true,\"media_id\":\"local:s2\",\"latest_progress\":{\"position_secs\":40,\"percent\":60}}");
    try t.expectEqual(@as(f64, 40), show.series.extras[1].progress.?.position_secs);
}

test "extras that never came are asked for again by the first catalog, a refresh, a watch and the end of playback" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    // Opened from a cached Home, before there is a catalog.
    try app.setHomeJson("{\"rails\":[{\"id\":\"continue\",\"section\":\"movies\",\"title\":\"CW\",\"card_style\":\"landscape\",\"items\":[{\"id\":\"movie:1\",\"kind\":\"movie\",\"title\":\"One\"}]}]}");
    app.onDpad(.long_select);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    app.update(0.016);
    try t.expectEqual(@as(?[:0]u8, null), take(&app, "load_extras"));
    try app.setDiscoveryJson(PLAIN);
    try expectSent(&app, "load_extras", &.{"\"media_id\":\"movie:1\""});

    try app.setDiscoveryJson(PLAIN);
    try expectSent(&app, "load_extras", &.{"\"media_id\":\"movie:1\""});
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"local:x1\"}");
    try expectSent(&app, "load_extras", &.{"\"media_id\":\"movie:1\""});
    app.setPlaybackState(true, false, 0, 60, "One", "");
    drain(&app);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try expectSent(&app, "load_extras", &.{"\"media_id\":\"movie:1\""});
    try app.answerExtras(EXTRAS, app.extras_gen);
    try t.expectEqual(@as(usize, 4), app.detail_extras.len);
    // Once there are some, only one of them is worth a request.
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"movie:9\"}");
    try t.expectEqual(@as(?[:0]u8, null), take(&app, "load_extras"));

    // The same for a show.
    var show = AppState.init(t.allocator);
    defer show.deinit();
    try openShow(&show);
    try show.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"local:s1\"}");
    try show.answerExtras("{\"extras\":[]}", show.extras_gen);
    drain(&show);
    try show.setDiscoveryJson(PLAIN);
    try expectSent(&show, "load_extras", &.{"\"show_id\":\"95396\""});
}
