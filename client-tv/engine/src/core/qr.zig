const std = @import("std");

pub const MAX_SIZE: usize = 49; // Version 8 (49x49)
pub const MAX_PAYLOAD_BYTES: usize = 152; // Version 8 Level M byte capacity
const MAX_TOTAL_CW: usize = 242;
const MAX_DATA_CW: usize = 154;
const MAX_EC_CW: usize = 26;

pub const QrMatrix = struct {
    size: u8 = 0,
    modules: [MAX_SIZE * MAX_SIZE]bool = [_]bool{false} ** (MAX_SIZE * MAX_SIZE),

    pub fn get(self: *const QrMatrix, x: usize, y: usize) bool {
        const s: usize = self.size;
        if (x >= s or y >= s) return false;
        return self.modules[y * MAX_SIZE + x];
    }

    fn set(self: *QrMatrix, x: usize, y: usize, val: bool) void {
        self.modules[y * MAX_SIZE + x] = val;
    }
};

const VersionSpec = struct {
    size: u8,
    total_data_cw: u16,
    ec_per_block: u8,
    g1_blocks: u8,
    g1_data_cw: u8,
    g2_blocks: u8,
    g2_data_cw: u8,
    max_payload: u8,
    align_count: u8,
    align_pos: [3]u8,
    version_bits: u32,
};

/// ISO/IEC 18004 Versions 1..8, Error Correction Level M, Byte mode.
const VERSIONS = [_]VersionSpec{
    .{ .size = 21, .total_data_cw = 16, .ec_per_block = 10, .g1_blocks = 1, .g1_data_cw = 16, .g2_blocks = 0, .g2_data_cw = 0, .max_payload = 14, .align_count = 0, .align_pos = .{ 0, 0, 0 }, .version_bits = 0 },
    .{ .size = 25, .total_data_cw = 28, .ec_per_block = 16, .g1_blocks = 1, .g1_data_cw = 28, .g2_blocks = 0, .g2_data_cw = 0, .max_payload = 26, .align_count = 2, .align_pos = .{ 6, 18, 0 }, .version_bits = 0 },
    .{ .size = 29, .total_data_cw = 44, .ec_per_block = 26, .g1_blocks = 1, .g1_data_cw = 44, .g2_blocks = 0, .g2_data_cw = 0, .max_payload = 42, .align_count = 2, .align_pos = .{ 6, 22, 0 }, .version_bits = 0 },
    .{ .size = 33, .total_data_cw = 64, .ec_per_block = 18, .g1_blocks = 2, .g1_data_cw = 32, .g2_blocks = 0, .g2_data_cw = 0, .max_payload = 62, .align_count = 2, .align_pos = .{ 6, 26, 0 }, .version_bits = 0 },
    .{ .size = 37, .total_data_cw = 86, .ec_per_block = 24, .g1_blocks = 2, .g1_data_cw = 43, .g2_blocks = 0, .g2_data_cw = 0, .max_payload = 84, .align_count = 2, .align_pos = .{ 6, 30, 0 }, .version_bits = 0 },
    .{ .size = 41, .total_data_cw = 108, .ec_per_block = 16, .g1_blocks = 4, .g1_data_cw = 27, .g2_blocks = 0, .g2_data_cw = 0, .max_payload = 106, .align_count = 2, .align_pos = .{ 6, 34, 0 }, .version_bits = 0 },
    .{ .size = 45, .total_data_cw = 124, .ec_per_block = 18, .g1_blocks = 4, .g1_data_cw = 31, .g2_blocks = 0, .g2_data_cw = 0, .max_payload = 122, .align_count = 3, .align_pos = .{ 6, 22, 38 }, .version_bits = 0x07C94 },
    .{ .size = 49, .total_data_cw = 154, .ec_per_block = 22, .g1_blocks = 2, .g1_data_cw = 38, .g2_blocks = 2, .g2_data_cw = 39, .max_payload = 152, .align_count = 3, .align_pos = .{ 6, 24, 42 }, .version_bits = 0x085BC },
};

fn pickVersion(len: usize) ?VersionSpec {
    if (len == 0 or len > MAX_PAYLOAD_BYTES) return null;
    for (VERSIONS) |spec| {
        if (len <= spec.max_payload) return spec;
    }
    return null;
}

/// GF(256) multiplication with QR primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D).
fn gfMul(x_in: u8, y_in: u8) u8 {
    var x = x_in;
    var y = y_in;
    var z: u8 = 0;
    var bit: u4 = 0;
    while (bit < 8) : (bit += 1) {
        if ((y & 1) != 0) z ^= x;
        const hi = (x & 0x80) != 0;
        x <<= 1;
        if (hi) x ^= 0x1D;
        y >>= 1;
    }
    return z;
}

fn rsGeneratorPoly(degree: usize, gen: *[MAX_EC_CW + 1]u8) void {
    @memset(gen, 0);
    gen[0] = 1;
    var root: u8 = 1;
    for (0..degree) |i| {
        var j: usize = i + 1;
        while (j > 0) : (j -= 1) {
            gen[j] = gen[j - 1] ^ gfMul(gen[j], root);
        }
        gen[0] = gfMul(gen[0], root);
        root = gfMul(root, 2);
    }
}

fn rsComputeRemainder(data: []const u8, ec_len: usize, gen: *const [MAX_EC_CW + 1]u8, out: []u8) void {
    @memset(out[0..ec_len], 0);
    for (data) |b| {
        const factor = b ^ out[0];
        for (0..ec_len - 1) |k| {
            out[k] = out[k + 1] ^ gfMul(gen[ec_len - 1 - k], factor);
        }
        out[ec_len - 1] = gfMul(gen[0], factor);
    }
}

const BitWriter = struct {
    buf: *[MAX_DATA_CW]u8,
    bit_len: usize = 0,

    fn pushBits(self: *BitWriter, val: u32, count: u5) void {
        var i: i32 = @as(i32, count) - 1;
        while (i >= 0) : (i -= 1) {
            const bit = (val >> @intCast(i)) & 1;
            const byte_idx = self.bit_len >> 3;
            const bit_pos: u3 = @intCast(7 - (self.bit_len & 7));
            if (bit != 0) {
                self.buf[byte_idx] |= (@as(u8, 1) << bit_pos);
            }
            self.bit_len += 1;
        }
    }
};

fn buildCodewords(spec: VersionSpec, data: []const u8, out_cw: *[MAX_TOTAL_CW]u8) usize {
    var data_cw = [_]u8{0} ** MAX_DATA_CW;
    var bw = BitWriter{ .buf = &data_cw };

    // Byte mode indicator (0100) + 8-bit character count + payload bytes
    bw.pushBits(0b0100, 4);
    bw.pushBits(@intCast(data.len), 8);
    for (data) |b| bw.pushBits(b, 8);

    const total_data_bits: usize = @as(usize, spec.total_data_cw) * 8;
    const rem_bits = total_data_bits - bw.bit_len;
    const term_len: u5 = @intCast(@min(@as(usize, 4), rem_bits));
    if (term_len > 0) bw.pushBits(0, term_len);

    // Pad to byte boundary
    const mod8 = bw.bit_len & 7;
    if (mod8 != 0) bw.pushBits(0, @intCast(8 - mod8));

    // Alternating pad codewords
    var byte_idx = bw.bit_len >> 3;
    var pad_toggle = false;
    while (byte_idx < spec.total_data_cw) : (byte_idx += 1) {
        data_cw[byte_idx] = if (!pad_toggle) 0xEC else 0x11;
        pad_toggle = !pad_toggle;
    }

    const ec_len: usize = spec.ec_per_block;
    var gen: [MAX_EC_CW + 1]u8 = undefined;
    rsGeneratorPoly(ec_len, &gen);

    const num_blocks: usize = @as(usize, spec.g1_blocks) + @as(usize, spec.g2_blocks);
    var block_offsets = [_]usize{0} ** 4;
    var block_lens = [_]usize{0} ** 4;
    var ec_blocks: [4][MAX_EC_CW]u8 = undefined;

    var off: usize = 0;
    for (0..num_blocks) |b| {
        const blen: usize = if (b < spec.g1_blocks) spec.g1_data_cw else spec.g2_data_cw;
        block_offsets[b] = off;
        block_lens[b] = blen;
        rsComputeRemainder(data_cw[off .. off + blen], ec_len, &gen, &ec_blocks[b]);
        off += blen;
    }

    // Interleave data blocks, then EC blocks
    var out_len: usize = 0;
    const max_data_blk: usize = if (spec.g2_blocks > 0) spec.g2_data_cw else spec.g1_data_cw;
    for (0..max_data_blk) |col| {
        for (0..num_blocks) |b| {
            if (col < block_lens[b]) {
                out_cw[out_len] = data_cw[block_offsets[b] + col];
                out_len += 1;
            }
        }
    }
    for (0..ec_len) |col| {
        for (0..num_blocks) |b| {
            out_cw[out_len] = ec_blocks[b][col];
            out_len += 1;
        }
    }
    return out_len;
}

const Board = struct {
    size: usize,
    modules: [MAX_SIZE * MAX_SIZE]bool = [_]bool{false} ** (MAX_SIZE * MAX_SIZE),
    is_func: [MAX_SIZE * MAX_SIZE]bool = [_]bool{false} ** (MAX_SIZE * MAX_SIZE),

    fn idx(x: usize, y: usize) usize {
        return y * MAX_SIZE + x;
    }

    fn setFunc(self: *Board, x: usize, y: usize, dark: bool) void {
        const i = idx(x, y);
        self.modules[i] = dark;
        self.is_func[i] = true;
    }

    fn drawFinder(self: *Board, x0: usize, y0: usize) void {
        var dy: isize = -1;
        while (dy <= 7) : (dy += 1) {
            const yy: isize = @as(isize, @intCast(y0)) + dy;
            if (yy < 0 or yy >= @as(isize, @intCast(self.size))) continue;
            var dx: isize = -1;
            while (dx <= 7) : (dx += 1) {
                const xx: isize = @as(isize, @intCast(x0)) + dx;
                if (xx < 0 or xx >= @as(isize, @intCast(self.size))) continue;
                const in_sep = dx == -1 or dx == 7 or dy == -1 or dy == 7;
                const dist = @max(@abs(dx - 3), @abs(dy - 3));
                const dark = !in_sep and (dist <= 1 or dist == 3);
                self.setFunc(@intCast(xx), @intCast(yy), dark);
            }
        }
    }

    fn drawAlignment(self: *Board, cx: usize, cy: usize) void {
        var dy: isize = -2;
        while (dy <= 2) : (dy += 1) {
            var dx: isize = -2;
            while (dx <= 2) : (dx += 1) {
                const dist = @max(@abs(dx), @abs(dy));
                const dark = (dist == 0 or dist == 2);
                const x: usize = @intCast(@as(isize, @intCast(cx)) + dx);
                const y: usize = @intCast(@as(isize, @intCast(cy)) + dy);
                self.setFunc(x, y, dark);
            }
        }
    }

    fn initFunctionPatterns(self: *Board, spec: VersionSpec) void {
        const s = self.size;
        // Timing patterns
        for (0..s) |i| {
            const dark = (i % 2) == 0;
            self.setFunc(6, i, dark);
            self.setFunc(i, 6, dark);
        }

        // Three 7x7 finder patterns + 1-module white separators
        self.drawFinder(0, 0);
        self.drawFinder(s - 7, 0);
        self.drawFinder(0, s - 7);

        // Alignment patterns (skipping overlaps with the three 8x8 finder+separator zones)
        const ac: usize = spec.align_count;
        for (0..ac) |ri| {
            for (0..ac) |ci| {
                const cy: usize = spec.align_pos[ri];
                const cx: usize = spec.align_pos[ci];
                if ((cx <= 8 and cy <= 8) or (cx >= s - 8 and cy <= 8) or (cx <= 8 and cy >= s - 8)) continue;
                self.drawAlignment(cx, cy);
            }
        }

        // Reserve format areas around finders + mandatory dark module at (8, size - 8)
        for (0..9) |i| {
            if (i != 6) {
                self.setFunc(8, i, false);
                self.setFunc(i, 8, false);
            }
        }
        for (0..8) |i| {
            self.setFunc(s - 1 - i, 8, false);
            if (i < 7) self.setFunc(8, s - 1 - i, false);
        }
        self.setFunc(8, s - 8, true);

        // 18-bit BCH version info blocks (V7+)
        if (spec.version_bits != 0) {
            for (0..18) |i| {
                const dark = ((spec.version_bits >> @intCast(i)) & 1) != 0;
                const a: usize = s - 11 + (i % 3);
                const b: usize = i / 3;
                self.setFunc(b, a, dark);
                self.setFunc(a, b, dark);
            }
        }
    }

    fn placeCodewords(self: *Board, codewords: []const u8) void {
        const s = self.size;
        var bit_idx: usize = 0;
        const total_bits = codewords.len * 8;
        var upward = true;
        var right_col: isize = @intCast(s - 1);
        while (right_col >= 1) {
            if (right_col == 6) right_col -= 1;
            var step: usize = 0;
            while (step < s) : (step += 1) {
                const y: usize = if (upward) s - 1 - step else step;
                for (0..2) |dx| {
                    const x: usize = @intCast(right_col - @as(isize, @intCast(dx)));
                    const pos = idx(x, y);
                    if (self.is_func[pos]) continue;
                    var bit = false;
                    if (bit_idx < total_bits) {
                        const byte = codewords[bit_idx >> 3];
                        const shift: u3 = @intCast(7 - (bit_idx & 7));
                        bit = ((byte >> shift) & 1) != 0;
                        bit_idx += 1;
                    }
                    self.modules[pos] = bit;
                }
            }
            upward = !upward;
            right_col -= 2;
        }
    }

    fn maskInvert(mask: u3, x: usize, y: usize) bool {
        return switch (mask) {
            0 => ((y + x) % 2) == 0,
            1 => (y % 2) == 0,
            2 => (x % 3) == 0,
            3 => ((y + x) % 3) == 0,
            4 => (((y / 2) + (x / 3)) % 2) == 0,
            5 => (((y * x) % 2) + ((y * x) % 3)) == 0,
            6 => ((((y * x) % 2) + ((y * x) % 3)) % 2) == 0,
            7 => ((((y + x) % 2) + ((y * x) % 3)) % 2) == 0,
        };
    }

    fn applyMask(self: *Board, mask: u3) void {
        for (0..self.size) |y| {
            for (0..self.size) |x| {
                const p = idx(x, y);
                if (!self.is_func[p] and maskInvert(mask, x, y)) {
                    self.modules[p] = !self.modules[p];
                }
            }
        }
    }

    /// Format bits for ECC M (00) + mask, BCH(15,5) generator 0x537, XOR 0x5412.
    fn formatBits(mask: u3) u32 {
        const data: u32 = mask; // ECC M = 0b00
        var rem: u32 = data << 10;
        var bit: usize = 14;
        while (bit >= 10) : (bit -= 1) {
            if (((rem >> @intCast(bit)) & 1) != 0) {
                rem ^= (@as(u32, 0x537) << @intCast(bit - 10));
            }
        }
        return ((data << 10) | (rem & 0x3FF)) ^ 0x5412;
    }

    fn writeFormatBits(self: *Board, mask: u3) void {
        const bits: u32 = formatBits(mask);
        const s = self.size;

        // First copy around top-left finder
        for (0..6) |i| self.modules[idx(i, 8)] = ((bits >> @intCast(14 - i)) & 1) != 0;
        self.modules[idx(7, 8)] = ((bits >> 8) & 1) != 0;
        self.modules[idx(8, 8)] = ((bits >> 7) & 1) != 0;
        self.modules[idx(8, 7)] = ((bits >> 6) & 1) != 0;
        for (0..6) |i| self.modules[idx(8, 5 - i)] = ((bits >> @intCast(5 - i)) & 1) != 0;

        // Second copy along bottom-left and top-right finders
        for (0..7) |i| self.modules[idx(8, s - 1 - i)] = ((bits >> @intCast(14 - i)) & 1) != 0;
        for (0..8) |i| self.modules[idx(s - 8 + i, 8)] = ((bits >> @intCast(7 - i)) & 1) != 0;
    }

    fn penaltyScore(self: *const Board) u32 {
        const s = self.size;
        var score: u32 = 0;

        // Rule 1 & Rule 3 along rows and columns
        for (0..2) |axis| {
            for (0..s) |a| {
                var run_color = false;
                var run_len: u32 = 0;
                var finder_hist: u16 = 0;
                for (0..s) |b| {
                    const c = if (axis == 0) self.modules[idx(b, a)] else self.modules[idx(a, b)];
                    if (b == 0 or c != run_color) {
                        run_color = c;
                        run_len = 1;
                    } else {
                        run_len += 1;
                        if (run_len == 5) {
                            score += 3;
                        } else if (run_len > 5) {
                            score += 1;
                        }
                    }
                    finder_hist = ((finder_hist << 1) | @intFromBool(c)) & 0x7FF;
                    if (b >= 10) {
                        // 10111010000 (0x5D0) or 00001011101 (0x05D)
                        if (finder_hist == 0x5D0 or finder_hist == 0x05D) score += 40;
                    }
                }
            }
        }

        // Rule 2: 2x2 same-color blocks
        for (0..s - 1) |y| {
            for (0..s - 1) |x| {
                const c = self.modules[idx(x, y)];
                if (self.modules[idx(x + 1, y)] == c and
                    self.modules[idx(x, y + 1)] == c and
                    self.modules[idx(x + 1, y + 1)] == c)
                {
                    score += 3;
                }
            }
        }

        // Rule 4: dark module balance
        var dark: u32 = 0;
        for (0..s) |y| {
            for (0..s) |x| {
                if (self.modules[idx(x, y)]) dark += 1;
            }
        }
        const total: u32 = @intCast(s * s);
        const k = @abs(@as(i32, @intCast(dark * 20)) - @as(i32, @intCast(total * 10))) / total;
        score += @intCast(k * 10);
        return score;
    }
};

/// Encodes `data` into a QR Code (ISO/IEC 18004 Byte mode, ECC M, Versions 1..8).
/// Returns null if `data` is empty or exceeds `MAX_PAYLOAD_BYTES` (152 bytes).
pub fn encode(data: []const u8) ?QrMatrix {
    const spec = pickVersion(data.len) orelse return null;
    var codewords = [_]u8{0} ** MAX_TOTAL_CW;
    const cw_len = buildCodewords(spec, data, &codewords);

    var base = Board{ .size = spec.size };
    base.initFunctionPatterns(spec);
    base.placeCodewords(codewords[0..cw_len]);

    var best_mask: u3 = 0;
    var best_score: u32 = std.math.maxInt(u32);
    for (0..8) |m_idx| {
        const m: u3 = @intCast(m_idx);
        var cand = base;
        cand.applyMask(m);
        cand.writeFormatBits(m);
        const s = cand.penaltyScore();
        if (s < best_score) {
            best_score = s;
            best_mask = m;
        }
    }

    base.applyMask(best_mask);
    base.writeFormatBits(best_mask);
    return .{
        .size = spec.size,
        .modules = base.modules,
    };
}

test "QR encoder selects Versions 1..8, keeps finder/timing/dark invariants, and rejects out-of-range payloads" {
    try std.testing.expect(encode("") == null);

    var too_long = [_]u8{'x'} ** (MAX_PAYLOAD_BYTES + 1);
    try std.testing.expect(encode(&too_long) == null);

    const cases = [_]struct { len: usize, expect_size: u8 }{
        .{ .len = 14, .expect_size = 21 }, // V1
        .{ .len = 26, .expect_size = 25 }, // V2
        .{ .len = 42, .expect_size = 29 }, // V3
        .{ .len = 62, .expect_size = 33 }, // V4
        .{ .len = 84, .expect_size = 37 }, // V5
        .{ .len = 106, .expect_size = 41 }, // V6
        .{ .len = 122, .expect_size = 45 }, // V7
        .{ .len = 152, .expect_size = 49 }, // V8
    };
    var buf = [_]u8{'A'} ** MAX_PAYLOAD_BYTES;
    for (cases) |tc| {
        const m = encode(buf[0..tc.len]) orelse return error.ExpectedQrMatrix;
        try std.testing.expectEqual(tc.expect_size, m.size);
        const s: usize = m.size;

        // Finder corners + center + white separators
        for ([_][2]usize{ .{ 0, 0 }, .{ s - 7, 0 }, .{ 0, s - 7 } }) |orig| {
            try std.testing.expect(m.get(orig[0], orig[1]));
            try std.testing.expect(m.get(orig[0] + 6, orig[1] + 6));
            try std.testing.expect(m.get(orig[0] + 3, orig[1] + 3));
            try std.testing.expect(!m.get(orig[0] + 1, orig[1] + 1));
        }
        // Dark module at (8, size - 8)
        try std.testing.expect(m.get(8, s - 8));
        // Timing pattern
        try std.testing.expect(m.get(8, 6));
        try std.testing.expect(!m.get(9, 6));
        // Out-of-bounds returns false safely
        try std.testing.expect(!m.get(s, 0));
    }

    const realistic = encode("http://192.168.1.50:7420/remote#pair=482913").?;
    try std.testing.expectEqual(@as(u8, 33), realistic.size); // 43 bytes -> Version 4

    const expected_fmt = [_]u32{ 0x5412, 0x5125, 0x5E7C, 0x5B4B, 0x45F9, 0x40CE, 0x4F97, 0x4AA0 };
    for (expected_fmt, 0..) |want, mask_idx| {
        try std.testing.expectEqual(want, Board.formatBits(@intCast(mask_idx)));
    }
}
