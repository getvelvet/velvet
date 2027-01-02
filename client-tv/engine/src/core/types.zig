const std = @import("std");
const clips = @import("clips.zig");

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

pub const Rgb = @import("kiln-core").motion.Rgb;

pub const AdaptivePalette = struct {
    focus_rgb: [3]u8 = .{ 0x7A, 0x1E, 0x2E }, // Velvet Oxblood Sheen (#7A1E2E)
    ambient_rgb: [3]u8 = .{ 0x5C, 0x14, 0x20 }, // Velvet Oxblood With-Nap (#5C1420)
    on_focus_rgb: [3]u8 = .{ 0xF5, 0xEF, 0xEA }, // Velvet Dye Ink (#F5EFEA)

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
    last_played_epoch: ?i64 = null,

    /// Matches Android `PlayContext.resumeSecs()` (> 30s) when `position_secs` is present,
    /// falling back to `percent` for compact fixtures that omit `position_secs`.
    pub fn isResumable(self: WatchProgress) bool {
        if (self.watched) return false;
        if (self.position_secs > 0.0) {
            return self.position_secs > 30.0 and self.percent < 98.0;
        }
        return self.percent > 1.0 and self.percent < 98.0;
    }
};

/// A series card's catalog runtime need not describe the episode being resumed.
fn cardRemainingMins(runtime_mins: ?u16, progress: ?WatchProgress) ?u16 {
    const total = if (runtime_mins == 0) null else runtime_mins;
    const p = progress orelse return total;
    // Cards can already show progress before the 30-second resume threshold.
    const by_percent = !p.watched and p.percent > 1.0 and p.percent < 98.0;
    if (!by_percent and !p.isResumable()) return total;
    if (p.duration_secs) |d| {
        if (d > p.position_secs and p.position_secs > 0.0) {
            if (floatToIntClamped(u16, @ceil((d - p.position_secs) / 60.0))) |mins| return @max(1, mins);
        }
    }
    if (!by_percent) return total;
    const rem = @as(f32, @floatFromInt(total orelse return null)) * (1.0 - p.percent / 100.0);
    return @max(1, @as(u16, @intFromFloat(rem + 0.5)));
}

/// An anime work's second TMDb show numbers its specials from 10001, its third from 20001.
pub fn specialNumber(episode: u16) u16 {
    return episode % 10000;
}

/// Anime files the Brain could not match get unit numbers from here up, when `season * 1000 + episode`
/// could be another episode's.
const UNMATCHED_UNIT_BASE: u16 = 60000;

/// `S02E05`, when a title starts with the number its own file has.
pub fn titleNumber(title: []const u8) ?[]const u8 {
    var i: usize = 0;
    for ("SE") |letter| {
        if (i >= title.len or title[i] != letter) return null;
        i += 1;
        const digits = i;
        while (i < title.len and std.ascii.isDigit(title[i])) i += 1;
        if (i == digits) return null;
    }
    return if (i == title.len or title[i] == ' ') title[0..i] else null;
}

/// The title says which episode this is. Its unit number is only the Brain's handle on the file.
pub fn titleHasNumber(season: u16, episode: u16, title: []const u8) bool {
    return season != 0 and (episode >= UNMATCHED_UNIT_BASE or titleNumber(title) != null);
}

/// `S1 · E5` for a place that does not show the title next to it.
pub fn unitTag(buf: []u8, season: u16, episode: u16, title: []const u8) []const u8 {
    if (season == 0) return std.fmt.bufPrint(buf, "Special · E{d}", .{specialNumber(episode)}) catch "";
    if (titleNumber(title)) |number| return number;
    if (episode >= UNMATCHED_UNIT_BASE) return "Episode";
    return std.fmt.bufPrint(buf, "S{d} · E{d}", .{ season, episode }) catch "";
}

/// `unitTag` where no title is known.
pub fn episodeTag(buf: []u8, season: u16, episode: u16) []const u8 {
    return unitTag(buf, season, episode, "");
}

/// The short badge of a row or card: `SP1`, or `prefix` and the number. Empty when the title has it.
pub fn unitBadge(buf: []u8, comptime prefix: []const u8, season: u16, episode: u16, title: []const u8) []const u8 {
    if (season == 0) return std.fmt.bufPrint(buf, "SP{d}", .{specialNumber(episode)}) catch "";
    if (titleHasNumber(season, episode, title)) return "";
    return std.fmt.bufPrint(buf, prefix ++ "{d}", .{episode}) catch "";
}

/// One unit of a list. S00E01 and S01E01 are two, and so are the S00E01 of two works.
pub const UnitRef = struct {
    season: u16,
    episode: u16,
    /// The work a Season 0 special belongs to, when known.
    work_id: ?i64 = null,

    pub fn eql(a: UnitRef, b: UnitRef) bool {
        if (a.season != b.season or a.episode != b.episode) return false;
        if (a.season != 0) return true;
        return (a.work_id orelse return true) == (b.work_id orelse return true);
    }
};

/// What the shell needs besides season and episode to tell which title an episode plays as.
pub const EpisodeHost = struct {
    /// The list a special was picked in: the season that shows it, or zero for Specials.
    display_season: ?u16 = null,
    /// The work an anime special belongs to. The Specials list holds those of several.
    work_id: ?i64 = null,
};

pub const UpNextRef = struct {
    season: u16,
    episode: u16,
    display_season: ?u16 = null,
    work_id: ?i64 = null,

    pub fn unit(self: UpNextRef) UnitRef {
        return .{ .season = self.season, .episode = self.episode, .work_id = self.work_id };
    }

    pub fn host(self: UpNextRef) EpisodeHost {
        return .{ .display_season = self.display_season, .work_id = self.work_id };
    }
};

pub const AnimeAiringInfo = struct {
    ended: bool = false,
    next_episode: ?u32 = null,
    next_airing_at: ?i64 = null,
    episode_count: ?u32 = null,
};

/// `velvet_proto::SeriesRun`: an ended series' whole run.
pub const SeriesRun = struct {
    episodes: u16 = 0,
    total_mins: u32 = 0,
    finished_year: ?u16 = null,
};

/// `velvet_proto::ConnectionRole`: why a person, studio or collection is connected to a title.
pub const ConnectionRole = enum {
    directed_by,
    created_by,
    scored_by,
    produced_by,
    in_collection,
    shot_by,
    /// `kind: "work"`: titles the Brain finds alike (MORE LIKE THIS).
    similar_to,

    pub fn fromWire(s: []const u8) ?ConnectionRole {
        inline for (@typeInfo(ConnectionRole).@"enum".field_names, @typeInfo(ConnectionRole).@"enum".field_values) |f_name, f_value| {
            if (std.mem.eql(u8, s, f_name)) return @fromBackingInt(@intCast(f_value));
        }
        return null;
    }

    pub fn wire(self: ConnectionRole) []const u8 {
        return @tagName(self);
    }

    pub fn as_str(self: ConnectionRole) []const u8 {
        return self.wire();
    }

    /// Detail strip micro-caps (`DIRECTED BY`, `MUSIC BY`, `STUDIO`, `PART OF`).
    pub fn caption(self: ConnectionRole) []const u8 {
        return switch (self) {
            .directed_by => "DIRECTED BY",
            .created_by => "CREATED BY",
            .scored_by => "MUSIC BY",
            .produced_by => "STUDIO",
            .in_collection => "PART OF",
            .shot_by => "SHOT BY",
            .similar_to => "MORE LIKE THIS",
        };
    }

    /// Wall role line and Entity Hop noun (`DIRECTOR`, `COMPOSER`, ...).
    pub fn noun(self: ConnectionRole) []const u8 {
        return switch (self) {
            .directed_by => "Director",
            .created_by => "Creator",
            .scored_by => "Composer",
            .produced_by => "Studio",
            .in_collection => "Collection",
            .shot_by => "Cinematographer",
            .similar_to => "Similar",
        };
    }

    pub fn isPerson(self: ConnectionRole) bool {
        return switch (self) {
            .directed_by, .created_by, .scored_by, .shot_by => true,
            .produced_by, .in_collection, .similar_to => false,
        };
    }
};

pub const MAX_DETAIL_CONNECTIONS: usize = 5;
pub const MAX_SEARCH_HOPS: usize = 3;

/// One connection (`velvet_proto::WorkConnection` / `EntityHop`) held by value in fixed
/// buffers, so the Detail strip, wall siblings, search hops and the back trail copy it freely.
pub const ConnectionRef = struct {
    role: ConnectionRole = .directed_by,
    titles: u32 = 0,
    kind_len: u8 = 0,
    kind_buf: [16]u8 = undefined,
    id_len: u8 = 0,
    id_buf: [64]u8 = undefined,
    name_len: u8 = 0,
    name_buf: [96]u8 = undefined,

    pub fn init(role: ConnectionRole, kind_s: []const u8, id_s: []const u8, name_s: []const u8, titles: u32) ?ConnectionRef {
        // A truncated id would address the wrong node: refuse it rather than cut it.
        if (id_s.len == 0 or id_s.len > 64 or kind_s.len == 0 or kind_s.len > 16) return null;
        var out = ConnectionRef{ .role = role, .titles = titles };
        @memcpy(out.kind_buf[0..kind_s.len], kind_s);
        out.kind_len = @intCast(kind_s.len);
        @memcpy(out.id_buf[0..id_s.len], id_s);
        out.id_len = @intCast(id_s.len);
        const n = utf8FloorLen(name_s, out.name_buf.len);
        @memcpy(out.name_buf[0..n], name_s[0..n]);
        out.name_len = @intCast(n);
        return out;
    }

    pub fn kind(self: *const ConnectionRef) []const u8 {
        return self.kind_buf[0..self.kind_len];
    }

    pub fn id(self: *const ConnectionRef) []const u8 {
        return self.id_buf[0..self.id_len];
    }

    pub fn name(self: *const ConnectionRef) []const u8 {
        return self.name_buf[0..self.name_len];
    }

    /// Same node in the same role (a composer who also directed is two connections).
    pub fn sameAs(self: *const ConnectionRef, other: *const ConnectionRef) bool {
        return self.role == other.role and std.mem.eql(u8, self.id(), other.id()) and
            std.mem.eql(u8, self.kind(), other.kind());
    }
};

/// One Connection Wall answer (`velvet_proto::ConnectionWall`); owns its items.
pub const ConnectionWallData = struct {
    conn: ConnectionRef = .{},
    total: u32 = 0,
    watched: u32 = 0,
    enriched: bool = false,
    items: []MediaItem = &.{},

    pub fn deinit(self: *ConnectionWallData, allocator: std.mem.Allocator) void {
        for (self.items) |*it| it.deinit(allocator);
        if (self.items.len > 0) allocator.free(self.items);
        self.items = &.{};
    }
};

/// Matches two media IDs by canonical alias: identical `movie:<raw>` or identical `<raw>` across `series:`/`anime:`.
pub fn mediaIdsMatch(a: []const u8, b: []const u8) bool {
    if (std.mem.eql(u8, a, b)) return true;
    const Group = enum { movie, episodic, other };
    const split = struct {
        fn call(s: []const u8) struct { group: Group, raw: []const u8 } {
            if (std.mem.startsWith(u8, s, "series:")) return .{ .group = .episodic, .raw = s["series:".len..] };
            if (std.mem.startsWith(u8, s, "anime:")) return .{ .group = .episodic, .raw = s["anime:".len..] };
            if (std.mem.startsWith(u8, s, "tv:")) return .{ .group = .episodic, .raw = s["tv:".len..] };
            if (std.mem.startsWith(u8, s, "movie:")) return .{ .group = .movie, .raw = s["movie:".len..] };
            return .{ .group = .other, .raw = s };
        }
    }.call;
    const pa = split(a);
    const pb = split(b);
    return pa.group != .other and pa.group == pb.group and pa.raw.len > 0 and std.mem.eql(u8, pa.raw, pb.raw);
}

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
    up_next: ?UpNextRef = null,
    /// On an episodic Newly Ready card, up_next identifies the arrival itself.
    /// It survives history removal and can have its own resumable bookmark.
    newly_ready_episode: bool = false,
    work_id: ?i64 = null,
    airing: ?AnimeAiringInfo = null,
    /// False for textless key art (raw AniList `coverImage`): poster walls set a quiet title scrim.
    poster_has_title: bool = true,
    /// True when `backdrop_path` is a raw AniList banner / cover composed for the left-text
    /// hero window (no TMDb 16:9 backdrop replaced it): the detail stage takes `landscape_path`.
    backdrop_is_composed: bool = false,
    /// Ended-series run (`velvet_proto::SeriesRun`): the One-Weekend Miniseries lens leads with it.
    run: ?SeriesRun = null,
    /// Provenance follows the card through Detail and Seasons, including after feed eviction.
    owned: ?bool = null,
    ended: ?bool = null,
    /// `print_ready == "4K ready"`: a verified cached 4K print exists for THIS TV.
    print_ready: bool = false,
    /// Whether this title is in the household Saved ("save for later") list.
    saved: bool = false,
    /// Brain-stamped title-level "seen it": a finished movie, or a show with no aired
    /// episode left. Drives the poster check badge and Settings › Hide watched.
    watched: bool = false,
    /// Wire-parsed items own their text and genre table together. `ids` keeps
    /// independent ownership; manually constructed items and clones use loose text.
    wire_text: ?[]align(@alignOf([]u8)) u8 = null,

    pub fn deinit(self: *MediaItem, allocator: std.mem.Allocator) void {
        self.ids.deinit(allocator);
        if (self.wire_text) |storage| {
            allocator.free(storage);
        } else {
            for (self.genres) |g| allocator.free(g);
            if (self.genres.len > 0) allocator.free(self.genres);
            allocator.free(self.id);
            allocator.free(self.title);
            allocator.free(self.overview);
            if (self.premiered) |s| allocator.free(s);
            if (self.certification) |s| allocator.free(s);
            if (self.director) |s| allocator.free(s);
            if (self.poster_path) |s| allocator.free(s);
            if (self.landscape_path) |s| allocator.free(s);
            if (self.backdrop_path) |s| allocator.free(s);
            if (self.clearlogo_path) |s| allocator.free(s);
            if (self.trailer_youtube_key) |s| allocator.free(s);
        }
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
            .up_next = self.up_next,
            .newly_ready_episode = self.newly_ready_episode,
            .work_id = self.work_id,
            .airing = self.airing,
            .poster_has_title = self.poster_has_title,
            .backdrop_is_composed = self.backdrop_is_composed,
            .run = self.run,
            .owned = self.owned,
            .ended = self.ended,
            .print_ready = self.print_ready,
            .saved = self.saved,
            .watched = self.watched,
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

    pub fn setProgress(self: *MediaItem, progress: ?WatchProgress) void {
        self.progress = progress;
        if (self.newly_ready_episode) {
            const target = self.up_next.?;
            const p = progress orelse return;
            if (p.season != target.season or p.episode != target.episode) self.progress = null;
        }
    }

    pub fn clearHistory(self: *MediaItem) void {
        self.progress = null;
        self.watched = false;
        if (!self.newly_ready_episode) self.up_next = null;
    }

    /// Textless poster art that needs the title set over a bottom scrim on the card.
    pub fn needsPosterCaption(self: *const MediaItem) bool {
        return !self.poster_has_title and self.poster_path != null;
    }

    /// Art for the centered 16:9 detail stage. A composed backdrop (raw AniList banner /
    /// cover framed for the left-text hero window) yields to its centered landscape framing;
    /// a real 16:9 backdrop (TMDb, including TMDb art on AniList-built anime) stays the
    /// sharper 1280px backdrop.
    pub fn stageArtKey(self: *const MediaItem) []const u8 {
        if (self.backdrop_is_composed)
            return self.landscape_path orelse self.backdrop_path orelse self.poster_path orelse self.id;
        return self.backdrop_path orelse self.landscape_path orelse self.poster_path orelse self.id;
    }

    pub fn hasResume(self: *const MediaItem) bool {
        if (self.progress) |p| return p.isResumable();
        return false;
    }

    pub fn resumesOnPlay(self: *const MediaItem) bool {
        return (self.up_next == null or self.newly_ready_episode) and self.hasResume();
    }

    pub fn hasHistory(self: *const MediaItem) bool {
        if (self.progress) |p| return p.watched or p.percent >= 1.0;
        return false;
    }

    pub fn isWatched(self: *const MediaItem) bool {
        if (self.progress) |p| return p.watched;
        return false;
    }

    pub fn remainingMins(self: *const MediaItem) ?u16 {
        return cardRemainingMins(self.runtime_mins, self.progress);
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

    /// Allocated length when paging or splicing has left spare item slots.
    items_capacity: ?usize = null,

    pub fn allocatedItems(self: *HomeRail) []MediaItem {
        return self.items.ptr[0 .. self.items_capacity orelse self.items.len];
    }

    pub fn deinit(self: *HomeRail, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.section);
        allocator.free(self.title);
        for (self.items) |*item| item.deinit(allocator);
        allocator.free(self.allocatedItems());
    }
};

pub const HomeSnapshot = struct {
    brain_name: []u8,
    rails: []HomeRail = &.{},
    /// Entity Hops from local recall (`entities` on the lead search rail): `Director · Denis Villeneuve`.
    search_hops: [MAX_SEARCH_HOPS]ConnectionRef = undefined,
    search_hop_count: usize = 0,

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
    veto: u32 = 0,
    why: u64 = 0,
    provenance: ?[]u8 = null,
    /// The Print: "4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux" (tokens only).
    print: ?[]u8 = null,
    veto_line: ?[]u8 = null,
    season_line: ?[]u8 = null,
    release_group: ?[]u8 = null,

    /// `why & 1`: the Print was read from the file itself rather than the release name.
    pub fn printVerified(self: *const StreamCandidate) bool {
        return (self.why & 1) != 0;
    }

    pub fn deinit(self: *StreamCandidate, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.provider);
        if (self.debrid_provider) |s| allocator.free(s);
        allocator.free(self.raw_title);
        if (self.filename) |s| allocator.free(s);
        if (self.direct_url) |s| allocator.free(s);
        if (self.provenance) |s| allocator.free(s);
        if (self.print) |s| allocator.free(s);
        if (self.veto_line) |s| allocator.free(s);
        if (self.season_line) |s| allocator.free(s);
        if (self.release_group) |s| allocator.free(s);
        self.parsed.deinit(allocator);
    }
};

pub const StreamResolveResponse = struct {
    issue: ?Service = null,
    offline: bool = false,

    can_forget_print: bool = false,
    elapsed_ms: u64 = 0,
    candidates: []StreamCandidate = &.{},
    media_id: ?[]u8 = null,
    title: ?[]u8 = null,
    season: ?u16 = null,
    episode: ?u16 = null,
    request_id: ?u32 = null,
    resolve_id: ?u64 = null,
    unsolicited: ?bool = null,
    resume_secs: ?f64 = null,
    duration_secs: ?f64 = null,
    percent: ?f32 = null,
    close: bool = false,

    pub fn notice(self: *const StreamResolveResponse, buf: []u8) ?[]const u8 {
        if (self.unsolicited != true) return null;
        if (self.offline) return "Velvet Brain can’t reach the internet.";
        const issue = self.issue orelse return null;
        return std.fmt.bufPrint(buf, "{s} {s}", .{ issue.name, issue.reason }) catch null;
    }
    pub fn deinit(self: *StreamResolveResponse, allocator: std.mem.Allocator) void {
        for (self.candidates) |*c| c.deinit(allocator);
        if (self.candidates.len > 0) allocator.free(self.candidates);
        if (self.media_id) |s| allocator.free(s);
        if (self.title) |s| allocator.free(s);
    }
};

pub const ResumePromptPayload = struct {
    host: EpisodeHost = .{},
    close: bool = false,
    media_id: ?[]u8 = null,
    title: ?[]u8 = null,
    subtitle: ?[]u8 = null,
    season: ?u16 = null,
    episode: ?u16 = null,
    stream_id: ?[]u8 = null,
    position_secs: f64 = 0.0,
    duration_secs: ?f64 = null,
    percent: f32 = 0.0,

    pub fn deinit(self: *ResumePromptPayload, allocator: std.mem.Allocator) void {
        if (self.media_id) |s| allocator.free(s);
        if (self.title) |s| allocator.free(s);
        if (self.subtitle) |s| allocator.free(s);
        if (self.stream_id) |s| allocator.free(s);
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
    media_next = 10,
    media_prev = 11,
    // Physical number keys. Only the PIN keypad consumes them; every other
    // screen ignores them without moving focus.
    digit_0 = 12,
    digit_1 = 13,
    digit_2 = 14,
    digit_3 = 15,
    digit_4 = 16,
    digit_5 = 17,
    digit_6 = 18,
    digit_7 = 19,
    digit_8 = 20,
    digit_9 = 21,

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
            10 => .media_next,
            11 => .media_prev,
            12...21 => @fromBackingInt(code),
            else => null,
        };
    }

    /// The decimal value of a physical number key, or null for every other action.
    pub fn digit(self: DpadAction) ?u8 {
        const code = @backingInt(self);
        return if (code >= 12 and code <= 21) @intCast(code - 12) else null;
    }
};

pub const Section = enum(usize) {
    movies = 0,
    tv_shows = 1,
    anime = 2,
    search = 3,
    settings = 4,
    /// Opt-in (Stage 4B): appended so `search` / `settings` keep their values. Its drawer
    /// position (right after Anime) comes from `drawerSections`, never the enum value.
    wrestling = 5,
    /// Household Saved ("save for later") wall, placed in the left drawer above Search.
    saved = 6,
    /// Unified owned-media Library wall (local folders + media-server adapters), shown only
    /// when the viewer has at least one configured library or enabled adapter.
    library = 7,

    /// Non-section sentinel ID used in webOS/Tizen drawer snapshots for the household profile row.
    pub const DRAWER_PROFILE_ID: u32 = 255;

    /// The drawer while wrestling and library are both off.
    pub const drawer_core = [_]Section{ .movies, .tv_shows, .anime, .saved, .search, .settings };
    /// The drawer once the household opts in to Wrestling (no library).
    pub const drawer_with_wrestling = [_]Section{ .movies, .tv_shows, .anime, .wrestling, .saved, .search, .settings };
    /// The drawer when owned libraries exist (wrestling off).
    pub const drawer_with_library = [_]Section{ .movies, .tv_shows, .anime, .saved, .library, .search, .settings };
    /// The drawer when both Wrestling and owned libraries are active.
    pub const drawer_with_wrestling_and_library = [_]Section{ .movies, .tv_shows, .anime, .wrestling, .saved, .library, .search, .settings };

    pub fn drawerSections(wrestling_enabled: bool, library_enabled: bool) []const Section {
        if (wrestling_enabled and library_enabled) return &drawer_with_wrestling_and_library;
        if (wrestling_enabled) return &drawer_with_wrestling;
        if (library_enabled) return &drawer_with_library;
        return &drawer_core;
    }

    pub fn label(self: Section) []const u8 {
        return switch (self) {
            .movies => "Movies",
            .tv_shows => "TV Shows",
            .anime => "Anime",
            .saved => "Saved",
            .library => "Library",
            .search => "Search",
            .settings => "Settings",
            .wrestling => "Wrestling",
        };
    }

    pub fn isBrowsable(self: Section) bool {
        return self == .movies or self == .tv_shows or self == .anime or self == .wrestling or self == .saved or self == .library;
    }

    pub fn railSectionKey(self: Section) []const u8 {
        return switch (self) {
            .movies => "movies",
            .tv_shows => "tv",
            .anime => "anime",
            .saved => "saved",
            .library => "library",
            .search => "search",
            .settings => "settings",
            .wrestling => "wrestling",
        };
    }
};

pub const LibrarySort = enum(u8) {
    recent = 0,
    az = 1,

    pub fn label(self: LibrarySort) []const u8 {
        return switch (self) {
            .recent => "Recent",
            .az => "A–Z",
        };
    }

    pub fn wire(self: LibrarySort) []const u8 {
        return switch (self) {
            .recent => "recent",
            .az => "az",
        };
    }

    pub fn fromWire(raw: []const u8) ?LibrarySort {
        if (std.mem.eql(u8, raw, "recent")) return .recent;
        if (std.mem.eql(u8, raw, "az")) return .az;
        return null;
    }
};

pub const LibraryDiscovery = struct {
    enabled: bool = false,
    library_only: bool = false,
    has_movies: bool = false,
    has_tv: bool = false,
    has_anime: bool = false,
    /// `library:collections` has something for this viewer.
    has_collections: bool = false,
    /// Libraries the household gave a tab of their own. The feed of one is `library:custom:<id>`.
    custom_tabs: []LibraryPlace = &.{},
    /// Smart playlists, shown under Collections. The feed of one is `library:shelf:<id>`.
    shelves: []LibraryPlace = &.{},

    pub fn deinit(self: *LibraryDiscovery, allocator: std.mem.Allocator) void {
        for ([_][]LibraryPlace{ self.custom_tabs, self.shelves }) |places| {
            for (places) |*place| place.deinit(allocator);
            allocator.free(places);
        }
        self.* = .{};
    }

    /// Whether both have the same tabs. A shelf only shows what is elsewhere too: one that comes or
    /// goes moves no titles.
    pub fn sameTabs(a: *const LibraryDiscovery, b: *const LibraryDiscovery) bool {
        if (a.enabled != b.enabled or a.library_only != b.library_only or a.has_movies != b.has_movies or
            a.has_tv != b.has_tv or a.has_anime != b.has_anime or a.has_collections != b.has_collections or
            a.custom_tabs.len != b.custom_tabs.len) return false;
        for (a.custom_tabs, b.custom_tabs) |*x, *y| {
            if (!std.mem.eql(u8, x.id, y.id)) return false;
        }
        return true;
    }
};

pub const LibraryPlace = struct {
    id: []u8 = &.{},
    label: []u8 = &.{},

    pub fn deinit(self: *LibraryPlace, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.label);
    }
};

pub const FilterTab = enum(usize) {
    continue_watching = 0,
    trending = 1,
    popular = 2,
    genres = 3,
    lists = 4,
    history = 5,
    /// Only present when this section has matching arrivals. Keep old wire values.
    newly_ready = 6,

    pub const count: usize = @typeInfo(FilterTab).@"enum".field_names.len;

    pub fn label(self: FilterTab) []const u8 {
        return switch (self) {
            .continue_watching => "Continue Watching",
            .trending => "Trending",
            .popular => "Popular",
            .genres => "Genres",
            .lists => "Lists",
            .history => "History",
            .newly_ready => "Newly Ready",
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
    /// Full-screen Crew/Connection Wall (Monolith canvas, no video hole).
    connection_wall,
    /// The videos behind a `collection:*` folder card.
    collection,
};

pub const FocusZone = enum {
    drawer,
    top_tabs,
    category_strip,
    content_grid,
    settings_tabs,
    settings_options,
    search_keyboard,
    search_filters,
    search_results,
    search_hops,
    detail_actions,
    detail_connections,
    wall_siblings,
    wall_grid,
    series_seasons,
    series_episodes,
    source_picker,
    pairing_modal,
    resume_prompt,
    playback_osd,
    playback_rail_tabs,
    playback_rail_list,
    playback_up_next,
    playback_skip_segment,
    playback_tray_seasons,
    playback_tray_episodes,
    post_episode_actions,
    household,
    library_filter,
    /// Extras of the title on Detail, and below the episodes on Seasons & Episodes.
    detail_extras,
    series_extras,
    /// Sort pill and rows of an open folder card.
    collection_sort,
    collection_list,
};

pub const SettingsTab = enum(usize) {
    audio = 0,
    playback = 1,
    subtitles = 2,
    remote = 3,
    system = 4,

    pub const count: usize = 5;

    pub fn label(self: SettingsTab) []const u8 {
        return switch (self) {
            .audio => "Audio",
            .playback => "Playback",
            .subtitles => "Subtitles",
            .remote => "Remote & Brain",
            .system => "System",
        };
    }
};

pub const PosterSize = enum {
    regular,
    compact,

    pub const Spec = struct {
        wire: []const u8,
        label: []const u8,
        short_detail: []const u8,
        columns: usize,
        card_w: f32,
        card_h: f32,
        gap_x: f32,
        row_gap: f32,
        fallback_px: u16,

        pub fn rowPitch(self: Spec) f32 {
            return self.card_h + self.row_gap;
        }
    };

    pub const ALL = [_]PosterSize{ .regular, .compact };

    pub fn spec(self: PosterSize) Spec {
        return switch (self) {
            .regular => .{
                .wire = "regular",
                .label = "Regular",
                .short_detail = "6 posters per row · standard cinema wall",
                .columns = 6,
                .card_w = 256.0,
                .card_h = 384.0,
                .gap_x = 41.6,
                .row_gap = 40.0,
                .fallback_px = 30,
            },
            .compact => .{
                .wire = "compact",
                .label = "Compact",
                .short_detail = "8 posters per row · more titles at once",
                .columns = 8,
                .card_w = 190.0,
                .card_h = 285.0,
                .gap_x = 32.0,
                .row_gap = 34.0,
                .fallback_px = 24,
            },
        };
    }

    pub fn fromWire(raw: []const u8) ?PosterSize {
        inline for (ALL) |ps| {
            if (std.mem.eql(u8, raw, ps.spec().wire)) return ps;
        }
        return null;
    }

    pub fn wire(self: PosterSize) []const u8 {
        return self.spec().wire;
    }

    pub fn label(self: PosterSize) []const u8 {
        return self.spec().label;
    }

    pub fn shortDetail(self: PosterSize) []const u8 {
        return self.spec().short_detail;
    }

    pub fn index(self: PosterSize) usize {
        for (ALL, 0..) |ps, i| {
            if (ps == self) return i;
        }
        return 0;
    }

    pub fn fromIndex(idx: usize) PosterSize {
        return ALL[@min(idx, ALL.len - 1)];
    }

    pub fn next(self: PosterSize) PosterSize {
        return ALL[(self.index() + 1) % ALL.len];
    }

    pub fn columns(self: PosterSize) usize {
        return self.spec().columns;
    }

    pub fn cardW(self: PosterSize) f32 {
        return self.spec().card_w;
    }

    pub fn cardH(self: PosterSize) f32 {
        return self.spec().card_h;
    }

    pub fn gapX(self: PosterSize) f32 {
        return self.spec().gap_x;
    }

    pub fn rowGap(self: PosterSize) f32 {
        return self.spec().row_gap;
    }

    pub fn rowPitch(self: PosterSize) f32 {
        return self.spec().rowPitch();
    }

    pub fn fallbackPx(self: PosterSize) u16 {
        return self.spec().fallback_px;
    }
};

pub const frame_rate_delays = [_]u8{ 0, 2, 4, 5, 6, 8, 10 };

pub fn audioDelayAt(idx: usize) i16 {
    return @as(i16, @intCast(@min(idx, 40))) * 25 - 500;
}

pub const SettingsRowId = enum {
    // Audio
    audio_output,
    volume_leveling,
    audio_lang,
    audio_delay_ms,
    nav_sound,
    // Playback
    seek_step,
    auto_play_next,
    skip_segments,
    chapters,
    match_frame_rate,
    frame_rate_delay_secs,
    instant_trailer,
    trailer_sound,
    reduced_motion,
    lights_out,
    // Subtitles
    sub_default,
    sub_lang,
    sub_translate_foreign,
    sub_style,
    sub_opacity,
    sub_color,
    sub_size,
    sub_position,
    sub_stream_styling,
    sub_speaker_sfx,
    // Remote & Brain
    phone_pairing,
    brain_address,
    reconnect_brain,
    refresh_library,
    // System
    default_felt,
    adaptive_color,
    poster_size,
    device_codecs,
    about_velvet,
    hide_watched,
    owned_only,
    blur_unwatched,
    wrestling_section,
    clear_cache,
    reset_settings,
    service_status,

    pub fn isTucked(self: SettingsRowId) bool {
        return switch (self) {
            .sub_lang, .sub_opacity, .sub_speaker_sfx => true,
            else => false,
        };
    }

    pub fn groupHeader(self: SettingsRowId) ?[]const u8 {
        return switch (self) {
            .audio_output => "SIGNAL & TRACKS",
            .nav_sound => "INTERFACE SOUND",
            .seek_step => "WATCHING",
            .match_frame_rate => "PICTURE",
            .instant_trailer => "BROWSING & MOTION",
            .lights_out => "TONIGHT",
            .sub_default => "TRACK DEFAULTS",
            .sub_style => "APPEARANCE",
            .sub_stream_styling => "SEMANTICS",
            .phone_pairing => "COMPANION",
            .brain_address => "VELVET BRAIN",
            .default_felt => "APPEARANCE",
            .hide_watched => "LIBRARY",
            .device_codecs => "THIS TV",
            .clear_cache => "MAINTENANCE",
            else => null,
        };
    }

    pub fn isToggle(self: SettingsRowId) bool {
        return switch (self) {
            .volume_leveling, .instant_trailer, .trailer_sound, .auto_play_next, .chapters, .match_frame_rate, .reduced_motion, .sub_speaker_sfx, .adaptive_color, .hide_watched, .owned_only, .blur_unwatched, .wrestling_section => true,
            else => false,
        };
    }

    pub fn isChoice(self: SettingsRowId) bool {
        return self.optionCount() > 0;
    }

    pub fn optionCount(self: SettingsRowId) usize {
        return switch (self) {
            .audio_output => 4,
            .audio_lang => 6,
            .nav_sound => 11,
            .default_felt => 5,
            .poster_size => PosterSize.ALL.len,
            .seek_step => 3,
            .audio_delay_ms => 41,
            .frame_rate_delay_secs => frame_rate_delays.len,
            .skip_segments => 4,
            .lights_out => LightsOut.LADDER_LEN,
            .sub_default => 3,
            .sub_lang => 5,
            .sub_style => 4,
            .sub_opacity => 3,
            .sub_color => 3,
            .sub_size => 3,
            .sub_position => 3,
            .sub_translate_foreign => 2,
            .sub_stream_styling => 2,
            else => 0,
        };
    }

    pub fn isAction(self: SettingsRowId) bool {
        return switch (self) {
            .phone_pairing, .brain_address, .reconnect_brain, .refresh_library, .clear_cache, .reset_settings => true,
            else => false,
        };
    }

    pub fn isReadOnly(self: SettingsRowId) bool {
        return switch (self) {
            .device_codecs, .about_velvet, .service_status => true,
            else => false,
        };
    }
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
    /// Movies only: `Mark watched` / `Watched` (OK toggles; optimistic, Brain `POST /api/v1/watched`).
    mark_watched,
    /// All titles: `Save` / `Saved` (OK toggles; optimistic, Brain `POST /api/v1/saved`).
    toggle_saved,
    radar,
    remove_history,
};

/// A title offers either Episodes or Mark watched, never both.
pub const DetailActions = [@typeInfo(DetailAction).@"enum".field_names.len - 1]DetailAction;

/// What the Brain is asked to mark (`velvet_proto` `scope`).
pub const MarkWatchedScope = enum {
    title,
    episode,
    season,

    pub fn wire(self: MarkWatchedScope) []const u8 {
        return @tagName(self);
    }

    pub fn fromStr(s: []const u8) ?MarkWatchedScope {
        inline for (@typeInfo(MarkWatchedScope).@"enum".field_names, @typeInfo(MarkWatchedScope).@"enum".field_values) |f_name, f_value| {
            if (std.mem.eql(u8, s, f_name)) return @fromBackingInt(@intCast(f_value));
        }
        return null;
    }
};

/// Sub-focus inside `.series_episodes`: the episode row itself, its inline `Mark watched`
/// chip (Right from the row), or the season header's `Mark season watched` chip (Up from
/// the first episode). Long-OK on the row still opens Sources.
pub const SeriesEpisodeFocus = enum {
    row,
    mark_episode,
    mark_season,
    save_title,
    radar,
};

pub const HistoryActionKind = enum {
    remove,
    restore,
    external_remove,
    /// Shell's verdict on a `mark_watched` command; `ok: false` rolls the optimistic mark back.
    mark_watched,
    /// Shell's verdict on a `set_saved` command; `ok: false` rolls the optimistic save back.
    set_saved,
    /// Cross-screen WebSocket `saved_changed` broadcast.
    external_saved,
    /// Cross-screen WebSocket `watched_changed` broadcast (title scope).
    external_watched,
    /// Something was watched or unwatched, in any scope, and no card needs to be told.
    watch_changed,
    /// Where another screen is in a folder video or extra. Moves it in the lists that show it, and nothing else.
    clip_progress,
    profiles,
    radar,

    /// A title may now belong on another page of a Library that goes by watch state.
    pub fn changesWatchState(self: HistoryActionKind) bool {
        return switch (self) {
            .remove, .restore, .external_remove, .mark_watched, .external_watched, .watch_changed => true,
            .set_saved, .external_saved, .clip_progress, .profiles, .radar => false,
        };
    }

    pub fn fromStr(s: []const u8) ?HistoryActionKind {
        if (std.mem.eql(u8, s, "remove")) return .remove;
        if (std.mem.eql(u8, s, "restore")) return .restore;
        if (std.mem.eql(u8, s, "external_remove")) return .external_remove;
        if (std.mem.eql(u8, s, "mark_watched")) return .mark_watched;
        if (std.mem.eql(u8, s, "set_saved")) return .set_saved;
        if (std.mem.eql(u8, s, "external_saved")) return .external_saved;
        if (std.mem.eql(u8, s, "external_watched")) return .external_watched;
        if (std.mem.eql(u8, s, "watch_changed")) return .watch_changed;
        if (std.mem.eql(u8, s, "clip_progress")) return .clip_progress;
        if (std.mem.eql(u8, s, "profiles")) return .profiles;
        if (std.mem.eql(u8, s, "radar")) return .radar;
        return null;
    }
};

pub const HistoryActionPayload = struct {
    action: HistoryActionKind,
    ok: bool = false,
    media_id: []u8,
    removal_id: ?[]u8 = null,
    removed_rows: u32 = 0,
    restored_rows: u32 = 0,
    latest_progress: ?WatchProgress = null,
    /// `mark_watched` verdicts: the value that was asked for, and what it targeted.
    watched: bool = false,
    /// `set_saved` / `external_saved`: whether the title is saved.
    saved: bool = false,
    scope: MarkWatchedScope = .title,
    season: ?u16 = null,
    episode: ?u16 = null,
    /// `mark_watched` verdicts: the work the command named, which tells equal specials apart.
    work_id: ?i64 = null,
    household: @import("household.zig").Payload = .{},

    pub fn deinit(self: *HistoryActionPayload, allocator: std.mem.Allocator) void {
        self.household.deinit(allocator);
        allocator.free(self.media_id);
        if (self.removal_id) |s| allocator.free(s);
        self.removal_id = null;
    }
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
    library: LibraryDiscovery = .{},
    /// Read again only because something was watched: the titles on screen are still good.
    after_watching: bool = false,

    pub fn deinit(self: *DiscoveryCatalog, allocator: std.mem.Allocator) void {
        for (self.categories) |*c| c.deinit(allocator);
        if (self.categories.len > 0) allocator.free(self.categories);
        self.categories = &.{};
        self.library.deinit(allocator);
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
    // A native anime row is a distinct work. Its number is only its
    // position in the displayed franchise, not a season of the root title.
    media_id: ?[]u8 = null,
    work_id: ?i64 = null,
    work_title: ?[]u8 = null,
    is_movie: bool = false,
    is_optional: bool = false,
    name: []u8,
    overview: []u8,
    episode_count: u16 = 0,
    poster_path: ?[]u8 = null,
    /// Null when the Brain only says how many episodes there are, as for anime specials.
    watched_count: ?u16 = 0,
    in_progress_episode: ?u16 = null,

    rating: ?f32 = null,

    pub fn deinit(self: *SeasonSummary, allocator: std.mem.Allocator) void {
        if (self.media_id) |id| allocator.free(id);
        if (self.work_title) |title| allocator.free(title);
        allocator.free(self.name);
        allocator.free(self.overview);
        if (self.poster_path) |s| allocator.free(s);
    }
};

pub fn showSpineRatings(seasons: []const SeasonSummary, work_native: bool) bool {
    if (!work_native) return false;
    var rated: usize = 0;
    for (seasons) |season| {
        if (season.rating != null) rated += 1;
        if (rated >= 2) return true;
    }
    return false;
}

pub const EpisodeItem = struct {
    display_season: ?u16 = null,
    /// The work an anime special belongs to.
    work_id: ?i64 = null,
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

    /// An explicit pick in Specials carries zero. Home resumes without a list omit the hint.
    pub fn host(self: *const EpisodeItem, loaded: u16) EpisodeHost {
        if (self.season != 0) return .{ .display_season = self.display_season };
        return .{ .display_season = self.display_season orelse loaded, .work_id = self.work_id };
    }

    pub fn unit(self: *const EpisodeItem) UnitRef {
        return .{ .season = self.season, .episode = self.episode, .work_id = self.work_id };
    }

    /// Score worth showing on an episode card (`★ 8.6`): 0.05 < r <= 10, else null.
    pub fn displayRating(self: *const EpisodeItem) ?f32 {
        const r = self.rating orelse return null;
        if (!(r > 0.05 and r <= 10.0)) return null;
        return r;
    }

    pub fn isWatched(self: *const EpisodeItem) bool {
        if (self.progress) |p| return p.watched or p.percent >= 98.0;
        return false;
    }

    pub fn inProgress(self: *const EpisodeItem) bool {
        if (self.progress) |p| return p.isResumable();
        return false;
    }

    pub fn remainingMins(self: *const EpisodeItem) ?u16 {
        return cardRemainingMins(self.runtime_mins, self.progress);
    }
};

pub fn freeEpisodes(allocator: std.mem.Allocator, eps: []EpisodeItem) void {
    for (eps) |*e| e.deinit(allocator);
    if (eps.len > 0) allocator.free(eps);
}

pub const NextUpEpisode = struct {
    display_season: ?u16 = null,
    work_id: ?i64 = null,
    season: u16 = 1,
    episode: u16 = 1,
    title: []u8,
    resume_secs: f64 = 0.0,
    is_resume: bool = false,

    pub fn unit(self: *const NextUpEpisode) UnitRef {
        return .{ .season = self.season, .episode = self.episode, .work_id = self.work_id };
    }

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
    /// The AniList Franchise Spine (seasons are cours): season switches stay work-native.
    work_native: bool = false,
    /// The media id this detail answers when it differs from `item.id` (a legacy `anime:<tmdb>` open).
    request_media_id: ?[]u8 = null,
    extras: []clips.Clip = &.{},

    pub fn deinit(self: *SeriesDetail, allocator: std.mem.Allocator) void {
        self.item.deinit(allocator);
        if (self.request_media_id) |r| allocator.free(r);
        for (self.seasons) |*s| s.deinit(allocator);
        if (self.seasons.len > 0) allocator.free(self.seasons);
        freeEpisodes(allocator, self.episodes);
        if (self.next_up) |*n| n.deinit(allocator);
        clips.free(allocator, self.extras);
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
    subtitles = 2,
    audio = 3,
    sources = 4,
    stop = 5,
    /// "Chapters 7 of 24": shown between Audio and Sources only on chaptered files
    /// (visual order comes from `AppState.osdControlOrder`, not from these values).
    chapters = 6,
    /// Appended so existing shell pointer IDs stay stable.
    watching = 7,

    pub const count: usize = 8;
};

pub const PlaybackRailTab = enum(usize) {
    subtitles = 0,
    audio = 1,
    style = 2,
    /// Fit / Fill: only offered for video that is not 16:9 (`AppState.videoZoomable`).
    picture = 3,

    pub const count: usize = 4;

    pub fn label(self: PlaybackRailTab) []const u8 {
        return switch (self) {
            .subtitles => "Subtitles",
            .audio => "Audio",
            .style => "Style",
            .picture => "Picture",
        };
    }
};

/// How non-16:9 video meets the 16:9 screen: the whole frame with bars, or zoomed to fill.
pub const VideoFit = enum {
    fit,
    fill,

    pub fn wire(self: VideoFit) []const u8 {
        return @tagName(self);
    }

    pub fn fromWire(s: []const u8) ?VideoFit {
        if (std.mem.eql(u8, s, "fit")) return .fit;
        if (std.mem.eql(u8, s, "fill")) return .fill;
        return null;
    }
};

pub const ExternalSubStatus = enum(u8) {
    idle = 0,
    loading = 1,
    loaded = 2,
    empty = 3,
    err = 4,
    unavailable = 5,

    pub fn fromWire(s: []const u8) ExternalSubStatus {
        if (std.mem.eql(u8, s, "loading")) return .loading;
        if (std.mem.eql(u8, s, "loaded")) return .loaded;
        if (std.mem.eql(u8, s, "empty")) return .empty;
        if (std.mem.eql(u8, s, "error")) return .err;
        if (std.mem.eql(u8, s, "unavailable")) return .unavailable;
        return .idle;
    }
};

pub const SubtitleTrackInfo = struct {
    id: []u8,
    label: []u8,
    detail: []u8,
    format: []u8,
    lang: []u8,
    lang_name: []u8,
    preferred: bool = false,
    selected: bool = false,
    forced: bool = false,
    sdh: bool = false,
    external: bool = false,
    is_bitmap: bool = false,

    pub fn deinit(self: *SubtitleTrackInfo, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.label);
        allocator.free(self.detail);
        allocator.free(self.format);
        allocator.free(self.lang);
        allocator.free(self.lang_name);
    }
};

pub const AudioTrackInfo = struct {
    id: []u8,
    label: []u8,
    codec: []u8,
    detail: []u8,
    lang: []u8,
    selected: bool = false,

    pub fn deinit(self: *AudioTrackInfo, allocator: std.mem.Allocator) void {
        allocator.free(self.id);
        allocator.free(self.label);
        allocator.free(self.codec);
        allocator.free(self.detail);
        allocator.free(self.lang);
    }
};

pub const PlaybackTracksPayload = struct {
    audio_label: []u8,
    subtitle_label: []u8,
    text_disabled: bool = false,
    active_is_bitmap: bool = false,
    unsupported_sub_count: u16 = 0,
    has_preferred_sub: bool = false,
    preferred_lang_label: []u8,
    external_status: ExternalSubStatus = .idle,
    external_message: []u8,
    subtitle_tracks: []SubtitleTrackInfo = &.{},
    audio_tracks: []AudioTrackInfo = &.{},
    /// `"sync_timing": {"available", "original"}`: the active external subtitle is brain-timed
    /// (or the viewer switched it back to its published timing).
    sync_available: bool = false,
    sync_original: bool = false,

    pub fn deinit(self: *PlaybackTracksPayload, allocator: std.mem.Allocator) void {
        allocator.free(self.audio_label);
        allocator.free(self.subtitle_label);
        allocator.free(self.preferred_lang_label);
        allocator.free(self.external_message);
        for (self.subtitle_tracks) |*t| t.deinit(allocator);
        if (self.subtitle_tracks.len > 0) allocator.free(self.subtitle_tracks);
        for (self.audio_tracks) |*t| t.deinit(allocator);
        if (self.audio_tracks.len > 0) allocator.free(self.audio_tracks);
    }
};

pub const SubtitleStyle = enum {
    minimal,
    glass,
    cinema,
    high_contrast,

    pub fn wire(self: SubtitleStyle) []const u8 {
        return switch (self) {
            .minimal => "minimal",
            .glass => "glass",
            .cinema => "cinema",
            .high_contrast => "high_contrast",
        };
    }

    pub fn label(self: SubtitleStyle) []const u8 {
        return switch (self) {
            .minimal => "Minimal",
            .glass => "Glass",
            .cinema => "Cinema",
            .high_contrast => "High Contrast",
        };
    }

    pub fn description(self: SubtitleStyle) []const u8 {
        return switch (self) {
            .minimal => "Bare text with a fine dark edge and drop shadow. Picture stays untouched.",
            .glass => "Translucent smoked glass hugging each line with a fine 1px hairline.",
            .cinema => "Bare text with a soft halo over a gently shaded lower frame.",
            .high_contrast => "Larger bold text on a solid basalt plate for maximum legibility.",
        };
    }

    pub fn shortCaption(self: SubtitleStyle) []const u8 {
        return switch (self) {
            .minimal => "Crisp inked edge, picture untouched",
            .glass => "Smoked glass behind each line",
            .cinema => "Soft halo, shaded lower frame",
            .high_contrast => "Bold type on a solid plate",
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitleStyle {
        if (std.mem.eql(u8, s, "minimal") or std.mem.eql(u8, s, "off")) return .minimal;
        if (std.mem.eql(u8, s, "glass")) return .glass;
        if (std.mem.eql(u8, s, "cinema")) return .cinema;
        if (std.mem.eql(u8, s, "high_contrast")) return .high_contrast;
        return null;
    }

    pub fn next(self: SubtitleStyle) SubtitleStyle {
        return switch (self) {
            .minimal => .glass,
            .glass => .cinema,
            .cinema => .high_contrast,
            .high_contrast => .minimal,
        };
    }
};

pub const SubtitleColor = enum {
    white,
    ivory,
    gold,

    pub fn wire(self: SubtitleColor) []const u8 {
        return switch (self) {
            .white => "white",
            .ivory => "ivory",
            .gold => "gold",
        };
    }

    pub fn label(self: SubtitleColor) []const u8 {
        return switch (self) {
            .white => "Crisp White",
            .ivory => "Warm Ivory",
            .gold => "Cinema Gold",
        };
    }

    pub fn description(self: SubtitleColor) []const u8 {
        return switch (self) {
            .white => "Clean neutral cinema white (#F6F6F4) — bright and sharp without harsh glare.",
            .ivory => "Soft warm paper ivory (#ECE6DC) matched to Velvet’s screening-room palette.",
            .gold => "Classic 35mm theatrical gold (#F4D87B) that separates naturally from bright skies.",
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitleColor {
        if (std.mem.eql(u8, s, "white")) return .white;
        if (std.mem.eql(u8, s, "ivory")) return .ivory;
        if (std.mem.eql(u8, s, "gold")) return .gold;
        return null;
    }

    pub fn next(self: SubtitleColor) SubtitleColor {
        return switch (self) {
            .white => .ivory,
            .ivory => .gold,
            .gold => .white,
        };
    }

    pub fn rgb(self: SubtitleColor) [3]u8 {
        return switch (self) {
            .white => .{ 0xF6, 0xF6, 0xF4 },
            .ivory => .{ 0xEC, 0xE6, 0xDC },
            .gold => .{ 0xF4, 0xD8, 0x7B },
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

/// Subtle UI tile-navigation sound theme. Wire values & integer codes match `NavSoundConfig.kt`.
pub const NavSound = enum(i32) {
    off = 0,
    velvet_felt = 1,
    projection_click = 2,
    smoked_glass = 3,
    warm_marimba = 4,
    linen_brush = 5,
    oxblood_kalimba = 6,
    suede_tap = 7,
    walnut_detent = 8,
    felt_piano = 9,
    amber_chime = 10,

    pub const LADDER_ORDER = [_]NavSound{
        .velvet_felt,
        .suede_tap,
        .linen_brush,
        .walnut_detent,
        .projection_click,
        .smoked_glass,
        .warm_marimba,
        .oxblood_kalimba,
        .felt_piano,
        .amber_chime,
        .off,
    };

    pub fn wire(self: NavSound) []const u8 {
        return switch (self) {
            .off => "off",
            .velvet_felt => "velvet_felt",
            .projection_click => "projection_click",
            .smoked_glass => "smoked_glass",
            .warm_marimba => "warm_marimba",
            .linen_brush => "linen_brush",
            .oxblood_kalimba => "oxblood_kalimba",
            .suede_tap => "suede_tap",
            .walnut_detent => "walnut_detent",
            .felt_piano => "felt_piano",
            .amber_chime => "amber_chime",
        };
    }

    pub fn label(self: NavSound) []const u8 {
        return switch (self) {
            .off => "Off",
            .velvet_felt => "Velvet Felt",
            .projection_click => "Projection Click",
            .smoked_glass => "Smoked Glass",
            .warm_marimba => "Warm Marimba",
            .linen_brush => "Linen Brush",
            .oxblood_kalimba => "Oxblood Kalimba",
            .suede_tap => "Suede Tap",
            .walnut_detent => "Walnut Detent",
            .felt_piano => "Felt Piano",
            .amber_chime => "Amber Chime",
        };
    }

    pub fn shortDetail(self: NavSound) []const u8 {
        return switch (self) {
            .off => "Silent navigation",
            .velvet_felt => "Plush brushed detent",
            .suede_tap => "Cushioned fingertip",
            .linen_brush => "Whispered upholstery",
            .walnut_detent => "Oiled hardwood notch",
            .projection_click => "Soft cinema latch",
            .smoked_glass => "Dark glass shimmer",
            .warm_marimba => "Yarn-mallet rosewood",
            .oxblood_kalimba => "Felt-damped thumb piano",
            .felt_piano => "Muted upright hammer",
            .amber_chime => "Soft dusk bell",
        };
    }

    pub fn description(self: NavSound) []const u8 {
        return switch (self) {
            .off => "Silent tile navigation with zero UI sound cues.",
            .velvet_felt => "Soft brushed-felt cushion with warm, quiet upholstery resonance.",
            .projection_click => "Gentle damped analog cinema tick, smoothed for late-night viewing.",
            .smoked_glass => "Soft smoked-glass harmonic bloom with a rounded edge.",
            .warm_marimba => "Cozy hollow rosewood bar kissed with a soft yarn mallet.",
            .linen_brush => "Airy swept-nap brush across warm woven linen.",
            .oxblood_kalimba => "Muted felt-kalimba note stepping gently across tiles.",
            .suede_tap => "Ultra-quiet leather-and-suede fingertip rest with zero sharp edge.",
            .walnut_detent => "Refined rotary-knob notch in oiled walnut, smooth and unhurried.",
            .felt_piano => "Intimate felt-rail upright piano note, warm and misty like a quiet room.",
            .amber_chime => "Delicate muted celesta shimmer tuned for dark-room browsing.",
        };
    }

    pub fn fromWire(s: []const u8) ?NavSound {
        if (std.mem.eql(u8, s, "off")) return .off;
        if (std.mem.eql(u8, s, "velvet_felt")) return .velvet_felt;
        if (std.mem.eql(u8, s, "projection_click")) return .projection_click;
        if (std.mem.eql(u8, s, "smoked_glass")) return .smoked_glass;
        if (std.mem.eql(u8, s, "warm_marimba")) return .warm_marimba;
        if (std.mem.eql(u8, s, "linen_brush") or std.mem.eql(u8, s, "curtain_whisper")) return .linen_brush;
        if (std.mem.eql(u8, s, "oxblood_kalimba") or std.mem.eql(u8, s, "champagne_pluck")) return .oxblood_kalimba;
        if (std.mem.eql(u8, s, "suede_tap")) return .suede_tap;
        if (std.mem.eql(u8, s, "walnut_detent")) return .walnut_detent;
        if (std.mem.eql(u8, s, "felt_piano")) return .felt_piano;
        if (std.mem.eql(u8, s, "amber_chime")) return .amber_chime;
        return null;
    }

    pub fn ladderIndex(self: NavSound) usize {
        for (LADDER_ORDER, 0..) |item, i| {
            if (item == self) return i;
        }
        return 0;
    }

    pub fn next(self: NavSound) NavSound {
        return LADDER_ORDER[(self.ladderIndex() + 1) % LADDER_ORDER.len];
    }

    pub fn prev(self: NavSound) NavSound {
        const i = self.ladderIndex();
        return LADDER_ORDER[if (i == 0) LADDER_ORDER.len - 1 else i - 1];
    }
};

/// Audio output profile preference; `auto` follows the detected TV hardware preset.
/// Concrete wire values mirror `velvet_proto::AudioOutputProfile` and `DeviceProfiles.kt::AudioOutput`.
pub const AudioOutputSetting = enum {
    auto,
    optical_spdif,
    hdmi_earc,
    stereo_pcm,

    pub fn wire(self: AudioOutputSetting) []const u8 {
        return switch (self) {
            .auto => "auto",
            .optical_spdif => "optical_spdif",
            .hdmi_earc => "hdmi_earc",
            .stereo_pcm => "stereo_pcm",
        };
    }

    pub fn label(self: AudioOutputSetting) []const u8 {
        return switch (self) {
            .auto => "Auto",
            .optical_spdif => "Optical S/PDIF",
            .hdmi_earc => "HDMI eARC",
            .stereo_pcm => "Stereo PCM",
        };
    }

    pub fn shortLabel(self: AudioOutputSetting) []const u8 {
        return switch (self) {
            .auto => "Auto",
            .optical_spdif => "Optical",
            .hdmi_earc => "eARC",
            .stereo_pcm => "Stereo",
        };
    }

    pub fn description(self: AudioOutputSetting) []const u8 {
        return switch (self) {
            .auto => "Follows this TV's hardware preset and syncs it with your Velvet Brain.",
            .optical_spdif => "Prioritizes AC-3 5.1, DTS, and PCM streams for clean optical passthrough without heavy TV transcode.",
            .hdmi_earc => "Unlocks TrueHD Atmos, DTS-HD MA, and DD+ passthrough for eARC soundbars and AV receivers.",
            .stereo_pcm => "Prefers crisp stereo PCM, AAC, and AC-3 mixes for TV speakers or 2.0 setups.",
        };
    }

    pub fn fromWire(s: []const u8) ?AudioOutputSetting {
        if (std.mem.eql(u8, s, "auto")) return .auto;
        if (std.mem.eql(u8, s, "optical_spdif")) return .optical_spdif;
        if (std.mem.eql(u8, s, "hdmi_earc")) return .hdmi_earc;
        if (std.mem.eql(u8, s, "stereo_pcm")) return .stereo_pcm;
        return null;
    }

    pub fn next(self: AudioOutputSetting) AudioOutputSetting {
        return switch (self) {
            .auto => .optical_spdif,
            .optical_spdif => .hdmi_earc,
            .hdmi_earc => .stereo_pcm,
            .stereo_pcm => .auto,
        };
    }
};

pub const AudioLanguagePref = enum {
    original,
    device_default,
    en,
    ja,
    es,
    fr,

    pub fn wire(self: AudioLanguagePref) []const u8 {
        return switch (self) {
            .original => "original",
            .device_default => "device_default",
            .en => "en",
            .ja => "ja",
            .es => "es",
            .fr => "fr",
        };
    }

    pub fn label(self: AudioLanguagePref) []const u8 {
        return switch (self) {
            .original => "Original",
            .device_default => "Device default",
            .en => "English",
            .ja => "Japanese",
            .es => "Spanish",
            .fr => "French",
        };
    }

    pub fn description(self: AudioLanguagePref) []const u8 {
        return switch (self) {
            .original => "Plays each film or show in its native language (e.g. Japanese for anime), falling back to the stream default.",
            .device_default => "Matches your TV's system language, falling back to English.",
            .en => "Prefers English audio tracks when multiple dubs are bundled.",
            .ja => "Prefers Japanese audio tracks first, ideal for anime and Japanese cinema.",
            .es => "Prefers Spanish audio tracks when available.",
            .fr => "Prefers French audio tracks when available.",
        };
    }

    pub fn fromWire(s: []const u8) ?AudioLanguagePref {
        if (std.mem.eql(u8, s, "original")) return .original;
        if (std.mem.eql(u8, s, "device_default")) return .device_default;
        if (std.mem.eql(u8, s, "en")) return .en;
        if (std.mem.eql(u8, s, "ja")) return .ja;
        if (std.mem.eql(u8, s, "es")) return .es;
        if (std.mem.eql(u8, s, "fr")) return .fr;
        return null;
    }

    pub fn next(self: AudioLanguagePref) AudioLanguagePref {
        return switch (self) {
            .original => .device_default,
            .device_default => .en,
            .en => .ja,
            .ja => .es,
            .es => .fr,
            .fr => .original,
        };
    }
};

/// `Lights out` (Settings › Playback › Tonight): when the evening ends, or Off. Minutes after
/// local midnight (0 = midnight, 0..240 = after midnight, 1020..1439 = the evening), matching
/// the Brain's household `lights_out_mins` (`null` = Off). Off hides the Ends Before lens.
pub const LightsOut = struct {
    mins: ?u16 = 23 * 60,

    pub const default: LightsOut = .{};
    pub const off: LightsOut = .{ .mins = null };
    /// Ends Before keeps this much slack before lights out.
    pub const MARGIN_MINS: u16 = 10;
    /// Budgets round down to this step so the feed key stays warm while the clock ticks.
    pub const BUCKET_MINS: u16 = 5;
    /// Settings ladder: Off, then 7:00 PM .. 2:00 AM every 15 minutes (29 times).
    pub const LADDER_LEN: usize = 30;
    pub const LADDER_FIRST_MINS: u16 = 19 * 60;
    pub const LADDER_STEP_MINS: u16 = 15;
    /// Times before 05:00 belong to the same evening (both for now and for lights out).
    pub const EVENING_WRAP_MINS: u16 = 5 * 60;

    pub fn at(m: u16) LightsOut {
        return .{ .mins = m };
    }

    pub fn isOff(self: LightsOut) bool {
        return self.mins == null;
    }

    pub fn eql(a: LightsOut, b: LightsOut) bool {
        if (a.mins == null or b.mins == null) return a.mins == null and b.mins == null;
        return a.mins.? == b.mins.?;
    }

    /// A wire minute value (`lights_out_mins`) when it is a plausible bedtime: 17:00..24:00 or
    /// 00:00..04:00. `1440` (24:00) normalizes to `0`. Anything else is refused.
    pub fn fromWireMins(n: i64) ?LightsOut {
        if (n == 24 * 60) return at(0);
        if (n >= 17 * 60 and n < 24 * 60) return at(@intCast(n));
        if (n >= 0 and n <= 4 * 60) return at(@intCast(n));
        return null;
    }

    /// Minutes on the evening's clock: after-midnight times sit past 24:00.
    pub fn eveningMins(m: u16) u32 {
        return if (m < EVENING_WRAP_MINS) @as(u32, m) + 24 * 60 else m;
    }

    /// Fills `out` with the Settings ladder (Off first); returns how many entries (always 30).
    pub fn ladder(out: *[LADDER_LEN]?u16) usize {
        out[0] = null;
        var i: usize = 1;
        while (i < LADDER_LEN) : (i += 1) out[i] = ladderMins(i);
        return LADDER_LEN;
    }

    /// Minutes for ladder entry `idx` (null for Off at 0).
    pub fn ladderMins(idx: usize) ?u16 {
        if (idx == 0) return null;
        const step: u32 = @intCast(@min(idx, LADDER_LEN - 1) - 1);
        const ev: u32 = LADDER_FIRST_MINS + step * LADDER_STEP_MINS;
        return @intCast(ev % (24 * 60));
    }

    pub fn fromIndex(idx: usize) LightsOut {
        return .{ .mins = ladderMins(idx) };
    }

    /// Ladder position: exact match, else the nearest rung (a Brain value off the 15-minute grid).
    pub fn index(self: LightsOut) usize {
        const m = self.mins orelse return 0;
        const ev = eveningMins(m);
        var best: usize = 1;
        var best_d: u32 = std.math.maxInt(u32);
        var i: usize = 1;
        while (i < LADDER_LEN) : (i += 1) {
            const r = eveningMins(ladderMins(i).?);
            const d = if (r > ev) r - ev else ev - r;
            if (d < best_d) {
                best_d = d;
                best = i;
            }
        }
        return best;
    }

    /// One rung later (wrapping 2:00 AM back to Off): the Settings row's OK-to-cycle.
    pub fn next(self: LightsOut) LightsOut {
        return fromIndex((self.index() + 1) % LADDER_LEN);
    }

    fn clockParts(m: u16) struct { h12: u16, mm: u16, pm: bool } {
        const h24 = (m / 60) % 24;
        const h12: u16 = if (h24 % 12 == 0) 12 else h24 % 12;
        return .{ .h12 = h12, .mm = m % 60, .pm = h24 >= 12 };
    }

    /// Settings value: `Off`, `7:00 PM`, `10:45 PM`, `Midnight`, `12:15 AM`, `2:00 AM`.
    pub fn formatValue(self: LightsOut, buf: []u8) []const u8 {
        const m = self.mins orelse return "Off";
        if (m == 0) return "Midnight";
        const p = clockParts(m);
        return std.fmt.bufPrint(buf, "{d}:{d:0>2} {s}", .{ p.h12, p.mm, if (p.pm) "PM" else "AM" }) catch "";
    }

    /// Lens label: `Ends Before 8 PM`, `Ends Before 10:30 PM`, `Ends Before Midnight`.
    pub fn formatLens(self: LightsOut, buf: []u8) []const u8 {
        const m = self.mins orelse return "Ends Before";
        if (m == 0) return "Ends Before Midnight";
        const p = clockParts(m);
        const ampm: []const u8 = if (p.pm) "PM" else "AM";
        if (p.mm == 0) return std.fmt.bufPrint(buf, "Ends Before {d} {s}", .{ p.h12, ampm }) catch "Ends Before";
        return std.fmt.bufPrint(buf, "Ends Before {d}:{d:0>2} {s}", .{ p.h12, p.mm, ampm }) catch "Ends Before";
    }

    /// Empty-state words: `Nothing ends before 8 tonight`, `Nothing ends before midnight tonight`.
    pub fn formatEmpty(self: LightsOut, buf: []u8) []const u8 {
        const m = self.mins orelse return "Nothing fits tonight";
        if (m == 0) return "Nothing ends before midnight tonight";
        const p = clockParts(m);
        if (p.mm == 0) return std.fmt.bufPrint(buf, "Nothing ends before {d} tonight", .{p.h12}) catch "";
        return std.fmt.bufPrint(buf, "Nothing ends before {d}:{d:0>2} tonight", .{ p.h12, p.mm }) catch "";
    }

    /// Minutes a film may run to end `MARGIN_MINS` before lights out at `now_mins` (local
    /// minutes since midnight). Before 05:00 counts as the same evening for BOTH the clock and
    /// lights out, so a 00:15..02:00 bedtime works from the evening before. Rounded down to
    /// `BUCKET_MINS`; null under 30 minutes or when Off. Mirrors `velvet_proto::ends_before_budget`.
    pub fn budget(self: LightsOut, now_mins: u16) ?u16 {
        const lights = self.mins orelse return null;
        const now = eveningMins(now_mins);
        const end: u32 = eveningMins(lights) -| MARGIN_MINS;
        if (end <= now) return null;
        const left = (end - now) / BUCKET_MINS * BUCKET_MINS;
        if (left < 30) return null;
        return @intCast(@min(left, 600));
    }
};

/// Which web TV shell hosts the core. `none` is every native client.
pub const WebPlatform = enum {
    none,
    webos,
    tizen,
};

pub const SeekStep = enum(u16) {
    s10 = 10,
    s15 = 15,
    s30 = 30,

    pub fn secs(self: SeekStep) u16 {
        return @backingInt(self);
    }

    pub fn label(self: SeekStep) []const u8 {
        return switch (self) {
            .s10 => "10s",
            .s15 => "15s",
            .s30 => "30s",
        };
    }

    pub fn fromSecs(n: u64) ?SeekStep {
        return switch (n) {
            10 => .s10,
            15 => .s15,
            30 => .s30,
            else => null,
        };
    }

    pub fn next(self: SeekStep) SeekStep {
        return switch (self) {
            .s10 => .s15,
            .s15 => .s30,
            .s30 => .s10,
        };
    }

    /// Kodi-style progressive tap-skip ladder starting from this base seek step.
    pub fn tapRungs(self: SeekStep) []const i32 {
        return switch (self) {
            .s10 => &[_]i32{ 10, 30, 60, 180, 300, 600, 1800 },
            .s15 => &[_]i32{ 15, 30, 60, 180, 300, 600, 1800 },
            .s30 => &[_]i32{ 30, 60, 180, 300, 600, 1800 },
        };
    }

    pub fn ladderSummary(self: SeekStep) []const u8 {
        return switch (self) {
            .s10 => "10s · 30s · 1m · 3m · 5m · 10m · 30m",
            .s15 => "15s · 30s · 1m · 3m · 5m · 10m · 30m",
            .s30 => "30s · 1m · 3m · 5m · 10m · 30m",
        };
    }

    /// Signed jump delta in seconds for signed tap index `step_idx` (0 = origin, ±1..N = rungs,
    /// beyond ±N repeats the top 30m step: 1h, 1h 30m, ...).
    pub fn tapDeltaSecs(self: SeekStep, step_idx: i32) i32 {
        if (step_idx == 0) return 0;
        const sign: i32 = if (step_idx < 0) -1 else 1;
        const mag: u32 = @abs(step_idx);
        const rungs = self.tapRungs();
        const abs_delta: i32 = if (mag <= rungs.len)
            rungs[mag - 1]
        else blk: {
            const extra: i64 = @as(i64, mag) - @as(i64, @intCast(rungs.len)) + 1;
            const top: i64 = rungs[rungs.len - 1];
            const clamped: i64 = @min(extra * top, 86_400);
            break :blk @intCast(clamped);
        };
        return sign * abs_delta;
    }

    /// Formats a signed skip delta as e.g. "+15s", "-1m", "+3m", "+30m", "+1h", "+1h 30m", "0s".
    /// Uses ASCII '-' so every glyph is guaranteed present in the baked atlas.
    pub fn formatDelta(delta_secs: i32, buf: []u8) []const u8 {
        if (delta_secs == 0) return "0s";
        const sign: u8 = if (delta_secs < 0) '-' else '+';
        const abs_s: u32 = @abs(delta_secs);
        if (abs_s < 60) {
            return std.fmt.bufPrint(buf, "{c}{d}s", .{ sign, abs_s }) catch "0s";
        }
        if (abs_s < 3600) {
            const m = abs_s / 60;
            const rem = abs_s % 60;
            if (rem == 0) return std.fmt.bufPrint(buf, "{c}{d}m", .{ sign, m }) catch "0s";
            return std.fmt.bufPrint(buf, "{c}{d}m {d}s", .{ sign, m, rem }) catch "0s";
        }
        const h = abs_s / 3600;
        const m = (abs_s % 3600) / 60;
        if (m == 0) return std.fmt.bufPrint(buf, "{c}{d}h", .{ sign, h }) catch "0s";
        return std.fmt.bufPrint(buf, "{c}{d}h {d}m", .{ sign, h, m }) catch "0s";
    }
};

pub const SubtitleDefaultMode = enum {
    on,
    forced_only,
    off,

    pub fn wire(self: SubtitleDefaultMode) []const u8 {
        return switch (self) {
            .on => "on",
            .forced_only => "forced_only",
            .off => "off",
        };
    }

    pub fn label(self: SubtitleDefaultMode) []const u8 {
        return switch (self) {
            .on => "On",
            .forced_only => "Forced only",
            .off => "Off",
        };
    }

    pub fn description(self: SubtitleDefaultMode) []const u8 {
        return switch (self) {
            .on => "Automatically enables your preferred subtitle track when playback starts.",
            .forced_only => "Only displays forced tracks for foreign dialogue and on-screen signs.",
            .off => "Starts every title with subtitles off; toggle anytime from the playback OSD.",
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitleDefaultMode {
        if (std.mem.eql(u8, s, "on")) return .on;
        if (std.mem.eql(u8, s, "forced_only")) return .forced_only;
        if (std.mem.eql(u8, s, "off")) return .off;
        return null;
    }

    pub fn next(self: SubtitleDefaultMode) SubtitleDefaultMode {
        return switch (self) {
            .on => .forced_only,
            .forced_only => .off,
            .off => .on,
        };
    }
};

pub const SubtitleLanguagePref = enum {
    device_default,
    en,
    ja,
    es,
    fr,

    pub fn wire(self: SubtitleLanguagePref) []const u8 {
        return switch (self) {
            .device_default => "device_default",
            .en => "en",
            .ja => "ja",
            .es => "es",
            .fr => "fr",
        };
    }

    pub fn label(self: SubtitleLanguagePref) []const u8 {
        return switch (self) {
            .device_default => "Device default",
            .en => "English",
            .ja => "Japanese",
            .es => "Spanish",
            .fr => "French",
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitleLanguagePref {
        if (std.mem.eql(u8, s, "device_default")) return .device_default;
        if (std.mem.eql(u8, s, "en")) return .en;
        if (std.mem.eql(u8, s, "ja")) return .ja;
        if (std.mem.eql(u8, s, "es")) return .es;
        if (std.mem.eql(u8, s, "fr")) return .fr;
        return null;
    }

    pub fn next(self: SubtitleLanguagePref) SubtitleLanguagePref {
        return switch (self) {
            .device_default => .en,
            .en => .ja,
            .ja => .es,
            .es => .fr,
            .fr => .device_default,
        };
    }
};

pub const SubtitleOpacity = enum {
    subtle,
    default,
    solid,

    pub fn wire(self: SubtitleOpacity) []const u8 {
        return switch (self) {
            .subtle => "subtle",
            .default => "default",
            .solid => "solid",
        };
    }

    pub fn label(self: SubtitleOpacity) []const u8 {
        return switch (self) {
            .subtle => "Subtle",
            .default => "Default",
            .solid => "Solid",
        };
    }

    pub fn description(self: SubtitleOpacity) []const u8 {
        return switch (self) {
            .subtle => "Lighter smoked-espresso tint that lets bright scenes breathe behind dialogue.",
            .default => "Balanced Projection Glass opacity tuned for 4K HDR contrast.",
            .solid => "Deeper espresso glass plate for busy or bright backgrounds.",
        };
    }

    pub fn alphaScale(self: SubtitleOpacity) f32 {
        return switch (self) {
            .subtle => 0.72,
            .default => 1.0,
            .solid => 1.32,
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitleOpacity {
        if (std.mem.eql(u8, s, "subtle")) return .subtle;
        if (std.mem.eql(u8, s, "default")) return .default;
        if (std.mem.eql(u8, s, "solid")) return .solid;
        return null;
    }

    pub fn next(self: SubtitleOpacity) SubtitleOpacity {
        return switch (self) {
            .subtle => .default,
            .default => .solid,
            .solid => .subtle,
        };
    }
};

pub const SubtitlePosition = enum {
    low,
    default,
    raised,

    pub fn wire(self: SubtitlePosition) []const u8 {
        return switch (self) {
            .low => "low",
            .default => "default",
            .raised => "raised",
        };
    }

    pub fn label(self: SubtitlePosition) []const u8 {
        return switch (self) {
            .low => "Low",
            .default => "Default",
            .raised => "Raised",
        };
    }

    pub fn description(self: SubtitlePosition) []const u8 {
        return switch (self) {
            .low => "Sits closer to the bottom letterbox edge, keeping the frame clear.",
            .default => "Standard cinema lower-third baseline inside the 10-foot safe zone.",
            .raised => "Lifts captions higher to clear lower-third credits or soundbars.",
        };
    }

    pub fn restingBottomPx(self: SubtitlePosition) i32 {
        return switch (self) {
            .low => 1012,
            .default => 980,
            .raised => 936,
        };
    }

    pub fn fromWire(s: []const u8) ?SubtitlePosition {
        if (std.mem.eql(u8, s, "low")) return .low;
        if (std.mem.eql(u8, s, "default")) return .default;
        if (std.mem.eql(u8, s, "raised")) return .raised;
        return null;
    }

    pub fn next(self: SubtitlePosition) SubtitlePosition {
        return switch (self) {
            .low => .default,
            .default => .raised,
            .raised => .low,
        };
    }
};

/// Live device & Brain telemetry hydrated from the Android shell via `nativeSetSettingsJson`.
/// How the Android shell came by its Brain address (`brain_source` in the settings JSON).
/// Display-only: tells the viewer whether discovery is automatic or the address was set by hand.
pub const BrainSourceKind = enum {
    default,
    discovered,
    explicit,

    /// `"intent"` is the Android shell's persisted wire for an explicit (ADB / typed) address.
    pub fn fromWire(s: []const u8) ?BrainSourceKind {
        if (std.mem.eql(u8, s, "explicit") or std.mem.eql(u8, s, "intent")) return .explicit;
        if (std.mem.eql(u8, s, "discovered")) return .discovered;
        if (std.mem.eql(u8, s, "default")) return .default;
        return null;
    }

    pub fn isManual(self: BrainSourceKind) bool {
        return self == .explicit;
    }
};

pub const RuntimeInfo = struct {
    brain_url_buf: [160]u8 = undefined,
    brain_url_len: usize = 0,
    brain_error_buf: [160]u8 = undefined,
    brain_error_len: usize = 0,
    brain_status_known: bool = false,
    brain_reachable: bool = false,
    brain_socket_open: bool = false,
    brain_source: BrainSourceKind = .default,

    device_name_buf: [96]u8 = undefined,
    device_name_len: usize = 0,
    device_model_buf: [64]u8 = undefined,
    device_model_len: usize = 0,
    device_id_buf: [64]u8 = undefined,
    device_id_len: usize = 0,
    max_res_buf: [32]u8 = undefined,
    max_res_len: usize = 0,
    codecs_buf: [96]u8 = undefined,
    codecs_len: usize = 0,
    app_version_buf: [32]u8 = undefined,
    app_version_len: usize = 0,
    max_bitrate_mbps: u16 = 65,
    resolved_audio_output: AudioOutputSetting = .optical_spdif,

    fn setBuf(buf: []u8, len_ptr: *usize, s: []const u8) void {
        const n = utf8FloorLen(s, buf.len);
        @memcpy(buf[0..n], s[0..n]);
        len_ptr.* = n;
    }

    pub fn setBrainUrl(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.brain_url_buf, &self.brain_url_len, s);
    }
    pub fn brainUrl(self: *const RuntimeInfo) []const u8 {
        return self.brain_url_buf[0..self.brain_url_len];
    }

    pub fn setBrainError(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.brain_error_buf, &self.brain_error_len, s);
    }
    pub fn brainError(self: *const RuntimeInfo) []const u8 {
        return self.brain_error_buf[0..self.brain_error_len];
    }

    pub fn setDeviceName(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.device_name_buf, &self.device_name_len, s);
    }
    pub fn deviceName(self: *const RuntimeInfo) []const u8 {
        return if (self.device_name_len > 0) self.device_name_buf[0..self.device_name_len] else "Velvet TV";
    }

    pub fn setDeviceModel(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.device_model_buf, &self.device_model_len, s);
    }
    pub fn deviceModel(self: *const RuntimeInfo) []const u8 {
        return if (self.device_model_len > 0) self.device_model_buf[0..self.device_model_len] else "Unknown TV";
    }

    pub fn setDeviceId(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.device_id_buf, &self.device_id_len, s);
    }
    pub fn deviceId(self: *const RuntimeInfo) []const u8 {
        return self.device_id_buf[0..self.device_id_len];
    }

    pub fn setMaxResolution(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.max_res_buf, &self.max_res_len, s);
    }
    pub fn maxResolution(self: *const RuntimeInfo) []const u8 {
        return if (self.max_res_len > 0) self.max_res_buf[0..self.max_res_len] else "4K";
    }

    pub fn setCodecs(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.codecs_buf, &self.codecs_len, s);
    }
    pub fn codecs(self: *const RuntimeInfo) []const u8 {
        return if (self.codecs_len > 0) self.codecs_buf[0..self.codecs_len] else "HEVC · HDR10";
    }

    pub fn setAppVersion(self: *RuntimeInfo, s: []const u8) void {
        setBuf(&self.app_version_buf, &self.app_version_len, s);
    }
    pub fn appVersion(self: *const RuntimeInfo) []const u8 {
        return if (self.app_version_len > 0) self.app_version_buf[0..self.app_version_len] else "0.1.0";
    }
};

/// Brain release status mirrored from `GET /api/v1/system/update` (`velvet_proto::UpdateStatus`).
///
/// Kept apart from `RuntimeInfo` (which each settings push replaces wholesale) so a later
/// settings sync never erases it. Fixed buffers, no allocation; every field is sanitized to a
/// version-safe charset so nothing odd ever reaches the atlas or the webOS snapshot.
pub const BrainUpdate = struct {
    pub const VERSION_CAP = 32;

    current_buf: [VERSION_CAP]u8 = undefined,
    current_len: usize = 0,
    latest_buf: [VERSION_CAP]u8 = undefined,
    latest_len: usize = 0,
    /// The Brain's own verdict (`update_available`). The engine never compares versions itself.
    update_available: bool = false,

    /// Copies `s` keeping only `[0-9A-Za-z.+-]`, dropping one leading `v`/`V`. Anything else
    /// (spaces, slashes, control bytes, non-ASCII) rejects the whole value as untrustworthy.
    fn setVersion(buf: []u8, len_ptr: *usize, s: []const u8) void {
        len_ptr.* = 0;
        const body = if (s.len > 0 and (s[0] == 'v' or s[0] == 'V')) s[1..] else s;
        if (body.len == 0 or body.len > buf.len) return;
        for (body) |c| {
            const ok = std.ascii.isAlphanumeric(c) or c == '.' or c == '-' or c == '+';
            if (!ok) return;
        }
        @memcpy(buf[0..body.len], body);
        len_ptr.* = body.len;
    }

    pub fn setCurrent(self: *BrainUpdate, s: []const u8) void {
        setVersion(&self.current_buf, &self.current_len, s);
    }
    pub fn setLatest(self: *BrainUpdate, s: []const u8) void {
        setVersion(&self.latest_buf, &self.latest_len, s);
    }

    /// The Brain's running version (no `v`), or empty when unknown.
    pub fn current(self: *const BrainUpdate) []const u8 {
        return self.current_buf[0..self.current_len];
    }

    /// The newer release to surface, or null. Quiet by construction: only when the Brain says an
    /// update exists, names a valid version, and that version differs from the running one.
    pub fn notice(self: *const BrainUpdate) ?[]const u8 {
        if (!self.update_available or self.latest_len == 0) return null;
        const latest = self.latest_buf[0..self.latest_len];
        if (std.mem.eql(u8, latest, self.current())) return null;
        return latest;
    }
};

pub const NextEpisodeInfo = struct {
    display_season: ?u16 = null,
    work_id: ?i64 = null,
    season: u16 = 1,
    episode: u16 = 1,
    title: []u8,
    overview: []u8,
    still_path: ?[]u8 = null,
    runtime_mins: ?u16 = null,
    pre_resolved: bool = false,
    /// Watched status carried directly from the shell's queue so switching
    /// Episode Tray seasons or crossing season boundaries never loses it.
    watched: ?bool = null,

    pub fn unit(self: *const NextEpisodeInfo) UnitRef {
        return .{ .season = self.season, .episode = self.episode, .work_id = self.work_id };
    }

    pub fn host(self: *const NextEpisodeInfo) EpisodeHost {
        return .{ .display_season = self.display_season, .work_id = self.work_id };
    }

    pub fn deinit(self: *NextEpisodeInfo, allocator: std.mem.Allocator) void {
        allocator.free(self.title);
        allocator.free(self.overview);
        if (self.still_path) |p| allocator.free(p);
        self.still_path = null;
    }
};

pub const MAX_SKIP_SEGMENTS: usize = 4;
pub const MAX_CHAPTER_TICKS: usize = 16;
/// Playback-info chapters kept per file (`nativeSetPlaybackInfoJson`).
pub const MAX_PLAYBACK_CHAPTERS: usize = 128;
/// Named chapter titles clamp at 48 characters (codepoints) including the trailing `…`.
pub const CHAPTER_TITLE_MAX_CHARS: usize = 48;

pub const PlaybackChapter = struct {
    start_secs: f32 = 0.0,
    /// Display-ready named title (trimmed, clamped to 48 chars), or empty when the source title
    /// is generic ("Chapter 01", a timecode, empty, or outside the Latin atlas) so the UI names
    /// it "Chapter 7 of 24" / "Chapter 7" instead.
    title: []u8 = &.{},
};

/// `nativeSetPlaybackInfoJson`: chapters for movies and episodes plus the playing candidate's Print.
pub const PlaybackInfoPayload = struct {
    chapters: []PlaybackChapter = &.{},
    print: ?[]u8 = null,
    print_verified: bool = false,

    pub fn deinit(self: *PlaybackInfoPayload, allocator: std.mem.Allocator) void {
        for (self.chapters) |c| {
            if (c.title.len > 0) allocator.free(c.title);
        }
        if (self.chapters.len > 0) allocator.free(self.chapters);
        self.chapters = &.{};
        if (self.print) |p| allocator.free(p);
        self.print = null;
        self.print_verified = false;
    }
};

/// Mirrors the baked glyph coverage in `render/text.zig` (ASCII, Latin-1 Supplement, Latin
/// Extended-A and a few punctuation extras) so core logic can decide what the atlas can draw.
/// Parity with the renderer is asserted in `text_tests.zig`.
pub fn atlasHasCodepoint(cp: u21) bool {
    if (cp >= 32 and cp <= 126) return true;
    if (cp >= 0xA0 and cp <= 0x17F) return true;
    return switch (cp) {
        0x2013, 0x2014, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2026, 0x20AC, 0x2122 => true,
        else => false,
    };
}

/// True when `s` is valid UTF-8 whose every codepoint is in the baked atlas.
pub fn isAtlasSafe(s: []const u8) bool {
    const view = std.unicode.Utf8View.init(s) catch return false;
    var it = view.iterator();
    while (it.nextCodepoint()) |cp| {
        if (!atlasHasCodepoint(cp)) return false;
    }
    return true;
}

/// Chapter titles that carry no information: empty, "Chapter 01" / "Chapter 1" / "Chapter",
/// pure timecodes or numbers ("00:12:30.000", "7"), or any glyph the Latin atlas cannot draw.
pub fn isGenericChapterTitle(raw: []const u8) bool {
    const s = std.mem.trim(u8, raw, " \t\r\n");
    if (s.len == 0) return true;
    if (!isAtlasSafe(s)) return true;
    var numeric_only = true;
    for (s) |c| {
        if (!(std.ascii.isDigit(c) or c == ':' or c == '.' or c == ',' or c == ';' or c == ' ' or c == '-' or c == '_')) {
            numeric_only = false;
            break;
        }
    }
    if (numeric_only) return true;
    const prefix = "chapter";
    if (s.len >= prefix.len and std.ascii.eqlIgnoreCase(s[0..prefix.len], prefix)) {
        const rest = std.mem.trim(u8, s[prefix.len..], " .#:-_");
        for (rest) |c| {
            if (!std.ascii.isDigit(c)) return false;
        }
        return true;
    }
    return false;
}

/// Display title for a chapter: empty for generic titles, else trimmed and clamped to
/// `CHAPTER_TITLE_MAX_CHARS` codepoints (47 + `…`). Caller owns the returned slice (may be empty).
pub fn chapterDisplayTitle(allocator: std.mem.Allocator, raw: []const u8) ![]u8 {
    if (isGenericChapterTitle(raw)) return &.{};
    const s = std.mem.trim(u8, raw, " \t\r\n");
    const count = std.unicode.utf8CountCodepoints(s) catch return &.{};
    if (count <= CHAPTER_TITLE_MAX_CHARS) return allocator.dupe(u8, s);
    var end: usize = 0;
    var n: usize = 0;
    while (end < s.len and n < CHAPTER_TITLE_MAX_CHARS - 1) : (n += 1) {
        end += std.unicode.utf8ByteSequenceLength(s[end]) catch 1;
    }
    // ASCII-only trim set so a multi-byte codepoint can never be split.
    const head = std.mem.trimEnd(u8, s[0..@min(end, s.len)], " ,:;-");
    const out = try allocator.alloc(u8, head.len + "…".len);
    @memcpy(out[0..head.len], head);
    @memcpy(out[head.len..], "…");
    return out;
}

pub const SegmentKind = enum(u8) {
    recap = 0,
    intro = 1,
    credits = 2,
    preview = 3,

    pub fn bit(self: SegmentKind) u8 {
        return @as(u8, 1) << @as(u3, @intCast(@backingInt(self)));
    }

    pub fn wire(self: SegmentKind) []const u8 {
        return switch (self) {
            .recap => "recap",
            .intro => "intro",
            .credits => "credits",
            .preview => "preview",
        };
    }

    pub fn fromWire(s: []const u8) ?SegmentKind {
        if (std.mem.eql(u8, s, "recap")) return .recap;
        if (std.mem.eql(u8, s, "intro") or std.mem.eql(u8, s, "opening")) return .intro;
        if (std.mem.eql(u8, s, "credits") or std.mem.eql(u8, s, "ending") or std.mem.eql(u8, s, "outro")) return .credits;
        if (std.mem.eql(u8, s, "preview")) return .preview;
        return null;
    }

    pub fn skipLabel(self: SegmentKind) []const u8 {
        return self.skipLabelFor(false);
    }

    pub fn skipLabelFor(self: SegmentKind, is_anime: bool) []const u8 {
        return switch (self) {
            .recap => "Skip Recap",
            .intro => if (is_anime) "Skip Opening" else "Skip Intro",
            .credits => "Skip Credits",
            .preview => "Skip Preview",
        };
    }

    pub fn watchLabel(self: SegmentKind) []const u8 {
        return self.watchLabelFor(false);
    }

    pub fn watchLabelFor(self: SegmentKind, is_anime: bool) []const u8 {
        return switch (self) {
            .recap => "Watch Recap",
            .intro => if (is_anime) "Watch Opening" else "Watch Intro",
            .credits => "Watch Credits",
            .preview => "Watch Preview",
        };
    }
};

pub const SkipSegment = struct {
    kind: SegmentKind = .intro,
    start_secs: f32 = 0.0,
    end_secs: f32 = 0.0,
    exact: bool = false,
};

pub const SkipSegmentsMode = enum(u8) {
    ask = 0,
    auto_intros = 1,
    auto_all = 2,
    off = 3,

    pub fn wire(self: SkipSegmentsMode) []const u8 {
        return switch (self) {
            .ask => "ask",
            .auto_intros => "auto_intros",
            .auto_all => "auto_all",
            .off => "off",
        };
    }

    pub fn label(self: SkipSegmentsMode) []const u8 {
        return switch (self) {
            .ask => "Ask",
            .auto_intros => "Auto-skip intros",
            .auto_all => "Auto-skip all",
            .off => "Off",
        };
    }

    pub fn shortCaption(self: SkipSegmentsMode) []const u8 {
        return switch (self) {
            .ask => "Offer to skip intros and recaps",
            .auto_intros => "Skip intros; offer on recaps",
            .auto_all => "Skip intros and recaps",
            .off => "Never offer to skip",
        };
    }

    pub fn fromWire(s: []const u8) ?SkipSegmentsMode {
        if (std.mem.eql(u8, s, "ask")) return .ask;
        if (std.mem.eql(u8, s, "auto_intros")) return .auto_intros;
        if (std.mem.eql(u8, s, "auto_all")) return .auto_all;
        if (std.mem.eql(u8, s, "off")) return .off;
        return null;
    }

    pub fn next(self: SkipSegmentsMode) SkipSegmentsMode {
        return switch (self) {
            .ask => .auto_intros,
            .auto_intros => .auto_all,
            .auto_all => .off,
            .off => .ask,
        };
    }

    pub fn allowsAutoSkip(self: SkipSegmentsMode, kind: SegmentKind) bool {
        return switch (self) {
            .auto_intros => kind == .intro,
            .auto_all => kind == .intro or kind == .recap,
            .ask, .off => false,
        };
    }
};

pub const PlaybackQueuePayload = struct {
    active: bool = false,
    series_id: []u8,
    show_title: []u8,
    is_anime: bool = false,
    /// Wrestling (Stage 4B): never an Up Next card or post-episode countdown over a finish.
    is_wrestling: bool = false,
    current_season: u16 = 1,
    container_season: ?u16 = null,
    current_episode: u16 = 1,
    current_work_id: ?i64 = null,
    episode_title: []u8,
    credits_window_secs: f32 = 0.0,
    credits_exact: bool = false,
    suppress_up_next: bool = false,
    buffering: bool = false,
    ended: bool = false,
    segments: [MAX_SKIP_SEGMENTS]SkipSegment = @splat(SkipSegment{}),
    segment_count: u8 = 0,
    ticks: [MAX_CHAPTER_TICKS]f32 = @splat(0.0),
    tick_count: u8 = 0,
    segments_settled: bool = false,
    seekable: bool = true,
    suppress_auto_skip: bool = false,
    playback_id_buf: [64]u8 = @splat(0),
    playback_id_len: usize = 0,
    current_still_path: ?[]u8 = null,
    backdrop_path: ?[]u8 = null,
    seasons: []SeasonSummary = &.{},
    loaded_season: u16 = 1,
    episodes: []EpisodeItem = &.{},
    next_episode: ?NextEpisodeInfo = null,

    pub fn currentUnit(self: *const PlaybackQueuePayload) UnitRef {
        return .{ .season = self.current_season, .episode = self.current_episode, .work_id = self.current_work_id };
    }

    pub fn playbackId(self: *const PlaybackQueuePayload) []const u8 {
        return self.playback_id_buf[0..self.playback_id_len];
    }

    pub fn activeSegments(self: *const PlaybackQueuePayload) []const SkipSegment {
        return self.segments[0..@min(self.segment_count, MAX_SKIP_SEGMENTS)];
    }

    pub fn activeTicks(self: *const PlaybackQueuePayload) []const f32 {
        return self.ticks[0..@min(self.tick_count, MAX_CHAPTER_TICKS)];
    }

    pub fn deinit(self: *PlaybackQueuePayload, allocator: std.mem.Allocator) void {
        allocator.free(self.series_id);
        allocator.free(self.show_title);
        allocator.free(self.episode_title);
        if (self.current_still_path) |p| allocator.free(p);
        self.current_still_path = null;
        if (self.backdrop_path) |p| allocator.free(p);
        self.backdrop_path = null;
        for (self.seasons) |*s| s.deinit(allocator);
        if (self.seasons.len > 0) allocator.free(self.seasons);
        self.seasons = &.{};
        freeEpisodes(allocator, self.episodes);
        self.episodes = &.{};
        if (self.next_episode) |*n| n.deinit(allocator);
        self.next_episode = null;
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
    audio_label_buf: [96]u8 = undefined,
    audio_label_len: usize = 0,
    subtitle_label_buf: [96]u8 = undefined,
    subtitle_label_len: usize = 0,
    tracks_hydrated: bool = false,
    text_disabled: bool = false,
    active_is_bitmap: bool = false,
    unsupported_sub_count: u16 = 0,
    has_preferred_sub: bool = false,
    preferred_lang_buf: [48]u8 = undefined,
    preferred_lang_len: usize = 0,
    external_status: ExternalSubStatus = .idle,
    external_msg_buf: [128]u8 = undefined,
    external_msg_len: usize = 0,
    subtitle_tracks: []SubtitleTrackInfo = &.{},
    audio_tracks: []AudioTrackInfo = &.{},
    sync_timing_available: bool = false,
    sync_timing_original: bool = false,
    // Progressive tap-to-skip (Kodi-style additive skip steps)
    skip_active: bool = false,
    skip_anchor_secs: f32 = 0.0,
    skip_step_idx: i32 = 0,
    skip_commit_timer: f32 = 0.0,
    skip_linger_secs: f32 = 0.0,
    skip_last_delta_secs: i32 = 0,
    /// Chapter Snap: the chapter start a long tap jump is magnetized to (recomputed from the
    /// rung delta on every tap, never compounded), and that chapter's index.
    skip_snap_secs: ?f32 = null,
    skip_snap_chapter: ?u16 = null,
    /// Hold-scrub tactile detent: after landing exactly on a chapter start, same-direction
    /// repeats are ignored for this long (opposite direction or a fresh press clears it).
    scrub_detent_secs: f32 = 0.0,
    scrub_detent_dir: i8 = 0,
    scrub_detent_chapter: ?u16 = null,
    seek_settle_secs: f32 = 0.0,
    seek_settle_target_secs: f32 = 0.0,
    /// Displayed video aspect (width / height, pixel aspect applied); 0 until the shell reports it.
    video_aspect: f32 = 0.0,
    video_fit: VideoFit = .fit,

    pub fn title(self: *const PlaybackState) []const u8 {
        return self.title_buf[0..self.title_len];
    }

    pub fn badge(self: *const PlaybackState) []const u8 {
        return self.badge_buf[0..self.badge_len];
    }

    pub fn audioLabel(self: *const PlaybackState) []const u8 {
        if (self.audio_label_len > 0) return self.audio_label_buf[0..self.audio_label_len];
        return "…";
    }

    pub fn subtitleLabel(self: *const PlaybackState) []const u8 {
        if (self.subtitle_label_len > 0) return self.subtitle_label_buf[0..self.subtitle_label_len];
        return "…";
    }

    pub fn preferredLangLabel(self: *const PlaybackState) []const u8 {
        if (self.preferred_lang_len > 0) return self.preferred_lang_buf[0..self.preferred_lang_len];
        return "English";
    }

    pub fn externalMessage(self: *const PlaybackState) []const u8 {
        return self.external_msg_buf[0..self.external_msg_len];
    }

    pub fn setAudioLabel(self: *PlaybackState, s: []const u8) void {
        const n = utf8FloorLen(s, self.audio_label_buf.len);
        @memcpy(self.audio_label_buf[0..n], s[0..n]);
        self.audio_label_len = n;
    }

    pub fn setSubtitleLabel(self: *PlaybackState, s: []const u8) void {
        const n = utf8FloorLen(s, self.subtitle_label_buf.len);
        @memcpy(self.subtitle_label_buf[0..n], s[0..n]);
        self.subtitle_label_len = n;
    }

    pub fn setPreferredLangLabel(self: *PlaybackState, s: []const u8) void {
        const n = utf8FloorLen(s, self.preferred_lang_buf.len);
        @memcpy(self.preferred_lang_buf[0..n], s[0..n]);
        self.preferred_lang_len = n;
    }

    pub fn setExternalMessage(self: *PlaybackState, s: []const u8) void {
        const n = utf8FloorLen(s, self.external_msg_buf.len);
        @memcpy(self.external_msg_buf[0..n], s[0..n]);
        self.external_msg_len = n;
    }

    pub fn clearTracks(self: *PlaybackState, allocator: std.mem.Allocator) void {
        for (self.subtitle_tracks) |*t| t.deinit(allocator);
        if (self.subtitle_tracks.len > 0) allocator.free(self.subtitle_tracks);
        self.subtitle_tracks = &.{};
        for (self.audio_tracks) |*t| t.deinit(allocator);
        if (self.audio_tracks.len > 0) allocator.free(self.audio_tracks);
        self.audio_tracks = &.{};
        self.audio_label_len = 0;
        self.subtitle_label_len = 0;
        self.tracks_hydrated = false;
        self.text_disabled = false;
        self.active_is_bitmap = false;
        self.unsupported_sub_count = 0;
        self.has_preferred_sub = false;
        self.preferred_lang_len = 0;
        self.external_status = .idle;
        self.external_msg_len = 0;
        self.sync_timing_available = false;
        self.sync_timing_original = false;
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

    pub fn clampPos(self: *const PlaybackState, secs: f32) f32 {
        const non_neg = @max(0.0, secs);
        return if (self.dur_secs > 0.0) @min(self.dur_secs, non_neg) else non_neg;
    }

    pub fn pendingDeltaSecs(self: *const PlaybackState, seek_step: SeekStep) i32 {
        if (!self.skip_active) return 0;
        return seek_step.tapDeltaSecs(self.skip_step_idx);
    }

    pub fn displayPosSecs(self: *const PlaybackState, seek_step: SeekStep) f32 {
        if (self.skip_active) {
            if (self.skip_snap_secs) |snap| return self.clampPos(snap);
            const delta: f32 = @floatFromInt(seek_step.tapDeltaSecs(self.skip_step_idx));
            return self.clampPos(self.skip_anchor_secs + delta);
        }
        if (self.seek_settle_secs > 0.0) {
            return self.clampPos(self.seek_settle_target_secs);
        }
        return self.pos_secs;
    }

    pub fn displayProgressFraction(self: *const PlaybackState, seek_step: SeekStep) f32 {
        if (self.dur_secs <= 0.001) return 0.0;
        return std.math.clamp(self.displayPosSecs(seek_step) / self.dur_secs, 0.0, 1.0);
    }

    pub fn displayRemainingMins(self: *const PlaybackState, seek_step: SeekStep) u16 {
        const pos = self.displayPosSecs(seek_step);
        if (self.dur_secs <= pos) return 0;
        const rem_secs = self.dur_secs - pos;
        return floatToIntClamped(u16, @ceil(rem_secs / 60.0)) orelse 0;
    }

    pub fn clearSkip(self: *PlaybackState) void {
        self.skip_active = false;
        self.skip_anchor_secs = 0.0;
        self.skip_step_idx = 0;
        self.skip_commit_timer = 0.0;
        self.skip_linger_secs = 0.0;
        self.skip_last_delta_secs = 0;
        self.clearSnap();
        self.seek_settle_secs = 0.0;
        self.seek_settle_target_secs = 0.0;
    }

    pub fn clearSnap(self: *PlaybackState) void {
        self.skip_snap_secs = null;
        self.skip_snap_chapter = null;
        self.scrub_detent_secs = 0.0;
        self.scrub_detent_dir = 0;
        self.scrub_detent_chapter = null;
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

/// Non-negative finite seconds (f64): non-finite or negative -> 0.0.
pub fn sanitizePosSecs(v: f64) f64 {
    return if (std.math.isFinite(v) and v >= 0.0) v else 0.0;
}

/// Positive finite duration (f64): non-finite or <= 0 -> null.
pub fn sanitizeDurSecs(v: f64) ?f64 {
    return if (std.math.isFinite(v) and v > 0.0) v else null;
}

/// Finite percentage clamped to [0, 100]: non-finite -> 0.0.
pub fn sanitizePercent(v: f32) f32 {
    return if (std.math.isFinite(v)) std.math.clamp(v, 0.0, 100.0) else 0.0;
}

pub const Service = struct {
    name: []const u8 = "Provider",
    reason: []const u8 = "couldn’t check every source.",
    state: []const u8 = "No recent activity",
    debrid: bool = false,
    days: ?u32 = null,
    quota: ?u8 = null,
    stale: bool = false,
    warning: bool = false,
    expired: bool = false,
    pub fn detail(self: Service, buf: []u8) []const u8 {
        if (self.warning or self.stale) return self.state;
        if (self.days) |days| {
            if (self.quota) |pct| return std.fmt.bufPrint(buf, "{d}d left · {d}% used", .{ days, pct }) catch self.state;
            return std.fmt.bufPrint(buf, "{d} days left", .{days}) catch self.state;
        }
        if (self.quota) |pct| return std.fmt.bufPrint(buf, "{d}% used", .{pct}) catch self.state;
        return self.state;
    }
};

pub const ServiceStatus = struct {
    summary: []const u8 = "Unavailable",
    rows: [32]Service = @splat(.{}),
    count: usize = 0,
    page: usize = 0,
    pip: bool = false,
    critical: bool = false,
    pub fn visible(self: *const ServiceStatus) []const Service {
        return self.rows[self.page..@min(self.page + 6, self.count)];
    }
    pub fn advance(self: *ServiceStatus) void {
        self.page = if (self.page + 6 < self.count) self.page + 6 else 0;
    }
    pub fn footer(self: *const ServiceStatus) []const u8 {
        return if (self.count > 6) "Press OK for more services." else "Based on recent activity on your Velvet Brain.";
    }
};
