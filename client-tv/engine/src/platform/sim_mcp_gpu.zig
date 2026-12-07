//! Headless EGL entry for `velvet-sim --mcp` / `--ndjson`.
//! Host `velvet-sim` only. CPU tests never import this file, so they do not link EGL.
const std = @import("std");
const kiln = @import("kiln");
const engine_mod = @import("engine.zig");
const sim = @import("sim.zig");
const mcp = @import("sim_mcp.zig");

const png = kiln.headless.png;

const GpuHost = struct {
    allocator: std.mem.Allocator,
    headless: sim.EglHeadless,
    eng: *engine_mod.VelvetEngine,

    fn bridge(self: *GpuHost) mcp.GpuBridge {
        return .{
            .ctx = self,
            .render = render,
            .resize = resize,
            .read_rgba = readRgba,
            .probe = probe,
            .stats = stats,
            .deinit = destroy,
        };
    }

    fn render(ctx: *anyopaque, cmds: kiln.layout.clay.c.Clay_RenderCommandArray) void {
        const self: *GpuHost = @ptrCast(@alignCast(ctx));
        self.headless.bind();
        const app = &self.eng.state;
        self.eng.renderer.render(cmds, app.playback.active or app.trailer_surface_ready, app.elapsed_secs);
        self.forwardArt();
    }

    fn forwardArt(self: *GpuHost) void {
        while (self.eng.renderer.textures.popPendingLoad()) |art_key| {
            defer self.eng.allocator.free(art_key);
            var buf: [1024]u8 = undefined;
            var fbs: std.Io.Writer = .fixed(&buf);
            fbs.writeAll("{\"cmd\":\"load_art\",\"key\":") catch continue;
            std.json.Stringify.encodeJsonString(art_key, .{}, &fbs) catch continue;
            fbs.writeAll("}") catch continue;
            self.eng.state.pushCommand(fbs.buffered());
        }
    }

    fn resize(ctx: *anyopaque, width: i32, height: i32) anyerror!void {
        const self: *GpuHost = @ptrCast(@alignCast(ctx));
        try self.headless.resize(width, height);
        self.headless.bind();
        self.eng.resize(self.headless.width, self.headless.height);
    }

    fn readRgba(ctx: *anyopaque, allocator: std.mem.Allocator) anyerror!mcp.RgbaShot {
        const self: *GpuHost = @ptrCast(@alignCast(ctx));
        self.headless.bind();
        const rgba = try png.readFramebufferRgba(allocator, self.headless.fbo, self.headless.width, self.headless.height);
        return .{ .rgba = rgba, .width = self.headless.width, .height = self.headless.height };
    }

    fn probe(ctx: *anyopaque, x: i32, y: i32) [4]u8 {
        const self: *GpuHost = @ptrCast(@alignCast(ctx));
        return png.probePixel(self.headless.fbo, self.headless.width, self.headless.height, x, y);
    }

    fn stats(ctx: *anyopaque) mcp.GpuStats {
        const self: *GpuHost = @ptrCast(@alignCast(ctx));
        return .{
            .draws = self.eng.renderer.draws,
            .text_draws = self.eng.renderer.text_draws,
            .vram_bytes = self.eng.renderer.textures.totalVramBytes(),
        };
    }

    fn destroy(ctx: *anyopaque) void {
        const self: *GpuHost = @ptrCast(@alignCast(ctx));
        self.eng.deinit();
        self.headless.deinit();
    }
};

pub fn main(init: std.process.Init) !void {
    const allocator = std.heap.c_allocator;
    const args = try init.minimal.args.toSlice(init.arena.allocator());
    var mcp_mode = false;
    var ndjson = false;
    var output_dir: ?[]const u8 = null;
    var i: usize = 1;
    while (i < args.len) : (i += 1) {
        if (std.mem.eql(u8, args[i], "--mcp")) {
            mcp_mode = true;
        } else if (std.mem.eql(u8, args[i], "--ndjson")) {
            ndjson = true;
        } else if (std.mem.eql(u8, args[i], "--output-dir")) {
            if (i + 1 >= args.len) return error.MissingOutputDirectory;
            i += 1;
            output_dir = args[i];
        }
    }
    if (output_dir) |dir| try std.Io.Dir.cwd().createDirPath(init.io, dir);

    var host = GpuHost{
        .allocator = allocator,
        .headless = try sim.EglHeadless.init(.{ .width = sim.SIM_W, .height = sim.SIM_H }),
        .eng = undefined,
    };
    host.eng = engine_mod.VelvetEngine.init(allocator, sim.SIM_W, sim.SIM_H) catch |err| {
        host.headless.deinit();
        return err;
    };
    host.eng.state.setReducedMotion(true);
    host.eng.state.clock.setFixed(20, 42);

    const session = mcp.Session.initWithGpu(allocator, output_dir, host.bridge(), &host.eng.state, host.eng.ui) catch |err| {
        host.eng.deinit();
        host.headless.deinit();
        return err;
    };
    defer session.deinit();
    if (ndjson and !mcp_mode) try session.runNdjson() else try session.runMcp();
}
