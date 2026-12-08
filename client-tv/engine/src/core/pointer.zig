//! Magic Remote / pointer-to-focus bridge for webOS and Tizen shells.
//!
//! `AppState` remains the single owner of focus. Pointer hover never sets DOM classes
//! directly — it asks `handle()` to move focus into an active layer's zone, obeying
//! modal traps and bounds checks without emitting nav sounds or scrolling the grid
//! under a parked cursor. Any D-pad key press clears `focus_from_pointer` and resumes
//! normal scrolling from the hovered item.

const std = @import("std");
const types = @import("types.zig");
const state_mod = @import("state.zig");
const AppState = state_mod.AppState;

pub const PointerKind = enum(u32) {
    hover = 0,
    click = 1,
    leave = 2,
    wheel_up = 3,
    wheel_down = 4,

    pub fn fromCode(code: u32) ?PointerKind {
        return switch (code) {
            0 => .hover,
            1 => .click,
            2 => .leave,
            3 => .wheel_up,
            4 => .wheel_down,
            else => null,
        };
    }
};

pub fn zoneFromCode(code: u32) ?types.FocusZone {
    const fields = @typeInfo(types.FocusZone).@"enum".field_names;
    if (code >= fields.len) return null;
    return @fromBackingInt(@intCast(code));
}

fn zoneAllowedInActiveLayer(s: *const AppState, zone: types.FocusZone) bool {
    // Topmost modals trap pointer focus strictly.
    if (s.pairing.open) return zone == .pairing_modal;
    if (s.resume_prompt.open) return zone == .resume_prompt;
    if (s.source_picker.open) return zone == .source_picker;
    if (s.post_episode.active) return zone == .post_episode_actions;

    if (s.playback.active) {
        if (s.playback_rail.open) {
            return zone == .playback_rail_tabs or zone == .playback_rail_list;
        }
        if (s.episode_tray.open) {
            return zone == .playback_tray_seasons or zone == .playback_tray_episodes;
        }
        return zone == .playback_osd or zone == .playback_up_next or zone == .playback_skip_segment;
    }

    if (s.drawer.open) return zone == .drawer;

    return switch (s.screen_mode) {
        .detail => zone == .detail_actions or zone == .detail_connections,
        .series_detail => zone == .series_seasons or zone == .series_episodes,
        .connection_wall => zone == .wall_siblings or zone == .wall_grid,
        .browse => switch (s.section) {
            .settings => zone == .settings_tabs or zone == .content_grid or zone == .settings_options,
            .search => zone == .search_keyboard or zone == .search_filters or zone == .search_results or zone == .search_hops,
            else => zone == .top_tabs or zone == .category_strip or zone == .content_grid,
        },
    };
}

/// Apply a pointer event to `AppState`. Returns true when accepted.
pub fn handle(s: *AppState, kind: PointerKind, zone: types.FocusZone, index: usize) bool {
    s.house_idle_secs = 0.0;

    switch (kind) {
        .leave => return true,
        .wheel_up => {
            s.focus_from_pointer = false;
            s.dispatchDpad(.up, false);
            return true;
        },
        .wheel_down => {
            s.focus_from_pointer = false;
            s.dispatchDpad(.down, false);
            return true;
        },
        .hover, .click => {},
    }

    if (!zoneAllowedInActiveLayer(s, zone)) return false;

    const moved = applyHover(s, zone, index);
    if (!moved) return false;

    if (kind == .click) {
        s.focus_from_pointer = false;
        if (zone == .settings_options) {
            const row = s.focusedSettingsRow();
            if (row.optionCount() > 0) {
                s.selectSettingsOption(row, index);
            }
        }
        s.dispatchDpad(.select, false);
    }
    return true;
}

fn applyHover(s: *AppState, zone: types.FocusZone, index: usize) bool {
    s.focus_from_pointer = true;
    switch (zone) {
        .drawer => {
            const sections = types.Section.drawerSections(s.wrestling_enabled);
            if (index >= sections.len) return false;
            s.focus_zone = .drawer;
            s.drawer_idx = index;
            return true;
        },
        .top_tabs => {
            if (index >= s.topTabCount()) return false;
            s.focus_zone = .top_tabs;
            const cur = s.activeTopTabIndex();
            if (cur != index) {
                // Moving focus onto another tab switches to it cleanly on click;
                // on hover, move tab selection identically to D-pad left/right.
                if (index > cur) {
                    var step = cur;
                    while (step < index) : (step += 1) s.dispatchDpad(.right, false);
                } else {
                    var step = cur;
                    while (step > index) : (step -= 1) s.dispatchDpad(.left, false);
                }
                s.focus_from_pointer = true;
            }
            return true;
        },
        .category_strip => {
            const count = s.categoryCount(s.tab);
            if (index >= count) return false;
            s.focus_zone = .category_strip;
            if (s.tab == .genres) {
                s.genre_idx = index;
            } else if (s.tab == .lists) {
                s.list_idx = index;
            } else if (s.tab == .trending) {
                s.trending_strip_idx = index;
            } else if (s.tab == .popular) {
                s.popular_strip_idx = index;
            }
            return true;
        },
        .content_grid, .search_results => {
            if (zone == .content_grid and s.section == .settings) {
                var buf: [state_mod.SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
                const rows = s.settingsRows(&buf);
                if (index >= rows.len) return false;
                if (s.settings_idx != index) s.settings_reset_armed = false;
                s.focus_zone = .content_grid;
                s.settings_idx = index;
                return true;
            }
            const count = s.gridCount();
            if (index >= count) return false;
            const changed = s.focus_zone != zone or s.focused_item_idx != index;
            s.focus_zone = zone;
            s.focused_item_idx = index;
            if (changed) {
                s.onFocusedCardMoved();
                s.syncFocusTargets(false);
            }
            return true;
        },
        .settings_tabs => {
            if (index >= types.SettingsTab.count) return false;
            s.focus_zone = .settings_tabs;
            const next_tab: types.SettingsTab = @fromBackingInt(@intCast(index));
            if (s.settings_tab != next_tab) {
                s.settings_tab = next_tab;
                s.settings_idx = 0;
                s.settings_reset_armed = false;
            }
            return true;
        },
        .settings_options => {
            const row = s.focusedSettingsRow();
            const count = row.optionCount();
            if (count == 0 or index >= count) return false;
            s.focus_zone = .settings_options;
            s.settings_options_row = row;
            s.settings_option_idx = index;
            return true;
        },
        .search_keyboard => {
            const total = state_mod.KEYBOARD_GRID_KEYS + state_mod.KEYBOARD_ACTIONS.len;
            if (index >= total) return false;
            s.focus_zone = .search_keyboard;
            s.search_key_idx = index;
            return true;
        },
        .search_filters => {
            if (index >= 4) return false;
            s.focus_zone = .search_filters;
            s.search_filter = @fromBackingInt(@intCast(index));
            return true;
        },
        .search_hops => {
            if (index >= s.searchHops().len) return false;
            s.focus_zone = .search_hops;
            s.search_hop_idx = index;
            return true;
        },
        .detail_actions => {
            var buf: [7]types.DetailAction = undefined;
            const actions = s.detailActions(&buf);
            if (index >= actions.len) return false;
            s.focus_zone = .detail_actions;
            s.detail_action_idx = index;
            return true;
        },
        .detail_connections => {
            if (index >= s.detail_conn_count) return false;
            s.focus_zone = .detail_connections;
            s.detail_conn_idx = index;
            return true;
        },
        .wall_siblings => {
            if (index >= s.wall.strip_count) return false;
            s.focus_zone = .wall_siblings;
            s.wall.strip_focus = index;
            return true;
        },
        .wall_grid => {
            if (index >= s.wall.items().len) return false;
            s.focus_zone = .wall_grid;
            s.wall.focus_idx = index;
            s.syncFocusTargets(false);
            return true;
        },
        .series_seasons => {
            if (index >= s.series.seasons.len) return false;
            s.focus_zone = .series_seasons;
            s.season_idx = index;
            return true;
        },
        .series_episodes => {
            if (index >= s.series.episodes.len) return false;
            s.focus_zone = .series_episodes;
            s.series_ep_focus = .row;
            s.episode_idx = index;
            return true;
        },
        .source_picker => {
            const count = if (s.source_picker.response) |r| r.candidates.len else 0;
            if (index >= count) return false;
            s.focus_zone = .source_picker;
            s.source_picker.selected_idx = index;
            return true;
        },
        .pairing_modal => {
            if (index > 1) return false;
            s.focus_zone = .pairing_modal;
            s.pairing.action_idx = index;
            return true;
        },
        .resume_prompt => {
            if (index > 1) return false;
            s.focus_zone = .resume_prompt;
            s.resume_prompt.choice = if (index == 0) .resume_play else .start_fresh;
            return true;
        },
        .playback_osd => {
            s.wakeOsd();
            s.focus_zone = .playback_osd;
            const fields = @typeInfo(types.OsdControl).@"enum".field_names;
            if (index < fields.len) {
                s.playback.osd_control = @fromBackingInt(@intCast(index));
            }
            return true;
        },
        .playback_rail_tabs => {
            if (index > 3) return false;
            s.focus_zone = .playback_rail_tabs;
            s.playback_rail.tab = @fromBackingInt(@intCast(index));
            s.playback_rail.selected_idx = 0;
            return true;
        },
        .playback_rail_list => {
            if (index >= s.railCurrentRowCount()) return false;
            s.focus_zone = .playback_rail_list;
            s.playback_rail.selected_idx = index;
            return true;
        },
        .playback_up_next => {
            s.focus_zone = .playback_up_next;
            return true;
        },
        .playback_skip_segment => {
            s.focus_zone = .playback_skip_segment;
            return true;
        },
        .playback_tray_seasons => {
            const count = if (s.playback_queue.payload) |*p| p.seasons.len else s.series.seasons.len;
            if (index >= count) return false;
            s.focus_zone = .playback_tray_seasons;
            s.episode_tray.season_idx = index;
            return true;
        },
        .playback_tray_episodes => {
            const count = if (s.playback_queue.payload) |*p| p.episodes.len else s.series.episodes.len;
            if (index >= count) return false;
            s.focus_zone = .playback_tray_episodes;
            s.episode_tray.episode_idx = index;
            return true;
        },
        .post_episode_actions => {
            if (index >= state_mod.PostEpisodeAction.count) return false;
            s.focus_zone = .post_episode_actions;
            s.post_episode.action = @fromBackingInt(@intCast(index));
            return true;
        },
    }
}

test "pointer hover sets focus silently, respects modal trap and bounds, and hands off cleanly to D-pad" {
    const allocator = std.testing.allocator;
    var s = AppState.init(allocator);
    defer s.deinit();

    const home_json =
        \\{"rails":[{"id":"movies_trending","section":"movies","title":"Trending","card_style":"poster","items":[
        \\  {"id":"movie:1","title":"One","kind":"movie","year":2024},
        \\  {"id":"movie:2","title":"Two","kind":"movie","year":2024},
        \\  {"id":"movie:3","title":"Three","kind":"movie","year":2024},
        \\  {"id":"movie:4","title":"Four","kind":"movie","year":2024}
        \\]}]}
    ;
    try s.setHomeJson(home_json);
    // Switch to Trending tab and enter content_grid
    s.onDpad(.right);
    s.onDpad(.down);
    try std.testing.expectEqual(types.FocusZone.content_grid, s.focus_zone);
    try std.testing.expectEqual(@as(usize, 0), s.focused_item_idx);

    // Out-of-bounds hover is rejected.
    try std.testing.expect(!handle(&s, .hover, .content_grid, 99));
    try std.testing.expectEqual(@as(usize, 0), s.focused_item_idx);

    // Hover index 2 moves focus cleanly without emitting nav sound.
    _ = s.pollNavSound();
    try std.testing.expect(handle(&s, .hover, .content_grid, 2));
    try std.testing.expectEqual(@as(usize, 2), s.focused_item_idx);
    try std.testing.expect(s.focus_from_pointer);
    try std.testing.expectEqual(types.NavSound.off, s.pollNavSound());

    // D-pad right continues from hovered index 2 -> 3 and clears pointer flag.
    s.onDpad(.right);
    try std.testing.expectEqual(@as(usize, 3), s.focused_item_idx);
    try std.testing.expect(!s.focus_from_pointer);

    // Modal trap: while Source Picker is open, background grid hover is rejected.
    s.source_picker.open = true;
    try std.testing.expect(!handle(&s, .hover, .content_grid, 1));
    try std.testing.expectEqual(@as(usize, 3), s.focused_item_idx);
}
