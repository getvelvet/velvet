const std = @import("std");
const core = @import("../core/core.zig");
const kiln = @import("kiln");
const builtin = @import("builtin");
const clay_wrap = kiln.layout.clay;
const semantics = kiln.layout.semantics;
const host_semantics = !builtin.abi.isAndroid() and !builtin.cpu.arch.isWasm();
const SemanticSink = if (host_semantics) ?*semantics.SemanticTree else void;
const no_semantics: SemanticSink = if (host_semantics) null else {};
const activate = semantics.ActionFlags{ .focus = true, .click = true };
const clay = clay_wrap.c;
const theme = @import("theme.zig");
const custom = @import("custom.zig");

const S = core.state; // shared layout constants

pub const MeasureTextFn = clay_wrap.MeasureTextFn;

// -----------------------------------------------------------------------------
// Shared geometry (1920x1080 virtual canvas)
// -----------------------------------------------------------------------------
const PAD_X: f32 = 88.0;
const CONTENT_W: f32 = theme.VIRTUAL_WIDTH - PAD_X * 2.0; // 1744
const TOPBAR_Y: f32 = 40.0;
const TOPBAR_H: f32 = 60.0;
const HERO_Y: f32 = 120.0;
const LOGO_W: f32 = 720.0;
const LOGO_H: f32 = 156.0; // 720x156 box: wide wordmarks fill the width, tall marks breathe below the top bar
const TABS_Y: f32 = 432.0;
const DIVIDER_Y: f32 = 479.0;
const STRIP_Y: f32 = 500.0;
/// Edge-fade floors for the category strip: whole words stay legible, clipped fragments recede.
const STRIP_EDGE_MIN_WORD: f32 = 0.75;
const STRIP_EDGE_MIN_FRAGMENT: f32 = 0.35;
const GRID_TOP_PLAIN: f32 = 512.0; // first poster row top (no category strip)
const GRID_TOP_STRIP: f32 = 592.0;
const GRID_BOTTOM: f32 = 992.0;
const GRID_PAD: f32 = 48.0; // horizontal room for 1.06x spring + 2px ring + lamp bloom
// Vertical top clip pad MUST stay strictly smaller than every grid row_gap (40px) so a scrolled-off
// previous row tucks 100% cleanly above the clip edge with zero bottom-sliver peeking above Row 2+.
const GRID_PAD_TOP: f32 = 28.0;
const EDGE_PULL_X: f32 = 36.0; // outside the overscan-risk zone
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
const SERIES_LEFT_X: f32 = 88.0;
const SERIES_LEFT_W: f32 = 560.0;
const EP_LIST_X: f32 = 744.0;
const EP_LIST_W: f32 = 1080.0;
const EP_LIST_TOP: f32 = 148.0;
const EP_LIST_BOTTOM: f32 = 984.0; // never under the remote hints (1004..1040)
const SEASON_STACK_BOTTOM: f32 = 968.0;

/// Swappable Clay 10-foot cinema UI layout engine.
/// Consumes `core.AppState` and produces `Clay_RenderCommandArray` in 1920x1080 virtual coordinates.
pub const VelvetUi = struct {
    allocator: std.mem.Allocator,
    ctx: *clay_wrap.LayoutContext,
    atlas: *kiln.text.atlas.TextAtlas,
    sem: SemanticSink = no_semantics,
    exiting_overlay: if (host_semantics) bool else void = if (host_semantics) false else {},

    // Velvet v3 live Swatch Book dyes (refreshed each frame from AppState)
    ui_dye: core.DyeColors = core.DyeColors.fromId(.oxblood),
    focus_dye: core.DyeColors = core.DyeColors.fromId(.oxblood),

    pub fn init(
        allocator: std.mem.Allocator,
        atlas: *kiln.text.atlas.TextAtlas,
    ) !*VelvetUi {
        const self = try allocator.create(VelvetUi);
        errdefer allocator.destroy(self);

        const ctx = try clay_wrap.LayoutContext.init(
            allocator,
            .{
                .width = theme.VIRTUAL_WIDTH,
                .height = theme.VIRTUAL_HEIGHT,
                .max_elements = 1536,
            },
            kiln.text.atlas.TextAtlas.measureCallback,
            atlas,
        );

        self.* = .{
            .allocator = allocator,
            .ctx = ctx,
            .atlas = atlas,
        };
        return self;
    }

    pub fn deinit(self: *VelvetUi) void {
        self.ctx.deinit();
        self.allocator.destroy(self);
    }

    // =========================================================================
    // Small building blocks
    // =========================================================================

    /// Null on frame-arena OOM: the custom draw is simply omitted for that frame.
    noinline fn allocCustom(self: *VelvetUi, elem: custom.CustomElement) ?*anyopaque {
        return self.ctx.allocCustom(elem);
    }

    fn unitTag(self: *VelvetUi, season: u16, episode: u16, title: []const u8) []const u8 {
        var buf: [32]u8 = undefined;
        return self.dupeStr(core.types.unitTag(&buf, season, episode, title));
    }

    /// `S1 · E5 · Title`, or only the title when it says which episode it is.
    fn unitLine(self: *VelvetUi, comptime gap: []const u8, season: u16, episode: u16, title: []const u8) []const u8 {
        if (title.len == 0) return self.episodeTag(season, episode);
        if (core.types.titleHasNumber(season, episode, title)) return title;
        return self.fmt("{s}" ++ gap ++ "{s}", .{ self.episodeTag(season, episode), title });
    }

    /// Two works of one franchise can both have an S00E01 in its Specials.
    fn unitId(self: *VelvetUi, comptime prefix: []const u8, unit: core.types.UnitRef) []const u8 {
        if (unit.season == 0) if (unit.work_id) |work| {
            return self.fmt(prefix ++ ".{d}.{d}.{d}", .{ unit.season, unit.episode, work });
        };
        return self.fmt(prefix ++ ".{d}.{d}", .{ unit.season, unit.episode });
    }

    fn unitBadge(self: *VelvetUi, comptime prefix: []const u8, ep: *const core.types.EpisodeItem) []const u8 {
        var buf: [32]u8 = undefined;
        return self.dupeStr(core.types.unitBadge(&buf, prefix, ep.season, ep.episode, ep.title));
    }

    fn episodeTag(self: *VelvetUi, season: u16, episode: u16) []const u8 {
        var buf: [32]u8 = undefined;
        return self.dupeStr(core.types.episodeTag(&buf, season, episode));
    }

    fn timeLeft(self: *VelvetUi, item: *const core.MediaItem) ?[]const u8 {
        const mins = item.remainingMins() orelse return null;
        var buf: [24]u8 = undefined;
        return self.dupeStr(core.clock.formatLeft(mins, &buf));
    }

    fn fmt(self: *VelvetUi, comptime format: []const u8, args: anytype) []const u8 {
        return self.ctx.fmt(format, args);
    }

    /// Copies into the frame arena; on OOM returns a static empty string (never the caller's stack slice).
    fn dupeStr(self: *VelvetUi, s: []const u8) []const u8 {
        return self.ctx.dupeStr(s);
    }

    // Keep atlas traversal out of the many layout call sites on both Android ABIs.
    noinline fn measure(self: *VelvetUi, s: []const u8, font: u16, size: u16) f32 {
        return kiln.text.atlas.TextAtlas.measureCallback(s, font, size, 0, self.atlas).width;
    }

    const Fitted = struct { s: []const u8, size: u16 };

    /// Shrinks `size` toward `min_size` (2px steps) until `s` fits `max_w`, then ellipsizes on a
    /// codepoint boundary. Never lets a long season/episode title collide with its neighbours.
    noinline fn fitText(self: *VelvetUi, s: []const u8, font: u16, size: u16, min_size: u16, max_w: f32) Fitted {
        const arena = self.ctx.frameAllocator();
        // Kiln compares rounded pixel widths. Clay also supplies fractional budgets, e.g.
        // the space left after a tracked label. Keep any candidate whose actual advance fits.
        var sz = size;
        var budget = @ceil(max_w);
        while (true) {
            const fit = kiln.text.wrap.fitText(arena, self.atlas, s, font, sz, min_size, budget);
            if (budget <= max_w or self.measure(fit.text, font, fit.size) <= max_w)
                return .{ .s = fit.text, .size = fit.size };
            sz = fit.size;
            if (sz <= min_size) {
                budget = @floor(max_w);
            } else {
                sz -= @min(2, sz - min_size);
            }
        }
    }

    /// Strips trailing ASCII whitespace/punctuation and UTF-8 em/en dashes (`—`, `–`)
    /// without ever touching continuation bytes of unrelated UTF-8 characters.
    pub fn trimClauseEnd(s: []const u8) []const u8 {
        var cur = s;
        while (cur.len > 0) {
            const trimmed = std.mem.trimEnd(u8, cur, " \n\r\t,;:-");
            if (trimmed.len != cur.len) {
                cur = trimmed;
                continue;
            }
            if (std.mem.endsWith(u8, cur, "—")) {
                cur = cur[0 .. cur.len - "—".len];
                continue;
            }
            if (std.mem.endsWith(u8, cur, "–")) {
                cur = cur[0 .. cur.len - "–".len];
                continue;
            }
            break;
        }
        return cur;
    }

    /// Joins paragraphs into one: every run of ASCII whitespace becomes a single space, and none is
    /// left at either end. Returns `s` itself when there is nothing to change, else a frame-arena copy.
    fn collapseWhitespace(self: *VelvetUi, s: []const u8) []const u8 {
        const white = " \t\r\n";
        const trimmed = std.mem.trim(u8, s, white);
        for (trimmed, 0..) |c, i| {
            if (c == '\t' or c == '\r' or c == '\n' or (c == ' ' and trimmed[i + 1] == ' ')) break;
        } else return trimmed;
        const out = self.ctx.frameAllocator().alloc(u8, trimmed.len) catch return "";
        var len: usize = 0;
        var words = std.mem.tokenizeAny(u8, trimmed, white);
        while (words.next()) |word| {
            if (len > 0) {
                out[len] = ' ';
                len += 1;
            }
            @memcpy(out[len..][0..word.len], word);
            len += word.len;
        }
        return out[0..len];
    }

    /// Word-wraps `raw` up to `max_lines` within `max_w`; if text overflows, truncates cleanly on a
    /// word boundary and appends `…` so synopses never guillotine mid-sentence. Line breaks in `raw`
    /// become spaces, as Clay would otherwise start a new line at each one and exceed `max_lines`.
    pub fn clampLines(self: *VelvetUi, raw: []const u8, font: u16, size: u16, max_w: f32, max_lines: usize) []const u8 {
        if (max_lines == 0) return "";
        const s = self.collapseWhitespace(raw);
        const safe_w = @max(40.0, max_w - 24.0);
        const sp_w = self.measure(" ", font, size);
        const ell_w = self.measure("…", font, size);
        var line_idx: usize = 0;
        var line_w: f32 = 0.0;
        var line_start: usize = 0;
        var pos: usize = 0;

        while (pos < s.len) {
            if (s[pos] == ' ') pos += 1;
            const w_start = pos;
            while (pos < s.len and s[pos] != ' ') : (pos += 1) {}
            const word = s[w_start..pos];
            const ww = self.measure(word, font, size);
            const needed = if (line_w > 0.0) sp_w + ww else ww;

            if (line_w + needed <= safe_w or line_w == 0.0) {
                if (line_w == 0.0) line_start = w_start;
                line_w += needed;
                continue;
            }

            line_idx += 1;
            if (line_idx >= max_lines) {
                // Overflowed `max_lines`: trim back from `w_start` until the last line + `…` fits `safe_w`.
                var cut = trimClauseEnd(s[0..w_start]).len;
                while (cut > line_start) {
                    const tail = trimClauseEnd(s[line_start..cut]);
                    if (self.measure(tail, font, size) + ell_w <= safe_w) {
                        const clean = trimClauseEnd(s[0..cut]);
                        return self.fmt("{s}…", .{clean});
                    }
                    // Step back to previous word boundary
                    while (cut > line_start and s[cut - 1] != ' ') : (cut -= 1) {}
                    while (cut > line_start and s[cut - 1] == ' ') : (cut -= 1) {}
                }
                // Fallback: single overlong word on last line
                var end = w_start;
                while (end > line_start) {
                    end -= 1;
                    while (end > line_start and (s[end] & 0xC0) == 0x80) end -= 1;
                    if (self.measure(s[line_start..end], font, size) + ell_w <= safe_w) {
                        return self.fmt("{s}…", .{trimClauseEnd(s[0..end])});
                    }
                }
                return self.fmt("{s}…", .{trimClauseEnd(s[0..line_start])});
            }

            line_start = w_start;
            line_w = ww;
        }
        return s;
    }

    // Keep the wide Clay declarations and text configuration out of the callers'
    // generated layout code; these helpers are shared across every screen.
    noinline fn open(decl: clay.Clay_ElementDeclaration) void {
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
    noinline fn openAbs(x: f32, y: f32, w: f32, h: f32, z: i16, dir: c_uint, gap: u16) void {
        open(.{
            .layout = .{
                .sizing = fixed(w, h),
                .childGap = gap,
                .layoutDirection = @intCast(dir),
            },
            .floating = rootFloat(x, y, z),
        });
    }

    noinline fn text(s: []const u8, font: u16, size: u16, color: clay.Clay_Color, line_h: u16) void {
        clay_wrap.text(s, .{
            .textColor = color,
            .fontId = font,
            .fontSize = size,
            .lineHeight = line_h,
            .wrapMode = clay.CLAY_TEXT_WRAP_NONE,
        });
    }

    /// Micro-caps label with generous editorial tracking (+0.12em).
    noinline fn microCaps(s: []const u8, color: clay.Clay_Color) void {
        text(s, theme.tracked(theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, 0.12), theme.SIZE_MICRO_CAPS, color, 24);
    }

    fn dyeWith(self: *const VelvetUi, a: f32) clay.Clay_Color {
        return theme.rgbColor(self.ui_dye.with, 255.0 * a);
    }
    fn dyeAgainst(self: *const VelvetUi, a: f32) clay.Clay_Color {
        return theme.rgbColor(self.ui_dye.against, 255.0 * a);
    }
    fn dyeSheen(self: *const VelvetUi, a: f32) clay.Clay_Color {
        return theme.rgbColor(self.ui_dye.sheen, 255.0 * a);
    }
    fn dyeInk(self: *const VelvetUi, a: f32) clay.Clay_Color {
        return theme.rgbColor(self.ui_dye.ink, 255.0 * a);
    }
    fn dyeMuted(self: *const VelvetUi, a: f32) clay.Clay_Color {
        return theme.rgbColor(self.ui_dye.muted, 255.0 * a);
    }
    fn dyeLine(self: *const VelvetUi, a: f32) clay.Clay_Color {
        return theme.rgbColor(self.ui_dye.line, 255.0 * a);
    }

    /// Velvet v3 horizontal lockup (Notched Swatch 32x32 / 28px visible + Fraunces Soft SemiBold lowercase "velvet" at 36px).
    /// Unified with the active felt dye (matching `client-tv/web-shell/styles.css`).
    /// This is the sole call site of `FONT_BRAND` across the TV engine.
    fn brandLockup(self: *VelvetUi, dye_cols: core.DyeColors, a: f32) void {
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(TOPBAR_H) },
            .childGap = 8,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        self.customBox(32, 32, .{ .kind = .brand_swatch, .payload = .{ .brand_swatch = .{
            .with_col = theme.rgbNorm(dye_cols.with, 1.0),
            .sheen_col = theme.rgbNorm(dye_cols.sheen, 1.0),
            .alpha = a,
        } } });
        text("velvet", theme.FONT_BRAND, theme.SIZE_WORDMARK, theme.rgbColor(dye_cols.ink, 255.0 * a), 40);
        close();
    }

    /// Velvet felt focused button/chip/key fill: With-Nap top to soft against-nap bottom,
    /// pressed wool felt micro-pile texture, grazed by a 2px Quiet Champagne (#E9DABB) lamplight rim.
    noinline fn focusedButtonPill(self: *VelvetUi, radius: f32, spread: f32, a: f32) ?*anyopaque {
        const bot = core.Rgb.lerp(self.ui_dye.with, self.ui_dye.against, 0.35);
        return self.allocCustom(.{ .kind = .focus_pill, .payload = .{ .focus_pill = .{
            .fill_top = theme.rgbNorm(self.ui_dye.with, a),
            .fill_bottom = theme.rgbNorm(bot, a),
            .border_color = .{ theme.N_LAMP[0], theme.N_LAMP[1], theme.N_LAMP[2], 0.94 * a },
            .border_width = 2.0,
            .glow_color = theme.RGB_LAMP,
            .glow_strength = 0.16 * a,
            .glow_spread = spread,
            .corner_radius = radius,
            .fill_fraction = 0.0,
            .fill_accent = .{ 0, 0, 0, 0 },
            .felt_strength = 1.0,
            .felt_sheen = theme.rgb3(self.ui_dye.sheen),
            .felt_deep = theme.rgb3(self.ui_dye.deep),
        } } });
    }

    /// Velvet felt focused row ground: against-nap brushed with 35% with-nap at top,
    /// pressed wool felt micro-pile texture, grazed by a 2px Quiet Champagne (#E9DABB) lamplight rim.
    noinline fn lamp(self: *VelvetUi, radius: f32, spread: f32, fill_alpha: f32, a: f32) ?*anyopaque {
        _ = fill_alpha;
        const top = core.Rgb.lerp(self.ui_dye.against, self.ui_dye.with, 0.35);
        return self.allocCustom(.{ .kind = .focus_pill, .payload = .{ .focus_pill = .{
            .fill_top = theme.rgbNorm(top, 0.94 * a),
            .fill_bottom = theme.rgbNorm(self.ui_dye.against, 0.96 * a),
            .border_color = .{ theme.N_LAMP[0], theme.N_LAMP[1], theme.N_LAMP[2], 0.92 * a },
            .border_width = 2.0,
            .glow_color = theme.RGB_LAMP,
            .glow_strength = 0.14 * a,
            .glow_spread = spread,
            .corner_radius = radius,
            .fill_fraction = 0.0,
            .fill_accent = .{ 0, 0, 0, 0 },
            .felt_strength = 1.0,
            .felt_sheen = theme.rgb3(self.ui_dye.sheen),
            .felt_deep = theme.rgb3(self.ui_dye.deep),
        } } });
    }

    noinline fn textWrap(s: []const u8, font: u16, size: u16, color: clay.Clay_Color, line_h: u16) void {
        clay_wrap.text(s, .{
            .textColor = color,
            .fontId = font,
            .fontSize = size,
            .lineHeight = line_h,
            .wrapMode = clay.CLAY_TEXT_WRAP_WORDS,
        });
    }

    noinline fn space(w: f32, h: f32) void {
        open(.{ .layout = .{ .sizing = fixed(w, h) } });
        close();
    }

    noinline fn growX() void {
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } } });
        close();
    }

    noinline fn growY() void {
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(1), .height = clay_wrap.sizingGrow() } } });
        close();
    }

    noinline fn rect(w: f32, h: f32, color: clay.Clay_Color, radius: f32) void {
        open(.{
            .layout = .{ .sizing = fixed(w, h) },
            .backgroundColor = color,
            .cornerRadius = clay_wrap.cornerRadius(radius),
        });
        close();
    }

    inline fn customBox(self: *VelvetUi, w: f32, h: f32, elem: custom.CustomElement) void {
        self.customBoxId(.{}, w, h, elem);
    }

    noinline fn customBoxId(self: *VelvetUi, id: clay.Clay_ElementId, w: f32, h: f32, elem: custom.CustomElement) void {
        open(.{
            .id = id,
            .layout = .{ .sizing = fixed(w, h) },
            .custom = .{ .customData = self.allocCustom(elem) },
        });
        close();
    }

    noinline fn icon(self: *VelvetUi, kind: custom.IconKind, size: f32, color: [4]f32) void {
        self.customBox(size, size, .{ .kind = .nav_icon, .payload = .{ .nav_icon = .{ .icon = kind, .color = color } } });
    }

    fn ring(self: *VelvetUi, size: f32, fraction: f32, watched: bool, alpha: f32) void {
        self.customBox(size, size, .{ .kind = .radial_progress, .payload = .{ .radial_progress = .{
            .fraction = fraction,
            .watched = watched,
            .accent_rgb = self.ui_dye.line,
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

    pub fn elementCount(self: *const VelvetUi) usize {
        return @intCast(self.ctx.elementCount());
    }

    inline fn observing(self: *const VelvetUi) bool {
        return host_semantics and self.sem != null;
    }

    fn annotate(self: *const VelvetUi, id: clay.Clay_ElementId, ann: semantics.Annotation) void {
        if (host_semantics) {
            var node = ann;
            // Exiting sheets still need privacy masks until their last pixel fades. Input
            // already belongs to the restored screen, even while their controls are visible.
            if (self.exiting_overlay) {
                node.disabled = node.disabled or node.actions.any();
                node.focused = false;
                node.modal = false;
                node.actions = .{};
            }
            self.sem.?.annotate(id, node);
        }
    }

    /// The visual element owns the hit box. Its semantic ID and metadata exist only in observed frames.
    fn semanticId(self: *const VelvetUi, ann: semantics.Annotation) clay.Clay_ElementId {
        const id = clay_wrap.id(ann.id);
        self.annotate(id, ann);
        return id;
    }

    pub fn layout(self: *VelvetUi, app: *const core.AppState) clay.Clay_RenderCommandArray {
        self.ctx.beginLayout();
        self.layoutInto(self.ctx, app, no_semantics);
        return self.ctx.endLayout();
    }

    /// Emit into an open transaction. The caller owns begin/end and post-layout resolution.
    pub fn layoutInto(self: *VelvetUi, ctx: *clay_wrap.LayoutContext, app: *const core.AppState, sem: SemanticSink) void {
        const previous_ctx = self.ctx;
        self.ctx = ctx;
        defer self.ctx = previous_ctx;
        self.sem = sem;
        defer self.sem = no_semantics;
        self.ui_dye = app.ui_dye.current();
        self.focus_dye = app.focus_dye.current();

        open(.{
            .id = clay_wrap.id("VelvetRoot"),
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.COLOR_TRANSPARENT,
        });

        if (app.playback.active) {
            self.buildPlaybackOsd(app);
            if (app.credit_dark.level > core.state.OVERLAY_VISIBLE_EPS) self.buildCreditDark(app);
            if (app.up_next_tween.progress > core.state.OVERLAY_VISIBLE_EPS) self.buildPlaybackUpNext(app);
            if (app.seg_pill_tween.progress > core.state.OVERLAY_VISIBLE_EPS or app.seg_press_flash_secs > 0.0) {
                self.buildPlaybackSkipChip(app);
            }
            if (app.seg_undo_tween.progress > core.state.OVERLAY_VISIBLE_EPS) {
                self.buildPlaybackSkipUndo(app);
            }
            if (app.episode_tray.open or app.episode_tray.tween.progress > core.state.OVERLAY_VISIBLE_EPS) {
                self.overlay(app, app.episode_tray.open, buildPlaybackEpisodeTray);
            }
            // The rail paints above fading Up Next, Skip and episode tray surfaces.
            if (app.playback_rail.open or app.playbackRailT() > 0.01) {
                self.overlay(app, app.playback_rail.open, buildPlaybackRail);
            }
            if (app.house_veil.level > core.state.OVERLAY_VISIBLE_EPS) self.buildHouseLights(app);
        } else if (app.post_episode.active or app.post_episode.tween.progress > core.state.OVERLAY_VISIBLE_EPS) {
            self.overlay(app, app.post_episode.active, buildPostEpisodeSlate);
            if (app.episode_tray.open or app.episode_tray.tween.progress > core.state.OVERLAY_VISIBLE_EPS) {
                self.overlay(app, app.episode_tray.open, buildPlaybackEpisodeTray);
            }
        } else switch (app.screen_mode) {
            .browse => {
                // Browse, Search, Settings, and Drawer chrome stay anchored in `default_felt_dye`
                // even when a title-scoped modal (Resume Prompt / Source Picker) overlays Browse.
                const modal_dye = self.ui_dye;
                self.ui_dye = core.DyeColors.fromId(app.default_felt_dye);
                self.buildBrowseScreen(app);
                self.ui_dye = modal_dye;
            },
            .detail => self.buildDetailSheet(app),
            .series_detail => self.buildSeriesScreen(app),
            .collection => self.buildCollectionScreen(app),
            .connection_wall => {
                const modal_dye = self.ui_dye;
                self.ui_dye = core.DyeColors.fromId(app.default_felt_dye);
                self.buildConnectionWall(app);
                self.ui_dye = modal_dye;
            },
        }

        if (app.source_picker.open or app.source_picker.overlay_alpha.value > core.state.OVERLAY_VISIBLE_EPS) {
            self.overlay(app, app.source_picker.open, buildSourcePickerModal);
        }
        if (app.pairing.open or app.pairing.overlay_alpha.value > core.state.OVERLAY_VISIBLE_EPS) {
            self.overlay(app, app.pairing.open, buildPairingModal);
        }
        if (app.resume_prompt.open or app.resume_prompt.tween.progress > core.state.OVERLAY_VISIBLE_EPS) {
            self.overlay(app, app.resume_prompt.open, buildResumePromptModal);
        }
        if (app.household.open()) self.overlay(app, true, buildHouseholdMenu);

        if (app.household.savedToast()) |message| {
            open(.{
                .floating = rootFloat(740, 930, 90),
                .layout = .{ .sizing = fixed(440, 64), .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER } },
                .backgroundColor = theme.COLOR_BASALT,
                .cornerRadius = clay_wrap.cornerRadius(14),
            });
            text(message, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_INK, 36);
            close();
        }

        close(); // VelvetRoot
    }

    inline fn overlay(self: *VelvetUi, app: *const core.AppState, active: bool, comptime build: fn (*VelvetUi, *const core.AppState) void) void {
        if (host_semantics) self.exiting_overlay = !active;
        defer if (host_semantics) {
            self.exiting_overlay = false;
        };
        build(self, app);
    }

    fn buildBackdrop(self: *VelvetUi, app: *const core.AppState, mode: custom.BackdropMode) void {
        const floor_rgb: core.Rgb = if (app.focus_neutral) .{ .r = 0.0, .g = 0.0, .b = 0.0 } else self.focus_dye.with;
        const elem = custom.CustomElement{
            .kind = .ambient_backdrop,
            .payload = .{
                .ambient_backdrop = .{
                    .prev_key = app.prevBackdropKey(),
                    .curr_key = app.currBackdropKey(),
                    .prev_seed = app.prev_backdrop_seed,
                    .curr_seed = app.curr_backdrop_seed,
                    .crossfade = app.backdrop_crossfade.value,
                    .ambient_rgb = floor_rgb,
                    .focus_rgb = if (mode == .monolith) self.ui_dye.sheen else self.focus_dye.sheen,
                    .mode = mode,
                    // With the category strip showing, the art finishes fading before the strip so the
                    // words sit on calm obsidian (no bright art behind small type).
                    .hero_height = if (app.section.isBrowsable() and app.tabHasCategoryStrip(app.tab)) 500.0 else 640.0,
                },
            },
        };
        open(.{
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .floating = rootFloat(0, 0, 0),
            .custom = .{ .customData = self.allocCustom(elem) },
        });
        close();
    }

    /// Top bar: `[swatch] velvet | ≡ Movies` (or `← Details`) on the left, local Mono clock on the right.
    fn buildTopBar(self: *VelvetUi, app: *const core.AppState, label: []const u8, lead_icon: custom.IconKind, z: i16) void {
        // Soft top-edge vignette so the clock and topbar never wash out over bright backdrops
        self.scrim(0, 0, theme.VIRTUAL_WIDTH, 148, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.68 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, false, z - 1);
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, TOPBAR_H),
                .childGap = 22,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, TOPBAR_Y, z),
        });
        const lockup_dye = if (app.source_picker.open or app.resume_prompt.open) app.ui_dye.current() else self.ui_dye;
        self.brandLockup(lockup_dye, 1.0);
        rect(1, 30, theme.withAlpha(theme.COLOR_INK, 64), 0);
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
        text(self.dupeStr(app.clock.formatNow(&clk_buf)), theme.FONT_MONO, theme.SIZE_CLOCK, theme.COLOR_INK, 34);
        close();
    }

    /// Bottom remote hints: `← Menu` left, contextual OK hints right (always above peek-row scrim).
    fn buildHints(self: *VelvetUi, left: []const u8, ok_label: []const u8, hold_label: []const u8, z: i16) void {
        self.buildHintsEx(null, left, ok_label, hold_label, z);
    }

    /// `left_control` names the remote key (`Back`) in bold ink before `left`, the
    /// place it steps out to; without it the left hint keeps its arrow glyph.
    fn buildHintsEx(self: *VelvetUi, left_control: ?[]const u8, left: []const u8, ok_label: []const u8, hold_label: []const u8, z: i16) void {
        self.buildHintsAside(left_control, left, ok_label, hold_label, null, z);
    }

    /// `aside` adds a `› Mark watched` hint for what Right reaches from the focused row.
    fn buildHintsAside(self: *VelvetUi, left_control: ?[]const u8, left: []const u8, ok_label: []const u8, hold_label: []const u8, aside: ?[]const u8, z: i16) void {
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 36),
                .childGap = 12,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, HINTS_Y, @max(z, 12)),
        });
        if (left.len > 0) {
            if (left_control) |key| {
                text(key, theme.FONT_BOLD, theme.SIZE_HINT, theme.COLOR_INK, 30);
            } else {
                self.icon(.arrow_left, 22, theme.N_STONE);
            }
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
        if (aside) |label| {
            space(22, 1);
            self.icon(.chevron_right, 20, theme.N_INK);
            text(label, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_STONE, 30);
        }
        close();
    }

    /// Quiet `✓ Mark watched` pill (episode rows and the season header). Focus fills it With-Nap
    /// + 2px inset Quiet Champagne ring; at rest it is a hairline capsule.
    fn markChip(self: *VelvetUi, id: []const u8, label: []const u8, focused: bool, done: bool, h: f32) void {
        const glow: ?*anyopaque = if (focused) self.focusedButtonPill(h / 2.0, 16.0, 1.0) else null;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = id,
                .role = .toggle,
                .label = label,
                .value = if (done) "Watched" else "Unwatched",
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(h) },
                .padding = .{ .left = 14, .right = 16 },
                .childGap = 8,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 14),
            .cornerRadius = clay_wrap.cornerRadius(h / 2.0),
            .border = .{ .color = if (focused) theme.COLOR_TRANSPARENT else theme.withAlpha(theme.COLOR_INK, if (done) 72 else 40), .width = clay_wrap.borderAll(1) },
            .custom = .{ .customData = glow },
        });
        const fg = if (focused or done) theme.COLOR_INK else theme.COLOR_STONE;
        self.icon(.check, 18, theme.norm(if (focused or done) theme.COLOR_LAMP else theme.COLOR_STONE));
        text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_HINT, fg, @intFromFloat(h));
        close();
    }

    /// Save and Radar share the small action pill beside Mark season watched.
    fn libraryChip(self: *VelvetUi, focused: bool, saved: bool, radar: bool, h: f32) void {
        const glow: ?*anyopaque = if (focused) self.focusedButtonPill(h / 2.0, 16.0, 1.0) else null;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = if (radar) "series.radar" else "series.save_title",
                .role = if (radar) .button else .toggle,
                .label = if (radar) "Release Radar" else "Save title",
                .value = if (radar) (if (saved) "Monitoring" else "") else if (saved) "Saved" else "Unsaved",
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(h) },
                .padding = .{ .left = 14, .right = 16 },
                .childGap = 8,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 14),
            .cornerRadius = clay_wrap.cornerRadius(h / 2.0),
            .border = .{ .color = if (focused) theme.COLOR_TRANSPARENT else theme.withAlpha(theme.COLOR_INK, if (saved) 72 else 40), .width = clay_wrap.borderAll(1) },
            .custom = .{ .customData = glow },
        });
        const fg = if (focused or saved) theme.COLOR_INK else theme.COLOR_STONE;
        const ic: custom.IconKind = if (radar) .search else if (saved) .bookmark_filled else .bookmark;
        self.icon(ic, 18, theme.norm(if (focused or saved) theme.COLOR_LAMP else theme.COLOR_STONE));
        const label: []const u8 = if (radar) (if (saved) "On Radar" else "Radar") else if (saved) "Saved" else "Save";
        text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_HINT, fg, @intFromFloat(h));
        close();
    }

    /// One generous metadata line: `2026 · R · 2h 53m · Ends at 11:35 PM` (or `★ 8.5` for series; History shows relative watch dates).
    fn buildMetaLine(self: *VelvetUi, app: *const core.AppState, item: *const core.MediaItem, size: u16, with_ends: bool) void {
        if (with_ends and app.screen_mode == .browse) {
            const lens = app.tonightLens();
            if (lens != .none and self.buildLensMetaLine(app, item, size, lens)) return;
        }
        const line_h: u16 = size + 10;
        const is_history_browse = app.isHistoryTab() and app.screen_mode == .browse;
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
            if (!is_history_browse) {
                if (item.rating) |r| {
                    if (r > 0.05) {
                        if (!first) dot(theme.COLOR_PEWTER, size);
                        self.icon(.star, @floatFromInt(size - 6), theme.N_STONE);
                        text(self.fmt("{d:.1}", .{r}), theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
                        first = false;
                    }
                }
                if (item.airing) |air| {
                    if (air.next_airing_at) |epoch| {
                        var abuf: [40]u8 = undefined;
                        const air_str = app.clock.formatAiring(epoch, &abuf);
                        if (air_str.len > 0) {
                            if (!first) dot(theme.COLOR_PEWTER, size);
                            const label = if (air.next_episode) |ep|
                                self.fmt("E{d} · {s}", .{ ep, air_str })
                            else
                                self.dupeStr(air_str);
                            text(label, theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
                            first = false;
                        }
                    }
                }
            }
            const up_next = if (with_ends and (app.isContinueWatchingTab() or app.screen_mode == .detail)) item.up_next else null;
            if (up_next) |next| {
                if (!first) dot(theme.COLOR_PEWTER, size);
                text(self.fmt("Up Next · {s}", .{self.episodeTag(next.season, next.episode)}), theme.FONT_BOLD, size, theme.COLOR_INK, line_h);
            } else if (item.progress) |p| {
                if (with_ends) {
                    if (p.season != null and p.episode != null) {
                        if (!first) dot(theme.COLOR_PEWTER, size);
                        text(self.episodeTag(p.season.?, p.episode.?), theme.FONT_BOLD, size, theme.COLOR_INK, line_h);
                        first = false;
                    }
                    if (is_history_browse) {
                        if (p.watched) {
                            var db: [32]u8 = undefined;
                            const rel = if (p.last_played_epoch) |ep| app.clock.formatRelativeDate(ep, &db) else "";
                            if (!first) dot(theme.COLOR_PEWTER, size);
                            const wtxt = if (rel.len > 0) self.fmt("Watched {s}", .{rel}) else "Watched";
                            text(wtxt, theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
                        } else if (self.timeLeft(item)) |left| {
                            if (!first) dot(theme.COLOR_PEWTER, size);
                            text(left, theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
                        }
                    }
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
                var showed_history = false;
                if (is_history_browse) {
                    if (item.progress) |p| {
                        var db: [32]u8 = undefined;
                        const rel = if (p.last_played_epoch) |ep| app.clock.formatRelativeDate(ep, &db) else "";
                        if (p.watched) {
                            if (!first) dot(theme.COLOR_PEWTER, size);
                            self.icon(.check, 18, theme.rgbNorm(self.ui_dye.line, 1.0));
                            const wtxt = if (rel.len > 0) self.fmt("Watched {s}", .{rel}) else "Watched";
                            text(wtxt, theme.FONT_BOLD, size, theme.COLOR_INK, line_h);
                            showed_history = true;
                        } else if (rel.len > 0) {
                            if (!first) dot(theme.COLOR_PEWTER, size);
                            text(self.fmt("Left off {s}", .{rel}), theme.FONT_BOLD, size, theme.COLOR_INK, line_h);
                            showed_history = true;
                        }
                    }
                }
                if (!showed_history and !app.isSavedRadarTab()) {
                    if (item.remainingMins()) |mins| {
                        var eb: [24]u8 = undefined;
                        if (!first) dot(theme.COLOR_PEWTER, size);
                        text(self.fmt("Ends at {s}", .{app.clock.formatEndsAt12(mins, &eb)}), theme.FONT_MONO, theme.SIZE_TELEMETRY, theme.COLOR_INK, line_h);
                        first = false;
                    }
                }
            }
        }
        if ((app.section == .saved or app.screen_mode == .detail) and app.activeRadarStatus(item) != null) {
            const status = app.activeRadarStatus(item).?;
            var rb: [48]u8 = undefined;
            const badge = self.dupeStr(status.badgeLabel(&rb));
            if (badge.len > 0) {
                if (!first) dot(theme.COLOR_PEWTER, size);
                if (status.hasArrival()) {
                    text(badge, theme.FONT_BOLD, size, theme.COLOR_LAMP, line_h);
                } else {
                    text(badge, theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
                }
            }
        }
        close();
    }

    /// Tonight lens: the lens answer leads in Bold Ivory, the rest follows in Stone, at most
    /// four segments on one line. `**Ends at 10:12 PM** · 1h 56m · Dir. Denis Villeneuve · 4K ready`,
    /// `**6 episodes** · 5h 12m in all · Finished 2019`. False when the item has nothing to lead with.
    fn buildLensMetaLine(self: *VelvetUi, app: *const core.AppState, item: *const core.MediaItem, size: u16, lens: core.state.TonightLens) bool {
        var segs: [4][]const u8 = undefined;
        var n: usize = 0;
        switch (lens) {
            .none => return false,
            .ends_before, .under_95 => {
                const mins = item.runtime_mins orelse return false;
                var eb: [24]u8 = undefined;
                var rb: [16]u8 = undefined;
                const ends = self.fmt("Ends at {s}", .{app.clock.formatEndsAt12(mins, &eb)});
                const runtime = self.dupeStr(core.clock.formatRuntimeShort(mins, &rb));
                if (lens == .ends_before) {
                    segs[0] = ends;
                    segs[1] = runtime;
                } else {
                    segs[0] = runtime;
                    segs[1] = ends;
                }
                n = 2;
                if (item.director) |d| {
                    segs[n] = self.fmt("Dir. {s}", .{d});
                    n += 1;
                }
                if (item.print_ready and n < segs.len) {
                    segs[n] = "4K ready";
                    n += 1;
                }
            },
            .miniseries => {
                const run = item.run orelse return false;
                segs[0] = self.fmt("{d} {s}", .{ run.episodes, if (run.episodes == 1) "episode" else "episodes" });
                n = 1;
                if (run.total_mins > 0) {
                    var rb: [16]u8 = undefined;
                    const total: u16 = @intCast(@min(run.total_mins, std.math.maxInt(u16)));
                    segs[n] = self.fmt("{s} in all", .{core.clock.formatRuntimeShort(total, &rb)});
                    n += 1;
                }
                if (run.finished_year) |y| {
                    segs[n] = self.fmt("Finished {d}", .{y});
                    n += 1;
                }
            },
        }
        const line_h: u16 = size + 10;
        // One line: trailing segments drop before anything wraps.
        const max_w: f32 = 900.0;
        const dot_w = self.measure(" · ", theme.FONT_REGULAR, size) + 12.0;
        var keep: usize = 1;
        var used = self.measure(segs[0], theme.FONT_BOLD, size);
        while (keep < n) : (keep += 1) {
            const w = dot_w + self.measure(segs[keep], theme.FONT_REGULAR, size);
            if (used + w > max_w) break;
            used += w;
        }
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(@floatFromInt(line_h)) },
            .childGap = 12,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        text(segs[0], theme.FONT_BOLD, size, theme.COLOR_INK, line_h);
        for (segs[1..keep]) |seg| {
            dot(theme.COLOR_PEWTER, size);
            text(seg, theme.FONT_REGULAR, size, theme.COLOR_STONE, line_h);
        }
        close();
        return true;
    }

    // =========================================================================
    // BROWSE (Movies / TV / Anime) + Search + Settings, drawer overlay
    // =========================================================================

    fn buildBrowseScreen(self: *VelvetUi, app: *const core.AppState) void {
        const browsable = app.section.isBrowsable();
        const browse_trailer = browsable and app.trailer_surface_ready;

        if (!browse_trailer) {
            const bg_mode: custom.BackdropMode = if (browsable) .hero else if (app.section == .settings) .monolith else .calm;
            self.buildBackdrop(app, bg_mode);
        } else {
            // Full-screen dwell/Trailer-key preview plays underneath: keep text legible with soft obsidian scrims.
            self.scrim(0, 0, 1100, 1080, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.86 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, true, 1);
            self.scrim(0, 440, 1920, 640, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.94 }, false, 2);
        }

        self.buildTopBar(app, app.section.label(), .menu, 10);

        switch (app.section) {
            .search => self.buildSearchScreen(app),
            .settings => self.buildSettingsScreen(app),
            else => {
                self.buildHero(app);
                self.buildTabs(app);
                if (app.tabHasCategoryStrip(app.tab)) self.buildCategoryStrip(app);
                const rail = app.activeRail();
                const items = if (rail) |r| r.items else &.{};
                if (app.usesLandscapeRail(rail)) self.buildLandscapeWall(app, items) else self.buildPosterWall(app, items);
                const focused = app.focusedItem();
                const from_cw = app.isContinueWatchingTab();
                const from_history = app.isHistoryTab();
                if (app.drawerT() < 0.35 and !app.libraryFiltersOpen()) {
                    // Back names the tier it steps out to: grid -> category (or tabs) -> tabs -> menu.
                    switch (app.focus_zone) {
                        .top_tabs => {
                            if (app.hasLibrarySortControl() and app.library_sort_focused) {
                                self.buildHintsEx("Back", "Menu", app.librarySortHint(), "Right  Filter · Down  Tabs", 10);
                            } else if (app.hasLibrarySortControl() and app.library_filter_focused) {
                                self.buildHintsEx("Back", "Menu", "Filter", "Left  Sort · Down  Tabs", 10);
                            } else if (app.libraryFilteredEmpty()) {
                                self.buildHintsEx("Back", "Menu", "Clear filters", "Left / Right  Switch tab · Up  Sort & Filter", 10);
                            } else {
                                const can_enter = app.tabHasCategoryStrip(app.tab) or focused != null;
                                const move = if (app.hasLibrarySortControl()) "Left / Right  Switch tab · Up  Sort & Filter" else "Left / Right  Switch tab";
                                self.buildHintsEx("Back", "Menu", if (can_enter) "Browse" else "", move, 10);
                            }
                        },
                        .category_strip => {
                            const ok = if (app.libraryFilteredEmpty()) "Clear filters" else if (focused != null) "Browse" else "";
                            self.buildHintsEx("Back", "Tabs", ok, app.browseCopy(app.tab).switch_hint, 10);
                        },
                        else => {
                            const ok_label: []const u8 = if (focused) |it|
                                core.AppState.browseOkLabel(it, from_cw)
                            else
                                "";
                            const hold_label: []const u8 = if (focused != null and !core.clips.isCollection(focused.?.id))
                                (if (from_cw or from_history) "Hold OK  Details · Remove" else "Hold OK for details")
                            else
                                "";
                            const back_to: []const u8 = if (app.tabHasCategoryStrip(app.tab))
                                (if (app.selectedCategory(app.tab)) |cat| self.tabLabel(app.categoryLabel(cat)) else "Tabs")
                            else
                                "Tabs";
                            self.buildHintsEx("Back", back_to, ok_label, hold_label, 10);
                        },
                    }
                }
            },
        }

        if (app.libraryFiltersOpen()) self.overlay(app, true, buildLibraryFilters);
        self.overlay(app, app.drawerOpen(), buildDrawer);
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
            openAbs(PAD_X, HERO_Y + 60, 900, 200, 10, clay.CLAY_TOP_TO_BOTTOM, 14);
            const is_lib_cw = app.section == .library and app.activeLibraryTabKind() == .continue_watching;
            if (app.household.guest() and (app.section == .saved or is_lib_cw or (app.section != .library and (app.tab == .history or app.tab == .continue_watching)))) {
                const headline = if (app.section == .saved) "Saved is off for guests" else "History is off for guests";
                text(headline, theme.FONT_SERIF, 56, theme.COLOR_INK, 66);
                textWrap("Choose another tab to browse, or switch profiles in the TV menu to save titles and keep your place.", theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_STONE, 34);
                close();
                return;
            }
            // Distinct pending / failed / empty states (an empty genre or history is not "still loading").
            const waiting = app.browseWaiting();
            const empty_history_msg: []const u8 = switch (app.section) {
                .movies => "No movies watched yet",
                .tv_shows => "No shows watched yet",
                .anime => "No anime watched yet",
                .wrestling => "No wrestling watched yet",
                else => "Nothing watched yet",
            };
            const ends_before_empty = !waiting and !app.feed_failed and app.tonightLens() == .ends_before;
            const msg: []const u8 = if (app.section == .saved)
                (if (waiting) "Gathering saved titles…" else if (app.feed_failed) "Couldn’t reach your Velvet Brain" else app.savedEmptyHeadline())
            else if (app.section == .library)
                (if (waiting) "Gathering your library…" else if (app.feed_failed) "Couldn’t reach your Velvet Brain" else app.libraryEmptyHeadline())
            else if (app.tab == .history)
                (if (waiting) "Gathering history…" else if (app.feed_failed) "Couldn’t reach your Velvet Brain" else empty_history_msg)
            else if (app.tab == .continue_watching)
                (if (waiting) "Gathering titles…" else if (app.feed_failed) "Couldn’t reach your Velvet Brain" else app.continueEmptyHeadline())
            else if (ends_before_empty)
                app.lightsOutEmptyLabel()
            else
                (if (waiting) "Gathering titles…" else if (app.feed_failed) "Couldn’t reach your Velvet Brain" else "Nothing here yet");
            var continue_hint_buf: [160]u8 = undefined;
            const sub: []const u8 = if (app.section == .saved)
                (if (waiting)
                    "Checking what you’ve saved on your Velvet Brain."
                else if (app.feed_failed)
                    "Press Down to try again."
                else
                    "Press Save on any title to keep it here for later.")
            else if (app.section == .library)
                (if (waiting)
                    "Checking your local folders and media servers."
                else if (app.feed_failed)
                    "Press Down to try again."
                else
                    app.libraryEmptySub())
            else if (app.tab == .history)
                (if (waiting)
                    "Checking what you’ve watched on your Velvet Brain."
                else if (app.feed_failed)
                    "Press Down to try again."
                else
                    "Everything you play lands here, newest first.")
            else if (app.tab == .continue_watching)
                (if (waiting)
                    app.browseCopy(app.tab).waiting_sub
                else if (app.feed_failed)
                    "Press Down to try again."
                else
                    self.fmt("{s}", .{app.continueEmptyHint(&continue_hint_buf)}))
            else if (waiting)
                app.browseCopy(app.tab).waiting_sub
            else if (app.feed_failed)
                "Press Down to try again."
            else if (ends_before_empty)
                "Try Under 95 Minutes."
            else
                app.browseCopy(app.tab).empty_sub;
            text(msg, theme.FONT_SERIF, 56, theme.COLOR_INK, 66);
            textWrap(sub, theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_STONE, 34);
            close();
            return;
        };
        openAbs(PAD_X, HERO_Y, 900, 306, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
        self.clearlogo(item, LOGO_W, LOGO_H, theme.SIZE_HERO_SERIF, 2, 1.0);
        space(1, 16);
        self.buildMetaLine(app, item, theme.SIZE_METADATA, true);
        space(1, 16);
        open(.{
            .layout = .{ .sizing = fixed(780, 72) },
            .clip = .{ .vertical = true },
        });
        textWrap(self.clampLines(item.overview, theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, 780.0, 2), theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_BODY, 34);
        close();
        close();
    }

    fn buildTabs(self: *VelvetUi, app: *const core.AppState) void {
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 47),
                .childGap = TAB_GAP,
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, TABS_Y, 10),
        });
        const tabs_focused = app.focus_zone == .top_tabs and !app.drawerOpen();
        const control_focused = app.hasLibrarySortControl() and app.libraryControlFocused();
        const active_tab = app.activeTopTabIndex();
        // Sort and Filter keep their place, however many libraries have a tab. The spacer before them
        // has a gap on both sides.
        var pill_buf: [32]u8 = undefined;
        const sort_lbl = self.fmt("Sort: {s}", .{app.librarySortLabel()});
        const filter_lbl = self.fmt("{s}", .{app.library_filter.pillLabel(&pill_buf)});
        const controls: f32 = if (app.hasLibrarySortControl()) self.libraryPillWidth(sort_lbl) + 14 + self.libraryPillWidth(filter_lbl) + TAB_GAP * 2 else 0;
        const shown = self.tabWindow(app, active_tab, CONTENT_W - controls);
        for (shown.first..shown.last) |i| {
            const active = (active_tab == i);
            const full = app.topTabLabelAt(i);
            const lbl = self.tabLabel(full);
            // Every cell is sized to its BOLD width so moving focus never reflows its neighbours.
            const cell_w = self.measure(lbl, theme.FONT_BOLD, theme.SIZE_TAB);
            open(.{ .id = if (self.observing()) self.semanticId(.{
                .id = if (app.section == .saved)
                    self.fmt("saved.tab.{d}", .{i})
                else if (app.section == .library)
                    self.fmt("library.tab.{d}", .{i})
                else
                    self.fmt("browse.tab.{s}", .{@tagName(app.tabAt(i))}),
                .label = full,
                .role = .tab,
                .focused = tabs_focused and !control_focused and active,
                .value = if (active) "selected" else "",
                .actions = activate,
            }) else .{}, .layout = .{
                .sizing = fixed(cell_w, 47),
                .childGap = 10,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });
            const col = if (active) theme.COLOR_INK else theme.COLOR_STONE;
            text(lbl, if (active) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_TAB, col, 34);
            const ul = if (active and tabs_focused and !control_focused) theme.COLOR_FOCUS_RING else if (active) self.dyeLine(1.0) else theme.COLOR_TRANSPARENT;
            const ul_h: f32 = if (active and tabs_focused and !control_focused) 4.0 else 3.0;
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(ul_h) } },
                .backgroundColor = ul,
                .cornerRadius = clay_wrap.cornerRadius(ul_h * 0.5),
            });
            close();
            close();
        }
        if (app.hasLibrarySortControl()) {
            growX();
            open(.{ .layout = .{ .childGap = 14, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            self.libraryPill("library.sort", .button, sort_lbl, app.librarySortWire(), tabs_focused and app.library_sort_focused, false);
            const active = app.library_filter.active();
            self.libraryPill("library.filter", .button, filter_lbl, if (active) "active" else "", tabs_focused and app.library_filter_focused, active);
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

    const TAB_GAP: f32 = 48;

    /// A library can be called anything; its tab is not as wide as that.
    fn tabLabel(self: *VelvetUi, label: []const u8) []const u8 {
        return self.fitText(label, theme.FONT_BOLD, theme.SIZE_TAB, theme.SIZE_TAB, 300).s;
    }

    /// The whole tabs around the active one that fit in `room`. All of them, as a rule.
    fn tabWindow(self: *VelvetUi, app: *const core.AppState, active: usize, room: f32) GridWindow {
        const Tabs = struct {
            ui: *VelvetUi,
            app: *const core.AppState,
            fn width(t: @This(), i: usize) f32 {
                return t.ui.measure(t.ui.tabLabel(t.app.topTabLabelAt(i)), theme.FONT_BOLD, theme.SIZE_TAB);
            }
        };
        return windowAround(Tabs{ .ui = self, .app = app }, app.topTabCount(), active, TAB_GAP, room);
    }

    /// The run of whole items around the active one that fits in `room`.
    fn windowAround(items: anytype, count: usize, active: usize, gap: f32, room: f32) GridWindow {
        var first = @min(active, count - 1);
        var last = first + 1;
        var used = items.width(first);
        // The next item first, so there is always one to go to. Then to the left: the first ones
        // stay put for as long as they can.
        while (first > 0 or last < count) {
            const back = first > 0 and (last == count or last > active + 1);
            const w = items.width(if (back) first - 1 else last) + gap;
            if (used + w > room) break;
            used += w;
            if (back) first -= 1 else last += 1;
        }
        return .{ .first = first, .last = last };
    }

    fn libraryPillWidth(self: *VelvetUi, label: []const u8) f32 {
        return self.measure(self.pillText(label), theme.FONT_BOLD, theme.SIZE_METADATA) + 32.0;
    }

    /// Sized to the bold width, so focus never moves the other pill. A long .nfo tag is cut.
    fn pillText(self: *VelvetUi, label: []const u8) []const u8 {
        return self.clampLines(label, theme.FONT_BOLD, theme.SIZE_METADATA, 324, 1);
    }

    /// Sort and Filter, right of the Library tabs, and the places in Collections below them. Basalt
    /// under a Quiet Champagne ring when focused; a filter in effect, like the open place, keeps a
    /// fainter hairline of it.
    fn libraryPill(self: *VelvetUi, id: []const u8, role: semantics.Role, label: []const u8, value: []const u8, focused: bool, active: bool) void {
        const font = if (focused) theme.FONT_BOLD else theme.FONT_REGULAR;
        const shown = self.pillText(label);
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = id,
                .label = label,
                .role = role,
                .focused = focused,
                .value = value,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(self.libraryPillWidth(label), 38),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = if (focused or active) theme.COLOR_BASALT else theme.withAlpha(theme.COLOR_ESPRESSO, 180),
            .cornerRadius = clay_wrap.cornerRadius(19),
            .border = .{
                .color = if (focused) theme.COLOR_FOCUS_RING else if (active) theme.withAlpha(theme.COLOR_LAMP, 180) else theme.COLOR_DIVIDER,
                .width = clay_wrap.borderAll(if (focused) 2 else 1),
            },
        });
        text(shown, font, theme.SIZE_METADATA, if (focused or active) theme.COLOR_INK else theme.COLOR_STONE, 28);
        close();
    }

    const FILTER_LABEL_W: f32 = 150;
    const FILTER_ROW_W: f32 = 1010;
    /// Room around the words, so the focused one keeps its glow at either end of the row.
    const FILTER_BLEED: f32 = 16;

    /// Quick Library filters: one line of words per list, like the tabs they came from. What is in
    /// effect is underlined; only the focused word is lit.
    fn buildLibraryFilters(self: *VelvetUi, app: *const core.AppState) void {
        const f = &app.library_filter;
        const rows = core.library_filter.ROWS;
        var shown: usize = 0;
        for (rows) |row| {
            // Clear comes and goes with the filters, so its line is always kept free.
            if (row == .clear or f.optionCount(row) > 0) shown += 1;
        }
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "library.filters",
                .role = .dialog,
                .label = "Filter Library",
                .modal = true,
            }) else .{},
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = theme.rgba(10, 9, 8, 205),
            .floating = rootFloat(0, 0, 50),
        });
        open(.{
            .layout = .{
                .sizing = fixed(FILTER_LABEL_W + FILTER_ROW_W + 80, 34 + 50 + 18 + 72 * @as(f32, @floatFromInt(shown)) + 20 + 32 + 30),
                .padding = .{ .left = 40, .right = 40, .top = 34, .bottom = 30 },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(24, 19, 16, 252),
            .cornerRadius = clay_wrap.cornerRadius(20),
            .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 36), .width = clay_wrap.borderAll(1) },
        });
        text("Filter Library", theme.FONT_SERIF, theme.SIZE_SEASON, theme.COLOR_INK, 50);
        space(1, 18);
        for (rows) |row| {
            if (row == .clear or f.optionCount(row) > 0) self.libraryFilterRow(f, row);
        }
        growY();
        open(.{ .layout = .{ .sizing = fixed(FILTER_LABEL_W + FILTER_ROW_W, 32), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        text("OK Select  ·  Back Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 32);
        const count = f.optionCount(f.row);
        if (count > 8) {
            growX();
            text(self.fmt("{d} of {d}", .{ f.focusedIdx() + 1, count }), theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 32);
        }
        close();
        close();
        close();
    }

    fn libraryFilterRow(self: *VelvetUi, f: *const core.library_filter.LibraryFilter, row: core.library_filter.Row) void {
        const count = f.optionCount(row);
        const in_row = f.row == row;
        const cursor = f.cols.get(row);
        const selected = f.selected(row);
        const pad: f32 = 20;
        const gap: f32 = 8;

        // Every word is sized to its bold width: neither focus nor choosing moves its neighbours.
        const Word = struct { label: []const u8, w: f32 };
        const words = self.ctx.frameAllocator().alloc(Word, count) catch return;
        var total: f32 = 0;
        var right: f32 = 0;
        for (words, 0..) |*word, i| {
            const label = self.clampLines(f.optionLabel(row, i), theme.FONT_BOLD, theme.SIZE_BUTTON, 484, 1);
            word.* = .{ .label = label, .w = self.measure(label, theme.FONT_BOLD, theme.SIZE_BUTTON) + pad * 2 };
            total += word.w + if (i > 0) gap else 0;
            if (i == cursor) right = total;
        }
        // Keep the cursor's word whole, with part of the next one showing there is more.
        const offset = @round(@max(0, @min(total, right + 90) - FILTER_ROW_W));

        open(.{ .layout = .{
            .sizing = fixed(FILTER_LABEL_W + FILTER_ROW_W + FILTER_BLEED, 72),
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        open(.{ .layout = .{ .sizing = fixed(FILTER_LABEL_W - FILTER_BLEED, 30), .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
        if (row != .clear) microCaps(row.title(), if (in_row) theme.COLOR_BODY else theme.COLOR_PEWTER);
        close();
        open(.{
            .layout = .{
                .sizing = fixed(FILTER_ROW_W + FILTER_BLEED * 2, 72),
                .padding = .{ .left = FILTER_BLEED, .right = FILTER_BLEED },
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .clip = .{ .horizontal = true, .childOffset = .{ .x = -offset, .y = 0 } },
        });
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(72) },
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        var x: f32 = -offset;
        var skipped: f32 = 0;
        for (words, 0..) |word, i| {
            defer x += word.w + gap;
            // Whatever is off to the left is one spacer, and nothing off to the right is laid out.
            if (x + word.w <= -FILTER_BLEED) {
                skipped = x + word.w + gap + offset;
                continue;
            }
            if (x >= FILTER_ROW_W + FILTER_BLEED) break;
            if (skipped > 0) space(skipped, 1);
            skipped = 0;
            const focused = in_row and i == cursor;
            const in_effect = row != .clear and i == selected;
            const whole = x >= 0 and x + word.w <= FILTER_ROW_W;
            const ink = if (focused or in_effect) theme.COLOR_INK else theme.COLOR_STONE;
            open(.{
                .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("library.filter.{s}.{d}", .{ @tagName(row), i }),
                    .role = if (row == .clear) .button else .list_item,
                    .label = word.label,
                    .value = if (in_effect) "Selected" else "",
                    .focused = focused,
                    .actions = activate,
                }) else .{},
                .layout = .{
                    .sizing = fixed(word.w, 52),
                    .padding = .{ .top = 9 },
                    .childGap = 3,
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER },
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                },
                .cornerRadius = clay_wrap.cornerRadius(12),
                .custom = .{ .customData = if (focused) self.focusedButtonPill(12, 10, 1.0) else null },
            });
            text(word.label, if (focused or in_effect) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BUTTON, if (whole) ink else theme.withAlpha(ink, 110), 30);
            if (in_effect) rect(word.w - pad * 2, 3, if (whole) theme.COLOR_LAMP else theme.withAlpha(theme.COLOR_LAMP, 110), 1.5);
            close();
            if (i + 1 < count) space(gap, 1);
        }
        close();
        close();
        close();
    }

    /// Folders and the smart playlists of Collections. Like the tabs above, whole ones only.
    fn buildLibraryPlaces(self: *VelvetUi, app: *const core.AppState) void {
        const Places = struct {
            ui: *VelvetUi,
            app: *const core.AppState,
            fn label(p: @This(), i: usize) []const u8 {
                return p.app.categoryAt(p.app.tab, i).?.label;
            }
            fn width(p: @This(), i: usize) f32 {
                return p.ui.libraryPillWidth(p.label(i));
            }
        };
        const places = Places{ .ui = self, .app = app };
        const open_at = app.libraryPlaceIndex();
        const focused = app.focus_zone == .category_strip and !app.drawerOpen();
        const gap: f32 = 14;
        const shown = windowAround(places, app.categoryCount(app.tab), open_at, gap, CONTENT_W);
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 56),
                .childGap = @intFromFloat(gap),
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, STRIP_Y, 10),
        });
        for (shown.first..shown.last) |i| {
            const active = i == open_at;
            self.libraryPill(self.fmt("library.place.{d}", .{i}), .tab, places.label(i), if (active) "selected" else "", focused and active, active);
        }
        close();
    }

    fn buildCategoryStrip(self: *VelvetUi, app: *const core.AppState) void {
        if (app.section == .library) return self.buildLibraryPlaces(app);
        const tab = app.tab;
        const sel = app.categoryIndex(tab);
        const focused = app.focus_zone == .category_strip and !app.drawerOpen();
        const gap: f32 = 44.0;

        const Word = struct { label: []const u8, x: f32, w: f32 };
        const frame_alloc = self.ctx.frameAllocator();
        var words: std.ArrayList(Word) = .empty;
        var categories = app.categories(tab);
        var x_cursor: f32 = 0.0;
        var sel_right: f32 = 0.0;
        while (categories.next()) |c| {
            const label = app.categoryLabel(c);
            const w = self.measure(label, theme.FONT_SERIF, theme.SIZE_STRIP);
            if (words.items.len == sel) sel_right = x_cursor + w;
            words.append(frame_alloc, .{ .label = label, .x = x_cursor, .w = w }) catch break;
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
        var started = false;
        for (words.items, 0..) |word, i| {
            const vis_l = word.x - offset;
            const vis_r = vis_l + word.w;
            // Keep a little room for glyph bearings beyond each measured word.
            if (vis_r < -24.0) continue;
            if (vis_l > CONTENT_W + 24.0) break;
            if (!started and i > 0) space(word.x - gap, 1);
            started = true;
            const active = i == sel;
            var edge: f32 = 1.0;
            if (vis_r > CONTENT_W - 220.0) edge = @min(edge, std.math.clamp((CONTENT_W - vis_r + 40.0) / 260.0, 0.12, 1.0));
            if (offset > 0.0 and vis_l < 160.0) edge = @min(edge, std.math.clamp((vis_l + 20.0) / 180.0, 0.12, 1.0));
            // §3.5: a whole word on screen stays >= 4.5:1 (Stone at 0.75 ≈ 4.7:1); only a clipped
            // fragment recedes, and even it stays visible as the "more shelves this way" cue.
            const whole_word = vis_l >= 0.0 and vis_r <= CONTENT_W;
            edge = @max(edge, if (whole_word) STRIP_EDGE_MIN_WORD else STRIP_EDGE_MIN_FRAGMENT);
            open(.{ .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("browse.category.{d}", .{i}),
                .label = word.label,
                .role = .tab,
                .focused = focused and active,
                .value = if (active) "selected" else "",
                .actions = activate,
            }) else .{}, .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(56) },
                .childGap = 4,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });
            const col = if (active) theme.COLOR_INK else theme.withAlpha(theme.COLOR_STONE, 225);
            text(word.label, theme.FONT_TITLE, theme.SIZE_STRIP, theme.fade(col, if (active) 1.0 else edge), 44);
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(if (active and focused) 4.0 else 3.0) } },
                .backgroundColor = if (active and focused) theme.COLOR_FOCUS_RING else if (active) self.dyeLine(1.0) else theme.COLOR_TRANSPARENT,
            });
            close();
            close();
        }
        close();
        close();
    }

    fn gridTop(app: *const core.AppState) f32 {
        return if (app.tabHasCategoryStrip(app.tab)) GRID_TOP_STRIP else GRID_TOP_PLAIN;
    }

    fn cardAnim(app: *const core.AppState, idx: usize) S.CardAnim {
        return app.card_anims[S.AppState.cardSlot(idx)];
    }

    fn mediaCardElem(app: *const core.AppState, item: *const core.MediaItem, idx: usize, cols: usize, art_key: []const u8, landscape: bool, fallback_px: u16, scrim_amt: f32, progress: f32) custom.CustomElement {
        const anim = cardAnim(app, idx);
        const col = idx % cols;
        const card_dye = app.resolveDyeForRgb(item.palette.focus_rgb).spec();
        return .{ .kind = .media_card, .payload = .{ .media_card = .{
            .art_key = art_key,
            .fallback_title = item.title,
            .fallback_title_size = fallback_px,
            .seed = core.state.hashSeed(item.id),
            .is_landscape = landscape,
            .portrait_matte = landscape and item.landscape_path == null and item.backdrop_path == null and item.poster_path != null,
            .scale = anim.scale.value,
            .luminance = anim.luminance.value,
            .halo = anim.halo.value,
            .focus_rgb = core.Rgb.fromU8(card_dye.sheen),
            .ambient_rgb = core.Rgb.fromU8(card_dye.against),
            .corner_radius = 10.0,
            .reduced_motion = app.reduced_motion,
            .bottom_scrim = scrim_amt,
            .progress = progress,
            .hairline = true,
            .anchor = if (col == 0) .left else if (col + 1 == cols) .right else .center,
            .bar_inset = if (landscape) 26.0 else 14.0,
        } } };
    }

    /// Bottom scrim strength under a textless poster's title (obsidian, rounded with the card).
    const POSTER_CAPTION_SCRIM: f32 = 0.82;

    /// Poster card; textless key art (`poster_has_title == false`) gets a quiet editorial title
    /// scrim, titled posters stay pure artwork.
    fn posterCardElem(app: *const core.AppState, item: *const core.MediaItem, idx: usize, cols: usize, art_key: []const u8, fallback_px: u16, progress: f32) custom.CustomElement {
        var card = mediaCardElem(app, item, idx, cols, art_key, false, fallback_px, 0.0, progress);
        card.payload.media_card.watched = item.watched;
        if (item.needsPosterCaption()) {
            card.payload.media_card.title_caption = true;
            card.payload.media_card.bottom_scrim = POSTER_CAPTION_SCRIM;
        }
        return card;
    }

    const GridWindow = struct { first: usize, last: usize };

    /// Opens the clipped grid region and emits a spacer for culled rows above. The effective scroll is
    /// clamped to the CURRENT grid (a deep scroll left over from a longer dataset can never produce an
    /// inverted row range) and the returned window is always ordered.
    fn openGridClip(x: f32, top: f32, w: f32, bottom: f32, scroll_in: f32, pitch: f32, row_gap: f32, rows: usize) GridWindow {
        const max_scroll = if (rows > 0) @as(f32, @floatFromInt(rows - 1)) * pitch else 0.0;
        const scroll = std.math.clamp(scroll_in, 0.0, max_scroll);
        open(.{
            .layout = .{
                .sizing = fixed(w + GRID_PAD * 2.0, bottom - (top - GRID_PAD_TOP)),
                .padding = .{ .left = @intFromFloat(GRID_PAD), .right = @intFromFloat(GRID_PAD), .top = @intFromFloat(GRID_PAD_TOP) },
                .childGap = @intFromFloat(row_gap),
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(x - GRID_PAD, top - GRID_PAD_TOP, 10),
            .clip = .{ .horizontal = true, .vertical = true, .childOffset = .{ .x = 0, .y = -scroll } },
        });
        // Allow for the focused card's scale + outer halo. The renderer clips individual card
        // bounds before touching texture residency.
        const overdraw: f32 = 48.0;
        const clip_top = scroll - GRID_PAD_TOP - overdraw;
        const clip_bottom = scroll + bottom - top + overdraw;
        const first_row = @min(rows, @as(usize, @intFromFloat(@max(0.0, @floor((clip_top + row_gap) / pitch)))));
        const last_row = @min(rows, @as(usize, @intFromFloat(@max(0.0, @ceil(clip_bottom / pitch)))));
        if (first_row > 0) space(1, @as(f32, @floatFromInt(first_row)) * pitch - row_gap);
        return .{ .first = first_row, .last = last_row };
    }

    /// Peeking next row dissolves seamlessly full-width down to the screen bottom (no rectangular box edge).
    fn peekFade(self: *VelvetUi, row_bottom: f32, grid_bottom: f32) void {
        const top = row_bottom + 18.0;
        if (grid_bottom - top < 40.0) return;
        // Drawn at z=11 (above grid at z=10, below buildHints at z=12) full-width 0..1920 so there is zero seam.
        self.scrim(0, top, theme.VIRTUAL_WIDTH, grid_bottom - top + 1.0, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 1.0 }, false, 11);
        self.scrim(0, grid_bottom, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT - grid_bottom, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 1.0 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 1.0 }, false, 11);
    }

    fn gridItemId(self: *VelvetUi, app: *const core.AppState, idx: usize, label: []const u8) clay.Clay_ElementId {
        if (!self.observing()) return .{};
        const search = app.section == .search;
        return self.semanticId(.{
            .id = self.fmt("{s}.item.{d}", .{ if (search) "search" else "browse", idx }),
            .label = label,
            .role = .list_item,
            .focused = (if (search) app.focus_zone == .search_results else app.focus_zone == .content_grid) and idx == app.focused_item_idx,
            .actions = activate,
        });
    }

    fn buildPosterWall(self: *VelvetUi, app: *const core.AppState, items: []const core.MediaItem) void {
        const count = items.len;
        if (count == 0) return;
        const spec = app.poster_size.spec();
        const cols = spec.columns;
        const card_w = spec.card_w;
        const card_h = spec.card_h;
        const gap_x = spec.gap_x;
        const row_gap = spec.row_gap;
        const row_pitch = spec.rowPitch();
        const rows = (count + cols - 1) / cols;
        const top = gridTop(app);
        const win = openGridClip(PAD_X, top, CONTENT_W, GRID_BOTTOM, app.grid_scroll_y.value, row_pitch, row_gap, rows);
        for (win.first..win.last) |r| {
            open(.{ .layout = .{
                .sizing = fixed(CONTENT_W, card_h),
                .childGap = @intFromFloat(gap_x),
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            for (0..cols) |c| {
                const idx = r * cols + c;
                if (idx >= count) break;
                const item = &items[idx];
                const art = item.poster_path orelse item.landscape_path orelse item.id;
                const prog: f32 = if (item.hasResume()) item.progress.?.percent / 100.0 else -1.0;
                var card = posterCardElem(app, item, idx, cols, art, spec.fallback_px, prog);
                const is_ready_saved = app.section == .saved and !app.isSavedRadarTab() and app.household.arrivalFor(item.id) != null;
                if (app.isSavedRadarTab()) {
                    const is_focused = app.focus_zone == .content_grid and !app.drawerOpen() and idx == app.focused_item_idx;
                    if (!is_focused) card.payload.media_card.luminance *= 0.80;
                }
                if (is_ready_saved) {
                    open(.{
                        .id = self.gridItemId(app, idx, item.title),
                        .layout = .{
                            .sizing = fixed(card_w, card_h),
                            .padding = .{ .top = 12, .right = 12 },
                            .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT, .y = clay.CLAY_ALIGN_Y_TOP },
                        },
                        .custom = .{ .customData = self.allocCustom(card) },
                    });
                    // Subtle Quiet Champagne lamplight jewel dot with a dark obsidian halo so it reads on bright posters.
                    open(.{
                        .layout = .{
                            .sizing = fixed(16, 16),
                            .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                        },
                        .backgroundColor = theme.withAlpha(theme.COLOR_OBSIDIAN, 210),
                        .cornerRadius = clay_wrap.cornerRadius(8),
                    });
                    rect(10, 10, theme.COLOR_LAMP, 5);
                    close();
                    close();
                } else {
                    self.customBoxId(self.gridItemId(app, idx, item.title), card_w, card_h, card);
                }
            }
            close();
        }
        close();
        if (rows > 1) self.peekFade(@max(top + card_h, GRID_BOTTOM - 96.0), GRID_BOTTOM);
    }

    fn buildLandscapeWall(self: *VelvetUi, app: *const core.AppState, items: []const core.MediaItem) void {
        const count = items.len;
        if (count == 0) {
            // The hero slot already presents the single section-aware Continue Watching empty state.
            return;
        }
        const cols: usize = 3;
        const rows = (count + cols - 1) / cols;
        const win = openGridClip(PAD_X, GRID_TOP_PLAIN, CONTENT_W, GRID_BOTTOM, app.grid_scroll_y.value, S.LANDSCAPE_ROW_PITCH, S.LANDSCAPE_ROW_PITCH - S.LANDSCAPE_H, rows);
        for (win.first..win.last) |r| {
            open(.{ .layout = .{
                .sizing = fixed(CONTENT_W, S.LANDSCAPE_H),
                .childGap = @intFromFloat(LANDSCAPE_GAP_X),
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            for (0..cols) |c| {
                const idx = r * cols + c;
                if (idx >= count) break;
                const item = &items[idx];
                const art = item.landscape_path orelse item.backdrop_path orelse item.poster_path orelse item.id;
                var prog: f32 = -1.0;
                var sub: []const u8 = "";
                if (item.up_next) |next| {
                    sub = self.fmt("Up Next · {s}", .{self.episodeTag(next.season, next.episode)});
                } else if (item.progress) |p| {
                    prog = std.math.clamp(p.percent / 100.0, 0.0, 1.0);
                    if (p.season != null and p.episode != null) sub = self.episodeTag(p.season.?, p.episode.?);
                    if (self.timeLeft(item)) |left| {
                        sub = if (sub.len > 0) self.fmt("{s} · {s}", .{ sub, left }) else left;
                    }
                }
                const anim = cardAnim(app, idx);
                open(.{
                    .id = self.gridItemId(app, idx, item.title),
                    .layout = .{
                        .sizing = fixed(S.LANDSCAPE_W, S.LANDSCAPE_H),
                        // Bottom padding clears the inset progress pill (14px above the edge).
                        .padding = .{ .left = 26, .right = 26, .top = 20, .bottom = 36 },
                        .childGap = 8,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_LEFT, .y = clay.CLAY_ALIGN_Y_BOTTOM },
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    },
                    .custom = .{ .customData = self.allocCustom(mediaCardElem(app, item, idx, cols, art, true, 0, 0.88, prog)) },
                });
                const a = std.math.clamp(0.62 + 0.38 * anim.luminance.value, 0.0, 1.0);
                self.clearlogo(item, 330, 78, 34, 2, a);
                if (sub.len > 0) text(sub, theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_BODY, a), 28);
                close();
            }
            close();
        }
        close();
        if (rows > 1) self.peekFade(GRID_TOP_PLAIN + S.LANDSCAPE_H, GRID_BOTTOM);
    }

    // -------------------------------------------------------------------------
    // Drawer (450px smoked espresso glass) + collapsed edge pull
    // -------------------------------------------------------------------------
    fn buildDrawer(self: *VelvetUi, app: *const core.AppState) void {
        const t = app.drawerT();
        if (t < 0.01) {
            // Whisper-thin 4x64 ivory edge pull, vertically centered, clear of overscan
            open(.{
                .layout = .{ .sizing = fixed(4, 64) },
                .backgroundColor = theme.withAlpha(theme.COLOR_INK, 80),
                .cornerRadius = clay_wrap.cornerRadius(2),
                .floating = rootFloat(EDGE_PULL_X, 508, 30),
            });
            close();
            return;
        }

        // Soft dim of the underlying canvas
        open(.{
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.rgba(10, 9, 8, 168.0 * t),
            .floating = rootFloat(0, 0, 40),
        });
        close();

        const x = -DRAWER_W * (1.0 - t);
        // Soft cast shadow falling onto the content from the glass edge
        self.scrim(x + DRAWER_W, 0, 56, theme.VIRTUAL_HEIGHT, .{ 0.02, 0.018, 0.016, 0.50 * t }, .{ 0.02, 0.018, 0.016, 0.0 }, true, 44);

        // Smoked-espresso glass: the cached backdrop blur behind the panel, tinted rgba(14,12,10,0.84)
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "drawer",
                .label = "Navigation menu",
                .role = .dialog,
                .modal = app.drawerOpen() and !app.household.open(),
            }) else .{},
            .layout = .{
                .sizing = fixed(DRAWER_W, theme.VIRTUAL_HEIGHT),
                .padding = .{ .left = 50, .right = 36, .top = @intFromFloat(TOPBAR_Y + TOPBAR_H + 92), .bottom = 48 },
                .childGap = 0,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .custom = .{ .customData = self.allocCustom(.{ .kind = .glass_panel, .payload = .{ .glass_panel = .{
                .tint = .{ 14.0 / 255.0, 12.0 / 255.0, 10.0 / 255.0, 0.84 },
                .alpha = 1.0,
            } } }) },
            .floating = rootFloat(x, 0, 45),
        });

        // Off: exactly the five pre-wrestling rows; on: Wrestling right after Anime.
        for (app.drawerSections(), 0..) |sec, i| {
            if (sec == .search) {
                space(1, 22);
                open(.{
                    .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
                    .backgroundColor = theme.COLOR_DIVIDER,
                });
                close();
                space(1, 22);
            }
            const major = sec.isBrowsable();
            const focused = app.drawerOpen() and app.focus_zone == .drawer and app.drawer_idx == i;
            const active = app.section == sec;
            const row_h: f32 = if (major) 78 else 62;
            open(.{
                .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("drawer.{s}", .{@tagName(sec)}),
                    .label = sec.label(),
                    .role = .list_item,
                    .value = if (active) "selected" else "",
                    .focused = focused,
                    .actions = activate,
                }) else .{},
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(row_h) },
                    .padding = .{ .left = 16, .right = 18 },
                    .childGap = 14,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .custom = .{ .customData = if (focused) self.lamp(12, 22, 0.06, t) else null },
            });
            if (active) rect(8, 8, self.dyeLine(1.0), 4) else space(8, 8);
            const col = if (focused) self.dyeInk(1.0) else if (active) theme.COLOR_INK else theme.COLOR_STONE;
            text(sec.label(), if (major) theme.FONT_TITLE else theme.FONT_REGULAR, if (major) theme.SIZE_DRAWER_MAJOR else theme.SIZE_DRAWER_MINOR, col, if (major) 48 else 36);
            if (sec == .saved and app.household.hasNewlyReady()) {
                growX();
                rect(8, 8, theme.COLOR_LAMP, 4);
            }
            close();
            space(1, 6);
        }

        if (app.household.available()) {
            const selected = app.drawerOpen() and app.focus_zone == .drawer and app.drawer_idx == app.drawerSections().len;
            const label = self.fmt("Watching · {s}", .{app.household.activeName()});
            const fit = self.fitText(label, theme.FONT_REGULAR, theme.SIZE_DRAWER_MINOR, theme.SIZE_HINT, DRAWER_W - 176);
            open(.{
                .id = if (self.observing()) self.semanticId(.{
                    .id = "drawer.profiles",
                    .role = .button,
                    .label = label,
                    .focused = selected,
                    .actions = activate,
                }) else .{},
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(62) },
                    .padding = .{ .left = 38, .right = 18 },
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .custom = .{ .customData = if (selected) self.lamp(12, 22, 0.06, t) else null },
            });
            text(fit.s, theme.FONT_REGULAR, fit.size, if (selected) self.dyeInk(1.0) else theme.COLOR_STONE, 36);
            growX();
            self.icon(.chevron_right, 18, theme.N_STONE);
            close();
        }

        growY();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .padding = .{ .left = 38 }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        const brain = if (app.home) |*h| h.brain_name else "Velvet Brain";
        text(brain, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_PEWTER, 30);
        text("OK Select  ·  Right Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_PEWTER, 30);
        close();
        close();

        // Crisp right hairline
        open(.{
            .layout = .{ .sizing = fixed(1, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.withAlpha(theme.COLOR_DIVIDER, 28),
            .floating = rootFloat(x + DRAWER_W - 1, 0, 46),
        });
        close();

        // Lockup anchored at exactly the top bar's position: zero jump between collapsed and open.
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(TOPBAR_H) },
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .floating = rootFloat(PAD_X, TOPBAR_Y, 47),
        });
        self.brandLockup(self.ui_dye, 1.0);
        close();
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
            .id = if (self.observing()) self.semanticId(.{
                .id = "search.query",
                .label = "Search",
                .role = .input,
                .value = q,
                .actions = .{ .text = true },
            }) else .{},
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
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(36) },
            .childGap = 3,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        if (q.len > 0) text(q, theme.FONT_REGULAR, theme.SIZE_NAV, theme.COLOR_INK, 36);
        if (app.showsSearchCaret()) {
            open(.{ .layout = .{ .sizing = fixed(2, 32) }, .backgroundColor = if (app.searchCaretLit()) theme.COLOR_INK else theme.COLOR_TRANSPARENT });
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
                self.keyCap(idx, S.KEYBOARD_KEYS[idx .. idx + 1], KEY_W, kb_focused and app.search_key_idx == idx, theme.SIZE_BUTTON);
            }
            close();
        }
        open(.{ .layout = .{ .sizing = fixed(SEARCH_COL_W, KEY_H), .childGap = @intFromFloat(KEY_GAP), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        for (S.KEYBOARD_ACTIONS, 0..) |label, k| {
            self.keyCap(S.KEYBOARD_GRID_KEYS + k, label, KEY_W * 2.0 + KEY_GAP, kb_focused and app.search_key_idx == S.KEYBOARD_GRID_KEYS + k, theme.SIZE_HINT);
        }
        close();
        close();
        space(1, 30);

        // Filter row
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(40) }, .childGap = 30, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        for (0..core.types.SearchFilter.count) |i| {
            const f: core.types.SearchFilter = @fromBackingInt(@intCast(i));
            const active = app.search_filter == f;
            open(.{ .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("search.filter.{s}", .{@tagName(f)}),
                .label = f.label(),
                .role = .tab,
                .value = if (active) "selected" else "",
                .focused = filters_focused and active,
                .actions = activate,
            }) else .{}, .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(40) }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
            const col = if (active) theme.COLOR_INK else theme.COLOR_STONE;
            text(f.label(), if (active) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, col, 30);
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(if (active and filters_focused) 3.0 else 2.0) } },
                .backgroundColor = if (active and filters_focused) theme.COLOR_FOCUS_RING else if (active) self.dyeLine(1.0) else theme.COLOR_TRANSPARENT,
            });
            close();
            close();
        }
        close();
        const hops = app.searchHops();
        if (hops.len > 0 and q.len > 0) {
            // Entity Hops from local recall: OK jumps straight to that Connection Wall.
            space(1, 24);
            const hops_focused = app.focus_zone == .search_hops and !app.drawerOpen();
            for (hops, 0..) |*hop, i| {
                if (i > 0) space(1, 12);
                const focused = hops_focused and i == @min(app.search_hop_idx, hops.len - 1);
                open(.{ .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("search.hop.{d}", .{i}),
                    .label = hop.name(),
                    .role = .button,
                    .focused = focused,
                    .actions = activate,
                }) else .{}, .layout = .{
                    .sizing = fixed(SEARCH_COL_W, 56),
                    .childGap = 2,
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                } });
                microCaps(self.upper(hop.role.noun()), if (focused) self.dyeMuted(1.0) else theme.COLOR_PEWTER);
                open(.{ .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(SEARCH_COL_W), .height = clay_wrap.sizingFixed(32) },
                    .childGap = 10,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                const count_label: []const u8 = if (hop.role.isPerson() and hop.titles > 0)
                    self.fmt("· {d} {s}", .{ hop.titles, if (hop.titles == 1) "title" else "titles" })
                else
                    "";
                const count_w: f32 = if (count_label.len > 0) self.measure(count_label, theme.FONT_REGULAR, theme.SIZE_OPTICAL) + 10.0 else 0.0;
                const name_fit = self.fitText(hop.name(), theme.FONT_SERIF, 28, 22, SEARCH_COL_W - count_w);
                text(name_fit.s, theme.FONT_SERIF, name_fit.size, if (focused) theme.COLOR_INK else theme.COLOR_STONE, 32);
                if (count_label.len > 0) text(count_label, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_PEWTER, 28);
                close();
                close();
            }
        } else {
            space(1, 30);
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(SEARCH_COL_W), .height = clay_wrap.sizingFit() } } });
            textWrap("Typing on your phone? Velvet Remote sends each letter here live.", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_PEWTER, 28);
            close();
        }
        close(); // left column

        // Resolve the rail once and advance through filtered items in order.
        const items = if (app.activeRail()) |rail| rail.items else &.{};
        var count: usize = 0;
        for (items) |item| {
            if (app.search_filter.matches(item.kind)) count += 1;
        }
        // Results header (76px tall, optically centred on the search input's centre line)
        open(.{
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH - PAD_X - RESULTS_X, 76),
                .childGap = 16,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(RESULTS_X, 132, 10),
        });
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
            // Five balanced columns filling exactly to the right margin (628..1832).
            const w = S.SEARCH_POSTER_W * @as(f32, @floatFromInt(cols)) + S.SEARCH_GAP_X * @as(f32, @floatFromInt(cols - 1));
            const win = openGridClip(RESULTS_X, RESULTS_TOP, w, GRID_BOTTOM, app.grid_scroll_y.value, S.SEARCH_ROW_PITCH, S.SEARCH_ROW_PITCH - S.SEARCH_POSTER_H, rows);
            var item_cursor: usize = 0;
            var skip = win.first * cols;
            while (item_cursor < items.len and skip > 0) : (item_cursor += 1) {
                if (app.search_filter.matches(items[item_cursor].kind)) skip -= 1;
            }
            for (win.first..win.last) |r| {
                open(.{ .layout = .{ .sizing = fixed(w, S.SEARCH_POSTER_H), .childGap = @intFromFloat(S.SEARCH_GAP_X), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
                for (0..cols) |c| {
                    const idx = r * cols + c;
                    while (item_cursor < items.len and !app.search_filter.matches(items[item_cursor].kind)) : (item_cursor += 1) {}
                    if (item_cursor == items.len) break;
                    const item = &items[item_cursor];
                    item_cursor += 1;
                    const art = item.poster_path orelse item.landscape_path orelse item.id;
                    self.customBoxId(self.gridItemId(app, idx, item.title), S.SEARCH_POSTER_W, S.SEARCH_POSTER_H, posterCardElem(app, item, idx, cols, art, 26, -1.0));
                }
                close();
            }
            close();
            // Two full rows are always framed; only the third row peeks.
            if (rows > 2) self.peekFade(RESULTS_TOP + S.SEARCH_ROW_PITCH + S.SEARCH_POSTER_H, GRID_BOTTOM);
        }

        switch (app.focus_zone) {
            // An Entity Hop: Back returns to the keyboard, OK opens its wall.
            .search_hops => self.buildHintsEx("Back", "Keyboard", "See all titles", "Right  Results", 10),
            .search_results => self.buildHints("Menu", "Open", "Hold OK for details", 10),
            else => self.buildHints("Menu", "Type", "Right  Results", 10),
        }
    }

    fn keyCap(self: *VelvetUi, idx: usize, label: []const u8, w: f32, focused: bool, size: u16) void {
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("search.key.{d}", .{idx}),
                .label = label,
                .role = .button,
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(w, KEY_H),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.COLOR_BASALT,
            .cornerRadius = clay_wrap.cornerRadius(10),
            .custom = .{ .customData = if (focused) self.focusedButtonPill(10, 14, 1.0) else null },
        });
        if (size <= theme.SIZE_HINT and label.len > 1) {
            // Action keys read as micro-caps with generous tracking
            text(label, theme.tracked(if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, size, 0.08), size - 2, if (focused) theme.COLOR_INK else theme.COLOR_STONE, 30);
        } else {
            text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, size, if (focused) theme.COLOR_INK else theme.COLOR_STONE, 34);
        }
        close();
    }

    // -------------------------------------------------------------------------
    // Settings (Projection Room Monolith Ledger: Rail + Hairline List + Open Inspector)
    // -------------------------------------------------------------------------
    const SET_TOP: f32 = 148.0;
    const SET_H: f32 = 808.0;
    const SET_RAIL_X: f32 = 52.0; // lamp left edge (12px clear of x=36 pull); text starts at x=88 flush with wordmark
    const SET_RAIL_W: f32 = 316.0; // ends at 368
    const SET_DIV1_X: f32 = 404.0;
    const SET_LIST_X: f32 = 436.0;
    const SET_LIST_W: f32 = 612.0;
    const SET_DIV2_X: f32 = 1076.0;
    const SET_INSP_X: f32 = 1112.0;
    const SET_INSP_W: f32 = 720.0; // ends at 1832 == PAD_X + CONTENT_W
    const SET_INSP_OUTSET: f32 = 18.0; // symmetrical lamp outset so option text aligns flush at x=1112..1832

    fn settingsBrainName(app: *const core.AppState) []const u8 {
        const home_brain = if (app.home) |*h| h.brain_name else "Velvet Brain";
        if (app.pairing.info) |*p| {
            if (p.brain_name.len > 0) return p.brain_name;
        }
        return home_brain;
    }

    fn settingsBrainStatusLabel(app: *const core.AppState) []const u8 {
        if (app.runtime.brain_status_known) {
            if (app.runtime.brain_reachable and app.runtime.brain_socket_open) return "Connected";
            if (app.runtime.brain_reachable) return "Catalog only";
            if (app.home != null) return "Cached offline";
            return "Disconnected";
        }
        return if (app.home != null) "Ready" else "Connecting…";
    }

    /// Headline value for the Brain address row; the raw URL stays in the inspector spec rows.
    fn settingsBrainSourceLabel(app: *const core.AppState) []const u8 {
        return if (app.runtime.brain_source.isManual()) "Set by hand" else "Automatic";
    }

    fn translateForeignLabel(on: bool) []const u8 {
        return if (on) "Auto" else "Off";
    }

    fn translateForeignDescription(on: bool) []const u8 {
        return if (on)
            "When subtitles are on, Velvet adds translations for foreign-language lines and signs."
        else
            "Shows only the subtitle track you choose.";
    }

    fn settingsBrainDotColor(app: *const core.AppState) clay.Clay_Color {
        if (app.runtime.brain_status_known) {
            if (app.runtime.brain_reachable and app.runtime.brain_socket_open) return theme.COLOR_ONLINE;
            if (app.runtime.brain_reachable or app.home != null) return theme.COLOR_WARN;
            return theme.COLOR_ERROR;
        }
        return if (app.home != null) theme.COLOR_ONLINE else theme.COLOR_PEWTER;
    }

    fn settingsGroupHeader(row: core.SettingsRowId) ?[]const u8 {
        return row.groupHeader();
    }

    fn settingsRowLabel(row: core.SettingsRowId) []const u8 {
        return switch (row) {
            .audio_output => "Audio output",
            .volume_leveling => "Volume leveling",
            .audio_lang => "Preferred audio",
            .nav_sound => "Navigation sound",
            .seek_step => "Seek step",
            .instant_trailer => "Instant trailer previews",
            .trailer_sound => "Trailer sound",
            .auto_play_next => "Auto-play next episode",
            .skip_segments => "Skip intros & recaps",
            .chapters => "Chapters",
            .match_frame_rate => "Match frame rate",
            .frame_rate_delay_secs => "Pause after switch",
            .audio_delay_ms => "Audio delay",
            .owned_only => "Owned only",
            .reduced_motion => "Reduced motion",
            .lights_out => "Lights out",
            .sub_default => "Default subtitles",
            .sub_lang => "Preferred language",
            .sub_translate_foreign => "Translate foreign dialogue",
            .sub_style => "Subtitle style",
            .sub_opacity => "Plate opacity",
            .sub_color => "Text color",
            .sub_size => "Subtitle size",
            .sub_position => "Vertical position",
            .sub_stream_styling => "Stream styling",
            .sub_speaker_sfx => "Speaker & SFX styling",
            .phone_pairing => "Phone Remote & pairing",
            .brain_address => "Brain address",
            .reconnect_brain => "Reconnect to Brain",
            .refresh_library => "Refresh library",
            .clear_cache => "Clear local cache",
            .reset_settings => "Reset settings",
            .default_felt => "Default felt",
            .adaptive_color => "Adaptive color",
            .poster_size => "Poster size",
            .device_codecs => "Device & codecs",
            .service_status => "Service status",
            .about_velvet => "About Velvet",
            .hide_watched => "Hide watched",
            .blur_unwatched => "Blur unwatched episodes",
            .wrestling_section => "Wrestling",
        };
    }

    fn settingsRowToggleState(app: *const core.AppState, row: core.SettingsRowId) ?bool {
        return switch (row) {
            .volume_leveling => app.volume_leveling_enabled,
            .match_frame_rate => app.match_frame_rate,
            .instant_trailer => app.instant_trailer_enabled,
            .trailer_sound => app.trailer_sound_enabled,
            .auto_play_next => app.auto_play_next_enabled,
            .chapters => app.chapters_enabled,
            .reduced_motion => app.reduced_motion,
            .sub_speaker_sfx => app.speaker_sfx_styling,
            .adaptive_color => app.adaptive_color,
            .hide_watched => app.hide_watched,
            .owned_only => app.owned_only,
            .blur_unwatched => app.blur_unwatched_episodes,
            .wrestling_section => app.wrestling_enabled,
            else => null,
        };
    }

    fn settingsRowValue(self: *VelvetUi, app: *const core.AppState, row: core.SettingsRowId) []const u8 {
        return switch (row) {
            .audio_output => if (app.audio_output == .auto)
                self.fmt("Auto · {s}", .{app.runtime.resolved_audio_output.shortLabel()})
            else
                app.audio_output.label(),
            .audio_lang => app.audio_lang.label(),
            .nav_sound => app.nav_sound.label(),
            .default_felt => app.default_felt_dye.label(),
            .poster_size => app.poster_size.label(),
            .seek_step => app.seek_step.label(),
            .frame_rate_delay_secs => self.frameDelayLabel(app.frame_rate_delay_secs),
            .audio_delay_ms => self.audioDelayLabel(app.audio_delay_ms),
            .lights_out => blk: {
                var vbuf: [24]u8 = undefined;
                break :blk self.dupeStr(app.lights_out.formatValue(&vbuf));
            },
            .skip_segments => app.skip_segments_mode.label(),
            .chapters => if (app.chapters_enabled) "On" else "Off",
            .sub_default => app.subtitle_default.label(),
            .sub_lang => app.subtitle_lang.label(),
            .sub_translate_foreign => translateForeignLabel(app.sub_translate_foreign),
            .sub_style => app.subtitle_style.label(),
            .sub_opacity => app.subtitle_opacity.label(),
            .sub_color => app.subtitle_color.label(),
            .sub_size => app.subtitle_size.label(),
            .sub_position => app.subtitle_position.label(),
            .sub_stream_styling => app.stream_styling.label(),
            .phone_pairing => "Open pairing",
            .brain_address => settingsBrainSourceLabel(app),
            .reconnect_brain => settingsBrainStatusLabel(app),
            .refresh_library => "Refresh",
            .clear_cache => "Clear",
            .reset_settings => if (app.settings_reset_armed) "Confirm reset" else "Restore",
            .device_codecs => app.runtime.deviceModel(),
            .service_status => app.service_status.summary,
            .about_velvet => if (app.brain_update.notice() != null) "Update available" else self.fmt("v{s}", .{app.runtime.appVersion()}),
            .volume_leveling, .instant_trailer, .trailer_sound, .auto_play_next, .match_frame_rate, .reduced_motion, .sub_speaker_sfx, .adaptive_color, .hide_watched, .owned_only, .blur_unwatched, .wrestling_section => "",
        };
    }

    fn subtitleColorSwatch(color: core.types.SubtitleColor) clay.Clay_Color {
        return subtitleInkColor(color, false);
    }

    fn feltDyeSwatch(id: core.dye.DyeId) clay.Clay_Color {
        const s = id.spec();
        return theme.rgba(@floatFromInt(s.sheen[0]), @floatFromInt(s.sheen[1]), @floatFromInt(s.sheen[2]), 255.0);
    }

    /// Warm-amber lamp for armed destructive actions (Reset settings confirmation).
    fn warnLamp(self: *VelvetUi, radius: f32, spread: f32) ?*anyopaque {
        const w = theme.norm(theme.COLOR_WARN);
        return self.allocCustom(.{ .kind = .focus_pill, .payload = .{ .focus_pill = .{
            .fill_top = .{ w[0], w[1], w[2], 0.13 },
            .fill_bottom = .{ w[0], w[1], w[2], 0.07 },
            .border_color = .{ w[0], w[1], w[2], 0.95 },
            .border_width = 2.0,
            .glow_color = .{ w[0], w[1], w[2] },
            .glow_strength = 0.18,
            .glow_spread = spread,
            .corner_radius = radius,
            .fill_fraction = 0.0,
            .fill_accent = .{ 0, 0, 0, 0 },
        } } });
    }

    fn buildSettingsScreen(self: *VelvetUi, app: *const core.AppState) void {
        const drawer_open = app.drawerOpen();
        const rail_focused = app.focus_zone == .settings_tabs and !drawer_open;
        const rows_focused = app.focus_zone == .content_grid and !drawer_open;
        const opts_focused = app.focus_zone == .settings_options and !drawer_open;

        // ---- Column 1: Left Editorial Category Rail (Newsreader Display, flush with wordmark at x=88)
        const rail_pad_x: f32 = 14.0;
        const rail_pad_y: f32 = 12.0;
        open(.{
            .layout = .{
                .sizing = fixed(SET_RAIL_W + rail_pad_x * 2.0, SET_H + rail_pad_y * 2.0),
                .padding = .{
                    .left = @intFromFloat(rail_pad_x),
                    .right = @intFromFloat(rail_pad_x),
                    .top = @intFromFloat(rail_pad_y),
                    .bottom = @intFromFloat(rail_pad_y),
                },
                .childGap = 0,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(SET_RAIL_X - rail_pad_x, SET_TOP - rail_pad_y, 10),
        });
        // Optical sightline: align Row 0 ("Audio") with Column 2 Row 0 and Column 3 Newsreader title
        space(1, 30);
        for (0..core.SettingsTab.count) |i| {
            const t: core.SettingsTab = @fromBackingInt(@intCast(i));
            const active = (app.settings_tab == t);
            const focused = rail_focused and active;
            open(.{
                .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("settings.tab.{s}", .{@tagName(t)}),
                    .role = .tab,
                    .label = t.label(),
                    .value = if (active) "Selected" else "",
                    .focused = focused,
                    .actions = activate,
                }) else .{},
                .layout = .{
                    .sizing = fixed(SET_RAIL_W, 66.0),
                    .padding = .{ .left = 14, .right = 16 },
                    .childGap = 14,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .custom = .{ .customData = if (focused) self.lamp(12, 16, 0.06, 1.0) else null },
            });
            if (active) rect(8, 8, self.dyeLine(1.0), 4) else space(8, 8);
            const col = if (focused)
                self.dyeInk(1.0)
            else if (active)
                theme.COLOR_INK
            else if (rail_focused)
                theme.COLOR_STONE
            else
                theme.COLOR_PEWTER;
            text(t.label(), theme.FONT_SERIF, theme.SIZE_STRIP, col, 44);
            close();
            if (i + 1 < core.SettingsTab.count) space(1, 6);
        }

        // Grounded Brain status ledger at foot of left rail (text aligned flush at x=88)
        growY();
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) },
            .padding = .{ .left = 36 },
        } });
        open(.{
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
            .backgroundColor = theme.rgba(242, 239, 234, 22),
        });
        close();
        close();
        space(1, 18);
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .padding = .{ .left = 14, .right = 8 },
            .childGap = 4,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(26) },
            .childGap = 14,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        rect(8, 8, settingsBrainDotColor(app), 4);
        const brain_fit = self.fitText(settingsBrainName(app), theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.SIZE_OPTICAL, SET_RAIL_W - 44.0);
        text(brain_fit.s, theme.FONT_REGULAR, brain_fit.size, theme.COLOR_STONE, 26);
        close();
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(24) },
            .padding = .{ .left = 22 },
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
        } });
        text(settingsBrainStatusLabel(app), theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_PEWTER, 24);
        close();
        close();
        close();

        // Subtle architectural drafting hairlines (zero cards, zero boxes)
        open(.{
            .layout = .{ .sizing = fixed(1, SET_H) },
            .backgroundColor = theme.rgba(242, 239, 234, 20),
            .floating = rootFloat(SET_DIV1_X, SET_TOP, 9),
        });
        close();
        open(.{
            .layout = .{ .sizing = fixed(1, SET_H) },
            .backgroundColor = theme.rgba(242, 239, 234, 20),
            .floating = rootFloat(SET_DIV2_X, SET_TOP, 9),
        });
        close();

        // ---- Column 2: Unboxed Hairline Settings Ledger
        const list_pad_x: f32 = 22.0;
        const list_pad_top: f32 = 12.0;
        var row_buf: [S.SETTINGS_MAX_ROWS]core.SettingsRowId = undefined;
        const rows = app.settingsRows(&row_buf);
        const total_h = app.settingsContentHeight();
        const max_scroll = @max(0.0, total_h - S.SETTINGS_LIST_HEIGHT);
        const scroll = std.math.clamp(app.settings_scroll_y.value, 0.0, max_scroll);

        open(.{
            .layout = .{
                .sizing = fixed(SET_LIST_W + list_pad_x * 2.0, SET_H + list_pad_top * 2.0),
                .padding = .{
                    .left = @intFromFloat(list_pad_x),
                    .right = @intFromFloat(list_pad_x),
                    .top = @intFromFloat(list_pad_top),
                    .bottom = @intFromFloat(list_pad_top),
                },
                .childGap = 0,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(SET_LIST_X - list_pad_x, SET_TOP - list_pad_top, 10),
            .clip = .{ .horizontal = true, .vertical = true, .childOffset = .{ .x = 0, .y = -scroll } },
        });
        for (rows, 0..) |row, i| {
            if (settingsGroupHeader(row)) |hdr| {
                if (i > 0) space(1, 22);
                open(.{ .layout = .{
                    .sizing = fixed(SET_LIST_W, 28.0),
                    .padding = .{ .left = 20, .right = 20 },
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                } });
                microCaps(hdr, theme.COLOR_PEWTER);
                close();
                space(1, 6);
            }

            const focused = rows_focused and app.settings_idx == i;
            const anchored = opts_focused and app.settings_idx == i;
            const armed = row == .reset_settings and app.settings_reset_armed;
            self.settingsRow(app, row, focused, anchored, armed);

            // Delicate hairline between sibling rows within the same group; hidden beside focus lamp
            if (i + 1 < rows.len and settingsGroupHeader(rows[i + 1]) == null) {
                const next_lit = (rows_focused or opts_focused) and app.settings_idx == i + 1;
                const show_rule = !focused and !anchored and !next_lit;
                open(.{ .layout = .{
                    .sizing = fixed(SET_LIST_W, 4.0),
                    .padding = .{ .left = if (rows[i + 1].isTucked()) 44 else 20, .right = 20 },
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                } });
                open(.{
                    .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
                    .backgroundColor = if (show_rule) theme.rgba(242, 239, 234, 18) else theme.COLOR_TRANSPARENT,
                });
                close();
                close();
            }
        }
        close();

        if (max_scroll - scroll > 2.0) {
            const fade_top = SET_TOP + S.SETTINGS_LIST_HEIGHT - 84.0 + 18.0;
            const fade_bot = SET_TOP + SET_H + list_pad_top;
            self.scrim(
                SET_LIST_X - list_pad_x,
                fade_top,
                SET_LIST_W + list_pad_x * 2.0,
                fade_bot - fade_top + 1.0,
                .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 },
                .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 1.0 },
                false,
                11,
            );
        }

        // ---- Column 3: Open Contextual Inspector / Live Stage (no card, no jumping edges)
        const focused_row = app.focusedSettingsRow();
        self.buildSettingsStage(app, focused_row, opts_focused);

        // ---- Bottom remote hints (context-sensitive button legend)
        if (rail_focused) {
            self.buildHints("Menu", "Open", "Up / Down  Category", 10);
        } else if (opts_focused) {
            self.buildHints("Back", "Done", "Up / Down  Select", 10);
        } else if (focused_row.isChoice()) {
            self.buildHints("Categories", "Cycle", "Right  Choose", 10);
        } else if (focused_row.isToggle()) {
            self.buildHints("Categories", "Toggle", "", 10);
        } else if (focused_row.isReadOnly()) {
            self.buildHints("Categories", "", "", 10);
        } else {
            const ok_hint: []const u8 = switch (focused_row) {
                .phone_pairing => "Open pairing",
                .brain_address => "Edit address",
                .reconnect_brain => "Reconnect",
                .refresh_library => "Refresh",
                .clear_cache => "Clear cache",
                .reset_settings => if (app.settings_reset_armed) "Confirm reset" else "Reset",
                else => "",
            };
            self.buildHints("Categories", ok_hint, "", 10);
        }
    }

    fn settingsToggleSwitch(self: *const VelvetUi, on: bool, focused: bool) void {
        const track_bg = if (on) self.dyeWith(1.0) else theme.COLOR_BASALT;
        const track_rim = if (on)
            self.dyeLine(if (focused) 0.90 else 0.70)
        else
            theme.withAlpha(theme.COLOR_PEWTER, if (focused) 180 else 120);
        const knob_col = if (on) self.dyeInk(1.0) else if (focused) theme.COLOR_INK else theme.COLOR_STONE;
        open(.{
            .layout = .{
                .sizing = fixed(46.0, 24.0),
                .padding = .{ .left = 3, .right = 3 },
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = track_bg,
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = track_rim, .width = clay_wrap.borderAll(1) },
        });
        if (on) growX();
        rect(18, 18, knob_col, 9);
        if (!on) growX();
        close();
    }

    fn settingsRow(
        self: *VelvetUi,
        app: *const core.AppState,
        row: core.SettingsRowId,
        focused: bool,
        anchored: bool,
        armed: bool,
    ) void {
        const label = settingsRowLabel(row);
        const tucked = row.isTucked();
        const lit = focused or anchored;
        const lamp_ptr: ?*anyopaque = if (focused and armed)
            self.warnLamp(12, 18)
        else if (focused)
            self.lamp(if (tucked) 10 else 12, if (tucked) 14 else 18, 0.065, 1.0)
        else if (anchored)
            self.lamp(if (tucked) 10 else 12, 12, 0.04, 0.42)
        else
            null;

        const row_id = if (self.observing()) self.semanticId(.{
            .id = self.fmt("settings.row.{s}", .{@tagName(row)}),
            .role = if (row.isToggle()) .toggle else if (row.isReadOnly()) .list_item else .button,
            .label = label,
            .value = if (settingsRowToggleState(app, row)) |on| (if (on) "On" else "Off") else self.settingsRowValue(app, row),
            .focused = focused,
            .actions = .{ .focus = true, .click = !row.isReadOnly(), .adjust = row.isChoice() },
        }) else clay.Clay_ElementId{};

        if (tucked) {
            open(.{ .id = row_id, .layout = .{
                .sizing = fixed(SET_LIST_W, S.SETTINGS_SUBROW_H),
                .padding = .{ .left = 18 },
                .childGap = 12,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            rect(2, 24, if (lit) self.dyeLine(1.0) else theme.COLOR_DIVIDER, 1);
            open(.{
                .layout = .{
                    .sizing = fixed(SET_LIST_W - 32.0, S.SETTINGS_SUBROW_H),
                    .padding = .{ .left = 16, .right = 20 },
                    .childGap = 12,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .custom = .{ .customData = lamp_ptr },
            });
            text(label, theme.FONT_REGULAR, theme.SIZE_BODY, if (lit) self.dyeInk(1.0) else theme.COLOR_BODY, 28);
            growX();
            self.settingsRowRightSlot(app, row, focused, anchored, armed);
            close();
            close();
            return;
        }

        open(.{
            .id = row_id,
            .layout = .{
                .sizing = fixed(SET_LIST_W, S.SETTINGS_ROW_H),
                .padding = .{ .left = 20, .right = 20 },
                .childGap = 14,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .custom = .{ .customData = lamp_ptr },
        });
        const label_col = if (row.isReadOnly())
            (if (lit) self.dyeInk(1.0) else theme.COLOR_STONE)
        else
            (if (lit) self.dyeInk(1.0) else theme.COLOR_BODY);
        text(label, theme.FONT_REGULAR, theme.SIZE_BUTTON, label_col, 32);
        growX();
        self.settingsRowRightSlot(app, row, focused, anchored, armed);
        close();
    }

    fn settingsRowRightSlot(
        self: *VelvetUi,
        app: *const core.AppState,
        row: core.SettingsRowId,
        focused: bool,
        anchored: bool,
        armed: bool,
    ) void {
        if (settingsRowToggleState(app, row)) |enabled| {
            self.settingsToggleSwitch(enabled, focused);
            return;
        }
        const value = self.settingsRowValue(app, row);
        if (row.isReadOnly()) {
            const value_col = if (focused) self.dyeMuted(1.0) else theme.COLOR_PEWTER;
            if ((row == .about_velvet and app.brain_update.notice() != null) or (row == .service_status and app.service_status.pip)) {
                // A single quiet ivory pip: present, never shouting (no dye, no amber, no motion).
                open(.{ .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() },
                    .childGap = 10,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                rect(6, 6, if (row == .service_status) (if (app.service_status.critical) theme.rgba(193, 95, 83, 255) else theme.rgba(212, 161, 95, 255)) else if (focused) self.dyeInk(1.0) else theme.withAlpha(theme.COLOR_INK, 200), 3);
                text(value, theme.FONT_REGULAR, theme.SIZE_BODY, if (focused) self.dyeMuted(1.0) else theme.COLOR_STONE, 28);
                close();
                return;
            }
            text(value, theme.FONT_REGULAR, theme.SIZE_BODY, value_col, 28);
            return;
        }
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() },
            .childGap = 10,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        if (row == .sub_color) {
            open(.{
                .layout = .{ .sizing = fixed(14, 14) },
                .backgroundColor = subtitleColorSwatch(app.subtitle_color),
                .cornerRadius = clay_wrap.cornerRadius(7),
                .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 70), .width = clay_wrap.borderAll(1) },
            });
            close();
        } else if (row == .default_felt) {
            open(.{
                .layout = .{ .sizing = fixed(14, 14) },
                .backgroundColor = feltDyeSwatch(app.default_felt_dye),
                .cornerRadius = clay_wrap.cornerRadius(7),
                .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 90), .width = clay_wrap.borderAll(1) },
            });
            close();
        } else if (row == .reconnect_brain) {
            rect(8, 8, settingsBrainDotColor(app), 4);
        }
        const val_color = if (armed)
            theme.COLOR_WARN
        else if (focused)
            self.dyeInk(1.0)
        else if (anchored)
            self.dyeMuted(1.0)
        else
            theme.COLOR_STONE;
        const val_font = if (focused or armed) theme.FONT_BOLD else theme.FONT_REGULAR;
        text(value, val_font, theme.SIZE_BODY, val_color, 28);
        if (!armed) {
            const chev_col = if (focused) theme.rgbNorm(self.ui_dye.ink, 1.0) else if (anchored) theme.rgbNorm(self.ui_dye.muted, 1.0) else theme.N_PEWTER;
            self.icon(.chevron_right, 14, chev_col);
        }
        close();
    }

    fn settingsInspectorOpen() void {
        const pad_y: f32 = 12.0;
        open(.{
            .layout = .{
                .sizing = fixed(SET_INSP_W + SET_INSP_OUTSET * 2.0, SET_H + pad_y * 2.0),
                .padding = .{
                    .left = 0,
                    .right = 0,
                    .top = @intFromFloat(pad_y),
                    .bottom = @intFromFloat(pad_y),
                },
                .childGap = 0,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(SET_INSP_X - SET_INSP_OUTSET, SET_TOP - pad_y, 10),
        });
    }

    fn settingsInspectorInsetOpen() void {
        const pad: u16 = @intFromFloat(SET_INSP_OUTSET);
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .padding = .{ .left = pad, .right = pad },
            .childGap = 0,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
    }

    fn settingsInspectorHeader(self: *const VelvetUi, kicker: []const u8, title: []const u8, lede: []const u8, warn: bool) void {
        settingsInspectorInsetOpen();
        microCaps(kicker, if (warn) theme.COLOR_WARN else self.dyeMuted(1.0));
        space(1, 8);
        text(title, theme.FONT_SERIF, theme.SIZE_SEASON, theme.COLOR_INK, 48);
        space(1, 14);
        textWrap(lede, theme.FONT_REGULAR, theme.SIZE_BODY, if (warn) theme.COLOR_WARN else theme.COLOR_BODY, 32);
        space(1, 20);
        open(.{
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
            .backgroundColor = theme.rgba(242, 239, 234, 28),
        });
        close();
        close();
        space(1, 18);
    }

    fn settingsInspectorFooter(msg: []const u8) void {
        growY();
        settingsInspectorInsetOpen();
        textWrap(msg, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_PEWTER, 26);
        close();
    }

    /// Settings › System › About, only while the Brain reports a newer release: one smoked
    /// hairline plate with a micro-caps kicker, the release in JetBrains Mono, and the host
    /// command. No dye, no amber, no motion, no modal: it waits until someone looks.
    fn brainUpdatePlate(self: *VelvetUi, latest: []const u8) void {
        const pad: u16 = @intFromFloat(SET_INSP_OUTSET);
        space(1, 14);
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .padding = .{ .left = pad, .right = pad },
        } });
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                .padding = .{ .left = 20, .right = 20, .top = 16, .bottom = 16 },
                .childGap = 8,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.COLOR_PLATE,
            .cornerRadius = clay_wrap.cornerRadius(10),
            .border = .{ .color = theme.COLOR_DIVIDER, .width = clay_wrap.borderAll(1) },
        });
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = 12,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        microCaps("UPDATE AVAILABLE", theme.COLOR_STONE);
        growX();
        const ver = self.fitText(self.fmt("v{s}", .{latest}), theme.FONT_MONO, theme.SIZE_TELEMETRY, theme.SIZE_OPTICAL, 260.0);
        text(ver.s, theme.FONT_MONO, ver.size, theme.COLOR_INK, 28);
        close();
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = 10,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        text("On the Brain host, run", theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_PEWTER, 26);
        text("velvet-brain update", theme.FONT_MONO, theme.SIZE_OPTICAL, theme.COLOR_BODY, 26);
        close();
        close();
        close();
    }

    fn settingsSpecRow(self: *VelvetUi, label: []const u8, value: []const u8, accent: bool, dot_col: ?clay.Clay_Color) void {
        const pad: u16 = @intFromFloat(SET_INSP_OUTSET);
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(42) },
            .padding = .{ .left = pad, .right = pad },
            .childGap = 16,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        text(label, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_PEWTER, 26);
        growX();
        if (dot_col) |dc| rect(8, 8, dc, 4);
        const fitted = self.fitText(value, if (accent) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, theme.SIZE_OPTICAL, 460.0);
        text(fitted.s, if (accent) theme.FONT_BOLD else theme.FONT_REGULAR, fitted.size, if (accent) self.dyeMuted(1.0) else theme.COLOR_INK, 28);
        close();
    }

    /// Rows the Lights Out ladder shows at once (a window centered on focus).
    const LADDER_WINDOW: usize = 9;
    const LIGHTS_OUT_ROW_H: f32 = 54.0;

    /// Lights Out ladder: Off + 7:00 PM .. 2:00 AM every 15 minutes, shown as a 9-row window
    /// centered on the focused (or active) rung. Whole hours read bold; quarter and half hours
    /// sit back in Stone; each rung's second line names the lens it produces.
    fn buildLightsOutLadder(self: *VelvetUi, app: *const core.AppState, opts_focused: bool) void {
        const L = core.types.LightsOut;
        var rungs: [L.LADDER_LEN]?u16 = undefined;
        const n = L.ladder(&rungs);
        const active = app.lights_out.index();
        const center = if (opts_focused) @min(app.settings_option_idx, n - 1) else active;
        const win = ladderWindow(center, n);
        for (win.first..win.last) |i| {
            const rung = L{ .mins = rungs[i] };
            var vbuf: [24]u8 = undefined;
            var lbuf: [40]u8 = undefined;
            const label = self.dupeStr(rung.formatValue(&vbuf));
            const lens = if (rung.isOff()) "No Ends Before lens tonight" else self.dupeStr(rung.formatLens(&lbuf));
            const whole = if (rung.mins) |m| m % 60 == 0 else true;
            // Rows at a clipped window edge fade so the ladder reads as continuing.
            const edge = (i == win.first and win.first > 0) or (i + 1 == win.last and win.last < n);
            self.lightsOutLadderRow(i, label, lens, whole, i == active, opts_focused and i == center, if (edge) 0.45 else 1.0);
        }
    }

    pub const LadderWindow = struct { first: usize, last: usize };

    /// The `LADDER_WINDOW` rows around `center`, clamped to `[0, n)`.
    pub fn ladderWindow(center: usize, n: usize) LadderWindow {
        if (n <= LADDER_WINDOW) return .{ .first = 0, .last = n };
        const half = LADDER_WINDOW / 2;
        const first = @min(center -| half, n - LADDER_WINDOW);
        return .{ .first = first, .last = first + LADDER_WINDOW };
    }

    fn lightsOutLadderRow(self: *VelvetUi, idx: usize, label: []const u8, lens: []const u8, whole: bool, active: bool, focused: bool, k: f32) void {
        const pad: u16 = @intFromFloat(SET_INSP_OUTSET);
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("settings.option.lights_out.{d}", .{idx}),
                .role = .list_item,
                .label = label,
                .value = if (active) "Selected" else "",
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(LIGHTS_OUT_ROW_H) },
                .padding = .{ .left = pad, .right = pad },
                .childGap = 14,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .custom = .{ .customData = if (focused) self.lamp(10, 14, 0.065, 1.0) else null },
        });
        if (active) {
            rect(8, 8, self.dyeLine(k), 4);
        } else {
            open(.{
                .layout = .{ .sizing = fixed(8, 8) },
                .cornerRadius = clay_wrap.cornerRadius(4),
                .border = .{ .color = theme.withAlpha(theme.COLOR_PEWTER, 140.0 * k), .width = clay_wrap.borderAll(1) },
            });
            close();
        }
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = 0,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        const lbl_col = if (focused) self.dyeInk(k) else if (active or whole) theme.fade(theme.COLOR_INK, k) else theme.fade(theme.COLOR_STONE, k);
        text(label, if (whole or focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, lbl_col, 28);
        const fit_l = self.fitText(lens, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.SIZE_OPTICAL, SET_INSP_W - 80.0);
        text(fit_l.s, theme.FONT_REGULAR, fit_l.size, if (focused) self.dyeMuted(k) else theme.fade(theme.COLOR_PEWTER, k), 24);
        close();
        close();
    }

    fn settingsOptionItem(
        self: *VelvetUi,
        row: core.SettingsRowId,
        idx: usize,
        label: []const u8,
        detail: []const u8,
        active: bool,
        focused: bool,
        swatch: ?clay.Clay_Color,
        row_h: f32,
    ) void {
        const pad: u16 = @intFromFloat(SET_INSP_OUTSET);
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("settings.option.{s}.{d}", .{ @tagName(row), idx }),
                .role = .list_item,
                .label = label,
                .value = if (active) "Selected" else "",
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(row_h) },
                .padding = .{ .left = pad, .right = pad },
                .childGap = 14,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .custom = .{ .customData = if (focused) self.lamp(10, 14, 0.065, 1.0) else null },
        });
        if (active) {
            rect(8, 8, self.dyeLine(1.0), 4);
        } else {
            open(.{
                .layout = .{ .sizing = fixed(8, 8) },
                .cornerRadius = clay_wrap.cornerRadius(4),
                .border = .{ .color = theme.withAlpha(theme.COLOR_PEWTER, 140), .width = clay_wrap.borderAll(1) },
            });
            close();
        }
        if (swatch) |sw| {
            open(.{
                .layout = .{ .sizing = fixed(14, 14) },
                .backgroundColor = sw,
                .cornerRadius = clay_wrap.cornerRadius(7),
                .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 70), .width = clay_wrap.borderAll(1) },
            });
            close();
        }
        const lbl_col = if (focused) self.dyeInk(1.0) else if (active) theme.COLOR_INK else theme.COLOR_STONE;
        text(label, if (active or focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, lbl_col, 28);
        if (detail.len > 0) {
            growX();
            const fit_d = self.fitText(detail, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.SIZE_OPTICAL, 420.0);
            text(fit_d.s, theme.FONT_REGULAR, fit_d.size, if (focused) self.dyeMuted(1.0) else if (active) theme.COLOR_BODY else theme.COLOR_PEWTER, 26);
        }
        close();
    }

    fn buildSettingsStage(self: *VelvetUi, app: *const core.AppState, focused_row: core.SettingsRowId, opts_focused: bool) void {
        switch (app.settings_tab) {
            .audio => self.buildAudioInspector(app, focused_row, opts_focused),
            .playback => self.buildPlaybackInspector(app, focused_row, opts_focused),
            .subtitles => self.buildSubtitleInspector(app, focused_row, opts_focused),
            .remote => self.buildRemoteInspector(app, focused_row),
            .system => self.buildSystemInspector(app, focused_row, opts_focused),
        }
    }

    fn subtitleStyleCaps(style: core.types.SubtitleStyle) []const u8 {
        return switch (style) {
            .minimal => "MINIMAL",
            .glass => "GLASS",
            .cinema => "CINEMA",
            .high_contrast => "HIGH CONTRAST",
        };
    }

    fn subtitleSizeCaps(size: core.types.SubtitleSize) []const u8 {
        return switch (size) {
            .small => "SMALL",
            .default => "DEFAULT",
            .large => "LARGE",
        };
    }

    fn subtitleInkColor(color: core.types.SubtitleColor, is_hc: bool) clay.Clay_Color {
        if (is_hc) {
            return switch (color) {
                .white => theme.rgba(248, 248, 246, 255),
                .ivory => theme.COLOR_INK,
                .gold => theme.rgba(248, 226, 148, 255),
            };
        }
        const c = color.rgb();
        return theme.rgba(@floatFromInt(c[0]), @floatFromInt(c[1]), @floatFromInt(c[2]), 255);
    }

    fn audioDelayLabel(self: *VelvetUi, ms: i16) []const u8 {
        return self.fmt("{s}{d} ms", .{ if (ms > 0) "+" else if (ms < 0) "-" else "", @abs(ms) });
    }

    fn frameDelayLabel(self: *VelvetUi, secs: u8) []const u8 {
        return if (secs == 0) "Off" else self.fmt("{d} s", .{secs});
    }

    fn buildAudioInspector(self: *VelvetUi, app: *const core.AppState, focused_row: core.SettingsRowId, opts_focused: bool) void {
        settingsInspectorOpen();
        switch (focused_row) {
            .audio_output => {
                const eff = app.effectiveAudioOutput();
                self.settingsInspectorHeader("SIGNAL PROFILE", "Audio Output", app.audio_output.description(), false);
                const opts = [_]core.types.AudioOutputSetting{ .auto, .optical_spdif, .hdmi_earc, .stereo_pcm };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .auto => self.fmt("Matched: {s}", .{eff.shortLabel()}),
                        .optical_spdif => "AC-3 5.1 · DTS · PCM",
                        .hdmi_earc => "TrueHD Atmos · DTS-HD · DD+",
                        .stereo_pcm => "Clean 2.0 PCM · AAC",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.audio_output == opt, opts_focused and app.settings_option_idx == oi, null, 50.0);
                    if (oi + 1 < opts.len) space(1, 4);
                }
                settingsInspectorFooter("Updates playback track ranking and syncs with your Velvet Brain immediately.");
            },
            .volume_leveling => {
                self.settingsInspectorHeader(
                    "DYNAMIC RANGE",
                    "Volume Leveling",
                    "Evens out loudness between quiet theatrical films and louder shows, boosts center dialogue on downmix, and softens sudden peaks.",
                    false,
                );
                const eff = app.effectiveAudioOutput();
                const path_label: []const u8 = if (!app.volume_leveling_enabled)
                    "Bitstream passthrough (when supported)"
                else if (eff == .hdmi_earc)
                    "Multichannel PCM · Passthrough fallback"
                else
                    "2.0 PCM · Dialogue downmix";
                self.settingsSpecRow("Status", if (app.volume_leveling_enabled) "On · Even loudness" else "Off · Original dynamics", app.volume_leveling_enabled, null);
                self.settingsSpecRow("Audio path", path_label, false, null);
                settingsInspectorFooter("Leave off to preserve untouched AC-3, DTS, and TrueHD passthrough for dedicated AV receivers.");
            },
            .audio_lang => {
                self.settingsInspectorHeader("TRACK SELECTION", "Preferred Audio", app.audio_lang.description(), false);
                const opts = [_]core.types.AudioLanguagePref{ .original, .device_default, .en, .ja, .es, .fr };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .original => "Native original track",
                        .device_default => "TV system language",
                        .en => "Prefer English dubs",
                        .ja => "Anime & Japanese cinema",
                        .es => "Prefer Spanish tracks",
                        .fr => "Prefer French tracks",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.audio_lang == opt, opts_focused and app.settings_option_idx == oi, null, 46.0);
                    if (oi + 1 < opts.len) space(1, 2);
                }
                settingsInspectorFooter("Language outranks codec during playback so a dub never replaces your preferred language.");
            },
            .audio_delay_ms => {
                self.settingsInspectorHeader("SOUND", "Audio Delay", "If you hear speech before lips move, choose a positive delay. If you hear it late, choose a negative delay.", false);
                const active = app.settingsActiveOptionIndex(focused_row);
                const win = ladderWindow(if (opts_focused) app.settings_option_idx else active, focused_row.optionCount());
                for (win.first..win.last) |i| {
                    const ms = core.types.audioDelayAt(i);
                    self.settingsOptionItem(focused_row, i, self.audioDelayLabel(ms), if (ms == 0) "No adjustment" else "", active == i, opts_focused and app.settings_option_idx == i, null, 48);
                }
                settingsInspectorFooter("Press Right, then Up or Down to adjust by 25 ms on this TV.");
            },
            else => {
                self.settingsInspectorHeader("LIVE AUDITION", "Navigation Sound", app.nav_sound.description(), false);
                for (core.NavSound.LADDER_ORDER, 0..) |p, oi| {
                    self.settingsOptionItem(focused_row, oi, p.label(), p.shortDetail(), app.nav_sound == p, opts_focused and app.settings_option_idx == oi, null, 44.0);
                    if (oi + 1 < core.NavSound.LADDER_ORDER.len) space(1, 2);
                }
                settingsInspectorFooter("Press Right, then Up or Down to audition cues, or OK to step forward.");
            },
        }
        close();
    }

    fn buildPlaybackInspector(self: *VelvetUi, app: *const core.AppState, focused_row: core.SettingsRowId, opts_focused: bool) void {
        settingsInspectorOpen();
        switch (focused_row) {
            .seek_step => {
                self.settingsInspectorHeader(
                    "PLAYBACK SCRUB",
                    "Seek Step",
                    "Sets the first tap and hold-to-scrub interval. Rapid taps climb larger jumps before committing.",
                    false,
                );
                const opts = [_]core.types.SeekStep{ .s10, .s15, .s30 };
                for (opts, 0..) |opt, oi| {
                    self.settingsOptionItem(
                        focused_row,
                        oi,
                        self.fmt("±{s}", .{opt.label()}),
                        opt.ladderSummary(),
                        app.seek_step == opt,
                        opts_focused and app.settings_option_idx == oi,
                        null,
                        50.0,
                    );
                    if (oi + 1 < opts.len) space(1, 4);
                }
                settingsInspectorFooter("Hold Left or Right to scrub steadily, or tap quickly to jump minutes; opposite taps step back down.");
            },
            .auto_play_next => {
                self.settingsInspectorHeader(
                    "EPISODE FLOW",
                    "Auto-Play Next Episode",
                    "Starts an 8-second countdown when end credits begin on chaptered episodes, near the finish otherwise, or after an episode ends.",
                    false,
                );
                self.settingsSpecRow("During end credits", if (app.auto_play_next_enabled) "8 seconds · Auto-play" else "Off · Manual card only", app.auto_play_next_enabled, null);
                self.settingsSpecRow("Post-episode slate", if (app.auto_play_next_enabled) "8 seconds · Auto-play" else "Off · Manual choice", app.auto_play_next_enabled, null);
                settingsInspectorFooter("Press Back to cancel and dismiss, or any directional key to cancel.");
            },
            .skip_segments => {
                self.settingsInspectorHeader(
                    "EPISODE FLOW",
                    "Skip Intros & Recaps",
                    "Offers a Skip button during intros and recaps, or skips them for you with a 5-second undo.",
                    false,
                );
                const opts = [_]core.types.SkipSegmentsMode{ .ask, .auto_intros, .auto_all, .off };
                for (opts, 0..) |opt, oi| {
                    self.settingsOptionItem(
                        focused_row,
                        oi,
                        opt.label(),
                        opt.shortCaption(),
                        app.skip_segments_mode == opt,
                        opts_focused and app.settings_option_idx == oi,
                        null,
                        48.0,
                    );
                    if (oi + 1 < opts.len) space(1, 4);
                }
                settingsInspectorFooter("Auto-skip runs only when chapters are marked in the file. Other timings always ask first.");
            },
            .chapters => {
                self.settingsInspectorHeader(
                    "EPISODE FLOW",
                    "Chapters",
                    "Turning Chapters on adds chapter markers to the scrub bar, snaps seeking to chapter starts, and opens a Chapters list during playback.",
                    false,
                );
                self.settingsSpecRow("Scrub markers & snapping", if (app.chapters_enabled) "On" else "Off", app.chapters_enabled, null);
                self.settingsSpecRow("Chapters list", if (app.chapters_enabled) "In playback controls" else "Hidden", app.chapters_enabled, null);
                self.settingsSpecRow("Intro & recap skipping", "Works independently", false, null);
                settingsInspectorFooter("Only files with marked chapters show them. Skip intros & recaps and Up Next keep working either way.");
            },
            .wrestling_section => {
                self.settingsInspectorHeader(
                    "LIBRARY",
                    "Wrestling",
                    "Adds a Wrestling section after Anime: this week's shows, promotions and premium live events, matched by air date.",
                    false,
                );
                self.settingsSpecRow("Section", if (app.wrestling_enabled) "In the menu" else "Hidden", app.wrestling_enabled, null);
                self.settingsSpecRow("Spoilers", "No results, stills or Up Next", false, null);
                self.settingsSpecRow("Every screen", "Shared by the household", false, null);
                settingsInspectorFooter("Turning it off hides wrestling everywhere and keeps your progress.");
            },
            .instant_trailer => {
                self.settingsInspectorHeader(
                    "BROWSE STAGE",
                    "Instant Trailer Previews",
                    "When enabled, resting on a poster for 1.8 seconds begins a muted full-bleed trailer preview behind the wall.",
                    false,
                );
                self.settingsSpecRow("Auto-dwell preview", if (app.instant_trailer_enabled) "Enabled (1.8s)" else "Off", app.instant_trailer_enabled, null);
                self.settingsSpecRow("On-demand trailers", "Always available from Details", false, null);
                settingsInspectorFooter("Keeping this off preserves instant poster browsing on older streaming sticks.");
            },
            .trailer_sound => {
                self.settingsInspectorHeader(
                    "DETAIL STAGE",
                    "Trailer Sound",
                    "Starts the theater trailer on Details with sound on when you hold OK on a title.",
                    false,
                );
                self.settingsSpecRow("Detail trailers", if (app.trailer_sound_enabled) "Sound on" else "Muted", app.trailer_sound_enabled, null);
                self.settingsSpecRow("Browse previews", "Always muted", false, null);
                self.settingsSpecRow("In-sheet control", "Mute or unmute anytime", false, null);
                settingsInspectorFooter(
                    if (app.trailer_sound_enabled)
                        "Turn off to start Detail trailers muted by default."
                    else
                        "Turn on to start Detail trailers with sound on automatically.",
                );
            },
            .frame_rate_delay_secs => {
                self.settingsInspectorHeader("DISPLAY REFRESH", "Pause After Switch", "Give your TV or projector time to show the picture when Match frame rate changes the refresh rate.", false);
                for (core.types.frame_rate_delays, 0..) |secs, i| {
                    self.settingsOptionItem(focused_row, i, self.frameDelayLabel(secs), "", app.frame_rate_delay_secs == secs, opts_focused and app.settings_option_idx == i, null, 48);
                }
                settingsInspectorFooter("Press Play to resume early.");
            },
            .match_frame_rate => {
                self.settingsInspectorHeader(
                    "DISPLAY REFRESH",
                    "Match Frame Rate",
                    "Uses a matching refresh rate during playback when your TV supports it.",
                    false,
                );
                settingsInspectorFooter("The picture may briefly go dark while your TV switches refresh rate.");
            },
            .reduced_motion => {
                self.settingsInspectorHeader(
                    "ACCESSIBILITY",
                    "Reduced Motion",
                    "Replaces focus springs, drawer slides, and caption safe-area lifts with crisp instant snaps and brief fades.",
                    false,
                );
                self.settingsSpecRow("Focus & drawer", if (app.reduced_motion) "Instant snap" else "Spring physics", app.reduced_motion, null);
                self.settingsSpecRow("Subtitle lift", if (app.reduced_motion) "Instant" else "Smooth safe-area lift", app.reduced_motion, null);
                settingsInspectorFooter("Persists across restarts for both the TV interface and on-screen subtitles.");
            },
            .lights_out => {
                self.settingsInspectorHeader(
                    "TONIGHT",
                    "Lights Out",
                    "When your evening ends. The Ends Before list keeps films that finish ten minutes before it.",
                    false,
                );
                self.buildLightsOutLadder(app, opts_focused);
                settingsInspectorFooter("Shared with your household through your Velvet Brain. Off hides Ends Before from Tonight.");
            },
            else => {},
        }
        close();
    }

    fn buildSubtitleInspector(self: *VelvetUi, app: *const core.AppState, focused_row: core.SettingsRowId, opts_focused: bool) void {
        settingsInspectorOpen();

        // Exact 16:9 Calibrated Cinema Preview Frame (720 x 405), borderless elegance with quiet 1px hairline
        const frame_w: f32 = SET_INSP_W; // 720
        const frame_h: f32 = 405.0; // exact 16:9
        const pos_pad_bottom: u16 = switch (app.subtitle_position) {
            .low => 16,
            .default => 42,
            .raised => 84,
        };
        // Faithful half-scale caption depiction respecting Velvet's strict 20px floor
        const preview_text_px: u16 = switch (app.subtitle_size) {
            .small => 20,
            .default => 23,
            .large => 27,
        };
        const preview_sfx_px: u16 = switch (app.subtitle_size) {
            .small => 20,
            .default => 21,
            .large => 24,
        };
        const preview_line_h: u16 = preview_text_px + 7;

        // Prefer real catalog backdrop (Continue Watching first, then Trending); nocturnal slate fallback (never brown/orange)
        var preview_art: []const u8 = "";
        var preview_seed: u32 = 4242;
        if (app.home) |*h| {
            for (h.rails) |*r| {
                if (r.items.len > 0) {
                    const art = r.items[0].backdrop_path orelse r.items[0].landscape_path orelse "";
                    if (art.len > 0 or preview_art.len == 0) {
                        preview_art = art;
                        preview_seed = core.state.hashSeed(r.items[0].id);
                        if (art.len > 0) break;
                    }
                }
            }
        }

        settingsInspectorInsetOpen();
        open(.{
            .layout = .{
                .sizing = fixed(frame_w, frame_h),
                .padding = .{ .left = 20, .right = 20, .top = 16, .bottom = pos_pad_bottom },
                .childGap = 0,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_BOTTOM },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(16, 17, 19, 255),
            .cornerRadius = clay_wrap.cornerRadius(10),
            .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 30), .width = clay_wrap.borderAll(1) },
            .clip = .{ .horizontal = true, .vertical = true },
            .custom = .{ .customData = self.allocCustom(.{ .kind = .media_card, .payload = .{ .media_card = .{
                .art_key = preview_art,
                .fallback_title = "",
                .fallback_title_size = 0,
                .seed = preview_seed,
                .is_landscape = true,
                .scale = 1.0,
                .luminance = 0.82,
                .halo = 0.0,
                .focus_rgb = core.Rgb.fromU8(.{ 122, 125, 130 }),
                .ambient_rgb = core.Rgb.fromU8(.{ 18, 19, 21 }),
                .corner_radius = 10.0,
                .reduced_motion = true,
                .bottom_scrim = switch (app.subtitle_style) {
                    .cinema => 0.56,
                    .glass, .high_contrast => 0.26,
                    .minimal => 0.0,
                },
                .progress = -1.0,
                .hairline = false,
                .anchor = .center,
            } } }) },
        });

        // Live Caption Preview — routed through `caption_sample` so Minimal (hairline + drop shadow),
        // Cinema (soft halo + bottom scrim), Glass (translucent plate), and High Contrast (bold solid plate)
        // match real Android playback 1:1.
        const has_plate = app.subtitle_style == .glass or app.subtitle_style == .high_contrast;
        const is_hc = app.subtitle_style == .high_contrast;
        // Uncolored text takes the chosen Text color in both Velvet and As authored modes,
        // matching Android (authored span colors only override where the stream sets them).
        const ink_col = subtitleInkColor(app.subtitle_color, is_hc);
        const spk_col = if (app.subtitle_color == .gold) theme.rgba(255, 242, 194, 255) else theme.COLOR_CAPTION_SPEAKER;
        const sfx_col = if (app.subtitle_color == .gold) theme.rgba(216, 198, 142, 255) else theme.COLOR_STONE;
        const semantic_on = app.stream_styling == .velvet and app.speaker_sfx_styling and !is_hc;
        const row1_h: f32 = @floatFromInt(preview_sfx_px + (if (is_hc) @as(u16, 8) else @as(u16, 6)));
        const row2_h: f32 = @floatFromInt(preview_line_h + (if (is_hc) @as(u16, 2) else @as(u16, 0)));

        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = if (has_plate) 10 else 4,
            .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER },
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });

        // Row 1 (short SFX row — hugs tight in Glass / High Contrast, zero dead shoulders)
        self.customBox(frame_w - 40.0, row1_h, .{ .kind = .caption_sample, .payload = .{ .caption_sample = .{
            .style = app.subtitle_style,
            .opacity = app.subtitle_opacity,
            .text = "[distant rain]",
            .font_size = preview_sfx_px,
            .ink_color = theme.norm(if (semantic_on) sfx_col else ink_col),
            .draw_tile = false,
            .alpha = 1.0,
        } } });

        // Row 2 (wider dialogue row)
        self.customBox(frame_w - 40.0, row2_h, .{ .kind = .caption_sample, .payload = .{ .caption_sample = .{
            .style = app.subtitle_style,
            .opacity = app.subtitle_opacity,
            .speaker = if (semantic_on) "MARA:" else "",
            .text = if (semantic_on) "Leave the lamp burning tonight." else "MARA: Leave the lamp burning tonight.",
            .font_size = preview_text_px,
            .speaker_font_size = preview_sfx_px,
            .ink_color = theme.norm(ink_col),
            .speaker_color = theme.norm(spk_col),
            .draw_tile = false,
            .alpha = 1.0,
        } } });
        close(); // caption stack
        close(); // 16:9 cinema frame

        // Single clean meta strip beneath the 16:9 frame (honest half-scale + single Champagne kicker)
        space(1, 12);
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(26) },
            .childGap = 12,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        const frame_meta = if (app.subtitle_default == .off)
            "Off by default · Half scale"
        else
            self.fmt("{s} · {s} · Half scale", .{ app.subtitle_default.label(), app.subtitle_lang.label() });
        text(frame_meta, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_STONE, 26);
        growX();
        const style_tag = self.fmt("{s}  ·  {s}", .{ subtitleStyleCaps(app.subtitle_style), subtitleSizeCaps(app.subtitle_size) });
        microCaps(style_tag, self.dyeMuted(1.0));
        close();

        space(1, 10);
        open(.{
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } },
            .backgroundColor = theme.rgba(242, 239, 234, 24),
        });
        close();
        space(1, 12);

        const desc: []const u8 = switch (focused_row) {
            .sub_default => app.subtitle_default.description(),
            .sub_lang => "Preferred subtitle language auto-selected when a title begins.",
            .sub_translate_foreign => translateForeignDescription(app.sub_translate_foreign),
            .sub_style => app.subtitle_style.description(),
            .sub_opacity => app.subtitle_opacity.description(),
            .sub_color => app.subtitle_color.description(),
            .sub_size => "10-foot caption scale calibrated for living-room viewing.",
            .sub_position => app.subtitle_position.description(),
            .sub_stream_styling => if (app.stream_styling == .velvet)
                "Strips neon closed-caption paint and opaque boxes into Velvet styling on text tracks."
            else
                "Preserves embedded stream colors, styling spans, and authored bitmap tints.",
            .sub_speaker_sfx => if (app.speaker_sfx_styling)
                "Highlights speaker labels in warm sand and gently softens [SFX] cues."
            else
                "Renders dialogue, speaker labels, and sound cues in one uniform text color.",
            else => app.subtitle_style.description(),
        };
        textWrap(desc, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 30);
        close(); // end inset block wrapping cinema frame + meta + desc
        space(1, 12);

        // Open interactive option ladder for the focused subtitle choice row
        switch (focused_row) {
            .sub_default => {
                const opts = [_]core.types.SubtitleDefaultMode{ .on, .forced_only, .off };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .on => "Auto-select preferred track",
                        .forced_only => "Foreign dialogue & signs",
                        .off => "Toggle from playback bar",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.subtitle_default == opt, opts_focused and app.settings_option_idx == oi, null, 42.0);
                }
            },
            .sub_lang => {
                const opts = [_]core.types.SubtitleLanguagePref{ .device_default, .en, .ja, .es, .fr };
                for (opts, 0..) |opt, oi| {
                    self.settingsOptionItem(focused_row, oi, opt.label(), "", app.subtitle_lang == opt, opts_focused and app.settings_option_idx == oi, null, 38.0);
                }
            },
            .sub_translate_foreign => {
                const opts = [_]bool{ true, false };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = if (opt) "Translations for foreign lines & signs" else "Only your chosen track";
                    self.settingsOptionItem(focused_row, oi, translateForeignLabel(opt), detail, app.sub_translate_foreign == opt, opts_focused and app.settings_option_idx == oi, null, 44.0);
                }
            },
            .sub_style => {
                const opts = [_]core.types.SubtitleStyle{ .minimal, .glass, .cinema, .high_contrast };
                for (opts, 0..) |opt, oi| {
                    self.settingsOptionItem(focused_row, oi, opt.label(), opt.shortCaption(), app.subtitle_style == opt, opts_focused and app.settings_option_idx == oi, null, 40.0);
                }
            },
            .sub_opacity => {
                const opts = [_]core.types.SubtitleOpacity{ .subtle, .default, .solid };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .subtle => "Lighter tint",
                        .default => "Balanced HDR contrast",
                        .solid => "Deeper backdrop",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.subtitle_opacity == opt, opts_focused and app.settings_option_idx == oi, null, 42.0);
                }
            },
            .sub_color => {
                const opts = [_]core.types.SubtitleColor{ .white, .ivory, .gold };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .white => "Neutral bright white",
                        .ivory => "Warm paper ivory",
                        .gold => "35mm theatrical gold",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.subtitle_color == opt, opts_focused and app.settings_option_idx == oi, subtitleColorSwatch(opt), 42.0);
                }
            },
            .sub_size => {
                const opts = [_]core.types.SubtitleSize{ .small, .default, .large };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .small => "Compact",
                        .default => "Living-room standard",
                        .large => "High legibility",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.subtitle_size == opt, opts_focused and app.settings_option_idx == oi, null, 42.0);
                }
            },
            .sub_position => {
                const opts = [_]core.types.SubtitlePosition{ .low, .default, .raised };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .low => "Near bottom edge",
                        .default => "Standard lower-third",
                        .raised => "Clears credits & soundbars",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.subtitle_position == opt, opts_focused and app.settings_option_idx == oi, null, 42.0);
                }
            },
            .sub_stream_styling => {
                const opts = [_]core.types.StreamStyling{ .velvet, .as_authored };
                for (opts, 0..) |opt, oi| {
                    const detail: []const u8 = switch (opt) {
                        .velvet => "Clean Velvet typography",
                        .as_authored => "Keep stream paint",
                    };
                    self.settingsOptionItem(focused_row, oi, opt.label(), detail, app.stream_styling == opt, opts_focused and app.settings_option_idx == oi, null, 44.0);
                }
            },
            else => {},
        }

        settingsInspectorFooter("Applies to selectable text tracks. Image tracks (PGS, VobSub) and burned-in video subtitles keep their native style.");
        close();
    }

    // Clay text leaves have anonymous IDs. The observed frame supplies a tight wrapper
    // so a capture can mask the rendered glyphs without obscuring adjacent controls.
    inline fn privateText(self: *VelvetUi, id: []const u8, comptime label: []const u8, privacy: semantics.Privacy, s: []const u8, font: u16, size: u16, color: clay.Clay_Color, line_h: u16) void {
        if (self.observing() and privacy != .public) {
            open(.{
                .id = self.semanticId(.{ .id = id, .role = .text, .label = label, .privacy = privacy }),
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() } },
                .clip = .{ .horizontal = true, .vertical = true },
            });
            defer close();
            text(s, font, size, color, line_h);
            return;
        }
        text(s, font, size, color, line_h);
    }

    fn buildRemoteInspector(self: *VelvetUi, app: *const core.AppState, focused_row: core.SettingsRowId) void {
        settingsInspectorOpen();
        const brain_name = settingsBrainName(app);
        if (focused_row == .phone_pairing) {
            self.settingsInspectorHeader(
                "COMPANION REMOTE",
                "Phone Remote",
                "Use your phone as a living-room remote — browse, type searches fast, scrub playback, and cast titles straight to this TV.",
                false,
            );
            var qr_buf: [256]u8 = undefined;
            const qr_url = app.pairingQrUrl(&qr_buf);
            settingsInspectorInsetOpen();
            if (app.pairing.info) |*p| {
                // Inline pairing pedestal: real QR + 6-digit Newsreader pair code + LAN/Tailscale URL
                open(.{ .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                    .childGap = 28,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                if (qr_url.len > 0) {
                    open(.{
                        .id = if (self.observing()) self.semanticId(.{
                            .id = "settings.pairing.qr",
                            .role = .text,
                            .label = "Pairing QR code",
                            .privacy = .secret,
                        }) else .{},
                        .layout = .{
                            .sizing = fixed(204, 204),
                            .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                        },
                        .backgroundColor = theme.COLOR_INK,
                        .cornerRadius = clay_wrap.cornerRadius(14),
                    });
                    self.customBox(194, 194, .{ .kind = .qr_code, .payload = .{ .qr_code = .{
                        .data = self.dupeStr(qr_url),
                        .alpha = 1.0,
                    } } });
                    close();
                }
                open(.{ .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
                    .childGap = 8,
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                } });
                microCaps("PAIR CODE", self.dyeMuted(1.0));
                if (p.pair_code.len == 6) {
                    self.privateText(
                        "settings.pairing.code",
                        "Pairing code",
                        .secret,
                        self.fmt("{s} {s}", .{ p.pair_code[0..3], p.pair_code[3..6] }),
                        theme.tracked(theme.FONT_MONO, 48, 0.06),
                        48,
                        theme.COLOR_INK,
                        60,
                    );
                } else if (p.pair_code.len > 0) {
                    self.privateText("settings.pairing.code", "Pairing code", .secret, p.pair_code, theme.tracked(theme.FONT_MONO, 48, 0.06), 48, theme.COLOR_INK, 60);
                }
                const url_line = self.fitText(p.remote_url, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.SIZE_OPTICAL, 460.0);
                self.privateText("settings.pairing.url", "Pairing URL", .secret, url_line.s, theme.FONT_REGULAR, url_line.size, theme.COLOR_STONE, 26);
                const tail = if (p.tailscale_url != null) "LAN  ·  Tailscale" else "LAN ready";
                text(self.fmt("{s}  ·  {s}", .{ brain_name, tail }), theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_PEWTER, 26);
                close();
                close();
            } else {
                const url = if (app.runtime.brainUrl().len > 0)
                    self.fmt("{s}/remote", .{app.runtime.brainUrl()})
                else
                    "Press OK to generate a QR code and 6-digit pair code.";
                const url_line = self.fitText(url, theme.FONT_REGULAR, theme.SIZE_BODY, theme.SIZE_OPTICAL, SET_INSP_W);
                self.privateText("settings.pairing.url", "Pairing URL", if (app.runtime.brainUrl().len > 0) .secret else .public, url_line.s, theme.FONT_REGULAR, url_line.size, theme.COLOR_INK, 30);
                space(1, 8);
                text(self.fmt("{s}  ·  {s}", .{ brain_name, settingsBrainStatusLabel(app) }), theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.COLOR_STONE, 26);
            }
            close();
            settingsInspectorFooter("No app install needed · Works on iPhone & Android · Press OK for full-screen pairing.");
        } else {
            const live = app.runtime.brain_status_known and app.runtime.brain_reachable and app.runtime.brain_socket_open;
            const manual = app.runtime.brain_source.isManual();
            const desc: []const u8 = switch (focused_row) {
                .brain_address => if (manual)
                    "This TV uses an address you set by hand. Press OK to change it or return to automatic discovery."
                else
                    "This TV finds your Velvet Brain on the local network. Press OK to enter an address by hand.",
                .reconnect_brain => "Reconnects this TV to your Velvet Brain, refreshing its catalog link, remote connection, and device profile.",
                else => "Clears cached library snapshots and pulls fresh recommendations and discovery categories from your Brain.",
            };
            self.settingsInspectorHeader(if (live) "CONNECTED" else "BRAIN LINK", brain_name, desc, false);

            self.settingsSpecRow("Brain address", if (app.runtime.brainUrl().len > 0) app.runtime.brainUrl() else "Default local Brain", false, null);
            self.settingsSpecRow("Found by", if (manual) "Set by hand" else if (app.runtime.brain_source == .discovered) "Automatic · local network" else "Automatic", false, null);
            const http_dot = if (!app.runtime.brain_status_known) theme.COLOR_WARN else if (app.runtime.brain_reachable) theme.COLOR_ONLINE else theme.COLOR_ERROR;
            self.settingsSpecRow(
                "Library catalog",
                if (!app.runtime.brain_status_known) "Connecting…" else if (app.runtime.brain_reachable) "Reachable" else "Unreachable",
                false,
                http_dot,
            );
            const sock_dot = if (!app.runtime.brain_status_known) theme.COLOR_WARN else if (app.runtime.brain_socket_open) theme.COLOR_ONLINE else theme.COLOR_PEWTER;
            self.settingsSpecRow(
                "Phone Remote link",
                if (!app.runtime.brain_status_known) "Connecting…" else if (app.runtime.brain_socket_open) "Live" else "Disconnected",
                false,
                sock_dot,
            );
            if (app.runtime.brainError().len > 0) {
                space(1, 12);
                settingsInspectorInsetOpen();
                const err_fit = self.fitText(app.runtime.brainError(), theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.SIZE_OPTICAL, SET_INSP_W);
                text(err_fit.s, theme.FONT_REGULAR, err_fit.size, theme.COLOR_ERROR, 26);
                close();
            }
            settingsInspectorFooter("Set the address by hand from Brain address, or with velvet-brain tv sideload on the host.");
        }
        close();
    }

    fn buildSystemInspector(self: *VelvetUi, app: *const core.AppState, focused_row: core.SettingsRowId, opts_focused: bool) void {
        settingsInspectorOpen();
        if (focused_row == .default_felt) {
            self.settingsInspectorHeader(
                "SWATCH BOOK",
                "Default Felt",
                "Sets the upholstery dye for Velvet's logo, chrome, drawer, Settings, and neutral titles.",
                false,
            );
            const dyes = [_]core.dye.DyeId{ .oxblood, .bottle, .ochre, .rust, .teal };
            for (dyes, 0..) |d, oi| {
                self.settingsOptionItem(
                    focused_row,
                    oi,
                    d.label(),
                    d.shortDetail(),
                    app.default_felt_dye == d,
                    opts_focused and app.settings_option_idx == oi,
                    feltDyeSwatch(d),
                    52.0,
                );
                if (oi + 1 < dyes.len) space(1, 4);
            }
            settingsInspectorFooter("Press Right, then Up or Down to preview swatches live across the room, or OK to cycle.");
            close();
            return;
        }
        if (focused_row == .adaptive_color) {
            self.settingsInspectorHeader(
                "SWATCH BOOK",
                "Adaptive Color",
                "Shifts title pages, poster halos, and playback controls toward the focused film's closest curated upholstery dye.",
                false,
            );
            self.settingsSpecRow(
                "Title & playback accent",
                if (app.adaptive_color) "Matches focused film" else app.default_felt_dye.label(),
                !app.adaptive_color,
                if (app.adaptive_color) null else feltDyeSwatch(app.default_felt_dye),
            );
            self.settingsSpecRow(
                "Ambient room floor",
                if (app.adaptive_color) "Subtle 8% film tint" else "Steady default felt",
                false,
                null,
            );
            self.settingsSpecRow("Resting chrome", app.default_felt_dye.label(), false, feltDyeSwatch(app.default_felt_dye));
            settingsInspectorFooter(
                if (app.adaptive_color)
                    "Turn off to lock every screen, poster halo, and playback bar to your chosen Default Felt color."
                else
                    "Turn on to shift title pages, poster halos, and playback bars toward each film's palette.",
            );
            close();
            return;
        }
        if (focused_row == .poster_size) {
            self.settingsInspectorHeader(
                "APPEARANCE",
                "Poster Size",
                "Adjust how many posters fit across browse and connection walls. Smaller sizes show more titles at once.",
                false,
            );
            for (core.types.PosterSize.ALL, 0..) |sz, oi| {
                self.settingsOptionItem(
                    focused_row,
                    oi,
                    sz.label(),
                    sz.shortDetail(),
                    app.poster_size == sz,
                    opts_focused and app.settings_option_idx == oi,
                    null,
                    56.0,
                );
                if (oi + 1 < core.types.PosterSize.ALL.len) space(1, 6);
            }
            settingsInspectorFooter("Applies to browse walls and connection walls on this TV.");
            close();
            return;
        }
        if (focused_row == .owned_only) {
            self.settingsInspectorHeader("LIBRARY", "Owned Only", "Show only episodes in your library when browsing seasons and episodes.", false);
            self.settingsSpecRow("Episodes", if (app.owned_only) "In your library" else "All episodes", app.owned_only, null);
            settingsInspectorFooter("Applies to shows and anime on this TV.");
            close();
            return;
        }
        if (focused_row == .hide_watched) {
            self.settingsInspectorHeader(
                "LIBRARY",
                "Hide Watched",
                "Takes films you've finished and shows you're caught up on off the browse walls. A quiet check marks them everywhere else.",
                false,
            );
            self.settingsSpecRow("Browse walls", if (app.hide_watched) "Unwatched only" else "Everything", app.hide_watched, null);
            self.settingsSpecRow("Watched titles", "Marked with a check", false, null);
            self.settingsSpecRow("History & Saved", "Always complete", false, null);
            settingsInspectorFooter("A show comes back the moment a new episode airs.");
            close();
            return;
        }
        if (focused_row == .blur_unwatched) {
            self.settingsInspectorHeader(
                "LIBRARY",
                "Blur Unwatched Episodes",
                "Softly blurs episode thumbnails until you finish watching them so key frames don't spoil plot turns.",
                false,
            );
            self.settingsSpecRow("Episode lists & tray", if (app.blur_unwatched_episodes) "Unwatched blurred" else "Sharp thumbnails", app.blur_unwatched_episodes, null);
            self.settingsSpecRow("Up Next card", if (app.blur_unwatched_episodes) "Blurred until watched" else "Sharp thumbnail", app.blur_unwatched_episodes, null);
            self.settingsSpecRow("Watched episodes", "Always sharp", false, null);
            settingsInspectorFooter("Synced to your profile across TV and Phone Remote.");
            close();
            return;
        }
        if (focused_row == .wrestling_section) {
            self.settingsInspectorHeader(
                "LIBRARY",
                "Wrestling",
                "Adds a Wrestling section after Anime: this week's shows, promotions and premium live events, matched by air date.",
                false,
            );
            self.settingsSpecRow("Section", if (app.wrestling_enabled) "In the menu" else "Hidden", app.wrestling_enabled, null);
            self.settingsSpecRow("Spoilers", "No results, stills or Up Next", false, null);
            self.settingsSpecRow("Every screen", "Shared by the household", false, null);
            settingsInspectorFooter("Turning it off hides wrestling everywhere and keeps your progress.");
            close();
            return;
        }

        if (focused_row == .service_status) {
            self.settingsInspectorHeader("SYSTEM", "Service status", app.service_status.summary, false);
            for (app.service_status.visible()) |service| {
                var buf: [64]u8 = undefined;
                self.settingsSpecRow(service.name, self.fmt("{s}", .{service.detail(&buf)}), false, null);
            }
            settingsInspectorFooter(app.service_status.footer());
            close();
            return;
        }
        const armed = focused_row == .reset_settings and app.settings_reset_armed;
        const kicker: []const u8 = switch (focused_row) {
            .device_codecs => "HARDWARE PROFILE",
            .about_velvet => "ABOUT VELVET",
            .clear_cache => "MAINTENANCE",
            .reset_settings => if (armed) "CONFIRM RESET" else "MAINTENANCE",
            else => "SYSTEM",
        };
        const title: []const u8 = switch (focused_row) {
            .device_codecs => app.runtime.deviceName(),
            .about_velvet => "Velvet",
            .clear_cache => "Clear Local Cache",
            .reset_settings => "Reset Settings",
            else => app.runtime.deviceName(),
        };
        const guidance: []const u8 = switch (focused_row) {
            .device_codecs => "Capabilities detected for this TV and shared with your Velvet Brain so streams are ranked for native playback.",
            .about_velvet => "Private living-room cinema client paired with your Velvet Brain for direct, zero-transcode playback.",
            .clear_cache => "Clears cached posters, library snapshots, and saved interface data on this TV. Your watch history stays on your Velvet Brain.",
            .reset_settings => if (armed)
                "Press OK once more to restore audio, playback, navigation sound, and subtitle preferences to Velvet defaults."
            else
                "Restores all local TV preferences to defaults without disconnecting from your Velvet Brain.",
            else => "",
        };
        self.settingsInspectorHeader(kicker, title, guidance, armed);

        self.settingsSpecRow("Model", app.runtime.deviceModel(), false, null);
        self.settingsSpecRow("Video & codecs", self.fmt("{s} · {s}", .{ app.runtime.maxResolution(), app.runtime.codecs() }), false, null);
        self.settingsSpecRow("Audio & bitrate", self.fmt("{s} · {d} Mbps cap", .{ app.effectiveAudioOutput().label(), app.runtime.max_bitrate_mbps }), false, null);
        if (app.runtime.deviceId().len > 0) {
            self.settingsSpecRow("Device ID", app.runtime.deviceId(), false, null);
        }
        self.settingsSpecRow("Version", self.fmt("Velvet {s}", .{app.runtime.appVersion()}), false, null);
        if (app.brain_update.current().len > 0) {
            self.settingsSpecRow("Velvet Brain", self.fmt("v{s}", .{app.brain_update.current()}), false, null);
        }
        if (focused_row == .about_velvet) {
            if (app.brain_update.notice()) |latest| self.brainUpdatePlate(latest);
        }

        const foot: []const u8 = if (focused_row == .clear_cache or focused_row == .reset_settings)
            "Local to this TV only · Watch history and Brain settings remain untouched."
        else
            "Synced with your Velvet Brain over LAN & Tailscale.";
        settingsInspectorFooter(foot);
        close();
    }

    // =========================================================================
    // PROFILE AND RELEASE RADAR CHOICES
    // =========================================================================
    fn buildHouseholdMenu(self: *VelvetUi, app: *const core.AppState) void {
        const h = &app.household;
        if (h.menu == .pin) return self.buildPinModal(app);
        const rows = h.windowEnd() - h.windowStart();
        // Keep room for qualifications at the end of a longer Radar summary.
        const summary = h.subtitle();
        const lines = std.math.clamp(@ceil(self.measure(summary, theme.FONT_REGULAR, theme.SIZE_BODY) / 680.0), 2.0, 6.0);
        const height: f32 = 186.0 + lines * 30.0 + 74.0 * @as(f32, @floatFromInt(rows));
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "household.menu",
                .role = .dialog,
                .label = h.title(),
                .value = summary,
                .modal = true,
            }) else .{},
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = theme.rgba(10, 9, 8, 205),
            .floating = rootFloat(0, 0, 85),
        });
        open(.{
            .layout = .{
                .sizing = fixed(840, height),
                .padding = .{ .left = 40, .right = 40, .top = 34, .bottom = 30 },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(24, 19, 16, 252),
            .cornerRadius = clay_wrap.cornerRadius(20),
            .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 36), .width = clay_wrap.borderAll(1) },
        });
        text(h.title(), theme.FONT_SERIF, theme.SIZE_SEASON, theme.COLOR_INK, 50);
        space(1, 8);
        open(.{ .layout = .{ .sizing = fixed(760, lines * 30.0) }, .clip = .{ .vertical = true } });
        textWrap(self.clampLines(summary, theme.FONT_REGULAR, theme.SIZE_BODY, 760, @intFromFloat(lines)), theme.FONT_REGULAR, theme.SIZE_BODY, if (h.failed) theme.COLOR_ERROR else theme.COLOR_STONE, 30);
        close();
        space(1, 16);
        for (h.windowStart()..h.windowEnd()) |i| {
            const row = h.row(i);
            const focused = i == h.index;
            const font = if (focused) theme.FONT_BOLD else theme.FONT_REGULAR;
            const fit = self.fitText(row.label, font, theme.SIZE_BUTTON, theme.SIZE_HINT, 620);
            open(.{
                .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("household.{s}.{d}", .{ @tagName(h.menu), i }),
                    .role = .list_item,
                    .label = row.label,
                    .value = if (row.locked and row.kids)
                        (if (row.selected) "Selected · Kids · PIN required" else "Kids · PIN required")
                    else if (row.locked)
                        (if (row.selected) "Selected · PIN required" else "PIN required")
                    else if (row.kids)
                        (if (row.selected) "Selected · Kids" else "Kids")
                    else if (row.selected) "Selected" else "",
                    .focused = focused,
                    .actions = activate,
                }) else .{},
                .layout = .{
                    .sizing = fixed(760, 64),
                    .padding = .{ .left = 22, .right = 22 },
                    .childGap = 14,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 16),
                .cornerRadius = clay_wrap.cornerRadius(12),
                .custom = .{ .customData = if (focused) self.focusedButtonPill(12, 16, 1.0) else null },
            });
            if (row.color) |dye| {
                const colors = core.DyeColors.fromId(dye);
                self.customBox(32, 32, .{ .kind = .brand_swatch, .payload = .{ .brand_swatch = .{
                    .with_col = theme.rgbNorm(colors.with, 1.0),
                    .sheen_col = theme.rgbNorm(colors.sheen, 1.0),
                    .alpha = 1.0,
                } } });
            }
            text(fit.s, font, fit.size, theme.COLOR_INK, 34);
            if (row.kids) kidsPill(row.color);
            growX();
            if (row.locked) self.icon(.lock, 20, theme.norm(theme.COLOR_STONE));
            if (row.selected) self.icon(.check, 22, theme.norm(theme.COLOR_LAMP));
            close();
            space(1, 10);
        }
        growY();
        open(.{ .layout = .{ .sizing = fixed(760, 32), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        text("OK Select  ·  Back Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 32);
        if (h.count() > rows) {
            growX();
            text(self.fmt("{d} of {d}", .{ h.index + 1, h.count() }), theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 32);
        }
        close();
        close();
        close();
    }

    /// A quiet "Kids" plate tinted with the row's own dye.
    fn kidsPill(dye: ?core.DyeId) void {
        const tint = if (dye) |d| theme.rgbColor(core.DyeColors.fromId(d).with, 96) else theme.COLOR_PLATE;
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(32) },
                .padding = .{ .left = 12, .right = 12 },
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = tint,
            .cornerRadius = clay_wrap.cornerRadius(16),
        });
        text("Kids", theme.FONT_REGULAR, theme.SIZE_HINT, theme.withAlpha(theme.COLOR_INK, 220), 30);
        close();
    }

    // PIN keypad: masked dots, a 3×4 grid, and a full-width Cancel. The digits
    // themselves never reach text, semantics, or snapshots.
    fn buildPinModal(self: *VelvetUi, app: *const core.AppState) void {
        const h = &app.household;
        const target = h.pinTarget();
        var title_buf: [200]u8 = undefined;
        const title = self.fmt("{s}", .{h.pinTitle(&title_buf)});
        var status_buf: [96]u8 = undefined;
        const st = h.pinStatus(&status_buf);
        const status = self.fmt("{s}", .{st.text});
        const entered = h.pinEntered();
        const progress = self.fmt("{d} of {d} digits entered", .{ entered, h.pin_need });
        const key_w: f32 = 200;
        const key_h: f32 = 80;
        const gap: f32 = 16;
        const grid_w = key_w * 3 + gap * 2;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "household.menu",
                .role = .dialog,
                .label = title,
                .value = progress,
                .modal = true,
            }) else .{},
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = theme.rgba(10, 9, 8, 205),
            .floating = rootFloat(0, 0, 85),
        });
        open(.{
            .layout = .{
                .sizing = fixed(840, 34 + 50 + 8 + 30 + 28 + 22 + 30 + key_h * 4 + gap * 3 + gap + 72 + 18 + 32 + 30),
                .padding = .{ .left = 40, .right = 40, .top = 34, .bottom = 30 },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(24, 19, 16, 252),
            .cornerRadius = clay_wrap.cornerRadius(20),
            .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 36), .width = clay_wrap.borderAll(1) },
        });
        open(.{ .layout = .{ .sizing = fixed(760, 50), .childGap = 16, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        if (target) |p| {
            const colors = core.DyeColors.fromId(p.color);
            self.customBox(32, 32, .{ .kind = .brand_swatch, .payload = .{ .brand_swatch = .{
                .with_col = theme.rgbNorm(colors.with, 1.0),
                .sheen_col = theme.rgbNorm(colors.sheen, 1.0),
                .alpha = 1.0,
            } } });
        }
        const fit = self.fitText(title, theme.FONT_SERIF, theme.SIZE_SEASON, theme.SIZE_BUTTON, 700);
        text(fit.s, theme.FONT_SERIF, fit.size, theme.COLOR_INK, 50);
        close();
        space(1, 8);
        open(.{ .layout = .{ .sizing = fixed(760, 30) } });
        const tone = switch (st.tone) {
            .hint => theme.COLOR_STONE,
            .err => theme.COLOR_ERROR,
            .warn => theme.COLOR_WARN,
        };
        text(status, theme.FONT_REGULAR, theme.SIZE_BODY, tone, 30);
        close();
        space(1, 28);
        // Masked dots: hairline rings, filled with ivory as digits arrive.
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "household.pin.dots",
                .role = .input,
                .label = "PIN",
                .value = progress,
            }) else .{},
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(22) }, .childGap = 20, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT },
        });
        for (0..h.pin_need) |i| {
            const filled = i < entered;
            open(.{
                .layout = .{ .sizing = fixed(22, 22) },
                .backgroundColor = if (filled) theme.COLOR_INK else theme.COLOR_TRANSPARENT,
                .cornerRadius = clay_wrap.cornerRadius(11),
                .border = if (filled) .{} else .{ .color = theme.COLOR_DIVIDER, .width = clay_wrap.borderAll(1) },
            });
            close();
        }
        close();
        space(1, 30);
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(grid_w), .height = clay_wrap.sizingFit() }, .childGap = @intFromFloat(gap), .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        for (0..4) |r| {
            open(.{ .layout = .{ .sizing = fixed(grid_w, key_h), .childGap = @intFromFloat(gap), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            for (0..3) |c| self.pinKey(h, r * 3 + c, key_w, key_h);
            close();
        }
        close();
        space(1, gap);
        self.pinKey(h, core.household.PIN_CANCEL, grid_w, 72);
        space(1, 18);
        open(.{ .layout = .{ .sizing = fixed(760, 32), .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER } } });
        text(if (h.pin_len > 0) "OK Select  ·  Back Delete" else "OK Select  ·  Back Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 32);
        close();
        close();
        close();
    }

    fn pinKey(self: *VelvetUi, h: *const core.household.Household, i: usize, w: f32, ht: f32) void {
        const focused = i == h.index;
        const enabled = h.pinKeyEnabled(i);
        const ink = if (enabled) theme.COLOR_INK else theme.withAlpha(theme.COLOR_INK, 82);
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("household.pin.{d}", .{i}),
                .role = .button,
                .label = core.household.pinKeyName(i),
                .focused = focused,
                .disabled = !enabled,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(w, ht),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else if (enabled) theme.COLOR_BASALT else theme.withAlpha(theme.COLOR_BASALT, 120),
            .cornerRadius = clay_wrap.cornerRadius(14),
            .custom = .{ .customData = if (focused) self.focusedButtonPill(14, 16, 1.0) else null },
        });
        switch (i) {
            core.household.PIN_DELETE => self.icon(.arrow_left, 26, theme.norm(ink)),
            core.household.PIN_SUBMIT => self.icon(.check, 26, theme.norm(ink)),
            core.household.PIN_CANCEL => text("Cancel", if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BUTTON, ink, 34),
            else => text(core.household.pinKeyLabel(i), theme.FONT_BOLD, theme.SIZE_SEASON, ink, 44),
        }
        close();
    }

    // Phone pairing modal (QR code + 6-digit pair code + LAN/Tailscale URL).
    fn buildPairingModal(self: *VelvetUi, app: *const core.AppState) void {
        const a = app.pairing.overlay_alpha.value;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "pairing",
                .role = .dialog,
                .label = "Phone pairing",
                .modal = app.pairing.open,
            }) else .{},
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = theme.rgba(10, 9, 8, 214.0 * a),
            .floating = rootFloat(0, 0, 60),
        });
        open(.{
            .layout = .{
                .sizing = fixed(1340, 720),
                .padding = .{ .left = 42, .right = 42, .top = 32, .bottom = 28 },
                .childGap = 20,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(24, 19, 16, 245.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(20),
            .border = .{ .color = theme.withAlpha(theme.COLOR_INK, 36.0 * a), .width = clay_wrap.borderAll(1) },
        });

        // Header
        const info = if (app.pairing.info) |*p| p else null;
        const home_brain = if (app.home) |*h| h.brain_name else "Velvet Brain";
        const brain_name = if (info) |p| (if (p.brain_name.len > 0) p.brain_name else home_brain) else home_brain;
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .childGap = 16, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .childGap = 4, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        text("Phone Pairing", theme.FONT_SERIF, theme.SIZE_SEASON, theme.fade(theme.COLOR_INK, a), 50);
        text("Scan with your phone camera, or open the link and enter this code", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, a), 30);
        close();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .childGap = 4, .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT }, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        text(brain_name, theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_INK, a), 30);
        if (info) |p| {
            const net_label: []const u8 = if (p.tailscale_url != null) "LAN  ·  Tailscale" else "LAN";
            text(net_label, theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 26);
        } else if (app.pairing.load_failed) {
            text("Brain unreachable", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 26);
        } else {
            text("Connecting…", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 26);
        }
        close();
        close();

        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } }, .backgroundColor = theme.fade(theme.COLOR_DIVIDER, a) });
        close();

        // Body: QR pedestal (left) + pairing credentials & actions (right)
        var qr_buf: [256]u8 = undefined;
        const qr_url = app.pairingQrUrl(&qr_buf);

        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() },
            .padding = .{ .top = 10, .bottom = 6 },
            .childGap = 48,
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });

        // Left: QR pedestal (6px corner clearance around the 4-module quiet zone in render.zig)
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFixed(396), .height = clay_wrap.sizingGrow() },
            .childGap = 14,
            .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        open(.{
            .id = if (self.observing() and qr_url.len > 0) self.semanticId(.{
                .id = "pairing.qr",
                .role = .text,
                .label = "Pairing QR code",
                .privacy = .secret,
            }) else .{},
            .layout = .{
                .sizing = fixed(368, 368),
                .childGap = 14,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = if (qr_url.len > 0) theme.fade(theme.COLOR_INK, a) else theme.rgba(28, 24, 21, 220.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(18),
            .border = .{
                .color = if (qr_url.len > 0) theme.COLOR_TRANSPARENT else theme.fade(theme.COLOR_DIVIDER, a),
                .width = clay_wrap.borderAll(if (qr_url.len > 0) 0 else 1),
            },
        });
        if (qr_url.len > 0) {
            self.customBox(356, 356, .{ .kind = .qr_code, .payload = .{ .qr_code = .{
                .data = self.dupeStr(qr_url),
                .alpha = a,
            } } });
        } else {
            self.icon(.phone, 56, .{ theme.N_STONE[0], theme.N_STONE[1], theme.N_STONE[2], a });
            const placeholder: []const u8 = if (app.pairing.load_failed) "Pairing unavailable" else "Waiting for brain…";
            text(placeholder, theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, a), 30);
        }
        close();
        if (qr_url.len == 0) {
            text("Check brain connection and refresh", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        }
        close();

        // Right: Pair code, remote URL, Tailscale detail, action row
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() },
            .padding = .{ .top = 12, .bottom = 10 },
            .childGap = 0,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        microCaps("PAIR CODE", self.dyeMuted(a));
        space(1, 6);
        if (info) |p| {
            if (p.pair_code.len == 6) {
                self.privateText("pairing.code", "Pairing code", .secret, self.fmt("{s} {s}", .{ p.pair_code[0..3], p.pair_code[3..6] }), theme.tracked(theme.FONT_MONO, theme.SIZE_HERO_SERIF, 0.06), theme.SIZE_HERO_SERIF, theme.fade(theme.COLOR_INK, a), 80);
            } else if (p.pair_code.len > 0) {
                self.privateText("pairing.code", "Pairing code", .secret, p.pair_code, theme.tracked(theme.FONT_MONO, theme.SIZE_HERO_SERIF, 0.06), theme.SIZE_HERO_SERIF, theme.fade(theme.COLOR_INK, a), 80);
            } else {
                text("Protected on brain", theme.FONT_SERIF, 40, theme.fade(theme.COLOR_STONE, a), 50);
                space(1, 4);
                text("Read the active pair code on the brain host.", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 26);
            }
        } else if (app.pairing.load_failed) {
            text("Couldn’t reach brain", theme.FONT_SERIF, 40, theme.fade(theme.COLOR_STONE, a), 50);
        } else {
            text("Fetching code…", theme.FONT_SERIF, 40, theme.fade(theme.COLOR_STONE, a), 50);
        }

        space(1, 24);
        microCaps("OPEN ON YOUR PHONE", theme.fade(theme.COLOR_PEWTER, a));
        space(1, 6);
        if (info) |p| {
            const url_fit = self.fitText(if (p.remote_url.len > 0) p.remote_url else p.lan_url, theme.FONT_REGULAR, theme.SIZE_NAV, 20, 800.0);
            self.privateText("pairing.url", "Pairing URL", .secret, url_fit.s, theme.FONT_REGULAR, url_fit.size, theme.fade(theme.COLOR_INK, a), 36);
            if (p.tailscale_url) |ts| {
                space(1, 18);
                microCaps("AWAY FROM HOME", theme.fade(theme.COLOR_PEWTER, a));
                space(1, 4);
                const ts_remote = self.fmt("{s}/remote", .{std.mem.trimEnd(u8, ts, "/")});
                const ts_fit = self.fitText(ts_remote, theme.FONT_REGULAR, theme.SIZE_BODY, 20, 800.0);
                self.privateText("pairing.tailscale", "Tailscale pairing URL", .secret, ts_fit.s, theme.FONT_REGULAR, ts_fit.size, theme.fade(theme.COLOR_STONE, a), 30);
            }
        } else {
            text("–", theme.FONT_REGULAR, theme.SIZE_NAV, theme.fade(theme.COLOR_STONE, a), 36);
        }

        growY();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(64) }, .childGap = 14, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        self.modalActionButton("pairing.reload", if (app.pairing.loading) "Reloading…" else "Reload", .restart, app.pairing.action_idx == 0, 200, a);
        self.modalActionButton("pairing.close", "Close", .arrow_left, app.pairing.action_idx == 1, 180, a);
        close();
        close();

        close(); // body row

        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        text("Left / Right  Choose   ·   OK  Select   ·   Back  Return to Settings", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 28);
        close();
        close();
        close();
    }

    fn modalActionButton(self: *VelvetUi, id: []const u8, label: []const u8, ic: custom.IconKind, focused: bool, width: f32, a: f32) void {
        const glow: ?*anyopaque = if (focused) self.focusedButtonPill(12.0, 16.0, a) else null;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = id,
                .role = .button,
                .label = label,
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(width, 64),
                .padding = .{ .left = 20, .right = 20 },
                .childGap = 12,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 20.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = if (focused) theme.COLOR_TRANSPARENT else theme.withAlpha(theme.COLOR_INK, 44.0 * a), .width = clay_wrap.borderAll(1) },
            .custom = .{ .customData = glow },
        });
        const fg = theme.fade(theme.COLOR_INK, a);
        self.icon(ic, if (ic == .restart) 24 else 20, theme.norm(fg));
        text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BUTTON, fg, 34);
        close();
    }

    // =========================================================================
    // DETAIL & AUTO-TRAILER SHEET (long-press OK)
    // =========================================================================
    fn buildDetailSheet(self: *VelvetUi, app: *const core.AppState) void {
        const item: *const core.MediaItem = if (app.detail_item) |*d| d else return;
        self.buildBackdrop(app, .calm);
        self.buildTopBar(app, "Details", .arrow_left, 10);

        // ---- Left column (540px, generous 122px gutter before the 16:9 stage)
        var abuf: core.types.DetailActions = undefined;
        const actions = app.detailActions(&abuf);
        const has_remove = actions.len > 0 and actions[actions.len - 1] == .remove_history;
        const grid_count = if (has_remove) actions.len - 1 else actions.len;
        const grid_rows = (grid_count + 1) / 2;
        // With Radar, a resumable title can have four rows plus full-width Remove.
        // Trim the logo and synopsis to stay inside the 830px vertical budget (y=150..980).
        // Latch `is_dense` while Remove/Undo is active so the column never jumps when "From Beginning" hides.
        const is_dense = (has_remove and grid_rows >= 3) or (app.detail_history_state != .idle and app.detail_dense_latched);
        const sel = @min(app.detail_action_idx, actions.len -| 1);

        const left_w: f32 = 540.0;
        openAbs(PAD_X, 150, left_w, 830, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
        const with_radar = is_dense and app.household.canMonitor();
        self.clearlogo(item, left_w, if (with_radar) 100 else if (is_dense) 136 else 150, theme.SIZE_HERO_SERIF, 2, 1.0);
        space(1, if (is_dense) 16 else 24);
        self.buildMetaLine(app, item, theme.SIZE_BUTTON, true);
        space(1, if (is_dense) 12 else 14);
        const syn_lines: usize = if (with_radar) 2 else if (is_dense) 3 else 4;
        open(.{ .layout = .{ .sizing = fixed(left_w, if (with_radar) 68 else if (is_dense) 102 else 136) }, .clip = .{ .vertical = true } });
        textWrap(self.clampLines(item.overview, theme.FONT_REGULAR, theme.SIZE_BODY, left_w, syn_lines), theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 33);
        close();

        if (app.detail_history_state == .removed or app.detail_history_state == .restoring) {
            const had_resume = if (app.detail_history_saved_progress) |sp| (!sp.watched and sp.percent >= 1.0) else false;
            // Reserve the exact height of the progress block it replaced so the focused Undo button stays put.
            const top_gap: f32 = if (had_resume) (if (is_dense) 18 else 26) else (if (is_dense) 18 else 22);
            const block_h: f32 = if (had_resume) (if (is_dense) 42 else 44) else 30;
            space(1, top_gap);
            open(.{ .layout = .{
                .sizing = fixed(left_w, block_h),
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            const removed_msg: []const u8 = if (item.isEpisodic() and app.detail_history_removed_rows > 1)
                self.fmt("Removed from History · {d} episodes cleared", .{app.detail_history_removed_rows})
            else
                "Removed from History";
            text(removed_msg, theme.FONT_REGULAR, theme.SIZE_HINT, self.dyeMuted(1.0), 30);
            close();
        } else if (item.hasResume()) {
            const p = item.progress.?;
            const frac = std.math.clamp(p.percent / 100.0, 0.0, 1.0);
            const bar_w: f32 = left_w;
            space(1, if (is_dense) 18 else 26);
            open(.{ .layout = .{ .sizing = fixed(bar_w, 4), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT }, .backgroundColor = theme.withAlpha(theme.COLOR_INK, 56), .cornerRadius = clay_wrap.cornerRadius(2) });
            rect(@max(4.0, bar_w * frac), 4, theme.COLOR_LAMP, 2);
            close();
            space(1, if (is_dense) 8 else 10);
            open(.{ .layout = .{ .sizing = fixed(bar_w, 30), .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            var wb: [24]u8 = undefined;
            text(self.fmt("Watched {s}", .{core.clock.formatDurationSecs(@floatCast(p.position_secs), &wb)}), theme.FONT_MONO, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            if (self.timeLeft(item)) |left| {
                growX();
                text(left, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            }
            close();
        } else if (item.isWatched()) {
            const p = item.progress.?;
            space(1, if (is_dense) 18 else 22);
            open(.{ .layout = .{
                .sizing = fixed(left_w, 30),
                .childGap = 12,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            self.ring(24, 1.0, true, 0.90);
            var db: [32]u8 = undefined;
            const rel = if (p.last_played_epoch) |ep| app.clock.formatRelativeDate(ep, &db) else "";
            const watched_msg: []const u8 = if (item.isEpisodic() and p.season != null and p.episode != null)
                (if (rel.len > 0)
                    self.fmt("Last watched {s} · {s}", .{ self.episodeTag(p.season.?, p.episode.?), rel })
                else
                    self.fmt("Last watched {s}", .{self.episodeTag(p.season.?, p.episode.?)}))
            else if (rel.len > 0)
                self.fmt("Watched {s}", .{rel})
            else
                "Watched";
            text(watched_msg, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
            close();
        }
        space(1, if (is_dense) 20 else if (has_remove) 26 else 30);

        // Buttons: 2-column playback grid flush with 540px column + optional full-width Remove/Undo row below.
        const btn_w: f32 = (left_w - 12.0) / 2.0;
        var i: usize = 0;
        while (i < grid_count) : (i += 2) {
            open(.{ .layout = .{ .sizing = fixed(left_w, 64), .childGap = 12, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            for (i..@min(i + 2, grid_count)) |k| {
                const lone_radar = i + 1 == grid_count and actions[k] == .radar;
                self.detailButton(app, item, actions[k], app.focus_zone == .detail_actions and k == sel, if (lone_radar) left_w else btn_w);
            }
            close();
            space(1, 12);
        }
        if (has_remove) {
            const remove_focused = app.focus_zone == .detail_actions and sel == grid_count;
            space(1, 4); // 16px total below playback grid
            self.detailButton(app, item, .remove_history, remove_focused, left_w);
            space(1, 8);
            open(.{ .layout = .{ .sizing = fixed(left_w, 56) }, .clip = .{ .vertical = true } });
            if (app.detail_history_error) |err| {
                const err_msg: []const u8 = switch (err) {
                    .remove_failed => "Couldn’t reach your Velvet Brain — press OK to try again.",
                    .restore_failed => "Couldn’t restore history — press OK to try again.",
                };
                textWrap(err_msg, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_ERROR, 28);
            } else if (app.detail_history_state == .removed) {
                textWrap("Press OK to undo. Leaving this page keeps it removed.", theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 28);
            } else if (remove_focused and app.detail_history_state == .idle) {
                const cap: []const u8 = if (item.isEpisodic())
                    "Clears every watched episode and takes this off Continue Watching."
                else if (item.hasResume())
                    "Clears your progress and takes this off Continue Watching."
                else
                    "Removes this title from your watch history.";
                textWrap(cap, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 28);
            }
            close();
        }
        space(1, if (has_remove) 18 else 22);
        if (item.genres.len > 0) {
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(30) }, .childGap = 12, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            for (item.genres[0..@min(item.genres.len, 4)], 0..) |g, gi| {
                if (gi > 0) dot(theme.COLOR_PEWTER, theme.SIZE_HINT);
                text(g, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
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
            // Composed AniList backdrops are framed for the left-text hero window (top-pinned
            // banners, right-flush covers), so the centered 16:9 stage takes their centered
            // landscape framing; real 16:9 backdrops keep the sharper 1280px backdrop.
            const still = item.stageArtKey();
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

        // Slim 3px Quiet Champagne scrub + trailer caption
        const frac: f32 = if (app.trailer_surface_ready) app.playback.progressFraction() else 0.0;
        open(.{
            .layout = .{ .sizing = fixed(r[2], 12) },
            .floating = rootFloat(r[0], r[1] + r[3] + 22, 10),
            .custom = .{ .customData = self.allocCustom(.{ .kind = .scrub_bar, .payload = .{ .scrub_bar = .{
                .fraction = frac,
                .focused = false,
                .accent_rgb = .{ .r = theme.N_LAMP[0], .g = theme.N_LAMP[1], .b = theme.N_LAMP[2] },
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
        if (item.hasTrailer()) {
            self.icon(if (app.trailer_muted) .speaker_muted else .speaker, 22, theme.N_STONE);
            text(if (app.trailer_muted) "Muted" else "Sound on", theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 30);
        }
        close();

        self.buildConnectionStrip(app, item);
        self.buildDetailExtras(app);

        const ok_hint: []const u8 = if (app.focus_zone == .detail_extras and app.extra_idx < app.detail_extras.len)
            clipOkLabel(&app.detail_extras[app.extra_idx])
        else if (app.focus_zone == .detail_connections)
            (if (item.kind == .movie) "See all films" else "See all titles")
        else if (app.focus_zone == .detail_actions and has_remove and sel == grid_count)
            switch (app.detail_history_state) {
                .idle => "Remove",
                .removed => "Undo",
                .removing, .restoring => "",
            }
        else if (app.focus_zone == .detail_actions and actions.len > 0 and actions[sel] == .mark_watched)
            (if (item.isWatched()) "Mark unwatched" else "Mark watched")
        else if (app.focus_zone == .detail_actions and actions.len > 0 and actions[sel] == .toggle_saved)
            (if (item.saved) "Remove from Saved" else "Save for later")
        else if (app.focus_zone == .detail_actions and actions.len > 0 and actions[sel] == .radar)
            self.fitText(app.radarSummary(item) orelse "Release Radar", theme.FONT_REGULAR, theme.SIZE_HINT, theme.SIZE_HINT, 850).s
        else
            "";
        if (app.trailBackLabel()) |trail| {
            // Opened from a wall: Back walks the trail (`Back  Denis Villeneuve`).
            self.buildHintsEx("Back", trail, ok_hint, "", 10);
        } else {
            self.buildHints(self.fmt("Back to {s}", .{app.section.label()}), ok_hint, "", 10);
        }
    }

    /// Connection Strip: up to four slots in the band under the trailer stage (x=750, y=880,
    /// w=1080). Micro-caps role in Pewter over the name in Newsreader 30 (Stone at rest, Ivory
    /// focused). Words only, no headshots.
    fn buildConnectionStrip(self: *VelvetUi, app: *const core.AppState, item: *const core.MediaItem) void {
        _ = item;
        const conns = app.detailConnections();
        if (conns.len == 0) return;
        const band_x: f32 = 750.0;
        // Extras take the line below.
        const band_y: f32 = if (app.detail_extras.len > 0) 850.0 else 880.0;
        const band_w: f32 = 1080.0;
        const gap: f32 = 48.0;
        const slot_w = (band_w - gap * @as(f32, @floatFromInt(conns.len - 1))) / @as(f32, @floatFromInt(conns.len));
        const strip_focused = app.focus_zone == .detail_connections;
        openAbs(band_x, band_y, band_w, 72, 10, clay.CLAY_LEFT_TO_RIGHT, @intFromFloat(gap));
        for (conns, 0..) |*c, i| {
            const focused = strip_focused and i == @min(app.detail_conn_idx, conns.len - 1);
            open(.{ .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("detail.connection.{d}", .{i}),
                .role = .list_item,
                .label = c.name(),
                .value = c.role.caption(),
                .focused = focused,
                .actions = activate,
            }) else .{}, .layout = .{
                .sizing = fixed(slot_w, 72),
                .childGap = 6,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });
            microCaps(c.role.caption(), theme.COLOR_PEWTER);
            const fitted = self.fitText(c.name(), theme.FONT_SERIF, 30, 24, slot_w);
            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(40) },
                .childGap = 4,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });
            text(fitted.s, theme.FONT_SERIF, fitted.size, if (focused) theme.COLOR_INK else theme.COLOR_STONE, 38);
            // A 2px Quiet Champagne focus rule under the focused name (the strip's only focus mark).
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(2) } },
                .backgroundColor = if (focused) theme.COLOR_FOCUS_RING else theme.COLOR_TRANSPARENT,
            });
            close();
            close();
            close();
        }
        close();
    }

    /// Extras of the title: one line of slots under the connections, three at a time.
    fn buildDetailExtras(self: *VelvetUi, app: *const core.AppState) void {
        const extras = app.detail_extras;
        if (extras.len == 0) return;
        const head_w: f32 = 126;
        const gap: f32 = 18;
        const visible = S.DETAIL_EXTRAS_VISIBLE;
        const slot_w = (1080.0 - head_w - gap * @as(f32, @floatFromInt(visible))) / @as(f32, @floatFromInt(visible));
        const in_strip = app.focus_zone == .detail_extras;
        const first = core.clips.windowStart(extras.len, if (in_strip) app.extra_idx else 0, visible);
        openAbs(750, if (app.detail_conn_count > 0) 926 else 880, 1080, 70, 10, clay.CLAY_LEFT_TO_RIGHT, @intFromFloat(gap));
        open(.{ .layout = .{ .sizing = fixed(head_w, 70), .padding = .{ .top = 8 }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        microCaps("EXTRAS", theme.COLOR_PEWTER);
        const at = if (in_strip) self.fmt("{d} of {d}", .{ app.extra_idx + 1, extras.len }) else self.fmt("{d}", .{extras.len});
        text(at, theme.FONT_REGULAR, theme.SIZE_HINT, theme.COLOR_STONE, 26);
        close();
        for (first..@min(first + visible, extras.len)) |i| {
            const clip = &extras[i];
            const focused = in_strip and i == app.extra_idx;
            const inner = slot_w - 28;
            open(.{
                .id = self.clipId("detail.extra", i, clip, focused),
                .layout = .{
                    .sizing = fixed(slot_w, 70),
                    .padding = .{ .left = 14, .right = 14, .top = 4 },
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                },
                .custom = .{ .customData = if (focused) self.lamp(12, 14, 0.065, 1.0) else null },
            });
            const name = self.fitText(clip.title, theme.FONT_SERIF, 26, 24, inner);
            text(name.s, theme.FONT_SERIF, name.size, if (focused) self.dyeInk(1.0) else if (clip.isWatched()) theme.COLOR_STONE else theme.COLOR_INK, 34);
            var buf: [96]u8 = undefined;
            const meta = self.fitText(self.dupeStr(clip.metaLine(&buf, .brief)), theme.FONT_REGULAR, 20, 18, inner);
            text(meta.s, theme.FONT_REGULAR, meta.size, if (focused) self.dyeMuted(1.0) else theme.COLOR_PEWTER, 26);
            if (clip.startedFraction()) |frac| filament(inner, frac);
            close();
        }
        close();
    }

    /// Quiet Champagne progress on a hairline of ivory.
    fn filament(w: f32, frac: f32) void {
        open(.{ .layout = .{ .sizing = fixed(w, 3) }, .backgroundColor = theme.withAlpha(theme.COLOR_INK, 56), .cornerRadius = clay_wrap.cornerRadius(1.5) });
        rect(@max(3.0, w * frac), 3, theme.COLOR_LAMP, 1.5);
        close();
    }

    fn clipOkLabel(clip: *const core.clips.Clip) []const u8 {
        return if (clip.hasResume()) "Resume" else "Play";
    }

    fn clipId(self: *VelvetUi, prefix: []const u8, i: usize, clip: *const core.clips.Clip, focused: bool) clay.Clay_ElementId {
        if (!self.observing()) return .{};
        var buf: [96]u8 = undefined;
        return self.semanticId(.{
            .id = self.fmt("{s}.{d}", .{ prefix, i }),
            .role = .list_item,
            .label = clip.title,
            .value = self.dupeStr(clip.metaLine(&buf, .full)),
            .focused = focused,
            .actions = activate,
        });
    }

    /// One clip of a folder card or of a show's extras: a still, its name, and how far the viewer got.
    fn clipRow(self: *VelvetUi, app: *const core.AppState, prefix: []const u8, i: usize, clip: *const core.clips.Clip, focused: bool, h: f32) void {
        const still_h = h - 24;
        const still_w = @round(still_h * 16.0 / 9.0);
        // Left and right padding, the gaps, and the watched mark.
        const inner = EP_LIST_W - still_w - 12 - 36 - 28 * 3 - 30;
        const watched = clip.isWatched();
        open(.{
            .id = self.clipId(prefix, i, clip, focused),
            .layout = .{
                .sizing = fixed(EP_LIST_W, h),
                .padding = .{ .left = 12, .right = 36 },
                .childGap = 28,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.COLOR_PLATE,
            .cornerRadius = clay_wrap.cornerRadius(14),
            .custom = .{ .customData = if (focused) self.lamp(14, 22, 0.065, 1.0) else null },
        });
        const still = clip.still_path orelse "";
        open(.{
            .layout = .{ .sizing = fixed(still_w, still_h), .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER } },
            .custom = .{ .customData = self.allocCustom(.{ .kind = .media_card, .payload = .{ .media_card = .{
                .art_key = still,
                .fallback_title = "",
                .fallback_title_size = 0,
                .seed = core.state.hashSeed(clip.id),
                .is_landscape = true,
                .scale = 1.0,
                .luminance = if (watched and !focused) 0.62 else if (focused) 1.0 else 0.86,
                .halo = 0.0,
                .focus_rgb = core.Rgb.fromU8(core.AdaptivePalette.default.focus_rgb),
                .ambient_rgb = core.Rgb.fromU8(core.AdaptivePalette.default.ambient_rgb),
                .corner_radius = 10.0,
                .reduced_motion = app.reduced_motion,
                .bottom_scrim = 0.0,
                .progress = -1.0,
                .hairline = true,
                .slate = still.len == 0,
            } } }) },
        });
        if (still.len == 0) self.icon(.play, 30, if (focused) theme.N_INK else theme.N_STONE);
        close();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(inner), .height = clay_wrap.sizingFit() }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        text(self.fitText(clip.title, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE, theme.SIZE_EPISODE_TITLE, inner).s, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE, if (focused) self.dyeInk(1.0) else if (watched) theme.COLOR_BODY else theme.COLOR_INK, 40);
        var buf: [96]u8 = undefined;
        const meta = clip.metaLine(&buf, .full);
        if (meta.len > 0) text(self.dupeStr(meta), theme.FONT_REGULAR, theme.SIZE_HINT, if (focused) self.dyeMuted(1.0) else theme.COLOR_STONE, 28);
        if (clip.startedFraction()) |frac| filament(inner, frac);
        close();
        growX();
        if (watched) self.ring(30, 1.0, true, if (focused) 0.95 else 0.85);
        close();
    }

    const CLIP_LIST_TOP: f32 = 212;

    /// The videos behind a folder card, laid out like Seasons & Episodes: the name on the left, the list on the right.
    fn buildCollectionScreen(self: *VelvetUi, app: *const core.AppState) void {
        const c = &app.collection;
        const rows = c.folder.clips;
        self.buildBackdrop(app, .editorial);
        self.buildTopBar(app, app.section.label(), .arrow_left, 10);

        openAbs(SERIES_LEFT_X, 160, SERIES_LEFT_W, 420, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
        textWrap(self.clampLines(c.title(), theme.FONT_SERIF, 56, SERIES_LEFT_W, 3), theme.FONT_SERIF, 56, theme.COLOR_INK, 66);
        space(1, 18);
        if (rows.len > 0) {
            var watched: usize = 0;
            for (rows) |*clip| watched += @intFromBool(clip.isWatched());
            const count = self.fmt("{d} {s}", .{ rows.len, if (rows.len == 1) "video" else "videos" });
            text(if (watched > 0) self.fmt("{s} · {d} watched", .{ count, watched }) else count, theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_STONE, 35);
        }
        close();

        if (c.sortable()) {
            open(.{
                .layout = .{ .sizing = fixed(EP_LIST_W, 38), .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT },
                .floating = rootFloat(EP_LIST_X, CLIP_LIST_TOP - 62, 10),
            });
            self.libraryPill("collection.sort", .button, self.fmt("Sort: {s}", .{c.order.label()}), @tagName(c.order), app.focus_zone == .collection_sort, false);
            close();
        }

        if (c.status()) |message| {
            openAbs(EP_LIST_X, CLIP_LIST_TOP, EP_LIST_W, 80, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
            textWrap(message, theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.COLOR_STONE, 40);
            close();
        } else {
            const pitch = S.CLIP_ROW_H + S.CLIP_ROW_GAP;
            const win = openGridClip(EP_LIST_X, CLIP_LIST_TOP, EP_LIST_W, EP_LIST_BOTTOM, c.scroll_y.value, pitch, S.CLIP_ROW_GAP, rows.len);
            for (win.first..win.last) |i| {
                self.clipRow(app, "collection.item", i, &rows[i], app.focus_zone == .collection_list and i == c.idx, S.CLIP_ROW_H);
            }
            close();
            const end = @as(f32, @floatFromInt(rows.len)) * pitch - c.scroll_y.target;
            if (CLIP_LIST_TOP + end > EP_LIST_BOTTOM) self.listFade();
        }

        const ok_label: []const u8 = if (app.focus_zone == .collection_sort)
            (if (c.order == .name) "Sort by date added" else "Sort by name")
        else if (c.idx < rows.len)
            clipOkLabel(&rows[c.idx])
        else if (c.load_failed) "Try again" else "";
        self.buildHintsEx("Back", app.section.label(), ok_label, "", 10);
    }

    /// Obsidian fade over the bottom edge of the right-hand list, down to the bottom of the screen
    /// (above the list at z=10, behind the hints at z=12).
    fn listFade(self: *VelvetUi) void {
        const clear = [4]f32{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 };
        const solid = [4]f32{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 1.0 };
        self.scrim(EP_LIST_X - 24, EP_LIST_BOTTOM - 64, theme.VIRTUAL_WIDTH - (EP_LIST_X - 24), 65, clear, solid, false, 11);
        self.scrim(EP_LIST_X - 24, EP_LIST_BOTTOM, theme.VIRTUAL_WIDTH - (EP_LIST_X - 24), theme.VIRTUAL_HEIGHT - EP_LIST_BOTTOM, solid, solid, false, 11);
    }

    // =========================================================================
    // CONNECTION WALL (full screen, Monolith canvas)
    // =========================================================================

    /// Grid top. The clip opens `GRID_PAD_TOP` above it (y=316), clear of the y=272..306
    /// metadata line, leaving ~20px above the 1.06x focused poster's ring and bloom.
    const WALL_TOP: f32 = 344.0;

    fn buildConnectionWall(self: *VelvetUi, app: *const core.AppState) void {
        self.buildBackdrop(app, .monolith);
        self.buildTopBar(app, "Connections", .arrow_left, 10);
        const conn = app.wallConn();
        const a = app.wallContentAlpha();
        const items = app.wallItems();
        const has_data = app.wall.data != null;

        // Caption (dyed muted micro-caps): `FROM DUNE: PART TWO`, or the role noun from Search.
        openAbs(PAD_X, 150, CONTENT_W, 30, 10, clay.CLAY_LEFT_TO_RIGHT, 0);
        const origin_title = app.wallOriginTitle();
        const caption = if (origin_title.len > 0)
            self.fitText(self.fmt("FROM {s}", .{self.upper(origin_title)}), theme.tracked(theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, 0.12), theme.SIZE_MICRO_CAPS, theme.SIZE_MICRO_CAPS, CONTENT_W).s
        else
            self.upper(conn.role.noun());
        microCaps(caption, self.dyeMuted(a));
        close();

        self.buildWallStrip(app);
        // Summary (or the focused film when the grid has focus).
        openAbs(PAD_X, 272, CONTENT_W, 34, 10, clay.CLAY_LEFT_TO_RIGHT, 12);
        const grid_focus = app.focus_zone == .wall_grid;
        if (grid_focus and app.wallFocusedItem() != null) {
            self.wallFocusLine(app, app.wallFocusedItem().?, a);
        } else if (has_data) {
            text(self.wallSummary(app), theme.FONT_REGULAR, theme.SIZE_METADATA, theme.fade(theme.COLOR_STONE, a), 34);
        } else {
            text("Gathering titles…", theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_PEWTER, 34);
        }
        close();

        if (items.len > 0) {
            const spec = app.poster_size.spec();
            const cols = app.wallColumns();
            const card_w = spec.card_w;
            const card_h = spec.card_h;
            const gap_x = spec.gap_x;
            const row_gap = spec.row_gap;
            const row_pitch = spec.rowPitch();
            const fallback_px = spec.fallback_px;
            const rows = (items.len + cols - 1) / cols;
            const win = openGridClip(PAD_X, WALL_TOP, CONTENT_W, GRID_BOTTOM, app.wall.scroll_y.value, row_pitch, row_gap, rows);
            for (win.first..win.last) |r| {
                open(.{ .layout = .{
                    .sizing = fixed(CONTENT_W, card_h),
                    .childGap = @intFromFloat(gap_x),
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                for (0..cols) |c| {
                    const idx = r * cols + c;
                    if (idx >= items.len) break;
                    const item = &items[idx];
                    const art = item.poster_path orelse item.landscape_path orelse item.id;
                    const prog: f32 = if (item.hasResume()) item.progress.?.percent / 100.0 else -1.0;
                    var card = posterCardElem(app, item, idx, cols, art, fallback_px, prog);
                    card.payload.media_card.luminance *= a;
                    open(.{
                        .id = if (self.observing()) self.semanticId(.{
                            .id = self.fmt("wall.item.{d}", .{idx}),
                            .role = .list_item,
                            .label = item.title,
                            .focused = grid_focus and idx == app.wall.focus_idx,
                            .actions = activate,
                        }) else .{},
                        .layout = .{
                            .sizing = fixed(card_w, card_h),
                            .padding = .{
                                .top = if (item.watched) 19 else 12,
                                .right = if (item.watched) 46 else 12,
                            },
                            .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT },
                        },
                        .custom = .{ .customData = self.allocCustom(card) },
                    });
                    // 8px Quiet Champagne dot on the film this wall was opened from, inside a 2px
                    // Mineral Obsidian ring so it holds on bright key art (never dyed on artwork).
                    if (app.wall.isOrigin(item)) {
                        open(.{
                            .layout = .{
                                .sizing = fixed(12, 12),
                                .padding = .{ .left = 2, .right = 2, .top = 2, .bottom = 2 },
                            },
                            .backgroundColor = theme.fade(theme.COLOR_OBSIDIAN, a),
                            .cornerRadius = clay_wrap.cornerRadius(6),
                        });
                        open(.{
                            .layout = .{ .sizing = fixed(8, 8) },
                            .backgroundColor = theme.fade(theme.COLOR_FOCUS_RING, a),
                            .cornerRadius = clay_wrap.cornerRadius(4),
                        });
                        close();
                        close();
                    }
                    close();
                }
                close();
            }
            close();
            if (rows > 1) {
                const wall_fade_y = if (app.poster_size == .regular)
                    WALL_TOP + card_h
                else
                    @max(WALL_TOP + card_h, GRID_BOTTOM - 96.0);
                self.peekFade(wall_fade_y, GRID_BOTTOM);
            }
        } else if (has_data and !app.wall.swapping) {
            openAbs(PAD_X, WALL_TOP + 20, CONTENT_W, 120, 10, clay.CLAY_TOP_TO_BOTTOM, 12);
            text("Nothing on this wall yet", theme.FONT_SERIF, 44, theme.COLOR_INK, 54);
            text("Your Velvet Brain fills it in as it learns more titles.", theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.COLOR_STONE, 34);
            close();
        }

        const ok_label: []const u8 = if (app.focus_zone == .wall_siblings)
            (if (app.wall.strip_focus == app.wall.strip_active) "Titles" else "Show this wall")
        else if (items.len > 0) "Details" else "";
        if (app.trailBackLabel()) |trail| {
            self.buildHintsEx("Back", trail, ok_label, "", 10);
        } else {
            self.buildHintsEx("Back", "Search", ok_label, "", 10);
        }
    }

    const WALL_STRIP_Y: f32 = 180.0;
    const WALL_STRIP_H: f32 = 84.0;
    const WALL_CHIP_GAP: f32 = 40.0;
    const WALL_CHIP_PAD: f32 = 14.0;

    /// The wall's strip (y=180..264): every connection of the originating film in Detail order,
    /// one stable row. Role micro-caps over the serif-30 name; the wall on screen reads Ink with
    /// a 2px Champagne underline, the rest Stone. Picking a chip never moves the chips.
    fn buildWallStrip(self: *VelvetUi, app: *const core.AppState) void {
        const strip = app.wallStrip();
        if (strip.len == 0) return;
        const n: f32 = @floatFromInt(strip.len);
        const max_chip = (CONTENT_W - WALL_CHIP_GAP * (n - 1.0)) / n - WALL_CHIP_PAD * 2.0;
        const strip_focused = app.focus_zone == .wall_siblings;
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W + WALL_CHIP_PAD * 2.0, WALL_STRIP_H),
                .childGap = @intFromFloat(WALL_CHIP_GAP),
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X - WALL_CHIP_PAD, WALL_STRIP_Y, 10),
        });
        for (strip, 0..) |*c, i| {
            const active = i == app.wall.strip_active;
            const focused = strip_focused and i == @min(app.wall.strip_focus, strip.len - 1);
            const name_fit = self.fitText(c.name(), theme.FONT_SERIF, 30, 30, max_chip);
            const cap_font = theme.tracked(theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, 0.12);
            const cap_fit = self.fitText(c.role.caption(), cap_font, theme.SIZE_MICRO_CAPS, theme.SIZE_MICRO_CAPS, max_chip);
            const chip_w = @min(max_chip, @max(self.measure(name_fit.s, theme.FONT_SERIF, 30), self.measure(cap_fit.s, cap_font, theme.SIZE_MICRO_CAPS))) + WALL_CHIP_PAD * 2.0;
            open(.{
                .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("wall.connection.{d}", .{i}),
                    .role = .tab,
                    .label = c.name(),
                    .value = c.role.caption(),
                    .focused = focused,
                    .actions = activate,
                }) else .{},
                .layout = .{
                    .sizing = fixed(@ceil(chip_w), WALL_STRIP_H),
                    .padding = .{ .left = @intFromFloat(WALL_CHIP_PAD), .right = @intFromFloat(WALL_CHIP_PAD), .top = 8, .bottom = 6 },
                    .childGap = 4,
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                },
                .custom = .{ .customData = if (focused) self.lamp(12, 14, 0.065, 1.0) else null },
            });
            text(cap_fit.s, cap_font, theme.SIZE_MICRO_CAPS, if (focused or active) self.dyeMuted(1.0) else theme.COLOR_PEWTER, 24);
            text(name_fit.s, theme.FONT_SERIF, name_fit.size, if (focused) self.dyeInk(1.0) else if (active) theme.COLOR_INK else theme.COLOR_STONE, 38);
            // 2px underline: Quiet Champagne when focused, dyed line when active.
            open(.{
                .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(2) } },
                .backgroundColor = if (focused and active) theme.COLOR_FOCUS_RING else if (active) self.dyeLine(1.0) else theme.COLOR_TRANSPARENT,
            });
            close();
            close();
        }
        close();
    }

    /// `11 films · 4 watched`.
    fn wallSummary(self: *VelvetUi, app: *const core.AppState) []const u8 {
        const d = app.wall.data orelse return "";
        const total: u32 = @max(d.total, @as(u32, @intCast(d.items.len)));
        var films = true;
        for (d.items) |*it| {
            if (it.kind != .movie) films = false;
        }
        const noun: []const u8 = if (films) (if (total == 1) "film" else "films") else (if (total == 1) "title" else "titles");
        if (d.watched > 0) return self.fmt("{d} {s} · {d} watched", .{ total, noun, d.watched });
        return self.fmt("{d} {s}", .{ total, noun });
    }

    /// The wall's focus line holds at most four segments; later ones drop on overflow.
    const WALL_FOCUS_MAX_SEGMENTS: usize = 4;

    /// `Arrival · 2016 · 1h 56m · Watched March 2024`, title first, at most four segments.
    fn wallFocusLine(self: *VelvetUi, app: *const core.AppState, item: *const core.MediaItem, a: f32) void {
        const size = theme.SIZE_METADATA;
        var segs: [WALL_FOCUS_MAX_SEGMENTS - 1][]const u8 = undefined;
        var n: usize = 0;
        if (item.year) |y| {
            if (n < segs.len) segs[n] = self.fmt("{d}", .{y});
            n += 1;
        }
        if (item.runtime_mins) |m| {
            var rb: [16]u8 = undefined;
            if (n < segs.len) segs[n] = self.dupeStr(core.clock.formatRuntimeShort(m, &rb));
            n += 1;
        }
        if (item.progress) |p| {
            if (p.watched) {
                var db: [32]u8 = undefined;
                const when = if (p.last_played_epoch) |ep| app.clock.formatMonthYear(ep, &db) else "";
                if (n < segs.len) segs[n] = if (when.len > 0) self.fmt("Watched {s}", .{when}) else "Watched";
                n += 1;
            } else if (p.isResumable()) {
                if (self.timeLeft(item)) |left| {
                    if (n < segs.len) segs[n] = left;
                    n += 1;
                }
            }
        }
        if (item.print_ready) {
            if (n < segs.len) segs[n] = "4K ready";
            n += 1;
        }
        text(item.title, theme.FONT_BOLD, size, theme.fade(theme.COLOR_INK, a), 34);
        for (segs[0..@min(n, segs.len)]) |seg| {
            dot(theme.COLOR_PEWTER, size);
            text(seg, theme.FONT_REGULAR, size, theme.fade(theme.COLOR_STONE, a), 34);
        }
    }

    fn upper(self: *VelvetUi, s: []const u8) []const u8 {
        const out = self.ctx.frameAllocator().alloc(u8, s.len) catch return s;
        for (s, 0..) |ch, i| out[i] = std.ascii.toUpper(ch);
        return out;
    }

    fn detailButton(self: *VelvetUi, app: *const core.AppState, item: *const core.MediaItem, act: core.types.DetailAction, focused: bool, width: f32) void {
        const label: []const u8 = switch (act) {
            .play => if (item.resumesOnPlay()) "Resume" else if (item.up_next) |next| self.fmt("Play {s}", .{self.episodeTag(next.season, next.episode)}) else "Play",
            .choose_source => "Choose Source",
            .play_from_beginning => "From Beginning",
            .episodes => "Episodes",
            .trailer_audio => if (app.trailer_muted) "Unmute Trailer" else "Mute Trailer",
            .mark_watched => if (!item.isWatched()) "Mark Watched" else if (focused) "Mark Unwatched" else "Watched",
            .toggle_saved => if (item.saved) "Saved" else "Save",
            .radar => app.radarLabel(item),
            .remove_history => switch (app.detail_history_state) {
                .idle => "Remove from History",
                .removing => "Removing…",
                .removed => "Undo",
                .restoring => "Restoring…",
            },
        };
        const ic: custom.IconKind = switch (act) {
            .play => .play,
            .choose_source => .sources,
            .play_from_beginning => .restart,
            .episodes => .episodes,
            .trailer_audio => if (app.trailer_muted) .speaker else .speaker_muted,
            .mark_watched => .check,
            .toggle_saved => if (item.saved) .bookmark_filled else .bookmark,
            .radar => .search,
            .remove_history => switch (app.detail_history_state) {
                .idle, .removing => .remove,
                .removed, .restoring => .undo,
            },
        };
        // Velvet v3: only the focused action wears dyed With-Nap felt + 2px Quiet Champagne rim;
        // every unfocused button (including Play when focus moves elsewhere) rests in a quiet plate.
        const glow: ?*anyopaque = if (focused) self.focusedButtonPill(12.0, 22.0, 1.0) else null;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("detail.action.{s}", .{@tagName(act)}),
                .role = .button,
                .label = label,
                .focused = focused,
                .actions = activate,
                .disabled = act == .remove_history and (app.detail_history_state == .removing or app.detail_history_state == .restoring),
            }) else .{},
            .layout = .{
                .sizing = fixed(width, 64),
                .padding = .{ .left = 20, .right = 20 },
                .childGap = 12,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 20),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = if (focused) theme.COLOR_TRANSPARENT else theme.withAlpha(theme.COLOR_INK, 40), .width = clay_wrap.borderAll(1) },
            .clip = .{ .horizontal = true },
            .custom = .{ .customData = glow },
        });
        const fg = theme.COLOR_INK;
        const icon_sz: f32 = if (ic == .restart) 24 else if (ic == .remove or ic == .undo) 22 else 20;
        const font = if (focused) theme.FONT_BOLD else theme.FONT_REGULAR;
        const fitted = self.fitText(label, font, theme.SIZE_BUTTON, 18, @max(64.0, width - 40.0 - icon_sz - 12.0));
        const icon_col = if (act == .toggle_saved and item.saved) theme.COLOR_LAMP else fg;
        self.icon(ic, icon_sz, theme.norm(icon_col));
        text(fitted.s, font, fitted.size, fg, 34);
        close();
    }

    // =========================================================================
    // SEASONS & EPISODES (Fable expanding rows)
    // =========================================================================
    fn buildSeriesScreen(self: *VelvetUi, app: *const core.AppState) void {
        self.buildBackdrop(app, .editorial);
        const series = &app.series;

        // Top: ← TV Shows + Mono clock
        open(.{
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH - SERIES_LEFT_X - PAD_X, TOPBAR_H),
                .childGap = 16,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(SERIES_LEFT_X, TOPBAR_Y, 10),
        });
        text(app.section.label(), theme.FONT_SERIF, theme.SIZE_WORDMARK, theme.COLOR_INK, 52);
        growX();
        var clk_buf: [24]u8 = undefined;
        text(self.dupeStr(app.clock.formatNow(&clk_buf)), theme.FONT_MONO, theme.SIZE_CLOCK, theme.COLOR_INK, 34);
        close();

        // ---- Left editorial column
        if (series.item) |*item| {
            openAbs(SERIES_LEFT_X, 160, SERIES_LEFT_W, 520, 10, clay.CLAY_TOP_TO_BOTTOM, 0);
            self.clearlogo(item, SERIES_LEFT_W, 150, 56, 2, 1.0);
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
            // Long show synopses end on a word with `…` (5 lines) instead of being guillotined by the clip.
            open(.{ .layout = .{ .sizing = fixed(SERIES_LEFT_W, 5 * 33) }, .clip = .{ .vertical = true } });
            textWrap(self.clampLines(item.overview, theme.FONT_REGULAR, theme.SIZE_BODY, SERIES_LEFT_W, 5), theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 33);
            close();
            close();
        }

        // Season stack (bottom-anchored, windowed to 4 rows)
        const n_seasons = series.seasons.len;
        const show_spine_ratings = core.types.showSpineRatings(series.seasons, series.work_native);
        if (n_seasons > 0) {
            const visible: usize = @min(n_seasons, 4);
            const stack_h = @as(f32, @floatFromInt(visible)) * S.SEASON_ROW_H;
            const focus_idx = if (app.focus_zone == .series_seasons) app.season_idx else series.activeSeasonIndex();
            const first: usize = if (focus_idx >= visible) focus_idx + 1 - visible else 0;
            const stack_top = SEASON_STACK_BOTTOM - stack_h - 1;
            openAbs(SERIES_LEFT_X, stack_top - 34, SERIES_LEFT_W, 26, 10, clay.CLAY_LEFT_TO_RIGHT, 0);
            microCaps("SEASONS", theme.COLOR_PEWTER);
            close();
            open(.{
                .layout = .{ .sizing = fixed(SERIES_LEFT_W, stack_h + 2), .layoutDirection = clay.CLAY_TOP_TO_BOTTOM },
                .floating = rootFloat(SERIES_LEFT_X, stack_top, 10),
                .clip = .{ .vertical = true, .horizontal = true },
            });
            for (first..@min(n_seasons, first + visible)) |si| {
                const s = &series.seasons[si];
                const active = s.season_number == series.active_season;
                const focused = app.focus_zone == .series_seasons and si == app.season_idx;
                rect(SERIES_LEFT_W, 1, theme.COLOR_DIVIDER, 0);
                open(.{ .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("series.season.{d}", .{s.season_number}),
                    .role = .list_item,
                    .label = s.name,
                    .value = if (active) "Selected" else "",
                    .focused = focused,
                    .actions = activate,
                }) else .{}, .layout = .{
                    .sizing = fixed(SERIES_LEFT_W, S.SEASON_ROW_H - 1),
                    .childGap = 16,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .childGap = 4, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
                const col = if (focused or active) theme.COLOR_INK else theme.COLOR_PEWTER;
                const name_width = SERIES_LEFT_W - 190;
                const fit = self.fitText(s.name, theme.FONT_SERIF, theme.SIZE_SEASON, 30, name_width);
                text(fit.s, theme.FONT_SERIF, fit.size, col, 50);
                open(.{
                    .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(2) } },
                    .backgroundColor = if (focused) theme.COLOR_FOCUS_RING else if (active) self.dyeLine(1.0) else theme.COLOR_TRANSPARENT,
                });
                close();
                close();
                growX();
                const count = if (s.episode_count == 0)
                    null
                else if (s.watched_count) |seen|
                    self.fmt("{d} of {d}", .{ @min(seen, s.episode_count), s.episode_count })
                else
                    self.fmt("{d}", .{s.episode_count});
                if (show_spine_ratings) {
                    open(.{ .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFixed(106), .height = clay_wrap.sizingFit() },
                        .childGap = 2,
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT },
                        .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                    } });
                    if (count) |label| text(label, theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_STONE, 24);
                    if (s.rating) |score| {
                        open(.{ .layout = .{
                            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(24) },
                            .childGap = 6,
                            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                        } });
                        self.icon(.star, 17, theme.N_STONE);
                        text(self.fmt("{d:.1}", .{score}), theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_STONE, 24);
                        close();
                    }
                    close();
                } else if (count) |label| {
                    text(label, theme.FONT_REGULAR, theme.SIZE_METADATA, theme.COLOR_STONE, 35);
                }
                if (s.episode_count > 0 and s.watched_count != null) {
                    const seen = s.watched_count.?;
                    const frac = @as(f32, @floatFromInt(seen)) / @as(f32, @floatFromInt(s.episode_count));
                    self.ring(30, frac, seen >= s.episode_count, 0.9);
                } else if (show_spine_ratings or s.episode_count > 0) {
                    space(30, 1);
                }
                close();
            }
            rect(SERIES_LEFT_W, 1, theme.COLOR_DIVIDER, 0); // delicate closing hairline
            close();
        }

        // Micro-caps context line above the episode list: "SEASON 1 · 10 EPISODES"
        if (series.seasons.len > 0 or series.episodes.len > 0) {
            openAbs(EP_LIST_X + 8, EP_LIST_TOP - 36, EP_LIST_W, 26, 10, clay.CLAY_LEFT_TO_RIGHT, 0);
            const n_eps = series.episodes.len;
            const plural: []const u8 = if (n_eps == 1) "EPISODE" else "EPISODES";
            microCaps(if (series.active_season == 0)
                self.fmt("SPECIALS  ·  {d} {s}", .{ n_eps, plural })
            else
                self.fmt("SEASON {d}  ·  {d} {s}", .{ series.active_season, n_eps, plural }), theme.COLOR_PEWTER);
            close();
        }
        // Series header chips (`Save` / `Saved` and `Mark season watched`), right-aligned on the caps line.
        const show_mark_season = !app.household.guest() and series.episodes.len > 0 and app.canMarkSeason();
        const show_save_chip = !app.household.guest() and series.item != null;
        if (show_save_chip or show_mark_season) {
            open(.{
                .layout = .{
                    .sizing = fixed(660, 34),
                    .childGap = 12,
                    .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .floating = rootFloat(EP_LIST_X + EP_LIST_W - 660, EP_LIST_TOP - 42, 10),
            });
            if (series.item) |it| {
                if (app.canMonitorSeries()) {
                    const radar_on = app.focus_zone == .series_episodes and app.series_ep_focus == .radar;
                    self.libraryChip(radar_on, app.radarSummary(&it) != null, true, 34);
                }
                const save_on = app.focus_zone == .series_episodes and app.series_ep_focus == .save_title;
                self.libraryChip(save_on, it.saved, false, 34);
            }
            if (show_mark_season) {
                const on = app.focus_zone == .series_episodes and app.series_ep_focus == .mark_season;
                const all = app.seasonAllAiredWatched();
                const label: []const u8 = if (!all) "Mark season watched" else if (on) "Mark season unwatched" else "Season watched";
                self.markChip("series.mark_season", label, on, all, 34);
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
            const msg: []const u8 = if (series.loading)
                "Loading episodes…"
            else if (series.load_failed)
                "Couldn’t load episodes — press OK to try again"
            else
                "No episodes listed yet";
            text(msg, theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.COLOR_PEWTER, 40);
            self.seriesExtras(app, 0);
        } else {
            const scroll = app.episode_scroll_y.value;
            const viewport = EP_LIST_BOTTOM - EP_LIST_TOP;
            var y: f32 = 0.0;
            var skipped: f32 = 0.0;
            for (series.episodes, 0..) |*ep, ei| {
                const e = app.episodeExpand(ei);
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
            } else {
                if (skipped > 0.0) space(1, skipped - S.EPISODE_ROW_GAP);
                self.seriesExtras(app, y);
            }
        }
        close();
        // Only with rows to fade: over "Loading episodes…" it would read as a stray darker rectangle.
        if (series.episodes.len > 0 or series.extras.len > 0) {
            self.listFade();
        }

        const back_label = self.fmt("Back to {s}", .{app.section.label()});
        const focused_ep = app.focusedEpisode();
        if (app.focus_zone == .series_extras and app.extra_idx < series.extras.len) {
            self.buildHints(back_label, clipOkLabel(&series.extras[app.extra_idx]), "", 10);
        } else if (app.focus_zone == .series_episodes and app.series_ep_focus == .radar and series.item != null) {
            const summary = app.radarSummary(&series.item.?) orelse "Release Radar";
            self.buildHintsEx("Back", "Episodes", self.fitText(summary, theme.FONT_REGULAR, theme.SIZE_HINT, theme.SIZE_HINT, 850).s, "", 10);
        } else if (app.focus_zone == .series_episodes and focused_ep != null and !app.household.guest()) {
            const ep_watched = focused_ep.?.isWatched();
            const mark_label: []const u8 = if (ep_watched) "Mark unwatched" else "Mark watched";
            switch (app.series_ep_focus) {
                .row => self.buildHintsAside(null, back_label, "Play", "Hold OK for sources", mark_label, 10),
                .mark_episode => self.buildHintsEx("Back", "Episodes", mark_label, "Hold OK for sources", 10),
                .mark_season => self.buildHintsEx(
                    "Back",
                    "Episodes",
                    if (app.seasonAllAiredWatched()) "Mark season unwatched" else "Mark season watched",
                    "",
                    10,
                ),
                .save_title => self.buildHintsEx(
                    "Back",
                    "Episodes",
                    if (series.item != null and series.item.?.saved) "Remove from Saved" else "Save for later",
                    "",
                    10,
                ),
                .radar => {},
            }
        } else {
            self.buildHints(back_label, "Play", "Hold OK for sources", 10);
        }
    }

    /// Extras of the show, below its episodes in the same list. `top` is where they start in it.
    fn seriesExtras(self: *VelvetUi, app: *const core.AppState, top: f32) void {
        const extras = app.series.extras;
        const scroll = app.episode_scroll_y.value;
        const pitch = S.EXTRA_ROW_H + S.EXTRA_ROW_GAP;
        if (extras.len == 0 or top > scroll + EP_LIST_BOTTOM - EP_LIST_TOP + 40.0) return;
        open(.{ .layout = .{ .childGap = @intFromFloat(S.EXTRA_ROW_GAP), .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        open(.{ .layout = .{ .sizing = fixed(EP_LIST_W, S.EXTRAS_HEAD_H - S.EXTRA_ROW_GAP), .padding = .{ .top = 18 } } });
        microCaps(self.fmt("EXTRAS  ·  {d}", .{extras.len}), theme.COLOR_PEWTER);
        close();
        const from = scroll - top - S.EXTRAS_HEAD_H;
        const first = @min(extras.len, @as(usize, @intFromFloat(@max(0.0, @floor((from - 40.0) / pitch)))));
        const last = @min(extras.len, first + 10);
        if (first > 0) space(1, @as(f32, @floatFromInt(first)) * pitch - S.EXTRA_ROW_GAP);
        for (first..last) |i| {
            self.clipRow(app, "series.extra", i, &extras[i], app.focus_zone == .series_extras and i == app.extra_idx, S.EXTRA_ROW_H);
        }
        close();
    }

    fn episodeRow(self: *VelvetUi, app: *const core.AppState, ep: *const core.types.EpisodeItem, idx: usize, e: f32, h: f32) void {
        const focused_row = idx == app.episode_idx;
        const list_focused = app.focus_zone == .series_episodes;
        const pad_x: f32 = 20.0 * e;
        const pad_y: f32 = 10.0 * e;
        const still_w: f32 = 220.0 + (384.0 - 220.0) * e;
        const still_h: f32 = still_w * 9.0 / 16.0;
        const watched = ep.isWatched();
        // The expanded episode stays in view when a header button takes focus.
        const row_has_focus = focused_row and list_focused and app.series_ep_focus == .row;
        const ring_alpha: f32 = if (row_has_focus) e else 0;

        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.unitId("series.episode", ep.unit()),
                .role = .list_item,
                .label = ep.title,
                .focused = row_has_focus,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(EP_LIST_W, h),
                .padding = .{ .left = @intFromFloat(pad_x), .right = @intFromFloat(20.0 + 4.0 * e), .top = @intFromFloat(pad_y), .bottom = @intFromFloat(pad_y) },
                .childGap = @intFromFloat(28.0 + 8.0 * e),
                .childAlignment = .{ .y = if (e > 0.5) clay.CLAY_ALIGN_Y_TOP else clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (ring_alpha > 0.02) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 10.0 * e),
            .cornerRadius = clay_wrap.cornerRadius(16),
            .custom = .{ .customData = if (ring_alpha > 0.02) self.lamp(16, 26, 0.065, ring_alpha) else null },
            .clip = .{ .vertical = true },
        });

        const still_key = ep.still_path orelse "";
        const is_slate = still_key.len == 0;
        // Specials can sit between regular episodes, so they're marked as in the player's episode tray.
        const number = self.unitBadge("", ep);
        const prog: f32 = if (ep.inProgress()) ep.progress.?.percent / 100.0 else -1.0;
        const seed = core.state.hashSeed(ep.title) +% @as(u32, ep.episode);
        const tint = if (app.series.item) |*it| it.palette else core.AdaptivePalette.default;
        self.customBox(still_w, still_h, .{ .kind = .media_card, .payload = .{ .media_card = .{
            .art_key = still_key,
            .fallback_title = if (!is_slate) "" else if (number.len > 0) number else core.types.titleNumber(ep.title) orelse "",
            .fallback_title_size = if (is_slate) (if (e > 0.5) 48 else 32) else 0,
            .seed = seed,
            .is_landscape = true,
            .scale = 1.0,
            .luminance = if (watched and !focused_row) 0.62 else if (focused_row) 1.0 else 0.86,
            .halo = 0.0,
            .focus_rgb = core.Rgb.fromU8(tint.focus_rgb),
            .ambient_rgb = core.Rgb.fromU8(tint.ambient_rgb),
            .corner_radius = 10.0,
            .reduced_motion = app.reduced_motion,
            .bottom_scrim = 0.0,
            .progress = prog,
            .hairline = true,
            .slate = is_slate,
            .blur = app.blur_unwatched_episodes and !watched and !is_slate,
        } } });

        if (e > 0.5) {
            // Expanded: kicker, large serif title, 3-line overview
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingGrow() }, .padding = .{ .top = 4 }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
            var is_next = false;
            if (app.series.next_up) |n| is_next = n.unit().eql(ep.unit());
            const in_progress = ep.inProgress();
            var kicker: []const u8 = if (ep.season == 0)
                self.fmt("Special {d}", .{core.types.specialNumber(ep.episode)})
            else if (is_next)
                "Up Next"
            else if (in_progress)
                "Continue"
            else if (number.len == 0)
                core.types.titleNumber(ep.title) orelse "Episode"
            else
                self.fmt("Episode {d}", .{ep.episode});
            if (in_progress) {
                if (ep.remainingMins()) |mins| kicker = self.fmt("{s}  ·  {d} min left", .{ kicker, mins });
            } else if (ep.season != 0 and (ep.runtime_mins orelse 0) > 0) {
                kicker = self.fmt("{s}  ·  {d} min", .{ kicker, ep.runtime_mins.? });
            }
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(30) }, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            text(kicker, theme.FONT_REGULAR, theme.SIZE_HINT, if (is_next or in_progress or focused_row) self.dyeMuted(1.0) else theme.COLOR_STONE, 30);
            if (ep.displayRating()) |r| {
                open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(30) }, .padding = .{ .left = 10 }, .childGap = 8, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
                dot(if (focused_row) self.dyeMuted(0.75) else theme.COLOR_PEWTER, theme.SIZE_HINT);
                self.icon(.star, @floatFromInt(theme.SIZE_HINT - 6), if (focused_row) theme.rgbNorm(self.ui_dye.muted, 1.0) else theme.N_STONE);
                text(self.fmt("{d:.1}", .{r}), theme.FONT_REGULAR, theme.SIZE_HINT, if (focused_row) self.dyeMuted(1.0) else theme.COLOR_STONE, 30);
                close();
            }
            growX();
            if (focused_row and list_focused and app.episodeAired(ep) and !app.household.guest()) {
                // Inline `Mark watched` chip: Right from the row focuses it, OK toggles.
                const on_chip = app.series_ep_focus == .mark_episode;
                const label: []const u8 = if (!watched) "Mark watched" else if (on_chip) "Mark unwatched" else "Watched";
                self.markChip("series.mark_episode", label, on_chip, watched, 30);
            } else if (watched) self.ring(26, 1.0, true, 0.90);
            close();
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(52) }, .childGap = 18, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT }, .clip = .{ .horizontal = true, .vertical = true } });
            var title_w: f32 = 610;
            if (!is_slate and number.len > 0) {
                text(number, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE_FOCUS, if (focused_row) self.dyeMuted(1.0) else theme.COLOR_PEWTER, 52);
                // The title's usual 560 leaves 50 for the number and its gap.
                title_w = 560 - @max(0, self.measure(number, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE_FOCUS) + 18 - 50);
            }
            text(self.fitText(ep.title, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE_FOCUS, theme.SIZE_EPISODE_TITLE_FOCUS, title_w).s, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE_FOCUS, if (focused_row) self.dyeInk(1.0) else theme.COLOR_INK, 52);
            close();
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(99) } }, .clip = .{ .vertical = true } });
            textWrap(self.clampLines(ep.overview, theme.FONT_REGULAR, theme.SIZE_BODY, EP_LIST_W - 456.0, 3), theme.FONT_REGULAR, theme.SIZE_BODY, theme.COLOR_BODY, 33);
            close();
            close();
        } else {
            var title_w: f32 = 560;
            if (!is_slate and number.len > 0) {
                const number_w = @max(44, self.measure(number, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE));
                title_w -= number_w - 44;
                open(.{ .layout = .{ .sizing = fixed(number_w, 44), .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
                text(number, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE, theme.COLOR_PEWTER, 44);
                close();
            }
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(46) } }, .clip = .{ .horizontal = true, .vertical = true } });
            text(self.fitText(ep.title, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE, theme.SIZE_EPISODE_TITLE, title_w).s, theme.FONT_SERIF, theme.SIZE_EPISODE_TITLE, if (watched) theme.COLOR_BODY else theme.COLOR_INK, 46);
            close();
            if (ep.displayRating()) |r| {
                open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(34) }, .childGap = 6, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
                self.icon(.star, @floatFromInt(theme.SIZE_BUTTON - 6), theme.N_STONE);
                text(self.fmt("{d:.1}", .{r}), theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.COLOR_STONE, 34);
                close();
            }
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
        const has_cue = app.source_picker.hasInlineCue();
        const has_season = app.source_picker.hasSeasonLine();
        const season_h: f32 = if (has_season) 38.0 else 0.0;
        const modal_h: f32 = if (has_cue) 814 else 748;
        const list_h: f32 = 492.0;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "picker",
                .role = .dialog,
                .label = "Choose source",
                .modal = app.source_picker.open,
            }) else .{},
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            },
            .backgroundColor = theme.rgba(10, 9, 8, 214.0 * a),
            .floating = rootFloat(0, 0, 60),
        });
        open(.{
            .layout = .{
                .sizing = fixed(1340, modal_h + season_h),
                .padding = .{ .left = 36, .right = 36, .top = 30, .bottom = 26 },
                .childGap = if (has_cue) 14 else 18,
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
            var buf: [128]u8 = undefined;
            if (resp.notice(&buf)) |notice| {
                text(self.fmt("{s}", .{notice}), theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 30);
            } else text(self.fmt("{d} sources  ·  {d} ms", .{ resp.candidates.len, resp.elapsed_ms }), theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 30);
        }
        close();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(1) } }, .backgroundColor = theme.fade(theme.COLOR_DIVIDER, a) });
        close();

        // Inline two-stop starting-point cue row: Left/Right picks From Beginning vs Resume without stacking a second modal
        if (has_cue) {
            self.buildSourcePickerCueRow(app, a);
        }

        // Ranked rows — strictly bounded & clipped — then the reserved 30px Print slot (no layout jump).
        open(.{ .layout = .{ .sizing = fixed(1268, list_h + 8.0 + 30.0 + season_h), .childGap = 8, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        open(.{
            .layout = .{
                .sizing = fixed(1268, list_h),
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
            const pitch = S.SOURCE_ROW_PITCH;
            const scroll = app.source_picker.scroll_y.value;
            const first = @min(max_rows, @as(usize, @intFromFloat(@max(0.0, @floor(scroll / pitch) - 1.0))));
            const last = @min(max_rows, @as(usize, @intFromFloat(@ceil((scroll + list_h - 6.0) / pitch) + 1.0)));
            if (first > 0) space(1, @as(f32, @floatFromInt(first)) * pitch - 12.0);
            const is_optical_room = app.effectiveAudioOutput() == .optical_spdif;
            for (resp.candidates[first..last], first..) |*cand, idx| self.sourceRow(idx, cand, idx == app.source_picker.selected_idx, is_optical_room, a);
        } else if (app.source_picker.load_failed) {
            text("Couldn’t load sources — press Back to close.", theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.fade(theme.COLOR_STONE, a), 34);
        } else {
            text("Finding the best sources for your setup…", theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.fade(theme.COLOR_STONE, a), 34);
        }
        close();
        // Reserve one line across all rows so focus travel never reflows
        // the list. Keep the existing delayed Print provenance below it.
        if (has_season) {
            open(.{ .layout = .{
                .sizing = fixed(1268, 30),
                .padding = .{ .left = 154 },
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            } });
            const idx = app.source_picker.selected_idx;
            if (app.source_picker.response) |resp| {
                if (idx < resp.candidates.len) {
                    if (resp.candidates[idx].season_line) |line| {
                        const fit = self.fitText(line, theme.FONT_REGULAR, 23, 20, 1090.0);
                        self.sourceText("picker.season", idx, line, fit.s, theme.FONT_REGULAR, fit.size, theme.fade(theme.COLOR_BODY, a), 30);
                    }
                }
            }
            close();
        }
        self.buildSourcePickerPrintSlot(app, a);
        close();

        const selected_vetoed = blk: {
            const resp = app.source_picker.response orelse break :blk false;
            if (app.source_picker.selected_idx >= resp.candidates.len) break :blk false;
            break :blk resp.candidates[app.source_picker.selected_idx].veto != 0;
        };
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .childGap = 8, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        text("Up / Down", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text("Choose", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        if (has_cue) {
            dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
            text("Left / Right", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
            text("Starting point", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        }
        dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
        text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text(if (selected_vetoed) "Play anyway" else "Play", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        if (app.source_picker.canForgetPrint()) {
            dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
            text("Hold OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
            text("Forget print", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        }
        dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
        text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text("Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        close();
        close();
        close();
    }

    /// The Print (Fable §4): after a 700 ms dwell the focused source's provenance tokens appear in a
    /// reserved slot aligned to the row text column, led by where they were read from.
    fn buildSourcePickerPrintSlot(self: *VelvetUi, app: *const core.AppState, a: f32) void {
        const slot_w: f32 = 1268.0;
        const text_x: f32 = 154.0; // list pad 4 + row pad 24 + resolution 104 + gap 22
        open(.{ .layout = .{
            .sizing = fixed(slot_w, 30),
            .padding = .{ .left = @intFromFloat(text_x) },
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        if (app.source_picker.printCandidate()) |cand| {
            const pa = app.source_picker.print_fade.level * a;
            const tokens = cand.print orelse "";
            if (pa > core.state.OVERLAY_VISIBLE_EPS and tokens.len > 0) {
                const verified = cand.printVerified();
                const lead: []const u8 = if (verified) "Read from the file" else "From the release name";
                const lead_col = if (verified) theme.COLOR_STONE else theme.COLOR_PEWTER;
                const tok_col = if (verified) theme.COLOR_BODY else theme.COLOR_STONE;
                const sep = "  ·  ";
                const used = self.measure(lead, theme.FONT_REGULAR, 20) + self.measure(sep, theme.FONT_REGULAR, 20);
                const tok_fit = self.fitText(tokens, theme.FONT_REGULAR, 20, 20, @max(80.0, slot_w - text_x - used - 24.0));
                text(lead, theme.FONT_REGULAR, 20, theme.fade(lead_col, pa), 26);
                text(sep, theme.FONT_REGULAR, 20, theme.fade(lead_col, pa), 26);
                self.sourceText("picker.print", app.source_picker.selected_idx, tokens, tok_fit.s, theme.FONT_REGULAR, 20, theme.fade(tok_col, pa), 26);
            }
        }
        close();
    }

    fn buildSourcePickerCueRow(self: *VelvetUi, app: *const core.AppState, a: f32) void {
        const sp = &app.source_picker;
        const p = sp.progress orelse return;
        const fresh = sp.start_fresh;
        const saved_frac = sp.progressFraction();
        const lamp_frac = std.math.clamp(sp.cue_lamp.value, 0.0, 1.0);
        const track_w: f32 = 440.0;

        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "picker.start",
                .role = .toggle,
                .label = "Starting point",
                .value = if (fresh) "From beginning" else "Resume",
                .actions = .{ .adjust = true },
            }) else .{},
            .layout = .{
                .sizing = fixed(1268, 56),
                .padding = .{ .left = 20, .right = 20 },
                .childGap = 16,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = theme.rgba(242, 239, 234, 14.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = self.dyeLine(0.45 * a), .width = clay_wrap.borderAll(1) },
        });

        microCaps("START", self.dyeMuted(a));
        text("0:00", theme.FONT_MONO, theme.SIZE_HINT, theme.fade(if (fresh) theme.COLOR_INK else theme.COLOR_STONE, a), 28);

        // Two-stop inline track (440x24)
        open(.{ .layout = .{ .sizing = fixed(track_w, 24), .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
        // Groove
        open(.{
            .layout = .{ .sizing = fixed(track_w, 4) },
            .backgroundColor = theme.fade(theme.COLOR_BASALT, a),
            .cornerRadius = clay_wrap.cornerRadius(2),
        });
        close();
        // Ghost saved bar
        const saved_w = @max(4.0, track_w * saved_frac);
        open(.{
            .layout = .{ .sizing = fixed(saved_w, 4) },
            .floating = .{ .offset = .{ .x = 0, .y = 10 }, .zIndex = 62, .attachTo = clay.CLAY_ATTACH_TO_PARENT },
            .backgroundColor = theme.withAlpha(theme.COLOR_LAMP, 82.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(2),
        });
        close();
        // Live Quiet Champagne lamplight filament
        if (lamp_frac > 0.005) {
            const fill_w = @min(track_w, @max(4.0, track_w * lamp_frac));
            open(.{
                .layout = .{ .sizing = fixed(fill_w, 4) },
                .floating = .{ .offset = .{ .x = 0, .y = 10 }, .zIndex = 63, .attachTo = clay.CLAY_ATTACH_TO_PARENT },
                .backgroundColor = theme.fade(theme.COLOR_LAMP, a),
                .cornerRadius = clay_wrap.cornerRadius(2),
            });
            close();
        }
        // Head stop (0:00)
        self.cueStopDot(0.0, 12.0, fresh, false, a, 64, true);
        // Saved stop
        self.cueStopDot(track_w * saved_frac, 12.0, !fresh, true, a, 64, true);
        close();

        // Active starting point readout + live Ends at
        var pos_buf: [16]u8 = undefined;
        var end_buf: [16]u8 = undefined;
        const active_label: []const u8 = if (fresh)
            "From Beginning"
        else if (p.position_secs > 0.0)
            self.fmt("Resume · {s}", .{self.dupeStr(core.clock.formatDurationSecs(@floatCast(p.position_secs), &pos_buf))})
        else
            self.fmt("Resume · {d}%", .{@as(u32, @intFromFloat(@round(std.math.clamp(p.percent, 0.0, 100.0))))});
        text(active_label, theme.FONT_BOLD, theme.SIZE_HINT, self.dyeMuted(a), 28);

        growX();
        const mins_opt = if (fresh) sp.totalMins() else sp.remainingMins();
        if (mins_opt) |mins| {
            const ends_str = self.dupeStr(app.clock.formatEndsAt12(mins, &end_buf));
            const dur_label = if (fresh)
                (if (mins >= 60) self.fmt("{d}h {d}m", .{ mins / 60, mins % 60 }) else self.fmt("{d}m", .{mins}))
            else
                (if (mins >= 60) self.fmt("{d}h {d}m left", .{ mins / 60, mins % 60 }) else self.fmt("{d}m left", .{mins}));
            text(dur_label, theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
            dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
            text(self.fmt("Ends at {s}", .{ends_str}), theme.FONT_MONO, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        }
        close();
    }

    /// SDF stop dot (solid dyed line with sheen glow when lit; hollow obsidian ring when resting).
    fn cueStopDot(self: *VelvetUi, cx: f32, cy: f32, lit: bool, dye_ring: bool, a: f32, z: i16, attach_parent: bool) void {
        const size: f32 = if (lit) 18.0 else 14.0;
        const rad: f32 = size * 0.5;
        const lamp_n = [4]f32{ theme.N_LAMP[0], theme.N_LAMP[1], theme.N_LAMP[2], a };
        const pill = custom.CustomElement{ .kind = .focus_pill, .payload = .{ .focus_pill = .{
            .fill_top = if (lit) lamp_n else .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], a },
            .fill_bottom = if (lit) lamp_n else .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], a },
            .border_color = if (lit) .{ 0, 0, 0, 0 } else if (dye_ring) .{ theme.N_LAMP[0], theme.N_LAMP[1], theme.N_LAMP[2], 0.85 * a } else .{ theme.N_PEWTER[0], theme.N_PEWTER[1], theme.N_PEWTER[2], 0.85 * a },
            .border_width = if (lit) 0.0 else 2.0,
            .glow_color = theme.RGB_LAMP,
            .glow_strength = if (lit) 0.20 * a else 0.0,
            .glow_spread = 14.0,
            .corner_radius = rad,
            .fill_fraction = 0.0,
            .fill_accent = .{ 0, 0, 0, 0 },
        } } };
        open(.{
            .layout = .{ .sizing = fixed(size, size) },
            .floating = .{
                .offset = .{ .x = cx - rad, .y = cy - rad },
                .zIndex = z,
                .attachTo = if (attach_parent) clay.CLAY_ATTACH_TO_PARENT else clay.CLAY_ATTACH_TO_ROOT,
            },
            .custom = .{ .customData = self.allocCustom(pill) },
        });
        close();
    }

    // =========================================================================
    // "THE CUE" — LOWER-THIRD TWO-STOP TIMELINE (<18% stepped bridge)
    // =========================================================================
    fn buildResumePromptModal(self: *VelvetUi, app: *const core.AppState) void {
        const rp = &app.resume_prompt;
        const t = rp.tween.eased();
        if (t <= core.state.OVERLAY_VISIBLE_EPS) return;
        const a = t;
        const rise_y: f32 = if (app.reduced_motion) 0.0 else (1.0 - t) * 16.0;
        const fresh = rp.choice == .start_fresh;
        const saved_frac = rp.progressFraction();
        const lamp_frac = std.math.clamp(rp.lamp_frac.value, 0.0, 1.0);

        // Scrims: zero center-screen obstruction during live playback; soft 36% recession outside playback.
        const top_alpha: f32 = if (app.playback.active) 0.0 else 0.36 * a;
        if (top_alpha > 0.005) {
            open(.{
                .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, 580.0) },
                .backgroundColor = theme.rgba(10, 9, 8, 255.0 * top_alpha),
                .floating = rootFloat(0, 0, 68),
            });
            close();
        }
        self.scrim(
            0,
            580.0,
            theme.VIRTUAL_WIDTH,
            180.0,
            .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], top_alpha },
            .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.99 * a },
            false,
            68,
        );
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "resume",
                .role = .dialog,
                .label = "Starting point",
                .modal = rp.open,
            }) else .{},
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, 320.0) },
            .backgroundColor = theme.rgba(10, 9, 8, 253.0 * a),
            .floating = rootFloat(0, 760.0, 68),
        });
        close();

        // Header block (x = 88, y = 768 + rise_y, width = 1744)
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(CONTENT_W), .height = clay_wrap.sizingFit() },
                .childGap = 6,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(PAD_X, 768.0 + rise_y, 70),
        });
        microCaps("STARTING POINT", self.dyeMuted(a));

        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = 18,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_BOTTOM },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        const modal_title = if (rp.title().len > 0) rp.title() else "Saved Progress";
        const title_fit = self.fitText(modal_title, theme.FONT_SERIF, theme.SIZE_SEASON, 28, 760.0);
        text(title_fit.s, theme.FONT_SERIF, title_fit.size, theme.fade(theme.COLOR_INK, a), 50);
        if (rp.subtitle().len > 0) {
            const sub_fit = self.fitText(rp.subtitle(), theme.FONT_REGULAR, theme.SIZE_BODY, 20, 520.0);
            text(sub_fit.s, theme.FONT_REGULAR, sub_fit.size, theme.fade(theme.COLOR_STONE, a), 36);
        }
        growX();

        // Live wall-clock consequence readout ("30m left · Ends at 9:13 PM" vs "51m · Ends at 9:34 PM")
        var end_buf: [16]u8 = undefined;
        const mins_opt = if (fresh) rp.totalMins() else rp.remainingMins();
        if (mins_opt) |mins| {
            const dur_label = if (fresh)
                (if (mins >= 60) self.fmt("{d}h {d}m", .{ mins / 60, mins % 60 }) else self.fmt("{d}m", .{mins}))
            else
                (if (mins >= 60) self.fmt("{d}h {d}m left", .{ mins / 60, mins % 60 }) else self.fmt("{d}m left", .{mins}));
            const ends_str = self.dupeStr(app.clock.formatEndsAt12(mins, &end_buf));
            open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .childGap = 10, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
            text(dur_label, theme.FONT_REGULAR, theme.SIZE_METADATA, theme.fade(theme.COLOR_STONE, a), 36);
            dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_METADATA);
            text(self.fmt("Ends at {s}", .{ends_str}), theme.FONT_MONO, theme.SIZE_CLOCK, theme.fade(theme.COLOR_INK, a), 36);
            close();
        }
        close();
        close();

        // Two-stop timeline track at exact OSD scrub bar coordinates (x = 88, y = 898 + rise_y)
        const track_x: f32 = PAD_X;
        const track_y: f32 = 898.0 + rise_y;
        const track_w: f32 = 1620.0;
        const track_cy: f32 = track_y + 2.0;

        // Groove
        open(.{
            .layout = .{ .sizing = fixed(track_w, 4.0) },
            .floating = rootFloat(track_x, track_y, 70),
            .backgroundColor = theme.fade(theme.COLOR_BASALT, a),
            .cornerRadius = clay_wrap.cornerRadius(2),
        });
        close();
        // Ghost bookmark bar (kept softly visible when rewound to 0:00)
        const saved_w = @min(track_w, @max(4.0, track_w * saved_frac));
        open(.{
            .layout = .{ .sizing = fixed(saved_w, 4.0) },
            .floating = rootFloat(track_x, track_y, 71),
            .backgroundColor = theme.withAlpha(theme.COLOR_LAMP, 78.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(2),
        });
        close();
        // Active Quiet Champagne lamplight fill tracking lamp_frac spring
        if (lamp_frac > 0.005) {
            const fill_w = @min(track_w, @max(4.0, track_w * lamp_frac));
            open(.{
                .layout = .{ .sizing = fixed(fill_w, 4.0) },
                .floating = rootFloat(track_x, track_y, 72),
                .backgroundColor = theme.fade(theme.COLOR_LAMP, a),
                .cornerRadius = clay_wrap.cornerRadius(2),
            });
            close();
        }

        // Total duration label right-aligned to x = 1832
        var dur_buf: [16]u8 = undefined;
        if (rp.duration_secs) |d| {
            if (d > 1.0) {
                const dur_str = self.dupeStr(core.clock.formatDurationSecs(@floatCast(d), &dur_buf));
                open(.{
                    .layout = .{
                        .sizing = fixed(112.0, 28.0),
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT, .y = clay.CLAY_ALIGN_Y_CENTER },
                    },
                    .floating = rootFloat(track_x + track_w + 12.0, track_cy - 14.0, 72),
                });
                text(dur_str, theme.FONT_MONO, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
                close();
            }
        }

        // Two SDF stops (head at 0:00, bookmark at saved_frac)
        const stop_x = track_x + track_w * saved_frac;
        if (!rp.resolving) {
            self.cueStopDot(track_x, track_cy, fresh, false, a, 74, false);
            self.cueStopDot(stop_x, track_cy, !fresh, true, a, 74, false);
        } else {
            // Resolving morph: keep active stop lit on the track as it hands off into OSD
            self.cueStopDot(if (fresh) track_x else stop_x, track_cy, true, true, a, 74, false);
        }

        // Plates row (y = 936 + rise_y) — or calm resolving status during stream open
        const plate_y: f32 = 936.0 + rise_y;
        var pos_buf: [16]u8 = undefined;
        if (rp.resolving) {
            const status_lead = if (fresh)
                "Starting from beginning…"
            else if (rp.position_secs > 0.0)
                self.fmt("Starting at {s}…", .{self.dupeStr(core.clock.formatDurationSecs(@floatCast(rp.position_secs), &pos_buf))})
            else
                "Resuming playback…";
            open(.{
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(CONTENT_W), .height = clay_wrap.sizingFixed(64) },
                    .childGap = 16,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .floating = rootFloat(PAD_X, plate_y, 72),
            });
            text(status_lead, theme.FONT_BOLD, theme.SIZE_BUTTON, theme.fade(theme.COLOR_INK, a), 34);
            dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
            text("Finding the best stream…", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
            close();
        } else {
            const from_w: f32 = 268.0;
            const res_w: f32 = 286.0;
            const from_x: f32 = PAD_X;
            const min_res_x: f32 = from_x + from_w + 16.0;
            const max_res_x: f32 = (PAD_X + CONTENT_W) - res_w;
            const res_x: f32 = std.math.clamp(stop_x - res_w * 0.5, min_res_x, max_res_x);
            const stem_top: f32 = track_cy + 9.0;
            const stem_h: f32 = @max(4.0, plate_y - stem_top);
            const stem_col = self.dyeLine(0.75 * a);

            // Connecting 1px champagne stem from lit stop down to focused plate (with stepped bridge when < ~18% or at head)
            if (fresh) {
                const target_x = from_x + 20.0;
                const mid_y = stem_top + @floor(stem_h * 0.45);
                open(.{ .layout = .{ .sizing = fixed(1.0, mid_y - stem_top) }, .floating = rootFloat(track_x, stem_top, 72), .backgroundColor = stem_col });
                close();
                open(.{ .layout = .{ .sizing = fixed(target_x - track_x + 1.0, 1.0) }, .floating = rootFloat(track_x, mid_y, 72), .backgroundColor = stem_col });
                close();
                open(.{ .layout = .{ .sizing = fixed(1.0, plate_y - mid_y) }, .floating = rootFloat(target_x, mid_y, 72), .backgroundColor = stem_col });
                close();
            } else if (stop_x >= res_x + 16.0 and stop_x <= res_x + res_w - 16.0) {
                open(.{ .layout = .{ .sizing = fixed(1.0, stem_h) }, .floating = rootFloat(stop_x, stem_top, 72), .backgroundColor = stem_col });
                close();
            } else {
                const target_x = std.math.clamp(stop_x, res_x + 22.0, res_x + res_w - 22.0);
                const mid_y = stem_top + @floor(stem_h * 0.45);
                const bx0 = @min(stop_x, target_x);
                const bx1 = @max(stop_x, target_x);
                open(.{ .layout = .{ .sizing = fixed(1.0, mid_y - stem_top) }, .floating = rootFloat(stop_x, stem_top, 72), .backgroundColor = stem_col });
                close();
                open(.{ .layout = .{ .sizing = fixed(bx1 - bx0 + 1.0, 1.0) }, .floating = rootFloat(bx0, mid_y, 72), .backgroundColor = stem_col });
                close();
                open(.{ .layout = .{ .sizing = fixed(1.0, plate_y - mid_y) }, .floating = rootFloat(target_x, mid_y, 72), .backgroundColor = stem_col });
                close();
            }

            // Left plate: From Beginning (x = 88)
            open(.{
                .layout = .{ .sizing = fixed(from_w, 64.0) },
                .floating = rootFloat(from_x, plate_y, 73),
            });
            self.modalActionButton("resume.beginning", "From Beginning", .restart, fresh, from_w, a);
            close();

            // Right plate: Resume · MM:SS (clamped under saved stop)
            const resume_label = if (rp.position_secs > 0.0)
                self.fmt("Resume · {s}", .{self.dupeStr(core.clock.formatDurationSecs(@floatCast(rp.position_secs), &pos_buf))})
            else
                self.fmt("Resume · {d}%", .{@as(u32, @intFromFloat(@round(std.math.clamp(rp.percent, 0.0, 100.0))))});
            open(.{
                .layout = .{ .sizing = fixed(res_w, 64.0) },
                .floating = rootFloat(res_x, plate_y, 73),
            });
            self.modalActionButton("resume.continue", resume_label, .play, !fresh, res_w, a);
            close();
        }

        // Bottom-right couch hints (Bold Ivory keys + Stone labels)
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(CONTENT_W), .height = clay_wrap.sizingFit() },
                .childGap = 8,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, 1020.0 + rise_y, 72),
        });
        if (!rp.resolving) {
            text("Left / Right", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
            text("Starting point", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
            dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
            text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
            text("Play", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
            dot(theme.fade(theme.COLOR_PEWTER, a), theme.SIZE_HINT);
        }
        text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text("Cancel", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        close();
    }

    fn containsSourceUrl(s: []const u8) bool {
        return std.mem.find(u8, s, "://") != null or std.mem.find(u8, s, "magnet:?") != null;
    }

    /// External track names, source badges, and release metadata may be supplied as URLs.
    /// Classify the untruncated field, but mask the exact text the viewer actually sees.
    inline fn sourceText(self: *VelvetUi, comptime field: []const u8, idx: usize, original: ?[]const u8, shown: []const u8, font: u16, size: u16, color: clay.Clay_Color, line_h: u16) void {
        if (self.observing() and containsSourceUrl(original orelse shown)) {
            self.privateText(self.fmt(field ++ ".{d}", .{idx}), "Source metadata", .hidden, shown, font, size, color, line_h);
            return;
        }
        text(shown, font, size, color, line_h);
    }

    fn sourceRow(self: *VelvetUi, idx: usize, cand: *const core.StreamCandidate, sel: bool, is_optical_room: bool, a: f32) void {
        const vetoed = cand.veto != 0;
        const row_a = if (vetoed and !sel) a * 0.45 else if (vetoed) a * 0.72 else a;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("picker.source.{d}", .{idx}),
                .role = .list_item,
                .label = self.fmt("Source {d}", .{idx + 1}),
                .value = if (vetoed) "Not recommended" else if (cand.parsed.resolution != 0) self.fmt("{d}p", .{cand.parsed.resolution}) else "Unknown resolution",
                .focused = sel,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(1260, 86),
                .padding = .{ .left = 24, .right = 24 },
                .childGap = 22,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (sel) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 10.0 * row_a),
            .cornerRadius = clay_wrap.cornerRadius(14),
            .custom = .{ .customData = if (sel) self.lamp(14, 22, 0.07, row_a) else null },
        });
        const unknown_res = cand.parsed.resolution == 0;
        const res: []const u8 = switch (cand.parsed.resolution) {
            2160 => "4K",
            1080 => "1080p",
            720 => "720p",
            0 => "—",
            else => "SD",
        };
        const res_col = if (unknown_res) theme.fade(theme.COLOR_PEWTER, row_a) else if (sel and !vetoed) self.dyeInk(row_a) else theme.fade(theme.COLOR_INK, row_a);
        open(.{ .layout = .{ .sizing = fixed(104, 60), .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
        text(res, theme.FONT_SERIF, if (res.len <= 3) 40 else 30, res_col, 50);
        close();

        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFixed(850), .height = clay_wrap.sizingFit() }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM }, .clip = .{ .horizontal = true } });
        const verified = (cand.why & 1) != 0;
        var sz_buf: [24]u8 = undefined;
        const size_str = self.dupeStr(core.clock.formatFileSize(cand.size_bytes, &sz_buf));
        if (cand.provenance) |prov| {
            const prov_col = if (sel) self.dyeInk(row_a) else if (verified) theme.fade(theme.COLOR_BODY, row_a) else theme.fade(theme.COLOR_STONE, row_a);
            const prov_line = if (cand.size_bytes > 0 and size_str.len > 0)
                self.fmt("{s}  ·  {s}", .{ prov, size_str })
            else
                prov;
            self.sourceText("picker.format", idx, null, prov_line, theme.FONT_REGULAR, theme.SIZE_BODY, prov_col, 30);
        } else {
            const hdr = if (cand.parsed.hdr.len > 0 and !std.mem.eql(u8, cand.parsed.hdr, "SDR")) self.fmt("{s}  ·  ", .{cand.parsed.hdr}) else "";
            const kind = if (cand.parsed.is_remux) "Remux  ·  " else if (cand.parsed.is_webdl) "WEB-DL  ·  " else "";
            self.sourceText("picker.format", idx, null, self.fmt("{s}{s}{s}  ·  {s} {s}  ·  {s}", .{ kind, hdr, cand.parsed.codec, cand.parsed.audio, cand.parsed.channels, size_str }), theme.FONT_REGULAR, theme.SIZE_BODY, if (sel) self.dyeInk(row_a) else theme.fade(theme.COLOR_BODY, row_a), 30);
        }
        const warning = cand.veto_line orelse "";
        if (vetoed or warning.len > 0) {
            // Keep warnings legible even when the viewer can choose the copy manually.
            const reason = if (warning.len > 0) warning else "Not recommended for this TV";
            self.sourceText("picker.details", idx, null, reason, theme.FONT_REGULAR, theme.SIZE_OPTICAL, if (sel) self.dyeMuted(a) else theme.fade(theme.COLOR_STONE, a), 26);
        } else if (sel) {
            // The raw release filename only on the selected row: quiet, decision-supporting detail.
            const trunc_title = blk: {
                const max_len: usize = 96;
                if (cand.raw_title.len <= max_len) break :blk cand.raw_title;
                const end = core.state.utf8Floor(cand.raw_title, max_len - 1);
                break :blk self.fmt("{s}…", .{cand.raw_title[0..end]});
            };
            self.sourceText("picker.details", idx, cand.raw_title, trunc_title, theme.FONT_REGULAR, theme.SIZE_OPTICAL, self.dyeMuted(row_a), 26);
        }
        close();

        growX();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .childGap = 4, .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT }, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        const avail = if (cand.cached)
            (if (cand.debrid_provider) |dp| self.fmt("Cached · {s}", .{dp}) else "Cached")
        else
            self.fmt("{d} seeders", .{cand.seeders});
        const avail_col = if (sel) self.dyeInk(row_a) else if (cand.cached and !vetoed) theme.fade(theme.COLOR_INK, row_a) else theme.fade(theme.COLOR_STONE, row_a);
        self.sourceText("picker.provider", idx, null, avail, theme.FONT_REGULAR, theme.SIZE_HINT, avail_col, 30);
        const proven_here = (cand.why & (@as(u64, 1) << 27)) != 0;
        const sub_status: []const u8 = if (vetoed)
            ""
        else if (proven_here)
            "Played cleanly here"
        else if (is_optical_room)
            switch (cand.optical_badge) {
                .optical_native => "Optical native",
                .optical_downmix => "Optical downmix",
                .optical_heavy => "Heavy for optical",
                // The Print already says the audio was read from the file; "unverified" would contradict it.
                .unknown => if (cand.printVerified()) "" else "Audio unverified",
            }
        else
            "";
        if (sub_status.len > 0) {
            const sub_col = if (sel) self.dyeMuted(row_a) else if (proven_here or cand.optical_badge == .optical_native) theme.fade(theme.COLOR_STONE, row_a) else theme.fade(theme.COLOR_PEWTER, row_a);
            text(sub_status, theme.FONT_REGULAR, theme.SIZE_OPTICAL, sub_col, 26);
        }
        close();
        close();
    }

    // =========================================================================
    // TRANSPARENT PLAYBACK OSD (alpha = 0 center over native SurfaceView video)
    // =========================================================================
    fn buildPlaybackOsd(self: *VelvetUi, app: *const core.AppState) void {
        const tray_t = app.episode_tray.tween.eased();
        // House Lights takes the OSD chrome out (200 ms) while the paused OSD stays logically awake.
        const house_k = 1.0 - app.house_chrome.level;
        const raw_a = app.osd_alpha.value * house_k;
        const a = raw_a * (1.0 - tray_t);
        const floor_a = @max(raw_a, tray_t * house_k);
        if (floor_a <= core.state.OVERLAY_VISIBLE_EPS) return;

        // Airy Projection Room scrims: keep live video breathing while holding a continuous
        // bottom floor across OSD <-> Tray handoffs so brightness never dips mid-transition.
        if (a > core.state.OVERLAY_VISIBLE_EPS) {
            self.scrim(0, 0, theme.VIRTUAL_WIDTH, 220, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.62 * a }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, false, 20);
        }
        self.scrim(0, 800, theme.VIRTUAL_WIDTH, 280, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.74 * floor_a }, false, 20);
        if (a <= core.state.OVERLAY_VISIBLE_EPS) return;

        // Top: serif title + quiet stream line; right: clock + Ends at (baseline-aligned)
        openAbs(PAD_X, 52, CONTENT_W, 110, 22, clay.CLAY_LEFT_TO_RIGHT, 20);
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() }, .childGap = 6, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        const queue_opt: ?*const core.types.PlaybackQueuePayload = if (app.playback_queue.payload) |*p| (if (p.active) p else null) else null;
        if (queue_opt) |q| {
            const show_name = if (q.show_title.len > 0) q.show_title else if (app.playback.title().len > 0) app.playback.title() else "Now Playing";
            const fit_show = self.fitText(show_name, theme.FONT_SERIF, theme.SIZE_OSD_TITLE, 28, 1320.0);
            text(fit_show.s, theme.FONT_SERIF, fit_show.size, theme.fade(theme.COLOR_INK, a), 58);

            const title_only = q.episode_title.len > 0 and
                core.types.titleHasNumber(q.current_season, q.current_episode, q.episode_title);
            const code_str = if (title_only) "" else self.episodeTag(q.current_season, q.current_episode);
            const badge = app.playback.badge();
            const code_w = self.measure(code_str, theme.FONT_BOLD, theme.SIZE_HINT + 2);
            const badge_w = if (badge.len > 0) self.measure(badge, theme.FONT_REGULAR, theme.SIZE_BODY) + 32.0 else 0.0;
            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() },
                .childGap = 8,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            if (code_str.len > 0) text(code_str, theme.FONT_BOLD, theme.SIZE_HINT + 2, theme.fade(theme.COLOR_INK, a), 30);
            if (q.episode_title.len > 0) {
                const max_ep_w = @max(220.0, 1320.0 - code_w - badge_w - 28.0);
                const fit_title = self.fitText(q.episode_title, theme.FONT_REGULAR, theme.SIZE_HINT + 2, 20, max_ep_w);
                if (code_str.len > 0) text("·", theme.FONT_REGULAR, theme.SIZE_HINT + 2, theme.fade(theme.COLOR_PEWTER, a), 30);
                text(fit_title.s, theme.FONT_REGULAR, fit_title.size, theme.fade(theme.COLOR_BODY, a), 30);
            }
            if (badge.len > 0) {
                text("·", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_PEWTER, a), 30);
                self.sourceText("osd.badge", 0, null, badge, theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, a), 30);
            }
            close();
        } else {
            const play_title = if (app.playback.title().len > 0) app.playback.title() else "Now Playing";
            const fit_title = self.fitText(play_title, theme.FONT_SERIF, theme.SIZE_OSD_TITLE, 28, 1320.0);
            text(fit_title.s, theme.FONT_SERIF, fit_title.size, theme.fade(theme.COLOR_INK, a), 58);
            if (app.playback.badge().len > 0) self.sourceText("osd.badge", 0, null, app.playback.badge(), theme.FONT_REGULAR, theme.SIZE_HINT + 2, theme.fade(theme.COLOR_STONE, a), 30);
        }
        close();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFit() }, .padding = .{ .top = 10 }, .childGap = 18, .childAlignment = .{ .x = clay.CLAY_ALIGN_X_RIGHT }, .layoutDirection = clay.CLAY_TOP_TO_BOTTOM } });
        var now_buf: [24]u8 = undefined;
        text(self.dupeStr(app.clock.formatNow(&now_buf)), theme.FONT_MONO, theme.SIZE_CLOCK, theme.fade(theme.COLOR_INK, a), 34);
        var end_buf: [24]u8 = undefined;
        text(self.fmt("Ends at {s}", .{app.clock.formatEndsAt12(app.playback.displayRemainingMins(app.seek_step), &end_buf)}), theme.FONT_MONO, theme.SIZE_HINT, self.dyeMuted(a), 30);
        close();
        close();

        var pos_buf: [24]u8 = undefined;
        const pos_str = self.dupeStr(core.clock.formatDurationSecs(app.playback.displayPosSecs(app.seek_step), &pos_buf));
        var dur_buf: [24]u8 = undefined;
        const dur_str = self.dupeStr(core.clock.formatDurationSecs(app.playback.dur_secs, &dur_buf));

        // Progressive tap-skip badge above the left edge of the scrub row (never collides with centered captions)
        const show_skip = app.playback.skip_active or app.playback.skip_linger_secs > 0.0;
        var skip_badge_right: f32 = 0.0;
        // Chapter Snap: a magnetized jump names its chapter on the badge (`+3m · Ch 4 · Title`).
        const snap_chapter: ?usize = if (app.playback.skip_active) app.chapterSnapHot() else null;
        if (show_skip) {
            const skip_delta: i32 = if (app.playback.skip_active)
                app.playback.pendingDeltaSecs(app.seek_step)
            else
                app.playback.skip_last_delta_secs;
            const linger_fade: f32 = if (app.playback.skip_active)
                1.0
            else
                std.math.clamp(app.playback.skip_linger_secs / 0.25, 0.0, 1.0);
            const pa = a * linger_fade;
            if (pa > 0.02) {
                var delta_buf: [24]u8 = undefined;
                const delta_str = self.dupeStr(core.types.SeekStep.formatDelta(skip_delta, &delta_buf));
                var snap_fit: ?Fitted = null;
                if (snap_chapter) |ci| {
                    var snap_buf: [96]u8 = undefined;
                    const snap_label = self.dupeStr(app.chapterSnapLabel(ci, &snap_buf));
                    if (snap_label.len > 0) snap_fit = self.fitText(snap_label, theme.FONT_REGULAR, theme.SIZE_BODY, theme.SIZE_BODY, 460.0);
                }
                skip_badge_right = PAD_X + self.measure(delta_str, theme.FONT_BOLD, theme.SIZE_BODY) + 36.0;
                if (snap_fit) |sf| skip_badge_right += 10.0 + self.measure("·", theme.FONT_REGULAR, theme.SIZE_BODY) + 10.0 + self.measure(sf.s, theme.FONT_REGULAR, sf.size);
                openAbs(PAD_X, 842, CONTENT_W, 46, 12, clay.CLAY_LEFT_TO_RIGHT, 22);
                open(.{
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(44) },
                        .padding = .{ .left = 18, .right = 18 },
                        .childGap = 10,
                        .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                        .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                    },
                    .backgroundColor = theme.rgba(18, 16, 14, 220.0 * pa),
                    .cornerRadius = clay_wrap.cornerRadius(12),
                    .border = .{
                        .color = if (skip_delta != 0)
                            self.dyeLine(0.65 * pa)
                        else
                            theme.withAlpha(theme.COLOR_INK, 44.0 * pa),
                        .width = clay_wrap.borderAll(1),
                    },
                });
                text(
                    delta_str,
                    theme.FONT_BOLD,
                    theme.SIZE_BODY,
                    if (skip_delta != 0) self.dyeInk(pa) else theme.fade(theme.COLOR_STONE, pa),
                    30,
                );
                if (snap_fit) |sf| {
                    text("·", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_PEWTER, pa), 30);
                    text(sf.s, theme.FONT_REGULAR, sf.size, theme.fade(theme.COLOR_INK, pa), 30);
                }
                close();
                close();
            }
        }

        // Chapter Snap pill: names the chapter under the (pending) thumb. Chaptered files only;
        // a snapped jump already names it on the badge.
        if (app.chaptersUsable() and snap_chapter == null) {
            self.buildChapterPill(app, pos_str, dur_str, skip_badge_right, a);
        }

        // Bottom: scrub row and playback controls.
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 40),
                .childGap = 20,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, 898, 22),
        });
        text(pos_str, theme.FONT_MONO, theme.SIZE_CLOCK, theme.fade(theme.COLOR_INK, a), 28);
        var skip_spans: [core.types.MAX_SKIP_SEGMENTS][2]f32 = @splat(.{ 0.0, 0.0 });
        var chapter_ticks: [core.types.MAX_CHAPTER_TICKS]f32 = @splat(0.0);
        if (app.playback.dur_secs >= 120.0) {
            if (app.playback_queue.payload) |*q| {
                if (q.active and app.skip_segments_mode != .off) {
                    for (q.activeSegments(), 0..) |seg, si| {
                        const s = std.math.clamp(seg.start_secs / app.playback.dur_secs, 0.0, 1.0);
                        const e = std.math.clamp(seg.end_secs / app.playback.dur_secs, 0.0, 1.0);
                        if (e > s) skip_spans[si] = .{ s, e };
                    }
                }
            }
        }
        // Playback-info chapters (<= 16) when the file has them, else the episodic queue's ticks.
        _ = app.scrubTicks(&chapter_ticks);
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "osd.scrub",
                .role = .slider,
                .label = "Playback position",
                .value = pos_str,
                .focused = app.focus_zone == .playback_osd and app.playback.osd_control == .scrub,
                .actions = .{ .focus = true, .adjust = true, .click = true },
            }) else .{},
            .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(40) } },
            .custom = .{ .customData = self.allocCustom(.{ .kind = .scrub_bar, .payload = .{ .scrub_bar = .{
                .fraction = app.playback.displayProgressFraction(app.seek_step),
                .focused = app.playback.osd_control == .scrub,
                .accent_rgb = .{ .r = theme.RGB_LAMP[0], .g = theme.RGB_LAMP[1], .b = theme.RGB_LAMP[2] },
                .alpha = a,
                .thin = false,
                .skip_spans = skip_spans,
                .ticks = chapter_ticks,
                .hot_tick = app.chapterSnapHotFraction(),
            } } }) },
        });
        close();
        text(dur_str, theme.FONT_MONO, theme.SIZE_CLOCK, theme.fade(theme.COLOR_STONE, a), 28);
        close();

        openAbs(PAD_X, 956, CONTENT_W, 56, 22, clay.CLAY_LEFT_TO_RIGHT, 12);
        var buf: [core.types.OsdControl.count - 1]core.types.OsdControl = undefined;
        const controls = app.osdControlOrder(&buf);
        for (controls) |control| self.osdButton(app, control, controls.len, a);
        growX();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(56) }, .childGap = 10, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER }, .layoutDirection = clay.CLAY_LEFT_TO_RIGHT } });
        // Self-retiring signifier: teach "Down Episodes" on the control bar for the first 2 opens,
        // then quiet down to only the whisper-thin bottom-center edge pull below.
        if (app.playback_queue.active() and app.playback.osd_control != .scrub and app.tray_hint_uses < core.state.TRAY_HINT_RETIRE_USES) {
            text("Down", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
            text("Episodes", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, a), 28);
            text("·", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 28);
        }
        text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text(if (app.playback.paused) "Resume" else "Hide", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, a), 28);
        close();
        close();

        // Permanent quiet physical edge signifier (64x3px bottom-center pull) whenever Episodes exist below
        if (app.playback_queue.active()) {
            const pull_a: f32 = if (app.playback.osd_control != .scrub) 115.0 * a else 68.0 * a;
            open(.{
                .layout = .{ .sizing = fixed(64, 3) },
                .backgroundColor = theme.rgba(242, 239, 234, pull_a),
                .cornerRadius = clay_wrap.cornerRadius(1.5),
                .floating = rootFloat((theme.VIRTUAL_WIDTH - 64.0) * 0.5, 1044.0, 22),
            });
            close();
        }
    }

    /// Chapter Snap pill (Fable §3): names the chapter under the (pending) scrub thumb, centered on
    /// the thumb, clamped to the bar, yielding 12px to the tap-skip badge. Never shown without chapters.
    fn buildChapterPill(self: *VelvetUi, app: *const core.AppState, pos_str: []const u8, dur_str: []const u8, skip_badge_right: f32, a: f32) void {
        if (a <= 0.02) return;
        var label_buf: [64]u8 = undefined;
        const label = self.dupeStr(app.chapterPillLabel(app.currentChapterIndex(), &label_buf));
        if (label.len == 0) return;
        const pending = app.playback.skip_active or app.playback.seek_settle_secs > 0.0;
        const pad: f32 = 18.0;
        const max_w: f32 = 520.0;
        const fit = self.fitText(label, theme.FONT_REGULAR, theme.SIZE_BODY, theme.SIZE_BODY, max_w - pad * 2.0);
        const pill_w = @min(max_w, @ceil(self.measure(fit.s, theme.FONT_REGULAR, fit.size)) + pad * 2.0);

        // Mirror the scrub row geometry: pos text, 20 gap, bar (shader pads the thumb 10px), 20 gap, dur.
        const pos_w = self.measure(pos_str, theme.FONT_MONO, theme.SIZE_CLOCK);
        const dur_w = self.measure(dur_str, theme.FONT_MONO, theme.SIZE_CLOCK);
        const bar_x = PAD_X + pos_w + 20.0;
        const bar_w = @max(pill_w, CONTENT_W - pos_w - dur_w - 40.0);
        const thumb_x = bar_x + 10.0 + (bar_w - 20.0) * app.playback.displayProgressFraction(app.seek_step);
        var x = @max(bar_x, @min(thumb_x - pill_w * 0.5, bar_x + bar_w - pill_w));
        if (skip_badge_right > 0.0) x = @max(x, skip_badge_right + 12.0);
        x = @min(x, PAD_X + CONTENT_W - pill_w);

        open(.{
            .layout = .{
                .sizing = fixed(pill_w, 44),
                .padding = .{ .left = @intFromFloat(pad), .right = @intFromFloat(pad) },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = theme.rgba(18, 16, 14, 219.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{
                .color = if (pending) self.dyeLine(0.65 * a) else theme.withAlpha(theme.COLOR_INK, 43.0 * a),
                .width = clay_wrap.borderAll(1),
            },
            .floating = rootFloat(@round(x), 842, 22),
        });
        text(fit.s, theme.FONT_REGULAR, fit.size, theme.fade(if (pending) theme.COLOR_INK else theme.COLOR_STONE, a), 30);
        close();
    }

    /// Credit Dark (Fable §2): a flat N_CANVAS 0.30 dim plus a bottom scrim beneath the Up Next card.
    fn buildCreditDark(self: *VelvetUi, app: *const core.AppState) void {
        const lv = app.credit_dark.level;
        if (lv <= core.state.OVERLAY_VISIBLE_EPS) return;
        const c = theme.N_CANVAS;
        open(.{
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.rgba(10, 9, 8, 255.0 * 0.30 * lv),
            .floating = rootFloat(0, 0, 24),
        });
        close();
        self.scrim(0, 600, theme.VIRTUAL_WIDTH, 480, .{ c[0], c[1], c[2], 0.0 }, .{ c[0], c[1], c[2], 0.40 * lv }, false, 24);
    }

    /// House Lights (Fable §1): after a long pause the room dims, the OSD steps aside and a quiet
    /// editorial plate names what is paused. The text block drifts a few px so it never burns in.
    fn buildHouseLights(self: *VelvetUi, app: *const core.AppState) void {
        const veil = app.house_veil.level;
        if (veil <= core.state.OVERLAY_VISIBLE_EPS) return;
        const c = theme.N_CANVAS;
        open(.{
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.rgba(10, 9, 8, 255.0 * 0.82 * veil),
            .floating = rootFloat(0, 0, 30),
        });
        close();
        self.scrim(0, 0, 1100, theme.VIRTUAL_HEIGHT, .{ c[0], c[1], c[2], 0.55 * veil }, .{ c[0], c[1], c[2], 0.0 }, true, 30);

        const ta = app.house_text.level;
        if (ta <= core.state.OVERLAY_VISIBLE_EPS) return;
        const tau = std.math.tau;
        const drift = app.house_drift_secs;
        const dx = @round(12.0 * @sin(tau * drift / 180.0));
        const dy = @round(8.0 * @sin(tau * drift / 127.0));
        const block_w: f32 = 1100.0;
        const block_h: f32 = 400.0;
        open(.{
            .layout = .{
                .sizing = fixed(block_w, block_h),
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_BOTTOM },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .floating = rootFloat(PAD_X + dx, 956.0 - block_h + dy, 31),
        });
        microCaps("PAUSED", self.dyeMuted(ta));
        space(1, 14);

        const queue_opt: ?*const core.types.PlaybackQueuePayload = if (app.playback_queue.payload) |*q| (if (q.active) q else null) else null;
        const raw_title = blk: {
            if (queue_opt) |q| {
                if (q.show_title.len > 0) break :blk q.show_title;
            }
            break :blk if (app.playback.title().len > 0) app.playback.title() else "Now Playing";
        };
        const fit = self.fitText(raw_title, theme.FONT_SERIF, theme.SIZE_HERO_SERIF, 44, block_w);
        text(fit.s, theme.FONT_SERIF, fit.size, theme.fade(theme.COLOR_INK, ta), fit.size + 8);
        if (queue_opt) |q| {
            space(1, 6); // keeps title descenders clear of the episode line's caps
            const ep_line = self.unitLine(" · ", q.current_season, q.current_episode, q.episode_title);
            const ep_fit = self.fitText(ep_line, theme.FONT_REGULAR, 25, 25, block_w);
            text(ep_fit.s, theme.FONT_REGULAR, 25, theme.fade(theme.COLOR_BODY, ta), 34);
        }
        space(1, 18);
        var pos_buf: [24]u8 = undefined;
        const pos_str = self.dupeStr(core.clock.formatDurationSecs(app.playback.displayPosSecs(app.seek_step), &pos_buf));
        const time_line = if (app.playback.dur_secs > 0.0) blk: {
            var dur_buf: [24]u8 = undefined;
            var end_buf: [24]u8 = undefined;
            const dur_str = self.dupeStr(core.clock.formatDurationSecs(app.playback.dur_secs, &dur_buf));
            const ends = self.dupeStr(app.clock.formatEndsAt12(app.playback.displayRemainingMins(app.seek_step), &end_buf));
            // One single-spaced middle dot, like the episode line above it.
            break :blk self.fmt("{s} / {s} · Ends at {s}", .{ pos_str, dur_str, ends });
        } else pos_str;
        text(time_line, theme.FONT_MONO, theme.SIZE_CLOCK, theme.fade(theme.COLOR_STONE, ta), 34);
        if (app.playback_info.print) |print| {
            if (print.len > 0) {
                space(1, 10);
                const pr_fit = self.fitText(print, theme.FONT_REGULAR, 20, 20, block_w);
                // Read from the file: Stone. From the release name: one step quieter, Pewter.
                const pr_col = if (app.playback_info.print_verified) theme.COLOR_STONE else theme.COLOR_PEWTER;
                self.sourceText("playback.print", 0, print, pr_fit.s, theme.FONT_REGULAR, 20, theme.fade(pr_col, ta), 26);
            }
        }
        close();
    }

    fn buildPlaybackUpNext(self: *VelvetUi, app: *const core.AppState) void {
        const q = if (app.playback_queue.payload) |*p| (if (p.active) p else return) else return;
        const nxt = if (q.next_episode) |*n| n else return;
        const a = app.up_next_tween.eased();
        if (a <= core.state.OVERLAY_VISIBLE_EPS) return;

        const counting = app.up_next_countdown_active;
        const slide: f32 = if (app.reduced_motion) 0.0 else (1.0 - a) * 18.0;
        const card_w: f32 = 720.0;
        const card_h: f32 = if (counting) 220.0 else 202.0;
        const card_y: f32 = 1020.0 - card_h;
        const still_w: f32 = 280.0;
        const still_h: f32 = 158.0;

        // Top-lit translucent Projection Glass container with soft elevation shadow
        const glass_bg = self.allocCustom(.{ .kind = .focus_pill, .payload = .{ .focus_pill = .{
            .fill_top = .{ 26.0 / 255.0, 22.0 / 255.0, 19.0 / 255.0, 0.80 * a },
            .fill_bottom = .{ 14.0 / 255.0, 12.0 / 255.0, 10.0 / 255.0, 0.86 * a },
            .border_color = .{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, 0.15 * a },
            .border_width = 1.0,
            .glow_color = .{ 0.0, 0.0, 0.0 },
            .glow_strength = 0.28 * a,
            .glow_spread = 22.0,
            .corner_radius = 18.0,
            .fill_fraction = 0.0,
            .fill_accent = .{ 0, 0, 0, 0 },
        } } });

        open(.{
            .layout = .{
                .sizing = fixed(card_w, card_h),
                .padding = .{ .left = 22, .right = 22, .top = 22, .bottom = 22 },
                .childGap = if (counting) 14 else 0,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .cornerRadius = clay_wrap.cornerRadius(18),
            .custom = .{ .customData = glass_bg },
            .floating = rootFloat(theme.VIRTUAL_WIDTH - PAD_X - card_w, card_y + slide, 25),
        });

        // Main content row: 16:9 still left + metadata/action column right
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(still_h) },
            .childGap = 22,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_TOP },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });

        // Left: 16:9 next-episode still, top- and bottom-aligned with right column
        open(.{
            .layout = .{ .sizing = fixed(still_w, still_h) },
            .cornerRadius = clay_wrap.cornerRadius(12),
            .clip = .{ .horizontal = true, .vertical = true },
            .custom = .{ .customData = self.allocCustom(.{ .kind = .media_card, .payload = .{ .media_card = .{
                .art_key = nxt.still_path orelse q.backdrop_path orelse "",
                .fallback_title = "",
                .fallback_title_size = 0,
                .seed = core.state.hashSeed(q.series_id) +% nxt.episode,
                .is_landscape = true,
                .scale = 1.0,
                .luminance = 0.96,
                .halo = 0.0,
                .focus_rgb = self.ui_dye.sheen,
                .ambient_rgb = app.palette.ambient.current,
                .corner_radius = 12.0,
                .reduced_motion = app.reduced_motion,
                .bottom_scrim = 0.0,
                .progress = -1.0,
                .hairline = true,
                .anchor = .center,
                .alpha = a,
                .blur = app.blur_unwatched_episodes and nxt.still_path != null and !(nxt.watched orelse app.isQueueEpisodeWatched(nxt.unit())),
            } } }) },
        });
        close();

        // Right: Eyebrow + title + dyed With-Nap primary button flush with still bottom
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(still_h) },
            .childGap = 0,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        const kicker = if (nxt.runtime_mins) |m|
            self.fmt("UP NEXT · {s} · {d} MIN", .{ self.unitTag(nxt.season, nxt.episode, nxt.title), m })
        else
            self.fmt("UP NEXT · {s}", .{self.unitTag(nxt.season, nxt.episode, nxt.title)});
        microCaps(kicker, self.dyeMuted(a));
        space(1, 6);
        const clamped_title = self.clampLines(nxt.title, theme.FONT_SERIF, 30, 374.0, 2);
        textWrap(clamped_title, theme.FONT_SERIF, 30, theme.fade(theme.COLOR_INK, a), 35);
        growY();

        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(48) },
            .childGap = 14,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        const glow = self.focusedButtonPill(12.0, 16.0, a);
        const btn_label = if (counting)
            self.fmt("Play Next · {d}s", .{@as(u32, @intFromFloat(@ceil(@max(0.01, app.up_next_countdown_secs))))})
        else
            "Play Next";
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "up_next.play",
                .role = .button,
                .label = "Play next episode",
                .value = nxt.title,
                .focused = app.focus_zone == .playback_up_next,
                .disabled = !app.up_next_tween.open or !app.isUpNextVisible(),
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{
                    .width = if (counting) clay_wrap.sizingFixed(204) else clay_wrap.sizingFit(),
                    .height = clay_wrap.sizingFixed(48),
                },
                .padding = .{ .left = 20, .right = 22 },
                .childGap = 10,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .cornerRadius = clay_wrap.cornerRadius(12),
            .custom = .{ .customData = glow },
        });
        const btn_fg = theme.fade(theme.COLOR_INK, a);
        self.icon(.play, 16, theme.norm(btn_fg));
        text(btn_label, theme.FONT_BOLD, theme.SIZE_BODY, btn_fg, 28);
        close();
        growX();
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(48) },
            .childGap = 8,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text(if (counting) "Cancel" else "Dismiss", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        close();
        close();
        close();
        close();

        // Linear 4px dyed countdown bar spanning the card base (honest 8s grace window)
        if (counting) {
            const bar_w: f32 = card_w - 44.0;
            const fill_up: f32 = std.math.clamp(1.0 - (app.up_next_countdown_secs / core.state.UP_NEXT_COUNTDOWN_SECS), 0.0, 1.0);
            open(.{
                .layout = .{
                    .sizing = fixed(bar_w, 4),
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .backgroundColor = theme.rgba(242, 239, 234, 34.0 * a),
                .cornerRadius = clay_wrap.cornerRadius(2),
            });
            const fill_w = @max(4.0, bar_w * fill_up);
            rect(fill_w, 4.0, theme.fade(theme.COLOR_LAMP, a), 2.0);
            close();
        }
        close();
    }

    /// Peripheral Skip Intro / Skip Recap chip anchored in the 252px right gutter (x <= 1832, clear of centered captions).
    fn buildPlaybackSkipChip(self: *VelvetUi, app: *const core.AppState) void {
        const flashing = app.seg_press_flash_secs > 0.0 and app.seg_press_kind != null;
        const kind = (if (flashing) app.seg_press_kind else app.seg_pill_kind) orelse return;
        const a: f32 = if (flashing)
            std.math.clamp(app.seg_press_flash_secs / 0.06, 0.0, 1.0)
        else
            app.seg_pill_tween.eased();
        if (a <= core.state.OVERLAY_VISIBLE_EPS) return;

        const slide: f32 = if (app.reduced_motion or flashing) 0.0 else (1.0 - a) * 12.0;
        const pill_bg = if (flashing)
            self.focusedButtonPill(12.0, 18.0, a)
        else
            self.lamp(12.0, 16.0, 0.08, a);

        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 56),
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, 836.0 + slide, 24),
        });
        growX();
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "osd.skip",
                .role = .button,
                .label = kind.skipLabelFor(if (app.playback_queue.payload) |q| q.active and q.is_anime else false),
                .focused = app.focus_zone == .playback_skip_segment and !app.seg_undo_active,
                .disabled = !app.seg_pill_tween.open or !app.isSkipChipVisible() or app.seg_undo_active,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(56) },
                .padding = .{ .left = 22, .right = 22 },
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .cornerRadius = clay_wrap.cornerRadius(12),
            .custom = .{ .customData = pill_bg },
        });
        const is_anime = if (app.playback_queue.payload) |*q| (q.active and q.is_anime) else false;
        const ink = theme.fade(theme.COLOR_INK, a);
        text(kind.skipLabelFor(is_anime), theme.FONT_BOLD, theme.SIZE_BUTTON, ink, 30);
        close();
        close();
    }

    /// Quiet 5-second grace-window Undo badge after an automatic chapter skip (`OK Watch Intro`).
    fn buildPlaybackSkipUndo(self: *VelvetUi, app: *const core.AppState) void {
        const kind = app.seg_undo_kind orelse return;
        const a = app.seg_undo_tween.eased();
        if (a <= core.state.OVERLAY_VISIBLE_EPS) return;

        const slide: f32 = if (app.reduced_motion) 0.0 else (1.0 - a) * 10.0;
        const badge_bg = self.allocCustom(.{ .kind = .focus_pill, .payload = .{ .focus_pill = .{
            .fill_top = .{ 20.0 / 255.0, 17.0 / 255.0, 15.0 / 255.0, 0.88 * a },
            .fill_bottom = .{ 14.0 / 255.0, 12.0 / 255.0, 10.0 / 255.0, 0.90 * a },
            .border_color = theme.rgbNorm(self.ui_dye.line, 0.55 * a),
            .border_width = 1.0,
            .glow_color = .{ 0, 0, 0 },
            .glow_strength = 0.0,
            .glow_spread = 0.0,
            .corner_radius = 12.0,
            .fill_fraction = 0.0,
            .fill_accent = .{ 0, 0, 0, 0 },
        } } });

        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 44),
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, 842.0 + slide, 24),
        });
        growX();
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "osd.undo_skip",
                .role = .button,
                .label = kind.watchLabelFor(if (app.playback_queue.payload) |q| q.active and q.is_anime else false),
                .focused = app.focus_zone == .playback_skip_segment and app.seg_undo_active,
                .disabled = !app.seg_undo_tween.open or !app.isSkipUndoVisible(),
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(44) },
                .padding = .{ .left = 18, .right = 18 },
                .childGap = 8,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .cornerRadius = clay_wrap.cornerRadius(12),
            .custom = .{ .customData = badge_bg },
        });
        const is_anime = if (app.playback_queue.payload) |*q| (q.active and q.is_anime) else false;
        text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text(kind.watchLabelFor(is_anime), theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        close();
        close();
    }

    fn buildPlaybackEpisodeTray(self: *VelvetUi, app: *const core.AppState) void {
        const q = if (app.playback_queue.payload) |*p| (if (p.active) p else return) else return;
        const t = app.episode_tray.tween.eased();
        if (t <= core.state.OVERLAY_VISIBLE_EPS) return;

        // Fable rigid drawer slide: translate the entire tray as one unified body at alpha = 1
        // (240ms ease-out in, 180ms out); under reduced motion crossfade cleanly via uAlpha (80ms).
        const tray_h: f32 = 372.0;
        const veil_h: f32 = 110.0;
        const a: f32 = if (app.reduced_motion) t else 1.0;
        const slide: f32 = if (app.reduced_motion) 0.0 else (1.0 - t) * (tray_h + veil_h);
        const tray_y: f32 = theme.VIRTUAL_HEIGHT - tray_h + slide;

        // Soft Mineral Obsidian ramp (no hard hairline border, letting live video breathe above)
        self.scrim(0, tray_y - veil_h, theme.VIRTUAL_WIDTH, veil_h + 1.0, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.55 * a }, false, 29);
        self.scrim(0, tray_y, theme.VIRTUAL_WIDTH, tray_h, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.55 * a }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.82 * a }, false, 29);

        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "tray",
                .role = .dialog,
                .label = "Episodes",
                .modal = app.episode_tray.open,
            }) else .{},
            .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, tray_h),
                .padding = .{ .left = 0, .right = 0, .top = 14, .bottom = 14 },
                .childGap = 8,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.COLOR_TRANSPARENT,
            .floating = rootFloat(0, tray_y, 30),
        });

        // Header row: Multi-season word strip (with warm lamp focus) or single-season title + 22px hints
        open(.{ .layout = .{
            .sizing = fixed(theme.VIRTUAL_WIDTH, 42),
            .padding = .{ .left = PAD_X, .right = PAD_X },
            .childGap = 20,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        const seasons_focused = app.focus_zone == .playback_tray_seasons;
        if (q.seasons.len > 1) {
            const max_tabs: usize = 7;
            const win_start: usize = if (q.seasons.len > max_tabs and app.episode_tray.season_idx >= max_tabs / 2)
                @min(app.episode_tray.season_idx - max_tabs / 2, q.seasons.len - max_tabs)
            else
                0;
            const win_end: usize = @min(q.seasons.len, win_start + max_tabs);
            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(42) },
                .childGap = 16,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            for (q.seasons[win_start..win_end], win_start..) |s, si| {
                const selected = si == app.episode_tray.season_idx;
                const loaded = s.season_number == q.loaded_season;
                const s_label = if (s.season_number == 0) "Specials" else self.fmt("Season {d}", .{s.season_number});
                const is_tab_focused = selected and seasons_focused;
                const col = if (is_tab_focused)
                    self.dyeInk(a)
                else if (loaded)
                    theme.fade(theme.COLOR_INK, a)
                else
                    theme.fade(theme.COLOR_STONE, a);
                const glow: ?*anyopaque = if (is_tab_focused) self.focusedButtonPill(10.0, 14.0, a) else null;
                open(.{
                    .id = if (self.observing()) self.semanticId(.{
                        .id = self.fmt("tray.season.{d}", .{s.season_number}),
                        .role = .tab,
                        .label = s_label,
                        .value = if (loaded) "Selected" else "",
                        .focused = is_tab_focused,
                        .actions = activate,
                    }) else .{},
                    .layout = .{
                        .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(40) },
                        .padding = .{ .left = 14, .right = 14 },
                        .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                        .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                    },
                    .backgroundColor = if (is_tab_focused)
                        theme.COLOR_TRANSPARENT
                    else if (loaded)
                        theme.rgba(242, 239, 234, 18.0 * a)
                    else
                        theme.COLOR_TRANSPARENT,
                    .cornerRadius = clay_wrap.cornerRadius(10),
                    .border = .{
                        .color = if (is_tab_focused)
                            theme.COLOR_TRANSPARENT
                        else if (loaded)
                            theme.withAlpha(theme.COLOR_INK, 54.0 * a)
                        else
                            theme.COLOR_TRANSPARENT,
                        .width = clay_wrap.borderAll(1),
                    },
                    .custom = .{ .customData = glow },
                });
                text(s_label, if (is_tab_focused or loaded) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BUTTON, col, 30);
                close();
            }
            close();
        } else {
            const fit_show = self.fitText(q.show_title, theme.FONT_SERIF, 28, 22, 680.0);
            text(fit_show.s, theme.FONT_SERIF, fit_show.size, theme.fade(theme.COLOR_INK, a), 36);
            text(if (q.loaded_season == 0) self.fmt("Specials  ·  {d} episodes", .{q.episodes.len}) else self.fmt("S{d}  ·  {d} episodes", .{ q.loaded_season, q.episodes.len }), theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        }
        growX();
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(40) },
            .childGap = 12,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text("Play", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        text("·", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 28);
        text("Hold OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text("Sources", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        text("·", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, a), 28);
        text("Up / Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, a), 28);
        text("Close", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_STONE, a), 28);
        close();
        close();

        // Horizontally virtualized 16:9 card strip (exact 5-card 1744px rail)
        const strip_x_pad: f32 = 16.0;
        if (app.episode_tray.loading_season) |ls| {
            open(.{ .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, 280),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            } });
            text(if (ls == 0) "Loading Specials…" else self.fmt("Loading Season {d}…", .{ls}), theme.FONT_REGULAR, theme.SIZE_BUTTON, theme.fade(theme.COLOR_STONE, a), 34);
            close();
            close();
            return;
        }
        if (q.episodes.len == 0) {
            open(.{ .layout = .{
                .sizing = fixed(theme.VIRTUAL_WIDTH, 280),
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
            } });
            text("No episodes listed for this season", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_PEWTER, a), 32);
            close();
            close();
            return;
        }

        const pitch = core.state.TRAY_CARD_PITCH;
        const scroll = @max(0.0, app.episode_tray.scroll_x.value);
        const raw_first: usize = @intFromFloat(@floor(scroll / pitch));
        const first: usize = if (raw_first > 0) raw_first - 1 else 0;
        const last: usize = @min(q.episodes.len, first + 9);
        const leading_x: f32 = @as(f32, @floatFromInt(first)) * pitch - scroll;
        const ep_zone_focused = app.focus_zone == .playback_tray_episodes;

        open(.{ .layout = .{
            .sizing = fixed(theme.VIRTUAL_WIDTH, 282),
            .padding = .{ .left = @intFromFloat(PAD_X - strip_x_pad), .right = @intFromFloat(PAD_X - strip_x_pad) },
        } });
        open(.{
            .layout = .{
                .sizing = fixed(core.state.TRAY_STRIP_WIDTH + strip_x_pad * 2.0, 282),
                .padding = .{ .top = 12 },
                .childGap = @intFromFloat(core.state.TRAY_CARD_GAP),
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .clip = .{ .horizontal = true, .vertical = false, .childOffset = .{ .x = leading_x + strip_x_pad, .y = 0 } },
        });
        for (q.episodes[first..last], first..) |*ep, ei| {
            const focused = ep_zone_focused and ei == app.episode_tray.episode_idx;
            const is_playing_ep = ep.unit().eql(q.currentUnit());
            const is_watched = ep.isWatched();
            const prog_frac: f32 = if (ep.progress) |pr|
                (if (!pr.watched and pr.percent > 0.5) std.math.clamp(pr.percent / 100.0, 0.0, 1.0) else -1.0)
            else
                -1.0;
            const card_x = @as(f32, @floatFromInt(ei)) * pitch - scroll;
            const anchor: custom.ScaleAnchor = if (card_x < 4.0)
                .left
            else if (card_x + core.state.TRAY_CARD_W > core.state.TRAY_STRIP_WIDTH - 4.0)
                .right
            else
                .center;
            const anim = app.episode_tray.card_anims[core.state.AppState.trayAnimSlot(ei)];
            const crosses_rail = card_x < -12.0 or card_x + core.state.TRAY_CARD_W > core.state.TRAY_STRIP_WIDTH + 12.0;

            open(.{ .id = if (self.observing()) self.semanticId(.{
                .id = self.unitId("tray.episode", ep.unit()),
                .role = .list_item,
                .label = ep.title,
                .value = if (is_playing_ep) "Now playing" else if (is_watched) "Watched" else "",
                .focused = focused,
                .actions = activate,
            }) else .{}, .layout = .{
                .sizing = fixed(core.state.TRAY_CARD_W, 264),
                .childGap = 8,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });

            // 16:9 still card with spring focus + unified shader alpha
            open(.{
                .layout = .{ .sizing = fixed(core.state.TRAY_CARD_W, core.state.TRAY_CARD_H) },
                .cornerRadius = clay_wrap.cornerRadius(12),
                .custom = .{ .customData = self.allocCustom(.{ .kind = .media_card, .payload = .{ .media_card = .{
                    .art_key = ep.still_path orelse q.backdrop_path orelse "",
                    .fallback_title = "",
                    .fallback_title_size = 0,
                    .seed = core.state.hashSeed(q.series_id) +% ep.season *% 97 +% ep.episode,
                    .is_landscape = true,
                    .scale = anim.scale.value,
                    .luminance = anim.luminance.value,
                    .halo = anim.halo.value,
                    .focus_rgb = self.ui_dye.sheen,
                    .ambient_rgb = app.palette.ambient.current,
                    .corner_radius = 12.0,
                    .reduced_motion = app.reduced_motion,
                    .bottom_scrim = if (prog_frac >= 0.0) 0.25 else 0.0,
                    .progress = prog_frac,
                    .hairline = true,
                    .anchor = anchor,
                    .bar_inset = 16.0,
                    .alpha = a,
                    .blur = app.blur_unwatched_episodes and ep.still_path != null and !is_watched,
                } } }) },
            });
            close();

            if (!crosses_rail) {
                // Metadata row: dyed line reserved for the 8px playing dot; watched uses quiet radial check
                open(.{ .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(core.state.TRAY_CARD_W), .height = clay_wrap.sizingFixed(24) },
                    .childGap = 8,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                if (is_playing_ep) {
                    rect(8, 8, self.dyeLine(a), 4);
                }
                const meta_col = if (focused or is_playing_ep) theme.fade(theme.COLOR_INK, a) else theme.fade(theme.COLOR_STONE, a);
                const number = self.unitBadge("E", ep);
                // Whatever comes first in the row has no dot before it.
                const lead: []const u8 = if (number.len > 0) "·  " else "";
                if (number.len > 0) text(number, theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, meta_col, 24);
                if (is_playing_ep) {
                    text(self.fmt("{s}Now playing", .{lead}), theme.FONT_REGULAR, theme.SIZE_MICRO_CAPS, theme.fade(theme.COLOR_BODY, a), 24);
                } else {
                    if (ep.runtime_mins) |m| {
                        text(self.fmt("{s}{d}m", .{ lead, m }), theme.FONT_REGULAR, theme.SIZE_MICRO_CAPS, theme.fade(theme.COLOR_PEWTER, a), 24);
                    }
                    if (ep.displayRating()) |r| {
                        if (number.len > 0 or ep.runtime_mins != null) text("·", theme.FONT_REGULAR, theme.SIZE_MICRO_CAPS, theme.fade(theme.COLOR_PEWTER, a), 24);
                        self.icon(.star, @floatFromInt(theme.SIZE_MICRO_CAPS - 6), .{ theme.N_STONE[0], theme.N_STONE[1], theme.N_STONE[2], theme.N_STONE[3] * a });
                        text(self.fmt("{d:.1}", .{r}), theme.FONT_REGULAR, theme.SIZE_MICRO_CAPS, theme.fade(theme.COLOR_PEWTER, a), 24);
                    }
                }
                if (is_watched and !is_playing_ep) {
                    growX();
                    open(.{
                        .layout = .{ .sizing = fixed(20, 20) },
                        .custom = .{ .customData = self.allocCustom(.{ .kind = .radial_progress, .payload = .{ .radial_progress = .{
                            .fraction = 1.0,
                            .watched = true,
                            .accent_rgb = self.ui_dye.line,
                            .alpha = 0.80 * a,
                        } } }) },
                    });
                    close();
                }
                close();

                // Newsreader serif episode title (matches Episodes, Up Next, and Slate)
                const fit_t = self.fitText(ep.title, theme.FONT_SERIF, 25, 21, core.state.TRAY_CARD_W);
                text(fit_t.s, theme.FONT_SERIF, fit_t.size, theme.fade(if (focused or is_playing_ep) theme.COLOR_INK else theme.COLOR_STONE, a), 30);
            }
            close();
        }
        close();
        close();
        close();

        // Subtle Mineral Obsidian edge fades on scrolled edges without obscuring rail-aligned titles
        const total_w = @as(f32, @floatFromInt(q.episodes.len)) * core.state.TRAY_CARD_PITCH - core.state.TRAY_CARD_GAP;
        const mask_a = 0.62 * a;
        if (scroll > 2.0) {
            self.scrim(0, tray_y + 60.0, PAD_X - strip_x_pad, tray_h - 60.0, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], mask_a }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], mask_a }, true, 32);
            self.scrim(PAD_X - strip_x_pad, tray_y + 60.0, 44.0, tray_h - 60.0, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], mask_a }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, true, 32);
        }
        if (scroll + core.state.TRAY_STRIP_WIDTH < total_w - 2.0) {
            const rx = theme.VIRTUAL_WIDTH - PAD_X + strip_x_pad - 44.0;
            self.scrim(rx, tray_y + 60.0, 44.0, tray_h - 60.0, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], mask_a }, true, 32);
            self.scrim(theme.VIRTUAL_WIDTH - PAD_X + strip_x_pad, tray_y + 60.0, PAD_X - strip_x_pad, tray_h - 60.0, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], mask_a }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], mask_a }, true, 32);
        }
    }

    fn buildPostEpisodeSlate(self: *VelvetUi, app: *const core.AppState) void {
        const pe = &app.post_episode;
        const a = pe.tween.eased();
        if (a <= core.state.OVERLAY_VISIBLE_EPS) return;
        const tray_dim: f32 = 1.0 - 0.35 * app.episode_tray.tween.eased();
        const content_a = a * tray_dim;

        // Mineral Obsidian + warmer calm still backdrop (0.52 -> 0.86 so still warmth breathes through)
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "post_episode",
                .role = .dialog,
                .label = "After the episode",
                .modal = pe.active,
            }) else .{},
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.rgba(10, 9, 8, 255.0 * a),
            .floating = rootFloat(0, 0, 18),
        });
        const art_key = pe.stillPath() orelse pe.backdropPath() orelse "";
        const blur_next_still = app.blur_unwatched_episodes and pe.has_next and pe.still_is_next_episode and !pe.next_watched;
        const bg_key = if (blur_next_still) (pe.backdropPath() orelse "") else art_key;
        open(.{
            .layout = .{ .sizing = fixed(theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT) },
            .floating = rootFloat(0, 0, 19),
            .custom = .{ .customData = self.allocCustom(.{ .kind = .ambient_backdrop, .payload = .{ .ambient_backdrop = .{
                .prev_key = bg_key,
                .curr_key = bg_key,
                .prev_seed = core.state.hashSeed(pe.seriesId()),
                .curr_seed = core.state.hashSeed(pe.seriesId()),
                .crossfade = 1.0,
                .ambient_rgb = app.palette.ambient.current,
                .focus_rgb = app.palette.focus.current,
                .mode = .calm,
                .hero_height = 680.0,
            } } }) },
        });
        close();
        self.scrim(0, 0, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.52 * a }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.86 * a }, false, 20);
        if (a < 0.99) {
            self.scrim(0, 0, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 1.0 - a }, .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 1.0 - a }, false, 21);
        }
        close();

        // Top-right clock locked to Velvet's 88px..1832px grid rail
        var clk_buf: [16]u8 = undefined;
        openAbs(PAD_X, 52, CONTENT_W, 40, 22, clay.CLAY_LEFT_TO_RIGHT, 0);
        growX();
        text(self.dupeStr(app.clock.formatNow(&clk_buf)), theme.FONT_MONO, theme.SIZE_CLOCK, theme.fade(theme.COLOR_STONE, content_a), 34);
        close();

        // Unified split composition on the 88px rail: editorial left column (including actions) + right 16:9 still
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 404),
                .childGap = 64,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_TOP },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, 272, 22),
        });
        open(.{ .layout = .{
            .sizing = fixed(976, 404),
            .childGap = 0,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        if (pe.has_next) {
            const kicker = self.fmt("UP NEXT  ·  {s}", .{self.unitTag(pe.next_season, pe.next_episode, pe.nextTitle())});
            microCaps(kicker, self.dyeMuted(content_a));
            space(1, 16);
            const headline = self.clampLines(pe.nextTitle(), theme.FONT_SERIF, 54, 956.0, 2);
            textWrap(headline, theme.FONT_SERIF, 54, theme.fade(theme.COLOR_INK, content_a), 62);
            space(1, 14);
            const sub = if (pe.showTitle().len > 0 and pe.next_runtime_mins != null)
                self.fmt("{s}  ·  {d} min", .{ pe.showTitle(), pe.next_runtime_mins.? })
            else if (pe.showTitle().len > 0)
                pe.showTitle()
            else if (pe.next_runtime_mins) |m|
                self.fmt("{d} min", .{m})
            else
                "";
            if (sub.len > 0) {
                text(self.fitText(sub, theme.FONT_REGULAR, theme.SIZE_METADATA, 20, 956.0).s, theme.FONT_REGULAR, theme.SIZE_METADATA, theme.fade(theme.COLOR_STONE, content_a), 34);
            }
            if (pe.nextOverview().len > 0) {
                space(1, 18);
                textWrap(self.clampLines(pe.nextOverview(), theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, 880.0, 3), theme.FONT_REGULAR, theme.SIZE_SYNOPSIS, theme.fade(theme.COLOR_BODY, content_a), 34);
            }
        } else {
            microCaps(self.fmt("EPISODE COMPLETE  ·  {s}", .{self.unitTag(pe.completed_season, pe.completed_episode, pe.completedTitle())}), self.dyeMuted(content_a));
            space(1, 16);
            const headline_raw = if (pe.showTitle().len > 0)
                self.fmt("All caught up on {s}", .{pe.showTitle()})
            else
                "All caught up";
            textWrap(self.clampLines(headline_raw, theme.FONT_SERIF, 54, 956.0, 2), theme.FONT_SERIF, 54, theme.fade(theme.COLOR_INK, content_a), 62);
            space(1, 14);
            const sub = self.fmt("{s} complete", .{self.unitLine("  ·  ", pe.completed_season, pe.completed_episode, pe.completedTitle())});
            text(self.fitText(sub, theme.FONT_REGULAR, theme.SIZE_METADATA, 20, 956.0).s, theme.FONT_REGULAR, theme.SIZE_METADATA, theme.fade(theme.COLOR_STONE, content_a), 34);
        }
        growY();

        // Action row nested cleanly inside left column, flush with still bottom
        const actions_focused = app.focus_zone == .post_episode_actions and !app.episode_tray.open and !app.source_picker.open;
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(64) },
            .childGap = 18,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        if (pe.has_next) {
            const focused = actions_focused and pe.action == .play_next;
            const counting = pe.countdown_active;
            const lbl = if (counting)
                self.fmt("Play {s}  ·  {d}s", .{ self.unitTag(pe.next_season, pe.next_episode, pe.nextTitle()), @as(u32, @intFromFloat(@ceil(pe.countdown_secs))) })
            else
                self.fmt("Play {s}", .{self.unitTag(pe.next_season, pe.next_episode, pe.nextTitle())});
            const fill_up: f32 = if (counting)
                std.math.clamp(1.0 - (pe.countdown_secs / core.state.POST_EPISODE_COUNTDOWN_SECS), 0.0, 1.0)
            else
                0.0;
            self.postEpisodeButton(lbl, .play, focused, counting, fill_up, 280.0, content_a);
        }
        if (pe.has_seasons_or_episodes) {
            self.postEpisodeButton("Episodes", .episodes, actions_focused and pe.action == .episodes, false, 0.0, 0.0, content_a);
        }
        self.postEpisodeButton("Back to Show", .arrow_left, actions_focused and pe.action == .back_to_show, false, 0.0, 0.0, content_a);
        close();
        close();

        // Right 16:9 preview still frame (704x396, top-aligned with eyebrow and bottom-aligned with buttons)
        open(.{
            .layout = .{ .sizing = fixed(704, 396) },
            .cornerRadius = clay_wrap.cornerRadius(14),
            .clip = .{ .horizontal = true, .vertical = true },
            .custom = .{ .customData = self.allocCustom(.{ .kind = .media_card, .payload = .{ .media_card = .{
                .art_key = art_key,
                .fallback_title = "",
                .fallback_title_size = 0,
                .seed = core.state.hashSeed(pe.seriesId()) +% (if (pe.has_next) pe.next_episode else pe.completed_episode),
                .is_landscape = true,
                .scale = 1.0,
                .luminance = 0.96,
                .halo = 0.0,
                .focus_rgb = self.ui_dye.sheen,
                .ambient_rgb = app.palette.ambient.current,
                .corner_radius = 14.0,
                .reduced_motion = app.reduced_motion,
                .bottom_scrim = 0.10,
                .progress = -1.0,
                .hairline = true,
                .anchor = .center,
                .alpha = content_a,
                .blur = blur_next_still,
            } } }) },
        });
        close();
        close();

        // Concise bottom hint on 88px rail
        open(.{
            .layout = .{
                .sizing = fixed(CONTENT_W, 34),
                .childGap = 10,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .floating = rootFloat(PAD_X, 980, 22),
        });
        if (pe.countdown_active) {
            text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, content_a), 30);
            text("Cancel auto-play", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, content_a), 30);
        } else {
            text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, content_a), 30);
            text("Select", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, content_a), 30);
            space(14, 1);
            text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, content_a), 30);
            text("Return", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, content_a), 30);
        }
        close();
    }

    fn postEpisodeButton(self: *VelvetUi, label: []const u8, ic: custom.IconKind, focused: bool, countdown: bool, fill_up: f32, fixed_w: f32, a: f32) void {
        const bg: ?*anyopaque = if (focused)
            self.focusedButtonPill(12.0, 20.0, a)
        else
            null;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = switch (ic) {
                    .play => "post_episode.play_next",
                    .episodes => "post_episode.episodes",
                    else => "post_episode.back_to_show",
                },
                .role = .button,
                .label = label,
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{
                    .width = if (fixed_w > 0.0) clay_wrap.sizingFixed(fixed_w) else clay_wrap.sizingFit(),
                    .height = clay_wrap.sizingFixed(64),
                },
                .padding = .{ .left = 22, .right = 24, .top = 0, .bottom = 0 },
                .childGap = 0,
                .childAlignment = .{ .x = clay.CLAY_ALIGN_X_CENTER, .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 22.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = if (focused) theme.COLOR_TRANSPARENT else theme.withAlpha(theme.COLOR_INK, 36.0 * a), .width = clay_wrap.borderAll(1) },
            .custom = .{ .customData = bg },
        });
        growY();
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(36) },
            .childGap = 12,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        const fg_c = theme.fade(theme.COLOR_INK, a);
        self.icon(ic, 20, theme.norm(fg_c));
        text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BUTTON, fg_c, 34);
        close();
        growY();
        // Crisp 4px Quiet Champagne lamplight progress bar filling 0->100% inside the focused velvet pill
        if (countdown and focused) {
            const bar_w: f32 = if (fixed_w > 48.0) fixed_w - 44.0 else 220.0;
            open(.{
                .layout = .{
                    .sizing = fixed(bar_w, 4),
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .backgroundColor = theme.rgba(242, 239, 234, 46.0 * a),
                .cornerRadius = clay_wrap.cornerRadius(2),
            });
            const fill_w = @max(4.0, bar_w * std.math.clamp(fill_up, 0.0, 1.0));
            rect(fill_w, 4.0, theme.fade(theme.COLOR_LAMP, a), 2.0);
            close();
            space(1, 5);
        }
        close();
    }

    /// OSD pill: dyed With-Nap velvet + 2px Quiet Champagne lamplight rim when focused, quiet translucent plate when resting.
    fn osdButton(self: *VelvetUi, app: *const core.AppState, control: core.types.OsdControl, count: usize, a: f32) void {
        const Button = struct { label: []const u8, icon: custom.IconKind, value: []const u8 = "" };
        const button: Button = switch (control) {
            .scrub => unreachable,
            .play_pause => if (app.playback.paused) .{ .label = "Resume", .icon = .play } else .{ .label = "Pause", .icon = .pause },
            .subtitles => .{ .label = "Subtitles", .icon = .subtitles, .value = app.playback.subtitleLabel() },
            .audio => .{ .label = "Audio", .icon = .audio, .value = app.playback.audioLabel() },
            .chapters => .{ .label = "Chapters", .icon = .chapters, .value = self.fmt("{d} of {d}", .{ app.currentChapterIndex() + 1, app.chapters().len }) },
            .sources => .{ .label = "Sources", .icon = .sources },
            .watching => .{ .label = "Watching", .icon = .menu },
            .stop => .{ .label = "Stop", .icon = .stop },
        };
        const label = button.label;
        const value = button.value;
        const ic = button.icon;
        const focused = app.focus_zone == .playback_osd and app.playback.osd_control == control;
        // Leave the episode and Back hints readable even with both optional controls.
        const compact = count == 7;
        const value_max_w: f32 = if (compact) 120 else if (count == 6) 170 else 220;
        const glow: ?*anyopaque = if (focused) self.focusedButtonPill(12.0, 20.0, a) else null;
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("osd.{s}", .{@tagName(control)}),
                .role = .button,
                .label = label,
                .value = if (containsSourceUrl(value)) "" else value,
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(56) },
                .padding = if (compact) .{ .left = 12, .right = 12 } else .{ .left = 20, .right = 22 },
                .childGap = if (compact) 8 else 10,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 22.0 * a),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = if (focused) theme.COLOR_TRANSPARENT else theme.withAlpha(theme.COLOR_INK, 34.0 * a), .width = clay_wrap.borderAll(1) },
            .custom = .{ .customData = glow },
        });
        const fg_primary = theme.fade(theme.COLOR_INK, a);
        const fg_secondary = if (focused) theme.fade(theme.COLOR_LAMP, a) else theme.fade(theme.COLOR_STONE, a);
        self.icon(ic, 18, theme.norm(fg_primary));
        if (value.len > 0) {
            const val_font = if (focused) theme.FONT_BOLD else theme.FONT_REGULAR;
            const fitted = self.fitText(value, val_font, theme.SIZE_BODY, theme.SIZE_OPTICAL, value_max_w);
            text(label, theme.FONT_REGULAR, theme.SIZE_BODY, fg_secondary, 30);
            self.sourceText("osd.track", @backingInt(ic), value, fitted.s, val_font, fitted.size, fg_primary, 30);
        } else {
            text(label, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, fg_primary, 30);
        }
        close();
    }

    // =========================================================================
    // THE PROJECTIONIST RAIL (Right-edge 600px Smoked Espresso slide-over)
    // =========================================================================
    // Left 69% of the movie (0..1320) stays completely undimmed while live
    // VelvetSubtitleView captions reflow cleanly into [48..1280].
    // Uses painted Smoked Espresso (never `glass_panel`, whose uBlurTex holds
    // stale Browse poster art during playback).
    fn buildPlaybackRail(self: *VelvetUi, app: *const core.AppState) void {
        const t = app.playbackRailT();
        if (t <= 0.01) return;

        const rail_x = theme.VIRTUAL_WIDTH - S.RAIL_W * t;
        const inner_w: f32 = S.RAIL_W - 72.0; // 528px

        // Soft cast shadow onto the right edge of the movie (no full-screen dim).
        self.scrim(
            rail_x - 64.0,
            0.0,
            64.0,
            theme.VIRTUAL_HEIGHT,
            .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.0 },
            .{ theme.N_CANVAS[0], theme.N_CANVAS[1], theme.N_CANVAS[2], 0.56 * t },
            true,
            44,
        );

        // Smoked Espresso panel body
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = "rail",
                .role = .dialog,
                .label = "Playback settings",
                .modal = app.playback_rail.open,
            }) else .{},
            .layout = .{ .sizing = fixed(S.RAIL_W, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.rgba(14, 12, 10, 240.0 * t),
            .floating = rootFloat(rail_x, 0.0, 45),
        });
        close();

        // Crisp 1px warm ivory hairline along the left edge
        open(.{
            .layout = .{ .sizing = fixed(1.0, theme.VIRTUAL_HEIGHT) },
            .backgroundColor = theme.rgba(242, 239, 234, 38.0 * t),
            .floating = rootFloat(rail_x, 0.0, 46),
        });
        close();

        if (app.playback_rail.chapters) {
            self.buildChapterRailBody(app, rail_x, inner_w, t);
            return;
        }

        // Header: serif title + quiet right count/status micro-caps
        openAbs(rail_x + 36.0, 44.0, inner_w, 54.0, 47, clay.CLAY_LEFT_TO_RIGHT, 12);
        text("Playback", theme.FONT_SERIF, 36, theme.fade(theme.COLOR_INK, t), 46);
        growX();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(46) }, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
        const style_status = app.railSubtitleStyleStatus();
        const status_tag: []const u8 = switch (app.playback_rail.tab) {
            .subtitles => if (!app.playback.tracks_hydrated and app.playback.subtitle_tracks.len == 0)
                "LOADING"
            else if (app.playback.subtitle_tracks.len == 0)
                "NO TRACKS"
            else if (app.playback.subtitle_tracks.len == 1)
                "1 TRACK"
            else
                self.fmt("{d} TRACKS", .{app.playback.subtitle_tracks.len}),
            .audio => if (app.playback.audio_tracks.len == 1)
                "1 TRACK"
            else
                self.fmt("{d} TRACKS", .{app.playback.audio_tracks.len}),
            .style => switch (style_status) {
                .loading => "LOADING",
                .live_text => "LIVE PREVIEW",
                .bitmap_limited => "IMAGE TRACK",
                .subtitles_off => "SUBTITLES OFF",
                .no_tracks => "NO TEXT TRACK",
            },
            .picture => self.fmt("{s} : 1", .{aspectNumber(self, app.playback.video_aspect)}),
        };
        microCaps(status_tag, theme.fade(theme.COLOR_PEWTER, t));
        close();
        close();

        // Underlined category tab bar: Subtitles · Audio · Style (· Picture for non-16:9 video)
        const tabs_focused = app.focus_zone == .playback_rail_tabs;
        openAbs(rail_x + 36.0, 112.0, inner_w, 48.0, 47, clay.CLAY_LEFT_TO_RIGHT, 34);
        inline for (0..core.types.PlaybackRailTab.count) |i| {
            const tab_kind: core.types.PlaybackRailTab = @fromBackingInt(@intCast(i));
            if (app.railTabAvailable(tab_kind)) {
                const active = app.playback_rail.tab == tab_kind;
                const focused = tabs_focused and active;
                const fg = if (focused or active) theme.COLOR_INK else theme.COLOR_STONE;
                open(.{ .id = if (self.observing()) self.semanticId(.{
                    .id = self.fmt("rail.tab.{s}", .{@tagName(tab_kind)}),
                    .role = .tab,
                    .label = tab_kind.label(),
                    .value = if (active) "Selected" else "",
                    .focused = focused,
                    .actions = activate,
                }) else .{}, .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(48) },
                    .childGap = 8,
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                } });
                text(
                    tab_kind.label(),
                    if (active) theme.FONT_BOLD else theme.FONT_REGULAR,
                    theme.SIZE_BUTTON,
                    theme.fade(fg, t),
                    32,
                );
                if (active) {
                    open(.{
                        .layout = .{ .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFixed(3) } },
                        .backgroundColor = if (tabs_focused) theme.fade(theme.COLOR_FOCUS_RING, t) else self.dyeLine(t),
                        .cornerRadius = clay_wrap.cornerRadius(2),
                    });
                    close();
                }
                close();
            }
        }
        close();

        // Divider hairline below tabs
        open(.{
            .layout = .{ .sizing = fixed(inner_w, 1.0) },
            .backgroundColor = theme.fade(theme.COLOR_DIVIDER, t),
            .floating = rootFloat(rail_x + 36.0, 160.0, 47),
        });
        close();

        // Section / diagnostic strip directly above scrollable list (y = 174..200)
        const list_top: f32 = 212.0;
        const list_h: f32 = S.RAIL_LIST_HEIGHT - 32.0; // 744px
        openAbs(rail_x + 36.0, 174.0, inner_w, 26.0, 47, clay.CLAY_LEFT_TO_RIGHT, 10);
        switch (app.playback_rail.tab) {
            .subtitles => {
                const pref_n = app.railPreferredSubCount();
                const other_n = app.railOtherSubCount();
                const caps_font = theme.tracked(theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, 0.12);
                const note_font = theme.FONT_REGULAR;
                const note_min: u16 = 18;
                const row_gap: f32 = 18.0; // childGap 10 + 8px safety
                // Right note. With no preferred tracks the eyebrow is already long and the Style
                // tab states "Image track · fixed look" clearly, so that note is dropped here.
                const right_note: ?[]const u8 = if (app.playback.unsupported_sub_count > 0)
                    self.fmt("{d} unsupported", .{app.playback.unsupported_sub_count})
                else if (style_status == .bitmap_limited and pref_n > 0)
                    "Image track · fixed look"
                else
                    null;
                var left_label: []const u8 = undefined;
                var left_color = self.dyeMuted(t);
                if (app.playback.subtitle_tracks.len == 0) {
                    left_label = if (!app.playback.tracks_hydrated)
                        "SUBTITLE TRACKS"
                    else if (app.playback.unsupported_sub_count > 0)
                        "NO PLAYABLE TRACKS"
                    else
                        "EMBEDDED SUBTITLES";
                    left_color = theme.fade(theme.COLOR_PEWTER, t);
                } else if (pref_n > 0) {
                    var up_buf: [48]u8 = undefined;
                    const lang_raw = app.playback.preferredLangLabel();
                    const up_len = @min(lang_raw.len, up_buf.len);
                    for (0..up_len) |ci| up_buf[ci] = std.ascii.toUpper(lang_raw[ci]);
                    left_label = self.fmt("{s}  ·  {d}", .{ up_buf[0..up_len], pref_n });
                } else {
                    left_label = self.fmt("NO PREFERRED TRACKS  ·  {d} OTHER", .{other_n});
                    // Keep the note whole: drop the redundant "TRACKS" when both don't fit.
                    if (right_note) |note| {
                        const need = self.measure(left_label, caps_font, theme.SIZE_MICRO_CAPS) + row_gap +
                            self.measure(note, note_font, note_min);
                        if (need > inner_w) left_label = self.fmt("NO PREFERRED  ·  {d} OTHER", .{other_n});
                    }
                }
                // Both sides are fitted so the header never exceeds the 528px row in any track mix.
                const left_fit = self.fitText(left_label, caps_font, theme.SIZE_MICRO_CAPS, theme.SIZE_MICRO_CAPS, inner_w);
                self.sourceText("rail.language", 0, left_label, left_fit.s, caps_font, left_fit.size, left_color, 24);
                growX();
                if (right_note) |note| {
                    const budget = inner_w - self.measure(left_fit.s, caps_font, left_fit.size) - row_gap;
                    if (budget >= 48.0) {
                        const note_fit = self.fitText(note, note_font, theme.SIZE_OPTICAL, note_min, budget);
                        text(note_fit.s, note_font, note_fit.size, theme.fade(theme.COLOR_PEWTER, t), 24);
                    }
                }
            },
            .audio => {
                microCaps("AUDIO TRACKS", theme.fade(theme.COLOR_PEWTER, t));
                growX();
                microCaps(app.effectiveAudioOutput().label(), theme.fade(theme.COLOR_STONE, t));
            },
            .style => {
                microCaps("PROJECTION GLASS", self.dyeMuted(t));
                growX();
                const live_note: []const u8 = switch (style_status) {
                    .loading => "Checking tracks…",
                    .live_text => if (app.stream_styling == .as_authored) "Stream styling kept" else "Updates live",
                    .bitmap_limited => "Limited on image tracks",
                    .subtitles_off => "Saved for next track",
                    .no_tracks => "Saved for text tracks",
                };
                text(live_note, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.fade(theme.COLOR_PEWTER, t), 24);
            },
            .picture => {
                microCaps("PICTURE", self.dyeMuted(t));
                growX();
                text(if (app.playback.video_fit == .fill) "Zoomed to fill" else "Whole frame", theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.fade(theme.COLOR_PEWTER, t), 24);
            },
        }
        close();

        // Scrollable clipped list viewport (20px horizontal bleed for lamp() focus ring + bloom)
        const list_focused = app.focus_zone == .playback_rail_list;
        const pad_x: f32 = 20.0;
        const pad_top: f32 = 14.0;
        const scroll_y = app.playback_rail.scroll_y.value;

        open(.{
            .id = clay_wrap.id("PlaybackRailClip"),
            .layout = .{
                .sizing = fixed(inner_w + pad_x * 2.0, list_h + pad_top),
                .padding = .{ .left = @intFromFloat(pad_x), .right = @intFromFloat(pad_x), .top = @intFromFloat(pad_top) },
                .childGap = @intFromFloat(S.RAIL_ROW_GAP),
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .clip = .{ .horizontal = false, .vertical = true, .childOffset = .{ .x = 0, .y = -scroll_y } },
            .floating = rootFloat(rail_x + 36.0 - pad_x, list_top - pad_top, 47),
        });

        switch (app.playback_rail.tab) {
            .subtitles => self.buildRailSubtitlesList(app, inner_w, list_h, scroll_y, list_focused, t),
            .audio => self.buildRailAudioList(app, inner_w, list_h, scroll_y, list_focused, t),
            .style => self.buildRailStyleList(app, inner_w, list_focused, t),
            .picture => self.buildRailPictureList(app, inner_w, list_focused, t),
        }

        close(); // PlaybackRailClip

        // Footer hints (y = 996..1036)
        openAbs(rail_x + 36.0, 996.0, inner_w, 36.0, 48, clay.CLAY_LEFT_TO_RIGHT, 8);
        const ok_label = self.railOkHint(app);
        text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, t), 28);
        text(ok_label, theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, t), 28);
        growX();
        text("Left / Right", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, t), 28);
        text("Tabs", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, t), 28);
        text("·", theme.FONT_REGULAR, theme.SIZE_HINT, theme.fade(theme.COLOR_PEWTER, t), 28);
        text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, t), 28);
        text("Close", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, t), 28);
        close();
    }

    /// Chapters list: a Projectionist Rail variant (no tabs). Rows name the chapter with its start
    /// time; the champagne dot marks the chapter under the thumb; opens focused on it.
    fn buildChapterRailBody(self: *VelvetUi, app: *const core.AppState, rail_x: f32, inner_w: f32, t: f32) void {
        const list = app.chapters();
        openAbs(rail_x + 36.0, 44.0, inner_w, 54.0, 47, clay.CLAY_LEFT_TO_RIGHT, 12);
        text("Chapters", theme.FONT_SERIF, 40, theme.fade(theme.COLOR_INK, t), 50);
        growX();
        open(.{ .layout = .{ .sizing = .{ .width = clay_wrap.sizingFit(), .height = clay_wrap.sizingFixed(50) }, .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER } } });
        microCaps(self.fmt("{d} CHAPTERS", .{list.len}), theme.fade(theme.COLOR_PEWTER, t));
        close();
        close();

        open(.{
            .layout = .{ .sizing = fixed(inner_w, 1.0) },
            .backgroundColor = theme.fade(theme.COLOR_DIVIDER, t),
            .floating = rootFloat(rail_x + 36.0, 112.0, 47),
        });
        close();

        const list_top: f32 = core.state.CHAPTER_RAIL_LIST_TOP;
        const list_h: f32 = core.state.CHAPTER_RAIL_LIST_HEIGHT - 36.0; // 812px: ten whole rows, no sliver
        const pad_x: f32 = 20.0;
        const pad_top: f32 = 14.0;
        const scroll_y = app.playback_rail.scroll_y.value;
        const list_focused = app.focus_zone == .playback_rail_list;
        open(.{
            .id = clay_wrap.id("ChapterRailClip"),
            .layout = .{
                .sizing = fixed(inner_w + pad_x * 2.0, list_h + pad_top),
                .padding = .{ .left = @intFromFloat(pad_x), .right = @intFromFloat(pad_x), .top = @intFromFloat(pad_top) },
                .childGap = @intFromFloat(S.RAIL_ROW_GAP),
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .clip = .{ .horizontal = false, .vertical = true, .childOffset = .{ .x = 0, .y = -scroll_y } },
            .floating = rootFloat(rail_x + 36.0 - pad_x, list_top - pad_top, 47),
        });
        const pitch = S.RAIL_ROW_PITCH;
        const first: usize = @min(list.len, if (scroll_y > pitch) @as(usize, @intFromFloat(@floor(scroll_y / pitch) - 1.0)) else 0);
        const visible_count: usize = @as(usize, @intFromFloat(@ceil(list_h / pitch))) + 3;
        const last: usize = @min(list.len, first + visible_count);
        if (first > 0) space(1.0, @as(f32, @floatFromInt(first)) * pitch - S.RAIL_ROW_GAP);
        const current = app.currentChapterIndex();
        for (first..last) |idx| {
            var name_buf: [32]u8 = undefined;
            const name = self.dupeStr(app.chapterListLabel(idx, &name_buf));
            var start_buf: [24]u8 = undefined;
            const start = self.dupeStr(core.clock.formatDurationSecs(list[idx].start_secs, &start_buf));
            const focused = list_focused and app.playback_rail.selected_idx == idx;
            self.railTrackRow("chapters", idx, inner_w, name, "", start, idx == current, focused, false, t);
        }
        close(); // ChapterRailClip

        openAbs(rail_x + 36.0, 996.0, inner_w, 36.0, 48, clay.CLAY_LEFT_TO_RIGHT, 8);
        text("OK", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, t), 28);
        text("Jump", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, t), 28);
        growX();
        text("Back", theme.FONT_BOLD, theme.SIZE_HINT, theme.fade(theme.COLOR_INK, t), 28);
        text("Close", theme.FONT_REGULAR, theme.SIZE_BODY, theme.fade(theme.COLOR_STONE, t), 28);
        close();
    }

    fn railOkHint(self: *VelvetUi, app: *const core.AppState) []const u8 {
        _ = self;
        if (app.playback_rail.chapters) return "Jump";
        if (app.focus_zone == .playback_rail_tabs) return "Open";
        return switch (app.playback_rail.tab) {
            .subtitles => blk: {
                var buf: [S.RAIL_MAX_ROWS]S.RailSubRow = undefined;
                const rows = app.railSubtitleRows(&buf);
                if (app.playback_rail.selected_idx >= rows.len) break :blk "Apply";
                break :blk switch (rows[app.playback_rail.selected_idx]) {
                    .off => "Turn off",
                    .track => |ti| if (app.playback.subtitle_tracks[ti].selected and !app.playback.text_disabled) "Close" else "Apply",
                    .toggle_other => if (app.playback_rail.other_langs_expanded) "Collapse" else "Expand",
                    .fetch_external => if (app.playback.external_status == .loading) "Searching…" else "Search",
                    .switch_source => "Sources",
                    .sync_timing => "Switch",
                };
            },
            .audio => blk: {
                const idx = app.playback_rail.selected_idx;
                if (idx >= app.playback.audio_tracks.len) break :blk "Sources";
                break :blk if (app.playback.audio_tracks[idx].selected) "Close" else "Apply";
            },
            .style => "Cycle",
            .picture => blk: {
                const want: core.types.VideoFit = if (app.playback_rail.selected_idx == 1) .fill else .fit;
                break :blk if (want == app.playback.video_fit) "Close" else "Apply";
            },
        };
    }

    /// `2.39`, `1.85`, `1.33` (two decimals, the way aspect ratios are said aloud).
    fn aspectNumber(self: *VelvetUi, aspect: f32) []const u8 {
        if (!(aspect > 0.0)) return "—";
        return self.fmt("{d:.2}", .{aspect});
    }

    /// Picture tab: Fit (the whole frame with bars) or Fill (zoomed, trimming the overhang).
    fn buildRailPictureList(self: *VelvetUi, app: *const core.AppState, w: f32, list_focused: bool, t: f32) void {
        const aspect = app.playback.video_aspect;
        const fit_detail = self.fmt("Whole frame · {s}:1 with bars", .{aspectNumber(self, aspect)});
        // Wider than 16:9 loses the sides when zoomed; narrower (4:3) loses top and bottom.
        const fill_detail: []const u8 = if (aspect > 16.0 / 9.0) "Zoom to fill · trims the sides" else "Zoom to fill · trims top and bottom";
        const fit = app.playback.video_fit;
        self.railTrackRow("picture", 0, w, "Fit", fit_detail, "", fit == .fit, list_focused and app.playback_rail.selected_idx == 0, false, t);
        self.railTrackRow("picture", 1, w, "Fill", fill_detail, "", fit == .fill, list_focused and app.playback_rail.selected_idx == 1, false, t);
    }

    fn buildRailSubtitlesList(
        self: *VelvetUi,
        app: *const core.AppState,
        w: f32,
        list_h: f32,
        scroll_y: f32,
        list_focused: bool,
        t: f32,
    ) void {
        if (app.playback.subtitle_tracks.len == 0) {
            const empty_title: []const u8 = if (!app.playback.tracks_hydrated)
                "Checking subtitle tracks…"
            else if (app.playback.unsupported_sub_count > 0)
                "Unsupported subtitle format"
            else
                "No selectable subtitles";
            const empty_body: []const u8 = if (!app.playback.tracks_hydrated)
                "Reading embedded tracks from this stream."
            else if (app.playback.unsupported_sub_count > 0)
                "This stream’s embedded subtitle tracks aren’t supported here. Any subtitles already on screen are burned into the video and can’t be hidden or restyled — search online or switch sources."
            else
                "This stream has no embedded subtitle tracks. Any subtitles already on screen are burned into the video and can’t be hidden or restyled — search online or switch sources.";
            open(.{
                .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(w), .height = clay_wrap.sizingFit() },
                    .padding = .{ .left = 20, .right = 20, .top = 18, .bottom = 18 },
                    .childGap = 8,
                    .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
                },
                .backgroundColor = theme.fade(theme.COLOR_PLATE, t),
                .cornerRadius = clay_wrap.cornerRadius(12),
                .border = .{ .color = theme.fade(theme.COLOR_DIVIDER, t), .width = clay_wrap.borderAll(1) },
            });
            text(empty_title, theme.FONT_SERIF, 28, theme.fade(theme.COLOR_INK, t), 36);
            textWrap(
                empty_body,
                theme.FONT_REGULAR,
                theme.SIZE_OPTICAL,
                theme.fade(theme.COLOR_STONE, t),
                26,
            );
            close();
            space(1, 8);
        }

        var rows_buf: [S.RAIL_MAX_ROWS]S.RailSubRow = undefined;
        const rows = app.railSubtitleRows(&rows_buf);
        const pitch = S.RAIL_ROW_PITCH;
        const first: usize = if (scroll_y > pitch) @intFromFloat(@floor(scroll_y / pitch) - 1.0) else 0;
        const visible_count: usize = @as(usize, @intFromFloat(@ceil(list_h / pitch))) + 3;
        const last: usize = @min(rows.len, first + visible_count);

        if (first > 0) {
            space(1.0, @as(f32, @floatFromInt(first)) * pitch - S.RAIL_ROW_GAP);
        }

        const other_count = app.railOtherSubCount();
        for (first..last) |idx| {
            const focused = list_focused and app.playback_rail.selected_idx == idx;
            switch (rows[idx]) {
                .off => self.railTrackRow(
                    "subtitles",
                    idx,
                    w,
                    "Off",
                    "Hide subtitles for this title",
                    "",
                    app.playback.text_disabled,
                    focused,
                    false,
                    t,
                ),
                .track => |ti| {
                    const tr = &app.playback.subtitle_tracks[ti];
                    const active = tr.selected and !app.playback.text_disabled;
                    self.railTrackRow(
                        "subtitles",
                        idx,
                        w,
                        tr.label,
                        tr.detail,
                        tr.format,
                        active,
                        focused,
                        tr.external,
                        t,
                    );
                },
                .toggle_other => {
                    const tag = if (app.playback_rail.other_langs_expanded)
                        "Hide"
                    else
                        self.fmt("Show {d}", .{other_count});
                    self.railActionRow(
                        "subtitles",
                        idx,
                        w,
                        self.fmt("Other languages  ·  {d}", .{other_count}),
                        if (app.playback_rail.other_langs_expanded) "Collapse non-preferred tracks" else "Browse all languages in this stream",
                        tag,
                        focused,
                        false,
                        t,
                    );
                },
                .fetch_external => {
                    const loading = app.playback.external_status == .loading;
                    const primary = if (loading)
                        "Searching online subtitles…"
                    else if (app.playback.external_status == .loaded)
                        "Refresh online subtitles"
                    else
                        "Search online subtitles";
                    const secondary = if (app.playback.externalMessage().len > 0)
                        app.playback.externalMessage()
                    else if (app.playback.external_status == .empty)
                        "No matching online subtitles found"
                    else if (app.playback.external_status == .err)
                        "Subtitle service unavailable — press OK to retry"
                    else
                        "Fetch matching tracks via Velvet Brain";
                    self.railActionRow("subtitles", idx, w, primary, secondary, if (loading) "…" else "Online", focused, loading, t);
                },
                .switch_source => self.railActionRow(
                    "subtitles",
                    idx,
                    w,
                    "Switch video source…",
                    "Try a release with selectable subtitles",
                    "Sources",
                    focused,
                    false,
                    t,
                ),
                // Sub-sync escape hatch directly beneath the active timed track (live toggle).
                .sync_timing => {
                    const original = app.playback.sync_timing_original;
                    self.railActionRow(
                        "subtitles",
                        idx,
                        w,
                        if (original) "Time to this file" else "Original timing",
                        if (original) "Sync to this file" else "As the subtitle was published",
                        "Switch",
                        focused,
                        false,
                        t,
                    );
                },
            }
        }
    }

    fn buildRailAudioList(
        self: *VelvetUi,
        app: *const core.AppState,
        w: f32,
        list_h: f32,
        scroll_y: f32,
        list_focused: bool,
        t: f32,
    ) void {
        const total = app.railAudioRowCount();
        const pitch = S.RAIL_ROW_PITCH;
        const first: usize = if (scroll_y > pitch) @intFromFloat(@floor(scroll_y / pitch) - 1.0) else 0;
        const visible_count: usize = @as(usize, @intFromFloat(@ceil(list_h / pitch))) + 3;
        const last: usize = @min(total, first + visible_count);

        if (first > 0) {
            space(1.0, @as(f32, @floatFromInt(first)) * pitch - S.RAIL_ROW_GAP);
        }

        for (first..last) |idx| {
            const focused = list_focused and app.playback_rail.selected_idx == idx;
            if (idx < app.playback.audio_tracks.len) {
                const tr = &app.playback.audio_tracks[idx];
                self.railTrackRow("audio", idx, w, tr.label, tr.detail, tr.codec, tr.selected, focused, false, t);
            } else {
                self.railActionRow(
                    "audio",
                    idx,
                    w,
                    "Switch video source…",
                    "Choose another release or audio mix",
                    "Sources",
                    focused,
                    false,
                    t,
                );
            }
        }
    }

    fn buildRailStyleList(
        self: *VelvetUi,
        app: *const core.AppState,
        w: f32,
        list_focused: bool,
        t: f32,
    ) void {
        const status = app.railSubtitleStyleStatus();
        var rows_buf: [S.RAIL_STYLE_MAX_ROWS]S.RailStyleRow = undefined;
        const rows = app.railStyleRows(&rows_buf);
        for (rows, 0..) |row, idx| {
            const focused = list_focused and app.playback_rail.selected_idx == idx;
            const value: []const u8 = switch (row) {
                .style => app.subtitle_style.label(),
                .opacity => app.subtitle_opacity.label(),
                .color => app.subtitle_color.label(),
                .size => app.subtitle_size.label(),
                .position => app.subtitle_position.label(),
                .stream_styling => app.stream_styling.label(),
                .speaker_sfx => if (app.speaker_sfx_styling) "On" else "Off",
            };
            self.railStyleRow("style", idx, w, row.label(), value, row.isTucked(), focused, app.railStyleRowAppliesLive(row), t);
        }

        const has_tall_notice = switch (status) {
            .bitmap_limited, .no_tracks, .subtitles_off => true,
            .live_text, .loading => false,
        };
        const has_authored_notice = status == .live_text and app.stream_styling == .as_authored;

        // Style specimen: full 2x2 side-by-side comparison whenever room allows (all live_text / loading
        // states, including As authored), falling back to a compact full-width active-style specimen
        // card when a multi-line status notice is also displayed so it never clips or disappears.
        self.buildRailStyleSpecimen(app, w, !has_tall_notice, has_authored_notice, t);

        switch (status) {
            .bitmap_limited => {
                const sub_fmt = app.railActiveSubtitleFormat();
                var up_buf: [24]u8 = undefined;
                const up_len = @min(sub_fmt.len, up_buf.len);
                for (0..up_len) |ci| up_buf[ci] = std.ascii.toUpper(sub_fmt[ci]);
                const eyebrow = if (up_len > 0)
                    self.fmt("{s} IMAGE TRACK", .{up_buf[0..up_len]})
                else
                    "IMAGE TRACK";
                self.railStyleNotice(
                    w,
                    eyebrow,
                    "Pre-rendered image tracks keep their native font, size, and look — only position and HDR dimming apply here. Pick a text or online track in Subtitles for Projection Glass.",
                    t,
                );
            },
            .no_tracks => if (app.playback.unsupported_sub_count > 0) {
                self.railStyleNotice(
                    w,
                    "UNSUPPORTED FORMAT",
                    "This stream’s embedded subtitle tracks aren’t supported here, and burned-in video subtitles can’t be restyled or hidden. Changes save for text tracks — try online subtitles or another source.",
                    t,
                );
            } else {
                self.railStyleNotice(
                    w,
                    "NO SELECTABLE TRACK",
                    "This stream has no selectable subtitle tracks. Subtitles already on screen are burned into the video and can’t be restyled or hidden — switch sources for selectable text. Settings still save.",
                    t,
                );
            },
            .subtitles_off => self.railStyleNotice(
                w,
                "SUBTITLES ARE OFF",
                "Select a text track in Subtitles to preview style changes live. Any subtitles still visible on screen are burned into the video and can’t be hidden or restyled.",
                t,
            ),
            .live_text => if (app.stream_styling == .as_authored) {
                self.railStyleNotice(
                    w,
                    "AS AUTHORED",
                    "Preserving this stream’s own colors and styling spans. Switch Stream styling to Velvet for full Projection Glass.",
                    t,
                );
            },
            .loading => {},
        }
    }

    fn buildRailStyleSpecimen(
        self: *VelvetUi,
        app: *const core.AppState,
        w: f32,
        full_grid: bool,
        tight_grid: bool,
        t: f32,
    ) void {
        const sample_text = "Stay close.";
        if (full_grid) {
            const tile_gap: f32 = 12.0;
            const tile_w: f32 = (w - tile_gap) * 0.5;
            const tile_h: f32 = if (tight_grid) 78.0 else 84.0;
            const pairs = [2][2]core.types.SubtitleStyle{
                .{ .minimal, .glass },
                .{ .cinema, .high_contrast },
            };

            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(w), .height = clay_wrap.sizingFit() },
                .padding = .{ .top = if (tight_grid) 2 else 6 },
                .childGap = 8,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            } });

            for (pairs) |pair| {
                open(.{ .layout = .{
                    .sizing = .{ .width = clay_wrap.sizingFixed(w), .height = clay_wrap.sizingFixed(tile_h) },
                    .childGap = @intFromFloat(tile_gap),
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                } });
                for (pair) |st| {
                    const is_hc = st == .high_contrast;
                    const ink = subtitleInkColor(app.subtitle_color, is_hc);
                    self.customBox(tile_w, tile_h, .{ .kind = .caption_sample, .payload = .{ .caption_sample = .{
                        .style = st,
                        .opacity = app.subtitle_opacity,
                        .tile_label = subtitleStyleCaps(st),
                        .text = sample_text,
                        .font_size = 26,
                        .ink_color = theme.norm(ink),
                        .accent_rgb = theme.rgb3(self.ui_dye.sheen),
                        .draw_tile = true,
                        .selected = app.subtitle_style == st,
                        .alpha = t,
                    } } });
                }
                close();
            }

            // Quiet 1-line projectionist caption confirming the selected style's picture trade-off.
            open(.{ .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(w), .height = clay_wrap.sizingFixed(26) },
                .padding = .{ .top = 2 },
                .childGap = 8,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            text(app.subtitle_style.label(), theme.FONT_BOLD, theme.SIZE_OPTICAL, theme.fade(theme.COLOR_INK, t), 24);
            text("·", theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.fade(theme.COLOR_PEWTER, t), 24);
            text(app.subtitle_style.shortCaption(), theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.fade(theme.COLOR_STONE, t), 24);
            close();

            close();
            return;
        }

        // Compact single-row specimen when a status notice is also shown beneath.
        const st = app.subtitle_style;
        const is_hc = st == .high_contrast;
        const ink = subtitleInkColor(app.subtitle_color, is_hc);
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingFixed(w), .height = clay_wrap.sizingFit() },
            .padding = .{ .top = 2 },
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        self.customBox(w, 78.0, .{ .kind = .caption_sample, .payload = .{ .caption_sample = .{
            .style = st,
            .opacity = app.subtitle_opacity,
            .tile_label = subtitleStyleCaps(st),
            .tile_note = st.shortCaption(),
            .text = sample_text,
            .font_size = 26,
            .ink_color = theme.norm(ink),
            .accent_rgb = theme.rgb3(self.ui_dye.sheen),
            .draw_tile = true,
            .selected = true,
            .alpha = t,
        } } });
        close();
    }

    fn railStyleNotice(self: *VelvetUi, w: f32, eyebrow: []const u8, body: []const u8, t: f32) void {
        open(.{
            .layout = .{
                .sizing = .{ .width = clay_wrap.sizingFixed(w), .height = clay_wrap.sizingFit() },
                .padding = .{ .left = 18, .right = 18, .top = 12, .bottom = 14 },
                .childGap = 6,
                .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
            },
            .backgroundColor = theme.rgba(242, 239, 234, 12.0 * t),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{ .color = theme.fade(theme.COLOR_DIVIDER, t), .width = clay_wrap.borderAll(1) },
        });
        self.sourceText("rail.format_notice", 0, null, eyebrow, theme.tracked(theme.FONT_BOLD, theme.SIZE_MICRO_CAPS, 0.12), theme.SIZE_MICRO_CAPS, self.dyeMuted(t), 24);
        textWrap(
            body,
            theme.FONT_REGULAR,
            theme.SIZE_OPTICAL,
            theme.fade(theme.COLOR_STONE, t),
            26,
        );
        close();
    }

    fn railTrackRow(
        self: *VelvetUi,
        section: []const u8,
        idx: usize,
        w: f32,
        primary: []const u8,
        detail: []const u8,
        right_tag: []const u8,
        active: bool,
        focused: bool,
        highlight_tag: bool,
        t: f32,
    ) void {
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("rail.{s}.{d}", .{ section, idx }),
                .role = .list_item,
                .label = if (containsSourceUrl(primary)) "Track" else primary,
                .value = if (active) "Selected" else "",
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(w, S.RAIL_ROW_H),
                .padding = .{ .left = 18, .right = 20 },
                .childGap = 14,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.fade(theme.COLOR_PLATE, t),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .custom = .{ .customData = if (focused) self.lamp(12, 18, 0.08, t) else null },
        });
        // Active dot (8px dyed line, identical to left Browse Drawer)
        if (active) {
            rect(8, 8, self.dyeLine(t), 4);
        } else {
            space(8, 8);
        }
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = 4,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        // Line 1: label + right format/codec tag
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = 12,
            .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
            .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
        } });
        const name_font = if (active or focused) theme.FONT_BOLD else theme.FONT_REGULAR;
        const max_name_w: f32 = if (right_tag.len > 0) w - 180.0 else w - 76.0;
        const fitted_name = self.fitText(primary, name_font, theme.SIZE_BUTTON, theme.SIZE_OPTICAL, max_name_w);
        self.sourceText(
            "rail.name",
            idx,
            primary,
            fitted_name.s,
            name_font,
            fitted_name.size,
            if (focused) self.dyeInk(t) else theme.fade(if (active) theme.COLOR_INK else theme.COLOR_BODY, t),
            30,
        );
        growX();
        if (right_tag.len > 0) {
            const tag_color = if (focused) self.dyeInk(t) else if (active or highlight_tag) self.dyeMuted(t) else theme.fade(theme.COLOR_PEWTER, t);
            self.sourceText("rail.format", idx, null, right_tag, theme.FONT_BOLD, theme.SIZE_OPTICAL, tag_color, 24);
        }
        close();
        // Line 2: quiet detail line
        if (detail.len > 0) {
            const fitted_det = self.fitText(detail, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.SIZE_OPTICAL, w - 76.0);
            self.sourceText(
                "rail.detail",
                idx,
                detail,
                fitted_det.s,
                theme.FONT_REGULAR,
                fitted_det.size,
                if (focused) self.dyeMuted(t) else theme.fade(theme.COLOR_PEWTER, t),
                24,
            );
        }
        close();
        close();
    }

    fn railActionRow(
        self: *VelvetUi,
        section: []const u8,
        idx: usize,
        w: f32,
        primary: []const u8,
        detail: []const u8,
        right_tag: []const u8,
        focused: bool,
        accent_primary: bool,
        t: f32,
    ) void {
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("rail.{s}.{d}", .{ section, idx }),
                .role = .button,
                .label = primary,
                .value = right_tag,
                .focused = focused,
                .actions = activate,
            }) else .{},
            .layout = .{
                .sizing = fixed(w, S.RAIL_ROW_H),
                .padding = .{ .left = 20, .right = 20 },
                .childGap = 10,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 12.0 * t),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .border = .{
                .color = if (focused) theme.COLOR_TRANSPARENT else theme.fade(theme.COLOR_DIVIDER, t),
                .width = clay_wrap.borderAll(1),
            },
            .custom = .{ .customData = if (focused) self.lamp(12, 18, 0.08, t) else null },
        });
        open(.{ .layout = .{
            .sizing = .{ .width = clay_wrap.sizingGrow(), .height = clay_wrap.sizingFit() },
            .childGap = 4,
            .layoutDirection = clay.CLAY_TOP_TO_BOTTOM,
        } });
        const title_col = if (focused) self.dyeInk(t) else if (accent_primary) self.dyeMuted(t) else theme.fade(theme.COLOR_INK, t);
        const fitted_p = self.fitText(primary, theme.FONT_BOLD, theme.SIZE_BODY, theme.SIZE_OPTICAL, w - 140.0);
        text(fitted_p.s, theme.FONT_BOLD, fitted_p.size, title_col, 28);
        if (detail.len > 0) {
            const fitted_d = self.fitText(detail, theme.FONT_REGULAR, theme.SIZE_OPTICAL, theme.SIZE_OPTICAL, w - 140.0);
            self.sourceText("rail.detail", idx, detail, fitted_d.s, theme.FONT_REGULAR, fitted_d.size, if (focused) self.dyeMuted(t) else theme.fade(theme.COLOR_PEWTER, t), 24);
        }
        close();
        if (right_tag.len > 0) {
            text(right_tag, theme.FONT_BOLD, theme.SIZE_OPTICAL, if (focused) self.dyeInk(t) else theme.fade(theme.COLOR_STONE, t), 24);
        }
        close();
    }

    fn railStyleRow(
        self: *VelvetUi,
        section: []const u8,
        idx: usize,
        w: f32,
        label: []const u8,
        value: []const u8,
        tucked: bool,
        focused: bool,
        applies_live: bool,
        t: f32,
    ) void {
        if (tucked) {
            open(.{ .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("rail.{s}.{d}", .{ section, idx }),
                .role = .button,
                .label = label,
                .value = value,
                .focused = focused,
                .actions = .{ .focus = true, .click = true, .adjust = true },
            }) else .{}, .layout = .{
                .sizing = fixed(w, S.SETTINGS_SUBROW_H),
                .padding = .{ .left = 10 },
                .childGap = 14,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            } });
            rect(2, 24, if (focused) self.dyeLine(t) else theme.fade(theme.COLOR_DIVIDER, t), 1);
            open(.{
                .layout = .{
                    .sizing = fixed(w - 26.0, S.SETTINGS_SUBROW_H),
                    .padding = .{ .left = 20, .right = 20 },
                    .childGap = 12,
                    .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                    .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
                },
                .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.rgba(242, 239, 234, 12.0 * t),
                .cornerRadius = clay_wrap.cornerRadius(12),
                .custom = .{ .customData = if (focused) self.lamp(12, 16, 0.08, t) else null },
            });
            const sub_label_col = if (focused) self.dyeInk(t) else theme.fade(if (applies_live) theme.COLOR_BODY else theme.COLOR_PEWTER, t);
            const sub_val_col = if (focused) self.dyeMuted(t) else theme.fade(if (applies_live) theme.COLOR_STONE else theme.COLOR_PEWTER, t);
            text(label, theme.FONT_REGULAR, theme.SIZE_BODY, sub_label_col, 28);
            growX();
            text(value, theme.FONT_REGULAR, theme.SIZE_BODY, sub_val_col, 28);
            close();
            close();
            return;
        }
        open(.{
            .id = if (self.observing()) self.semanticId(.{
                .id = self.fmt("rail.{s}.{d}", .{ section, idx }),
                .role = .button,
                .label = label,
                .value = value,
                .focused = focused,
                .actions = .{ .focus = true, .click = true, .adjust = true },
            }) else .{},
            .layout = .{
                .sizing = fixed(w, S.SETTINGS_ROW_H),
                .padding = .{ .left = 22, .right = 22 },
                .childGap = 12,
                .childAlignment = .{ .y = clay.CLAY_ALIGN_Y_CENTER },
                .layoutDirection = clay.CLAY_LEFT_TO_RIGHT,
            },
            .backgroundColor = if (focused) theme.COLOR_TRANSPARENT else theme.fade(theme.COLOR_PLATE, t),
            .cornerRadius = clay_wrap.cornerRadius(12),
            .custom = .{ .customData = if (focused) self.lamp(12, 18, 0.08, t) else null },
        });
        const label_col = if (focused) self.dyeInk(t) else theme.fade(if (applies_live) theme.COLOR_INK else theme.COLOR_STONE, t);
        const val_col = if (focused) self.dyeInk(t) else theme.fade(if (applies_live) theme.COLOR_STONE else theme.COLOR_PEWTER, t);
        text(label, theme.FONT_REGULAR, theme.SIZE_BUTTON, label_col, 30);
        growX();
        text(value, if (focused) theme.FONT_BOLD else theme.FONT_REGULAR, theme.SIZE_BODY, val_col, 28);
        close();
    }
};

test "fractional Clay width preserves the last fitting kerned glyph and the UTF-8 ellipsis" {
    const alloc = std.testing.allocator;
    const atlas = try @import("../render/text.zig").initAtlas(alloc, false, true);
    defer atlas.deinit();
    const ui = try VelvetUi.init(alloc, atlas);
    defer ui.deinit();

    const font = theme.tracked(theme.FONT_SERIF, 30, -0.025);
    const title = "AV Shōgun";
    const width = ui.measure(title, font, 30);
    try std.testing.expect(width < @ceil(width));
    const full = ui.fitText(title, font, 30, 22, width);
    try std.testing.expectEqual(@as(u16, 30), full.size);
    try std.testing.expectEqualStrings(title, full.s);

    const truncated = "AV Shō…";
    const limit = ui.measure(truncated, font, 30);
    const cut = ui.fitText(title, font, 30, 30, limit);
    try std.testing.expectEqualStrings(truncated, cut.s);
}

test "post-episode slate blurs unwatched next-episode preview still and uses show backdrop for ambient layer" {
    const alloc = std.testing.allocator;
    const atlas = try @import("../render/text.zig").initAtlas(alloc, false, true);
    defer atlas.deinit();
    const ui = try VelvetUi.init(alloc, atlas);
    defer ui.deinit();

    var app = core.AppState.init(alloc);
    defer app.deinit();
    app.playback.active = false;
    app.blur_unwatched_episodes = true;
    try app.setPlaybackQueueJson(
        \\{"active":true,"ended":true,"series_id":"series:77001","show_title":"The Glass Coast",
        \\"current_season":1,"current_episode":6,"episode_title":"Tide Line",
        \\"backdrop_path":"/backdrop/show.jpg","current_still_path":"/still/6.jpg",
        \\"seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":8}],
        \\"loaded_season":1,"episodes":[],
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"A mystery.","still_path":"/still/7.jpg","watched":false,"runtime_mins":53}}
    );
    app.post_episode.tween.snap(true);

    const cmds = ui.layout(&app);
    var saw_blurred_preview = false;
    var saw_show_backdrop = false;
    for (0..@intCast(cmds.length)) |i| {
        const cmd = cmds.internalArray[i];
        if (cmd.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
            const ptr = cmd.renderData.custom.customData orelse continue;
            const elem: *const custom.CustomElement = @ptrCast(@alignCast(ptr));
            switch (elem.kind) {
                .media_card => {
                    if (std.mem.eql(u8, elem.payload.media_card.art_key, "/still/7.jpg")) {
                        try std.testing.expect(elem.payload.media_card.blur);
                        saw_blurred_preview = true;
                    }
                },
                .ambient_backdrop => {
                    if (std.mem.eql(u8, elem.payload.ambient_backdrop.curr_key, "/backdrop/show.jpg")) {
                        saw_show_backdrop = true;
                    }
                },
                else => {},
            }
        }
    }
    try std.testing.expect(saw_blurred_preview);
    try std.testing.expect(saw_show_backdrop);

    // When next episode is already watched, feeding an updated playback_queue while
    // post_episode is already open (even with the Episode Tray open and next.watched omitted)
    // resolves watched state from the incoming episode rows without closing the tray,
    // stealing focus, or resetting action/countdown.
    app.post_episode.action = .episodes;
    app.post_episode.countdown_secs = 4.25;
    app.episode_tray.open = true;
    app.episode_tray.tween.snap(true);
    app.episode_tray.episode_idx = 1;
    app.focus_zone = .playback_tray_episodes;
    try app.setPlaybackQueueJson(
        \\{"active":true,"ended":true,"series_id":"series:77001","show_title":"The Glass Coast",
        \\"current_season":1,"current_episode":6,"episode_title":"Tide Line",
        \\"backdrop_path":"/backdrop/show.jpg","current_still_path":"/still/6.jpg",
        \\"seasons":[{"season_number":1,"name":"Season 1","overview":"","episode_count":8}],
        \\"loaded_season":1,"episodes":[
        \\  {"season":1,"episode":6,"title":"Tide Line","still_path":"/still/6.jpg","progress":{"watched":true,"percent":100}},
        \\  {"season":1,"episode":7,"title":"Lamp Room","still_path":"/still/7.jpg","progress":{"watched":true,"percent":100}}
        \\],
        \\"next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"A mystery.","still_path":"/still/7.jpg","runtime_mins":53}}
    );
    try std.testing.expect(app.episode_tray.open);
    try std.testing.expect(app.focus_zone == .playback_tray_episodes);
    try std.testing.expectEqual(@as(usize, 1), app.episode_tray.episode_idx);
    try std.testing.expect(app.post_episode.action == .episodes);
    try std.testing.expectApproxEqAbs(@as(f32, 4.25), app.post_episode.countdown_secs, 0.001);
    try std.testing.expect(app.post_episode.next_watched);
    // With both post_episode active and episode_tray open, pointer hover reaches tray episodes.
    const pointer_mod = @import("../core/pointer.zig");
    try std.testing.expect(pointer_mod.handle(&app, .hover, .playback_tray_episodes, 0));
    try std.testing.expectEqual(@as(usize, 0), app.episode_tray.episode_idx);
    try std.testing.expect(pointer_mod.handle(&app, .hover, .playback_tray_episodes, 1));
    try std.testing.expectEqual(@as(usize, 1), app.episode_tray.episode_idx);
    try std.testing.expect(!pointer_mod.handle(&app, .hover, .post_episode_actions, 0));
    // Close tray so layout renders the Post-Episode preview and verify it is now sharp.
    app.episode_tray.open = false;
    app.episode_tray.tween.snap(false);
    const cmds2 = ui.layout(&app);
    var saw_sharp_preview = false;
    for (0..@intCast(cmds2.length)) |i| {
        const cmd = cmds2.internalArray[i];
        if (cmd.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
            const ptr = cmd.renderData.custom.customData orelse continue;
            const elem: *const custom.CustomElement = @ptrCast(@alignCast(ptr));
            if (elem.kind == .media_card and std.mem.eql(u8, elem.payload.media_card.art_key, "/still/7.jpg")) {
                try std.testing.expect(!elem.payload.media_card.blur);
                saw_sharp_preview = true;
            }
        }
    }
    try std.testing.expect(saw_sharp_preview);

    // Selecting an episode from the Post-Episode tray clears post_episode before closing the tray
    // so if playback fails to start, focus is restored to a valid screen zone (never stranded on post_episode_actions).
    app.episode_tray.open = true;
    app.episode_tray.tween.snap(true);
    app.episode_tray.episode_idx = 0;
    app.focus_zone = .playback_tray_episodes;
    app.onDpad(.select);
    try std.testing.expect(!app.post_episode.active);
    try std.testing.expect(!app.episode_tray.open);
    try std.testing.expect(app.focus_zone != .post_episode_actions);
    try std.testing.expect(app.focus_zone != .playback_tray_episodes);
}

test "a poster-only Continue Watching card fits 2:3 art within the wide frame" {
    const alloc = std.testing.allocator;
    const atlas = try @import("../render/text.zig").initAtlas(alloc, false, true);
    defer atlas.deinit();
    const ui = try VelvetUi.init(alloc, atlas);
    defer ui.deinit();
    var app = core.AppState.init(alloc);
    defer app.deinit();
    try app.setHomeJson(
        \\{"rails":[{"id":"continue_movies","section":"movies","title":"Continue Watching","card_style":"landscape","items":[
        \\{"id":"movie:1","kind":"movie","title":"Portrait","poster_path":"portrait"},
        \\{"id":"movie:2","kind":"movie","title":"Wide","poster_path":"poster","backdrop_path":"wide"}]}]}
    );
    const cmds = ui.layout(&app);
    var count: usize = 0;
    for (0..@intCast(cmds.length)) |i| {
        const cmd = cmds.internalArray[i];
        if (cmd.commandType != clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) continue;
        const ptr = cmd.renderData.custom.customData orelse continue;
        const elem: *const custom.CustomElement = @ptrCast(@alignCast(ptr));
        if (elem.kind != .media_card) continue;
        const card = elem.payload.media_card;
        const box = cmd.boundingBox;
        try std.testing.expect(box.width > box.height);
        const width = card.artWidth(box.width, box.height);
        if (std.mem.eql(u8, card.art_key, "portrait")) {
            try std.testing.expectApproxEqAbs(@as(f32, 2.0 / 3.0), width / box.height, 0.0001);
        } else {
            try std.testing.expectEqualStrings("wide", card.art_key);
            try std.testing.expectEqual(box.width, width);
        }
        count += 1;
    }
    try std.testing.expectEqual(2, count);
}

test "sharp card shader stays single-tap while blur shader stays isolated" {
    const shaders = @import("../render/shaders.zig");
    const render_mod = @import("../render/render.zig");

    // Normal sharp path keeps the original single-tap shader with zero blur branch or vBlur varying.
    try std.testing.expect(std.mem.indexOf(u8, shaders.MEDIA_CARD_VERT_SRC, "vBlur") == null);
    try std.testing.expect(std.mem.indexOf(u8, shaders.MEDIA_CARD_FRAG_SRC, "vBlur") == null);
    var sharp_taps: usize = 0;
    var pos: usize = 0;
    while (std.mem.indexOfPos(u8, shaders.MEDIA_CARD_FRAG_SRC, pos, "sampleCard(")) |idx| {
        sharp_taps += 1;
        pos = idx + 1;
    }
    // 1 function definition + 1 single-tap call site in main()
    try std.testing.expectEqual(@as(usize, 2), sharp_taps);

    // Dedicated spoiler blur shader contains the 13-tap Gaussian veil.
    try std.testing.expect(std.mem.indexOf(u8, shaders.MEDIA_CARD_BLUR_FRAG_SRC, "13-tap") != null);
    try std.testing.expectEqual([3]f32, @FieldType(render_mod.CardInstance, "texture"));
}

test "native settings peekFade hides at max scroll so Reset Settings stays unobstructed" {
    const alloc = std.testing.allocator;
    const atlas = try @import("../render/text.zig").initAtlas(alloc, false, true);
    defer atlas.deinit();
    const ui = try VelvetUi.init(alloc, atlas);
    defer ui.deinit();

    var app = core.AppState.init(alloc);
    defer app.deinit();
    app.section = .settings;
    app.settings_tab = .system;
    app.focus_zone = .content_grid;
    app.settings_idx = 0;
    app.settings_scroll_y.snap(0.0);

    // At top of scrollable System tab, list-scoped bottom fade is rendered without covering the inspector.
    try std.testing.expect(app.settingsContentHeight() > S.SETTINGS_LIST_HEIGHT + 2.0);
    const cmds_top = ui.layout(&app);
    var top_fades: usize = 0;
    for (0..@intCast(cmds_top.length)) |i| {
        const cmd = cmds_top.internalArray[i];
        if (cmd.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
            const ptr = cmd.renderData.custom.customData orelse continue;
            const elem: *const custom.CustomElement = @ptrCast(@alignCast(ptr));
            if (elem.kind == .scrim_gradient and !elem.payload.scrim_gradient.horizontal and
                elem.payload.scrim_gradient.color_top[3] == 0.0 and elem.payload.scrim_gradient.color_bottom[3] == 1.0)
            {
                // Scoped to the settings list column (never full-width 1920 over inspector/footer)
                // and extends through list_pad_top (12px) to the clip bottom.
                try std.testing.expect(cmd.boundingBox.width < 700.0);
                try std.testing.expect(cmd.boundingBox.y + cmd.boundingBox.height >= 148.0 + S.SETTINGS_LIST_HEIGHT + 12.0);
                top_fades += 1;
            }
        }
    }
    try std.testing.expectEqual(@as(usize, 1), top_fades);

    // At max scroll (Reset Settings row), bottom fade is hidden.
    const max_scroll = @max(0.0, app.settingsContentHeight() - S.SETTINGS_LIST_HEIGHT);
    app.settings_scroll_y.snap(max_scroll);
    const cmds_bot = ui.layout(&app);
    var bot_fades: usize = 0;
    for (0..@intCast(cmds_bot.length)) |i| {
        const cmd = cmds_bot.internalArray[i];
        if (cmd.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
            const ptr = cmd.renderData.custom.customData orelse continue;
            const elem: *const custom.CustomElement = @ptrCast(@alignCast(ptr));
            if (elem.kind == .scrim_gradient and !elem.payload.scrim_gradient.horizontal and
                elem.payload.scrim_gradient.color_top[3] == 0.0 and elem.payload.scrim_gradient.color_bottom[3] == 1.0)
            {
                bot_fades += 1;
            }
        }
    }
    try std.testing.expectEqual(@as(usize, 0), bot_fades);
}

test "marking an unwatched episode watched unblurs its still in the series episode list" {
    const alloc = std.testing.allocator;
    const atlas = try @import("../render/text.zig").initAtlas(alloc, false, true);
    defer atlas.deinit();
    const ui = try VelvetUi.init(alloc, atlas);
    defer ui.deinit();

    var app = core.AppState.init(alloc);
    defer app.deinit();
    app.blur_unwatched_episodes = true;
    app.screen_mode = .series_detail;
    try app.setSeriesJson(
        \\{"item":{"id":"series:42","kind":"series","title":"Glass Coast","year":2025,"backdrop_path":"/backdrop/show.jpg"},
        \\"seasons":[{"season_number":1,"name":"Season 1","episode_count":2}],
        \\"episodes":[
        \\  {"season":1,"episode":1,"title":"Pilot","still_path":"/still/e1.jpg","progress":{"watched":true,"percent":100}},
        \\  {"season":1,"episode":2,"title":"Twist","still_path":"/still/e2.jpg","progress":{"watched":false,"percent":0}}
        \\]}
    );

    // Before marking watched, E1 is sharp and E2 is blurred.
    const cmds_before = ui.layout(&app);
    var e1_blur_before: ?bool = null;
    var e2_blur_before: ?bool = null;
    for (0..@intCast(cmds_before.length)) |i| {
        const cmd = cmds_before.internalArray[i];
        if (cmd.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
            const ptr = cmd.renderData.custom.customData orelse continue;
            const elem: *const custom.CustomElement = @ptrCast(@alignCast(ptr));
            if (elem.kind == .media_card) {
                if (std.mem.eql(u8, elem.payload.media_card.art_key, "/still/e1.jpg")) e1_blur_before = elem.payload.media_card.blur;
                if (std.mem.eql(u8, elem.payload.media_card.art_key, "/still/e2.jpg")) e2_blur_before = elem.payload.media_card.blur;
            }
        }
    }
    try std.testing.expectEqual(@as(?bool, false), e1_blur_before);
    try std.testing.expectEqual(@as(?bool, true), e2_blur_before);

    // Mark E2 watched and verify E2 immediately unblurs.
    app.series.episodes[1].progress = .{ .watched = true, .percent = 100.0 };
    const cmds_after = ui.layout(&app);
    var e2_blur_after: ?bool = null;
    for (0..@intCast(cmds_after.length)) |i| {
        const cmd = cmds_after.internalArray[i];
        if (cmd.commandType == clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
            const ptr = cmd.renderData.custom.customData orelse continue;
            const elem: *const custom.CustomElement = @ptrCast(@alignCast(ptr));
            if (elem.kind == .media_card and std.mem.eql(u8, elem.payload.media_card.art_key, "/still/e2.jpg")) {
                e2_blur_after = elem.payload.media_card.blur;
            }
        }
    }
    try std.testing.expectEqual(@as(?bool, false), e2_blur_after);
}

test "inline tray puts Now playing on SP1 alone when E1 is also visible" {
    const alloc = std.testing.allocator;
    const atlas = try @import("../render/text.zig").initAtlas(alloc, false, true);
    defer atlas.deinit();
    const ui = try VelvetUi.init(alloc, atlas);
    defer ui.deinit();
    var app = core.AppState.init(alloc);
    defer app.deinit();
    app.setPlaybackState(true, false, 600, 3000, "Show", "HD");
    try app.setPlaybackQueueJson(
        \\{"active":true,"series_id":"series:7","show_title":"Show","loaded_season":2,"current_season":0,"current_episode":1,
        \\"seasons":[{"season_number":2,"name":"Season 2","episode_count":1}],
        \\"episodes":[{"season":2,"episode":1,"title":"Regular"},{"season":0,"episode":1,"display_season":2,"title":"Bridge"}]}
    );
    app.openEpisodeTray();
    app.episode_tray.tween.snap(true);
    try std.testing.expectEqual(@as(usize, 1), app.episode_tray.episode_idx);
    const cmds = ui.layout(&app);
    var playing: usize = 0;
    var special = false;
    for (0..@intCast(cmds.length)) |i| {
        const cmd = cmds.internalArray[i];
        if (cmd.commandType != clay.CLAY_RENDER_COMMAND_TYPE_TEXT) continue;
        const t = cmd.renderData.text.stringContents;
        const label = t.chars[0..@intCast(t.length)];
        if (std.mem.eql(u8, label, "E1")) special = false;
        if (std.mem.eql(u8, label, "SP1")) special = true;
        if (std.mem.find(u8, label, "Now playing") != null) {
            try std.testing.expect(special);
            playing += 1;
        }
    }
    try std.testing.expectEqual(@as(usize, 1), playing);
}
