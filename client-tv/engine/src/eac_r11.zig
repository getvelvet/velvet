//! Core GLES 3.0 `GL_COMPRESSED_R11_EAC` (0x9270) encoder, decoder, and LZ4 block container
//! for the pre-baked single-channel glyph atlas.
//!
//! Each 4x4 texel block packs into 8 big-endian bytes (4 bpp — exact 50% of `GL_R8`):
//!   byte 0     : base_codeword (u8)
//!   byte 1     : (multiplier: u4 << 4) | (table_index: u4)
//!   bytes 2..7 : 16 x 3-bit modifier indices in column-major order (x = i / 4, y = i % 4)
//!
//! Any block containing a transparent pixel (0) constrains `base_codeword` so the minimum
//! modifier index decodes to exact 0, preventing GL_LINEAR gutter bleed between adjacent glyphs.
const std = @import("std");
const lz4 = @import("atlas_lz4.zig");

pub const BLOCK_BYTES: usize = 8;
const CHUNK_CAPACITY: usize = 256 * 1024;

/// Khronos GLES 3.0.6 Appendix C.2.2 (Table C.12) EAC modifier tables.
pub const MODIFIER_TABLE = [16][8]i32{
    .{ -3, -6, -9, -15, 2, 5, 8, 14 },
    .{ -3, -7, -10, -13, 2, 6, 9, 12 },
    .{ -2, -5, -8, -13, 1, 4, 7, 12 },
    .{ -2, -4, -6, -13, 1, 3, 5, 12 },
    .{ -3, -6, -8, -12, 2, 5, 7, 11 },
    .{ -3, -7, -9, -11, 2, 6, 8, 10 },
    .{ -4, -7, -8, -11, 3, 6, 7, 10 },
    .{ -3, -5, -8, -11, 2, 4, 7, 10 },
    .{ -2, -6, -8, -10, 1, 5, 7, 9 },
    .{ -2, -5, -8, -10, 1, 4, 7, 9 },
    .{ -2, -4, -8, -10, 1, 3, 7, 9 },
    .{ -2, -5, -7, -10, 1, 4, 6, 9 },
    .{ -3, -4, -7, -10, 2, 3, 6, 9 },
    .{ -1, -2, -3, -10, 0, 1, 2, 9 },
    .{ -4, -6, -8, -9, 3, 5, 7, 8 },
    .{ -3, -5, -7, -9, 2, 4, 6, 8 },
};

/// Exact all-zero 4x4 block: base=0, mult=1, table=0, all idx=0 (mod=-3 -> clamp(4-24, 0, 2047) = 0).
pub const ZERO_BLOCK = [8]u8{ 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00 };
/// Exact all-255 4x4 block: base=255, mult=1, table=0, all idx=7 (mod=+14 -> clamp(2044+112, 0, 2047) = 2047).
pub const FULL_BLOCK = [8]u8{ 0xFF, 0x10, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF };

pub fn byteSize(width: usize, height: usize) usize {
    std.debug.assert(width % 4 == 0 and height % 4 == 0);
    return (width / 4) * (height / 4) * BLOCK_BYTES;
}

inline fn u8To11(v: u8) i32 {
    return @divTrunc(@as(i32, v) * 2047 + 127, 255);
}

inline fn u11To8(v11: i32) u8 {
    return @intCast(@divTrunc(v11 * 255 + 1023, 2047));
}

fn evalCandidate(
    targets: *const [16]i32,
    raw: *const [16]u8,
    base: i32,
    mult: i32,
    table_idx: usize,
    out_indices: *[16]u3,
) u64 {
    const table = MODIFIER_TABLE[table_idx];
    const step: i32 = if (mult == 0) 1 else mult * 8;
    const center: i32 = base * 8 + 4;
    var palette: [8]i32 = undefined;
    for (0..8) |k| {
        palette[k] = std.math.clamp(center + table[k] * step, 0, 2047);
    }

    var err_sum: u64 = 0;
    for (0..16) |i| {
        const t = targets[i];
        var best_k: u3 = 0;
        var best_d: u64 = std.math.maxInt(u64);
        for (0..8) |k| {
            const p = palette[k];
            // Never allow a transparent pixel to decode non-zero when an exact-zero level exists.
            if (raw[i] == 0 and p != 0) continue;
            const diff = @as(i64, p - t);
            const sq: u64 = @intCast(diff * diff);
            if (sq < best_d) {
                best_d = sq;
                best_k = @intCast(k);
            }
        }
        if (best_d == std.math.maxInt(u64)) return std.math.maxInt(u64);
        out_indices[i] = best_k;
        err_sum += best_d;
    }
    return err_sum;
}

fn packBlock(base: u8, mult: u4, table_idx: u4, indices: *const [16]u3) [8]u8 {
    var bits: u48 = 0;
    for (0..16) |i| {
        const shift: u6 = @intCast(45 - i * 3);
        bits |= @as(u48, indices[i]) << shift;
    }
    return .{
        base,
        (@as(u8, mult) << 4) | @as(u8, table_idx),
        @truncate(bits >> 40),
        @truncate(bits >> 32),
        @truncate(bits >> 24),
        @truncate(bits >> 16),
        @truncate(bits >> 8),
        @truncate(bits),
    };
}

/// Encodes one 4x4 block (column-major pixel order: `pixels[x * 4 + y]`) to `GL_COMPRESSED_R11_EAC`.
pub fn encodeBlock(pixels: *const [16]u8) [8]u8 {
    var min_px: u8 = 255;
    var max_px: u8 = 0;
    for (pixels) |p| {
        if (p < min_px) min_px = p;
        if (p > max_px) max_px = p;
    }
    if (max_px == 0) return ZERO_BLOCK;
    if (min_px == 255) return FULL_BLOCK;
    if (min_px == max_px) {
        // Table 13 index 4 has modifier 0 -> base * 8 + 4 -> rounds back to exact `min_px`.
        const flat_idx = [_]u3{4} ** 16;
        return packBlock(min_px, 0, 13, &flat_idx);
    }

    var targets: [16]i32 = undefined;
    var sum_t: i32 = 0;
    for (0..16) |i| {
        targets[i] = u8To11(pixels[i]);
        sum_t += targets[i];
    }
    const mean_t = @divTrunc(sum_t, 16);
    const min_t = u8To11(min_px);
    const max_t = u8To11(max_px);
    const has_zero = min_px == 0;

    var best_err: u64 = std.math.maxInt(u64);
    var best_base: u8 = 0;
    var best_mult: u4 = 1;
    var best_table: u4 = 0;
    var best_indices = [_]u3{0} ** 16;

    var cur_indices: [16]u3 = undefined;

    for (0..16) |table_idx| {
        const table = MODIFIER_TABLE[table_idx];
        const min_mod = table[3]; // Most negative entry in every table (-9..-15).
        const max_mod = table[7]; // Most positive entry in every table (+8..+14).

        const mult_start: i32 = if (!has_zero and (max_px - min_px) <= 6) 0 else 1;
        var mult: i32 = mult_start;
        while (mult <= 15) : (mult += 1) {
            const step: i32 = if (mult == 0) 1 else mult * 8;
            // When the block contains 0, require base*8 + 4 + min_mod*step <= 0 so index 3 decodes to exact 0.
            const max_base_allowed: i32 = if (has_zero)
                std.math.clamp(@divFloor(-min_mod * step - 4, 8), 0, 255)
            else
                255;

            const span_mid = @divTrunc((min_t - min_mod * step) + (max_t - max_mod * step), 2);
            const seeds = [_]i32{
                std.math.clamp(@divTrunc(span_mid - 4, 8), 0, max_base_allowed),
                std.math.clamp(@divTrunc(mean_t - 4, 8), 0, max_base_allowed),
                std.math.clamp(@divTrunc(max_t - max_mod * step - 4, 8), 0, max_base_allowed),
                std.math.clamp(@divTrunc(min_t - min_mod * step - 4, 8), 0, max_base_allowed),
                max_base_allowed,
            };

            var best_local_err: u64 = std.math.maxInt(u64);
            var best_local_base: i32 = -1;
            var best_local_idx: [16]u3 = undefined;

            for (seeds, 0..) |b, si| {
                var dup = false;
                for (seeds[0..si]) |prev| {
                    if (prev == b) {
                        dup = true;
                        break;
                    }
                }
                if (dup) continue;
                const e = evalCandidate(&targets, pixels, b, mult, table_idx, &cur_indices);
                if (e < best_local_err) {
                    best_local_err = e;
                    best_local_base = b;
                    best_local_idx = cur_indices;
                }
            }

            if (best_local_base >= 0) {
                if (best_local_err < best_err) {
                    best_err = best_local_err;
                    best_base = @intCast(best_local_base);
                    best_mult = @intCast(mult);
                    best_table = @intCast(table_idx);
                    best_indices = best_local_idx;
                    if (best_err == 0) return packBlock(best_base, best_mult, best_table, &best_indices);
                }

                // Least-squares refinement over unclamped pixels, plus +/- 1..2 neighborhood.
                var sum_res: i64 = 0;
                var unclamped: i64 = 0;
                for (0..16) |i| {
                    if (pixels[i] == 0 or pixels[i] == 255) continue;
                    sum_res += targets[i] - table[best_local_idx[i]] * step - 4;
                    unclamped += 1;
                }
                const refined = if (unclamped > 0)
                    std.math.clamp(@as(i32, @intCast(@divTrunc(sum_res, unclamped * 8))), 0, max_base_allowed)
                else
                    best_local_base;
                const probes = [_]i32{
                    refined,
                    std.math.clamp(refined - 1, 0, max_base_allowed),
                    std.math.clamp(refined + 1, 0, max_base_allowed),
                    std.math.clamp(best_local_base - 1, 0, max_base_allowed),
                    std.math.clamp(best_local_base + 1, 0, max_base_allowed),
                };
                for (probes) |b| {
                    if (b == best_local_base) continue;
                    const e = evalCandidate(&targets, pixels, b, mult, table_idx, &cur_indices);
                    if (e < best_err) {
                        best_err = e;
                        best_base = @intCast(b);
                        best_mult = @intCast(mult);
                        best_table = @intCast(table_idx);
                        best_indices = cur_indices;
                        if (best_err == 0) return packBlock(best_base, best_mult, best_table, &best_indices);
                    }
                }
            }
        }
    }

    return packBlock(best_base, best_mult, best_table, &best_indices);
}

/// Decodes one `GL_COMPRESSED_R11_EAC` block into 16 8-bit values in column-major order (`out[x * 4 + y]`).
pub fn decodeBlock(block: *const [8]u8) [16]u8 {
    const base: i32 = block[0];
    const mult: i32 = block[1] >> 4;
    const table_idx: usize = block[1] & 0x0F;
    const table = MODIFIER_TABLE[table_idx];
    const step: i32 = if (mult == 0) 1 else mult * 8;
    const center: i32 = base * 8 + 4;

    var bits: u48 = 0;
    for (block[2..8]) |byte| bits = (bits << 8) | byte;

    var out: [16]u8 = undefined;
    for (0..16) |i| {
        const shift: u6 = @intCast(45 - i * 3);
        const mod_idx: usize = @intCast((bits >> shift) & 0x7);
        const v11 = std.math.clamp(center + table[mod_idx] * step, 0, 2047);
        out[i] = u11To8(v11);
    }
    return out;
}

pub const QualityStats = struct {
    rmse: f64,
    max_err: u8,
    zero_leaks: usize,
};

/// Encodes an entire row-major `width x height` 8-bit alpha image into `GL_COMPRESSED_R11_EAC`.
pub fn encodeImage(allocator: std.mem.Allocator, r8: []const u8, width: usize, height: usize) ![]u8 {
    std.debug.assert(width % 4 == 0 and height % 4 == 0);
    std.debug.assert(r8.len == width * height);
    const out = try allocator.alloc(u8, byteSize(width, height));
    errdefer allocator.free(out);

    const blocks_x = width / 4;
    const blocks_y = height / 4;
    var dst: usize = 0;
    for (0..blocks_y) |by| {
        for (0..blocks_x) |bx| {
            var block_px: [16]u8 = undefined;
            for (0..4) |x| {
                for (0..4) |y| {
                    block_px[x * 4 + y] = r8[(by * 4 + y) * width + (bx * 4 + x)];
                }
            }
            const enc = encodeBlock(&block_px);
            @memcpy(out[dst..][0..8], &enc);
            dst += 8;
        }
    }
    return out;
}

/// Decodes a `GL_COMPRESSED_R11_EAC` image back into row-major 8-bit pixels (for host verification & tests).
pub fn decodeImage(eac: []const u8, out_r8: []u8, width: usize, height: usize) !void {
    if (width % 4 != 0 or height % 4 != 0) return error.BadTextAtlas;
    if (eac.len != byteSize(width, height) or out_r8.len != width * height) return error.BadTextAtlas;
    const blocks_x = width / 4;
    const blocks_y = height / 4;
    var src: usize = 0;
    for (0..blocks_y) |by| {
        for (0..blocks_x) |bx| {
            const dec = decodeBlock(eac[src..][0..8]);
            src += 8;
            for (0..4) |x| {
                for (0..4) |y| {
                    out_r8[(by * 4 + y) * width + (bx * 4 + x)] = dec[x * 4 + y];
                }
            }
        }
    }
}

pub fn measureQuality(orig_r8: []const u8, decoded_r8: []const u8) QualityStats {
    std.debug.assert(orig_r8.len == decoded_r8.len);
    var sq_sum: u64 = 0;
    var max_err: u8 = 0;
    var zero_leaks: usize = 0;
    for (orig_r8, decoded_r8) |a, b| {
        if (a == 0 and b != 0) zero_leaks += 1;
        const diff: u8 = if (a >= b) a - b else b - a;
        if (diff > max_err) max_err = diff;
        sq_sum += @as(u64, diff) * @as(u64, diff);
    }
    const rmse = std.math.sqrt(@as(f64, @floatFromInt(sq_sum)) / @as(f64, @floatFromInt(@max(1, orig_r8.len))));
    return .{ .rmse = rmse, .max_err = max_err, .zero_leaks = zero_leaks };
}

/// Compresses an EAC block buffer into chunked LZ4 blocks + trailing Wyhash checksum.
pub fn compressStream(allocator: std.mem.Allocator, raw: []const u8) ![]u8 {
    var stream = std.ArrayList(u8).init(allocator);
    errdefer stream.deinit();
    const out = stream.writer();

    var pos: usize = 0;
    while (pos < raw.len) {
        const end = @min(raw.len, pos + CHUNK_CAPACITY);
        const chunk = raw[pos..end];
        var packed_chunk = try lz4.compressDense(allocator, chunk);
        defer packed_chunk.deinit();
        try out.writeInt(u32, @intCast(packed_chunk.items.len), .little);
        try out.writeInt(u32, @intCast(chunk.len), .little);
        try out.writeAll(packed_chunk.items);
        pos = end;
    }

    const hash = std.hash.Wyhash.hash(0, stream.items);
    try out.writeInt(u64, hash, .little);
    return stream.toOwnedSlice();
}

/// Decompresses a chunked LZ4 + Wyhash stream directly into `output` (zero scratch heap allocations).
pub fn decompressStream(input: []const u8, output: []u8) !void {
    if (input.len < 8) return error.BadTextAtlas;
    var rest = input[0 .. input.len - 8];
    if (std.hash.Wyhash.hash(0, rest) != std.mem.readInt(u64, input[input.len - 8 ..][0..8], .little)) {
        return error.BadTextAtlas;
    }
    var dst_pos: usize = 0;
    while (rest.len != 0) {
        if (rest.len < 8) return error.BadTextAtlas;
        const packed_len = std.mem.readInt(u32, rest[0..4], .little);
        const raw_len = std.mem.readInt(u32, rest[4..8], .little);
        rest = rest[8..];
        if (packed_len > rest.len or raw_len > output.len - dst_pos) return error.BadTextAtlas;
        try lz4.decompress(rest[0..packed_len], output[dst_pos..][0..raw_len]);
        rest = rest[packed_len..];
        dst_pos += raw_len;
    }
    if (dst_pos != output.len) return error.BadTextAtlas;
}

test "EAC R11 zero, full, flat, and antialiased edge blocks preserve exact zeros" {
    const zero_in = [_]u8{0} ** 16;
    const zero_blk = encodeBlock(&zero_in);
    try std.testing.expectEqualSlices(u8, &ZERO_BLOCK, &zero_blk);
    try std.testing.expectEqualSlices(u8, &zero_in, &decodeBlock(&zero_blk));

    const full_in = [_]u8{255} ** 16;
    const full_blk = encodeBlock(&full_in);
    try std.testing.expectEqualSlices(u8, &FULL_BLOCK, &full_blk);
    try std.testing.expectEqualSlices(u8, &full_in, &decodeBlock(&full_blk));

    for ([_]u8{ 1, 17, 64, 127, 128, 200, 254 }) |v| {
        const flat_in = [_]u8{v} ** 16;
        const flat_dec = decodeBlock(&encodeBlock(&flat_in));
        try std.testing.expectEqualSlices(u8, &flat_in, &flat_dec);
    }

    const edge_in = [16]u8{
        0, 0,   0,   0,
        0, 32,  140, 220,
        0, 96,  255, 255,
        0, 180, 255, 255,
    };
    const edge_dec = decodeBlock(&encodeBlock(&edge_in));
    for (edge_in, edge_dec) |a, b| {
        if (a == 0) try std.testing.expectEqual(@as(u8, 0), b);
        const diff = if (a >= b) a - b else b - a;
        try std.testing.expect(diff <= 8);
    }
}
