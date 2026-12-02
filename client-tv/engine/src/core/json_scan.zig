//! Complete-input JSON tokenizer. The hot unescaped ASCII path borrows from the
//! source slice. The standard scanner handles UTF-8, escapes and surrogate pairs.
const std = @import("std");
const Token = std.json.Token;
const Allocator = std.mem.Allocator;
const State = enum(u8) { root, end, key_or_end, key, colon, object_tail, value_or_end, value, array_tail };

pub const Scanner = struct {
    bytes: []const u8,
    pos: usize = 0,
    state: State = .root,
    depth: usize = 0,
    parents: [16]State = undefined,
    deep_parents: std.ArrayListUnmanaged(State) = .{},

    pub const NextError = std.json.Scanner.NextError;
    pub const PeekError = std.json.Scanner.PeekError;
    pub const AllocError = std.json.Scanner.AllocError;

    fn enter(self: *Scanner, a: Allocator, state: State) AllocError!void {
        if (self.depth < self.parents.len) {
            self.parents[self.depth] = self.state;
        } else try self.deep_parents.append(a, self.state);
        self.depth += 1;
        self.state = state;
    }

    fn leave(self: *Scanner) void {
        self.depth -= 1;
        self.state = if (self.depth < self.parents.len) self.parents[self.depth] else self.deep_parents.pop().?;
    }

    inline fn peek(self: *const Scanner) u8 {
        return if (self.pos < self.bytes.len) self.bytes[self.pos] else 0;
    }

    fn skipWhitespace(self: *Scanner) void {
        while (self.pos < self.bytes.len) : (self.pos += 1) {
            switch (self.bytes[self.pos]) {
                ' ', '\t', '\r', '\n' => {},
                else => break,
            }
        }
    }

    fn string(self: *Scanner, arena: Allocator, max_len: usize) AllocError!Token {
        const start = self.pos + 1;
        var i = start;
        const Vec = @Vector(16, u8);
        while (self.bytes.len - i >= 16) : (i += 16) {
            const v: Vec = @as(*align(1) const Vec, @ptrCast(self.bytes.ptr + i)).*;
            const stop = @as(u16, @bitCast(v == @as(Vec, @splat('"')))) |
                @as(u16, @bitCast(v == @as(Vec, @splat('\\')))) |
                @as(u16, @bitCast(v < @as(Vec, @splat(32)))) |
                @as(u16, @bitCast(v >= @as(Vec, @splat(128))));
            if (stop != 0) {
                i += if (comptime @import("builtin").cpu.arch.endian() == .little) @ctz(stop) else @clz(stop);
                break;
            }
        }
        while (i < self.bytes.len) : (i += 1) {
            const b = self.bytes[i];
            if (b == '"') {
                if (i - start > max_len) return error.ValueTooLong;
                self.pos = i + 1;
                // std.json.Value expects this tag but treats its contents as
                // const and never frees individual tokens.
                return .{ .allocated_string = @constCast(self.bytes[start..i]) };
            }
            if (b < 32) return error.SyntaxError;
            if (b == '\\' or b >= 128) {
                var fallback = std.json.Scanner.initCompleteInput(arena, self.bytes[self.pos..]);
                defer fallback.deinit();
                const token = try fallback.nextAllocMax(arena, .alloc_if_needed, max_len);
                self.pos += fallback.cursor;
                return switch (token) {
                    .string => |s| .{ .allocated_string = @constCast(s) },
                    .allocated_string => token,
                    else => error.SyntaxError,
                };
            }
        }
        return error.UnexpectedEndOfInput;
    }

    inline fn isDigit(b: u8) bool {
        return b -% '0' <= 9;
    }

    fn digits(self: *Scanner) AllocError!void {
        if (!isDigit(self.peek())) return if (self.pos == self.bytes.len) error.UnexpectedEndOfInput else error.SyntaxError;
        while (isDigit(self.peek())) self.pos += 1;
    }

    fn number(self: *Scanner, max_len: usize) AllocError!Token {
        const start = self.pos;
        if (self.peek() == '-') self.pos += 1;
        if (self.peek() == '0') {
            self.pos += 1;
            if (isDigit(self.peek())) return error.SyntaxError;
        } else try self.digits();
        if (self.peek() == '.') {
            self.pos += 1;
            try self.digits();
        }
        if (self.peek() == 'e' or self.peek() == 'E') {
            self.pos += 1;
            if (self.peek() == '+' or self.peek() == '-') self.pos += 1;
            try self.digits();
        }
        if (self.pos - start > max_len) return error.ValueTooLong;
        return .{ .allocated_number = @constCast(self.bytes[start..self.pos]) };
    }

    fn literal(self: *Scanner, comptime spelling: []const u8, comptime token: Token) AllocError!Token {
        const remaining = self.bytes[self.pos..];
        if (!std.mem.startsWith(u8, remaining, spelling)) {
            if (std.mem.startsWith(u8, spelling, remaining)) return error.UnexpectedEndOfInput;
            return error.SyntaxError;
        }
        self.pos += spelling.len;
        return token;
    }

    pub fn nextAllocMax(self: *Scanner, arena: Allocator, _: std.json.AllocWhen, max_len: usize) AllocError!Token {
        self.skipWhitespace();
        var b = self.peek();
        if (self.state == .end) return if (self.pos == self.bytes.len) .end_of_document else error.SyntaxError;
        if (self.pos == self.bytes.len) return error.UnexpectedEndOfInput;
        switch (self.state) {
            .object_tail, .array_tail => {
                const object = self.state == .object_tail;
                if (b == (if (object) @as(u8, '}') else ']')) {
                    self.pos += 1;
                    self.leave();
                    return if (object) .object_end else .array_end;
                }
                if (b != ',') return error.SyntaxError;
                self.state = if (object) .key else .value;
                self.pos += 1;
                self.skipWhitespace();
                b = self.peek();
            },
            .colon => {
                if (b != ':') return error.SyntaxError;
                self.pos += 1;
                self.skipWhitespace();
                b = self.peek();
            },
            else => {},
        }
        if (self.pos == self.bytes.len) return error.UnexpectedEndOfInput;
        switch (self.state) {
            .key_or_end, .key => {
                if (b == '}' and self.state == .key_or_end) {
                    self.pos += 1;
                    self.leave();
                    return .object_end;
                }
                if (b != '"') return error.SyntaxError;
                self.state = .colon;
                return self.string(arena, max_len);
            },
            .value_or_end => if (b == ']') {
                self.pos += 1;
                self.leave();
                return .array_end;
            },
            else => {},
        }
        self.state = switch (self.state) {
            .root => .end,
            .colon => .object_tail,
            .value, .value_or_end => .array_tail,
            else => unreachable,
        };
        return switch (b) {
            '"' => self.string(arena, max_len),
            '-', '0'...'9' => self.number(max_len),
            't' => self.literal("true", .true),
            'f' => self.literal("false", .false),
            'n' => self.literal("null", .null),
            '{' => blk: {
                try self.enter(arena, .key_or_end);
                self.pos += 1;
                break :blk .object_begin;
            },
            '[' => blk: {
                try self.enter(arena, .value_or_end);
                self.pos += 1;
                break :blk .array_begin;
            },
            else => error.SyntaxError,
        };
    }
};
