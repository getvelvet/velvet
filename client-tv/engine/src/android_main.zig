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
const ANDROID_LOG_FATAL: c_int = 7;

extern fn __android_log_write(prio: c_int, tag: [*:0]const u8, text: [*:0]const u8) c_int;

/// TLS-free panic handler. Zig's default handler tracks `panic_stage` in a `threadlocal`, which
/// Zig 0.14.x lowers to native ELF TLS that API 28 bionic refuses to `dlopen` from a `-shared`
/// library. `FullPanic` formats safety-check messages on the stack and lowers them all to
/// `androidPanic`, which logs to logcat and aborts (so the platform tombstone still records it).
pub const panic = std.debug.FullPanic(androidPanic);

/// Process-global (not thread-local) re-entrancy latch: a panic while panicking aborts at once.
var panicking = std.atomic.Value(bool).init(false);

fn androidPanic(msg: []const u8, _: ?usize) noreturn {
    @branchHint(.cold);
    if (!panicking.swap(true, .acq_rel)) {
        const prefix = "panic: ";
        var buf: [1024]u8 = undefined;
        @memcpy(buf[0..prefix.len], prefix);
        const n = @min(msg.len, buf.len - prefix.len - 1);
        @memcpy(buf[prefix.len..][0..n], msg[0..n]);
        buf[prefix.len + n] = 0;
        _ = __android_log_write(ANDROID_LOG_FATAL, "VelvetEngine", buf[0 .. prefix.len + n :0].ptr);
    }
    std.c.abort();
}

fn androidLog(
    comptime level: std.log.Level,
    comptime scope: @EnumLiteral(),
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
    const msg: [:0]const u8 = std.fmt.bufPrintSentinel(&buf, format, args, 0) catch blk: {
        // Too long for one logcat line: emit the truncated prefix.
        buf[buf.len - 1] = 0;
        break :blk buf[0 .. buf.len - 1 :0];
    };
    const tag = if (scope == .VelvetPerf) "VelvetPerf" else "VelvetEngine";
    _ = __android_log_write(prio, tag, msg.ptr);
}
