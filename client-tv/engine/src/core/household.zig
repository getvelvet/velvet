//! Personal data arrives through the shells' existing history-action channel. Keep
//! only what a TV needs to choose an audience or explain a Radar result. The Brain
//! owns the evidence, preferences, current room selection, and persistent identity.
const std = @import("std");
const wire = @import("kiln-core").json.cursor;
const types = @import("types.zig");
const DyeId = @import("dye.zig").DyeId;
const Allocator = std.mem.Allocator;

fn Text(comptime capacity: usize) type {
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

const Profile = struct {
    id: ProfileId = .{},
    name: Text(160) = .{},
    color: DyeId = .oxblood,

    fn parse(r: *wire.Cursor) !Profile {
        var row = Profile{};
        var obj = wire.Object{};
        defer obj.deinit(r.a);
        while (try r.field(enum { id, name, color }, &obj)) |key| switch (key) {
            .id => try row.id.read(r),
            .name => try row.name.read(r),
            .color => {
                var color = Text(32){};
                try color.read(r);
                row.color = DyeId.fromWire(color.get()) orelse .oxblood;
            },
        };
        if (row.id.len == 0 or row.name.len == 0) return error.InvalidHouseholdValue;
        return row;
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
    summary: Text(320) = .{},
    newly_ready: bool = false,
    season: ?u16 = null,

    fn parse(r: *wire.Cursor) !RadarItem {
        var row = RadarItem{};
        var obj = wire.Object{};
        defer obj.deinit(r.a);
        while (try r.field(enum { media_id, revision, mode, summary, newly_ready, season }, &obj)) |key| switch (key) {
            .media_id => try row.id.read(r),
            .revision => try row.revision.read(r),
            .mode => row.mode = try Mode.read(r) orelse return error.InvalidHouseholdValue,
            .summary => try row.summary.read(r),
            .newly_ready => row.newly_ready = try r.boolean() orelse false,
            .season => row.season = try r.uint(u16, 65535),
        };
        if (row.id.len == 0) return error.InvalidHouseholdValue;
        return row;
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
    items: ?[]RadarItem = null,
    active_id: ProfileId = .{},
    mode: ?Mode = null,
    reset: bool = false,
    confirm_stop: bool = false,

    pub fn readProfiles(self: *Payload, r: *wire.Cursor) !void {
        if (self.profiles != null) return error.InvalidHouseholdValue;
        self.profiles = try readList(Profile, ROSTER_LIMIT + 1, r);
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

pub const Menu = enum { closed, profiles, confirm, radar };
pub const WINDOW = 6;
pub const ChoiceRow = struct {
    label: []const u8,
    selected: bool = false,
    color: ?DyeId = null,
};

/// Modal rows are computed once for both the Clay renderer and the webOS snapshot.
pub const Household = struct {
    profiles: []Profile = &.{},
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

    pub fn deinit(self: *Household, a: Allocator) void {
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
        self.menu = .confirm;
        self.focus(0); // Cancel is deliberately first.
    }

    pub fn close(self: *Household) void {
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
        return if (item.newly_ready) item else null;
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
            if (item.newly_ready) self.addMode(.dismiss);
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
        };
    }

    pub fn subtitle(self: *const Household) []const u8 {
        if (self.failed) return "Couldn’t save this change. Press OK to retry.";
        if (self.pending) return "Saving…";
        return switch (self.menu) {
            .closed => "",
            .profiles => if (std.mem.eql(u8, self.profiles[self.index].id.get(), "guest"))
                "Guest viewing leaves history unchanged. Saved and Radar are off."
            else if (temporary(self.profiles[self.index].id.get()))
                "Import this viewer on your phone remote to use Radar."
            else
                "Manage profiles on your phone remote.",
            .confirm => "This ends playback on this TV.",
            .radar => if (self.radarFor(self.media_id.get())) |item|
                item.summary.get()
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
            .profiles => .{ .label = self.profiles[i].name.get(), .selected = i == self.active, .color = self.profiles[i].color },
            .confirm => .{ .label = if (i == 0) "Cancel" else "Stop and switch" },
            .radar => blk: {
                const mode = self.modes[i];
                const selected = if (self.radarFor(self.media_id.get())) |item|
                    mode == item.mode and (self.season == null or self.season == item.season)
                else
                    false;
                break :blk .{ .label = mode.label(), .selected = selected };
            },
        };
    }
};
