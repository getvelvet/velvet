const std = @import("std");
const gl = @import("gl.zig").c;
const core = @import("../core/core.zig");
pub const shaders = @import("shaders.zig");
pub const text = @import("text.zig");
const text_mod = text;
const textures_mod = @import("textures.zig");
const clay = @import("../ui/clay_c.zig").c;
const custom = @import("../ui/custom.zig");
const theme = @import("../ui/theme.zig");

// Linear-light blur at 240x135 (two separable iterations at 1-texel steps: wide, ghost-free bokeh).
pub const BLUR_W: i32 = 240;
pub const BLUR_H: i32 = 135;
const SCISSOR_STACK_MAX: usize = 32;
const TEXT_RING_SLOTS: usize = 3;
const TEXT_VBO_INIT_BYTES: usize = 64 * 1024;

const BlurLocs = struct {
    uRect: gl.GLint = -1,
    uCrossfade: gl.GLint = -1,
    uDirection: gl.GLint = -1,
};
const BackdropLocs = struct {
    uRect: gl.GLint = -1,
    uCrossfade: gl.GLint = -1,
    uAmbientRgb: gl.GLint = -1,
    uMode: gl.GLint = -1,
    uHeroFrac: gl.GLint = -1,
};
const CardLocs = struct {
    uRect: gl.GLint = -1,
    uBoxSize: gl.GLint = -1,
    uGlowMargin: gl.GLint = -1,
    uRadius: gl.GLint = -1,
    uLuminance: gl.GLint = -1,
    uHalo: gl.GLint = -1,
    uBreath: gl.GLint = -1,
    uBottomScrim: gl.GLint = -1,
    uProgress: gl.GLint = -1,
    uHairline: gl.GLint = -1,
    uFocusRgb: gl.GLint = -1,
    uBarInset: gl.GLint = -1,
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
    uTint: gl.GLint = -1,
    uAlpha: gl.GLint = -1,
};
const HoleLocs = struct {
    uRect: gl.GLint = -1,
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
const ScrimLocs = struct {
    uRect: gl.GLint = -1,
    uColorA: gl.GLint = -1,
    uColorB: gl.GLint = -1,
    uHorizontal: gl.GLint = -1,
};
const SdfRectLocs = struct {
    uRect: gl.GLint = -1,
    uBoxSize: gl.GLint = -1,
    uGlowMargin: gl.GLint = -1,
    uColorTop: gl.GLint = -1,
    uColorBottom: gl.GLint = -1,
    uBorderColor: gl.GLint = -1,
    uBorderWidth: gl.GLint = -1,
    uGlowColor: gl.GLint = -1,
    uGlowStrength: gl.GLint = -1,
    uGlowSpread: gl.GLint = -1,
    uRadii: gl.GLint = -1,
    uFillFrac: gl.GLint = -1,
    uFillAccent: gl.GLint = -1,
};
const SdfStyle = struct {
    col_top: [4]f32 = .{ 0, 0, 0, 0 },
    col_bot: [4]f32 = .{ 0, 0, 0, 0 },
    border_col: [4]f32 = .{ 0, 0, 0, 0 },
    border_w: f32 = 0.0,
    glow_col: [3]f32 = .{ 0, 0, 0 },
    glow_str: f32 = 0.0,
    glow_spread: f32 = 0.0,
    radii: clay.Clay_CornerRadius = .{ .topLeft = 0, .topRight = 0, .bottomLeft = 0, .bottomRight = 0 },
    fill_frac: f32 = 0.0,
    fill_accent: [4]f32 = .{ 0, 0, 0, 0 },
};

fn resolveLocs(comptime T: type, prog: gl.GLuint) T {
    var locs: T = .{};
    inline for (@typeInfo(T).@"struct".fields) |f| {
        @field(locs, f.name) = gl.glGetUniformLocation(prog, f.name.ptr);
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

    // Shader programs
    prog_sdf_rect: gl.GLuint = 0,
    prog_blur: gl.GLuint = 0,
    prog_backdrop: gl.GLuint = 0,
    prog_card: gl.GLuint = 0,
    prog_pie: gl.GLuint = 0,
    prog_scrub: gl.GLuint = 0,
    prog_icon: gl.GLuint = 0,
    prog_text: gl.GLuint = 0,
    prog_scrim: gl.GLuint = 0,
    prog_logo: gl.GLuint = 0,
    prog_hole: gl.GLuint = 0,
    prog_glass: gl.GLuint = 0,

    // Cached uniform locations (resolved once at link time)
    loc_sdf_rect: SdfRectLocs = .{},
    loc_blur: BlurLocs = .{},
    loc_backdrop: BackdropLocs = .{},
    loc_card: CardLocs = .{},
    loc_pie: PieLocs = .{},
    loc_scrub: ScrubLocs = .{},
    loc_icon: IconLocs = .{},
    loc_scrim: ScrimLocs = .{},
    loc_logo: LogoLocs = .{},
    loc_hole: HoleLocs = .{},
    loc_glass: GlassLocs = .{},

    // Geometry buffers (triple-buffered append-only ring VBO for text batches to avoid Mali glBufferSubData stalls)
    quad_vao: gl.GLuint = 0,
    quad_vbo: gl.GLuint = 0,
    text_vaos: [TEXT_RING_SLOTS]gl.GLuint = .{0} ** TEXT_RING_SLOTS,
    text_vbos: [TEXT_RING_SLOTS]gl.GLuint = .{0} ** TEXT_RING_SLOTS,
    text_vbo_caps: [TEXT_RING_SLOTS]usize = .{TEXT_VBO_INIT_BYTES} ** TEXT_RING_SLOTS,
    text_ring_idx: usize = 0,
    text_vbo_cursor_verts: usize = 0,
    text_verts: std.ArrayList(text.ColoredVertex),

    bound_program: gl.GLuint = 0,
    bound_vao: gl.GLuint = 0,
    bound_tex: [4]?gl.GLuint = .{null} ** 4,
    active_unit: usize = 0,
    texture_revision: u32 = 0,
    blend_enabled: bool = false,
    scissor_enabled: bool = false,
    scissor_rect: ?[4]i32 = null,
    main_fbo: gl.GLuint = 0,
    draws: usize = 0,
    text_draws: usize = 0,
    animated_halo: bool = false,

    // Dual-pass GPU Gaussian blur ping-pong FBOs + dirty cache
    blur_fbo: [2]gl.GLuint = .{ 0, 0 },
    blur_tex: [2]gl.GLuint = .{ 0, 0 },
    last_blur_prev: textures_mod.TexRef = .{ .tex_id = 0, .revision = 0 },
    last_blur_curr: textures_mod.TexRef = .{ .tex_id = 0, .revision = 0 },
    last_blur_crossfade: f32 = -1.0,
    blur_valid: bool = false,
    last_backdrop_mode: custom.BackdropMode = .hero,

    // Font atlas & RGBA texture cache
    text_atlas: *text_mod.TextAtlas,
    owns_atlas: bool,
    textures: textures_mod.TextureCache,

    // Cached pairing QR code texture (single GL_NEAREST RGBA8 texture)
    qr_tex: gl.GLuint = 0,
    qr_key_buf: [core.qr.MAX_PAYLOAD_BYTES]u8 = undefined,
    qr_key_len: usize = 0,

    pub fn init(allocator: std.mem.Allocator, width: i32, height: i32) !*GlesRenderer {
        return initWithAtlas(allocator, width, height, null);
    }

    pub fn initWithAtlas(allocator: std.mem.Allocator, width: i32, height: i32, retained: ?*text.TextAtlas) !*GlesRenderer {
        const self = try allocator.create(GlesRenderer);
        const atlas = retained orelse text_mod.TextAtlas.init(allocator) catch |err| {
            allocator.destroy(self);
            return err;
        };
        if (retained != null) {
            atlas.inflate_ns = 0;
            atlas.uploadGl();
        }
        std.log.info("Velvet text atlas: inflate {d:.1} ms + GL_R8 upload {d:.1} ms ({d}/{d} rows, {d} KiB baked)", .{
            nsToMs(atlas.inflate_ns),
            nsToMs(atlas.upload_ns),
            atlas.used_rows,
            atlas.height,
            text_mod.embeddedAtlasBlob().len / 1024,
        });

        // From here on `self` owns the atlas, texture cache and every GL object: one cleanup path only
        // (the old per-allocation errdefers ran *in addition to* deinit and double-freed on shader failure).
        self.* = .{
            .allocator = allocator,
            .viewport_w = @max(width, 1),
            .viewport_h = @max(height, 1),
            .text_verts = std.ArrayList(text.ColoredVertex).init(allocator),
            .text_atlas = atlas,
            .owns_atlas = retained == null,
            .textures = textures_mod.TextureCache.init(allocator),
        };
        errdefer {
            if (retained != null and atlas.tex_id != 0) {
                gl.glDeleteTextures(1, &atlas.tex_id);
                atlas.tex_id = 0;
            }
            self.deinitEx(true);
        }

        // Compile & link all 12 GLES 3.0 (#version 300 es) shader programs (using disk binary cache when available)
        const sh_t0 = std.time.nanoTimestamp();
        var pcache = shaders.ProgramCache.init(allocator);
        defer pcache.deinit();
        self.prog_sdf_rect = try pcache.linkQuad(shaders.SDF_RECT_FRAG_SRC);
        self.prog_blur = try pcache.linkQuad(shaders.BLUR_FRAG_SRC);
        self.prog_backdrop = try pcache.linkQuad(shaders.BACKDROP_COMP_FRAG_SRC);
        self.prog_card = try pcache.linkQuad(shaders.MEDIA_CARD_FRAG_SRC);
        self.prog_pie = try pcache.linkQuad(shaders.RADIAL_PIE_FRAG_SRC);
        self.prog_scrub = try pcache.linkQuad(shaders.SCRUB_BAR_FRAG_SRC);
        self.prog_icon = try pcache.linkQuad(shaders.ICON_FRAG_SRC);
        self.prog_text = try pcache.linkText(shaders.TEXT_FRAG_SRC);
        self.prog_scrim = try pcache.linkQuad(shaders.SCRIM_FRAG_SRC);
        self.prog_logo = try pcache.linkQuad(shaders.CLEARLOGO_FRAG_SRC);
        self.prog_hole = try pcache.linkQuad(shaders.VIDEO_HOLE_FRAG_SRC);
        self.prog_glass = try pcache.linkQuad(shaders.GLASS_FRAG_SRC);
        const sh_ns: u64 = @intCast(@max(0, std.time.nanoTimestamp() - sh_t0));
        std.log.info("Velvet shaders: {d}/12 cached, {d} compiled in {d:.1} ms (cache_enabled={})", .{
            pcache.hits,
            pcache.misses,
            nsToMs(sh_ns),
            pcache.enabled,
        });

        self.cacheUniformLocations();

        // Unit quad VAO/VBO
        const quad_verts = [_]f32{
            0, 0, 1, 0, 1, 1,
            0, 0, 1, 1, 0, 1,
        };
        gl.glGenVertexArrays(1, &self.quad_vao);
        gl.glGenBuffers(1, &self.quad_vbo);
        gl.glBindVertexArray(self.quad_vao);
        gl.glBindBuffer(gl.GL_ARRAY_BUFFER, self.quad_vbo);
        gl.glBufferData(gl.GL_ARRAY_BUFFER, @sizeOf(@TypeOf(quad_verts)), &quad_verts, gl.GL_STATIC_DRAW);
        gl.glEnableVertexAttribArray(0);
        gl.glVertexAttribPointer(0, 2, gl.GL_FLOAT, gl.GL_FALSE, 2 * @sizeOf(f32), null);

        // Persistent triple-buffered append-only dynamic text ring buffers (flat RGBA color per glyph vertex).
        gl.glGenVertexArrays(TEXT_RING_SLOTS, &self.text_vaos);
        gl.glGenBuffers(TEXT_RING_SLOTS, &self.text_vbos);
        const stride = @sizeOf(text.ColoredVertex);
        for (0..TEXT_RING_SLOTS) |slot| {
            gl.glBindVertexArray(self.text_vaos[slot]);
            gl.glBindBuffer(gl.GL_ARRAY_BUFFER, self.text_vbos[slot]);
            gl.glBufferData(gl.GL_ARRAY_BUFFER, @intCast(self.text_vbo_caps[slot]), null, gl.GL_STREAM_DRAW);
            gl.glEnableVertexAttribArray(0);
            gl.glVertexAttribPointer(0, 2, gl.GL_FLOAT, gl.GL_FALSE, stride, null);
            gl.glEnableVertexAttribArray(1);
            gl.glVertexAttribPointer(1, 2, gl.GL_FLOAT, gl.GL_FALSE, stride, @ptrFromInt(@offsetOf(text.ColoredVertex, "uv")));
            gl.glEnableVertexAttribArray(2);
            gl.glVertexAttribPointer(2, 4, gl.GL_FLOAT, gl.GL_FALSE, stride, @ptrFromInt(@offsetOf(text.ColoredVertex, "color")));
        }
        gl.glBindVertexArray(0);

        // The shell leaves its render target bound before initializing the engine.
        var saved_fbo: gl.GLint = 0;
        gl.glGetIntegerv(gl.GL_DRAW_FRAMEBUFFER_BINDING, &saved_fbo);
        self.main_fbo = @bitCast(saved_fbo);
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glDisable(gl.GL_DEPTH_TEST);
        gl.glDisable(gl.GL_CULL_FACE);
        gl.glDisable(gl.GL_SCISSOR_TEST);
        gl.glDisable(gl.GL_BLEND);
        gl.glBlendFuncSeparate(gl.GL_SRC_ALPHA, gl.GL_ONE_MINUS_SRC_ALPHA, gl.GL_ONE, gl.GL_ONE_MINUS_SRC_ALPHA);

        // Dual-pass blur ping-pong FBOs (240x135)
        gl.glGenFramebuffers(2, &self.blur_fbo);
        gl.glGenTextures(2, &self.blur_tex);
        for (0..2) |i| {
            gl.glBindTexture(gl.GL_TEXTURE_2D, self.blur_tex[i]);
            gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_RGBA8, BLUR_W, BLUR_H, 0, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, null);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
            gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
            gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, self.blur_fbo[i]);
            gl.glFramebufferTexture2D(gl.GL_FRAMEBUFFER, gl.GL_COLOR_ATTACHMENT0, gl.GL_TEXTURE_2D, self.blur_tex[i], 0);
            if (gl.glCheckFramebufferStatus(gl.GL_FRAMEBUFFER) != gl.GL_FRAMEBUFFER_COMPLETE) {
                gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, @intCast(saved_fbo));
                return error.BlurFramebufferIncomplete;
            }
            // Start from obsidian so the glass drawer never samples garbage before the first backdrop.
            gl.glClearColor(10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 1.0);
            gl.glClear(gl.GL_COLOR_BUFFER_BIT);
        }
        gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, @intCast(saved_fbo));

        return self;
    }

    /// True while this renderer's GL objects still exist in the current context. After Android EGL
    /// context loss (sleep/wake, HDR mode switch) a fresh context is current and our names are gone.
    pub fn glContextValid(self: *const GlesRenderer) bool {
        if (self.prog_text == 0) return false;
        return gl.glIsProgram(self.prog_text) == gl.GL_TRUE;
    }

    pub fn deinit(self: *GlesRenderer) void {
        self.deinitEx(self.glContextValid());
    }

    /// `gl_valid == false` frees CPU memory only: never call glDelete* into a lost/replaced context
    /// (stale names could alias objects that belong to the new context).
    pub fn deinitEx(self: *GlesRenderer, gl_valid: bool) void {
        if (gl_valid) {
            const progs = [_]gl.GLuint{
                self.prog_sdf_rect, self.prog_blur, self.prog_backdrop,
                self.prog_card,     self.prog_pie,  self.prog_scrub,
                self.prog_icon,     self.prog_text, self.prog_scrim,
                self.prog_logo,     self.prog_hole, self.prog_glass,
            };
            for (progs) |p| {
                if (p != 0) gl.glDeleteProgram(p);
            }
            if (self.quad_vao != 0) gl.glDeleteVertexArrays(1, &self.quad_vao);
            if (self.quad_vbo != 0) gl.glDeleteBuffers(1, &self.quad_vbo);
            if (self.text_vaos[0] != 0) gl.glDeleteVertexArrays(TEXT_RING_SLOTS, &self.text_vaos);
            if (self.text_vbos[0] != 0) gl.glDeleteBuffers(TEXT_RING_SLOTS, &self.text_vbos);
            if (self.blur_fbo[0] != 0) gl.glDeleteFramebuffers(2, &self.blur_fbo);
            if (self.blur_tex[0] != 0) gl.glDeleteTextures(2, &self.blur_tex);
            if (self.qr_tex != 0) gl.glDeleteTextures(1, &self.qr_tex);
        }
        self.textures.deinitEx(gl_valid);
        if (self.owns_atlas) self.text_atlas.deinitEx(gl_valid);
        self.text_verts.deinit();
        self.allocator.destroy(self);
    }

    pub fn resize(self: *GlesRenderer, width: i32, height: i32) void {
        self.viewport_w = @max(width, 1);
        self.viewport_h = @max(height, 1);
    }

    pub fn uploadTextureRgba(self: *GlesRenderer, key: []const u8, width: i32, height: i32, rgba: []const u8) !void {
        try self.textures.uploadRgba(key, width, height, rgba);
    }

    fn useProgram(self: *GlesRenderer, program: gl.GLuint) void {
        if (self.bound_program == program) return;
        gl.glUseProgram(program);
        self.bound_program = program;
    }

    fn bindVao(self: *GlesRenderer, vao: gl.GLuint) void {
        if (self.bound_vao == vao) return;
        gl.glBindVertexArray(vao);
        self.bound_vao = vao;
    }

    fn bindTexture(self: *GlesRenderer, unit: usize, tex: gl.GLuint) void {
        // Cache uploads may bind a texture on the active unit or delete a binding.
        if (self.texture_revision != self.textures.revision_counter) {
            self.bound_tex = .{null} ** 4;
            self.texture_revision = self.textures.revision_counter;
        }
        if (self.bound_tex[unit] == tex) return;
        self.activateTexture(unit);
        gl.glBindTexture(gl.GL_TEXTURE_2D, tex);
        self.bound_tex[unit] = tex;
    }

    fn activateTexture(self: *GlesRenderer, unit: usize) void {
        if (self.active_unit == unit) return;
        gl.glActiveTexture(@as(gl.GLenum, gl.GL_TEXTURE0) + @as(gl.GLenum, @intCast(unit)));
        self.active_unit = unit;
    }

    fn setBlend(self: *GlesRenderer, enabled: bool) void {
        if (self.blend_enabled == enabled) return;
        if (enabled) gl.glEnable(gl.GL_BLEND) else gl.glDisable(gl.GL_BLEND);
        self.blend_enabled = enabled;
    }

    fn setScissor(self: *GlesRenderer, enabled: bool) void {
        if (self.scissor_enabled == enabled) return;
        if (enabled) gl.glEnable(gl.GL_SCISSOR_TEST) else gl.glDisable(gl.GL_SCISSOR_TEST);
        self.scissor_enabled = enabled;
    }

    fn drawTriangles(self: *GlesRenderer, count: gl.GLsizei) void {
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, count);
        self.draws += 1;
    }

    pub fn clear(self: *GlesRenderer, transparent_clear: bool) void {
        self.draws = 0;
        self.text_draws = 0;
        self.animated_halo = false;
        gl.glViewport(0, 0, self.viewport_w, self.viewport_h);
        self.setScissor(false);

        if (transparent_clear) {
            gl.glClearColor(0.0, 0.0, 0.0, 0.0);
        } else {
            gl.glClearColor(10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 1.0);
        }
        gl.glClear(gl.GL_COLOR_BUFFER_BIT);
    }

    /// Consumes Clay commands in paint order. Text is flushed before a state or layer boundary.
    pub fn render(self: *GlesRenderer, cmds: clay.Clay_RenderCommandArray, transparent_clear: bool) void {
        self.text_ring_idx = (self.text_ring_idx + 1) % TEXT_RING_SLOTS;
        self.text_vbo_cursor_verts = 0;
        self.textures.nextFrame();
        self.clear(transparent_clear);
        self.setBlend(true);

        const len: usize = if (cmds.length > 0) @intCast(cmds.length) else 0;
        var arr = cmds;
        // Balanced scissor stack: Clay now always pairs START/END; depth beyond the stack is counted
        // (not pushed) so an excess END can never pop a valid parent clip.
        var scissor_stack: [SCISSOR_STACK_MAX][4]f32 = undefined;
        var scissor_depth: usize = 0;
        var scissor_excess: usize = 0;

        for (0..len) |i| {
            const cmd_ptr = clay.Clay_RenderCommandArray_Get(&arr, @intCast(i));
            if (cmd_ptr == null) continue;
            const cmd = cmd_ptr.*;
            const bb = cmd.boundingBox;

            switch (cmd.commandType) {
                clay.CLAY_RENDER_COMMAND_TYPE_RECTANGLE => {
                    const rd = cmd.renderData.rectangle;
                    const col = normColor(rd.backgroundColor);
                    if (col[3] > 0.002) {
                        self.flushText();
                        self.drawSdfRect(bb, .{
                            .col_top = col,
                            .col_bot = col,
                            .radii = rd.cornerRadius,
                        });
                    }
                },
                clay.CLAY_RENDER_COMMAND_TYPE_BORDER => {
                    const bd = cmd.renderData.border;
                    const bw: f32 = @floatFromInt(@max(bd.width.left, @max(bd.width.top, @max(bd.width.right, bd.width.bottom))));
                    if (bw > 0.0 and bd.color.a / 255.0 > 0.001) {
                        self.flushText();
                        self.drawSdfRect(bb, .{
                            .border_col = normColor(bd.color),
                            .border_w = bw,
                            .radii = bd.cornerRadius,
                        });
                    }
                },
                clay.CLAY_RENDER_COMMAND_TYPE_TEXT => {
                    const td = cmd.renderData.text;
                    const slen: usize = if (td.stringContents.length > 0) @intCast(td.stringContents.length) else 0;
                    if (slen > 0 and td.stringContents.chars != null) {
                        const bytes = td.stringContents.chars[0..slen];
                        self.drawText(
                            bytes,
                            bb.x,
                            bb.y,
                            bb.height,
                            td.fontId,
                            td.fontSize,
                            td.letterSpacing,
                            normColor(td.textColor),
                        );
                    }
                },
                clay.CLAY_RENDER_COMMAND_TYPE_SCISSOR_START => {
                    self.flushText();
                    // Nested clip regions intersect with the enclosing one (e.g. expanding episode rows
                    // inside the scrolling episode list) and restore it on SCISSOR_END.
                    var r = [4]f32{ bb.x, bb.y, bb.x + bb.width, bb.y + bb.height };
                    if (scissor_depth > 0) {
                        const top = scissor_stack[scissor_depth - 1];
                        r = .{ @max(r[0], top[0]), @max(r[1], top[1]), @min(r[2], top[2]), @min(r[3], top[3]) };
                    }
                    if (scissor_depth < scissor_stack.len) {
                        scissor_stack[scissor_depth] = r;
                        scissor_depth += 1;
                    } else {
                        scissor_excess += 1;
                    }
                    self.applyScissor(r);
                },
                clay.CLAY_RENDER_COMMAND_TYPE_SCISSOR_END => {
                    self.flushText();
                    if (scissor_excess > 0) {
                        scissor_excess -= 1;
                        if (scissor_depth > 0) self.applyScissor(scissor_stack[scissor_depth - 1]);
                        continue;
                    }
                    if (scissor_depth > 0) scissor_depth -= 1;
                    if (scissor_depth > 0) {
                        self.applyScissor(scissor_stack[scissor_depth - 1]);
                    } else {
                        self.setScissor(false);
                    }
                },
                clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM => {
                    const cd = cmd.renderData.custom;
                    if (cd.customData) |raw_ptr| {
                        self.flushText();
                        const elem: *const custom.CustomElement = @ptrCast(@alignCast(raw_ptr));
                        self.drawCustom(bb, elem);
                    }
                },
                else => {},
            }
        }
        self.flushText();
        self.setScissor(false);
    }

    fn applyScissor(self: *GlesRenderer, r: [4]f32) void {
        const vw: f32 = @floatFromInt(self.viewport_w);
        const vh: f32 = @floatFromInt(self.viewport_h);
        const sx = vw / theme.VIRTUAL_WIDTH;
        const sy = vh / theme.VIRTUAL_HEIGHT;
        // Convert and clamp BOTH endpoints (clamping only the origin used to grow partly-offscreen clips).
        const x0 = std.math.clamp(@floor(r[0] * sx), 0.0, vw);
        const x1 = std.math.clamp(@ceil(r[2] * sx), 0.0, vw);
        const top = std.math.clamp(@floor(r[1] * sy), 0.0, vh);
        const bottom = std.math.clamp(@ceil(r[3] * sy), 0.0, vh);
        const gx: i32 = @intFromFloat(x0);
        const gw: i32 = @intFromFloat(@max(x1 - x0, 0.0));
        const gh: i32 = @intFromFloat(@max(bottom - top, 0.0));
        const gy: i32 = @intFromFloat(vh - bottom);
        self.setScissor(true);
        const rect = [4]i32{ gx, gy, gw, gh };
        if (self.scissor_rect == null or !std.mem.eql(i32, &self.scissor_rect.?, &rect)) {
            gl.glScissor(gx, gy, gw, gh);
            self.scissor_rect = rect;
        }
    }

    fn drawCustom(self: *GlesRenderer, bb: clay.Clay_BoundingBox, elem: *const custom.CustomElement) void {
        switch (elem.kind) {
            .ambient_backdrop => self.drawAmbientBackdrop(bb, &elem.payload.ambient_backdrop),
            .media_card => self.drawMediaCard(bb, &elem.payload.media_card),
            .radial_progress => self.drawRadialPie(bb, &elem.payload.radial_progress),
            .focus_pill => {
                const p = &elem.payload.focus_pill;
                self.drawSdfRect(bb, .{
                    .col_top = p.fill_top,
                    .col_bot = p.fill_bottom,
                    .border_col = p.border_color,
                    .border_w = p.border_width,
                    .glow_col = p.glow_color,
                    .glow_str = p.glow_strength,
                    .glow_spread = p.glow_spread,
                    .radii = .{ .topLeft = p.corner_radius, .topRight = p.corner_radius, .bottomLeft = p.corner_radius, .bottomRight = p.corner_radius },
                    .fill_frac = p.fill_fraction,
                    .fill_accent = p.fill_accent,
                });
            },
            .scrub_bar => self.drawScrubBar(bb, &elem.payload.scrub_bar),
            .nav_icon => self.drawNavIcon(bb, &elem.payload.nav_icon),
            .scrim_gradient => self.drawScrimGradient(bb, &elem.payload.scrim_gradient),
            .clearlogo_image => self.drawClearlogo(bb, &elem.payload.clearlogo_image),
            .video_hole => self.drawVideoHole(bb, &elem.payload.video_hole),
            .glass_panel => self.drawGlassPanel(bb, &elem.payload.glass_panel),
            .qr_code => self.drawQrCode(bb, &elem.payload.qr_code),
            .caption_sample => self.drawCaptionSample(bb, &elem.payload.caption_sample),
        }
    }

    fn drawAmbientBackdrop(self: *GlesRenderer, bb: clay.Clay_BoundingBox, bg: *const custom.AmbientBackdrop) void {
        self.last_backdrop_mode = bg.mode;
        if (bg.mode == .monolith) {
            self.setBlend(false);
            defer self.setBlend(true);
            self.useProgram(self.prog_backdrop);
            self.bindVao(self.quad_vao);
            setLoc4f(self.loc_backdrop.uRect, bb.x, bb.y, bb.width, bb.height);
            setLoc1f(self.loc_backdrop.uCrossfade, 1.0);
            setLoc3f(self.loc_backdrop.uAmbientRgb, 0.0, 0.0, 0.0);
            setLoc1f(self.loc_backdrop.uMode, @floatFromInt(@intFromEnum(bg.mode)));
            setLoc1f(self.loc_backdrop.uHeroFrac, 0.0);
            self.drawTriangles(6);
            return;
        }

        const curr = self.textures.getOrGenerateRef(bg.curr_key, bg.curr_seed, true, bg.focus_rgb, bg.ambient_rgb);
        const prev = if (bg.prev_key.len > 0 or bg.prev_seed != 0)
            self.textures.getOrGenerateRef(bg.prev_key, bg.prev_seed, true, bg.focus_rgb, bg.ambient_rgb)
        else
            curr;
        const curr_tex = curr.tex_id;
        const prev_tex = prev.tex_id;

        // Keyed on content revision as well as texture id: real art that lands in a placeholder's
        // texture (same id) must regenerate the blur.
        const blur_dirty = !self.blur_valid or
            prev.tex_id != self.last_blur_prev.tex_id or prev.revision != self.last_blur_prev.revision or
            curr.tex_id != self.last_blur_curr.tex_id or curr.revision != self.last_blur_curr.revision or
            (@abs(bg.crossfade - self.last_blur_crossfade) > 0.004);

        if (blur_dirty) {
            self.last_blur_prev = prev;
            self.last_blur_curr = curr;
            self.last_blur_crossfade = bg.crossfade;
            self.blur_valid = true;

            const scissor_was_on = self.scissor_enabled;
            self.setScissor(false);
            self.setBlend(false);

            self.useProgram(self.prog_blur);
            self.bindVao(self.quad_vao);
            gl.glViewport(0, 0, BLUR_W, BLUR_H);

            // Pass 0: crossfade prev -> curr into blur_fbo[0]
            bindBlurTarget(self.blur_fbo[0]);
            self.bindTexture(0, prev_tex);
            self.bindTexture(1, curr_tex);
            setLoc1f(self.loc_blur.uCrossfade, bg.crossfade);
            setLoc2f(self.loc_blur.uDirection, 0, 0);
            self.drawTriangles(6);
            setLoc1f(self.loc_blur.uCrossfade, -1.0);

            // Two separable iterations (H, V, H, V) at 1-texel steps, ping-ponging 0 -> 1 -> 0.
            const sx = 1.0 / @as(f32, @floatFromInt(BLUR_W));
            const sy = 1.0 / @as(f32, @floatFromInt(BLUR_H));
            const dirs = [_][2]f32{ .{ sx, 0 }, .{ 0, sy }, .{ sx, 0 }, .{ 0, sy } };
            for (dirs, 0..) |d, pass| {
                const src = pass % 2; // 0,1,0,1
                const dst = 1 - src;
                bindBlurTarget(self.blur_fbo[dst]);
                self.bindTexture(0, self.blur_tex[src]);
                setLoc2f(self.loc_blur.uDirection, d[0], d[1]);
                self.drawTriangles(6);
            }

            // Restore main framebuffer, viewport, blending & scissor
            gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, self.main_fbo);
            gl.glViewport(0, 0, self.viewport_w, self.viewport_h);
            self.setBlend(true);
            self.setScissor(scissor_was_on);
        }

        self.setBlend(false);
        defer self.setBlend(true);

        // Composite onto main 1920x1080 canvas with cinema vignette scrim
        self.useProgram(self.prog_backdrop);
        self.bindVao(self.quad_vao);
        setLoc4f(self.loc_backdrop.uRect, bb.x, bb.y, bb.width, bb.height);
        self.bindTexture(0, self.blur_tex[0]);
        self.bindTexture(1, prev_tex);
        self.bindTexture(2, curr_tex);
        setLoc1f(self.loc_backdrop.uCrossfade, bg.crossfade);
        setLoc3f(self.loc_backdrop.uAmbientRgb, bg.ambient_rgb.r, bg.ambient_rgb.g, bg.ambient_rgb.b);
        setLoc1f(self.loc_backdrop.uMode, @floatFromInt(@intFromEnum(bg.mode)));
        setLoc1f(self.loc_backdrop.uHeroFrac, bg.hero_height / theme.VIRTUAL_HEIGHT);
        self.drawTriangles(6);
    }

    fn drawMediaCard(self: *GlesRenderer, bb: clay.Clay_BoundingBox, card: *const custom.MediaCard) void {
        // Spring scale anchored to the wall's edges: the first column grows rightward from its left edge,
        // the last column leftward from its right edge, so focus never breaks the 88px margin.
        const sw = bb.width * card.scale;
        const sh = bb.height * card.scale;
        const ax: f32 = switch (card.anchor) {
            .left => 0.0,
            .right => 1.0,
            .center => 0.5,
        };
        const sx = bb.x - (sw - bb.width) * ax;
        const sy = bb.y - (sh - bb.height) * 0.5;
        const glow_margin: f32 = if (card.halo > 0.01) 28.0 else 2.0;
        if (self.scissor_enabled) {
            const rect = self.scissor_rect.?;
            const sx_px = @as(f32, @floatFromInt(self.viewport_w)) / theme.VIRTUAL_WIDTH;
            const sy_px = @as(f32, @floatFromInt(self.viewport_h)) / theme.VIRTUAL_HEIGHT;
            const left: f32 = @floatFromInt(rect[0]);
            const right: f32 = @floatFromInt(rect[0] + rect[2]);
            const top: f32 = @floatFromInt(self.viewport_h - rect[1] - rect[3]);
            const bottom: f32 = @floatFromInt(self.viewport_h - rect[1]);
            if ((sx + sw + glow_margin) * sx_px <= left or (sx - glow_margin) * sx_px >= right or
                (sy + sh + glow_margin) * sy_px <= top or (sy - glow_margin) * sy_px >= bottom or
                rect[2] == 0 or rect[3] == 0) return;
        }
        if (!card.reduced_motion and card.halo > 0.01) self.animated_halo = true;
        const tex = self.textures.getOrGenerateRef(card.art_key, card.seed, card.is_landscape, card.focus_rgb, card.ambient_rgb);
        const show_title = !tex.is_uploaded and card.fallback_title_size > 0 and card.fallback_title.len > 0;

        const breath: f32 = if (card.reduced_motion) 1.0 else 0.94 + 0.06 * @sin(card.elapsed_secs * 2.0);
        const scrim: f32 = if (show_title and !card.slate) @max(card.bottom_scrim, 0.62) else card.bottom_scrim;

        self.useProgram(self.prog_card);
        self.bindVao(self.quad_vao);
        self.bindTexture(0, tex.tex_id);
        setLoc4f(self.loc_card.uRect, sx - glow_margin, sy - glow_margin, sw + glow_margin * 2.0, sh + glow_margin * 2.0);
        setLoc2f(self.loc_card.uBoxSize, sw, sh);
        setLoc1f(self.loc_card.uGlowMargin, glow_margin);
        setLoc1f(self.loc_card.uRadius, card.corner_radius);
        setLoc1f(self.loc_card.uLuminance, card.luminance);
        setLoc1f(self.loc_card.uHalo, card.halo);
        setLoc1f(self.loc_card.uBreath, breath);
        setLoc1f(self.loc_card.uBottomScrim, scrim);
        setLoc1f(self.loc_card.uProgress, card.progress);
        setLoc1f(self.loc_card.uHairline, if (card.hairline) 1.0 else 0.0);
        setLoc3f(self.loc_card.uFocusRgb, card.focus_rgb.r, card.focus_rgb.g, card.focus_rgb.b);
        setLoc1f(self.loc_card.uBarInset, card.bar_inset);
        setLoc1f(self.loc_card.uAlpha, card.alpha);
        self.drawTriangles(6);

        // Placeholder-only serif title (real posters carry their own title art — zero redundant text bars).
        // When `card.slate` is set (Day-0 episode with `still_path == null`), center a quiet editorial numeral.
        if (show_title) {
            const pad: f32 = 18.0 * card.scale;
            const fsize: u16 = @intFromFloat(@max(12.0, @as(f32, @floatFromInt(card.fallback_title_size)) * card.scale));
            if (card.slate) {
                const m = self.text_atlas.measureText(card.fallback_title, text_mod.FONT_ID_SERIF, fsize, 0);
                const line_h = @as(f32, @floatFromInt(fsize)) * 1.1;
                const tx = sx + @max(0.0, (sw - m.width) * 0.5);
                const ty = sy + @max(0.0, (sh - line_h) * 0.5);
                const alpha = std.math.clamp(0.42 + 0.43 * card.luminance, 0.0, 0.85) * card.alpha;
                self.drawText(
                    card.fallback_title,
                    tx,
                    ty,
                    line_h,
                    text_mod.FONT_ID_SERIF,
                    fsize,
                    0,
                    .{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, alpha },
                );
            } else {
                const alpha = std.math.clamp(0.55 + 0.45 * card.luminance, 0.0, 1.0);
                self.drawWrappedSerif(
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
            // Textless key art: the title sits low on the card over its obsidian bottom scrim
            // (shader-rounded with the card), Newsreader in Warm Ivory, at most two lines, never
            // under the 20px TV floor, and scaled with the focus spring like the art itself.
            // In-progress cards lift the text above the champagne progress pill.
            const box = custom.posterCaptionBox(sx, sy, sw, sh, card.scale, card.progress >= 0.0);
            const base: f32 = @floatFromInt(@max(20, card.fallback_title_size -| 4));
            const fsize: u16 = @intFromFloat(@max(20.0, base * card.scale));
            const alpha = std.math.clamp(0.62 + 0.38 * card.luminance, 0.0, 1.0) * card.alpha;
            self.drawWrappedSerif(
                card.fallback_title,
                box.x,
                box.y,
                box.w,
                box.h,
                fsize,
                2,
                true,
                .{ 242.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0, alpha },
                20,
            );
        }
    }

    /// Real Clearlogo: aspect-preserving, left-aligned fit inside `bb`; serif title fallback until it streams in.
    fn drawClearlogo(self: *GlesRenderer, bb: clay.Clay_BoundingBox, cl: *const custom.ClearlogoImage) void {
        if (self.textures.lookupUploaded(cl.key)) |entry| {
            const tw: f32 = @floatFromInt(@max(entry.width, 1));
            const th: f32 = @floatFromInt(@max(entry.height, 1));
            const k = @min(bb.width / tw, bb.height / th);
            const dw = tw * k;
            const dh = th * k;
            const dy = if (cl.align_bottom) bb.y + bb.height - dh else bb.y + (bb.height - dh) * 0.5;
            self.useProgram(self.prog_logo);
            self.bindVao(self.quad_vao);
            self.bindTexture(0, entry.tex_id);
            setLoc4f(self.loc_logo.uRect, @floor(bb.x), @floor(dy), dw, dh);
            setLoc1f(self.loc_logo.uTint, if (cl.tint) 1.0 else 0.0);
            setLoc1f(self.loc_logo.uAlpha, cl.color[3]);
            setLoc1f(self.loc_logo.uInvert, if (entry.invert_luma) 1.0 else 0.0);
            setLoc2f(self.loc_logo.uLumaRange, entry.luma_lo, entry.luma_hi);
            self.drawTriangles(6);
            return;
        }
        self.drawWrappedSerif(cl.fallback_title, bb.x, bb.y, bb.width, bb.height, cl.font_size, cl.max_lines, cl.align_bottom, cl.color, 12);
    }

    /// Smoked-espresso glass: the cached backdrop blur behind the panel, tinted toward espresso.
    fn drawGlassPanel(self: *GlesRenderer, bb: clay.Clay_BoundingBox, gp: *const custom.GlassPanel) void {
        self.useProgram(self.prog_glass);
        self.bindVao(self.quad_vao);
        self.bindTexture(0, self.blur_tex[0]);
        setLoc4f(self.loc_glass.uRect, bb.x, bb.y, bb.width, bb.height);
        const use_blur = self.blur_valid and self.last_backdrop_mode != .monolith;
        setLoc4f(self.loc_glass.uTint, gp.tint[0], gp.tint[1], gp.tint[2], if (use_blur) gp.tint[3] else 1.0);
        setLoc1f(self.loc_glass.uAlpha, gp.alpha);
        self.drawTriangles(6);
    }

    /// Writes alpha=0 into the rect (blending off) so the native Media3 SurfaceView shows through.
    fn drawVideoHole(self: *GlesRenderer, bb: clay.Clay_BoundingBox, vh: *const custom.VideoHole) void {
        if (!vh.active) return;
        self.setBlend(false);
        self.useProgram(self.prog_hole);
        self.bindVao(self.quad_vao);
        setLoc4f(self.loc_hole.uRect, bb.x, bb.y, bb.width, bb.height);
        self.drawTriangles(6);
        self.setBlend(true);
    }

    fn drawQrCode(self: *GlesRenderer, bb: clay.Clay_BoundingBox, qr_elem: *const custom.QrCode) void {
        if (qr_elem.data.len == 0 or qr_elem.alpha <= 0.01) return;
        const cached = self.qr_tex != 0 and
            qr_elem.data.len == self.qr_key_len and
            std.mem.eql(u8, self.qr_key_buf[0..self.qr_key_len], qr_elem.data);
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
            self.activateTexture(0);
            self.bindTexture(0, self.qr_tex);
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

        self.useProgram(self.prog_logo);
        self.bindVao(self.quad_vao);
        self.bindTexture(0, self.qr_tex);
        setLoc4f(self.loc_logo.uRect, @floor(bb.x), @floor(bb.y), @floor(bb.width), @floor(bb.height));
        setLoc1f(self.loc_logo.uTint, 0.0);
        setLoc1f(self.loc_logo.uAlpha, qr_elem.alpha);
        setLoc1f(self.loc_logo.uInvert, 0.0);
        setLoc2f(self.loc_logo.uLumaRange, 0.0, 1.0);
        self.drawTriangles(6);
    }

    const MAX_WRAP_LINES: usize = 4;

    const WrapResult = struct { count: usize, overflow: bool, widest: f32 };

    fn wrapWords(self: *GlesRenderer, str: []const u8, font_id: u16, size: u16, max_w: f32, out: [][]const u8) WrapResult {
        var n: usize = 0;
        var overflow = false;
        var widest: f32 = 0.0;
        var line_begin: usize = 0;
        var line_end: usize = 0;
        var it: usize = 0;
        while (it < str.len) {
            while (it < str.len and str[it] == ' ') it += 1;
            if (it >= str.len) break;
            const ws = it;
            while (it < str.len and str[it] != ' ') it += 1;
            const we = it;
            if (line_end == line_begin) {
                line_begin = ws;
                line_end = we;
                continue;
            }
            const cand_w = self.text_atlas.measureText(str[line_begin..we], font_id, size, 0).width;
            if (cand_w <= max_w) {
                line_end = we;
            } else {
                if (n >= out.len) {
                    overflow = true;
                    break;
                }
                out[n] = str[line_begin..line_end];
                widest = @max(widest, self.text_atlas.measureText(out[n], font_id, size, 0).width);
                n += 1;
                line_begin = ws;
                line_end = we;
            }
        }
        if (!overflow and line_end > line_begin) {
            if (n >= out.len) {
                overflow = true;
            } else {
                out[n] = str[line_begin..line_end];
                widest = @max(widest, self.text_atlas.measureText(out[n], font_id, size, 0).width);
                n += 1;
            }
        }
        return .{ .count = n, .overflow = overflow, .widest = widest };
    }

    /// Newsreader serif block: shrinks to fit `max_lines` within `max_w`, then bottom/top aligns inside the box.
    fn drawWrappedSerif(
        self: *GlesRenderer,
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
        var res: WrapResult = .{ .count = 0, .overflow = true, .widest = 0 };
        const floor: f32 = @floatFromInt(@max(min_size, 1));
        for (factors) |f| {
            size = @intFromFloat(@max(floor, @as(f32, @floatFromInt(font_size)) * f));
            res = self.wrapWords(str, text_mod.FONT_ID_SERIF, size, max_w, lines_buf[0..max_lines]);
            const line_h_try = @as(f32, @floatFromInt(size)) * 1.1;
            if (!res.overflow and res.widest <= max_w + 0.5 and line_h_try * @as(f32, @floatFromInt(res.count)) <= max_h + 1.0) break;
        }
        if (res.count == 0) return;
        const line_h = @as(f32, @floatFromInt(size)) * 1.1;
        const total_h = line_h * @as(f32, @floatFromInt(res.count));
        var ty = if (align_bottom) y + max_h - total_h else y;
        for (lines_buf[0..res.count], 0..) |line, li| {
            var draw_line = line;
            var ell_buf: [192]u8 = undefined;
            if (res.overflow and li + 1 == res.count) {
                // Truncate the last visible line with an ellipsis
                var end = @min(line.len, 180);
                while (end > 0) {
                    while (end > 0 and end < line.len and (line[end] & 0xC0) == 0x80) end -= 1;
                    const cand = std.fmt.bufPrint(&ell_buf, "{s}\u{2026}", .{std.mem.trimRight(u8, line[0..end], " ")}) catch break;
                    if (self.text_atlas.measureText(cand, text_mod.FONT_ID_SERIF, size, 0).width <= max_w) {
                        draw_line = cand;
                        break;
                    }
                    end -= 1;
                }
            }
            self.drawText(draw_line, x, ty, line_h, text_mod.FONT_ID_SERIF, size, 0, color);
            ty += line_h;
        }
    }

    fn drawRadialPie(self: *GlesRenderer, bb: clay.Clay_BoundingBox, pie: *const custom.RadialProgress) void {
        self.useProgram(self.prog_pie);
        self.bindVao(self.quad_vao);
        setLoc4f(self.loc_pie.uRect, bb.x, bb.y, bb.width, bb.height);
        setLoc1f(self.loc_pie.uFraction, pie.fraction);
        setLoc1f(self.loc_pie.uWatched, if (pie.watched) 1.0 else 0.0);
        setLoc3f(self.loc_pie.uAccentRgb, pie.accent_rgb.r, pie.accent_rgb.g, pie.accent_rgb.b);
        setLoc1f(self.loc_pie.uAlpha, pie.alpha);
        self.drawTriangles(6);
    }

    fn drawScrubBar(self: *GlesRenderer, bb: clay.Clay_BoundingBox, sb: *const custom.ScrubBar) void {
        self.useProgram(self.prog_scrub);
        self.bindVao(self.quad_vao);
        setLoc4f(self.loc_scrub.uRect, bb.x, bb.y, bb.width, bb.height);
        setLoc2f(self.loc_scrub.uSize, bb.width, bb.height);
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
        self.drawTriangles(6);
    }

    fn drawNavIcon(self: *GlesRenderer, bb: clay.Clay_BoundingBox, ni: *const custom.NavIcon) void {
        self.useProgram(self.prog_icon);
        self.bindVao(self.quad_vao);
        setLoc4f(self.loc_icon.uRect, bb.x, bb.y, bb.width, bb.height);
        setLoc1i(self.loc_icon.uIcon, @intFromEnum(ni.icon));
        setLoc4f(self.loc_icon.uColor, ni.color[0], ni.color[1], ni.color[2], ni.color[3]);
        self.drawTriangles(6);
    }

    fn drawScrimGradient(self: *GlesRenderer, bb: clay.Clay_BoundingBox, sg: *const custom.ScrimGradient) void {
        self.useProgram(self.prog_scrim);
        self.bindVao(self.quad_vao);
        setLoc4f(self.loc_scrim.uRect, bb.x, bb.y, bb.width, bb.height);
        setLoc4f(self.loc_scrim.uColorA, sg.color_top[0], sg.color_top[1], sg.color_top[2], sg.color_top[3]);
        setLoc4f(self.loc_scrim.uColorB, sg.color_bottom[0], sg.color_bottom[1], sg.color_bottom[2], sg.color_bottom[3]);
        setLoc1f(self.loc_scrim.uHorizontal, if (sg.horizontal) 1.0 else 0.0);
        self.drawTriangles(6);
    }

    fn drawSdfRect(self: *GlesRenderer, bb: clay.Clay_BoundingBox, s: SdfStyle) void {
        const margin: f32 = if (s.glow_str > 0.001) @max(s.glow_spread, 4.0) else 1.5;

        self.useProgram(self.prog_sdf_rect);
        self.bindVao(self.quad_vao);
        setLoc4f(self.loc_sdf_rect.uRect, bb.x - margin, bb.y - margin, bb.width + margin * 2.0, bb.height + margin * 2.0);
        setLoc2f(self.loc_sdf_rect.uBoxSize, bb.width, bb.height);
        setLoc1f(self.loc_sdf_rect.uGlowMargin, margin);
        setLoc4f(self.loc_sdf_rect.uColorTop, s.col_top[0], s.col_top[1], s.col_top[2], s.col_top[3]);
        setLoc4f(self.loc_sdf_rect.uColorBottom, s.col_bot[0], s.col_bot[1], s.col_bot[2], s.col_bot[3]);
        setLoc4f(self.loc_sdf_rect.uBorderColor, s.border_col[0], s.border_col[1], s.border_col[2], s.border_col[3]);
        setLoc1f(self.loc_sdf_rect.uBorderWidth, s.border_w);
        setLoc3f(self.loc_sdf_rect.uGlowColor, s.glow_col[0], s.glow_col[1], s.glow_col[2]);
        setLoc1f(self.loc_sdf_rect.uGlowStrength, s.glow_str);
        setLoc1f(self.loc_sdf_rect.uGlowSpread, s.glow_spread);
        setLoc4f(self.loc_sdf_rect.uRadii, s.radii.topLeft, s.radii.topRight, s.radii.bottomRight, s.radii.bottomLeft);
        setLoc1f(self.loc_sdf_rect.uFillFrac, s.fill_frac);
        setLoc4f(self.loc_sdf_rect.uFillAccent, s.fill_accent[0], s.fill_accent[1], s.fill_accent[2], s.fill_accent[3]);
        self.drawTriangles(6);
    }

    fn drawCaptionSampleRuns(
        self: *GlesRenderer,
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
            self.drawText(s.speaker, tx + dx, ty + dy, box_h, text_mod.FONT_ID_BOLD, speaker_size, 0, spk_col);
        }
        const ink_col = override_col orelse .{ s.ink_color[0], s.ink_color[1], s.ink_color[2], s.ink_color[3] * s.alpha };
        self.drawText(s.text, tx + speaker_w + speaker_gap + dx, ty + dy, box_h, body_font, body_size, 0, ink_col);
    }

    fn drawCaptionSample(self: *GlesRenderer, bb: clay.Clay_BoundingBox, s: *const custom.CaptionSample) void {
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

        const tile_rad = clay.Clay_CornerRadius{ .topLeft = 10, .topRight = 10, .bottomRight = 10, .bottomLeft = 10 };

        if (s.draw_tile) {
            // Warm lit filmic tile: shadowed umber top for legible micro-caps header -> bright sunlit
            // sandstone lower half so Minimal (untouched bright ground + dark hairline edge) and
            // Cinema (shaded lower scrim + soft halo) separate unmistakably at 10 feet.
            self.drawSdfRect(bb, .{
                .col_top = .{ 88.0 / 255.0, 72.0 / 255.0, 56.0 / 255.0, a },
                .col_bot = .{ 186.0 / 255.0, 165.0 / 255.0, 134.0 / 255.0, a },
                .radii = tile_rad,
            });

            // Style-specific atmospheric bottom scrim (zero for Minimal).
            const scrim_peak: f32 = switch (s.style) {
                .minimal => 0.0,
                .cinema => 0.66,
                .glass, .high_contrast => 0.28,
            };
            if (scrim_peak > 0.001) {
                const start_frac: f32 = if (s.style == .cinema) 0.24 else 0.40;
                const sy = bb.y + bb.height * start_frac;
                const scrim_bb = clay.Clay_BoundingBox{
                    .x = bb.x,
                    .y = sy,
                    .width = bb.width,
                    .height = bb.y + bb.height - sy,
                };
                self.drawSdfRect(scrim_bb, .{
                    .col_top = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.0 },
                    .col_bot = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, scrim_peak * a },
                    .radii = .{ .topLeft = 0, .topRight = 0, .bottomRight = 10, .bottomLeft = 10 },
                });
            }
        }

        const header_h: f32 = if (s.draw_tile and s.tile_label.len > 0) 24.0 else 0.0;
        const text_box_h: f32 = if (s.draw_tile) @floatFromInt(body_size + 6) else bb.height;
        const tx: f32 = bb.x + (bb.width - total_w) * 0.5;
        const ty: f32 = if (s.draw_tile)
            bb.y + header_h + (bb.height - header_h - text_box_h) * 0.46
        else
            bb.y;

        // Tight rounded plates for Glass & High Contrast (matching Android VelvetSubtitleView).
        if (s.style == .glass or s.style == .high_contrast) {
            const pad_x: f32 = 12.0;
            const pad_y: f32 = if (s.draw_tile) 3.0 else 4.0;
            const p_rad: f32 = 8.0;
            const plate_bb = clay.Clay_BoundingBox{
                .x = tx - pad_x,
                .y = ty - pad_y,
                .width = total_w + pad_x * 2.0,
                .height = text_box_h + pad_y * 2.0,
            };
            const plate_radii = clay.Clay_CornerRadius{ .topLeft = p_rad, .topRight = p_rad, .bottomRight = p_rad, .bottomLeft = p_rad };
            if (is_hc) {
                self.drawSdfRect(plate_bb, .{
                    .col_top = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.88 * a },
                    .col_bot = .{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.88 * a },
                    .border_col = .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.34 * a },
                    .border_w = 1.5,
                    .glow_col = .{ 0.0, 0.0, 0.0 },
                    .glow_str = 0.34 * a,
                    .glow_spread = 10.0,
                    .radii = plate_radii,
                });
            } else {
                const op = s.opacity.alphaScale();
                const top_a = std.math.clamp(0.56 * op, 0.38, 0.84) * a;
                const bot_a = std.math.clamp(0.70 * op, 0.48, 0.92) * a;
                const col_top: [4]f32 = if (s.draw_tile)
                    .{ 28.0 / 255.0, 23.0 / 255.0, 19.0 / 255.0, top_a }
                else
                    .{ 20.0 / 255.0, 17.0 / 255.0, 15.0 / 255.0, top_a };
                const col_bot: [4]f32 = if (s.draw_tile)
                    .{ 16.0 / 255.0, 13.0 / 255.0, 11.0 / 255.0, bot_a }
                else
                    .{ 20.0 / 255.0, 17.0 / 255.0, 15.0 / 255.0, bot_a };
                self.drawSdfRect(plate_bb, .{
                    .col_top = col_top,
                    .col_bot = col_bot,
                    .border_col = .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.24 * a },
                    .border_w = 1.0,
                    .glow_col = .{ 0.0, 0.0, 0.0 },
                    .glow_str = 0.32 * a,
                    .glow_spread = 10.0,
                    .radii = plate_radii,
                });
            }
        }

        // Authentic text-effect passes (all batched into a single GPU text draw call).
        switch (s.style) {
            .minimal => {
                // 1. Soft directional ambient shadow down-left
                self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, -3.0, 3.0, .{ 0.0, 0.0, 0.0, 0.30 * a });
                // 2. Directional down-left drop shadow
                self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, -2.0, 2.0, .{ 0.0, 0.0, 0.0, 0.68 * a });
                self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, -1.0, 2.0, .{ 0.0, 0.0, 0.0, 0.52 * a });
                // 3. Subtle dark obsidian hairline contour (cardinals stronger than diagonals for round joins)
                const contour_card = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.78 * a };
                const contour_diag = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 0.52 * a };
                const card_ring = [_][2]f32{ .{ -1.0, 0.0 }, .{ 1.0, 0.0 }, .{ 0.0, -1.0 }, .{ 0.0, 1.0 } };
                const diag_ring = [_][2]f32{ .{ -1.0, -1.0 }, .{ 1.0, -1.0 }, .{ -1.0, 1.0 }, .{ 1.0, 1.0 } };
                for (card_ring) |o| {
                    self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], contour_card);
                }
                for (diag_ring) |o| {
                    self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], contour_diag);
                }
            },
            .cinema => {
                // No contour: wide centered soft diffuse halo + subtle grounding shadow.
                const outer = [4]f32{ 0.0, 0.0, 0.0, 0.08 * a };
                const outer_ring = [_][2]f32{
                    .{ -5.0, 0.0 }, .{ 5.0, 0.0 }, .{ 0.0, -5.0 }, .{ 0.0, 5.0 },
                    .{ -4.0, -3.0 }, .{ 4.0, -3.0 }, .{ -4.0, 3.0 }, .{ 4.0, 3.0 },
                    .{ -3.0, -4.0 }, .{ 3.0, -4.0 }, .{ -3.0, 4.0 }, .{ 3.0, 4.0 },
                };
                for (outer_ring) |o| {
                    self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], outer);
                }
                const mid = [4]f32{ 0.0, 0.0, 0.0, 0.14 * a };
                const mid_ring = [_][2]f32{
                    .{ -3.0, 0.0 }, .{ 3.0, 0.0 }, .{ 0.0, -3.0 }, .{ 0.0, 3.0 },
                    .{ -2.0, -2.0 }, .{ 2.0, -2.0 }, .{ -2.0, 2.0 }, .{ 2.0, 2.0 },
                };
                for (mid_ring) |o| {
                    self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, o[0], o[1], mid);
                }
                self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, 0.0, 1.0, .{ 0.0, 0.0, 0.0, 0.44 * a });
            },
            .glass => {
                self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, 0.0, 1.0, .{ 0.0, 0.0, 0.0, 0.46 * a });
            },
            .high_contrast => {},
        }
        // Crisp foreground ink pass on top.
        self.drawCaptionSampleRuns(s, tx, ty, text_box_h, speaker_w, speaker_gap, body_font, body_size, speaker_size, 0.0, 0.0, null);

        // Tile header micro-caps label + optional right note.
        if (s.draw_tile) {
            if (s.tile_label.len > 0) {
                const label_font = theme.tracked(theme.FONT_BOLD, 16, 0.11);
                const label_col: [4]f32 = if (s.selected)
                    .{ theme.N_ACCENT[0], theme.N_ACCENT[1], theme.N_ACCENT[2], a }
                else
                    .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.80 * a };
                self.drawText(s.tile_label, bb.x + 12.0, bb.y + 6.0, 20.0, label_font, 16, 0, label_col);
            }
            if (s.tile_note.len > 0) {
                const note_w = self.text_atlas.measureText(s.tile_note, text_mod.FONT_ID_REGULAR, 18, 0).width;
                const note_col = [4]f32{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.76 * a };
                self.drawText(s.tile_note, bb.x + bb.width - 12.0 - note_w, bb.y + 5.0, 20.0, text_mod.FONT_ID_REGULAR, 18, 0, note_col);
            }
            self.flushText();

            // Outer selection ring / quiet hairline border drawn last so scrim never bleeds over it.
            if (s.selected) {
                self.drawSdfRect(bb, .{
                    .border_col = .{ theme.N_ACCENT[0], theme.N_ACCENT[1], theme.N_ACCENT[2], 0.86 * a },
                    .border_w = 1.5,
                    .glow_col = theme.RGB_ACCENT,
                    .glow_str = 0.12 * a,
                    .glow_spread = 8.0,
                    .radii = tile_rad,
                });
            } else {
                self.drawSdfRect(bb, .{
                    .border_col = .{ theme.N_INK[0], theme.N_INK[1], theme.N_INK[2], 0.18 * a },
                    .border_w = 1.0,
                    .radii = tile_rad,
                });
            }
        }
    }

    fn drawText(
        self: *GlesRenderer,
        str: []const u8,
        x: f32,
        y: f32,
        box_h: f32,
        font_id: u16,
        font_size: u16,
        letter_spacing: u16,
        color: [4]f32,
    ) void {
        self.text_atlas.appendColoredQuads(&self.text_verts, str, x, y, box_h, font_id, font_size, letter_spacing, color);
    }

    fn flushText(self: *GlesRenderer) void {
        if (self.text_verts.items.len == 0) return;
        defer self.text_verts.clearRetainingCapacity();
        const slot = self.text_ring_idx;
        const vert_size = @sizeOf(text.ColoredVertex);
        const vert_count = self.text_verts.items.len;
        const bytes = std.mem.sliceAsBytes(self.text_verts.items);
        self.useProgram(self.prog_text);
        self.bindVao(self.text_vaos[slot]);
        gl.glBindBuffer(gl.GL_ARRAY_BUFFER, self.text_vbos[slot]);

        const offset_bytes = self.text_vbo_cursor_verts * vert_size;
        if (offset_bytes + bytes.len > self.text_vbo_caps[slot]) {
            const needed = offset_bytes + bytes.len;
            self.text_vbo_caps[slot] = std.math.ceilPowerOfTwo(usize, needed) catch needed;
            // Orphan and grow this ring slot; earlier draws in this frame keep the old storage alive.
            gl.glBufferData(gl.GL_ARRAY_BUFFER, @intCast(self.text_vbo_caps[slot]), null, gl.GL_STREAM_DRAW);
            self.text_vbo_cursor_verts = 0;
        } else if (self.text_vbo_cursor_verts == 0) {
            // Discard previous cycle's contents once per frame so unsynchronized range maps never alias in-flight GPU reads.
            gl.glBufferData(gl.GL_ARRAY_BUFFER, @intCast(self.text_vbo_caps[slot]), null, gl.GL_STREAM_DRAW);
        }
        const write_offset = self.text_vbo_cursor_verts * vert_size;
        const map_flags: gl.GLbitfield = gl.GL_MAP_WRITE_BIT | gl.GL_MAP_UNSYNCHRONIZED_BIT;
        if (gl.glMapBufferRange(gl.GL_ARRAY_BUFFER, @intCast(write_offset), @intCast(bytes.len), map_flags)) |mapped| {
            const dst: [*]u8 = @ptrCast(mapped);
            @memcpy(dst[0..bytes.len], bytes);
            _ = gl.glUnmapBuffer(gl.GL_ARRAY_BUFFER);
        } else {
            gl.glBufferSubData(gl.GL_ARRAY_BUFFER, @intCast(write_offset), @intCast(bytes.len), bytes.ptr);
        }
        self.bindTexture(0, self.text_atlas.tex_id);
        gl.glDrawArrays(gl.GL_TRIANGLES, @intCast(self.text_vbo_cursor_verts), @intCast(vert_count));
        self.draws += 1;
        self.text_draws += 1;
        self.text_vbo_cursor_verts += vert_count;
    }

    fn cacheUniformLocations(self: *GlesRenderer) void {
        self.loc_blur = resolveLocs(BlurLocs, self.prog_blur);
        self.loc_backdrop = resolveLocs(BackdropLocs, self.prog_backdrop);
        self.loc_card = resolveLocs(CardLocs, self.prog_card);
        self.loc_logo = resolveLocs(LogoLocs, self.prog_logo);
        self.loc_glass = resolveLocs(GlassLocs, self.prog_glass);
        self.loc_hole = resolveLocs(HoleLocs, self.prog_hole);
        self.loc_pie = resolveLocs(PieLocs, self.prog_pie);
        self.loc_scrub = resolveLocs(ScrubLocs, self.prog_scrub);
        self.loc_icon = resolveLocs(IconLocs, self.prog_icon);
        self.loc_scrim = resolveLocs(ScrimLocs, self.prog_scrim);
        self.loc_sdf_rect = resolveLocs(SdfRectLocs, self.prog_sdf_rect);
        for ([_]gl.GLuint{
            self.prog_sdf_rect, self.prog_backdrop, self.prog_card,  self.prog_pie,
            self.prog_scrub,    self.prog_icon,     self.prog_text,  self.prog_scrim,
            self.prog_logo,     self.prog_hole,     self.prog_glass,
        }) |program| {
            gl.glUseProgram(program);
            setLoc2f(gl.glGetUniformLocation(program, "uVirtualRes"), theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        }

        // Bind constant sampler units once on link.
        gl.glUseProgram(self.prog_blur);
        setLoc2f(gl.glGetUniformLocation(self.prog_blur, "uVirtualRes"), BLUR_W, BLUR_H);
        setLoc4f(self.loc_blur.uRect, 0, 0, BLUR_W, BLUR_H);
        setLoc1i(gl.glGetUniformLocation(self.prog_blur, "uTex0"), 0);
        setLoc1i(gl.glGetUniformLocation(self.prog_blur, "uTex1"), 1);
        gl.glUseProgram(self.prog_backdrop);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uBlurTex"), 0);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uSharpTex0"), 1);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uSharpTex1"), 2);
        gl.glUseProgram(self.prog_card);
        setLoc1i(gl.glGetUniformLocation(self.prog_card, "uTex"), 0);
        gl.glUseProgram(self.prog_logo);
        setLoc1i(gl.glGetUniformLocation(self.prog_logo, "uTex"), 0);
        gl.glUseProgram(self.prog_glass);
        setLoc1i(gl.glGetUniformLocation(self.prog_glass, "uBlurTex"), 0);
        gl.glUseProgram(self.prog_text);
        setLoc1i(gl.glGetUniformLocation(self.prog_text, "uAtlas"), 0);
        gl.glUseProgram(0);
    }
};

fn bindBlurTarget(fbo: gl.GLuint) void {
    gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, fbo);
    if (@hasDecl(gl, "glInvalidateFramebuffer")) {
        const attachment: gl.GLenum = gl.GL_COLOR_ATTACHMENT0;
        gl.glInvalidateFramebuffer(gl.GL_FRAMEBUFFER, 1, &attachment);
    }
}

fn normColor(c: clay.Clay_Color) [4]f32 {
    return .{
        std.math.clamp(c.r / 255.0, 0.0, 1.0),
        std.math.clamp(c.g / 255.0, 0.0, 1.0),
        std.math.clamp(c.b / 255.0, 0.0, 1.0),
        std.math.clamp(c.a / 255.0, 0.0, 1.0),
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
