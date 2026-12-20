//! Velvet TV renderer built on `kiln.gfx.Renderer`.
//!
//! Built-in Clay primitives (rects, borders, text, clipping, scrims, video alpha-holes, and
//! non-felt focus pills) run directly on Kiln's instanced lanes. Velvet-specific materials and
//! widgets plug into Kiln's extension contracts:
//! - Pressed Wool Felt focus pills -> `CustomPass` (`felt_pass`)
//! - 8-texture-slot MediaCards + fallback/caption serif -> alternating `CustomPass` (`card_passes`)
//! - 240x135 4-slot linear-light Gaussian ambient backdrop -> `GpuViewport` (`prepare` + `composite`)
//! - Clearlogo shader / serif fallback -> `CustomPass` (`logo_pass`)
//! - Subtitle preview stage -> emit-only `CustomPass` (`caption_pass`)
//! - Radial progress, scrub bar, nav icons, smoked glass, QR code, brand swatch -> `app_custom`
const std = @import("std");
const builtin = @import("builtin");
const kiln = @import("kiln");
const kiln_gl = kiln.gfx.gl;
const kiln_gfx = kiln.gfx.renderer;
const kiln_pass = kiln.gfx.pass;
const kiln_vp = kiln.gfx.viewport;
const kiln_custom = kiln.layout.custom;
const kiln_wrap = kiln.text.wrap;
const gl = kiln_gl.c;
const clay = kiln.layout.clay.c;
const core = @import("../core/core.zig");
pub const shaders = @import("shaders.zig");
pub const text = @import("text.zig");
const text_mod = text;
const textures_mod = @import("textures.zig");
const custom = @import("../ui/custom.zig");
const theme = @import("../ui/theme.zig");

// Linear-light blur at 240x135 (two separable iterations at 1-texel steps: wide, ghost-free bokeh).
pub const BLUR_W: i32 = 240;
pub const BLUR_H: i32 = 135;
const CARD_TEXTURE_UNITS = shaders.CARD_TEXTURE_UNITS;
const OBSIDIAN_CLEAR = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 1.0 };

const BLUR_SLOTS = 4;
const BLUR_SCRATCH = BLUR_SLOTS;
const BlurEntry = struct {
    source: ?textures_mod.TexRef = null,
    last_use: u64 = 0,
};
const PreparedBackdrop = struct {
    sharp: [2]gl.GLuint,
    blur: [2]gl.GLuint,
    fade: f32,
};
const BlurLocs = struct {
    uRect: gl.GLint = -1,
    uDirection: gl.GLint = -1,
};
const BackdropLocs = struct {
    uRect: gl.GLint = -1,
    uCrossfade: gl.GLint = -1,
    uAmbientRgb: gl.GLint = -1,
    uLampRgb: gl.GLint = -1,
    uMode: gl.GLint = -1,
    uHeroFrac: gl.GLint = -1,
};
const SwatchLocs = struct {
    uRect: gl.GLint = -1,
    uWithCol: gl.GLint = -1,
    uSheenCol: gl.GLint = -1,
    uAlpha: gl.GLint = -1,
};
const LogoLocs = struct {
    uRect: gl.GLint = -1,
    uTint: gl.GLint = -1,
    uAlpha: gl.GLint = -1,
    uInvert: gl.GLint = -1,
    uLumaRange: gl.GLint = -1,
};
const GlassLocs = struct {
    uRect: gl.GLint = -1,
    uBlurFade: gl.GLint = -1,
    uTint: gl.GLint = -1,
    uAlpha: gl.GLint = -1,
};
const PieLocs = struct {
    uRect: gl.GLint = -1,
    uFraction: gl.GLint = -1,
    uWatched: gl.GLint = -1,
    uAccentRgb: gl.GLint = -1,
    uAlpha: gl.GLint = -1,
};
const ScrubLocs = struct {
    uRect: gl.GLint = -1,
    uSize: gl.GLint = -1,
    uFraction: gl.GLint = -1,
    uFocused: gl.GLint = -1,
    uAccentRgb: gl.GLint = -1,
    uAlpha: gl.GLint = -1,
    uThin: gl.GLint = -1,
    uSkipSpan0: gl.GLint = -1,
    uSkipSpan1: gl.GLint = -1,
    uTick0: gl.GLint = -1,
    uTick1: gl.GLint = -1,
    uTick2: gl.GLint = -1,
    uTick3: gl.GLint = -1,
    uHotTick: gl.GLint = -1,
};
const IconLocs = struct {
    uRect: gl.GLint = -1,
    uIcon: gl.GLint = -1,
    uColor: gl.GLint = -1,
};

const Bounds = struct {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,

    fn fromRect(r: [4]f32) Bounds {
        return .{ .x0 = r[0], .y0 = r[1], .x1 = r[0] + r[2], .y1 = r[1] + r[3] };
    }

    fn intersects(a: Bounds, b: Bounds) bool {
        return a.x0 < b.x1 and a.x1 > b.x0 and a.y0 < b.y1 and a.y1 > b.y0;
    }
};

/// Pressed Wool Felt SDF instance (matches `shaders.SDF_RECT_VERT_SRC`).
const FeltInstance = extern struct {
    rect: [4]f32,
    geometry: [4]f32,
    radii: [4]f32,
    color_top: [4]f32,
    color_bottom: [4]f32,
    border_color: [4]f32,
    glow: [4]f32,
    params: [3]f32, // glow_spread, fill_frac, felt_strength
    fill_accent: [4]f32,
    felt_sheen: [3]f32,
    felt_deep: [3]f32,
};

/// Instanced MediaCard payload (matches `shaders.MEDIA_CARD_VERT_SRC`).
pub const CardInstance = extern struct {
    rect: [4]f32,
    geometry: [4]f32,
    light: [4]f32,
    accent: [3]f32,
    decor: [4]f32,
    texture: [2]f32, // slot, watched badge
};

const CardTexEntry = struct {
    tex_id: gl.GLuint,
    slot: u8,
};

const LogoDraw = struct {
    tex: gl.GLuint,
    rect: [4]f32,
    tint: bool,
    alpha: f32,
    invert: bool,
    luma: [2]f32,
};

const AppCustomThunk = struct {
    renderer: *GlesRenderer,
    elem: *const custom.CustomElement,
};

fn resolveLocs(comptime T: type, prog: gl.GLuint) T {
    var locs: T = .{};
    inline for (@typeInfo(T).@"struct".field_names) |f_name| {
        @field(locs, f_name) = gl.glGetUniformLocation(prog, f_name.ptr);
    }
    return locs;
}

pub fn nsToMs(ns: u64) f64 {
    return @as(f64, @floatFromInt(ns)) / 1_000_000.0;
}

pub const GlesRenderer = struct {
    allocator: std.mem.Allocator,
    viewport_w: i32 = 1920,
    viewport_h: i32 = 1080,

    // Core Kiln renderer (owns built-in SDF/text/scrim/hole shaders, VBO ring, TextureCache, ProgramCache).
    kiln: *kiln_gfx.Renderer,

    // Velvet domain shader programs (linked through `kiln.program_cache`).
    prog_felt: gl.GLuint = 0,
    prog_blur: gl.GLuint = 0,
    prog_backdrop: gl.GLuint = 0,
    prog_card: gl.GLuint = 0,
    prog_card_blur: gl.GLuint = 0,
    prog_pie: gl.GLuint = 0,
    prog_scrub: gl.GLuint = 0,
    prog_icon: gl.GLuint = 0,
    prog_logo: gl.GLuint = 0,
    prog_glass: gl.GLuint = 0,
    prog_swatch: gl.GLuint = 0,

    // Cached uniform locations for Velvet shaders.
    loc_blur: BlurLocs = .{},
    loc_backdrop: BackdropLocs = .{},
    loc_pie: PieLocs = .{},
    loc_scrub: ScrubLocs = .{},
    loc_icon: IconLocs = .{},
    loc_logo: LogoLocs = .{},
    loc_glass: GlassLocs = .{},
    loc_swatch: SwatchLocs = .{},
    loc_card_breath: gl.GLint = -1,
    loc_card_blur_breath: gl.GLint = -1,

    // Instanced VAOs for Velvet CustomPasses (`kiln.quad_vao` serves unit-quad draws).
    felt_vao: gl.GLuint = 0,
    felt_atlas_tex: gl.GLuint = 0,
    card_vao: gl.GLuint = 0,

    // Long-lived Kiln CustomPass descriptors (stable heap addresses inside `GlesRenderer`).
    felt_pass: kiln_pass.CustomPass = undefined,
    card_passes: [2]kiln_pass.CustomPass = undefined,
    card_blur_passes: [2]kiln_pass.CustomPass = undefined,
    caption_pass: kiln_pass.CustomPass = undefined,
    logo_pass: kiln_pass.CustomPass = undefined,

    // Per-frame command translation buffers (reused across frames, retained across `replayStable`).
    translated_cmds: std.ArrayList(clay.Clay_RenderCommand),
    frame_arena: std.heap.ArenaAllocator,

    // Per-frame card texture slot mapping + replay draw cursor.
    card_tex_entries: std.ArrayList(CardTexEntry),
    card_draw_cursor: usize = 0,
    cur_card_group: [CARD_TEXTURE_UNITS]gl.GLuint = @splat(0),
    cur_card_group_count: usize = 0,
    cur_card_pass_idx: usize = 0,
    cur_card_blur: bool = false,

    // Per-frame uploaded clearlogo draw queue + replay draw cursor.
    logo_draws: std.ArrayList(LogoDraw),
    logo_draw_cursor: usize = 0,

    // Telemetry & pacing state mirrored from Kiln / Velvet passes.
    draws: usize = 0,
    text_draws: usize = 0,
    animated_halo: bool = false,
    current_elapsed_secs: f32 = 0.0,
    frame_index: u64 = 0,

    // Retained-replay contract for the last `render()` (Velvet-side shim for Kiln `v1.0.0-rc.1`,
    // mirroring upstream `0xBreadguy/kiln#48`): rc.1 `replay()` always clears opaque, and its
    // `retainedFrameValid()` ignores textures sampled by Velvet `CustomPass.draw` (cards, logos).
    has_retained_frame: bool = false,
    retained_transparent_clear: bool = false,
    retained_tex_revision: u32 = 0,

    // Revision-keyed endpoint blur cache and one ping-pong scratch surface.
    blur_fbo: [BLUR_SLOTS + 1]gl.GLuint = @splat(0),
    blur_tex: [BLUR_SLOTS + 1]gl.GLuint = @splat(0),
    blur_cache: [BLUR_SLOTS]BlurEntry = @splat(BlurEntry{}),
    blur_updates: u64 = 0,
    active_backdrop: ?*const custom.AmbientBackdrop = null,
    prepared_backdrop: ?PreparedBackdrop = null,
    glass_backdrop: ?PreparedBackdrop = null,
    last_backdrop_mode: custom.BackdropMode = .hero,

    // Font atlas & Velvet metadata wrapper sharing `kiln.textures`.
    text_atlas: *text_mod.TextAtlas,
    owns_atlas: bool,
    textures: textures_mod.TextureCache,

    // Cached pairing QR code texture (single GL_NEAREST RGBA8 texture).
    qr_tex: gl.GLuint = 0,
    qr_key_buf: [core.qr.MAX_PAYLOAD_BYTES]u8 = undefined,
    qr_key_len: usize = 0,

    pub fn init(allocator: std.mem.Allocator, width: i32, height: i32) !*GlesRenderer {
        return initWithAtlas(allocator, width, height, null);
    }

    pub fn initWithAtlas(allocator: std.mem.Allocator, width: i32, height: i32, retained: ?*text.TextAtlas) !*GlesRenderer {
        const self = try allocator.create(GlesRenderer);
        const caps = kiln_gl.GlCaps.probe();
        const atlas = retained orelse text_mod.initAtlas(allocator, true, caps.has_r11_eac) catch |err| {
            allocator.destroy(self);
            return err;
        };
        if (retained != null) {
            atlas.inflate_ns = 0;
            atlas.uploadGl(caps.has_r11_eac) catch |err| {
                allocator.destroy(self);
                return err;
            };
        }
        std.log.info("Velvet text atlas: inflate {d:.1} ms + {s} upload {d:.1} ms ({d}/{d} rows, {d} KiB baked)", .{
            nsToMs(atlas.inflate_ns),
            if (atlas.uploaded_compressed) "R11_EAC" else "R8",
            nsToMs(atlas.upload_ns),
            atlas.used_rows,
            atlas.height,
            text_mod.embeddedAtlasBlob().len / 1024,
        });

        const sh_t0 = core.clock.monotonicNs();
        const kiln_r = kiln_gfx.Renderer.initWithAtlas(allocator, .{
            .fb_width = @max(width, 1),
            .fb_height = @max(height, 1),
            .logical_width = theme.VIRTUAL_WIDTH,
            .logical_height = theme.VIRTUAL_HEIGHT,
            .textures = .{
                .max_textures = textures_mod.MAX_TEXTURES,
                .max_vram_bytes = textures_mod.MAX_VRAM_BYTES,
            },
        }, atlas, caps) catch |err| {
            if (retained == null) {
                atlas.deinitEx(true);
            } else if (atlas.tex_id != 0) {
                gl.glDeleteTextures(1, &atlas.tex_id);
                atlas.tex_id = 0;
            }
            allocator.destroy(self);
            return err;
        };

        self.* = .{
            .allocator = allocator,
            .viewport_w = @max(width, 1),
            .viewport_h = @max(height, 1),
            .kiln = kiln_r,
            .translated_cmds = .empty,
            .frame_arena = std.heap.ArenaAllocator.init(allocator),
            .card_tex_entries = .empty,
            .logo_draws = .empty,
            .text_atlas = atlas,
            .owns_atlas = retained == null,
            .textures = textures_mod.TextureCache.initBorrowed(allocator, &kiln_r.textures),
        };
        self.felt_pass = .{
            .ctx = self,
            .instance_stride = @sizeOf(FeltInstance),
            .emit = feltEmit,
            .draw = feltDraw,
            .retention = .retained,
        };
        for (&self.card_passes) |*cp| {
            cp.* = .{
                .ctx = self,
                .instance_stride = @sizeOf(CardInstance),
                .emit = cardEmit,
                .draw = cardDraw,
                .retention = .retained,
            };
        }
        for (&self.card_blur_passes) |*cp| {
            cp.* = .{
                .ctx = self,
                .instance_stride = @sizeOf(CardInstance),
                .emit = cardEmit,
                .draw = cardBlurDraw,
                .retention = .retained,
            };
        }
        self.caption_pass = .{
            .ctx = self,
            .instance_stride = 0,
            .emit = captionEmit,
            .draw = null,
            .retention = .retained,
        };
        self.logo_pass = .{
            .ctx = self,
            .instance_stride = 4,
            .emit = logoEmit,
            .draw = logoDraw,
            .retention = .retained,
        };

        errdefer {
            if (retained != null and atlas.tex_id != 0) {
                gl.glDeleteTextures(1, &atlas.tex_id);
                atlas.tex_id = 0;
            }
            self.deinitEx(true);
        }

        // Link Velvet's 10 domain shaders through Kiln's shared ProgramCache (`<dir>/ksh1`).
        const pcache = &self.kiln.program_cache;
        self.prog_felt = try pcache.link(shaders.SDF_RECT_VERT_SRC, shaders.SDF_RECT_FRAG_SRC);
        self.prog_blur = try pcache.linkQuad(shaders.BLUR_FRAG_SRC);
        self.prog_backdrop = try pcache.linkQuad(shaders.BACKDROP_COMP_FRAG_SRC);
        self.prog_card = try pcache.link(shaders.MEDIA_CARD_VERT_SRC, shaders.MEDIA_CARD_FRAG_SRC);
        self.prog_card_blur = try pcache.link(shaders.MEDIA_CARD_VERT_SRC, shaders.MEDIA_CARD_BLUR_FRAG_SRC);
        self.prog_pie = try pcache.linkQuad(shaders.RADIAL_PIE_FRAG_SRC);
        self.prog_scrub = try pcache.linkQuad(shaders.SCRUB_BAR_FRAG_SRC);
        self.prog_icon = try pcache.linkQuad(shaders.ICON_FRAG_SRC);
        self.prog_logo = try pcache.linkQuad(shaders.CLEARLOGO_FRAG_SRC);
        self.prog_glass = try pcache.linkQuad(shaders.GLASS_FRAG_SRC);
        self.prog_swatch = try pcache.linkQuad(shaders.BRAND_SWATCH_FRAG_SRC);
        const sh_ns: u64 = core.clock.monotonicNs() -| sh_t0;
        std.log.info("Velvet shaders: {d}/{d} cached, {d} compiled in {d:.1} ms (cache_enabled={})", .{
            pcache.hits,
            pcache.hits + pcache.misses,
            pcache.misses,
            nsToMs(sh_ns),
            pcache.enabled,
        });

        self.cacheUniformLocations();

        initInstanceVao(FeltInstance, &self.felt_vao, caps.separate_vertex_bindings);
        initInstanceVao(CardInstance, &self.card_vao, caps.separate_vertex_bindings);
        gl.glBindVertexArray(0);
        self.felt_atlas_tex = try createMerinoFeltAtlasTexture(self.allocator);

        const main_fbo = self.kiln.main_fbo;
        gl.glGenFramebuffers(self.blur_fbo.len, &self.blur_fbo);
        gl.glGenTextures(self.blur_tex.len, &self.blur_tex);
        for (0..self.blur_fbo.len) |i| {
            gl.glBindTexture(gl.GL_TEXTURE_2D, self.blur_tex[i]);
            gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_RGBA8, BLUR_W, BLUR_H, 0, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, null);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
            gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, self.blur_fbo[i]);
            gl.glFramebufferTexture2D(gl.GL_FRAMEBUFFER, gl.GL_COLOR_ATTACHMENT0, gl.GL_TEXTURE_2D, self.blur_tex[i], 0);
            if (gl.glCheckFramebufferStatus(gl.GL_FRAMEBUFFER) != gl.GL_FRAMEBUFFER_COMPLETE) {
                gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, main_fbo);
                return error.BlurFramebufferIncomplete;
            }
            // Start from obsidian so the glass drawer never samples garbage before the first backdrop.
            gl.glClearColor(OBSIDIAN_CLEAR[0], OBSIDIAN_CLEAR[1], OBSIDIAN_CLEAR[2], 1.0);
            gl.glClear(gl.GL_COLOR_BUFFER_BIT);
        }
        gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, main_fbo);
        self.kiln.invalidateGlState();

        return self;
    }

    pub fn glContextValid(self: *const GlesRenderer) bool {
        return self.kiln.glContextValid();
    }

    pub fn deinit(self: *GlesRenderer) void {
        self.deinitEx(self.glContextValid());
    }

    /// `gl_valid == false` frees CPU memory only: never call glDelete* into a lost/replaced context.
    pub fn deinitEx(self: *GlesRenderer, gl_valid: bool) void {
        if (gl_valid) {
            const progs = [_]gl.GLuint{
                self.prog_felt,      self.prog_blur, self.prog_backdrop,
                self.prog_card,      self.prog_card_blur, self.prog_pie,
                self.prog_scrub,     self.prog_icon, self.prog_logo,
                self.prog_glass,     self.prog_swatch,
            };
            for (progs) |p| {
                if (p != 0) gl.glDeleteProgram(p);
            }
            if (self.felt_vao != 0) gl.glDeleteVertexArrays(1, &self.felt_vao);
            if (self.felt_atlas_tex != 0) gl.glDeleteTextures(1, &self.felt_atlas_tex);
            if (self.card_vao != 0) gl.glDeleteVertexArrays(1, &self.card_vao);
            if (self.blur_fbo[0] != 0) gl.glDeleteFramebuffers(self.blur_fbo.len, &self.blur_fbo);
            if (self.blur_tex[0] != 0) gl.glDeleteTextures(self.blur_tex.len, &self.blur_tex);
            if (self.qr_tex != 0) gl.glDeleteTextures(1, &self.qr_tex);
        }
        self.textures.deinit();
        self.kiln.deinitEx(gl_valid);
        if (self.owns_atlas) self.text_atlas.deinitEx(gl_valid);
        self.translated_cmds.deinit(self.allocator);
        self.frame_arena.deinit();
        self.card_tex_entries.deinit(self.allocator);
        self.logo_draws.deinit(self.allocator);
        self.allocator.destroy(self);
    }

    pub fn resize(self: *GlesRenderer, width: i32, height: i32) void {
        self.viewport_w = @max(width, 1);
        self.viewport_h = @max(height, 1);
        self.kiln.fb_w = self.viewport_w;
        self.kiln.fb_h = self.viewport_h;
    }

    pub fn uploadTextureRgba(self: *GlesRenderer, key: []const u8, width: i32, height: i32, rgba: []const u8) !void {
        try self.textures.uploadRgba(key, width, height, rgba);
    }

    pub fn uploadTextureCompressed(
        self: *GlesRenderer,
        key: []const u8,
        width: i32,
        height: i32,
        gl_format: i32,
        levels: i32,
        data: []const u8,
    ) !void {
        try self.textures.uploadCompressed(key, width, height, gl_format, levels, data);
    }

    pub fn compressedArtFormats(_: *const GlesRenderer) i32 {
        return textures_mod.queryCompressedArtFormats();
    }

    pub fn clear(self: *GlesRenderer, transparent_clear: bool) void {
        self.draws = 0;
        self.text_draws = 0;
        self.animated_halo = false;
        self.kiln.fb_w = self.viewport_w;
        self.kiln.fb_h = self.viewport_h;
        self.kiln.clear(OBSIDIAN_CLEAR, transparent_clear);
    }

    /// Translate Velvet custom Clay commands onto Kiln primitives / CustomPasses / GpuViewport
    /// and execute the unified Kiln render pipeline.
    pub fn render(self: *GlesRenderer, cmds: clay.Clay_RenderCommandArray, transparent_clear: bool, elapsed_secs: f32) void {
        self.textures.setClock(elapsed_secs);
        self.textures.resetFrameFlags();
        self.animated_halo = false;
        self.current_elapsed_secs = elapsed_secs;
        self.active_backdrop = null;
        self.prepared_backdrop = null;
        self.card_tex_entries.clearRetainingCapacity();
        self.card_draw_cursor = 0;
        self.cur_card_group_count = 0;
        self.cur_card_pass_idx = 0;
        self.cur_card_blur = false;
        self.logo_draws.clearRetainingCapacity();
        self.logo_draw_cursor = 0;
        self.translated_cmds.clearRetainingCapacity();
        _ = self.frame_arena.reset(.retain_capacity);

        const len: usize = @intCast(@max(0, @min(cmds.length, cmds.capacity)));
        const list: []const clay.Clay_RenderCommand = if (cmds.internalArray != null) cmds.internalArray[0..len] else &.{};
        self.translated_cmds.ensureTotalCapacity(self.allocator, list.len) catch {};
        const arena = self.frame_arena.allocator();

        for (list) |cmd| {
            if (cmd.commandType != clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM) {
                self.translated_cmds.append(self.allocator, cmd) catch {};
                continue;
            }
            const raw_ptr = cmd.renderData.custom.customData orelse continue;
            const elem: *const custom.CustomElement = @ptrCast(@alignCast(raw_ptr));
            const k_elem = self.translateCustom(arena, elem) orelse continue;
            var out_cmd = cmd;
            out_cmd.renderData.custom.customData = @ptrCast(@constCast(k_elem));
            self.translated_cmds.append(self.allocator, out_cmd) catch {};
        }

        const translated = clay.Clay_RenderCommandArray{
            .capacity = @intCast(self.translated_cmds.items.len),
            .length = @intCast(self.translated_cmds.items.len),
            .internalArray = if (self.translated_cmds.items.len > 0) self.translated_cmds.items.ptr else null,
        };

        self.kiln.render(translated, .{
            .logical_w = theme.VIRTUAL_WIDTH,
            .logical_h = theme.VIRTUAL_HEIGHT,
            .fb_w = self.viewport_w,
            .fb_h = self.viewport_h,
            .clear_color = OBSIDIAN_CLEAR,
            .transparent_clear = transparent_clear,
            .time_secs = @floatCast(elapsed_secs),
            .frame_index = self.frame_index,
        });
        self.frame_index +%= 1;
        std.debug.assert(self.card_draw_cursor == self.card_tex_entries.items.len);
        std.debug.assert(self.logo_draw_cursor == self.logo_draws.items.len);
        self.draws = self.kiln.draws;
        self.text_draws = self.kiln.text_draws;
        // Snapshot after the walk: placeholder uploads made while emitting belong to this frame.
        self.has_retained_frame = true;
        self.retained_transparent_clear = transparent_clear;
        self.retained_tex_revision = self.textures.revisionCounter();
    }

    /// True only when `replayStable()` would reproduce the last `render()` exactly: a frame was
    /// built, Kiln reports it valid (no dynamic content, no stale built-in images), and no texture
    /// was uploaded, replaced, or evicted since (Velvet card/logo passes sample GL names directly).
    pub fn canReplayRetained(self: *const GlesRenderer) bool {
        return self.has_retained_frame and self.kiln.retainedFrameValid() and
            self.textures.revisionCounter() == self.retained_tex_revision;
    }

    /// Replays retained GPU geometry and paint list with zero layout or VBO re-upload.
    /// Callers gate on `canReplayRetained()`.
    pub fn replayStable(self: *GlesRenderer, elapsed_secs: f32) void {
        std.debug.assert(self.has_retained_frame);
        const halo = self.animated_halo;
        self.current_elapsed_secs = elapsed_secs;
        self.textures.setClock(elapsed_secs);
        self.card_draw_cursor = 0;
        self.logo_draw_cursor = 0;
        // Kiln rc.1 `replay()` drops `transparent_clear` (kiln#38, fixed upstream in #48): a
        // transparent overlay must replay with a zero clear colour or it paints over the video.
        self.kiln.replayStable(if (self.retained_transparent_clear) .{ 0, 0, 0, 0 } else OBSIDIAN_CLEAR);
        std.debug.assert(self.card_draw_cursor == self.card_tex_entries.items.len);
        std.debug.assert(self.logo_draw_cursor == self.logo_draws.items.len);
        self.animated_halo = halo;
        self.draws = self.kiln.draws;
        self.text_draws = self.kiln.text_draws;
    }

    fn translateCustom(self: *GlesRenderer, arena: std.mem.Allocator, elem: *const custom.CustomElement) ?*const kiln_custom.CustomElement {
        const out = arena.create(kiln_custom.CustomElement) catch return null;
        switch (elem.kind) {
            .focus_pill => {
                const p = &elem.payload.focus_pill;
                if (p.felt_strength > 0.001) {
                    out.* = kiln_custom.CustomElement.customPass(&self.felt_pass, elem);
                } else {
                    out.* = kiln_custom.CustomElement.sdfRect(.{
                        .fill_top = p.fill_top,
                        .fill_bottom = p.fill_bottom,
                        .border_color = p.border_color,
                        .border_width = p.border_width,
                        .glow_color = p.glow_color,
                        .glow_strength = p.glow_strength,
                        .glow_spread = p.glow_spread,
                        .corner_radii = .{ p.corner_radius, p.corner_radius, p.corner_radius, p.corner_radius },
                        .fill_fraction = p.fill_fraction,
                        .fill_accent = p.fill_accent,
                    });
                }
            },
            .media_card => out.* = kiln_custom.CustomElement.customPass(&self.card_passes[0], elem),
            .caption_sample => out.* = kiln_custom.CustomElement.customPass(&self.caption_pass, elem),
            .clearlogo_image => out.* = kiln_custom.CustomElement.customPass(&self.logo_pass, elem),
            .scrim_gradient => {
                const sg = &elem.payload.scrim_gradient;
                out.* = kiln_custom.CustomElement.scrim(.{
                    .color_top = sg.color_top,
                    .color_bottom = sg.color_bottom,
                    .horizontal = sg.horizontal,
                });
            },
            .video_hole => {
                const vh = &elem.payload.video_hole;
                if (!vh.active) return null;
                out.* = kiln_custom.CustomElement.alphaHole(true);
            },
            .ambient_backdrop => {
                self.active_backdrop = &elem.payload.ambient_backdrop;
                out.* = kiln_custom.CustomElement.gpuViewport(.{
                    .id = 1,
                    .hooks = .{
                        .ctx = self,
                        .prepare = backdropPrepare,
                        .composite = backdropComposite,
                    },
                    // Keyed retention keeps Kiln's `hasDynamicContent() == false`; returning
                    // `.direct_draw` still executes `prepare()` each `render()` (O(1) on blur hit).
                    .retention = .{ .keyed = 1 },
                });
            },
            .qr_code => {
                const qr = &elem.payload.qr_code;
                if (qr.data.len == 0 or qr.alpha <= 0.01) return null;
                const thunk = arena.create(AppCustomThunk) catch return null;
                thunk.* = .{ .renderer = self, .elem = elem };
                out.* = kiln_custom.CustomElement.appCustom(.{ .ctx = thunk, .draw = appCustomDraw });
            },
            .radial_progress, .scrub_bar, .nav_icon, .glass_panel, .brand_swatch => {
                const thunk = arena.create(AppCustomThunk) catch return null;
                thunk.* = .{ .renderer = self, .elem = elem };
                out.* = kiln_custom.CustomElement.appCustom(.{ .ctx = thunk, .draw = appCustomDraw });
            },
        }
        return out;
    }

    // -------------------------------------------------------------------------
    // GpuViewport: Ambient Backdrop + 240x135 Linear-Light Gaussian Blur Cache
    // -------------------------------------------------------------------------

    fn backdropPrepare(ctx: *anyopaque, _: kiln_vp.ViewportContext) kiln_vp.CompositeResult {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        const bg = self.active_backdrop orelse return .skip;
        self.last_backdrop_mode = bg.mode;
        if (bg.mode == .monolith) {
            self.prepared_backdrop = null;
            return .direct_draw;
        }
        gl.glActiveTexture(gl.GL_TEXTURE0);
        const curr_bare = bg.curr_key.len == 0 and bg.curr_seed == 0;
        const curr_focus = if (curr_bare) core.Rgb.fromU8(core.AdaptivePalette.default.focus_rgb) else bg.focus_rgb;
        const curr_ambient = if (curr_bare) core.Rgb.fromU8(core.AdaptivePalette.default.ambient_rgb) else bg.ambient_rgb;
        const curr = self.textures.getOrGenerateRef(bg.curr_key, bg.curr_seed, true, curr_focus, curr_ambient);
        const prev = if (bg.crossfade < 1.0 and (bg.prev_key.len > 0 or bg.prev_seed != 0))
            self.textures.getOrGenerateRef(bg.prev_key, bg.prev_seed, true, bg.focus_rgb, bg.ambient_rgb)
        else
            curr;
        const a = self.cachedBlur(if (bg.crossfade >= 1.0) curr else prev);
        // First lookup marked its slot MRU, so the second cannot evict it.
        const b = if (bg.crossfade <= 0.0 or bg.crossfade >= 1.0) a else self.cachedBlur(curr);
        self.prepared_backdrop = .{
            .sharp = .{ prev.tex_id, if (bg.crossfade <= 0.0) prev.tex_id else curr.tex_id },
            .blur = .{ a, b },
            .fade = if (a == b) 1.0 else bg.crossfade,
        };
        self.glass_backdrop = self.prepared_backdrop;
        return .direct_draw;
    }

    fn cachedBlur(self: *GlesRenderer, source: textures_mod.TexRef) gl.GLuint {
        var oldest: usize = 0;
        for (&self.blur_cache, 0..) |*entry, i| {
            if (entry.source) |cached| {
                if (cached.tex_id == source.tex_id and cached.revision == source.revision) {
                    entry.last_use = self.textures.frameCounter();
                    return self.blur_tex[i];
                }
            }
            if (entry.last_use < self.blur_cache[oldest].last_use) oldest = i;
        }
        self.blur_updates +%= 1;
        self.blur_cache[oldest] = .{ .source = source, .last_use = self.textures.frameCounter() };
        gl.glDisable(gl.GL_SCISSOR_TEST);
        gl.glDisable(gl.GL_BLEND);
        gl.glUseProgram(self.prog_blur);
        gl.glBindVertexArray(self.kiln.quad_vao);
        gl.glViewport(0, 0, BLUR_W, BLUR_H);
        gl.glActiveTexture(gl.GL_TEXTURE0);

        const sx = 1.0 / @as(f32, @floatFromInt(BLUR_W));
        const sy = 1.0 / @as(f32, @floatFromInt(BLUR_H));
        const dirs = [_][2]f32{ .{ sx, 0 }, .{ 0, sy }, .{ sx, 0 }, .{ 0, sy } };
        var src = source.tex_id;
        for (dirs, 0..) |d, i| {
            const dst = if (i % 2 == 0) BLUR_SCRATCH else oldest;
            bindBlurTarget(self.blur_fbo[dst]);
            gl.glBindTexture(gl.GL_TEXTURE_2D, src);
            setLoc2f(self.loc_blur.uDirection, d[0], d[1]);
            gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
            src = self.blur_tex[dst];
        }
        return self.blur_tex[oldest];
    }

    fn backdropComposite(ctx: *anyopaque, vp: kiln_vp.ViewportContext) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        const bg = self.active_backdrop orelse return;
        const bb = vp.logical;
        self.last_backdrop_mode = bg.mode;
        gl.glDisable(gl.GL_BLEND);
        gl.glUseProgram(self.prog_backdrop);
        gl.glBindVertexArray(self.kiln.quad_vao);
        setLoc4f(self.loc_backdrop.uRect, bb.x, bb.y, bb.w, bb.h);

        if (bg.mode == .monolith) {
            setLoc1f(self.loc_backdrop.uCrossfade, 1.0);
            setLoc3f(self.loc_backdrop.uAmbientRgb, 0.0, 0.0, 0.0);
            setLoc3f(self.loc_backdrop.uLampRgb, bg.focus_rgb.r, bg.focus_rgb.g, bg.focus_rgb.b);
            setLoc1f(self.loc_backdrop.uMode, @floatFromInt(@backingInt(bg.mode)));
            setLoc1f(self.loc_backdrop.uHeroFrac, 0.0);
            gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
            return;
        }

        const backdrop = self.prepared_backdrop orelse return;
        self.glass_backdrop = backdrop;
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glBindTexture(gl.GL_TEXTURE_2D, backdrop.blur[0]);
        gl.glActiveTexture(gl.GL_TEXTURE1);
        gl.glBindTexture(gl.GL_TEXTURE_2D, backdrop.blur[1]);
        gl.glActiveTexture(gl.GL_TEXTURE2);
        gl.glBindTexture(gl.GL_TEXTURE_2D, backdrop.sharp[0]);
        gl.glActiveTexture(gl.GL_TEXTURE3);
        gl.glBindTexture(gl.GL_TEXTURE_2D, backdrop.sharp[1]);
        setLoc1f(self.loc_backdrop.uCrossfade, backdrop.fade);
        setLoc3f(self.loc_backdrop.uAmbientRgb, bg.ambient_rgb.r, bg.ambient_rgb.g, bg.ambient_rgb.b);
        setLoc3f(self.loc_backdrop.uLampRgb, bg.focus_rgb.r, bg.focus_rgb.g, bg.focus_rgb.b);
        setLoc1f(self.loc_backdrop.uMode, @floatFromInt(@backingInt(bg.mode)));
        setLoc1f(self.loc_backdrop.uHeroFrac, bg.hero_height / theme.VIRTUAL_HEIGHT);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    // -------------------------------------------------------------------------
    // CustomPass 1: Pressed Wool Felt SDF Material
    // -------------------------------------------------------------------------

    fn feltEmit(
        ctx: *anyopaque,
        r: *kiln_gfx.Renderer,
        box: kiln_vp.LogicalRect,
        _: u32,
        data: ?*const anyopaque,
        _: *const kiln_pass.PassFrame,
    ) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        const elem: *const custom.CustomElement = @ptrCast(@alignCast(data orelse return));
        const p = &elem.payload.focus_pill;
        const margin: f32 = if (p.glow_strength > 0.001) @max(p.glow_spread, 4.0) else 1.5;
        const rect = [4]f32{ box.x - margin, box.y - margin, box.w + margin * 2.0, box.h + margin * 2.0 };
        const inst = FeltInstance{
            .rect = rect,
            .geometry = .{ box.w, box.h, margin, p.border_width },
            .radii = .{ p.corner_radius, p.corner_radius, p.corner_radius, p.corner_radius },
            .color_top = p.fill_top,
            .color_bottom = p.fill_bottom,
            .border_color = p.border_color,
            .glow = .{ p.glow_color[0], p.glow_color[1], p.glow_color[2], p.glow_strength },
            .params = .{ p.glow_spread, p.fill_fraction, p.felt_strength },
            .fill_accent = p.fill_accent,
            .felt_sheen = p.felt_sheen,
            .felt_deep = p.felt_deep,
        };
        r.queuePassInstance(
            &self.felt_pass,
            .{ .x = rect[0], .y = rect[1], .w = rect[2], .h = rect[3] },
            std.mem.asBytes(&inst),
        );
    }

    fn feltDraw(ctx: *anyopaque, run: kiln_pass.PassRun, frame: *const kiln_pass.PassFrame) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        gl.glUseProgram(self.prog_felt);
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glBindTexture(gl.GL_TEXTURE_2D, self.felt_atlas_tex);
        gl.glBindVertexArray(self.felt_vao);
        bindInstanceBuffer(FeltInstance, run.vbo, run.byte_offset, frame.caps.separate_vertex_bindings);
        gl.glDrawArraysInstanced(gl.GL_TRIANGLES, 0, 6, @intCast(run.instance_count));
    }

    // -------------------------------------------------------------------------
    // CustomPass 2: Instanced MediaCards (8 texture units per PassRun)
    // -------------------------------------------------------------------------

    fn cardEmit(
        ctx: *anyopaque,
        r: *kiln_gfx.Renderer,
        box: kiln_vp.LogicalRect,
        _: u32,
        data: ?*const anyopaque,
        frame: *const kiln_pass.PassFrame,
    ) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        const elem: *const custom.CustomElement = @ptrCast(@alignCast(data orelse return));
        const card = &elem.payload.media_card;

        // Spring scale anchored to the wall's edges: the first column grows rightward from its left edge,
        // the last column leftward from its right edge, so focus never breaks the 88px margin.
        const sw = box.w * card.scale;
        const sh = box.h * card.scale;
        const ax: f32 = switch (card.anchor) {
            .left => 0.0,
            .right => 1.0,
            .center => 0.5,
        };
        const sx = box.x - (sw - box.w) * ax;
        const sy = box.y - (sh - box.h) * 0.5;
        const glow_margin: f32 = if (card.halo > 0.01) 28.0 else 2.0;
        const rect = [4]f32{ sx - glow_margin, sy - glow_margin, sw + glow_margin * 2.0, sh + glow_margin * 2.0 };
        if (isClippedInFrame(frame, Bounds.fromRect(rect))) return;

        const breathing = !card.reduced_motion and card.halo > 0.01;
        if (breathing) self.animated_halo = true;
        const tex = self.textures.getOrGenerateRef(card.art_key, card.seed, card.is_landscape, card.focus_rgb, card.ambient_rgb);
        const show_title = !tex.is_uploaded and card.fallback_title_size > 0 and card.fallback_title.len > 0;
        const scrim = if (show_title and !card.slate) @max(card.bottom_scrim, 0.62) else card.bottom_scrim;

        // Keep sharp and spoiler-blurred cards on separate CustomPasses so sharp
        // batches execute the single-tap `prog_card` shader with zero blur overhead.
        const active_passes = if (card.blur) &self.card_blur_passes else &self.card_passes;
        if (card.blur != self.cur_card_blur or r.pass_batch_pass != &active_passes[self.cur_card_pass_idx]) {
            self.cur_card_group_count = 0;
            self.cur_card_blur = card.blur;
        }
        // Assign texture slot 0..7; flip alternating CustomPass pointer when a 9th distinct
        // texture arrives so Kiln splits a fresh PassRun with guaranteed unique slot->tex mapping.
        const slot: usize = if (std.mem.findScalar(gl.GLuint, self.cur_card_group[0..self.cur_card_group_count], tex.tex_id)) |existing|
            existing
        else blk: {
            if (self.cur_card_group_count == CARD_TEXTURE_UNITS) {
                self.cur_card_pass_idx ^= 1;
                self.cur_card_group_count = 0;
            }
            const next = self.cur_card_group_count;
            self.cur_card_group[next] = tex.tex_id;
            self.cur_card_group_count += 1;
            break :blk next;
        };

        const inst = CardInstance{
            .rect = rect,
            .geometry = .{ sw, sh, glow_margin, card.corner_radius },
            .light = .{ card.luminance, card.halo, if (breathing) 1.0 else 0.0, scrim },
            .accent = .{ card.focus_rgb.r, card.focus_rgb.g, card.focus_rgb.b },
            .decor = .{ card.progress, if (card.hairline) 1.0 else 0.0, card.bar_inset, card.alpha },
            .texture = .{ @floatFromInt(slot), if (card.watched) 1.0 else 0.0 },
        };

        // Pre-reserve before queueing so an OOM can never desync `card_draw_cursor` from `PassRun`.
        self.card_tex_entries.ensureUnusedCapacity(self.allocator, 1) catch return;
        const before_len = r.pass_bytes.items.len;
        r.queuePassInstance(
            &active_passes[self.cur_card_pass_idx],
            .{ .x = rect[0], .y = rect[1], .w = rect[2], .h = rect[3] },
            std.mem.asBytes(&inst),
        );
        if (r.pass_bytes.items.len > before_len) {
            self.card_tex_entries.appendAssumeCapacity(.{ .tex_id = tex.tex_id, .slot = @intCast(slot) });
        }

        // Placeholder-only serif title or textless key-art caption (queued into Kiln's text lane).
        if (show_title) {
            const pad: f32 = 18.0 * card.scale;
            const fsize: u16 = @intFromFloat(@max(12.0, @as(f32, @floatFromInt(card.fallback_title_size)) * card.scale));
            if (card.slate) {
                const m = self.text_atlas.measureText(card.fallback_title, text_mod.FONT_ID_SERIF, fsize, 0);
                const line_h = @as(f32, @floatFromInt(fsize)) * 1.1;
                const tx = sx + @max(0.0, (sw - m.width) * 0.5);
                const ty = sy + @max(0.0, (sh - line_h) * 0.5);
                const alpha = std.math.clamp(0.42 + 0.43 * card.luminance, 0.0, 0.85) * card.alpha;
                r.queueText(card.fallback_title, tx, ty, line_h, .{
                    .font_id = text_mod.FONT_ID_SERIF,
                    .font_size = fsize,
                    .color = floatColorU8(.{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, alpha }),
                });
            } else {
                const alpha = std.math.clamp(0.55 + 0.45 * card.luminance, 0.0, 1.0);
                self.emitWrappedSerif(
                    r,
                    card.fallback_title,
                    sx + pad,
                    sy + pad,
                    sw - pad * 2.0,
                    sh - pad * 2.0,
                    fsize,
                    3,
                    true,
                    .{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, alpha },
                    12,
                );
            }
        } else if (card.title_caption and tex.is_uploaded and card.fallback_title.len > 0) {
            const cbox = custom.posterCaptionBox(sx, sy, sw, sh, card.scale, card.progress >= 0.0);
            const base: f32 = @floatFromInt(@max(20, card.fallback_title_size -| 4));
            const fsize: u16 = @intFromFloat(@max(20.0, base * card.scale));
            const alpha = std.math.clamp(0.62 + 0.38 * card.luminance, 0.0, 1.0) * card.alpha;
            self.emitWrappedSerif(
                r,
                card.fallback_title,
                cbox.x,
                cbox.y,
                cbox.w,
                cbox.h,
                fsize,
                2,
                true,
                .{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, alpha },
                20,
            );
        }
    }

    fn cardDraw(ctx: *anyopaque, run: kiln_pass.PassRun, frame: *const kiln_pass.PassFrame) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        self.drawCardRun(self.prog_card, self.loc_card_breath, run, frame);
    }

    fn cardBlurDraw(ctx: *anyopaque, run: kiln_pass.PassRun, frame: *const kiln_pass.PassFrame) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        self.drawCardRun(self.prog_card_blur, self.loc_card_blur_breath, run, frame);
    }

    fn drawCardRun(self: *GlesRenderer, prog: gl.GLuint, loc_breath: gl.GLint, run: kiln_pass.PassRun, frame: *const kiln_pass.PassFrame) void {
        const start = self.card_draw_cursor;
        const count: usize = run.instance_count;
        self.card_draw_cursor += count;

        gl.glUseProgram(prog);
        if (self.animated_halo) {
            setLoc1f(loc_breath, 0.94 + 0.06 * @sin(self.current_elapsed_secs * 2.0));
        }

        var bound_mask: u8 = 0;
        if (start + count <= self.card_tex_entries.items.len) {
            for (self.card_tex_entries.items[start .. start + count]) |entry| {
                const bit = @as(u8, 1) << @intCast(entry.slot);
                if ((bound_mask & bit) == 0) {
                    bound_mask |= bit;
                    gl.glActiveTexture(@as(gl.GLenum, gl.GL_TEXTURE0) + @as(gl.GLenum, entry.slot));
                    gl.glBindTexture(gl.GL_TEXTURE_2D, entry.tex_id);
                }
            }
        }

        gl.glBindVertexArray(self.card_vao);
        bindInstanceBuffer(CardInstance, run.vbo, run.byte_offset, frame.caps.separate_vertex_bindings);
        gl.glDrawArraysInstanced(gl.GL_TRIANGLES, 0, 6, @intCast(run.instance_count));
    }

    // -------------------------------------------------------------------------
    // CustomPass 3: Clearlogo Image / Wrapped Serif Fallback
    // -------------------------------------------------------------------------

    fn logoEmit(
        ctx: *anyopaque,
        r: *kiln_gfx.Renderer,
        box: kiln_vp.LogicalRect,
        _: u32,
        data: ?*const anyopaque,
        _: *const kiln_pass.PassFrame,
    ) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        const elem: *const custom.CustomElement = @ptrCast(@alignCast(data orelse return));
        const cl = &elem.payload.clearlogo_image;

        if (self.textures.lookupUploaded(cl.key)) |entry| {
            const tw: f32 = @floatFromInt(@max(entry.width, 1));
            const th: f32 = @floatFromInt(@max(entry.height, 1));
            const k = @min(box.w / tw, box.h / th);
            const dw = tw * k;
            const dh = th * k;
            const dy = if (cl.align_bottom) box.y + box.h - dh else box.y + (box.h - dh) * 0.5;
            const rect = [4]f32{ @floor(box.x), @floor(dy), dw, dh };
            const dummy = [4]u8{ 0, 0, 0, 0 };
            self.logo_draws.ensureUnusedCapacity(self.allocator, 1) catch return;
            const before_len = r.pass_bytes.items.len;
            r.queuePassInstance(
                &self.logo_pass,
                .{ .x = rect[0], .y = rect[1], .w = rect[2], .h = rect[3] },
                &dummy,
            );
            if (r.pass_bytes.items.len > before_len) {
                self.logo_draws.appendAssumeCapacity(.{
                    .tex = entry.tex_id,
                    .rect = rect,
                    .tint = cl.tint,
                    .alpha = cl.color[3],
                    .invert = entry.invert_luma,
                    .luma = .{ entry.luma_lo, entry.luma_hi },
                });
            }
            return;
        }
        self.emitWrappedSerif(r, cl.fallback_title, box.x, box.y, box.w, box.h, cl.font_size, cl.max_lines, cl.align_bottom, cl.color, 12);
    }

    fn logoDraw(ctx: *anyopaque, run: kiln_pass.PassRun, _: *const kiln_pass.PassFrame) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        const start = self.logo_draw_cursor;
        const count: usize = run.instance_count;
        self.logo_draw_cursor += count;
        if (start + count > self.logo_draws.items.len) return;

        gl.glUseProgram(self.prog_logo);
        gl.glBindVertexArray(self.kiln.quad_vao);
        gl.glActiveTexture(gl.GL_TEXTURE0);
        for (self.logo_draws.items[start .. start + count]) |d| {
            gl.glBindTexture(gl.GL_TEXTURE_2D, d.tex);
            setLoc4f(self.loc_logo.uRect, d.rect[0], d.rect[1], d.rect[2], d.rect[3]);
            setLoc1f(self.loc_logo.uTint, if (d.tint) 1.0 else 0.0);
            setLoc1f(self.loc_logo.uAlpha, d.alpha);
            setLoc1f(self.loc_logo.uInvert, if (d.invert) 1.0 else 0.0);
            setLoc2f(self.loc_logo.uLumaRange, d.luma[0], d.luma[1]);
            gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
        }
    }

    // -------------------------------------------------------------------------
    // CustomPass 4: Emit-Only Caption Style Preview Stage
    // -------------------------------------------------------------------------

    fn emitCaptionSampleRuns(
        r: *kiln_gfx.Renderer,
        s: *const custom.CaptionSample,
        tx: f32,
        ty: f32,
        box_h: f32,
        speaker_w: f32,
        speaker_gap: f32,
        body_font: u16,
        body_size: u16,
        speaker_size: u16,
        dx: f32,
        dy: f32,
        override_col: ?[4]f32,
    ) void {
        if (s.speaker.len > 0) {
            const spk_col = override_col orelse .{ s.speaker_color[0], s.speaker_color[1], s.speaker_color[2], s.speaker_color[3] * s.alpha };
            r.queueText(s.speaker, tx + dx, ty + dy, box_h, .{
                .font_id = text_mod.FONT_ID_BOLD,
                .font_size = speaker_size,
                .color = floatColorU8(spk_col),
            });
        }
        const ink_col = override_col orelse .{ s.ink_color[0], s.ink_color[1], s.ink_color[2], s.ink_color[3] * s.alpha };
        r.queueText(s.text, tx + speaker_w + speaker_gap + dx, ty + dy, box_h, .{
            .font_id = body_font,
            .font_size = body_size,
            .color = floatColorU8(ink_col),
        });
    }

    fn captionEmit(
        ctx: *anyopaque,
        r: *kiln_gfx.Renderer,
        box: kiln_vp.LogicalRect,
        _: u32,
        data: ?*const anyopaque,
        _: *const kiln_pass.PassFrame,
    ) void {
        const self: *GlesRenderer = @ptrCast(@alignCast(ctx));
        const elem: *const custom.CustomElement = @ptrCast(@alignCast(data orelse return));
        const s = &elem.payload.caption_sample;
        const a = s.alpha;
        if (a <= 0.005) return;

        const is_hc = s.style == .high_contrast;
        const body_font: u16 = if (is_hc) text_mod.FONT_ID_BOLD else text_mod.FONT_ID_REGULAR;
        const body_size: u16 = if (is_hc) s.font_size + 2 else s.font_size;
        const speaker_size: u16 = if (s.speaker_font_size > 0)
            (if (is_hc) s.speaker_font_size + 2 else s.speaker_font_size)
        else
            body_size;

        const speaker_w: f32 = if (s.speaker.len > 0)
            self.text_atlas.measureText(s.speaker, text_mod.FONT_ID_BOLD, speaker_size, 0).width
        else
            0.0;
        const speaker_gap: f32 = if (s.speaker.len > 0) 8.0 else 0.0;
        const text_w: f32 = self.text_atlas.measureText(s.text, body_font, body_size, 0).width;
        const total_w: f32 = speaker_w + speaker_gap + text_w;
        const tile_rad = [4]f32{ 10, 10, 10, 10 };

        if (s.draw_tile) {
            r.queueSdfRect(box, 0, .{
                .fill_top = .{ 36.0 / 255.0, 38.0 / 255.0, 42.0 / 255.0, a },
                .fill_bottom = .{ 138.0 / 255.0, 142.0 / 255.0, 150.0 / 255.0, a },
                .corner_radii = tile_rad,
            });

            const scrim_peak: f32 = switch (s.style) {
                .minimal => 0.0,
                .cinema => 0.66,
                .glass, .high_contrast => 0.28,
            };
            if (scrim_peak > 0.001) {
                const start_frac: f32 = if (s.style == .cinema) 0.24 else 0.40;
                const sy = box.y + box.h * start_frac;
                r.queueSdfRect(.{ .x = box.x, .y = sy, .w = box.w, .h = box.y + box.h - sy }, 0, .{
                    .fill_top = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.0 },
                    .fill_bottom = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, scrim_peak * a },
                    .corner_radii = .{ 0, 0, 10, 10 },
                });
            }
        }

        const header_h: f32 = if (s.draw_tile and s.tile_label.len > 0) 24.0 else 0.0;
        const text_box_h: f32 = if (s.draw_tile) @floatFromInt(body_size + 6) else box.h;
        const tx: f32 = box.x + (box.w - total_w) * 0.5;
        const ty: f32 = if (s.draw_tile)
            box.y + header_h + (box.h - header_h - text_box_h) * 0.46
        else
            box.y;

        if (s.style == .glass or s.style == .high_contrast) {
            const pad_x: f32 = 12.0;
            const pad_y: f32 = if (s.draw_tile) 3.0 else 4.0;
            const plate_box = kiln_vp.LogicalRect{
                .x = tx - pad_x,
                .y = ty - pad_y,
                .w = total_w + pad_x * 2.0,
                .h = text_box_h + pad_y * 2.0,
            };
            const plate_radii = [4]f32{ 8, 8, 8, 8 };
            if (is_hc) {
                r.queueSdfRect(plate_box, 0, .{
                    .fill_top = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.88 * a },
                    .fill_bottom = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.88 * a },
                    .border_color = .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.34 * a },
                    .border_width = 1.5,
                    .glow_color = .{ 0.0, 0.0, 0.0 },
                    .glow_strength = 0.34 * a,
                    .glow_spread = 10.0,
                    .corner_radii = plate_radii,
                });
            } else {
                const op = s.opacity.alphaScale();
                const top_a = std.math.clamp(0.56 * op, 0.38, 0.84) * a;
                const bot_a = std.math.clamp(0.70 * op, 0.48, 0.92) * a;
                const col_top: [4]f32 = if (s.draw_tile)
                    .{ 34.0 / 255.0, 30.0 / 255.0, 27.0 / 255.0, top_a }
                else
                    .{ 20.0 / 255.0, 17.0 / 255.0, 15.0 / 255.0, top_a };
                const col_bot: [4]f32 = if (s.draw_tile)
                    .{ 14.0 / 255.0, 12.0 / 255.0, 10.0 / 255.0, bot_a }
                else
                    .{ 20.0 / 255.0, 17.0 / 255.0, 15.0 / 255.0, bot_a };
                r.queueSdfRect(plate_box, 0, .{
                    .fill_top = col_top,
                    .fill_bottom = col_bot,
                    .border_color = .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.24 * a },
                    .border_width = 1.0,
                    .glow_color = .{ 0.0, 0.0, 0.0 },
                    .glow_strength = 0.32 * a,
                    .glow_spread = 10.0,
                    .corner_radii = plate_radii,
                });
            }
        }

        switch (s.style) {
            .minimal => {
                emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, -3.0, 3.0, .{ 0.0, 0.0, 0.0, 0.30 * a });
                emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, -2.0, 2.0, .{ 0.0, 0.0, 0.0, 0.68 * a });
                emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, -1.0, 2.0, .{ 0.0, 0.0, 0.0, 0.52 * a });
                const contour_card = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.78 * a };
                const contour_diag = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.52 * a };
                const card_ring = [_][2]f32{ .{ -1.0, 0.0 }, .{ 1.0, 0.0 }, .{ 0.0, -1.0 }, .{ 0.0, 1.0 } };
                const diag_ring = [_][2]f32{ .{ -1.0, -1.0 }, .{ 1.0, -1.0 }, .{ -1.0, 1.0 }, .{ 1.0, 1.0 } };
                for (card_ring) |o| {
                    emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], contour_card);
                }
                for (diag_ring) |o| {
                    emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], contour_diag);
                }
            },
            .cinema => {
                const outer = [4]f32{ 0.0, 0.0, 0.0, 0.08 * a };
                const outer_ring = [_][2]f32{
                    .{ -5.0, 0.0 },  .{ 5.0, 0.0 },  .{ 0.0, -5.0 }, .{ 0.0, 5.0 },
                    .{ -4.0, -3.0 }, .{ 4.0, -3.0 }, .{ -4.0, 3.0 }, .{ 4.0, 3.0 },
                    .{ -3.0, -4.0 }, .{ 3.0, -4.0 }, .{ -3.0, 4.0 }, .{ 3.0, 4.0 },
                };
                for (outer_ring) |o| {
                    emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], outer);
                }
                const mid = [4]f32{ 0.0, 0.0, 0.0, 0.14 * a };
                const mid_ring = [_][2]f32{
                    .{ -3.0, 0.0 },  .{ 3.0, 0.0 },  .{ 0.0, -3.0 }, .{ 0.0, 3.0 },
                    .{ -2.0, -2.0 }, .{ 2.0, -2.0 }, .{ -2.0, 2.0 }, .{ 2.0, 2.0 },
                };
                for (mid_ring) |o| {
                    emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], mid);
                }
                emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, 0.0, 1.0, .{ 0.0, 0.0, 0.0, 0.44 * a });
            },
            .glass => {
                emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, 0.0, 1.0, .{ 0.0, 0.0, 0.0, 0.46 * a });
            },
            .high_contrast => {},
        }
        emitCaptionSampleRuns(r, s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, 0.0, 0.0, null);

        if (s.draw_tile) {
            if (s.tile_label.len > 0) {
                const label_font = theme.tracked(theme.FONT_BOLD, 16, 0.11);
                const label_col: [4]f32 = if (s.selected)
                    .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], a }
                else
                    .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.72 * a };
                r.queueText(s.tile_label, box.x + 12.0, box.y + 6.0, 20.0, .{
                    .font_id = label_font,
                    .font_size = 16,
                    .color = floatColorU8(label_col),
                });
            }
            if (s.tile_note.len > 0) {
                const note_w = self.text_atlas.measureText(s.tile_note, text_mod.FONT_ID_REGULAR, 18, 0).width;
                const note_col = [4]f32{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.76 * a };
                r.queueText(s.tile_note, box.x + box.w - 12.0 - note_w, box.y + 5.0, 20.0, .{
                    .font_id = text_mod.FONT_ID_REGULAR,
                    .font_size = 18,
                    .color = floatColorU8(note_col),
                });
            }

            if (s.selected) {
                r.queueSdfRect(box, 0, .{
                    .border_color = .{ theme.N_FOCUS_RING[0], theme.N_FOCUS_RING[1], theme.N_FOCUS_RING[2], 0.96 * a },
                    .border_width = 2.0,
                    .glow_color = s.accent_rgb,
                    .glow_strength = 0.18 * a,
                    .glow_spread = 10.0,
                    .corner_radii = tile_rad,
                });
            } else {
                r.queueSdfRect(box, 0, .{
                    .border_color = .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.18 * a },
                    .border_width = 1.0,
                    .corner_radii = tile_rad,
                });
            }
        }
    }

    // -------------------------------------------------------------------------
    // AppCustomDraw: Domain Single-Quad Widgets
    // -------------------------------------------------------------------------

    fn appCustomDraw(ctx: *anyopaque, box: kiln_vp.LogicalRect) void {
        const thunk: *const AppCustomThunk = @ptrCast(@alignCast(ctx));
        const self = thunk.renderer;
        const elem = thunk.elem;
        switch (elem.kind) {
            .radial_progress => self.drawRadialPie(box, &elem.payload.radial_progress),
            .scrub_bar => self.drawScrubBar(box, &elem.payload.scrub_bar),
            .nav_icon => self.drawNavIcon(box, &elem.payload.nav_icon),
            .glass_panel => self.drawGlassPanel(box, &elem.payload.glass_panel),
            .qr_code => self.drawQrCode(box, &elem.payload.qr_code),
            .brand_swatch => self.drawBrandSwatch(box, &elem.payload.brand_swatch),
            else => unreachable,
        }
    }

    /// Smoked-espresso glass: the cached backdrop blur behind the panel, tinted toward espresso.
    fn drawGlassPanel(self: *GlesRenderer, box: kiln_vp.LogicalRect, gp: *const custom.GlassPanel) void {
        gl.glUseProgram(self.prog_glass);
        gl.glBindVertexArray(self.kiln.quad_vao);
        const backdrop = self.glass_backdrop;
        const blur = if (backdrop) |b| b.blur else [2]gl.GLuint{ self.blur_tex[0], self.blur_tex[0] };
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glBindTexture(gl.GL_TEXTURE_2D, blur[0]);
        gl.glActiveTexture(gl.GL_TEXTURE1);
        gl.glBindTexture(gl.GL_TEXTURE_2D, blur[1]);
        setLoc1f(self.loc_glass.uBlurFade, if (backdrop) |b| b.fade else 1.0);
        setLoc4f(self.loc_glass.uRect, box.x, box.y, box.w, box.h);
        const use_blur = backdrop != null and self.last_backdrop_mode != .monolith;
        setLoc4f(self.loc_glass.uTint, gp.tint[0], gp.tint[1], gp.tint[2], if (use_blur) gp.tint[3] else 1.0);
        setLoc1f(self.loc_glass.uAlpha, gp.alpha);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawQrCode(self: *GlesRenderer, box: kiln_vp.LogicalRect, qr_elem: *const custom.QrCode) void {
        if (qr_elem.data.len == 0 or qr_elem.alpha <= 0.01) return;
        const cached = self.qr_tex != 0 and
            qr_elem.data.len == self.qr_key_len and
            std.mem.eql(u8, self.qr_key_buf[0..self.qr_key_len], qr_elem.data);
        gl.glActiveTexture(gl.GL_TEXTURE0);
        if (!cached) {
            const mat = core.qr.encode(qr_elem.data) orelse return;
            const quiet: usize = 4;
            const dim: usize = @as(usize, mat.size) + quiet * 2;
            var rgba: [(core.qr.MAX_SIZE + 8) * (core.qr.MAX_SIZE + 8) * 4]u8 = undefined;
            for (0..dim) |y| {
                for (0..dim) |x| {
                    const in_qr = x >= quiet and y >= quiet and x < quiet + mat.size and y < quiet + mat.size;
                    const dark = in_qr and mat.get(x - quiet, y - quiet);
                    const off = (y * dim + x) * 4;
                    if (dark) {
                        rgba[off + 0] = 10;
                        rgba[off + 1] = 9;
                        rgba[off + 2] = 8;
                    } else {
                        rgba[off + 0] = 242;
                        rgba[off + 1] = 239;
                        rgba[off + 2] = 234;
                    }
                    rgba[off + 3] = 255;
                }
            }
            if (self.qr_tex == 0) gl.glGenTextures(1, &self.qr_tex);
            if (self.qr_tex == 0) return;
            gl.glBindTexture(gl.GL_TEXTURE_2D, self.qr_tex);
            gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 1);
            gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_RGBA8, @intCast(dim), @intCast(dim), 0, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, &rgba);
            gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 4);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_NEAREST);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_NEAREST);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);

            const copy_len = @min(qr_elem.data.len, self.qr_key_buf.len);
            @memcpy(self.qr_key_buf[0..copy_len], qr_elem.data[0..copy_len]);
            self.qr_key_len = copy_len;
        }

        gl.glUseProgram(self.prog_logo);
        gl.glBindVertexArray(self.kiln.quad_vao);
        gl.glBindTexture(gl.GL_TEXTURE_2D, self.qr_tex);
        setLoc4f(self.loc_logo.uRect, @floor(box.x), @floor(box.y), @floor(box.w), @floor(box.h));
        setLoc1f(self.loc_logo.uTint, 0.0);
        setLoc1f(self.loc_logo.uAlpha, qr_elem.alpha);
        setLoc1f(self.loc_logo.uInvert, 0.0);
        setLoc2f(self.loc_logo.uLumaRange, 0.0, 1.0);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawRadialPie(self: *GlesRenderer, box: kiln_vp.LogicalRect, pie: *const custom.RadialProgress) void {
        gl.glUseProgram(self.prog_pie);
        gl.glBindVertexArray(self.kiln.quad_vao);
        setLoc4f(self.loc_pie.uRect, box.x, box.y, box.w, box.h);
        setLoc1f(self.loc_pie.uFraction, pie.fraction);
        setLoc1f(self.loc_pie.uWatched, if (pie.watched) 1.0 else 0.0);
        setLoc3f(self.loc_pie.uAccentRgb, pie.accent_rgb.r, pie.accent_rgb.g, pie.accent_rgb.b);
        setLoc1f(self.loc_pie.uAlpha, pie.alpha);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawScrubBar(self: *GlesRenderer, box: kiln_vp.LogicalRect, sb: *const custom.ScrubBar) void {
        gl.glUseProgram(self.prog_scrub);
        gl.glBindVertexArray(self.kiln.quad_vao);
        setLoc4f(self.loc_scrub.uRect, box.x, box.y, box.w, box.h);
        setLoc2f(self.loc_scrub.uSize, box.w, box.h);
        setLoc1f(self.loc_scrub.uFraction, sb.fraction);
        setLoc1f(self.loc_scrub.uFocused, if (sb.focused) 1.0 else 0.0);
        setLoc3f(self.loc_scrub.uAccentRgb, sb.accent_rgb.r, sb.accent_rgb.g, sb.accent_rgb.b);
        setLoc1f(self.loc_scrub.uAlpha, sb.alpha);
        setLoc1f(self.loc_scrub.uThin, if (sb.thin) 1.0 else 0.0);
        setLoc4f(self.loc_scrub.uSkipSpan0, sb.skip_spans[0][0], sb.skip_spans[0][1], sb.skip_spans[1][0], sb.skip_spans[1][1]);
        setLoc4f(self.loc_scrub.uSkipSpan1, sb.skip_spans[2][0], sb.skip_spans[2][1], sb.skip_spans[3][0], sb.skip_spans[3][1]);
        setLoc4f(self.loc_scrub.uTick0, sb.ticks[0], sb.ticks[1], sb.ticks[2], sb.ticks[3]);
        setLoc4f(self.loc_scrub.uTick1, sb.ticks[4], sb.ticks[5], sb.ticks[6], sb.ticks[7]);
        setLoc4f(self.loc_scrub.uTick2, sb.ticks[8], sb.ticks[9], sb.ticks[10], sb.ticks[11]);
        setLoc4f(self.loc_scrub.uTick3, sb.ticks[12], sb.ticks[13], sb.ticks[14], sb.ticks[15]);
        setLoc1f(self.loc_scrub.uHotTick, sb.hot_tick);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawNavIcon(self: *GlesRenderer, box: kiln_vp.LogicalRect, ni: *const custom.NavIcon) void {
        gl.glUseProgram(self.prog_icon);
        gl.glBindVertexArray(self.kiln.quad_vao);
        setLoc4f(self.loc_icon.uRect, box.x, box.y, box.w, box.h);
        setLoc1i(self.loc_icon.uIcon, @backingInt(ni.icon));
        setLoc4f(self.loc_icon.uColor, ni.color[0], ni.color[1], ni.color[2], ni.color[3]);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawBrandSwatch(self: *GlesRenderer, box: kiln_vp.LogicalRect, sw: *const custom.BrandSwatch) void {
        gl.glUseProgram(self.prog_swatch);
        gl.glBindVertexArray(self.kiln.quad_vao);
        setLoc4f(self.loc_swatch.uRect, box.x, box.y, box.w, box.h);
        setLoc4f(self.loc_swatch.uWithCol, sw.with_col[0], sw.with_col[1], sw.with_col[2], sw.with_col[3]);
        setLoc4f(self.loc_swatch.uSheenCol, sw.sheen_col[0], sw.sheen_col[1], sw.sheen_col[2], sw.sheen_col[3]);
        setLoc1f(self.loc_swatch.uAlpha, sw.alpha);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    // -------------------------------------------------------------------------
    // Shared Editorial Serif Wrapping Helper (powered by `kiln.text.wrap`)
    // -------------------------------------------------------------------------

    const MAX_WRAP_LINES: usize = 4;

    /// Newsreader serif block: shrinks to fit `max_lines` within `max_w`, then bottom/top aligns.
    fn emitWrappedSerif(
        self: *GlesRenderer,
        r: *kiln_gfx.Renderer,
        str: []const u8,
        x: f32,
        y: f32,
        max_w: f32,
        max_h: f32,
        font_size: u16,
        max_lines_in: u8,
        align_bottom: bool,
        color: [4]f32,
        min_size: u16,
    ) void {
        if (str.len == 0 or max_w <= 4.0) return;
        const max_lines: usize = @max(1, @min(@as(usize, max_lines_in), MAX_WRAP_LINES));
        var lines_buf: [MAX_WRAP_LINES][]const u8 = undefined;
        const factors = [_]f32{ 1.0, 0.86, 0.74, 0.64 };
        var size: u16 = font_size;
        var res: kiln_wrap.WrapResult = .{ .count = 0, .overflow = true, .widest = 0 };
        const floor: f32 = @floatFromInt(@max(min_size, 1));
        for (factors) |f| {
            size = @intFromFloat(@max(floor, @as(f32, @floatFromInt(font_size)) * f));
            res = kiln_wrap.wrapWords(self.text_atlas, str, text_mod.FONT_ID_SERIF, size, max_w, lines_buf[0..max_lines]);
            const line_h_try = @as(f32, @floatFromInt(size)) * 1.1;
            if (!res.overflow and res.widest <= max_w + 0.5 and line_h_try * @as(f32, @floatFromInt(res.count)) <= max_h + 1.0) break;
        }
        if (res.count == 0) return;
        const line_h = @as(f32, @floatFromInt(size)) * 1.1;
        const total_h = line_h * @as(f32, @floatFromInt(res.count));
        var ty = if (align_bottom) y + max_h - total_h else y;
        const rgba = floatColorU8(color);
        for (lines_buf[0..res.count], 0..) |line, li| {
            var draw_line = line;
            var ell_buf: [192]u8 = undefined;
            if (res.overflow and li + 1 == res.count) {
                var end: usize = @min(line.len, 180);
                while (end > 0) {
                    end = kiln_wrap.utf8Floor(line, end);
                    const cand = std.fmt.bufPrint(&ell_buf, "{s}\u{2026}", .{std.mem.trimEnd(u8, line[0..end], " ")}) catch break;
                    if (self.text_atlas.measureText(cand, text_mod.FONT_ID_SERIF, size, 0).width <= max_w) {
                        draw_line = cand;
                        break;
                    }
                    end -= 1;
                }
            }
            r.queueText(draw_line, x, ty, line_h, .{
                .font_id = text_mod.FONT_ID_SERIF,
                .font_size = size,
                .color = rgba,
            });
            ty += line_h;
        }
    }

    fn cacheUniformLocations(self: *GlesRenderer) void {
        self.loc_card_breath = gl.glGetUniformLocation(self.prog_card, "uHaloBreath");
        self.loc_card_blur_breath = gl.glGetUniformLocation(self.prog_card_blur, "uHaloBreath");
        self.loc_blur = resolveLocs(BlurLocs, self.prog_blur);
        self.loc_backdrop = resolveLocs(BackdropLocs, self.prog_backdrop);
        self.loc_logo = resolveLocs(LogoLocs, self.prog_logo);
        self.loc_glass = resolveLocs(GlassLocs, self.prog_glass);
        self.loc_pie = resolveLocs(PieLocs, self.prog_pie);
        self.loc_scrub = resolveLocs(ScrubLocs, self.prog_scrub);
        self.loc_icon = resolveLocs(IconLocs, self.prog_icon);
        self.loc_swatch = resolveLocs(SwatchLocs, self.prog_swatch);
        for ([_]gl.GLuint{
            self.prog_felt,      self.prog_backdrop, self.prog_card,
            self.prog_card_blur, self.prog_pie,      self.prog_scrub,
            self.prog_icon,      self.prog_logo,     self.prog_glass,
            self.prog_swatch,
        }) |program| {
            gl.glUseProgram(program);
            setLoc2f(gl.glGetUniformLocation(program, "uVirtualRes"), theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        }

        // Bind constant sampler units once on link.
        gl.glUseProgram(self.prog_felt);
        setLoc1i(gl.glGetUniformLocation(self.prog_felt, "uFeltAtlas"), 0);
        gl.glUseProgram(self.prog_blur);
        setLoc2f(gl.glGetUniformLocation(self.prog_blur, "uVirtualRes"), BLUR_W, BLUR_H);
        setLoc4f(self.loc_blur.uRect, 0, 0, BLUR_W, BLUR_H);
        setLoc1i(gl.glGetUniformLocation(self.prog_blur, "uTex0"), 0);
        gl.glUseProgram(self.prog_backdrop);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uBlurTex0"), 0);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uBlurTex1"), 1);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uSharpTex0"), 2);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uSharpTex1"), 3);
        const card_units = comptime blk: {
            var units: [CARD_TEXTURE_UNITS]gl.GLint = undefined;
            for (&units, 0..) |*unit, i| unit.* = @intCast(i);
            break :blk units;
        };
        gl.glUseProgram(self.prog_card);
        gl.glUniform1iv(gl.glGetUniformLocation(self.prog_card, "uCards[0]"), CARD_TEXTURE_UNITS, &card_units);
        gl.glUseProgram(self.prog_card_blur);
        gl.glUniform1iv(gl.glGetUniformLocation(self.prog_card_blur, "uCards[0]"), CARD_TEXTURE_UNITS, &card_units);
        gl.glUseProgram(self.prog_logo);
        setLoc1i(gl.glGetUniformLocation(self.prog_logo, "uTex"), 0);
        gl.glUseProgram(self.prog_glass);
        setLoc1i(gl.glGetUniformLocation(self.prog_glass, "uBlurTex0"), 0);
        setLoc1i(gl.glGetUniformLocation(self.prog_glass, "uBlurTex1"), 1);
        gl.glUseProgram(0);
    }
};

fn isClippedInFrame(frame: *const kiln_pass.PassFrame, bounds: Bounds) bool {
    const vw: f32 = @floatFromInt(frame.fb_w);
    const vh: f32 = @floatFromInt(frame.fb_h);
    const vis = if (frame.clip) |r| Bounds{
        .x0 = @as(f32, @floatFromInt(r.x)) * (frame.logical_w / vw),
        .x1 = @as(f32, @floatFromInt(r.x + r.w)) * (frame.logical_w / vw),
        .y0 = @as(f32, @floatFromInt(frame.fb_h - r.y - r.h)) * (frame.logical_h / vh),
        .y1 = @as(f32, @floatFromInt(frame.fb_h - r.y)) * (frame.logical_h / vh),
    } else Bounds{ .x0 = 0, .y0 = 0, .x1 = frame.logical_w, .y1 = frame.logical_h };
    return vis.x0 >= vis.x1 or vis.y0 >= vis.y1 or !vis.intersects(bounds);
}

fn initInstanceVao(comptime Instance: type, vao: *gl.GLuint, separate_bindings: bool) void {
    gl.glGenVertexArrays(1, vao);
    gl.glBindVertexArray(vao.*);
    inline for (@typeInfo(Instance).@"struct".field_names, @typeInfo(Instance).@"struct".field_types, 0..) |field_name, field_type, attr| {
        const arr = @typeInfo(field_type).array;
        const gl_type: gl.GLenum = if (arr.child == u8) gl.GL_UNSIGNED_BYTE else gl.GL_FLOAT;
        const normalized: gl.GLboolean = if (arr.child == u8) gl.GL_TRUE else gl.GL_FALSE;
        gl.glEnableVertexAttribArray(attr);
        if (separate_bindings and @hasDecl(gl, "glVertexAttribFormat")) {
            gl.glVertexAttribFormat(attr, arr.len, gl_type, normalized, @offsetOf(Instance, field_name));
            gl.glVertexAttribBinding(attr, 0);
        } else gl.glVertexAttribDivisor(attr, 1);
    }
    if (separate_bindings and @hasDecl(gl, "glVertexBindingDivisor")) gl.glVertexBindingDivisor(0, 1);
}

fn bindInstanceBuffer(comptime Instance: type, vbo: gl.GLuint, offset: usize, separate_bindings: bool) void {
    const stride = @sizeOf(Instance);
    if (separate_bindings and @hasDecl(gl, "glBindVertexBuffer")) {
        gl.glBindVertexBuffer(0, vbo, @intCast(offset), stride);
    } else {
        gl.glBindBuffer(gl.GL_ARRAY_BUFFER, vbo);
        inline for (@typeInfo(Instance).@"struct".field_names, @typeInfo(Instance).@"struct".field_types, 0..) |field_name, field_type, attr| {
            const arr = @typeInfo(field_type).array;
            const gl_type: gl.GLenum = if (arr.child == u8) gl.GL_UNSIGNED_BYTE else gl.GL_FLOAT;
            const normalized: gl.GLboolean = if (arr.child == u8) gl.GL_TRUE else gl.GL_FALSE;
            gl.glVertexAttribPointer(attr, arr.len, gl_type, normalized, stride, @ptrFromInt(offset + @offsetOf(Instance, field_name)));
        }
    }
}

/// `glInvalidateFramebuffer` (GLES 3.0 core) lets Mali/PowerVR tilers skip reloading the stale blur
/// tile from DRAM before each pass. Prefer Kiln's binding; when it lacks the symbol (Kiln
/// `v1.0.0-rc.1` replaces `@cImport` with hand-written bindings) bind the GLES 3.0 entry point
/// directly on Android/Linux (`libGLESv3` and `libGLESv2` both export it), so the discard can never
/// silently drop out. Other targets never link this renderer; `null` keeps them compiling.
const invalidateFramebuffer = if (@hasDecl(gl, "glInvalidateFramebuffer"))
    gl.glInvalidateFramebuffer
else if (builtin.os.tag == .linux)
    @extern(*const fn (target: c_uint, num_attachments: c_int, attachments: [*]const c_uint) callconv(.c) void, .{ .name = "glInvalidateFramebuffer" })
else
    null;

fn bindBlurTarget(fbo: gl.GLuint) void {
    gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, fbo);
    if (@TypeOf(invalidateFramebuffer) != @TypeOf(null)) {
        const attachments = [1]gl.GLenum{gl.GL_COLOR_ATTACHMENT0};
        invalidateFramebuffer(gl.GL_FRAMEBUFFER, attachments.len, &attachments);
    }
}

fn floatColorU8(c: [4]f32) [4]u8 {
    return .{
        @intFromFloat(@round(std.math.clamp(c[0], 0.0, 1.0) * 255.0)),
        @intFromFloat(@round(std.math.clamp(c[1], 0.0, 1.0) * 255.0)),
        @intFromFloat(@round(std.math.clamp(c[2], 0.0, 1.0) * 255.0)),
        @intFromFloat(@round(std.math.clamp(c[3], 0.0, 1.0) * 255.0)),
    };
}

fn setLoc1i(loc: gl.GLint, v: i32) void {
    if (loc >= 0) gl.glUniform1i(loc, v);
}

fn setLoc1f(loc: gl.GLint, v: f32) void {
    if (loc >= 0) gl.glUniform1f(loc, v);
}

fn setLoc2f(loc: gl.GLint, a: f32, b: f32) void {
    if (loc >= 0) gl.glUniform2f(loc, a, b);
}

fn setLoc3f(loc: gl.GLint, a: f32, b: f32, c: f32) void {
    if (loc >= 0) gl.glUniform3f(loc, a, b, c);
}

fn setLoc4f(loc: gl.GLint, a: f32, b: f32, c: f32, d: f32) void {
    if (loc >= 0) gl.glUniform4f(loc, a, b, c, d);
}

const FELT_ATLAS_SIZE: usize = 256;

/// Deterministic 256x256 seamless curved-Merino wool fiber atlas packed as RGBA8:
/// R = NormalX, G = NormalY, B = FiberHeight, A = Micro-AO. Matches site/web-remote felt.js.
fn buildMerinoFeltAtlasRgba(allocator: std.mem.Allocator) ![]u8 {
    const n: usize = FELT_ATLAS_SIZE;
    const mask: usize = n - 1;
    const nf: f32 = @floatFromInt(n);
    const two_pi: f32 = std.math.pi * 2.0;

    const h = try allocator.alloc(f32, n * n);
    defer allocator.free(h);

    var state: u32 = 0x5c1420a1;
    const nextRand = struct {
        fn call(s: *u32) f32 {
            s.* +%= 0x6d2b79f5;
            var t: u32 = (s.* ^ (s.* >> 15)) *% (1 | s.*);
            t = (t +% ((t ^ (t >> 7)) *% (61 | t))) ^ t;
            return @as(f32, @floatFromInt(t ^ (t >> 14))) / 4294967296.0;
        }
    }.call;

    // 1. Periodic macro nap undulation
    for (0..n) |y| {
        const ny: f32 = (@as(f32, @floatFromInt(y)) / nf) * two_pi;
        for (0..n) |x| {
            const nx: f32 = (@as(f32, @floatFromInt(x)) / nf) * two_pi;
            const m: f32 = 0.50 +
                0.11 * @sin(nx * 2.0 + ny + 0.4) +
                0.08 * @cos(nx * 3.0 - ny * 2.0 + 1.1) +
                0.06 * @sin(nx * 5.0 + ny * 4.0 - 0.7) +
                (nextRand(&state) - 0.5) * 0.09;
            h[y * n + x] = std.math.clamp(m, 0.0, 1.0);
        }
    }

    // 2. Interlaced curved Merino strands wrapped toroidally across 4 depths
    const Layer = struct {
        count: usize,
        min_len: f32,
        max_len: f32,
        min_lum: f32,
        max_lum: f32,
        min_a: f32,
        max_a: f32,
        bias: f32,
        curl: f32,
    };
    const layers = [_]Layer{
        .{ .count = 2400, .min_len = 6.0, .max_len = 15.0, .min_lum = 0.08, .max_lum = 0.45, .min_a = 0.22, .max_a = 0.48, .bias = 0.14, .curl = 0.58 },
        .{ .count = 2500, .min_len = 5.0, .max_len = 13.0, .min_lum = 0.40, .max_lum = 0.79, .min_a = 0.20, .max_a = 0.44, .bias = 0.28, .curl = 0.70 },
        .{ .count = 1800, .min_len = 4.0, .max_len = 10.5, .min_lum = 0.74, .max_lum = 1.00, .min_a = 0.16, .max_a = 0.36, .bias = 0.44, .curl = 0.80 },
        .{ .count = 700, .min_len = 4.0, .max_len = 9.5, .min_lum = 0.05, .max_lum = 0.19, .min_a = 0.18, .max_a = 0.34, .bias = 0.18, .curl = 0.74 },
    };
    const nap_angle: f32 = -0.52;

    for (layers) |layer| {
        for (0..layer.count) |_| {
            const x0 = nextRand(&state) * nf;
            const y0 = nextRand(&state) * nf;
            const len = layer.min_len + nextRand(&state) * (layer.max_len - layer.min_len);
            const ang = if (nextRand(&state) < layer.bias)
                nap_angle + (nextRand(&state) + nextRand(&state) - 1.0) * 0.65
            else
                nextRand(&state) * two_pi;
            const dx = @cos(ang) * len;
            const dy = @sin(ang) * len;
            const bend = (nextRand(&state) - 0.5) * len * layer.curl;
            const cx = x0 + dx * 0.5 - dy * (bend / len);
            const cy = y0 + dy * 0.5 + dx * (bend / len);
            const x2 = x0 + dx;
            const y2 = y0 + dy;
            const lum = layer.min_lum + nextRand(&state) * (layer.max_lum - layer.min_lum);
            const alpha = layer.min_a + nextRand(&state) * (layer.max_a - layer.min_a);

            const steps: usize = @max(@as(usize, 5), @as(usize, @intFromFloat(@ceil(len * 1.4))));
            for (0..steps) |s_idx| {
                const t: f32 = @as(f32, @floatFromInt(s_idx)) / @as(f32, @floatFromInt(steps - 1));
                const it: f32 = 1.0 - t;
                const px = it * it * x0 + 2.0 * it * t * cx + t * t * x2;
                const py = it * it * y0 + 2.0 * it * t * cy + t * t * y2;
                const ix_i: isize = @intFromFloat(@floor(px));
                const iy_i: isize = @intFromFloat(@floor(py));
                const ix: usize = @intCast(@mod(ix_i, @as(isize, @intCast(n))));
                const iy: usize = @intCast(@mod(iy_i, @as(isize, @intCast(n))));
                const idx = iy * n + ix;
                h[idx] = h[idx] * (1.0 - alpha) + lum * alpha;
            }
        }
    }

    // 3. Multi-scale Scharr normals + local cavity micro-AO
    const out = try allocator.alloc(u8, n * n * 4);
    errdefer allocator.free(out);

    const sampleH = struct {
        fn at(buf: []const f32, x: isize, y: isize) f32 {
            const ux: usize = @intCast(x & @as(isize, @intCast(mask)));
            const uy: usize = @intCast(y & @as(isize, @intCast(mask)));
            return buf[uy * n + ux];
        }
    }.at;

    for (0..n) |y| {
        const yi: isize = @intCast(y);
        for (0..n) |x| {
            const xi: isize = @intCast(x);
            const tl = sampleH(h, xi - 1, yi - 1);
            const tc = sampleH(h, xi, yi - 1);
            const tr = sampleH(h, xi + 1, yi - 1);
            const ml = sampleH(h, xi - 1, yi);
            const mc = sampleH(h, xi, yi);
            const mr = sampleH(h, xi + 1, yi);
            const bl = sampleH(h, xi - 1, yi + 1);
            const bc = sampleH(h, xi, yi + 1);
            const br = sampleH(h, xi + 1, yi + 1);

            const gx1 = (3.0 * tr + 10.0 * mr + 3.0 * br - (3.0 * tl + 10.0 * ml + 3.0 * bl)) / 16.0;
            const gy1 = (3.0 * bl + 10.0 * bc + 3.0 * br - (3.0 * tl + 10.0 * tc + 3.0 * tr)) / 16.0;
            const gx3 = (sampleH(h, xi + 3, yi) - sampleH(h, xi - 3, yi)) * 0.5;
            const gy3 = (sampleH(h, xi, yi + 3) - sampleH(h, xi, yi - 3)) * 0.5;

            const nx = std.math.clamp(-(gx1 * 0.72 + gx3 * 0.28) * 2.9, -1.0, 1.0);
            const ny = std.math.clamp(-(gy1 * 0.72 + gy3 * 0.28) * 2.9, -1.0, 1.0);

            const avg = (tl + tc + tr + ml + mc + mr + bl + bc + br +
                sampleH(h, xi - 3, yi) + sampleH(h, xi + 3, yi) +
                sampleH(h, xi, yi - 3) + sampleH(h, xi, yi + 3)) / 13.0;
            const ao = std.math.clamp(0.52 + (mc - avg) * 2.25 + (mc - 0.5) * 0.45, 0.0, 1.0);

            const o_idx = (y * n + x) * 4;
            out[o_idx] = @intFromFloat(@round((nx * 0.5 + 0.5) * 255.0));
            out[o_idx + 1] = @intFromFloat(@round((ny * 0.5 + 0.5) * 255.0));
            out[o_idx + 2] = @intFromFloat(@round(std.math.clamp(mc, 0.0, 1.0) * 255.0));
            out[o_idx + 3] = @intFromFloat(@round(ao * 255.0));
        }
    }
    return out;
}

fn createMerinoFeltAtlasTexture(allocator: std.mem.Allocator) !gl.GLuint {
    const pixels = try buildMerinoFeltAtlasRgba(allocator);
    defer allocator.free(pixels);

    var tex: gl.GLuint = 0;
    gl.glGenTextures(1, &tex);
    gl.glBindTexture(gl.GL_TEXTURE_2D, tex);
    gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 1);
    gl.glTexImage2D(
        gl.GL_TEXTURE_2D,
        0,
        gl.GL_RGBA8,
        @intCast(FELT_ATLAS_SIZE),
        @intCast(FELT_ATLAS_SIZE),
        0,
        gl.GL_RGBA,
        gl.GL_UNSIGNED_BYTE,
        pixels.ptr,
    );
    gl.glGenerateMipmap(gl.GL_TEXTURE_2D);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR_MIPMAP_LINEAR);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_REPEAT);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_REPEAT);
    gl.glBindTexture(gl.GL_TEXTURE_2D, 0);
    return tex;
}

test "merino felt atlas has non-trivial normal, height, and micro-AO relief" {
    const data = try buildMerinoFeltAtlasRgba(std.testing.allocator);
    defer std.testing.allocator.free(data);
    try std.testing.expectEqual(FELT_ATLAS_SIZE * FELT_ATLAS_SIZE * 4, data.len);
    var min_h: u8 = 255;
    var max_h: u8 = 0;
    var min_nx: u8 = 255;
    var max_nx: u8 = 0;
    var i: usize = 0;
    while (i < data.len) : (i += 4) {
        min_nx = @min(min_nx, data[i]);
        max_nx = @max(max_nx, data[i]);
        min_h = @min(min_h, data[i + 2]);
        max_h = @max(max_h, data[i + 2]);
    }
    try std.testing.expect(max_h - min_h > 60);
    try std.testing.expect(max_nx - min_nx > 60);
}
