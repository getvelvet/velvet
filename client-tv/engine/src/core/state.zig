const std = @import("std");
const types = @import("types.zig");
const motion = @import("motion.zig");
const clock = @import("clock.zig");
const json_parse = @import("json_parse.zig");

pub const MAX_CARD_ANIM: usize = 64;
pub const FOCUS_SCALE_TARGET: f32 = 1.065;
pub const UNFOCUSED_DIM: f32 = 0.72;
pub const TRAILER_DWELL_THRESHOLD_SECS: f32 = 1.8;
pub const OSD_AUTO_HIDE_SECS: f32 = 4.0;

pub const SourcePickerState = struct {
    open: bool = false,
    loading: bool = false,
    selected_idx: usize = 0,
    scroll_y: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.20),
    overlay_alpha: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),
    media_id_buf: [96]u8 = undefined,
    media_id_len: usize = 0,
    title_buf: [160]u8 = undefined,
    title_len: usize = 0,
    response: ?types.StreamResolveResponse = null,

    pub fn mediaId(self: *const SourcePickerState) []const u8 {
        return self.media_id_buf[0..self.media_id_len];
    }

    pub fn title(self: *const SourcePickerState) []const u8 {
        return self.title_buf[0..self.title_len];
    }

    pub fn setTargetMedia(self: *SourcePickerState, media_id: []const u8, title_str: []const u8) void {
        const mn = @min(media_id.len, self.media_id_buf.len);
        @memcpy(self.media_id_buf[0..mn], media_id[0..mn]);
        self.media_id_len = mn;
        const tn = @min(title_str.len, self.title_buf.len);
        @memcpy(self.title_buf[0..tn], title_str[0..tn]);
        self.title_len = tn;
    }

    pub fn deinit(self: *SourcePickerState, allocator: std.mem.Allocator) void {
        if (self.response) |*r| r.deinit(allocator);
        self.response = null;
    }
};

pub const CardAnim = struct {
    scale: motion.Spring = motion.Spring.init(1.0),
    luminance: motion.SmoothFloat = motion.SmoothFloat.init(UNFOCUSED_DIM, 0.18),
    halo: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),
};

/// Renderer-agnostic, Clay-agnostic TV client state machine.
pub const AppState = struct {
    allocator: std.mem.Allocator,

    // Navigation & sections
    section: types.Section = .movies,
    tab: types.FilterTab = .continue_watching,
    focus_zone: types.FocusZone = .content_grid,
    focused_item_idx: usize = 0,

    // Data from Velvet Brain
    home: ?types.HomeSnapshot = null,

    // Motion & physics
    reduced_motion: bool = false,
    elapsed_secs: f32 = 0.0,
    card_anims: [MAX_CARD_ANIM]CardAnim = [_]CardAnim{.{}} ** MAX_CARD_ANIM,
    palette: motion.AnimatedPalette = motion.AnimatedPalette.init(types.AdaptivePalette.default),
    grid_scroll_y: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.24),
    backdrop_crossfade: motion.SmoothFloat = motion.SmoothFloat.init(1.0, 0.28),
    prev_backdrop_key_buf: [160]u8 = undefined,
    prev_backdrop_key_len: usize = 0,
    curr_backdrop_key_buf: [160]u8 = undefined,
    curr_backdrop_key_len: usize = 0,
    prev_backdrop_seed: u32 = 0,
    curr_backdrop_seed: u32 = 0,

    // Wall clock ("Ends at: HH:MM")
    clock: clock.WallClock = .{},

    // Instant Trailer dwell state
    trailer_dwell_secs: f32 = 0.0,
    trailer_active: bool = false,
    trailer_surface_ready: bool = false,
    trailer_requested_for_focus: bool = false,

    // Source Picker modal overlay
    source_picker: SourcePickerState = .{},

    // Transparent Playback OSD
    playback: types.PlaybackState = .{},
    osd_alpha: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.20),

    // Settings toggles (auto-trailer dwell disabled by default; Trailer key still triggers on demand)
    optical_spdif_mode: bool = true,
    instant_trailer_enabled: bool = false,

    // Outgoing JSON command queue for Kotlin/Platform host
    commands: std.ArrayList([]u8),

    pub fn init(allocator: std.mem.Allocator) AppState {
        var st = AppState{
            .allocator = allocator,
            .commands = std.ArrayList([]u8).init(allocator),
        };
        st.syncFocusTargets(true);
        return st;
    }

    pub fn deinit(self: *AppState) void {
        if (self.home) |*h| h.deinit(self.allocator);
        self.home = null;
        self.source_picker.deinit(self.allocator);
        for (self.commands.items) |cmd| self.allocator.free(cmd);
        self.commands.deinit();
    }

    pub fn setReducedMotion(self: *AppState, enabled: bool) void {
        self.reduced_motion = enabled;
        self.syncFocusTargets(enabled);
    }

    pub fn setHomeJson(self: *AppState, json_bytes: []const u8) !void {
        const next = try json_parse.parseHomeSnapshot(self.allocator, json_bytes);
        if (self.home) |*old| old.deinit(self.allocator);
        self.home = next;

        // If search rail was injected at index 0, focus search section automatically.
        if (self.home) |*h| {
            if (h.rails.len > 0 and std.mem.eql(u8, h.rails[0].id, "search")) {
                self.section = .search;
                self.focus_zone = .content_grid;
                self.focused_item_idx = 0;
            }
        }
        self.clampSelection();
        self.syncFocusTargets(false);
    }

    pub fn setStreamsJson(self: *AppState, json_bytes: []const u8) !void {
        const resp = try json_parse.parseStreamResolveResponse(self.allocator, json_bytes);
        if (self.source_picker.response) |*old| old.deinit(self.allocator);
        self.source_picker.response = resp;
        self.source_picker.loading = false;
        self.source_picker.open = true;
        self.source_picker.selected_idx = 0;
        self.source_picker.scroll_y.snap(0.0);
        self.source_picker.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.focus_zone = .source_picker;
    }

    pub fn setPlaybackState(
        self: *AppState,
        playing: bool,
        paused: bool,
        pos_secs: f32,
        dur_secs: f32,
        title: []const u8,
        badge: []const u8,
    ) void {
        const was_active = self.playback.active;
        const was_paused = self.playback.paused;
        self.playback.active = playing;
        self.playback.paused = paused;
        self.playback.pos_secs = @max(0.0, pos_secs);
        self.playback.dur_secs = @max(0.0, dur_secs);
        self.playback.setTitle(title);
        self.playback.setBadge(badge);

        if (playing) {
            self.trailer_surface_ready = false;
            self.trailer_active = false;
            if (!was_active or paused != was_paused) {
                self.wakeOsd();
            }
            if (!self.source_picker.open) {
                self.focus_zone = .playback_osd;
            }
        } else {
            const is_trailer_live = std.mem.eql(u8, badge, "TRAILER");
            self.trailer_surface_ready = is_trailer_live;
            if (is_trailer_live) {
                self.trailer_active = true;
            } else if (badge.len == 0) {
                self.trailer_active = false;
            }
            if (was_active) {
                self.playback.osd_timer = 0.0;
                self.osd_alpha.setTarget(0.0, self.reduced_motion);
                if (!self.source_picker.open) {
                    self.focus_zone = .content_grid;
                }
            }
        }
    }

    pub fn wakeOsd(self: *AppState) void {
        self.playback.osd_timer = OSD_AUTO_HIDE_SECS;
        self.osd_alpha.setTarget(1.0, self.reduced_motion);
    }

    /// Returns the active rail for the current (section, tab) selection.
    pub fn activeRail(self: *const AppState) ?*const types.HomeRail {
        const home = &(self.home orelse return null);
        if (home.rails.len == 0) return null;

        if (self.section == .search) {
            for (home.rails) |*r| {
                if (std.mem.eql(u8, r.section, "search") or std.mem.eql(u8, r.id, "search")) return r;
            }
            return &home.rails[0];
        }

        const sec_key = self.section.railSectionKey();
        const want_landscape = (self.tab == .continue_watching);

        // Pass 1: exact section + tab match (so Movies / TV Shows / Anime each have their own Continue Watching!)
        for (home.rails) |*r| {
            if (!std.mem.eql(u8, r.section, sec_key)) continue;
            if (want_landscape and (r.card_style == .landscape or std.mem.indexOf(u8, r.id, "continue") != null)) {
                return r;
            }
            if (self.tab == .trending and r.card_style == .poster and
                (std.mem.indexOf(u8, r.id, "trending") != null or std.mem.indexOf(u8, r.id, "warm") != null))
            {
                return r;
            }
            if (self.tab == .popular and r.card_style == .poster and std.mem.indexOf(u8, r.id, "popular") != null) {
                return r;
            }
        }

        // Pass 2: if Continue Watching was requested and brain only supplied a legacy single "continue" rail
        if (want_landscape) {
            for (home.rails) |*r| {
                if (std.mem.eql(u8, r.section, "continue") or std.mem.eql(u8, r.section, "all")) return r;
            }
            return null;
        }

        // Pass 3: section match (any poster rail for this section, e.g. Popular falling back to section warm rail)
        for (home.rails) |*r| {
            if (std.mem.eql(u8, r.section, sec_key) and r.card_style == .poster) return r;
        }

        // Pass 4: first poster rail if browsing, else rail 0
        for (home.rails) |*r| {
            if (r.card_style == .poster) return r;
        }
        return &home.rails[0];
    }

    pub fn isLandscapeMode(self: *const AppState) bool {
        if (self.section == .settings) return false;
        if (self.tab == .continue_watching) {
            if (self.activeRail()) |r| {
                return r.card_style == .landscape;
            }
            return true;
        }
        return false;
    }

    pub fn gridColumns(self: *const AppState) usize {
        if (self.isLandscapeMode()) return 3;
        return 6;
    }

    pub fn focusedItem(self: *const AppState) ?*const types.MediaItem {
        const rail = self.activeRail() orelse return null;
        if (rail.items.len == 0) return null;
        const idx = @min(self.focused_item_idx, rail.items.len - 1);
        return &rail.items[idx];
    }

    pub fn prevBackdropKey(self: *const AppState) []const u8 {
        return self.prev_backdrop_key_buf[0..self.prev_backdrop_key_len];
    }

    pub fn currBackdropKey(self: *const AppState) []const u8 {
        return self.curr_backdrop_key_buf[0..self.curr_backdrop_key_len];
    }

    /// Enqueues a JSON command string for the platform host (`nativePollCommand`).
    pub fn pushCommand(self: *AppState, json_str: []const u8) void {
        const copy = self.allocator.dupe(u8, json_str) catch return;
        self.commands.append(copy) catch {
            self.allocator.free(copy);
        };
    }

    /// Pops the oldest queued command (caller owns returned slice and must free with `allocator`).
    pub fn popCommand(self: *AppState) ?[]u8 {
        if (self.commands.items.len == 0) return null;
        return self.commands.orderedRemove(0);
    }

    pub fn onDpad(self: *AppState, action: types.DpadAction) void {
        if (action == .home) {
            self.stopTrailerIfActive();
            self.closeSourcePicker();
            if (self.playback.active) {
                self.pushCommand("{\"cmd\":\"stop\"}");
                self.playback.active = false;
            }
            self.section = .movies;
            self.tab = .continue_watching;
            self.focus_zone = .content_grid;
            self.focused_item_idx = 0;
            self.syncFocusTargets(false);
            return;
        }

        if (self.source_picker.open) {
            self.handleSourcePickerDpad(action);
            return;
        }

        if (self.playback.active) {
            self.handlePlaybackOsdDpad(action);
            return;
        }

        switch (self.focus_zone) {
            .left_rail => self.handleLeftRailDpad(action),
            .top_tabs => self.handleTopTabsDpad(action),
            .content_grid => self.handleContentGridDpad(action),
            .source_picker => self.handleSourcePickerDpad(action),
            .playback_osd => self.handlePlaybackOsdDpad(action),
        }
    }

    fn handleLeftRailDpad(self: *AppState, action: types.DpadAction) void {
        const cur = @intFromEnum(self.section);
        switch (action) {
            .up => {
                if (cur > 0) {
                    self.section = @enumFromInt(cur - 1);
                    self.onSectionChanged();
                }
            },
            .down => {
                if (cur + 1 < types.Section.count) {
                    self.section = @enumFromInt(cur + 1);
                    self.onSectionChanged();
                }
            },
            .right, .select => {
                if (self.section == .settings) {
                    if (action == .select) {
                        self.reduced_motion = !self.reduced_motion;
                        self.syncFocusTargets(self.reduced_motion);
                    }
                    return;
                }
                self.focus_zone = .content_grid;
                self.clampSelection();
                self.syncFocusTargets(false);
            },
            .back => {
                self.pushCommand("{\"cmd\":\"exit\"}");
            },
            else => {},
        }
    }

    fn handleTopTabsDpad(self: *AppState, action: types.DpadAction) void {
        const cur = @intFromEnum(self.tab);
        switch (action) {
            .left => {
                if (cur > 0) {
                    self.tab = @enumFromInt(cur - 1);
                    self.focused_item_idx = 0;
                    self.grid_scroll_y.setTarget(0.0, self.reduced_motion);
                    self.syncFocusTargets(false);
                } else {
                    self.focus_zone = .left_rail;
                    self.syncFocusTargets(false);
                }
            },
            .right => {
                if (cur + 1 < types.FilterTab.count) {
                    self.tab = @enumFromInt(cur + 1);
                    self.focused_item_idx = 0;
                    self.grid_scroll_y.setTarget(0.0, self.reduced_motion);
                    self.syncFocusTargets(false);
                }
            },
            .down, .select => {
                self.focus_zone = .content_grid;
                self.clampSelection();
                self.syncFocusTargets(false);
            },
            .back => {
                self.focus_zone = .left_rail;
                self.syncFocusTargets(false);
            },
            else => {},
        }
    }

    fn handleContentGridDpad(self: *AppState, action: types.DpadAction) void {
        const rail = self.activeRail();
        const count = if (rail) |r| r.items.len else 0;
        const cols = self.gridColumns();

        switch (action) {
            .left => {
                if (count == 0 or (self.focused_item_idx % cols) == 0) {
                    self.focus_zone = .left_rail;
                    self.stopTrailerIfActive();
                } else {
                    self.focused_item_idx -= 1;
                    self.onFocusedCardMoved();
                }
                self.syncFocusTargets(false);
            },
            .right => {
                if (count > 0 and self.focused_item_idx + 1 < count and ((self.focused_item_idx + 1) % cols) != 0) {
                    self.focused_item_idx += 1;
                    self.onFocusedCardMoved();
                    self.syncFocusTargets(false);
                }
            },
            .up => {
                if (self.focused_item_idx < cols) {
                    self.focus_zone = .top_tabs;
                    self.stopTrailerIfActive();
                } else {
                    self.focused_item_idx -= cols;
                    self.onFocusedCardMoved();
                }
                self.syncFocusTargets(false);
            },
            .down => {
                if (count > 0) {
                    const next_row = self.focused_item_idx + cols;
                    if (next_row < count) {
                        self.focused_item_idx = next_row;
                        self.onFocusedCardMoved();
                        self.syncFocusTargets(false);
                    } else if ((self.focused_item_idx / cols) < ((count - 1) / cols)) {
                        // Snap to last item on final partial row
                        self.focused_item_idx = count - 1;
                        self.onFocusedCardMoved();
                        self.syncFocusTargets(false);
                    }
                }
            },
            .select, .play_pause => {
                if (self.focusedItem()) |item| {
                    self.stopTrailerIfActive();
                    self.emitPlayMedia(item);
                }
            },
            .long_select => {
                if (self.focusedItem()) |item| {
                    self.stopTrailerIfActive();
                    self.openSourcePickerFor(item);
                }
            },
            .trailer => {
                if (self.focusedItem()) |item| {
                    if (self.trailer_active) {
                        self.stopTrailerIfActive();
                    } else {
                        self.emitPlayTrailer(item, false);
                    }
                }
            },
            .back => {
                if (self.trailer_active) {
                    self.stopTrailerIfActive();
                } else {
                    self.focus_zone = .left_rail;
                    self.syncFocusTargets(false);
                }
            },
            else => {},
        }
    }

    fn handleSourcePickerDpad(self: *AppState, action: types.DpadAction) void {
        const count = if (self.source_picker.response) |r| r.candidates.len else 0;
        switch (action) {
            .up => {
                if (self.source_picker.selected_idx > 0) {
                    self.source_picker.selected_idx -= 1;
                    self.updateSourcePickerScroll();
                }
            },
            .down => {
                if (count > 0 and self.source_picker.selected_idx + 1 < count) {
                    self.source_picker.selected_idx += 1;
                    self.updateSourcePickerScroll();
                }
            },
            .select => {
                if (self.source_picker.response) |resp| {
                    if (self.source_picker.selected_idx < resp.candidates.len) {
                        const cand = &resp.candidates[self.source_picker.selected_idx];
                        self.emitPlayStream(cand);
                        self.closeSourcePicker();
                    }
                }
            },
            .back => {
                self.closeSourcePicker();
            },
            else => {},
        }
    }

    fn handlePlaybackOsdDpad(self: *AppState, action: types.DpadAction) void {
        self.wakeOsd();
        switch (action) {
            .play_pause => {
                self.playback.paused = !self.playback.paused;
                self.pushCommand("{\"cmd\":\"playback_toggle\"}");
            },
            .left => {
                if (self.playback.osd_control == .scrub) {
                    self.playback.pos_secs = @max(0.0, self.playback.pos_secs - 15.0);
                    self.pushCommand("{\"cmd\":\"seek\",\"secs\":-15,\"relative\":true}");
                } else {
                    const idx = @intFromEnum(self.playback.osd_control);
                    if (idx > 1) self.playback.osd_control = @enumFromInt(idx - 1);
                }
            },
            .right => {
                if (self.playback.osd_control == .scrub) {
                    if (self.playback.dur_secs > 0.0) {
                        self.playback.pos_secs = @min(self.playback.dur_secs, self.playback.pos_secs + 15.0);
                    }
                    self.pushCommand("{\"cmd\":\"seek\",\"secs\":15,\"relative\":true}");
                } else {
                    const idx = @intFromEnum(self.playback.osd_control);
                    if (idx + 1 < types.OsdControl.count) self.playback.osd_control = @enumFromInt(idx + 1);
                }
            },
            .down => {
                if (self.playback.osd_control == .scrub) {
                    self.playback.osd_control = .play_pause;
                }
            },
            .up => {
                if (self.playback.osd_control != .scrub) {
                    self.playback.osd_control = .scrub;
                }
            },
            .select => {
                switch (self.playback.osd_control) {
                    .scrub, .play_pause => {
                        self.playback.paused = !self.playback.paused;
                        self.pushCommand("{\"cmd\":\"playback_toggle\"}");
                    },
                    .audio => self.pushCommand("{\"cmd\":\"cycle_audio\"}"),
                    .subtitles => self.pushCommand("{\"cmd\":\"cycle_subtitle\"}"),
                    .sources => {
                        if (self.focusedItem()) |item| {
                            self.openSourcePickerFor(item);
                        }
                    },
                }
            },
            .long_select => {
                if (self.focusedItem()) |item| {
                    self.openSourcePickerFor(item);
                }
            },
            .back => {
                self.pushCommand("{\"cmd\":\"stop\"}");
                self.playback.active = false;
                self.focus_zone = .content_grid;
            },
            else => {},
        }
    }

    pub fn openSourcePickerFor(self: *AppState, item: *const types.MediaItem) void {
        self.source_picker.open = true;
        self.source_picker.loading = true;
        self.source_picker.selected_idx = 0;
        self.source_picker.setTargetMedia(item.id, item.title);
        self.source_picker.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.focus_zone = .source_picker;
        self.emitFetchStreams(item);
    }

    pub fn closeSourcePicker(self: *AppState) void {
        self.source_picker.open = false;
        self.source_picker.loading = false;
        self.source_picker.overlay_alpha.setTarget(0.0, self.reduced_motion);
        self.focus_zone = if (self.playback.active) .playback_osd else .content_grid;
    }

    fn updateSourcePickerScroll(self: *AppState) void {
        const visible_rows: usize = 5;
        const row_pitch: f32 = 98.0; // 86px row + 12px childGap
        if (self.source_picker.selected_idx >= visible_rows) {
            const scroll = @as(f32, @floatFromInt(self.source_picker.selected_idx - visible_rows + 1)) * row_pitch;
            self.source_picker.scroll_y.setTarget(scroll, self.reduced_motion);
        } else {
            self.source_picker.scroll_y.setTarget(0.0, self.reduced_motion);
        }
    }

    fn onSectionChanged(self: *AppState) void {
        self.stopTrailerIfActive();
        self.focused_item_idx = 0;
        self.grid_scroll_y.setTarget(0.0, self.reduced_motion);
        self.clampSelection();
        self.syncFocusTargets(false);
    }

    fn onFocusedCardMoved(self: *AppState) void {
        self.stopTrailerIfActive();
        self.trailer_dwell_secs = 0.0;
        self.trailer_requested_for_focus = false;
    }

    fn stopTrailerIfActive(self: *AppState) void {
        if (self.trailer_active or self.trailer_surface_ready) {
            self.trailer_active = false;
            self.trailer_surface_ready = false;
            self.pushCommand("{\"cmd\":\"stop_trailer\"}");
        }
        self.trailer_dwell_secs = 0.0;
        self.trailer_requested_for_focus = false;
    }

    fn clampSelection(self: *AppState) void {
        const rail = self.activeRail() orelse {
            self.focused_item_idx = 0;
            return;
        };
        if (rail.items.len == 0) {
            self.focused_item_idx = 0;
        } else if (self.focused_item_idx >= rail.items.len) {
            self.focused_item_idx = rail.items.len - 1;
        }
    }

    fn syncFocusTargets(self: *AppState, snap: bool) void {
        const in_grid = (self.focus_zone == .content_grid);
        const rail = self.activeRail();
        const count = if (rail) |r| @min(r.items.len, MAX_CARD_ANIM) else 0;

        for (0..MAX_CARD_ANIM) |i| {
            const is_focused = in_grid and i == self.focused_item_idx and i < count;
            const target_scale: f32 = if (is_focused) FOCUS_SCALE_TARGET else 1.0;
            const target_lum: f32 = if (is_focused or !in_grid) 1.0 else UNFOCUSED_DIM;
            const target_halo: f32 = if (is_focused) 1.0 else 0.0;

            self.card_anims[i].scale.setTarget(target_scale, snap or self.reduced_motion);
            self.card_anims[i].luminance.setTarget(target_lum, snap or self.reduced_motion);
            self.card_anims[i].halo.setTarget(target_halo, snap or self.reduced_motion);
        }

        // Update scroll target so the focused row is ALWAYS 100% framed (never half-clipped at the bottom!).
        // - Browse poster grid: only 1 full 334px row fits cleanly below the Hero stage (pitch = 334 + 26 = 360px),
        //   so every row >= 1 scrolls straight to the top of the grid with full halo clearance!
        // - Continue Watching landscape wall: 2 full 272px rows fit cleanly (pitch = 272 + 28 = 300px),
        //   so rows 0..1 stay anchored at 0 and row >= 2 scrolls by (row - 1) * 300px.
        if (count > 0) {
            const cols = self.gridColumns();
            const row = self.focused_item_idx / cols;
            const target_scroll: f32 = if (self.isLandscapeMode())
                (if (row >= 2) @as(f32, @floatFromInt(row - 1)) * 300.0 else 0.0)
            else
                @as(f32, @floatFromInt(row)) * 360.0;
            self.grid_scroll_y.setTarget(target_scroll, snap or self.reduced_motion);
        } else {
            self.grid_scroll_y.setTarget(0.0, snap or self.reduced_motion);
        }

        // AdaptivePalette + ambient backdrop crossfade
        if (self.focusedItem()) |item| {
            if (snap) {
                self.palette.snap(item.palette);
            } else {
                self.palette.setTarget(item.palette);
            }
            const next_key = item.backdrop_path orelse item.landscape_path orelse item.poster_path orelse item.id;
            const next_seed = hashSeed(item.id);
            if (!std.mem.eql(u8, next_key, self.currBackdropKey()) or next_seed != self.curr_backdrop_seed) {
                // Shift current -> previous for smooth GPU crossfade
                @memcpy(self.prev_backdrop_key_buf[0..self.curr_backdrop_key_len], self.curr_backdrop_key_buf[0..self.curr_backdrop_key_len]);
                self.prev_backdrop_key_len = self.curr_backdrop_key_len;
                self.prev_backdrop_seed = self.curr_backdrop_seed;

                const n = @min(next_key.len, self.curr_backdrop_key_buf.len);
                @memcpy(self.curr_backdrop_key_buf[0..n], next_key[0..n]);
                self.curr_backdrop_key_len = n;
                self.curr_backdrop_seed = next_seed;

                if (snap) {
                    self.backdrop_crossfade.snap(1.0);
                } else {
                    self.backdrop_crossfade.snap(0.0);
                    self.backdrop_crossfade.setTarget(1.0, self.reduced_motion);
                }
            }
        } else {
            if (snap) {
                self.palette.snap(types.AdaptivePalette.default);
            } else {
                self.palette.setTarget(types.AdaptivePalette.default);
            }
        }
    }

    pub fn update(self: *AppState, dt_raw: f32) void {
        const dt = std.math.clamp(dt_raw, 0.0, 0.1);
        self.elapsed_secs += dt;
        self.clock.advance(dt);

        // Step focus springs & card dimming
        for (&self.card_anims) |*ca| {
            ca.scale.step(dt, self.reduced_motion);
            ca.luminance.step(dt, self.reduced_motion);
            ca.halo.step(dt, self.reduced_motion);
        }

        // Step adaptive palette, scroll, backdrop crossfade, modal & OSD fades
        self.palette.step(dt, self.reduced_motion);
        self.grid_scroll_y.step(dt, self.reduced_motion);
        self.backdrop_crossfade.step(dt, self.reduced_motion);
        self.source_picker.scroll_y.step(dt, self.reduced_motion);
        self.source_picker.overlay_alpha.step(dt, self.reduced_motion);
        self.osd_alpha.step(dt, self.reduced_motion);

        // Instant Trailer dwell timer (in Browse / FlixInfo mode when focused on a card)
        if (self.instant_trailer_enabled and
            !self.playback.active and
            !self.source_picker.open and
            self.focus_zone == .content_grid and
            !self.isLandscapeMode())
        {
            if (self.focusedItem()) |item| {
                if (item.hasTrailer() and !self.trailer_requested_for_focus) {
                    self.trailer_dwell_secs += dt;
                    if (self.trailer_dwell_secs >= TRAILER_DWELL_THRESHOLD_SECS) {
                        self.trailer_requested_for_focus = true;
                        self.emitPlayTrailer(item, true);
                    }
                }
            }
        }

        // Playback OSD 4-second auto-hide
        if (self.playback.active) {
            if (!self.playback.paused and self.playback.osd_timer > 0.0) {
                self.playback.osd_timer -= dt;
                if (self.playback.osd_timer <= 0.0) {
                    self.playback.osd_timer = 0.0;
                    self.osd_alpha.setTarget(0.0, self.reduced_motion);
                }
            } else if (self.playback.paused) {
                self.osd_alpha.setTarget(1.0, self.reduced_motion);
            }
        }
    }

    pub fn trailerDwellProgress(self: *const AppState) f32 {
        if (self.trailer_active) return 1.0;
        return std.math.clamp(self.trailer_dwell_secs / TRAILER_DWELL_THRESHOLD_SECS, 0.0, 1.0);
    }

    fn emitPlayMedia(self: *AppState, item: *const types.MediaItem) void {
        var buf: [512]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"play_media\",\"media_id\":") catch return;
        std.json.encodeJsonString(item.id, .{}, w) catch return;
        if (item.progress) |p| {
            if (p.season) |s| std.fmt.format(w, ",\"season\":{d}", .{s}) catch return;
            if (p.episode) |e| std.fmt.format(w, ",\"episode\":{d}", .{e}) catch return;
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }

    fn emitFetchStreams(self: *AppState, item: *const types.MediaItem) void {
        var buf: [512]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"fetch_streams\",\"media_id\":") catch return;
        std.json.encodeJsonString(item.id, .{}, w) catch return;
        if (item.progress) |p| {
            if (p.season) |s| std.fmt.format(w, ",\"season\":{d}", .{s}) catch return;
            if (p.episode) |e| std.fmt.format(w, ",\"episode\":{d}", .{e}) catch return;
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }

    fn emitPlayStream(self: *AppState, cand: *const types.StreamCandidate) void {
        var buf: [1024]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"play_stream\",\"stream_id\":") catch return;
        std.json.encodeJsonString(cand.id, .{}, w) catch return;
        w.writeAll(",\"url\":") catch return;
        std.json.encodeJsonString(cand.direct_url orelse "", .{}, w) catch return;
        w.writeAll(",\"title\":") catch return;
        std.json.encodeJsonString(self.source_picker.title(), .{}, w) catch return;
        var badge_buf: [160]u8 = undefined;
        const badge = formatStreamBadge(cand, &badge_buf);
        w.writeAll(",\"badge\":") catch return;
        std.json.encodeJsonString(badge, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }

    fn emitPlayTrailer(self: *AppState, item: *const types.MediaItem, muted: bool) void {
        self.trailer_active = true;
        var buf: [512]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"play_trailer\",\"media_id\":") catch return;
        std.json.encodeJsonString(item.id, .{}, w) catch return;
        std.fmt.format(w, ",\"muted\":{s}}}", .{if (muted) "true" else "false"}) catch return;
        self.pushCommand(fbs.getWritten());
    }
};

pub fn formatStreamBadge(cand: *const types.StreamCandidate, buf: []u8) []const u8 {
    const res: []const u8 = switch (cand.parsed.resolution) {
        2160 => "4K",
        1080 => "1080p",
        720 => "720p",
        else => "HD",
    };
    return std.fmt.bufPrint(buf, "{s} · {s} · {s} · {s} {s}", .{
        res,
        cand.parsed.hdr,
        cand.parsed.codec,
        cand.parsed.audio,
        cand.parsed.channels,
    }) catch "4K HDR";
}

pub fn hashSeed(s: []const u8) u32 {
    var h: u32 = 2166136261;
    for (s) |b| {
        h ^= b;
        h *%= 16777619;
    }
    return h;
}
