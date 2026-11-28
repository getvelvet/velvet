const std = @import("std");

pub const MediaKind = enum {
    movie,
    series,
    anime,

    pub fn fromStr(s: []const u8) MediaKind {
        if (std.mem.eql(u8, s, "series") or std.mem.eql(u8, s, "tv")) return .series;
        if (std.mem.eql(u8, s, "anime")) return .anime;
        return .movie;
    }

    pub fn toWire(self: MediaKind) []const u8 {
        return switch (self) {
            .movie => "movie",
            .series => "series",
            .anime => "anime",
        };
    }
};

pub const CardStyle = enum {
    poster,
    landscape,

    pub fn fromStr(s: []const u8) CardStyle {
        if (std.mem.eql(u8, s, "landscape")) return .landscape;
        return .poster;
    }
};

pub const OpticalAudioBadge = enum {
    optical_native,
    optical_downmix,
    optical_heavy,
    unknown,

    pub fn fromStr(s: []const u8) OpticalAudioBadge {
        if (std.mem.eql(u8, s, "optical_native")) return .optical_native;
        if (std.mem.eql(u8, s, "optical_downmix")) return .optical_downmix;
        if (std.mem.eql(u8, s, "optical_heavy")) return .optical_heavy;
        return .unknown;
    }

    pub fn label(self: OpticalAudioBadge) []const u8 {
        return switch (self) {
            .optical_native => "OPTICAL NATIVE",
            .optical_downmix => "DOWNMIX",
            .optical_heavy => "HEAVY",
            .unknown => "AUDIO",
        };
    }
};

pub const Rgb = struct {
    r: f32,
    g: f32,
    b: f32,

    pub fn fromU8(rgb: [3]u8) Rgb {
        return .{
            .r = @as(f32, @floatFromInt(rgb[0])) / 255.0,
            .g = @as(f32, @floatFromInt(rgb[1])) / 255.0,
            .b = @as(f32, @floatFromInt(rgb[2])) / 255.0,
        };
    }

    pub fn toU8(self: Rgb) [3]u8 {
        return .{
            @intFromFloat(std.math.clamp(self.r * 255.0 + 0.5, 0.0, 255.0)),
            @intFromFloat(std.math.clamp(self.g * 255.0 + 0.5, 0.0, 255.0)),
            @intFromFloat(std.math.clamp(self.b * 255.0 + 0.5, 0.0, 255.0)),
        };
    }

    pub fn lerp(a: Rgb, b: Rgb, t: f32) Rgb {
        const k = std.math.clamp(t, 0.0, 1.0);
        return .{
            .r = a.r + (b.r - a.r) * k,
            .g = a.g + (b.g - a.g) * k,
            .b = a.b + (b.b - a.b) * k,
        };
    }
};

pub const AdaptivePalette = struct {
    focus_rgb: [3]u8 = .{ 139, 124, 255 }, // Velvet Iris (#8B7CFF)
    ambient_rgb: [3]u8 = .{ 22, 18, 34 }, // Deep Obsidian Plum
    on_focus_rgb: [3]u8 = .{ 248, 247, 252 },

    pub const default = AdaptivePalette{};
};

pub const ExternalIds = struct {
    tmdb: ?u64 = null,
    imdb: ?[]u8 = null,
    trakt: ?u64 = null,

    pub fn deinit(self: *ExternalIds, allocator: std.mem.Allocator) void {
        if (self.imdb) |s| allocator.free(s);
        self.imdb = null;
    }
};

pub const WatchProgress = struct {
    season: ?u16 = null,
    episode: ?u16 = null,
    position_secs: f64 = 0.0,
    duration_secs: ?f64 = null,
    percent: f32 = 0.0,
    watched: bool = false,
};

pub const MediaItem = struct {
    id: []u8,
    ids: ExternalIds = .{},
    kind: MediaKind = .movie,
    title: []u8,
    year: ?u16 = null,
    premiered: ?[]u8 = null,
    overview: []u8,
    rating: ?f32 = null,
    mdblist_score: ?u8 = null,
    runtime_mins: ?u16 = null,
    certification: ?[]u8 = null,
    director: ?[]u8 = null,
    genres: [][]u8 = &.{},
    poster_path: ?[]u8 = null,
    landscape_path: ?[]u8 = null,
    backdrop_path: ?[]u8 = null,
    clearlogo_path: ?[]u8 = null,
    trailer_youtube_key: ?[]u8 = null,
    palette: AdaptivePalette = .{},
    progress: ?WatchProgress = null,

    pub fn deinit(self: *MediaItem, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        self.ids.deinit(allocator);
        allocator.free(self.title);
        if (self.premiered) |s| allocator.free(s);
        allocator.free(self.overview);
        if (self.certification) |s| allocator.free(s);
        if (self.director) |s| allocator.free(s);
        for (self.genres) |g| allocator.free(g);
        if (self.genres.len > 0) allocator.free(self.genres);
        if (self.poster_path) |s| allocator.free(s);
        if (self.landscape_path) |s| allocator.free(s);
        if (self.backdrop_path) |s| allocator.free(s);
        if (self.clearlogo_path) |s| allocator.free(s);
        if (self.trailer_youtube_key) |s| allocator.free(s);
    }

    pub fn remainingMins(self: *const MediaItem) u16 {
        const total = self.runtime_mins orelse 118;
        if (self.progress) |p| {
            if (!p.watched and p.percent > 1.0 and p.percent < 98.0) {
                const rem = @as(f32, @floatFromInt(total)) * (1.0 - p.percent / 100.0);
                return @max(1, @as(u16, @intFromFloat(rem + 0.5)));
            }
        }
        return total;
    }

    pub fn hasTrailer(self: *const MediaItem) bool {
        if (self.trailer_youtube_key) |k| {
            if (k.len > 0) return true;
        }
        return self.ids.tmdb != null;
    }
};

pub const HomeRail = struct {
    id: []u8,
    section: []u8,
    title: []u8,
    card_style: CardStyle = .poster,
    items: []MediaItem = &.{},

    pub fn deinit(self: *HomeRail, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.section);
        allocator.free(self.title);
        for (self.items) |*item| item.deinit(allocator);
        if (self.items.len > 0) allocator.free(self.items);
    }
};

pub const HomeSnapshot = struct {
    brain_name: []u8,
    rails: []HomeRail = &.{},

    pub fn deinit(self: *HomeSnapshot, allocator: std.mem.Allocator) void {
        allocator.free(self.brain_name);
        for (self.rails) |*rail| rail.deinit(allocator);
        if (self.rails.len > 0) allocator.free(self.rails);
    }
};

pub const ParsedRelease = struct {
    resolution: u16 = 0,
    codec: []u8,
    hdr: []u8,
    audio: []u8,
    channels: []u8,
    is_remux: bool = false,
    is_webdl: bool = false,
    is_cam: bool = false,

    pub fn deinit(self: *ParsedRelease, allocator: std.mem.Allocator) void {
        allocator.free(self.codec);
        allocator.free(self.hdr);
        allocator.free(self.audio);
        allocator.free(self.channels);
    }
};

pub const StreamCandidate = struct {
    id: []u8,
    provider: []u8,
    debrid_provider: ?[]u8 = null,
    raw_title: []u8,
    filename: ?[]u8 = null,
    direct_url: ?[]u8 = null,
    size_bytes: u64 = 0,
    seeders: u32 = 0,
    cached: bool = false,
    parsed: ParsedRelease,
    score: i32 = 0,
    optical_badge: OpticalAudioBadge = .unknown,

    pub fn deinit(self: *StreamCandidate, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.provider);
        if (self.debrid_provider) |s| allocator.free(s);
        allocator.free(self.raw_title);
        if (self.filename) |s| allocator.free(s);
        if (self.direct_url) |s| allocator.free(s);
        self.parsed.deinit(allocator);
    }
};

pub const StreamResolveResponse = struct {
    elapsed_ms: u64 = 0,
    candidates: []StreamCandidate = &.{},

    pub fn deinit(self: *StreamResolveResponse, allocator: std.mem.Allocator) void {
        for (self.candidates) |*c| c.deinit(allocator);
        if (self.candidates.len > 0) allocator.free(self.candidates);
    }
};

/// Canonical D-pad action codes matching Dept 5 `VelvetProtocol.kt::DpadAction`.
pub const DpadAction = enum(i32) {
    up = 0,
    down = 1,
    left = 2,
    right = 3,
    select = 4,
    long_select = 5,
    back = 6,
    home = 7,
    play_pause = 8,
    trailer = 9,

    pub fn fromCode(code: i32) ?DpadAction {
        return switch (code) {
            0 => .up,
            1 => .down,
            2 => .left,
            3 => .right,
            4 => .select,
            5 => .long_select,
            6 => .back,
            7 => .home,
            8 => .play_pause,
            9 => .trailer,
            else => null,
        };
    }
};

pub const Section = enum(usize) {
    movies = 0,
    tv_shows = 1,
    anime = 2,
    search = 3,
    settings = 4,

    pub const count: usize = 5;

    pub fn label(self: Section) []const u8 {
        return switch (self) {
            .movies => "Movies",
            .tv_shows => "TV Shows",
            .anime => "Anime",
            .search => "Search",
            .settings => "Settings",
        };
    }

    pub fn railSectionKey(self: Section) []const u8 {
        return switch (self) {
            .movies => "movies",
            .tv_shows => "tv",
            .anime => "anime",
            .search => "search",
            .settings => "settings",
        };
    }
};

pub const FilterTab = enum(usize) {
    continue_watching = 0,
    trending = 1,
    popular = 2,

    pub const count: usize = 3;

    pub fn label(self: FilterTab) []const u8 {
        return switch (self) {
            .continue_watching => "Continue Watching",
            .trending => "Trending",
            .popular => "Popular",
        };
    }
};

pub const FocusZone = enum {
    left_rail,
    top_tabs,
    content_grid,
    source_picker,
    playback_osd,
};

pub const OsdControl = enum(usize) {
    scrub = 0,
    play_pause = 1,
    audio = 2,
    subtitles = 3,
    sources = 4,

    pub const count: usize = 5;
};

pub const PlaybackState = struct {
    active: bool = false,
    paused: bool = false,
    pos_secs: f32 = 0.0,
    dur_secs: f32 = 0.0,
    title_buf: [160]u8 = undefined,
    title_len: usize = 0,
    badge_buf: [160]u8 = undefined,
    badge_len: usize = 0,
    osd_timer: f32 = 0.0,
    osd_control: OsdControl = .scrub,
    audio_track_label: []const u8 = "AC-3 5.1 Optical",
    subtitle_label: []const u8 = "English (CC)",

    pub fn title(self: *const PlaybackState) []const u8 {
        return self.title_buf[0..self.title_len];
    }

    pub fn badge(self: *const PlaybackState) []const u8 {
        return self.badge_buf[0..self.badge_len];
    }

    pub fn setTitle(self: *PlaybackState, s: []const u8) void {
        const n = @min(s.len, self.title_buf.len);
        @memcpy(self.title_buf[0..n], s[0..n]);
        self.title_len = n;
    }

    pub fn setBadge(self: *PlaybackState, s: []const u8) void {
        const n = @min(s.len, self.badge_buf.len);
        @memcpy(self.badge_buf[0..n], s[0..n]);
        self.badge_len = n;
    }

    pub fn progressFraction(self: *const PlaybackState) f32 {
        if (self.dur_secs <= 0.001) return 0.0;
        return std.math.clamp(self.pos_secs / self.dur_secs, 0.0, 1.0);
    }

    pub fn remainingMins(self: *const PlaybackState) u16 {
        if (self.dur_secs <= self.pos_secs) return 0;
        const rem_secs = self.dur_secs - self.pos_secs;
        return @intFromFloat(@ceil(rem_secs / 60.0));
    }
};
