pub const std_options: @import("std").Options = .{ .log_level = .info };

const std = @import("std");
const build_options = @import("build_options");

pub fn main(init: std.process.Init) !void {
    const args = try init.minimal.args.toSlice(init.arena.allocator());
    if (wantsAgent(args)) {
        if (comptime !build_options.sim_mcp) return error.SimMcpDisabled;
        return @import("platform/sim_mcp_gpu.zig").main(init);
    }
    return @import("platform/sim.zig").main(init);
}

fn wantsAgent(args: []const []const u8) bool {
    for (args) |arg| {
        if (std.mem.eql(u8, arg, "--mcp") or std.mem.eql(u8, arg, "--ndjson")) return true;
    }
    return false;
}
