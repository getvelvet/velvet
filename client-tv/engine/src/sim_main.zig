pub const std_options: @import("std").Options = .{ .log_level = .info };

pub fn main() !void {
    return @import("platform/sim.zig").main();
}
