const std = @import("std");

comptime {
    _ = @import("platform/jni.zig");
}

/// Route `std.log` to logcat (tag `VelvetEngine`) at info level: stderr goes nowhere on Android, and
/// ReleaseFast would otherwise drop everything below `err`. Callers keep logging off the per-frame path.
pub const std_options: std.Options = .{
    .log_level = .info,
    .logFn = androidLog,
};

const ANDROID_LOG_DEBUG: c_int = 3;
const ANDROID_LOG_INFO: c_int = 4;
const ANDROID_LOG_WARN: c_int = 5;
const ANDROID_LOG_ERROR: c_int = 6;

extern fn __android_log_write(prio: c_int, tag: [*:0]const u8, text: [*:0]const u8) c_int;

fn androidLog(
    comptime level: std.log.Level,
    comptime scope: @Type(.enum_literal),
    comptime format: []const u8,
    args: anytype,
) void {
    const prio = switch (level) {
        .err => ANDROID_LOG_ERROR,
        .warn => ANDROID_LOG_WARN,
        .info => ANDROID_LOG_INFO,
        .debug => ANDROID_LOG_DEBUG,
    };
    var buf: [1024]u8 = undefined;
    const msg: [:0]const u8 = std.fmt.bufPrintZ(&buf, format, args) catch blk: {
        // Too long for one logcat line: emit the truncated prefix.
        buf[buf.len - 1] = 0;
        break :blk buf[0 .. buf.len - 1 :0];
    };
    const tag = if (scope == .VelvetPerf) "VelvetPerf" else "VelvetEngine";
    _ = __android_log_write(prio, tag, msg.ptr);
}
