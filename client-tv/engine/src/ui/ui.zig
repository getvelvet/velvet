const std = @import("std");
const core = @import("../core/core.zig");
const clay_wrap = @import("clay_c.zig");
const clay = clay_wrap.c;
const theme = @import("theme.zig");
const custom = @import("custom.zig");

const S = core.state; // shared layout constants

pub const MeasureTextFn = *const fn (
    text: []const u8,
    font_id: u16,
    font_size: u16,
    letter_spacing: u16,
    user_data: ?*anyopaque,
) clay.Clay_Dimensions;

const MeasureBridge = struct {
    func: MeasureTextFn,
    user_data: ?*anyopaque,
};

const VelvetMeasureTextFlatFn = *const fn (
    chars: [*c]const u8,
    len: i32,
    font_id: u16,
    font_size: u16,
    letter_spacing: u16,
    user_data: ?*anyopaque,
    out_w: *f32,
    out_h: *f32,
) callconv(.C) void;

extern fn velvet_clay_set_measure_text_flat(fn_ptr: VelvetMeasureTextFlatFn, user_data: ?*anyopaque) callconv(.C) void;

fn clayMeasureFlatAdapter(
    chars: [*c]const u8,
    len_i32: i32,
    font_id: u16,
    font_size: u16,
    letter_spacing: u16,
    user_data: ?*anyopaque,
    out_w: *f32,
    out_h: *f32,
) callconv(.C) void {
    const bridge: *const MeasureBridge = @ptrCast(@alignCast(user_data orelse {
        out_w.* = 0.0;
        out_h.* = 20.0;
        return;
    }));
    const len: usize = if (len_i32 > 0) @intCast(len_i32) else 0;
    const bytes: []const u8 = if (len > 0 and chars != null) chars[0..len] else "";
    const dims = bridge.func(bytes, font_id, font_size, letter_spacing, bridge.user_data);
    out_w.* = dims.width;
    out_h.* = dims.height;
}

fn clayErrorHandler(_: clay.Clay_ErrorData) callconv(.C) void {
    // Keep production TV rendering resilient without aborting on transient arena warnings.
}

// -----------------------------------------------------------------------------
// Shared geometry (1920x1080 virtual canvas)
// -----------------------------------------------------------------------------
const PAD_X: f32 = 88.0;
const CONTENT_W: f32 = theme.VIRTUAL_WIDTH - PAD_X * 2.0; // 1744
const TOPBAR_Y: f32 = 40.0;
const TOPBAR_H: f32 = 60.0;
const HERO_Y: f32 = 110.0;
const LOGO_W: f32 = 660.0;
const LOGO_H: f32 = 150.0;
const TABS_Y: f32 = 432.0;
const DIVIDER_Y: f32 = 479.0;
const STRIP_Y: f32 = 494.0;
const GRID_TOP_PLAIN: f32 = 512.0; // first poster row top (no category strip)
const GRID_TOP_STRIP: f32 = 584.0;
const GRID_BOTTOM: f32 = 992.0;
const GRID_PAD: f32 = 48.0; // room for 1.06x spring + 2px ring + lamp bloom
const HINTS_Y: f32 = 1004.0;
const POSTER_GAP_X: f32 = (CONTENT_W - S.POSTER_W * 6.0) / 5.0;
const LANDSCAPE_GAP_X: f32 = (CONTENT_W - S.LANDSCAPE_W * 3.0) / 2.0;
const DRAWER_W: f32 = 450.0;

// Search
const SEARCH_COL_W: f32 = 460.0;
const KEY_W: f32 = 70.0;
const KEY_H: f32 = 60.0;
const KEY_GAP: f32 = 8.0;
const RESULTS_X: f32 = PAD_X + SEARCH_COL_W + 80.0;
const RESULTS_TOP: f32 = 232.0;

// Series
const SERIES_LEFT_X: f32 = 96.0;
const SERIES_LEFT_W: f32 = 560.0;
const EP_LIST_X: f32 = 744.0;
const EP_LIST_W: f32 = 1080.0;
const EP_LIST_TOP: f32 = 140.0;
const EP_LIST_BOTTOM: f32 = 1060.0;

/// Swappable Clay 10-foot cinema UI layout engine.
/// Consumes `core.AppState` and produces `Clay_RenderCommandArray` in 1920x1080 virtual coordinates.
pub const VelvetUi = struct {
    allocator: std.mem.Allocator,
    clay_mem: []u8,
    clay_ctx: *clay.Clay_Context,
    measure_bridge: MeasureBridge,

    // Per-frame scratch arena (reset every frame, zero per-frame heap churn)
    frame_arena: std.heap.ArenaAllocator,

    pub fn init(
        allocator: std.mem.Allocator,
        measure_fn: MeasureTextFn,
        measure_user_data: ?*anyopaque,
    ) !*VelvetUi {
        const self = try allocator.create(VelvetUi);
        errdefer allocator.destroy(self);

        clay.Clay_SetMaxElementCount(6144);
        const min_mem: usize = @intCast(clay.Clay_MinMemorySize());
        const clay_mem = try allocator.alloc(u8, min_mem);
        errdefer allocator.free(clay_mem);

        self.* = .{
            .allocator = allocator,
            .clay_mem = clay_mem,
            .clay_ctx = undefined,
            .measure_bridge = .{ .func = measure_fn, .user_data = measure_user_data },
            .frame_arena = std.heap.ArenaAllocator.init(allocator),
        };

        const arena = clay.Clay_CreateArenaWithCapacityAndMemory(clay_mem.len, clay_mem.ptr);
        const ctx = clay.Clay_Initialize(
            arena,
            .{ .width = theme.VIRTUAL_WIDTH, .height = theme.VIRTUAL_HEIGHT },
            .{ .errorHandlerFunction = clayErrorHandler, .userData = null },
        ) orelse return error.ClayInitFailed;
        self.clay_ctx = ctx;

        velvet_clay_set_measure_text_flat(clayMeasureFlatAdapter, &self.measure_bridge);
        return self;
    }

    pub fn deinit(self: *VelvetUi) void {
        self.frame_arena.deinit();
        self.allocator.free(self.clay_mem);
        self.allocator.destroy(self);
    }

    // =========================================================================
    // Small building blocks
    // =========================================================================

    fn allocCustom(self: *VelvetUi, elem: custom.CustomElement) *anyopaque {
        const ptr = self.frame_arena.allocator().create(custom.CustomElement) catch unreachable;
        ptr.* = elem;
        return ptr;
    }

    fn fmt(self: *VelvetUi, comptime format: []const u8, args: anytype) []const u8 {
        return std.fmt.allocPrint(self.frame_arena.allocator(), format, args) catch "";
    }

    fn dupeStr(self: *VelvetUi, s: []const u8) []const u8 {
        return self.frame_arena.allocator().dupe(u8, s) catch s;
    }

    fn measure(self: *VelvetUi, s: []const u8, font: u16, size: u16) f32 {
        return self.measure_bridge.func(s, font, size, 0, self.measure_bridge.user_data).width;
    }

    fn open(decl: clay.Clay_ElementDeclaration) void {
        clay_wrap.openElement(decl);
    }

    fn close() void {
        clay_wrap.closeElement();
    }

    fn rootFloat(x: f32, y: f32, z: i16) clay.Clay_FloatingElementConfig {
        return .{
            .offset = .{ .x = x, .y = y },
            .zIndex = z,
            .attachTo = clay.CLAY_ATTACH_TO_ROOT,
            .pointerCaptureMode = clay.CLAY_POINTER_CAPTURE_MODE_PASSTHROUGH,
        };
    }

    fn fixed(w: f32, h: f32) clay.Clay_Sizing {
        return .{ .width = clay_wrap.sizingFixed(w), .height = clay_wrap.sizingFixed(h) };
    }

    /// Opens an absolutely-positioned block (caller closes).
    fn openAbs(x: f32, y: f32, w: f32, h: f32, z: i16, dir: c_uint, gap: u16) void {
        open(.{
            .layout = .{
                .sizing = fixed(w, h),
                .childGap = gap,
                .layoutDirection = @intCast(dir),
            },
            .floating = rootFloat(x, y, z),
        });
    }

    fn text(s: []const u8, font: u16, size: u16, color: clay.Clay_Color, line_h: u16) void {
        clay_wrap.text(s, .{
            .textColor = color,
            .fontId = font,
            .fontSize = size,
            .lineHeight = line_h,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
    }

    fn textSpaced(s: []const u8, font: u16, size: u16, color: clay.Clay_Color, line_h: u16, spacing: u16) void {
        clay_wrap.text(s, .{
            .textColor = color,
            .fontId = font,
            .fontSize = size,
            .lineHeight = line_h,
            .letterSpacing = spacing,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
    }

    fn textWrap(s: []const u8, font: u16, size: u16, color: clay.Clay_Color, line_h: u16) void {
        clay_wrap.text(s, .{
            .textColor = color,
            .fontId = font,
            .fontSize = size,
            .lineHeight = line_h,
            .wrapMode = clay.CLAY_TEXT_WRAP_WORDS,
        });
    }

    fn space(w: f32, h: f32) void {
        open(.{ .layout = .{ .sizing = fixed(w, h) } });
        close();
    }

    fn growX() void {
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } } });
        close();
    }

    fn growY() void {
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(1), .height = clay_wrap.sizingGrow() } } });
        close();
    }

    fn rect(w: f32, h: f32, color: clay.Clay_Color, radius: f32) void {
        open(.{
            .layout = .{ .sizing = fixed(w, h) },
            .backgroundColor = color,
            .cornerRadius = clay_wrap.cornerRadius(radius),
        });
        close();
    }

    fn customBox(self: *VelvetUi, w: f32, h: f32, elem: custom.CustomElement) void {
        open(.{
            .layout = .{ .sizing = fixed(w, h) },
            .custom = .{ .customData = self.allocCustom(elem) },
        });
        close();
    }

    fn icon(self: *VelvetUi, kind: custom.IconKind, size: f32, color: [4]f32) void {
        self.customBox(size, size, .{ .kind = .nav_icon, .payload = .{ .nav_icon = .{ .icon = kind, .color = color } } });
    }

    fn ring(self: *VelvetUi, size: f32, fraction: f32, watched: bool, alpha: f32) void {
        self.customBox(size, size, .{ .kind = .radial_progress, .payload = .{ .radial_progress = .{
            .fraction = fraction,
            .watched = watched,
            .accent_rgb = .{ .r = theme.RGB_ACCENT[0], .g = theme.RGB_ACCENT[1], .b = theme.RGB_ACCENT[2] },
            .alpha = alpha,
        } } });
    }

    fn clearlogo(self: *VelvetUi, item: *const core.MediaItem, w: f32, h: f32, serif_px: u16, max_lines: u8, alpha: f32) void {
        self.customBox(w, h, .{ .kind = .clearlogo_image, .payload = .{ .clearlogo_image = .{
            .key = item.clearlogo_path orelse "",
            .fallback_title = item.title,
            .font_size = serif_px,
            .max_lines = max_lines,
            .tint = true,
            .align_bottom = true,
            .color = .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], alpha },
        } } });
    }

    fn dot(color: clay.Clay_Color, size: u16) void {
        text("·", theme.FONT_REGULAR, size, color, size + 8);
    }

    // =========================================================================
    // Frame entry
    // =========================================================================

    pub fn layout(self: *VelvetUi, app: *const core.AppState) clay.Clay_RenderCommandArray {
        _ = self.frame_arena.reset(.retain_capacity);
        clay.Clay_SetCurrentContext(self.clay_ctx);
        clay.Clay_SetLayoutDimensions(.{ .width = theme.VIRTUAL_WIDTH, .height = theme.VIRTUAL_HEIGHT });
        clay.Clay_BeginLayout();

        open(.{
            .id = clay_wrap.id("VelvetRoot"),
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.COLOR_TRANSPARENT,
        });

        if (app.playback.active) {
            self.buildPlaybackOsd(app);
        } else switch (app.screen_mode) {
            .browse => self.buildBrowseScreen(app),
            .detail => self.buildDetailSheet(app),
            .series_detail => self.buildSeriesScreen(app),
        }

        if (app.source_picker.open or app.source_picker.overlay_alpha.value > 0.02) {
            self.buildSourcePickerModal(app);
        }

        close(); // VelvetRoot
        return clay.Clay_EndLayout();
    }

    fn buildBackdrop(self: *VelvetUi, app: *const core.AppState, mode: custom.BackdropMode) void {
        const elem = custom.CustomElement{
            .kind = .ambient_backdrop,
            .payload = .{ .ambient_backdrop = .{
                .prev_key = app.prevBackdropKey(),
                .curr_key = app.currBackdropKey(),
                .prev_seed = app.prev_backdrop_seed,
                .curr_seed = app.curr_backdrop_seed,
                .crossfade = app.backdrop_crossfade.value,
                .ambient_rgb = app.palette.ambient.current,
                .focus_rgb = app.palette.focus.current,
                .mode = mode,
                .hero_height = 640.0,
                .elapsed_secs = app.elapsed_secs,
            } },
        };
        open(.{
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .floating = rootFloat(0, 0, 0),
            .custom = .{ .customData = self.allocCustom(elem) },
        });
        close();
    }

    /// Top bar: `velvet | ≡ Movies` (or `← Details`) on the left, local clock on the right.
    fn buildTopBar(self: *VelvetUi, app: *const core.AppState, label: []const u8, lead_icon: custom.IconKind, z: i16) void {
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, TOPBAR_H),
                .childGap = 22,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, TOPBAR_Y, z),
        });
        text("velvet", theme.FONT_SERIF, theme.SIZE_WORDMARK, theme.COLOR_INK, 52);
        rect(1, 34, theme.withAlpha(theme.COLOR_INK, 64), 0);
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(TOPBAR_H) },
            .childGap = 14,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        self.icon(lead_icon, 24, theme.N_STONE);
        text(label, theme.FONT_REGULAR, theme.SIZE_NAV, theme.COLOR_INK, 34);
        close();
        growX();
        var clk_buf: [24]u8 = undefined;
        text(self.dupeStr(app.clock.formatNow(&clk_buf)), theme.FONT_REGULAR, theme.SIZE_CLOCK, theme.COLOR_INK, 34);
        close();
    }

    /// Bottom remote hints: `← Menu` left, contextual OK hints right.
    fn buildHints(self: *VelvetUi, left: []const u8, ok_label: []const u8, hold_label: []const u8, z: i16) void {
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 36),
                .childGap = 12,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, HINTS_Y, z),
        });
        if (left.len > 0) {
            self.icon(.arrow_left, 22, theme.N_STONE);
            text(left, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_STONE, 30);
        }
        growX();
        if (ok_label.len > 0) {
            text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.COLOR_INK, 30);
            text(ok_label, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_STONE, 30);
        }
        if (hold_label.len > 0) {
            space(22, 1);
            text(hold_label, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_STONE, 30);
        }
        close();
    }

    /// One generous metadata line: `2026 · R · 2h 53m · Ends at 11:35 PM` (or `★ 8.5` for series).
    fn buildMetaLine(self: *VelvetUi, app: *const core.AppState, item: *const core.MediaItem, size: u16, with_ends: bool) void {
        const line_h: u16 = size + 10;
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(@floatFromInt(line_h)) },
            .childGap = 12,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        var first = true;
        if (item.year) |y| {
            text(self.fmt("{d}", .{y}), theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
            first = false;
        }
        if (item.certification) |c| {
            if (!first) dot(theme.COLOR_PEWTER, size);
            text(c, theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
            first = false;
        }
        if (item.isEpisodic()) {
            if (item.rating) |r| {
                if (r > 0.05) {
                    if (!first) dot(theme.COLOR_PEWTER, size);
                    self.icon(.star, @floatFromInt(size - 6), theme.N_STONE);
                    text(self.fmt("{d:.1}", .{r}), theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
                    first = false;
                }
            }
            if (item.progress) |p| {
                if (p.season != null and p.episode != null and with_ends) {
                    if (!first) dot(theme.COLOR_PEWTER, size);
                    text(self.fmt("S{d} · E{d}", .{ p.season.?, p.episode.? }), theme.FONT_BOLD, size, theme.COLOR_INK, line_h);
                }
            }
        } else {
            if (item.runtime_mins) |m| {
                var rb: [16]u8 = undefined;
                if (!first) dot(theme.COLOR_PEWTER, size);
                text(self.dupeStr(core.clock.formatRuntimeShort(m, &rb)), theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
                first = false;
            }
            if (with_ends) {
                var eb: [24]u8 = undefined;
                if (!first) dot(theme.COLOR_PEWTER, size);
                text(self.fmt("Ends at {s}", .{app.clock.formatEndsAt12(item.remainingMins(), &eb)}), theme.FONT_BOLD, size, theme.COLOR_INK, line_h);
            }
        }
        close();
    }

    // =========================================================================
    // BROWSE (Movies / TV / Anime) + Search + Settings, drawer overlay
    // =========================================================================

    fn buildBrowseScreen(self: *VelvetUi, app: *const core.AppState) void {
        const browsable = app.section.isBrowsable();
        const browse_trailer = browsable and app.trailer_surface_ready;

        if (!browse_trailer) {
            self.buildBackdrop(app, if (browsable) .hero else .calm);
        } else {
            // Full-screen dwell/Trailer-key preview plays underneath: keep text legible with soft obsidian scrims.
            self.scrim(0, 0, 1100, 1080, .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.86 }, .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.0 }, true, 1);
            self.scrim(0, 440, 1920, 640, .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.0 }, .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.94 }, false, 2);
        }

        self.buildTopBar(app, app.section.label(), .menu, 10);

        switch (app.section) {
            .search => self.buildSearchScreen(app),
            .settings => self.buildSettingsScreen(app),
            else => {
                self.buildHero(app);
                self.buildTabs(app);
                if (app.tab.hasCategoryStrip()) self.buildCategoryStrip(app);
                if (app.isLandscapeMode()) self.buildLandscapeWall(app) else self.buildPosterWall(app);
                const focused = app.focusedItem();
                const from_cw = app.tab == .continue_watching;
                const ok_label: []const u8 = if (focused) |it|
                    (if (from_cw) "Resume" else if (it.isEpisodic()) "Episodes" else "Play")
                else
                    "";
                self.buildHints("Menu", ok_label, if (focused != null) "Hold OK for details" else "", 10);
            },
        }

        self.buildDrawer(app);
    }

    fn scrim(self: *VelvetUi, x: f32, y: f32, w: f32, h: f32, top: [4]f32, bottom: [4]f32, horizontal: bool, z: i16) void {
        open(.{
            .layout = .{ .sizing = fixed(w, h) },
            .floating = rootFloat(x, y, z),
            .custom = .{ .customData = self.allocCustom(.{ .kind = .scrim_gradient, .payload = .{ .scrim_gradient = .{
                .color_top = top,
                .color_bottom = bottom,
                .horizontal = horizontal,
            } } }) },
        });
        close();
    }

    fn buildHero(self: *VelvetUi, app: *const core.AppState) void {
        const item = app.focusedItem() orelse {
            openAbs(PAD_X, HERO_Y + 40, 900, 200, 10, clay.CLAY_TOP_TO_BOTTOM, 14);
            const msg: []const u8 = if (app.tab.hasCategoryStrip() or app.feed_loading) "Gathering titles…" else "Nothing here yet";
            text(msg, theme.FONT_SERIF, 56, theme.COLOR_INK, 66);
            text("Fresh picks arrive from your Velvet Brain in a moment.", theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_STONE, 34);
            close();
            return;
        };
        openAbs(PAD_X, HERO_Y, 900, 300, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
        self.clearlogo(item, LOGO_W, LOGO_H, theme.SIZE_HERO_SERIF, 2, 1.0);
        space(1, 18);
        self.buildMetaLine(app, item, theme.SIZE_METADATA, true);
        space(1, 10);
        open(.{
            .layout = .{ .sizing = fixed(800, 68) },
            .clip = .{ .vertical = true },
        });
        textWrap(item.overview, theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_BODY, 34);
        close();
        close();
    }

    fn buildTabs(self: *VelvetUi, app: *const core.AppState) void {
        _ = self;
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 47),
                .childGap = 48,
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, TABS_Y, 10),
        });
        const tabs_focused = app.focus_zone == .top_tabs and !app.drawerOpen();
        for (0..core.FilterTab.count) |i| {
            const t: core.FilterTab = @enumFromInt(i);
            const active = (app.tab == t);
            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(47) },
                .childGap = 10,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });
            const col = if (active and tabs_focused) theme.COLOR_ACCENT else if (active) theme.COLOR_INK else theme.COLOR_STONE;
            text(t.label(), if (active) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_TAB, col, 34);
            const ul = if (active and tabs_focused) theme.COLOR_ACCENT else if (active) theme.withAlpha(theme.COLOR_INK, 230) else theme.COLOR_TRANSPARENT;
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(3) } },
                .backgroundColor = ul,
                .cornerRadius = clay_wrap.cornerRadius(1.5),
            });
            close();
            close();
        }
        close();

        // Hairline divider under the tab bar
        open(.{
            .layout = .{ .sizing = fixed(CONTENT_W, 1) },
            .backgroundColor = theme.COLOR_DIVIDER,
            .floating = rootFloat(PAD_X, DIVIDER_Y, 9),
        });
        close();
    }

    fn buildCategoryStrip(self: *VelvetUi, app: *const core.AppState) void {
        const tab = app.tab;
        const count = app.categoryCount(tab);
        const sel = app.categoryIndex(tab);
        const focused = app.focus_zone == .category_strip and !app.drawerOpen();
        const gap: f32 = 44.0;

        // Keep the selected word fully visible: shift the strip left once it would pass the right margin.
        var x_cursor: f32 = 0.0;
        var sel_right: f32 = 0.0;
        for (0..count) |i| {
            const c = app.categoryAt(tab, i) orelse break;
            const w = self.measure(c.label, theme.FONT_SERIF, theme.SIZE_STRIP);
            if (i == sel) sel_right = x_cursor + w;
            x_cursor += w + gap;
        }
        const offset: f32 = @max(0.0, sel_right - (CONTENT_W - 120.0));

        open(.{
            .layout = .{ .sizing = fixed(CONTENT_W, 56) },
            .floating = rootFloat(PAD_X, STRIP_Y, 10),
            .clip = .{ .horizontal = true, .vertical = true, .childOffset = .{ .x = -offset, .y = 0 } },
        });
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(56) },
            .childGap = @intFromFloat(gap),
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        for (0..count) |i| {
            const c = app.categoryAt(tab, i) orelse break;
            const active = i == sel;
            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(56) },
                .childGap = 4,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });
            const col = if (active and focused) theme.COLOR_ACCENT else if (active) theme.COLOR_INK else theme.withAlpha(theme.COLOR_PEWTER, 235);
            text(c.label, theme.FONT_SERIF, theme.SIZE_STRIP, col, 46);
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(2) } },
                .backgroundColor = if (active and focused) theme.COLOR_ACCENT else if (active) theme.withAlpha(theme.COLOR_INK, 140) else theme.COLOR_TRANSPARENT,
            });
            close();
            close();
        }
        close();
        close();
    }

    fn gridTop(app: *const core.AppState) f32 {
        return if (app.tab.hasCategoryStrip()) GRID_TOP_STRIP else GRID_TOP_PLAIN;
    }

    fn cardAnim(app: *const core.AppState, idx: usize) S.CardAnim {
        return app.card_anims[S.AppState.cardSlot(idx)];
    }

    fn mediaCardElem(app: *const core.AppState, item: *const core.MediaItem, idx: usize, art_key: []const u8, landscape: bool, fallback_px: u16, scrim_amt: f32, progress: f32) custom.CustomElement {
        const anim = cardAnim(app, idx);
        return .{ .kind = .media_card, .payload = .{ .media_card = .{
            .art_key = art_key,
            .fallback_title = item.title,
            .fallback_title_size = fallback_px,
            .seed = core.state.hashSeed(item.id),
            .is_landscape = landscape,
            .scale = anim.scale.value,
            .luminance = anim.luminance.value,
            .halo = anim.halo.value,
            .focus_rgb = core.Rgb.fromU8(item.palette.focus_rgb),
            .ambient_rgb = core.Rgb.fromU8(item.palette.ambient_rgb),
            .corner_radius = 10.0,
            .elapsed_secs = app.elapsed_secs,
            .reduced_motion = app.reduced_motion,
            .bottom_scrim = scrim_amt,
            .progress = progress,
            .hairline = true,
        } } };
    }

    /// Opens the clipped grid region and emits a spacer for culled rows above. Returns the first visible row.
    fn openGridClip(x: f32, top: f32, w: f32, bottom: f32, scroll: f32, pitch: f32, row_gap: f32) usize {
        open(.{
            .layout = .{
                .sizing = fixed(w + GRID_PAD * 2.0, bottom - (top - GRID_PAD)),
                .padding = .{ .left = @intFromFloat(GRID_PAD), .right = @intFromFloat(GRID_PAD), .top = @intFromFloat(GRID_PAD) },
                .childGap = @intFromFloat(row_gap),
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(x - GRID_PAD, top - GRID_PAD, 10),
            .clip = .{ .horizontal = true, .vertical = true, .childOffset = .{ .x = 0, .y = -scroll } },
        });
        const first_row: usize = @intFromFloat(@max(0.0, @floor(scroll / pitch) - 1.0));
        if (first_row > 0) space(1, @as(f32, @floatFromInt(first_row)) * pitch - row_gap);
        return first_row;
    }

    fn buildPosterWall(self: *VelvetUi, app: *const core.AppState) void {
        const count = app.gridCount();
        if (count == 0) return;
        const cols: usize = 6;
        const rows = (count + cols - 1) / cols;
        const scroll = app.grid_scroll_y.value;
        const first_row = openGridClip(PAD_X, gridTop(app), CONTENT_W, GRID_BOTTOM, scroll, S.POSTER_ROW_PITCH, S.POSTER_ROW_PITCH - S.POSTER_H);
        const last_row = @min(rows, first_row + 4);
        for (first_row..last_row) |r| {
            open(.{ .layout = .{
                .sizing = fixed(CONTENT_W, S.POSTER_H),
                .childGap = @intFromFloat(POSTER_GAP_X),
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            for (0..cols) |c| {
                const idx = r * cols + c;
                const item = app.gridItem(idx) orelse break;
                const art = item.poster_path orelse item.landscape_path orelse item.id;
                const prog: f32 = if (item.hasResume()) item.progress.?.percent / 100.0 else -1.0;
                self.customBox(S.POSTER_W, S.POSTER_H, mediaCardElem(app, item, idx, art, false, 30, 0.0, prog));
            }
            close();
        }
        close();
    }

    fn buildLandscapeWall(self: *VelvetUi, app: *const core.AppState) void {
        const count = app.gridCount();
        if (count == 0) {
            openAbs(PAD_X, GRID_TOP_PLAIN + 20, CONTENT_W, 200, 10, clay.CLAY_TOP_TO_BOTTOM, 12);
            text(self.fmt("No {s} in progress yet", .{app.section.label()}), theme.FONT_SERIF, 44, theme.COLOR_INK, 54);
            text("Move up to Trending, Popular, Genres or Lists to start something new.", theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_STONE, 34);
            close();
            return;
        }
        const cols: usize = 3;
        const rows = (count + cols - 1) / cols;
        const scroll = app.grid_scroll_y.value;
        const first_row = openGridClip(PAD_X, GRID_TOP_PLAIN, CONTENT_W, GRID_BOTTOM, scroll, S.LANDSCAPE_ROW_PITCH, S.LANDSCAPE_ROW_PITCH - S.LANDSCAPE_H);
        const last_row = @min(rows, first_row + 4);
        for (first_row..last_row) |r| {
            open(.{ .layout = .{
                .sizing = fixed(CONTENT_W, S.LANDSCAPE_H),
                .childGap = @intFromFloat(LANDSCAPE_GAP_X),
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            for (0..cols) |c| {
                const idx = r * cols + c;
                const item = app.gridItem(idx) orelse break;
                const art = item.landscape_path orelse item.backdrop_path orelse item.poster_path orelse item.id;
                var prog: f32 = -1.0;
                var sub: []const u8 = "";
                var lb: [24]u8 = undefined;
                if (item.progress) |p| {
                    prog = std.math.clamp(p.percent / 100.0, 0.0, 1.0);
                    const left = self.dupeStr(core.clock.formatLeft(item.remainingMins(), &lb));
                    sub = if (p.season != null and p.episode != null)
                        self.fmt("S{d} · E{d} · {s}", .{ p.season.?, p.episode.?, left })
                    else
                        left;
                }
                const anim = cardAnim(app, idx);
                open(.{
                    .layout = .{
                        .sizing = fixed(S.LANDSCAPE_W, S.LANDSCAPE_H),
                        .padding = .{ .left = 26, .right = 26, .top = 20, .bottom = 22 },
                        .childGap = 8,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_BOTTOM },
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    },
                    .custom = .{ .customData = self.allocCustom(mediaCardElem(app, item, idx, art, true, 0, 0.86, prog)) },
                });
                const a = std.math.clamp(0.62 + 0.38 * anim.luminance.value, 0.0, 1.0);
                self.clearlogo(item, 330, 78, 34, 2, a);
                if (sub.len > 0) text(sub, theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
                close();
            }
            close();
        }
        close();
    }

    // -------------------------------------------------------------------------
    // Drawer (450px smoked espresso glass) + collapsed edge pull
    // -------------------------------------------------------------------------
    fn buildDrawer(self: *VelvetUi, app: *const core.AppState) void {
        const t = app.drawerT();
        if (t < 0.01) {
            // Whisper-thin 4x64 ivory edge pull, vertically centered at x=16
            open(.{
                .layout = .{ .sizing = fixed(4, 64) },
                .backgroundColor = theme.withAlpha(theme.COLOR_INK, 80),
                .cornerRadius = clay_wrap.cornerRadius(2),
                .floating = rootFloat(16, 508, 30),
            });
            close();
            return;
        }

        // Soft dim of the underlying canvas (to 0.45 luminance)
        open(.{
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.rgba(10, 9, 8, 140.0 * t),
            .floating = rootFloat(0, 0, 40),
        });
        close();

        const x = -DRAWER_W * (1.0 - t);
        open(.{
            .layout = .{
                .sizing = fixed(DRAWER_W, theme.VIRTUAL_HEIGHT),
                .padding = .{ .left = 52, .right = 36, .top = 48, .bottom = 48 },
                .childGap = 0,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(24, 19, 16, 248),
            .floating = rootFloat(x, 0, 45),
        });
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(60) }, .padding = .{ .left = 20 } } });
        text("velvet", theme.FONT_SERIF, theme.SIZE_WORDMARK, theme.COLOR_INK, 52);
        close();
        space(1, 92);

        for (0..core.Section.count) |i| {
            const sec: core.Section = @enumFromInt(i);
            if (i == 3) {
                space(1, 22);
                open(.{
                    .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
                    .backgroundColor = theme.COLOR_DIVIDER,
                });
                close();
                space(1, 22);
            }
            const major = i < 3;
            const focused = app.drawerOpen() and app.drawer_idx == i;
            const active = app.section == sec;
            const row_h: f32 = if (major) 78 else 62;
            open(.{
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(row_h) },
                    .padding = .{ .left = 18, .right = 18 },
                    .childGap = 14,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .backgroundColor = if (focused) theme.COLOR_PLATE else theme.COLOR_TRANSPARENT,
                .cornerRadius = clay_wrap.cornerRadius(12),
                .border = .{ .color = if (focused) theme.COLOR_ACCENT else theme.COLOR_TRANSPARENT, .width = clay_wrap.borderAll(2) },
            });
            if (active) rect(8, 8, theme.COLOR_ACCENT, 4) else space(8, 8);
            const col = if (focused or active) theme.COLOR_INK else theme.COLOR_STONE;
            text(sec.label(), theme.FONT_SERIF, if (major) theme.SIZE_DRAWER_MAJOR else theme.SIZE_DRAWER_MINOR, col, if (major) 52 else 40);
            close();
            space(1, 6);
        }

        growY();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .padding = .{ .left = 20 }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        const brain = if (app.home) |*h| h.brain_name else "Velvet Brain";
        text(brain, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_PEWTER, 28);
        text("OK Select  ·  Right Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_PEWTER, 28);
        close();
        close();

        // Crisp right hairline
        open(.{
            .layout = .{ .sizing = fixed(1, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.COLOR_DIVIDER,
            .floating = rootFloat(x + DRAWER_W - 1, 0, 46),
        });
        close();
        _ = self;
    }

    // -------------------------------------------------------------------------
    // Search: keyboard + filters + Phone Remote hint (left), 4-col results (right)
    // -------------------------------------------------------------------------
    fn buildSearchScreen(self: *VelvetUi, app: *const core.AppState) void {
        const kb_focused = app.focus_zone == .search_keyboard and !app.drawerOpen();
        const filters_focused = app.focus_zone == .search_filters and !app.drawerOpen();
        const q = app.searchQuery();

        openAbs(PAD_X, 132, SEARCH_COL_W, 860, 10, clay.CLAY_TOP_TO_BOTTOM, 0);

        // Search input
        open(.{
            .layout = .{
                .sizing = fixed(SEARCH_COL_W, 76),
                .padding = .{ .left = 24, .right = 24 },
                .childGap = 14,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = theme.COLOR_BASALT,
            .cornerRadius = clay_wrap.cornerRadius(14),
            .border = .{ .color = theme.COLOR_DIVIDER, .width = clay_wrap.borderAll(1) },
            .clip = .{ .horizontal = true, .vertical = true },
        });
        self.icon(.search, 22, theme.N_PEWTER);
        const caret_on = app.reduced_motion or @mod(app.elapsed_secs, 1.06) < 0.62;
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(36) },
            .childGap = 3,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        if (q.len > 0) text(q, theme.FONT_REGULAR, theme.SIZE_NAV, theme.COLOR_INK, 36);
        if (kb_focused or q.len > 0) {
            open(.{ .layout = .{ .sizing = fixed(2, 32) }, .backgroundColor = if (caret_on) theme.COLOR_INK else theme.COLOR_TRANSPARENT });
            close();
        }
        if (q.len == 0) text("Search movies, shows, anime…", theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.COLOR_PEWTER, 34);
        close();
        close();
        space(1, 24);

        // 6x6 keyboard
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(SEARCH_COL_W), .height = clay_wrap.sizingFit() }, .childGap = @intFromFloat(KEY_GAP), .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        for (0..S.KEYBOARD_GRID_KEYS / S.KEYBOARD_COLS) |r| {
            open(.{ .layout = .{ .sizing = fixed(SEARCH_COL_W, KEY_H), .childGap = @intFromFloat(KEY_GAP), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            for (0..S.KEYBOARD_COLS) |c| {
                const idx = r * S.KEYBOARD_COLS + c;
                self.keyCap(S.KEYBOARD_KEYS[idx .. idx + 1], KEY_W, kb_focused and app.search_key_idx == idx, theme.SIZE_BUTTON);
            }
            close();
        }
        open(.{ .layout = .{ .sizing = fixed(SEARCH_COL_W, KEY_H), .childGap = @intFromFloat(KEY_GAP), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        for (S.KEYBOARD_ACTIONS, 0..) |label, k| {
            self.keyCap(label, KEY_W * 2.0 + KEY_GAP, kb_focused and app.search_key_idx == S.KEYBOARD_GRID_KEYS + k, theme.SIZE_HINT);
        }
        close();
        close();
        space(1, 30);

        // Filter row
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(40) }, .childGap = 30, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        for (0..core.types.SearchFilter.count) |i| {
            const f: core.types.SearchFilter = @enumFromInt(i);
            const active = app.search_filter == f;
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(40) }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
            const col = if (active and filters_focused) theme.COLOR_ACCENT else if (active) theme.COLOR_INK else theme.COLOR_STONE;
            text(f.label(), if (active) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, col, 30);
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(2) } },
                .backgroundColor = if (active and filters_focused) theme.COLOR_ACCENT else if (active) theme.withAlpha(theme.COLOR_INK, 160) else theme.COLOR_TRANSPARENT,
            });
            close();
            close();
        }
        close();
        space(1, 30);
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(SEARCH_COL_W), .height = clay_wrap.sizingFit() } } });
        textWrap("Typing on your phone? Velvet Remote sends each letter here live.", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_PEWTER, 28);
        close();
        close(); // left column

        // Results header
        const count = app.gridCount();
        openAbs(RESULTS_X, 132, theme.VIRTUAL_WIDTH - PAD_X - RESULTS_X, 56, 10, clay.CLAY_LEFT_TO_RIGHT, 16);
        const header: []const u8 = if (q.len == 0)
            "Start typing to search"
        else if (count == 0)
            self.fmt("No matches for “{s}” yet", .{q})
        else
            self.fmt("Results for “{s}”", .{q});
        text(header, theme.FONT_SERIF, theme.SIZE_STRIP, theme.COLOR_INK, 46);
        growX();
        if (count > 0) text(self.fmt("{d} {s}", .{ count, if (count == 1) "title" else "titles" }), theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_PEWTER, 46);
        close();

        if (count > 0) {
            const cols = S.SEARCH_COLS;
            const rows = (count + cols - 1) / cols;
            const scroll = app.grid_scroll_y.value;
            const w = S.SEARCH_POSTER_W * 4.0 + 40.0 * 3.0;
            const first_row = openGridClip(RESULTS_X, RESULTS_TOP, w, GRID_BOTTOM + 8, scroll, S.SEARCH_ROW_PITCH, S.SEARCH_ROW_PITCH - S.SEARCH_POSTER_H);
            const last_row = @min(rows, first_row + 4);
            for (first_row..last_row) |r| {
                open(.{ .layout = .{ .sizing = fixed(w, S.SEARCH_POSTER_H), .childGap = 40, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
                for (0..cols) |c| {
                    const idx = r * cols + c;
                    const item = app.gridItem(idx) orelse break;
                    const art = item.poster_path orelse item.landscape_path orelse item.id;
                    self.customBox(S.SEARCH_POSTER_W, S.SEARCH_POSTER_H, mediaCardElem(app, item, idx, art, false, 28, 0.0, -1.0));
                }
                close();
            }
            close();
        }

        const in_results = app.focus_zone == .search_results;
        self.buildHints("Menu", if (in_results) "Open" else "Type", if (in_results) "Hold OK for details" else "Right  Results", 10);
    }

    fn keyCap(self: *VelvetUi, label: []const u8, w: f32, focused: bool, size: u16) void {
        _ = self;
        open(.{
            .layout = .{
                .sizing = fixed(w, KEY_H),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = if (focused) theme.COLOR_PLATE_HI else theme.COLOR_PLATE,
            .cornerRadius = clay_wrap.cornerRadius(10),
            .border = .{ .color = if (focused) theme.COLOR_ACCENT else theme.COLOR_TRANSPARENT, .width = clay_wrap.borderAll(2) },
        });
        if (size <= theme.SIZE_HINT) {
            textSpaced(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, size, if (focused) theme.COLOR_INK else theme.COLOR_BODY, 30, 2);
        } else {
            text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, size, if (focused) theme.COLOR_INK else theme.COLOR_BODY, 34);
        }
        close();
    }

    // -------------------------------------------------------------------------
    // Settings
    // -------------------------------------------------------------------------
    fn buildSettingsScreen(self: *VelvetUi, app: *const core.AppState) void {
        const focused_zone = app.focus_zone == .content_grid and !app.drawerOpen();
        openAbs(PAD_X, 150, 860, 760, 10, clay.CLAY_TOP_TO_BOTTOM, 12);
        text("Settings", theme.FONT_SERIF, 56, theme.COLOR_INK, 68);
        space(1, 24);
        const labels = [_][]const u8{ "Reduced motion", "Instant trailer previews", "Audio output" };
        const values = [_][]const u8{
            if (app.reduced_motion) "On" else "Off",
            if (app.instant_trailer_enabled) "On" else "Off",
            if (app.optical_spdif_mode) "Optical S/PDIF" else "HDMI passthrough",
        };
        for (labels, 0..) |label, i| {
            const focused = focused_zone and app.settings_idx == i;
            open(.{
                .layout = .{
                    .sizing = fixed(860, 84),
                    .padding = .{ .left = 28, .right = 28 },
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .backgroundColor = if (focused) theme.COLOR_PLATE_HI else theme.COLOR_PLATE,
                .cornerRadius = clay_wrap.cornerRadius(14),
                .border = .{ .color = if (focused) theme.COLOR_ACCENT else theme.COLOR_TRANSPARENT, .width = clay_wrap.borderAll(2) },
            });
            text(label, theme.FONT_REGULAR, theme.SIZE_NAV, theme.COLOR_INK, 36);
            growX();
            text(values[i], theme.FONT_REGULAR, theme.SIZE_BUTTON, if (focused) theme.COLOR_ACCENT else theme.COLOR_STONE, 34);
            close();
        }
        space(1, 24);
        const brain = if (app.home) |*h| h.brain_name else "Velvet Brain";
        text(self.fmt("{s}  ·  OpenGL ES 3  ·  1920×1080 UI", .{brain}), theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_PEWTER, 28);
        close();
        self.buildHints("Menu", "Toggle", "", 10);
    }

    // =========================================================================
    // DETAIL & AUTO-TRAILER SHEET (long-press OK)
    // =========================================================================
    fn buildDetailSheet(self: *VelvetUi, app: *const core.AppState) void {
        const item: *const core.MediaItem = if (app.detail_item) |*d| d else return;
        self.buildBackdrop(app, .calm);
        self.buildTopBar(app, "Details", .arrow_left, 10);

        // ---- Left column (~38%)
        const left_w: f32 = 600.0;
        openAbs(PAD_X, 176, left_w, 800, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
        self.clearlogo(item, left_w, LOGO_H, theme.SIZE_HERO_SERIF, 2, 1.0);
        space(1, 24);
        self.buildMetaLine(app, item, theme.SIZE_BUTTON, true);
        space(1, 14);
        open(.{ .layout = .{ .sizing = fixed(left_w, 99) }, .clip = .{ .vertical = true } });
        textWrap(item.overview, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 33);
        close();

        if (item.hasResume()) {
            const p = item.progress.?;
            const frac = std.math.clamp(p.percent / 100.0, 0.0, 1.0);
            const bar_w: f32 = 486.0;
            space(1, 26);
            open(.{ .layout = .{ .sizing = fixed(bar_w, 4), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT }, .backgroundColor = theme.withAlpha(theme.COLOR_INK, 56), .cornerRadius = clay_wrap.cornerRadius(2) });
            rect(@max(4.0, bar_w * frac), 4, theme.COLOR_ACCENT, 2);
            close();
            space(1, 10);
            open(.{ .layout = .{ .sizing = fixed(bar_w, 30), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            var wb: [24]u8 = undefined;
            text(self.fmt("Watched {s}", .{core.clock.formatDurationSecs(@floatCast(p.position_secs), &wb)}), theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            growX();
            var lb: [24]u8 = undefined;
            text(self.dupeStr(core.clock.formatLeft(item.remainingMins(), &lb)), theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            close();
        }
        space(1, 30);

        // Buttons: 2-column grid with a crisp champagne focus ring (2px, 2px gap)
        var abuf: [5]core.types.DetailAction = undefined;
        const actions = app.detailActions(&abuf);
        const sel = @min(app.detail_action_idx, actions.len -| 1);
        const cell_w: f32 = 296.0;
        var i: usize = 0;
        while (i < actions.len) : (i += 2) {
            open(.{ .layout = .{ .sizing = fixed(left_w, 72), .childGap = 8, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            for (i..@min(i + 2, actions.len)) |k| {
                self.detailButton(app, item, actions[k], cell_w, app.focus_zone == .detail_actions and k == sel);
            }
            close();
            space(1, 8);
        }
        space(1, 22);
        if (item.genres.len > 0) {
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(30) }, .childGap = 12, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            for (item.genres[0..@min(item.genres.len, 4)], 0..) |g, gi| {
                if (gi > 0) dot(theme.COLOR_PEWTER, theme.SIZE_HINT);
                text(g, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            }
            if (item.director) |d| {
                dot(theme.COLOR_PEWTER, theme.SIZE_HINT);
                text(self.fmt("Dir. {s}", .{d}), theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            }
            close();
        }
        close();

        // ---- Right column: 16:9 cinema trailer stage
        const r = S.TRAILER_STAGE_RECT;
        // Frame ground
        open(.{
            .layout = .{ .sizing = fixed(r[2] + 2, r[3] + 2) },
            .backgroundColor = theme.rgba(4, 4, 3, 255),
            .cornerRadius = clay_wrap.cornerRadius(6),
            .floating = rootFloat(r[0] - 1, r[1] - 1, 8),
        });
        close();
        if (app.trailer_surface_ready) {
            open(.{
                .layout = .{ .sizing = fixed(r[2], r[3]) },
                .floating = rootFloat(r[0], r[1], 9),
                .custom = .{ .customData = self.allocCustom(.{ .kind = .video_hole, .payload = .{ .video_hole = .{ .active = true } } }) },
            });
            close();
        } else {
            const still = item.backdrop_path orelse item.landscape_path orelse item.poster_path orelse item.id;
            const elem = custom.CustomElement{ .kind = .media_card, .payload = .{ .media_card = .{
                .art_key = still,
                .fallback_title = "",
                .fallback_title_size = 0,
                .seed = core.state.hashSeed(item.id),
                .is_landscape = true,
                .scale = 1.0,
                .luminance = 0.92,
                .halo = 0.0,
                .focus_rgb = core.Rgb.fromU8(item.palette.focus_rgb),
                .ambient_rgb = core.Rgb.fromU8(item.palette.ambient_rgb),
                .corner_radius = 5.0,
                .elapsed_secs = app.elapsed_secs,
                .reduced_motion = app.reduced_motion,
                .bottom_scrim = if (app.trailer_active) 0.55 else 0.0,
                .progress = -1.0,
                .hairline = false,
            } } };
            open(.{
                .layout = .{
                    .sizing = fixed(r[2], r[3]),
                    .padding = .{ .left = 28, .bottom = 24 },
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_BOTTOM },
                },
                .floating = rootFloat(r[0], r[1], 9),
                .custom = .{ .customData = self.allocCustom(elem) },
            });
            if (app.trailer_active) text("Loading trailer…", theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 30);
            close();
        }
        // Hairline frame
        open(.{
            .layout = .{ .sizing = fixed(r[2] + 2, r[3] + 2) },
            .cornerRadius = clay_wrap.cornerRadius(6),
            .border = .{ .color = theme.COLOR_DIVIDER, .width = clay_wrap.borderAll(1) },
            .floating = rootFloat(r[0] - 1, r[1] - 1, 11),
        });
        close();

        // Slim 3px ivory scrub + trailer caption
        const frac: f32 = if (app.trailer_surface_ready) app.playback.progressFraction() else 0.0;
        open(.{
            .layout = .{ .sizing = fixed(r[2], 12) },
            .floating = rootFloat(r[0], r[1] + r[3] + 22, 10),
            .custom = .{ .customData = self.allocCustom(.{ .kind = .scrub_bar, .payload = .{ .scrub_bar = .{
                .fraction = frac,
                .focused = false,
                .accent_rgb = .{ .r = theme.N_INK[0], .g = theme.N_INK[1], .b = theme.N_INK[2] },
                .alpha = 1.0,
                .thin = true,
            } } }) },
        });
        close();
        openAbs(r[0], r[1] + r[3] + 46, r[2], 34, 10, clay.CLAY_LEFT_TO_RIGHT, 14);
        text(if (item.hasTrailer()) "Official trailer" else "No trailer available", theme.FONT_BOLD, theme.SIZE_HINT, theme.COLOR_INK, 30);
        growX();
        if (app.trailer_surface_ready and app.playback.dur_secs > 1.0) {
            var pb: [16]u8 = undefined;
            var db: [16]u8 = undefined;
            const pos = self.dupeStr(core.clock.formatDurationSecs(app.playback.pos_secs, &pb));
            text(self.fmt("{s} / {s}", .{ pos, core.clock.formatDurationSecs(app.playback.dur_secs, &db) }), theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            dot(theme.COLOR_PEWTER, theme.SIZE_HINT);
        }
        if (item.hasTrailer()) text(if (app.trailer_muted) "Muted" else "Sound on", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
        close();

        const back_label = self.fmt("Back to {s}", .{app.section.label()});
        self.buildHints(back_label, "", "", 10);
    }

    fn detailButton(self: *VelvetUi, app: *const core.AppState, item: *const core.MediaItem, act: core.types.DetailAction, cell_w: f32, focused: bool) void {
        const primary = act == .play;
        const label: []const u8 = switch (act) {
            .play => if (item.hasResume()) "Resume" else "Play",
            .choose_source => "Choose Source",
            .play_from_beginning => "From Beginning",
            .episodes => "Episodes",
            .trailer_audio => if (app.trailer_muted) "Trailer Sound Off" else "Trailer Sound On",
        };
        const ic: custom.IconKind = switch (act) {
            .play => .play,
            .choose_source => .sources,
            .play_from_beginning => .restart,
            .episodes => .episodes,
            .trailer_audio => .audio,
        };
        open(.{
            .layout = .{ .sizing = fixed(cell_w, 72), .padding = clay_wrap.paddingAll(4) },
            .cornerRadius = clay_wrap.cornerRadius(14),
            .border = .{ .color = if (focused) theme.COLOR_ACCENT else theme.COLOR_TRANSPARENT, .width = clay_wrap.borderAll(2) },
        });
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() },
                .padding = .{ .left = 22, .right = 16 },
                .childGap = 14,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (primary) theme.COLOR_INK else if (focused) theme.COLOR_PLATE_HI else theme.rgba(242, 239, 234, 20),
            .cornerRadius = clay_wrap.cornerRadius(10),
            .border = .{ .color = if (primary) theme.COLOR_TRANSPARENT else theme.withAlpha(theme.COLOR_INK, 40), .width = clay_wrap.borderAll(1) },
        });
        self.icon(ic, 20, if (primary) theme.norm(theme.COLOR_ON_ACCENT) else theme.N_INK);
        text(label, if (primary) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BUTTON, if (primary) theme.COLOR_ON_ACCENT else theme.COLOR_INK, 34);
        close();
        close();
    }

    // =========================================================================
    // SEASONS & EPISODES (Fable expanding rows)
    // =========================================================================
    fn buildSeriesScreen(self: *VelvetUi, app: *const core.AppState) void {
        self.buildBackdrop(app, .editorial);
        const series = &app.series;

        // Top: ← TV Shows (serif) + clock
        open(.{
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH - SERIES_LEFT_X - PAD_X, TOPBAR_H),
                .childGap = 16,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(SERIES_LEFT_X, TOPBAR_Y, 10),
        });
        self.icon(.arrow_left, 26, theme.N_STONE);
        text(app.section.label(), theme.FONT_SERIF, theme.SIZE_WORDMARK, theme.COLOR_INK, 52);
        growX();
        var clk_buf: [24]u8 = undefined;
        text(self.dupeStr(app.clock.formatNow(&clk_buf)), theme.FONT_REGULAR, theme.SIZE_CLOCK, theme.COLOR_INK, 34);
        close();

        // ---- Left editorial column
        if (series.item) |*item| {
            openAbs(SERIES_LEFT_X, 160, SERIES_LEFT_W, 520, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
            self.clearlogo(item, SERIES_LEFT_W, LOGO_H, 64, 2, 1.0);
            space(1, 26);
            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(35) },
                .childGap = 12,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            var first = true;
            if (item.year) |y| {
                text(self.fmt("{d}", .{y}), theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_STONE, 35);
                first = false;
            }
            if (item.certification) |c| {
                if (!first) dot(theme.COLOR_PEWTER, theme.SIZE_METADATA);
                text(c, theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_STONE, 35);
                first = false;
            }
            if (series.seasons.len > 0) {
                if (!first) dot(theme.COLOR_PEWTER, theme.SIZE_METADATA);
                text(self.fmt("{d} {s}", .{ series.seasons.len, if (series.seasons.len == 1) "season" else "seasons" }), theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_STONE, 35);
                first = false;
            }
            if (item.rating) |rt| {
                if (rt > 0.05) {
                    if (!first) dot(theme.COLOR_PEWTER, theme.SIZE_METADATA);
                    self.icon(.star, 19, theme.N_STONE);
                    text(self.fmt("{d:.1}", .{rt}), theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_STONE, 35);
                }
            }
            close();
            space(1, 18);
            open(.{ .layout = .{ .sizing = fixed(SERIES_LEFT_W, 144) }, .clip = .{ .vertical = true } });
            textWrap(item.overview, theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_BODY, 36);
            close();
            close();
        }

        // Season stack (bottom-anchored, windowed to 4 rows)
        const n_seasons = series.seasons.len;
        if (n_seasons > 0) {
            const visible: usize = @min(n_seasons, 4);
            const stack_h = @as(f32, @floatFromInt(visible)) * S.SEASON_ROW_H;
            const focus_idx = if (app.focus_zone == .series_seasons) app.season_idx else series.activeSeasonIndex();
            const first: usize = if (focus_idx >= visible) focus_idx + 1 - visible else 0;
            open(.{
                .layout = .{ .sizing = fixed(SERIES_LEFT_W, stack_h + 1), .layoutDirection = clay.CLAY_TOP_TO_BOTTOM },
                .floating = rootFloat(SERIES_LEFT_X, 1000 - stack_h, 10),
                .clip = .{ .vertical = true, .horizontal = true },
            });
            for (first..@min(n_seasons, first + visible)) |si| {
                const s = &series.seasons[si];
                const active = s.season_number == series.active_season;
                const focused = app.focus_zone == .series_seasons and si == app.season_idx;
                rect(SERIES_LEFT_W, 1, theme.COLOR_DIVIDER, 0);
                open(.{ .layout = .{
                    .sizing = fixed(SERIES_LEFT_W, S.SEASON_ROW_H - 1),
                    .childGap = 16,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .childGap = 4, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
                const col = if (focused) theme.COLOR_ACCENT else if (active) theme.COLOR_INK else theme.COLOR_PEWTER;
                text(s.name, theme.FONT_SERIF, theme.SIZE_SEASON, col, 50);
                open(.{
                    .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(2) } },
                    .backgroundColor = if (active or focused) theme.COLOR_ACCENT else theme.COLOR_TRANSPARENT,
                });
                close();
                close();
                growX();
                if (s.episode_count > 0) {
                    text(self.fmt("{d} of {d}", .{ @min(s.watched_count, s.episode_count), s.episode_count }), theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_STONE, 35);
                    const done = s.watched_count >= s.episode_count;
                    const frac = @as(f32, @floatFromInt(s.watched_count)) / @as(f32, @floatFromInt(s.episode_count));
                    self.ring(30, frac, done, 0.9);
                }
                close();
            }
            close();
        }

        // ---- Right expanding episode list
        open(.{
            .layout = .{
                .sizing = fixed(EP_LIST_W + 16, EP_LIST_BOTTOM - EP_LIST_TOP),
                .padding = .{ .left = 8, .right = 8, .top = 6 },
                .childGap = @intFromFloat(S.EPISODE_ROW_GAP),
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(EP_LIST_X - 8, EP_LIST_TOP, 10),
            .clip = .{ .vertical = true, .childOffset = .{ .x = 0, .y = -app.episode_scroll_y.value } },
        });
        if (series.episodes.len == 0) {
            text(if (series.loading) "Loading episodes…" else "No episodes listed yet", theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.COLOR_PEWTER, 40);
        } else {
            const scroll = app.episode_scroll_y.value;
            const viewport = EP_LIST_BOTTOM - EP_LIST_TOP;
            var y: f32 = 0.0;
            var skipped: f32 = 0.0;
            for (series.episodes, 0..) |*ep, ei| {
                const e = app.episode_expand[ei % S.MAX_EPISODE_ANIM].value;
                const h = S.EPISODE_ROW_COMPACT + (S.EPISODE_ROW_EXPANDED - S.EPISODE_ROW_COMPACT) * e;
                if (y + h < scroll - 40.0) {
                    skipped += h + S.EPISODE_ROW_GAP;
                    y += h + S.EPISODE_ROW_GAP;
                    continue;
                }
                if (y > scroll + viewport + 40.0) break;
                if (skipped > 0.0) {
                    space(1, skipped - S.EPISODE_ROW_GAP);
                    skipped = 0.0;
                }
                self.episodeRow(app, ep, ei, e, h);
                y += h + S.EPISODE_ROW_GAP;
            }
        }
        close();

        self.buildHints(self.fmt("Back to {s}", .{app.section.label()}), "Play", "Hold OK for sources", 10);
    }

    fn episodeRow(self: *VelvetUi, app: *const core.AppState, ep: *const core.types.EpisodeItem, idx: usize, e: f32, h: f32) void {
        const focused_row = idx == app.episode_idx;
        const list_focused = app.focus_zone == .series_episodes;
        const pad_x: f32 = 20.0 * e;
        const pad_y: f32 = 10.0 * e;
        const still_w: f32 = 220.0 + (384.0 - 220.0) * e;
        const still_h: f32 = still_w * 9.0 / 16.0;
        const watched = ep.isWatched();
        const ring_alpha: f32 = if (list_focused) e else e * 0.45;

        open(.{
            .layout = .{
                .sizing = fixed(EP_LIST_W, h),
                .padding = .{ .left = @intFromFloat(pad_x), .right = @intFromFloat(20.0 + 4.0 * e), .top = @intFromFloat(pad_y), .bottom = @intFromFloat(pad_y) },
                .childGap = @intFromFloat(28.0 + 8.0 * e),
                .childAlignment = .{ .y = if (e > 0.5) clay.CLAY_ALIGN_Y_TOP else clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = theme.rgba(242, 239, 234, 10.0 * e),
            .cornerRadius = clay_wrap.cornerRadius(16),
            .border = .{ .color = theme.rgba(233, 218, 187, 255.0 * ring_alpha), .width = clay_wrap.borderAll(2) },
            .clip = .{ .vertical = true },
        });

        const still_key = ep.still_path orelse "";
        const prog: f32 = if (ep.inProgress()) ep.progress.?.percent / 100.0 else -1.0;
        const seed = core.state.hashSeed(ep.title) +% @as(u32, ep.episode);
        const tint = if (app.series.item) |*it| it.palette else core.AdaptivePalette.default;
        self.customBox(still_w, still_h, .{ .kind = .media_card, .payload = .{ .media_card = .{
            .art_key = still_key,
            .fallback_title = "",
            .fallback_title_size = 0,
            .seed = seed,
            .is_landscape = true,
            .scale = 1.0,
            .luminance = if (watched and !focused_row) 0.55 else if (focused_row) 1.0 else 0.82,
            .halo = 0.0,
            .focus_rgb = core.Rgb.fromU8(tint.focus_rgb),
            .ambient_rgb = core.Rgb.fromU8(tint.ambient_rgb),
            .corner_radius = 10.0,
            .elapsed_secs = app.elapsed_secs,
            .reduced_motion = app.reduced_motion,
            .bottom_scrim = 0.0,
            .progress = prog,
            .hairline = true,
        } } });

        if (e > 0.5) {
            // Expanded: kicker, large serif title, 3-line overview
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() }, .padding = .{ .top = 4 }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
            var kicker: []const u8 = undefined;
            var is_next = false;
            if (app.series.next_up) |n| is_next = n.season == ep.season and n.episode == ep.episode;
            if (ep.inProgress()) {
                kicker = self.fmt("{s}  ·  {d} min left", .{ if (is_next) "Next up" else "Continue", ep.remainingMins() });
            } else if (is_next) {
                kicker = self.fmt("Next up  ·  {d} min", .{ep.runtime_mins orelse 0});
            } else {
                kicker = self.fmt("Episode {d}  ·  {d} min", .{ ep.episode, ep.runtime_mins orelse 0 });
            }
            text(kicker, theme.FONT_REGULAR, theme.SIZE_HINT + 2, if (is_next or ep.inProgress()) theme.COLOR_ACCENT else theme.COLOR_STONE, 30);
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(52) }, .childGap = 18, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT }, .clip = .{ .horizontal = true, .vertical = true } });
            text(self.fmt("{d}", .{ep.episode}), theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE_FOCUS, theme.COLOR_PEWTER, 52);
            text(ep.title, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE_FOCUS, theme.COLOR_INK, 52);
            close();
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(99) } }, .clip = .{ .vertical = true } });
            textWrap(ep.overview, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 33);
            close();
            close();
        } else {
            open(.{ .layout = .{ .sizing = fixed(44, 44), .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
            text(self.fmt("{d}", .{ep.episode}), theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE, theme.COLOR_PEWTER, 44);
            close();
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(46) } }, .clip = .{ .horizontal = true, .vertical = true } });
            text(ep.title, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE, if (watched) theme.COLOR_BODY else theme.COLOR_INK, 46);
            close();
            if (ep.runtime_mins) |m| text(self.fmt("{d} min", .{m}), theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.COLOR_STONE, 34);
            if (watched) {
                self.ring(30, 1.0, true, 0.85);
            } else if (ep.inProgress()) {
                self.ring(30, ep.progress.?.percent / 100.0, false, 0.95);
            } else {
                space(30, 30);
            }
        }
        close();
    }

    // =========================================================================
    // SOURCE PICKER MODAL (Choose Source / long-press episode / OSD Sources)
    // =========================================================================
    fn buildSourcePickerModal(self: *VelvetUi, app: *const core.AppState) void {
        const a = app.source_picker.overlay_alpha.value;
        open(.{
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = theme.rgba(10, 9, 8, 214.0 * a),
            .floating = rootFloat(0, 0, 60),
        });
        open(.{
            .layout = .{
                .sizing = fixed(1340, 710),
                .padding = .{ .left = 36, .right = 36, .top = 30, .bottom = 26 },
                .childGap = 18,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(24, 19, 16, 245.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(20),
            .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 36.0 * a), .width = clay_wrap.borderAll(1) },
        });

        // Header
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .childGap = 16, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_BOTTOM }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .childGap = 2, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        text("Choose Source", theme.FONT_SERIF, theme.SIZE_SEASON, theme.fade(theme.COLOR_INK, a), 50);
        const modal_title = if (app.source_picker.title().len > 0) app.source_picker.title() else "Resolved streams";
        text(modal_title, theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, a), 30);
        close();
        if (app.source_picker.response) |resp| {
            text(self.fmt("{d} sources  ·  {d} ms", .{ resp.candidates.len, resp.elapsed_ms }), theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 30);
        }
        close();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } }, .backgroundColor = theme.fade(theme.COLOR_DIVIDER, a) });
        close();

        // Ranked rows — strictly bounded & clipped (1268x492)
        open(.{
            .layout = .{
                .sizing = fixed(1268, 492),
                .padding = .{ .left = 4, .right = 4, .top = 6, .bottom = 6 },
                .childGap = 12,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .clip = .{ .horizontal = true, .vertical = true, .childOffset = .{ .x = 0, .y = -app.source_picker.scroll_y.value } },
        });
        if (app.source_picker.response) |resp| {
            if (resp.candidates.len == 0) {
                text("No cached streams found for this title — press Back to close.", theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.fade(theme.COLOR_STONE, a), 34);
            }
            const max_rows = @min(resp.candidates.len, 36);
            for (resp.candidates[0..max_rows], 0..) |*cand, idx| self.sourceRow(cand, idx == app.source_picker.selected_idx, a);
        } else {
            text("Finding the best sources for your setup…", theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.fade(theme.COLOR_STONE, a), 34);
        }
        close();

        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        text("Up / Down Choose   ·   OK Play   ·   Back Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 28);
        close();
        close();
        close();
    }

    fn sourceRow(self: *VelvetUi, cand: *const core.StreamCandidate, sel: bool, a: f32) void {
        open(.{
            .layout = .{
                .sizing = fixed(1260, 86),
                .padding = .{ .left = 24, .right = 24 },
                .childGap = 22,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = theme.rgba(242, 239, 234, @as(f32, if (sel) 26.0 else 10.0) * a),
            .cornerRadius = clay_wrap.cornerRadius(14),
            .border = .{ .color = if (sel) theme.fade(theme.COLOR_ACCENT, a) else theme.COLOR_TRANSPARENT, .width = clay_wrap.borderAll(2) },
        });
        const res: []const u8 = switch (cand.parsed.resolution) {
            2160 => "4K",
            1080 => "1080p",
            720 => "720p",
            else => "SD",
        };
        open(.{ .layout = .{ .sizing = fixed(104, 60), .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
        text(res, theme.FONT_SERIF, if (res.len <= 2) 40 else 30, theme.fade(if (sel) theme.COLOR_ACCENT else theme.COLOR_INK, a), 50);
        close();

        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(850), .height = clay_wrap.sizingFit() }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM }, .clip = .{ .horizontal = true } });
        var sz_buf: [24]u8 = undefined;
        const size_str = self.dupeStr(core.clock.formatFileSize(cand.size_bytes, &sz_buf));
        const hdr = if (cand.parsed.hdr.len > 0 and !std.mem.eql(u8, cand.parsed.hdr, "SDR")) self.fmt("{s}  ·  ", .{cand.parsed.hdr}) else "";
        const kind = if (cand.parsed.is_remux) "Remux  ·  " else if (cand.parsed.is_webdl) "WEB-DL  ·  " else "";
        text(self.fmt("{s}{s}{s}  ·  {s} {s}  ·  {s}", .{ kind, hdr, cand.parsed.codec, cand.parsed.audio, cand.parsed.channels, size_str }), theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_BODY, a), 30);
        const trunc_title = blk: {
            const max_len: usize = 92;
            if (cand.raw_title.len <= max_len) break :blk cand.raw_title;
            const end = core.state.utf8Floor(cand.raw_title, max_len - 1);
            break :blk self.fmt("{s}…", .{cand.raw_title[0..end]});
        };
        text(trunc_title, theme.FONT_REGULAR, 18, theme.fade(theme.COLOR_PEWTER, a), 24);
        close();

        growX();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .childGap = 4, .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT }, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        const avail = if (cand.cached)
            (if (cand.debrid_provider) |dp| self.fmt("Cached · {s}", .{dp}) else "Cached")
        else
            self.fmt("{d} seeders", .{cand.seeders});
        text(avail, theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(if (cand.cached) theme.COLOR_ACCENT else theme.COLOR_STONE, a), 28);
        const optical: []const u8 = switch (cand.optical_badge) {
            .optical_native => "Optical native",
            .optical_downmix => "Optical downmix",
            .optical_heavy => "Heavy for optical",
            .unknown => "Audio unverified",
        };
        text(optical, theme.FONT_REGULAR, 18, theme.fade(if (cand.optical_badge == .optical_native) theme.COLOR_STONE else theme.COLOR_PEWTER, a), 24);
        close();
        close();
    }

    // =========================================================================
    // TRANSPARENT PLAYBACK OSD (alpha = 0 center over native SurfaceView video)
    // =========================================================================
    fn buildPlaybackOsd(self: *VelvetUi, app: *const core.AppState) void {
        const a = app.osd_alpha.value;
        if (a <= 0.01) return;
        const canvas = [3]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0 };

        self.scrim(0, 0, theme.VIRTUAL_WIDTH, 240, .{ canvas[0], canvas[1], canvas[2], 0.82 * a }, .{ canvas[0], canvas[1], canvas[2], 0.0 }, false, 20);
        self.scrim(0, 760, theme.VIRTUAL_WIDTH, 320, .{ canvas[0], canvas[1], canvas[2], 0.0 }, .{ canvas[0], canvas[1], canvas[2], 0.9 * a }, false, 20);

        // Top: serif title + quiet stream line; right: clock + Ends at
        openAbs(PAD_X, 52, CONTENT_W, 110, 22, clay.CLAY_LEFT_TO_RIGHT, 20);
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        const play_title = if (app.playback.title().len > 0) app.playback.title() else "Now Playing";
        text(play_title, theme.FONT_SERIF, theme.SIZE_WORDMARK + 4, theme.fade(theme.COLOR_INK, a), 58);
        if (app.playback.badge().len > 0) text(app.playback.badge(), theme.FONT_REGULAR, theme.SIZE_HINT + 2, theme.fade(theme.COLOR_STONE, a), 30);
        close();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .childGap = 4, .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT }, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        var now_buf: [24]u8 = undefined;
        text(self.dupeStr(app.clock.formatNow(&now_buf)), theme.FONT_REGULAR, theme.SIZE_CLOCK, theme.fade(theme.COLOR_INK, a), 34);
        var end_buf: [24]u8 = undefined;
        text(self.fmt("Ends at {s}", .{app.clock.formatEndsAt12(app.playback.remainingMins(), &end_buf)}), theme.FONT_REGULAR, theme.SIZE_HINT + 2, theme.fade(theme.COLOR_ACCENT, a), 30);
        close();
        close();

        // Bottom: scrub row + quiet controls
        openAbs(PAD_X, 900, CONTENT_W, 40, 22, clay.CLAY_LEFT_TO_RIGHT, 20);
        var pos_buf: [24]u8 = undefined;
        text(self.dupeStr(core.clock.formatDurationSecs(app.playback.pos_secs, &pos_buf)), theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_INK, a), 40);
        open(.{
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(40) } },
            .custom = .{ .customData = self.allocCustom(.{ .kind = .scrub_bar, .payload = .{ .scrub_bar = .{
                .fraction = app.playback.progressFraction(),
                .focused = app.playback.osd_control == .scrub,
                .accent_rgb = .{ .r = theme.RGB_ACCENT[0], .g = theme.RGB_ACCENT[1], .b = theme.RGB_ACCENT[2] },
                .alpha = a,
                .thin = false,
            } } }) },
        });
        close();
        var dur_buf: [24]u8 = undefined;
        text(self.dupeStr(core.clock.formatDurationSecs(app.playback.dur_secs, &dur_buf)), theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, a), 40);
        close();

        openAbs(PAD_X, 962, CONTENT_W, 60, 22, clay.CLAY_LEFT_TO_RIGHT, 12);
        self.osdButton(if (app.playback.paused) "Resume" else "Pause", if (app.playback.paused) .play else .pause, app.playback.osd_control == .play_pause, a);
        self.osdButton(self.fmt("Audio  {s}", .{app.playback.audio_track_label}), .audio, app.playback.osd_control == .audio, a);
        self.osdButton(self.fmt("Subtitles  {s}", .{app.playback.subtitle_label}), .subtitles, app.playback.osd_control == .subtitles, a);
        self.osdButton("Sources", .sources, app.playback.osd_control == .sources, a);
        growX();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(60) }, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
        text("Back  Stop", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 28);
        close();
        close();
    }

    fn osdButton(self: *VelvetUi, label: []const u8, ic: custom.IconKind, focused: bool, a: f32) void {
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(56) },
                .padding = .{ .left = 20, .right = 22 },
                .childGap = 12,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = theme.rgba(242, 239, 234, @as(f32, if (focused) 30.0 else 12.0) * a),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = if (focused) theme.fade(theme.COLOR_ACCENT, a) else theme.COLOR_TRANSPARENT, .width = clay_wrap.borderAll(2) },
        });
        self.icon(ic, 18, .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], a });
        text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_INK, a), 30);
        close();
    }
};
