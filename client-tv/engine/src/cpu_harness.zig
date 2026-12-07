//! Native layout harness shared by TV journey and rendering tests. AppState belongs to the caller.
const std = @import("std");
const kiln = @import("kiln");
const core = @import("core/core.zig");
const text = @import("render/text.zig");
const VelvetUi = @import("ui/ui.zig").VelvetUi;
const clay = kiln.layout.clay;
const session = kiln.headless.session;
const SemanticTree = kiln.layout.semantics.SemanticTree;

pub const CpuHarness = struct {
    app: *core.AppState,
    ui: VelvetUi,
    driver: kiln.headless.cpu_driver.CpuDriver,
    peak_elements: usize,

    pub fn init(allocator: std.mem.Allocator, app: *core.AppState) !*CpuHarness {
        const self = try allocator.create(CpuHarness);
        errdefer allocator.destroy(self);
        self.driver = try kiln.headless.cpu_driver.CpuDriver.init(allocator, .{
            .width = 1920,
            .height = 1080,
            .max_elements = 1536,
        }, text.embeddedAtlasBlob(), .{ .ctx = self, .update = update, .layout = layout });
        const atlas = self.driver.atlas.?;
        atlas.auto_tracking = text.autoTrackingPx;
        self.ui = .{ .allocator = allocator, .ctx = self.driver.layout_ctx, .atlas = atlas };
        self.app = app;
        self.peak_elements = 0;
        self.app.clock.setFixedDate(20, 42, 2026, 11, 29, 0);
        return self;
    }

    pub fn deinit(self: *CpuHarness) void {
        const allocator = self.driver.allocator;
        self.driver.deinit();
        allocator.destroy(self);
    }

    fn update(raw: *anyopaque, dt: f32, _: f64, _: u64) bool {
        const self: *CpuHarness = @ptrCast(@alignCast(raw));
        self.app.update(dt);
        return self.app.needsNextFrame();
    }

    fn layout(raw: *anyopaque, ctx: *clay.LayoutContext, sem: *SemanticTree) void {
        const self: *CpuHarness = @ptrCast(@alignCast(raw));
        self.ui.layoutInto(ctx, self.app, sem);
        self.peak_elements = @max(self.peak_elements, @as(usize, @intCast(ctx.elementCount())));
    }

    /// Tests of rendered glyphs, custom paint data and scissor pairs also consume the Clay list.
    /// AgentSession hands us the commands from the same frame as the resolved semantic tree.
    pub fn commands(self: *CpuHarness) clay.c.Clay_RenderCommandArray {
        var result: clay.c.Clay_RenderCommandArray = .{};
        self.driver.session.renderCurrent(.{
            .ctx = &result,
            .render_frame = captureCommands,
            .viewport_info = viewportInfo,
            .resize = noResize,
        });
        return result;
    }

    fn captureCommands(raw: *anyopaque, cmds: clay.c.Clay_RenderCommandArray, _: *SemanticTree) void {
        const result: *clay.c.Clay_RenderCommandArray = @ptrCast(@alignCast(raw));
        result.* = cmds;
    }

    fn viewportInfo(_: *anyopaque) session.ViewportInfo {
        return .{ .width = 1920, .height = 1080, .dpr = 1 };
    }

    fn noResize(_: *anyopaque, _: i32, _: i32, _: f32) !void {
        return error.FixedViewport;
    }
};
