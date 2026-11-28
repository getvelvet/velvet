const std = @import("std");
const builtin = @import("builtin");

const c_time = if (builtin.link_libc) @cImport({
    @cInclude("time.h");
}) else struct {};

pub const WallClock = struct {
    hour: u8 = 21, // 0..23
    minute: u8 = 15, // 0..59
    override_enabled: bool = false,
    accum_secs: f32 = 0.0,
    sync_accum_secs: f32 = 10.0,

    pub fn setFixed(self: *WallClock, hour: u8, minute: u8) void {
        self.hour = hour % 24;
        self.minute = minute % 60;
        self.override_enabled = true;
        self.accum_secs = 0.0;
    }

    pub fn advance(self: *WallClock, dt: f32) void {
        if (self.override_enabled) {
            self.accum_secs += dt;
            while (self.accum_secs >= 60.0) {
                self.accum_secs -= 60.0;
                const total = @as(u32, self.hour) * 60 + @as(u32, self.minute) + 1;
                self.hour = @intCast((total / 60) % 24);
                self.minute = @intCast(total % 60);
            }
            return;
        }
        // Only query local wall clock once per second instead of every 60fps frame
        self.sync_accum_secs += dt;
        if (self.sync_accum_secs < 1.0) return;
        self.sync_accum_secs = 0.0;

        if (comptime builtin.link_libc) {
            var now: c_time.time_t = c_time.time(null);
            var tm_local: c_time.struct_tm = undefined;
            if (c_time.localtime_r(&now, &tm_local) != null) {
                self.hour = @intCast(@mod(tm_local.tm_hour, 24));
                self.minute = @intCast(@mod(tm_local.tm_min, 60));
                return;
            }
        }
        const ts = std.time.timestamp();
        if (ts > 0) {
            const secs_today: u64 = @intCast(@mod(ts, 86400));
            self.hour = @intCast((secs_today / 3600) % 24);
            self.minute = @intCast((secs_today / 60) % 60);
        }
    }

    /// Formats e.g. "2:27 AM" or "9:15 PM" (matches 10-foot living-room reference captures).
    pub fn formatTime12(hour: u8, minute: u8, buf: []u8) []const u8 {
        const h24 = hour % 24;
        const is_pm = h24 >= 12;
        const h12: u8 = if (h24 % 12 == 0) 12 else h24 % 12;
        const suffix = if (is_pm) "PM" else "AM";
        return std.fmt.bufPrint(buf, "{d}:{d:0>2} {s}", .{ h12, minute % 60, suffix }) catch "12:00 AM";
    }

    /// Formats 24-hour HH:MM string (e.g. "21:15").
    pub fn formatTime24(hour: u8, minute: u8, buf: []u8) []const u8 {
        return std.fmt.bufPrint(buf, "{d:0>2}:{d:0>2}", .{ hour % 24, minute % 60 }) catch "00:00";
    }

    /// Computes wall-clock finish time given remaining runtime minutes (wraps cleanly past midnight).
    pub fn computeEndsAt(self: *const WallClock, remaining_mins: u16) struct { hour: u8, minute: u8 } {
        const start_mins: u32 = @as(u32, self.hour) * 60 + @as(u32, self.minute);
        const end_mins: u32 = (start_mins + @as(u32, remaining_mins)) % (24 * 60);
        return .{
            .hour = @intCast(end_mins / 60),
            .minute = @intCast(end_mins % 60),
        };
    }

    pub fn formatNow(self: *const WallClock, buf: []u8) []const u8 {
        return formatTime12(self.hour, self.minute, buf);
    }

    pub fn formatEndsAt12(self: *const WallClock, remaining_mins: u16, buf: []u8) []const u8 {
        const end = self.computeEndsAt(remaining_mins);
        return formatTime12(end.hour, end.minute, buf);
    }

    pub fn formatEndsAt24(self: *const WallClock, remaining_mins: u16, buf: []u8) []const u8 {
        const end = self.computeEndsAt(remaining_mins);
        return formatTime24(end.hour, end.minute, buf);
    }
};

/// Formats runtime minutes as "2 hrs 55 mins" or "52 mins".
pub fn formatRuntime(mins: u16, buf: []u8) []const u8 {
    const h = mins / 60;
    const m = mins % 60;
    if (h == 0) {
        return std.fmt.bufPrint(buf, "{d} mins", .{m}) catch "0 mins";
    }
    if (m == 0) {
        return std.fmt.bufPrint(buf, "{d} {s}", .{ h, if (h == 1) "hr" else "hrs" }) catch "1 hr";
    }
    return std.fmt.bufPrint(buf, "{d} {s} {d} mins", .{ h, if (h == 1) "hr" else "hrs", m }) catch "1 hr";
}

/// Formats playback seconds as "1:12:04" or "42:18".
pub fn formatDurationSecs(secs_f: f32, buf: []u8) []const u8 {
    const secs: u32 = if (!(secs_f > 0.0)) 0 else if (secs_f >= 4.0e9) 4_000_000_000 else @intFromFloat(secs_f);
    const h = secs / 3600;
    const m = (secs % 3600) / 60;
    const s = secs % 60;
    if (h > 0) {
        return std.fmt.bufPrint(buf, "{d}:{d:0>2}:{d:0>2}", .{ h, m, s }) catch "0:00:00";
    }
    return std.fmt.bufPrint(buf, "{d}:{d:0>2}", .{ m, s }) catch "0:00";
}

/// Formats byte size as e.g. "24.8 GB" or "840 MB".
pub fn formatFileSize(bytes: u64, buf: []u8) []const u8 {
    const fbytes: f64 = @floatFromInt(bytes);
    const gb = fbytes / (1024.0 * 1024.0 * 1024.0);
    if (gb >= 1.0) {
        return std.fmt.bufPrint(buf, "{d:.1} GB", .{gb}) catch "0 GB";
    }
    const mb = fbytes / (1024.0 * 1024.0);
    return std.fmt.bufPrint(buf, "{d:.0} MB", .{mb}) catch "0 MB";
}

/// Formats runtime compactly as "2h 53m", "2h" or "52m" (Studio Sol metadata line).
pub fn formatRuntimeShort(mins: u16, buf: []u8) []const u8 {
    const h = mins / 60;
    const m = mins % 60;
    if (h == 0) return std.fmt.bufPrint(buf, "{d}m", .{m}) catch "0m";
    if (m == 0) return std.fmt.bufPrint(buf, "{d}h", .{h}) catch "1h";
    return std.fmt.bufPrint(buf, "{d}h {d:0>2}m", .{ h, m }) catch "1h";
}

/// Formats remaining minutes as "55m left" or "1h 30m left".
pub fn formatLeft(mins: u16, buf: []u8) []const u8 {
    const h = mins / 60;
    const m = mins % 60;
    if (h == 0) return std.fmt.bufPrint(buf, "{d}m left", .{m}) catch "";
    if (m == 0) return std.fmt.bufPrint(buf, "{d}h left", .{h}) catch "";
    return std.fmt.bufPrint(buf, "{d}h {d}m left", .{ h, m }) catch "";
}
