//! Wasm32 core ABI adapter: single growable input arena, FeedKind dispatch,
//! zero-copy FrameBlock, dirty-region JSON snapshots, and NUL-delimited command drain.
//!
//! Inputs mark the regions they can change in `dirty_mask`; `tick` re-serializes only those
//! (plus everything once per `PERIODIC_REFRESH_SECS` for timer-driven changes).

const std = @import("std");
const core = @import("../core/core.zig");
const fb = @import("frame_block.zig");
const snap = @import("snapshot.zig");

pub const ABI_VERSION: u32 = fb.ABI_VERSION;
pub const ALL_REGIONS: u32 = (@as(u32, 1) << fb.REGION_COUNT) - 1;
/// Timer-driven state (clock minute, countdowns, load timeouts) reaches the shell within this.
pub const PERIODIC_REFRESH_SECS: f32 = 0.25;
pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;

pub const FeedKind = enum(u32) {
    home = 1,
    feed = 2,
    discovery = 3,
    series = 4,
    streams = 5,
    pairing = 6,
    resume_prompt = 7,
    playback_queue = 8,
    settings = 9,
    playback_tracks = 10,
    playback_info = 11,
    video_geometry = 12,
    history_action = 13,
    connections = 14,
    connection_wall = 15,
    subtitle_settings = 16,
    nav_sound = 17,
    playback_meta = 18,
    search_query = 19,
    brain_update = 20,
    service_status = 21,
    library_facets = 22,
    /// Both answer the `load_*` whose `gen` comes back as `arg`.
    collection = 23,
    extras = 24,

    pub fn fromCode(code: u32) ?FeedKind {
        inline for (@typeInfo(FeedKind).@"enum".field_values) |f_value| {
            if (code == f_value) return @fromBackingInt(@intCast(f_value));
        }
        return null;
    }
};

pub const WasmCore = struct {
    allocator: std.mem.Allocator,
    state: core.AppState,
    frame: fb.FrameBlock = .{},
    snapshots: snap.SnapshotTracker,
    input_buf: std.ArrayList(u8) = .empty,
    cmd_buf: std.array_list.Aligned(u8, .@"4") = .empty,
    pb_title_buf: [160]u8 = @splat(0),
    pb_title_len: usize = 0,
    pb_badge_buf: [160]u8 = @splat(0),
    pb_badge_len: usize = 0,
    /// Regions an input may have changed since the last refresh.
    dirty_mask: u32 = ALL_REGIONS,
    was_low_rate: bool = false,
    tick_accum: f32 = 0.0,
    refresh_interval: f32 = PERIODIC_REFRESH_SECS,

    pub fn init(allocator: std.mem.Allocator, flags: u32) !*WasmCore {
        const self = try allocator.create(WasmCore);
        self.* = .{
            .allocator = allocator,
            .state = core.AppState.init(allocator),
            .snapshots = snap.SnapshotTracker.init(allocator),
        };
        if ((flags & 1) != 0) self.state.reduced_motion = true;
        if ((flags & 2) != 0) self.state.web_platform = .webos;
        if ((flags & 4) != 0) self.state.web_platform = .tizen;
        self.frame.syncFromState(&self.state);
        _ = self.snapshots.refresh(&self.state, &self.frame, ALL_REGIONS);
        self.dirty_mask = 0;
        return self;
    }

    pub fn deinit(self: *WasmCore) void {
        self.input_buf.deinit(self.allocator);
        std.crypto.secureZero(u8, self.cmd_buf.items);
        self.cmd_buf.deinit(self.allocator);
        self.snapshots.deinit();
        self.state.deinit();
        self.allocator.destroy(self);
    }

    pub fn ensureInputBuffer(self: *WasmCore, cap: usize) ?[*]u8 {
        if (cap > MAX_INPUT_BYTES) return null;
        const target = @max(cap, 4096);
        self.input_buf.ensureTotalCapacity(self.allocator, target) catch return null;
        self.input_buf.items.len = target;
        return self.input_buf.items.ptr;
    }

    /// `arg` hands back the `gen` of the command a body answers. For `.feed` that is above bit 0,
    /// which says the page is an append. For `.home` bit 0 says the shell saved this one earlier.
    pub fn feed(self: *WasmCore, kind: FeedKind, len: usize, arg: u32) i32 {
        if (len > self.input_buf.items.len) return -1;
        const payload = self.input_buf.items[0..len];
        const viewer_epoch = self.state.viewer_epoch;
        const res: anyerror!void = switch (kind) {
            .home => self.state.setHomeJsonWithOrigin(payload, arg & 1 != 0),
            .feed => self.state.answerFeed(payload, arg & 1 != 0, arg >> 1),
            .discovery => self.state.setDiscoveryJson(payload),
            .library_facets => self.state.setLibraryFacetsJson(payload),
            .collection => self.state.answerCollection(payload, arg),
            .extras => self.state.answerExtras(payload, arg),
            .series => self.state.setSeriesJson(payload),
            .streams => self.state.setStreamsJson(payload),
            .pairing => self.state.setPairingJson(payload),
            .resume_prompt => self.state.setResumePromptJson(payload),
            .playback_queue => self.state.setPlaybackQueueJson(payload),
            .settings => self.state.setSettingsJson(payload),
            .playback_tracks => self.state.setPlaybackTracksJson(payload),
            .playback_info => self.state.setPlaybackInfoJson(payload),
            .video_geometry => self.state.setVideoGeometryJson(payload),
            .history_action => self.state.setHistoryActionJson(payload),
            .connections => self.state.setConnectionsJson(payload),
            .connection_wall => self.state.setConnectionWallJson(payload),
            .subtitle_settings => blk: {
                // "style|size|stream_styling"
                var it = std.mem.splitScalar(u8, payload, '|');
                const st = it.next() orelse "";
                const sz = it.next() orelse "";
                const ss = it.next() orelse "";
                self.state.setSubtitleSettings(st, sz, ss);
                break :blk {};
            },
            .nav_sound => blk: {
                self.state.setNavSound(payload);
                break :blk {};
            },
            .playback_meta => blk: {
                // "title\0badge"
                var it = std.mem.splitScalar(u8, payload, 0);
                const t = it.next() orelse "";
                const b = it.next() orelse "";
                const tn = core.types.utf8FloorLen(t, self.pb_title_buf.len);
                @memcpy(self.pb_title_buf[0..tn], t[0..tn]);
                self.pb_title_len = tn;
                const bn = core.types.utf8FloorLen(b, self.pb_badge_buf.len);
                @memcpy(self.pb_badge_buf[0..bn], b[0..bn]);
                self.pb_badge_len = bn;
                break :blk {};
            },
            // Fails silent: a malformed body clears the notice and still counts as fed.
            .service_status => self.state.setServiceStatusJson(payload),
            .brain_update => blk: {
                self.state.setBrainUpdateJson(payload) catch {};
                break :blk {};
            },
            .search_query => blk: {
                const n = core.types.utf8FloorLen(payload, self.state.search_query_buf.len);
                @memcpy(self.state.search_query_buf[0..n], payload[0..n]);
                self.state.search_query_len = n;
                break :blk {};
            },
        };
        res catch {
            // A body that does not parse still ends the wait for it, and the screen has to show that.
            self.dirty_mask = ALL_REGIONS;
            return -2;
        };
        if (viewer_epoch != self.state.viewer_epoch) {
            // Playback metadata is carried separately from the clock. A clock
            // update from the new room must never reapply the old title.
            self.pb_title_len = 0;
            self.pb_badge_len = 0;
            self.snapshots.invalidateViewer(&self.frame);
        }
        self.dirty_mask = ALL_REGIONS;
        return 0;
    }

    /// `arg` as in `feed`.
    pub fn feedFailed(self: *WasmCore, kind: FeedKind, arg: u32) void {
        switch (kind) {
            .feed => self.state.failFeed(arg >> 1),
            .series => self.state.onSeriesFailed(),
            .library_facets => self.state.onLibraryFacetsFailed(),
            .collection => self.state.failCollection(arg),
            else => {},
        }
        self.dirty_mask = ALL_REGIONS;
    }

    pub fn setPlaybackClock(self: *WasmCore, flags: u32, pos: f32, dur: f32) void {
        const playing = (flags & 1) != 0;
        const paused = (flags & 2) != 0;
        // A position-only clock update (the player's ~4 Hz timeupdate) can only move the
        // playback region; anything it trips on a timer is caught by the periodic refresh.
        const transport_changed = playing != self.state.playback.active or paused != self.state.playback.paused;
        self.state.setPlaybackState(
            playing,
            paused,
            pos,
            dur,
            self.pb_title_buf[0..self.pb_title_len],
            self.pb_badge_buf[0..self.pb_badge_len],
        );
        self.dirty_mask |= if (transport_changed) ALL_REGIONS else fb.Region.playback.bit();
    }

    pub fn onDpad(self: *WasmCore, code: i32, repeat: bool) void {
        if (core.DpadAction.fromCode(code)) |act| {
            self.state.onDpadRepeat(act, repeat);
            self.dirty_mask = ALL_REGIONS;
        }
    }

    pub fn onSeekInput(self: *WasmCore, dir: i32, repeat: bool) void {
        if (dir == 0) return;
        self.state.onSeekInput(if (dir < 0) -1 else 1, repeat);
        self.dirty_mask = ALL_REGIONS;
    }

    pub fn onPointer(self: *WasmCore, kind_code: u32, zone_code: u32, index: u32) u32 {
        const kind = core.pointer.PointerKind.fromCode(kind_code) orelse return 0;
        const zone = core.pointer.zoneFromCode(zone_code) orelse return 0;
        if (core.pointer.handle(&self.state, kind, zone, index)) {
            self.dirty_mask = ALL_REGIONS;
            return 1;
        }
        return 0;
    }

    /// Advance springs & timers, refresh FrameBlock and the dirty regions' cached JSON.
    /// Status bits match Android `frame_status`:
    ///   bit 0 (1): needsNextFrame
    ///   bit 1 (2): commands pending
    ///   bit 2 (4): transparent playback
    ///   bit 3 (8): wantsLowRateFrames (~4 Hz idle)
    ///   bit 4 (16): at least one region_rev bumped
    pub fn tick(self: *WasmCore, dt: f32) u32 {
        const safe_dt = if (std.math.isFinite(dt) and dt >= 0.0) @min(dt, 0.25) else 0.016;
        const max_motion_dt: f32 = if (self.was_low_rate) 1.0 / 60.0 else 0.1;
        self.state.updateWithMotionCap(safe_dt, max_motion_dt);
        self.frame.syncFromState(&self.state);

        self.tick_accum += safe_dt;
        var mask = self.dirty_mask;
        if (self.tick_accum >= self.refresh_interval) mask = ALL_REGIONS;
        // The lockout countdown and "Checking…" change without input. Overlay
        // bytes are compared before a revision bump, so this stays cheap.
        if (self.state.household.menu == .pin) mask |= fb.Region.overlays.bit();
        var rev_bumped = false;
        if (mask != 0) {
            if (mask == ALL_REGIONS) self.tick_accum = 0.0;
            self.dirty_mask = 0;
            rev_bumped = self.snapshots.refresh(&self.state, &self.frame, mask) != 0;
        }

        var status: u32 = if (self.state.needsNextFrame()) 1 else 0;
        if (self.state.commands.items.len != 0) status |= 2;
        if (self.state.transparentPlayback()) status |= 4;
        if ((status & 1) == 0 and self.state.wantsLowRateFrames()) status |= 8;
        if (rev_bumped) status |= 16;
        self.was_low_rate = ((status & 1) == 0) and ((status & 8) != 0);
        return status;
    }

    /// Length-prefixed JSON for the regions in `mask`, served from the per-region cache. A
    /// region an input dirtied since the last `tick` is refreshed first so an on-demand read
    /// never returns stale bytes.
    pub fn snapshot(self: *WasmCore, mask: u32) [*]const u8 {
        const stale = self.dirty_mask & mask;
        if (stale != 0) {
            self.frame.syncFromState(&self.state);
            _ = self.snapshots.refresh(&self.state, &self.frame, stale);
            self.dirty_mask &= ~stale;
        }
        return self.snapshots.buildSnapshot(mask);
    }

    /// Drain all pending commands into `{u32 byte_len, cmd1\0cmd2\0...}`.
    /// Commands can carry PIN digits: the previous batch is wiped before reuse, and
    /// the buffer grows (and so frees its old block) only while it holds no command.
    pub fn drainCommands(self: *WasmCore) [*]const u8 {
        std.crypto.secureZero(u8, self.cmd_buf.items);
        self.cmd_buf.clearRetainingCapacity();
        var need: usize = 4;
        for (self.state.commands.items) |cmd| need += cmd.len + 1;
        self.cmd_buf.ensureTotalCapacity(self.allocator, need) catch return &snap.EMPTY_HEADER;
        self.cmd_buf.appendNTimesAssumeCapacity(0, 4);
        while (self.state.popCommand()) |cmd| {
            defer {
                std.crypto.secureZero(u8, cmd);
                self.allocator.free(cmd);
            }
            self.cmd_buf.appendSliceAssumeCapacity(cmd);
            self.cmd_buf.appendAssumeCapacity(0);
        }
        const payload_len: u32 = @intCast(self.cmd_buf.items.len - 4);
        std.mem.writeInt(u32, self.cmd_buf.items[0..4], payload_len, .little);
        return self.cmd_buf.items.ptr;
    }

    pub fn pollNavSound(self: *WasmCore) i32 {
        return @backingInt(self.state.pollNavSound());
    }
};
