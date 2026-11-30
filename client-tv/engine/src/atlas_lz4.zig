//! Raw LZ4 blocks for the baked atlas. The runtime needs only the decoder.
const std = @import("std");

fn writeLength(out: *std.ArrayList(u8), len: usize) !void {
    var remaining = len;
    while (remaining >= 255) : (remaining -= 255) try out.append(255);
    try out.append(@intCast(remaining));
}

fn sequence(out: *std.ArrayList(u8), literals: []const u8, offset: u16, match_len: usize) !void {
    try out.append(@intCast((@as(usize, @min(literals.len, 15)) << 4) | @min(match_len, 15)));
    if (literals.len >= 15) try writeLength(out, literals.len - 15);
    try out.appendSlice(literals);
    if (offset == 0) return;
    try out.appendSlice(&.{ @truncate(offset), @truncate(offset >> 8) });
    if (match_len >= 15) try writeLength(out, match_len - 15);
}

pub fn compress(allocator: std.mem.Allocator, input: []const u8) !std.ArrayList(u8) {
    const heads = try allocator.alloc(u32, 1 << 16);
    defer allocator.free(heads);
    const chain = try allocator.alloc(u32, 1 << 16);
    defer allocator.free(chain);
    @memset(heads, std.math.maxInt(u32));

    var out = std.ArrayList(u8).init(allocator);
    errdefer out.deinit();
    var anchor: usize = 0;
    var i: usize = 0;
    while (i + 12 <= input.len) {
        const word = std.mem.readInt(u32, input[i..][0..4], .little);
        const hash = (word *% 2654435761) >> 16;
        var candidate: usize = heads[hash];
        chain[i & 0xffff] = heads[hash];
        heads[hash] = @intCast(i);
        if (i < anchor) {
            i += 1;
            continue;
        }

        var best_len: usize = 3;
        var best_offset: u16 = 0;
        var probes: usize = 0;
        const limit = input.len - i - 5; // independent final literals required by LZ4
        while (candidate < i and i - candidate <= 65535 and probes < 32) : (probes += 1) {
            if (input[candidate + best_len] == input[i + best_len] and
                std.mem.readInt(u32, input[candidate..][0..4], .little) == word)
            {
                var len: usize = 4;
                while (len < limit and input[candidate + len] == input[i + len]) : (len += 1) {}
                if (len > best_len) {
                    best_len = len;
                    best_offset = @intCast(i - candidate);
                    if (len == limit or len >= 128) break;
                }
            }
            candidate = chain[candidate & 0xffff];
        }
        if (best_offset != 0) {
            try sequence(&out, input[anchor..i], best_offset, best_len - 4);
            anchor = i + best_len;
        }
        i += 1;
    }
    try sequence(&out, input[anchor..], 0, 0);
    return out;
}

fn readLength(input: []const u8, pos: *usize, base: usize) !usize {
    if (base != 15) return base;
    var len = base;
    while (pos.* < input.len) {
        const byte = input[pos.*];
        pos.* += 1;
        len = std.math.add(usize, len, byte) catch return error.BadTextAtlas;
        if (byte != 255) return len;
    }
    return error.BadTextAtlas;
}

inline fn copy8(to: [*]u8, from: [*]const u8) void {
    const src: *align(1) const u64 = @ptrCast(from);
    const dst: *align(1) u64 = @ptrCast(to);
    dst.* = src.*;
}

pub fn decompress(input: []const u8, output: []u8) !void {
    var src: usize = 0;
    var dst: usize = 0;
    while (src < input.len) {
        const token = input[src];
        src += 1;
        const literal_nibble = token >> 4;
        const match_nibble = token & 15;
        // Most atlas sequences are short. Copy whole words while we're safely away
        // from either buffer end, then advance only by the real sequence lengths.
        if (literal_nibble < 15 and match_nibble < 15 and input.len - src >= 18 and output.len - dst >= 40) {
            const match_start = dst + literal_nibble;
            const offset = std.mem.readInt(u16, input[src + literal_nibble ..][0..2], .little);
            if (offset >= 8 and offset <= match_start) {
                if (literal_nibble > 0) {
                    copy8(output.ptr + dst, input.ptr + src);
                    if (literal_nibble > 8) copy8(output.ptr + dst + 8, input.ptr + src + 8);
                }
                const match_len = @as(usize, match_nibble) + 4;
                const from = match_start - offset;
                copy8(output.ptr + match_start, output.ptr + from);
                if (match_len > 8) copy8(output.ptr + match_start + 8, output.ptr + from + 8);
                if (match_len > 16) copy8(output.ptr + match_start + 16, output.ptr + from + 16);
                dst = match_start + match_len;
                src += @as(usize, literal_nibble) + 2;
                continue;
            }
        }
        const literals = try readLength(input, &src, literal_nibble);
        if (literals > input.len - src or literals > output.len - dst) return error.BadTextAtlas;
        @memcpy(output[dst..][0..literals], input[src..][0..literals]);
        src += literals;
        dst += literals;
        if (src == input.len and dst == output.len) return;
        if (input.len - src < 2) return error.BadTextAtlas;

        const offset = std.mem.readInt(u16, input[src..][0..2], .little);
        src += 2;
        const len = try readLength(input, &src, match_nibble);
        if (offset == 0 or offset > dst or output.len - dst < 4 or len > output.len - dst - 4)
            return error.BadTextAtlas;

        const start = dst - offset;
        const match_len = len + 4;
        var copied = @min(match_len, offset);
        @memcpy(output[dst..][0..copied], output[start..][0..copied]);
        // Extend a repeating (overlapping) match with nonoverlapping copies.
        while (copied < match_len) {
            const chunk = @min(match_len - copied, copied);
            @memcpy(output[dst + copied ..][0..chunk], output[dst..][0..chunk]);
            copied += chunk;
        }
        dst += match_len;
    }
    return error.BadTextAtlas;
}

test "atlas_lz4 round-trips empty, literal, overlapping RLE, and extended-length blocks" {
    const alloc = std.testing.allocator;
    // Empty, tiny literal, offset==1 RLE, offset==3 overlapping repeat, and >300-byte extended match.
    var rle = [_]u8{0x5A} ** 400;
    var overlap: [320]u8 = undefined;
    for (&overlap, 0..) |*b, idx| b.* = @intCast((idx % 3) + 1);
    var mixed: [600]u8 = undefined;
    for (&mixed, 0..) |*b, idx| {
        b.* = if (idx < 64) @intCast(idx) else if (idx < 380) 0xAB else @intCast((idx * 17) & 0xff);
    }

    const cases = [_][]const u8{
        "",
        "short",
        "0123456789abcdef0123456789abcdef",
        &rle,
        &overlap,
        &mixed,
    };
    for (cases) |src| {
        var compressed = try compress(alloc, src);
        defer compressed.deinit();
        const out = try alloc.alloc(u8, src.len);
        defer alloc.free(out);
        try decompress(compressed.items, out);
        try std.testing.expectEqualSlices(u8, src, out);
    }
}

test "atlas_lz4 rejects malformed offset, truncation, and output overrun" {
    var out: [32]u8 = undefined;
    // offset == 0 after 1 literal byte
    try std.testing.expectError(error.BadTextAtlas, decompress(&.{ 0x10, 'A', 0x00, 0x00 }, &out));
    // offset > dst (offset = 5 when dst = 1)
    try std.testing.expectError(error.BadTextAtlas, decompress(&.{ 0x10, 'A', 0x05, 0x00 }, &out));
    // truncated extended literal length (nibble 15, missing length byte)
    try std.testing.expectError(error.BadTextAtlas, decompress(&.{0xF0}, &out));
    // truncated match offset
    try std.testing.expectError(error.BadTextAtlas, decompress(&.{ 0x10, 'A', 0x01 }, &out));
    // output buffer too small for literals
    var tiny: [2]u8 = undefined;
    try std.testing.expectError(error.BadTextAtlas, decompress(&.{ 0x40, 'a', 'b', 'c', 'd' }, &tiny));
}
