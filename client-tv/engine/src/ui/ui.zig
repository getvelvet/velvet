const std = @import("std");
const core = @import("../core/core.zig");
const clay_wrap = @import("clay_c.zig");
const clay = clay_wrap.c;
const theme = @import("theme.zig");
const custom = @import("custom.zig");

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

/// Swappable Clay 10-foot cinema UI layout engine.
/// Consumes `core.AppState` and produces `Clay_RenderCommandArray` in 1920x1080 virtual coordinates.
pub const VelvetUi = struct {
    allocator: std.mem.Allocator,
    clay_mem: []u8,
    clay_ctx: *clay.Clay_Context,
    measure_bridge: MeasureBridge,

    // Per-frame scratch arenas (reset every frame, zero per-frame heap churn!)
    frame_arena: std.heap.ArenaAllocator,

    pub fn init(
        allocator: std.mem.Allocator,
        measure_fn: MeasureTextFn,
        measure_user_data: ?*anyopaque,
    ) !*VelvetUi {
        const self = try allocator.create(VelvetUi);
        errdefer allocator.destroy(self);

        clay.Clay_SetMaxElementCount(4096);
        const min_mem: usize = @intCast(clay.Clay_MinMemorySize());
        const clay_mem = try allocator.alloc(u8, min_mem);
        errdefer allocator.free(clay_mem);

        self.* = .{
            .allocator = allocator,
            .clay_mem = clay_mem,
            .clay_ctx = undefined,
            .measure_bridge = .{
                .func = measure_fn,
                .user_data = measure_user_data,
            },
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

    pub fn layout(self: *VelvetUi, app: *const core.AppState) clay.Clay_RenderCommandArray {
        _ = self.frame_arena.reset(.retain_capacity);
        clay.Clay_SetCurrentContext(self.clay_ctx);
        clay.Clay_SetLayoutDimensions(.{ .width = theme.VIRTUAL_WIDTH, .height = theme.VIRTUAL_HEIGHT });
        clay.Clay_BeginLayout();

        // Root 1920x1080 container
        clay_wrap.openElement(.{
            .id = clay_wrap.id("VelvetRoot"),
            .layout = .{
                .sizing = .{
                    .width = clay_wrap.sizingFixed(theme.VIRTUAL_WIDTH),
                    .height = clay_wrap.sizingFixed(theme.VIRTUAL_HEIGHT),
                },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = theme.COLOR_TRANSPARENT,
        });

        if (app.playback.active) {
            self.buildPlaybackOsd(app);
        } else {
            self.buildHomeOrBrowse(app);
        }

        if (app.source_picker.open or app.source_picker.overlay_alpha.value > 0.02) {
            self.buildSourcePickerModal(app);
        }

        clay_wrap.closeElement(); // VelvetRoot
        return clay.Clay_EndLayout();
    }

    // -------------------------------------------------------------------------
    // HOME (Continue Watching) & BROWSE / FLIXINFO STAGE
    // -------------------------------------------------------------------------
    fn buildHomeOrBrowse(self: *VelvetUi, app: *const core.AppState) void {
        const is_landscape = app.isLandscapeMode();
        const is_settings = (app.section == .settings);
        const focus_rgb = app.palette.focus.current;
        const ambient_rgb = app.palette.ambient.current;
        const accent_clay = theme.adaptiveLegible(focus_rgb, 255.0);

        // 1. Full-screen GPU-blurred ambient fanart + vignette backdrop (floating at z=0).
        // Skipped when an instant trailer is actively rendering on the underlying SurfaceView
        // so the hardware-decoded video shines cleanly through the top hero stage!
        if (!app.trailer_surface_ready) {
            const bg_payload = self.allocCustom(.{
                .kind = .ambient_backdrop,
                .payload = .{
                    .ambient_backdrop = .{
                        .prev_key = app.prevBackdropKey(),
                        .curr_key = app.currBackdropKey(),
                        .prev_seed = app.prev_backdrop_seed,
                        .curr_seed = app.curr_backdrop_seed,
                        .crossfade = app.backdrop_crossfade.value,
                        .ambient_rgb = ambient_rgb,
                        .focus_rgb = focus_rgb,
                        .full_bleed_hero = (!is_landscape and !is_settings),
                        .hero_height = 468.0,
                        .elapsed_secs = app.elapsed_secs,
                    },
                },
            });

            clay_wrap.openElement(.{
                .id = clay_wrap.id("AmbientBackdrop"),
                .layout = .{
                    .sizing = .{
                        .width = clay_wrap.sizingFixed(theme.VIRTUAL_WIDTH),
                        .height = clay_wrap.sizingFixed(theme.VIRTUAL_HEIGHT),
                    },
                },
                .floating = .{
                    .attachTo = clay.CLAY_ATTACH_TO_ROOT,
                    .zIndex = 0,
                    .pointerCaptureMode = clay.CLAY_POINTER_CAPTURE_MODE_PASSTHROUGH,
                },
                .custom = .{ .customData = bg_payload },
            });
            clay_wrap.closeElement();
        }

        // 2. Main Foreground Layout (Left Pill Rail + Right Stage)
        clay_wrap.openElement(.{
            .id = clay_wrap.id("MainShell"),
            .layout = .{
                .sizing = .{
                    .width = clay_wrap.sizingFixed(theme.VIRTUAL_WIDTH),
                    .height = clay_wrap.sizingFixed(theme.VIRTUAL_HEIGHT),
                },
                .padding = .{ .left = 42, .right = 48, .top = 34, .bottom = 28 },
                .childGap = 34,
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = .{
                .attachTo = clay.CLAY_ATTACH_TO_ROOT,
                .zIndex = 10,
            },
        });

        // Left Pill Rail (240px)
        self.buildLeftRail(app, accent_clay, focus_rgb);

        // Right Workspace Column
        clay_wrap.openElement(.{
            .id = clay_wrap.id("RightWorkspace"),
            .layout = .{
                .sizing = .{
                    .width = clay_wrap.sizingGrow(),
                    .height = clay_wrap.sizingGrow(),
                },
                .childGap = if (is_landscape) 26 else 18,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
        });

        // Top Filter Pills + Wall Clock
        self.buildTopBar(app, accent_clay, focus_rgb);

        if (is_settings) {
            self.buildSettingsStage(app, accent_clay, focus_rgb);
        } else if (is_landscape) {
            self.buildContinueWatchingGrid(app, accent_clay, focus_rgb);
        } else {
            self.buildFlixInfoBrowseStage(app, accent_clay, focus_rgb);
        }

        clay_wrap.closeElement(); // RightWorkspace
        clay_wrap.closeElement(); // MainShell
    }

    fn buildLeftRail(
        self: *VelvetUi,
        app: *const core.AppState,
        accent_clay: clay.Clay_Color,
        focus_rgb: core.Rgb,
    ) void {
        clay_wrap.openElement(.{
            .id = clay_wrap.id("LeftRail"),
            .layout = .{
                .sizing = .{
                    .width = clay_wrap.sizingFixed(236.0),
                    .height = clay_wrap.sizingGrow(),
                },
                .childGap = 14,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
        });

        // Velvet Brand Wordmark Pill Header
        clay_wrap.openElement(.{
            .id = clay_wrap.id("BrandHeader"),
            .layout = .{
                .sizing = .{
                    .width = clay_wrap.sizingGrow(),
                    .height = clay_wrap.sizingFixed(58.0),
                },
                .padding = .{ .left = 18, .right = 14, .top = 0, .bottom = 0 },
                .childGap = 12,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });
        // Accent dot
        clay_wrap.openElement(.{
            .id = clay_wrap.id("BrandDot"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(12.0), .height = clay_wrap.sizingFixed(12.0) },
            },
            .backgroundColor = accent_clay,
            .cornerRadius = clay_wrap.cornerRadius(6.0),
        });
        clay_wrap.closeElement();

        clay_wrap.text("VELVET", .{
            .textColor = theme.COLOR_TEXT,
            .fontId = theme.FONT_BOLD,
            .fontSize = 24,
            .letterSpacing = 4,
            .lineHeight = 28,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement(); // BrandHeader

        // Spacer
        clay_wrap.openElement(.{
            .id = clay_wrap.id("RailTopSpacer"),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(1), .height = clay_wrap.sizingFixed(8) } },
        });
        clay_wrap.closeElement();

        const sections = [_]core.Section{ .movies, .tv_shows, .anime, .search, .settings };
        const icons = [_]custom.IconKind{ .movies, .tv, .anime, .search, .settings };

        for (sections, 0..) |sec, idx| {
            const is_active = (app.section == sec);
            const is_focused = (app.focus_zone == .left_rail and is_active);

            const pill_payload = self.allocCustom(.{
                .kind = .focus_pill,
                .payload = .{
                    .focus_pill = .{
                        .fill_top = if (is_focused)
                            .{ 28.0 / 255.0, 25.0 / 255.0, 42.0 / 255.0, 0.94 }
                        else if (is_active)
                            .{ 22.0 / 255.0, 20.0 / 255.0, 34.0 / 255.0, 0.88 }
                        else
                            .{ 14.0 / 255.0, 12.0 / 255.0, 22.0 / 255.0, 0.72 },
                        .fill_bottom = if (is_focused)
                            .{ 18.0 / 255.0, 16.0 / 255.0, 30.0 / 255.0, 0.96 }
                        else
                            .{ 10.0 / 255.0, 9.0 / 255.0, 16.0 / 255.0, 0.78 },
                        .border_color = if (is_focused)
                            .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 0.98 }
                        else if (is_active)
                            .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 0.45 }
                        else
                            .{ 67.0 / 255.0, 65.0 / 255.0, 76.0 / 255.0, 0.35 },
                        .border_width = if (is_focused) 2.5 else 1.2,
                        .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                        .glow_strength = if (is_focused) 0.55 else 0.0,
                        .glow_spread = 18.0,
                        .corner_radius = 29.0,
                        .fill_fraction = 0.0,
                        .fill_accent = .{ 0, 0, 0, 0 },
                    },
                },
            });

            clay_wrap.openElement(.{
                .id = clay_wrap.idi("NavPill", @intCast(idx)),
                .layout = .{
                    .sizing = .{
                        .width = clay_wrap.sizingGrow(),
                        .height = clay_wrap.sizingFixed(58.0),
                    },
                    .padding = .{ .left = 20, .right = 20, .top = 0, .bottom = 0 },
                    .childGap = 15,
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .custom = .{ .customData = pill_payload },
            });

            const icon_col: [4]f32 = if (is_focused or is_active)
                .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 1.0 }
            else
                .{ 178.0 / 255.0, 176.0 / 255.0, 192.0 / 255.0, 0.92 };

            const icon_payload = self.allocCustom(.{
                .kind = .nav_icon,
                .payload = .{ .nav_icon = .{ .icon = icons[idx], .color = icon_col } },
            });
            clay_wrap.openElement(.{
                .id = clay_wrap.idi("NavIcon", @intCast(idx)),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(22.0), .height = clay_wrap.sizingFixed(22.0) },
                },
                .custom = .{ .customData = icon_payload },
            });
            clay_wrap.closeElement();

            clay_wrap.text(sec.label(), .{
                .textColor = if (is_focused) accent_clay else if (is_active) theme.COLOR_TEXT else theme.COLOR_TEXT_SUB,
                .fontId = if (is_active or is_focused) theme.FONT_BOLD else theme.FONT_REGULAR,
                .fontSize = 21,
                .letterSpacing = 0,
                .lineHeight = 26,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });

            clay_wrap.closeElement(); // NavPill
        }

        // Bottom device & audio status pill inside left rail
        clay_wrap.openElement(.{
            .id = clay_wrap.id("RailFlexSpacer"),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(1), .height = clay_wrap.sizingGrow() } },
        });
        clay_wrap.closeElement();

        clay_wrap.openElement(.{
            .id = clay_wrap.id("RailStatus"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                .padding = clay_wrap.paddingXY(16, 12),
                .childGap = 6,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(14, 12, 22, 180),
            .cornerRadius = clay_wrap.cornerRadius(16.0),
            .border = .{ .color = theme.rgba(67, 65, 76, 110), .width = clay_wrap.borderAll(1) },
        });
        const brain_label = if (app.home) |*h| h.brain_name else "Velvet Brain";
        clay_wrap.text("OPTICAL SPDIF", .{
            .textColor = theme.COLOR_OPTICAL_NATIVE_FG,
            .fontId = theme.FONT_BOLD,
            .fontSize = 15,
            .lineHeight = 19,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.text(brain_label, .{
            .textColor = theme.COLOR_TEXT_MUTED,
            .fontId = theme.FONT_REGULAR,
            .fontSize = 15,
            .lineHeight = 19,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement(); // RailStatus

        clay_wrap.closeElement(); // LeftRail
    }

    fn buildTopBar(
        self: *VelvetUi,
        app: *const core.AppState,
        accent_clay: clay.Clay_Color,
        focus_rgb: core.Rgb,
    ) void {
        clay_wrap.openElement(.{
            .id = clay_wrap.id("TopBar"),
            .layout = .{
                .sizing = .{
                    .width = clay_wrap.sizingGrow(),
                    .height = clay_wrap.sizingFixed(58.0),
                },
                .padding = .{ .left = 26, .right = 26, .top = 0, .bottom = 0 },
                .childGap = 14,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });

        const tabs = [_]core.FilterTab{ .continue_watching, .trending, .popular };
        for (tabs, 0..) |t, idx| {
            const is_active = (app.tab == t);
            const is_focused = (app.focus_zone == .top_tabs and is_active);

            const pill_payload = self.allocCustom(.{
                .kind = .focus_pill,
                .payload = .{
                    .focus_pill = .{
                        .fill_top = if (is_focused)
                            .{ 32.0 / 255.0, 28.0 / 255.0, 48.0 / 255.0, 0.94 }
                        else if (is_active)
                            .{ 20.0 / 255.0, 18.0 / 255.0, 30.0 / 255.0, 0.88 }
                        else
                            .{ 14.0 / 255.0, 12.0 / 255.0, 22.0 / 255.0, 0.68 },
                        .fill_bottom = if (is_focused)
                            .{ 20.0 / 255.0, 18.0 / 255.0, 32.0 / 255.0, 0.95 }
                        else
                            .{ 10.0 / 255.0, 9.0 / 255.0, 16.0 / 255.0, 0.74 },
                        .border_color = if (is_focused)
                            .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 1.0 }
                        else if (is_active)
                            .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 0.42 }
                        else
                            .{ 67.0 / 255.0, 65.0 / 255.0, 76.0 / 255.0, 0.30 },
                        .border_width = if (is_focused) 2.2 else 1.2,
                        .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                        .glow_strength = if (is_focused) 0.50 else 0.0,
                        .glow_spread = 16.0,
                        .corner_radius = 27.0,
                        .fill_fraction = 0.0,
                        .fill_accent = .{ 0, 0, 0, 0 },
                    },
                },
            });

            clay_wrap.openElement(.{
                .id = clay_wrap.idi("TabPill", @intCast(idx)),
                .layout = .{
                    .sizing = .{
                        .width = clay_wrap.sizingFit(),
                        .height = clay_wrap.sizingFixed(54.0),
                    },
                    .padding = clay_wrap.paddingXY(28, 0),
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                },
                .custom = .{ .customData = pill_payload },
            });

            clay_wrap.text(t.label(), .{
                .textColor = if (is_focused or is_active) accent_clay else theme.COLOR_TEXT_SUB,
                .fontId = if (is_active or is_focused) theme.FONT_BOLD else theme.FONT_REGULAR,
                .fontSize = 20,
                .lineHeight = 24,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });
            clay_wrap.closeElement();
        }

        // Breadcrumb divider & focused title whisper in browse mode
        if (!app.isLandscapeMode()) {
            if (app.focusedItem()) |item| {
                clay_wrap.openElement(.{
                    .id = clay_wrap.id("TopBreadcrumb"),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() },
                        .padding = .{ .left = 10, .right = 0, .top = 0, .bottom = 0 },
                        .childGap = 8,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    },
                });
                const crumb = self.fmt("{s}  »  {s}", .{ app.section.label(), item.title });
                clay_wrap.text(crumb, .{
                    .textColor = theme.COLOR_TEXT_MUTED,
                    .fontId = theme.FONT_REGULAR,
                    .fontSize = 18,
                    .lineHeight = 22,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });
                clay_wrap.closeElement();
            }
        }

        // Push clock to far right
        clay_wrap.openElement(.{
            .id = clay_wrap.id("TopBarSpacer"),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
        });
        clay_wrap.closeElement();

        var clk_buf: [24]u8 = undefined;
        const clk_str = self.fmt("{s}", .{app.clock.formatNow(&clk_buf)});
        clay_wrap.text(clk_str, .{
            .textColor = theme.COLOR_TEXT,
            .fontId = theme.FONT_BOLD,
            .fontSize = theme.SIZE_CLOCK,
            .lineHeight = 30,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });

        clay_wrap.closeElement(); // TopBar
    }

    // -------------------------------------------------------------------------
    // CONTINUE WATCHING: 3-Column 16:9 Landscape Wall
    // -------------------------------------------------------------------------
    fn buildContinueWatchingGrid(
        self: *VelvetUi,
        app: *const core.AppState,
        accent_clay: clay.Clay_Color,
        focus_rgb: core.Rgb,
    ) void {
        const rail = app.activeRail();
        const items: []const core.MediaItem = if (rail) |r| r.items else &.{};
        if (items.len == 0) {
            clay_wrap.openElement(.{
                .id = clay_wrap.id("CwEmptyState"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() },
                    .padding = .{ .left = 36, .right = 36, .top = 120, .bottom = 40 },
                    .childGap = 12,
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                },
            });
            const empty_title = self.fmt("No {s} in progress yet", .{app.section.label()});
            clay_wrap.text(empty_title, .{
                .textColor = theme.COLOR_TEXT,
                .fontId = theme.FONT_BOLD,
                .fontSize = 30,
                .lineHeight = 38,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });
            clay_wrap.text("Move up to Trending or Popular to start something new.", .{
                .textColor = theme.COLOR_TEXT_MUTED,
                .fontId = theme.FONT_REGULAR,
                .fontSize = 20,
                .lineHeight = 26,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });
            clay_wrap.closeElement();
            return;
        }

        // Scrollable clipped card grid area (generous 28px padding so focused 1.065x spring + halo never clips)
        clay_wrap.openElement(.{
            .id = clay_wrap.id("ContinueGridClip"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() },
                .padding = .{ .left = 26, .right = 26, .top = 28, .bottom = 20 },
                .childGap = 28,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .clip = .{
                .horizontal = false,
                .vertical = true,
                .childOffset = .{ .x = 0.0, .y = -app.grid_scroll_y.value },
            },
        });

        const cols: usize = 3;
        const card_w: f32 = 482.0;
        const card_h: f32 = 272.0;
        const rows = (items.len + cols - 1) / cols;

        for (0..rows) |r| {
            clay_wrap.openElement(.{
                .id = clay_wrap.idi("CwRow", @intCast(r)),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(card_h) },
                    .childGap = 28,
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
            });

            for (0..cols) |c_idx| {
                const idx = r * cols + c_idx;
                if (idx >= items.len) break;
                const item = &items[idx];
                const anim = if (idx < core.state.MAX_CARD_ANIM) app.card_anims[idx] else core.state.CardAnim{};
                const art_key = item.landscape_path orelse item.backdrop_path orelse item.poster_path orelse item.id;

                var prog_pct: f32 = -1.0;
                var watched = false;
                var season: u16 = 0;
                var episode: u16 = 0;
                if (item.progress) |p| {
                    prog_pct = p.percent;
                    watched = p.watched;
                    season = p.season orelse 0;
                    episode = p.episode orelse 0;
                }

                const card_payload = self.allocCustom(.{
                    .kind = .media_card,
                    .payload = .{
                        .media_card = .{
                            .art_key = art_key,
                            .title = item.title,
                            .seed = core.state.hashSeed(item.id),
                            .is_landscape = true,
                            .scale = anim.scale.value,
                            .luminance = anim.luminance.value,
                            .halo = anim.halo.value,
                            .focus_rgb = core.Rgb.fromU8(item.palette.focus_rgb),
                            .ambient_rgb = core.Rgb.fromU8(item.palette.ambient_rgb),
                            .corner_radius = 16.0,
                            .elapsed_secs = app.elapsed_secs,
                            .reduced_motion = app.reduced_motion,
                            .progress_percent = prog_pct,
                            .watched = watched,
                            .season = season,
                            .episode = episode,
                            .year = item.year orelse 2026,
                        },
                    },
                });

                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("CwCard", @intCast(idx)),
                    .layout = .{
                        .sizing = .{
                            .width = clay_wrap.sizingFixed(card_w),
                            .height = clay_wrap.sizingFixed(card_h),
                        },
                        .padding = .{ .left = 18, .right = 18, .top = 14, .bottom = 14 },
                        .childGap = 8,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_BOTTOM },
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    },
                    .custom = .{ .customData = card_payload },
                });

                // Card bottom overlay: Clearlogo/title + SDF radial progress pie + remaining time
                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("CwOverlay", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                        .childGap = 12,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                        .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                    },
                });

                if (prog_pct >= 0.0) {
                    const pie_payload = self.allocCustom(.{
                        .kind = .radial_progress,
                        .payload = .{
                            .radial_progress = .{
                                .fraction = std.math.clamp(prog_pct / 100.0, 0.0, 1.0),
                                .watched = watched,
                                .accent_rgb = core.Rgb{ .r = 0.24, .g = 0.86, .b = 0.46 },
                            },
                        },
                    });
                    clay_wrap.openElement(.{
                        .id = clay_wrap.idi("CwPie", @intCast(idx)),
                        .layout = .{
                            .sizing = .{ .width = clay_wrap.sizingFixed(28.0), .height = clay_wrap.sizingFixed(28.0) },
                        },
                        .custom = .{ .customData = pie_payload },
                    });
                    clay_wrap.closeElement();
                }

                // Clearlogo-style bold title + subtle episode/remaining line
                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("CwTitleCol", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                        .childGap = 2,
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    },
                });
                clay_wrap.text(item.title, .{
                    .textColor = theme.COLOR_TEXT,
                    .fontId = theme.FONT_BOLD,
                    .fontSize = 22,
                    .lineHeight = 25,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });
                const sub_line = if (season > 0 and episode > 0)
                    self.fmt("S{d} · E{d}  ·  {d}m left", .{ season, episode, item.remainingMins() })
                else
                    self.fmt("{d}m left", .{item.remainingMins()});
                clay_wrap.text(sub_line, .{
                    .textColor = theme.COLOR_TEXT_SUB,
                    .fontId = theme.FONT_REGULAR,
                    .fontSize = 15,
                    .lineHeight = 19,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });
                clay_wrap.closeElement(); // CwTitleCol
                clay_wrap.closeElement(); // CwOverlay
                clay_wrap.closeElement(); // CwCard
            }

            clay_wrap.closeElement(); // CwRow
        }

        clay_wrap.closeElement(); // ContinueGridClip

        // Focused item cinema footer strip (Ends at + synopsis whisper + controls)
        if (app.focusedItem()) |item| {
            var end_buf: [24]u8 = undefined;
            const ends_at = app.clock.formatEndsAt12(item.remainingMins(), &end_buf);
            var rt_buf: [32]u8 = undefined;
            const rt = core.clock.formatRuntime(item.remainingMins(), &rt_buf);

            const footer_payload = self.allocCustom(.{
                .kind = .focus_pill,
                .payload = .{
                    .focus_pill = .{
                        .fill_top = .{ 18.0 / 255.0, 16.0 / 255.0, 28.0 / 255.0, 0.90 },
                        .fill_bottom = .{ 12.0 / 255.0, 10.0 / 255.0, 18.0 / 255.0, 0.94 },
                        .border_color = .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 0.42 },
                        .border_width = 1.2,
                        .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                        .glow_strength = 0.16,
                        .glow_spread = 14.0,
                        .corner_radius = 18.0,
                        .fill_fraction = 0.0,
                        .fill_accent = .{ 0, 0, 0, 0 },
                    },
                },
            });

            clay_wrap.openElement(.{
                .id = clay_wrap.id("CwFooter"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(74.0) },
                    .padding = clay_wrap.paddingXY(24, 14),
                    .childGap = 18,
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .custom = .{ .customData = footer_payload },
            });

            clay_wrap.text(item.title, .{
                .textColor = theme.COLOR_TEXT,
                .fontId = theme.FONT_BOLD,
                .fontSize = 22,
                .lineHeight = 26,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });

            const meta = self.fmt("{s} left  ·  Ends at: {s}", .{ rt, ends_at });
            clay_wrap.text(meta, .{
                .textColor = accent_clay,
                .fontId = theme.FONT_BOLD,
                .fontSize = 19,
                .lineHeight = 24,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });

            clay_wrap.openElement(.{
                .id = clay_wrap.id("CwFooterGrow"),
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
            });
            clay_wrap.closeElement();

            clay_wrap.text("OK Resume  ·  Hold OK Sources", .{
                .textColor = theme.COLOR_TEXT_MUTED,
                .fontId = theme.FONT_REGULAR,
                .fontSize = 17,
                .lineHeight = 22,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });

            clay_wrap.closeElement(); // CwFooter
        }
    }

    // -------------------------------------------------------------------------
    // BROWSE / FLIXINFO STAGE: Full-bleed Hero + Dimmed 6-Column 2:3 Poster Wall
    // -------------------------------------------------------------------------
    fn buildFlixInfoBrowseStage(
        self: *VelvetUi,
        app: *const core.AppState,
        accent_clay: clay.Clay_Color,
        focus_rgb: core.Rgb,
    ) void {
        const rail = app.activeRail() orelse return;
        const focused = app.focusedItem();

        // 1. Upper Hero Stage (296px tall — crisp balance over full-bleed GPU-blurred fanart + scrim)
        clay_wrap.openElement(.{
            .id = clay_wrap.id("HeroStage"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(296.0) },
                .padding = .{ .left = 26, .right = 24, .top = 10, .bottom = 4 },
                .childGap = 13,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
        });

        if (focused) |item| {
            // Large Clearlogo-style Hero Title
            clay_wrap.openElement(.{
                .id = clay_wrap.id("HeroTitleWrap"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(940.0), .height = clay_wrap.sizingFit() },
                },
            });
            clay_wrap.text(item.title, .{
                .textColor = theme.COLOR_TEXT,
                .fontId = theme.FONT_BOLD,
                .fontSize = theme.SIZE_HERO_TITLE,
                .lineHeight = 52,
                .wrapMode = clay.CLAY_TEXT_WRAP_WORDS,
            });
            clay_wrap.closeElement();

            // Adaptive-tinted metadata row: Premiered · Rated · Genre · Runtime · Ends at: HH:MM
            clay_wrap.openElement(.{
                .id = clay_wrap.id("HeroMetaRow"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                    .childGap = 14,
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
            });

            var rt_buf: [32]u8 = undefined;
            const rt_str = self.dupeStr(core.clock.formatRuntime(item.runtime_mins orelse 118, &rt_buf));
            var end_buf: [24]u8 = undefined;
            const end_str = self.dupeStr(app.clock.formatEndsAt12(item.remainingMins(), &end_buf));
            const genre_str = if (item.genres.len > 0) item.genres[0] else "Cinema";
            const prem_str = if (item.premiered) |p| p else if (item.year) |y| self.fmt("{d}", .{y}) else "2026";
            const cert_str = item.certification orelse "PG-13";

            self.metaSegment("Premiered", prem_str, accent_clay, 0);
            self.metaDot(0);
            self.metaSegment("Rated", cert_str, accent_clay, 1);
            self.metaDot(1);
            self.metaSegment("Genre", genre_str, accent_clay, 2);
            self.metaDot(2);
            self.metaSegment("Runtime", rt_str, accent_clay, 3);
            self.metaDot(3);
            self.metaSegment("Ends at", end_str, accent_clay, 4);

            clay_wrap.closeElement(); // HeroMetaRow

            // Adaptive subtle hairline divider
            clay_wrap.openElement(.{
                .id = clay_wrap.id("HeroDivider"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(760.0), .height = clay_wrap.sizingFixed(2.0) },
                },
                .backgroundColor = theme.withAlpha(accent_clay, 85.0),
                .cornerRadius = clay_wrap.cornerRadius(1.0),
            });
            clay_wrap.closeElement();

            // 3-line Synopsis (capped cleanly so it never overlaps lower grid)
            clay_wrap.openElement(.{
                .id = clay_wrap.id("HeroSynopsisBox"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(890.0), .height = clay_wrap.sizingFixed(86.0) },
                },
                .clip = .{ .horizontal = false, .vertical = true, .childOffset = .{ .x = 0, .y = 0 } },
            });
            clay_wrap.text(item.overview, .{
                .textColor = theme.COLOR_TEXT_SUB,
                .fontId = theme.FONT_REGULAR,
                .fontSize = theme.SIZE_SYNOPSIS,
                .lineHeight = 28,
                .wrapMode = clay.CLAY_TEXT_WRAP_WORDS,
            });
            clay_wrap.closeElement();

            // Technical & Instant Trailer Pill Row
            clay_wrap.openElement(.{
                .id = clay_wrap.id("HeroBadgesRow"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(40.0) },
                    .childGap = 12,
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
            });

            self.staticBadge("4K DV · HDR10", theme.COLOR_SURFACE_ALT, theme.COLOR_TEXT, theme.COLOR_DIVIDER, 100);
            self.staticBadge("OPTICAL NATIVE", theme.COLOR_OPTICAL_NATIVE_BG, theme.COLOR_OPTICAL_NATIVE_FG, theme.COLOR_OPTICAL_NATIVE_FG, 101);
            if (item.rating) |rat| {
                if (rat > 0.05) {
                    // Rating badge with crisp SDF 5-point star (zero font missing-glyph tofu!)
                    clay_wrap.openElement(.{
                        .id = clay_wrap.id("HeroRatingBadge"),
                        .layout = .{
                            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(34.0) },
                            .padding = clay_wrap.paddingXY(14, 0),
                            .childGap = 7,
                            .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                        },
                        .backgroundColor = theme.rgba(30, 26, 42, 230),
                        .cornerRadius = clay_wrap.cornerRadius(17.0),
                        .border = .{ .color = theme.withAlpha(accent_clay, 140), .width = clay_wrap.borderAll(1) },
                    });
                    const star_payload = self.allocCustom(.{
                        .kind = .nav_icon,
                        .payload = .{
                            .nav_icon = .{
                                .icon = .star,
                                .color = .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 1.0 },
                            },
                        },
                    });
                    clay_wrap.openElement(.{
                        .id = clay_wrap.id("HeroRatingStar"),
                        .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(15.0), .height = clay_wrap.sizingFixed(15.0) } },
                        .custom = .{ .customData = star_payload },
                    });
                    clay_wrap.closeElement();

                    const rat_txt = self.fmt("{d:.1}", .{rat});
                    clay_wrap.text(rat_txt, .{
                        .textColor = accent_clay,
                        .fontId = theme.FONT_BOLD,
                        .fontSize = theme.SIZE_BADGE,
                        .lineHeight = 19,
                        .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                    });
                    clay_wrap.closeElement();
                }
            }

            // Playback / Trailer hint pill
            const dwell = app.trailerDwellProgress();
            const trailer_label = if (app.trailer_active)
                "Trailer Preview Active  ·  T Audio"
            else if (dwell > 0.05)
                "Instant Trailer Preview..."
            else if (app.instant_trailer_enabled)
                "Instant Trailer  ·  Hold OK Sources"
            else
                "OK Play  ·  Hold OK Sources";

            const trailer_payload = self.allocCustom(.{
                .kind = .focus_pill,
                .payload = .{
                    .focus_pill = .{
                        .fill_top = .{ 20.0 / 255.0, 18.0 / 255.0, 30.0 / 255.0, 0.88 },
                        .fill_bottom = .{ 14.0 / 255.0, 12.0 / 255.0, 22.0 / 255.0, 0.92 },
                        .border_color = .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 0.55 },
                        .border_width = 1.2,
                        .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                        .glow_strength = if (app.trailer_active) 0.40 else 0.0,
                        .glow_spread = 12.0,
                        .corner_radius = 18.0,
                        .fill_fraction = dwell,
                        .fill_accent = .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 0.28 },
                    },
                },
            });

            clay_wrap.openElement(.{
                .id = clay_wrap.id("TrailerDwellPill"),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(36.0) },
                    .padding = clay_wrap.paddingXY(16, 0),
                    .childGap = 8,
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .custom = .{ .customData = trailer_payload },
            });
            clay_wrap.text(trailer_label, .{
                .textColor = theme.COLOR_TEXT,
                .fontId = theme.FONT_BOLD,
                .fontSize = 15,
                .lineHeight = 19,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });
            clay_wrap.closeElement();

            clay_wrap.closeElement(); // HeroBadgesRow
        }

        clay_wrap.closeElement(); // HeroStage

        // 2. Section Strip above Poster Grid
        clay_wrap.openElement(.{
            .id = clay_wrap.id("GridHeaderStrip"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(30.0) },
                .padding = .{ .left = 26, .right = 26, .top = 0, .bottom = 0 },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });
        clay_wrap.text(rail.title, .{
            .textColor = theme.COLOR_TEXT,
            .fontId = theme.FONT_BOLD,
            .fontSize = 22,
            .lineHeight = 26,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.openElement(.{
            .id = clay_wrap.id("GridHeaderSpacer"),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
        });
        clay_wrap.closeElement();

        const count_str = self.fmt("{d} titles", .{rail.items.len});
        clay_wrap.text(count_str, .{
            .textColor = theme.COLOR_TEXT_MUTED,
            .fontId = theme.FONT_REGULAR,
            .fontSize = 18,
            .lineHeight = 22,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement(); // GridHeaderStrip

        // 3. Lower 6-Column 2:3 Dimmed Poster Wall (28px padding gives full room for 1.065x spring + 24px halo!)
        clay_wrap.openElement(.{
            .id = clay_wrap.id("PosterGridClip"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() },
                .padding = .{ .left = 26, .right = 26, .top = 28, .bottom = 16 },
                .childGap = 26,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .clip = .{
                .horizontal = false,
                .vertical = true,
                .childOffset = .{ .x = 0.0, .y = -app.grid_scroll_y.value },
            },
        });

        const cols: usize = 6;
        const poster_w: f32 = 230.0;
        const poster_h: f32 = 334.0;
        const rows = (rail.items.len + cols - 1) / cols;

        for (0..rows) |r| {
            clay_wrap.openElement(.{
                .id = clay_wrap.idi("PosterRow", @intCast(r)),
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(poster_h) },
                    .childGap = 24,
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
            });

            for (0..cols) |c_idx| {
                const idx = r * cols + c_idx;
                if (idx >= rail.items.len) break;
                const item = &rail.items[idx];
                const anim = if (idx < core.state.MAX_CARD_ANIM) app.card_anims[idx] else core.state.CardAnim{};
                const art_key = item.poster_path orelse item.landscape_path orelse item.id;

                var prog_pct: f32 = -1.0;
                var watched = false;
                if (item.progress) |p| {
                    prog_pct = p.percent;
                    watched = p.watched;
                }

                const card_payload = self.allocCustom(.{
                    .kind = .media_card,
                    .payload = .{
                        .media_card = .{
                            .art_key = art_key,
                            .title = item.title,
                            .seed = core.state.hashSeed(item.id),
                            .is_landscape = false,
                            .scale = anim.scale.value,
                            .luminance = anim.luminance.value,
                            .halo = anim.halo.value,
                            .focus_rgb = core.Rgb.fromU8(item.palette.focus_rgb),
                            .ambient_rgb = core.Rgb.fromU8(item.palette.ambient_rgb),
                            .corner_radius = 16.0,
                            .elapsed_secs = app.elapsed_secs,
                            .reduced_motion = app.reduced_motion,
                            .progress_percent = prog_pct,
                            .watched = watched,
                            .season = 0,
                            .episode = 0,
                            .year = item.year orelse 2026,
                        },
                    },
                });

                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("PosterCard", @intCast(idx)),
                    .layout = .{
                        .sizing = .{
                            .width = clay_wrap.sizingFixed(poster_w),
                            .height = clay_wrap.sizingFixed(poster_h),
                        },
                        .padding = .{ .left = 14, .right = 14, .top = 14, .bottom = 14 },
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_BOTTOM },
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    },
                    .custom = .{ .customData = card_payload },
                });

                // Bottom title & watched/progress badge
                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("PosterBottom", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                        .childGap = 8,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                        .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                    },
                });

                if (watched or prog_pct > 2.0) {
                    const pie_payload = self.allocCustom(.{
                        .kind = .radial_progress,
                        .payload = .{
                            .radial_progress = .{
                                .fraction = if (watched) 1.0 else std.math.clamp(prog_pct / 100.0, 0.0, 1.0),
                                .watched = watched,
                                .accent_rgb = core.Rgb{ .r = 0.24, .g = 0.86, .b = 0.46 },
                            },
                        },
                    });
                    clay_wrap.openElement(.{
                        .id = clay_wrap.idi("PosterPie", @intCast(idx)),
                        .layout = .{
                            .sizing = .{ .width = clay_wrap.sizingFixed(24.0), .height = clay_wrap.sizingFixed(24.0) },
                        },
                        .custom = .{ .customData = pie_payload },
                    });
                    clay_wrap.closeElement();
                }

                clay_wrap.text(item.title, .{
                    .textColor = theme.withAlpha(theme.COLOR_TEXT, if (anim.halo.value > 0.3) 255.0 else 225.0),
                    .fontId = theme.FONT_BOLD,
                    .fontSize = 18,
                    .lineHeight = 22,
                    .wrapMode = clay.CLAY_TEXT_WRAP_WORDS,
                });

                clay_wrap.closeElement(); // PosterBottom
                clay_wrap.closeElement(); // PosterCard
            }

            clay_wrap.closeElement(); // PosterRow
        }

        clay_wrap.closeElement(); // PosterGridClip
    }

    fn metaSegment(self: *VelvetUi, label: []const u8, value: []const u8, accent: clay.Clay_Color, idx: u32) void {
        clay_wrap.openElement(.{
            .id = clay_wrap.idi("MetaSeg", idx),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() },
                .childGap = 6,
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });
        const lbl = self.fmt("{s}:", .{label});
        clay_wrap.text(lbl, .{
            .textColor = accent,
            .fontId = theme.FONT_BOLD,
            .fontSize = theme.SIZE_METADATA,
            .lineHeight = 24,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.text(value, .{
            .textColor = theme.COLOR_TEXT,
            .fontId = theme.FONT_REGULAR,
            .fontSize = theme.SIZE_METADATA,
            .lineHeight = 24,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();
    }

    fn metaDot(_: *VelvetUi, idx: u32) void {
        clay_wrap.openElement(.{
            .id = clay_wrap.idi("MetaDot", idx),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() } },
        });
        clay_wrap.text("·", .{
            .textColor = theme.COLOR_TEXT_MUTED,
            .fontId = theme.FONT_BOLD,
            .fontSize = theme.SIZE_METADATA,
            .lineHeight = 24,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();
    }

    fn staticBadge(
        _: *VelvetUi,
        label: []const u8,
        bg: clay.Clay_Color,
        fg: clay.Clay_Color,
        border_col: clay.Clay_Color,
        idx: u32,
    ) void {
        clay_wrap.openElement(.{
            .id = clay_wrap.idi("Badge", idx),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(34.0) },
                .padding = clay_wrap.paddingXY(14, 0),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = bg,
            .cornerRadius = clay_wrap.cornerRadius(17.0),
            .border = .{ .color = border_col, .width = clay_wrap.borderAll(1) },
        });
        clay_wrap.text(label, .{
            .textColor = fg,
            .fontId = theme.FONT_BOLD,
            .fontSize = theme.SIZE_BADGE,
            .lineHeight = 19,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();
    }

    // -------------------------------------------------------------------------
    // SETTINGS STAGE
    // -------------------------------------------------------------------------
    fn buildSettingsStage(
        _: *VelvetUi,
        app: *const core.AppState,
        accent_clay: clay.Clay_Color,
        focus_rgb: core.Rgb,
    ) void {
        _ = focus_rgb;
        clay_wrap.openElement(.{
            .id = clay_wrap.id("SettingsPanel"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(980.0), .height = clay_wrap.sizingFit() },
                .padding = clay_wrap.paddingAll(32),
                .childGap = 22,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.COLOR_SURFACE_GLASS,
            .cornerRadius = clay_wrap.cornerRadius(24.0),
            .border = .{ .color = theme.COLOR_DIVIDER, .width = clay_wrap.borderAll(1) },
        });
        clay_wrap.text("Velvet TV Engine Settings", .{
            .textColor = theme.COLOR_TEXT,
            .fontId = theme.FONT_BOLD,
            .fontSize = 32,
            .lineHeight = 38,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        const rm_txt = if (app.reduced_motion) "Reduced Motion: ON (Instant snap + 80ms fade)" else "Reduced Motion: OFF (Critically damped focus spring)";
        clay_wrap.text(rm_txt, .{
            .textColor = accent_clay,
            .fontId = theme.FONT_BOLD,
            .fontSize = 21,
            .lineHeight = 28,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.text("Audio Output Profile: Optical SPDIF (AC-3 5.1 / DTS / PCM native preference)", .{
            .textColor = theme.COLOR_OPTICAL_NATIVE_FG,
            .fontId = theme.FONT_REGULAR,
            .fontSize = 20,
            .lineHeight = 26,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.text("Renderer: OpenGL ES 3.2  ·  1920x1080 Virtual UI  ·  Zero-copy SurfaceView 4K Dolby Vision", .{
            .textColor = theme.COLOR_TEXT_MUTED,
            .fontId = theme.FONT_REGULAR,
            .fontSize = 19,
            .lineHeight = 26,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();
    }

    // -------------------------------------------------------------------------
    // SOURCE PICKER MODAL OVERLAY (LongSelect / Menu)
    // -------------------------------------------------------------------------
    fn buildSourcePickerModal(self: *VelvetUi, app: *const core.AppState) void {
        const alpha = app.source_picker.overlay_alpha.value;
        const focus_rgb = app.palette.focus.current;
        const accent_clay = theme.adaptiveLegible(focus_rgb, 255.0 * alpha);

        // Full-screen dim scrim
        clay_wrap.openElement(.{
            .id = clay_wrap.id("SourceModalBackdrop"),
            .layout = .{
                .sizing = .{
                    .width = clay_wrap.sizingFixed(theme.VIRTUAL_WIDTH),
                    .height = clay_wrap.sizingFixed(theme.VIRTUAL_HEIGHT),
                },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = theme.rgba(6, 5, 12, 206.0 * alpha),
            .floating = .{
                .attachTo = clay.CLAY_ATTACH_TO_ROOT,
                .zIndex = 60,
            },
        });

        // Elevated Modal Surface
        const panel_payload = self.allocCustom(.{
            .kind = .focus_pill,
            .payload = .{
                .focus_pill = .{
                    .fill_top = .{ 18.0 / 255.0, 16.0 / 255.0, 26.0 / 255.0, 0.97 * alpha },
                    .fill_bottom = .{ 11.0 / 255.0, 10.0 / 255.0, 17.0 / 255.0, 0.98 * alpha },
                    .border_color = .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 0.45 * alpha },
                    .border_width = 1.5,
                    .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                    .glow_strength = 0.28 * alpha,
                    .glow_spread = 32.0,
                    .corner_radius = 24.0,
                    .fill_fraction = 0.0,
                    .fill_accent = .{ 0, 0, 0, 0 },
                },
            },
        });

        clay_wrap.openElement(.{
            .id = clay_wrap.id("SourceModalCard"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(1340.0), .height = clay_wrap.sizingFixed(710.0) },
                .padding = .{ .left = 36, .right = 36, .top = 30, .bottom = 26 },
                .childGap = 20,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .custom = .{ .customData = panel_payload },
        });

        // Header Row
        clay_wrap.openElement(.{
            .id = clay_wrap.id("SourceHeader"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                .childGap = 16,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });

        clay_wrap.openElement(.{
            .id = clay_wrap.id("SourceTitleStack"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                .childGap = 4,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
        });
        clay_wrap.text("SELECT SOURCE", .{
            .textColor = accent_clay,
            .fontId = theme.FONT_BOLD,
            .fontSize = 15,
            .letterSpacing = 3,
            .lineHeight = 19,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        const modal_title = if (app.source_picker.title().len > 0)
            app.source_picker.title()
        else if (app.focusedItem()) |it|
            it.title
        else
            "Resolved Streams";
        clay_wrap.text(modal_title, .{
            .textColor = theme.withAlpha(theme.COLOR_TEXT, 255.0 * alpha),
            .fontId = theme.FONT_BOLD,
            .fontSize = 32,
            .lineHeight = 38,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement(); // SourceTitleStack

        const elapsed_ms = if (app.source_picker.response) |r| r.elapsed_ms else 0;
        const stats_label = self.fmt("Goose Ranker · {d} ms · Optical SPDIF", .{elapsed_ms});
        self.staticBadge(
            stats_label,
            theme.rgba(24, 22, 36, 240.0 * alpha),
            theme.withAlpha(theme.COLOR_TEXT_SUB, 255.0 * alpha),
            theme.withAlpha(theme.COLOR_DIVIDER, 220.0 * alpha),
            200,
        );
        clay_wrap.closeElement(); // SourceHeader

        // Divider
        clay_wrap.openElement(.{
            .id = clay_wrap.id("SourceDivider"),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1.0) } },
            .backgroundColor = theme.withAlpha(theme.COLOR_DIVIDER, 160.0 * alpha),
        });
        clay_wrap.closeElement();

        // Ranked Stream Rows (strictly bounded & clipped both X and Y inside SourceModalCard)
        clay_wrap.openElement(.{
            .id = clay_wrap.id("SourceListClip"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(1268.0), .height = clay_wrap.sizingFixed(492.0) },
                .padding = .{ .left = 4, .right = 4, .top = 6, .bottom = 6 },
                .childGap = 12,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .clip = .{
                .horizontal = true,
                .vertical = true,
                .childOffset = .{ .x = 0.0, .y = -app.source_picker.scroll_y.value },
            },
        });

        if (app.source_picker.response) |resp| {
            if (resp.candidates.len == 0) {
                clay_wrap.text("No cached streams found for this title — press Back to close.", .{
                    .textColor = theme.COLOR_TEXT_MUTED,
                    .fontId = theme.FONT_REGULAR,
                    .fontSize = 21,
                    .lineHeight = 28,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });
            }
            const max_rows = @min(resp.candidates.len, 36);
            for (resp.candidates[0..max_rows], 0..) |*cand, idx| {
                const is_sel = (idx == app.source_picker.selected_idx);

                const row_payload = self.allocCustom(.{
                    .kind = .focus_pill,
                    .payload = .{
                        .focus_pill = .{
                            .fill_top = if (is_sel)
                                .{ 41.0 / 255.0, 39.0 / 255.0, 56.0 / 255.0, 0.96 * alpha }
                            else
                                .{ 20.0 / 255.0, 18.0 / 255.0, 30.0 / 255.0, 0.82 * alpha },
                            .fill_bottom = if (is_sel)
                                .{ 30.0 / 255.0, 28.0 / 255.0, 44.0 / 255.0, 0.98 * alpha }
                            else
                                .{ 15.0 / 255.0, 13.0 / 255.0, 23.0 / 255.0, 0.85 * alpha },
                            .border_color = if (is_sel)
                                .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 1.0 * alpha }
                            else
                                .{ 67.0 / 255.0, 65.0 / 255.0, 76.0 / 255.0, 0.40 * alpha },
                            .border_width = if (is_sel) 2.2 else 1.0,
                            .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                            .glow_strength = if (is_sel) 0.45 * alpha else 0.0,
                            .glow_spread = 16.0,
                            .corner_radius = 16.0,
                            .fill_fraction = 0.0,
                            .fill_accent = .{ 0, 0, 0, 0 },
                        },
                    },
                });

                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("StreamRow", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFixed(1260.0), .height = clay_wrap.sizingFixed(86.0) },
                        .padding = clay_wrap.paddingXY(22, 12),
                        .childGap = 18,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                        .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                    },
                    .custom = .{ .customData = row_payload },
                });

                // Goose Score Column
                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("ScoreCol", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFixed(76.0), .height = clay_wrap.sizingFit() },
                        .childGap = 2,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    },
                });
                const score_str = self.fmt("{d}", .{cand.score});
                clay_wrap.text(score_str, .{
                    .textColor = if (is_sel) accent_clay else theme.withAlpha(theme.COLOR_TEXT, 240.0 * alpha),
                    .fontId = theme.FONT_BOLD,
                    .fontSize = 24,
                    .lineHeight = 28,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });
                clay_wrap.text("GOOSE", .{
                    .textColor = theme.withAlpha(theme.COLOR_TEXT_MUTED, 230.0 * alpha),
                    .fontId = theme.FONT_BOLD,
                    .fontSize = 15,
                    .lineHeight = 17,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });
                clay_wrap.closeElement();

                // Center Stream Specs & Title (fixed width + clamped so long titles never push row out of modal)
                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("StreamInfo", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFixed(926.0), .height = clay_wrap.sizingFit() },
                        .childGap = 6,
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    },
                });

                // Technical chips row
                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("StreamChips", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                        .childGap = 8,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                        .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                    },
                });

                const res_lbl: []const u8 = switch (cand.parsed.resolution) {
                    2160 => "4K",
                    1080 => "1080p",
                    720 => "720p",
                    else => "HD",
                };
                self.miniChip(res_lbl, theme.rgba(46, 42, 68, 255.0 * alpha), theme.COLOR_TEXT, @intCast(idx * 10 + 1));

                if (cand.parsed.hdr.len > 0 and !std.mem.eql(u8, cand.parsed.hdr, "SDR")) {
                    self.miniChip(cand.parsed.hdr, theme.rgba(52, 34, 72, 255.0 * alpha), accent_clay, @intCast(idx * 10 + 2));
                }
                if (cand.parsed.codec.len > 0) {
                    self.miniChip(cand.parsed.codec, theme.rgba(30, 32, 46, 255.0 * alpha), theme.COLOR_TEXT_SUB, @intCast(idx * 10 + 3));
                }
                if (cand.cached) {
                    const cached_lbl = if (cand.debrid_provider) |dp|
                        self.fmt("CACHED · {s}", .{dp})
                    else
                        "CACHED";
                    self.miniChip(cached_lbl, theme.withAlpha(theme.COLOR_CACHED_BG, 240.0 * alpha), theme.COLOR_CACHED_FG, @intCast(idx * 10 + 4));
                }

                var sz_buf: [24]u8 = undefined;
                const sz_str = self.fmt("{s}  ·  {s} {s}  ·  {s}", .{
                    core.clock.formatFileSize(cand.size_bytes, &sz_buf),
                    cand.parsed.audio,
                    cand.parsed.channels,
                    cand.provider,
                });
                clay_wrap.text(sz_str, .{
                    .textColor = theme.withAlpha(theme.COLOR_TEXT_MUTED, 255.0 * alpha),
                    .fontId = theme.FONT_REGULAR,
                    .fontSize = 16,
                    .lineHeight = 20,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });

                clay_wrap.closeElement(); // StreamChips

                // Raw release title (clamped cleanly on a UTF-8 boundary so it never overflows 926px)
                const trunc_title = blk: {
                    const max_len: usize = 68;
                    if (cand.raw_title.len <= max_len) break :blk cand.raw_title;
                    var end: usize = max_len - 3;
                    while (end > 0 and (cand.raw_title[end] & 0xC0) == 0x80) : (end -= 1) {}
                    break :blk self.fmt("{s}...", .{cand.raw_title[0..end]});
                };
                clay_wrap.text(trunc_title, .{
                    .textColor = theme.withAlpha(theme.COLOR_TEXT_SUB, 240.0 * alpha),
                    .fontId = theme.FONT_REGULAR,
                    .fontSize = 16,
                    .lineHeight = 20,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });

                clay_wrap.closeElement(); // StreamInfo

                // Right Explicit Optical SPDIF Badge
                const opt_bg = switch (cand.optical_badge) {
                    .optical_native => theme.COLOR_OPTICAL_NATIVE_BG,
                    .optical_downmix => theme.COLOR_OPTICAL_DOWNMIX_BG,
                    .optical_heavy => theme.COLOR_OPTICAL_HEAVY_BG,
                    .unknown => theme.COLOR_SURFACE_ALT,
                };
                const opt_fg = switch (cand.optical_badge) {
                    .optical_native => theme.COLOR_OPTICAL_NATIVE_FG,
                    .optical_downmix => theme.COLOR_OPTICAL_DOWNMIX_FG,
                    .optical_heavy => theme.COLOR_OPTICAL_HEAVY_FG,
                    .unknown => theme.COLOR_TEXT_MUTED,
                };

                clay_wrap.openElement(.{
                    .id = clay_wrap.idi("OpticalBadge", @intCast(idx)),
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFixed(178.0), .height = clay_wrap.sizingFixed(38.0) },
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                    },
                    .backgroundColor = theme.withAlpha(opt_bg, 240.0 * alpha),
                    .cornerRadius = clay_wrap.cornerRadius(19.0),
                    .border = .{ .color = theme.withAlpha(opt_fg, 190.0 * alpha), .width = clay_wrap.borderAll(1) },
                });
                clay_wrap.text(cand.optical_badge.label(), .{
                    .textColor = theme.withAlpha(opt_fg, 255.0 * alpha),
                    .fontId = theme.FONT_BOLD,
                    .fontSize = 15,
                    .lineHeight = 19,
                    .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
                });
                clay_wrap.closeElement();

                clay_wrap.closeElement(); // StreamRow
            }
        } else {
            clay_wrap.text("Resolving & scoring streams with Goose optical ranker...", .{
                .textColor = theme.COLOR_TEXT_MUTED,
                .fontId = theme.FONT_REGULAR,
                .fontSize = 21,
                .lineHeight = 28,
                .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
            });
        }

        clay_wrap.closeElement(); // SourceListClip

        // Footer bar
        clay_wrap.openElement(.{
            .id = clay_wrap.id("SourceFooter"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });
        clay_wrap.text("Up / Down Navigate   ·   OK Play Direct 4K Stream   ·   Back Close", .{
            .textColor = theme.withAlpha(theme.COLOR_TEXT_MUTED, 235.0 * alpha),
            .fontId = theme.FONT_REGULAR,
            .fontSize = 17,
            .lineHeight = 22,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();

        clay_wrap.closeElement(); // SourceModalCard
        clay_wrap.closeElement(); // SourceModalBackdrop
    }

    fn miniChip(_: *VelvetUi, label: []const u8, bg: clay.Clay_Color, fg: clay.Clay_Color, idx: u32) void {
        clay_wrap.openElement(.{
            .id = clay_wrap.idi("Chip", idx),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(26.0) },
                .padding = clay_wrap.paddingXY(10, 0),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = bg,
            .cornerRadius = clay_wrap.cornerRadius(8.0),
        });
        clay_wrap.text(label, .{
            .textColor = fg,
            .fontId = theme.FONT_BOLD,
            .fontSize = 15,
            .lineHeight = 18,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();
    }

    // -------------------------------------------------------------------------
    // TRANSPARENT PLAYBACK OSD (alpha=0.0 center over native SurfaceView video!)
    // -------------------------------------------------------------------------
    fn buildPlaybackOsd(self: *VelvetUi, app: *const core.AppState) void {
        const a = app.osd_alpha.value;
        if (a <= 0.01) return;

        const focus_rgb = app.palette.focus.current;
        const accent_clay = theme.adaptiveLegible(focus_rgb, 255.0 * a);

        // Top subtle scrim + title + stream badge + Ends at clock (140px tall)
        const top_scrim = self.allocCustom(.{
            .kind = .scrim_gradient,
            .payload = .{
                .scrim_gradient = .{
                    .color_top = .{ 6.0 / 255.0, 5.0 / 255.0, 12.0 / 255.0, 0.84 * a },
                    .color_bottom = .{ 6.0 / 255.0, 5.0 / 255.0, 12.0 / 255.0, 0.0 },
                    .horizontal = false,
                },
            },
        });

        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdTopBar"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(theme.VIRTUAL_WIDTH), .height = clay_wrap.sizingFixed(156.0) },
                .padding = .{ .left = 64, .right = 64, .top = 40, .bottom = 16 },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_TOP },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = .{
                .attachTo = clay.CLAY_ATTACH_TO_ROOT,
                .zIndex = 20,
            },
            .custom = .{ .customData = top_scrim },
        });

        // Title + Stream technical badge
        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdTitleCol"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                .childGap = 8,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
        });
        const play_title = if (app.playback.title().len > 0) app.playback.title() else "Now Playing";
        clay_wrap.text(play_title, .{
            .textColor = theme.withAlpha(theme.COLOR_TEXT, 255.0 * a),
            .fontId = theme.FONT_BOLD,
            .fontSize = 36,
            .lineHeight = 42,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        const badge_txt = if (app.playback.badge().len > 0) app.playback.badge() else "4K · DV · HEVC · AC-3 5.1 · OPTICAL NATIVE";
        clay_wrap.text(badge_txt, .{
            .textColor = theme.withAlpha(theme.COLOR_OPTICAL_NATIVE_FG, 255.0 * a),
            .fontId = theme.FONT_BOLD,
            .fontSize = 18,
            .lineHeight = 22,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();

        // Top-right Wall Clock + Ends At
        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdClockCol"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() },
                .childGap = 4,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT, .y = clay.CLAY_ALIGN_Y_TOP },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
        });
        var now_buf: [24]u8 = undefined;
        const now_s = self.fmt("{s}", .{app.clock.formatNow(&now_buf)});
        clay_wrap.text(now_s, .{
            .textColor = theme.withAlpha(theme.COLOR_TEXT, 255.0 * a),
            .fontId = theme.FONT_BOLD,
            .fontSize = 26,
            .lineHeight = 30,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        var end_buf: [24]u8 = undefined;
        const ends_s = self.fmt("Ends at: {s}", .{app.clock.formatEndsAt12(app.playback.remainingMins(), &end_buf)});
        clay_wrap.text(ends_s, .{
            .textColor = accent_clay,
            .fontId = theme.FONT_BOLD,
            .fontSize = 19,
            .lineHeight = 24,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();

        clay_wrap.closeElement(); // OsdTopBar

        // Bottom Floating Glassmorphic Velvet Scrub Dock (center of video stays 100% transparent!)
        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdBottomAnchor"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(theme.VIRTUAL_WIDTH), .height = clay_wrap.sizingFixed(240.0) },
                .padding = .{ .left = 64, .right = 64, .top = 0, .bottom = 44 },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_BOTTOM },
            },
            .floating = .{
                .attachTo = clay.CLAY_ATTACH_TO_ROOT,
                .attachPoints = .{
                    .element = clay.CLAY_ATTACH_POINT_LEFT_BOTTOM,
                    .parent = clay.CLAY_ATTACH_POINT_LEFT_BOTTOM,
                },
                .zIndex = 25,
            },
        });

        const dock_payload = self.allocCustom(.{
            .kind = .focus_pill,
            .payload = .{
                .focus_pill = .{
                    .fill_top = .{ 16.0 / 255.0, 14.0 / 255.0, 23.0 / 255.0, 0.88 * a },
                    .fill_bottom = .{ 10.0 / 255.0, 8.0 / 255.0, 16.0 / 255.0, 0.94 * a },
                    .border_color = .{ 134.0 / 255.0, 132.0 / 255.0, 146.0 / 255.0, 0.34 * a },
                    .border_width = 1.4,
                    .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                    .glow_strength = 0.22 * a,
                    .glow_spread = 22.0,
                    .corner_radius = 22.0,
                    .fill_fraction = 0.0,
                    .fill_accent = .{ 0, 0, 0, 0 },
                },
            },
        });

        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdDock"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(164.0) },
                .padding = .{ .left = 32, .right = 32, .top = 22, .bottom = 22 },
                .childGap = 18,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .custom = .{ .customData = dock_payload },
        });

        // Scrub bar row: elapsed | scrub track | total
        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdScrubRow"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(36.0) },
                .childGap = 18,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });

        var pos_buf: [24]u8 = undefined;
        const pos_str = self.fmt("{s}", .{core.clock.formatDurationSecs(app.playback.pos_secs, &pos_buf)});
        clay_wrap.text(pos_str, .{
            .textColor = theme.withAlpha(theme.COLOR_TEXT, 255.0 * a),
            .fontId = theme.FONT_BOLD,
            .fontSize = 19,
            .lineHeight = 24,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });

        const scrub_payload = self.allocCustom(.{
            .kind = .scrub_bar,
            .payload = .{
                .scrub_bar = .{
                    .fraction = app.playback.progressFraction(),
                    .focused = (app.playback.osd_control == .scrub),
                    .accent_rgb = focus_rgb,
                    .alpha = a,
                },
            },
        });
        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdScrubTrack"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(26.0) },
            },
            .custom = .{ .customData = scrub_payload },
        });
        clay_wrap.closeElement();

        var dur_buf: [24]u8 = undefined;
        const dur_str = self.fmt("{s}", .{core.clock.formatDurationSecs(app.playback.dur_secs, &dur_buf)});
        clay_wrap.text(dur_str, .{
            .textColor = theme.withAlpha(theme.COLOR_TEXT_MUTED, 255.0 * a),
            .fontId = theme.FONT_BOLD,
            .fontSize = 19,
            .lineHeight = 24,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement(); // OsdScrubRow

        // Quick action pills row: Play/Pause | Audio | Subtitles | Sources
        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdControlsRow"),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(52.0) },
                .childGap = 14,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
        });

        self.osdPill(
            if (app.playback.paused) "Resume" else "Pause",
            if (app.playback.paused) .play else .pause,
            app.playback.osd_control == .play_pause,
            accent_clay,
            focus_rgb,
            a,
            1,
        );
        self.osdPill(
            self.fmt("Audio: {s}", .{app.playback.audio_track_label}),
            .audio,
            app.playback.osd_control == .audio,
            accent_clay,
            focus_rgb,
            a,
            2,
        );
        self.osdPill(
            self.fmt("Subtitles: {s}", .{app.playback.subtitle_label}),
            .subtitles,
            app.playback.osd_control == .subtitles,
            accent_clay,
            focus_rgb,
            a,
            3,
        );
        self.osdPill(
            "Sources",
            .sources,
            app.playback.osd_control == .sources,
            accent_clay,
            focus_rgb,
            a,
            4,
        );

        clay_wrap.openElement(.{
            .id = clay_wrap.id("OsdCtrlSpacer"),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
        });
        clay_wrap.closeElement();

        clay_wrap.text("Zero-copy Dolby Vision SurfaceView  ·  Auto-hides in 4s", .{
            .textColor = theme.withAlpha(theme.COLOR_TEXT_MUTED, 220.0 * a),
            .fontId = theme.FONT_REGULAR,
            .fontSize = 16,
            .lineHeight = 20,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });

        clay_wrap.closeElement(); // OsdControlsRow
        clay_wrap.closeElement(); // OsdDock
        clay_wrap.closeElement(); // OsdBottomAnchor
    }

    fn osdPill(
        self: *VelvetUi,
        label: []const u8,
        icon: custom.IconKind,
        focused: bool,
        accent_clay: clay.Clay_Color,
        focus_rgb: core.Rgb,
        alpha: f32,
        idx: u32,
    ) void {
        const pill_payload = self.allocCustom(.{
            .kind = .focus_pill,
            .payload = .{
                .focus_pill = .{
                    .fill_top = if (focused)
                        .{ 44.0 / 255.0, 40.0 / 255.0, 62.0 / 255.0, 0.96 * alpha }
                    else
                        .{ 28.0 / 255.0, 26.0 / 255.0, 38.0 / 255.0, 0.84 * alpha },
                    .fill_bottom = if (focused)
                        .{ 30.0 / 255.0, 26.0 / 255.0, 46.0 / 255.0, 0.98 * alpha }
                    else
                        .{ 20.0 / 255.0, 18.0 / 255.0, 28.0 / 255.0, 0.88 * alpha },
                    .border_color = if (focused)
                        .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, 1.0 * alpha }
                    else
                        .{ 104.0 / 255.0, 102.0 / 255.0, 118.0 / 255.0, 0.42 * alpha },
                    .border_width = if (focused) 2.0 else 1.0,
                    .glow_color = .{ focus_rgb.r, focus_rgb.g, focus_rgb.b },
                    .glow_strength = if (focused) 0.48 * alpha else 0.0,
                    .glow_spread = 14.0,
                    .corner_radius = 24.0,
                    .fill_fraction = 0.0,
                    .fill_accent = .{ 0, 0, 0, 0 },
                },
            },
        });

        clay_wrap.openElement(.{
            .id = clay_wrap.idi("OsdPill", idx),
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(48.0) },
                .padding = clay_wrap.paddingXY(20, 0),
                .childGap = 10,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .custom = .{ .customData = pill_payload },
        });

        const icon_payload = self.allocCustom(.{
            .kind = .nav_icon,
            .payload = .{
                .nav_icon = .{
                    .icon = icon,
                    .color = if (focused)
                        .{ accent_clay.r / 255.0, accent_clay.g / 255.0, accent_clay.b / 255.0, alpha }
                    else
                        .{ 220.0 / 255.0, 218.0 / 255.0, 232.0 / 255.0, alpha },
                },
            },
        });
        clay_wrap.openElement(.{
            .id = clay_wrap.idi("OsdIcon", idx),
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(18.0), .height = clay_wrap.sizingFixed(18.0) } },
            .custom = .{ .customData = icon_payload },
        });
        clay_wrap.closeElement();

        clay_wrap.text(label, .{
            .textColor = if (focused) accent_clay else theme.withAlpha(theme.COLOR_TEXT, 255.0 * alpha),
            .fontId = if (focused) theme.FONT_BOLD else theme.FONT_REGULAR,
            .fontSize = 18,
            .lineHeight = 22,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
        clay_wrap.closeElement();
    }
};
