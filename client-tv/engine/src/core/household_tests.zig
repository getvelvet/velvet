const std = @import("std");
const t = std.testing;
const App = @import("state.zig").AppState;
const pointer = @import("pointer.zig");
const types = @import("types.zig");

const EVERYONE =
    \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
    \\{"id":"household","name":"Everyone"},{"id":"person:1","name":"Alex","color":"bottle"},{"id":"guest","name":"Guest night"}]}
;
const REORDERED =
    \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
    \\{"id":"person:1","name":"Alexis"},{"id":"household","name":"Everyone"},{"id":"guest","name":"Guest night"}]}
;
const GUEST =
    \\{"action":"profiles","ok":true,"active_id":"guest","profiles":[
    \\{"id":"household","name":"Everyone"},{"id":"guest","name":"Guest night"}]}
;
const BUSY =
    \\{"action":"profiles","ok":false,"confirm_stop":true}
;
const FILM =
    \\{"id":"movie:7","kind":"movie","work_id":77,"title":"The \"Night\"","trailer_youtube_key":"trailer","overview":"",
    \\"progress":{"position_secs":400,"percent":25,"watched":false}}
;
const HOME = "{\"rails\":[{\"id\":\"continue_movies\",\"section\":\"movies\",\"title\":\"Continue Watching\",\"card_style\":\"landscape\",\"items\":[" ++ FILM ++ "]}]}";
const ARRIVAL =
    \\{"action":"radar","ok":true,"media_id":"movie:7","mode":"copy","items":[
    \\{"media_id":"movie:7","mode":"copy","season":null,"state":"ready","confidence":"confirmed","summary":"Ready on this TV","newly_ready":true}]}
;
const SHOW =
    \\{"item":{"id":"series:4","kind":"series","title":"Night","overview":""},
    \\"seasons":[{"season_number":2,"name":"Season 2","episode_count":1}],"active_season":2,
    \\"episodes":[{"season":2,"episode":1,"title":"One","overview":"","air_date":"2023-09-30"}]}
;

fn openShow(app: *App) !void {
    app.openSeries(&.{
        .id = @constCast("series:4"),
        .title = @constCast("Night"),
        .kind = .series,
        .overview = &.{},
    }, .browse);
    try app.setSeriesJson(SHOW);
}

fn expectCommand(app: *App, expected: ?[]const u8) !void {
    var seen = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"select_profile\"") == null and
            std.mem.find(u8, cmd, "\"set_radar\"") == null) continue;
        try t.expect(!seen and expected != null);
        try t.expectEqualStrings(expected.?, cmd);
        seen = true;
    }
    try t.expectEqual(expected != null, seen);
}

test "profile switch is opt-in, preserves the target by ID, and confirms stopping with Cancel first" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try t.expectEqual(app.drawerSections().len, app.drawerCount());
    try app.setHistoryActionJson(EVERYONE);
    try t.expect(!app.household.open());
    app.openDrawer();
    for (0..app.drawerSections().len) |_| app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(.household, app.focus_zone);
    try t.expect(app.household.row(0).selected);
    try t.expect(!pointer.handle(&app, .click, .drawer, 0));
    app.onDpad(.down);
    try t.expectEqual(.bottle, app.household.row(1).color.?);
    try app.setHistoryActionJson(REORDERED);
    try t.expectEqualStrings("Alexis", app.household.row(app.household.index).label);
    app.setWrestlingEnabled(true, false);
    app.onDpad(.select);
    app.onDpad(.select);
    try t.expect(!pointer.handle(&app, .click, .household, 2));
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"person:1","expected_profile_id":"household","stop_playback":false}
    );
    try app.setHistoryActionJson(BUSY);
    try t.expectEqualStrings("Cancel", app.household.row(app.household.index).label);
    app.onDpad(.select);
    try t.expectEqual(.drawer, app.focus_zone);
    try t.expectEqual(app.drawerSections().len, app.drawer_idx);
    try expectCommand(&app, null);
    app.onDpad(.select);
    try t.expect(pointer.handle(&app, .click, .household, 0));
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"person:1","expected_profile_id":"household","stop_playback":false}
    );
    try app.setHistoryActionJson(BUSY);
    try app.setHistoryActionJson(EVERYONE);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"person:1","expected_profile_id":"household","stop_playback":true}
    );
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"person:1","profiles":[{"id":"person:1","name":"Alex"}]}
    );
    try t.expectEqualStrings("Alex", app.household.activeName());
    try t.expect(!app.household.canMonitor()); // Unrecognized viewer namespace.
    try t.expect(!app.household.open() and !app.drawer.open and app.home == null);
    try t.expectEqual(.top_tabs, app.focus_zone);
}

test "player confirmation tracks the chosen viewer across roster changes and expires with playback" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try app.setHomeJson(HOME);
    app.setPlaybackState(true, false, 40, 1600, "Night", "HD");
    app.onDpad(.down);
    for (0..4) |_| app.onDpad(.right);
    app.onDpad(.select);
    app.onDpad(.select); // Same viewer.
    try t.expect(!app.household.open() and app.playback.active);
    app.onDpad(.select);
    app.onDpad(.down);
    app.onDpad(.select);
    try app.setHistoryActionJson(REORDERED);
    app.onDpad(.down);
    app.onDpadRepeat(.select, true);
    try expectCommand(&app, null);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"person:1","expected_profile_id":"household","stop_playback":true}
    );
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":false}
    );
    try t.expect(app.household.failed and app.playback.active);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try t.expect(!app.household.open());
    try t.expectEqual(.content_grid, app.focus_zone);
    try expectCommand(&app, null);
}

test "a temporary viewer is row nineteen, can reach every saved profile and gets no Radar before import" {
    var app = App.init(t.allocator);
    defer app.deinit();
    var roster: std.Io.Writer.Allocating = .init(t.allocator);
    defer roster.deinit();
    const w = &roster.writer;
    try w.writeAll(
        \\{"action":"profiles","ok":true,"active_id":"viewer:pat smith","profiles":[{"id":"household","name":"Everyone"},
    );
    for (1..17) |i| try w.print("{{\"id\":\"profile:{d}\",\"name\":\"P{d}\"}},", .{ i, i });
    try w.writeAll(
        \\{"id":"guest","name":"Guest"},{"id":"viewer:pat smith","name":"Pat Smith"}]}
    );
    try app.setHistoryActionJson(roster.written());
    try app.setHistoryActionJson(ARRIVAL);
    try t.expect(!app.household.canMonitor() and !app.household.guest());
    try t.expect(app.household.radarFor("movie:7") == null);
    try app.setHomeJson(
        \\{"rails":[{"id":"newly_ready_movies","section":"movies","title":"Newly Ready","card_style":"poster",
        \\"items":[{"id":"movie:7","kind":"movie","title":"Night","overview":""}]}]}
    );
    try t.expectEqual(6, app.topTabCount());
    app.openDrawer();
    try t.expect(pointer.handle(&app, .click, .drawer, app.drawerSections().len));
    try t.expectEqual(19, app.household.count());
    try t.expectEqual(18, app.household.index);
    try t.expect(app.household.row(18).selected);
    try t.expectEqualStrings("Pat Smith", app.household.row(18).label);
    try t.expectEqualStrings("Guest", app.household.row(17).label);
    try t.expectEqual(13, app.household.windowStart());
    for (0..18) |_| app.onDpad(.up);
    try t.expectEqual(0, app.household.index);
    for (0..16) |_| app.onDpad(.down);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"profile:16","expected_profile_id":"viewer:pat smith","stop_playback":false}
    );
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"profile:16","profiles":[{"id":"profile:16","name":"Pat Smith"}]}
    );
    try t.expect(app.household.canMonitor());
}

test "malformed audiences never silently fall through to Everyone or a truncated ID" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(GUEST);
    try t.expectError(error.InvalidHouseholdValue, app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"unknown","profiles":[{"id":"household","name":"Everyone"}]}
    ));
    try t.expectError(error.InvalidHouseholdValue, app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"guest","profiles":[{"id":"guest","name":"1"},{"id":"guest","name":"2"}]}
    ));
    const too_long: [129]u8 = @splat('a');
    try t.expectError(error.InvalidHouseholdValue, app.setHistoryActionJson(
        "{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"" ++ too_long ++ "\",\"profiles\":[]}",
    ));
    try t.expect(app.household.guest());
}

test "a pointer hover leaves the visible profile rows stationary, and scrolling reaches the final profile" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
        \\{"id":"household","name":"Everyone"},{"id":"a","name":"A"},{"id":"b","name":"B"},
        \\{"id":"c","name":"C"},{"id":"d","name":"D"},{"id":"e","name":"E"},{"id":"guest","name":"Guest night"}]}
    );
    app.openDrawer();
    try t.expect(pointer.handle(&app, .click, .drawer, app.drawerSections().len));
    try t.expect(pointer.handle(&app, .hover, .household, 5));
    try t.expectEqual(0, app.household.windowStart());
    try t.expect(!pointer.handle(&app, .click, .household, 6));
    app.onDpad(.down);
    try t.expectEqual(1, app.household.windowStart());
    try t.expect(!pointer.handle(&app, .hover, .household, 0));
    try t.expect(pointer.handle(&app, .click, .household, 6));
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"guest","expected_profile_id":"household","stop_playback":false}
    );
}

test "a remote switch discards the old viewer's cache, pending actions and playback labels, keeping device settings" {
    var app = App.init(t.allocator);
    defer app.deinit();
    app.setReducedMotion(true);
    try app.setHistoryActionJson(EVERYONE);
    try app.setHomeJson(HOME);
    app.setTopTabIndex(5);
    try app.setFeedJson(
        \\{"feed":"history_movies","title":"History","section":"movies","page":1,"has_more":true,"items":[
        \\{"id":"movie:8","kind":"movie","title":"Private title","overview":""}]}
    , false);
    try t.expectEqual(1, app.feed.?.items.len);
    app.setTopTabIndex(0);
    try app.setHistoryActionJson(ARRIVAL);
    app.openDetail(app.focusedItem().?);
    try app.setHistoryActionJson(REORDERED);
    try t.expect(app.detail_item.?.saved);
    try t.expect(app.household.radarFor("movie:7") != null);
    app.setPlaybackState(true, true, 400, 1600, "The Night", "HD");
    try app.setHistoryActionJson(GUEST);
    try t.expect(app.home == null and app.detail_item == null and app.feed == null);
    try t.expectEqual(0, app.feed_ids.count());
    try t.expect(!app.initial_home_loaded and !app.playback.active and app.reduced_motion);
    try t.expectEqualStrings("", app.playback.title());
    try t.expectEqualStrings("", app.currBackdropKey());
    try t.expectEqualStrings("", app.prevBackdropKey());
    try t.expect(app.household.radarFor("movie:7") == null);
    try expectCommand(&app, null);
    app.setPlaybackState(true, false, 0, 600, "New viewer", "HD");
    try t.expect(app.playback.active);
    try t.expectEqualStrings("New viewer", app.playback.title());
    try expectCommand(&app, null);
    app.setPlaybackState(false, false, 0, 0, "", "");
    // Even if a stale Radar reply reaches a guest, controls for writes stay hidden.
    try app.setHomeJson(HOME);
    app.openDetail(app.focusedItem().?);
    try app.setHistoryActionJson(ARRIVAL);
    try t.expect(!app.detail_item.?.saved);
    var actions: types.DetailActions = undefined;
    for (app.detailActions(&actions)) |a| switch (a) {
        .toggle_saved, .mark_watched, .remove_history, .radar => return error.GuestWrite,
        else => {},
    };
    app.closeDetail();
    try openShow(&app);
    app.onDpad(.up);
    app.onDpad(.right);
    try t.expectEqual(.row, app.series_ep_focus);
    for (65533..65536) |i| try t.expect(!pointer.handle(&app, .click, .series_episodes, i));
}

test "movie Radar is separate from Save, auto-saves on success and keeps Saved on dismissal and stop" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try app.setHomeJson(HOME);
    app.openDetail(app.focusedItem().?);
    var buf: types.DetailActions = undefined;
    const actions = app.detailActions(&buf);
    try t.expectEqual(8, actions.len);
    try t.expectEqual(.toggle_saved, actions[5]);
    try t.expectEqual(.radar, actions[6]);
    try t.expect(pointer.handle(&app, .hover, .detail_actions, 5));
    app.onDpad(.down);
    try t.expectEqual(6, app.detail_action_idx);
    app.onDpad(.select);
    try t.expectEqual(1, app.household.count());
    try t.expectEqualStrings("Watch for a copy", app.household.row(0).label);
    try t.expect(!app.detail_item.?.saved);
    app.onDpad(.select);
    app.onDpadRepeat(.select, true);
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"movie:7","kind":"movie","title":"The \"Night\"","work_id":77,"mode":"copy"}
    );
    try t.expect(app.hasLowRateDeadlines());
    for (0..13) |_| app.update(1);
    try t.expect(app.household.failed and !app.household.pending and !app.detail_item.?.saved);
    app.onDpad(.select);
    try app.setHistoryActionJson(ARRIVAL);
    try t.expectEqual(.detail_actions, app.focus_zone);
    try t.expect(app.detail_item.?.saved and app.focusedItem().?.saved);
    try t.expectEqualStrings("Ready on this TV", app.radarSummary(&app.detail_item.?).?);
    app.onDpad(.select);
    app.onDpad(.down);
    try t.expectEqualStrings("Dismiss arrival", app.household.row(app.household.index).label);
    app.onDpad(.select);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"movie:7","mode":"dismiss","items":[{"media_id":"movie:7","mode":"copy","summary":"Ready"}]}
    );
    app.onDpad(.select);
    app.onDpad(.down);
    try t.expectEqualStrings("Stop monitoring", app.household.row(app.household.index).label);
    app.onDpad(.select);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"movie:7","mode":"stop","items":[]}
    );
    try t.expect(!app.household.open() and app.detail_item.?.saved);
    try t.expect(app.radarSummary(&app.detail_item.?) == null);
    app.onDpad(.down);
    try t.expectEqual(7, app.detail_action_idx);
    app.onDpad(.up);
    try t.expectEqual(6, app.detail_action_idx);
}

test "series header targets the displayed season, reopens on the active choice and handles TV aliases" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try openShow(&app);
    app.onDpad(.up);
    try t.expectEqual(.mark_season, app.series_ep_focus);
    app.onDpad(.left);
    try t.expectEqual(.save_title, app.series_ep_focus);
    app.onDpad(.left);
    try t.expectEqual(.radar, app.series_ep_focus);
    app.onDpad(.select);
    try t.expectEqualStrings("Wait for full season", app.household.row(1).label);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"series:4","kind":"series","title":"Night","season":2,"mode":"season"}
    );
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"series:4","mode":"season","items":[
        \\{"media_id":"tv:4","mode":"season","season":2,"summary":"2 of 2 found","newly_ready":true}]}
    );
    try t.expect(app.series.item.?.saved);
    try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
    try t.expectEqual(1, app.household.index);
    try t.expect(app.household.row(1).selected);
    app.onDpad(.down);
    // A remote dismissal cannot move OK onto Stop monitoring.
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"series:4","mode":"season","season":2,"summary":"Ready"}]}
    );
    try t.expectEqual(1, app.household.index);
    app.onDpad(.back);
    try t.expectEqual(.series_episodes, app.focus_zone);
    try t.expectEqual(.radar, app.series_ep_focus);
    try app.setHistoryActionJson(
        \\{"action":"external_saved","ok":true,"media_id":"series:4","saved":false}
    );
    try t.expect(!app.series.item.?.saved and app.household.radarFor("series:4") == null);
}

test "an earlier season cannot close a pending Radar choice or hide its failure" {
    inline for (.{ "copy", "season" }, 0..) |mode, index| {
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setHistoryActionJson(EVERYONE);
        try openShow(&app);
        try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
        if (index == 1) app.onDpad(.down);
        app.onDpad(.select);
        try t.expect(app.household.pending);
        try app.setHistoryActionJson("{\"action\":\"radar\",\"ok\":true,\"media_id\":\"series:4\",\"mode\":\"" ++ mode ++
            "\",\"season\":1,\"items\":[{\"media_id\":\"series:4\",\"mode\":\"" ++ mode ++ "\",\"season\":1}]}");
        try t.expect(app.household.open() and app.household.pending);
        try t.expectEqual(1, app.household.radarFor("series:4").?.season.?);
        try app.setHistoryActionJson("{\"action\":\"radar\",\"ok\":false,\"media_id\":\"series:4\",\"mode\":\"" ++ mode ++
            "\",\"season\":2}");
        try t.expect(app.household.open() and app.household.failed and !app.household.pending);
    }
}

test "both Radar modes can move a regular show from one season to another" {
    inline for (.{ "copy", "season" }, 0..) |mode, index| {
        var app = App.init(t.allocator);
        defer app.deinit();
        try app.setHistoryActionJson(EVERYONE);
        try openShow(&app); // Season 2 on screen, Season 1 monitored.
        const before = "{\"action\":\"radar\",\"ok\":true,\"items\":[{\"media_id\":\"tv:4\",\"mode\":\"" ++ mode ++ "\",\"season\":1}]}";
        try app.setHistoryActionJson(before);
        try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
        try t.expect(!app.household.row(index).selected);
        if (index == 1) app.onDpad(.down);
        app.onDpad(.select);
        try expectCommand(&app,
            \\{"cmd":"set_radar","media_id":"series:4","kind":"series","title":"Night","season":2,"mode":"
        ++ mode ++ "\"}");
        try app.setHistoryActionJson("{\"action\":\"radar\",\"ok\":true,\"media_id\":\"series:4\",\"mode\":\"" ++ mode ++
            "\",\"items\":[{\"media_id\":\"tv:4\",\"mode\":\"" ++ mode ++ "\",\"season\":2}]}");
        app.onDpad(.select);
        try t.expect(app.household.row(index).selected);
        try t.expectEqual(index, app.household.index);
        app.onDpad(.select);
        try t.expect(!app.household.open());
        try expectCommand(&app, null);
    }
}

test "dismiss sends the matching arrival revision from a refresh or a mutation reply" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try openShow(&app);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[
        \\{"media_id":"movie:4","mode":"copy","revision":"another-title","newly_ready":true},
        \\{"media_id":"tv:4","mode":"copy","season":2,"revision":"CaFE0134-3fc6-4be5-a054-057ed7177Be0","newly_ready":true}]}
    );
    try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"series:4","kind":"series","title":"Night","revision":"CaFE0134-3fc6-4be5-a054-057ed7177Be0","mode":"dismiss"}
    );
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"series:4","mode":"dismiss","items":[
        \\{"media_id":"series:4","mode":"copy","season":2,"newly_ready":true,"revision":"next-arrival"}]}
    );
    app.onDpad(.select);
    try t.expect(pointer.handle(&app, .click, .household, 2));
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"series:4","kind":"series","title":"Night","revision":"next-arrival","mode":"dismiss"}
    );
    app.onDpad(.back);
    app.onDpad(.select);
    try t.expect(pointer.handle(&app, .click, .household, 3));
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"series:4","kind":"series","title":"Night","mode":"stop"}
    );
}

test "franchise Radar follows the selected cour or film for actions and status" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    app.openSeries(&.{
        .id = @constCast("al:101"),
        .title = @constCast("Night"),
        .kind = .anime,
        .overview = &.{},
    }, .browse);
    try app.setSeriesJson(
        \\{"item":{"id":"al:101","work_id":51,"kind":"anime","title":"Night"},"work_native":true,"active_season":2,
        \\"seasons":[{"season_number":1,"media_id":"al:101","work_id":51,"name":"Season 1"},
        \\{"season_number":2,"media_id":"al:102","work_id":52,"name":"Part 2","work_title":"Night Returns","entity_kind":"cour"},
        \\{"season_number":3,"media_id":"work:53","work_id":53,"name":"Film","work_title":"Night at Noon","entity_kind":"movie"},
        \\{"season_number":4,"media_id":"work:54","work_id":54,"name":"Recap","is_optional":true}],
        \\"episodes":[{"season":2,"episode":1,"title":"One"}]}
    );
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"al:101","mode":"copy","summary":"First part"}]}
    );
    try t.expect(app.radarSummary(&app.series.item.?) == null);
    try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"al:102","kind":"anime","title":"Night Returns","work_id":52,"season":1,"mode":"season"}
    );
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"al:102","mode":"season","items":[
        \\{"media_id":"al:102","mode":"season","season":1,"summary":"Second part","newly_ready":true}]}
    );
    try t.expectEqualStrings("Second part", app.radarSummary(&app.series.item.?).?);
    try t.expect(!app.household.open());
    try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
    try t.expect(app.household.row(1).selected);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"al:102","kind":"anime","title":"Night Returns","work_id":52,"mode":"dismiss"}
    );
    app.onDpad(.back);
    try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
    app.onDpad(.up);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"al:102","kind":"anime","title":"Night Returns","work_id":52,"season":1,"mode":"copy"}
    );
    app.onDpad(.back);
    try t.expect(pointer.handle(&app, .click, .series_seasons, 2));
    try t.expectEqualStrings("Radar", app.radarLabel(&app.series.item.?));
    try t.expect(pointer.handle(&app, .click, .series_episodes, 65533));
    try t.expectEqual(1, app.household.count());
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"set_radar","media_id":"work:53","kind":"movie","title":"Night at Noon","work_id":53,"mode":"copy"}
    );
    app.onDpad(.back);
    try t.expect(pointer.handle(&app, .click, .series_seasons, 3));
    try t.expect(!app.canMonitorSeries());
    try t.expect(!pointer.handle(&app, .click, .series_episodes, 65533));
}

test "Newly Ready no longer adds a Home tab; Saved exposes Radar with media sub-filters and auto-acknowledges on Detail" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    // Even if an older Brain sends a `newly_ready_*` rail, Home stays at the 6 standard tabs.
    try app.setHomeJson(
        \\{"rails":[{"id":"newly_ready_movies","title":"Newly Ready","section":"movies","card_style":"poster",
        \\"items":[{"id":"movie:1","kind":"movie","title":"Arrival","overview":""}]}]}
    );
    try t.expectEqual(6, app.topTabCount());
    try t.expectEqualStrings("Trending", app.topTabLabelAt(1));
    try t.expectEqualStrings("History", app.topTabLabelAt(5));

    // Load a newly_ready arrival: drawer dot lights up via `hasNewlyReady()`.
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[
        \\{"media_id":"movie:7","mode":"copy","state":"ready","confidence":"likely","summary":"Likely match available","newly_ready":true,"revision":"rev-7"},
        \\{"media_id":"movie:9","mode":"copy","state":"waiting","confidence":"none","summary":"Waiting for a copy","newly_ready":false,"revision":"rev-9"}]}
    );
    try t.expect(app.household.hasNewlyReady());

    // Open Saved: All · Movies · TV Shows · Anime · Radar (5 tabs without Wrestling).
    app.onDpad(.left); // drawer
    app.onDpad(.down); // TV Shows
    app.onDpad(.down); // Anime
    app.onDpad(.down); // Saved
    app.onDpad(.select);
    try t.expectEqual(.saved, app.section);
    try t.expectEqual(5, app.topTabCount());
    try t.expectEqualStrings("All", app.topTabLabelAt(0));
    try t.expectEqualStrings("Movies", app.topTabLabelAt(1));
    try t.expectEqualStrings("TV Shows", app.topTabLabelAt(2));
    try t.expectEqualStrings("Anime", app.topTabLabelAt(3));
    try t.expectEqualStrings("Radar", app.topTabLabelAt(4));
    try t.expect(!app.tabHasCategoryStrip(app.tab));

    // Move to Saved -> Movies and load a graduated movie.
    app.onDpad(.right);
    try t.expectEqual(@as(usize, 1), app.saved_tab_idx);
    try app.setFeedJson(
        \\{"feed":"saved_movies","title":"Saved Movies","section":"movies","page":1,"has_more":false,
        \\"items":[{"id":"movie:7","kind":"movie","title":"Seven","overview":"","saved":true}]}
    , false);
    while (app.popCommand()) |cmd| app.allocator.free(cmd);

    // Entering Detail silently dismisses the arrival, keeps Ready visible during the visit,
    // and refreshes Saved when backing out.
    app.onDpad(.down); // content_grid
    app.onDpad(.long_select); // openDetail
    try t.expectEqual(.detail, app.screen_mode);
    try t.expect(!app.household.hasNewlyReady());
    try t.expect(app.activeRadarStatus(&app.detail_item.?).?.newly_ready);
    var saw_dismiss = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"cmd\":\"set_radar\"") != null and
            std.mem.find(u8, cmd, "\"mode\":\"dismiss\"") != null and
            std.mem.find(u8, cmd, "\"revision\":\"rev-7\"") != null)
        {
            saw_dismiss = true;
        }
    }
    try t.expect(saw_dismiss);
    app.closeDetail();
    try t.expectEqual(.browse, app.screen_mode);
    try t.expect(app.acknowledged_arrival == null);
    var saw_refresh = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"feed\":\"saved_movies\"") != null) saw_refresh = true;
    }
    try t.expect(saw_refresh);

    // Move to Radar tab: secondary filter strip appears ONLY on Radar.
    app.setTopTabIndex(4);
    try t.expect(app.isSavedRadarTab());
    try t.expect(app.tabHasCategoryStrip(app.tab));
    try t.expectEqual(@as(usize, 4), app.categoryCount(app.tab));
    var key_buf: [64]u8 = undefined;
    try t.expectEqualStrings("radar_all", app.desiredFeedKey(&key_buf));
    app.focus_zone = .top_tabs;
    app.onDpad(.down);
    try t.expectEqual(.category_strip, app.focus_zone);
    app.onDpad(.right);
    try t.expectEqualStrings("radar_movies", app.desiredFeedKey(&key_buf));
    app.onDpad(.right);
    try t.expectEqualStrings("radar_tv", app.desiredFeedKey(&key_buf));
    app.onDpad(.right);
    try t.expectEqualStrings("radar_anime", app.desiredFeedKey(&key_buf));

    // Switching back to Movies hides the secondary strip again.
    app.setTopTabIndex(1);
    try t.expect(!app.isSavedRadarTab());
    try t.expect(!app.tabHasCategoryStrip(app.tab));
}

test "Saved Radar tab shifts cleanly when Wrestling is toggled and hides for Guest" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(.saved, app.section);
    try t.expectEqual(@as(usize, 5), app.topTabCount());
    try t.expectEqualStrings("Radar", app.topTabLabelAt(4));

    app.setWrestlingEnabled(true, false);
    try t.expectEqual(@as(usize, 6), app.topTabCount());
    try t.expectEqualStrings("Wrestling", app.topTabLabelAt(4));
    try t.expectEqualStrings("Radar", app.topTabLabelAt(5));

    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"guest","profiles":[{"id":"household","name":"Everyone"},{"id":"guest","name":"Guest"}]}
    );
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(.saved, app.section);
    try t.expectEqual(@as(usize, 5), app.topTabCount());
    try t.expect(app.savedRadarTabIndex() == null);
}

// ---------------------------------------------------------------------------
// PIN lock (Issue #39 phases 2-3)
// ---------------------------------------------------------------------------

const household = @import("household.zig");

const LOCKED_ROSTER =
    \\{"action":"profiles","ok":true,"active_id":"household","parental_pin_configured":true,"parental_pin_length":6,"profiles":[
    \\{"id":"household","name":"Everyone"},
    \\{"id":"person:2","name":"Dad","color":"rust","pin_required":true,"pin_length":4},
    \\{"id":"person:3","name":"Robin","color":"teal","is_kids":true,"restricted":true},
    \\{"id":"guest","name":"Guest night"}]}
;
const KIDS_ACTIVE =
    \\{"action":"profiles","ok":true,"active_id":"person:3","parental_pin_configured":true,"parental_pin_length":6,"active_restricted":true,"profiles":[
    \\{"id":"household","name":"Everyone"},
    \\{"id":"person:2","name":"Dad","color":"rust","pin_required":true,"pin_length":9},
    \\{"id":"person:3","name":"Robin","color":"teal","is_kids":true,"restricted":true},
    \\{"id":"guest","name":"Guest night"}]}
;

fn openPicker(app: *App) void {
    app.openDrawer();
    for (0..app.drawerSections().len) |_| app.onDpad(.down);
    app.onDpad(.select);
}

fn pinWiped(app: *const App) bool {
    return app.household.pin_len == 0 and std.mem.allEqual(u8, &app.household.pin, 0);
}

fn status(app: *const App) household.PinStatus {
    const S = struct {
        var buf: [96]u8 = undefined;
    };
    return app.household.pinStatus(&S.buf);
}

test "number keys decode to digit actions and stay inert outside the PIN keypad" {
    try t.expectEqual(types.DpadAction.digit_0, types.DpadAction.fromCode(12).?);
    try t.expectEqual(types.DpadAction.digit_9, types.DpadAction.fromCode(21).?);
    try t.expectEqual(@as(?types.DpadAction, null), types.DpadAction.fromCode(22));
    try t.expectEqual(@as(?u8, 7), types.DpadAction.digit_7.digit());
    try t.expectEqual(@as(?u8, null), types.DpadAction.select.digit());

    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(LOCKED_ROSTER);
    const zone = app.focus_zone;
    const idx = app.focused_item_idx;
    for (0..10) |d| app.onDpad(types.DpadAction.fromCode(@intCast(12 + d)).?);
    try t.expectEqual(zone, app.focus_zone);
    try t.expectEqual(idx, app.focused_item_idx);
    try expectCommand(&app, null);

    // The profile list ignores them too.
    openPicker(&app);
    const row = app.household.index;
    app.onDpad(.digit_2);
    try t.expectEqual(household.Menu.profiles, app.household.menu);
    try t.expectEqual(row, app.household.index);
    try expectCommand(&app, null);
}

test "profile rows mark kids and PIN-locked targets; the active row never asks for a PIN" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(LOCKED_ROSTER);
    openPicker(&app);
    const h = &app.household;
    try t.expect(!h.row(0).locked and h.row(0).selected); // Active Everyone.
    try t.expect(h.row(1).locked and !h.row(1).kids); // Dad has his own PIN.
    try t.expect(h.row(2).kids and !h.row(2).locked); // Entering a kids profile is free.
    try t.expect(!h.row(3).locked); // Everyone is not restricted, so the guardian PIN is not needed.
    try t.expectEqual(@as(?u8, 4), h.pinNeedFor(1));

    try app.setHistoryActionJson(KIDS_ACTIVE);
    try t.expect(h.activeRestricted());
    // Leaving a kids profile needs the guardian PIN; Dad's own PIN length is clamped.
    try t.expectEqual(@as(?u8, 6), h.pinNeedFor(0));
    try t.expectEqual(@as(?u8, 6), h.pinNeedFor(1));
    try t.expectEqual(@as(?u8, null), h.pinNeedFor(2));
    try t.expectEqual(@as(?u8, 6), h.pinNeedFor(3));

    // Without a guardian PIN on file, a kids profile can leave freely.
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"person:3","profiles":[
        \\{"id":"household","name":"Everyone"},{"id":"person:3","name":"Robin","is_kids":true}]}
    );
    try t.expect(h.activeRestricted() and !h.requiresPin(0));
}

test "PIN keypad takes number keys, Back edits, auto-submits, and wipes the digits" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(LOCKED_ROSTER);
    openPicker(&app);
    app.onDpad(.down);
    app.onDpad(.select);
    const h = &app.household;
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expectEqual(types.FocusZone.household, app.focus_zone);
    try t.expectEqual(@as(usize, household.PIN_HOME), h.index);
    try t.expectEqual(@as(u8, 4), h.pin_need);
    try expectCommand(&app, null); // No request until digits arrive.
    var title_buf: [64]u8 = undefined;
    try t.expectEqualStrings("Enter PIN for Dad", h.pinTitle(&title_buf));

    app.onDpad(.digit_1);
    app.onDpad(.digit_2);
    app.onDpad(.digit_9);
    try t.expectEqual(@as(u8, 3), h.pin_len);
    app.onDpad(.back); // Deletes, does not close.
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expectEqual(@as(u8, 2), h.pin_len);
    app.onDpadRepeat(.digit_3, true); // A held key never types twice.
    try t.expectEqual(@as(u8, 2), h.pin_len);
    app.onDpad(.digit_3);
    try expectCommand(&app, null);
    app.onDpad(.digit_4);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"person:2","expected_profile_id":"household","stop_playback":false,"pin":"1234"}
    );
    try t.expect(pinWiped(&app));
    try t.expect(h.pending);
    try t.expectEqual(@as(u8, 4), h.pinEntered()); // Dots stay full while checking.
    app.onDpad(.digit_5); // Ignored while the Brain checks.
    try t.expect(pinWiped(&app));

    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":false,"pin_error":"invalid","attempts_left":2}
    );
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expect(!h.pending and pinWiped(&app));
    try t.expectEqual(household.PinTone.err, status(&app).tone);
    try t.expectEqualStrings("That PIN didn’t match. 2 tries left.", status(&app).text);
    app.onDpad(.digit_8);
    try t.expectEqual(household.PinTone.hint, status(&app).tone); // Typing clears the error.

    // Grid navigation from 5: up 2, left 1, left holds, down to ⌫, then Cancel.
    app.onDpad(.back);
    app.onDpad(.up);
    try t.expectEqual(@as(usize, 1), h.index);
    app.onDpad(.left);
    app.onDpad(.left);
    try t.expectEqual(@as(usize, 0), h.index);
    for (0..3) |_| app.onDpad(.down);
    try t.expectEqual(@as(usize, household.PIN_DELETE), h.index);
    app.onDpad(.down);
    try t.expectEqual(@as(usize, household.PIN_CANCEL), h.index);
    app.onDpad(.left);
    app.onDpad(.down);
    try t.expectEqual(@as(usize, household.PIN_CANCEL), h.index);
    app.onDpad(.up);
    try t.expectEqual(@as(usize, household.PIN_ZERO), h.index);
    app.onDpad(.select);
    try t.expectEqual(@as(u8, 1), h.pin_len);
    app.onDpad(.left);
    app.onDpad(.select); // ⌫
    try t.expectEqual(@as(u8, 0), h.pin_len);
    app.onDpad(.right);
    app.onDpad(.right);
    try t.expectEqual(@as(usize, household.PIN_SUBMIT), h.index);
    try t.expect(!h.pinKeyEnabled(household.PIN_SUBMIT));
    app.onDpad(.select); // ✓ needs every digit.
    try expectCommand(&app, null);

    // Cancel wipes partial input and returns to the drawer.
    app.onDpad(.digit_6);
    app.onDpad(.digit_6);
    app.onDpad(.down);
    app.onDpad(.select);
    try t.expect(!h.open() and pinWiped(&app));
    try t.expectEqual(types.FocusZone.drawer, app.focus_zone);
    try expectCommand(&app, null);
}

test "a lockout dims the keypad to Cancel and counts down on the wall clock" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(LOCKED_ROSTER);
    openPicker(&app);
    app.onDpad(.down);
    app.onDpad(.select);
    for ([_]types.DpadAction{ .digit_4, .digit_4, .digit_4, .digit_4 }) |d| app.onDpad(d);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"person:2","expected_profile_id":"household","stop_playback":false,"pin":"4444"}
    );
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":false,"pin_error":"locked","retry_after":65,"attempts_left":0}
    );
    const h = &app.household;
    try t.expect(h.locked() and pinWiped(&app));
    try t.expectEqual(@as(usize, household.PIN_CANCEL), h.index);
    try t.expectEqual(household.PinTone.warn, status(&app).tone);
    try t.expectEqualStrings("Too many tries. Try again in 1:05", status(&app).text);
    try t.expect(app.hasLowRateDeadlines());
    for (0..household.PIN_CANCEL) |i| try t.expect(!h.pinKeyEnabled(i));
    app.onDpad(.digit_1);
    app.onDpad(.up);
    try t.expect(pinWiped(&app));
    try t.expectEqual(@as(usize, household.PIN_CANCEL), h.index);
    try t.expect(!pointer.handle(&app, .hover, .household, 4));
    try t.expect(pointer.handle(&app, .hover, .household, household.PIN_CANCEL));

    app.update(1.0);
    try t.expectEqualStrings("Too many tries. Try again in 1:04", status(&app).text);
    for (0..70) |_| app.update(1.0);
    try t.expect(!h.locked());
    try t.expectEqual(household.PinTone.hint, status(&app).tone);
    app.onDpad(.up);
    try t.expectEqual(@as(usize, household.PIN_ZERO), h.index);
    app.onDpad(.digit_1);
    try t.expectEqual(@as(u8, 1), h.pin_len);
    app.onDpad(.back);
    app.onDpad(.back); // Empty: Back closes.
    try t.expect(!h.open() and h.cooldown == 0);
}

test "Stop and switch keeps its intent through the guardian PIN, and the pointer reaches every key" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(KIDS_ACTIVE);
    try app.setHomeJson(HOME);
    app.setPlaybackState(true, false, 40, 1600, "Night", "HD");
    app.onDpad(.down);
    for (0..4) |_| app.onDpad(.right);
    app.onDpad(.select);
    const h = &app.household;
    try t.expectEqual(household.Menu.profiles, h.menu);
    try t.expect(pointer.handle(&app, .click, .household, 0)); // Everyone.
    try t.expectEqual(household.Menu.confirm, h.menu);
    try expectCommand(&app, null);
    try t.expect(pointer.handle(&app, .click, .household, 1)); // Stop and switch.
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expect(h.pin_stop);
    try t.expectEqual(@as(u8, 6), h.pin_need);
    try t.expect(!pointer.handle(&app, .hover, .household, household.PIN_KEYS));
    for ([_]usize{ 0, 1, 2, 3, 4 }) |i| try t.expect(pointer.handle(&app, .click, .household, i));
    try t.expectEqual(@as(u8, 5), h.pin_len);
    try t.expect(pointer.handle(&app, .click, .household, household.PIN_ZERO));
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"household","expected_profile_id":"person:3","stop_playback":true,"pin":"123450"}
    );
    try t.expect(pinWiped(&app) and app.playback.active);
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[{"id":"household","name":"Everyone"}]}
    );
    try t.expect(!h.open() and !app.playback.active and pinWiped(&app));
}

test "a PIN-required reply opens the keypad for the pending target with the Brain's length" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(EVERYONE);
    openPicker(&app);
    app.onDpad(.down);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"person:1","expected_profile_id":"household","stop_playback":false}
    );
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":false,"pin_error":"required","pin_length":5}
    );
    const h = &app.household;
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expectEqual(@as(u8, 5), h.pin_need);
    try t.expect(!h.pin_stop and h.pin_error == null);
    // A roster refresh keeps the keypad while the target still exists...
    try app.setHistoryActionJson(EVERYONE);
    try t.expectEqual(household.Menu.pin, h.menu);
    app.onDpad(.digit_7);
    // ...and closes it, wiping digits, once the target is gone.
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[{"id":"household","name":"Everyone"}]}
    );
    try t.expect(!h.open() and pinWiped(&app));
    // Unknown codes degrade to an ordinary failure.
    openPicker(&app);
    try t.expectEqual(household.Menu.profiles, h.menu);
    var payload = try @import("json_parse.zig").parseHistoryAction(t.allocator,
        \\{"action":"profiles","ok":false,"pin_error":"a_future_reason_code","retry_after":9}
    );
    defer payload.deinit(t.allocator);
    try t.expectEqual(@as(?household.PinError, null), payload.household.pin_error);
    try t.expectEqual(@as(?u32, 9), payload.household.retry_after);
}

test "✓ submits only a full-length PIN, and the keypad follows a changed PIN length" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(KIDS_ACTIVE);
    openPicker(&app);
    const h = &app.household;
    try t.expectEqual(household.Menu.profiles, h.menu);
    try t.expect(pointer.handle(&app, .click, .household, 0)); // Everyone, behind the six-digit guardian PIN.
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expectEqual(@as(u8, 6), h.pin_need);
    for ([_]types.DpadAction{ .digit_1, .digit_2, .digit_3, .digit_4 }) |d| app.onDpad(d);
    // Four of six digits: ✓ stays disabled, so a short PIN never spends an attempt.
    try t.expect(!h.pinKeyEnabled(household.PIN_SUBMIT));
    h.index = household.PIN_SUBMIT;
    app.onDpad(.select);
    try expectCommand(&app, null);
    try t.expectEqual(@as(u8, 4), h.pin_len);
    try t.expect(!h.pending);

    // A roster refresh that changes the guardian PIN length wipes the partial PIN.
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"person:3","parental_pin_configured":true,"parental_pin_length":4,"active_restricted":true,"profiles":[
        \\{"id":"household","name":"Everyone"},{"id":"person:3","name":"Robin","is_kids":true,"restricted":true}]}
    );
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expectEqual(@as(u8, 4), h.pin_need);
    try t.expect(pinWiped(&app));
    // An unchanged length keeps typed digits.
    app.onDpad(.digit_5);
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"person:3","parental_pin_configured":true,"parental_pin_length":4,"active_restricted":true,"profiles":[
        \\{"id":"household","name":"Everyone"},{"id":"person:3","name":"Robin","is_kids":true,"restricted":true}]}
    );
    try t.expectEqual(@as(u8, 1), h.pin_len);
    for ([_]types.DpadAction{ .digit_6, .digit_7, .digit_8 }) |d| app.onDpad(d);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"household","expected_profile_id":"person:3","stop_playback":false,"pin":"5678"}
    );

    // The Brain's PIN_INVALID length wins and resizes the keypad.
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":false,"pin_error":"invalid","attempts_left":2,"pin_length":6}
    );
    try t.expectEqual(household.Menu.pin, h.menu);
    try t.expectEqual(@as(u8, 6), h.pin_need);
    try t.expect(pinWiped(&app) and !h.pending);
    try t.expectEqual(household.PinError.invalid, h.pin_error.?);
    for ([_]types.DpadAction{ .digit_1, .digit_2, .digit_3, .digit_4, .digit_5 }) |d| app.onDpad(d);
    try expectCommand(&app, null);
    app.onDpad(.digit_6);
    try expectCommand(&app,
        \\{"cmd":"select_profile","profile_id":"household","expected_profile_id":"person:3","stop_playback":false,"pin":"123456"}
    );
    // So does PIN_REQUIRED's.
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":false,"pin_error":"required","pin_length":5}
    );
    try t.expectEqual(@as(u8, 5), h.pin_need);
    try t.expect(pinWiped(&app) and h.pin_error == null);
}

test "holding a numeric key never repeats a PIN digit" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(KIDS_ACTIVE);
    openPicker(&app);
    const h = &app.household;
    try t.expect(pointer.handle(&app, .click, .household, 0));
    try t.expectEqual(household.Menu.pin, h.menu);
    app.onDpadRepeat(.digit_5, false);
    app.onDpadRepeat(.digit_5, true);
    app.onDpadRepeat(.digit_5, true);
    try t.expectEqual(@as(u8, 1), h.pin_len);
    app.onDpadRepeat(.digit_9, true);
    try t.expectEqual(@as(u8, 1), h.pin_len);
    app.onDpadRepeat(.digit_9, false);
    try t.expectEqual(@as(u8, 2), h.pin_len);
}

test "Radar shows household coverage and treats an already available copy as saved" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"coverage":{"tier":"remind","summary":"Release reminders only · Your sources check on play"},"items":[]}
    );
    app.openDetail(app.focusedItem().?);
    try t.expect(pointer.handle(&app, .click, .detail_actions, 6));
    try t.expectEqualStrings("remind", app.household.coverage_tier.get());
    try t.expectEqualStrings("Release reminders only · Your sources check on play", app.household.subtitle());
    app.onDpad(.select);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"movie:7","mode":"copy","outcome":"already_available","items":[]}
    );
    try t.expectEqual(.detail_actions, app.focus_zone);
    try t.expect(!app.household.open() and app.detail_item.?.saved and app.focusedItem().?.saved);
    try t.expect(app.radarSummary(&app.detail_item.?) == null);
    try t.expectEqualStrings("Already available · Saved", app.household.savedToast().?);
    for (0..4) |_| app.update(1);
    try t.expect(app.household.savedToast() == null);
}

test "found badges precede counts, support dismissal and retain durable arrival" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"movie:7","mode":"copy","newly_found":true,"arrived":true,"revision":"r7"},{"media_id":"movie:8","mode":"copy"}]}
    );
    const h = &app.household;
    var buf: [48]u8 = undefined;
    const row = &h.items[0];
    try t.expectEqualStrings("Source found", row.badgeLabel(&buf));
    try t.expect(!h.items[1].arrived and !h.items[1].newly_found);
    h.openRadar("movie:7", false, null, .detail_actions);
    try t.expectEqualStrings("Dismiss arrival", h.row(1).label);
    h.markDismissed("movie:7");
    h.syncModes();
    try t.expectEqualStrings("Stop monitoring", h.row(1).label);
    try t.expect(row.arrived and !h.hasNewlyReady());
}

test "silent and manual dismiss of Source found send milestone found" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try app.setHomeJson(HOME);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"movie:7","mode":"copy","newly_found":true,"arrived":true,"revision":"rev-f7"}]}
    );
    app.openDetail(app.focusedItem().?);
    var saw_found = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"cmd\":\"set_radar\"") != null and
            std.mem.find(u8, cmd, "\"mode\":\"dismiss\"") != null and
            std.mem.find(u8, cmd, "\"revision\":\"rev-f7\"") != null and
            std.mem.find(u8, cmd, "\"milestone\":\"found\"") != null)
        {
            saw_found = true;
        }
    }
    try t.expect(saw_found);
}

test "Radar keeps ongoing, discovery and monitored shows, hides ended Library shows and local-only ids" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    var page = try @import("json_parse.zig").parseFeedPage(t.allocator,
        \\{"feed":"library:tv","items":[
        \\{"id":"series:4","kind":"series","title":"Night","status":null,"run":{"episodes":12}},
        \\{"id":"series:5","kind":"series","watched":true,"status":"Returning Series"},
        \\{"id":"anime:6","kind":"anime","status":"","airing":{"status":"finished"}},
        \\{"id":"series:7","kind":"series","status":"Canceled"},
        \\{"id":"local:file","kind":"series"},
        \\{"id":"series:lshow_0123456789abcdef","kind":"series"}]}
    );
    defer page.deinit(t.allocator);
    var actions: types.DetailActions = undefined;
    for (page.items, 0..) |*card, i| {
        app.openDetail(card);
        const shown = std.mem.findScalar(types.DetailAction, app.detailActions(&actions), .radar) != null;
        try t.expectEqual(i == 1, shown);
        app.closeDetail();
    }
    var discovery = page.items[0];
    discovery.owned = false;
    app.openDetail(&discovery);
    try t.expect(std.mem.findScalar(types.DetailAction, app.detailActions(&actions), .radar) != null);
    app.closeDetail();
    app.openSeries(&page.items[0], .browse);
    try app.setSeriesJson(SHOW);
    try t.expect(!app.canMonitorSeries());
    try t.expect(!pointer.handle(&app, .click, .series_episodes, 65533));
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"series:4","mode":"season","season":2,"summary":"Ready"}]}
    );
    try t.expect(app.canMonitorSeries());
    try t.expect(pointer.handle(&app, .hover, .series_episodes, 65533));
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[]}
    );
    try t.expectEqual(.save_title, app.series_ep_focus);
}

test "Radar reads explicit ownership and completion on cards and series, including false corrections" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    var page = try @import("json_parse.zig").parseFeedPage(t.allocator,
        \\{"feed":"search","items":[{"id":"series:4","kind":"series","ended":true,"owned":true}]}
    );
    defer page.deinit(t.allocator);
    app.openSeries(&page.items[0], .browse);
    try app.setSeriesJson(SHOW);
    try t.expect(!app.canMonitorSeries());
    try app.setSeriesJson(
        \\{"status":null,"item":{"id":"series:4","kind":"series","status":""},"active_season":2}
    );
    try t.expect(!app.canMonitorSeries());
    try app.setSeriesJson(
        \\{"ended":false,"owned":true,"item":{"id":"series:4","kind":"series"},"active_season":2}
    );
    try t.expect(app.canMonitorSeries());
    try app.setSeriesJson(
        \\{"item":{"id":"series:4","kind":"series","ended":true,"owned":true},"active_season":2}
    );
    try t.expect(!app.canMonitorSeries());
    try app.setSeriesJson(
        \\{"item":{"id":"series:4","kind":"series"},"owned":false,"ended":true,"active_season":2}
    );
    try t.expect(app.canMonitorSeries());
}
