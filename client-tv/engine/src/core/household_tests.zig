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

test "Newly Ready is a section-local Home tab and disappears after the last arrival" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try app.setHomeJson(
        \\{"rails":[{"id":"newly_ready_movies","title":"Newly Ready","section":"movies","card_style":"poster",
        \\"items":[{"id":"movie:1","kind":"movie","title":"Arrival","overview":""}]}]}
    );
    try t.expectEqual(7, app.topTabCount());
    try t.expectEqualStrings("Newly Ready", app.topTabLabelAt(1));
    try t.expectEqualStrings("History", app.topTabLabelAt(6));
    try t.expect(app.activeRail() == null);
    app.onDpad(.right);
    try t.expectEqual(.newly_ready, app.tab);
    try t.expectEqualStrings("movie:1", app.gridItem(0).?.id);
    try t.expect(!app.feed_loading and !app.isLandscapeMode());
    app.onDpad(.right);
    try t.expectEqual(.trending, app.tab);
    try t.expect(app.activeRail() == null);
    app.onDpad(.left);
    try app.setHomeJson(HOME);
    try t.expectEqual(6, app.topTabCount());
    try t.expectEqual(.continue_watching, app.tab);
    try t.expectEqualStrings("movie:7", app.gridItem(0).?.id);
}

test "a Radar refresh keeps the same arrival focused, then dismissal or unsave removes the last card immediately" {
    const arrival_home =
        \\{"rails":[{"id":"newly_ready_movies","title":"Newly Ready","section":"movies","card_style":"poster","items":[
        \\{"id":"movie:7","kind":"movie","title":"Seven","overview":"","saved":true},
        \\{"id":"movie:8","kind":"movie","title":"Eight","overview":"","saved":true}]}]}
    ;
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(EVERYONE);
    try app.setHomeJson(arrival_home);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"movie:7","mode":"copy","newly_ready":true},
        \\{"media_id":"movie:8","mode":"copy","newly_ready":true}]}
    );
    app.onDpad(.right);
    app.onDpad(.down);
    app.onDpad(.right);
    try t.expectEqualStrings("movie:8", app.focusedItem().?.id);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"movie:8","mode":"copy","newly_ready":true}]}
    );
    try t.expectEqual(1, app.gridCount());
    try t.expectEqual(0, app.focused_item_idx);
    try t.expectEqualStrings("movie:8", app.focusedItem().?.id);
    app.openDetail(app.focusedItem().?);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":false,"media_id":"movie:8","mode":"dismiss"}
    );
    try t.expectEqual(.newly_ready, app.tab);
    // The mutation may acknowledge an earlier revision while the returned list
    // already reports a different arrival for the same title.
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"movie:8","mode":"dismiss","items":[
        \\{"media_id":"movie:8","mode":"copy","newly_ready":true,"revision":"replacement"}]}
    );
    try t.expectEqual(.newly_ready, app.tab);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"movie:8","mode":"dismiss","items":[{"media_id":"movie:8","mode":"copy"}]}
    );
    try t.expect(app.detail_item.?.saved);
    app.closeDetail();
    try t.expectEqual(.continue_watching, app.tab);
    try t.expectEqual(.top_tabs, app.focus_zone);
    try t.expectEqual(6, app.topTabCount());

    try app.setHomeJson(arrival_home);
    app.onDpad(.right);
    try app.setHistoryActionJson(
        \\{"action":"external_saved","ok":true,"media_id":"movie:7","saved":false}
    );
    try t.expectEqualStrings("movie:8", app.gridItem(0).?.id);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"media_id":"movie:8","mode":"stop","items":[]}
    );
    try t.expectEqual(.continue_watching, app.tab);
}
