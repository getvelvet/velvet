const std = @import("std");
const core = @import("../core/core.zig");
const ui_mod = @import("../ui/ui.zig");
const render_mod = @import("../render/render.zig");

/// Integrates the 3 decoupled layers (`core` + `ui` + `render`) into one TV engine instance.
pub const VelvetEngine = struct {
    allocator: std.mem.Allocator,
    state: core.AppState,
    renderer: *render_mod.GlesRenderer,
    ui: *ui_mod.VelvetUi,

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

    /// Android EGL context loss / sleep-wake / HDR switch: rebuild Clay + GL resources for the new
    /// context while preserving all app state (screen, focus, feeds, series). GL names from the lost
    /// context are never deleted (they may alias objects of the new context). Textures re-stream
    /// through `load_art` as cards draw.
    pub fn recreateGl(self: *VelvetEngine, width: i32, height: i32) !void {
        self.ui.deinit();
        self.renderer.deinitEx(false);
        const gfx = try createGfx(self.allocator, width, height);
        self.renderer = gfx.renderer;
        self.ui = gfx.ui;
    }

    pub fn deinit(self: *VelvetEngine) void {
        self.ui.deinit();
        self.renderer.deinit();
        self.state.deinit();
        self.allocator.destroy(self);
    }

    pub fn resize(self: *VelvetEngine, width: i32, height: i32) void {
        self.renderer.resize(width, height);
    }

    pub fn frame(self: *VelvetEngine, dt_seconds: f32) void {
        self.state.update(dt_seconds);
        const cmds = self.ui.layout(&self.state);
        // Clear alpha to 0.0 when native Media3 SurfaceView video (feature OR instant trailer) is active underneath
        self.renderer.render(cmds, self.state.playback.active or self.state.trailer_surface_ready);
        // Forward any missing/evicted artwork texture requests to the platform shell
        while (self.renderer.textures.popPendingLoad()) |art_key| {
            defer self.allocator.free(art_key);
            var buf: [1024]u8 = undefined;
            var fbs = std.io.fixedBufferStream(&buf);
            const w = fbs.writer();
            if (w.writeAll("{\"cmd\":\"load_art\",\"key\":")) |_| {
                if (std.json.encodeJsonString(art_key, .{}, w)) |_| {
                    if (w.writeAll("}")) |_| {
                        self.state.pushCommand(fbs.getWritten());
                    } else |_| {}
                } else |_| {}
            } else |_| {}
        }
    }

    pub fn onDpad(self: *VelvetEngine, action_code: i32) void {
        if (core.DpadAction.fromCode(action_code)) |action| {
            self.state.onDpad(action);
        }
    }

    pub fn setHomeJson(self: *VelvetEngine, json: []const u8) void {
        self.state.setHomeJson(json) catch |err| {
            std.log.warn("Velvet setHomeJson failed: {}", .{err});
        };
    }

    pub fn setStreamsJson(self: *VelvetEngine, json: []const u8) void {
        self.state.setStreamsJson(json) catch |err| {
            std.log.warn("Velvet setStreamsJson failed: {}", .{err});
        };
    }

    pub fn setFeedJson(self: *VelvetEngine, json: []const u8, append: bool) void {
        self.state.setFeedJson(json, append) catch |err| {
            std.log.warn("Velvet setFeedJson failed: {}", .{err});
        };
    }

    pub fn setDiscoveryJson(self: *VelvetEngine, json: []const u8) void {
        self.state.setDiscoveryJson(json) catch |err| {
            std.log.warn("Velvet setDiscoveryJson failed: {}", .{err});
        };
    }

    pub fn setSeriesJson(self: *VelvetEngine, json: []const u8) void {
        self.state.setSeriesJson(json) catch |err| {
            std.log.warn("Velvet setSeriesJson failed: {}", .{err});
        };
    }

    pub fn setPairingJson(self: *VelvetEngine, json: []const u8) void {
        self.state.setPairingJson(json) catch |err| {
            std.log.warn("Velvet setPairingJson failed: {}", .{err});
        };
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
        self.state.setPlaybackState(playing, paused, pos_secs, dur_secs, title, badge);
    }

    pub fn setSubtitleSettings(
        self: *VelvetEngine,
        style: []const u8,
        size: []const u8,
        stream_styling: []const u8,
    ) void {
        self.state.setSubtitleSettings(style, size, stream_styling);
    }

    pub fn pollCommand(self: *VelvetEngine) ?[]u8 {
        return self.state.popCommand();
    }

    pub fn uploadTextureRgba(self: *VelvetEngine, key: []const u8, width: i32, height: i32, rgba: []const u8) void {
        self.renderer.uploadTextureRgba(key, width, height, rgba) catch |err| {
            std.log.warn("Velvet uploadTextureRgba failed: {}", .{err});
        };
    }
};

// =============================================================================
// Plain-C ABI Exports (`velvet_*`) for headless/non-Android embedders
// =============================================================================
var global_engine: ?*VelvetEngine = null;
// 4 KB: play_stream commands carry long signed Debrid URLs.
var c_poll_buf: [4096]u8 = undefined;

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
        // Re-init on a live engine = new EGL context: keep app state, rebuild GL + Clay only.
        eng.recreateGl(width, height) catch {
            eng.state.deinit();
            eng.allocator.destroy(eng);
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

pub export fn velvet_set_home_json(json: ?[*:0]const u8) callconv(.C) void {
    const eng = global_engine orelse return;
    const ptr = json orelse return;
    eng.setHomeJson(std.mem.span(ptr));
}

pub export fn velvet_set_streams_json(json: ?[*:0]const u8) callconv(.C) void {
    const eng = global_engine orelse return;
    const ptr = json orelse return;
    eng.setStreamsJson(std.mem.span(ptr));
}

pub export fn velvet_set_feed_json(json: ?[*:0]const u8, append: u8) callconv(.C) void {
    const eng = global_engine orelse return;
    const ptr = json orelse return;
    eng.setFeedJson(std.mem.span(ptr), append != 0);
}

pub export fn velvet_set_discovery_json(json: ?[*:0]const u8) callconv(.C) void {
    const eng = global_engine orelse return;
    const ptr = json orelse return;
    eng.setDiscoveryJson(std.mem.span(ptr));
}

pub export fn velvet_set_series_json(json: ?[*:0]const u8) callconv(.C) void {
    const eng = global_engine orelse return;
    const ptr = json orelse return;
    eng.setSeriesJson(std.mem.span(ptr));
}

pub export fn velvet_set_pairing_json(json: ?[*:0]const u8) callconv(.C) void {
    const eng = global_engine orelse return;
    const ptr = json orelse return;
    eng.setPairingJson(std.mem.span(ptr));
}

pub export fn velvet_set_playback_state(
    playing: u8,
    paused: u8,
    pos_secs: f32,
    dur_secs: f32,
    title: ?[*:0]const u8,
    badge: ?[*:0]const u8,
) callconv(.C) void {
    const eng = global_engine orelse return;
    const t = if (title) |p| std.mem.span(p) else "";
    const b = if (badge) |p| std.mem.span(p) else "";
    eng.setPlaybackState(playing != 0, paused != 0, pos_secs, dur_secs, t, b);
}

pub export fn velvet_set_subtitle_settings(
    style: ?[*:0]const u8,
    size: ?[*:0]const u8,
    stream_styling: ?[*:0]const u8,
) callconv(.C) void {
    const eng = global_engine orelse return;
    const st = if (style) |p| std.mem.span(p) else "";
    const sz = if (size) |p| std.mem.span(p) else "";
    const ss = if (stream_styling) |p| std.mem.span(p) else "";
    eng.setSubtitleSettings(st, sz, ss);
}

pub export fn velvet_poll_command() callconv(.C) ?[*:0]const u8 {
    const eng = global_engine orelse return null;
    const cmd = eng.pollCommand() orelse return null;
    defer eng.allocator.free(cmd);
    const n = @min(cmd.len, c_poll_buf.len - 1);
    @memcpy(c_poll_buf[0..n], cmd[0..n]);
    c_poll_buf[n] = 0;
    return @ptrCast(&c_poll_buf);
}

pub export fn velvet_upload_texture_rgba(
    key: ?[*:0]const u8,
    width: i32,
    height: i32,
    rgba: ?[*]const u8,
    rgba_len: usize,
) callconv(.C) void {
    const eng = global_engine orelse return;
    const kptr = key orelse return;
    const rptr = rgba orelse return;
    eng.uploadTextureRgba(std.mem.span(kptr), width, height, rptr[0..rgba_len]);
}

pub export fn velvet_destroy() callconv(.C) void {
    if (global_engine) |eng| {
        eng.deinit();
        global_engine = null;
    }
}
