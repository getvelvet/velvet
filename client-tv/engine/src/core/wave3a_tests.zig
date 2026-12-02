//! Wave 3A: Connection Strip, Connection Wall and its back trail, Entity Hops, and Tonight's
//! Screening Plan (Lights out + the frozen Ends Before budget).
const std = @import("std");
const types = @import("types.zig");
const json_parse = @import("json_parse.zig");
const state = @import("state.zig");

const t = std.testing;

fn drain(app: *state.AppState) void {
    while (app.popCommand()) |c| app.allocator.free(c);
}

/// Pops commands until one contains `needle` (earlier ones are dropped).
fn expectCmd(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.indexOf(u8, cmd, needle) != null) return;
    }
    std.debug.print("expected a command containing {s}\n", .{needle});
    return error.ExpectedCommand;
}

fn expectNoCmd(app: *state.AppState, needle: []const u8) !void {
    while (app.popCommand()) |cmd| {
        defer app.allocator.free(cmd);
        if (std.mem.indexOf(u8, cmd, needle) != null) {
            std.debug.print("unexpected command {s}\n", .{cmd});
            return error.UnexpectedCommand;
        }
    }
}

const FILM =
    \\{"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"runtime_mins":166,
    \\ "director":"Denis Villeneuve","overview":"","trailer_youtube_key":"k"}
;

const CONNECTIONS =
    \\{"media_id":"movie:693134","connections":[
    \\ {"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve","titles":6},
    \\ {"role":"scored_by","kind":"person","id":"tmdb:person:947","name":"Hans Zimmer","titles":3},
    \\ {"role":"produced_by","kind":"studio","id":"tmdb:company:923","name":"Legendary Pictures","titles":3},
    \\ {"role":"in_collection","kind":"collection","id":"tmdb:collection:726871","name":"Dune","titles":3},
    \\ {"role":"shot_by","kind":"person","id":"tmdb:person:1","name":"Lonely","titles":1}]}
;

fn wallJson(comptime role: []const u8, comptime id: []const u8, comptime name: []const u8, comptime items: []const u8) []const u8 {
    return "{\"role\":\"" ++ role ++ "\",\"kind\":\"person\",\"id\":\"" ++ id ++ "\",\"name\":\"" ++ name ++
        "\",\"total\":3,\"watched\":1,\"enriched\":false,\"items\":[" ++ items ++ "]}";
}

const VILLENEUVE_ITEMS =
    \\{"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"overview":""},
    \\{"id":"movie:438631","kind":"movie","title":"Dune","year":2021,"overview":""},
    \\{"id":"movie:329865","kind":"movie","title":"Arrival","year":2016,"overview":"","runtime_mins":116,
    \\ "progress":{"watched":true,"percent":100,"last_played":"2024-03-09T21:00:00Z"}}
;

/// Opens Detail on Dune: Part Two from a one-item Browse grid and hydrates its strip.
fn openFilmDetail(app: *state.AppState) !void {
    try app.setHomeJson("{\"brain_name\":\"b\",\"rails\":[{\"id\":\"trending_movies\",\"section\":\"movies\",\"card_style\":\"poster\",\"items\":[" ++ FILM ++ "]}]}");
    app.section = .movies;
    app.tab = .trending;
    app.focus_zone = .content_grid;
    app.onDpad(.long_select);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try expectCmd(app, "\"cmd\":\"play_trailer\"");
    app.update(0.016);
    try expectCmd(app, "{\"cmd\":\"load_connections\",\"media_id\":\"movie:693134\"}");
    try app.setConnectionsJson(CONNECTIONS);
}

test "connections payload keeps four high-signal slots and drops single-title nodes" {
    const p = try json_parse.parseConnectionsPayload(t.allocator, CONNECTIONS);
    try t.expectEqualStrings("movie:693134", p.mediaId());
    try t.expectEqual(@as(usize, 4), p.count);
    try t.expectEqual(types.ConnectionRole.directed_by, p.items[0].role);
    try t.expectEqualStrings("DIRECTED BY", p.items[0].role.caption());
    try t.expectEqualStrings("MUSIC BY", p.items[1].role.caption());
    try t.expectEqualStrings("STUDIO", p.items[2].role.caption());
    try t.expectEqualStrings("PART OF", p.items[3].role.caption());
    try t.expectEqualStrings("tmdb:collection:726871", p.items[3].id());
    // Unknown roles and malformed rows never become a slot.
    const junk = try json_parse.parseConnectionsPayload(t.allocator, "{\"media_id\":\"m\",\"connections\":[{\"role\":\"catered_by\",\"kind\":\"person\",\"id\":\"x\",\"name\":\"y\"},{\"role\":\"scored_by\"}]}");
    try t.expectEqual(@as(usize, 0), junk.count);
}

test "media items carry the miniseries run and only the brain's exact 4K label" {
    const json =
        \\{"feed":"tonight:miniseries:tv","title":"x","section":"tv","page":1,"has_more":false,"items":[
        \\ {"id":"series:1","kind":"series","title":"Chernobyl","overview":"","run":{"episodes":5,"total_mins":329,"finished_year":2019}},
        \\ {"id":"movie:2","kind":"movie","title":"A","overview":"","print_ready":"4K ready"},
        \\ {"id":"movie:3","kind":"movie","title":"B","overview":"","print_ready":"yes"}]}
    ;
    var page = try json_parse.parseFeedPage(t.allocator, json);
    defer page.deinit(t.allocator);
    const run = page.items[0].run.?;
    try t.expectEqual(@as(u16, 5), run.episodes);
    try t.expectEqual(@as(u32, 329), run.total_mins);
    try t.expectEqual(@as(?u16, 2019), run.finished_year);
    try t.expect(page.items[1].print_ready);
    try t.expect(!page.items[2].print_ready);
    var copy = try page.items[0].clone(t.allocator);
    defer copy.deinit(t.allocator);
    try t.expectEqual(run, copy.run.?);
}

test "Detail strip: Down from the bottom row or Right from the right column focuses slot 0; Up returns" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openFilmDetail(&app);
    try t.expectEqual(@as(usize, 4), app.detailConnections().len);

    // Play / Choose Source / Trailer: Down, Down lands on the strip from the bottom row.
    app.onDpad(.down);
    try t.expectEqual(@as(usize, 2), app.detail_action_idx);
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.detail_connections, app.focus_zone);
    try t.expectEqual(@as(usize, 0), app.detail_conn_idx);
    app.onDpad(.right);
    app.onDpad(.right);
    try t.expectEqual(@as(usize, 2), app.detail_conn_idx);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    try t.expectEqual(@as(usize, 2), app.detail_action_idx);

    // Right from Choose Source (right column) also steps onto slot 0.
    app.detail_action_idx = 1;
    app.onDpad(.right);
    try t.expectEqual(types.FocusZone.detail_connections, app.focus_zone);
    try t.expectEqual(@as(usize, 0), app.detail_conn_idx);
    app.onDpad(.up);
    try t.expectEqual(@as(usize, 1), app.detail_action_idx);

    // Right from a lone button on an odd last row (Trailer) steps onto the strip too.
    app.detail_action_idx = 2;
    app.onDpad(.right);
    try t.expectEqual(types.FocusZone.detail_connections, app.focus_zone);
    try t.expectEqual(@as(usize, 0), app.detail_conn_idx);
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    try t.expectEqual(@as(usize, 2), app.detail_action_idx);

    // A late answer for another title is ignored; an empty one sends focus home.
    try app.setConnectionsJson("{\"media_id\":\"movie:1\",\"connections\":[]}");
    try t.expectEqual(@as(usize, 4), app.detailConnections().len);
    app.detail_action_idx = 1;
    app.onDpad(.right);
    try app.setConnectionsJson("{\"media_id\":\"movie:693134\",\"connections\":[]}");
    try t.expectEqual(types.FocusZone.detail_actions, app.focus_zone);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.down);
    try t.expect(app.focus_zone == .detail_actions);
}

test "Connection Wall: video hole first, merge keeps focus, Back trail restores exact focus, Home collapses" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openFilmDetail(&app);
    app.trailer_active = true;
    app.trailer_surface_ready = true;
    drain(&app);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.right); // MUSIC BY
    app.onDpad(.select);
    // The trailer's video hole is torn down before the first wall frame.
    try t.expect(!app.trailer_surface_ready);
    try t.expectEqual(types.ScreenMode.connection_wall, app.screen_mode);
    try expectCmd(&app, "{\"cmd\":\"stop_trailer\"}");
    try expectCmd(&app, "{\"cmd\":\"open_connection\",\"kind\":\"person\",\"id\":\"tmdb:person:947\",\"role\":\"scored_by\",\"name\":\"Hans Zimmer\"}");
    try t.expect(app.detail_item == null);
    try t.expectEqualStrings("Dune: Part Two", app.trailBackLabel().?);
    // Siblings: the other three connections, in strip order.
    const sibs = app.wallSiblings();
    try t.expectEqual(@as(usize, 3), sibs.len);
    try t.expectEqualStrings("Denis Villeneuve", sibs[0].name());
    try t.expectEqualStrings("Dune", sibs[2].name());

    // A stale answer (another node) is dropped; the local answer lands on the originating film.
    try app.setConnectionWallJson(comptime wallJson("directed_by", "tmdb:person:137427", "Denis Villeneuve", VILLENEUVE_ITEMS));
    try t.expect(app.wall.data == null);
    const zimmer_local = comptime wallJson("scored_by", "tmdb:person:947", "Hans Zimmer",
        \\{"id":"movie:438631","kind":"movie","title":"Dune","year":2021,"overview":""},
        \\{"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"overview":""}
    );
    try app.setConnectionWallJson(zimmer_local);
    try t.expectEqualStrings("movie:693134", app.wallFocusedItem().?.id);
    try t.expect(app.wall.isOrigin(app.wallFocusedItem().?));
    app.onDpad(.left); // Dune
    try t.expectEqualStrings("movie:438631", app.wallFocusedItem().?.id);
    // The enriched answer reorders; focus stays on Dune.
    const zimmer_full = comptime wallJson("scored_by", "tmdb:person:947", "Hans Zimmer",
        \\{"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"overview":""},
        \\{"id":"movie:157336","kind":"movie","title":"Interstellar","year":2014,"overview":""},
        \\{"id":"movie:438631","kind":"movie","title":"Dune","year":2021,"overview":""}
    );
    try app.setConnectionWallJson(zimmer_full);
    try t.expectEqual(@as(usize, 2), app.wall.focus_idx);
    try t.expectEqualStrings("movie:438631", app.wallFocusedItem().?.id);

    // Wall → Detail(Dune): Back label names the wall; Back restores the wall on Dune.
    drain(&app);
    app.onDpad(.select);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try t.expectEqualStrings("Dune", app.detail_item.?.title);
    try t.expectEqualStrings("Hans Zimmer", app.trailBackLabel().?);
    app.update(0.016);
    try expectCmd(&app, "{\"cmd\":\"load_connections\",\"media_id\":\"movie:438631\"}");
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.connection_wall, app.screen_mode);
    try t.expectEqualStrings("movie:438631", app.wallFocusedItem().?.id);
    try t.expectEqual(types.FocusZone.wall_grid, app.focus_zone);

    // Back again: Dune: Part Two's Detail with MUSIC BY still focused.
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.detail, app.screen_mode);
    try t.expectEqualStrings("Dune: Part Two", app.detail_item.?.title);
    try t.expectEqual(types.FocusZone.detail_connections, app.focus_zone);
    try t.expectEqual(@as(usize, 1), app.detail_conn_idx);
    try t.expect(app.wall.data == null);
    try t.expect(app.trailBackLabel() == null);

    // Back once more leaves Detail for Browse as before.
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);

    // Home collapses a deep trail.
    try openFilmDetail(&app);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select); // Villeneuve
    try app.setConnectionWallJson(comptime wallJson("directed_by", "tmdb:person:137427", "Denis Villeneuve", VILLENEUVE_ITEMS));
    app.onDpad(.right);
    app.onDpad(.select); // Detail(Dune)
    try t.expectEqual(@as(usize, 2), app.trail_len);
    app.onDpad(.home);
    try t.expectEqual(@as(usize, 0), app.trail_len);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try t.expect(app.detail_item == null and app.wall.data == null);
}

test "Connection Wall: a sibling swaps in place with a crossfade and no trail push" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openFilmDetail(&app);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select); // Villeneuve
    try app.setConnectionWallJson(comptime wallJson("directed_by", "tmdb:person:137427", "Denis Villeneuve", VILLENEUVE_ITEMS));
    for (0..10) |_| app.update(0.05);
    try t.expect(app.wallContentAlpha() > 0.99);
    const trail_before = app.trail_len;
    app.onDpad(.up);
    try t.expectEqual(types.FocusZone.wall_siblings, app.focus_zone);
    drain(&app);
    app.onDpad(.select); // Hans Zimmer
    try expectCmd(&app, "\"id\":\"tmdb:person:947\"");
    try t.expectEqual(trail_before, app.trail_len);
    // The old wall fades out first; an early answer waits for the dip.
    const zimmer = comptime wallJson("scored_by", "tmdb:person:947", "Hans Zimmer",
        \\{"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"overview":""}
    );
    try app.setConnectionWallJson(zimmer);
    try t.expectEqualStrings("Denis Villeneuve", app.wallConn().name());
    app.update(0.07);
    try t.expect(app.wallContentAlpha() < 0.99);
    app.update(0.08);
    app.update(0.0);
    try t.expectEqualStrings("Hans Zimmer", app.wallConn().name());
    for (0..10) |_| app.update(0.05);
    try t.expect(app.wallContentAlpha() > 0.99);
    // The wall we left is now the sibling in that slot: one OK swaps back.
    try t.expectEqualStrings("Denis Villeneuve", app.wallSiblings()[0].name());
    try t.expectEqual(types.FocusZone.wall_siblings, app.focus_zone);
}

test "Connection Wall: needsNextFrame holds through a sibling swap until the new wall settles" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    try openFilmDetail(&app);
    app.onDpad(.down);
    app.onDpad(.down);
    app.onDpad(.select); // Villeneuve
    try app.setConnectionWallJson(comptime wallJson("directed_by", "tmdb:person:137427", "Denis Villeneuve", VILLENEUVE_ITEMS));
    // The fade-in itself asks for frames.
    try t.expect(app.needsNextFrame());
    for (0..200) |_| app.update(0.05);
    try t.expect(app.wallContentAlpha() > 0.99);
    try t.expect(!app.needsNextFrame());

    app.onDpad(.up);
    for (0..50) |_| app.update(0.05);
    try t.expect(!app.needsNextFrame());
    drain(&app);
    app.onDpad(.select); // Hans Zimmer: the old wall starts fading out
    try t.expect(app.needsNextFrame());
    const zimmer = comptime wallJson("scored_by", "tmdb:person:947", "Hans Zimmer",
        \\{"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"overview":""}
    );
    app.update(0.016);
    try t.expect(app.needsNextFrame());
    // An early answer waits in `pending`: the dirty-mode shell must keep drawing the dip.
    try app.setConnectionWallJson(zimmer);
    try t.expect(app.wall.pending != null);
    var frames: usize = 0;
    while (frames < 200) : (frames += 1) {
        if (std.mem.eql(u8, app.wallConn().name(), "Hans Zimmer") and app.wall.content.isSettled() and app.wall.scroll_y.isSettled()) break;
        try t.expect(app.needsNextFrame());
        app.update(0.016);
    }
    try t.expect(frames < 200);
    try t.expect(app.wallContentAlpha() > 0.99);
    try t.expect(!app.wall.swapping);
    try t.expect(!app.needsNextFrame());
}

test "Search Entity Hops ride the lead search rail and open a wall that Back leaves for Search" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    const home =
        \\{"brain_name":"b","rails":[{"id":"search","section":"search","title":"Search: villeneuve","card_style":"poster",
        \\ "entities":[{"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve","titles":6,"label":"Director · Denis Villeneuve — 6 titles"},
        \\  {"role":"produced_by","kind":"studio","id":"tmdb:company:41077","name":"A24","titles":40}],
        \\ "items":[{"id":"movie:329865","kind":"movie","title":"Arrival","overview":""}]}]}
    ;
    app.section = .search;
    @memcpy(app.search_query_buf[0..10], "villeneuve");
    app.search_query_len = 10;
    try app.setHomeJson(home);
    try t.expectEqual(@as(usize, 2), app.searchHops().len);
    app.focus_zone = .search_filters;
    app.onDpad(.down);
    try t.expectEqual(types.FocusZone.search_hops, app.focus_zone);
    drain(&app);
    app.onDpad(.select);
    try t.expectEqual(types.ScreenMode.connection_wall, app.screen_mode);
    try expectCmd(&app, "\"name\":\"Denis Villeneuve\"");
    try t.expectEqual(@as(usize, 0), app.wallSiblings().len);
    try t.expect(app.trailBackLabel() == null);
    app.onDpad(.back);
    try t.expectEqual(types.ScreenMode.browse, app.screen_mode);
    try t.expectEqual(types.FocusZone.search_hops, app.focus_zone);
}

test "Lights out budget mirrors velvet_proto: margin, 5-minute buckets, midnight, too late" {
    const L = types.LightsOut;
    try t.expectEqual(@as(?u16, 120), L.p1100.budget(20 * 60 + 47));
    try t.expectEqual(@as(?u16, 170), L.midnight.budget(21 * 60));
    try t.expectEqual(@as(?u16, null), L.p1100.budget(22 * 60 + 40));
    try t.expectEqual(@as(?u16, null), L.p1100.budget(23 * 60 + 30));
    // 00:15 is still this evening; midnight lights out has already passed.
    try t.expectEqual(@as(?u16, null), L.midnight.budget(15));
    try t.expectEqual(@as(?u16, 600), L.midnight.budget(5 * 60));
    try t.expectEqual(L.p1130, L.fromMins(1410).?);
    try t.expect(L.fromMins(1400) == null);
}

test "Tonight: Ends Before asks for the TV's frozen budget and holds it while the grid has focus" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    app.clock.setFixed(20, 47);
    app.section = .movies;
    app.tab = .lists;
    app.list_idx = 0; // builtin catalog: Ends Before leads Movies › Lists
    app.focus_zone = .category_strip;
    var buf: [96]u8 = undefined;
    try t.expectEqualStrings("tonight:fits:movies:120", app.desiredFeedKey(&buf));
    try t.expectEqual(state.TonightLens.ends_before, app.tonightLens());
    try t.expectEqualStrings("Ends Before 11 PM", app.categoryLabel(app.selectedCategory(.lists).?));
    app.update(0.016);

    // In the grid the clock moves on but the key holds still.
    app.focus_zone = .content_grid;
    app.clock.setFixed(21, 7);
    app.update(0.016);
    try t.expectEqualStrings("tonight:fits:movies:120", app.desiredFeedKey(&buf));
    // Back on the strip it refreshes and asks again.
    drain(&app);
    app.focus_zone = .category_strip;
    app.update(0.016);
    try t.expectEqualStrings("tonight:fits:movies:100", app.desiredFeedKey(&buf));
    try expectCmd(&app, "\"feed\":\"tonight:fits:movies:100\"");

    // Lights out moves the lens label and budget, and persists through the shell.
    app.section = .settings;
    app.setLightsOut(.midnight, true);
    try expectCmd(&app, "{\"cmd\":\"set_lights_out\",\"mins\":1440}");
    app.section = .movies;
    try t.expectEqualStrings("Ends Before Midnight", app.categoryLabel(app.selectedCategory(.lists).?));
    try t.expectEqualStrings("tonight:fits:movies:160", app.desiredFeedKey(&buf));
    try app.setSettingsJson("{\"lights_out_mins\":1350}");
    try t.expectEqual(types.LightsOut.p1030, app.lights_out);
    try expectNoCmd(&app, "set_lights_out");

    // Too late tonight: the brain gets 0 and answers empty.
    app.setLightsOut(.p1030, false);
    app.clock.setFixed(22, 5);
    app.focus_zone = .category_strip;
    app.update(0.016);
    try t.expectEqualStrings("tonight:fits:movies:0", app.desiredFeedKey(&buf));
}

test "Settings › Playback lists Lights out with four picks" {
    var app = state.AppState.init(t.allocator);
    defer app.deinit();
    app.settings_tab = .playback;
    var rows: [state.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
    const list = app.settingsRows(&rows);
    try t.expectEqual(types.SettingsRowId.lights_out, list[list.len - 1]);
    try t.expectEqual(@as(usize, 4), types.SettingsRowId.lights_out.optionCount());
    try t.expectEqualStrings("TONIGHT", types.SettingsRowId.lights_out.groupHeader().?);
    app.selectSettingsOption(.lights_out, 2);
    try t.expectEqual(types.LightsOut.p1130, app.lights_out);
    try expectCmd(&app, "\"mins\":1410");
}
