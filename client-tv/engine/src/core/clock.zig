const std = @import("std");
const builtin = @import("builtin");

// `time.h` translated per target by `b.addTranslateC` (build.zig), so `time_t` stays exact.
const c_time = if (builtin.link_libc) @import("c_time") else struct {};

const wasm_clock = if (builtin.target.os.tag == .freestanding) struct {
    extern "env" fn velvet_host_now_unix() f64;
    extern "env" fn velvet_host_utc_offset_secs() i32;
} else struct {};

/// TLS-free POSIX clock reads (Zig 0.17 removed `std.time.Timer`/`timestamp`; `std.Io.Threaded`
/// holds `threadlocal`s that bionic < API 29 cannot load, so it must never reach the Android `.so`).
/// libc targets use `std.c`, libc-free Linux hosts the vDSO-backed `std.os.linux`; others read 0.
fn clockNs(comptime clk: enum { realtime, monotonic }) u64 {
    const Sys = if (builtin.link_libc) std.c else if (builtin.os.tag == .linux) std.os.linux else return 0;
    var ts: Sys.timespec = undefined;
    const id: Sys.CLOCK = if (clk == .realtime) .REALTIME else .MONOTONIC;
    if (Sys.clock_gettime(id, &ts) != 0) return 0;
    return @as(u64, @intCast(@max(ts.sec, 0))) * std.time.ns_per_s + @as(u64, @intCast(@max(ts.nsec, 0)));
}

/// Monotonic nanoseconds for frame/stage timing (0 when the target has no clock).
pub fn monotonicNs() u64 {
    return clockNs(.monotonic);
}

/// Wall-clock seconds since the Unix epoch (0 when unavailable).
pub fn unixSeconds() i64 {
    return @intCast(clockNs(.realtime) / std.time.ns_per_s);
}

/// Lap timer over `monotonicNs` with the shape of the removed `std.time.Timer`.
pub const Stopwatch = struct {
    start_ns: u64,

    pub fn start() Stopwatch {
        return .{ .start_ns = monotonicNs() };
    }

    pub fn read(self: *const Stopwatch) u64 {
        return monotonicNs() -| self.start_ns;
    }

    pub fn lap(self: *Stopwatch) u64 {
        const now = monotonicNs();
        defer self.start_ns = now;
        return now -| self.start_ns;
    }
};

pub const CivilDate = struct {
    year: i32,
    month: u8, // 1..12
    day: u8, // 1..31
    wday: u8, // 0=Sunday..6=Saturday
};

/// Howard Hinnant's proleptic Gregorian civil-to-days algorithm (days since 1970-01-01).
pub fn daysFromCivil(year: i32, month: u8, day: u8) i64 {
    const y: i64 = @as(i64, year) - @as(i64, if (month <= 2) 1 else 0);
    const era: i64 = @divFloor(y, 400);
    const yoe: i64 = y - era * 400; // [0, 399]
    const m: i64 = month;
    const d: i64 = day;
    const doy: i64 = @divTrunc(153 * (m + (if (m > 2) @as(i64, -3) else @as(i64, 9))) + 2, 5) + d - 1; // [0, 365]
    const doe: i64 = yoe * 365 + @divTrunc(yoe, 4) - @divTrunc(yoe, 100) + doy; // [0, 146096]
    return era * 146097 + doe - 719468;
}

/// Howard Hinnant's proleptic Gregorian days-to-civil algorithm (from days since 1970-01-01).
pub fn civilFromDays(z_in: i64) CivilDate {
    const z = z_in + 719468;
    const era: i64 = @divFloor(z, 146097);
    const doe: i64 = z - era * 146097; // [0, 146096]
    const yoe: i64 = @divTrunc(doe - @divTrunc(doe, 1460) + @divTrunc(doe, 36524) - @divTrunc(doe, 146096), 365); // [0, 399]
    const y: i64 = yoe + era * 400;
    const doy: i64 = doe - (365 * yoe + @divTrunc(yoe, 4) - @divTrunc(yoe, 100)); // [0, 365]
    const mp: i64 = @divTrunc(5 * doy + 2, 153); // [0, 11]
    const d: i64 = doy - @divTrunc(153 * mp + 2, 5) + 1; // [1, 31]
    const m: i64 = mp + (if (mp < 10) @as(i64, 3) else @as(i64, -9)); // [1, 12]
    const year: i32 = @intCast(y + (if (m <= 2) @as(i64, 1) else @as(i64, 0)));
    const wday: u8 = @intCast(@mod(z_in + 4, 7)); // 1970-01-01 was Thursday (4)
    return .{
        .year = year,
        .month = @intCast(m),
        .day = @intCast(d),
        .wday = wday,
    };
}

const WEEKDAYS = [_][]const u8{
    "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday",
};

const SHORT_WEEKDAYS = [_][]const u8{
    "Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat",
};

const MONTHS = [_][]const u8{
    "Jan", "Feb", "Mar", "Apr", "May", "Jun",
    "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
};

const FULL_MONTHS = [_][]const u8{
    "January", "February", "March",     "April",   "May",      "June",
    "July",    "August",   "September", "October", "November", "December",
};

pub const WallClock = struct {
    hour: u8 = 21, // 0..23
    minute: u8 = 15, // 0..59
    year: i32 = 2026,
    month: u8 = 11, // 1..12
    day: u8 = 29, // 1..31
    wday: u8 = 0, // 0=Sunday..6=Saturday
    utc_offset_secs: i32 = 0,
    override_enabled: bool = false,
    accum_secs: f32 = 0.0,
    sync_accum_secs: f32 = 10.0,

    pub fn setFixed(self: *WallClock, hour: u8, minute: u8) void {
        self.setFixedDate(hour, minute, 2026, 11, 29, 0);
    }

    pub fn setFixedDate(self: *WallClock, hour: u8, minute: u8, year: i32, month: u8, day: u8, wday: u8) void {
        self.hour = hour % 24;
        self.minute = minute % 60;
        self.year = year;
        self.month = std.math.clamp(month, 1, 12);
        self.day = std.math.clamp(day, 1, 31);
        self.wday = wday % 7;
        self.utc_offset_secs = 0;
        self.override_enabled = true;
        self.accum_secs = 0.0;
    }

    pub fn advance(self: *WallClock, dt: f32) void {
        if (self.override_enabled) {
            self.accum_secs += dt;
            while (self.accum_secs >= 60.0) {
                self.accum_secs -= 60.0;
                const total = @as(u32, self.hour) * 60 + @as(u32, self.minute) + 1;
                if (total >= 24 * 60) {
                    const next_day = civilFromDays(daysFromCivil(self.year, self.month, self.day) + 1);
                    self.year = next_day.year;
                    self.month = next_day.month;
                    self.day = next_day.day;
                    self.wday = next_day.wday;
                }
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
                const yr: i32 = @intCast(tm_local.tm_year + 1900);
                const mo: u8 = @intCast(@mod(tm_local.tm_mon, 12) + 1);
                const dy: u8 = @intCast(std.math.clamp(tm_local.tm_mday, 1, 31));
                const wd: u8 = @intCast(@mod(tm_local.tm_wday, 7));
                const hr: u8 = @intCast(@mod(tm_local.tm_hour, 24));
                const mn: u8 = @intCast(@mod(tm_local.tm_min, 60));
                const sc: u8 = @intCast(std.math.clamp(tm_local.tm_sec, 0, 59));
                self.hour = hr;
                self.minute = mn;
                self.year = yr;
                self.month = mo;
                self.day = dy;
                self.wday = wd;
                const local_secs = daysFromCivil(yr, mo, dy) * 86400 + @as(i64, hr) * 3600 + @as(i64, mn) * 60 + @as(i64, sc);
                const off = std.math.clamp(local_secs - @as(i64, now), -50400, 50400);
                self.utc_offset_secs = @intCast(off);
                return;
            }
        }
        if (comptime builtin.target.os.tag == .freestanding) {
            const raw_now = wasm_clock.velvet_host_now_unix();
            if (std.math.isFinite(raw_now) and raw_now > 0.0) {
                const now_secs: i64 = @intFromFloat(@floor(raw_now));
                const off: i64 = std.math.clamp(@as(i64, wasm_clock.velvet_host_utc_offset_secs()), -50400, 50400);
                const local_secs = now_secs + off;
                const days = @divFloor(local_secs, 86400);
                const civil = civilFromDays(days);
                const secs_today: u64 = @intCast(@mod(local_secs, 86400));
                self.hour = @intCast((secs_today / 3600) % 24);
                self.minute = @intCast((secs_today / 60) % 60);
                self.year = civil.year;
                self.month = civil.month;
                self.day = civil.day;
                self.wday = civil.wday;
                self.utc_offset_secs = @intCast(off);
            }
            return;
        }
        const ts = unixSeconds();
        if (ts > 0) {
            const days = @divFloor(ts, 86400);
            const civil = civilFromDays(days);
            const secs_today: u64 = @intCast(@mod(ts, 86400));
            self.hour = @intCast((secs_today / 3600) % 24);
            self.minute = @intCast((secs_today / 60) % 60);
            self.year = civil.year;
            self.month = civil.month;
            self.day = civil.day;
            self.wday = civil.wday;
            self.utc_offset_secs = 0;
        }
    }

    /// Formats a UTC epoch timestamp relative to the local calendar date:
    /// "" (<=0), "today" (<=0d), "yesterday" (1d), weekday (2..6d), "Nov 12" (same year), "Nov 12, 2024" (prior year).
    pub fn formatRelativeDate(self: *const WallClock, epoch_secs: i64, buf: []u8) []const u8 {
        if (epoch_secs <= 0) return "";
        const local_epoch = epoch_secs + @as(i64, self.utc_offset_secs);
        const item_days = @divFloor(local_epoch, 86400);
        const item_date = civilFromDays(item_days);
        const today_days = daysFromCivil(self.year, self.month, self.day);
        const day_diff = today_days - item_days;
        if (day_diff <= 0) return "today";
        if (day_diff == 1) return "yesterday";
        if (day_diff <= 6) return WEEKDAYS[item_date.wday % 7];
        const mon = MONTHS[std.math.clamp(item_date.month, 1, 12) - 1];
        if (item_date.year == self.year) {
            return std.fmt.bufPrint(buf, "{s} {d}", .{ mon, item_date.day }) catch "";
        }
        return std.fmt.bufPrint(buf, "{s} {d}, {d}", .{ mon, item_date.day, item_date.year }) catch "";
    }

    /// Watch dates on a Connection Wall: "today" / "yesterday" / weekday within a week,
    /// otherwise the month and year ("March 2024").
    pub fn formatMonthYear(self: *const WallClock, epoch_secs: i64, buf: []u8) []const u8 {
        if (epoch_secs <= 0) return "";
        const local_epoch = epoch_secs + @as(i64, self.utc_offset_secs);
        const item_days = @divFloor(local_epoch, 86400);
        const today_days = daysFromCivil(self.year, self.month, self.day);
        if (today_days - item_days <= 6) return self.formatRelativeDate(epoch_secs, buf);
        const item_date = civilFromDays(item_days);
        const mon = FULL_MONTHS[std.math.clamp(item_date.month, 1, 12) - 1];
        return std.fmt.bufPrint(buf, "{s} {d}", .{ mon, item_date.year }) catch "";
    }

    /// Formats an airing UTC epoch relative to the local wall clock in 12-hour living-room time:
    /// "In 25 min", "Tonight 11:30 PM", "Today 3:00 PM", "Tomorrow 11:30 PM", "Sat 11:30 PM",
    /// "Dec 13", or "Aired Sat" / "Aired today" / "Aired yesterday" for past airings.
    pub fn formatAiring(self: *const WallClock, epoch_secs: i64, buf: []u8) []const u8 {
        // Reject out-of-range epochs (before 2000-01-01 or after 2100-01-01) before arithmetic.
        if (epoch_secs < 946684800 or epoch_secs > 4102444800) return "";
        const local_target = epoch_secs + @as(i64, self.utc_offset_secs);
        const target_days = @divFloor(local_target, 86400);
        const target_date = civilFromDays(target_days);
        const target_secs_day: u64 = @intCast(@mod(local_target, 86400));
        const target_hour: u8 = @intCast((target_secs_day / 3600) % 24);
        const target_min: u8 = @intCast((target_secs_day / 60) % 60);

        const today_days = daysFromCivil(self.year, self.month, self.day);
        const local_now = today_days * 86400 + @as(i64, self.hour) * 3600 + @as(i64, self.minute) * 60;
        const delta_secs = local_target - local_now;
        const day_diff = target_days - today_days;

        if (delta_secs < 0) {
            const past_days = -day_diff;
            if (past_days <= 0) return "Aired today";
            if (past_days == 1) return "Aired yesterday";
            if (past_days <= 6) {
                return std.fmt.bufPrint(buf, "Aired {s}", .{SHORT_WEEKDAYS[target_date.wday % 7]}) catch "";
            }
            // Hide stale past airings older than 6 days.
            return "";
        }

        // Guard 3570..3599s from rounding to "In 60 min"; roll into Today/Tonight {time12}.
        if (delta_secs < 3570) {
            const mins: i64 = @max(1, @divTrunc(delta_secs + 30, 60));
            return std.fmt.bufPrint(buf, "In {d} min", .{mins}) catch "";
        }

        var tbuf: [16]u8 = undefined;
        const t12 = formatTime12(target_hour, target_min, &tbuf);
        if (day_diff == 0) {
            const prefix = if (target_hour >= 18) "Tonight" else "Today";
            return std.fmt.bufPrint(buf, "{s} {s}", .{ prefix, t12 }) catch "";
        }
        if (day_diff == 1) {
            return std.fmt.bufPrint(buf, "Tomorrow {s}", .{t12}) catch "";
        }
        if (day_diff <= 6) {
            return std.fmt.bufPrint(buf, "{s} {s}", .{ SHORT_WEEKDAYS[target_date.wday % 7], t12 }) catch "";
        }
        const mon = MONTHS[std.math.clamp(target_date.month, 1, 12) - 1];
        return std.fmt.bufPrint(buf, "{s} {d}", .{ mon, target_date.day }) catch "";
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
