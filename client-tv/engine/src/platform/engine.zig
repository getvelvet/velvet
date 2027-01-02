const std = @import("std");
const is_android = @import("builtin").abi.isAndroid();
const core = @import("../core/core.zig");
const ui_mod = @import("../ui/ui.zig");
const render_mod = @import("../render/render.zig");
const kiln_loop = @import("kiln-core").loop;

/// Integrates the 3 decoupled layers (`core` + `ui` + `render`) into one TV engine instance.
pub const VelvetEngine = struct {
    allocator: std.mem.Allocator,
    state: core.AppState,
    renderer: *render_mod.GlesRenderer,
    ui: *ui_mod.VelvetUi,
    pacer: kiln_loop.FramePacer = .{},
    frame_status: i32 = 0,
    perf: if (is_android) kiln_loop.FrameTelemetry else void = if (is_android) .{} else {},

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

        fn hash(self: StableFrame) u64 {
            var h = std.hash.Wyhash.init(0x5645_4C56_4554_4652); // "VELVETFR"
            h.update(&.{
                @intCast(@backingInt(self.section)),
                @intCast(@backingInt(self.screen)),
                @intFromBool(self.caret_lit),
                self.hour,
                self.minute,
                self.month,
                self.day,
                self.wday,
            });
            h.update(std.mem.asBytes(&self.year));
            h.update(std.mem.asBytes(&self.utc_offset_secs));
            return h.final();
        }
    };

    /// All external writers of visual state must invalidate before touching it,
    /// including before replacing data borrowed by the retained render list.
    pub fn mutableState(self: *VelvetEngine) *core.AppState {
        self.pacer.invalidate();
        return &self.state;
    }

    fn createGfx(allocator: std.mem.Allocator, width: i32, height: i32) !Gfx {
        const timer = core.clock.Stopwatch.start();
        defer std.log.info("Velvet GL init (atlas + shaders + Clay) {d:.1} ms", .{render_mod.nsToMs(timer.read())});
        const renderer = try render_mod.GlesRenderer.init(allocator, width, height);
        errdefer renderer.deinit();
        const ui = try ui_mod.VelvetUi.init(allocator, renderer.text_atlas);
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
        self.pacer = .{};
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
        self.pacer.invalidate();
        self.pacer.status.transparent_idle = false;
    }

    pub fn frame(self: *VelvetEngine, dt_seconds: f32) void {
        var timer: ?core.clock.Stopwatch = if (is_android and !self.pacer.status.transparent_idle) core.clock.Stopwatch.start() else null;
        // When waking out of a 4 Hz low-rate idle tick, the shell preserves wall time since the
        // previous tick (up to ~0.25 s). Keep animation springs on a normal 1/60 s first step so
        // focus/scroll never visibly jumps on input, while wall-clock timers still see real time.
        const max_motion_dt: f32 = if (self.pacer.was_low_rate) 1.0 / 60.0 else 0.1;
        self.state.updateWithMotionCap(dt_seconds, max_motion_dt);
        const moving = self.state.needsNextFrame();
        const ticking = !moving and (self.state.wantsLowRateFrames() or (!self.state.transparentPlayback() and self.renderer.textures.has_unloaded_art));
        const stable_key: ?u64 = if (StableFrame.capture(&self.state, moving, ticking)) |sf| sf.hash() else null;
        const update_ns = if (timer) |*t| t.lap() else 0;
        var replayed = false;
        const transparent_idle = self.state.transparentPlayback();
        if (transparent_idle) {
            // GLSurfaceView always calls eglSwapBuffers() after onDrawFrame(), so every
            // back buffer swapped while transparent must be cleared to (0, 0, 0, 0) or
            // stale triple-buffered overlay frames (tray / Up Next / OSD) will reappear.
            self.renderer.clear(true);
        } else {
            // When a settled screen has still-missing art, replay retained frames between
            // periodic monotonic retry windows (even under low-rate 4 Hz or reduced_motion).
            const retry_due = self.renderer.textures.retryDue(self.state.elapsed_secs);
            // The pacer key covers state; the renderer covers GPU resources (texture churn,
            // dynamic content, no frame yet) so a stale retained frame can never be replayed.
            replayed = self.pacer.canReplay(stable_key, retry_due or !self.renderer.canReplayRetained());
            const cmds = if (replayed) null else self.ui.layout(&self.state);
            const layout_ns = if (timer) |*t| t.lap() else 0;
            if (cmds) |list| {
                self.renderer.render(list, self.state.playback.active or self.state.trailer_surface_ready, self.state.elapsed_secs);
            } else {
                self.renderer.replayStable(self.state.elapsed_secs);
            }
            if (is_android) {
                if (timer) |*t| {
                    if (self.perf.record(dt_seconds, update_ns, layout_ns, t.read(), self.renderer.draws, self.renderer.text_draws)) |s| {
                        std.log.scoped(.VelvetPerf).info(
                            "fps={d:.1} frame_ms={d:.2}/{d:.2} (p50/p95) upd/lay/ren={d:.2}/{d:.2}/{d:.2} draws={d} text_draws={d} vram_mb={d:.1} textures={d}",
                            .{
                                s.fps,
                                s.p50_ms,
                                s.p95_ms,
                                s.update_ms,
                                s.layout_ms,
                                s.render_ms,
                                s.avg_draws,
                                s.avg_text_draws,
                                @as(f64, @floatFromInt(self.renderer.textures.totalVramBytes())) / (1024.0 * 1024.0),
                                self.renderer.textures.textureCount(),
                            },
                        );
                    }
                }
            }
        }
        self.forwardArtRequests();
        self.finishFrame(replayed, stable_key, moving, ticking, transparent_idle, self.renderer.animated_halo);
    }

    /// Commit the same pacing decision after either a GLES frame or a CPU layout step.
    pub inline fn finishFrame(
        self: *VelvetEngine,
        replayed: bool,
        stable_key: ?u64,
        moving: bool,
        ticking: bool,
        transparent_idle: bool,
        animated_halo: bool,
    ) void {
        const wants_low_rate = ticking or (!transparent_idle and animated_halo);
        var status = self.pacer.finishFrame(
            replayed,
            stable_key,
            moving,
            wants_low_rate,
            self.state.commands.items.len != 0,
            transparent_idle,
        );
        // Preserve low-rate ticking for pending feed/series deadlines even while playback overlay is transparent.
        if (transparent_idle and !moving and ticking) {
            status.low_rate = true;
            self.pacer.status.low_rate = true;
            self.pacer.was_low_rate = true;
        }
        self.frame_status = status.toMask();
    }

    fn forwardArtRequests(self: *VelvetEngine) void {
        while (self.renderer.textures.popPendingLoad()) |art_key| {
            defer self.allocator.free(art_key);
            var buf: [1024]u8 = undefined;
            var fbs: std.Io.Writer = .fixed(&buf);
            const w = &fbs;
            w.writeAll("{\"cmd\":\"load_art\",\"key\":") catch continue;
            std.json.Stringify.encodeJsonString(art_key, .{}, w) catch continue;
            w.writeAll("}") catch continue;
            self.state.pushCommand(fbs.buffered());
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
        self.setHomeJsonWithOrigin(json, false);
    }

    pub fn setHomeJsonWithOrigin(self: *VelvetEngine, json: []const u8, cached: bool) void {
        self.mutableState().setHomeJsonWithOrigin(json, cached) catch |err| {
            std.log.warn("Velvet setHomeJson failed: {}", .{err});
        };
    }

    pub fn setStreamsJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setStreamsJson(json) catch |err| {
            std.log.warn("Velvet setStreamsJson failed: {}", .{err});
        };
    }

    /// The simulator's own pages, which always answer the newest request.
    pub fn setFeedJson(self: *VelvetEngine, json: []const u8, append: bool) void {
        self.answerFeed(json, append, self.mutableState().feed_gen);
    }

    /// `gen` is the one the answered `load_feed` carried.
    pub fn answerFeed(self: *VelvetEngine, json: []const u8, append: bool, gen: u32) void {
        self.mutableState().answerFeed(json, append, gen) catch |err| {
            std.log.warn("Velvet answerFeed failed: {}", .{err});
        };
    }

    pub fn setDiscoveryJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setDiscoveryJson(json) catch |err| {
            std.log.warn("Velvet setDiscoveryJson failed: {}", .{err});
        };
    }

    pub fn setLibraryFacetsJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setLibraryFacetsJson(json) catch |err| {
            std.log.warn("Velvet setLibraryFacetsJson failed: {}", .{err});
        };
    }

    /// The folder behind a `collection:*` card. `gen` is the one the answered `load_collection` carried.
    pub fn setCollectionJson(self: *VelvetEngine, json: []const u8, gen: u32) void {
        self.mutableState().answerCollection(json, gen) catch |err| {
            std.log.warn("Velvet setCollectionJson failed: {}", .{err});
        };
    }

    /// A detail body with the `extras` a `load_extras` asked for.
    pub fn setExtrasJson(self: *VelvetEngine, json: []const u8, gen: u32) void {
        self.mutableState().answerExtras(json, gen) catch |err| {
            std.log.warn("Velvet setExtrasJson failed: {}", .{err});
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

    pub fn setServiceStatusJson(self: *VelvetEngine, json: []const u8) void {
        self.mutableState().setServiceStatusJson(json);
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
        return @backingInt(self.state.pollNavSound());
    }

    pub fn pollCommand(self: *VelvetEngine) ?[:0]u8 {
        return self.state.popCommand();
    }

    pub fn uploadTextureRgba(self: *VelvetEngine, key: []const u8, width: i32, height: i32, rgba: []const u8) void {
        _ = self.tryUploadTextureRgba(key, width, height, rgba);
    }

    pub fn tryUploadTextureRgba(self: *VelvetEngine, key: []const u8, width: i32, height: i32, rgba: []const u8) bool {
        // Even a failed upload may have evicted an older texture first.
        self.pacer.invalidate();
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
        self.pacer.invalidate();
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

// =============================================================================
// Lifecycle entry points invoked by `jni.zig`
// =============================================================================
var global_engine: ?*VelvetEngine = null;

pub fn getGlobal() ?*VelvetEngine {
    return global_engine;
}

// CPU layout tests import the engine setters without linking the GLES lifecycle entry points.
comptime {
    if (!@import("builtin").is_test) {
        for (.{
            "velvet_set_shader_cache_dir",
            "velvet_init",
            "velvet_resize",
            "velvet_frame",
            "velvet_on_dpad",
            "velvet_on_dpad_ex",
            "velvet_on_seek_input",
            "velvet_remote_skip_segment",
            "velvet_destroy",
        }) |name| @export(&@field(@This(), name), .{ .name = name });
    }
}

pub fn velvet_set_shader_cache_dir(dir: ?[*:0]const u8) callconv(.c) void {
    const ptr = dir orelse {
        render_mod.shaders.setCacheDir("");
        return;
    };
    render_mod.shaders.setCacheDir(std.mem.span(ptr));
}

pub fn velvet_init(width: i32, height: i32) callconv(.c) i32 {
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

pub fn velvet_resize(width: i32, height: i32) callconv(.c) void {
    if (global_engine) |eng| eng.resize(width, height);
}

pub fn velvet_frame(dt_seconds: f32) callconv(.c) void {
    if (global_engine) |eng| eng.frame(dt_seconds);
}

pub fn velvet_on_dpad(action_code: i32) callconv(.c) void {
    if (global_engine) |eng| eng.onDpad(action_code);
}

pub fn velvet_on_dpad_ex(action_code: i32, is_repeat: bool) callconv(.c) void {
    if (global_engine) |eng| eng.onDpadRepeat(action_code, is_repeat);
}

pub fn velvet_on_seek_input(direction: i32, is_repeat: bool) callconv(.c) void {
    if (global_engine) |eng| eng.onSeekInput(direction, is_repeat);
}

pub fn velvet_remote_skip_segment(
    playback_id_ptr: [*]const u8,
    playback_id_len: usize,
    offer_id_ptr: [*]const u8,
    offer_id_len: usize,
) callconv(.c) i32 {
    if (global_engine) |eng| {
        const pid = playback_id_ptr[0..playback_id_len];
        const oid = offer_id_ptr[0..offer_id_len];
        return if (eng.remoteSkipSegment(pid, oid)) 1 else 0;
    }
    return 0;
}

pub fn velvet_destroy() callconv(.c) void {
    if (global_engine) |eng| {
        eng.deinit();
        global_engine = null;
    }
}
