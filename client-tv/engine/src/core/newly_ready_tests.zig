const std = @import("std");
const t = std.testing;
const App = @import("state.zig").AppState;
const types = @import("types.zig");

const first =
    \\{"item":{"id":"series:7","kind":"series","title":"Night","progress":{"season":1,"episode":2,"percent":45}},
    \\ "seasons":[{"season_number":1},{"season_number":2}],"active_season":1,
    \\ "episodes":[{"season":1,"episode":1},{"season":1,"episode":2,"progress":{"percent":45}},{"season":1,"episode":3}],
    \\ "next_up":{"season":1,"episode":2,"is_resume":true}}
;
const second =
    \\{"media_id":"series:7","tmdb_id":7,"season":2,
    \\ "episodes":[{"season":2,"episode":1,"progress":{"percent":25}},{"season":2,"episode":3},{"season":2,"episode":4}]}
;
const ready =
    \\{"feed":"saved_tv","title":"Saved TV Shows","section":"tv","page":1,"has_more":false,"items":[{"id":"series:7","kind":"series","title":"Night","saved":true,
;
const episode = ready ++
    \\"up_next":{"season":1,"episode":3},"progress":{"season":1,"episode":2,"position_secs":950,"percent":100,"watched":true}}]}
;
const season = ready ++
    \\"up_next":{"season":2,"episode":3},"progress":{"season":1,"episode":3,"position_secs":450,"percent":25}}]}
;
const bookmark = ready ++
    \\"up_next":{"season":2,"episode":3},"progress":{"season":2,"episode":3,"position_secs":450,"percent":25}}]}
;
const play_third =
    \\{"cmd":"play_media","media_id":"series:7","season":1,"episode":3,"start_from_beginning":true}
;
const play_second =
    \\{"cmd":"play_media","media_id":"series:7","season":2,"episode":3,"start_from_beginning":true}
;
const load_show =
    \\{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}
;
const load_second =
    \\{"cmd":"load_season","tmdb_id":7,"season":2}
;

fn press(app: *App, keys: []const types.DpadAction) void {
    for (keys) |key| app.onDpad(key);
}

fn enter(app: *App, feed: []const u8, section: types.Section, radar_id: []const u8) !void {
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[{"id":"household","name":"Everyone"}]}
    );
    var rbuf: [256]u8 = undefined;
    const radar_json = try std.fmt.bufPrint(&rbuf, "{{\"action\":\"radar\",\"ok\":true,\"items\":[{{\"media_id\":\"{s}\",\"mode\":\"copy\",\"newly_ready\":true}}]}}", .{radar_id});
    try app.setHistoryActionJson(radar_json);
    // Navigate drawer to Saved, from whichever section Home landed on, and pick the matching media tab.
    press(app, &.{ .left, .up, .up, .up, .down, .down, .down, .select });
    const tab_idx: usize = switch (section) {
        .movies => 1,
        .tv_shows => 2,
        .anime => 3,
        else => 0,
    };
    app.setTopTabIndex(tab_idx);
    try app.setFeedJson(feed, false);
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
    app.onDpad(.down);
    try t.expectEqual(.saved, app.section);
    try t.expectEqual(.content_grid, app.focus_zone);
}

fn expectCommand(app: *App, expected: ?[]const u8) !void {
    var seen = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"playback_overlay_state\"") != null or
            std.mem.find(u8, cmd, "\"caption_safe_rect\"") != null) continue;
        if (seen or expected == null or std.mem.find(u8, cmd, expected.?) == null) {
            std.debug.print("expected {?s}, got {s}\n", .{ expected, cmd });
            return error.UnexpectedCommand;
        }
        seen = true;
    }
    try t.expectEqual(expected != null, seen);
}

fn drainSavedRefresh(app: *App) void {
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
}

test "Newly Ready plays S1E3 from zero after E2 and Select overrides the usual Next Up" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, episode, .tv_shows, "series:7");
    app.onDpad(.play_pause);
    try expectCommand(&app, play_third);
    app.onDpad(.select);
    try expectCommand(&app, load_show);
    try app.setSeriesJson(first);
    try t.expectEqual(3, app.focusedEpisode().?.episode);
    app.onDpad(.select);
    try expectCommand(&app, play_third);
    // Explicit navigation wins, even if a subsequent refresh reorders rows.
    app.onDpad(.up);
    try app.setSeriesJson(
        \\{"media_id":"series:7","season":1,"episodes":[{"season":1,"episode":2},{"season":1,"episode":3}]}
    );
    try t.expectEqual(2, app.focusedEpisode().?.episode);
    try app.setSeriesJson(first);
    try t.expectEqual(2, app.focusedEpisode().?.episode);
    app.onDpad(.back);
    drainSavedRefresh(&app);
    try t.expectEqual(.content_grid, app.focus_zone);
    app.onDpad(.select);
    try expectCommand(&app, load_show);
    try app.setSeriesJson(first);
    try t.expectEqual(3, app.focusedEpisode().?.episode);
}

test "Newly Ready opens a different season, ignores stale replies and respects a manual season change" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, season, .tv_shows, "series:7");
    app.onDpad(.play_pause);
    try expectCommand(&app, play_second);
    app.onDpad(.select);
    try expectCommand(&app, load_show);
    try app.setSeriesJson(first);
    try expectCommand(&app, load_second);
    try t.expectEqual(1, app.season_idx);
    try t.expect(app.series.loading and app.focusedEpisode() == null);
    app.onDpad(.select);
    try app.setSeriesJson(first);
    try app.setSeriesJson(
        \\{"media_id":"series:7","season":1,"episodes":[{"season":1,"episode":3}]}
    );
    try expectCommand(&app, null);
    try t.expect(app.series.loading and app.focusedEpisode() == null);
    try app.setSeriesJson(second);
    try t.expectEqual(3, app.focusedEpisode().?.episode);
    app.onDpad(.select);
    try expectCommand(&app, play_second);
    app.onDpad(.down);
    try app.setSeriesJson(first);
    try app.setSeriesJson(second);
    try t.expectEqual(4, app.focusedEpisode().?.episode);
    press(&app, &.{ .left, .up });
    try app.setSeriesJson(
        \\{"item":{"id":"series:7","kind":"series"},"active_season":2,
        \\ "seasons":[{"season_number":0},{"season_number":1},{"season_number":2}],
        \\ "episodes":[{"season":2,"episode":3},{"season":2,"episode":4}]}
    );
    app.onDpad(.select);
    try expectCommand(&app, "{\"cmd\":\"load_season\",\"tmdb_id\":7,\"season\":1}");
    try app.setSeriesJson(first);
    try expectCommand(&app, null);
    try t.expectEqual(1, app.series.active_season);
    try t.expectEqual(2, app.focusedEpisode().?.episode);
    app.onDpad(.back);
    try app.setSeriesJson(second);
    try t.expect(app.series.item == null);
    try t.expectEqual(.browse, app.screen_mode);
}

test "Newly Ready Play resumes S2E2 even when Continue Watching holds S1E5 for the same title" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(
        \\{"rails":[{"id":"continue_tv","section":"tv","card_style":"landscape","items":[{"id":"series:7","kind":"series",
        \\"progress":{"season":1,"episode":5,"position_secs":780,"percent":50}}]}]}
    );
    try enter(&app,
        \\{"feed":"saved_tv","title":"Saved TV Shows","section":"tv","page":1,"has_more":false,"items":[{"id":"series:7","kind":"series","saved":true,"up_next":{"season":2,"episode":2},
        \\"progress":{"season":2,"episode":2,"position_secs":315,"percent":20}}]}
    , .tv_shows, "series:7");
    app.onDpad(.play_pause);
    try expectCommand(&app,
        \\{"cmd":"prepare_play","media_id":"series:7","season":2,"episode":2}
    );
    try t.expectEqual(315, app.resume_prompt.position_secs);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"play_media","media_id":"series:7","season":2,"episode":2,"resume_confirmed":true}
    );
}

test "Newly Ready keeps its own bookmark for Play, Prepare, Choose Source and Episodes after Saved refreshes" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, bookmark, .tv_shows, "series:7");
    const prepare =
        \\{"cmd":"prepare_play","media_id":"series:7","season":2,"episode":3}
    ;
    app.onDpad(.play_pause);
    try expectCommand(&app, prepare);
    try t.expectEqual(450, app.resume_prompt.position_secs);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"play_media","media_id":"series:7","season":2,"episode":3,"resume_confirmed":true}
    );
    app.onDpad(.back);
    try expectCommand(&app, "\"cancel_prepare_play\"");
    app.onDpad(.long_select);
    try expectCommand(&app, prepare);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"series:7","mode":"copy","newly_ready":true}]}
    );
    try app.setFeedJson(episode, false);
    app.onDpad(.select); // The detail sheet already offers Resume and From Beginning.
    try expectCommand(&app,
        \\{"cmd":"play_media","media_id":"series:7","season":2,"episode":3,"resume_confirmed":true}
    );
    press(&app, &.{ .down, .select });
    try expectCommand(&app, play_second);
    app.onDpad(.up);
    press(&app, &.{ .right, .select });
    try expectCommand(&app,
        \\{"cmd":"fetch_streams","media_id":"series:7","season":2,"episode":3,"request_id":1}
    );
    try app.setStreamsJson(
        \\{"request_id":1,"resolve_id":12,"candidates":[{"id":"one","raw_title":"Night"}]}
    );
    try t.expect(app.source_picker.hasInlineCue());
    app.onDpad(.select);
    try expectCommand(&app, "\"resolve_id\":12,\"resume_confirmed\":true");
    press(&app, &.{ .down, .select });
    try expectCommand(&app, load_show);
    try app.setSeriesJson(first);
    try expectCommand(&app, load_second);
    try app.setSeriesJson(second);
    app.onDpad(.select);
    try expectCommand(&app, prepare);
    try t.expectEqual(450, app.resume_prompt.position_secs);
    press(&app, &.{ .left, .select });
    try expectCommand(&app, play_second);
    app.onDpad(.back);
    try expectCommand(&app, "\"cancel_prepare_play\"");
    app.onDpad(.back);
    try t.expectEqual(.detail, app.screen_mode);
    app.onDpad(.back);
    var saw_cancel = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"cancel_prepare_play\"") != null) saw_cancel = true;
    }
    try t.expect(saw_cancel);
    app.onDpad(.play_pause);
    try expectCommand(&app, play_third);
}

const native =
    \\{"feed":"saved_anime","title":"Saved Anime","section":"anime","page":1,"has_more":false,
    \\"items":[{"id":"work:52","work_id":52,"kind":"anime","title":"Night Returns","saved":true,"up_next":{"season":1,"episode":3}}]}
;
const spine =
    \\{"item":{"id":"work:52","work_id":51,"kind":"anime","title":"Night"},"work_native":true,"active_season":1,
    \\ "seasons":[{"season_number":1,"media_id":"al:101","work_id":51},{"season_number":2,"media_id":"al:102","work_id":52}],
    \\ "episodes":[{"season":1,"episode":3,"progress":{"percent":45}}],"next_up":{"season":1,"episode":3,"is_resume":true}}
;
const load_work =
    \\{"cmd":"load_work","media_id":"work:52","work_id":52}
;
const load_part =
    \\{"cmd":"load_work_season","media_id":"work:52","season":2}
;

test "Newly Ready keeps legacy anime arrivals in TMDb season coordinates" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app,
        \\{"feed":"saved_anime","title":"Saved Anime","section":"anime","page":1,"has_more":false,
        \\"items":[{"id":"anime:7","kind":"anime","saved":true,"up_next":{"season":2,"episode":3}}]}
    , .anime, "anime:7");
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"load_series","tmdb_id":7,"media_id":"anime:7"}
    );
    try app.setSeriesJson(
        \\{"item":{"id":"series:7","kind":"series","ids":{"tmdb":7}},"active_season":1,
        \\ "seasons":[{"season_number":1},{"season_number":2}],"episodes":[{"season":1,"episode":3}]}
    );
    try expectCommand(&app, load_second);
    try app.setSeriesJson(second);
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"play_media","media_id":"anime:7","season":2,"episode":3,"start_from_beginning":true}
    );
}

test "Newly Ready maps the native work to its display season only inside the spine" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, native, .anime, "work:52");
    app.onDpad(.play_pause);
    try expectCommand(&app,
        \\{"cmd":"play_media","media_id":"work:52","season":1,"episode":3,"start_from_beginning":true}
    );
    app.onDpad(.long_select);
    try expectCommand(&app,
        \\{"cmd":"prepare_play","media_id":"work:52","season":1,"episode":3}
    );
    press(&app, &.{ .right, .select });
    try expectCommand(&app,
        \\{"cmd":"fetch_streams","media_id":"work:52","season":1,"episode":3,"request_id":1}
    );
    try app.setStreamsJson(
        \\{"request_id":1,"resolve_id":7,"candidates":[{"id":"test"}]}
    );
    app.onDpad(.select);
    try expectCommand(&app, "\"resolve_id\":7,\"start_from_beginning\":true");
    press(&app, &.{ .left, .down, .select });
    try expectCommand(&app, load_work);
    try app.setSeriesJson(spine);
    try expectCommand(&app, load_part);
    try t.expect(app.focusedEpisode() == null);
    try app.setSeriesJson(
        \\{"media_id":"work:52","season":2,"episodes":[{"season":2,"episode":1},{"season":2,"episode":3,
        \\"progress":{"season":1,"episode":3,"position_secs":400,"percent":25}}]}
    );
    try t.expectEqual(3, app.focusedEpisode().?.episode);
    app.onDpad(.long_select);
    try expectCommand(&app,
        \\{"cmd":"fetch_streams","media_id":"work:52","season":2,"episode":3,"season_is_spine":true,"request_id":2}
    );
    try t.expect(app.source_picker.hasInlineCue());
    press(&app, &.{ .back, .select });
    try expectCommand(&app,
        \\{"cmd":"prepare_play","media_id":"work:52","season":2,"episode":3,"season_is_spine":true}
    );
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"play_media","media_id":"work:52","season":2,"episode":3,"season_is_spine":true,"resume_confirmed":true}
    );
}

test "Newly Ready will not play a different work or episode when the target is absent" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, native, .anime, "work:52");
    app.onDpad(.select);
    try expectCommand(&app, load_work);
    const missing =
        \\{"item":{"id":"work:52","work_id":51,"kind":"anime"},"work_native":true,"active_season":1,
        \\ "seasons":[{"season_number":1,"media_id":"work:52","work_id":51}],"episodes":[{"season":1,"episode":3}]}
    ;
    try app.setSeriesJson(missing);
    try t.expect(app.series.load_failed and app.focusedEpisode() == null);
    app.onDpad(.select);
    try expectCommand(&app, load_work);
    try app.setSeriesJson(spine);
    try expectCommand(&app, load_part);
    try app.setSeriesJson(
        \\{"media_id":"work:52","season":2,"episodes":[{"season":2,"episode":2},{"season":1,"episode":3}]}
    );
    try t.expect(app.series.load_failed and app.focusedEpisode() == null);
    app.onDpad(.select);
    try expectCommand(&app, load_part);
    try app.setSeriesJson(
        \\{"media_id":"work:52","season":2,"episodes":[{"season":2,"episode":3}]}
    );
    app.onDpad(.select);
    try expectCommand(&app,
        \\{"cmd":"play_media","media_id":"work:52","season":2,"episode":3,"season_is_spine":true,"start_from_beginning":true}
    );
    try app.setSeriesJson(missing);
    try t.expect(app.series.load_failed and app.focusedEpisode() == null);
    app.onDpad(.select);
    try expectCommand(&app, load_work);
    try app.setSeriesJson(spine);
    try expectCommand(&app, load_part);
    try app.setSeriesJson(
        \\{"media_id":"work:52","season":2,"episodes":[{"season":2,"episode":3,"progress":{"percent":45}}]}
    );
    app.onDpad(.select);
    try expectCommand(&app, "\"prepare_play\"");
    try t.expect(app.resume_prompt.open);
    try app.setSeriesJson(missing);
    try expectCommand(&app, "\"cancel_prepare_play\"");
    try t.expect(!app.resume_prompt.open and app.focusedEpisode() == null);
    app.onDpad(.select);
    try expectCommand(&app, load_work);
}

test "Newly Ready keeps the episode through history clear and ignores a different restored bookmark" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, bookmark, .tv_shows, "series:7");
    app.onDpad(.long_select);
    try expectCommand(&app, "\"prepare_play\"");
    press(&app, &.{ .down, .down, .down, .select });
    try expectCommand(&app, "\"remove_history\"");
    try app.setHistoryActionJson(
        \\{"action":"remove","ok":true,"media_id":"series:7","removed_rows":2,"removal_id":"undo"}
    );
    app.onDpad(.play_pause);
    try expectCommand(&app, play_second);
    app.onDpad(.select);
    try expectCommand(&app, "\"restore_history\"");
    try app.setHistoryActionJson(
        \\{"action":"restore","ok":true,"media_id":"series:7","removal_id":"undo","latest_progress":{"season":2,"episode":1,"percent":30}}
    );
    app.onDpad(.play_pause);
    try expectCommand(&app, play_second);
    app.onDpad(.back);
    drainSavedRefresh(&app);
    app.onDpad(.play_pause);
    try expectCommand(&app, play_second);
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"series:7","mode":"copy","newly_ready":true}]}
    );
    try app.setFeedJson(bookmark, false);
    app.onDpad(.select);
    try expectCommand(&app, load_show);
    try app.setSeriesJson(first);
    try expectCommand(&app, load_second);
    try app.setHistoryActionJson(
        \\{"action":"external_remove","ok":true,"media_id":"series:7"}
    );
    try app.setSeriesJson(
        \\{"media_id":"series:7","season":2,"episodes":[{"season":2,"episode":3,"progress":{"percent":25,"position_secs":450}}]}
    );
    app.onDpad(.select);
    try expectCommand(&app, play_second);
    app.onDpad(.back);
    drainSavedRefresh(&app);
    app.onDpad(.play_pause);
    try expectCommand(&app, play_second);
}

test "Newly Ready ignores other episode resumes and clears the open picker when history is removed" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, bookmark, .tv_shows, "series:7");
    app.onDpad(.play_pause);
    try expectCommand(&app, "\"prepare_play\"");
    const clear =
        \\{"action":"external_remove","ok":true,"media_id":"series:7"}
    ;
    try app.setHistoryActionJson(clear);
    try t.expect(!app.resume_prompt.open);
    try expectCommand(&app, null);
    try app.setFeedJson(bookmark, false);
    app.onDpad(.long_select);
    try expectCommand(&app, "\"prepare_play\"");
    press(&app, &.{ .right, .select });
    try expectCommand(&app, "\"fetch_streams\"");
    try t.expect(app.source_picker.hasInlineCue());
    try app.setHistoryActionJson(clear);
    try app.setStreamsJson(
        \\{"request_id":1,"resolve_id":9,"resume_secs":450,"candidates":[{"id":"one"}]}
    );
    try t.expect(!app.source_picker.hasInlineCue());
    app.onDpad(.select);
    try expectCommand(&app, "\"resolve_id\":9,\"start_from_beginning\":true");
    app.onDpad(.back);
    drainSavedRefresh(&app);
    app.onDpad(.select);
    try expectCommand(&app, load_show);
    try app.setSeriesJson(first);
    try expectCommand(&app, load_second);
    try app.setSeriesJson(
        \\{"media_id":"series:7","season":2,"episodes":[{"season":2,"episode":3,"progress":{"season":2,"episode":2,"percent":40}}]}
    );
    app.onDpad(.select);
    try expectCommand(&app, play_second);
}

test "Newly Ready leaves movie resume, normal shelves and Continue Watching Up Next unchanged" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(
        \\{"rails":[{"id":"continue_tv","section":"tv","card_style":"landscape","items":[{"id":"series:7","kind":"series",
        \\"up_next":{"season":1,"episode":3},"progress":{"season":1,"episode":3,"percent":25}}]},
        \\{"id":"trending_tv","section":"tv","items":[{"id":"series:7","kind":"series","up_next":{"season":2,"episode":3}}]}]}
    );
    try enter(&app,
        \\{"feed":"saved_movies","title":"Saved Movies","section":"movies","page":1,"has_more":false,
        \\"items":[{"id":"movie:7","kind":"movie","saved":true,"progress":{"percent":20}}]}
    , .movies, "movie:7");
    app.onDpad(.select);
    try t.expect(app.resume_prompt.open);
    try expectCommand(&app, "{\"cmd\":\"prepare_play\",\"media_id\":\"movie:7\"}");
    app.onDpad(.back);
    try expectCommand(&app, "\"cancel_prepare_play\"");
    // Open drawer -> TV Shows (up 2 from Saved) -> Continue Watching -> Select plays S1E3 from zero.
    press(&app, &.{ .left, .up, .up, .select, .down, .select });
    try expectCommand(&app, play_third);
    press(&app, &.{ .up, .right });
    try expectCommand(&app, "\"load_feed\"");
    press(&app, &.{ .down, .select });
    try expectCommand(&app, load_show);
    try app.setSeriesJson(first);
    try expectCommand(&app, null);
    try t.expectEqual(2, app.focusedEpisode().?.episode);
}

test "Continue Watching S1 card does not hijack or dismiss a graduated S2 arrival" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[{"id":"household","name":"Everyone"}]}
    );
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"series:7","mode":"season","season":2,"revision":"rev-s2","newly_ready":true}]}
    );
    try app.setHomeJson(
        \\{"rails":[{"id":"continue_tv","section":"tv","card_style":"landscape","items":[{"id":"series:7","kind":"series","title":"Night",
        \\"up_next":{"season":1,"episode":2},"progress":{"season":1,"episode":2,"position_secs":450,"percent":45}}]}]}
    );
    // Open Series Detail from the Continue Watching S1E2 item while S2 has graduated.
    app.openSeries(&app.home.?.rails[0].items[0], .browse);
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        // Must NEVER silently dismiss S2 when opening S1 from Continue Watching.
        try t.expect(std.mem.find(u8, cmd, "\"mode\":\"dismiss\"") == null);
    }
    try t.expect(!app.series.item.?.newly_ready_episode);
    try t.expect(app.household.arrivalFor("series:7") != null);
}

test "Unsaving splices from radar feeds and toggling Wrestling keeps Radar tab coherent" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[{"id":"household","name":"Everyone"}]}
    );
    // Open Saved -> Radar (index 4 without Wrestling).
    press(&app, &.{ .left, .down, .down, .down, .select });
    app.setTopTabIndex(4);
    try t.expect(app.isSavedRadarTab());
    try app.setFeedJson(
        \\{"feed":"radar_all","title":"Radar","section":"saved","page":1,"has_more":false,
        \\"items":[{"id":"movie:99","kind":"movie","title":"Waiting Film","saved":true}]}
    , false);
    try t.expectEqual(@as(usize, 1), app.feed.?.items.len);
    // Unsaving removes the tile immediately from radar_all.
    try app.setHistoryActionJson(
        \\{"action":"external_saved","ok":true,"media_id":"movie:99","saved":false}
    );
    try t.expectEqual(@as(usize, 0), app.feed.?.items.len);

    // Enabling Wrestling while on Radar shifts saved_tab_idx 4 -> 5 and stays on Radar.
    app.setWrestlingEnabled(true, false);
    try t.expectEqual(@as(usize, 5), app.saved_tab_idx);
    try t.expect(app.isSavedRadarTab());

    // Disabling Wrestling while on Radar shifts saved_tab_idx 5 -> 4 and stays on Radar.
    app.setWrestlingEnabled(false, false);
    try t.expectEqual(@as(usize, 4), app.saved_tab_idx);
    try t.expect(app.isSavedRadarTab());

    // Enabling Wrestling, moving to Wrestling (tab 4), then disabling Wrestling resets to All (tab 0).
    app.setWrestlingEnabled(true, false);
    app.setTopTabIndex(4);
    try t.expect(!app.isSavedRadarTab());
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
    app.setWrestlingEnabled(false, false);
    try t.expectEqual(@as(usize, 0), app.saved_tab_idx);
    try t.expect(!app.isSavedRadarTab());
    try expectCommand(&app, "\"feed\":\"saved_all\"");
}

test "a found season lights Saved and dismisses by revision without claiming episode readiness" {
    var app = App.init(t.allocator);
    defer app.deinit();
    try enter(&app, season, .tv_shows, "series:7");
    try app.setHistoryActionJson(
        \\{"action":"radar","ok":true,"items":[{"media_id":"series:7","mode":"season","season":2,"found":1,"total":6,"newly_found":true,"arrived":true,"revision":"found-2"}]}
    );
    var buf: [48]u8 = undefined;
    try t.expectEqualStrings("S2 Found", app.household.items[0].badgeLabel(&buf));
    try t.expect(app.household.hasNewlyReady());
    try t.expect(!app.focusedItem().?.newly_ready_episode);
    app.openSeries(app.focusedItem().?, .browse);
    try t.expect(!app.series.item.?.newly_ready_episode);
    try t.expect(!app.household.hasNewlyReady());
    var dismissed = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, "\"revision\":\"found-2\",\"milestone\":\"found\",\"mode\":\"dismiss\"") != null) dismissed = true;
    }
    try t.expect(dismissed);
}
