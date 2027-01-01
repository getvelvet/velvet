const std = @import("std");
const state = @import("state.zig");
const types = @import("types.zig");
const pointer = @import("pointer.zig");

const AppState = state.AppState;

const HYBRID_DISCOVERY_JSON =
    \\{
    \\  "categories": [
    \\    {"id":"library:movies","label":"My Library","group":"list","section":"movies"},
    \\    {"id":"library:tv","label":"My Library","group":"list","section":"tv"},
    \\    {"id":"trending_movies","label":"Trending Now","group":"list","section":"movies"},
    \\    {"id":"genre:movie:28","label":"Action","group":"genre","section":"movies"}
    \\  ],
    \\  "library": {
    \\    "enabled": true,
    \\    "library_only": false,
    \\    "sections": ["movies", "tv"]
    \\  }
    \\}
;

const LIBRARY_ONLY_DISCOVERY_JSON =
    \\{
    \\  "categories": [
    \\    {"id":"library:movies","label":"My Library","group":"list","section":"movies"},
    \\    {"id":"library:tv","label":"My Library","group":"list","section":"tv"}
    \\  ],
    \\  "library": {
    \\    "enabled": true,
    \\    "library_only": true,
    \\    "sections": ["movies", "tv"]
    \\  }
    \\}
;

const STREAMING_ONLY_DISCOVERY_JSON =
    \\{
    \\  "categories": [
    \\    {"id":"trending_movies","label":"Trending Now","group":"list","section":"movies"}
    \\  ]
    \\}
;

const LIBRARY_ALL_FEED_JSON =
    \\{
    \\  "feed": "library:all",
    \\  "title": "My Library",
    \\  "section": "library",
    \\  "page": 1,
    \\  "has_more": false,
    \\  "items": [
    \\    {"id":"movie:438631","kind":"movie","title":"Dune","year":2021,"watched":true},
    \\    {"id":"series:95396","kind":"series","title":"Severance","year":2022,"watched":false}
    \\  ]
    \\}
;

fn drainAll(app: *AppState) void {
    while (app.popCommand()) |cmd| app.allocator.free(cmd);
}

fn popLastFeedCommand(app: *AppState) ?[:0]u8 {
    var last: ?[:0]u8 = null;
    while (app.popCommand()) |cmd| {
        if (std.mem.find(u8, cmd, "\"cmd\":\"load_feed\"") != null) {
            if (last) |prev| app.allocator.free(prev);
            last = cmd;
        } else {
            app.allocator.free(cmd);
        }
    }
    return last;
}

test "hybrid discovery adds Library after Saved, hides duplicate library lists, and supports tab-bar sort toggle" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();

    // Streaming-only: 6 drawer sections, no Library.
    try app.setDiscoveryJson(STREAMING_ONLY_DISCOVERY_JSON);
    try t.expectEqual(@as(usize, 6), app.drawerSections().len);
    try t.expect(std.mem.findScalar(types.Section, app.drawerSections(), .library) == null);

    // Hybrid discovery: stays on Movies, adds Library right after Saved, suppresses `library:*` from Lists.
    try app.setDiscoveryJson(HYBRID_DISCOVERY_JSON);
    try t.expectEqual(types.Section.movies, app.section);
    const sections = app.drawerSections();
    try t.expectEqual(@as(usize, 7), sections.len);
    const saved_idx = std.mem.findScalar(types.Section, sections, .saved).?;
    const lib_idx = std.mem.findScalar(types.Section, sections, .library).?;
    try t.expectEqual(saved_idx + 1, lib_idx);

    var list_it = app.categories(.lists);
    const first_list = list_it.next().?;
    try t.expectEqualStrings("trending_movies", first_list.id);
    try t.expect(list_it.next() == null);

    // Open Library via drawer: lands on All (`library:all`), tabs are All | Movies | TV Shows (Anime pruned).
    drainAll(&app);
    app.openDrawer();
    app.drawer_idx = lib_idx;
    app.onDpad(.select);
    try t.expectEqual(types.Section.library, app.section);
    try t.expectEqual(@as(usize, 3), app.topTabCount());
    try t.expectEqualStrings("All", app.topTabLabelAt(0));
    try t.expectEqualStrings("Movies", app.topTabLabelAt(1));
    try t.expectEqualStrings("TV Shows", app.topTabLabelAt(2));
    try t.expect(app.hasLibrarySortControl());
    try t.expectEqual(types.LibrarySort.recent, app.library_sort);
    try t.expect(!app.library_sort_focused);

    {
        const cmd = popLastFeedCommand(&app).?;
        defer t.allocator.free(cmd);
        try t.expect(std.mem.find(u8, cmd, "\"feed\":\"library:all\"") != null);
    }

    // Hide watched never removes watched titles inside Library.
    app.hide_watched = true;
    try app.setFeedJson(LIBRARY_ALL_FEED_JSON, false);
    try t.expectEqual(@as(usize, 2), app.gridCount());

    // Arrow right across Movies -> TV Shows -> sort pill (without flipping sort yet).
    app.focus_zone = .top_tabs;
    app.onDpad(.right);
    try t.expectEqual(@as(usize, 1), app.activeTopTabIndex());
    app.onDpad(.right);
    try t.expectEqual(@as(usize, 2), app.activeTopTabIndex());
    try t.expect(!app.library_sort_focused);
    drainAll(&app);
    app.onDpad(.right);
    try t.expect(app.library_sort_focused);
    try t.expectEqual(@as(usize, 2), app.activeTopTabIndex());
    try t.expectEqual(types.LibrarySort.recent, app.library_sort);

    // OK on sort pill flips to A-Z and fetches `library:tv:az`.
    app.onDpad(.select);
    try t.expectEqual(types.LibrarySort.az, app.library_sort);
    try t.expect(app.library_sort_focused);
    {
        const cmd = popLastFeedCommand(&app).?;
        defer t.allocator.free(cmd);
        try t.expect(std.mem.find(u8, cmd, "\"feed\":\"library:tv:az\"") != null);
    }

    // Pointer click on sort pill flips back to Recent (`library:tv`).
    drainAll(&app);
    try t.expect(pointer.handle(&app, .click, .top_tabs, app.topTabCount()));
    try t.expectEqual(types.LibrarySort.recent, app.library_sort);
    {
        const cmd = popLastFeedCommand(&app).?;
        defer t.allocator.free(cmd);
        try t.expect(std.mem.find(u8, cmd, "\"feed\":\"library:tv\"") != null);
    }

    // Left from sort pill returns focus to the active tab without changing it.
    app.library_sort_focused = true;
    app.onDpad(.left);
    try t.expect(!app.library_sort_focused);
    try t.expectEqual(@as(usize, 2), app.activeTopTabIndex());

    // Switching to a restricted profile without library access exits Library cleanly.
    try app.setDiscoveryJson(STREAMING_ONLY_DISCOVERY_JSON);
    try t.expectEqual(types.Section.movies, app.section);
    try t.expect(!app.library_enabled);
}

test "library-only Brain lands directly on Library All on day 1 and Continue Watching when in progress" {
    const t = std.testing;
    // Case 1: Empty home -> lands on Library > All, focuses grid once feed arrives.
    {
        var app = AppState.init(t.allocator);
        defer app.deinit();

        try app.setHomeJson(
            \\{"rails":[
            \\  {"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[]},
            \\  {"id":"continue-tv","section":"tv","title":"Continue Watching","card_style":"landscape","items":[]}
            \\]}
        );
        try app.setDiscoveryJson(LIBRARY_ONLY_DISCOVERY_JSON);

        try t.expectEqual(types.Section.library, app.section);
        try t.expectEqual(@as(usize, 4), app.topTabCount()); // Continue Watching | All | Movies | TV Shows
        try t.expectEqualStrings("Continue Watching", app.topTabLabelAt(0));
        try t.expectEqualStrings("All", app.topTabLabelAt(1));
        try t.expectEqual(@as(usize, 1), app.activeTopTabIndex()); // lands on All because CW is empty
        try t.expect(app.hasLibrarySortControl());

        try app.setFeedJson(LIBRARY_ALL_FEED_JSON, false);
        try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
        try t.expectEqual(@as(usize, 2), app.gridCount());
    }

    // Case 2: In-progress items exist -> lands on Library > Continue Watching (combined landscape rail, sorted newest first).
    {
        var app = AppState.init(t.allocator);
        defer app.deinit();

        try app.setHomeJson(
            \\{"rails":[
            \\  {"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
            \\    {"id":"movie:1","kind":"movie","title":"Older Film","year":2021,"progress":{"percent":40,"last_played":"2026-12-28T10:00:00Z"}}
            \\  ]},
            \\  {"id":"continue-tv","section":"tv","title":"Continue Watching","card_style":"landscape","items":[
            \\    {"id":"series:2","kind":"series","title":"Newer Show","year":2024,"progress":{"percent":25,"last_played":"2026-12-28T12:00:00Z"}}
            \\  ]}
            \\]}
        );
        try app.setDiscoveryJson(LIBRARY_ONLY_DISCOVERY_JSON);

        try t.expectEqual(types.Section.library, app.section);
        try t.expectEqual(@as(usize, 0), app.activeTopTabIndex()); // Continue Watching
        try t.expect(app.isLandscapeMode());
        try t.expect(!app.hasLibrarySortControl()); // no sort pill on Continue Watching
        try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
        try t.expectEqual(@as(usize, 2), app.gridCount());
        const rail = app.activeRail().?;
        try t.expectEqualStrings("series:2", rail.items[0].id);
        try t.expectEqualStrings("movie:1", rail.items[1].id);
    }
}

test "Library OK opens episodes for matched series, direct-plays unmatched local files, retries failed feeds, and handles discovery-before-home" {
    const t = std.testing;

    // 1. Discovery arriving BEFORE Home (real Android/webOS boot order) waits for Home before landing.
    {
        var app = AppState.init(t.allocator);
        defer app.deinit();

        try app.setDiscoveryJson(LIBRARY_ONLY_DISCOVERY_JSON);
        // Has not prematurely landed on Library > All before Home arrives.
        try t.expectEqual(types.Section.movies, app.section);

        try app.setHomeJson(
            \\{"rails":[
            \\  {"id":"continue-tv","section":"tv","title":"Continue Watching","card_style":"landscape","items":[
            \\    {"id":"series:2","kind":"series","title":"Newer Show","year":2024,"progress":{"percent":25,"last_played":"2026-12-28T12:00:00Z"}}
            \\  ]}
            \\]}
        );
        try t.expectEqual(types.Section.library, app.section);
        try t.expectEqual(@as(usize, 0), app.activeTopTabIndex()); // Continue Watching
        try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);

        // OK on resumable series in Library > Continue Watching opens Resume prompt (not Series Detail).
        drainAll(&app);
        app.onDpad(.select);
        try t.expect(app.resume_prompt.open);
        try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
        app.onDpad(.back); // close resume prompt
        try t.expect(!app.resume_prompt.open);

        // Removing the sole item from Library > Continue Watching clamps focus out of empty grid.
        try app.setHistoryActionJson(
            \\{"action":"remove","ok":true,"media_id":"series:2","removed_rows":1}
        );
        try t.expectEqual(@as(usize, 0), app.gridCount());
        try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);

        // Switch to All, fail feed, press Down -> must retry `library:all` even while `self.tab == .continue_watching`.
        app.onDpad(.right); // All
        drainAll(&app);
        app.onFeedFailed();
        app.onDpad(.down);
        {
            const retry_cmd = popLastFeedCommand(&app).?;
            defer t.allocator.free(retry_cmd);
            try t.expect(std.mem.find(u8, retry_cmd, "\"feed\":\"library:all\"") != null);
        }

        // Load matched series + unmatched local episode in Library > All.
        try app.setFeedJson(
            \\{"feed":"library:all","title":"My Library","section":"library","page":1,"has_more":false,"items":[
            \\  {"id":"series:95396","kind":"series","title":"Severance","year":2022},
            \\  {"id":"local:f-ep1","kind":"series","title":"Home Clips S01E01"}
            \\]}
        , false);
        app.focus_zone = .content_grid;
        app.focused_item_idx = 0;

        // OK on matched series opens Series Detail (not play_media!).
        drainAll(&app);
        app.onDpad(.select);
        try t.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
        app.onDpad(.back);
        try t.expectEqual(types.ScreenMode.browse, app.screen_mode);

        // OK on unmatched `local:` episode card plays directly (`play_media`).
        app.focused_item_idx = 1;
        drainAll(&app);
        app.onDpad(.select);
        var saw_local_play = false;
        while (app.popCommand()) |cmd| {
            defer t.allocator.free(cmd);
            if (std.mem.find(u8, cmd, "\"cmd\":\"play_media\"") != null) saw_local_play = true;
        }
        try t.expect(saw_local_play);
        try t.expectEqual(types.ScreenMode.browse, app.screen_mode);

        // Removing the active TV Shows tab on discovery refresh reanchors to All and refetches `library:all`.
        app.focus_zone = .top_tabs;
        app.setTopTabIndex(3); // TV Shows
        drainAll(&app);
        try app.setDiscoveryJson(
            \\{"categories":[],"library":{"enabled":true,"library_only":true,"sections":["movies"]}}
        );
        try t.expectEqual(AppState.LibraryTabKind.all, app.activeLibraryTabKind());
        {
            const reanchor_cmd = popLastFeedCommand(&app).?;
            defer t.allocator.free(reanchor_cmd);
            try t.expect(std.mem.find(u8, reanchor_cmd, "\"feed\":\"library:all\"") != null);
        }

        // Same-viewer discovery refresh (e.g. policy_rev edit) reloads active Library feed even when All survives.
        drainAll(&app);
        try app.setDiscoveryJson(
            \\{"categories":[],"library":{"enabled":true,"library_only":true,"sections":["movies"]}}
        );
        {
            const policy_refresh_cmd = popLastFeedCommand(&app).?;
            defer t.allocator.free(policy_refresh_cmd);
            try t.expect(std.mem.find(u8, policy_refresh_cmd, "\"feed\":\"library:all\"") != null);
        }

        // OK on `local:` card WITH `work_id > 0` opens series (`load_work`), while unmatched `adapter:` plays directly.
        try app.setFeedJson(
            \\{"feed":"library:all","title":"My Library","section":"library","page":1,"has_more":false,"items":[
            \\  {"id":"local:f-an1","kind":"anime","title":"Matched Anime","work_id":77,"overview":""},
            \\  {"id":"adapter:wd-e1","kind":"series","title":"WebDAV Ep1","overview":""}
            \\]}
        , false);
        app.focus_zone = .content_grid;
        app.focused_item_idx = 0;
        drainAll(&app);
        app.onDpad(.select);
        try t.expectEqual(types.ScreenMode.series_detail, app.screen_mode);
        var saw_load_work = false;
        while (app.popCommand()) |cmd| {
            defer t.allocator.free(cmd);
            if (std.mem.find(u8, cmd, "\"cmd\":\"load_work\"") != null and
                std.mem.find(u8, cmd, "\"work_id\":77") != null) saw_load_work = true;
        }
        try t.expect(saw_load_work);
        // Same-viewer discovery refresh while Series Detail is open invalidates the cached Library
        // feed so pressing Back reloads `library:all` instead of showing stale pre-policy cards.
        try app.setDiscoveryJson(
            \\{"categories":[],"library":{"enabled":true,"library_only":true,"sections":["movies"]}}
        );
        try t.expect(app.feed == null);
        try t.expect(app.browse_feed_stale);
        drainAll(&app);
        app.onDpad(.back);
        try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
        {
            const back_reload_cmd = popLastFeedCommand(&app).?;
            defer t.allocator.free(back_reload_cmd);
            try t.expect(std.mem.find(u8, back_reload_cmd, "\"feed\":\"library:all\"") != null);
        }
        // Re-seed feed so the subsequent adapter direct-play check has item 1 in the grid.
        try app.setFeedJson(
            \\{"feed":"library:all","title":"My Library","section":"library","page":1,"has_more":false,"items":[
            \\  {"id":"local:f-an1","kind":"anime","title":"Matched Anime","work_id":77,"overview":""},
            \\  {"id":"adapter:wd-e1","kind":"series","title":"WebDAV Ep1","overview":""}
            \\]}
        , false);
        app.focus_zone = .content_grid;
        app.focused_item_idx = 1;
        drainAll(&app);
        app.onDpad(.select);
        var saw_adapter_play = false;
        while (app.popCommand()) |cmd| {
            defer t.allocator.free(cmd);
            if (std.mem.find(u8, cmd, "\"cmd\":\"play_media\"") != null) saw_adapter_play = true;
        }
        try t.expect(saw_adapter_play);
        try t.expectEqual(types.ScreenMode.browse, app.screen_mode);

        // Switching from a library-only viewer who was on Movies > Genres still resets `self.tab`
        // so the next library-only viewer lands in Library instead of stranding in Movies > Genres.
        app.section = .movies;
        app.tab = .genres;
        try app.setHistoryActionJson(
            \\{"action":"profiles","ok":true,"active_id":"profile:lib2","profiles":[{"id":"profile:lib2","name":"Lib 2"}]}
        );
        try t.expect(app.tab == .continue_watching);
        try app.setDiscoveryJson(
            \\{"categories":[],"library":{"enabled":true,"library_only":true,"sections":["movies"]}}
        );
        try app.setHomeJson(
            \\{"rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[]}]}
        );
        try t.expectEqual(types.Section.library, app.section);

        // Profile switch (`resetViewer`) clears stale library_only flags so a hybrid viewer does not land in Library.
        try app.setHistoryActionJson(
            \\{"action":"profiles","ok":true,"active_id":"profile:hybrid","profiles":[{"id":"profile:hybrid","name":"Hybrid"}]}
        );
        try t.expect(!app.library_enabled);
        try t.expect(!app.library_only);
        try app.setHomeJson(
            \\{"rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[]}]}
        );
        try t.expectEqual(types.Section.movies, app.section);
    }
}

fn expectQueued(app: *AppState, needle: []const u8) !void {
    var found = false;
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.find(u8, cmd, needle) != null) found = true;
    }
    if (!found) std.debug.print("missing queued command containing {s}\n", .{needle});
    try std.testing.expect(found);
}

fn landOnLibraryAll(app: *AppState) !void {
    try app.setHomeJson(
        \\{"rails":[{"id":"continue-movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[]}]}
    );
    try app.setDiscoveryJson(LIBRARY_ONLY_DISCOVERY_JSON);
    try std.testing.expectEqual(AppState.LibraryTabKind.all, app.activeLibraryTabKind());
}

test "Library sort persists like Poster size: toggle asks the shell to store it, settings hydrate it, viewer switches keep it, reset restores Recent (#156)" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();

    // Boot: the shell hydrates the stored sort before Brain data arrives; unknown values are ignored.
    try t.expectEqual(types.LibrarySort.recent, app.library_sort);
    try app.setSettingsJson("{\"library_sort\":\"az\",\"poster_size\":\"compact\"}");
    try t.expectEqual(types.LibrarySort.az, app.library_sort);
    try app.setSettingsJson("{\"library_sort\":\"sideways\"}");
    try t.expectEqual(types.LibrarySort.az, app.library_sort);

    // The first Library feed already uses the stored order.
    try landOnLibraryAll(&app);
    {
        const cmd = popLastFeedCommand(&app).?;
        defer t.allocator.free(cmd);
        try t.expect(std.mem.find(u8, cmd, "\"feed\":\"library:all:az\"") != null);
    }
    try app.setFeedJson(
        \\{"feed":"library:all:az","title":"My Library","section":"library","page":1,"has_more":false,"items":[
        \\  {"id":"movie:438631","kind":"movie","title":"Dune","year":2021}
        \\]}
    , false);

    // Toggling emits the persistence command alongside the refetch.
    drainAll(&app);
    app.toggleLibrarySort();
    try t.expectEqual(types.LibrarySort.recent, app.library_sort);
    try expectQueued(&app, "{\"cmd\":\"set_library_sort\",\"sort\":\"recent\"}");
    app.toggleLibrarySort();
    try t.expectEqual(types.LibrarySort.az, app.library_sort);
    try expectQueued(&app, "{\"cmd\":\"set_library_sort\",\"sort\":\"az\"}");

    // A settings payload that changes the sort while the wall is on screen refetches it.
    try app.setSettingsJson("{\"library_sort\":\"recent\"}");
    {
        const cmd = popLastFeedCommand(&app).?;
        defer t.allocator.free(cmd);
        try t.expect(std.mem.find(u8, cmd, "\"feed\":\"library:all\"") != null);
    }
    // Re-sending the same stored value (every settings sync does) is a no-op.
    drainAll(&app);
    try app.setSettingsJson("{\"library_sort\":\"recent\"}");
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));
    app.toggleLibrarySort();
    drainAll(&app);

    // Switching viewers keeps this TV's sort, exactly like Poster size.
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"household","profiles":[{"id":"household","name":"Everyone"},{"id":"person:1","name":"Alex"}]}
    );
    try app.setHistoryActionJson(
        \\{"action":"profiles","ok":true,"active_id":"person:1","profiles":[{"id":"household","name":"Everyone"},{"id":"person:1","name":"Alex"}]}
    );
    try t.expectEqual(types.LibrarySort.az, app.library_sort);
    try t.expectEqual(types.PosterSize.compact, app.poster_size);

    // Reset settings restores Recent alongside Poster size; the shell clears both on `reset_settings`.
    drainAll(&app);
    app.resetAllSettings();
    try t.expectEqual(types.LibrarySort.recent, app.library_sort);
    try t.expectEqual(types.PosterSize.regular, app.poster_size);
    try expectQueued(&app, "{\"cmd\":\"reset_settings\"}");
}

test "Browse OK hint names what OK does: unmatched local and adapter series cards say Play, matched series say Episodes (#141)" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try landOnLibraryAll(&app);
    try app.setFeedJson(
        \\{"feed":"library:all","title":"My Library","section":"library","page":1,"has_more":false,"items":[
        \\  {"id":"series:95396","kind":"series","title":"Severance","year":2022},
        \\  {"id":"local:f-ep1","kind":"series","title":"Home Clips S01E01"},
        \\  {"id":"adapter:jf:9","kind":"series","title":"Unmatched Show"},
        \\  {"id":"local:w-7","kind":"series","title":"Matched Local","work_id":7},
        \\  {"id":"movie:438631","kind":"movie","title":"Dune","year":2021}
        \\]}
    , false);
    const expected = [_][]const u8{ "Episodes", "Play", "Play", "Episodes", "Play" };
    const items = app.activeRail().?.items;
    try t.expectEqual(expected.len, items.len);
    for (items, expected) |*it, want| {
        try t.expectEqualStrings(want, AppState.browseOkLabel(it, false));
        // The hint and OK share one rule.
        try t.expectEqual(std.mem.eql(u8, want, "Play"), AppState.selectPlaysDirectly(it, false));
    }
    // Continue Watching always resumes or plays, whatever the card kind.
    try t.expectEqualStrings("Resume", AppState.browseOkLabel(&items[0], true));
}

test "Owned only is a hybrid Library setting and device timing values hydrate and reset" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    app.settings_tab = .system;
    var buf: [state.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    for ([_][]const u8{ STREAMING_ONLY_DISCOVERY_JSON, LIBRARY_ONLY_DISCOVERY_JSON }) |json| {
        try app.setDiscoveryJson(json);
        try t.expect(std.mem.findScalar(types.SettingsRowId, app.settingsRows(&buf), .owned_only) == null);
    }
    try app.setDiscoveryJson(HYBRID_DISCOVERY_JSON);
    const rows = app.settingsRows(&buf);
    const idx = std.mem.findScalar(types.SettingsRowId, rows, .hide_watched).?;
    try t.expectEqual(.owned_only, rows[idx + 1]);
    try t.expect(!app.owned_only);
    app.activateSettingsRow(.owned_only, true);
    try t.expect(app.owned_only);
    try app.setSettingsJson(
        \\{"owned_only":false,"audio_delay_ms":-1000,"frame_rate_delay_secs":8}
    );
    try t.expect(!app.owned_only);
    try t.expectEqual(-500, app.audio_delay_ms);
    try t.expectEqual(8, app.frame_rate_delay_secs);
    try app.setSettingsJson(
        \\{"owned_only":true,"audio_delay_ms":999,"frame_rate_delay_secs":7}
    );
    try t.expectEqual(500, app.audio_delay_ms);
    try t.expectEqual(0, app.frame_rate_delay_secs);
    app.resetAllSettings();
    try t.expect(!app.owned_only);
    try t.expectEqual(0, app.audio_delay_ms);
}
