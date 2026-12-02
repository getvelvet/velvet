//! Glyph-major LZ4 blocks. Records hold (u16 x, y; u8 w, h; w*h row-major pixels).
//! Each block starts with its compressed and uncompressed lengths (u32). Integers
//! are little endian. The stream ends with a Wyhash corruption check (u64).
const std = @import("std");
const lz4 = @import("atlas_lz4.zig");
const block_capacity = 256 * 1024;
const rect_header_len = 6;

pub const Encoder = struct {
    raw: std.ArrayList(u8),
    stream: std.ArrayList(u8),

    pub fn init(allocator: std.mem.Allocator) Encoder {
        return .{ .raw = std.ArrayList(u8).init(allocator), .stream = std.ArrayList(u8).init(allocator) };
    }
    pub fn deinit(self: *Encoder) void {
        self.raw.deinit();
        self.stream.deinit();
    }
    pub fn append(self: *Encoder, x: u16, y: u16, w: u8, h: u8, pixels: []const u8) !void {
        if (pixels.len != @as(usize, w) * h) return error.BadTextAtlas;
        if (self.raw.items.len + rect_header_len + pixels.len > block_capacity) try self.flush();
        const out = self.raw.writer();
        try out.writeInt(u16, x, .little);
        try out.writeInt(u16, y, .little);
        try out.writeByte(w);
        try out.writeByte(h);
        try out.writeAll(pixels);
    }
    fn flush(self: *Encoder) !void {
        if (self.raw.items.len == 0) return;
        var compressed = try lz4.compressDense(self.raw.allocator, self.raw.items);
        defer compressed.deinit();
        const out = self.stream.writer();
        try out.writeInt(u32, @intCast(compressed.items.len), .little);
        try out.writeInt(u32, @intCast(self.raw.items.len), .little);
        try out.writeAll(compressed.items);
        self.raw.clearRetainingCapacity();
    }
    pub fn finish(self: *Encoder) ![]u8 {
        try self.flush();
        const hash = std.hash.Wyhash.hash(0, self.stream.items);
        try self.stream.writer().writeInt(u64, hash, .little);
        return self.stream.toOwnedSlice();
    }
};

// Copy the first and last aligned-size words of a row, possibly overlapping
// inside that row. Dispatch once per glyph instead of calling memcpy per row.
fn blitWords(comptime T: type, output: [*]u8, input: [*]const u8, stride: usize, w: usize, h: usize) void {
    const tail = w - @sizeOf(T);
    var dst = output;
    var src = input;
    for (0..h) |_| {
        @as(*align(1) T, @ptrCast(dst)).* = @as(*align(1) const T, @ptrCast(src)).*;
        @as(*align(1) T, @ptrCast(dst + tail)).* = @as(*align(1) const T, @ptrCast(src + tail)).*;
        dst += stride;
        src += w;
    }
}

fn blit(output: [*]u8, input: [*]const u8, stride: usize, w: usize, h: usize) void {
    switch (w) {
        1 => for (0..h) |row| {
            output[row * stride] = input[row];
        },
        2...3 => blitWords(u16, output, input, stride, w, h),
        4...7 => blitWords(u32, output, input, stride, w, h),
        8...15 => blitWords(u64, output, input, stride, w, h),
        16...31 => blitWords(@Vector(16, u8), output, input, stride, w, h),
        32...64 => blitWords(@Vector(32, u8), output, input, stride, w, h),
        else => for (0..h) |row| @memcpy(output[row * stride ..][0..w], input[row * w ..][0..w]),
    }
}

pub fn decode(allocator: std.mem.Allocator, input: []const u8, output: []u8, stride: usize) !void {
    if (input.len < 8) return error.BadTextAtlas;
    var rest = input[0 .. input.len - 8];
    if (std.hash.Wyhash.hash(0, rest) != std.mem.readInt(u64, input[input.len - 8 ..][0..8], .little))
        return error.BadTextAtlas;
    const scratch = try allocator.alloc(u8, block_capacity);
    defer allocator.free(scratch);
    @memset(output, 0); // GL_LINEAR needs the gutters around each glyph to be clear.
    const height = output.len / stride;
    while (rest.len != 0) {
        if (rest.len < 8) return error.BadTextAtlas;
        const packed_len = std.mem.readInt(u32, rest[0..4], .little);
        const raw_len = std.mem.readInt(u32, rest[4..8], .little);
        rest = rest[8..];
        if (packed_len > rest.len or raw_len > scratch.len) return error.BadTextAtlas;
        try lz4.decompress(rest[0..packed_len], scratch[0..raw_len]);
        rest = rest[packed_len..];
        var rects = scratch[0..raw_len];
        while (rects.len != 0) {
            if (rects.len < rect_header_len) return error.BadTextAtlas;
            const x: usize = std.mem.readInt(u16, rects[0..2], .little);
            const y: usize = std.mem.readInt(u16, rects[2..4], .little);
            const w: usize = rects[4];
            const h: usize = rects[5];
            rects = rects[rect_header_len..];
            if (w == 0 or h == 0 or x + w > stride or y + h > height or w * h > rects.len) return error.BadTextAtlas;
            blit(output.ptr + y * stride + x, rects.ptr, stride, w, h);
            rects = rects[w * h ..];
        }
    }
}
