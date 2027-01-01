//! Host-only `velvet-sim --mcp` / `--ndjson` driver.
//!
//! Speaks stdio JSON-RPC 2.0 through `kiln-agent`'s in-process `McpServer`
//! (`Transport.in_process`). `LiveSocketServer` is intentionally unused
//! (upstream RC bug 0xBreadguy/kiln#37).
//!
//! Built-in Kiln tools ride `AgentSession`. `kiln_snapshot`'s MCP schema says
//! `probes` while `session.zig` parses `probe` (0xBreadguy/kiln#36); NDJSON
//! lines are normalized before dispatch.
//!
//! This file is compiled into host `velvet-sim` and host `zig build test` only.
//! It does not import `kiln-behaviors`. Android and Wasm never import this file,
//! so they never import `kiln-agent` or `kiln.headless.png`.
const std = @import("std");
const kiln = @import("kiln");
const kiln_agent = @import("kiln-agent");
const core = @import("../core/core.zig");
const text = @import("../render/text.zig");
const ui_mod = @import("../ui/ui.zig");
const sim = @import("sim.zig");

const clay = kiln.layout.clay;
const semantics = kiln.layout.semantics;
const session_mod = kiln.headless.session;
const png = kiln.headless.png;
const cursor_mod = kiln.json.cursor;

const CLEAR = [4]f32{ 10.0 / 255.0, 9.0 / 255.0, 8.0 / 255.0, 1.0 };
const MAX_SETTLE: u64 = 600;

pub const RgbaShot = struct {
    rgba: []u8,
    width: i32,
    height: i32,
};

pub const GpuStats = struct {
    draws: usize = 0,
    text_draws: usize = 0,
    vram_bytes: usize = 0,
};

/// GPU hooks implemented by `sim_mcp_gpu.zig`. CPU tests leave this null so the
/// unit tests never reference EGL or `glReadPixels`.
pub const GpuBridge = struct {
    ctx: *anyopaque,
    render: *const fn (ctx: *anyopaque, cmds: clay.c.Clay_RenderCommandArray) void,
    resize: *const fn (ctx: *anyopaque, width: i32, height: i32) anyerror!void,
    read_rgba: *const fn (ctx: *anyopaque, allocator: std.mem.Allocator) anyerror!RgbaShot,
    probe: *const fn (ctx: *anyopaque, x: i32, y: i32) [4]u8,
    stats: *const fn (ctx: *anyopaque) GpuStats,
    deinit: *const fn (ctx: *anyopaque) void,
};

pub const Session = struct {
    allocator: std.mem.Allocator,
    app: *core.AppState,
    ui: *ui_mod.VelvetUi,
    owns_cpu: bool,
    cpu_atlas: ?*text.TextAtlas,
    agent: session_mod.AgentSession,
    output_dir: std.Io.Dir,
    width: i32,
    height: i32,
    dpr: f32,
    gpu: ?GpuBridge,
    last_draws: usize = 0,
    last_text_draws: usize = 0,
    last_vram: usize = 0,
    frame_status: i32 = 0,

    pub fn initCpu(allocator: std.mem.Allocator, output_dir: ?[]const u8) !*Session {
        const app = try allocator.create(core.AppState);
        errdefer allocator.destroy(app);
        app.* = core.AppState.init(allocator);
        errdefer app.deinit();
        app.setReducedMotion(true);
        app.clock.setFixed(20, 42);

        const atlas = try text.initAtlas(allocator, false, false);
        errdefer atlas.deinitEx(false);
        const ui = try ui_mod.VelvetUi.init(allocator, atlas);
        errdefer ui.deinit();

        return initRest(allocator, output_dir, app, ui, true, atlas, null);
    }

    pub fn initWithGpu(
        allocator: std.mem.Allocator,
        output_dir: ?[]const u8,
        bridge: GpuBridge,
        app: *core.AppState,
        ui: *ui_mod.VelvetUi,
    ) !*Session {
        return initRest(allocator, output_dir, app, ui, false, null, bridge);
    }

    fn initRest(
        allocator: std.mem.Allocator,
        output_dir: ?[]const u8,
        app: *core.AppState,
        ui: *ui_mod.VelvetUi,
        owns_cpu: bool,
        atlas: ?*text.TextAtlas,
        gpu: ?GpuBridge,
    ) !*Session {
        const dir = try pinOutputDir(output_dir);
        errdefer dir.close(io());
        const self = try allocator.create(Session);
        errdefer allocator.destroy(self);
        self.* = .{
            .allocator = allocator,
            .app = app,
            .ui = ui,
            .owns_cpu = owns_cpu,
            .cpu_atlas = atlas,
            .agent = undefined,
            .output_dir = dir,
            .width = sim.SIM_W,
            .height = sim.SIM_H,
            .dpr = 1,
            .gpu = gpu,
        };
        const clock = kiln.headless.clock.VirtualClock.init(60, 1, 0x5645_4C56_4554_0003);
        self.agent = session_mod.AgentSession.init(allocator, ui.ctx, clock, .{
            .ctx = self,
            .update = updateCb,
            .layout = layoutCb,
        });
        return self;
    }

    pub fn deinit(self: *Session) void {
        const allocator = self.allocator;
        self.agent.deinit();
        if (self.gpu) |gpu| gpu.deinit(gpu.ctx);
        if (self.owns_cpu) {
            self.ui.deinit();
            if (self.cpu_atlas) |atlas| atlas.deinitEx(false);
            self.app.deinit();
            allocator.destroy(self.app);
        }
        self.output_dir.close(io());
        allocator.destroy(self);
    }

    pub fn customTools(self: *Session) [3]kiln_agent.mcp.CustomTool {
        return .{
            .{
                .name = "velvet_dpad",
                .description = "Dispatch one Velvet D-pad action, advance frames, and return focus, screen, and sanitized host commands.",
                .input_schema = DPAD_SCHEMA,
                .ctx = self,
                .handler = onDpad,
            },
            .{
                .name = "velvet_load_fixture",
                .description = "Load a synthetic Velvet screen fixture with a deterministic wall clock.",
                .input_schema = FIXTURE_SCHEMA,
                .ctx = self,
                .handler = onLoadFixture,
            },
            .{
                .name = "velvet_state",
                .description = "Return sanitized Velvet telemetry. Pairing codes, tokens, and URLs are never included.",
                .input_schema = "{\"type\":\"object\",\"properties\":{}}",
                .ctx = self,
                .handler = onState,
            },
        };
    }

    pub fn runMcp(self: *Session) !void {
        const tools = self.customTools();
        var server = kiln_agent.mcp.McpServer.init(self.allocator, .{
            .server_name = "velvet-sim",
            .server_version = "1.0.0",
            .transport = .{ .in_process = .{ .ctx = self, .handle = handleNdjson } },
            .custom_tools = &tools,
        });
        try server.runStdio();
    }

    pub fn runNdjson(self: *Session) !void {
        const threaded = io();
        var in_buf: [16 * 1024]u8 = undefined;
        var out_buf: [16 * 1024]u8 = undefined;
        var in_r = std.Io.File.stdin().readerStreaming(threaded, &in_buf);
        var out_w = std.Io.File.stdout().writerStreaming(threaded, &out_buf);
        const stdin = &in_r.interface;
        const stdout = &out_w.interface;
        var line_w: std.Io.Writer.Allocating = .init(self.allocator);
        defer line_w.deinit();
        while (true) {
            line_w.clearRetainingCapacity();
            var eof = false;
            if (stdin.streamDelimiterLimit(&line_w.writer, '\n', .limited(kiln_agent.mcp.MAX_LINE_BYTES + 1))) |_| {
                _ = stdin.takeByte() catch |err| switch (err) {
                    error.EndOfStream => eof = true,
                    error.ReadFailed => return error.ReadFailed,
                };
                if (eof and line_w.written().len == 0) break;
                const trimmed = std.mem.trim(u8, line_w.written(), " \t\r\n");
                if (trimmed.len > 0) {
                    handleNdjson(self, trimmed, stdout) catch |err| switch (err) {
                        error.WriteFailed => return error.WriteFailed,
                        else => try session_mod.writeErr(stdout, @errorName(err)),
                    };
                    try stdout.flush();
                }
            } else |err| switch (err) {
                error.StreamTooLong => {
                    _ = stdin.discardDelimiterInclusive('\n') catch |de| switch (de) {
                        error.EndOfStream => eof = true,
                        error.ReadFailed => return error.ReadFailed,
                    };
                    try session_mod.writeErr(stdout, "line_too_long");
                    try stdout.flush();
                },
                error.ReadFailed => return error.ReadFailed,
                error.WriteFailed => return error.OutOfMemory,
            }
            if (eof) break;
        }
    }

    pub fn loadFixture(self: *Session, fixture: sim.SimFixture, clock: sim.SimClock) !void {
        const allocator = self.app.allocator;
        self.app.deinit();
        self.app.* = core.AppState.init(allocator);
        try sim.applySimFixture(self.app, fixture, clock);
        self.agent.seekFrames(self.backend(), 2);
        self.frame_status = @intFromBool(self.app.needsNextFrame());
        self.drainCommands();
    }

    fn backend(self: *Session) session_mod.BackendHooks {
        return .{
            .ctx = self,
            .render_frame = renderCb,
            .viewport_info = viewportCb,
            .resize = resizeCb,
            .capture_png = captureCb,
            .probe_pixel = probeCb,
        };
    }

    fn drainCommands(self: *Session) void {
        while (self.app.popCommand()) |cmd| self.app.allocator.free(cmd);
    }

    fn refreshStats(self: *Session) void {
        if (self.gpu) |gpu| {
            const stats = gpu.stats(gpu.ctx);
            self.last_draws = stats.draws;
            self.last_text_draws = stats.text_draws;
            self.last_vram = stats.vram_bytes;
        }
    }
};

fn io() std.Io {
    return std.Io.Threaded.global_single_threaded.io();
}

fn pinOutputDir(output_dir: ?[]const u8) !std.Io.Dir {
    const threaded = io();
    const path = output_dir orelse ".";
    return if (std.Io.Dir.path.isAbsolute(path))
        try std.Io.Dir.openDirAbsolute(threaded, path, .{ .follow_symlinks = false })
    else
        try std.Io.Dir.cwd().openDir(threaded, path, .{ .follow_symlinks = false });
}

fn updateCb(raw: *anyopaque, dt: f32, _: f64, _: u64) bool {
    const self: *Session = @ptrCast(@alignCast(raw));
    self.app.update(dt);
    const moving = self.app.needsNextFrame();
    self.frame_status = @intFromBool(moving);
    return moving;
}

fn layoutCb(raw: *anyopaque, ctx: *clay.LayoutContext, sem: *semantics.SemanticTree) void {
    const self: *Session = @ptrCast(@alignCast(raw));
    self.ui.layoutInto(ctx, self.app, sem);
}

fn renderCb(raw: *anyopaque, cmds: clay.c.Clay_RenderCommandArray, _: *semantics.SemanticTree) void {
    const self: *Session = @ptrCast(@alignCast(raw));
    if (self.gpu) |gpu| {
        gpu.render(gpu.ctx, cmds);
        self.refreshStats();
    } else {
        self.last_draws = 0;
        self.last_text_draws = 0;
        self.last_vram = 0;
    }
}

fn viewportCb(raw: *anyopaque) session_mod.ViewportInfo {
    const self: *Session = @ptrCast(@alignCast(raw));
    return .{
        .width = self.width,
        .height = self.height,
        .dpr = self.dpr,
        .draws = self.last_draws,
        .vram_bytes = self.last_vram,
    };
}

fn resizeCb(raw: *anyopaque, width: i32, height: i32, dpr: f32) anyerror!void {
    const self: *Session = @ptrCast(@alignCast(raw));
    const safe = try session_mod.validateViewport(width, height, dpr);
    self.width = width;
    self.height = height;
    self.dpr = safe;
    const logical_w = @as(f32, @floatFromInt(width)) / safe;
    const logical_h = @as(f32, @floatFromInt(height)) / safe;
    self.ui.ctx.setDimensions(logical_w, logical_h);
    if (self.gpu) |gpu| try gpu.resize(gpu.ctx, width, height);
}

fn captureCb(raw: *anyopaque, rel_path: []const u8, sem: *const semantics.SemanticTree) anyerror!void {
    const self: *Session = @ptrCast(@alignCast(raw));
    try png.validateSafeRelativePath(rel_path);
    const gpu = self.gpu orelse return error.CaptureUnsupported;
    const shot = try gpu.read_rgba(gpu.ctx, self.allocator);
    defer self.allocator.free(shot.rgba);
    session_mod.maskPrivatePixels(shot.rgba, shot.width, shot.height, self.dpr, sem, CLEAR);
    const bytes = try png.encodePng(self.allocator, shot.width, shot.height, shot.rgba);
    defer self.allocator.free(bytes);
    try png.writeBytesAtomicInDir(self.output_dir, rel_path, bytes);
}

fn probeCb(raw: *anyopaque, x: i32, y: i32, sem: *const semantics.SemanticTree) [4]u8 {
    const self: *Session = @ptrCast(@alignCast(raw));
    if (session_mod.maskedPixelAt(x, y, self.width, self.height, self.dpr, sem, CLEAR)) |masked| return masked;
    if (self.gpu) |gpu| return gpu.probe(gpu.ctx, x, y);
    return .{ 0, 0, 0, 0 };
}

pub fn handleNdjson(ctx: *anyopaque, line: []const u8, writer: *std.Io.Writer) anyerror!void {
    const self: *Session = @ptrCast(@alignCast(ctx));
    const normalized = try normalizeProbes(self.allocator, line);
    defer self.allocator.free(normalized);
    try self.agent.handleCommandJson(self.backend(), normalized, writer);
}

/// `mcp.zig` advertises `probes`; `session.zig` reads `probe`. Rewrite the key
/// before the in-process NDJSON parser sees the line.
fn normalizeProbes(allocator: std.mem.Allocator, line: []const u8) ![]u8 {
    const needle = "\"probes\"";
    if (std.mem.indexOf(u8, line, needle) == null) return try allocator.dupe(u8, line);
    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(allocator);
    var rest = line;
    while (std.mem.indexOf(u8, rest, needle)) |at| {
        try out.appendSlice(allocator, rest[0..at]);
        try out.appendSlice(allocator, "\"probe\"");
        rest = rest[at + needle.len ..];
    }
    try out.appendSlice(allocator, rest);
    return try out.toOwnedSlice(allocator);
}

fn modalOpen(app: *const core.AppState) bool {
    return app.household.open() or app.libraryFiltersOpen() or app.pairing.open or app.source_picker.open or app.resume_prompt.open or app.drawerOpen() or app.episode_tray.open or app.playback_rail.open or app.post_episode.active;
}

fn commandIsSensitive(app: *const core.AppState, cmd: []const u8) bool {
    const needles = [_][]const u8{ "http://", "https://", "pair_code", "token", "password", "api_key", "apikey", "secret" };
    for (needles) |needle| {
        if (std.mem.indexOf(u8, cmd, needle) != null) return true;
    }
    if (app.pairing.info) |info| {
        if (info.pair_code.len >= 4 and std.mem.indexOf(u8, cmd, info.pair_code) != null) return true;
        if (info.lan_url.len > 0 and std.mem.indexOf(u8, cmd, info.lan_url) != null) return true;
        if (info.remote_url.len > 0 and std.mem.indexOf(u8, cmd, info.remote_url) != null) return true;
        if (info.tailscale_url) |url| if (url.len > 0 and std.mem.indexOf(u8, cmd, url) != null) return true;
    }
    const brain = app.runtime.brainUrl();
    if (brain.len > 0 and std.mem.indexOf(u8, cmd, brain) != null) return true;
    return false;
}

fn writeCommands(self: *Session, writer: *std.Io.Writer) !void {
    try writer.writeAll(",\"commands\":[");
    var first = true;
    while (self.app.popCommand()) |cmd| {
        defer self.app.allocator.free(cmd);
        if (!first) try writer.writeByte(',');
        first = false;
        const shown: []const u8 = if (commandIsSensitive(self.app, cmd)) "[redacted]" else cmd;
        try std.json.Stringify.encodeJsonString(shown, .{}, writer);
    }
    try writer.writeByte(']');
}

fn writePlace(self: *Session, writer: *std.Io.Writer) !void {
    const app = self.app;
    const focus = self.agent.semantics.publicFocusId() orelse "";
    try writer.writeAll("{\"ok\":true,\"focus\":");
    try std.json.Stringify.encodeJsonString(focus, .{}, writer);
    try writer.print(",\"screen\":\"{s}\",\"section\":\"{s}\",\"focus_zone\":\"{s}\"", .{
        @tagName(app.screen_mode),
        @tagName(app.section),
        @tagName(app.focus_zone),
    });
}

fn onDpad(ctx: ?*anyopaque, allocator: std.mem.Allocator, args_json: []const u8, writer: *std.Io.Writer) anyerror!void {
    _ = allocator;
    const self: *Session = @ptrCast(@alignCast(ctx orelse return error.MissingSession));
    var action_buf: [32]u8 = undefined;
    var action: ?core.DpadAction = null;
    var is_repeat = false;
    var settle: u64 = 1;
    try parseArgs(self.allocator, args_json, &action_buf, &action, &is_repeat, &settle, null, null);
    const key = action orelse return error.MissingAction;
    self.drainCommands();
    self.app.onDpadRepeat(key, is_repeat);
    if (settle == 0) {
        self.agent.renderCurrent(self.backend());
    } else {
        self.agent.seekFrames(self.backend(), settle);
    }
    self.frame_status = @intFromBool(self.app.needsNextFrame());
    try writePlace(self, writer);
    try writeCommands(self, writer);
    try writer.writeByte('}');
}

fn onLoadFixture(ctx: ?*anyopaque, allocator: std.mem.Allocator, args_json: []const u8, writer: *std.Io.Writer) anyerror!void {
    _ = allocator;
    const self: *Session = @ptrCast(@alignCast(ctx orelse return error.MissingSession));
    var name_buf: [32]u8 = undefined;
    var fixture: ?sim.SimFixture = null;
    var clock = sim.SimClock{};
    try parseArgs(self.allocator, args_json, &name_buf, null, null, null, &fixture, &clock);
    const which = fixture orelse return error.MissingFixture;
    try self.loadFixture(which, clock);
    try writer.print("{{\"ok\":true,\"fixture\":\"{s}\",\"screen\":\"{s}\",\"section\":\"{s}\",\"focus_zone\":\"{s}\"}}", .{
        @tagName(which),
        @tagName(self.app.screen_mode),
        @tagName(self.app.section),
        @tagName(self.app.focus_zone),
    });
}

fn onState(ctx: ?*anyopaque, allocator: std.mem.Allocator, args_json: []const u8, writer: *std.Io.Writer) anyerror!void {
    _ = allocator;
    _ = args_json;
    const self: *Session = @ptrCast(@alignCast(ctx orelse return error.MissingSession));
    self.agent.renderCurrent(self.backend());
    self.frame_status = @intFromBool(self.app.needsNextFrame());
    const focus = self.agent.semantics.publicFocusId() orelse "";
    try writer.writeAll("{\"ok\":true,\"screen\":");
    try std.json.Stringify.encodeJsonString(@tagName(self.app.screen_mode), .{}, writer);
    try writer.writeAll(",\"section\":");
    try std.json.Stringify.encodeJsonString(@tagName(self.app.section), .{}, writer);
    try writer.writeAll(",\"focus_zone\":");
    try std.json.Stringify.encodeJsonString(@tagName(self.app.focus_zone), .{}, writer);
    try writer.writeAll(",\"focus_id\":");
    try std.json.Stringify.encodeJsonString(focus, .{}, writer);
    try writer.print(",\"draws\":{d},\"text_draws\":{d},\"vram_bytes\":{d},\"frame_status\":{d},\"playback_active\":{},\"modal_open\":{}}}", .{
        self.last_draws,
        self.last_text_draws,
        self.last_vram,
        self.frame_status,
        self.app.playback.active,
        modalOpen(self.app),
    });
}

fn parseArgs(
    allocator: std.mem.Allocator,
    args_json: []const u8,
    name_buf: []u8,
    action: ?*?core.DpadAction,
    is_repeat: ?*bool,
    settle: ?*u64,
    fixture: ?*?sim.SimFixture,
    clock: ?*sim.SimClock,
) !void {
    var cur = cursor_mod.Cursor{ .a = allocator, .rest = args_json };
    cur.space();
    if (!(try cur.begin('{'))) return error.InvalidParams;
    const Field = enum { action, repeat, settle_frames, fixture, clock };
    var obj = cursor_mod.Object{};
    defer obj.deinit(allocator);
    while (try cur.field(Field, &obj)) |field| switch (field) {
        .action, .fixture => {
            const text_val = try (try cur.text()).view(name_buf);
            if (field == .action) {
                if (action) |slot| slot.* = std.meta.stringToEnum(core.DpadAction, text_val);
            } else if (fixture) |slot| {
                slot.* = std.meta.stringToEnum(sim.SimFixture, text_val);
            }
        },
        .repeat => if (is_repeat) |slot| {
            slot.* = (try cur.boolean()) orelse false;
        } else try cur.skip(),
        .settle_frames => if (settle) |slot| {
            slot.* = (try cur.uint(u64, MAX_SETTLE)) orelse slot.*;
        } else try cur.skip(),
        .clock => {
            if (try cur.begin('{')) {
                const Inner = enum { hour, minute };
                var inner = cursor_mod.Object{};
                defer inner.deinit(allocator);
                while (try cur.field(Inner, &inner)) |inner_field| switch (inner_field) {
                    .hour => if (clock) |slot| {
                        slot.hour = (try cur.uint(u8, 23)) orelse slot.hour;
                    } else try cur.skip(),
                    .minute => if (clock) |slot| {
                        slot.minute = (try cur.uint(u8, 59)) orelse slot.minute;
                    } else try cur.skip(),
                };
            } else try cur.skip();
        },
    };
}

const DPAD_SCHEMA =
    \\{"type":"object","properties":{"action":{"type":"string","enum":["up","down","left","right","select","long_select","back","home","play_pause","trailer","media_next","media_prev"]},"repeat":{"type":"boolean"},"settle_frames":{"type":"integer"}},"required":["action"]}
;

const FIXTURE_SCHEMA =
    \\{"type":"object","properties":{"fixture":{"type":"string","enum":["home","search","series","streams","pairing","playback","connection_wall","settings","profiles","radar"]},"clock":{"type":"object","properties":{"hour":{"type":"integer"},"minute":{"type":"integer"}}}},"required":["fixture"]}
;

fn rpc(session: *Session, line: []const u8) ![]u8 {
    const tools = session.customTools();
    var server = kiln_agent.mcp.McpServer.init(std.testing.allocator, .{
        .server_name = "velvet-sim",
        .server_version = "1.0.0",
        .transport = .{ .in_process = .{ .ctx = session, .handle = handleNdjson } },
        .custom_tools = &tools,
    });
    var out: std.Io.Writer.Allocating = .init(std.testing.allocator);
    errdefer out.deinit();
    try server.processLine(line, &out.writer);
    return try out.toOwnedSlice();
}

fn expectHas(hay: []const u8, needle: []const u8) !void {
    if (std.mem.indexOf(u8, hay, needle) == null) {
        std.debug.print("missing {s}\n in {s}\n", .{ needle, hay });
        return error.MissingText;
    }
}

fn expectNoSecrets(hay: []const u8) !void {
    const secrets = [_][]const u8{ "482913", "192.168.1.50", "tailnet-9c2a", "http://", "https://", "pair_code" };
    for (secrets) |secret| {
        if (std.mem.indexOf(u8, hay, secret) != null) {
            std.debug.print("leaked {s}\n", .{secret});
            return error.SecretLeak;
        }
    }
}

test "probes key normalizes to the session.zig probe field" {
    const out = try normalizeProbes(std.testing.allocator, "{\"op\":\"snapshot\",\"probes\":[[1,2]]}");
    defer std.testing.allocator.free(out);
    try std.testing.expectEqualStrings("{\"op\":\"snapshot\",\"probe\":[[1,2]]}", out);
}

test "mcp cpu protocol lists tools, drives fixtures, redacts pairing, and jails paths" {
    const session = try Session.initCpu(std.testing.allocator, null);
    defer session.deinit();

    const hello = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}");
    defer std.testing.allocator.free(hello);
    try expectHas(hello, "\"protocolVersion\":\"2024-11-05\"");
    try expectHas(hello, "\"name\":\"velvet-sim\"");

    const listed = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}");
    defer std.testing.allocator.free(listed);
    for ([_][]const u8{
        "kiln_snapshot",
        "kiln_act",
        "kiln_seek",
        "kiln_resize",
        "kiln_export_frame",
        "velvet_dpad",
        "velvet_load_fixture",
        "velvet_state",
    }) |name| try expectHas(listed, name);

    const home = try rpc(session,
        \\{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"velvet_load_fixture","arguments":{"fixture":"home","clock":{"hour":20,"minute":42}}}}
    );
    defer std.testing.allocator.free(home);
    try expectHas(home, "content_grid");
    try expectNoSecrets(home);

    const state = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"velvet_state\",\"arguments\":{}}}");
    defer std.testing.allocator.free(state);
    try expectHas(state, "browse");
    try expectHas(state, "movies");
    try expectHas(state, "playback_active\\\":false");
    try expectHas(state, "modal_open\\\":false");
    try expectNoSecrets(state);

    const up = try rpc(session,
        \\{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"velvet_dpad","arguments":{"action":"up","repeat":false,"settle_frames":2}}}
    );
    defer std.testing.allocator.free(up);
    try expectHas(up, "top_tabs");
    try expectHas(up, "ok\\\":true");
    try expectNoSecrets(up);

    const pairing = try rpc(session,
        \\{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"velvet_load_fixture","arguments":{"fixture":"pairing","clock":{"hour":20,"minute":42}}}}
    );
    defer std.testing.allocator.free(pairing);
    try expectHas(pairing, "pairing_modal");
    try expectNoSecrets(pairing);

    const pairing_state = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"velvet_state\",\"arguments\":{}}}");
    defer std.testing.allocator.free(pairing_state);
    try expectHas(pairing_state, "modal_open\\\":true");
    try expectNoSecrets(pairing_state);

    const snap = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{\"name\":\"kiln_snapshot\",\"arguments\":{\"probes\":[[8,8]]}}}");
    defer std.testing.allocator.free(snap);
    try expectHas(snap, "[redacted]");
    try expectHas(snap, "modal\\\":true");
    try expectHas(snap, "occluded\\\":true");
    try expectHas(snap, "\"isError\":false");
    try expectNoSecrets(snap);

    const escape = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\",\"params\":{\"name\":\"kiln_export_frame\",\"arguments\":{\"png\":\"../escape.png\"}}}");
    defer std.testing.allocator.free(escape);
    try expectHas(escape, "UnsafeOutputPath");
    try expectHas(escape, "\"isError\":true");

    const absolute = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"tools/call\",\"params\":{\"name\":\"kiln_snapshot\",\"arguments\":{\"png\":\"/tmp/escape.png\"}}}");
    defer std.testing.allocator.free(absolute);
    try expectHas(absolute, "UnsafeOutputPath");
    try expectHas(absolute, "\"isError\":true");

    const safe = try rpc(session, "{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"tools/call\",\"params\":{\"name\":\"kiln_export_frame\",\"arguments\":{\"png\":\"frame.png\"}}}");
    defer std.testing.allocator.free(safe);
    try expectHas(safe, "CaptureUnsupported");

    for ([_][]const u8{ "search", "series", "streams", "playback", "connection_wall", "settings", "profiles", "radar" }) |name| {
        var line_buf: [256]u8 = undefined;
        const line = try std.fmt.bufPrint(&line_buf, "{{\"jsonrpc\":\"2.0\",\"id\":12,\"method\":\"tools/call\",\"params\":{{\"name\":\"velvet_load_fixture\",\"arguments\":{{\"fixture\":\"{s}\"}}}}}}", .{name});
        const loaded = try rpc(session, line);
        defer std.testing.allocator.free(loaded);
        try expectHas(loaded, "ok\\\":true");
        try expectNoSecrets(loaded);
    }
}
