//! Small label formatter: parse literal templates at comptime, then share the
//! allocation, number formatting, and copy loops across all screen builders.
const std = @import("std");

const max_args = 6;
const Arg = union(enum) {
    str: []const u8,
    unsigned: u64,
    signed: i64,
    float32: f32,
    float64: f64,
    float32_2: f32,
    float64_2: f64,
};

pub fn allocPrint(allocator: std.mem.Allocator, comptime format: []const u8, args: anytype) []const u8 {
    const n = args.len;
    if (n > max_args) @compileError("too many label format arguments");
    const template = comptime blk: {
        var literal: [n + 1][]const u8 = undefined;
        var spec: [n][]const u8 = undefined;
        var pos: usize = 0;
        for (0..n) |i| {
            const open = std.mem.indexOfScalarPos(u8, format, pos, '{') orelse @compileError("missing label format field");
            const close = std.mem.indexOfScalarPos(u8, format, open + 1, '}') orelse @compileError("unclosed label format field");
            literal[i] = format[pos..open];
            spec[i] = format[open + 1 .. close];
            pos = close + 1;
        }
        literal[n] = format[pos..];
        for (literal) |s| if (std.mem.indexOfAny(u8, s, "{}") != null) @compileError("unexpected brace in label template");
        break :blk .{ .literal = literal, .spec = spec };
    };
    const Static = struct {
        const literal = template.literal;
    };
    var values: [n]Arg = undefined;
    inline for (args, template.spec, 0..) |arg, spec, i| {
        if (comptime std.mem.eql(u8, spec, "s")) {
            values[i] = .{ .str = arg };
        } else if (comptime std.mem.eql(u8, spec, "d")) {
            values[i] = switch (@typeInfo(@TypeOf(arg))) {
                .int => |int| if (int.signedness == .signed) .{ .signed = arg } else .{ .unsigned = arg },
                .comptime_int => if (arg < 0) .{ .signed = arg } else .{ .unsigned = arg },
                else => @compileError("expected integer label field"),
            };
        } else if (comptime std.mem.eql(u8, spec, "d:.1")) {
            values[i] = switch (@TypeOf(arg)) {
                f32 => .{ .float32 = arg },
                f64 => .{ .float64 = arg },
                else => @compileError("expected float label field"),
            };
        } else if (comptime std.mem.eql(u8, spec, "d:.2")) {
            values[i] = switch (@TypeOf(arg)) {
                f32 => .{ .float32_2 = arg },
                f64 => .{ .float64_2 = arg },
                else => @compileError("expected float label field"),
            };
        } else @compileError("unsupported label format field");
    }
    return join(allocator, &Static.literal, &values);
}

noinline fn join(allocator: std.mem.Allocator, literal: []const []const u8, args: []const Arg) []const u8 {
    // A finite f64 in fixed-point notation needs at most 309 integer digits.
    var scratch: [max_args][320]u8 = undefined;
    var parts: [2 * max_args + 1][]const u8 = undefined;
    for (args, 0..) |arg, i| {
        const buf = &scratch[i];
        parts[i * 2] = literal[i];
        parts[i * 2 + 1] = switch (arg) {
            .str => |s| s,
            .unsigned => |v| buf[0..std.fmt.formatIntBuf(buf, v, 10, .lower, .{})],
            .signed => |v| buf[0..std.fmt.formatIntBuf(buf, v, 10, .lower, .{})],
            .float32 => |v| std.fmt.bufPrint(buf, "{d:.1}", .{v}) catch return "",
            .float64 => |v| std.fmt.bufPrint(buf, "{d:.1}", .{v}) catch return "",
            .float32_2 => |v| std.fmt.bufPrint(buf, "{d:.2}", .{v}) catch return "",
            .float64_2 => |v| std.fmt.bufPrint(buf, "{d:.2}", .{v}) catch return "",
        };
    }
    parts[args.len * 2] = literal[args.len];
    return std.mem.concat(allocator, u8, parts[0 .. args.len * 2 + 1]) catch "";
}

test "label formatting matches std.fmt for strings, integers and decimal floats" {
    var buf: [128]u8 = undefined;
    var arena = std.heap.FixedBufferAllocator.init(&buf);
    const args = .{ "example", @as(i64, -19), @as(u64, std.math.maxInt(u64)), @as(f32, -0.0), @as(f64, 1.25), @as(f32, 2.39) };
    const spec = "{s} {d} {d} {d:.1} {d:.1} {d:.2}!";
    var expected: [128]u8 = undefined;
    try std.testing.expectEqualStrings(try std.fmt.bufPrint(&expected, spec, args), allocPrint(arena.allocator(), spec, args));
}
