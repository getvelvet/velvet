//! Stage 4B: the opt-in Wrestling section. Off, the drawer is byte-for-byte the five
//! pre-wrestling sections; on, Wrestling sits right after Anime; turning it off mid-session
//! lands on Movies and never strands focus.
const std = @import("std");
const types = @import("types.zig");
const json_parse = @import("json_parse.zig");
const state = @import("state.zig");

const t = std.testing;

const HOME_JSON =
    \\{
    \\  "generated_at": "2026-11-28T05:00:00Z",
    \\  "brain_name": "test-brain",
    \\  "rails": [
    \\    { "id": "continue-movies", "section": "movies", "title": "Continue Watching", "card_style": "landscape", "items": [
    \\      { "id": "movie:1", "ids": { "tmdb": 1 }, "kind": "movie", "title": "Movie One", "genres": [] }
    \\    ]},
    \\    { "id": "continue-wrestling", "section": "wrestling", "title": "Continue Watching", "card_style": "landscape", "items": [
    \\      { "id": "series:4656", "ids": { "tmdb": 4656 }, "kind": "series", "title": "WWE Raw", "genres": ["Wrestling"],
    \\        "progress": { "season": 34, "episode": 15, "position_secs": 600, "duration_secs": 10800, "percent": 5.0, "watched": false } }
    \\    ]}
    \\  ]
    \\}
;

const DISCOVERY_JSON =
    \\{"categories":[
    \\  {"id":"wrestling_this_week","label":"This Week","group":"this_week","section":"wrestling"},
    \\  {"id":"wrestling_promotion_wwe","label":"WWE","group":"promotion","section":"wrestling"},
    \\  {"id":"wrestling_promotion_aew","label":"AEW","group":"promotion","section":"wrestling"},
    \\  {"id":"wrestling_weekly","label":"Weekly Shows","group":"show","section":"wrestling"},
    \\  {"id":"wrestling_events","label":"All Events","group":"event","section":"wrestling"}
    \\]}
;

fn drain(app: *state.AppState) void {
    while (app.popCommand()) |c| app.allocator.free(c);
}

fn labels(sections: []const types.Section, buf: *[8][]const u8) []const []const u8 {
    for (sections, 0..) |s, i| buf[i] = s.label();
    return buf[0..sections.len];
}

test "wrestling off: the drawer is exactly the five pre-wrestling sections in their old order" {
    // Enum values of the original five never move (the TV persists and compares them).
    try t.expectEqual(@as(usize, 3), @intFromEnum(types.Section.search));
    try t.expectEqual(@as(usize, 4), @intFromEnum(types.Section.settings));
    try t.expectEqual(@as(usize, 5), @intFromEnum(types.Section.wrestling));

    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME_JSON);
    try t.expect(!app.wrestling_enabled);
    const off = app.drawerSections();
    try t.expectEqual(@as(usize, 5), off.len);
    // Identical to the old `for (0..Section.count) |i| @enumFromInt(i)` drawer.
    for (off, 0..) |sec, i| try t.expectEqual(i, @intFromEnum(sec));
    var buf: [8][]const u8 = undefined;
    const want = [_][]const u8{ "Movies", "TV Shows", "Anime", "Search", "Settings" };
    for (labels(off, &buf), want) |got, w| try t.expectEqualStrings(w, got);

    // D-pad walk: Down stops at Settings (index 4) and selecting index 3 is Search.
    app.onDpad(.left);
    try t.expect(app.drawerOpen());
    var i: usize = 0;
    while (i < 10) : (i += 1) app.onDpad(.down);
    try t.expectEqual(@as(usize, 4), app.drawer_idx);
    app.onDpad(.up);
    app.onDpad(.select);
    try t.expectEqual(types.Section.search, app.section);
}

test "wrestling on: six drawer rows with Wrestling right after Anime" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME_JSON);
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    try t.expect(app.wrestling_enabled);
    const on = app.drawerSections();
    try t.expectEqual(@as(usize, 6), on.len);
    var buf: [8][]const u8 = undefined;
    const want = [_][]const u8{ "Movies", "TV Shows", "Anime", "Wrestling", "Search", "Settings" };
    for (labels(on, &buf), want) |got, w| try t.expectEqualStrings(w, got);

    app.onDpad(.left);
    var i: usize = 0;
    while (i < 3) : (i += 1) app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(types.Section.wrestling, app.section);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    // Its Continue Watching rail is the `continue-wrestling` rail.
    const rail = app.activeRail() orelse return error.MissingRail;
    try t.expectEqualStrings("continue-wrestling", rail.id);
    // Reopening the drawer lands on the Wrestling row; Settings is now index 5.
    app.onDpad(.left);
    app.onDpad(.left);
    try t.expect(app.drawerOpen());
    try t.expectEqual(@as(usize, 3), app.drawer_idx);
    i = 0;
    while (i < 10) : (i += 1) app.onDpad(.down);
    try t.expectEqual(@as(usize, 5), app.drawer_idx);
    // A settings sync without the key leaves the flag alone.
    try app.setSettingsJson("{\"auto_play_next\":true}");
    try t.expect(app.wrestling_enabled);
}

test "wrestling tabs promote This Week, Promotions, Shows and Events from its discovery" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME_JSON);
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    try app.setDiscoveryJson(DISCOVERY_JSON);
    app.onDpad(.left);
    var i: usize = 0;
    while (i < 3) : (i += 1) app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(types.Section.wrestling, app.section);
    try t.expectEqualStrings("This Week", app.tabLabel(.trending));
    try t.expectEqualStrings("Promotions", app.tabLabel(.popular));
    try t.expectEqualStrings("Shows", app.tabLabel(.genres));
    try t.expectEqualStrings("Events", app.tabLabel(.lists));
    try t.expectEqual(@as(usize, 2), app.categoryCount(.popular));
    drain(&app);
    app.onDpad(.right); // Trending -> This Week
    var key_buf: [96]u8 = undefined;
    try t.expectEqualStrings("wrestling_this_week", app.desiredFeedKey(&key_buf));
}

test "turning wrestling off mid-session lands on Movies with focus intact" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME_JSON);
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    app.onDpad(.left);
    var i: usize = 0;
    while (i < 3) : (i += 1) app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(types.Section.wrestling, app.section);

    // Another screen turned it off (shell settings sync): drawer closed.
    try app.setSettingsJson("{\"wrestling_enabled\":false}");
    try t.expect(!app.wrestling_enabled);
    try t.expectEqual(types.Section.movies, app.section);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    try t.expectEqual(@as(usize, 5), app.drawerSections().len);
    try t.expectEqual(@as(usize, 0), app.drawer_idx);
    drain(&app);

    // Off while the drawer is open on the last row: Settings stays highlighted.
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    app.onDpad(.left);
    i = 0;
    while (i < 10) : (i += 1) app.onDpad(.down);
    try t.expectEqual(@as(usize, 5), app.drawer_idx);
    try app.setSettingsJson("{\"wrestling_enabled\":false}");
    try t.expect(app.drawerOpen());
    try t.expectEqual(@as(usize, 4), app.drawer_idx);
    app.onDpad(.select);
    try t.expectEqual(types.Section.settings, app.section);
    // A sync never echoes a command back to the shell.
    while (app.popCommand()) |c| {
        defer app.allocator.free(c);
        try t.expect(std.mem.indexOf(u8, c, "set_wrestling_enabled") == null);
    }
}

test "wrestling playback never shows Up Next or a post-episode countdown" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    const queue =
        \\{"active":true,"series_id":"series:4656","show_title":"WWE Raw","is_anime":false,"is_wrestling":IS,
        \\"current_season":34,"current_episode":15,"episode_title":"Raw · Mon 13 Apr 2026",
        \\"credits_window_secs":90.0,"credits_exact":true,"ended":false,
        \\"next_episode":{"season":34,"episode":16,"title":"Raw · Mon 20 Apr 2026","runtime_mins":180}}
    ;
    // Control: the same queue without the flag is in its credits window and shows Up Next.
    const plain = try std.mem.replaceOwned(u8, t.allocator, queue, "IS", "false");
    defer t.allocator.free(plain);
    app.auto_play_next_enabled = true;
    app.setPlaybackState(true, false, 10_750.0, 10_800.0, "WWE Raw", "1080p");
    try app.setPlaybackQueueJson(plain);
    app.onDpad(.back);
    try t.expect(app.inCreditsWindow());

    const wrestling = try std.mem.replaceOwned(u8, t.allocator, queue, "IS", "true");
    defer t.allocator.free(wrestling);
    try app.setPlaybackQueueJson(wrestling);
    for (0..20) |_| app.update(0.1);
    try t.expect(!app.inCreditsWindow());
    try t.expect(!app.inUpNextAutoWindow());
    try t.expect(!app.isUpNextVisible());
    try t.expect(!app.up_next_countdown_active);
    // Ended: the post-episode card never counts down into the next episode.
    app.setPlaybackState(true, false, 10_800.0, 10_800.0, "WWE Raw", "1080p");
    const ended = try std.mem.replaceOwned(u8, t.allocator, wrestling, "\"ended\":false", "\"ended\":true");
    defer t.allocator.free(ended);
    try app.setPlaybackQueueJson(ended);
    for (0..5) |_| app.update(0.1);
    try t.expect(!app.post_episode.countdown_active);
}

test "wrestling settings patch: true, false and absent" {
    const on = try json_parse.parseSettingsPatch(t.allocator, "{\"wrestling_enabled\":true}");
    try t.expectEqual(@as(?bool, true), on.wrestling_enabled);
    const off = try json_parse.parseSettingsPatch(t.allocator, "{\"wrestling_enabled\":false}");
    try t.expectEqual(@as(?bool, false), off.wrestling_enabled);
    const absent = try json_parse.parseSettingsPatch(t.allocator, "{\"seek_step_secs\":10}");
    try t.expectEqual(@as(?bool, null), absent.wrestling_enabled);
    const junk = try json_parse.parseSettingsPatch(t.allocator, "{\"wrestling_enabled\":\"yes\"}");
    try t.expectEqual(@as(?bool, null), junk.wrestling_enabled);
}

test "toggling wrestling with the drawer open keeps the highlight on the same section" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(HOME_JSON);
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    app.onDpad(.left);
    try t.expect(app.drawerOpen());
    // On: Movies, TV, Anime, Wrestling, Search, Settings. Highlight Search (row 4).
    var i: usize = 0;
    while (i < 4) : (i += 1) app.onDpad(.down);
    try t.expectEqual(types.Section.search, app.drawerSections()[app.drawer_idx]);

    // Disabled from another screen: Search is row 3 now and stays highlighted (never Settings).
    try app.setSettingsJson("{\"wrestling_enabled\":false}");
    try t.expect(app.drawerOpen());
    try t.expectEqual(@as(usize, 3), app.drawer_idx);
    try t.expectEqual(types.Section.search, app.drawerSections()[app.drawer_idx]);

    // Re-enabled: Search moves back to row 4, still highlighted (never Wrestling).
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    try t.expectEqual(@as(usize, 4), app.drawer_idx);
    try t.expectEqual(types.Section.search, app.drawerSections()[app.drawer_idx]);

    // A row before Wrestling never moves.
    app.onDpad(.up);
    app.onDpad(.up);
    try t.expectEqual(types.Section.anime, app.drawerSections()[app.drawer_idx]);
    try app.setSettingsJson("{\"wrestling_enabled\":false}");
    try t.expectEqual(types.Section.anime, app.drawerSections()[app.drawer_idx]);

    // Wrestling itself highlighted when it vanishes: Movies.
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    app.onDpad(.down);
    try t.expectEqual(types.Section.wrestling, app.drawerSections()[app.drawer_idx]);
    try app.setSettingsJson("{\"wrestling_enabled\":false}");
    try t.expectEqual(@as(usize, 0), app.drawer_idx);
    try t.expectEqual(types.Section.movies, app.drawerSections()[app.drawer_idx]);
    app.onDpad(.select);
    try t.expectEqual(types.Section.movies, app.section);
    drain(&app);
}

test "continue empty copy adapts to live tab labels and clears stale backdrop on empty wrestling" {
    const empty_wrestling_home =
        \\{
        \\  "rails": [
        \\    { "id": "continue-movies", "section": "movies", "title": "Continue Watching", "card_style": "landscape", "items": [
        \\      { "id": "movie:693134", "kind": "movie", "title": "Dune: Part Two", "backdrop_path": "/dune.jpg" }
        \\    ]},
        \\    { "id": "continue-wrestling", "section": "wrestling", "title": "Continue Watching", "card_style": "landscape", "items": [] }
        \\  ]
        \\}
    ;
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(empty_wrestling_home);
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    try app.setDiscoveryJson(DISCOVERY_JSON);

    // Movies Continue Watching displays Dune backdrop.
    try t.expectEqualStrings("/dune.jpg", app.currBackdropKey());
    try t.expectEqualStrings("No movies in progress yet", app.continueEmptyHeadline());

    var hint_buf: [160]u8 = undefined;
    // Navigate into Wrestling (row 3): empty Continue Watching clears stale Dune art and names Wrestling tabs.
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(types.Section.wrestling, app.section);
    try t.expectEqualStrings("No wrestling in progress yet", app.continueEmptyHeadline());
    try t.expectEqualStrings(
        "Start something from This Week, Promotions, Shows or Events.",
        app.continueEmptyHint(&hint_buf),
    );
    try t.expectEqualStrings("", app.currBackdropKey());
    try t.expectEqual(@as(u32, 0), app.curr_backdrop_seed);
    try t.expectEqualStrings("/dune.jpg", app.prevBackdropKey());

    // After crossfade settles, prev backdrop key is released so the renderer stops pinning it.
    for (0..6) |_| app.update(0.1);
    try t.expect(app.backdrop_crossfade.value >= 0.999);
    try t.expectEqualStrings("", app.prevBackdropKey());
    try t.expectEqual(@as(u32, 0), app.prev_backdrop_seed);

    // Returning to Movies restores Dune backdrop.
    app.onDpad(.left);
    app.onDpad(.up);
    app.onDpad(.up);
    app.onDpad(.up);
    app.onDpad(.select);
    try t.expectEqual(types.Section.movies, app.section);
    try t.expectEqualStrings("/dune.jpg", app.currBackdropKey());

    // Reduced motion settles empty backdrop crossfade within 80ms.
    app.reduced_motion = true;
    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqualStrings("", app.currBackdropKey());
    app.update(0.09);
    try t.expect(app.backdrop_crossfade.value >= 0.999);
    try t.expectEqualStrings("", app.prevBackdropKey());

    // Without discovery, Wrestling falls back cleanly to plain tab labels.
    try app.setDiscoveryJson("{\"categories\":[]}");
    try t.expectEqualStrings(
        "Start something from Trending, Popular, Genres or Lists.",
        app.continueEmptyHint(&hint_buf),
    );
    drain(&app);
}

test "wrestling continue watching never falls back to legacy movies continue rail and feed failure clears art" {
    const legacy_home =
        \\{
        \\  "rails": [
        \\    { "id": "continue", "section": "continue", "title": "Continue Watching", "card_style": "landscape", "items": [
        \\      { "id": "movie:693134", "kind": "movie", "title": "Dune: Part Two", "backdrop_path": "/dune.jpg" }
        \\    ]}
        \\  ]
        \\}
    ;
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try app.setHomeJson(legacy_home);
    try app.setSettingsJson("{\"wrestling_enabled\":true}");
    try t.expectEqualStrings("/dune.jpg", app.currBackdropKey());

    app.onDpad(.left);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select);
    try t.expectEqual(types.Section.wrestling, app.section);
    try t.expect(app.activeRail() == null);
    try t.expectEqualStrings("", app.currBackdropKey());

    // Returning to Movies, opening a pending tab, then failing the feed clears the backdrop.
    app.onDpad(.left);
    app.onDpad(.up);
    app.onDpad(.up);
    app.onDpad(.up);
    app.onDpad(.select);
    try t.expectEqualStrings("/dune.jpg", app.currBackdropKey());
    app.onDpad(.back); // tabs
    app.onDpad(.right); // Trending (pending feed)
    app.onDpad(.right); // Popular
    app.onDpad(.right); // Genres (category strip, awaiting feed)
    app.onFeedFailed();
    try t.expectEqualStrings("", app.currBackdropKey());
    drain(&app);
}
