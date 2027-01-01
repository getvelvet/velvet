//! Personal data arrives through the shells' existing history-action channel. Keep
//! only what a TV needs to choose an audience or explain a Radar result. The Brain
//! owns the evidence, preferences, current room selection, and persistent identity.
const std = @import("std");
const wire = @import("kiln-core").json.cursor;
const types = @import("types.zig");
const DyeId = @import("dye.zig").DyeId;
const Allocator = std.mem.Allocator;

pub fn Text(comptime capacity: usize) type {
    return struct {
        buf: [capacity]u8 = undefined,
        len: usize = 0,

        pub fn get(self: *const @This()) []const u8 {
            return self.buf[0..self.len];
        }

        pub fn set(self: *@This(), value: []const u8) void {
            const n = types.utf8FloorLen(value, capacity);
            @memcpy(self.buf[0..n], value[0..n]);
            self.len = n;
        }

        pub fn read(self: *@This(), r: *wire.Cursor) !void {
            const s = try r.text();
            // Never turn an overlong ID into another viewer or title by truncating it.
            if (s.len > capacity) return error.InvalidHouseholdValue;
            s.copy(self.buf[0..s.len]);
            self.len = s.len;
        }
    };
}

pub const ProfileId = Text(128);
pub const MediaId = Text(256);
// Everyone, sixteen saved profiles and Guest. A temporary Tonight viewer
// can occupy one additional row while selected, without displacing a profile.
pub const ROSTER_LIMIT = 18;

pub fn temporary(id: []const u8) bool {
    return std.mem.startsWith(u8, id, "viewer:") and id.len > "viewer:".len;
}

/// PIN lengths the Brain accepts. Anything else falls back into this range.
pub const PIN_MIN = 4;
pub const PIN_MAX = 6;

pub fn pinLength(n: u8) u8 {
    return std.math.clamp(n, PIN_MIN, PIN_MAX);
}

const Profile = struct {
    id: ProfileId = .{},
    name: Text(160) = .{},
    color: DyeId = .oxblood,
    is_kids: bool = false,
    /// This profile has its own PIN (an adult or guardian profile).
    pin_required: bool = false,
    pin_length: u8 = PIN_MIN,
    /// Kids, maturity, or source restrictions. Leaving it may need the guardian PIN.
    restricted: bool = false,

    fn parse(r: *wire.Cursor) !Profile {
        var row = Profile{};
        var obj = wire.Object{};
        defer obj.deinit(r.a);
        while (try r.field(enum { id, name, color, is_kids, pin_required, pin_length, restricted }, &obj)) |key| switch (key) {
            .id => try row.id.read(r),
            .name => try row.name.read(r),
            .color => {
                var color = Text(32){};
                try color.read(r);
                row.color = DyeId.fromWire(color.get()) orelse .oxblood;
            },
            .is_kids => row.is_kids = try r.boolean() orelse false,
            .pin_required => row.pin_required = try r.boolean() orelse false,
            .pin_length => row.pin_length = pinLength(try r.uint(u8, 255) orelse PIN_MIN),
            .restricted => row.restricted = try r.boolean() orelse false,
        };
        if (row.id.len == 0 or row.name.len == 0) return error.InvalidHouseholdValue;
        return row;
    }
};

/// Why the Brain refused a profile switch.
pub const PinError = enum {
    required,
    invalid,
    locked,

    /// Unknown or future codes read as null, so the reply degrades to a plain failure.
    pub fn read(r: *wire.Cursor) !?PinError {
        const s = try r.text();
        var buf: [12]u8 = undefined;
        if (s.len > buf.len) return null;
        s.copy(buf[0..s.len]);
        return std.meta.stringToEnum(PinError, buf[0..s.len]);
    }
};

pub const Mode = enum {
    copy,
    season,
    stop,
    dismiss,

    pub fn read(r: *wire.Cursor) !?Mode {
        var tag = Text(12){};
        try tag.read(r);
        return std.meta.stringToEnum(Mode, tag.get());
    }

    pub fn label(self: Mode) []const u8 {
        return switch (self) {
            .copy => "Watch for a copy",
            .season => "Wait for full season",
            .stop => "Stop monitoring",
            .dismiss => "Dismiss arrival",
        };
    }
};

pub const RadarItem = struct {
    id: MediaId = .{},
    // Opaque arrival identity. Older Brains supply no revision.
    revision: Text(64) = .{},
    mode: Mode = .copy,
    state: Text(16) = .{},
    confidence: Text(16) = .{},
    summary: Text(320) = .{},
    newly_found: bool = false,
    arrived: bool = false,
    newly_ready: bool = false,
    season: ?u16 = null,
    episode: ?u16 = null,
    found: u16 = 0,
    total: u16 = 0,

    fn parse(r: *wire.Cursor) !RadarItem {
        var row = RadarItem{};
        var obj = wire.Object{};
        defer obj.deinit(r.a);
        while (try r.field(enum { media_id, revision, mode, state, confidence, summary, newly_found, arrived, newly_ready, season, episode, found, total }, &obj)) |key| switch (key) {
            .media_id => try row.id.read(r),
            .revision => try row.revision.read(r),
            .mode => row.mode = try Mode.read(r) orelse return error.InvalidHouseholdValue,
            .state => try row.state.read(r),
            .confidence => try row.confidence.read(r),
            .summary => try row.summary.read(r),
            .newly_found => row.newly_found = try r.boolean() orelse false,
            .arrived => row.arrived = try r.boolean() orelse false,
            .newly_ready => row.newly_ready = try r.boolean() orelse false,
            .season => row.season = try r.uint(u16, 65535),
            .episode => row.episode = try r.uint(u16, 65535),
            .found => row.found = try r.uint(u16, 65535) orelse 0,
            .total => row.total = try r.uint(u16, 65535) orelse 0,
        };
        if (row.id.len == 0) return error.InvalidHouseholdValue;
        return row;
    }

    pub fn hasArrival(self: *const RadarItem) bool {
        return self.newly_ready or self.newly_found;
    }

    pub fn badgeLabel(self: *const RadarItem, buf: []u8) []const u8 {
        if (self.newly_ready) {
            if (self.mode == .season) {
                if (self.season) |sn| return std.fmt.bufPrint(buf, "S{d} Ready", .{sn}) catch "Newly Ready";
            }
            if (self.season) |sn| {
                if (self.episode) |ep| return std.fmt.bufPrint(buf, "S{d} · E{d} Ready", .{ sn, ep }) catch "Newly Ready";
            }
            return "Newly Ready";
        }
        if (self.newly_found) {
            if (self.mode == .season) {
                if (self.season) |sn| return std.fmt.bufPrint(buf, "S{d} Found", .{sn}) catch "Source found";
            }
            return "Source found";
        }
        if (self.total > 0 and self.found > 0) {
            return std.fmt.bufPrint(buf, "Radar · {d} of {d} found", .{ self.found, self.total }) catch "Radar · Waiting";
        }
        if (std.mem.eql(u8, self.confidence.get(), "likely")) {
            return "Radar · Likely match";
        }
        if (self.mode == .season) {
            if (self.season) |sn| return std.fmt.bufPrint(buf, "Radar · Watching S{d}", .{sn}) catch "Radar · Waiting";
        }
        return "Radar · Waiting";
    }
};

fn readList(comptime Row: type, comptime max: usize, r: *wire.Cursor) ![]Row {
    if (!try r.begin('[')) return error.InvalidHouseholdValue;
    var rows: std.ArrayList(Row) = .empty;
    defer rows.deinit(r.a);
    var arr = wire.Array{};
    while (try r.nextElement(&arr)) {
        if (rows.items.len >= max or !try r.begin('{')) return error.InvalidHouseholdValue;
        try rows.append(r.a, try Row.parse(r));
    }
    return rows.toOwnedSlice(r.a);
}

/// An absent array on a failed request does not clear the last good snapshot.
pub const Payload = struct {
    profiles: ?[]Profile = null,
    coverage_tier: Text(16) = .{},
    coverage_summary: Text(160) = .{},
    outcome: Text(32) = .{},
    items: ?[]RadarItem = null,
    active_id: ProfileId = .{},
    mode: ?Mode = null,
    reset: bool = false,
    confirm_stop: bool = false,
    parental_pin_configured: bool = false,
    parental_pin_length: u8 = PIN_MIN,
    active_restricted: bool = false,
    pin_error: ?PinError = null,
    retry_after: ?u32 = null,
    attempts_left: ?u8 = null,
    pin_length: ?u8 = null,

    pub fn readProfiles(self: *Payload, r: *wire.Cursor) !void {
        if (self.profiles != null) return error.InvalidHouseholdValue;
        self.profiles = try readList(Profile, ROSTER_LIMIT + 1, r);
    }

    pub fn readCoverage(self: *Payload, r: *wire.Cursor) !void {
        if (!try r.begin('{')) return;
        var obj = wire.Object{};
        defer obj.deinit(r.a);
        while (try r.field(enum { tier, summary }, &obj)) |key| switch (key) {
            .tier => try self.coverage_tier.read(r),
            .summary => try self.coverage_summary.read(r),
        };
    }

    pub fn readItems(self: *Payload, r: *wire.Cursor) !void {
        if (self.items != null) return error.InvalidHouseholdValue;
        self.items = try readList(RadarItem, 256, r);
    }

    pub fn deinit(self: *Payload, a: Allocator) void {
        if (self.profiles) |rows| a.free(rows);
        if (self.items) |rows| a.free(rows);
    }
};

pub const Menu = enum { closed, profiles, confirm, radar, pin };
pub const WINDOW = 6;
pub const ChoiceRow = struct {
    label: []const u8,
    selected: bool = false,
    color: ?DyeId = null,
    /// Switching to this profile asks for a PIN.
    locked: bool = false,
    kids: bool = false,
};

/// PIN keypad: `1 2 3` / `4 5 6` / `7 8 9` / `⌫ 0 ✓`, then a full-width Cancel.
pub const PIN_KEYS = 13;
pub const PIN_DELETE = 9;
pub const PIN_ZERO = 10;
pub const PIN_SUBMIT = 11;
pub const PIN_CANCEL = 12;
/// Opens on the middle key so every digit is at most two presses away.
pub const PIN_HOME = 4;
/// A lockout reply without `retry_after` still waits before the next try.
pub const PIN_DEFAULT_COOLDOWN = 30;

pub fn pinKeyDigit(i: usize) ?u8 {
    return switch (i) {
        0...8 => @intCast(i + 1),
        PIN_ZERO => 0,
        else => null,
    };
}

pub fn pinKeyLabel(i: usize) []const u8 {
    return switch (i) {
        0 => "1",
        1 => "2",
        2 => "3",
        3 => "4",
        4 => "5",
        5 => "6",
        6 => "7",
        7 => "8",
        8 => "9",
        PIN_DELETE => "⌫",
        PIN_ZERO => "0",
        PIN_SUBMIT => "✓",
        else => "Cancel",
    };
}

/// Spoken names for the symbol keys.
pub fn pinKeyName(i: usize) []const u8 {
    return switch (i) {
        PIN_DELETE => "Delete",
        PIN_SUBMIT => "Done",
        else => pinKeyLabel(i),
    };
}

pub const PinTone = enum { hint, err, warn };
pub const PinStatus = struct { text: []const u8, tone: PinTone };

/// Modal rows are computed once for both the Clay renderer and the webOS snapshot.
pub const Household = struct {
    profiles: []Profile = &.{},
    coverage_tier: Text(16) = .{},
    coverage_summary: Text(160) = .{},
    saved_toast_secs: f32 = 0,
    items: []RadarItem = &.{},
    active: usize = 0,
    menu: Menu = .closed,
    return_zone: types.FocusZone = .drawer,
    index: usize = 0,
    first_visible: usize = 0,
    pending: bool = false,
    pending_mode: ?Mode = null,
    elapsed: f32 = 0,
    failed: bool = false,
    target: ProfileId = .{},
    media_id: MediaId = .{},
    season: ?u16 = null,
    episodic: bool = false,
    modes: [4]Mode = undefined,
    mode_count: usize = 0,
    parental_pin_configured: bool = false,
    parental_pin_length: u8 = PIN_MIN,
    active_restricted: bool = false,
    // PIN entry. Digits live here only until submit, Cancel, or close, and
    // never reach snapshots, accessibility labels, or logs.
    pin: [PIN_MAX]u8 = @splat(0),
    pin_len: u8 = 0,
    pin_need: u8 = PIN_MIN,
    /// Digits in flight, so the dots stay filled while the Brain checks them.
    pin_sent: u8 = 0,
    /// The switch began as "Stop and switch" during playback.
    pin_stop: bool = false,
    pin_error: ?PinError = null,
    attempts_left: ?u8 = null,
    /// Lockout seconds remaining (wall clock).
    cooldown: f32 = 0,

    pub fn savedToast(self: *const Household) ?[]const u8 {
        return if (self.saved_toast_secs > 0) "Already available · Saved" else null;
    }

    pub fn deinit(self: *Household, a: Allocator) void {
        self.wipePin();
        a.free(self.profiles);
        a.free(self.items);
        self.* = .{};
    }

    pub fn available(self: *const Household) bool {
        return self.profiles.len > 0;
    }

    pub fn activeId(self: *const Household) []const u8 {
        return if (self.available()) self.profiles[self.active].id.get() else "household";
    }

    pub fn activeName(self: *const Household) []const u8 {
        return if (self.available()) self.profiles[self.active].name.get() else "Everyone";
    }

    pub fn guest(self: *const Household) bool {
        return std.mem.eql(u8, self.activeId(), "guest");
    }

    pub fn canMonitor(self: *const Household) bool {
        if (!self.available()) return false;
        const id = self.activeId();
        return std.mem.eql(u8, id, "household") or
            (std.mem.startsWith(u8, id, "profile:") and id.len > "profile:".len);
    }

    pub fn open(self: *const Household) bool {
        return self.menu != .closed;
    }

    pub fn confirmSwitch(self: *Household) void {
        self.resetPin();
        self.menu = .confirm;
        self.focus(0); // Cancel is deliberately first.
    }

    pub fn wipePin(self: *Household) void {
        std.crypto.secureZero(u8, &self.pin);
        self.pin_len = 0;
    }

    fn resetPin(self: *Household) void {
        self.wipePin();
        self.pin_sent = 0;
        self.pin_stop = false;
        self.pin_error = null;
        self.attempts_left = null;
        self.cooldown = 0;
    }

    pub fn activeRestricted(self: *const Household) bool {
        return self.active_restricted or (self.available() and
            (self.profiles[self.active].restricted or self.profiles[self.active].is_kids));
    }

    /// Digits needed to switch to profile `i`, or null when no PIN applies.
    /// The Brain still enforces this; the TV only asks before sending.
    pub fn pinNeedFor(self: *const Household, i: usize) ?u8 {
        if (i >= self.profiles.len or i == self.active) return null;
        const p = &self.profiles[i];
        if (p.pin_required) return pinLength(p.pin_length);
        if (self.activeRestricted() and self.parental_pin_configured) return pinLength(self.parental_pin_length);
        return null;
    }

    pub fn requiresPin(self: *const Household, i: usize) bool {
        return self.pinNeedFor(i) != null;
    }

    pub fn indexOf(self: *const Household, id: []const u8) ?usize {
        for (self.profiles, 0..) |*p, i| {
            if (std.mem.eql(u8, p.id.get(), id)) return i;
        }
        return null;
    }

    pub fn pinTarget(self: *const Household) ?*const Profile {
        const i = self.indexOf(self.target.get()) orelse return null;
        return &self.profiles[i];
    }

    pub fn openPin(self: *Household, need: u8, stop: bool) void {
        self.resetPin();
        self.menu = .pin;
        self.pin_need = pinLength(need);
        self.pin_stop = stop;
        self.pending = false;
        self.failed = false;
        self.index = PIN_HOME;
        self.first_visible = 0;
    }

    /// Adopts a new PIN length from the Brain or a roster refresh. Digits typed
    /// toward the old length are wiped, never truncated or padded.
    pub fn setPinNeed(self: *Household, need: u8) void {
        const n = pinLength(need);
        if (n == self.pin_need) return;
        self.pin_need = n;
        self.wipePin();
    }

    pub fn locked(self: *const Household) bool {
        return self.cooldown > 0;
    }

    /// Appends a digit. Returns true when the PIN is complete and should be sent.
    pub fn pushDigit(self: *Household, d: u8) bool {
        if (self.locked() or self.pending or d > 9 or self.pin_len >= self.pin_need) return false;
        self.pin[self.pin_len] = '0' + d;
        self.pin_len += 1;
        self.pin_error = null;
        self.failed = false;
        return self.pin_len == self.pin_need;
    }

    pub fn popDigit(self: *Household) void {
        if (self.pin_len == 0) return;
        self.pin_len -= 1;
        self.pin[self.pin_len] = 0;
    }

    pub fn pinDigits(self: *const Household) []const u8 {
        return self.pin[0..self.pin_len];
    }

    /// Dots shown as filled: typed digits, or the sent ones while checking.
    pub fn pinEntered(self: *const Household) u8 {
        return if (self.pending) self.pin_sent else self.pin_len;
    }

    pub fn pinKeyEnabled(self: *const Household, i: usize) bool {
        if (i == PIN_CANCEL) return true;
        if (self.locked() or self.pending) return false;
        return switch (i) {
            PIN_DELETE => self.pin_len > 0,
            // Only a full-length PIN: a short submit would burn a lockout attempt.
            PIN_SUBMIT => self.pin_len == self.pin_need,
            else => i < PIN_KEYS,
        };
    }

    /// Grid moves on the keypad. Edges hold; Cancel sits below the whole grid.
    pub fn pinMove(self: *Household, action: types.DpadAction) void {
        if (self.locked()) {
            self.index = PIN_CANCEL;
            return;
        }
        const i = self.index;
        self.index = switch (action) {
            .up => if (i == PIN_CANCEL) PIN_ZERO else if (i >= 3) i - 3 else i,
            .down => if (i == PIN_CANCEL) i else if (i >= 9) PIN_CANCEL else i + 3,
            .left => if (i == PIN_CANCEL or i % 3 == 0) i else i - 1,
            .right => if (i == PIN_CANCEL or i % 3 == 2) i else i + 1,
            else => i,
        };
    }

    /// Wall-clock lockout countdown. Clears the lockout message once it ends.
    pub fn tickCooldown(self: *Household, dt: f32) void {
        if (self.cooldown <= 0) return;
        self.cooldown = @max(0, self.cooldown - dt);
        if (self.cooldown == 0 and self.pin_error == .locked) {
            self.pin_error = null;
            self.attempts_left = null;
        }
    }

    pub fn cooldownSecs(self: *const Household) u32 {
        return if (self.cooldown > 0) @intFromFloat(@ceil(self.cooldown)) else 0;
    }

    /// The modal's status line. `buf` holds formatted copy.
    pub fn pinStatus(self: *const Household, buf: []u8) PinStatus {
        if (self.locked()) {
            const secs = self.cooldownSecs();
            return .{ .tone = .warn, .text = std.fmt.bufPrint(buf, "Too many tries. Try again in {d}:{d:0>2}", .{ secs / 60, secs % 60 }) catch "Too many tries." };
        }
        if (self.pin_error == .invalid) {
            const text = if (self.attempts_left) |n|
                (if (n == 1)
                    std.fmt.bufPrint(buf, "That PIN didn’t match. 1 try left.", .{}) catch "That PIN didn’t match."
                else
                    std.fmt.bufPrint(buf, "That PIN didn’t match. {d} tries left.", .{n}) catch "That PIN didn’t match.")
            else
                "That PIN didn’t match.";
            return .{ .tone = .err, .text = text };
        }
        if (self.failed) return .{ .tone = .err, .text = "Couldn’t check that PIN. Try again." };
        if (self.pending) return .{ .tone = .hint, .text = "Checking…" };
        return .{ .tone = .hint, .text = "Use the number keys or the keypad." };
    }

    pub fn close(self: *Household) void {
        self.resetPin();
        self.menu = .closed;
        self.pending = false;
        self.pending_mode = null;
        self.failed = false;
        self.index = 0;
        self.first_visible = 0;
        self.target.len = 0;
        self.media_id.len = 0;
        self.mode_count = 0;
    }

    pub fn radarFor(self: *const Household, id: []const u8) ?*const RadarItem {
        if (id.len == 0) return null;
        for (self.items) |*item| if (types.mediaIdsMatch(item.id.get(), id)) return item;
        return null;
    }

    pub fn arrivalFor(self: *const Household, id: []const u8) ?*const RadarItem {
        const item = self.radarFor(id) orelse return null;
        return if (item.hasArrival()) item else null;
    }

    pub fn hasNewlyReady(self: *const Household) bool {
        if (!self.canMonitor()) return false;
        for (self.items) |*item| {
            if (item.id.len > 0 and item.hasArrival()) return true;
        }
        return false;
    }

    /// Optimistically clears both arrival flags when the viewer enters Detail
    /// so backing out to Saved immediately reflects acknowledgment while the
    /// silent dismiss round-trip settles.
    pub fn markDismissed(self: *Household, id: []const u8) void {
        if (id.len == 0) return;
        for (self.items) |*item| {
            if (types.mediaIdsMatch(item.id.get(), id)) {
                item.newly_ready = false;
                item.newly_found = false;
            }
        }
    }

    /// Only a confirmed unsave removes monitoring. The next full refresh replaces
    /// this snapshot, so leave the allocation intact until then.
    pub fn forgetRadar(self: *Household, id: []const u8) void {
        for (self.items) |*item| {
            if (types.mediaIdsMatch(item.id.get(), id)) item.* = .{};
        }
        if (self.menu == .radar and types.mediaIdsMatch(self.media_id.get(), id)) self.syncModes();
    }

    pub fn openRadar(self: *Household, id: []const u8, episodic: bool, sn: ?u16, zone: types.FocusZone) void {
        if (!self.canMonitor() or id.len == 0 or id.len > self.media_id.buf.len) return;
        self.close();
        self.return_zone = zone;
        self.menu = .radar;
        self.media_id.set(id);
        self.season = sn;
        self.episodic = episodic;
        self.syncModes();
    }

    pub fn syncModes(self: *Household) void {
        // An arrival can be dismissed on another screen while this menu is
        // open. Preserve the highlighted action, never retarget OK to Stop.
        const keep = if (self.mode_count != 0) self.modes[self.index] else null;
        self.mode_count = 0;
        self.addMode(.copy);
        if (self.episodic) self.addMode(.season);
        if (self.radarFor(self.media_id.get())) |item| {
            if (item.hasArrival()) self.addMode(.dismiss);
            self.addMode(.stop);
        }
        self.index = 0;
        for (self.modes[0..self.mode_count], 0..) |mode, i| {
            if (keep == mode) {
                self.index = i;
                return;
            }
            if (self.row(i).selected) self.index = i;
        }
    }

    fn addMode(self: *Household, mode: Mode) void {
        self.modes[self.mode_count] = mode;
        self.mode_count += 1;
    }

    pub fn title(self: *const Household) []const u8 {
        return switch (self.menu) {
            .closed => "",
            .profiles => "Who’s watching?",
            .confirm => "Stop playback and switch?",
            .radar => "Release Radar",
            .pin => "Enter PIN",
        };
    }

    /// "Enter PIN for {name}", formatted into `buf`.
    pub fn pinTitle(self: *const Household, buf: []u8) []const u8 {
        const p = self.pinTarget() orelse return "Enter PIN";
        return std.fmt.bufPrint(buf, "Enter PIN for {s}", .{p.name.get()}) catch "Enter PIN";
    }

    pub fn subtitle(self: *const Household) []const u8 {
        if (self.menu == .pin) return "";
        if (self.failed) return "Couldn’t save this change. Press OK to retry.";
        if (self.pending) return "Saving…";
        return switch (self.menu) {
            .closed, .pin => "",
            .profiles => if (std.mem.eql(u8, self.profiles[self.index].id.get(), "guest"))
                "Guest viewing leaves history unchanged. Saved and Radar are off."
            else if (temporary(self.profiles[self.index].id.get()))
                "Import this viewer on your phone remote to use Radar."
            else
                "Manage profiles on your phone remote.",
            .confirm => "This ends playback on this TV.",
            .radar => if (self.radarFor(self.media_id.get())) |item|
                item.summary.get()
            else if (self.coverage_summary.len > 0)
                self.coverage_summary.get()
            else if (self.episodic)
                "Save this show and check for the next episode or a complete season."
            else
                "Save this title and check for a copy that suits this TV.",
        };
    }

    pub fn count(self: *const Household) usize {
        return switch (self.menu) {
            .closed => 0,
            .profiles => self.profiles.len,
            .confirm => 2,
            .radar => self.mode_count,
            .pin => PIN_KEYS,
        };
    }

    /// Scroll only when focus reaches a hidden row. Moving a pointer over a
    /// visible row must not scroll a different profile under the next click.
    pub fn focus(self: *Household, index: usize) void {
        if (self.index != index) self.failed = false;
        self.index = index;
        self.first_visible = std.math.clamp(self.windowStart(), (index + 1) -| WINDOW, index);
    }

    pub fn windowStart(self: *const Household) usize {
        return @min(self.first_visible, self.count() -| WINDOW);
    }

    pub fn windowEnd(self: *const Household) usize {
        return @min(self.count(), self.windowStart() + WINDOW);
    }

    pub fn row(self: *const Household, i: usize) ChoiceRow {
        return switch (self.menu) {
            .closed => unreachable,
            .profiles => .{
                .label = self.profiles[i].name.get(),
                .selected = i == self.active,
                .color = self.profiles[i].color,
                .locked = self.requiresPin(i),
                .kids = self.profiles[i].is_kids,
            },
            .confirm => .{ .label = if (i == 0) "Cancel" else "Stop and switch" },
            .radar => blk: {
                const mode = self.modes[i];
                const selected = if (self.radarFor(self.media_id.get())) |item|
                    mode == item.mode and (self.season == null or self.season == item.season)
                else
                    false;
                break :blk .{ .label = mode.label(), .selected = selected };
            },
            .pin => .{ .label = pinKeyLabel(i) },
        };
    }
};
