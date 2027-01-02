//! The Specials of an anime franchise, and files the Brain lists under a number of its own.
const std = @import("std");
const state = @import("state.zig");
const types = @import("types.zig");

const AppState = state.AppState;
const t = std.testing;

const CARD = types.MediaItem{
    .id = @constCast("al:1"),
    .kind = .anime,
    .title = @constCast("Ippo"),
    .work_id = 7,
    .overview = @constCast(""),
};

/// Works 7 and 9 each have an S00E01. Work 7 also has an S01E01, and a second show's special.
const SPECIALS_ROWS =
    \\[{"season":0,"episode":1,"work_id":7,"title":"Trailer","progress":{"season":0,"episode":1,"percent":100,"watched":true}},
    \\ {"season":0,"episode":10001,"work_id":7,"title":"Other show"},
    \\ {"season":0,"episode":1,"work_id":9,"title":"Champion Road"}]
;

fn detail(comptime active: []const u8, comptime rows: []const u8, comptime rest: []const u8) []const u8 {
    return "{\"item\":{\"id\":\"al:1\",\"kind\":\"anime\",\"title\":\"Ippo\",\"work_id\":7},\"work_native\":true,\"active_season\":" ++ active ++
        \\,"seasons":[{"season_number":1,"work_id":7,"media_id":"al:1","name":"Season 1","episode_count":2},
        \\ {"season_number":2,"work_id":9,"media_id":"al:5","name":"Season 2","episode_count":2},
        \\ {"season_number":0,"listed_by":7,"name":"Specials","episode_count":3,"watched_count":null}]
    ++ ",\"episodes\":" ++ rows ++ rest ++ "}";
}

const FIRST_PART = detail("1",
    \\[{"season":1,"episode":1,"title":"One"},
    \\ {"season":0,"episode":1,"work_id":7,"display_season":1,"title":"Trailer"},
    \\ {"season":1,"episode":2005,"title":"S02E05 · Lost"}]
, "");

fn expectSent(app: *AppState, cmd: []const u8, parts: []const []const u8) !void {
    while (app.popCommand()) |sent| {
        defer app.allocator.free(sent);
        var name_buf: [64]u8 = undefined;
        const name = try std.fmt.bufPrint(&name_buf, "\"cmd\":\"{s}\"", .{cmd});
        if (std.mem.find(u8, sent, name) == null) continue;
        for (parts) |part| {
            if (std.mem.find(u8, sent, part) == null) {
                std.debug.print("{s} is missing {s}\n", .{ sent, part });
                return error.TestExpectedEqual;
            }
        }
        return;
    }
    return error.CommandNotSent;
}

fn drain(app: *AppState) void {
    while (app.popCommand()) |sent| app.allocator.free(sent);
}

fn open(app: *AppState, json: []const u8) !void {
    app.openSeries(&CARD, .browse);
    try app.setSeriesJson(json);
    drain(app);
}

test "the Specials tab lists the specials of every work and plays each as its own" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try open(&app, FIRST_PART);
    try t.expectEqual(@as(?u16, null), app.series.seasons[2].watched_count);

    app.focus_zone = .series_seasons;
    app.season_idx = 2;
    app.onDpad(.select);
    try expectSent(&app, "load_work_season", &.{ "\"media_id\":\"al:1\"", "\"season\":0" });

    // The answer for a season the viewer has left is not shown here.
    try app.setSeriesJson("{\"media_id\":\"al:1\",\"season\":2,\"episodes\":[{\"season\":2,\"episode\":1}]}");
    try t.expect(app.series.loading);
    try app.setSeriesJson("{\"media_id\":\"al:1\",\"season\":0,\"episodes\":" ++ SPECIALS_ROWS ++ "}");
    try t.expectEqual(@as(usize, 1), app.episode_idx);
    try t.expectEqual(@as(?u16, 1), app.series.seasons[2].watched_count);

    app.onDpad(.select);
    try expectSent(&app, "play_media", &.{ "\"season\":0", "\"episode\":10001", "\"display_season\":0", "\"work_id\":7", "\"season_is_spine\":true" });
    app.onDpad(.long_select);
    try expectSent(&app, "fetch_streams", &.{ "\"season\":0", "\"episode\":10001", "\"work_id\":7" });
    try t.expectEqualStrings("SP1  ·  Other show", app.source_picker.subtitle());
    app.onDpad(.back);

    app.onDpad(.down);
    app.series_ep_focus = .mark_episode;
    app.onDpad(.select);
    try expectSent(&app, "mark_watched", &.{ "\"scope\":\"episode\"", "\"season\":0", "\"episode\":1,", "\"work_id\":9" });
    try t.expect(app.series.episodes[2].isWatched());
    try t.expectEqual(@as(?u16, 2), app.series.seasons[2].watched_count);

    // They can belong to several works, so there is no mark for all of them.
    try t.expect(!app.canMarkSeason());
}

test "a failed mark is taken back on the special of its own work only" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try open(&app, detail("0", SPECIALS_ROWS, ""));
    app.episode_idx = 2;
    app.series_ep_focus = .mark_episode;
    app.onDpad(.select);
    try app.setHistoryActionJson(
        \\{"action":"mark_watched","ok":false,"media_id":"al:1","scope":"episode","season":0,"episode":1,"work_id":9,"watched":true}
    );
    try t.expect(app.series.episodes[0].isWatched());
    try t.expect(!app.series.episodes[2].isWatched());
}

test "the answer to a mark settles the special of the work it names, and no other" {
    const older = "{\"action\":\"mark_watched\",\"media_id\":\"al:1\",\"scope\":\"episode\",\"season\":0,\"episode\":1,\"work_id\":7,\"watched\":true,\"ok\":";
    const newer = "{\"action\":\"mark_watched\",\"media_id\":\"al:1\",\"scope\":\"episode\",\"season\":0,\"episode\":1,\"work_id\":9,\"watched\":true,\"ok\":";
    // Work 7's S00E01 was marked first. Its late answer, good or bad, is not work 9's.
    inline for (.{ "true}", "false}" }) |verdict| {
        var app = AppState.init(t.allocator);
        defer app.deinit();
        try open(&app, detail("0",
            \\[{"season":0,"episode":1,"work_id":7},{"season":0,"episode":1,"work_id":9}]
        , ""));
        for (0..2) |row| {
            app.episode_idx = row;
            app.series_ep_focus = .mark_episode;
            app.onDpad(.select);
        }
        try app.setHistoryActionJson(older ++ verdict);
        try t.expect(app.mark_undo.active);
        try t.expect(app.series.episodes[1].isWatched());
        try app.setHistoryActionJson(newer ++ "false}");
        try t.expect(!app.mark_undo.active);
        try t.expect(app.series.episodes[0].isWatched());
        try t.expect(!app.series.episodes[1].isWatched());
    }
}

test "a season is all watched by its own aired episodes, whatever else is listed" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try open(&app, detail("1",
        \\[{"season":1,"episode":1,"progress":{"percent":100,"watched":true}},
        \\ {"season":0,"episode":1,"work_id":7,"display_season":1},
        \\ {"season":1,"episode":2,"air_date":"2999-12-31"}]
    , ""));
    try t.expect(app.seasonAllAiredWatched());
    app.series_ep_focus = .mark_season;
    app.onDpad(.select);
    try expectSent(&app, "mark_watched", &.{ "\"scope\":\"season\"", "\"watched\":false", "\"season\":1" });
    try t.expect(!app.seasonAllAiredWatched());
}

test "an anime with specials only opens on them" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try open(&app, detail("0", SPECIALS_ROWS, ""));
    try t.expectEqual(@as(usize, 2), app.season_idx);
    try t.expectEqual(@as(usize, 3), app.series.episodes.len);
    try t.expectEqual(@as(?u16, 1), app.series.seasons[2].watched_count);
}

test "Up Next on S00E01 and on S01E01 focus different rows" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    const rows =
        \\[{"season":1,"episode":1,"title":"One"},{"season":0,"episode":1,"work_id":7,"display_season":1,"title":"Trailer"}]
    ;
    try open(&app, detail("1", rows,
        \\,"next_up":{"season":0,"episode":1,"work_id":7,"display_season":1,"title":"Trailer"}
    ));
    try t.expectEqual(@as(usize, 1), app.episode_idx);
    try open(&app, detail("1", rows,
        \\,"next_up":{"season":1,"episode":1,"title":"One"}
    ));
    try t.expectEqual(@as(usize, 0), app.episode_idx);
    try open(&app, detail("0", SPECIALS_ROWS,
        \\,"next_up":{"season":0,"episode":1,"work_id":9,"title":"Champion Road"}
    ));
    try t.expectEqual(@as(usize, 2), app.episode_idx);
}

test "a special that was just finished gives the focus to the next one" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try open(&app, detail("0", SPECIALS_ROWS,
        \\,"next_up":{"season":0,"episode":10001,"work_id":7,"title":"Other show"}
    ));
    try t.expectEqual(@as(usize, 1), app.episode_idx);
    try app.setSeriesJson(
        \\{"media_id":"al:1","season":0,"episodes":[{"season":0,"episode":10001,"work_id":7,"progress":{"percent":100,"watched":true}},
        \\ {"season":0,"episode":1,"work_id":9}]}
    );
    try t.expectEqual(@as(usize, 1), app.episode_idx);
    try t.expectEqual(@as(?i64, 9), app.focusedEpisode().?.work_id);
}

test "a new special opens the Specials list and never the episode of the same number" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    var card = CARD;
    card.newly_ready_episode = true;
    card.up_next = .{ .season = 0, .episode = 1 };
    app.openSeries(&card, .browse);
    drain(&app);
    try app.setSeriesJson(FIRST_PART);
    try expectSent(&app, "load_work_season", &.{"\"season\":0"});
    try app.setSeriesJson("{\"media_id\":\"al:1\",\"season\":0,\"episodes\":" ++ SPECIALS_ROWS ++ "}");
    try t.expectEqual(@as(u16, 0), app.focusedEpisode().?.season);
    try t.expectEqual(@as(?i64, 7), app.focusedEpisode().?.work_id);
}

fn queue(comptime current: []const u8, comptime next: []const u8) []const u8 {
    return "{\"active\":true,\"series_id\":\"al:1\",\"show_title\":\"Ippo\",\"is_anime\":true," ++ current ++
        \\,"seasons":[{"season_number":1,"name":"Season 1"},{"season_number":0,"name":"Specials"}],"loaded_season":0,"container_season":0,"episodes":
    ++ SPECIALS_ROWS ++ next ++ "}";
}

test "the tray tells the specials of two works apart, and Up Next plays the other work's" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    app.setPlaybackState(true, false, 600, 3000, "Ippo", "HD");
    try app.setPlaybackQueueJson(queue("\"current_season\":0,\"current_episode\":1,\"current_work_id\":9", ""));
    app.openEpisodeTray();
    try t.expectEqual(@as(usize, 2), app.episode_tray.episode_idx);
    app.onDpad(.left);
    drain(&app);
    app.onDpad(.select);
    try expectSent(&app, "play_next_episode", &.{ "\"season\":0", "\"episode\":10001", "\"display_season\":0", "\"work_id\":7" });

    // The same number of another work is another item: its own end shows its own Up Next.
    try app.setPlaybackQueueJson(queue("\"current_season\":0,\"current_episode\":1,\"current_work_id\":7,\"ended\":true",
        \\,"next_episode":{"season":0,"episode":1,"work_id":9,"display_season":0,"title":"Champion Road"}
    ));
    app.setPlaybackState(false, false, 0, 0, "", "");
    try t.expect(app.post_episode.active);
    app.post_episode.action = .play_next;
    app.focus_zone = .post_episode_actions;
    drain(&app);
    app.onDpad(.select);
    try expectSent(&app, "play_next_episode", &.{ "\"season\":0", "\"episode\":1,", "\"work_id\":9" });
}

test "a file under a number of the Brain's own shows its own and plays as listed" {
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try open(&app, FIRST_PART);
    app.episode_idx = 2;
    app.onDpad(.select);
    try expectSent(&app, "play_media", &.{ "\"season\":1", "\"episode\":2005" });
    app.onDpad(.long_select);
    try t.expectEqualStrings("S02E05 · Lost", app.source_picker.subtitle());

    var buf: [32]u8 = undefined;
    const Case = struct { season: u16 = 1, episode: u16, title: []const u8, badge: []const u8, tag: []const u8 };
    for ([_]Case{
        .{ .episode = 1100, .title = "Powers on a Different Level!", .badge = "1100", .tag = "S1 · E1100" },
        .{ .episode = 2005, .title = "S02E05 · Lost", .badge = "", .tag = "S02E05" },
        .{ .episode = 2005, .title = "S02E05", .badge = "", .tag = "S02E05" },
        .{ .episode = 60015, .title = "Episode 15 · Lost", .badge = "", .tag = "Episode" },
        .{ .episode = 62000, .title = "S12E1100", .badge = "", .tag = "S12E1100" },
        .{ .episode = 4, .title = "S.O.S", .badge = "4", .tag = "S1 · E4" },
        .{ .episode = 5, .title = "S2E5th Avenue", .badge = "5", .tag = "S1 · E5" },
        .{ .season = 0, .episode = 3, .title = "Recap", .badge = "SP3", .tag = "Special · E3" },
        .{ .season = 0, .episode = 10001, .title = "Recap", .badge = "SP1", .tag = "Special · E1" },
        .{ .season = 0, .episode = 20001, .title = "S00E01 · Recap", .badge = "SP1", .tag = "Special · E1" },
    }) |case| {
        try t.expectEqualStrings(case.badge, types.unitBadge(&buf, "", case.season, case.episode, case.title));
        try t.expectEqualStrings(case.tag, types.unitTag(&buf, case.season, case.episode, case.title));
    }
}
