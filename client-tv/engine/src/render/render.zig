const std = @import("std");
const gl = @import("gl.zig").c;
const shaders = @import("shaders.zig");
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

const BlurLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    crossfade: gl.GLint = -1,
    direction: gl.GLint = -1,
};
const BackdropLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    crossfade: gl.GLint = -1,
    ambient_rgb: gl.GLint = -1,
    mode: gl.GLint = -1,
    hero_frac: gl.GLint = -1,
};
const CardLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    box_size: gl.GLint = -1,
    glow_margin: gl.GLint = -1,
    radius: gl.GLint = -1,
    luminance: gl.GLint = -1,
    halo: gl.GLint = -1,
    breath: gl.GLint = -1,
    bottom_scrim: gl.GLint = -1,
    progress: gl.GLint = -1,
    hairline: gl.GLint = -1,
    focus_rgb: gl.GLint = -1,
    bar_inset: gl.GLint = -1,
};
const LogoLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    tint: gl.GLint = -1,
    alpha: gl.GLint = -1,
    invert: gl.GLint = -1,
    luma_range: gl.GLint = -1,
};
const GlassLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    tint: gl.GLint = -1,
    alpha: gl.GLint = -1,
};
const HoleLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
};
const PieLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    fraction: gl.GLint = -1,
    watched: gl.GLint = -1,
    accent_rgb: gl.GLint = -1,
    alpha: gl.GLint = -1,
};
const ScrubLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    size: gl.GLint = -1,
    fraction: gl.GLint = -1,
    focused: gl.GLint = -1,
    accent_rgb: gl.GLint = -1,
    alpha: gl.GLint = -1,
    thin: gl.GLint = -1,
};
const IconLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    icon: gl.GLint = -1,
    color: gl.GLint = -1,
};
const ScrimLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    color_a: gl.GLint = -1,
    color_b: gl.GLint = -1,
    horizontal: gl.GLint = -1,
};
const SdfRectLocs = struct {
    virtual_res: gl.GLint = -1,
    rect: gl.GLint = -1,
    box_size: gl.GLint = -1,
    glow_margin: gl.GLint = -1,
    color_top: gl.GLint = -1,
    color_bottom: gl.GLint = -1,
    border_color: gl.GLint = -1,
    border_width: gl.GLint = -1,
    glow_color: gl.GLint = -1,
    glow_strength: gl.GLint = -1,
    glow_spread: gl.GLint = -1,
    radii: gl.GLint = -1,
    fill_frac: gl.GLint = -1,
    fill_accent: gl.GLint = -1,
};
const TextLocs = struct {
    virtual_res: gl.GLint = -1,
    color: gl.GLint = -1,
};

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
    loc_text: TextLocs = .{},
    loc_scrim: ScrimLocs = .{},
    loc_logo: LogoLocs = .{},
    loc_hole: HoleLocs = .{},
    loc_glass: GlassLocs = .{},

    // Geometry buffers
    quad_vao: gl.GLuint = 0,
    quad_vbo: gl.GLuint = 0,
    text_vao: gl.GLuint = 0,
    text_vbo: gl.GLuint = 0,
    text_verts: std.ArrayList(f32),

    // Dual-pass GPU Gaussian blur ping-pong FBOs + dirty cache
    blur_fbo: [2]gl.GLuint = .{ 0, 0 },
    blur_tex: [2]gl.GLuint = .{ 0, 0 },
    last_blur_prev: textures_mod.TexRef = .{ .tex_id = 0, .revision = 0 },
    last_blur_curr: textures_mod.TexRef = .{ .tex_id = 0, .revision = 0 },
    last_blur_crossfade: f32 = -1.0,
    blur_valid: bool = false,

    // Font atlas & RGBA texture cache
    text_atlas: *text_mod.TextAtlas,
    textures: textures_mod.TextureCache,

    pub fn init(allocator: std.mem.Allocator, width: i32, height: i32) !*GlesRenderer {
        const self = try allocator.create(GlesRenderer);
        const atlas = text_mod.TextAtlas.init(allocator) catch |err| {
            allocator.destroy(self);
            return err;
        };

        // From here on `self` owns the atlas, texture cache and every GL object: one cleanup path only
        // (the old per-allocation errdefers ran *in addition to* deinit and double-freed on shader failure).
        self.* = .{
            .allocator = allocator,
            .viewport_w = @max(width, 1),
            .viewport_h = @max(height, 1),
            .text_verts = std.ArrayList(f32).init(allocator),
            .text_atlas = atlas,
            .textures = textures_mod.TextureCache.init(allocator),
        };
        errdefer self.deinitEx(true);

        // Compile & link all GLES 3.0 (#version 300 es) shader programs
        self.prog_sdf_rect = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.SDF_RECT_FRAG_SRC);
        self.prog_blur = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.BLUR_FRAG_SRC);
        self.prog_backdrop = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.BACKDROP_COMP_FRAG_SRC);
        self.prog_card = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.MEDIA_CARD_FRAG_SRC);
        self.prog_pie = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.RADIAL_PIE_FRAG_SRC);
        self.prog_scrub = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.SCRUB_BAR_FRAG_SRC);
        self.prog_icon = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.ICON_FRAG_SRC);
        self.prog_text = try shaders.linkProgram(shaders.TEXT_VERT_SRC, shaders.TEXT_FRAG_SRC);
        self.prog_scrim = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.SCRIM_FRAG_SRC);
        self.prog_logo = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.CLEARLOGO_FRAG_SRC);
        self.prog_hole = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.VIDEO_HOLE_FRAG_SRC);
        self.prog_glass = try shaders.linkProgram(shaders.QUAD_VERT_SRC, shaders.GLASS_FRAG_SRC);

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

        // Dynamic text batch VAO/VBO (interleaved x, y, u, v)
        gl.glGenVertexArrays(1, &self.text_vao);
        gl.glGenBuffers(1, &self.text_vbo);
        gl.glBindVertexArray(self.text_vao);
        gl.glBindBuffer(gl.GL_ARRAY_BUFFER, self.text_vbo);
        gl.glEnableVertexAttribArray(0);
        gl.glVertexAttribPointer(0, 2, gl.GL_FLOAT, gl.GL_FALSE, 4 * @sizeOf(f32), null);
        gl.glEnableVertexAttribArray(1);
        gl.glVertexAttribPointer(
            1,
            2,
            gl.GL_FLOAT,
            gl.GL_FALSE,
            4 * @sizeOf(f32),
            @ptrFromInt(2 * @sizeOf(f32)),
        );
        gl.glBindVertexArray(0);

        // Dual-pass blur ping-pong FBOs (240x135)
        var saved_fbo: gl.GLint = 0;
        gl.glGetIntegerv(gl.GL_FRAMEBUFFER_BINDING, &saved_fbo);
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
            if (self.text_vao != 0) gl.glDeleteVertexArrays(1, &self.text_vao);
            if (self.text_vbo != 0) gl.glDeleteBuffers(1, &self.text_vbo);
            if (self.blur_fbo[0] != 0) gl.glDeleteFramebuffers(2, &self.blur_fbo);
            if (self.blur_tex[0] != 0) gl.glDeleteTextures(2, &self.blur_tex);
        }
        self.textures.deinitEx(gl_valid);
        self.text_atlas.deinitEx(gl_valid);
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

    /// Consumes a Clay_RenderCommandArray and draws the entire frame in GLES 3.2.
    /// When `transparent_clear` is true (Playback OSD mode), clears to alpha 0.0 so the
    /// native Android SurfaceView 4K Dolby Vision video shines through untouched!
    pub fn render(self: *GlesRenderer, cmds: clay.Clay_RenderCommandArray, transparent_clear: bool) void {
        self.textures.nextFrame();

        gl.glViewport(0, 0, self.viewport_w, self.viewport_h);
        gl.glDisable(gl.GL_DEPTH_TEST);
        gl.glDisable(gl.GL_CULL_FACE);
        gl.glDisable(gl.GL_SCISSOR_TEST);
        gl.glEnable(gl.GL_BLEND);
        gl.glBlendFuncSeparate(gl.GL_SRC_ALPHA, gl.GL_ONE_MINUS_SRC_ALPHA, gl.GL_ONE, gl.GL_ONE_MINUS_SRC_ALPHA);

        if (transparent_clear) {
            gl.glClearColor(0.0, 0.0, 0.0, 0.0);
        } else {
            gl.glClearColor(10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 1.0);
        }
        gl.glClear(gl.GL_COLOR_BUFFER_BIT);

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
                        self.drawSdfRect(
                            bb.x,
                            bb.y,
                            bb.width,
                            bb.height,
                            col,
                            col,
                            .{ 0, 0, 0, 0 },
                            0.0,
                            .{ 0, 0, 0 },
                            0.0,
                            0.0,
                            rd.cornerRadius,
                            0.0,
                            .{ 0, 0, 0, 0 },
                        );
                    }
                },
                clay.CLAY_RENDER_COMMAND_TYPE_BORDER => {
                    const bd = cmd.renderData.border;
                    const bw: f32 = @floatFromInt(@max(bd.width.left, @max(bd.width.top, @max(bd.width.right, bd.width.bottom))));
                    if (bw > 0.0) {
                        self.drawSdfRect(
                            bb.x,
                            bb.y,
                            bb.width,
                            bb.height,
                            .{ 0, 0, 0, 0 },
                            .{ 0, 0, 0, 0 },
                            normColor(bd.color),
                            bw,
                            .{ 0, 0, 0 },
                            0.0,
                            0.0,
                            bd.cornerRadius,
                            0.0,
                            .{ 0, 0, 0, 0 },
                        );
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
                    if (scissor_excess > 0) {
                        scissor_excess -= 1;
                        if (scissor_depth > 0) self.applyScissor(scissor_stack[scissor_depth - 1]);
                        continue;
                    }
                    if (scissor_depth > 0) scissor_depth -= 1;
                    if (scissor_depth > 0) {
                        self.applyScissor(scissor_stack[scissor_depth - 1]);
                    } else {
                        gl.glDisable(gl.GL_SCISSOR_TEST);
                    }
                },
                clay.CLAY_RENDER_COMMAND_TYPE_CUSTOM => {
                    const cd = cmd.renderData.custom;
                    if (cd.customData) |raw_ptr| {
                        const elem: *const custom.CustomElement = @ptrCast(@alignCast(raw_ptr));
                        self.drawCustom(bb, elem);
                    }
                },
                else => {},
            }
        }
        gl.glDisable(gl.GL_SCISSOR_TEST);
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
        gl.glEnable(gl.GL_SCISSOR_TEST);
        gl.glScissor(gx, gy, gw, gh);
    }

    fn drawCustom(self: *GlesRenderer, bb: clay.Clay_BoundingBox, elem: *const custom.CustomElement) void {
        switch (elem.kind) {
            .ambient_backdrop => self.drawAmbientBackdrop(bb, &elem.payload.ambient_backdrop),
            .media_card => self.drawMediaCard(bb, &elem.payload.media_card),
            .radial_progress => self.drawRadialPie(bb, &elem.payload.radial_progress),
            .focus_pill => {
                const p = &elem.payload.focus_pill;
                self.drawSdfRect(
                    bb.x,
                    bb.y,
                    bb.width,
                    bb.height,
                    p.fill_top,
                    p.fill_bottom,
                    p.border_color,
                    p.border_width,
                    p.glow_color,
                    p.glow_strength,
                    p.glow_spread,
                    .{ .topLeft = p.corner_radius, .topRight = p.corner_radius, .bottomLeft = p.corner_radius, .bottomRight = p.corner_radius },
                    p.fill_fraction,
                    p.fill_accent,
                );
            },
            .scrub_bar => self.drawScrubBar(bb, &elem.payload.scrub_bar),
            .nav_icon => self.drawNavIcon(bb, &elem.payload.nav_icon),
            .scrim_gradient => self.drawScrimGradient(bb, &elem.payload.scrim_gradient),
            .clearlogo_image => self.drawClearlogo(bb, &elem.payload.clearlogo_image),
            .video_hole => self.drawVideoHole(bb, &elem.payload.video_hole),
            .glass_panel => self.drawGlassPanel(bb, &elem.payload.glass_panel),
        }
    }

    fn drawAmbientBackdrop(self: *GlesRenderer, bb: clay.Clay_BoundingBox, bg: *const custom.AmbientBackdrop) void {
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

            var saved_fbo: gl.GLint = 0;
            gl.glGetIntegerv(gl.GL_FRAMEBUFFER_BINDING, &saved_fbo);
            const scissor_was_on = gl.glIsEnabled(gl.GL_SCISSOR_TEST) != 0;
            if (scissor_was_on) gl.glDisable(gl.GL_SCISSOR_TEST);
            gl.glDisable(gl.GL_BLEND);

            gl.glUseProgram(self.prog_blur);
            gl.glBindVertexArray(self.quad_vao);
            gl.glViewport(0, 0, BLUR_W, BLUR_H);
            setLoc2f(self.loc_blur.virtual_res, @floatFromInt(BLUR_W), @floatFromInt(BLUR_H));
            setLoc4f(self.loc_blur.rect, 0, 0, @floatFromInt(BLUR_W), @floatFromInt(BLUR_H));

            // Pass 0: crossfade prev -> curr into blur_fbo[0]
            gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, self.blur_fbo[0]);
            gl.glActiveTexture(gl.GL_TEXTURE0);
            gl.glBindTexture(gl.GL_TEXTURE_2D, prev_tex);
            gl.glActiveTexture(gl.GL_TEXTURE1);
            gl.glBindTexture(gl.GL_TEXTURE_2D, curr_tex);
            setLoc1f(self.loc_blur.crossfade, bg.crossfade);
            setLoc2f(self.loc_blur.direction, 0, 0);
            gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
            setLoc1f(self.loc_blur.crossfade, -1.0);

            // Two separable iterations (H, V, H, V) at 1-texel steps, ping-ponging 0 -> 1 -> 0.
            const sx = 1.0 / @as(f32, @floatFromInt(BLUR_W));
            const sy = 1.0 / @as(f32, @floatFromInt(BLUR_H));
            const dirs = [_][2]f32{ .{ sx, 0 }, .{ 0, sy }, .{ sx, 0 }, .{ 0, sy } };
            for (dirs, 0..) |d, pass| {
                const src = pass % 2; // 0,1,0,1
                const dst = 1 - src;
                gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, self.blur_fbo[dst]);
                gl.glActiveTexture(gl.GL_TEXTURE0);
                gl.glBindTexture(gl.GL_TEXTURE_2D, self.blur_tex[src]);
                setLoc2f(self.loc_blur.direction, d[0], d[1]);
                gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
            }

            // Restore main framebuffer, viewport, blending & scissor
            gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, @intCast(saved_fbo));
            gl.glViewport(0, 0, self.viewport_w, self.viewport_h);
            gl.glEnable(gl.GL_BLEND);
            if (scissor_was_on) gl.glEnable(gl.GL_SCISSOR_TEST);
        }

        // Composite onto main 1920x1080 canvas with cinema vignette scrim
        gl.glUseProgram(self.prog_backdrop);
        gl.glBindVertexArray(self.quad_vao);
        setLoc2f(self.loc_backdrop.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_backdrop.rect, bb.x, bb.y, bb.width, bb.height);
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glBindTexture(gl.GL_TEXTURE_2D, self.blur_tex[0]);
        gl.glActiveTexture(gl.GL_TEXTURE1);
        gl.glBindTexture(gl.GL_TEXTURE_2D, prev_tex);
        gl.glActiveTexture(gl.GL_TEXTURE2);
        gl.glBindTexture(gl.GL_TEXTURE_2D, curr_tex);
        setLoc1f(self.loc_backdrop.crossfade, bg.crossfade);
        setLoc3f(self.loc_backdrop.ambient_rgb, bg.ambient_rgb.r, bg.ambient_rgb.g, bg.ambient_rgb.b);
        setLoc1f(self.loc_backdrop.mode, @floatFromInt(@intFromEnum(bg.mode)));
        setLoc1f(self.loc_backdrop.hero_frac, bg.hero_height / theme.VIRTUAL_HEIGHT);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawMediaCard(self: *GlesRenderer, bb: clay.Clay_BoundingBox, card: *const custom.MediaCard) void {
        const tex = self.textures.getOrGenerate(card.art_key, card.seed, card.is_landscape, card.focus_rgb, card.ambient_rgb);
        const has_art = self.textures.isUploaded(card.art_key);
        const show_title = !has_art and card.fallback_title_size > 0 and card.fallback_title.len > 0;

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
        const breath: f32 = if (card.reduced_motion) 1.0 else 0.94 + 0.06 * @sin(card.elapsed_secs * 2.0);
        const scrim: f32 = if (show_title) @max(card.bottom_scrim, 0.62) else card.bottom_scrim;

        gl.glUseProgram(self.prog_card);
        gl.glBindVertexArray(self.quad_vao);
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glBindTexture(gl.GL_TEXTURE_2D, tex);
        setLoc2f(self.loc_card.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_card.rect, sx - glow_margin, sy - glow_margin, sw + glow_margin * 2.0, sh + glow_margin * 2.0);
        setLoc2f(self.loc_card.box_size, sw, sh);
        setLoc1f(self.loc_card.glow_margin, glow_margin);
        setLoc1f(self.loc_card.radius, card.corner_radius);
        setLoc1f(self.loc_card.luminance, card.luminance);
        setLoc1f(self.loc_card.halo, card.halo);
        setLoc1f(self.loc_card.breath, breath);
        setLoc1f(self.loc_card.bottom_scrim, scrim);
        setLoc1f(self.loc_card.progress, card.progress);
        setLoc1f(self.loc_card.hairline, if (card.hairline) 1.0 else 0.0);
        setLoc3f(self.loc_card.focus_rgb, card.focus_rgb.r, card.focus_rgb.g, card.focus_rgb.b);
        setLoc1f(self.loc_card.bar_inset, card.bar_inset);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);

        // Placeholder-only serif title (real posters carry their own title art — zero redundant text bars)
        if (show_title) {
            const pad: f32 = 18.0 * card.scale;
            const fsize: u16 = @intFromFloat(@max(12.0, @as(f32, @floatFromInt(card.fallback_title_size)) * card.scale));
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
            gl.glUseProgram(self.prog_logo);
            gl.glBindVertexArray(self.quad_vao);
            gl.glActiveTexture(gl.GL_TEXTURE0);
            gl.glBindTexture(gl.GL_TEXTURE_2D, entry.tex_id);
            setLoc2f(self.loc_logo.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
            setLoc4f(self.loc_logo.rect, @floor(bb.x), @floor(dy), dw, dh);
            setLoc1f(self.loc_logo.tint, if (cl.tint) 1.0 else 0.0);
            setLoc1f(self.loc_logo.alpha, cl.color[3]);
            setLoc1f(self.loc_logo.invert, if (entry.invert_luma) 1.0 else 0.0);
            setLoc2f(self.loc_logo.luma_range, entry.luma_lo, entry.luma_hi);
            gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
            return;
        }
        self.drawWrappedSerif(cl.fallback_title, bb.x, bb.y, bb.width, bb.height, cl.font_size, cl.max_lines, cl.align_bottom, cl.color);
    }

    /// Smoked-espresso glass: the cached backdrop blur behind the panel, tinted toward espresso.
    fn drawGlassPanel(self: *GlesRenderer, bb: clay.Clay_BoundingBox, gp: *const custom.GlassPanel) void {
        gl.glUseProgram(self.prog_glass);
        gl.glBindVertexArray(self.quad_vao);
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glBindTexture(gl.GL_TEXTURE_2D, self.blur_tex[0]);
        setLoc2f(self.loc_glass.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_glass.rect, bb.x, bb.y, bb.width, bb.height);
        setLoc4f(self.loc_glass.tint, gp.tint[0], gp.tint[1], gp.tint[2], if (self.blur_valid) gp.tint[3] else 1.0);
        setLoc1f(self.loc_glass.alpha, gp.alpha);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    /// Writes alpha=0 into the rect (blending off) so the native Media3 SurfaceView shows through.
    fn drawVideoHole(self: *GlesRenderer, bb: clay.Clay_BoundingBox, vh: *const custom.VideoHole) void {
        if (!vh.active) return;
        gl.glDisable(gl.GL_BLEND);
        gl.glUseProgram(self.prog_hole);
        gl.glBindVertexArray(self.quad_vao);
        setLoc2f(self.loc_hole.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_hole.rect, bb.x, bb.y, bb.width, bb.height);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
        gl.glEnable(gl.GL_BLEND);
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
    ) void {
        if (str.len == 0 or max_w <= 4.0) return;
        const max_lines: usize = @max(1, @min(@as(usize, max_lines_in), MAX_WRAP_LINES));
        var lines_buf: [MAX_WRAP_LINES][]const u8 = undefined;
        const factors = [_]f32{ 1.0, 0.86, 0.74, 0.64 };
        var size: u16 = font_size;
        var res: WrapResult = .{ .count = 0, .overflow = true, .widest = 0 };
        for (factors) |f| {
            size = @intFromFloat(@max(12.0, @as(f32, @floatFromInt(font_size)) * f));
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
        gl.glUseProgram(self.prog_pie);
        gl.glBindVertexArray(self.quad_vao);
        setLoc2f(self.loc_pie.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_pie.rect, bb.x, bb.y, bb.width, bb.height);
        setLoc1f(self.loc_pie.fraction, pie.fraction);
        setLoc1f(self.loc_pie.watched, if (pie.watched) 1.0 else 0.0);
        setLoc3f(self.loc_pie.accent_rgb, pie.accent_rgb.r, pie.accent_rgb.g, pie.accent_rgb.b);
        setLoc1f(self.loc_pie.alpha, pie.alpha);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawScrubBar(self: *GlesRenderer, bb: clay.Clay_BoundingBox, sb: *const custom.ScrubBar) void {
        gl.glUseProgram(self.prog_scrub);
        gl.glBindVertexArray(self.quad_vao);
        setLoc2f(self.loc_scrub.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_scrub.rect, bb.x, bb.y, bb.width, bb.height);
        setLoc2f(self.loc_scrub.size, bb.width, bb.height);
        setLoc1f(self.loc_scrub.fraction, sb.fraction);
        setLoc1f(self.loc_scrub.focused, if (sb.focused) 1.0 else 0.0);
        setLoc3f(self.loc_scrub.accent_rgb, sb.accent_rgb.r, sb.accent_rgb.g, sb.accent_rgb.b);
        setLoc1f(self.loc_scrub.alpha, sb.alpha);
        setLoc1f(self.loc_scrub.thin, if (sb.thin) 1.0 else 0.0);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawNavIcon(self: *GlesRenderer, bb: clay.Clay_BoundingBox, ni: *const custom.NavIcon) void {
        gl.glUseProgram(self.prog_icon);
        gl.glBindVertexArray(self.quad_vao);
        setLoc2f(self.loc_icon.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_icon.rect, bb.x, bb.y, bb.width, bb.height);
        setLoc1i(self.loc_icon.icon, @intFromEnum(ni.icon));
        setLoc4f(self.loc_icon.color, ni.color[0], ni.color[1], ni.color[2], ni.color[3]);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawScrimGradient(self: *GlesRenderer, bb: clay.Clay_BoundingBox, sg: *const custom.ScrimGradient) void {
        gl.glUseProgram(self.prog_scrim);
        gl.glBindVertexArray(self.quad_vao);
        setLoc2f(self.loc_scrim.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_scrim.rect, bb.x, bb.y, bb.width, bb.height);
        setLoc4f(self.loc_scrim.color_a, sg.color_top[0], sg.color_top[1], sg.color_top[2], sg.color_top[3]);
        setLoc4f(self.loc_scrim.color_b, sg.color_bottom[0], sg.color_bottom[1], sg.color_bottom[2], sg.color_bottom[3]);
        setLoc1f(self.loc_scrim.horizontal, if (sg.horizontal) 1.0 else 0.0);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
    }

    fn drawSdfRect(
        self: *GlesRenderer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        col_top: [4]f32,
        col_bot: [4]f32,
        border_col: [4]f32,
        border_w: f32,
        glow_col: [3]f32,
        glow_str: f32,
        glow_spread: f32,
        radii: clay.Clay_CornerRadius,
        fill_frac: f32,
        fill_accent: [4]f32,
    ) void {
        const margin: f32 = if (glow_str > 0.001) @max(glow_spread, 4.0) else 1.5;

        gl.glUseProgram(self.prog_sdf_rect);
        gl.glBindVertexArray(self.quad_vao);
        setLoc2f(self.loc_sdf_rect.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_sdf_rect.rect, x - margin, y - margin, w + margin * 2.0, h + margin * 2.0);
        setLoc2f(self.loc_sdf_rect.box_size, w, h);
        setLoc1f(self.loc_sdf_rect.glow_margin, margin);
        setLoc4f(self.loc_sdf_rect.color_top, col_top[0], col_top[1], col_top[2], col_top[3]);
        setLoc4f(self.loc_sdf_rect.color_bottom, col_bot[0], col_bot[1], col_bot[2], col_bot[3]);
        setLoc4f(self.loc_sdf_rect.border_color, border_col[0], border_col[1], border_col[2], border_col[3]);
        setLoc1f(self.loc_sdf_rect.border_width, border_w);
        setLoc3f(self.loc_sdf_rect.glow_color, glow_col[0], glow_col[1], glow_col[2]);
        setLoc1f(self.loc_sdf_rect.glow_strength, glow_str);
        setLoc1f(self.loc_sdf_rect.glow_spread, glow_spread);
        setLoc4f(self.loc_sdf_rect.radii, radii.topLeft, radii.topRight, radii.bottomRight, radii.bottomLeft);
        setLoc1f(self.loc_sdf_rect.fill_frac, fill_frac);
        setLoc4f(self.loc_sdf_rect.fill_accent, fill_accent[0], fill_accent[1], fill_accent[2], fill_accent[3]);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, 6);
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
        self.text_verts.clearRetainingCapacity();
        self.text_atlas.appendQuads(&self.text_verts, str, x, y, box_h, font_id, font_size, letter_spacing);
        if (self.text_verts.items.len == 0) return;

        gl.glUseProgram(self.prog_text);
        gl.glBindVertexArray(self.text_vao);
        gl.glBindBuffer(gl.GL_ARRAY_BUFFER, self.text_vbo);
        gl.glBufferData(
            gl.GL_ARRAY_BUFFER,
            @intCast(self.text_verts.items.len * @sizeOf(f32)),
            self.text_verts.items.ptr,
            gl.GL_STREAM_DRAW,
        );
        gl.glActiveTexture(gl.GL_TEXTURE0);
        gl.glBindTexture(gl.GL_TEXTURE_2D, self.text_atlas.tex_id);
        setLoc2f(self.loc_text.virtual_res, theme.VIRTUAL_WIDTH, theme.VIRTUAL_HEIGHT);
        setLoc4f(self.loc_text.color, color[0], color[1], color[2], color[3]);
        gl.glDrawArrays(gl.GL_TRIANGLES, 0, @intCast(self.text_verts.items.len / 4));
    }

    fn cacheUniformLocations(self: *GlesRenderer) void {
        self.loc_blur = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_blur, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_blur, "uRect"),
            .crossfade = gl.glGetUniformLocation(self.prog_blur, "uCrossfade"),
            .direction = gl.glGetUniformLocation(self.prog_blur, "uDirection"),
        };
        gl.glUseProgram(self.prog_blur);
        setLoc1i(gl.glGetUniformLocation(self.prog_blur, "uTex0"), 0);
        setLoc1i(gl.glGetUniformLocation(self.prog_blur, "uTex1"), 1);

        self.loc_backdrop = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_backdrop, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_backdrop, "uRect"),
            .crossfade = gl.glGetUniformLocation(self.prog_backdrop, "uCrossfade"),
            .ambient_rgb = gl.glGetUniformLocation(self.prog_backdrop, "uAmbientRgb"),
            .mode = gl.glGetUniformLocation(self.prog_backdrop, "uMode"),
            .hero_frac = gl.glGetUniformLocation(self.prog_backdrop, "uHeroFrac"),
        };
        gl.glUseProgram(self.prog_backdrop);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uBlurTex"), 0);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uSharpTex0"), 1);
        setLoc1i(gl.glGetUniformLocation(self.prog_backdrop, "uSharpTex1"), 2);

        self.loc_card = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_card, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_card, "uRect"),
            .box_size = gl.glGetUniformLocation(self.prog_card, "uBoxSize"),
            .glow_margin = gl.glGetUniformLocation(self.prog_card, "uGlowMargin"),
            .radius = gl.glGetUniformLocation(self.prog_card, "uRadius"),
            .luminance = gl.glGetUniformLocation(self.prog_card, "uLuminance"),
            .halo = gl.glGetUniformLocation(self.prog_card, "uHalo"),
            .breath = gl.glGetUniformLocation(self.prog_card, "uBreath"),
            .bottom_scrim = gl.glGetUniformLocation(self.prog_card, "uBottomScrim"),
            .progress = gl.glGetUniformLocation(self.prog_card, "uProgress"),
            .hairline = gl.glGetUniformLocation(self.prog_card, "uHairline"),
            .focus_rgb = gl.glGetUniformLocation(self.prog_card, "uFocusRgb"),
            .bar_inset = gl.glGetUniformLocation(self.prog_card, "uBarInset"),
        };
        gl.glUseProgram(self.prog_card);
        setLoc1i(gl.glGetUniformLocation(self.prog_card, "uTex"), 0);

        self.loc_logo = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_logo, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_logo, "uRect"),
            .tint = gl.glGetUniformLocation(self.prog_logo, "uTint"),
            .alpha = gl.glGetUniformLocation(self.prog_logo, "uAlpha"),
            .invert = gl.glGetUniformLocation(self.prog_logo, "uInvert"),
            .luma_range = gl.glGetUniformLocation(self.prog_logo, "uLumaRange"),
        };
        gl.glUseProgram(self.prog_logo);
        setLoc1i(gl.glGetUniformLocation(self.prog_logo, "uTex"), 0);

        self.loc_glass = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_glass, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_glass, "uRect"),
            .tint = gl.glGetUniformLocation(self.prog_glass, "uTint"),
            .alpha = gl.glGetUniformLocation(self.prog_glass, "uAlpha"),
        };
        gl.glUseProgram(self.prog_glass);
        setLoc1i(gl.glGetUniformLocation(self.prog_glass, "uBlurTex"), 0);

        self.loc_hole = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_hole, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_hole, "uRect"),
        };

        self.loc_pie = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_pie, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_pie, "uRect"),
            .fraction = gl.glGetUniformLocation(self.prog_pie, "uFraction"),
            .watched = gl.glGetUniformLocation(self.prog_pie, "uWatched"),
            .accent_rgb = gl.glGetUniformLocation(self.prog_pie, "uAccentRgb"),
            .alpha = gl.glGetUniformLocation(self.prog_pie, "uAlpha"),
        };

        self.loc_scrub = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_scrub, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_scrub, "uRect"),
            .size = gl.glGetUniformLocation(self.prog_scrub, "uSize"),
            .fraction = gl.glGetUniformLocation(self.prog_scrub, "uFraction"),
            .focused = gl.glGetUniformLocation(self.prog_scrub, "uFocused"),
            .accent_rgb = gl.glGetUniformLocation(self.prog_scrub, "uAccentRgb"),
            .alpha = gl.glGetUniformLocation(self.prog_scrub, "uAlpha"),
            .thin = gl.glGetUniformLocation(self.prog_scrub, "uThin"),
        };

        self.loc_icon = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_icon, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_icon, "uRect"),
            .icon = gl.glGetUniformLocation(self.prog_icon, "uIcon"),
            .color = gl.glGetUniformLocation(self.prog_icon, "uColor"),
        };

        self.loc_scrim = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_scrim, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_scrim, "uRect"),
            .color_a = gl.glGetUniformLocation(self.prog_scrim, "uColorA"),
            .color_b = gl.glGetUniformLocation(self.prog_scrim, "uColorB"),
            .horizontal = gl.glGetUniformLocation(self.prog_scrim, "uHorizontal"),
        };

        self.loc_sdf_rect = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_sdf_rect, "uVirtualRes"),
            .rect = gl.glGetUniformLocation(self.prog_sdf_rect, "uRect"),
            .box_size = gl.glGetUniformLocation(self.prog_sdf_rect, "uBoxSize"),
            .glow_margin = gl.glGetUniformLocation(self.prog_sdf_rect, "uGlowMargin"),
            .color_top = gl.glGetUniformLocation(self.prog_sdf_rect, "uColorTop"),
            .color_bottom = gl.glGetUniformLocation(self.prog_sdf_rect, "uColorBottom"),
            .border_color = gl.glGetUniformLocation(self.prog_sdf_rect, "uBorderColor"),
            .border_width = gl.glGetUniformLocation(self.prog_sdf_rect, "uBorderWidth"),
            .glow_color = gl.glGetUniformLocation(self.prog_sdf_rect, "uGlowColor"),
            .glow_strength = gl.glGetUniformLocation(self.prog_sdf_rect, "uGlowStrength"),
            .glow_spread = gl.glGetUniformLocation(self.prog_sdf_rect, "uGlowSpread"),
            .radii = gl.glGetUniformLocation(self.prog_sdf_rect, "uRadii"),
            .fill_frac = gl.glGetUniformLocation(self.prog_sdf_rect, "uFillFrac"),
            .fill_accent = gl.glGetUniformLocation(self.prog_sdf_rect, "uFillAccent"),
        };

        self.loc_text = .{
            .virtual_res = gl.glGetUniformLocation(self.prog_text, "uVirtualRes"),
            .color = gl.glGetUniformLocation(self.prog_text, "uColor"),
        };
        gl.glUseProgram(self.prog_text);
        setLoc1i(gl.glGetUniformLocation(self.prog_text, "uAtlas"), 0);
        gl.glUseProgram(0);
    }
};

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
