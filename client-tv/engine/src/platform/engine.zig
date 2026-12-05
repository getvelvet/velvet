const std = @import("std");
const is_android = @import("builtin").abi.isAndroid();
const core = @import("../core/core.zig");
const ui_mod = @import("../ui/ui.zig");
const render_mod = @import("../render/render.zig");

/// Integrates the 3 decoupled layers (`core` + `ui` + `render`) into one TV engine instance.
pub const VelvetEngine = struct {
    allocator: std.mem.Allocator,
    state: core.AppState,
    renderer: *render_mod.GlesRenderer,
    ui: *ui_mod.VelvetUi,
    transparent_idle: bool = false,
    was_low_rate: bool = false,
    frame_status: i32 = 0,
    retained: ?StableFrame = null,
    retained_replays: u32 = 0,
    perf: if (is_android) FrameTelemetry else void = if (is_android) .{} else {},

    pub fn init(allocator: std.mem.Allocator, width: i32, height: i32) !*VelvetEngine {
        const self = try allocator.create(VelvetEngine);
        errdefer allocator.destroy(self);

        const gfx = try createGfx(allocator, width, height);
        self.* = .{
            .allocator = allocator,
            .state = core.AppState.init(allocator),
            .renderer = gfx.renderer,
            .ui = gfx.ui,
        };
        return self;
    }

    const Gfx = struct { renderer: *render_mod.GlesRenderer, ui: *ui_mod.VelvetUi };

    /// Only settled, non-playback screens without pending deadlines may retain
    /// frame-arena data and GPU geometry. Key the remaining time-driven visuals.
    const StableFrame = struct {
        section: core.Section,
        screen: core.types.ScreenMode,
        caret_lit: bool,
        hour: u8,
        minute: u8,
        year: i32,
        month: u8,
        day: u8,
        wday: u8,
        utc_offset_secs: i32,

        fn capture(state: *const core.AppState, moving: bool, ticking: bool) ?StableFrame {
            if (moving or (ticking and state.hasLowRateDeadlines()) or state.playback.active or
                state.post_episode.active or state.post_episode.tween.progress > core.state.OVERLAY_VISIBLE_EPS or
                state.trailer_active or state.trailer_surface_ready) return null;
            const clock = &state.clock;
            return .{
                .section = state.section,
                .screen = state.screen_mode,
                .caret_lit = state.screen_mode == .browse and state.section == .search and state.searchCaretLit(),
                .hour = clock.hour,
                .minute = clock.minute,
                .year = clock.year,
                .month = clock.month,
                .day = clock.day,
                .wday = clock.wday,
                .utc_offset_secs = clock.utc_offset_secs,
            };
        }
    };

    /// All external writers of visual state must invalidate before touching it,
    /// including before replacing data borrowed by the retained render list.
    pub fn mutableState(self: *VelvetEngine) *core.AppState {
        self.retained = null;
        return &self.state;
    }

    fn createGfx(allocator: std.mem.Allocator, width: i32, height: i32) !Gfx {
        var timer: ?std.time.Timer = std.time.Timer.start() catch null;
        defer if (timer) |*t| std.log.info("Velvet GL init (atlas + shaders + Clay) {d:.1} ms", .{render_mod.nsToMs(t.read())});
        const renderer = try render_mod.GlesRenderer.init(allocator, width, height);
        errdefer renderer.deinit();
        const ui = try ui_mod.VelvetUi.init(
            allocator,
            render_mod.text.TextAtlas.measureCallback,
            renderer.text_atlas,
        );
        return .{ .renderer = renderer, .ui = ui };
    }

    /// Rebuilds GPU resources after EGL context loss. Clay and its atlas metrics keep their addresses.
    pub fn recreateGl(self: *VelvetEngine, width: i32, height: i32) !void {
        const old = self.renderer;
        const next = try render_mod.GlesRenderer.initWithAtlas(self.allocator, width, height, old.text_atlas);
        next.owns_atlas = true;
        old.owns_atlas = false;
        old.deinitEx(false);
        self.renderer = next;
        self.retained = null;
        self.transparent_idle = false;
        self.was_low_rate = false;
        self.frame_status = 0;
    }

    pub fn deinit(self: *VelvetEngine) void {
        self.deinitEx(self.renderer.glContextValid());
    }

    fn deinitEx(self: *VelvetEngine, gl_valid: bool) void {
        self.ui.deinit();
        self.renderer.deinitEx(gl_valid);
        self.state.deinit();
        self.allocator.destroy(self);
    }

    pub fn resize(self: *VelvetEngine, width: i32, height: i32) void {
        self.renderer.resize(width, height);
        self.retained = null;
        self.transparent_idle = false;
    }

    pub fn frame(self: *VelvetEngine, dt_seconds: f32) void {
        var timer: ?std.time.Timer = if (is_android and !self.transparent_idle) std.time.Timer.start() catch null else null;
        // When waking out of a 4 Hz low-rate idle tick, the shell preserves wall time since the
        // previous tick (up to ~0.25 s). Keep animation springs on a normal 1/60 s first step so
        // focus/scroll never visibly jumps on input, while wall-clock timers still see real time.
        const max_motion_dt: f32 = if (self.was_low_rate) 1.0 / 60.0 else 0.1;
        self.state.updateWithMotionCap(dt_seconds, max_motion_dt);
        const moving = self.state.needsNextFrame();
        const ticking = !moving and self.state.wantsLowRateFrames();
        const next = StableFrame.capture(&self.state, moving, ticking);
        const update_ns = if (timer) |*t| t.lap() else 0;
        if (self.state.transparentPlayback()) {
            // GLSurfaceView always calls eglSwapBuffers() after onDrawFrame(), so every
            // back buffer swapped while transparent must be cleared to (0, 0, 0, 0) or
            // stale triple-buffered overlay frames (tray / Up Next / OSD) will reappear.
            self.renderer.clear(true);
            self.retained = null;
            self.transparent_idle = true;
        } else {
            self.transparent_idle = false;
            // When a settled screen has permanently missing art (e.g. a 404 clearlogo),
            // still replay retained frames between periodic retry windows (~6 s at 4 Hz).
            const retry_due = self.renderer.textures.has_unloaded_art and self.retained_replays >= 24;
            const replay = next != null and !retry_due and std.meta.eql(next, self.retained);
            const cmds = if (replay) null else self.ui.layout(&self.state);
            const layout_ns = if (timer) |*t| t.lap() else 0;
            if (cmds) |list| {
                self.retained_replays = 0;
                self.renderer.render(list, self.state.playback.active or self.state.trailer_surface_ready, self.state.elapsed_secs);
            } else {
                self.retained_replays +|= 1;
                self.renderer.replayStable(self.state.elapsed_secs);
            }
            self.retained = next;
            if (is_android) {
                if (timer) |*t| self.perf.record(dt_seconds, update_ns, layout_ns, t.read(), self.renderer);
            }
        }
        self.forwardArtRequests();
        self.frame_status = if (moving) 1 else 0;
        if (self.state.commands.items.len != 0) self.frame_status |= 2;
        if (self.transparent_idle) self.frame_status |= 4;
        // Bit 8: no full-rate work, but a slow (~4 Hz) wall-clock tick is wanted.
        if (self.frame_status & 1 == 0 and
            (ticking or (!self.transparent_idle and self.renderer.animated_halo))) self.frame_status |= 8;
        self.was_low_rate = (self.frame_status & 1 == 0) and (self.frame_status & 8 != 0);
    }

    fn forwardArtRequests(self: *VelvetEngine) void {
        while (self.renderer.textures.popPendingLoad()) |art_key| {
            defer self.allocator.free(art_key);
            var buf: [1024]u8 = undefined;
            var fbs = std.io.fixedBufferStream(&buf);
            const w = fbs.writer();
            w.writeAll("{\"cmd\":\"load_art\",\"key\":") catch continue;
            std.json.encodeJsonString(art_key, .{}, w) catch continue;
            w.writeAll("}") catch continue;
            self.state.pushCommand(fbs.getWritten());
        }
    }

    pub fn onDpad(self: *VelvetEngine, action_code: i32) void {
        self.onDpadRepeat(action_code, false);
    }

    pub fn onDpadRepeat(self: *VelvetEngine, action_code: i32, is_repeat: bool) void {
        if (core.DpadAction.fromCode(action_code)) |action| {
            self.mutableState().onDpadRepeat(action, is_repeat);
            self.frame_status |= 1;
        }
    }

    pub fn onSeekInput(self: *VelvetEngine, direction: i32, is_repeat: bool) void {
        if (direction == 0) return;
        self.mutableState().onSeekInput(if (direction < 0) -1 else 1, is_repeat);
        self.frame_status |= 1;
    }

    pub fn setHomeJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setHomeJson(json) catch |err| {
            std.log.warn("Velvet setHomeJson failed: {}", .{err});
        };
    }

    pub fn setStreamsJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setStreamsJson(json) catch |err| {
            std.log.warn("Velvet setStreamsJson failed: {}", .{err});
        };
    }

    pub fn setFeedJson(self: *VelvetEngine, json: []const u8, append: bool) void {
        self.mutableState().setFeedJson(json, append) catch |err| {
            std.log.warn("Velvet setFeedJson failed: {}", .{err});
        };
    }

    pub fn setDiscoveryJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setDiscoveryJson(json) catch |err| {
            std.log.warn("Velvet setDiscoveryJson failed: {}", .{err});
        };
    }

    pub fn setSeriesJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setSeriesJson(json) catch |err| {
            std.log.warn("Velvet setSeriesJson failed: {}", .{err});
        };
    }

    pub fn setPairingJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setPairingJson(json) catch |err| {
            std.log.warn("Velvet setPairingJson failed: {}", .{err});
        };
    }

    pub fn setResumePromptJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setResumePromptJson(json) catch |err| {
            std.log.warn("Velvet setResumePromptJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    pub fn setPlaybackQueueJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setPlaybackQueueJson(json) catch |err| {
            std.log.warn("Velvet setPlaybackQueueJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    pub fn setPlaybackState(
        self: *VelvetEngine,
        playing: bool,
        paused: bool,
        pos_secs: f32,
        dur_secs: f32,
        title: []const u8,
        badge: []const u8,
    ) void {
        self.mutableState().setPlaybackState(playing, paused, pos_secs, dur_secs, title, badge);
    }

    pub fn setSubtitleSettings(
        self: *VelvetEngine,
        style: []const u8,
        size: []const u8,
        stream_styling: []const u8,
    ) void {
        self.mutableState().setSubtitleSettings(style, size, stream_styling);
    }

    pub fn setNavSound(self: *VelvetEngine, sound: []const u8) void {
        self.mutableState().setNavSound(sound);
        self.frame_status |= 1;
    }

    pub fn setSettingsJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setSettingsJson(json) catch |err| {
            std.log.warn("Velvet setSettingsJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    pub fn setBrainUpdateJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setBrainUpdateJson(json) catch |err| {
            std.log.debug("Velvet setBrainUpdateJson ignored: {}", .{err});
        };
        self.frame_status |= 1;
    }

    pub fn setPlaybackTracksJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setPlaybackTracksJson(json) catch |err| {
            std.log.warn("Velvet setPlaybackTracksJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    /// Chapters + the playing file's Print (movies and episodes). Replaced wholesale on every call.
    pub fn setPlaybackInfoJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setPlaybackInfoJson(json) catch |err| {
            std.log.warn("Velvet setPlaybackInfoJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    /// Video aspect + applied Fit / Fill (separate from playback info so chapters survive).
    pub fn setVideoGeometryJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setVideoGeometryJson(json) catch |err| {
            std.log.warn("Velvet setVideoGeometryJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    pub fn remoteSkipSegment(self: *VelvetEngine, playback_id: []const u8, offer_id: []const u8) bool {
        const handled = self.mutableState().triggerRemoteSkipSegment(playback_id, offer_id);
        if (handled) self.frame_status |= 1;
        return handled;
    }

    pub fn setHistoryActionJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setHistoryActionJson(json) catch |err| {
            std.log.warn("Velvet setHistoryActionJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    /// `{media_id, connections}` for the open Detail's Connection Strip.
    pub fn setConnectionsJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setConnectionsJson(json) catch |err| {
            std.log.warn("Velvet setConnectionsJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    /// One Connection Wall answer (`velvet_proto::ConnectionWall`).
    pub fn setConnectionWallJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setConnectionWallJson(json) catch |err| {
            std.log.warn("Velvet setConnectionWallJson failed: {}", .{err});
            return;
        };
        self.frame_status |= 1;
    }

    pub fn pollNavSound(self: *VelvetEngine) i32 {
        return @intFromEnum(self.state.pollNavSound());
    }

    pub fn pollCommand(self: *VelvetEngine) ?[:0]u8 {
        return self.state.popCommand();
    }

    pub fn uploadTextureRgba(self: *VelvetEngine, key: []const u8, width: i32, height: i32, rgba: []const u8) void {
        _ = self.tryUploadTextureRgba(key, width, height, rgba);
    }

    pub fn tryUploadTextureRgba(self: *VelvetEngine, key: []const u8, width: i32, height: i32, rgba: []const u8) bool {
        // Even a failed upload may have evicted an older texture first.
        self.retained = null;
        self.renderer.uploadTextureRgba(key, width, height, rgba) catch |err| {
            std.log.warn("Velvet uploadTextureRgba failed: {}", .{err});
            return false;
        };
        return true;
    }

    /// Returns `0` on success, `1` on permanent format/GL rejection (caller should
    /// disable compressed artwork for the session), or `2` on transient/budget failure.
    pub fn tryUploadTextureCompressed(
        self: *VelvetEngine,
        key: []const u8,
        width: i32,
        height: i32,
        gl_format: i32,
        levels: i32,
        data: []const u8,
    ) i32 {
        self.retained = null;
        self.renderer.uploadTextureCompressed(key, width, height, gl_format, levels, data) catch |err| {
            std.log.warn("Velvet uploadTextureCompressed failed: {}", .{err});
            return switch (err) {
                error.UnsupportedCompressedFormat,
                error.GlCompressedUploadFailed,
                => 1,
                else => 2,
            };
        };
        return 0;
    }

    pub fn compressedArtFormats(self: *const VelvetEngine) i32 {
        return self.renderer.compressedArtFormats();
    }
};

const FrameTelemetry = struct {
    const window = 120;
    frames: [window]u64 = undefined,
    count: usize = 0,
    seconds: f32 = 0,
    update_ns: u64 = 0,
    layout_ns: u64 = 0,
    render_ns: u64 = 0,
    draws: usize = 0,
    text_draws: usize = 0,

    fn record(self: *FrameTelemetry, dt: f32, update: u64, layout: u64, render: u64, renderer: *const render_mod.GlesRenderer) void {
        self.frames[self.count] = update + layout + render;
        self.count += 1;
        // Preserve real wall-clock dt (up to 1 s) so 4 Hz low-rate windows report ~4.0 fps instead of 10.0.
        self.seconds += std.math.clamp(dt, 0.0, 1.0);
        self.update_ns += update;
        self.layout_ns += layout;
        self.render_ns += render;
        self.draws += renderer.draws;
        self.text_draws += renderer.text_draws;
        if (self.count < window and self.seconds < 2.0) return;

        const samples = self.frames[0..self.count];
        std.mem.sort(u64, samples, {}, std.sort.asc(u64));
        const n: f64 = @floatFromInt(self.count);
        std.log.scoped(.VelvetPerf).info(
            "fps={d:.1} frame_ms={d:.2}/{d:.2} (p50/p95) upd/lay/ren={d:.2}/{d:.2}/{d:.2} draws={d} text_draws={d} vram_mb={d:.1} textures={d}",
            .{
                n / @max(@as(f64, self.seconds), 0.001),
                render_mod.nsToMs(samples[(self.count - 1) / 2]),
                render_mod.nsToMs(samples[(self.count * 95 + 99) / 100 - 1]),
                render_mod.nsToMs(self.update_ns) / n,
                render_mod.nsToMs(self.layout_ns) / n,
                render_mod.nsToMs(self.render_ns) / n,
                self.draws / self.count,
                self.text_draws / self.count,
                @as(f64, @floatFromInt(renderer.textures.total_vram_bytes)) / (1024.0 * 1024.0),
                renderer.textures.texture_count,
            },
        );
        self.* = .{};
    }
};

// =============================================================================
// Lifecycle entry points invoked by `jni.zig`
// =============================================================================
var global_engine: ?*VelvetEngine = null;

pub fn getGlobal() ?*VelvetEngine {
    return global_engine;
}

pub export fn velvet_set_shader_cache_dir(dir: ?[*:0]const u8) callconv(.C) void {
    const ptr = dir orelse {
        render_mod.shaders.setCacheDir("");
        return;
    };
    render_mod.shaders.setCacheDir(std.mem.span(ptr));
}

pub export fn velvet_init(width: i32, height: i32) callconv(.C) i32 {
    if (global_engine) |eng| {
        // Re-init on a live engine = new EGL context.
        eng.recreateGl(width, height) catch {
            eng.deinitEx(false);
            global_engine = null;
            return -1;
        };
        return 0;
    }
    global_engine = VelvetEngine.init(std.heap.c_allocator, width, height) catch return -1;
    return 0;
}

pub export fn velvet_resize(width: i32, height: i32) callconv(.C) void {
    if (global_engine) |eng| eng.resize(width, height);
}

pub export fn velvet_frame(dt_seconds: f32) callconv(.C) void {
    if (global_engine) |eng| eng.frame(dt_seconds);
}

pub export fn velvet_on_dpad(action_code: i32) callconv(.C) void {
    if (global_engine) |eng| eng.onDpad(action_code);
}

pub export fn velvet_on_dpad_ex(action_code: i32, is_repeat: bool) callconv(.C) void {
    if (global_engine) |eng| eng.onDpadRepeat(action_code, is_repeat);
}

pub export fn velvet_on_seek_input(direction: i32, is_repeat: bool) callconv(.C) void {
    if (global_engine) |eng| eng.onSeekInput(direction, is_repeat);
}

pub export fn velvet_remote_skip_segment(
    playback_id_ptr: [*]const u8,
    playback_id_len: usize,
    offer_id_ptr: [*]const u8,
    offer_id_len: usize,
) callconv(.C) i32 {
    if (global_engine) |eng| {
        const pid = playback_id_ptr[0..playback_id_len];
        const oid = offer_id_ptr[0..offer_id_len];
        return if (eng.remoteSkipSegment(pid, oid)) 1 else 0;
    }
    return 0;
}

pub export fn velvet_destroy() callconv(.C) void {
    if (global_engine) |eng| {
        eng.deinit();
        global_engine = null;
    }
}
