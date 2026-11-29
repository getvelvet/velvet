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
    focus_rgb: [3]u8 = .{ 233, 218, 187 }, // Quiet Champagne (#E9DABB)
    ambient_rgb: [3]u8 = .{ 24, 19, 16 }, // Smoked Espresso
    on_focus_rgb: [3]u8 = .{ 18, 16, 14 }, // On-Accent (#12100E)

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

    /// Deep-copies an item so screens (Detail sheet, Seasons & Episodes) can outlive feed refreshes.
    pub fn clone(self: *const MediaItem, allocator: std.mem.Allocator) !MediaItem {
        var out = MediaItem{
            .id = try allocator.dupe(u8, self.id),
            .title = &.{},
            .overview = &.{},
            .kind = self.kind,
            .year = self.year,
            .rating = self.rating,
            .mdblist_score = self.mdblist_score,
            .runtime_mins = self.runtime_mins,
            .palette = self.palette,
            .progress = self.progress,
            .ids = .{ .tmdb = self.ids.tmdb, .trakt = self.ids.trakt },
        };
        errdefer out.deinit(allocator);
        out.title = try allocator.dupe(u8, self.title);
        out.overview = try allocator.dupe(u8, self.overview);
        out.ids.imdb = try dupeOpt(allocator, self.ids.imdb);
        out.premiered = try dupeOpt(allocator, self.premiered);
        out.certification = try dupeOpt(allocator, self.certification);
        out.director = try dupeOpt(allocator, self.director);
        out.poster_path = try dupeOpt(allocator, self.poster_path);
        out.landscape_path = try dupeOpt(allocator, self.landscape_path);
        out.backdrop_path = try dupeOpt(allocator, self.backdrop_path);
        out.clearlogo_path = try dupeOpt(allocator, self.clearlogo_path);
        out.trailer_youtube_key = try dupeOpt(allocator, self.trailer_youtube_key);
        if (self.genres.len > 0) {
            const gs = try allocator.alloc([]u8, self.genres.len);
            var filled: usize = 0;
            errdefer {
                for (gs[0..filled]) |g| allocator.free(g);
                allocator.free(gs);
            }
            for (self.genres, 0..) |g, i| {
                gs[i] = try allocator.dupe(u8, g);
                filled += 1;
            }
            out.genres = gs;
        }
        return out;
    }

    pub fn isEpisodic(self: *const MediaItem) bool {
        return self.kind == .series or self.kind == .anime;
    }

    pub fn hasResume(self: *const MediaItem) bool {
        if (self.progress) |p| return !p.watched and p.percent > 1.0 and p.percent < 98.0;
        return false;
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

pub fn dupeOpt(allocator: std.mem.Allocator, s: ?[]const u8) !?[]u8 {
    const v = s orelse return null;
    return try allocator.dupe(u8, v);
}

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

    pub fn isBrowsable(self: Section) bool {
        return self == .movies or self == .tv_shows or self == .anime;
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
    genres = 3,
    lists = 4,

    pub const count: usize = 5;

    pub fn label(self: FilterTab) []const u8 {
        return switch (self) {
            .continue_watching => "Continue Watching",
            .trending => "Trending",
            .popular => "Popular",
            .genres => "Genres",
            .lists => "Lists",
        };
    }

    pub fn hasCategoryStrip(self: FilterTab) bool {
        return self == .genres or self == .lists;
    }
};

/// Full-screen surfaces layered above Browse (drawer, Source Picker and OSD are overlays).
pub const ScreenMode = enum {
    browse,
    series_detail,
    detail,
};

pub const FocusZone = enum {
    drawer,
    top_tabs,
    category_strip,
    content_grid,
    search_keyboard,
    search_filters,
    search_results,
    detail_actions,
    series_seasons,
    series_episodes,
    source_picker,
    pairing_modal,
    playback_osd,
};

pub const PairingInfo = struct {
    brain_name: []u8,
    lan_url: []u8,
    tailscale_url: ?[]u8 = null,
    pair_code: []u8,
    remote_url: []u8,

    pub fn deinit(self: *PairingInfo, allocator: std.mem.Allocator) void {
        allocator.free(self.brain_name);
        allocator.free(self.lan_url);
        if (self.tailscale_url) |s| allocator.free(s);
        allocator.free(self.pair_code);
        allocator.free(self.remote_url);
    }

    pub fn isEmpty(self: *const PairingInfo) bool {
        return self.remote_url.len == 0 and
            self.lan_url.len == 0 and
            self.pair_code.len == 0 and
            self.brain_name.len == 0;
    }
};

pub const SearchFilter = enum(usize) {
    all = 0,
    movies = 1,
    tv_shows = 2,
    anime = 3,

    pub const count: usize = 4;

    pub fn label(self: SearchFilter) []const u8 {
        return switch (self) {
            .all => "All",
            .movies => "Movies",
            .tv_shows => "TV Shows",
            .anime => "Anime",
        };
    }

    pub fn matches(self: SearchFilter, kind: MediaKind) bool {
        return switch (self) {
            .all => true,
            .movies => kind == .movie,
            .tv_shows => kind == .series,
            .anime => kind == .anime,
        };
    }
};

/// Detail sheet actions (built dynamically per item).
pub const DetailAction = enum {
    play,
    choose_source,
    play_from_beginning,
    episodes,
    trailer_audio,
};

pub const DiscoveryCategory = struct {
    id: []u8,
    label: []u8,
    group: []u8, // "genre" | "list"
    section: []u8, // "movies" | "tv" | "anime"

    pub fn deinit(self: *DiscoveryCategory, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.label);
        allocator.free(self.group);
        allocator.free(self.section);
    }
};

pub const DiscoveryCatalog = struct {
    categories: []DiscoveryCategory = &.{},

    pub fn deinit(self: *DiscoveryCatalog, allocator: std.mem.Allocator) void {
        for (self.categories) |*c| c.deinit(allocator);
        if (self.categories.len > 0) allocator.free(self.categories);
        self.categories = &.{};
    }
};

pub const FeedPage = struct {
    feed: []u8,
    title: []u8,
    section: []u8,
    page: u32 = 1,
    has_more: bool = false,
    items: []MediaItem = &.{},

    pub fn deinit(self: *FeedPage, allocator: std.mem.Allocator) void {
        allocator.free(self.feed);
        allocator.free(self.title);
        allocator.free(self.section);
        for (self.items) |*it| it.deinit(allocator);
        if (self.items.len > 0) allocator.free(self.items);
        self.items = &.{};
    }
};

pub const SeasonSummary = struct {
    season_number: u16 = 1,
    name: []u8,
    overview: []u8,
    episode_count: u16 = 0,
    poster_path: ?[]u8 = null,
    watched_count: u16 = 0,
    in_progress_episode: ?u16 = null,

    pub fn deinit(self: *SeasonSummary, allocator: std.mem.Allocator) void {
        allocator.free(self.name);
        allocator.free(self.overview);
        if (self.poster_path) |s| allocator.free(s);
    }
};

pub const EpisodeItem = struct {
    season: u16 = 1,
    episode: u16 = 1,
    title: []u8,
    overview: []u8,
    air_date: ?[]u8 = null,
    runtime_mins: ?u16 = null,
    rating: ?f32 = null,
    still_path: ?[]u8 = null,
    progress: ?WatchProgress = null,

    pub fn deinit(self: *EpisodeItem, allocator: std.mem.Allocator) void {
        allocator.free(self.title);
        allocator.free(self.overview);
        if (self.air_date) |s| allocator.free(s);
        if (self.still_path) |s| allocator.free(s);
    }

    pub fn isWatched(self: *const EpisodeItem) bool {
        if (self.progress) |p| return p.watched or p.percent >= 98.0;
        return false;
    }

    pub fn inProgress(self: *const EpisodeItem) bool {
        if (self.progress) |p| return !p.watched and p.percent > 1.0 and p.percent < 98.0;
        return false;
    }

    pub fn remainingMins(self: *const EpisodeItem) u16 {
        const total = self.runtime_mins orelse 24;
        if (self.progress) |p| {
            if (!p.watched and p.percent > 1.0 and p.percent < 98.0) {
                const rem = @as(f32, @floatFromInt(total)) * (1.0 - p.percent / 100.0);
                return @max(1, @as(u16, @intFromFloat(rem + 0.5)));
            }
        }
        return total;
    }
};

pub fn freeEpisodes(allocator: std.mem.Allocator, eps: []EpisodeItem) void {
    for (eps) |*e| e.deinit(allocator);
    if (eps.len > 0) allocator.free(eps);
}

pub const NextUpEpisode = struct {
    season: u16 = 1,
    episode: u16 = 1,
    title: []u8,
    resume_secs: f64 = 0.0,
    is_resume: bool = false,

    pub fn deinit(self: *NextUpEpisode, allocator: std.mem.Allocator) void {
        allocator.free(self.title);
    }
};

/// `velvet_proto::SeriesDetailResponse`
pub const SeriesDetail = struct {
    item: MediaItem,
    seasons: []SeasonSummary = &.{},
    active_season: u16 = 1,
    episodes: []EpisodeItem = &.{},
    next_up: ?NextUpEpisode = null,

    pub fn deinit(self: *SeriesDetail, allocator: std.mem.Allocator) void {
        self.item.deinit(allocator);
        for (self.seasons) |*s| s.deinit(allocator);
        if (self.seasons.len > 0) allocator.free(self.seasons);
        freeEpisodes(allocator, self.episodes);
        if (self.next_up) |*n| n.deinit(allocator);
    }
};

/// `velvet_proto::SeasonEpisodesResponse`
pub const SeasonEpisodes = struct {
    media_id: []u8,
    tmdb_id: u64 = 0,
    season: u16 = 1,
    name: []u8,
    episodes: []EpisodeItem = &.{},

    pub fn deinit(self: *SeasonEpisodes, allocator: std.mem.Allocator) void {
        allocator.free(self.media_id);
        allocator.free(self.name);
        freeEpisodes(allocator, self.episodes);
    }
};

pub const SeriesPayload = union(enum) {
    detail: SeriesDetail,
    season: SeasonEpisodes,

    pub fn deinit(self: *SeriesPayload, allocator: std.mem.Allocator) void {
        switch (self.*) {
            .detail => |*d| d.deinit(allocator),
            .season => |*s| s.deinit(allocator),
        }
    }
};

pub const OsdControl = enum(usize) {
    scrub = 0,
    play_pause = 1,
    stop = 2,
    audio = 3,
    subtitles = 4,
    sources = 5,

    pub const count: usize = 6;
};

pub const SubtitleStyle = enum {
    glass,
    cinema,
    high_contrast,
    off,

    pub fn wire(self: SubtitleStyle) []const u8 {
        return switch (self) {
            .glass => "glass",
            .cinema => "cinema",
            .high_contrast => "high_contrast",
            .off => "off",
        };
    }

    pub fn label(self: SubtitleStyle) []const u8 {
        return switch (self) {
            .glass => "Glass",
            .cinema => "Cinema",
            .high_contrast => "High Contrast",
            .off => "No background",
        };
    }

    pub fn description(self: SubtitleStyle) []const u8 {
        return switch (self) {
            .glass => "Faded smoked-espresso glass plate and gentle bottom scrim.",
            .cinema => "Bare ivory ink with soft multi-pass halo and cinema scrim.",
            .high_contrast => "Bold warm ivory on a deep basalt plate for maximum legibility.",
            .off => "Zero background plate or bottom scrim; crisp bare ink and shadow.",
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitleStyle {
        if (std.mem.eql(u8, s, "glass")) return .glass;
        if (std.mem.eql(u8, s, "cinema")) return .cinema;
        if (std.mem.eql(u8, s, "high_contrast")) return .high_contrast;
        if (std.mem.eql(u8, s, "off")) return .off;
        return null;
    }

    pub fn next(self: SubtitleStyle) SubtitleStyle {
        return switch (self) {
            .glass => .cinema,
            .cinema => .high_contrast,
            .high_contrast => .off,
            .off => .glass,
        };
    }
};

pub const SubtitleSize = enum {
    small,
    default,
    large,

    pub fn wire(self: SubtitleSize) []const u8 {
        return switch (self) {
            .small => "small",
            .default => "default",
            .large => "large",
        };
    }

    pub fn label(self: SubtitleSize) []const u8 {
        return switch (self) {
            .small => "Small",
            .default => "Default",
            .large => "Large",
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitleSize {
        if (std.mem.eql(u8, s, "small")) return .small;
        if (std.mem.eql(u8, s, "default")) return .default;
        if (std.mem.eql(u8, s, "large")) return .large;
        return null;
    }

    pub fn next(self: SubtitleSize) SubtitleSize {
        return switch (self) {
            .small => .default,
            .default => .large,
            .large => .small,
        };
    }
};

pub const StreamStyling = enum {
    velvet,
    as_authored,

    pub fn wire(self: StreamStyling) []const u8 {
        return switch (self) {
            .velvet => "velvet",
            .as_authored => "as_authored",
        };
    }

    pub fn label(self: StreamStyling) []const u8 {
        return switch (self) {
            .velvet => "Velvet",
            .as_authored => "As authored",
        };
    }

    pub fn fromWire(s: []const u8) ?StreamStyling {
        if (std.mem.eql(u8, s, "velvet")) return .velvet;
        if (std.mem.eql(u8, s, "as_authored")) return .as_authored;
        return null;
    }

    pub fn next(self: StreamStyling) StreamStyling {
        return switch (self) {
            .velvet => .as_authored,
            .as_authored => .velvet,
        };
    }
};

/// Subtle UI tile-navigation sound theme. Wire values & integer codes match `NavSound.kt`.
pub const NavSound = enum(i32) {
    off = 0,
    velvet_felt = 1,
    projection_click = 2,
    smoked_glass = 3,
    warm_marimba = 4,
    curtain_whisper = 5,
    champagne_pluck = 6,

    pub fn wire(self: NavSound) []const u8 {
        return switch (self) {
            .off => "off",
            .velvet_felt => "velvet_felt",
            .projection_click => "projection_click",
            .smoked_glass => "smoked_glass",
            .warm_marimba => "warm_marimba",
            .curtain_whisper => "curtain_whisper",
            .champagne_pluck => "champagne_pluck",
        };
    }

    pub fn label(self: NavSound) []const u8 {
        return switch (self) {
            .off => "Off",
            .velvet_felt => "Velvet Felt",
            .projection_click => "Projection Click",
            .smoked_glass => "Smoked Glass",
            .warm_marimba => "Warm Marimba",
            .curtain_whisper => "Curtain Whisper",
            .champagne_pluck => "Champagne Pluck",
        };
    }

    pub fn description(self: NavSound) []const u8 {
        return switch (self) {
            .off => "Silent tile navigation with zero UI sound cues.",
            .velvet_felt => "Soft muted wood-and-felt detent with warm low body.",
            .projection_click => "Crisp analog cinema tick with a tight mechanical latch.",
            .smoked_glass => "Clean dark glass-tap note with a gentle sub-octave anchor.",
            .warm_marimba => "Cozy hollow rosewood bar note struck with a soft mallet.",
            .curtain_whisper => "Feather-light cushioned pulse and soft brushed texture.",
            .champagne_pluck => "Muted felt-kalimba note stepping gently across tiles.",
        };
    }

    pub fn fromWire(s: []const u8) ?NavSound {
        if (std.mem.eql(u8, s, "off")) return .off;
        if (std.mem.eql(u8, s, "velvet_felt")) return .velvet_felt;
        if (std.mem.eql(u8, s, "projection_click")) return .projection_click;
        if (std.mem.eql(u8, s, "smoked_glass")) return .smoked_glass;
        if (std.mem.eql(u8, s, "warm_marimba")) return .warm_marimba;
        if (std.mem.eql(u8, s, "curtain_whisper")) return .curtain_whisper;
        if (std.mem.eql(u8, s, "champagne_pluck")) return .champagne_pluck;
        return null;
    }

    pub fn next(self: NavSound) NavSound {
        return switch (self) {
            .velvet_felt => .projection_click,
            .projection_click => .smoked_glass,
            .smoked_glass => .warm_marimba,
            .warm_marimba => .curtain_whisper,
            .curtain_whisper => .champagne_pluck,
            .champagne_pluck => .off,
            .off => .velvet_felt,
        };
    }

    pub fn prev(self: NavSound) NavSound {
        return switch (self) {
            .velvet_felt => .off,
            .projection_click => .velvet_felt,
            .smoked_glass => .projection_click,
            .warm_marimba => .smoked_glass,
            .curtain_whisper => .warm_marimba,
            .champagne_pluck => .curtain_whisper,
            .off => .champagne_pluck,
        };
    }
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
        const n = utf8FloorLen(s, self.title_buf.len);
        @memcpy(self.title_buf[0..n], s[0..n]);
        self.title_len = n;
    }

    pub fn setBadge(self: *PlaybackState, s: []const u8) void {
        const n = utf8FloorLen(s, self.badge_buf.len);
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
        return floatToIntClamped(u16, @ceil(rem_secs / 60.0)) orelse 0;
    }
};

/// Largest prefix length <= max that ends on a UTF-8 boundary (never splits a codepoint).
pub fn utf8FloorLen(s: []const u8, max: usize) usize {
    if (s.len <= max) return s.len;
    var n = max;
    while (n > 0 and (s[n] & 0xC0) == 0x80) n -= 1;
    return n;
}

/// Safe float -> integer conversion: null for NaN/Inf, otherwise clamped into `T`'s range
/// (exclusive upper bound handled by clamping to maxInt) so `@intFromFloat` can never trap.
pub fn floatToIntClamped(comptime T: type, f: anytype) ?T {
    const F = @TypeOf(f);
    const v: f64 = if (F == comptime_float) f else @floatCast(f);
    if (std.math.isNan(v) or std.math.isInf(v)) return null;
    const lo: f64 = @floatFromInt(std.math.minInt(T));
    const hi: f64 = @floatFromInt(std.math.maxInt(T));
    if (v <= lo) return std.math.minInt(T);
    if (v >= hi) return std.math.maxInt(T);
    return @intFromFloat(v);
}

/// Bounds a playback time in seconds: non-finite -> 0, clamped to [0, ~115 days].
pub fn sanitizeSecs(v: f32) f32 {
    if (std.math.isNan(v) or std.math.isInf(v)) return 0.0;
    return std.math.clamp(v, 0.0, 1.0e7);
}
