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

// =============================================================================
// Quick Library filters (#189)
// =============================================================================

const library_filter = @import("library_filter.zig");

const FACETS_ALL =
    \\{"section":"all","genres":["Action","Drama","Noir"],"tags":["Date Night"],
    \\ "sources":[{"id":"local:nas","label":"Living Room NAS"},{"id":"adapter:jf","label":"Jellyfin"}]}
;

const FILTERED_EMPTY_JSON =
    \\{"feed":"library:all","title":"My Library","section":"library","page":1,"has_more":false,"items":[]}
;

fn expectLastFeed(app: *AppState, wants: []const []const u8, never: []const []const u8) !void {
    const cmd = popLastFeedCommand(app) orelse return error.NoFeedRequested;
    defer app.allocator.free(cmd);
    for (wants) |want| {
        if (std.mem.find(u8, cmd, want) == null) {
            std.debug.print("{s} lacks {s}\n", .{ cmd, want });
            return error.TestUnexpectedResult;
        }
    }
    for (never) |no| try std.testing.expect(std.mem.find(u8, cmd, no) == null);
}

/// Library > All with its first page and its facets, focus on the tab.
fn filterableLibrary(app: *AppState) !void {
    try landOnLibraryAll(app);
    try app.setFeedJson(LIBRARY_ALL_FEED_JSON, false);
    try app.setLibraryFacetsJson(FACETS_ALL);
    app.focus_zone = .top_tabs;
    drainAll(app);
}

fn pick(app: *AppState, row: library_filter.Row, i: usize) !void {
    try std.testing.expect(pointer.handle(app, .click, .library_filter, @as(usize, @backingInt(row)) * library_filter.ROW_STRIDE + i));
}

const NO_FILTER = [_][]const u8{ "\"watch\"", "\"genre\"", "\"tag\"", "\"source\"" };

test "Filter pill sits after Sort, opens a D-pad menu, and every pick refetches page 1 with its parameters" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try app.setSettingsJson("{\"library_sort\":\"az\"}");
    try landOnLibraryAll(&app);
    try expectQueued(&app, "{\"cmd\":\"fetch_library_facets\",\"section\":\"all\"}");
    try app.setFeedJson(
        \\{"feed":"library:all:az","title":"My Library","section":"library","page":1,"has_more":true,"items":[
        \\  {"id":"movie:1","kind":"movie","title":"Dune","year":2021}]}
    , false);
    try app.setLibraryFacetsJson(FACETS_ALL);
    app.focus_zone = .top_tabs;

    // All -> Movies -> TV Shows -> Sort -> Filter, and back again on Left.
    app.setTopTabIndex(app.topTabCount() - 1);
    app.onDpad(.right);
    try t.expect(app.library_sort_focused and !app.library_filter_focused);
    app.onDpad(.right);
    try t.expect(!app.library_sort_focused and app.library_filter_focused);
    app.onDpad(.right);
    try t.expect(app.library_filter_focused);
    app.onDpad(.left);
    try t.expect(app.library_sort_focused and !app.library_filter_focused);
    app.onDpad(.left);
    try t.expect(!app.libraryControlFocused());

    app.setTopTabIndex(1); // All
    try app.setLibraryFacetsJson(FACETS_ALL);
    var buf: [32]u8 = undefined;
    const f = &app.library_filter;
    try t.expectEqualStrings("Filter", f.pillLabel(&buf));
    drainAll(&app);
    app.focusLibraryFilterPill();
    app.onDpad(.select);
    try t.expect(app.libraryFiltersOpen());
    try t.expectEqual(types.FocusZone.library_filter, app.focus_zone);
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    // Status > Unwatched. Sort survives, and the wall under the menu is never the unfiltered one.
    app.onDpad(.right);
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));
    app.onDpad(.select);
    try expectLastFeed(&app, &.{ "\"feed\":\"library:all:az\"", "\"page\":1", "\"append\":false", "\"watch\":\"unwatched\"" }, NO_FILTER[1..]);
    try t.expectEqual(@as(usize, 0), app.gridCount());
    try t.expectEqualStrings("Unwatched", f.pillLabel(&buf));
    // OK on what is already in effect asks for nothing.
    app.onDpad(.select);
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    // Genre > Noir, then Source > Jellyfin by pointer.
    app.onDpad(.down);
    try t.expectEqual(library_filter.Row.genre, f.row);
    for (0..5) |_| app.onDpad(.right); // Runs out at the last genre.
    try t.expectEqual(@as(usize, 3), f.focusedIdx());
    app.onDpad(.select);
    try expectLastFeed(&app, &.{ "\"watch\":\"unwatched\"", "\"genre\":\"Noir\"" }, NO_FILTER[2..]);
    try t.expectEqualStrings("2 filters", f.pillLabel(&buf));
    try pick(&app, .source, 2);
    try expectLastFeed(&app, &.{"\"source\":\"adapter:jf\""}, &.{});

    // The next page carries them too.
    try app.setFeedJson(
        \\{"feed":"library:all:az","title":"My Library","section":"library","page":1,"has_more":true,"items":[
        \\  {"id":"movie:1","kind":"movie","title":"Dune","year":2021}]}
    , false);
    drainAll(&app);
    app.onDpad(.back);
    try t.expect(!app.libraryFiltersOpen() and app.library_filter_focused);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    app.onDpad(.down);
    try t.expect(!app.libraryControlFocused() and app.focus_zone == .top_tabs);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.down);
    try expectLastFeed(&app, &.{ "\"page\":2", "\"append\":true", "\"watch\":\"unwatched\"", "\"genre\":\"Noir\"", "\"source\":\"adapter:jf\"" }, &.{});

    // All takes one filter away again; a lone source shows its name, never its id.
    app.openLibraryFilters();
    try pick(&app, .status, 0);
    try pick(&app, .genre, 0);
    try expectLastFeed(&app, &.{"\"source\":\"adapter:jf\""}, NO_FILTER[0..3]);
    try t.expectEqualStrings("Jellyfin", f.pillLabel(&buf));

    // Clear is the last row while anything is filtered, and hands focus back to Status.
    for (0..5) |_| app.onDpad(.down);
    try t.expectEqual(library_filter.Row.clear, f.row);
    app.onDpad(.select);
    try expectLastFeed(&app, &.{"\"feed\":\"library:all:az\""}, &NO_FILTER);
    try t.expectEqual(library_filter.Row.status, f.row);
    try t.expect(app.libraryFiltersOpen() and !f.active());
    try t.expectEqual(@as(usize, 0), f.optionCount(.clear));
}

test "Filter rows with nothing to choose are hidden, and the menu exists only where Sort does" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    try app.setLibraryFacetsJson("{\"section\":\"all\",\"genres\":[],\"tags\":[\"\",\"Cozy\"],\"sources\":[{\"id\":\"local:nas\",\"label\":\"NAS\"}]}");
    const f = &app.library_filter;
    app.openLibraryFilters();
    try t.expectEqual(@as(usize, 0), f.optionCount(.genre));
    try t.expectEqual(@as(usize, 2), f.optionCount(.tag)); // All · Cozy
    try t.expectEqual(@as(usize, 0), f.optionCount(.source)); // one source is the whole Library
    app.onDpad(.down);
    try t.expectEqual(library_filter.Row.tag, f.row);
    app.onDpad(.down);
    try t.expectEqual(library_filter.Row.tag, f.row);
    app.onDpad(.up);
    try t.expectEqual(library_filter.Row.status, f.row);

    // The menu traps the pointer, and hidden or missing options are not there to click.
    try t.expect(!pointer.handle(&app, .click, .top_tabs, 0));
    try t.expect(!pointer.handle(&app, .hover, .library_filter, library_filter.ROW_STRIDE));
    try t.expect(!pointer.handle(&app, .hover, .library_filter, 3));
    try t.expect(!pointer.handle(&app, .hover, .library_filter, 9 * library_filter.ROW_STRIDE));
    try t.expect(pointer.handle(&app, .hover, .library_filter, 2));
    try t.expectEqual(@as(usize, 2), f.focusedIdx());
    app.onDpad(.back);

    // Hover lights the pill without opening it; a click opens it.
    try t.expect(pointer.handle(&app, .hover, .top_tabs, app.topTabCount() + 1));
    try t.expect(app.library_filter_focused and !app.libraryFiltersOpen());
    try t.expect(!pointer.handle(&app, .hover, .top_tabs, app.topTabCount() + 2));
    try t.expect(pointer.handle(&app, .click, .top_tabs, app.topTabCount() + 1));
    try t.expect(app.libraryFiltersOpen());
    app.onDpad(.back);

    // Continue Watching has neither pill, and neither does any other section.
    app.setTopTabIndex(0);
    try t.expect(!app.hasLibrarySortControl());
    try t.expect(!pointer.handle(&app, .click, .top_tabs, app.topTabCount() + 1));
    drainAll(&app);
    app.openLibraryFilters();
    try t.expect(!app.libraryFiltersOpen());
    try t.expectEqual(@as(usize, 0), app.commands.items.len);
}

test "switching Library tabs keeps the picks the new tab has, drops the others, and ignores facets of a tab already left" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    const f = &app.library_filter;
    app.openLibraryFilters();
    try pick(&app, .genre, 3); // Noir
    try pick(&app, .tag, 1); // Date Night
    try pick(&app, .source, 2);
    try t.expectEqualStrings("adapter:jf", f.picked(.source));
    app.onDpad(.back);

    // Movies asks at once, still filtered, and its facets are on their way.
    drainAll(&app);
    app.setTopTabIndex(2);
    try t.expectEqual(library_filter.Scope.movies, f.pending.?);
    try t.expect(f.facets.scope == null);
    try expectLastFeed(&app, &.{ "\"feed\":\"library:movies\"", "\"genre\":\"Noir\"", "\"tag\":\"Date Night\"" }, &.{});
    // Meanwhile the menu still shows what is in effect.
    try t.expectEqual(@as(usize, 2), f.optionCount(.genre));
    try t.expectEqualStrings("Noir", f.optionLabel(.genre, f.selected(.genre)));

    // An empty page is not "no matches" before the facets have had their say.
    try app.setFeedJson("{\"feed\":\"library:movies\",\"title\":\"L\",\"section\":\"library\",\"page\":1,\"has_more\":false,\"items\":[]}", false);
    try t.expect(app.browseWaiting() and !app.libraryFilteredEmpty());

    // All's late facets change nothing.
    try app.setLibraryFacetsJson(FACETS_ALL);
    try t.expectEqual(library_filter.Scope.movies, f.pending.?);
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    // Another spelling of a genre is the same genre. A source is an exact id, and this tab has no such tag.
    try app.setLibraryFacetsJson(
        \\{"section":"movies","genres":["NOIR"],"tags":["Cozy"],"sources":[{"id":"local:nas","label":"NAS"},{"id":"adapter:JF","label":"Jellyfin"}]}
    );
    try t.expectEqualStrings("NOIR", f.picked(.genre));
    try t.expectEqualStrings("", f.picked(.tag));
    try t.expectEqualStrings("", f.picked(.source));
    try expectLastFeed(&app, &.{ "\"feed\":\"library:movies\"", "\"page\":1", "\"genre\":\"NOIR\"" }, NO_FILTER[2..]);

    // Facets that still have every pick reload nothing.
    try app.setLibraryFacetsJson("{\"section\":\"movies\",\"genres\":[\"Noir\"]}");
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    // No answer leaves the pick alone, and opening the menu asks again.
    app.setTopTabIndex(3);
    try t.expectError(error.InvalidLibraryFacets, app.setLibraryFacetsJson("{}"));
    try t.expect(f.pending == null);
    try t.expectEqualStrings("Noir", f.picked(.genre));
    drainAll(&app);
    app.openLibraryFilters();
    try expectQueued(&app, "{\"cmd\":\"fetch_library_facets\",\"section\":\"tv\"}");
    try t.expect(f.pending != null);
    for (0..200) |_| app.update(0.1);
    try t.expect(f.pending == null);
}

test "facets arriving under the open menu keep a valid cursor, and a discovery refresh asks for them again" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    const f = &app.library_filter;
    app.openLibraryFilters();
    try t.expect(f.focus(.source, 2));
    try app.setLibraryFacetsJson("{\"section\":\"all\",\"genres\":[\"Noir\"]}");
    try t.expectEqual(library_filter.Row.status, f.row);
    try t.expectEqual(types.FocusZone.library_filter, app.focus_zone);

    try app.setDiscoveryJson(LIBRARY_ONLY_DISCOVERY_JSON);
    try expectQueued(&app, "\"fetch_library_facets\"");
    try t.expect(app.libraryFiltersOpen());
    try t.expectEqual(types.FocusZone.library_filter, app.focus_zone);

    // Another screen starting a film takes the menu down; stopping lands on the pill.
    app.setPlaybackState(true, false, 0, 100, "Film", "");
    try t.expect(!f.open);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
}

test "filters that match nothing say so, and OK on the tab clears them" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    app.openLibraryFilters();
    try pick(&app, .status, 2);
    try t.expect(!app.libraryFilteredEmpty()); // still on its way
    try app.setFeedJson(FILTERED_EMPTY_JSON, false);
    app.onDpad(.back);
    try t.expectEqualStrings("No titles match these filters", app.libraryEmptyHeadline());
    // The hint is always true of the focused control.
    try t.expectEqualStrings("Press OK to adjust filters.", app.libraryEmptySub());
    app.onDpad(.left);
    try t.expectEqualStrings("Open Filter to adjust or clear them.", app.libraryEmptySub());
    app.onDpad(.left);
    try t.expectEqualStrings("Press OK to clear filters.", app.libraryEmptySub());
    drainAll(&app);
    app.onDpad(.select);
    try expectLastFeed(&app, &.{"\"feed\":\"library:all\""}, &NO_FILTER);
    try t.expect(!app.library_filter.active());

    // An unfiltered Library with nothing in it is a different message.
    try app.setFeedJson(FILTERED_EMPTY_JSON, false);
    try t.expectEqualStrings("Your library is empty", app.libraryEmptyHeadline());
    app.onDpad(.select);
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    // Neither is a failed request.
    app.openLibraryFilters();
    try pick(&app, .status, 1);
    app.onFeedFailed();
    try t.expect(!app.libraryFilteredEmpty());
}

test "filters go with the viewer, with Home, and with the section" {
    const t = std.testing;
    const switches = [_][]const u8{
        \\{"action":"profiles","ok":true,"active_id":"profile:b","profiles":[{"id":"profile:b","name":"B"}]}
        ,
        \\{"action":"profiles","ok":true,"active_id":"guest","profiles":[{"id":"guest","name":"Guest"}]}
        ,
    };
    for (0..4) |case| {
        var app = AppState.init(t.allocator);
        defer app.deinit();
        try filterableLibrary(&app);
        app.openLibraryFilters();
        try pick(&app, .status, 1);
        try pick(&app, .tag, 1);
        switch (case) {
            0, 1 => try app.setHistoryActionJson(switches[case]),
            2 => app.onDpad(.home),
            else => {
                app.onDpad(.back);
                app.openDrawer();
                app.drawer_idx = std.mem.findScalar(types.Section, app.drawerSections(), .movies).?;
                app.onDpad(.select);
                app.openDrawer();
                app.drawer_idx = std.mem.findScalar(types.Section, app.drawerSections(), .library).?;
                app.onDpad(.select);
                app.setTopTabIndex(1);
            },
        }
        try t.expect(!app.library_filter.active() and !app.libraryFiltersOpen() and !app.libraryControlFocused());
        try t.expect(app.library_filter.facets.scope == null);
        try t.expect(app.focus_zone != .library_filter);
        if (case < 2) {
            // The next viewer's Library asks for its own facets and is not filtered.
            try landOnLibraryAll(&app);
        }
        var facets = false;
        while (app.popCommand()) |cmd| {
            defer t.allocator.free(cmd);
            if (std.mem.find(u8, cmd, "fetch_library_facets") != null) facets = true;
        }
        try t.expect(facets);
    }
}

test "a Library filtered by watch state reloads when something was watched, at once or on the way back" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    const changes = [_][]const u8{
        "{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"series:95396\"}",
        "{\"action\":\"external_watched\",\"ok\":true,\"media_id\":\"movie:438631\",\"scope\":\"title\",\"watched\":true}",
        "{\"action\":\"mark_watched\",\"ok\":true,\"media_id\":\"movie:438631\",\"watched\":true}",
        "{\"action\":\"external_remove\",\"ok\":true,\"media_id\":\"movie:438631\"}",
    };
    // Genre alone does not depend on what was watched.
    app.openLibraryFilters();
    try pick(&app, .genre, 1);
    try app.setFeedJson(LIBRARY_ALL_FEED_JSON, false);
    drainAll(&app);
    for (changes) |json| try app.setHistoryActionJson(json);
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    try pick(&app, .status, 1);
    app.onDpad(.back);
    for (changes) |json| {
        try app.setFeedJson(LIBRARY_ALL_FEED_JSON, false);
        drainAll(&app);
        try app.setHistoryActionJson(json);
        // The wall stays until the new page is here.
        try t.expect(app.gridCount() > 0);
        try expectLastFeed(&app, &.{ "\"page\":1", "\"append\":false", "\"watch\":\"unwatched\"", "\"genre\":\"Action\"" }, &.{});
    }
    // A refused mark changed nothing.
    try app.setHistoryActionJson("{\"action\":\"mark_watched\",\"ok\":false,\"media_id\":\"movie:438631\"}");
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    // Under Details it waits for the way back.
    try app.setFeedJson(LIBRARY_ALL_FEED_JSON, false);
    app.onDpad(.down); // the pill, the tab, the wall
    app.onDpad(.down);
    app.onDpad(.long_select);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    drainAll(&app);
    try app.setHistoryActionJson(changes[0]);
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));
    app.onDpad(.back);
    try expectLastFeed(&app, &.{"\"watch\":\"unwatched\""}, &.{});

    // So does playing something from the wall.
    try app.setFeedJson(LIBRARY_ALL_FEED_JSON, false);
    app.setPlaybackState(true, false, 0, 100, "Dune", "");
    try app.setHistoryActionJson(changes[0]);
    drainAll(&app);
    app.setPlaybackState(false, false, 0, 0, "", "");
    try expectLastFeed(&app, &.{"\"watch\":\"unwatched\""}, &.{});
    try t.expect(!app.browse_feed_stale);
}

test "facet values are escaped into the command, never cut short, and compared across case and script" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    const long: [library_filter.VALUE_BYTES + 1]u8 = @splat('x');
    var wide: [6 * library_filter.VALUE_BYTES]u8 = undefined; // 256 control bytes, six on the wire each
    for (0..library_filter.VALUE_BYTES) |i| @memcpy(wide[i * 6 ..][0..6], "\\u0001");
    const json = try std.fmt.allocPrint(t.allocator, "{{\"section\":\"all\",\"genres\":[\"{s}\",\"{s}\",7],\"tags\":[\"R&B \\\"Live\\\"\",\"{s}\"],\"sources\":null}}", .{ long, wide, wide });
    defer t.allocator.free(json);
    try app.setLibraryFacetsJson(json);
    const f = &app.library_filter;
    try t.expectEqual(@as(usize, 2), f.optionCount(.genre)); // the overlong one is not offered
    app.openLibraryFilters();
    try pick(&app, .tag, 1);
    try expectLastFeed(&app, &.{"\"tag\":\"R&B \\\"Live\\\"\""}, &.{});
    // The longest values there can be still fit the command.
    try pick(&app, .genre, 1);
    try pick(&app, .tag, 2);
    try expectLastFeed(&app, &.{ "\"genre\":", "\"tag\":" }, &.{});

    try t.expectError(error.InvalidLibraryFacets, app.setLibraryFacetsJson("{\"section\":\"wrestling\",\"genres\":[\"x\"]}"));
    try t.expect(if (app.setLibraryFacetsJson("")) |_| false else |_| true);

    try t.expect(library_filter.sameLabel("Épouvante", "éPOUVANTE"));
    try t.expect(library_filter.sameLabel("ФАНТАСТИКА", "фантастика"));
    try t.expect(library_filter.sameLabel("ΔΡΆΜΑ"[0..4], "δρ"));
    try t.expect(!library_filter.sameLabel("Noir", "Noirs"));
    try t.expect(!library_filter.sameLabel("Drama", "Dramb"));
    try t.expect(!library_filter.sameLabel("×", "÷"));
}

test "the D-pad reaches Sort and Filter from any Library tab without leaving it" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try app.setDiscoveryJson(
        \\{"categories":[],"library":{"enabled":true,"library_only":false,"sections":["movies","tv","anime"]}}
    );
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(types.Section, app.drawerSections(), .library).?;
    app.onDpad(.select);
    try t.expectEqual(types.FocusZone.top_tabs, app.focus_zone);
    for (0..app.topTabCount()) |tab| {
        if (tab > 0) app.onDpad(.right);
        try t.expectEqual(tab, app.activeTopTabIndex());
        drainAll(&app);
        app.onDpad(.up);
        try t.expect(app.library_sort_focused and !app.library_filter_focused);
        app.onDpad(.right);
        try t.expect(!app.library_sort_focused and app.library_filter_focused);
        app.onDpad(.up); // nothing above
        app.onDpad(.left);
        try t.expect(app.library_sort_focused and !app.library_filter_focused);
        app.onDpad(.down);
        try t.expect(!app.libraryControlFocused());
        app.onDpad(.up);
        app.onDpad(.right);
        app.onDpad(.down);
        try t.expect(!app.libraryControlFocused() and app.focus_zone == .top_tabs);
        try t.expectEqual(tab, app.activeTopTabIndex());
        try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app)); // the tab was never left
    }

    // Movies, with TV Shows and Anime after it: its own genres are there to pick.
    app.onDpad(.left);
    app.onDpad(.left);
    try t.expectEqualStrings("Movies", app.topTabLabelAt(app.activeTopTabIndex()));
    try app.setLibraryFacetsJson("{\"section\":\"movies\",\"genres\":[\"Film Noir\"]}");
    app.onDpad(.up);
    app.onDpad(.right);
    app.onDpad(.select);
    try t.expect(app.libraryFiltersOpen());
    app.onDpad(.down);
    app.onDpad(.right);
    drainAll(&app);
    app.onDpad(.select);
    try expectLastFeed(&app, &.{ "\"feed\":\"library:movies\"", "\"genre\":\"Film Noir\"" }, &.{});

    // No pills, nothing to go up to.
    app.onDpad(.back);
    app.onDpad(.home);
    app.focus_zone = .top_tabs;
    app.onDpad(.up);
    try t.expect(!app.libraryControlFocused());
}

test "an answer to an older feed request never lands under a newer filter, page or failure alike" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    app.openLibraryFilters();
    try pick(&app, .genre, 1);
    const old = app.feed_gen;
    // The shell has the page of the first pick before it has seen the second pick's request.
    try pick(&app, .status, 1);
    try t.expect(app.feed_gen != old);
    var want: [24]u8 = undefined;
    try expectLastFeed(&app, &.{try std.fmt.bufPrint(&want, "\"gen\":{d}", .{app.feed_gen})}, &.{});
    try app.answerFeed(LIBRARY_ALL_FEED_JSON, false, old);
    try app.answerFeed("", false, old); // Android reports a failure as an empty body
    app.failFeed(old);
    try t.expect(app.feed_loading and !app.feed_failed);
    try t.expectEqual(@as(usize, 0), app.gridCount());

    try app.answerFeed(
        \\{"feed":"library:all","title":"L","section":"library","page":1,"has_more":true,"items":[{"id":"movie:1","kind":"movie","title":"Dune"}]}
    , false, app.feed_gen);
    try t.expect(!app.feed_loading);
    try t.expectEqual(@as(usize, 1), app.gridCount());

    // The next page answers the same first page, and is late once that is replaced.
    app.onDpad(.back);
    app.onDpad(.down);
    app.onDpad(.down);
    drainAll(&app);
    app.onDpad(.down);
    const page = app.feed_gen;
    try expectLastFeed(&app, &.{ "\"append\":true", try std.fmt.bufPrint(&want, "\"gen\":{d}", .{page}) }, &.{});
    app.clearLibraryFilters();
    try app.answerFeed(LIBRARY_ALL_FEED_JSON, true, page);
    try t.expect(app.feed_loading);
    try t.expectEqual(@as(usize, 0), app.gridCount());

    // Nor does the previous viewer's page answer for the next one.
    const before = app.feed_gen;
    try app.setHistoryActionJson("{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"profile:b\",\"profiles\":[{\"id\":\"profile:b\",\"name\":\"B\"}]}");
    try t.expect(app.feed_gen != before);
}

test "a filtered page that fails takes the old wall with it; a failed next page does not" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);

    // Nothing is filtered: the wall is still right, if not fresh.
    try app.setDiscoveryJson(LIBRARY_ONLY_DISCOVERY_JSON);
    try t.expect(app.feed_loading);
    app.onFeedFailed();
    try t.expectEqual(@as(usize, 2), app.gridCount());

    app.openLibraryFilters();
    try pick(&app, .status, 1);
    const two_of_many = try std.mem.replaceOwned(u8, t.allocator, LIBRARY_ALL_FEED_JSON, "\"has_more\": false", "\"has_more\": true");
    defer t.allocator.free(two_of_many);
    try app.setFeedJson(two_of_many, false);
    app.onDpad(.back);
    app.onDpad(.down);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.content_grid, app.focus_zone);
    app.onDpad(.right);
    try expectLastFeed(&app, &.{"\"append\":true"}, &.{});
    app.onFeedFailed();
    try t.expectEqual(@as(usize, 2), app.gridCount());

    // Something was watched, and the wall without it never came.
    try app.setHistoryActionJson("{\"action\":\"watch_changed\",\"ok\":true,\"media_id\":\"movie:438631\"}");
    try t.expectEqual(@as(usize, 2), app.gridCount());
    app.onFeedFailed();
    try t.expectEqual(@as(usize, 0), app.gridCount());
    try t.expect(app.feed_failed and !app.feed_has_more and !app.libraryFilteredEmpty());
    // The next move asks again.
    drainAll(&app);
    app.focus_zone = .top_tabs;
    app.onDpad(.down);
    try expectLastFeed(&app, &.{ "\"page\":1", "\"append\":false", "\"watch\":\"unwatched\"" }, &.{});
}

test "the filtered wall goes with its filters, so coming back never shows it under an idle pill" {
    const t = std.testing;
    for (0..4) |case| {
        var app = AppState.init(t.allocator);
        defer app.deinit();
        try filterableLibrary(&app);
        app.openLibraryFilters();
        try pick(&app, .genre, 1);
        try app.setFeedJson(
            \\{"feed":"library:all","title":"L","section":"library","page":1,"has_more":true,"items":[{"id":"movie:1","kind":"movie","title":"Dune"}]}
        , false);
        app.onDpad(.back);
        switch (case) {
            0 => app.onDpad(.home),
            1 => {
                app.openDrawer();
                app.drawer_idx = std.mem.findScalar(types.Section, app.drawerSections(), .movies).?;
                app.onDpad(.select);
            },
            2 => try app.setHistoryActionJson("{\"action\":\"profiles\",\"ok\":true,\"active_id\":\"guest\",\"profiles\":[{\"id\":\"guest\",\"name\":\"Guest\"}]}"),
            else => try app.setDiscoveryJson(STREAMING_ONLY_DISCOVERY_JSON),
        }
        try t.expect(app.feed == null and !app.feed_has_more);
        if (app.section != .library) {
            try app.setDiscoveryJson(LIBRARY_ONLY_DISCOVERY_JSON);
            app.openDrawer();
            app.drawer_idx = std.mem.findScalar(types.Section, app.drawerSections(), .library).?;
            app.onDpad(.select);
        }
        app.setTopTabIndex(1);
        try t.expectEqual(AppState.LibraryTabKind.all, app.activeLibraryTabKind());
        try t.expectEqual(@as(usize, 0), app.gridCount());
        try t.expect(app.browseWaiting() and !app.library_filter.active());
        try expectLastFeed(&app, &.{"\"feed\":\"library:all\""}, &NO_FILTER);
        // The page that is on its way is the reload; Details must not ask for another.
        try t.expect(!app.browse_feed_stale);
    }
}

test "losing the lists under the open menu puts the cursor on an option that is there" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    const f = &app.library_filter;
    app.setTopTabIndex(2);
    try app.setLibraryFacetsJson("{\"section\":\"movies\",\"genres\":[\"Action\",\"Drama\",\"Noir\"],\"tags\":[\"Cozy\"]}");
    app.openLibraryFilters();
    try pick(&app, .genre, 3); // Noir
    try t.expect(f.focus(.genre, 1));

    // The Brain no longer has films: the tab becomes another one, and its lists are on their way.
    const SHOWS_ONLY =
        \\{"categories":[],"library":{"enabled":true,"library_only":true,"sections":["tv"]}}
    ;
    try app.setDiscoveryJson(SHOWS_ONLY);
    try t.expect(app.libraryFiltersOpen() and f.facets.scope == null);
    try t.expectEqual(library_filter.Row.genre, f.row);
    try t.expectEqual(f.selected(.genre), f.focusedIdx());
    drainAll(&app);
    app.onDpad(.select);
    try t.expectEqualStrings("Noir", f.picked(.genre));
    try t.expectEqual(@as(?[:0]u8, null), popLastFeedCommand(&app));

    // A row with nothing picked goes with its list.
    var other = AppState.init(t.allocator);
    defer other.deinit();
    try filterableLibrary(&other);
    other.setTopTabIndex(2);
    try other.setLibraryFacetsJson("{\"section\":\"movies\",\"tags\":[\"Cozy\"]}");
    other.openLibraryFilters();
    try t.expect(other.library_filter.focus(.tag, 1));
    try other.setDiscoveryJson(SHOWS_ONLY);
    try t.expectEqual(library_filter.Row.status, other.library_filter.row);
}

test "taking off a pick its list does not have leaves the row it was alone on" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    const f = &app.library_filter;
    app.openLibraryFilters();
    try pick(&app, .tag, 1);
    app.onDpad(.back);
    app.setTopTabIndex(2); // no lists yet: the Tag row is All and the pick
    app.openLibraryFilters();
    try t.expectEqual(@as(usize, 2), f.optionCount(.tag));
    try pick(&app, .tag, 0);
    try t.expectEqual(@as(usize, 0), f.optionCount(.tag));
    try t.expectEqual(library_filter.Row.status, f.row);
    app.onDpad(.right);
    try t.expectEqual(@as(usize, 1), f.focusedIdx());
}

test "Continue Watching does not wait for the facets of the tab before it" {
    const t = std.testing;
    var app = AppState.init(t.allocator);
    defer app.deinit();
    try filterableLibrary(&app);
    app.setTopTabIndex(2);
    try t.expect(app.library_filter.pending != null);
    app.setTopTabIndex(0);
    try t.expectEqual(@as(?library_filter.Scope, null), app.libraryScope());
    try t.expect(app.library_filter.pending == null);
}
