const std = @import("std");
const types = @import("types.zig");
const dye = @import("dye.zig");
const motion = @import("motion.zig");
const clock = @import("clock.zig");
const json_parse = @import("json_parse.zig");
const personal = @import("household.zig");
const library_filter = @import("library_filter.zig");
const clips = @import("clips.zig");

/// Room for the longest feed key: `library:custom:<id>:recent`.
pub const FEED_KEY_BYTES: usize = 192;
comptime {
    std.debug.assert("library:".len + library_filter.Scope.WIRE_BYTES + ":recent".len <= FEED_KEY_BYTES);
}

pub const MAX_CARD_ANIM: usize = 64;
pub const MAX_EPISODE_ANIM: usize = 64;
pub const FOCUS_SCALE_TARGET: f32 = 1.06;
pub const FOCUS_SCALE_LANDSCAPE: f32 = 1.035;
/// Unfocused posters breathe at 80% (screening-gallery wall; the ring + bloom carry focus).
pub const UNFOCUSED_DIM: f32 = 0.80;
/// Feed / series / season / trailer requests that never answer are released after this long.
pub const REQUEST_TIMEOUT_SECS: f32 = 12.0;
pub const OUT_OF_GRID_DIM: f32 = 0.86;
pub const TRAILER_DWELL_THRESHOLD_SECS: f32 = 1.8;
/// Speculative focus-dwell warm-up threshold on Browse cards (fast enough to beat OK, slow enough to ignore fast flings).
pub const FOCUS_DWELL_THRESHOLD_SECS: f32 = 0.45;
pub const OSD_AUTO_HIDE_SECS: f32 = 4.0;
pub const SKIP_COMMIT_DELAY_SECS: f32 = 0.75;
pub const SKIP_LINGER_SECS: f32 = 0.65;
pub const SEEK_SETTLE_SECS: f32 = 1.0;
pub const RESUME_PENDING_TIMEOUT_SECS: f32 = 1.0;
pub const STOP_PENDING_TIMEOUT_SECS: f32 = 1.5;
/// House Lights (Fable §1): paused with no input for this long dims the room.
pub const HOUSE_LIGHTS_ARM_SECS: f32 = 25.0;
/// MediaPrev restarts the current chapter when more than this far into it, else steps back one.
pub const CHAPTER_PREV_RESTART_SECS: f32 = 3.0;
/// A position this close before a chapter start already counts as inside it (seek landing slop).
pub const CHAPTER_POS_TOLERANCE_SECS: f32 = 0.5;
/// Chapter Snap gate: dense auto-chapters (more than 64, or under 90 s on average) never snap.
pub const CHAPTER_SNAP_MAX_CHAPTERS: usize = 64;
pub const CHAPTER_SNAP_MIN_AVG_SECS: f32 = 90.0;
/// Tap rungs below this magnitude (the first two short steps) never snap.
pub const CHAPTER_SNAP_FIRST_STEP: u32 = 3;
/// Snap window: a quarter of the jump, clamped to 8..20 s.
pub const CHAPTER_SNAP_WINDOW_FRAC: f32 = 0.25;
pub const CHAPTER_SNAP_WINDOW_MIN_SECS: f32 = 8.0;
pub const CHAPTER_SNAP_WINDOW_MAX_SECS: f32 = 20.0;
/// Chapters past this fraction of the runtime (end credits tail) are never snap targets.
pub const CHAPTER_SNAP_MAX_FRAC: f32 = 0.98;
/// Hold-scrub tactile detent at a chapter start.
pub const SCRUB_DETENT_SECS: f32 = 0.35;
/// The Print appears in the Source Picker after this long on one row.
pub const PRINT_DWELL_SECS: f32 = 0.7;

// ---------------------------------------------------------------------------------
// Layout constants shared by core (scroll targets) and ui (geometry) — 1920x1080 space.
// ---------------------------------------------------------------------------------
pub const POSTER_W: f32 = 256.0;
pub const POSTER_H: f32 = 384.0;
pub const POSTER_ROW_PITCH: f32 = 424.0; // 384 + 40 gap
pub const LANDSCAPE_W: f32 = 552.0;
pub const LANDSCAPE_H: f32 = 310.0;
pub const LANDSCAPE_ROW_PITCH: f32 = 354.0; // 310 + 44 gap
// Search: five balanced columns filling 628..1832 (216 * 5 + 31 * 4 = 1204).
pub const SEARCH_POSTER_W: f32 = 216.0;
pub const SEARCH_POSTER_H: f32 = 324.0;
pub const SEARCH_GAP_X: f32 = 31.0;
pub const SEARCH_ROW_PITCH: f32 = 364.0;
pub const EPISODE_ROW_COMPACT: f32 = 124.0;
pub const EPISODE_ROW_EXPANDED: f32 = 236.0;
pub const EPISODE_ROW_GAP: f32 = 22.0;
pub const SEASON_ROW_H: f32 = 84.0;
/// Extras below the episodes: a caption, then one row each.
pub const EXTRAS_HEAD_H: f32 = 64.0;
pub const EXTRA_ROW_H: f32 = 104.0;
pub const EXTRA_ROW_GAP: f32 = 14.0;
/// Extras on the Detail sheet are one line of slots.
pub const DETAIL_EXTRAS_VISIBLE: usize = 3;
/// Rows of an open folder card. The gap is wider than the clip's room for a focused row's glow,
/// so a row that scrolled off leaves nothing behind.
pub const CLIP_ROW_H: f32 = 116.0;
pub const CLIP_ROW_GAP: f32 = 30.0;
pub const CLIP_LIST_H: f32 = 740.0;
/// The shorter of the two renderers' episode lists.
const SERIES_LIST_H: f32 = 800.0;
pub const SOURCE_ROW_PITCH: f32 = 98.0; // 86px row + 12px gap

/// Right-hand 16:9 cinema trailer stage on the Detail sheet (x, y, w, h in 1920x1080 virtual coords).
pub const TRAILER_STAGE_RECT = [4]f32{ 750.0, 150.0, 1080.0, 608.0 };

/// On-screen keyboard: 6x6 grid + SPACE / DEL / CLEAR action row.
pub const KEYBOARD_KEYS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
pub const KEYBOARD_COLS: usize = 6;
pub const KEYBOARD_GRID_KEYS: usize = 36;
pub const KEYBOARD_ACTIONS = [_][]const u8{ "SPACE", "DEL", "CLEAR" };
pub const SEARCH_COLS: usize = 5;

pub const SETTINGS_ROW_H: f32 = 62.0;
pub const SETTINGS_SUBROW_H: f32 = 52.0;
pub const SETTINGS_ROW_GAP: f32 = 4.0;
pub const SETTINGS_LIST_HEIGHT: f32 = 808.0;
/// Fully expanded `.subtitles` is 10 rows (every tucked child visible); 12 leaves headroom.
pub const SETTINGS_MAX_ROWS: usize = 12;
pub const RAIL_STYLE_MAX_ROWS: usize = 7;

pub const RAIL_W: f32 = 600.0;
pub const RAIL_LIST_HEIGHT: f32 = 776.0;
pub const RAIL_ROW_H: f32 = 74.0;
pub const RAIL_ROW_GAP: f32 = 8.0;
pub const RAIL_ROW_PITCH: f32 = RAIL_ROW_H + RAIL_ROW_GAP;
pub const RAIL_MAX_ROWS: usize = 128;
/// Chapters rail variant has no tab bar, so its list viewport runs taller than the track rail's.
/// The scroll window keeps a focused row's bottom 36 px inside it, so the drawn clip
/// (`HEIGHT - 36` = 812 px) is exactly ten 82 px rows and never leaves a sliver above the footer.
pub const CHAPTER_RAIL_LIST_TOP: f32 = 136.0;
pub const CHAPTER_RAIL_LIST_HEIGHT: f32 = 848.0;

pub const RailSubRow = union(enum) {
    off,
    track: usize,
    toggle_other,
    fetch_external,
    switch_source,
    /// Escape row beneath the active brain-timed track ("Original timing" / "Time to this file").
    sync_timing,
};

pub const SubtitleStyleStatus = enum {
    /// Track inventory has not been hydrated by the player yet.
    loading,
    /// A selectable text subtitle track is active — style changes preview live.
    live_text,
    /// Active subtitle track is an image/bitmap track (e.g. PGS / VobSub / DVB) — only position and HDR dimming apply.
    bitmap_limited,
    /// Selectable tracks exist, but subtitles are currently Off (or none selected).
    subtitles_off,
    /// Zero selectable tracks (e.g. burned-in/hardcoded subtitles or unsupported embedded formats).
    no_tracks,
};

pub const RailStyleRow = enum {
    style,
    opacity,
    color,
    size,
    position,
    stream_styling,
    speaker_sfx,

    pub fn isTucked(self: RailStyleRow) bool {
        return self == .opacity or self == .speaker_sfx;
    }

    pub fn label(self: RailStyleRow) []const u8 {
        return switch (self) {
            .style => "Style",
            .opacity => "Plate opacity",
            .color => "Text color",
            .size => "Size",
            .position => "Position",
            .stream_styling => "Stream styling",
            .speaker_sfx => "Speaker & SFX",
        };
    }
};

pub const PlaybackRailState = struct {
    open: bool = false,
    slide: motion.Tween = motion.Tween.init(0.24, 0.18),
    tab: types.PlaybackRailTab = .subtitles,
    selected_idx: usize = 0,
    scroll_y: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.20),
    other_langs_expanded: bool = false,
    /// Chapters list variant (header "Chapters", no tabs). Stays set through the slide-out so the
    /// closing panel keeps drawing chapters; the track rail clears it on open.
    chapters: bool = false,
};

pub const PairingAction = enum(usize) {
    refresh = 0,
    close = 1,

    pub const count: usize = 2;
};

pub const PairingModalState = struct {
    open: bool = false,
    loading: bool = false,
    loading_secs: f32 = 0.0,
    load_failed: bool = false,
    action_idx: usize = 0,
    overlay_alpha: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),
    return_zone: types.FocusZone = .content_grid,
    info: ?types.PairingInfo = null,

    pub fn deinit(self: *PairingModalState, allocator: std.mem.Allocator) void {
        if (self.info) |*i| i.deinit(allocator);
        self.info = null;
    }
};

pub const CategoryRef = struct {
    id: []const u8,
    label: []const u8,
};

const BuiltinCategory = struct { id: []const u8, label: []const u8, group: []const u8, section: []const u8 };

/// Sensible defaults mirroring `velvet-brain::series::discovery_catalog()` until `nativeSetDiscoveryJson` arrives
/// (kept in sync by `scripts/check-contracts.py`). The Studios / Networks rows are inert until a Brain
/// confirms TMDb can serve them: tabs only promote from *discovered* groups (`activeTabPromotion`).
const BUILTIN_CATEGORIES = [_]BuiltinCategory{
    // Tonight's Screening Plan time lenses lead the Lists strip (Wave 3A). The
    // "Ends Before" label is re-rendered from the Lights out setting.
    .{ .id = "tonight:ends_before:movies", .label = "Ends Before 11 PM", .group = "list", .section = "movies" },
    .{ .id = "tonight:under95:movies", .label = "Under 95 Minutes", .group = "list", .section = "movies" },
    .{ .id = "trending_movies", .label = "Trending Now", .group = "list", .section = "movies" },
    .{ .id = "popular_movies", .label = "Popular Movies", .group = "list", .section = "movies" },
    .{ .id = "boxoffice_movies", .label = "Box Office Top 10", .group = "list", .section = "movies" },
    .{ .id = "blockbusters", .label = "All-Time Blockbusters", .group = "list", .section = "movies" },
    .{ .id = "top_rated_movies", .label = "Top Rated Classics", .group = "list", .section = "movies" },
    .{ .id = "now_playing_movies", .label = "In Theaters Now", .group = "list", .section = "movies" },
    .{ .id = "hidden_gems", .label = "Hidden Gems", .group = "list", .section = "movies" },
    .{ .id = "genre:movie:53", .label = "Thriller", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:27", .label = "Horror", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:878", .label = "Sci-Fi", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:28", .label = "Action", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:35", .label = "Comedy", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:18", .label = "Drama", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:9648", .label = "Mystery", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:80", .label = "Crime", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:14", .label = "Fantasy", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:16", .label = "Animation", .group = "genre", .section = "movies" },
    .{ .id = "genre:movie:99", .label = "Documentary", .group = "genre", .section = "movies" },
    .{ .id = "studio:movie:41077", .label = "A24", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:127929|43", .label = "Searchlight", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:10146", .label = "Focus Features", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:90733", .label = "NEON", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:3172", .label = "Blumhouse", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:3", .label = "Pixar", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:10342", .label = "Studio Ghibli", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:11537", .label = "Laika", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:521", .label = "DreamWorks", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:2|6125", .label = "Disney", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:174", .label = "Warner Bros.", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:33", .label = "Universal", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:4", .label = "Paramount", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:5|34", .label = "Sony Pictures", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:420", .label = "Marvel Studios", .group = "studio", .section = "movies" },
    .{ .id = "studio:movie:1", .label = "Lucasfilm", .group = "studio", .section = "movies" },
    .{ .id = "tonight:miniseries:tv", .label = "One-Weekend Miniseries", .group = "list", .section = "tv" },
    .{ .id = "trending_tv", .label = "Trending Shows", .group = "list", .section = "tv" },
    .{ .id = "popular_tv", .label = "Popular Shows", .group = "list", .section = "tv" },
    .{ .id = "top_rated_tv", .label = "Top Rated Shows", .group = "list", .section = "tv" },
    .{ .id = "on_the_air_tv", .label = "On The Air", .group = "list", .section = "tv" },
    .{ .id = "anticipated_tv", .label = "Most Anticipated", .group = "list", .section = "tv" },
    .{ .id = "genre:tv:10765", .label = "Sci-Fi & Fantasy", .group = "genre", .section = "tv" },
    .{ .id = "genre:tv:10759", .label = "Action & Adventure", .group = "genre", .section = "tv" },
    .{ .id = "genre:tv:9648", .label = "Mystery", .group = "genre", .section = "tv" },
    .{ .id = "genre:tv:80", .label = "Crime", .group = "genre", .section = "tv" },
    .{ .id = "genre:tv:18", .label = "Drama", .group = "genre", .section = "tv" },
    .{ .id = "genre:tv:35", .label = "Comedy", .group = "genre", .section = "tv" },
    .{ .id = "genre:tv:99", .label = "Documentary", .group = "genre", .section = "tv" },
    .{ .id = "network:tv:49|3186", .label = "HBO", .group = "network", .section = "tv" },
    .{ .id = "network:tv:2552", .label = "Apple TV", .group = "network", .section = "tv" },
    .{ .id = "network:tv:88|1035", .label = "FX", .group = "network", .section = "tv" },
    .{ .id = "network:tv:174|4661", .label = "AMC", .group = "network", .section = "tv" },
    .{ .id = "network:tv:4|332|3|100", .label = "BBC", .group = "network", .section = "tv" },
    .{ .id = "network:tv:213", .label = "Netflix", .group = "network", .section = "tv" },
    .{ .id = "network:tv:453", .label = "Hulu", .group = "network", .section = "tv" },
    .{ .id = "network:tv:1024", .label = "Prime Video", .group = "network", .section = "tv" },
    .{ .id = "network:tv:2739", .label = "Disney+", .group = "network", .section = "tv" },
    .{ .id = "network:tv:67", .label = "Showtime", .group = "network", .section = "tv" },
    .{ .id = "network:tv:318", .label = "Starz", .group = "network", .section = "tv" },
    .{ .id = "network:tv:4330", .label = "Paramount+", .group = "network", .section = "tv" },
    .{ .id = "network:tv:80", .label = "Adult Swim", .group = "network", .section = "tv" },
    .{ .id = "trending_anime", .label = "Trending Anime", .group = "list", .section = "anime" },
    .{ .id = "popular_anime", .label = "All-Time Popular", .group = "list", .section = "anime" },
    .{ .id = "genre:anime:10759", .label = "Shonen & Action", .group = "genre", .section = "anime" },
    .{ .id = "genre:anime:10765", .label = "Sci-Fi & Fantasy", .group = "genre", .section = "anime" },
    .{ .id = "genre:anime:9648", .label = "Mystery & Thriller", .group = "genre", .section = "anime" },
    .{ .id = "genre:anime:35", .label = "Comedy & Slice of Life", .group = "genre", .section = "anime" },
    .{ .id = "genre:anime:18", .label = "Drama", .group = "genre", .section = "anime" },
};

pub const SourcePickerState = struct {
    open: bool = false,
    loading: bool = false,
    load_failed: bool = false,
    selected_idx: usize = 0,
    scroll_y: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.20),
    overlay_alpha: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),
    media_id_buf: [96]u8 = undefined,
    media_id_len: usize = 0,
    title_buf: [160]u8 = undefined,
    title_len: usize = 0,
    return_zone: types.FocusZone = .content_grid,
    response: ?types.StreamResolveResponse = null,
    /// Legacy fallback for shells that omit `request_id`/`unsolicited`: drop the next late reply while closed.
    dismissed_pending: bool = false,
    /// Monotonic id attached to every outbound `fetch_streams` command (never 0 once issued).
    request_seq: u32 = 0,
    /// The currently awaited `fetch_streams` request id, or 0 when no fetch is awaited.
    pending_request_id: u32 = 0,
    /// Shell-assigned resolve id for the currently displayed list; echoed back in `play_stream`.
    resolve_id: ?u64 = null,
    // Target of the pending/visible picker (used to play the chosen stream and for OSD context)
    season: ?u16 = null,
    episode: ?u16 = null,
    host: types.EpisodeHost = .{},
    progress: ?types.WatchProgress = null,
    newly_ready_episode: bool = false,
    is_playback_switch: bool = false,
    skip_resume_prompt: bool = false,
    /// Inline two-stop cue toggle inside Source Picker (Left = From Beginning, Right = Resume).
    start_fresh: bool = false,
    cue_lamp: motion.Spring = motion.Spring.init(0.0),
    subtitle_buf: [256]u8 = undefined,
    subtitle_len: usize = 0,
    /// The Print dwell slot: seconds on the focused row, the fade, and which row it is showing.
    print_dwell_secs: f32 = 0.0,
    print_fade: motion.Fade = .{},
    print_idx: usize = 0,

    /// Focus moved (or the list changed): the slot empties now and waits for a fresh dwell.
    pub fn resetPrintDwell(self: *SourcePickerState, reduced_motion: bool) void {
        self.print_dwell_secs = 0.0;
        if (reduced_motion) self.print_fade.snap(false) else self.print_fade.set(false);
    }

    pub fn canForgetPrint(self: *const SourcePickerState) bool {
        const resp = self.response orelse return false;
        return resp.can_forget_print and self.resolve_id != null and !self.loading;
    }

    pub fn hasSeasonLine(self: *const SourcePickerState) bool {
        const resp = self.response orelse return false;
        for (resp.candidates) |cand| if (cand.season_line != null) return true;
        return false;
    }

    /// Candidate whose Print the slot shows (null while the slot is empty).
    pub fn printCandidate(self: *const SourcePickerState) ?*const types.StreamCandidate {
        if (!self.print_fade.visible()) return null;
        const resp = if (self.response) |*r| r else return null;
        if (self.print_idx >= resp.candidates.len) return null;
        const cand = &resp.candidates[self.print_idx];
        return if (cand.print != null) cand else null;
    }

    pub fn hasInlineCue(self: *const SourcePickerState) bool {
        if (self.is_playback_switch or self.skip_resume_prompt) return false;
        return if (self.progress) |p| p.isResumable() else false;
    }

    pub fn progressFraction(self: *const SourcePickerState) f32 {
        const p = self.progress orelse return 0.0;
        if (p.duration_secs) |d| {
            if (std.math.isFinite(d) and std.math.isFinite(p.position_secs) and d > 1.0 and p.position_secs > 0.0) {
                return std.math.clamp(@as(f32, @floatCast(p.position_secs / d)), 0.0, 1.0);
            }
        }
        return if (std.math.isFinite(p.percent)) std.math.clamp(p.percent / 100.0, 0.0, 1.0) else 0.0;
    }

    pub fn remainingMins(self: *const SourcePickerState) ?u16 {
        const p = self.progress orelse return null;
        if (p.duration_secs) |d| {
            if (d > p.position_secs and p.position_secs > 0.0) {
                const mins = types.floatToIntClamped(u16, @ceil((d - p.position_secs) / 60.0)) orelse return null;
                return @max(1, mins);
            }
        }
        return null;
    }

    pub fn totalMins(self: *const SourcePickerState) ?u16 {
        const p = self.progress orelse return null;
        if (p.duration_secs) |d| {
            if (d > 1.0) {
                const mins = types.floatToIntClamped(u16, @ceil(d / 60.0)) orelse return null;
                return @max(1, mins);
            }
        }
        return null;
    }

    pub fn mediaId(self: *const SourcePickerState) []const u8 {
        return self.media_id_buf[0..self.media_id_len];
    }

    pub fn title(self: *const SourcePickerState) []const u8 {
        return self.title_buf[0..self.title_len];
    }

    pub fn subtitle(self: *const SourcePickerState) []const u8 {
        return self.subtitle_buf[0..self.subtitle_len];
    }

    pub fn nextRequestId(self: *SourcePickerState) u32 {
        self.request_seq +%= 1;
        if (self.request_seq == 0) self.request_seq = 1;
        return self.request_seq;
    }

    pub fn setMediaId(self: *SourcePickerState, media_id: []const u8) void {
        const mn = @min(media_id.len, self.media_id_buf.len);
        @memcpy(self.media_id_buf[0..mn], media_id[0..mn]);
        self.media_id_len = mn;
    }

    pub fn setTitle(self: *SourcePickerState, title_str: []const u8) void {
        const tn = utf8Floor(title_str, self.title_buf.len);
        @memcpy(self.title_buf[0..tn], title_str[0..tn]);
        self.title_len = tn;
    }

    pub fn setSubtitle(self: *SourcePickerState, subtitle_str: []const u8) void {
        const sn = utf8Floor(subtitle_str, self.subtitle_buf.len);
        @memcpy(self.subtitle_buf[0..sn], subtitle_str[0..sn]);
        self.subtitle_len = sn;
    }

    pub fn setTargetMedia(self: *SourcePickerState, media_id: []const u8, title_str: []const u8) void {
        self.setMediaId(media_id);
        self.setTitle(title_str);
    }

    pub fn clearTarget(self: *SourcePickerState) void {
        self.media_id_len = 0;
        self.title_len = 0;
        self.subtitle_len = 0;
        self.season = null;
        self.episode = null;
        self.resolve_id = null;
        self.progress = null;
        self.newly_ready_episode = false;
        self.is_playback_switch = false;
        self.skip_resume_prompt = false;
        self.start_fresh = false;
        self.cue_lamp.snap(0.0);
    }

    pub fn clearData(self: *SourcePickerState, allocator: std.mem.Allocator) void {
        if (self.response) |*r| r.deinit(allocator);
        self.response = null;
        self.load_failed = false;
        self.clearTarget();
    }

    pub fn deinit(self: *SourcePickerState, allocator: std.mem.Allocator) void {
        self.clearData(allocator);
    }
};

pub const ResumePromptTarget = enum {
    play_media,
    play_stream,
    play_next_episode,
};

pub const ResumePromptChoice = enum(usize) {
    resume_play = 0,
    start_fresh = 1,
};

/// Lower-third "The Cue" timeline strip shown when starting a stream that already has
/// resumable watch progress, letting the viewer pick From Beginning (Left) or Resume (Right).
pub const ResumePromptState = struct {
    open: bool = false,
    target: ResumePromptTarget = .play_media,
    choice: ResumePromptChoice = .resume_play,
    return_zone: types.FocusZone = .content_grid,
    tween: motion.Tween = motion.Tween.init(0.24, 0.18),
    overlay_alpha: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),
    lamp_frac: motion.Spring = motion.Spring.init(0.0),
    resolving: bool = false,
    resolving_secs: f32 = 0.0,
    reopen_episode_tray_on_cancel: bool = false,

    // Display context
    title_buf: [256]u8 = @splat(0),
    title_len: usize = 0,
    subtitle_buf: [256]u8 = @splat(0),
    subtitle_len: usize = 0,
    position_secs: f64 = 0.0,
    duration_secs: ?f64 = null,
    percent: f32 = 0.0,

    // Pending launch payload
    host: types.EpisodeHost = .{},
    media_id_buf: [96]u8 = @splat(0),
    media_id_len: usize = 0,
    season: ?u16 = null,
    episode: ?u16 = null,
    stream_id_buf: [256]u8 = @splat(0),
    stream_id_len: usize = 0,
    stream_url_buf: [4096]u8 = @splat(0),
    stream_url_len: usize = 0,
    stream_title_buf: [256]u8 = @splat(0),
    stream_title_len: usize = 0,
    stream_badge_buf: [160]u8 = @splat(0),
    stream_badge_len: usize = 0,
    resolve_id: ?u64 = null,
    close_source_picker_on_confirm: bool = false,
    close_episode_tray_on_confirm: bool = false,

    pub fn title(self: *const ResumePromptState) []const u8 {
        return self.title_buf[0..self.title_len];
    }

    pub fn subtitle(self: *const ResumePromptState) []const u8 {
        return self.subtitle_buf[0..self.subtitle_len];
    }

    pub fn mediaId(self: *const ResumePromptState) []const u8 {
        return self.media_id_buf[0..self.media_id_len];
    }

    pub fn streamId(self: *const ResumePromptState) []const u8 {
        return self.stream_id_buf[0..self.stream_id_len];
    }

    pub fn streamUrl(self: *const ResumePromptState) []const u8 {
        return self.stream_url_buf[0..self.stream_url_len];
    }

    pub fn streamTitle(self: *const ResumePromptState) []const u8 {
        return self.stream_title_buf[0..self.stream_title_len];
    }

    pub fn streamBadge(self: *const ResumePromptState) []const u8 {
        return self.stream_badge_buf[0..self.stream_badge_len];
    }

    pub fn setTitle(self: *ResumePromptState, s: []const u8) void {
        const n = utf8Floor(s, self.title_buf.len);
        @memcpy(self.title_buf[0..n], s[0..n]);
        self.title_len = n;
    }

    pub fn setSubtitle(self: *ResumePromptState, s: []const u8) void {
        const n = utf8Floor(s, self.subtitle_buf.len);
        @memcpy(self.subtitle_buf[0..n], s[0..n]);
        self.subtitle_len = n;
    }

    pub fn setMediaId(self: *ResumePromptState, s: []const u8) void {
        const n = @min(s.len, self.media_id_buf.len);
        @memcpy(self.media_id_buf[0..n], s[0..n]);
        self.media_id_len = n;
    }

    pub fn setStreamId(self: *ResumePromptState, s: []const u8) void {
        const n = @min(s.len, self.stream_id_buf.len);
        @memcpy(self.stream_id_buf[0..n], s[0..n]);
        self.stream_id_len = n;
    }

    pub fn setStreamUrl(self: *ResumePromptState, s: []const u8) void {
        const n = @min(s.len, self.stream_url_buf.len);
        @memcpy(self.stream_url_buf[0..n], s[0..n]);
        self.stream_url_len = n;
    }

    pub fn setStreamTitle(self: *ResumePromptState, s: []const u8) void {
        const n = utf8Floor(s, self.stream_title_buf.len);
        @memcpy(self.stream_title_buf[0..n], s[0..n]);
        self.stream_title_len = n;
    }

    pub fn setStreamBadge(self: *ResumePromptState, s: []const u8) void {
        const n = utf8Floor(s, self.stream_badge_buf.len);
        @memcpy(self.stream_badge_buf[0..n], s[0..n]);
        self.stream_badge_len = n;
    }

    pub fn progressFraction(self: *const ResumePromptState) f32 {
        if (self.duration_secs) |d| {
            if (std.math.isFinite(d) and std.math.isFinite(self.position_secs) and d > 1.0 and self.position_secs > 0.0) {
                return std.math.clamp(@as(f32, @floatCast(self.position_secs / d)), 0.0, 1.0);
            }
        }
        return if (std.math.isFinite(self.percent)) std.math.clamp(self.percent / 100.0, 0.0, 1.0) else 0.0;
    }

    pub fn remainingMins(self: *const ResumePromptState) ?u16 {
        if (self.duration_secs) |d| {
            if (d > self.position_secs and self.position_secs > 0.0) {
                const mins = types.floatToIntClamped(u16, @ceil((d - self.position_secs) / 60.0)) orelse return null;
                return @max(1, mins);
            }
        }
        return null;
    }

    pub fn totalMins(self: *const ResumePromptState) ?u16 {
        if (self.duration_secs) |d| {
            if (d > 1.0) {
                const mins = types.floatToIntClamped(u16, @ceil(d / 60.0)) orelse return null;
                return @max(1, mins);
            }
        }
        return null;
    }

    pub fn clearPayload(self: *ResumePromptState) void {
        self.resolving = false;
        self.resolving_secs = 0.0;
        self.reopen_episode_tray_on_cancel = false;
        self.title_len = 0;
        self.subtitle_len = 0;
        self.position_secs = 0.0;
        self.duration_secs = null;
        self.percent = 0.0;
        self.media_id_len = 0;
        self.season = null;
        self.host = .{};
        self.episode = null;
        self.stream_id_len = 0;
        self.stream_url_len = 0;
        self.stream_title_len = 0;
        self.stream_badge_len = 0;
        self.resolve_id = null;
        self.close_source_picker_on_confirm = false;
        self.close_episode_tray_on_confirm = false;
    }
};

pub const CardAnim = struct {
    scale: motion.Spring = motion.Spring.init(1.0),
    luminance: motion.SmoothFloat = motion.SmoothFloat.init(1.0, 0.18),
    halo: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),
};

/// Owned Seasons & Episodes data for the active series screen.
pub const TRAY_CARD_W: f32 = 328.0;
pub const TRAY_CARD_H: f32 = 184.0;
pub const TRAY_CARD_GAP: f32 = 26.0;
pub const TRAY_CARD_PITCH: f32 = TRAY_CARD_W + TRAY_CARD_GAP;
pub const TRAY_STRIP_WIDTH: f32 = 1744.0;
pub const POST_EPISODE_COUNTDOWN_SECS: f32 = 8.0;
pub const UP_NEXT_COUNTDOWN_SECS: f32 = POST_EPISODE_COUNTDOWN_SECS;
pub const UP_NEXT_HEURISTIC_AUTO_SECS: f32 = 18.0;
pub const OVERLAY_VISIBLE_EPS: f32 = 0.01;
pub const UP_NEXT_OK_GUARD_SECS: f32 = 0.60;
pub const UP_NEXT_EXIT_HYSTERESIS_SECS: f32 = 2.0;
pub const SEG_END_GUARD_SECS: f32 = 1.0;
pub const SEG_SKIP_EPS_SECS: f32 = 0.25;
pub const SEG_MIN_REMAINING_SECS: f32 = 2.0;
pub const SEG_PILL_RETIRE_SECS: f32 = 16.0;
pub const SEG_BACK_RETIRE_GUARD_SECS: f32 = 0.60;
pub const SEG_PRESS_FLASH_SECS: f32 = 0.14;
pub const SEG_UNDO_WINDOW_SECS: f32 = 5.0;
pub const SEG_REARM_SECS: f32 = 5.0;
pub const SEG_CHAIN_GAP_SECS: f32 = 3.0;
pub const TRAY_HINT_RETIRE_USES: u8 = 2;
pub const MAX_TRAY_ANIM: usize = 16;

pub const PlaybackQueueState = struct {
    payload: ?types.PlaybackQueuePayload = null,

    pub fn active(self: *const PlaybackQueueState) bool {
        return if (self.payload) |*p| p.active else false;
    }

    pub fn deinit(self: *PlaybackQueueState, allocator: std.mem.Allocator) void {
        if (self.payload) |*p| p.deinit(allocator);
        self.payload = null;
    }
};

pub const EpisodeTrayState = struct {
    open: bool = false,
    tween: motion.Tween = motion.Tween.init(0.24, 0.18),
    season_idx: usize = 0,
    episode_idx: usize = 0,
    scroll_x: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.18),
    card_anims: [MAX_TRAY_ANIM]CardAnim = @splat(.{}),
    loading_season: ?u16 = null,
    loading_secs: f32 = 0.0,
    return_zone: types.FocusZone = .playback_osd,
};

pub const PostEpisodeAction = enum(usize) {
    play_next = 0,
    episodes = 1,
    back_to_show = 2,

    pub const count: usize = 3;
};

pub const PostEpisodeState = struct {
    active: bool = false,
    tween: motion.Tween = motion.Tween.init(0.26, 0.18),
    series_id_buf: [64]u8 = @splat(0),
    series_id_len: usize = 0,
    show_title_buf: [160]u8 = @splat(0),
    show_title_len: usize = 0,
    completed_season: u16 = 1,
    completed_episode: u16 = 1,
    completed_work_id: ?i64 = null,
    completed_title_buf: [160]u8 = @splat(0),
    completed_title_len: usize = 0,
    backdrop_buf: [160]u8 = @splat(0),
    backdrop_len: usize = 0,
    still_buf: [160]u8 = @splat(0),
    still_len: usize = 0,
    has_next: bool = false,
    next_season: u16 = 1,
    next_host: types.EpisodeHost = .{},
    next_episode: u16 = 1,
    next_title_buf: [160]u8 = @splat(0),
    next_title_len: usize = 0,
    next_overview_buf: [320]u8 = @splat(0),
    next_overview_len: usize = 0,
    next_runtime_mins: ?u16 = null,
    next_watched: bool = false,
    still_is_next_episode: bool = false,
    has_seasons_or_episodes: bool = false,
    action: PostEpisodeAction = .play_next,
    countdown_secs: f32 = 0.0,
    countdown_active: bool = false,
    countdown_emitted: bool = false,

    pub fn seriesId(self: *const PostEpisodeState) []const u8 {
        return self.series_id_buf[0..self.series_id_len];
    }

    pub fn showTitle(self: *const PostEpisodeState) []const u8 {
        return self.show_title_buf[0..self.show_title_len];
    }

    pub fn completedTitle(self: *const PostEpisodeState) []const u8 {
        return self.completed_title_buf[0..self.completed_title_len];
    }

    pub fn backdropPath(self: *const PostEpisodeState) ?[]const u8 {
        return if (self.backdrop_len > 0) self.backdrop_buf[0..self.backdrop_len] else null;
    }

    pub fn stillPath(self: *const PostEpisodeState) ?[]const u8 {
        return if (self.still_len > 0) self.still_buf[0..self.still_len] else null;
    }

    pub fn nextTitle(self: *const PostEpisodeState) []const u8 {
        return self.next_title_buf[0..self.next_title_len];
    }

    pub fn nextOverview(self: *const PostEpisodeState) []const u8 {
        return self.next_overview_buf[0..self.next_overview_len];
    }
};

fn copyClipped(buf: []u8, src: []const u8) usize {
    const n = types.utf8FloorLen(src, buf.len);
    @memcpy(buf[0..n], src[0..n]);
    return n;
}

pub const SeriesState = struct {
    item: ?types.MediaItem = null,
    seasons: []types.SeasonSummary = &.{},
    episodes: []types.EpisodeItem = &.{},
    next_up: ?types.NextUpEpisode = null,
    /// The card uses work-local coordinates. Only the episode pane uses
    /// display seasons, resolved once the franchise spine has arrived.
    arrival: ?types.UpNextRef = null,
    /// A removal can overtake the initial detail or the following season fetch.
    arrival_cleared: bool = false,
    active_season: u16 = 1,
    loading: bool = false,
    /// The last series/season request failed or timed out (distinct from a successful empty season).
    load_failed: bool = false,
    loading_secs: f32 = 0.0,
    tmdb_id: u64 = 0,
    work_id: ?i64 = null,
    /// TMDb id of a legacy `anime:<tmdb>` card opened through the AniList spine; used only if
    /// the shell falls back to the legacy TMDb series view (the Brain had no AniList match).
    fallback_tmdb_id: u64 = 0,
    media_id_buf: [96]u8 = undefined,
    media_id_len: usize = 0,

    work_native: bool = false,
    extras: []clips.Clip = &.{},

    pub fn mediaId(self: *const SeriesState) []const u8 {
        return self.media_id_buf[0..self.media_id_len];
    }

    fn setMediaId(self: *SeriesState, s: []const u8) void {
        const n = @min(s.len, self.media_id_buf.len);
        @memcpy(self.media_id_buf[0..n], s[0..n]);
        self.media_id_len = n;
    }

    fn clearListing(self: *SeriesState, allocator: std.mem.Allocator) void {
        for (self.seasons) |*s| s.deinit(allocator);
        if (self.seasons.len > 0) allocator.free(self.seasons);
        self.seasons = &.{};
        types.freeEpisodes(allocator, self.episodes);
        self.episodes = &.{};
        if (self.next_up) |*n| n.deinit(allocator);
        self.next_up = null;
        self.arrival = null;
    }

    pub fn clear(self: *SeriesState, allocator: std.mem.Allocator) void {
        if (self.item) |*it| it.deinit(allocator);
        self.item = null;
        self.clearListing(allocator);
        self.arrival_cleared = false;
        self.active_season = 1;
        self.loading = false;
        self.load_failed = false;
        self.loading_secs = 0.0;
        self.tmdb_id = 0;
        self.work_id = null;
        self.work_native = false;
        self.fallback_tmdb_id = 0;
        self.media_id_len = 0;
        clips.free(allocator, self.extras);
        self.extras = &.{};
    }

    pub fn activeSeasonIndex(self: *const SeriesState) usize {
        for (self.seasons, 0..) |s, i| {
            if (s.season_number == self.active_season) return i;
        }
        return 0;
    }

    fn arrivalCard(self: *const SeriesState) ?*const types.MediaItem {
        if (self.item) |*item| return if (item.newly_ready_episode) item else null;
        return null;
    }

    fn arrivalTarget(self: *const SeriesState, card: *const types.MediaItem, seasons: []const types.SeasonSummary) ?types.UpNextRef {
        const target = card.up_next.?;
        if (!isNativeWorkId(self.mediaId())) return target;
        var found: ?types.UpNextRef = null;
        const has_specials = for (seasons) |part| {
            if (part.season_number == 0) break true;
        } else false;
        for (seasons) |part| {
            if (part.season_number == 0) continue;
            // A work: card can be listed under its al: alias. Never match
            // two conflicting work IDs just because the media IDs agree.
            const matches = if ((card.work_id orelse 0) > 0 and (part.work_id orelse 0) > 0)
                card.work_id == part.work_id
            else
                std.mem.eql(u8, self.mediaId(), part.media_id orelse "");
            if (!matches) continue;
            if (found != null or part.is_movie) return null;
            found = .{ .season = part.season_number, .episode = target.episode };
            // Every owned special is in the Specials list. Only some are among the episodes too.
            if (target.season == 0) found = .{
                .season = 0,
                .episode = target.episode,
                .display_season = if (has_specials) 0 else part.season_number,
                .work_id = part.work_id orelse card.work_id,
            };
        }
        return found;
    }

    fn isArrivalEpisode(self: *const SeriesState, ep: *const types.EpisodeItem) bool {
        const target = self.arrival orelse return false;
        return ep.unit().eql(target.unit());
    }

    fn applyArrivalProgress(self: *SeriesState, ep: *types.EpisodeItem, initial: bool) void {
        if (self.arrival_cleared) {
            ep.progress = null;
            self.arrival_cleared = false;
            return;
        }
        const card = &self.item.?;
        // Nested progress can omit coordinates. Native adapters may echo
        // either the work-local season from Home or the display season.
        if (ep.progress) |p| {
            if ((p.episode != null and p.episode != ep.episode) or
                (p.season != null and p.season != ep.season and p.season != card.up_next.?.season))
                ep.progress = null;
        }
        if (initial and ep.progress == null) ep.progress = card.progress;
    }
};

/// An open `collection:*` folder card: its videos, in the order the viewer wants them.
pub const CollectionState = struct {
    /// The card it was opened from. It lends the screen its art, and its name until the answer is here.
    card: ?types.MediaItem = null,
    folder: clips.Folder = .{},
    loaded: bool = false,
    order: clips.Order = .name,
    idx: usize = 0,
    /// The newest request, and the only one whose answer counts.
    gen: u31 = 0,
    loading: bool = false,
    loading_secs: f32 = 0.0,
    load_failed: bool = false,
    return_zone: types.FocusZone = .content_grid,
    scroll_y: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.22),

    pub fn title(self: *const CollectionState) []const u8 {
        if (self.folder.title.len > 0) return self.folder.title;
        return if (self.card) |*card| card.title else "";
    }

    pub fn sortable(self: *const CollectionState) bool {
        return self.folder.clips.len > 1;
    }

    /// What stands in for the rows, or null when there are some.
    pub fn status(self: *const CollectionState) ?[]const u8 {
        if (self.folder.clips.len > 0) return null;
        if (self.loading) return "Gathering videos…";
        if (self.load_failed) return "Couldn’t load this folder. Press OK to try again.";
        return if (self.folder.missing) "This folder isn’t in your library any more." else "Nothing in this folder.";
    }

    fn clear(self: *CollectionState, allocator: std.mem.Allocator) void {
        if (self.card) |*card| card.deinit(allocator);
        self.folder.deinit(allocator);
        // Kept, so an answer to an earlier visit never lands in a later one.
        self.* = .{ .gen = self.gen +% 1 };
    }
};

pub const DetailHistoryState = enum {
    idle,
    removing,
    removed,
    restoring,
};

pub const DetailHistoryError = enum {
    remove_failed,
    restore_failed,
};

/// Renderer-agnostic, Clay-agnostic TV client state machine.
// ---------------------------------------------------------------- Wave 3A: Connections & Tonight
/// Lists-strip lenses (literal catalog ids shared with `velvet-brain/src/series.rs`).
pub const ENDS_BEFORE_FEED = "tonight:ends_before:movies";
pub const UNDER_95_FEED = "tonight:under95:movies";
pub const MINISERIES_FEED = "tonight:miniseries:tv";

pub const TonightLens = enum { none, ends_before, under_95, miniseries };

pub fn tonightLensFor(feed_id: []const u8) TonightLens {
    if (std.mem.eql(u8, feed_id, ENDS_BEFORE_FEED)) return .ends_before;
    if (std.mem.eql(u8, feed_id, UNDER_95_FEED)) return .under_95;
    if (std.mem.eql(u8, feed_id, MINISERIES_FEED)) return .miniseries;
    return .none;
}

/// The strip only shows connections that lead somewhere (two titles or more).
pub const MIN_CONNECTION_TITLES: u32 = 2;
pub const WALL_COLS: usize = 6;
/// Sibling swap: 140 ms out + 140 ms in through the Monolith canvas (280 ms crossfade).
pub const WALL_SWAP_HALF_SECS: f32 = 0.14;
pub const TRAIL_MAX: usize = 8;

/// A media id held by value (trail frames, focus restore, the wall's originating film).
/// A title held by value (the wall's `FROM <ORIGIN TITLE>` caption survives the trail).
pub const TitleBuf = struct {
    len: usize = 0,
    buf: [160]u8 = undefined,

    pub fn set(self: *TitleBuf, s: []const u8) void {
        const n = types.utf8FloorLen(s, self.buf.len);
        @memcpy(self.buf[0..n], s[0..n]);
        self.len = n;
    }

    pub fn get(self: *const TitleBuf) []const u8 {
        return self.buf[0..self.len];
    }
};

pub const IdBuf = struct {
    len: usize = 0,
    buf: [128]u8 = undefined,

    pub fn set(self: *IdBuf, s: []const u8) void {
        if (s.len > self.buf.len) {
            self.len = 0;
            return;
        }
        @memcpy(self.buf[0..s.len], s);
        self.len = s.len;
    }

    pub fn get(self: *const IdBuf) []const u8 {
        return self.buf[0..self.len];
    }

    pub fn clear(self: *IdBuf) void {
        self.len = 0;
    }
};

/// Optimistic rollback snapshot for a single in-flight `set_saved` command.
const SavedUndo = struct {
    active: bool = false,
    media_id: IdBuf = .{},
    wanted_saved: bool = false,
    prev_saved: bool = false,

    pub fn matches(self: *const SavedUndo, p: *const types.HistoryActionPayload) bool {
        return self.active and mediaIdsMatch(self.media_id.get(), p.media_id) and self.wanted_saved == p.saved;
    }

    pub fn clear(self: *SavedUndo) void {
        self.active = false;
        self.media_id.clear();
    }
};

/// Rollback for the newest optimistic Mark Watched / Unwatched. One is held at a time; an
/// older mark that fails after a newer one replaced it is left to the shell's re-sync.
pub const MarkUndo = struct {
    active: bool = false,
    scope: types.MarkWatchedScope = .title,
    watched: bool = false,
    media_id: IdBuf = .{},
    season: u16 = 0,
    episode: u16 = 0,
    /// The work the command named. Two works of a franchise can each have an S00E01.
    work_id: ?i64 = null,
    /// `.title`: Detail's progress before the mark. `.episode`: that episode's.
    progress: ?types.WatchProgress = null,
    /// `.season`: every loaded episode's progress before the mark (index-aligned).
    season_progress: []?types.WatchProgress = &.{},
    /// `.episode` / `.season`: the season summary's watched count before the mark.
    season_watched_count: ?u16 = null,
    /// Title-level `watched` flag before the optimistic mark, when mirrored onto cards.
    prev_title_watched: ?bool = null,

    pub fn clear(self: *MarkUndo, allocator: std.mem.Allocator) void {
        if (self.season_progress.len > 0) allocator.free(self.season_progress);
        self.* = .{};
    }

    fn matches(self: *const MarkUndo, p: *const types.HistoryActionPayload) bool {
        if (!self.active or self.scope != p.scope or self.watched != p.watched) return false;
        if (!mediaIdsMatch(self.media_id.get(), p.media_id)) return false;
        return switch (self.scope) {
            .title => true,
            .season => p.season == null or p.season.? == self.season,
            .episode => (p.season == null or p.season.? == self.season) and (p.episode == null or p.episode.? == self.episode) and
                (self.season != 0 or p.work_id == self.work_id),
        };
    }
};

pub const WallState = struct {
    /// The wall asked for (answers for any other node are stale and dropped).
    want: types.ConnectionRef = .{},
    data: ?types.ConnectionWallData = null,
    /// An answer that arrived while the old wall was still fading out.
    pending: ?types.ConnectionWallData = null,
    swapping: bool = false,
    content: motion.Tween = motion.Tween.init(WALL_SWAP_HALF_SECS, WALL_SWAP_HALF_SECS),
    /// The originating film's connections in Detail order, the wall on screen included. Chips
    /// never reorder or swap places: picking one only moves `strip_active`.
    strip: [types.MAX_DETAIL_CONNECTIONS]types.ConnectionRef = undefined,
    strip_count: usize = 0,
    /// The chip whose wall is on screen (Ink + Champagne underline).
    strip_active: usize = 0,
    /// The chip the focus ring sits on while `.wall_siblings` has focus.
    strip_focus: usize = 0,
    /// The film the wall was opened from (8px Champagne dot).
    origin: IdBuf = .{},
    /// Its title, for the `FROM DUNE: PART TWO` caption ("" from Search's Entity Hops).
    origin_title: TitleBuf = .{},
    focus_idx: usize = 0,
    /// Back trail: the film to refocus by id once the answer lands.
    restore_focus: IdBuf = .{},
    user_moved: bool = false,
    scroll_y: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.24),

    pub fn items(self: *const WallState) []const types.MediaItem {
        if (self.data) |*d| return d.items;
        return &.{};
    }

    pub fn isOrigin(self: *const WallState, item: *const types.MediaItem) bool {
        return self.origin.len > 0 and mediaIdsMatch(item.id, self.origin.get());
    }
};

pub const DetailFrame = struct {
    /// Owned: Detail hands its item to the trail and takes it back on Back.
    item: types.MediaItem,
    action_idx: usize,
    conns: [types.MAX_DETAIL_CONNECTIONS]types.ConnectionRef,
    conn_count: usize,
    conn_idx: usize,
    conn_return_action: usize,
    trailer_muted: bool,
};

pub const WallFrame = struct {
    conn: types.ConnectionRef,
    strip: [types.MAX_DETAIL_CONNECTIONS]types.ConnectionRef,
    strip_count: usize,
    strip_active: usize,
    strip_focus: usize,
    origin: IdBuf,
    origin_title: TitleBuf,
    focus: IdBuf,
    focus_idx: usize,
    zone: types.FocusZone,
};

pub const TrailFrame = union(enum) {
    detail: DetailFrame,
    wall: WallFrame,
};

pub const AppState = struct {
    allocator: std.mem.Allocator,

    // Navigation & sections
    screen_mode: types.ScreenMode = .browse,
    section: types.Section = .movies,
    tab: types.FilterTab = .continue_watching,
    focus_zone: types.FocusZone = .top_tabs,
    focused_item_idx: usize = 0,
    /// True when the last focus move came from a pointer (Magic Remote hover), suppressing
    /// automatic scroll-into-view feedback loops until the next D-pad press.
    focus_from_pointer: bool = false,

    // Collapsible left drawer (240ms in / 180ms out)
    drawer: motion.Tween = motion.Tween.init(0.24, 0.18),
    drawer_idx: usize = 0,
    household: personal.Household = .{},
    /// Allows rendering bridges to discard retained data on a viewer boundary.
    viewer_epoch: u32 = 0,

    // Data from Velvet Brain
    home: ?types.HomeSnapshot = null,
    initial_home_loaded: bool = false,
    /// True once the Brain itself answered with this viewer's Home. A saved one shown before that is provisional.
    live_home_loaded: bool = false,
    // Keys borrow separately allocated item IDs. Remove them before releasing items.
    feed_ids: std.StringHashMapUnmanaged(void) = .empty,
    feed: ?types.HomeRail = null, // active paginated feed (id = feed key)
    feed_page: u32 = 0,
    feed_has_more: bool = false,
    feed_loading: bool = false,
    feed_loading_secs: f32 = 0.0,
    /// Key of the feed request in flight (a reply for it clears `feed_loading` even if the tab moved on).
    pending_feed_key_buf: [FEED_KEY_BYTES]u8 = undefined,
    pending_feed_key_len: usize = 0,
    /// The feed request in flight asks for a first page, not the next one.
    pending_feed_replaces: bool = false,
    /// Counts first-page requests. `load_feed` carries it and its answer hands it back: a Library
    /// feed keeps its key whatever it is filtered by, so the key alone cannot tell two answers apart.
    /// 31 bits, which fit a Kotlin Int and leave the append bit of the Wasm `feed` argument free.
    feed_gen: u31 = 0,
    feed_failed: bool = false,
    discovery: ?types.DiscoveryCatalog = null,
    genre_idx: usize = 0,
    list_idx: usize = 0,
    /// Strip selection for a promoted Trending tab (Anime `This Season`).
    trending_strip_idx: usize = 0,
    /// Strip selection for a promoted Popular tab (Movies `Studios`, Series `Networks`, Anime `Studios`).
    popular_strip_idx: usize = 0,
    /// Discovery changed the Browse feed key while Details / Seasons covered it: reload on return.
    browse_feed_stale: bool = false,

    // Detail & Trailer sheet
    detail_item: ?types.MediaItem = null,
    detail_action_idx: usize = 0,
    /// Connection Strip (Wave 3A): up to four `DIRECTED BY / MUSIC BY / STUDIO / PART OF` slots.
    detail_conns: [types.MAX_DETAIL_CONNECTIONS]types.ConnectionRef = undefined,
    detail_conn_count: usize = 0,
    detail_conn_idx: usize = 0,
    /// The action button Up returns to from the strip.
    detail_conn_return_action: usize = 0,
    /// Ask the shell for this Detail's connections on the next frame (after the trailer cue).
    detail_conns_want: bool = false,
    /// Full-screen Connection Wall and the Detail ⇄ Wall back trail.
    wall: WallState = .{},
    /// Extras of the title on Detail, one focusable line under its connections.
    detail_extras: []clips.Clip = &.{},
    /// Focused extra, on Detail and on Seasons & Episodes alike: only one of them is ever on screen.
    extra_idx: usize = 0,
    /// The newest `load_extras`. Its answer belongs to the screen that asked.
    extras_gen: u31 = 0,
    extras_for: types.ScreenMode = .detail,
    collection: CollectionState = .{},
    wall_return_zone: types.FocusZone = .search_hops,
    trail: [TRAIL_MAX]TrailFrame = undefined,
    trail_len: usize = 0,
    search_hop_idx: usize = 0,
    /// Tonight's Screening Plan: `Lights out` and the frozen Ends Before budget.
    lights_out: types.LightsOut = .default,
    /// `Ends Before 10:30 PM` / `Nothing ends before 10:30 tonight`, refilled by `setLightsOut`.
    lights_out_lens_buf: [40]u8 = undefined,
    lights_out_lens_len: usize = 0,
    lights_out_empty_buf: [48]u8 = undefined,
    lights_out_empty_len: usize = 0,
    tonight_budget: ?u16 = null,
    tonight_budget_init: bool = false,
    detail_return_mode: types.ScreenMode = .browse,
    detail_return_zone: types.FocusZone = .content_grid,
    trailer_muted: bool = true,
    detail_history_state: DetailHistoryState = .idle,
    detail_history_removal_id_buf: [64]u8 = undefined,
    detail_history_removal_id_len: usize = 0,
    detail_history_removed_rows: u32 = 0,
    detail_history_error: ?DetailHistoryError = null,
    detail_history_pending_secs: f32 = 0.0,
    detail_history_saved_progress: ?types.WatchProgress = null,
    detail_history_saved_up_next: ?types.UpNextRef = null,
    detail_history_saved_watched: bool = false,
    /// Latches Detail's dense layout across Remove -> Undo so the focused button never jumps vertically.
    detail_dense_latched: bool = false,
    /// Set when an item was locally spliced out of an active `history_*` feed so next-page fetches reload cleanly instead of skipping an offset boundary item.
    history_spliced_dirty: bool = false,
    /// Deferred `history_*` reload after an in-place Undo while Detail is still open.
    history_needs_refresh_on_detail_close: bool = false,
    /// Active filter tab inside the `Saved` left-drawer section (0=All, 1=Movies, 2=TV Shows, 3=Anime, [4=Wrestling], last=Radar).
    saved_tab_idx: usize = 0,
    /// Active media-type sub-filter inside `Saved -> Radar` (0=All, 1=Movies, 2=TV Shows, 3=Anime).
    radar_filter_idx: usize = 0,
    /// Unified owned-media `Library` section metadata from `/api/v1/discovery`.
    library_enabled: bool = false,
    library_only: bool = false,
    library_has_movies: bool = false,
    library_has_tv: bool = false,
    library_has_anime: bool = false,
    /// Active tab index inside the `Library` left-drawer section.
    library_tab_idx: usize = 0,
    /// Active sort order inside `Library` (`Recent` vs `A–Z`).
    library_sort: types.LibrarySort = .recent,
    /// The smart playlist open in Collections, by its id. Empty for the folders.
    library_shelf: personal.Text(library_filter.TAB_ID_BYTES) = .{},
    /// The order picked for that playlist. Null keeps its own.
    library_shelf_sort: ?types.LibrarySort = null,
    /// The title to be on again once a wall reloaded after watching has it.
    library_return: ?LibraryReturn = null,
    /// True when focus in `.top_tabs` is parked on the right-aligned Library sort pill.
    library_sort_focused: bool = false,
    /// The same for the Filter pill next to it. At most one of the two is set.
    library_filter_focused: bool = false,
    /// Quick Library filters, their facets and their menu. Gone when the viewer changes or leaves Library.
    library_filter: library_filter.LibraryFilter = .{},
    /// True once the library-only landing is final for this viewer's session. One on a saved Home is not.
    library_landing_applied: bool = false,
    /// True once the viewer has moved or picked anything themselves (prevents late auto-landing from stealing focus).
    user_navigated: bool = false,
    /// The section this viewer's session opened on. Like Movies, its top tabs are a root for Back.
    landing_section: types.Section = .movies,
    /// Combined Continue Watching rail for `Library` on library-only Brains (shallow copies owned by `self.home`).
    library_continue_rail: types.HomeRail = .{
        .id = @constCast("continue-library"),
        .section = @constCast("library"),
        .title = @constCast("Continue Watching"),
        .card_style = .landscape,
        .items = &.{},
    },
    /// Arrival status preserved for the duration of a Detail or Series Detail visit after silent acknowledgment.
    acknowledged_arrival: ?personal.RadarItem = null,
    /// Set when an item was locally spliced out of an active `saved_*` feed so pagination reloads cleanly.
    saved_spliced_dirty: bool = false,
    /// Deferred `saved_*` reload on Detail close after saving/unsaving while viewing Saved.
    saved_needs_refresh_on_detail_close: bool = false,
    saved_undo: SavedUndo = .{},

    // Seasons & Episodes
    series: SeriesState = .{},
    season_idx: usize = 0,
    episode_idx: usize = 0,
    series_return_mode: types.ScreenMode = .browse,
    series_return_zone: types.FocusZone = .content_grid,
    episode_expand: [MAX_EPISODE_ANIM]motion.SmoothFloat = @splat(motion.SmoothFloat.init(0.0, 0.22)),
    /// Absolute episode row owning each expansion slot (slots are idx % 64; untagged rows read as collapsed).
    episode_expand_tag: [MAX_EPISODE_ANIM]usize = @splat(std.math.maxInt(usize)),
    episode_scroll_y: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.22),
    /// Row / inline `Mark watched` chip / season header `Mark season watched` chip.
    series_ep_focus: types.SeriesEpisodeFocus = .row,
    /// A series-scope mark is out: the shell's re-sync keeps the viewer's episode focus.
    series_mark_keep_focus: bool = false,
    mark_undo: MarkUndo = .{},

    // On-screen search
    search_query_buf: [128]u8 = undefined,
    search_query_len: usize = 0,
    search_key_idx: usize = 0,
    search_filter: types.SearchFilter = .all,

    // Settings
    settings_tab: types.SettingsTab = .audio,
    settings_idx: usize = 0,
    settings_option_idx: usize = 0,
    settings_scroll_y: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.20),
    settings_reset_armed: bool = false,

    // Motion & physics
    reduced_motion: bool = false,
    default_felt_dye: dye.DyeId = .oxblood,
    adaptive_color: bool = false,
    poster_size: types.PosterSize = .regular,
    /// Settings › Hide watched: browse feeds drop titles the Brain stamps `watched`
    /// (History, Saved and Continue Watching always keep them).
    hide_watched: bool = false,
    /// Settings › Blur unwatched episodes: blur episode thumbnails until watched to avoid spoilers.
    blur_unwatched_episodes: bool = false,
    elapsed_secs: f32 = 0.0,
    card_anims: [MAX_CARD_ANIM]CardAnim = @splat(.{}),
    palette: motion.AnimatedPalette = motion.AnimatedPalette.init(types.AdaptivePalette.default),
    focus_dye: motion.AnimatedDye = motion.AnimatedDye.init(.oxblood),
    ui_dye: motion.AnimatedDye = motion.AnimatedDye.init(.oxblood),
    playback_dye: dye.DyeId = .oxblood,
    focus_neutral: bool = true,
    grid_scroll_y: motion.SmoothFloat = motion.SmoothFloat.initPixels(0.0, 0.24),
    backdrop_crossfade: motion.SmoothFloat = motion.SmoothFloat.init(1.0, 0.28),
    prev_backdrop_key_buf: [160]u8 = undefined,
    prev_backdrop_key_len: usize = 0,
    curr_backdrop_key_buf: [160]u8 = undefined,
    curr_backdrop_key_len: usize = 0,
    prev_backdrop_seed: u32 = 0,
    curr_backdrop_seed: u32 = 0,
    backdrop_section: types.Section = .movies,

    // Wall clock ("Ends at HH:MM")
    clock: clock.WallClock = .{},

    // Trailer state (dwell preview in Browse, framed stage on Detail sheet)
    trailer_dwell_secs: f32 = 0.0,
    trailer_active: bool = false,
    trailer_surface_ready: bool = false,
    trailer_requested_for_focus: bool = false,
    /// Seconds since play_trailer was sent without the surface going live (startup deadline).
    trailer_wait_secs: f32 = 0.0,

    // Speculative focus-dwell prefetch state (Browse grid cards)
    focus_dwell_secs: f32 = 0.0,
    focus_prefetched: bool = false,
    focus_dwelling: bool = false,

    // Source Picker modal overlay
    source_picker: SourcePickerState = .{},

    // Phone Pairing modal overlay
    pairing: PairingModalState = .{},

    // Resume / Start Fresh modal overlay
    resume_prompt: ResumePromptState = .{},

    // Transparent Playback OSD + Projectionist Rail
    playback: types.PlaybackState = .{},
    playback_rail: PlaybackRailState = .{},
    osd_alpha: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.20),
    osd_dismissed_by_back: bool = false,
    osd_resume_pending: bool = false,
    osd_resume_pending_secs: f32 = 0.0,
    playback_stop_pending: bool = false,
    playback_stop_pending_secs: f32 = 0.0,
    playback_return_zone: types.FocusZone = .content_grid,
    /// What the engine last asked the shell to play (OSD "Sources" resolves for THIS, not the browse focus).
    last_play_media_buf: [96]u8 = undefined,
    last_play_media_len: usize = 0,
    last_play_season: ?u16 = null,
    last_play_host: types.EpisodeHost = .{},
    last_play_episode: ?u16 = null,
    /// Chapters + the playing candidate's Print (`nativeSetPlaybackInfoJson`); cleared when playback stops.
    playback_info: types.PlaybackInfoPayload = .{},

    // House Lights (Fable §1): veil, text block and OSD-chrome fades plus the idle arm timer.
    house_veil: motion.Fade = .{},
    house_text: motion.Fade = .{},
    house_chrome: motion.Fade = .{},
    house_idle_secs: f32 = 0.0,
    house_drift_secs: f32 = 0.0,
    // Credit Dark (Fable §2): flat dim under the exact-credits Up Next card.
    credit_dark: motion.Fade = .{},

    // Settings values (hydrated from Android SharedPreferences via `nativeSetSettingsJson`)
    web_platform: types.WebPlatform = .none,
    audio_output: types.AudioOutputSetting = .auto,
    volume_leveling_enabled: bool = false,
    match_frame_rate: bool = false,
    frame_rate_delay_secs: u8 = 0,
    audio_delay_ms: i16 = 0,
    owned_only: bool = false,
    audio_lang: types.AudioLanguagePref = .original,
    seek_step: types.SeekStep = .s15,
    instant_trailer_enabled: bool = false,
    trailer_sound_enabled: bool = true,
    /// Household opt-in wrestling section (Brain `GET/POST /api/v1/wrestling/settings`).
    /// Off: the drawer is exactly the five pre-wrestling sections.
    wrestling_enabled: bool = false,
    auto_play_next_enabled: bool = true,
    skip_segments_mode: types.SkipSegmentsMode = .ask,
    /// Settings › Playback › Chapters (default Off): gates every chapter surface — scrub ticks,
    /// the chapter pill, the Chapters OSD control/rail, chapter hops and Chapter Snap. Skip
    /// segments and the credits Up Next are independent of it.
    chapters_enabled: bool = false,
    tray_hint_uses: u8 = 0,
    playback_queue: PlaybackQueueState = .{},
    episode_tray: EpisodeTrayState = .{},
    post_episode: PostEpisodeState = .{},
    up_next_tween: motion.Tween = motion.Tween.init(0.24, 0.16),
    up_next_visible_secs: f32 = 0.0,
    up_next_dismissed: bool = false,
    up_next_countdown_active: bool = false,
    up_next_countdown_secs: f32 = UP_NEXT_COUNTDOWN_SECS,
    up_next_countdown_cancelled: bool = false,
    up_next_countdown_emitted: bool = false,
    up_next_episode: types.UnitRef = .{ .season = 0, .episode = 0 },
    up_next_episode_id_len: usize = 0,
    up_next_episode_id_buf: [64]u8 = @splat(0),
    up_next_playback_id_len: usize = 0,
    up_next_playback_id_buf: [64]u8 = @splat(0),
    // Skip Intro / Skip Recap state (per-kind masks survive same-session queue re-pushes)
    seg_consumed_mask: u8 = 0,
    seg_auto_fired_mask: u8 = 0,
    seg_retired_mask: u8 = 0,
    /// Latched playhead position when a resumed playback starts (`suppress_auto_skip = true`),
    /// so both startup OSD and late-arriving MKV chapters evaluate against the true resume point.
    seg_resume_origin_secs: ?f32 = null,
    seg_pill_tween: motion.Tween = motion.Tween.init(0.24, 0.16),
    seg_pill_kind: ?types.SegmentKind = null,
    seg_pill_visible_secs: f32 = 0.0,
    seg_pill_shown_secs: f32 = 0.0,
    seg_back_retire_guard_secs: f32 = 0.0,
    seg_press_flash_secs: f32 = 0.0,
    seg_press_kind: ?types.SegmentKind = null,
    seg_undo_active: bool = false,
    seg_undo_kind: ?types.SegmentKind = null,
    seg_undo_seq: u32 = 0,
    seg_undo_return_secs: f32 = 0.0,
    seg_undo_skip_end_secs: f32 = 0.0,
    seg_undo_remaining_secs: f32 = 0.0,
    seg_undo_tween: motion.Tween = motion.Tween.init(0.24, 0.16),
    seg_undo_visible_secs: f32 = 0.0,
    last_overlay_flags: u8 = 0,
    last_overlay_undo_kind: u8 = 0,
    last_overlay_consumed_mask: u8 = 0,
    last_overlay_undo_seq: u32 = 0,
    last_overlay_playback_id_buf: [64]u8 = @splat(0),
    last_overlay_playback_id_len: usize = 0,
    nav_sound: types.NavSound = .velvet_felt,
    /// Pending tile-navigation sound cue polled by the platform host once per frame (`off` = none).
    pending_nav_sound: types.NavSound = .off,
    subtitle_default: types.SubtitleDefaultMode = .on,
    subtitle_lang: types.SubtitleLanguagePref = .device_default,
    subtitle_style: types.SubtitleStyle = .minimal,
    subtitle_color: types.SubtitleColor = .white,
    subtitle_opacity: types.SubtitleOpacity = .default,
    subtitle_size: types.SubtitleSize = .default,
    subtitle_position: types.SubtitlePosition = .default,
    stream_styling: types.StreamStyling = .velvet,
    speaker_sfx_styling: bool = true,
    /// Translate foreign dialogue: Auto (true) layers Forced/companion translations over the
    /// chosen subtitle track; Off shows only the chosen track.
    sub_translate_foreign: bool = true,
    runtime: types.RuntimeInfo = .{},
    /// Brain release status (Settings › System › About). Survives settings pushes.
    service_status: types.ServiceStatus = .{},
    brain_update: types.BrainUpdate = .{},
    last_caption_safe_state: u8 = 0,
    last_caption_safe_bottom: i32 = 980,
    /// Latched key whose subsequent auto-repeats are ignored until a fresh (non-repeat) press arrives.
    repeat_latch: ?types.DpadAction = null,
    /// The Settings row whose Column 3 option ladder is currently open (guards against external row hiding).
    settings_options_row: ?types.SettingsRowId = null,

    // Outgoing JSON command queue for Kotlin/Platform host
    commands: std.ArrayList([:0]u8),
    trailer_dwelling: bool = false,

    pub fn init(allocator: std.mem.Allocator) AppState {
        var st = AppState{
            .allocator = allocator,
            .commands = .empty,
        };
        st.refreshLightsOutLabels();
        st.syncFocusTargets(true);
        return st;
    }

    pub fn deinit(self: *AppState) void {
        self.clearLibraryContinueRail();
        self.library_filter.reset(self.allocator);
        self.collection.clear(self.allocator);
        self.dropDetailExtras();
        self.household.deinit(self.allocator);
        if (self.home) |*h| h.deinit(self.allocator);
        self.home = null;
        self.clearFeed();
        if (self.discovery) |*d| d.deinit(self.allocator);
        self.discovery = null;
        if (self.detail_item) |*d| d.deinit(self.allocator);
        self.detail_item = null;
        self.resetDetailHistory();
        self.clearTrail();
        self.resetWallData();
        self.series.clear(self.allocator);
        self.mark_undo.clear(self.allocator);
        self.playback_queue.deinit(self.allocator);
        self.source_picker.deinit(self.allocator);
        self.pairing.deinit(self.allocator);
        self.playback.clearTracks(self.allocator);
        self.playback_info.deinit(self.allocator);
        for (self.commands.items) |cmd| {
            std.crypto.secureZero(u8, cmd);
            self.allocator.free(cmd);
        }
        self.commands.deinit(self.allocator);
    }

    pub fn setReducedMotion(self: *AppState, enabled: bool) void {
        self.reduced_motion = enabled;
        self.syncFocusTargets(enabled);
    }

    pub fn setSubtitleSettings(self: *AppState, style: []const u8, size: []const u8, stream_styling: []const u8) void {
        if (types.SubtitleStyle.fromWire(style)) |st| self.subtitle_style = st;
        if (types.SubtitleSize.fromWire(size)) |sz| self.subtitle_size = sz;
        if (types.StreamStyling.fromWire(stream_styling)) |sm| self.stream_styling = sm;
        self.clampSettingsIdx();
    }

    pub fn setNavSound(self: *AppState, wire: []const u8) void {
        if (types.NavSound.fromWire(wire)) |ns| self.nav_sound = ns;
    }

    /// Hydrates persisted settings and live device/Brain runtime info from the Android shell.
    pub fn setSettingsJson(self: *AppState, json_bytes: []const u8) !void {
        const patch = try json_parse.parseSettingsPatch(self.allocator, json_bytes);
        if (patch.audio_output) |v| self.audio_output = v;
        if (patch.resolved_audio_output) |v| self.runtime.resolved_audio_output = v;
        if (patch.volume_leveling) |v| self.volume_leveling_enabled = v;
        if (patch.match_frame_rate) |v| self.match_frame_rate = v;
        if (patch.frame_rate_delay_secs) |v| self.frame_rate_delay_secs = v;
        if (patch.audio_delay_ms) |v| self.audio_delay_ms = v;
        if (patch.owned_only) |v| self.owned_only = v;
        if (patch.audio_lang) |v| self.audio_lang = v;
        if (patch.nav_sound) |v| self.nav_sound = v;
        if (patch.seek_step) |v| self.seek_step = v;
        if (patch.instant_trailer) |v| self.instant_trailer_enabled = v;
        if (patch.trailer_sound) |v| self.trailer_sound_enabled = v;
        if (patch.auto_play_next) |v| self.auto_play_next_enabled = v;
        if (patch.skip_segments) |v| self.skip_segments_mode = v;
        if (patch.chapters_enabled) |v| self.setChaptersEnabled(v);
        if (patch.tray_hint_uses) |v| self.tray_hint_uses = v;
        if (patch.reduced_motion) |v| self.setReducedMotion(v);
        if (patch.default_felt) |v| self.setDefaultFeltDye(v, true);
        if (patch.adaptive_color) |v| self.setAdaptiveColor(v, true);
        if (patch.poster_size) |v| self.setPosterSize(v);
        if (patch.library_sort) |v| self.setLibrarySort(v);
        if (patch.hide_watched) |v| self.setHideWatched(v);
        if (patch.blur_unwatched_episodes) |v| self.blur_unwatched_episodes = v;
        if (patch.lights_out) |v| self.setLightsOut(v, false);
        if (patch.wrestling_enabled) |v| self.setWrestlingEnabled(v, false);

        if (patch.sub_default) |v| self.subtitle_default = v;
        if (patch.sub_lang) |v| self.subtitle_lang = v;
        if (patch.sub_style) |v| self.subtitle_style = v;
        if (patch.sub_color) |v| self.subtitle_color = v;
        if (patch.sub_opacity) |v| self.subtitle_opacity = v;
        if (patch.sub_size) |v| self.subtitle_size = v;
        if (patch.sub_position) |v| self.subtitle_position = v;
        if (patch.sub_stream_styling) |v| self.stream_styling = v;
        if (patch.sub_speaker_sfx) |v| self.speaker_sfx_styling = v;
        if (patch.sub_translate_foreign) |v| self.sub_translate_foreign = v;

        if (patch.has_runtime) {
            const prev_resolved = self.runtime.resolved_audio_output;
            self.runtime = patch.runtime;
            if (patch.resolved_audio_output == null) self.runtime.resolved_audio_output = prev_resolved;
        }
        self.clampSettingsIdx();
        self.syncCaptionSafeRect();
    }

    pub fn effectiveAudioOutput(self: *const AppState) types.AudioOutputSetting {
        if (self.audio_output == .auto) return self.runtime.resolved_audio_output;
        return self.audio_output;
    }

    /// Returns and clears the pending navigation sound cue (`.off` when silent).
    pub fn pollNavSound(self: *AppState) types.NavSound {
        const out = self.pending_nav_sound;
        self.pending_nav_sound = .off;
        return out;
    }

    fn emitNavSoundSetting(self: *AppState) void {
        var buf: [96]u8 = undefined;
        const msg = std.fmt.bufPrint(
            &buf,
            "{{\"cmd\":\"set_nav_sound\",\"sound\":\"{s}\"}}",
            .{self.nav_sound.wire()},
        ) catch return;
        self.pushCommand(msg);
        if (self.nav_sound != .off) {
            self.pending_nav_sound = self.nav_sound;
        }
    }

    /// Library sort is a device-level browse preference like Poster size: the shell stores it and
    /// hydrates it back through `library_sort` in the settings payload (#156).
    fn emitLibrarySort(self: *AppState) void {
        var buf: [64]u8 = undefined;
        const msg = std.fmt.bufPrint(
            &buf,
            "{{\"cmd\":\"set_library_sort\",\"sort\":\"{s}\"}}",
            .{self.library_sort.wire()},
        ) catch return;
        self.pushCommand(msg);
    }

    fn emitPlaybackSettings(self: *AppState) void {
        var buf: [640]u8 = undefined;
        const msg = std.fmt.bufPrint(
            &buf,
            "{{\"cmd\":\"set_playback_settings\",\"audio_output\":\"{s}\",\"volume_leveling\":{s},\"audio_lang\":\"{s}\",\"seek_step_secs\":{d},\"instant_trailer\":{s},\"trailer_sound\":{s},\"auto_play_next\":{s},\"skip_segments\":\"{s}\",\"reduced_motion\":{s},\"match_frame_rate\":{s},\"frame_rate_delay_secs\":{d},\"audio_delay_ms\":{d},\"owned_only\":{s},\"chapters_enabled\":{s},\"default_felt\":\"{s}\",\"adaptive_color\":{s},\"poster_size\":\"{s}\",\"hide_watched\":{s},\"blur_unwatched_episodes\":{s}}}",
            .{
                self.audio_output.wire(),
                if (self.volume_leveling_enabled) "true" else "false",
                self.audio_lang.wire(),
                self.seek_step.secs(),
                if (self.instant_trailer_enabled) "true" else "false",
                if (self.trailer_sound_enabled) "true" else "false",
                if (self.auto_play_next_enabled) "true" else "false",
                self.skip_segments_mode.wire(),
                if (self.reduced_motion) "true" else "false",
                if (self.match_frame_rate) "true" else "false",
                self.frame_rate_delay_secs,
                self.audio_delay_ms,
                if (self.owned_only) "true" else "false",
                if (self.chapters_enabled) "true" else "false",
                self.default_felt_dye.name(),
                if (self.adaptive_color) "true" else "false",
                self.poster_size.wire(),
                if (self.hide_watched) "true" else "false",
                if (self.blur_unwatched_episodes) "true" else "false",
            },
        ) catch return;
        self.pushCommand(msg);
    }

    fn emitSubtitleSettings(self: *AppState) void {
        var buf: [512]u8 = undefined;
        const msg = std.fmt.bufPrint(
            &buf,
            "{{\"cmd\":\"set_subtitle_settings\",\"style\":\"{s}\",\"color\":\"{s}\",\"size\":\"{s}\",\"stream_styling\":\"{s}\",\"reduced_motion\":{s},\"default_mode\":\"{s}\",\"lang\":\"{s}\",\"opacity\":\"{s}\",\"position\":\"{s}\",\"speaker_sfx\":{s},\"translate_foreign\":{s}}}",
            .{
                self.subtitle_style.wire(),
                self.subtitle_color.wire(),
                self.subtitle_size.wire(),
                self.stream_styling.wire(),
                if (self.reduced_motion) "true" else "false",
                self.subtitle_default.wire(),
                self.subtitle_lang.wire(),
                self.subtitle_opacity.wire(),
                self.subtitle_position.wire(),
                if (self.speaker_sfx_styling) "true" else "false",
                if (self.sub_translate_foreign) "true" else "false",
            },
        ) catch return;
        self.pushCommand(msg);
    }

    fn syncCaptionSafeRect(self: *AppState) void {
        const tray = self.playback.active and self.episode_tray.open;
        const modal = self.household.open() or self.source_picker.open or self.drawer.open or self.pairing.open or self.resume_prompt.open;
        const rail = self.playback_rail.open;
        const osd = self.isOsdVisible();
        const up_next = self.isUpNextVisible();
        const code: u8 = if (!self.playback.active)
            0
        else if (self.house_veil.on)
            6
        else if (modal)
            2
        else if (rail)
            3
        else if (tray)
            4
        else if (osd)
            1
        else if (up_next)
            5
        else
            0;
        const left: i32 = if (code == 3) 48 else 0;
        const right: i32 = if (code == 3) 1280 else 1920;
        const top: i32 = if (code == 0 or code == 3 or code == 4 or code == 6) 96 else 196;
        const bottom: i32 = switch (code) {
            0, 3, 6 => self.subtitle_position.restingBottomPx(),
            4 => 672,
            5 => 786,
            // Chaptered files lift OSD-open captions clear of the chapter pill (y 842..886).
            1 => if (self.chaptersUsable()) 830 else 868,
            else => 868,
        };
        if (code == self.last_caption_safe_state and bottom == self.last_caption_safe_bottom) return;
        self.last_caption_safe_state = code;
        self.last_caption_safe_bottom = bottom;

        const osd_visible = code != 0 and code != 6;
        // Modals and House Lights hide captions entirely.
        const hidden = code == 2 or code == 6;
        var buf: [192]u8 = undefined;
        const msg = std.fmt.bufPrint(
            &buf,
            "{{\"cmd\":\"caption_safe_rect\",\"left\":{d},\"top\":{d},\"right\":{d},\"bottom\":{d},\"osd_visible\":{s},\"hidden\":{s}}}",
            .{
                left,
                top,
                right,
                bottom,
                if (osd_visible) "true" else "false",
                if (hidden) "true" else "false",
            },
        ) catch return;
        self.pushCommand(msg);
    }

    /// Mirrors `GET /api/v1/system/update` from the shell. Fails silent: any malformed body
    /// clears the notice instead of keeping a stale one, and the error only reaches the log.
    pub fn setBrainUpdateJson(self: *AppState, json_bytes: []const u8) !void {
        self.brain_update = .{};
        self.brain_update = try json_parse.parseBrainUpdate(self.allocator, json_bytes);
    }

    pub fn setServiceStatusJson(self: *AppState, bytes: []const u8) void {
        self.service_status = @import("json_payloads.zig").parseServiceStatus(self.allocator, bytes) catch .{};
    }

    pub fn setPlaybackTracksJson(self: *AppState, json_bytes: []const u8) !void {
        var payload = try json_parse.parsePlaybackTracks(self.allocator, json_bytes);
        errdefer payload.deinit(self.allocator);

        self.playback.clearTracks(self.allocator);
        self.playback.setAudioLabel(payload.audio_label);
        self.playback.setSubtitleLabel(payload.subtitle_label);
        self.playback.setPreferredLangLabel(payload.preferred_lang_label);
        self.playback.setExternalMessage(payload.external_message);
        self.playback.tracks_hydrated = true;
        self.playback.text_disabled = payload.text_disabled;
        self.playback.active_is_bitmap = payload.active_is_bitmap;
        self.playback.unsupported_sub_count = payload.unsupported_sub_count;
        self.playback.has_preferred_sub = payload.has_preferred_sub;
        self.playback.external_status = payload.external_status;
        self.playback.sync_timing_available = payload.sync_available;
        self.playback.sync_timing_original = payload.sync_original;

        // Transfer ownership of slices directly into PlaybackState, freeing only top-level scratch strings.
        self.playback.subtitle_tracks = payload.subtitle_tracks;
        self.playback.audio_tracks = payload.audio_tracks;
        self.allocator.free(payload.audio_label);
        self.allocator.free(payload.subtitle_label);
        self.allocator.free(payload.preferred_lang_label);
        self.allocator.free(payload.external_message);

        if (!self.playback.has_preferred_sub and self.playback.subtitle_tracks.len > 0) {
            self.playback_rail.other_langs_expanded = true;
        }
        self.clampPlaybackRailSelection();
    }

    // =============================================================================
    // Playback info: chapters (Chapter Snap) + the Print (Wave 2A)
    // =============================================================================

    /// Replaces chapters + Print. An empty chapter list means the file has no chapters, so no
    /// chapter chrome (pill, control, ticks, list) appears anywhere and hops do nothing.
    pub fn setPlaybackInfoJson(self: *AppState, json_bytes: []const u8) !void {
        const next = try json_parse.parsePlaybackInfo(self.allocator, json_bytes);
        self.playback_info.deinit(self.allocator);
        self.playback_info = next;
        self.onChaptersChanged();
        self.syncCaptionSafeRect();
    }

    /// Playback stopped: chapters and Print go with it (the caller re-syncs the caption rect),
    /// and so does the video geometry (the next title reports its own).
    fn clearPlaybackInfo(self: *AppState) void {
        self.playback_info.deinit(self.allocator);
        self.playback_info = .{};
        self.onChaptersChanged();
        self.playback.video_aspect = 0.0;
        self.playback.video_fit = .fit;
    }

    // =============================================================================
    // Picture: Fit / Fill for non-16:9 video (Projectionist Rail › Picture)
    // =============================================================================

    /// More than 4% away from 16:9 (2.39:1 scope, 1.85:1 flat, 4:3): Fit / Fill is a real choice.
    pub fn videoZoomable(self: *const AppState) bool {
        const a = self.playback.video_aspect;
        if (!(a > 0.0)) return false;
        const wide: f32 = 16.0 / 9.0;
        return @abs(a - wide) / wide > 0.04;
    }

    /// `nativeSetVideoGeometryJson`: the shell's measured aspect and the Fit / Fill it applied.
    /// Kept apart from playback info so a geometry change never clobbers chapters.
    pub fn setVideoGeometryJson(self: *AppState, json_bytes: []const u8) !void {
        const g = try json_parse.parseVideoGeometry(self.allocator, json_bytes);
        if (g.aspect) |a| self.playback.video_aspect = a;
        if (g.fit) |f| self.playback.video_fit = f;
        if (!self.videoZoomable() and self.playback_rail.open and !self.playback_rail.chapters and self.playback_rail.tab == .picture) {
            self.setPlaybackRailTab(.style);
        }
    }

    /// Picks Fit or Fill; the shell applies it and remembers it for this film / series.
    pub fn setVideoFit(self: *AppState, fit: types.VideoFit) void {
        if (self.playback.video_fit == fit) return;
        self.playback.video_fit = fit;
        var buf: [64]u8 = undefined;
        const msg = std.fmt.bufPrint(&buf, "{{\"cmd\":\"set_video_fit\",\"mode\":\"{s}\"}}", .{fit.wire()}) catch return;
        self.pushCommand(msg);
    }

    /// Whether rail tab `tab` is offered right now.
    pub fn railTabAvailable(self: *const AppState, tab: types.PlaybackRailTab) bool {
        return tab != .picture or self.videoZoomable();
    }

    fn onChaptersChanged(self: *AppState) void {
        if (!self.chaptersUsable()) {
            if (self.playback.osd_control == .chapters) self.playback.osd_control = .audio;
            if (self.playback_rail.open and self.playback_rail.chapters) self.closePlaybackRail();
        } else if (self.playback_rail.open and self.playback_rail.chapters) {
            self.clampPlaybackRailSelection();
        }
    }

    /// Applies Settings › Playback › Chapters. Turning it off mid-playback drops any armed
    /// Chapter Snap / hold detent, retires the Chapters control and closes an open Chapters rail;
    /// skip segments and Up Next are untouched.
    pub fn setChaptersEnabled(self: *AppState, enabled: bool) void {
        if (self.chapters_enabled == enabled) return;
        self.chapters_enabled = enabled;
        if (!enabled) {
            self.playback.skip_snap_secs = null;
            self.playback.skip_snap_chapter = null;
            self.playback.scrub_detent_secs = 0.0;
            self.playback.scrub_detent_dir = 0;
            self.playback.scrub_detent_chapter = null;
        } else {
            self.recomputeSkipSnap();
        }
        self.onChaptersChanged();
        self.syncCaptionSafeRect();
    }

    pub fn chapters(self: *const AppState) []const types.PlaybackChapter {
        return self.playback_info.chapters;
    }

    /// Chapter chrome and hops need at least two chapters on a real (>= 2 min) title.
    pub fn chaptersUsable(self: *const AppState) bool {
        if (!self.chapters_enabled) return false;
        return self.playback_info.chapters.len >= 2 and self.playback.dur_secs >= 120.0;
    }

    /// Chapter Snap applies only to real, sparse chapters (see `CHAPTER_SNAP_*`).
    pub fn chapterSnapEnabled(self: *const AppState) bool {
        if (!self.chaptersUsable()) return false;
        const n = self.playback_info.chapters.len;
        if (n > CHAPTER_SNAP_MAX_CHAPTERS) return false;
        return self.playback.dur_secs / @as(f32, @floatFromInt(n)) >= CHAPTER_SNAP_MIN_AVG_SECS;
    }

    /// The chapter start a tap jump snaps to, or null. `delta` is the signed rung jump from
    /// `anchor`; the target must sit beyond the anchor in the jump's direction by at least one
    /// seek step, within the window around `anchor + delta`, and before the credits tail.
    pub fn chapterSnapTarget(self: *const AppState, anchor: f32, step_idx: i32) ?usize {
        if (!self.chapterSnapEnabled()) return null;
        if (@abs(step_idx) < CHAPTER_SNAP_FIRST_STEP) return null;
        const delta: f32 = @floatFromInt(self.seek_step.tapDeltaSecs(step_idx));
        if (delta == 0.0) return null;
        const raw = anchor + delta;
        const window = std.math.clamp(CHAPTER_SNAP_WINDOW_FRAC * @abs(delta), CHAPTER_SNAP_WINDOW_MIN_SECS, CHAPTER_SNAP_WINDOW_MAX_SECS);
        const min_gap: f32 = @floatFromInt(self.seek_step.secs());
        const max_pos = CHAPTER_SNAP_MAX_FRAC * self.playback.dur_secs;
        var best: ?usize = null;
        var best_d: f32 = std.math.inf(f32);
        for (self.playback_info.chapters, 0..) |c, i| {
            const st = c.start_secs;
            if (st > max_pos) continue;
            if (delta > 0.0) {
                if (st < anchor + min_gap) continue;
            } else {
                if (st > anchor - min_gap) continue;
            }
            const d = @abs(st - raw);
            if (d > window) continue;
            if (d < best_d) {
                best_d = d;
                best = i;
            }
        }
        return best;
    }

    /// The first chapter start a hold step from `base` to `target` crosses (direction `dir`).
    fn chapterCrossed(self: *const AppState, base: f32, target: f32, dir: i8) ?usize {
        if (!self.chapterSnapEnabled()) return null;
        const max_pos = CHAPTER_SNAP_MAX_FRAC * self.playback.dur_secs;
        const list = self.playback_info.chapters;
        if (dir > 0) {
            for (list, 0..) |c, i| {
                if (c.start_secs > max_pos) break;
                if (c.start_secs > base + CHAPTER_POS_TOLERANCE_SECS and c.start_secs <= target) return i;
            }
        } else {
            var i = list.len;
            while (i > 0) {
                i -= 1;
                const st = list[i].start_secs;
                if (st > max_pos) continue;
                if (st < base - CHAPTER_POS_TOLERANCE_SECS and st >= target) return i;
            }
        }
        return null;
    }

    /// The chapter the scrub is magnetized to right now (pending tap snap or hold detent).
    pub fn chapterSnapHot(self: *const AppState) ?usize {
        if (self.playback.skip_active) {
            if (self.playback.skip_snap_chapter) |c| return c;
            return null;
        }
        if (self.playback.scrub_detent_secs > 0.0) {
            if (self.playback.scrub_detent_chapter) |c| return c;
        }
        return null;
    }

    /// Normalized position of the magnetized chapter's tick (0 = none) for the scrub bar.
    pub fn chapterSnapHotFraction(self: *const AppState) f32 {
        const idx = self.chapterSnapHot() orelse return 0.0;
        const list = self.playback_info.chapters;
        if (idx >= list.len or self.playback.dur_secs <= 0.0) return 0.0;
        return std.math.clamp(list[idx].start_secs / self.playback.dur_secs, 0.0, 1.0);
    }

    /// Skip-badge chapter label: `Ch 4 · The Water of Life`, or `Ch 4` for an untitled chapter.
    pub fn chapterSnapLabel(self: *const AppState, idx: usize, buf: []u8) []const u8 {
        const list = self.playback_info.chapters;
        if (idx >= list.len) return "";
        if (list[idx].title.len > 0) return std.fmt.bufPrint(buf, "Ch {d} · {s}", .{ idx + 1, list[idx].title }) catch std.fmt.bufPrint(buf, "Ch {d}", .{idx + 1}) catch "";
        return std.fmt.bufPrint(buf, "Ch {d}", .{idx + 1}) catch "";
    }

    fn recomputeSkipSnap(self: *AppState) void {
        self.playback.skip_snap_secs = null;
        self.playback.skip_snap_chapter = null;
        if (!self.playback.skip_active) return;
        const idx = self.chapterSnapTarget(self.playback.skip_anchor_secs, self.playback.skip_step_idx) orelse return;
        self.playback.skip_snap_secs = self.playback_info.chapters[idx].start_secs;
        self.playback.skip_snap_chapter = @intCast(idx);
    }

    /// Index of the chapter containing `secs`, or null when `secs` is before the first chapter.
    pub fn chapterIndexAt(self: *const AppState, secs: f32) ?usize {
        const list = self.playback_info.chapters;
        if (list.len == 0) return null;
        if (secs + CHAPTER_POS_TOLERANCE_SECS < list[0].start_secs) return null;
        var idx: usize = 0;
        for (list, 0..) |c, i| {
            if (c.start_secs <= secs + CHAPTER_POS_TOLERANCE_SECS) idx = i else break;
        }
        return idx;
    }

    /// Chapter under the (pending) scrub thumb: tap preview target, seek settle target, or position.
    pub fn currentChapterIndex(self: *const AppState) usize {
        return self.chapterIndexAt(self.playback.displayPosSecs(self.seek_step)) orelse 0;
    }

    /// Pill / control name: the clamped named title, else "Chapter 7 of 24".
    pub fn chapterPillLabel(self: *const AppState, idx: usize, buf: []u8) []const u8 {
        const list = self.playback_info.chapters;
        if (idx < list.len and list[idx].title.len > 0) return list[idx].title;
        return std.fmt.bufPrint(buf, "Chapter {d} of {d}", .{ idx + 1, list.len }) catch "";
    }

    /// List row name: the clamped named title, else "Chapter 7".
    pub fn chapterListLabel(self: *const AppState, idx: usize, buf: []u8) []const u8 {
        const list = self.playback_info.chapters;
        if (idx < list.len and list[idx].title.len > 0) return list[idx].title;
        return std.fmt.bufPrint(buf, "Chapter {d}", .{idx + 1}) catch "";
    }

    /// Scrub-bar ticks as normalized fractions: playback-info chapters when the file has 2..16,
    /// otherwise the episodic queue's ticks exactly as before. None for > 16 chapters.
    pub fn scrubTicks(self: *const AppState, out: *[types.MAX_CHAPTER_TICKS]f32) usize {
        @memset(out, 0.0);
        if (!self.chapters_enabled) return 0;
        if (self.playback.dur_secs < 120.0) return 0;
        const list = self.playback_info.chapters;
        if (list.len >= 2) {
            if (list.len > types.MAX_CHAPTER_TICKS) return 0;
            var n: usize = 0;
            for (list) |c| {
                const u = c.start_secs / self.playback.dur_secs;
                if (u < 0.02 or u > 0.98) continue;
                out[n] = u;
                n += 1;
            }
            return n;
        }
        const q = if (self.playback_queue.payload) |*p| p else return 0;
        if (!q.active) return 0;
        const ticks = q.activeTicks();
        for (ticks, 0..) |u, i| out[i] = u;
        return ticks.len;
    }

    fn nextChapterTarget(self: *const AppState, base: f32) ?f32 {
        const list = self.playback_info.chapters;
        const next_idx: usize = if (self.chapterIndexAt(base)) |c| c + 1 else 0;
        if (next_idx >= list.len) return null;
        const target = list[next_idx].start_secs;
        if (self.playback.dur_secs > 0.0 and target >= self.playback.dur_secs) return null;
        return target;
    }

    fn prevChapterTarget(self: *const AppState, base: f32) f32 {
        const list = self.playback_info.chapters;
        const cur = self.chapterIndexAt(base) orelse return 0.0;
        if (base - list[cur].start_secs > CHAPTER_PREV_RESTART_SECS) return list[cur].start_secs;
        return if (cur > 0) list[cur - 1].start_secs else 0.0;
    }

    /// MediaNext / MediaPrev (contract §3): commits any pending tap-skip, then seeks to the
    /// neighbouring chapter start computed from the pending target, waking the OSD on scrub.
    /// Next in the last chapter only lands the pending tap. Tap/hold seek math is untouched;
    /// with no chapters this is a no-op.
    fn chapterHop(self: *AppState, dir: i8) void {
        if (!self.playback.active or !self.chaptersUsable()) return;
        const base = self.playback.displayPosSecs(self.seek_step);
        const target_or_end: ?f32 = if (dir > 0) self.nextChapterTarget(base) else self.prevChapterTarget(base);
        self.commitPendingSkip(false);
        const target_raw = target_or_end orelse {
            self.syncPlaybackOverlayState();
            return;
        };
        self.playback.skip_linger_secs = 0.0;
        if (self.playback_rail.open) self.closePlaybackRail();
        if (self.episode_tray.open) self.closeEpisodeTrayEx(false);
        self.focus_zone = .playback_osd;
        self.playback.osd_control = .scrub;
        self.wakeOsd();
        const target = self.playback.clampPos(target_raw);
        self.emitAbsoluteSeek3(target, null);
        self.rearmSegmentsOnUserSeek(target);
        self.syncUpNextVisibility(false);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    // =============================================================================
    // House Lights (Fable §1) + Credit Dark (Fable §2)
    // =============================================================================

    pub fn houseLightsLit(self: *const AppState) bool {
        return self.house_veil.on;
    }

    /// Paused, quiet, and nothing else on screen that House Lights must never cover.
    fn houseLightsEligible(self: *const AppState) bool {
        return self.playback.active and self.playback.paused and
            !self.playback.skip_active and self.playback.skip_linger_secs <= 0.0 and
            self.playback.seek_settle_secs <= 0.0 and
            !self.playback_rail.open and !self.episode_tray.open and
            !self.household.open() and !self.source_picker.open and !self.resume_prompt.open and !self.pairing.open and
            !self.post_episode.active and !self.osd_resume_pending and !self.playback_stop_pending;
    }

    fn lightHouseLights(self: *AppState) void {
        self.house_veil.set(true);
        self.house_text.set(true);
        self.house_chrome.set(true);
        self.house_drift_secs = 0.0;
        self.syncCaptionSafeRect();
    }

    /// Lifts the veil (180 ms ease-out; 80 ms reduced motion) and restarts the idle timer.
    fn liftHouseLights(self: *AppState) void {
        self.house_idle_secs = 0.0;
        if (!self.house_veil.on) return;
        self.house_veil.set(false);
        self.house_text.set(false);
        self.house_chrome.set(false);
        self.syncCaptionSafeRect();
    }

    fn resetHouseLights(self: *AppState) void {
        self.house_idle_secs = 0.0;
        self.house_drift_secs = 0.0;
        self.house_veil.snap(false);
        self.house_text.snap(false);
        self.house_chrome.snap(false);
    }

    /// Keys while House Lights is lit. Play/Pause and OK resume on the scrub bar; Back lifts to
    /// the paused OSD; Up/Down and media keys only lift, and their repeats are swallowed until
    /// release. Left/Right and FF/RW never come here: they lift and seek on the same press
    /// (see [dispatchDpad] and [onSeekInput]), so scanning is never lost behind the veil.
    fn handleHouseLightsKey(self: *AppState, action: types.DpadAction) void {
        switch (action) {
            .select, .play_pause => {
                self.wakeOsd();
                self.focus_zone = .playback_osd;
                self.playback.osd_control = .scrub;
                self.playback.paused = false;
                self.pushCommand("{\"cmd\":\"playback_play\"}");
                self.repeat_latch = action;
            },
            .back => self.wakeOsd(),
            else => {
                self.wakeOsd();
                self.repeat_latch = action;
            },
        }
        self.syncUpNextVisibility(false);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    fn creditDarkWanted(self: *const AppState) bool {
        if (!self.up_next_tween.open or !self.isUpNextVisible()) return false;
        const q = if (self.playback_queue.payload) |*p| p else return false;
        return q.credits_exact and !q.suppress_up_next;
    }

    // =============================================================================
    // Inbound data
    // =============================================================================

    /// A Home from the Brain.
    pub fn setHomeJson(self: *AppState, json_bytes: []const u8) !void {
        return self.setHomeJsonWithOrigin(json_bytes, false);
    }

    /// `cached` says the shell saved this Home earlier: the landing it picks holds only until the live one.
    pub fn setHomeJsonWithOrigin(self: *AppState, json_bytes: []const u8, cached: bool) !void {
        const next = try json_parse.parseHomeSnapshot(self.allocator, json_bytes);
        var focused_id_buf: [256]u8 = undefined;
        var focused_id: []const u8 = "";
        const prev_focused_idx = self.focused_item_idx;
        const home_tab = self.tab;
        const was_cw = self.isContinueWatchingTab();
        if (self.section.isBrowsable() and self.section != .saved and
            (was_cw or home_tab == .newly_ready))
        {
            if (self.activeRail()) |rail| {
                if (home_tab == .newly_ready or isContinueWatchingRail(rail)) {
                    if (self.focusedItem()) |item| {
                        if (item.id.len <= focused_id_buf.len) {
                            @memcpy(focused_id_buf[0..item.id.len], item.id);
                            focused_id = focused_id_buf[0..item.id.len];
                        }
                    }
                }
            }
        }
        if (self.home) |*old| old.deinit(self.allocator);
        self.home = next;
        self.rebuildLibraryContinueRail();
        if (self.tab == .newly_ready and self.readyRail() == null) {
            self.tab = .continue_watching;
            self.focused_item_idx = 0;
        }

        // A lead "search" rail means fresh results (typed on-screen or from the Phone Remote).
        if (self.home) |*h| {
            if (h.rails.len > 0 and std.mem.eql(u8, h.rails[0].id, "search")) {
                const rail_title = h.rails[0].title;
                const prefix = "Search: ";
                var from_remote = false;
                if (std.mem.startsWith(u8, rail_title, prefix)) {
                    const remote_q = std.mem.trim(u8, rail_title[prefix.len..], " ");
                    const local_q = std.mem.trim(u8, self.searchQuery(), " ");
                    if (!std.mem.eql(u8, remote_q, local_q)) {
                        self.setSearchQueryRaw(remote_q);
                        from_remote = true;
                    }
                }
                // Only a phone-typed query navigates; a late reply to our own on-screen query must not
                // drag the viewer back to Search after they left it.
                if (from_remote and self.screen_mode == .browse and !self.playback.active and !self.source_picker.open and self.section != .search) {
                    self.closeHousehold();
                    if (self.pairing.open) self.closePairingModal();
                    if (self.resume_prompt.open) self.closeResumePrompt();
                    self.resetLibraryFilters();
                    self.section = .search;
                    self.drawer.set(false, self.reduced_motion);
                    self.focus_zone = .search_keyboard;
                    self.focused_item_idx = 0;
                }
            }
        }
        const settling = !self.live_home_loaded;
        self.initial_home_loaded = true;
        if (!cached) self.live_home_loaded = true;
        if (self.maybeApplyLibraryLanding(settling) or (settling and self.maybeApplyContinueLanding())) {
            // A landing starts at the first card, wherever the one a saved Home had there is now.
            if (focused_id.len > 0) {
                const same = if (self.focusedItem()) |item| mediaIdsMatch(item.id, focused_id) else false;
                if (!same) self.onFocusedCardMoved();
            }
            focused_id = "";
        }
        self.clampSelection();
        var reanchored_shift = false;
        if (focused_id.len > 0 and (self.isContinueWatchingTab() or self.tab == home_tab)) {
            if (self.activeRail()) |rail| {
                if (home_tab == .newly_ready or isContinueWatchingRail(rail)) {
                    for (rail.items, 0..) |item, idx| {
                        if (mediaIdsMatch(item.id, focused_id)) {
                            if (idx != prev_focused_idx) reanchored_shift = true;
                            self.focused_item_idx = idx;
                            break;
                        }
                    }
                }
            }
        }
        self.ensureValidBrowseFocus();
        if (self.section == .search and self.focus_zone == .search_results and self.gridCount() == 0) {
            // Results replaced: leave an emptied results grid.
            self.focus_zone = .search_keyboard;
        }
        self.syncFocusTargets(reanchored_shift);
        if (self.section == .search) {
            self.snapGridScroll();
        }
    }

    pub fn pendingFeedKey(self: *const AppState) []const u8 {
        return self.pending_feed_key_buf[0..self.pending_feed_key_len];
    }

    /// True while a page request for the feed the viewer is looking at is still in flight.
    pub fn feedPendingForCurrent(self: *const AppState) bool {
        if (!self.feed_loading) return false;
        var want_buf: [FEED_KEY_BYTES]u8 = undefined;
        const want = self.desiredFeedKey(&want_buf);
        return want.len > 0 and std.mem.eql(u8, want, self.pendingFeedKey());
    }

    /// Shell reported (or timed out) a failed feed request: release paging so the next move can retry.
    pub fn onFeedFailed(self: *AppState) void {
        const replacing = self.feed_loading and self.pending_feed_replaces;
        self.feed_loading = false;
        self.feed_loading_secs = 0.0;
        self.pending_feed_key_len = 0;
        self.feed_failed = true;
        if (replacing) self.dropUnfilteredWall();
        self.syncBackdrop(false);
    }

    /// The page that was to replace a filtered Library wall never came. What stands there may not
    /// match the filters on the pill, so it goes and the failure shows.
    fn dropUnfilteredWall(self: *AppState) void {
        const feed = self.feed orelse return;
        if (!self.library_filter.active() or !std.mem.startsWith(u8, feed.id, "library:")) return;
        self.clearFeed();
        self.feed_has_more = false;
        if (self.section != .library) return;
        if (self.screen_mode != .browse) {
            self.browse_feed_stale = true;
            return;
        }
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    /// A shell's answer to the `load_feed` that carried `gen`. An answer can be queued before the
    /// shell has seen the request that replaced it, so only the engine can tell that it is late.
    pub fn answerFeed(self: *AppState, json_bytes: []const u8, append: bool, gen: u32) !void {
        if (gen == self.feed_gen) try self.setFeedJson(json_bytes, append);
    }

    pub fn failFeed(self: *AppState, gen: u32) void {
        if (gen == self.feed_gen) self.onFeedFailed();
    }

    /// Whatever the shell still answers is for nobody.
    fn abandonFeedRequest(self: *AppState) void {
        self.feed_gen +%= 1;
        self.feed_loading = false;
        self.feed_loading_secs = 0.0;
        self.pending_feed_key_len = 0;
        self.feed_failed = false;
    }

    fn clearFeed(self: *AppState) void {
        self.feed_ids.deinit(self.allocator);
        self.feed_ids = .empty;
        if (self.feed) |*f| f.deinit(self.allocator);
        self.feed = null;
    }

    /// `velvet_proto::FeedPageResponse` — replaces (append=false) or extends (append=true) the active feed.
    /// Shells go through `answerFeed`.
    pub fn setFeedJson(self: *AppState, json_bytes: []const u8, append: bool) !void {
        var page = json_parse.parseFeedPage(self.allocator, json_bytes) catch |err| {
            // Empty / error body: never leave paging deadlocked behind `feed_loading`.
            self.onFeedFailed();
            return err;
        };
        var page_owned = true;
        defer if (page_owned) page.deinit(self.allocator);

        // Any reply for the request in flight completes it, even if the viewer has moved to another tab.
        if (self.feed_loading and std.mem.eql(u8, page.feed, self.pendingFeedKey())) {
            self.feed_loading = false;
            self.feed_loading_secs = 0.0;
            self.pending_feed_key_len = 0;
        }

        var want_buf: [FEED_KEY_BYTES]u8 = undefined;
        const want = self.desiredFeedKey(&want_buf);
        if (want.len == 0 or !std.mem.eql(u8, page.feed, want)) return; // stale page for another tab/section
        self.feed_failed = false;
        const hide = self.hidesWatchedIn(page.feed);

        if (append) {
            const feed: *types.HomeRail = if (self.feed) |*f| f else return;
            if (!std.mem.eql(u8, feed.id, page.feed)) return;
            if ((self.history_spliced_dirty and std.mem.startsWith(u8, feed.id, "history_")) or
                (self.saved_spliced_dirty and std.mem.startsWith(u8, feed.id, "saved_")))
            {
                // A local removal shifted offsets while this append was in flight; drop the
                // offset-shifted page and reload from page 1 so no title is skipped.
                self.feed_loading = false;
                self.requestFeed(1, false);
                return;
            }
            // Reserve both buffers before borrowing any page IDs. A failed growth
            // leaves the previous feed intact and the entire page owned by the caller.
            try self.feed_ids.ensureUnusedCapacity(self.allocator, @intCast(page.items.len));
            var list = std.ArrayList(types.MediaItem).fromOwnedSlice(feed.allocatedItems());
            list.items.len = feed.items.len;
            try list.ensureUnusedCapacity(self.allocator, page.items.len);
            const dropped = self.mergeFeedItems(&list, page.items, hide);
            feed.items = list.items;
            feed.items_capacity = list.capacity;
            self.allocator.free(page.items);
            page.items = &.{};
            self.feed_page = @max(self.feed_page, page.page);
            self.feed_has_more = page.has_more;
            self.feed_loading = false;
            self.syncSavedArrivalFlags();
            if (self.returnToLibraryPlace()) {
                self.syncFocusTargets(false);
                self.snapGridScroll();
            }
            if (dropped) self.topUpThinFeed();
            return;
        }

        var ids: std.StringHashMapUnmanaged(void) = .empty;
        try ids.ensureUnusedCapacity(self.allocator, @intCast(page.items.len));
        self.clearFeed();
        self.feed_ids = ids;
        // Compact the first page directly into its own allocation.
        var list = std.ArrayList(types.MediaItem).initBuffer(page.items);
        const dropped = self.mergeFeedItems(&list, page.items, hide);
        self.feed = .{
            .id = page.feed,
            .section = page.section,
            .title = page.title,
            .card_style = .poster,
            .items = list.items,
            .items_capacity = list.capacity,
        };
        page_owned = false;
        self.feed_page = page.page;
        self.feed_has_more = page.has_more;
        self.feed_loading = false;
        self.history_spliced_dirty = false;
        self.saved_spliced_dirty = false;
        self.syncSavedArrivalFlags();
        if (self.library_only and self.section == .library and !self.user_navigated and
            self.screen_mode == .browse and !self.drawer.open and
            !self.playback.active and !self.source_picker.open and !self.pairing.open and !self.resume_prompt.open and
            self.focus_zone == .top_tabs and !self.libraryControlFocused() and self.gridCount() > 0)
        {
            self.focus_zone = .content_grid;
        }
        _ = self.returnToLibraryPlace();
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
        if (dropped) self.topUpThinFeed();
        self.snapGridScroll(); // dataset replaced: never animate from a deep scroll into a short grid
    }

    fn matchesArrivalUpNext(arrival: *const personal.RadarItem, next: types.UpNextRef) bool {
        if (arrival.season) |sn| {
            if (next.season != sn) return false;
        }
        if (arrival.episode) |ep| {
            if (next.episode != ep) return false;
        }
        return true;
    }

    fn syncSavedArrivalFlags(self: *AppState) void {
        const feed = if (self.feed) |*f| f else return;
        if (!std.mem.startsWith(u8, feed.id, "saved_")) return;
        for (feed.items) |*item| {
            if (!item.isEpisodic()) continue;
            const arrival = self.household.arrivalFor(item.id) orelse {
                item.newly_ready_episode = false;
                continue;
            };
            const is_arrival = arrival.newly_ready and if (item.up_next) |next| matchesArrivalUpNext(arrival, next) else false;
            if (is_arrival) {
                item.newly_ready_episode = true;
                item.setProgress(item.progress);
            } else {
                item.newly_ready_episode = false;
            }
        }
    }

    /// Whether Settings › Hide watched applies to `feed_id`: browse feeds only, never the
    /// History, Saved, or Radar lists (Continue Watching is a Home rail, not a feed).
    pub fn hidesWatchedIn(self: *const AppState, feed_id: []const u8) bool {
        return self.hide_watched and
            !std.mem.startsWith(u8, feed_id, "history_") and
            !std.mem.startsWith(u8, feed_id, "saved_") and
            !std.mem.startsWith(u8, feed_id, "radar_") and
            !std.mem.startsWith(u8, feed_id, "library:");
    }

    /// The destination may start at the beginning of the incoming page. Each
    /// write then lands at or before the current read position.
    fn mergeFeedItems(self: *AppState, list: *std.ArrayList(types.MediaItem), items: []types.MediaItem, hide: bool) bool {
        var dropped = false;
        for (items) |*it| {
            if ((hide and it.watched) or self.feed_ids.getOrPutAssumeCapacity(it.id).found_existing) {
                it.deinit(self.allocator);
                dropped = true;
            } else {
                list.appendAssumeCapacity(it.*);
            }
        }
        return dropped;
    }

    /// Filtering watched titles or duplicates can leave a page too short to scroll into the next one: keep
    /// paging until the grid holds a few rows (or the feed runs out).
    fn topUpThinFeed(self: *AppState) void {
        if (!self.isFeedActive() or !self.feed_has_more or self.feedPendingForCurrent()) return;
        if (self.gridCount() >= self.gridColumns() * 3) return;
        self.requestFeed(self.feed_page + 1, true);
    }

    pub fn setPosterSize(self: *AppState, size: types.PosterSize) void {
        if (self.poster_size == size) return;
        self.poster_size = size;
        self.grid_scroll_y.snap(self.gridScrollTarget());
        if (self.screen_mode == .connection_wall) {
            self.syncFocusTargets(true);
        }
    }

    pub fn isQueueEpisodeWatched(self: *const AppState, unit: types.UnitRef) bool {
        const q = if (self.playback_queue.payload) |*p| p else return false;
        for (q.episodes) |*ep| {
            if (ep.unit().eql(unit)) return ep.isWatched();
        }
        return false;
    }

    pub fn setHideWatched(self: *AppState, enabled: bool) void {
        if (self.hide_watched == enabled) return;
        self.hide_watched = enabled;
        const f = &(self.feed orelse return);
        if (std.mem.startsWith(u8, f.id, "history_") or
            std.mem.startsWith(u8, f.id, "saved_") or
            std.mem.startsWith(u8, f.id, "library:")) return;
        // On screen: refetch now. Otherwise drop the cached wall, since every way back
        // (tab switch, section change, leaving Details) reuses a feed whose id still matches.
        if (self.screen_mode == .browse and self.isFeedActive()) {
            self.requestFeed(1, false);
        } else {
            self.clearFeed();
            self.feed_has_more = false;
            self.browse_feed_stale = true;
        }
    }

    pub fn setDiscoveryJson(self: *AppState, json_bytes: []const u8) !void {
        var old_key_buf: [FEED_KEY_BYTES]u8 = undefined;
        const old_key = self.desiredFeedKey(&old_key_buf);
        const old_key_len = old_key.len;
        var old_key_copy: [FEED_KEY_BYTES]u8 = undefined;
        @memcpy(old_key_copy[0..old_key_len], old_key);
        // Addon shelves arrive one addon at a time, so a list is remembered by its id, not its place.
        var list_id_buf: [FEED_KEY_BYTES]u8 = undefined;
        const list_cat = if (self.section == .library) null else self.categoryAt(.lists, self.list_idx);
        const list_id = if (list_cat) |cat| blk: {
            const n = @min(cat.id.len, list_id_buf.len);
            @memcpy(list_id_buf[0..n], cat.id[0..n]);
            break :blk list_id_buf[0..n];
        } else "";
        const list_section = self.section;
        const cat = try json_parse.parseDiscovery(self.allocator, json_bytes);
        const prev_sections = self.drawerSections();
        const on_profiles = self.household.available() and self.drawer_idx == prev_sections.len;
        const keep_sec = if (!on_profiles and prev_sections.len > 0) prev_sections[@min(self.drawer_idx, prev_sections.len - 1)] else self.section;
        const had_discovery = self.discovery != null;
        const was_library_enabled = self.library_enabled;
        const prev_lib_tab = self.activeLibraryTab().scope();
        const prev_lib_scope = self.libraryScope();
        // After watching, whatever goes by the watch state has been asked for again already.
        const same_titles = cat.after_watching and if (self.discovery) |*old| old.library.sameTabs(&cat.library) else false;
        if (self.discovery) |*old| old.deinit(self.allocator);
        self.discovery = cat;
        const lib = self.discovery.?.library;
        self.library_enabled = lib.enabled;
        self.library_only = lib.enabled and lib.library_only;
        self.library_has_movies = lib.has_movies;
        self.library_has_tv = lib.has_tv;
        self.library_has_anime = lib.has_anime;
        if (was_library_enabled and !self.library_enabled and self.section == .library) {
            self.section = .movies;
            self.library_tab_idx = 0;
            self.resetLibraryFilters();
            self.focused_item_idx = 0;
            if (self.tab != .continue_watching and self.tab != .newly_ready) self.requestFeed(1, false);
        } else if (self.section == .library) {
            self.reanchorLibraryTab(prev_lib_tab);
            self.settleLibraryShelf();
            if (!self.hasLibrarySortControl()) {
                self.blurLibraryControls();
                self.closeLibraryFilters();
            }
            const tab = self.libraryScope();
            const tab_changed = !library_filter.Scope.eql(tab, prev_lib_scope);
            if (tab_changed) {
                self.focused_item_idx = 0;
                self.library_return = null;
            }
            if (tab != null and (tab_changed or (had_discovery and !same_titles))) {
                if (self.screen_mode == .browse) {
                    const returning = self.returningToLibraryPlace();
                    self.requestFeed(1, false);
                    if (returning) self.followLibraryPlace();
                } else {
                    self.clearFeed();
                    self.feed_has_more = false;
                    self.browse_feed_stale = true;
                }
                // What the viewer may see can have changed, and with it what there is to filter by.
                self.requestLibraryFacets();
            } else if (tab == null) {
                self.onLibraryFacetsFailed();
            }
        }
        // An open folder may hold what this viewer may no longer see, or be gone. So may extras. The
        // first catalog brings the Library, and a title opened from a cached Home asks for its extras now.
        if (!same_titles and !self.playback.active and (had_discovery or self.screen_mode != .collection)) self.refreshClips();
        if (was_library_enabled != self.library_enabled and self.drawer.open) {
            self.drawer_idx = if (on_profiles) self.drawerSections().len else self.drawerIndexOf(keep_sec);
        }
        self.genre_idx = @min(self.genre_idx, self.categoryCount(.genres) -| 1);
        self.list_idx = @min(self.list_idx, self.categoryCount(.lists) -| 1);
        if (self.section == list_section) self.reanchorList(list_id);
        self.trending_strip_idx = @min(self.trending_strip_idx, self.categoryCount(.trending) -| 1);
        self.popular_strip_idx = @min(self.popular_strip_idx, self.categoryCount(.popular) -| 1);
        _ = self.maybeApplyLibraryLanding(false);
        if (self.screen_mode == .browse and self.section.isBrowsable()) self.ensureValidBrowseFocus();
        // When a tab promotion (Anime This Season / Studios, Movies Studios, Series Networks)
        // arrives or leaves asynchronously after mount, or the selected list is gone, refresh the
        // active feed if its key changed: now on Browse, or on the way back when Details / Seasons
        // covers it.
        if (self.section.isBrowsable() and (self.tab == .trending or self.tab == .popular or self.tab == .lists)) {
            var new_key_buf: [FEED_KEY_BYTES]u8 = undefined;
            const new_key = self.desiredFeedKey(&new_key_buf);
            if (new_key.len > 0 and !std.mem.eql(u8, old_key_copy[0..old_key_len], new_key)) {
                if (self.screen_mode == .browse) self.requestFeed(1, false) else self.browse_feed_stale = true;
            }
        }
    }

    /// Keep the list `id` selected wherever the new catalog puts it. A list that is gone leaves
    /// the selection at its old place.
    fn reanchorList(self: *AppState, id: []const u8) void {
        if (id.len == 0) return;
        var it = self.categories(.lists);
        var n: usize = 0;
        while (it.next()) |cat| : (n += 1) {
            if (std.mem.eql(u8, cat.id, id)) {
                self.list_idx = n;
                return;
            }
        }
    }

    /// Accepts EITHER `SeriesDetailResponse` or `SeasonEpisodesResponse`.
    pub fn setSeriesJson(self: *AppState, json_bytes: []const u8) !void {
        var payload = json_parse.parseSeriesPayload(self.allocator, json_bytes) catch |err| {
            self.onSeriesFailed();
            return err;
        };
        const previous: ?types.UpNextRef = if (self.focusedEpisode()) |ep| .{ .season = ep.season, .episode = ep.episode, .work_id = ep.work_id } else null;
        switch (payload) {
            .detail => |*d| {
                if (!self.seriesMatches(d.item.id, d.item.ids.tmdb orelse 0, d.item.ids.imdb, d.request_media_id)) {
                    payload.deinit(self.allocator);
                    return;
                }
                const keep_id_buf = self.series.media_id_buf;
                const keep_id_len = self.series.media_id_len;
                const prev_season = self.series.active_season;
                const previous_arrival = self.series.arrival;
                const arrival_cleared = self.series.arrival_cleared;
                const raw_item_has_progress = d.item.progress != null;
                const prev_watched = self.currentTitleWatched(if (keep_id_len > 0) keep_id_buf[0..keep_id_len] else d.item.id);
                var arrival: ?types.UpNextRef = null;
                if (self.series.arrivalCard()) |card| {
                    arrival = self.series.arrivalTarget(card, d.seasons);
                    if (arrival == null or (previous_arrival != null and previous_arrival.?.season != arrival.?.season)) {
                        payload.deinit(self.allocator);
                        self.rejectArrivalSpine();
                        return;
                    }
                    // A repeated default detail must not undo a pending season
                    // fetch or the viewer's own choice on the season stack.
                    if (previous_arrival != null and prev_season != d.active_season) {
                        payload.deinit(self.allocator);
                        return;
                    }
                    d.item.newly_ready_episode = true;
                    d.item.up_next = card.up_next;
                    d.item.progress = card.progress;
                    d.item.work_id = card.work_id orelse d.item.work_id;
                }
                const highlighted = if (arrival != null and self.focus_zone == .series_seasons and self.season_idx < self.series.seasons.len)
                    self.series.seasons[self.season_idx].season_number
                else
                    null;
                const fallback_tmdb = self.series.fallback_tmdb_id;
                const requested_id = if (keep_id_len > 0) keep_id_buf[0..keep_id_len] else d.item.id;
                const requested_native = isNativeWorkId(requested_id);
                // A legacy `anime:<tmdb>` open answered by the AniList spine continues under the
                // spine's native id, so season switches, plays and progress are all work-native.
                const adopt_native = d.work_native and !requested_native and isNativeWorkId(d.item.id);
                const is_native_work = requested_native or d.work_native;
                // Likewise an IMDb-only card continues under the TMDb id its show turned out to have.
                const adopt_tmdb = !is_native_work and parseImdbId(requested_id) != null and parseTrailingId(d.item.id) != 0;
                // Native details keep `tmdb_id = 0` even when a confirmed TMDb alias exists on the
                // work, so season switches stay on `load_work_season`. A legacy fallback detail
                // (no AniList match) takes the card's TMDb id.
                const tmdb: u64 = if (is_native_work) 0 else (d.item.ids.tmdb orelse if (fallback_tmdb != 0) fallback_tmdb else self.series.tmdb_id);
                if (d.request_media_id) |r| self.allocator.free(r);
                d.request_media_id = null;
                // The detail response may omit Library provenance and the card's ended-run facts.
                if (self.series.item) |card| {
                    d.item.owned = d.item.owned orelse card.owned;
                    d.item.run = d.item.run orelse card.run;
                    d.item.airing = d.item.airing orelse card.airing;
                    d.item.ended = d.item.ended orelse card.ended;
                }
                self.series.clear(self.allocator);
                self.series.item = d.item;
                self.series.seasons = d.seasons;
                self.series.work_native = d.work_native;
                self.series.episodes = d.episodes;
                self.series.next_up = d.next_up;
                self.series.arrival = arrival;
                self.series.arrival_cleared = arrival_cleared;
                self.series.active_season = d.active_season;
                self.series.extras = d.extras;
                self.extras_gen +%= 1; // an answer still on its way is older than these
                self.settleExtraFocus();
                self.series.tmdb_id = tmdb;
                if (is_native_work) self.series.work_id = d.item.work_id;
                if (adopt_native or adopt_tmdb) {
                    self.series.setMediaId(d.item.id);
                } else if (keep_id_len > 0) {
                    self.series.media_id_buf = keep_id_buf;
                    self.series.media_id_len = keep_id_len;
                } else {
                    self.series.setMediaId(d.item.id);
                }
                var has_watched_units = false;
                for (self.series.seasons) |*sn| {
                    if ((sn.watched_count orelse 0) > 0) {
                        has_watched_units = true;
                        break;
                    }
                }
                if (!has_watched_units) {
                    for (self.series.episodes) |*ep| {
                        if (ep.isWatched()) {
                            has_watched_units = true;
                            break;
                        }
                    }
                }
                // `MediaItem.watched` is omitted on the wire when false. A Brain that stamps
                // SeriesDetailResponse also attaches `item.progress` whenever the show has any
                // watched units, so `watched == false` without `item.progress` while seasons or
                // episodes are watched means an older Brain that did not stamp the detail item.
                const authoritative_watched = self.series.item.?.watched or raw_item_has_progress or !has_watched_units;
                if (!authoritative_watched) {
                    self.series.item.?.watched = prev_watched;
                } else if (!(self.mark_undo.active and mediaIdsMatch(self.mark_undo.media_id.get(), self.series.mediaId()))) {
                    const series_item_watched = self.series.item.?.watched;
                    const series_item_id = self.series.item.?.id;
                    self.mirrorTitleWatched(self.series.mediaId(), series_item_watched);
                    if (!mediaIdsMatch(series_item_id, self.series.mediaId())) {
                        self.mirrorTitleWatched(series_item_id, series_item_watched);
                    }
                    // The card it was opened from keeps its IMDb-only id until its shelf reloads.
                    if (adopt_tmdb) self.mirrorTitleWatched(requested_id, series_item_watched);
                }
                if (previous_arrival == null and arrival != null and (arrival.?.display_season orelse arrival.?.season) != self.series.active_season) {
                    self.selectSeason(arrival.?.display_season orelse arrival.?.season);
                    return;
                }
                self.countSpecials();
                self.season_idx = if (highlighted) |number|
                    findSeasonIndex(self.series.seasons, number) orelse self.series.activeSeasonIndex()
                else
                    self.series.activeSeasonIndex();
                self.settleEpisodeFocus(if (prev_season == self.series.active_season) previous else null);
                self.syncSeriesTargets(true);
            },
            .season => |*s| {
                // A local-only show is the same one under `series:` and `anime:`.
                const same_local_show = if (parseLocalShowId(s.media_id)) |id|
                    std.mem.eql(u8, id, parseLocalShowId(self.series.mediaId()) orelse "")
                else
                    false;
                const matches = (s.tmdb_id != 0 and s.tmdb_id == self.series.tmdb_id) or same_local_show or
                    (s.media_id.len > 0 and std.mem.eql(u8, s.media_id, self.series.mediaId()));
                const awaiting_detail = self.series.arrival == null and self.series.arrivalCard() != null;
                if (awaiting_detail or !matches or s.season != self.series.active_season) {
                    payload.deinit(self.allocator);
                    return;
                }
                types.freeEpisodes(self.allocator, self.series.episodes);
                self.series.episodes = s.episodes;
                s.episodes = &.{};
                self.series.loading = false;
                self.series.load_failed = false;
                self.series.loading_secs = 0.0;
                self.allocator.free(s.media_id);
                self.allocator.free(s.name);
                self.countSpecials();
                self.settleEpisodeFocus(previous);
                self.syncSeriesTargets(true);
            },
        }
    }

    /// A missing or renumbered part invalidates even the old display season
    /// held by an open prompt. Retry from the card's original work ID.
    fn rejectArrivalSpine(self: *AppState) void {
        if (self.source_picker.open and self.source_picker.newly_ready_episode) self.closeSourcePicker();
        if (self.resume_prompt.open and !self.resume_prompt.resolving and
            std.mem.eql(u8, self.resume_prompt.mediaId(), self.series.mediaId())) self.closeResumePrompt();
        self.series.clearListing(self.allocator);
        self.series.loading = false;
        self.series.load_failed = true;
        self.episode_idx = 0;
        self.season_idx = 0;
        self.series_ep_focus = .row;
        if (self.focus_zone == .series_seasons) self.focus_zone = .series_episodes;
        self.syncSeriesTargets(true);
    }

    /// Arrivals choose the initial row only. Refreshes preserve the viewer's
    /// selection by episode number, even when new rows have been inserted.
    fn settleEpisodeFocus(self: *AppState, previous: ?types.UpNextRef) void {
        const n = self.series.episodes.len;
        if (self.series.arrival) |target| {
            const season = self.series.active_season;
            const index = findEpisodeIndex(self.series.episodes, target.unit());
            if (index) |i| self.series.applyArrivalProgress(&self.series.episodes[i], previous == null);
            if (previous) |number| {
                if (findEpisodeIndex(self.series.episodes, number.unit())) |i| {
                    self.episode_idx = i;
                    return;
                }
            }
            if (season == (target.display_season orelse target.season)) {
                self.series_ep_focus = .row;
                self.episode_idx = index orelse {
                    // Never turn Select on a missing arrival into Play on a
                    // different episode. Use the existing retryable pane.
                    types.freeEpisodes(self.allocator, self.series.episodes);
                    self.series.episodes = &.{};
                    self.episode_idx = 0;
                    self.series.load_failed = true;
                    return;
                };
                return;
            }
        }
        if (self.series_mark_keep_focus and previous != null and n > 0) {
            self.episode_idx = findEpisodeIndex(self.series.episodes, previous.?.unit()) orelse @min(self.episode_idx, n - 1);
            return;
        }
        self.episode_idx = self.pickInitialEpisode();
        self.series_ep_focus = .row;
    }

    /// Series/season request failed or timed out: show a retryable state instead of "Loading…" forever.
    pub fn onSeriesFailed(self: *AppState) void {
        if (!self.series.loading) return;
        self.series.loading = false;
        self.series.load_failed = true;
        self.series.loading_secs = 0.0;
    }

    pub fn setStreamsJson(self: *AppState, json_bytes: []const u8) !void {
        var resp = json_parse.parseStreamResolveResponse(self.allocator, json_bytes) catch |err| {
            if (self.source_picker.open and self.source_picker.loading) {
                self.source_picker.loading = false;
                self.source_picker.load_failed = true;
                self.source_picker.pending_request_id = 0;
            }
            return err;
        };

        // Idempotent close command from the shell: closes only if open, never pops underlying screens.
        if (resp.close) {
            resp.deinit(self.allocator);
            if (self.source_picker.open) self.closeSourcePicker();
            return;
        }

        const was_open = self.source_picker.open;
        const was_loading = self.source_picker.loading;

        // Correlation / staleness gating:
        // 1. Solicited reply with request_id: accept only if it matches the currently loading picker.
        // 2. Unsolicited play-media fallback: always accept (never blocked by an earlier Back dismissal).
        // 3. Solicited reply without request_id: accept only while a picker is open and loading.
        // 4. Legacy payload (neither request_id nor unsolicited): preserve dismissed_pending fallback.
        if (resp.request_id) |rid| {
            if (!was_open or !was_loading or rid != self.source_picker.pending_request_id) {
                resp.deinit(self.allocator);
                return;
            }
        } else if (resp.unsolicited) |unsolicited| {
            if (!unsolicited and (!was_open or !was_loading)) {
                resp.deinit(self.allocator);
                return;
            }
        } else if (self.source_picker.dismissed_pending and !was_open) {
            self.source_picker.dismissed_pending = false;
            resp.deinit(self.allocator);
            return;
        }

        const replacing_target = (resp.unsolicited == true) or !was_open or !was_loading;
        if (replacing_target) {
            // Unsolicited open or replacing an existing picker: never inherit stale header/target fields.
            self.source_picker.setTargetMedia(resp.media_id orelse "", resp.title orelse "");
            self.source_picker.subtitle_len = 0;
            self.source_picker.season = resp.season;
            self.source_picker.episode = resp.episode;
            self.source_picker.host = .{};
            self.source_picker.progress = null;
            self.source_picker.newly_ready_episode = false;
            self.source_picker.is_playback_switch = false;
            self.source_picker.skip_resume_prompt = (resp.unsolicited == true);
        } else if (!self.source_picker.newly_ready_episode) {
            // Solicited reply answering our open loading picker: apply authoritative shell metadata when present.
            if (resp.media_id) |mid| self.source_picker.setMediaId(mid);
            if (resp.title) |t| self.source_picker.setTitle(t);
            if (resp.media_id != null or resp.title != null or resp.season != null or resp.episode != null) {
                self.source_picker.season = resp.season;
                self.source_picker.episode = resp.episode;
            }
            if (resp.unsolicited == true) self.source_picker.skip_resume_prompt = true;
        }
        // An arrival has an episode-scoped bookmark. A title-level resolve
        // must not introduce a different episode's position.
        if (resp.resume_secs) |rs| {
            if (!self.source_picker.newly_ready_episode and std.math.isFinite(rs) and rs > 30.0) {
                const dur = if (resp.duration_secs) |d| types.sanitizeDurSecs(d) else null;
                const pct: f32 = if (resp.percent) |p|
                    types.sanitizePercent(p)
                else if (dur) |d|
                    (if (d > 1.0) types.sanitizePercent(@floatCast((rs / d) * 100.0)) else 0.0)
                else
                    0.0;
                self.source_picker.progress = .{
                    .season = self.source_picker.season,
                    .episode = self.source_picker.episode,
                    .position_secs = rs,
                    .duration_secs = dur,
                    .percent = pct,
                    .watched = false,
                };
            }
        }
        const inherited_return_zone = if (self.resume_prompt.open)
            self.resume_prompt.return_zone
        else
            self.focus_zone;
        if (self.resume_prompt.open) {
            // An unsolicited fallback picker arrived after confirming The Cue: close The Cue silently.
            self.resume_prompt.open = false;
            self.resume_prompt.resolving = false;
            self.resume_prompt.resolving_secs = 0.0;
            self.resume_prompt.reopen_episode_tray_on_cancel = false;
            self.resume_prompt.tween.snap(false);
            self.resume_prompt.overlay_alpha.snap(0.0);
        }
        self.source_picker.start_fresh = false;
        self.source_picker.cue_lamp.snap(if (self.source_picker.hasInlineCue()) self.source_picker.progressFraction() else 0.0);

        self.source_picker.dismissed_pending = false;
        self.source_picker.pending_request_id = 0;
        self.source_picker.resolve_id = resp.resolve_id;
        if (self.source_picker.response) |*old| old.deinit(self.allocator);
        self.source_picker.response = resp;
        self.source_picker.loading = false;
        self.source_picker.load_failed = false;
        if (!was_open) {
            self.source_picker.return_zone = inherited_return_zone;
        }
        self.source_picker.open = true;
        self.source_picker.selected_idx = 0;
        self.source_picker.resetPrintDwell(true);
        self.source_picker.scroll_y.snap(0.0);
        self.source_picker.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.focus_zone = .source_picker;
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    /// Shell-triggered Resume / Start Fresh prompt (used for Phone Remote launches and stale local rails).
    pub fn setResumePromptJson(self: *AppState, json_bytes: []const u8) !void {
        var payload = try json_parse.parseResumePrompt(self.allocator, json_bytes);
        defer payload.deinit(self.allocator);

        if (payload.close) {
            if (self.resume_prompt.open) self.closeResumePromptInternal(false, false);
            return;
        }
        const media_id = payload.media_id orelse return;
        if (media_id.len == 0) return;

        self.closeHousehold();
        self.stopTrailerIfActive();
        if (self.playback_rail.open) self.closePlaybackRail();
        if (!self.resume_prompt.open) {
            self.resume_prompt.return_zone = self.focus_zone;
        }
        self.resume_prompt.clearPayload();
        self.resume_prompt.target = .play_media;
        self.resume_prompt.choice = .resume_play;
        self.resume_prompt.setMediaId(media_id);
        self.resume_prompt.setTitle(payload.title orelse media_id);
        if (payload.subtitle) |sub| {
            self.resume_prompt.setSubtitle(sub);
        } else if (payload.season != null and payload.episode != null) {
            var sbuf: [64]u8 = undefined;
            const sub = types.episodeTag(&sbuf, payload.season.?, payload.episode.?);
            self.resume_prompt.setSubtitle(sub);
        }
        self.resume_prompt.season = payload.season;
        self.resume_prompt.host = payload.host;
        self.resume_prompt.episode = payload.episode;
        if (payload.stream_id) |sid| self.resume_prompt.setStreamId(sid);
        self.resume_prompt.position_secs = types.sanitizePosSecs(payload.position_secs);
        self.resume_prompt.duration_secs = if (payload.duration_secs) |d| types.sanitizeDurSecs(d) else null;
        self.resume_prompt.percent = if (payload.percent > 0.0)
            types.sanitizePercent(payload.percent)
        else if (self.resume_prompt.duration_secs) |d|
            (if (d > 1.0 and self.resume_prompt.position_secs > 0.0)
                types.sanitizePercent(@floatCast((self.resume_prompt.position_secs / d) * 100.0))
            else
                0.0)
        else
            0.0;
        self.resume_prompt.open = true;
        self.resume_prompt.tween.set(true, self.reduced_motion);
        self.resume_prompt.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.resume_prompt.lamp_frac.snap(self.resume_prompt.progressFraction());
        self.focus_zone = .resume_prompt;
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    pub fn detailHistoryRemovalId(self: *const AppState) []const u8 {
        return self.detail_history_removal_id_buf[0..self.detail_history_removal_id_len];
    }

    fn setDetailHistoryRemovalId(self: *AppState, id: []const u8) void {
        const n = @min(id.len, self.detail_history_removal_id_buf.len);
        @memcpy(self.detail_history_removal_id_buf[0..n], id[0..n]);
        self.detail_history_removal_id_len = n;
    }

    fn resetDetailHistory(self: *AppState) void {
        self.detail_history_state = .idle;
        self.detail_history_removal_id_len = 0;
        self.detail_history_removed_rows = 0;
        self.detail_history_error = null;
        self.detail_history_pending_secs = 0.0;
        self.detail_history_saved_progress = null;
        self.detail_history_saved_up_next = null;
        self.detail_history_saved_watched = false;
        self.detail_dense_latched = false;
    }

    fn focusDetailRemoveAction(self: *AppState) void {
        var abuf: types.DetailActions = undefined;
        const actions = self.detailActions(&abuf);
        for (actions, 0..) |act, i| {
            if (act == .remove_history) {
                self.detail_action_idx = i;
                return;
            }
        }
        if (actions.len == 0) {
            self.detail_action_idx = 0;
        } else if (self.detail_action_idx >= actions.len) {
            self.detail_action_idx = actions.len - 1;
        }
    }

    fn applyLocalHistoryRemoval(self: *AppState, media_id: []const u8) void {
        const active_before = self.activeRail();
        const active_is_feed = if (self.feed) |*f| (active_before != null and active_before.? == f) else false;
        const active_is_lib_cw = active_before != null and active_before.? == @as(*const types.HomeRail, &self.library_continue_rail);
        var active_home_rail_idx: ?usize = null;
        if (!active_is_feed and !active_is_lib_cw and active_before != null) {
            if (self.home) |*h| {
                for (h.rails, 0..) |*r, ri| {
                    if (r == active_before.?) {
                        active_home_rail_idx = ri;
                        break;
                    }
                }
            }
        }
        const old_grid_count = self.gridCount();
        var active_removed_idx: ?usize = null;
        var removed_before_focus: usize = 0;
        if (active_is_lib_cw) {
            for (self.library_continue_rail.items, 0..) |*it, i| {
                if (mediaIdsMatch(it.id, media_id)) {
                    if (active_removed_idx == null) active_removed_idx = i;
                    if (i < self.focused_item_idx) removed_before_focus += 1;
                }
            }
        }

        if (self.feed) |*f| {
            if (std.mem.startsWith(u8, f.id, "history_")) {
                if (active_is_feed) {
                    for (f.items, 0..) |*it, i| {
                        if (i < self.focused_item_idx and mediaIdsMatch(it.id, media_id)) removed_before_focus += 1;
                    }
                }
                const rem = spliceMatchingFromRail(self.allocator, f, media_id, &self.feed_ids);
                if (rem != null) {
                    self.history_spliced_dirty = true;
                    if (active_is_feed) active_removed_idx = rem;
                }
            } else {
                for (f.items) |*it| {
                    if (mediaIdsMatch(it.id, media_id)) it.clearHistory();
                }
            }
        }

        if (self.home) |*h| {
            for (h.rails, 0..) |*r, ri| {
                if (isContinueWatchingRail(r)) {
                    const is_active = (active_home_rail_idx != null and active_home_rail_idx.? == ri);
                    if (is_active) {
                        for (r.items, 0..) |*it, i| {
                            if (i < self.focused_item_idx and mediaIdsMatch(it.id, media_id)) removed_before_focus += 1;
                        }
                    }
                    const rem = spliceMatchingFromRail(self.allocator, r, media_id, null);
                    if (is_active and rem != null) active_removed_idx = rem;
                } else {
                    for (r.items) |*it| {
                        if (mediaIdsMatch(it.id, media_id)) it.clearHistory();
                    }
                }
            }
            self.rebuildLibraryContinueRail();
        }

        const walls = [_]*?types.ConnectionWallData{ &self.wall.data, &self.wall.pending };
        for (walls) |slot| {
            const wd = if (slot.*) |*wd| wd else continue;
            for (wd.items) |*it| {
                if (!mediaIdsMatch(it.id, media_id)) continue;
                const was = it.isWatched();
                it.clearHistory();
                if (was) wd.watched -|= 1;
            }
        }

        if (active_removed_idx) |rem_idx| {
            self.focused_item_idx -|= removed_before_focus;
            self.clampSelection();
            self.ensureValidBrowseFocus();
            const in_grid = (self.focus_zone == .content_grid and self.section.isBrowsable()) or
                self.focus_zone == .search_results;
            const new_count = self.gridCount();
            const focus_slot = cardSlot(self.focused_item_idx);
            const landscape = self.isLandscapeMode();
            const end_idx = @min(old_grid_count, rem_idx + MAX_CARD_ANIM);
            for (rem_idx..end_idx) |k| {
                const slot = cardSlot(k);
                const is_focused = in_grid and new_count > 0 and slot == focus_slot;
                const target_scale: f32 = if (!is_focused) 1.0 else if (landscape) FOCUS_SCALE_LANDSCAPE else FOCUS_SCALE_TARGET;
                const target_lum: f32 = if (is_focused) 1.0 else if (in_grid) UNFOCUSED_DIM else OUT_OF_GRID_DIM;
                const target_halo: f32 = if (is_focused) 1.0 else 0.0;
                self.card_anims[slot].scale.setTarget(target_scale, true);
                self.card_anims[slot].luminance.setTarget(target_lum, true);
                self.card_anims[slot].halo.setTarget(target_halo, true);
            }
            self.syncFocusTargets(false);
        }

        // These copies can outlive Home, including while the viewer is on a
        // connection wall or the requested season has not arrived yet.
        for (self.trail[0..self.trail_len]) |*frame| {
            if (frame.* == .detail and mediaIdsMatch(frame.detail.item.id, media_id))
                frame.detail.item.clearHistory();
        }
        if (self.series.item) |*item| {
            if (mediaIdsMatch(self.series.mediaId(), media_id)) {
                item.watched = false;
                if (item.newly_ready_episode) {
                    item.clearHistory();
                    self.series.arrival_cleared = self.series.loading;
                    for (self.series.episodes) |*ep| {
                        if (self.series.isArrivalEpisode(ep)) ep.progress = null;
                    }
                }
            }
        }
        if (self.source_picker.newly_ready_episode and mediaIdsMatch(self.source_picker.mediaId(), media_id)) {
            self.source_picker.progress = null;
            self.source_picker.cue_lamp.snap(0.0);
        }

        // Close The Cue atomically on the GL thread only when it targets the removed title;
        // avoids cross-thread races with an unscoped close dismissing a newly opened Cue.
        // Pass cancel_prepare=false because Kotlin already cancelled any matching preparedPlay
        // synchronously, avoiding an unscoped cancel_prepare_play racing a newer remote launch.
        if (self.resume_prompt.open and mediaIdsMatch(self.resume_prompt.mediaId(), media_id)) {
            self.closeResumePromptInternal(true, false);
        }
    }

    /// Switching viewers invalidates more than Home. Release items retained
    /// by the trail, undo records, outstanding commands, old artwork and source
    /// choices before the shell loads the new viewer. Device settings stay intact.
    fn resetViewer(self: *AppState) void {
        self.viewer_epoch +%= 1;
        self.service_status = .{};
        self.household.deinit(self.allocator);
        self.landing_section = .movies;
        self.live_home_loaded = false;
        self.goHome();
        // The shell has already ended the previous viewer's session. Discard
        // even teardown commands from goHome: a fast Play can already belong
        // to the new viewer when the shell drains this frame.
        for (self.commands.items) |cmd| {
            std.crypto.secureZero(u8, cmd);
            self.allocator.free(cmd);
        }
        self.commands.clearRetainingCapacity();
        self.playback_stop_pending = false;
        self.playback_stop_pending_secs = 0;
        self.playback = .{ .video_fit = self.playback.video_fit };
        self.post_episode = .{};
        self.source_picker.clearData(self.allocator);
        self.source_picker.overlay_alpha.snap(0.0);
        self.resume_prompt.clearPayload();
        self.resume_prompt.tween.snap(false);
        self.resume_prompt.overlay_alpha.snap(0.0);
        self.mark_undo.clear(self.allocator);
        self.saved_undo.clear();
        self.saved_spliced_dirty = false;
        self.saved_needs_refresh_on_detail_close = false;
        self.history_spliced_dirty = false;
        self.history_needs_refresh_on_detail_close = false;
        self.saved_tab_idx = 0;
        self.radar_filter_idx = 0;
        self.library_enabled = false;
        self.library_only = false;
        self.library_has_movies = false;
        self.library_has_tv = false;
        self.library_has_anime = false;
        self.library_tab_idx = 0;
        // `library_sort` is this TV's preference (like `poster_size`), so it survives a viewer switch.
        self.resetLibraryFilters();
        self.library_landing_applied = false;
        self.user_navigated = false;
        if (self.section == .library) self.section = .movies;
        self.tab = .continue_watching;
        if (self.discovery) |*d| d.deinit(self.allocator);
        self.discovery = null;
        self.acknowledged_arrival = null;
        self.initial_home_loaded = false;
        self.clearLibraryContinueRail();
        if (self.home) |*h| h.deinit(self.allocator);
        self.home = null;
        self.clearFeed();
        self.abandonFeedRequest(); // the previous viewer's answers are nobody's now
        self.feed_page = 0;
        self.feed_has_more = false;
        self.browse_feed_stale = false;
        self.genre_idx = 0;
        self.list_idx = 0;
        self.trending_strip_idx = 0;
        self.popular_strip_idx = 0;
        self.series_mark_keep_focus = false;
        self.search_hop_idx = 0;
        self.search_key_idx = 0;
        self.search_query_len = 0;
        self.search_filter = .all;
        self.drawer_idx = 0;
        self.drawer.snap(false);
        self.last_play_media_len = 0;
        self.last_play_season = null;
        self.last_play_host = .{};
        self.last_play_episode = null;
        self.focus_zone = .top_tabs;
        self.focus_from_pointer = false;
        self.curr_backdrop_key_len = 0;
        self.prev_backdrop_key_len = 0;
        self.curr_backdrop_seed = 0;
        self.prev_backdrop_seed = 0;
        self.syncFocusTargets(true);
    }

    fn applyProfiles(self: *AppState, data: *personal.Payload, ok: bool) !void {
        const h = &self.household;
        if (!ok) {
            if (data.reset) return self.resetViewer();
            if (h.pending and (h.menu == .profiles or h.menu == .confirm or h.menu == .pin)) {
                h.pending = false;
                if (data.pin_error) |err| return applyPinError(h, data, err);
                if (data.confirm_stop) h.confirmSwitch() else h.failed = true;
            }
            return;
        }
        const profiles = data.profiles orelse return error.InvalidHouseholdValue;
        if (profiles.len > personal.ROSTER_LIMIT and !personal.temporary(data.active_id.get()))
            return error.InvalidHouseholdValue;
        var selected: ?usize = null;
        var keep: ?usize = null;
        for (profiles, 0..) |*p, i| {
            for (profiles[0..i]) |*prev| {
                if (std.mem.eql(u8, p.id.get(), prev.id.get())) return error.InvalidHouseholdValue;
            }
            if (std.mem.eql(u8, p.id.get(), data.active_id.get())) selected = i;
            if (h.menu == .profiles and std.mem.eql(u8, p.id.get(), h.profiles[h.index].id.get())) keep = i;
            if ((h.menu == .confirm or h.menu == .pin) and std.mem.eql(u8, p.id.get(), h.target.get())) keep = i;
        }
        const active = selected orelse return error.InvalidHouseholdValue;
        if (data.reset or !std.mem.eql(u8, h.activeId(), data.active_id.get())) self.resetViewer();
        self.allocator.free(h.profiles);
        h.profiles = profiles;
        data.profiles = null;
        h.active = active;
        h.parental_pin_configured = data.parental_pin_configured;
        h.parental_pin_length = personal.pinLength(data.parental_pin_length);
        h.active_restricted = data.active_restricted;
        if (h.menu == .profiles or h.menu == .confirm or h.menu == .pin) {
            if (keep == null) {
                self.closeHousehold();
            } else if (h.menu == .profiles) {
                h.focus(keep.?);
            } else if (h.menu == .pin) {
                // The target's PIN length changed (or the guardian PIN now applies):
                // follow it, dropping digits typed toward the old length.
                if (h.pinNeedFor(keep.?)) |need| h.setPinNeed(need);
            }
        }
    }

    /// A refused switch opens (or stays on) the PIN keypad for the same target.
    /// Every outcome clears the typed digits.
    fn applyPinError(h: *personal.Household, data: *const personal.Payload, err: personal.PinError) void {
        if (h.menu != .pin) {
            const stop = h.menu == .confirm;
            const guess = if (h.indexOf(h.target.get())) |i| h.pinNeedFor(i) else null;
            h.openPin(data.pin_length orelse guess orelse personal.PIN_MIN, stop);
        } else {
            h.wipePin();
            h.failed = false;
            if (data.pin_length) |n| h.setPinNeed(n);
        }
        h.pin_sent = 0;
        switch (err) {
            .required => {},
            .invalid => {
                h.pin_error = .invalid;
                h.attempts_left = data.attempts_left;
            },
            .locked => {
                h.pin_error = .locked;
                h.attempts_left = data.attempts_left;
                h.cooldown = @floatFromInt(@max(1, data.retry_after orelse personal.PIN_DEFAULT_COOLDOWN));
                h.index = personal.PIN_CANCEL;
            },
        }
    }

    /// Acknowledgements arrive independently of Home. Remove the arrival now,
    /// keeping the same card focused when an earlier one was dismissed.
    fn removeArrival(self: *AppState, id: []const u8) void {
        const home = if (self.home) |*snapshot| snapshot else return;
        var changed = false;
        for (home.rails) |*rail| {
            if (!std.mem.startsWith(u8, rail.id, "newly_ready_")) continue;
            const removed = spliceMatchingFromRail(self.allocator, rail, id, null) orelse continue;
            if (self.tab != .newly_ready or !std.mem.eql(u8, rail.section, self.section.railSectionKey())) continue;
            if (removed < self.focused_item_idx) self.focused_item_idx -= 1;
            if (rail.items.len == 0) {
                self.tab = .continue_watching;
                self.focused_item_idx = 0;
            }
            changed = true;
        }
        if (changed) {
            self.clampSelection();
            self.ensureValidBrowseFocus();
            self.syncFocusTargets(true);
        }
    }

    fn unsaved(self: *AppState, id: []const u8) void {
        self.household.forgetRadar(id);
        self.removeArrival(id);
    }

    fn applyRadar(self: *AppState, data: *personal.Payload, ok: bool, id: []const u8, season: ?u16) !void {
        const h = &self.household;
        if (!h.canMonitor()) return;
        const mutation = data.mode != null and id.len > 0;
        // Back can leave an earlier season's write in the shell queue.
        // Its snapshot is valid, but only the current target owns this sheet.
        const reply = mutation and h.menu == .radar and h.pending and
            h.pending_mode == data.mode and mediaIdsMatch(id, h.media_id.get()) and
            (season == null or season == h.season);
        if (ok) {
            const items = data.items orelse return error.InvalidHouseholdValue;
            const old_items = h.items;
            defer self.allocator.free(old_items);
            h.items = items;
            h.coverage_tier = data.coverage_tier;
            h.coverage_summary = data.coverage_summary;
            data.items = null;
            for (old_items) |*old| {
                if (old.hasArrival() and h.arrivalFor(old.id.get()) == null) self.removeArrival(old.id.get());
            }
            // Home may precede the first Radar list, or a new arrival may already
            // have replaced the one just dismissed. Trust the returned snapshot.
            if (mutation and (data.mode == .stop or data.mode == .dismiss) and h.arrivalFor(id) == null) self.removeArrival(id);
            if (mutation and (data.mode == .copy or data.mode == .season)) self.applyLocalSavedChange(id, true);
            self.syncSavedArrivalFlags();
            if (h.menu == .radar) h.syncModes();
            if (self.series_ep_focus == .radar and !self.canMonitorSeries()) self.series_ep_focus = .save_title;
            if (self.screen_mode == .detail) {
                var actions: types.DetailActions = undefined;
                self.detail_action_idx = @min(self.detail_action_idx, self.detailActions(&actions).len -| 1);
            }
        }
        if (reply) {
            if (ok) {
                if (data.mode == .copy and std.mem.eql(u8, data.outcome.get(), "already_available")) h.saved_toast_secs = 3;
                return self.closeHousehold();
            }
            h.pending = false;
            h.failed = true;
        }
    }

    /// Applies shell replies and phone-remote changes scoped to the current viewer.
    pub fn setHistoryActionJson(self: *AppState, json_bytes: []const u8) !void {
        var payload = try json_parse.parseHistoryAction(self.allocator, json_bytes);
        defer payload.deinit(self.allocator);
        if (self.household.guest() and payload.action != .profiles) return;

        const detail_matches = if (self.detail_item) |*d| mediaIdsMatch(d.id, payload.media_id) else false;
        if (payload.ok and payload.action.changesWatchState()) {
            self.refreshLibraryAfterWatching();
            self.refreshClipsWith(payload.media_id);
        }

        switch (payload.action) {
            .watch_changed => {},
            .clip_progress => if (payload.latest_progress) |p| self.moveClipProgress(payload.media_id, p),
            .profiles => return self.applyProfiles(&payload.household, payload.ok),
            .radar => return self.applyRadar(&payload.household, payload.ok, payload.media_id, payload.season),
            .remove => {
                if (payload.ok) {
                    if (detail_matches) {
                        const prev_progress = self.detail_item.?.progress;
                        const prev_up_next = self.detail_item.?.up_next;
                        const prev_watched = self.detail_item.?.watched;
                        self.detail_item.?.clearHistory();
                        const rid = payload.removal_id orelse "";
                        self.detail_history_error = null;
                        self.detail_history_pending_secs = 0.0;
                        if (payload.removed_rows > 0 and rid.len > 0) {
                            self.detail_history_saved_progress = prev_progress;
                            self.detail_history_saved_up_next = prev_up_next;
                            self.detail_history_saved_watched = prev_watched;
                            self.setDetailHistoryRemovalId(rid);
                            self.detail_history_removed_rows = payload.removed_rows;
                            self.detail_history_state = .removed;
                            self.focusDetailRemoveAction();
                        } else if (self.detail_history_state == .removed and self.detail_history_removal_id_len > 0) {
                            // A retried removal arrived after an earlier removal already succeeded;
                            // preserve the existing Undo token instead of discarding it.
                        } else {
                            // Server had no rows to snapshot (already removed elsewhere or stale progress):
                            // never show an Undo button that can only 404.
                            self.detail_history_state = .idle;
                            self.detail_history_saved_progress = null;
                            self.detail_history_saved_up_next = null;
                            self.detail_history_saved_watched = false;
                            self.detail_history_removed_rows = 0;
                            self.detail_history_removal_id_len = 0;
                            self.detail_dense_latched = false;
                            var abuf: types.DetailActions = undefined;
                            const actions = self.detailActions(&abuf);
                            if (actions.len == 0) {
                                self.detail_action_idx = 0;
                            } else if (self.detail_action_idx >= actions.len) {
                                self.detail_action_idx = actions.len - 1;
                            }
                        }
                    }
                    self.applyLocalHistoryRemoval(payload.media_id);
                } else {
                    if (detail_matches and self.detail_history_state == .removing) {
                        self.detail_history_state = .idle;
                        self.detail_history_error = .remove_failed;
                        self.detail_history_pending_secs = 0.0;
                    }
                }
            },
            .restore => {
                if (payload.ok) {
                    if (detail_matches) {
                        if (payload.removal_id) |rid| {
                            if (self.detail_history_removal_id_len > 0 and !std.mem.eql(u8, rid, self.detailHistoryRemovalId())) {
                                return;
                            }
                        }
                        const restored_prog = payload.latest_progress orelse self.detail_history_saved_progress;
                        const restored_watched = if (restored_prog) |rp|
                            (if (self.detail_item.?.kind == .movie) rp.watched else self.detail_history_saved_watched and rp.watched)
                        else
                            false;
                        if (!self.detail_item.?.newly_ready_episode) self.detail_item.?.up_next = self.detail_history_saved_up_next;
                        self.detail_item.?.setProgress(restored_prog);
                        self.detail_item.?.watched = restored_watched;
                        self.detail_history_state = .idle;
                        self.detail_history_removal_id_len = 0;
                        self.detail_history_removed_rows = 0;
                        self.detail_history_error = null;
                        self.detail_history_pending_secs = 0.0;
                        self.detail_history_saved_progress = null;
                        self.detail_history_saved_up_next = null;
                        self.detail_history_saved_watched = false;
                        self.detail_dense_latched = false;
                        self.focusDetailRemoveAction();
                        if (restored_prog) |rp| {
                            self.mirrorTitleProgress(payload.media_id, rp, restored_watched);
                        }
                    } else if (payload.latest_progress) |rp| {
                        const is_movie = std.mem.startsWith(u8, payload.media_id, "movie:");
                        self.mirrorTitleProgress(payload.media_id, rp, is_movie and rp.watched);
                    }
                    if (self.isHistoryTab()) {
                        if (self.screen_mode == .detail) {
                            self.history_needs_refresh_on_detail_close = true;
                        } else {
                            self.requestFeed(1, false);
                        }
                    }
                } else {
                    if (detail_matches and self.detail_history_state == .restoring) {
                        self.detail_history_state = .removed;
                        self.detail_history_error = .restore_failed;
                        self.detail_history_pending_secs = 0.0;
                    }
                }
            },
            .mark_watched => {
                if (!self.mark_undo.matches(&payload)) return;
                if (!payload.ok) self.rollbackMark();
                self.mark_undo.clear(self.allocator);
            },
            .set_saved => {
                if (!self.saved_undo.matches(&payload)) return;
                if (payload.ok and !payload.saved) self.unsaved(payload.media_id);
                if (!payload.ok) {
                    const prev = self.saved_undo.prev_saved;
                    self.mirrorTitleSaved(self.saved_undo.media_id.get(), prev);
                    if (self.section == .saved) {
                        if (self.screen_mode == .detail or self.screen_mode == .series_detail) {
                            self.saved_needs_refresh_on_detail_close = true;
                        } else {
                            self.requestFeed(1, false);
                        }
                    }
                }
                self.saved_undo.clear();
            },
            .external_saved => {
                if (payload.ok) {
                    if (!payload.saved) self.unsaved(payload.media_id);
                    self.applyLocalSavedChange(payload.media_id, payload.saved);
                }
            },
            .external_watched => {
                if (payload.ok and payload.scope == .title) {
                    if (self.mark_undo.active and mediaIdsMatch(self.mark_undo.media_id.get(), payload.media_id)) return;
                    const preserve_existing = payload.latest_progress == null and payload.watched;
                    const next_prog: ?types.WatchProgress = if (payload.latest_progress) |lp|
                        lp
                    else if (payload.watched)
                        markedProgress(
                            if (detail_matches) self.detail_item.?.progress else null,
                            if (detail_matches) self.detail_item.?.runtime_mins else null,
                            null,
                            null,
                        )
                    else
                        null;
                    if (detail_matches and !self.detail_item.?.isEpisodic()) {
                        if (!preserve_existing or !self.detail_item.?.isWatched()) {
                            self.detail_item.?.progress = next_prog;
                        }
                        self.detail_item.?.watched = payload.watched;
                        var abuf: types.DetailActions = undefined;
                        const actions = self.detailActions(&abuf);
                        if (actions.len == 0) {
                            self.detail_action_idx = 0;
                        } else if (self.detail_action_idx >= actions.len) {
                            self.detail_action_idx = actions.len - 1;
                        }
                    }
                    if (preserve_existing) {
                        self.mirrorTitleWatchedKeepProgress(payload.media_id, next_prog);
                    } else {
                        self.mirrorTitleProgress(payload.media_id, next_prog, payload.watched);
                    }
                }
            },
            .external_remove => {
                if (payload.ok) {
                    if (detail_matches and self.detail_history_state == .idle) {
                        self.detail_item.?.clearHistory();
                        var abuf: types.DetailActions = undefined;
                        const actions = self.detailActions(&abuf);
                        if (actions.len == 0) {
                            self.detail_action_idx = 0;
                        } else if (self.detail_action_idx >= actions.len) {
                            self.detail_action_idx = actions.len - 1;
                        }
                    }
                    self.applyLocalHistoryRemoval(payload.media_id);
                }
            },
        }
    }

    pub fn setPairingJson(self: *AppState, json_bytes: []const u8) !void {
        var parsed = json_parse.parsePairingInfo(self.allocator, json_bytes) catch |err| {
            self.pairing.loading = false;
            self.pairing.loading_secs = 0.0;
            self.pairing.load_failed = true;
            return err;
        };
        if (self.pairing.info) |*old| old.deinit(self.allocator);
        if (parsed.isEmpty()) {
            parsed.deinit(self.allocator);
            self.pairing.info = null;
        } else {
            self.pairing.info = parsed;
        }
        self.pairing.loading = false;
        self.pairing.loading_secs = 0.0;
        self.pairing.load_failed = false;
    }

    fn isPlaybackZone(z: types.FocusZone) bool {
        return switch (z) {
            .playback_osd,
            .playback_rail_tabs,
            .playback_rail_list,
            .playback_up_next,
            .playback_skip_segment,
            .playback_tray_seasons,
            .playback_tray_episodes,
            .post_episode_actions,
            .source_picker,
            .pairing_modal,
            .resume_prompt,
            => true,
            else => false,
        };
    }

    /// True when `z` belongs to the currently visible non-playback screen and can accept D-pad input.
    fn isValidScreenZone(self: *const AppState, z: types.FocusZone) bool {
        if (isPlaybackZone(z)) return false;
        return switch (self.screen_mode) {
            .series_detail => switch (z) {
                .series_episodes => true,
                .series_seasons => self.series.seasons.len > 0,
                .series_extras => self.series.extras.len > 0,
                else => false,
            },
            .detail => z == .detail_actions or (z == .detail_connections and self.detail_conn_count > 0) or
                (z == .detail_extras and self.detail_extras.len > 0),
            .collection => z == .collection_list or (z == .collection_sort and self.collection.sortable()),
            .connection_wall => z == .wall_grid or (z == .wall_siblings and self.wallStripNavigable()),
            .browse => if (self.drawer.open)
                z == .drawer
            else if (self.libraryFiltersOpen())
                z == .library_filter
            else switch (self.section) {
                .search => switch (z) {
                    .search_keyboard, .search_filters => true,
                    .search_results => self.gridCount() > 0,
                    .search_hops => self.searchHops().len > 0,
                    else => false,
                },
                .settings => switch (z) {
                    .settings_tabs, .content_grid => true,
                    .settings_options => self.focusedSettingsRow().optionCount() > 0,
                    else => false,
                },
                .movies, .tv_shows, .anime, .wrestling, .saved, .library => switch (z) {
                    .top_tabs => true,
                    .category_strip => self.tabHasCategoryStrip(self.tab),
                    .content_grid => self.gridCount() > 0,
                    else => false,
                },
            },
        };
    }

    fn defaultScreenZone(self: *const AppState) types.FocusZone {
        return switch (self.screen_mode) {
            .series_detail => .series_episodes,
            .detail => .detail_actions,
            .connection_wall => .wall_grid,
            .collection => .collection_list,
            .browse => if (self.drawer.open)
                .drawer
            else if (self.libraryFiltersOpen())
                .library_filter
            else if (self.section.isBrowsable() and self.tabHasCategoryStrip(self.tab))
                .category_strip
            else
                self.sectionHomeZone(),
        };
    }

    fn returnFocusFallback(self: *const AppState, z: types.FocusZone) types.FocusZone {
        if (self.isValidScreenZone(z)) return z;
        if (self.isValidScreenZone(self.playback_return_zone)) return self.playback_return_zone;
        return self.defaultScreenZone();
    }

    fn restoreScreenFocus(self: *AppState, preferred: types.FocusZone) void {
        self.focus_zone = self.returnFocusFallback(preferred);
        self.clampSelection();
        self.ensureValidBrowseFocus();
        if (self.screen_mode == .browse) {
            self.syncFocusTargets(false);
        }
    }

    fn findSeasonIndex(seasons: []const types.SeasonSummary, season_number: u16) ?usize {
        for (seasons, 0..) |s, i| {
            if (s.season_number == season_number) return i;
        }
        return null;
    }

    fn findEpisodeIndex(episodes: []const types.EpisodeItem, unit: types.UnitRef) ?usize {
        for (episodes, 0..) |*ep, i| {
            if (ep.unit().eql(unit)) return i;
        }
        return null;
    }

    pub fn isUpNextVisible(self: *const AppState) bool {
        if (!self.playback.active or self.up_next_dismissed or self.episode_tray.open or self.playback_rail.open or self.playback.skip_active or self.source_picker.open or self.pairing.open or self.resume_prompt.open or self.isOsdVisible()) {
            return false;
        }
        return self.up_next_tween.open or self.up_next_tween.progress > OVERLAY_VISIBLE_EPS;
    }

    pub fn inCreditsWindow(self: *const AppState) bool {
        if (!self.playback.active) return false;
        const q = if (self.playback_queue.payload) |*p| p else return false;
        if (!q.active or q.ended or q.next_episode == null) return false;
        if (q.suppress_up_next or q.is_wrestling or q.credits_window_secs <= 0.0) return false;
        if (self.playback.dur_secs < 120.0) {
            return q.buffering and self.up_next_tween.open;
        }
        const remaining = self.playback.dur_secs - self.playback.pos_secs;
        const margin: f32 = if (self.up_next_tween.open) UP_NEXT_EXIT_HYSTERESIS_SECS else 0.0;
        return remaining <= q.credits_window_secs + margin;
    }

    pub fn inUpNextAutoWindow(self: *const AppState) bool {
        if (!self.auto_play_next_enabled) return false;
        if (!self.inCreditsWindow()) return false;
        const q = if (self.playback_queue.payload) |*p| p else return false;
        if (q.credits_exact) return true;
        if (self.playback.dur_secs < 120.0) {
            return q.buffering and self.up_next_countdown_active;
        }
        const remaining = self.playback.dur_secs - self.playback.pos_secs;
        const margin: f32 = if (self.up_next_countdown_active) UP_NEXT_EXIT_HYSTERESIS_SECS else 0.0;
        return remaining <= UP_NEXT_HEURISTIC_AUTO_SECS + margin;
    }

    fn resetUpNextCountdown(self: *AppState, clear_cancelled: bool) void {
        self.up_next_countdown_active = false;
        self.up_next_countdown_secs = UP_NEXT_COUNTDOWN_SECS;
        if (clear_cancelled) {
            self.up_next_countdown_cancelled = false;
            self.up_next_countdown_emitted = false;
        }
    }

    pub fn syncUpNextVisibility(self: *AppState, snap: bool) void {
        const buffering = if (self.playback_queue.payload) |*q| q.buffering else false;
        // Wait for playback to resume before popping Up Next open, but once visible keep the card
        // and focus steady across rebuffer stalls so countdown progress pauses instead of resetting.
        const allow_when_buffering = !buffering or self.up_next_tween.open;
        const want = self.inCreditsWindow() and allow_when_buffering and !self.up_next_dismissed and
            !self.episode_tray.open and !self.playback_rail.open and !self.playback.skip_active and
            !self.source_picker.open and !self.pairing.open and !self.resume_prompt.open and !self.isOsdVisible();
        if (snap) {
            self.up_next_tween.snap(want);
        } else {
            self.up_next_tween.open = want;
        }
        if (want and self.focus_zone == .playback_osd) {
            self.focus_zone = .playback_up_next;
            self.up_next_visible_secs = 0.0;
        } else if (!want and self.focus_zone == .playback_up_next) {
            self.focus_zone = .playback_osd;
            self.up_next_visible_secs = 0.0;
        }
        const want_countdown = want and !self.playback.paused and
            self.focus_zone == .playback_up_next and
            !self.up_next_countdown_cancelled and !self.up_next_countdown_emitted and
            self.inUpNextAutoWindow();
        if (want_countdown) {
            if (!self.up_next_countdown_active and !buffering) {
                self.up_next_countdown_active = true;
                self.up_next_countdown_secs = UP_NEXT_COUNTDOWN_SECS;
            }
        } else if (self.up_next_countdown_active) {
            self.up_next_countdown_active = false;
            self.up_next_countdown_secs = UP_NEXT_COUNTDOWN_SECS;
        }
        self.syncSkipSegmentVisibility(snap);
    }

    pub fn resetSkipSegmentState(self: *AppState, clear_episode_masks: bool) void {
        self.seg_pill_tween.snap(false);
        self.seg_pill_kind = null;
        self.seg_pill_visible_secs = 0.0;
        self.seg_pill_shown_secs = 0.0;
        self.seg_back_retire_guard_secs = 0.0;
        self.seg_press_flash_secs = 0.0;
        self.seg_press_kind = null;
        self.seg_undo_active = false;
        self.seg_undo_kind = null;
        self.seg_undo_return_secs = 0.0;
        self.seg_undo_skip_end_secs = 0.0;
        self.seg_undo_remaining_secs = 0.0;
        self.seg_undo_tween.snap(false);
        self.seg_undo_visible_secs = 0.0;
        if (clear_episode_masks) {
            self.seg_consumed_mask = 0;
            self.seg_auto_fired_mask = 0;
            self.seg_retired_mask = 0;
            self.seg_resume_origin_secs = null;
        }
        if (self.focus_zone == .playback_skip_segment) {
            self.focus_zone = .playback_osd;
        }
    }

    fn hideSkipOverlaysSoft(self: *AppState) void {
        self.seg_pill_tween.open = false;
        self.seg_pill_visible_secs = 0.0;
        self.seg_pill_shown_secs = 0.0;
        self.seg_undo_tween.open = false;
        self.seg_undo_visible_secs = 0.0;
        if (self.focus_zone == .playback_skip_segment) {
            self.focus_zone = .playback_osd;
        }
    }

    pub fn activeSkipSegment(self: *const AppState, allow_retired: bool) ?types.SkipSegment {
        if (!self.playback.active or self.skip_segments_mode == .off) return null;
        if (self.playback.dur_secs < 120.0) return null;
        const q = if (self.playback_queue.payload) |*p| p else return null;
        if (!q.active or !q.seekable or self.inCreditsWindow()) return null;
        const p = self.playback.displayPosSecs(self.seek_step);
        for (q.activeSegments()) |seg| {
            const bit = seg.kind.bit();
            if ((self.seg_consumed_mask & bit) != 0) continue;
            if (!allow_retired and (self.seg_retired_mask & bit) != 0) continue;
            if (p >= seg.start_secs and p < seg.end_secs - SEG_END_GUARD_SECS and (seg.end_secs - p) >= SEG_MIN_REMAINING_SECS) {
                return seg;
            }
        }
        return null;
    }

    pub fn isSkipUndoVisible(self: *const AppState) bool {
        if (!self.playback.active or self.playback.dur_secs < 120.0 or
            self.episode_tray.open or self.playback_rail.open or
            self.playback.skip_active or self.source_picker.open or self.pairing.open or
            self.resume_prompt.open or self.isOsdVisible() or self.isUpNextVisible())
        {
            return false;
        }
        return self.seg_undo_active and self.seg_undo_kind != null and
            (self.seg_undo_tween.open or self.seg_undo_tween.progress > OVERLAY_VISIBLE_EPS);
    }

    pub fn isSkipChipVisible(self: *const AppState) bool {
        if (!self.playback.active or self.episode_tray.open or self.playback_rail.open or
            self.playback.skip_active or self.source_picker.open or self.pairing.open or
            self.resume_prompt.open or self.isOsdVisible() or self.isUpNextVisible())
        {
            return false;
        }
        return self.seg_pill_tween.open or self.seg_pill_tween.progress > OVERLAY_VISIBLE_EPS or
            self.seg_press_flash_secs > 0.0 or self.isSkipUndoVisible();
    }

    fn emitAbsoluteSeek3(self: *AppState, target: f32, source: ?[]const u8) void {
        self.playback.pos_secs = target;
        self.playback.seek_settle_target_secs = target;
        self.playback.seek_settle_secs = SEEK_SETTLE_SECS;
        const pid = if (self.playback_queue.payload) |*q| q.playbackId() else "";
        var buf: [224]u8 = undefined;
        const cmd = if (pid.len > 0 and source != null)
            std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.3},\"relative\":false,\"playback_id\":\"{s}\",\"source\":\"{s}\"}}", .{ target, pid, source.? }) catch return
        else if (pid.len > 0)
            std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.3},\"relative\":false,\"playback_id\":\"{s}\"}}", .{ target, pid }) catch return
        else if (source != null)
            std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.3},\"relative\":false,\"source\":\"{s}\"}}", .{ target, source.? }) catch return
        else
            std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.3},\"relative\":false}}", .{target}) catch return;
        self.pushCommand(cmd);
    }

    fn executeSkipSegment(self: *AppState, seg: types.SkipSegment, is_auto: bool) void {
        const return_pos = self.playback.displayPosSecs(self.seek_step);
        var target = seg.end_secs + SEG_SKIP_EPS_SECS;
        var final_end = seg.end_secs;
        if (self.playback.dur_secs > 1.0) {
            target = @min(target, self.playback.dur_secs - 1.0);
        }
        self.seg_consumed_mask |= seg.kind.bit();
        self.seg_retired_mask &= ~seg.kind.bit();
        self.seg_back_retire_guard_secs = 0.0;

        if (is_auto) {
            self.seg_auto_fired_mask |= seg.kind.bit();
            // Chain adjacent exact segments (e.g., Recap immediately followed by Intro within 3s) into one seek.
            if (self.playback_queue.payload) |*q| {
                for (q.activeSegments()) |other| {
                    if (other.kind == seg.kind) continue;
                    if (!other.exact or !self.skip_segments_mode.allowsAutoSkip(other.kind)) continue;
                    if ((self.seg_consumed_mask & other.kind.bit()) != 0) continue;
                    if (other.start_secs >= seg.end_secs - 1.0 and other.start_secs <= target + SEG_CHAIN_GAP_SECS) {
                        self.seg_consumed_mask |= other.kind.bit();
                        self.seg_auto_fired_mask |= other.kind.bit();
                        final_end = other.end_secs;
                        target = other.end_secs + SEG_SKIP_EPS_SECS;
                        if (self.playback.dur_secs > 1.0) {
                            target = @min(target, self.playback.dur_secs - 1.0);
                        }
                    }
                }
            }
            self.seg_undo_seq +%= 1;
            if (self.seg_undo_seq == 0) self.seg_undo_seq = 1;
            self.seg_undo_return_secs = return_pos;
            self.seg_undo_skip_end_secs = final_end;
            self.seg_undo_active = true;
            self.seg_undo_kind = seg.kind;
            self.seg_undo_remaining_secs = SEG_UNDO_WINDOW_SECS;
            self.seg_undo_visible_secs = 0.0;
            self.seg_undo_tween.open = true;
            self.seg_pill_tween.snap(false);
            self.seg_pill_visible_secs = 0.0;
            self.seg_pill_shown_secs = 0.0;
            self.seg_press_flash_secs = 0.0;
            self.seg_press_kind = null;
            if (self.focus_zone == .playback_osd) {
                self.focus_zone = .playback_skip_segment;
            }
        } else {
            self.seg_undo_active = false;
            self.seg_undo_kind = null;
            self.seg_undo_tween.snap(false);
            self.seg_press_kind = seg.kind;
            self.seg_press_flash_secs = SEG_PRESS_FLASH_SECS;
            self.seg_pill_tween.open = false;
            self.seg_pill_visible_secs = 0.0;
            self.seg_pill_shown_secs = 0.0;
            if (self.focus_zone == .playback_skip_segment) {
                self.focus_zone = .playback_osd;
            }
        }

        self.emitAbsoluteSeek3(target, "skip_segment");
        self.syncPlaybackOverlayState();
    }

    pub fn undoAutoSkip(self: *AppState) void {
        if (!self.seg_undo_active) return;
        const seekable = if (self.playback_queue.payload) |*q| q.seekable else true;
        const target = self.playback.clampPos(self.seg_undo_return_secs);
        self.seg_undo_active = false;
        self.seg_undo_kind = null;
        self.seg_undo_remaining_secs = 0.0;
        self.seg_undo_visible_secs = 0.0;
        self.seg_undo_skip_end_secs = 0.0;
        self.seg_undo_tween.snap(false);
        if (self.focus_zone == .playback_skip_segment) {
            self.focus_zone = .playback_osd;
        }
        if (seekable) {
            self.emitAbsoluteSeek3(target, "skip_undo");
        }
        self.syncPlaybackOverlayState();
    }

    /// Invoked from Android when the Web Remote sends a `skip_segment` action.
    /// Validates both `playback_id` and `offer_id` at execution time on the GL thread so
    /// a late remote tap can never jump inside a newer episode, source, or different segment.
    pub fn triggerRemoteSkipSegment(self: *AppState, playback_id: []const u8, offer_id: []const u8) bool {
        if (!self.playback.active) return false;
        const q = if (self.playback_queue.payload) |*p| p else return false;
        if (!q.active or !q.seekable) return false;
        const cur_pid = q.playbackId();
        if (cur_pid.len > 0 and !std.mem.eql(u8, cur_pid, playback_id)) return false;

        if (self.seg_undo_active and self.seg_undo_kind != null and self.seg_undo_remaining_secs > 0.0) {
            var expected_buf: [64]u8 = undefined;
            const expected = std.fmt.bufPrint(&expected_buf, "undo:{s}:{d}", .{
                self.seg_undo_kind.?.wire(),
                self.seg_undo_seq,
            }) catch return false;
            if (std.mem.eql(u8, expected, offer_id)) {
                self.undoAutoSkip();
                return true;
            }
            return false;
        }

        const seg = self.activeSkipSegment(true) orelse return false;
        const start_ms: u64 = @intFromFloat(@round(@max(0.0, seg.start_secs) * 1000.0));
        const end_ms: u64 = @intFromFloat(@round(@max(0.0, seg.end_secs) * 1000.0));
        var expected_buf: [80]u8 = undefined;
        const expected = std.fmt.bufPrint(&expected_buf, "seg:{s}:{d}:{d}", .{
            seg.kind.wire(),
            start_ms,
            end_ms,
        }) catch return false;
        if (!std.mem.eql(u8, expected, offer_id)) return false;
        self.executeSkipSegment(seg, false);
        return true;
    }

    fn rearmSegmentsOnUserSeek(self: *AppState, target: f32) void {
        if (self.seg_undo_active) {
            self.seg_undo_active = false;
            self.seg_undo_kind = null;
            self.seg_undo_remaining_secs = 0.0;
            self.seg_undo_visible_secs = 0.0;
            self.seg_undo_tween.snap(false);
        }
        const q = if (self.playback_queue.payload) |*p| p else return;
        if (!q.active) return;
        for (q.activeSegments()) |seg| {
            if (target < seg.end_secs - SEG_REARM_SECS) {
                // Re-arm the manual pill on deliberate rewind; never clear `seg_auto_fired_mask`.
                self.seg_consumed_mask &= ~seg.kind.bit();
                self.seg_retired_mask &= ~seg.kind.bit();
            }
        }
        self.syncPlaybackOverlayState();
    }

    fn latchResumeOrigin(self: *AppState) void {
        const q = if (self.playback_queue.payload) |*p| p else return;
        if (!self.playback.active or !q.active or !q.suppress_auto_skip) return;
        if (self.seg_resume_origin_secs == null and self.playback.dur_secs >= 120.0) {
            self.seg_resume_origin_secs = self.playback.pos_secs;
        }
    }

    pub fn syncSkipSegmentVisibility(self: *AppState, snap: bool) void {
        self.latchResumeOrigin();
        const dur_invalid = self.playback.dur_secs < 120.0;
        const blocked = !self.playback.active or dur_invalid or self.skip_segments_mode == .off or
            self.episode_tray.open or self.playback_rail.open or self.playback.skip_active or
            self.source_picker.open or self.pairing.open or self.resume_prompt.open or
            self.isOsdVisible() or self.isUpNextVisible() or self.post_episode.active;
        if (blocked) {
            if (snap or dur_invalid) {
                self.seg_pill_tween.snap(false);
                self.seg_undo_tween.snap(false);
            } else {
                self.seg_pill_tween.open = false;
                self.seg_undo_tween.open = false;
            }
            self.seg_pill_visible_secs = 0.0;
            self.seg_undo_visible_secs = 0.0;
            if (self.focus_zone == .playback_skip_segment) {
                self.focus_zone = .playback_osd;
            }
            return;
        }

        if (self.seg_undo_active and self.seg_undo_kind != null) {
            if (snap) {
                self.seg_pill_tween.snap(false);
                self.seg_undo_tween.snap(true);
            } else {
                self.seg_pill_tween.open = false;
                self.seg_undo_tween.open = true;
            }
            if (self.focus_zone == .playback_osd) {
                self.focus_zone = .playback_skip_segment;
                self.seg_undo_visible_secs = 0.0;
            }
            return;
        }

        if (self.activeSkipSegment(false)) |seg| {
            const q = &self.playback_queue.payload.?;
            // Evaluate resume suppression dynamically against the latched resume origin so a
            // provisional IntroDB segment never permanently taints `seg_auto_fired_mask` if an
            // exact MKV chapter later arrives at a later timestamp.
            const resume_suppressed = q.suppress_auto_skip and
                (self.seg_resume_origin_secs == null or self.seg_resume_origin_secs.? >= seg.start_secs);
            if (q.segments_settled and !resume_suppressed and seg.exact and
                self.skip_segments_mode.allowsAutoSkip(seg.kind) and
                (self.seg_auto_fired_mask & seg.kind.bit()) == 0 and
                !self.playback.paused and self.playback.seek_settle_secs <= 0.0)
            {
                self.executeSkipSegment(seg, true);
                return;
            }
            if (self.seg_pill_kind != seg.kind) {
                self.seg_pill_kind = seg.kind;
                self.seg_pill_visible_secs = 0.0;
                self.seg_pill_shown_secs = 0.0;
            }
            if (snap) {
                self.seg_pill_tween.snap(true);
            } else {
                self.seg_pill_tween.open = true;
            }
            if (self.focus_zone == .playback_osd) {
                self.focus_zone = .playback_skip_segment;
                self.seg_pill_visible_secs = 0.0;
            }
        } else {
            if (snap) {
                self.seg_pill_tween.snap(false);
            } else {
                self.seg_pill_tween.open = false;
            }
            self.seg_pill_visible_secs = 0.0;
            self.seg_pill_shown_secs = 0.0;
            if (self.focus_zone == .playback_skip_segment) {
                self.focus_zone = .playback_osd;
            }
        }
    }

    pub fn trayAnimSlot(idx: usize) usize {
        return idx % MAX_TRAY_ANIM;
    }

    fn syncTrayCardAnims(self: *AppState, snap: bool) void {
        const q = if (self.playback_queue.payload) |*p| p else return;
        const s = snap or self.reduced_motion;
        const ep_focused = self.episode_tray.open and self.focus_zone == .playback_tray_episodes;
        // Slots repeat every MAX_TRAY_ANIM episodes. Animate only that many around the focused card
        // (about six fit on screen), so no episode further along overwrites a visible card's slot.
        const n = q.episodes.len;
        const first = @min(self.episode_tray.episode_idx -| MAX_TRAY_ANIM / 2, n -| MAX_TRAY_ANIM);
        const last = @min(first + MAX_TRAY_ANIM, n);
        for (q.episodes[first..last], first..) |*ep, ei| {
            const slot = trayAnimSlot(ei);
            const focused = ep_focused and ei == self.episode_tray.episode_idx;
            const is_playing_ep = ep.unit().eql(q.currentUnit());
            const watched = if (ep.progress) |pr| pr.watched else false;
            const target_scale: f32 = if (focused) FOCUS_SCALE_LANDSCAPE else 1.0;
            const target_lum: f32 = if (focused) 1.0 else if (is_playing_ep) 0.88 else if (watched) 0.58 else 0.78;
            const target_halo: f32 = if (focused) 1.0 else 0.0;
            self.episode_tray.card_anims[slot].scale.setTarget(target_scale, s);
            self.episode_tray.card_anims[slot].luminance.setTarget(target_lum, s);
            self.episode_tray.card_anims[slot].halo.setTarget(target_halo, s);
        }
    }

    fn syncPlaybackOverlayState(self: *AppState) void {
        const tray_bit: u8 = if (self.episode_tray.open) 1 else 0;
        const up_next_bit: u8 = if (self.isUpNextVisible()) 2 else 0;
        const post_bit: u8 = if (self.post_episode.active) 4 else 0;
        const prompt_bit: u8 = if (self.resume_prompt.open) 8 else 0;
        const skip_bit: u8 = if (self.isSkipChipVisible()) 16 else 0;
        const undo_code: u8 = if (self.seg_undo_active and self.seg_undo_kind != null and self.seg_undo_remaining_secs > 0.0)
            @as(u8, @backingInt(self.seg_undo_kind.?)) + 1
        else
            0;
        const undo_seq: u32 = if (undo_code != 0) self.seg_undo_seq else 0;
        const consumed = self.seg_consumed_mask;
        const pid = if (self.playback_queue.payload) |*q| q.playbackId() else "";
        const flags = tray_bit | up_next_bit | post_bit | prompt_bit | skip_bit;
        const same_pid = std.mem.eql(u8, self.last_overlay_playback_id_buf[0..self.last_overlay_playback_id_len], pid);
        if (flags == self.last_overlay_flags and
            undo_code == self.last_overlay_undo_kind and
            consumed == self.last_overlay_consumed_mask and
            undo_seq == self.last_overlay_undo_seq and
            same_pid) return;
        self.last_overlay_flags = flags;
        self.last_overlay_undo_kind = undo_code;
        self.last_overlay_consumed_mask = consumed;
        self.last_overlay_undo_seq = undo_seq;
        const pid_copy = @min(pid.len, self.last_overlay_playback_id_buf.len);
        @memcpy(self.last_overlay_playback_id_buf[0..pid_copy], pid[0..pid_copy]);
        self.last_overlay_playback_id_len = pid_copy;
        const undo_json: []const u8 = switch (undo_code) {
            1 => "\"recap\"",
            2 => "\"intro\"",
            3 => "\"credits\"",
            4 => "\"preview\"",
            else => "null",
        };
        var buf: [448]u8 = undefined;
        const msg = if (pid.len > 0)
            std.fmt.bufPrint(
                &buf,
                "{{\"cmd\":\"playback_overlay_state\",\"tray_open\":{s},\"up_next_visible\":{s},\"post_episode_active\":{s},\"resume_prompt_open\":{s},\"skip_visible\":{s},\"skip_undo_kind\":{s},\"skip_undo_seq\":{d},\"skip_consumed_mask\":{d},\"playback_id\":\"{s}\"}}",
                .{
                    if (tray_bit != 0) "true" else "false",
                    if (up_next_bit != 0) "true" else "false",
                    if (post_bit != 0) "true" else "false",
                    if (prompt_bit != 0) "true" else "false",
                    if (skip_bit != 0) "true" else "false",
                    undo_json,
                    undo_seq,
                    consumed,
                    pid,
                },
            ) catch return
        else
            std.fmt.bufPrint(
                &buf,
                "{{\"cmd\":\"playback_overlay_state\",\"tray_open\":{s},\"up_next_visible\":{s},\"post_episode_active\":{s},\"resume_prompt_open\":{s},\"skip_visible\":{s},\"skip_undo_kind\":{s},\"skip_undo_seq\":{d},\"skip_consumed_mask\":{d}}}",
                .{
                    if (tray_bit != 0) "true" else "false",
                    if (up_next_bit != 0) "true" else "false",
                    if (post_bit != 0) "true" else "false",
                    if (prompt_bit != 0) "true" else "false",
                    if (skip_bit != 0) "true" else "false",
                    undo_json,
                    undo_seq,
                    consumed,
                },
            ) catch return;
        self.pushCommand(msg);
    }

    fn syncTrayScroll(self: *AppState, snap: bool) void {
        const q = if (self.playback_queue.payload) |*p| p else {
            if (snap or self.reduced_motion) self.episode_tray.scroll_x.snap(0.0) else self.episode_tray.scroll_x.setTarget(0.0, false);
            return;
        };
        const n = q.episodes.len;
        if (n == 0) {
            if (snap or self.reduced_motion) self.episode_tray.scroll_x.snap(0.0) else self.episode_tray.scroll_x.setTarget(0.0, false);
            return;
        }
        const total_w = @as(f32, @floatFromInt(n)) * TRAY_CARD_PITCH - TRAY_CARD_GAP;
        const max_scroll = @max(0.0, total_w - TRAY_STRIP_WIDTH);
        const focused_x = @as(f32, @floatFromInt(@min(self.episode_tray.episode_idx, n - 1))) * TRAY_CARD_PITCH;
        const center_offset = (TRAY_STRIP_WIDTH - TRAY_CARD_W) * 0.5;
        const target = std.math.clamp(focused_x - center_offset, 0.0, max_scroll);
        if (snap or self.reduced_motion) self.episode_tray.scroll_x.snap(target) else self.episode_tray.scroll_x.setTarget(target, false);
    }

    fn preparePostEpisodeFromQueue(self: *AppState, q: *const types.PlaybackQueuePayload) void {
        var pe = &self.post_episode;
        pe.active = true;
        pe.series_id_len = copyClipped(&pe.series_id_buf, q.series_id);
        pe.show_title_len = copyClipped(&pe.show_title_buf, q.show_title);
        pe.completed_season = q.current_season;
        pe.completed_episode = q.current_episode;
        pe.completed_work_id = q.current_work_id;
        pe.completed_title_len = copyClipped(&pe.completed_title_buf, q.episode_title);
        pe.backdrop_len = if (q.backdrop_path) |bp| copyClipped(&pe.backdrop_buf, bp) else 0;
        const still_src: ?[]const u8 = if (q.next_episode) |*nxt|
            (nxt.still_path orelse q.current_still_path orelse q.backdrop_path)
        else
            (q.current_still_path orelse q.backdrop_path);
        pe.still_len = if (still_src) |sp| copyClipped(&pe.still_buf, sp) else 0;
        pe.still_is_next_episode = if (q.next_episode) |*nxt| nxt.still_path != null else false;
        pe.has_seasons_or_episodes = q.seasons.len > 0 or q.episodes.len > 0;
        if (q.next_episode) |*nxt| {
            pe.has_next = true;
            pe.next_season = nxt.season;
            pe.next_host = nxt.host();
            pe.next_episode = nxt.episode;
            pe.next_title_len = copyClipped(&pe.next_title_buf, nxt.title);
            pe.next_overview_len = copyClipped(&pe.next_overview_buf, nxt.overview);
            pe.next_runtime_mins = nxt.runtime_mins;
            pe.next_watched = nxt.watched orelse self.isQueueEpisodeWatched(nxt.unit());
            pe.action = .play_next;
            pe.countdown_active = !q.is_wrestling and self.auto_play_next_enabled and !self.up_next_countdown_cancelled and !self.up_next_countdown_emitted;
            pe.countdown_secs = if (pe.countdown_active) POST_EPISODE_COUNTDOWN_SECS else 0.0;
        } else {
            pe.has_next = false;
            pe.next_title_len = 0;
            pe.next_overview_len = 0;
            pe.next_runtime_mins = null;
            pe.next_watched = false;
            pe.still_is_next_episode = false;
            pe.action = if (pe.has_seasons_or_episodes) .episodes else .back_to_show;
            pe.countdown_active = false;
            pe.countdown_secs = 0.0;
        }
        pe.countdown_emitted = false;
    }

    pub fn openEpisodeTray(self: *AppState) void {
        const q = if (self.playback_queue.payload) |*p| p else return;
        if (!q.active) return;
        self.commitPendingSkip(false);
        if (self.playback_rail.open) self.closePlaybackRail();
        const s = self.reduced_motion;
        self.playback.osd_timer = 0.0;
        self.playback.osd_control = .play_pause;
        self.osd_dismissed_by_back = true;
        self.osd_alpha.setTarget(0.0, s);
        self.up_next_tween.open = false;
        self.up_next_visible_secs = 0.0;
        self.hideSkipOverlaysSoft();
        if (self.up_next_countdown_active) {
            self.up_next_countdown_cancelled = true;
        }
        self.resetUpNextCountdown(false);
        if (self.tray_hint_uses < TRAY_HINT_RETIRE_USES) {
            self.tray_hint_uses += 1;
        }
        if (self.post_episode.active) {
            self.post_episode.countdown_active = false;
            self.episode_tray.return_zone = .post_episode_actions;
        } else {
            self.episode_tray.return_zone = .playback_osd;
        }
        self.episode_tray.loading_season = null;
        self.episode_tray.loading_secs = 0.0;
        if (findSeasonIndex(q.seasons, q.loaded_season)) |si| {
            self.episode_tray.season_idx = si;
        } else {
            self.episode_tray.season_idx = 0;
        }
        if (findEpisodeIndex(q.episodes, q.currentUnit())) |i| {
            self.episode_tray.episode_idx = i;
        } else if (self.episode_tray.episode_idx >= q.episodes.len) {
            self.episode_tray.episode_idx = 0;
        }
        self.episode_tray.open = true;
        self.episode_tray.tween.open = true;
        self.focus_zone = .playback_tray_episodes;
        self.syncTrayScroll(true);
        self.syncTrayCardAnims(true);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    pub fn closeEpisodeTray(self: *AppState) void {
        self.closeEpisodeTrayEx(false);
    }

    pub fn closeEpisodeTrayEx(self: *AppState, return_to_osd: bool) void {
        if (!self.episode_tray.open) return;
        self.episode_tray.open = false;
        self.episode_tray.loading_season = null;
        self.episode_tray.loading_secs = 0.0;
        self.episode_tray.tween.open = false;
        if (self.playback.active) {
            self.focus_zone = .playback_osd;
            if (return_to_osd) {
                self.playback.osd_control = .play_pause;
                self.wakeOsd();
            } else {
                self.playback.osd_control = .scrub;
                self.syncUpNextVisibility(false);
            }
        } else if (self.post_episode.active) {
            self.focus_zone = .post_episode_actions;
        } else {
            self.restoreScreenFocus(self.episode_tray.return_zone);
        }
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    fn exitPostEpisode(self: *AppState) void {
        self.post_episode.active = false;
        self.post_episode.countdown_active = false;
        self.post_episode.countdown_emitted = false;
        self.post_episode.tween.snap(false);
        if (self.episode_tray.open) {
            self.episode_tray.open = false;
            self.episode_tray.tween.snap(false);
        }
        self.episode_tray.loading_season = null;
        self.up_next_tween.snap(false);
        self.up_next_visible_secs = 0.0;
        self.resetSkipSegmentState(true);
        self.playback_queue.deinit(self.allocator);
        self.restoreScreenFocus(self.playback_return_zone);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    /// Hydrates active episodic playback queue, season strip, and credits/post-episode Up Next metadata.
    pub fn setPlaybackQueueJson(self: *AppState, json_bytes: []const u8) !void {
        var next = try json_parse.parsePlaybackQueuePayload(self.allocator, json_bytes);
        const prev_active = self.playback_queue.active();
        const next_pid = next.playbackId();
        const same_pid = next_pid.len == 0 or
            std.mem.eql(u8, self.up_next_playback_id_buf[0..self.up_next_playback_id_len], next_pid);
        const same_ep = next.active and
            self.up_next_episode.eql(next.currentUnit()) and
            std.mem.eql(u8, self.up_next_episode_id_buf[0..self.up_next_episode_id_len], next.series_id);
        const new_playback = !next.active or !prev_active or !same_ep or !same_pid;
        const switched_season = self.episode_tray.loading_season == next.loaded_season;
        if (self.episode_tray.open and !new_playback and !switched_season) {
            // A late season response can still carry live playback updates. Keep the
            // selected strip and rows together, and let the old payload free the stale ones.
            const prev = &self.playback_queue.payload.?;
            if (next.loaded_season != prev.loaded_season) {
                std.mem.swap([]types.SeasonSummary, &prev.seasons, &next.seasons);
                std.mem.swap([]types.EpisodeItem, &prev.episodes, &next.episodes);
                next.loaded_season = prev.loaded_season;
            }
        }

        if (new_playback) {
            // Item change / queue end / a new playback of the same episode (source switch,
            // restart): Credit Dark never carries over (hard invariant).
            self.credit_dark.snap(false);
        }
        if (!next.active) {
            self.up_next_dismissed = false;
            self.up_next_visible_secs = 0.0;
            self.resetUpNextCountdown(true);
            self.up_next_episode_id_len = 0;
            self.up_next_playback_id_len = 0;
            self.episode_tray.open = false;
            self.episode_tray.loading_season = null;
            self.episode_tray.loading_secs = 0.0;
            self.episode_tray.tween.snap(false);
            self.up_next_tween.snap(false);
            self.resetSkipSegmentState(true);
        } else if (!prev_active or !same_ep) {
            self.up_next_dismissed = false;
            self.up_next_visible_secs = 0.0;
            self.resetUpNextCountdown(true);
            self.up_next_tween.snap(false);
            self.resetSkipSegmentState(true);
            if (self.focus_zone == .playback_up_next) {
                self.focus_zone = .playback_osd;
            }
            if (prev_active and !same_ep) {
                // Zero previous episode timestamps before syncUpNextVisibility runs so the
                // ending timestamps of episode N can never trigger Up Next on episode N+1.
                self.playback.pos_secs = 0.0;
                self.playback.dur_secs = 0.0;
                self.playback.clearSkip();
                self.resetHouseLights();
                if (self.playback_rail.open) self.closePlaybackRail();
                if (self.resume_prompt.open and self.resume_prompt.resolving) {
                    self.closeResumePromptInternal(false, false);
                }
                if (self.playback.active and !next.ended and !self.episode_tray.open and !self.source_picker.open and !self.resume_prompt.open) {
                    self.wakeOsd();
                }
            }
            self.up_next_episode_id_len = copyClipped(&self.up_next_episode_id_buf, next.series_id);
            self.up_next_playback_id_len = copyClipped(&self.up_next_playback_id_buf, next_pid);
            self.up_next_episode = next.currentUnit();
            if (next.show_title.len > 0) {
                self.playback_dye = self.resolveDyeForTitle(next.show_title);
                self.ui_dye.setTarget(self.activeUiDyeId());
            }
        } else if (!same_pid) {
            // Same episode switched to a new source/stream: reset segment masks and active Up Next
            // presentation so the new stream never inherits the old stream's countdown or Credit Dark.
            self.resetSkipSegmentState(true);
            self.up_next_tween.snap(false);
            self.up_next_visible_secs = 0.0;
            self.resetUpNextCountdown(false);
            if (self.focus_zone == .playback_up_next) {
                self.focus_zone = .playback_osd;
            }
            self.up_next_playback_id_len = copyClipped(&self.up_next_playback_id_buf, next_pid);
        }

        if (next.active) {
            if (switched_season or new_playback) {
                self.episode_tray.loading_season = null;
                self.episode_tray.loading_secs = 0.0;
            }
            if (!self.episode_tray.open or switched_season or new_playback) {
                self.episode_tray.season_idx = findSeasonIndex(next.seasons, next.loaded_season) orelse 0;
                self.episode_tray.episode_idx = findEpisodeIndex(next.episodes, next.currentUnit()) orelse 0;
            } else if (next.episodes.len == 0) {
                self.episode_tray.episode_idx = 0;
            } else if (self.episode_tray.episode_idx >= next.episodes.len) {
                self.episode_tray.episode_idx = next.episodes.len - 1;
            }
        }

        const same_post = next.active and next.ended and
            self.post_episode.active and
            next.currentUnit().eql(.{
                .season = self.post_episode.completed_season,
                .episode = self.post_episode.completed_episode,
                .work_id = self.post_episode.completed_work_id,
            }) and
            std.mem.eql(u8, self.post_episode.seriesId(), next.series_id);

        self.playback_queue.deinit(self.allocator);
        self.playback_queue.payload = next;

        if (next.active and next.ended) {
            const cur = &self.playback_queue.payload.?;
            if (same_post) {
                self.post_episode.next_watched = if (cur.next_episode) |*nxt|
                    (nxt.watched orelse self.isQueueEpisodeWatched(nxt.unit()))
                else
                    false;
            } else {
                self.preparePostEpisodeFromQueue(cur);
            }
        }

        if (next.active and (!self.episode_tray.open or switched_season or new_playback)) {
            self.syncTrayScroll(true);
            self.syncTrayCardAnims(true);
        } else if (!next.active) {
            self.episode_tray.scroll_x.snap(0.0);
        } else if (self.episode_tray.open) {
            self.syncTrayCardAnims(false);
        }
        if (next.active and next.ended and !self.playback.active and !same_post) {
            self.episode_tray.open = false;
            self.episode_tray.tween.snap(false);
            self.up_next_tween.open = false;
            self.up_next_visible_secs = 0.0;
            self.resetUpNextCountdown(false);
            self.focus_zone = .post_episode_actions;
            self.post_episode.tween.open = true;
        }
        self.syncUpNextVisibility(false);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    pub fn setPlaybackState(
        self: *AppState,
        playing: bool,
        paused: bool,
        pos_secs: f32,
        dur_secs: f32,
        title: []const u8,
        badge: []const u8,
    ) void {
        if (playing and self.playback_stop_pending) return;
        if (!playing) {
            self.playback_stop_pending = false;
            self.playback_stop_pending_secs = 0.0;
        }

        const was_active = self.playback.active;
        const was_paused = self.playback.paused;
        const was_trailer_live = self.trailer_surface_ready;
        // Feature starting from idle closes any open pre-playback overlay (Source Picker, The Cue,
        // Pairing) before `playback.active` flips so each modal restores the underlying screen zone
        // and `playback_return_zone` captures it cleanly instead of inheriting a stale prior zone.
        if (playing and !was_active) {
            self.closeHousehold();
            self.post_episode.active = false;
            self.post_episode.countdown_active = false;
            self.post_episode.countdown_emitted = false;
            self.post_episode.tween.snap(false);
            if (self.source_picker.open) self.closeSourcePicker();
            if (self.resume_prompt.open) self.closeResumePromptInternal(false, false);
            if (self.pairing.open) self.closePairingModal();
            self.playback_dye = self.resolveDyeForTitle(title);
        }
        self.playback.active = playing;
        var suppress_wake = false;
        if (playing and self.osd_resume_pending) {
            if (paused) {
                self.playback.paused = false;
                suppress_wake = true;
            } else {
                self.osd_resume_pending = false;
                self.osd_resume_pending_secs = 0.0;
                self.playback.paused = false;
                suppress_wake = true;
            }
        } else {
            self.playback.paused = paused;
        }
        if (!self.playback.paused or !playing or self.playback.paused != was_paused) {
            // Resumed (remote Play/Pause handled natively by the shell), stopped, or toggled:
            // House Lights lifts on the same frame and the idle timer restarts.
            if (self.house_veil.on and !self.playback.paused) self.playback.osd_control = .scrub;
            self.liftHouseLights();
        }
        const prev_pos = self.playback.pos_secs;
        const was_settling = self.playback.seek_settle_secs > 0.0;
        self.playback.pos_secs = types.sanitizeSecs(pos_secs);
        self.playback.dur_secs = types.sanitizeSecs(dur_secs);
        if (self.playback.seek_settle_secs > 0.0 and
            @abs(self.playback.pos_secs - self.playback.seek_settle_target_secs) <= 5.0)
        {
            self.playback.seek_settle_secs = 0.0;
        }
        // External (e.g. phone-remote) scrub while Undo is active or an ignored auto-skip seek.
        // Normal hidden-OSD forward playback may advance `pos_secs` by several seconds between
        // pushes, so only backward jumps re-arm consumed segments, while Undo checks its expected
        // post-skip playback envelope.
        if (playing and was_active and !was_settling and self.playback.seek_settle_secs <= 0.0) {
            if (self.playback.dur_secs >= 120.0 and self.playback.pos_secs < prev_pos - 2.0) {
                self.rearmSegmentsOnUserSeek(self.playback.pos_secs);
            } else if (self.seg_undo_active and self.seg_undo_skip_end_secs > 0.0) {
                const elapsed = @max(0.0, SEG_UNDO_WINDOW_SECS - self.seg_undo_remaining_secs);
                if (self.playback.pos_secs < self.seg_undo_skip_end_secs - 2.0) {
                    // Seek never landed past the skipped segment: retract Undo and restore the manual offer.
                    if (self.seg_undo_kind) |k| self.seg_consumed_mask &= ~k.bit();
                    self.seg_undo_active = false;
                    self.seg_undo_kind = null;
                    self.seg_undo_remaining_secs = 0.0;
                    self.seg_undo_skip_end_secs = 0.0;
                    self.seg_undo_tween.snap(false);
                    if (self.focus_zone == .playback_skip_segment) self.focus_zone = .playback_osd;
                } else if (self.playback.pos_secs > self.seg_undo_skip_end_secs + elapsed + 3.0) {
                    // Viewer scrubbed forward externally (e.g. phone remote) while Undo was open.
                    self.seg_undo_active = false;
                    self.seg_undo_kind = null;
                    self.seg_undo_remaining_secs = 0.0;
                    self.seg_undo_skip_end_secs = 0.0;
                    self.seg_undo_tween.snap(false);
                    if (self.focus_zone == .playback_skip_segment) self.focus_zone = .playback_osd;
                }
            }
        }
        self.playback.setTitle(title);
        self.playback.setBadge(badge);

        if (playing) {
            self.trailer_surface_ready = false;
            self.trailer_active = false;
            self.post_episode.active = false;
            self.post_episode.countdown_active = false;
            self.post_episode.countdown_emitted = false;
            self.post_episode.tween.snap(false);
            if (self.pairing.open) self.closePairingModal();
            self.closeLibraryFilters();
            if (!was_active) {
                self.playback.clearSkip();
                self.resetSkipSegmentState(true);
                if (self.detail_history_state != .idle) self.resetDetailHistory();
                self.playback.osd_control = .scrub;
                self.playback_rail.open = false;
                self.playback_rail.chapters = false;
                self.playback_rail.slide.set(false, true);
                self.playback_rail.other_langs_expanded = false;
                self.osd_dismissed_by_back = false;
                self.osd_resume_pending = false;
                self.osd_resume_pending_secs = 0.0;
                if (self.isValidScreenZone(self.focus_zone)) {
                    self.playback_return_zone = self.focus_zone;
                } else if (!self.isValidScreenZone(self.playback_return_zone)) {
                    self.playback_return_zone = self.defaultScreenZone();
                }
            }
            if (!self.episode_tray.open and !self.playback_rail.open and !self.resume_prompt.open and (!was_active or (!suppress_wake and self.playback.paused != was_paused))) {
                self.wakeOsd();
            }
            if (!self.household.open() and !self.source_picker.open and !self.episode_tray.open and !self.playback_rail.open and !self.resume_prompt.open and self.focus_zone != .playback_up_next and self.focus_zone != .playback_skip_segment) {
                self.focus_zone = .playback_osd;
            }
            self.syncUpNextVisibility(false);
        } else {
            const is_trailer_live = std.mem.eql(u8, badge, "TRAILER");
            const is_terminal = std.mem.eql(u8, badge, "TRAILER_STOPPED") or
                std.mem.eql(u8, badge, "TRAILER_FAILED") or
                std.mem.eql(u8, badge, "TRAILER_ENDED");
            if (is_terminal or (badge.len == 0 and was_trailer_live)) {
                // Trailer failed, finished or was stopped: restore the static still cleanly.
                self.trailer_active = false;
                self.trailer_surface_ready = false;
                self.trailer_wait_secs = 0.0;
            } else {
                // Only trust a live trailer surface we actually asked for (late callbacks after stop_trailer are ignored).
                self.trailer_surface_ready = is_trailer_live and self.trailer_active;
                if (self.trailer_surface_ready) self.trailer_wait_secs = 0.0;
            }
            if (was_active) {
                self.teardownPlaybackState(false);
                if (self.source_picker.open) {
                    // Playback stopped underneath the picker: close it and return to the screen below.
                    self.closeSourcePicker();
                }
                if (self.post_episode.active) {
                    self.focus_zone = .post_episode_actions;
                    self.post_episode.tween.open = true;
                } else {
                    self.restoreScreenFocus(self.playback_return_zone);
                }
                if (self.isHistoryTab()) {
                    self.requestFeed(1, false);
                }
                self.refreshLibraryAfterWatching();
                self.refreshClips();
            }
        }
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    /// True while the playback overlay is on screen (awake, paused, or still visibly fading from
    /// auto-hide). Once explicitly dismissed (Back, or Up from the scrub bar), returns false
    /// immediately so a following Back stops playback and Down wakes Tier 1 without waiting out
    /// the ~200ms fade tail.
    pub fn isOsdVisible(self: *const AppState) bool {
        if (self.osd_alpha.target > 0.01) return true;
        if (!self.osd_dismissed_by_back and self.osd_alpha.value > 0.01) return true;
        return false;
    }

    pub fn wakeOsd(self: *AppState) void {
        self.liftHouseLights();
        self.playback.osd_timer = OSD_AUTO_HIDE_SECS;
        self.osd_dismissed_by_back = false;
        self.osd_resume_pending = false;
        self.osd_resume_pending_secs = 0.0;
        self.osd_alpha.setTarget(1.0, self.reduced_motion);
        self.up_next_tween.open = false;
        self.up_next_visible_secs = 0.0;
        self.hideSkipOverlaysSoft();
        if (self.up_next_countdown_active) {
            self.up_next_countdown_cancelled = true;
        }
        self.resetUpNextCountdown(false);
        if (self.focus_zone == .playback_up_next) self.focus_zone = .playback_osd;
        self.syncPlaybackOverlayState();
    }

    fn dismissOsd(self: *AppState) void {
        self.commitPendingSkip(false);
        self.playback.skip_linger_secs = 0.0;
        self.playback.osd_timer = 0.0;
        self.playback.osd_control = .scrub;
        self.osd_dismissed_by_back = true;
        self.seg_retired_mask = 0;
        self.osd_alpha.setTarget(0.0, self.reduced_motion);
        if (self.playback.paused) {
            self.playback.paused = false;
            self.osd_resume_pending = true;
            self.osd_resume_pending_secs = 0.0;
            self.pushCommand("{\"cmd\":\"playback_play\"}");
        }
        self.syncUpNextVisibility(false);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    /// Shared playback teardown used by shell-stopped playback, `stopPlayback`, and `goHome`.
    /// `full_teardown` also dismisses Post-Episode / Up Next / queue state (kept on natural end).
    fn teardownPlaybackState(self: *AppState, full_teardown: bool) void {
        if (self.household.return_zone == .playback_osd) self.household.close();
        self.playback.clearSkip();
        self.playback.osd_timer = 0.0;
        self.playback.osd_control = .scrub;
        self.playback.clearTracks(self.allocator);
        self.playback_rail.open = false;
        self.playback_rail.chapters = false;
        self.playback_rail.slide.set(false, true);
        self.playback_rail.other_langs_expanded = false;
        self.clearPlaybackInfo();
        self.resetHouseLights();
        self.credit_dark.snap(false);
        self.osd_dismissed_by_back = false;
        self.osd_resume_pending = false;
        self.osd_resume_pending_secs = 0.0;
        self.osd_alpha.setTarget(0.0, self.reduced_motion);
        self.episode_tray.open = false;
        self.episode_tray.loading_season = null;
        self.episode_tray.tween.snap(false);
        self.up_next_visible_secs = 0.0;
        self.resetSkipSegmentState(true);
        if (full_teardown) {
            self.up_next_tween.snap(false);
            self.up_next_dismissed = false;
            self.resetUpNextCountdown(true);
            self.post_episode.active = false;
            self.post_episode.countdown_active = false;
            self.post_episode.countdown_emitted = false;
            self.post_episode.tween.snap(false);
            self.playback_queue.deinit(self.allocator);
        } else {
            self.up_next_tween.open = false;
            self.resetUpNextCountdown(false);
        }
    }

    fn stopPlayback(self: *AppState) void {
        self.pushCommand("{\"cmd\":\"stop\"}");
        self.playback.active = false;
        self.playback.paused = false;
        self.playback_stop_pending = true;
        self.playback_stop_pending_secs = 0.0;
        self.teardownPlaybackState(true);
        self.restoreScreenFocus(self.playback_return_zone);
        if (self.isHistoryTab()) {
            self.requestFeed(1, false);
        }
        self.refreshLibraryAfterWatching();
        self.refreshClips();
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    // =============================================================================
    // Queries used by UI
    // =============================================================================

    pub fn drawerOpen(self: *const AppState) bool {
        return self.drawer.open;
    }

    pub fn drawerT(self: *const AppState) f32 {
        return self.drawer.eased();
    }

    pub fn searchQuery(self: *const AppState) []const u8 {
        return self.search_query_buf[0..self.search_query_len];
    }

    fn setSearchQueryRaw(self: *AppState, q: []const u8) void {
        const n = utf8Floor(q, self.search_query_buf.len);
        @memcpy(self.search_query_buf[0..n], q[0..n]);
        self.search_query_len = n;
    }

    /// True when the active discovery catalog provides categories for `(section, group)`.
    pub fn hasDiscoveredGroup(self: *const AppState, group: []const u8) bool {
        const d = self.discovery orelse return false;
        const sec = self.section.railSectionKey();
        for (d.categories) |c| {
            if (std.mem.eql(u8, c.section, sec) and std.mem.eql(u8, c.group, group)) return true;
        }
        return false;
    }

    /// A tab that turns into a discovery-backed category strip for one section.
    pub const TabPromotion = struct {
        /// Discovery `group` whose categories fill the strip.
        group: []const u8,
        /// Tab bar label while promoted.
        label: []const u8,
        /// Lowercase noun for one strip entry (footer `Switch studio`, empty `Try another studio.`).
        noun: []const u8,
    };

    /// The one table of tab promotions. Slot 3 reads the same everywhere:
    /// `Continue Watching | Trending | Studios / Networks | Genres | Lists | History`
    /// (Anime also promotes Trending to `This Season`).
    fn tabPromotionFor(section: types.Section, tab: types.FilterTab) ?TabPromotion {
        return switch (section) {
            .anime => switch (tab) {
                .trending => .{ .group = "season", .label = "This Season", .noun = "season" },
                .popular => .{ .group = "studio", .label = "Studios", .noun = "studio" },
                else => null,
            },
            .movies => if (tab == .popular) .{ .group = "studio", .label = "Studios", .noun = "studio" } else null,
            .tv_shows => if (tab == .popular) .{ .group = "network", .label = "Networks", .noun = "network" } else null,
            .wrestling => switch (tab) {
                .trending => .{ .group = "this_week", .label = "This Week", .noun = "show" },
                .popular => .{ .group = "promotion", .label = "Promotions", .noun = "promotion" },
                .genres => .{ .group = "show", .label = "Shows", .noun = "show" },
                .lists => .{ .group = "event", .label = "Events", .noun = "event" },
                else => null,
            },
            .search, .settings, .saved, .library => null,
        };
    }

    /// Separate `Newly Ready` Home rails are retired; arrivals graduate straight into `Saved`.
    fn readyRail(_: *const AppState) ?*const types.HomeRail {
        return null;
    }

    fn clearLibraryContinueRail(self: *AppState) void {
        if (self.library_continue_rail.items.len > 0) {
            self.allocator.free(self.library_continue_rail.items);
            self.library_continue_rail.items = &.{};
        }
    }

    fn rebuildLibraryContinueRail(self: *AppState) void {
        self.clearLibraryContinueRail();
        const home = if (self.home) |*h| h else return;
        var list: std.ArrayList(types.MediaItem) = .empty;
        defer list.deinit(self.allocator);
        for (home.rails) |*r| {
            if (!isContinueWatchingRail(r)) continue;
            for (r.items) |it| {
                var dup = false;
                for (list.items) |existing| {
                    if (mediaIdsMatch(existing.id, it.id)) {
                        dup = true;
                        break;
                    }
                }
                if (!dup) list.append(self.allocator, it) catch return;
            }
        }
        std.mem.sort(types.MediaItem, list.items, {}, struct {
            fn lessThan(_: void, a: types.MediaItem, b: types.MediaItem) bool {
                const ta = if (a.progress) |p| (p.last_played_epoch orelse 0) else 0;
                const tb = if (b.progress) |p| (p.last_played_epoch orelse 0) else 0;
                return ta > tb;
            }
        }.lessThan);
        self.library_continue_rail.items = list.toOwnedSlice(self.allocator) catch return;
    }

    /// Whether the session is still where it opened, untouched and with nothing over it.
    fn canLand(self: *const AppState) bool {
        if (self.user_navigated or self.screen_mode != .browse or self.drawer.open or self.playback.active or
            self.post_episode.active or self.source_picker.open or self.pairing.open or
            self.resume_prompt.open or self.household.open()) return false;
        return self.tab == .continue_watching and (self.section == .movies or self.section == self.landing_section or
            (self.library_only and self.section == .library));
    }

    /// Opens a library-only session in Library, on Continue Watching while there is something in it.
    /// As with `maybeApplyContinueLanding`, a saved Home picks the tab provisionally and the first live
    /// one settles it. `settling` says this is such a Home. Returns whether it landed.
    fn maybeApplyLibraryLanding(self: *AppState, settling: bool) bool {
        if (!self.library_only or !self.initial_home_loaded or self.library_landing_applied) return false;
        const again = self.section == .library;
        if (again and !settling) return false;
        // The first live Home is the last to move a landing, even when something over it holds it back.
        if (again) self.library_landing_applied = self.live_home_loaded;
        // Home can beat the first discovery, so this also overrides `maybeApplyContinueLanding`.
        if (!self.canLand()) return false;
        self.library_landing_applied = self.live_home_loaded;
        const was_cw = self.isContinueWatchingTab();
        const to_cw = self.library_continue_rail.items.len > 0;
        // Still nothing to continue: the wall that opened instead stays as it is.
        if (again and !was_cw and !to_cw) return false;
        // On the same rail the caller knows whether the card changed.
        if (!again or was_cw != to_cw) self.onFocusedCardMoved();
        self.landing_section = .movies;
        self.section = .library;
        self.blurLibraryControls();
        self.focused_item_idx = 0;
        self.library_tab_idx = self.defaultLibraryTabIndex();
        if (self.activeLibraryTabKind() == .continue_watching) {
            if (again and !was_cw) {
                self.abandonFeedRequest();
                self.requestLibraryFacets(); // this tab has none, which drops the wall's request
            }
            self.focus_zone = if (self.gridCount() > 0) .content_grid else .top_tabs;
        } else {
            self.focus_zone = .top_tabs;
            self.loadLibraryTab();
        }
        self.clampSelection();
        self.syncFocusTargets(false);
        self.snapGridScroll();
        return true;
    }

    /// Opens the session on whichever of Movies, TV Shows and Anime was watched last, and on its first
    /// card if it has one. A saved Home picks it provisionally and the first live one settles it: a
    /// later Home never moves the viewer. Returns whether it landed.
    fn maybeApplyContinueLanding(self: *AppState) bool {
        if (self.library_only or !self.canLand()) return false;
        var latest: types.Section = .movies;
        var latest_at: ?i64 = null;
        // In tie order: without timestamps, Movies keeps the landing.
        for ([_]types.Section{ .movies, .tv_shows, .anime }) |section| {
            const rail = self.continueRail(section) orelse continue;
            for (rail.items) |*item| {
                const at = if (item.progress) |p| (p.last_played_epoch orelse 0) else 0;
                if (latest_at == null or at > latest_at.?) {
                    latest = section;
                    latest_at = at;
                }
            }
        }
        if (latest != self.section) {
            self.onFocusedCardMoved();
            self.section = latest;
        }
        self.focused_item_idx = 0;
        self.landing_section = latest;
        self.drawer_idx = self.drawerIndexOf(latest);
        self.focus_zone = if (self.gridCount() > 0) .content_grid else .top_tabs;
        self.syncFocusTargets(false);
        self.snapGridScroll();
        return true;
    }

    pub const LibraryTabKind = enum { continue_watching, all, movies, tv, anime, custom, collections };

    pub const LibraryTab = struct {
        kind: LibraryTabKind,
        custom: ?*const types.LibraryPlace = null,

        pub fn label(self: LibraryTab) []const u8 {
            return switch (self.kind) {
                .continue_watching => "Continue Watching",
                .all => "All",
                .movies => "Movies",
                .tv => "TV Shows",
                .anime => "Anime",
                .custom => self.custom.?.label,
                .collections => "Collections",
            };
        }

        /// What its feed and facets are called. Continue Watching is a Home rail and has neither. In
        /// Collections a smart playlist can be open instead (see `libraryScope`).
        pub fn scope(self: LibraryTab) ?library_filter.Scope {
            return switch (self.kind) {
                .continue_watching => null,
                .all => .all,
                .movies => .movies,
                .tv => .tv,
                .anime => .anime,
                .custom => .customTab(self.custom.?.id),
                .collections => .collections,
            };
        }
    };

    /// The Library's tabs in order: the standard ones, each library with a tab of its own, Collections.
    const LibraryTabs = struct {
        s: *const AppState,
        fixed: std.EnumSet(LibraryTabKind),
        next_kind: usize = 0,
        next_custom: usize = 0,

        fn next(self: *LibraryTabs) ?LibraryTab {
            while (self.next_kind < std.enums.values(LibraryTabKind).len) {
                const kind: LibraryTabKind = @fromBackingInt(@intCast(self.next_kind));
                if (kind == .custom) {
                    const tabs = self.s.libraryCustomTabs();
                    if (self.next_custom < tabs.len) {
                        self.next_custom += 1;
                        return .{ .kind = .custom, .custom = &tabs[self.next_custom - 1] };
                    }
                }
                self.next_kind += 1;
                if (kind != .custom and self.fixed.contains(kind)) return .{ .kind = kind };
            }
            return null;
        }
    };

    fn libraryCustomTabs(self: *const AppState) []const types.LibraryPlace {
        if (!self.library_enabled) return &.{};
        return if (self.discovery) |*d| d.library.custom_tabs else &.{};
    }

    fn libraryShelves(self: *const AppState) []const types.LibraryPlace {
        if (!self.library_enabled) return &.{};
        return if (self.discovery) |*d| d.library.shelves else &.{};
    }

    fn libraryHasCollections(self: *const AppState) bool {
        return self.library_enabled and if (self.discovery) |*d| d.library.has_collections else false;
    }

    fn libraryTabs(self: *const AppState) LibraryTabs {
        var fixed = std.EnumSet(LibraryTabKind).empty;
        const any = self.library_has_movies or self.library_has_tv or self.library_has_anime;
        // However many smart playlists there are, they share this one tab with the folders.
        const collections = self.libraryHasCollections() or self.libraryShelves().len > 0;
        const apart = collections or self.libraryCustomTabs().len > 0;
        if (self.library_only) fixed.insert(.continue_watching);
        // What has a tab of its own is in none of these, so they can all be empty.
        if (any or !apart) {
            fixed.insert(.all);
            if (!any or self.library_has_movies) fixed.insert(.movies);
            if (!any or self.library_has_tv) fixed.insert(.tv);
            if (!any or self.library_has_anime) fixed.insert(.anime);
        }
        if (collections) fixed.insert(.collections);
        return .{ .s = self, .fixed = fixed };
    }

    fn libraryTabCount(self: *const AppState) usize {
        var it = self.libraryTabs();
        var n: usize = 0;
        while (it.next()) |_| n += 1;
        return n;
    }

    /// The tab at `idx`, or the last one when there are fewer. There is always at least one.
    fn libraryTabAt(self: *const AppState, idx: usize) LibraryTab {
        var it = self.libraryTabs();
        var tab = it.next().?;
        for (0..idx) |_| tab = it.next() orelse break;
        return tab;
    }

    pub fn activeLibraryTab(self: *const AppState) LibraryTab {
        return self.libraryTabAt(self.library_tab_idx);
    }

    pub fn activeLibraryTabKind(self: *const AppState) LibraryTabKind {
        return self.activeLibraryTab().kind;
    }

    /// Continue Watching while there is something in it, else the first wall.
    fn defaultLibraryTabIndex(self: *const AppState) usize {
        if (self.library_only and self.library_continue_rail.items.len > 0) return 0;
        var it = self.libraryTabs();
        var i: usize = 0;
        while (it.next()) |tab| : (i += 1) {
            if (tab.kind != .continue_watching) return i;
        }
        return 0;
    }

    fn reanchorLibraryTab(self: *AppState, want: ?library_filter.Scope) void {
        var it = self.libraryTabs();
        var i: usize = 0;
        while (it.next()) |tab| : (i += 1) {
            if (library_filter.Scope.eql(tab.scope(), want)) {
                self.library_tab_idx = i;
                return;
            }
        }
        self.library_tab_idx = self.defaultLibraryTabIndex();
    }

    // ---- Smart playlists in Collections: a row of places under the tabs, the folders first

    /// Whether Collections is open and has that row. Without playlists it is just the folders.
    pub fn hasLibraryPlaces(self: *const AppState) bool {
        return self.section == .library and self.libraryShelves().len > 0 and self.activeLibraryTabKind() == .collections;
    }

    fn libraryShelfAt(self: *const AppState) ?usize {
        for (self.libraryShelves(), 0..) |*shelf, i| {
            if (std.mem.eql(u8, shelf.id, self.library_shelf.get())) return i;
        }
        return null;
    }

    /// The smart playlist on screen, or null for anything else. Without folders the first one opens.
    fn openLibraryShelf(self: *const AppState) ?*const types.LibraryPlace {
        if (!self.hasLibraryPlaces()) return null;
        const at = self.libraryShelfAt() orelse if (self.libraryHasCollections()) return null else 0;
        return &self.libraryShelves()[at];
    }

    /// Where the open place is in the row.
    pub fn libraryPlaceIndex(self: *const AppState) usize {
        const at = self.libraryShelfAt() orelse return 0;
        return at + @intFromBool(self.libraryHasCollections());
    }

    pub fn openLibraryPlace(self: *AppState, idx: usize) void {
        self.user_navigated = true;
        if (!self.hasLibraryPlaces() or idx == self.libraryPlaceIndex()) return;
        const folders = @intFromBool(self.libraryHasCollections());
        const shelves = self.libraryShelves();
        if (idx >= folders + shelves.len) return;
        self.stopTrailerIfActive();
        self.blurLibraryControls();
        self.library_shelf.set(if (idx < folders) "" else shelves[idx - folders].id);
        self.library_shelf_sort = null;
        self.focused_item_idx = 0;
        self.loadLibraryTab();
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    /// Forgets a playlist that is gone, so that one back later takes nobody away from what they
    /// opened since, and remembers the one on screen, so that it stays when others arrive before it.
    fn settleLibraryShelf(self: *AppState) void {
        if (self.libraryShelfAt() == null) {
            self.library_shelf = .{};
            self.library_shelf_sort = null;
        }
        if (self.openLibraryShelf()) |shelf| self.library_shelf.set(shelf.id);
    }

    pub fn isContinueWatchingTab(self: *const AppState) bool {
        if (self.section == .saved) return false;
        if (self.section == .library) return self.activeLibraryTabKind() == .continue_watching;
        return self.section.isBrowsable() and self.tab == .continue_watching;
    }

    pub fn isHistoryTab(self: *const AppState) bool {
        if (self.section == .saved or self.section == .library) return false;
        return self.section.isBrowsable() and self.tab == .history;
    }

    /// Whether OK on a browse card plays it rather than opening its episode list. Continue
    /// Watching resumes, movies play, and unmatched `local:` / `adapter:` files play directly
    /// even when the scanner typed them as a series (they have no episode list to open).
    pub fn selectPlaysDirectly(item: *const types.MediaItem, from_cw: bool) bool {
        if (clips.isCollection(item.id)) return false;
        const direct_file_card = (std.mem.startsWith(u8, item.id, "local:") or
            std.mem.startsWith(u8, item.id, "adapter:")) and
            (item.work_id orelse 0) <= 0 and
            (item.ids.tmdb orelse 0) == 0;
        return from_cw or !item.isEpisodic() or direct_file_card;
    }

    /// The OK hint for a focused browse card; always names what `.select` does.
    pub fn browseOkLabel(item: *const types.MediaItem, from_cw: bool) []const u8 {
        if (clips.isCollection(item.id)) return "Open";
        if (from_cw) return if (item.up_next != null) "Play" else "Resume";
        return if (selectPlaysDirectly(item, false)) "Play" else "Episodes";
    }

    pub fn hasLibrarySortControl(self: *const AppState) bool {
        return self.section == .library and self.activeLibraryTabKind() != .continue_watching;
    }

    /// The order of the open wall. Null is a smart playlist in its own.
    fn shownLibrarySort(self: *const AppState) ?types.LibrarySort {
        return if (self.openLibraryShelf() != null) self.library_shelf_sort else self.library_sort;
    }

    pub fn librarySortLabel(self: *const AppState) []const u8 {
        return if (self.shownLibrarySort()) |sort| sort.label() else "Playlist";
    }

    pub fn librarySortWire(self: *const AppState) []const u8 {
        return if (self.shownLibrarySort()) |sort| sort.wire() else "playlist";
    }

    /// What OK on the Sort pill does next.
    pub fn librarySortHint(self: *const AppState) []const u8 {
        return switch (self.nextLibrarySort() orelse return "Playlist order") {
            .recent => "Sort Recent",
            .az => "Sort A–Z",
        };
    }

    fn nextLibrarySort(self: *const AppState) ?types.LibrarySort {
        const sort = self.shownLibrarySort() orelse return .recent;
        if (sort == .recent) return .az;
        return if (self.openLibraryShelf() != null) null else .recent;
    }

    pub fn toggleLibrarySort(self: *AppState) void {
        if (!self.hasLibrarySortControl()) return;
        self.stopTrailerIfActive();
        const next = self.nextLibrarySort();
        if (self.openLibraryShelf() != null) {
            // Only for as long as this playlist is open: the rest of the Library keeps its order.
            self.library_shelf_sort = next;
        } else {
            self.library_sort = next.?;
            self.emitLibrarySort();
        }
        self.reloadSortedLibrary();
    }

    /// Hydrates the stored Library sort (settings payload or reset); refetches only when a sorted
    /// Library wall is on screen so a late payload never leaves it in the old order.
    pub fn setLibrarySort(self: *AppState, sort: types.LibrarySort) void {
        if (self.library_sort == sort) return;
        self.library_sort = sort;
        const f = &(self.feed orelse return);
        // A smart playlist is not sorted by it.
        if (!std.mem.startsWith(u8, f.id, "library:") or std.mem.startsWith(u8, f.id, "library:shelf:")) return;
        if (self.screen_mode == .browse and self.hasLibrarySortControl()) {
            self.reloadSortedLibrary();
        } else {
            // Same as Hide watched: drop the cached wall so the way back fetches the new order.
            self.clearFeed();
            self.feed_has_more = false;
            self.browse_feed_stale = true;
        }
    }

    fn reloadSortedLibrary(self: *AppState) void {
        self.focused_item_idx = 0;
        self.requestFeed(1, false);
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    // ---- Quick Library filters

    /// What `library:*` feeds and facets call the open tab. Null outside Library and on Continue Watching.
    pub fn libraryScope(self: *const AppState) ?library_filter.Scope {
        if (self.section != .library) return null;
        if (self.openLibraryShelf()) |shelf| return .playlist(shelf.id);
        return self.activeLibraryTab().scope();
    }

    /// Continue Watching has no feed and nothing to filter by, so there this only ends the wait for facets.
    fn loadLibraryTab(self: *AppState) void {
        self.settleLibraryShelf();
        self.requestFeed(1, false);
        self.requestLibraryFacets();
    }

    fn requestLibraryFacets(self: *AppState) void {
        const scope = self.libraryScope() orelse return self.onLibraryFacetsFailed();
        const f = &self.library_filter;
        // Another tab's lists say nothing about this one.
        if (!library_filter.Scope.eql(f.facets.scope, scope)) f.dropFacets(self.allocator);
        f.pending = scope;
        f.pending_secs = 0;
        // A tab's id is the Brain's, and may need escaping.
        var buf: [64 + 6 * library_filter.Scope.WIRE_BYTES]u8 = undefined;
        var w: std.Io.Writer = .fixed(&buf);
        var name: [library_filter.Scope.WIRE_BYTES]u8 = undefined;
        w.writeAll("{\"cmd\":\"fetch_library_facets\",\"section\":") catch return;
        std.json.Stringify.encodeJsonString(scope.wireName(&name), .{}, &w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(w.buffered());
    }

    /// `GET /api/v1/library/facets`. An answer for a tab the viewer has left is dropped.
    pub fn setLibraryFacetsJson(self: *AppState, json_bytes: []const u8) !void {
        var facets = library_filter.parseFacets(self.allocator, json_bytes) catch |err| {
            self.onLibraryFacetsFailed();
            return err;
        };
        if (!library_filter.Scope.eql(facets.scope, self.libraryScope())) return facets.deinit(self.allocator);
        if (self.library_filter.install(self.allocator, facets)) self.reloadFilteredLibrary();
    }

    /// No answer is no reason to drop a filter: it stays on the pill, where it can be cleared.
    pub fn onLibraryFacetsFailed(self: *AppState) void {
        self.library_filter.pending = null;
        self.library_filter.pending_secs = 0;
    }

    /// The filters changed. The feed keeps its key, so the old titles go at once and never
    /// stand under a filter they do not match.
    fn reloadFilteredLibrary(self: *AppState) void {
        self.clearFeed();
        self.feed_has_more = false;
        self.focused_item_idx = 0;
        self.library_return = null; // another list of titles starts at its first
        if (self.screen_mode != .browse) {
            self.browse_feed_stale = true;
            return;
        }
        self.requestFeed(1, false);
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    /// Watching something moves titles between watch states, and with them every page that goes by
    /// those. A smart playlist can too. Which ones do, only the Brain knows, and one can run empty or
    /// have something for the first time. What a guest watches is not kept, so it moves nothing.
    fn refreshLibraryAfterWatching(self: *AppState) void {
        if (self.household.guest()) return;
        // The end of playback comes through here as well.
        if (!self.playback.active) self.refreshLibraryShelves();
        const shelf = self.openLibraryShelf() != null;
        if (!shelf and (self.library_filter.watch == .all or self.libraryScope() == null)) return;
        self.keepLibraryPlace();
        self.browse_feed_stale = true;
        if (self.playback.active) return;
        if (self.screen_mode == .browse) self.reloadStaleBrowseFeed();
        if (shelf) self.requestLibraryFacets();
    }

    pub const LibraryReturn = struct {
        scope: library_filter.Scope,
        id: personal.Text(256),
        idx: usize,
        /// The first page that answers, or null while it has not been asked for.
        gen: ?u32 = null,
        /// The last page to look on, once one has reached `idx`.
        last_page: ?u32 = null,
    };

    /// The reload after watching starts from the first page again, which may end before the title
    /// that was just played. Remembers that title, unless the last reload is still looking for it.
    fn keepLibraryPlace(self: *AppState) void {
        const scope = self.libraryScope() orelse return;
        if (self.returningToLibraryPlace()) return;
        const item = self.focusedItem() orelse return;
        self.library_return = .{ .scope = scope, .id = .{}, .idx = self.focused_item_idx };
        self.library_return.?.id.set(item.id);
    }

    /// Whether the last reload of the open list is still looking for its title, or has yet to start.
    fn returningToLibraryPlace(self: *const AppState) bool {
        const kept = if (self.library_return) |*k| k else return false;
        return library_filter.Scope.eql(kept.scope, self.libraryScope()) and (kept.gen == null or kept.gen == self.feed_gen);
    }

    /// The list starts over from its first page, and the search for the title with it.
    fn followLibraryPlace(self: *AppState) void {
        if (self.library_return) |*kept| {
            kept.gen = self.feed_gen;
            kept.last_page = null;
        }
    }

    /// A page of that reload is here: onto the title, or where it was when it is gone. Titles that
    /// arrived before it may have pushed it onto the next page, so that one is asked for as well, and
    /// no more than that. Returns whether focus may have moved.
    fn returnToLibraryPlace(self: *AppState) bool {
        const kept = if (self.library_return) |*k| k else return false;
        if (kept.gen != self.feed_gen or !library_filter.Scope.eql(kept.scope, self.libraryScope())) return false;
        const count = self.gridCount();
        self.focused_item_idx = @min(kept.idx, count -| 1);
        for (0..count) |i| {
            if (!mediaIdsMatch(self.gridItem(i).?.id, kept.id.get())) continue;
            self.focused_item_idx = i;
            self.library_return = null;
            return true;
        }
        if (kept.last_page == null and kept.idx < count) kept.last_page = self.feed_page + 1;
        if (self.feed_has_more and self.feed_page < kept.last_page orelse std.math.maxInt(u32)) {
            if (!self.feedPendingForCurrent()) self.requestFeed(self.feed_page + 1, true);
        } else {
            self.library_return = null;
        }
        return true;
    }

    /// Whoever moves on Browse goes on from there.
    pub fn forgetLibraryPlace(self: *AppState) void {
        if (self.screen_mode == .browse and !self.playback.active) self.library_return = null;
    }

    /// Asks which smart playlists have something now. The shell answers only if that changed.
    fn refreshLibraryShelves(self: *AppState) void {
        if (self.library_enabled and !self.household.guest()) self.pushCommand("{\"cmd\":\"load_discovery\",\"after_watching\":true}");
    }

    pub fn clearLibraryFilters(self: *AppState) void {
        if (!self.library_filter.active()) return;
        self.library_filter.clear();
        self.reloadFilteredLibrary();
    }

    /// Forgets the filters and the open smart playlist: another viewer may see neither.
    fn resetLibraryFilters(self: *AppState) void {
        self.library_shelf = .{};
        self.library_shelf_sort = null;
        self.library_return = null;
        if (self.library_filter.active()) {
            // The wall goes with its filters: kept, it would be back under a pill that says nothing is filtered.
            self.clearFeed();
            self.feed_has_more = false;
            self.browse_feed_stale = true;
        }
        self.library_filter.reset(self.allocator);
        self.blurLibraryControls();
        if (self.focus_zone == .library_filter) self.focus_zone = .top_tabs;
    }

    pub fn libraryControlFocused(self: *const AppState) bool {
        return self.library_sort_focused or self.library_filter_focused;
    }

    pub fn blurLibraryControls(self: *AppState) void {
        self.library_sort_focused = false;
        self.library_filter_focused = false;
    }

    fn focusLibrarySortPill(self: *AppState) void {
        self.library_sort_focused = true;
        self.library_filter_focused = false;
    }

    pub fn focusLibraryFilterPill(self: *AppState) void {
        self.library_sort_focused = false;
        self.library_filter_focused = true;
    }

    pub fn openLibraryFilters(self: *AppState) void {
        const scope = self.libraryScope() orelse return;
        const f = &self.library_filter;
        self.stopTrailerIfActive();
        // The lists never came: ask again rather than offer only the watch state.
        if (!library_filter.Scope.eql(f.facets.scope, scope) and f.pending == null) self.requestLibraryFacets();
        f.openMenu();
        self.focusLibraryFilterPill();
        self.focus_zone = .library_filter;
        self.syncFocusTargets(false);
    }

    /// Back onto the pill the menu came from.
    fn closeLibraryFilters(self: *AppState) void {
        if (!self.library_filter.open) return;
        self.library_filter.open = false;
        if (self.focus_zone == .library_filter) self.focus_zone = .top_tabs;
        self.syncFocusTargets(false);
    }

    /// Playback and the screens over Browse come first; the menu waits underneath them.
    pub fn libraryFiltersOpen(self: *const AppState) bool {
        return self.library_filter.open and self.screen_mode == .browse and !self.playback.active;
    }

    fn handleLibraryFilterDpad(self: *AppState, action: types.DpadAction) void {
        const f = &self.library_filter;
        switch (action) {
            .up => f.moveRow(false),
            .down => f.moveRow(true),
            .left => f.moveOption(false),
            .right => f.moveOption(true),
            .select => if (f.choose()) self.reloadFilteredLibrary(),
            .back => self.closeLibraryFilters(),
            else => {},
        }
    }

    /// The open tab answered, and nothing in it matches the filters.
    pub fn libraryFilteredEmpty(self: *const AppState) bool {
        return self.libraryScope() != null and self.library_filter.active() and
            !self.feed_failed and !self.browseWaiting() and self.gridCount() == 0;
    }

    pub fn libraryEmptyHeadline(self: *const AppState) []const u8 {
        if (self.libraryFilteredEmpty()) return "No titles match these filters";
        if (self.openLibraryShelf() != null) return "Nothing on this shelf right now";
        return switch (self.activeLibraryTabKind()) {
            .continue_watching => "Nothing in progress yet",
            .all => "Your library is empty",
            .movies => "No movies in your library",
            .tv => "No shows in your library",
            .anime => "No anime in your library",
            .custom => "Nothing in this library",
            .collections => "No collections in your library",
        };
    }

    pub fn libraryEmptySub(self: *const AppState) []const u8 {
        // OK does what the focused control says, so only a tab or place can promise to clear the filters.
        if (self.libraryFilteredEmpty()) return if (self.library_filter_focused)
            "Press OK to adjust filters."
        else if (self.library_sort_focused)
            "Open Filter to adjust or clear them."
        else
            "Press OK to clear filters.";
        if (self.openLibraryShelf() != null) return "Titles show up here once they match this playlist.";
        return switch (self.activeLibraryTabKind()) {
            .continue_watching => if (self.libraryTabAt(1).kind == .all)
                "Start something from All, Movies or TV Shows."
            else
                "Start something from another Library tab.",
            else => "Scan a local folder or sync a media server from Velvet setup to see titles here.",
        };
    }

    pub fn savedRadarTabIndex(self: *const AppState) ?usize {
        if (!self.household.canMonitor()) return null;
        return if (self.wrestling_enabled) 5 else 4;
    }

    pub fn isSavedRadarTab(self: *const AppState) bool {
        return self.section == .saved and self.savedRadarTabIndex() == self.saved_tab_idx;
    }

    pub fn topTabCount(self: *const AppState) usize {
        if (self.section == .saved) {
            const base: usize = if (self.wrestling_enabled) 5 else 4;
            return base + @as(usize, @intFromBool(self.household.canMonitor()));
        }
        if (self.section == .library) return self.libraryTabCount();
        return types.FilterTab.count - 1;
    }

    /// Stable wire tag for non-Saved sections (Continue Watching through History).
    pub fn tabAt(_: *const AppState, idx: usize) types.FilterTab {
        return @fromBackingInt(idx);
    }

    pub fn activeTopTabIndex(self: *const AppState) usize {
        if (self.section == .saved) return @min(self.saved_tab_idx, self.topTabCount() - 1);
        if (self.section == .library) return @min(self.library_tab_idx, self.topTabCount() - 1);
        if (self.tab == .newly_ready) return 0;
        return @backingInt(self.tab);
    }

    pub fn topTabLabelAt(self: *const AppState, idx: usize) []const u8 {
        if (self.section == .saved) {
            if (self.savedRadarTabIndex() == idx) return "Radar";
            return switch (idx) {
                0 => "All",
                1 => "Movies",
                2 => "TV Shows",
                3 => "Anime",
                4 => "Wrestling",
                else => "All",
            };
        }
        if (self.section == .library) {
            return if (idx < self.libraryTabCount()) self.libraryTabAt(idx).label() else "";
        }
        if (idx >= self.topTabCount()) return "";
        return self.tabLabel(self.tabAt(idx));
    }

    pub fn setTopTabIndex(self: *AppState, idx: usize) void {
        self.user_navigated = true;
        if (self.section == .saved) {
            const count = self.topTabCount();
            if (idx >= count or idx == self.saved_tab_idx) return;
            self.stopTrailerIfActive();
            self.saved_tab_idx = idx;
            self.focused_item_idx = 0;
            self.requestFeed(1, false);
            self.syncFocusTargets(false);
            self.snapGridScroll();
            return;
        }
        if (self.section == .library) {
            const count = self.topTabCount();
            if (idx >= count or idx == self.library_tab_idx) return;
            self.stopTrailerIfActive();
            self.library_tab_idx = idx;
            self.blurLibraryControls();
            self.focused_item_idx = 0;
            self.loadLibraryTab();
            self.syncFocusTargets(false);
            self.snapGridScroll();
            return;
        }
        if (idx < self.topTabCount()) self.setTab(self.tabAt(idx));
    }

    pub fn savedEmptyHeadline(self: *const AppState) []const u8 {
        if (self.isSavedRadarTab()) {
            return switch (self.radar_filter_idx) {
                1 => "No movies on Release Radar",
                2 => "No shows on Release Radar",
                3 => "No anime on Release Radar",
                else => "Nothing waiting on Release Radar",
            };
        }
        return switch (self.saved_tab_idx) {
            1 => "No saved movies yet",
            2 => "No saved shows yet",
            3 => "No saved anime yet",
            4 => "No saved wrestling yet",
            else => "Nothing saved yet",
        };
    }

    /// The promotion in effect for `tab`: only when discovery supplies its group, so a Brain
    /// without that catalog (e.g. no TMDb for Studios / Networks) keeps the plain
    /// `Trending` / `Popular` tab instead of an empty shell.
    pub fn activeTabPromotion(self: *const AppState, tab: types.FilterTab) ?TabPromotion {
        const promo = tabPromotionFor(self.section, tab) orelse return null;
        return if (self.hasDiscoveredGroup(promo.group)) promo else null;
    }

    /// Context-aware tab label (`This Season`, `Studios`, `Networks`), falling back to the plain label.
    pub fn tabLabel(self: *const AppState, tab: types.FilterTab) []const u8 {
        if (self.activeTabPromotion(tab)) |promo| return promo.label;
        return tab.label();
    }

    pub fn tabHasCategoryStrip(self: *const AppState, tab: types.FilterTab) bool {
        if (self.section == .saved) return self.isSavedRadarTab();
        if (self.section == .library) return self.hasLibraryPlaces();
        return tab.hasCategoryStrip() or self.activeTabPromotion(tab) != null;
    }

    /// Lowercase noun for one entry of `tab`'s strip: `studio`, `network`, `season`, `genre`, `list`.
    pub fn categoryNoun(self: *const AppState, tab: types.FilterTab) []const u8 {
        if (self.activeTabPromotion(tab)) |promo| return promo.noun;
        return switch (tab) {
            .lists => "list",
            .genres => "genre",
            else => "category",
        };
    }

    /// Browse copy that names the tier the viewer is in, so a studio or network shelf never
    /// sends them elsewhere ("Try another studio.", not "Try another tab, genre or list.").
    pub const BrowseCopy = struct {
        /// Footer hint while the category strip has focus.
        switch_hint: []const u8,
        /// Empty-state sub while the feed is still arriving.
        waiting_sub: []const u8,
        /// Empty-state sub once the feed answered with nothing.
        empty_sub: []const u8,
    };

    /// True while the current browse surface is still waiting on its feed (as opposed to settled empty or failed).
    pub fn browseWaiting(self: *const AppState) bool {
        const lib_feed = self.libraryScope() != null;
        // Nothing matched yet, but a pick this tab does not have may still go.
        const pruning = lib_feed and self.library_filter.pending != null and self.library_filter.hasPicks() and !self.feed_failed;
        return self.feedPendingForCurrent() or pruning or
            ((self.section == .saved or lib_feed or self.tabHasCategoryStrip(self.tab) or self.tab == .history) and self.activeRail() == null and !self.feed_failed);
    }

    pub fn continueEmptyHeadline(self: *const AppState) []const u8 {
        return switch (self.section) {
            .movies => "No movies in progress yet",
            .tv_shows => "No shows in progress yet",
            .anime => "No anime in progress yet",
            .wrestling => "No wrestling in progress yet",
            else => "Nothing in progress yet",
        };
    }

    /// Formats the Continue Watching empty-state guidance from the current section's live tab labels,
    /// so promoted tabs (Studios, Networks, This Season, This Week/Promotions/Shows/Events) stay exact.
    pub fn continueEmptyHint(self: *const AppState, buf: []u8) []const u8 {
        return std.fmt.bufPrint(buf, "Start something from {s}, {s}, {s} or {s}.", .{
            self.tabLabel(.trending),
            self.tabLabel(.popular),
            self.tabLabel(.genres),
            self.tabLabel(.lists),
        }) catch "Start something from another tab.";
    }

    pub fn browseCopy(self: *const AppState, tab: types.FilterTab) BrowseCopy {
        if (self.isSavedRadarTab()) {
            return .{
                .switch_hint = "Left / Right  Filter Radar",
                .waiting_sub = "Checking Release Radar…",
                .empty_sub = "Watch a title on Release Radar from its detail screen.",
            };
        }
        const fresh = "Fresh picks arrive from your Velvet Brain in a moment.";
        if (!self.tabHasCategoryStrip(tab)) {
            return .{ .switch_hint = "Left / Right  Switch category", .waiting_sub = fresh, .empty_sub = "Try another tab, genre or list." };
        }
        if (self.section == .library) return .{ .switch_hint = "Left / Right  Switch shelf", .waiting_sub = fresh, .empty_sub = "Try another shelf." };
        const noun = self.categoryNoun(tab);
        if (std.mem.eql(u8, noun, "studio")) return .{
            .switch_hint = "Left / Right  Switch studio",
            .waiting_sub = if (self.section == .movies)
                "This studio’s films arrive from your Velvet Brain in a moment."
            else
                "This studio’s titles arrive from your Velvet Brain in a moment.",
            .empty_sub = "Try another studio.",
        };
        if (std.mem.eql(u8, noun, "network")) return .{
            .switch_hint = "Left / Right  Switch network",
            .waiting_sub = "This network’s shows arrive from your Velvet Brain in a moment.",
            .empty_sub = "Try another network.",
        };
        if (std.mem.eql(u8, noun, "season")) return .{ .switch_hint = "Left / Right  Switch season", .waiting_sub = fresh, .empty_sub = "Try another season." };
        if (std.mem.eql(u8, noun, "list")) return .{ .switch_hint = "Left / Right  Switch list", .waiting_sub = fresh, .empty_sub = "Try another list." };
        return .{ .switch_hint = "Left / Right  Switch genre", .waiting_sub = fresh, .empty_sub = "Try another genre." };
    }

    /// Writes the feed key the current (section, tab, category) wants into `buf`; "" for Continue Watching.
    pub fn desiredFeedKey(self: *const AppState, buf: []u8) []const u8 {
        if (!self.section.isBrowsable()) return "";
        if (self.section == .saved) {
            const key: []const u8 = if (self.isSavedRadarTab())
                (if (self.selectedCategory(self.tab)) |cat| cat.id else "radar_all")
            else switch (self.saved_tab_idx) {
                1 => "saved_movies",
                2 => "saved_tv",
                3 => "saved_anime",
                4 => if (self.wrestling_enabled) "saved_wrestling" else "saved_all",
                else => "saved_all",
            };
            const n = @min(key.len, buf.len);
            @memcpy(buf[0..n], key[0..n]);
            return buf[0..n];
        }
        if (self.section == .library) {
            const tab = self.libraryScope() orelse return "";
            var name: [library_filter.Scope.WIRE_BYTES]u8 = undefined;
            const scope = tab.wireName(&name);
            // Without a sort everything is Recently Added, except a smart playlist: that is in its own order.
            const sort = self.shownLibrarySort();
            const suffix = if (sort == .az) ":az" else if (tab == .shelf and sort == .recent) ":recent" else "";
            return std.fmt.bufPrint(buf, "library:{s}{s}", .{ scope, suffix }) catch "";
        }
        const sec = self.section.railSectionKey();
        if (self.tabHasCategoryStrip(self.tab)) {
            const cat = self.selectedCategory(self.tab) orelse return "";
            if (std.mem.eql(u8, cat.id, ENDS_BEFORE_FEED)) {
                // The brain has no timezone: the TV sends its own frozen budget (0 = nothing fits).
                return std.fmt.bufPrint(buf, "tonight:fits:movies:{d}", .{self.endsBeforeBudget() orelse 0}) catch "";
            }
            const n = @min(cat.id.len, buf.len);
            @memcpy(buf[0..n], cat.id[0..n]);
            return buf[0..n];
        }
        return switch (self.tab) {
            .continue_watching, .newly_ready => "",
            .trending => std.fmt.bufPrint(buf, "trending_{s}", .{sec}) catch "",
            .popular => std.fmt.bufPrint(buf, "popular_{s}", .{sec}) catch "",
            .history => std.fmt.bufPrint(buf, "history_{s}", .{sec}) catch "",
            .genres, .lists => "",
        };
    }

    fn groupKey(self: *const AppState, tab: types.FilterTab) []const u8 {
        if (tabPromotionFor(self.section, tab)) |promo| return promo.group;
        return if (tab == .lists) "list" else "genre";
    }

    const RADAR_FILTERS = [_]CategoryRef{
        .{ .id = "radar_all", .label = "All" },
        .{ .id = "radar_movies", .label = "Movies" },
        .{ .id = "radar_tv", .label = "TV Shows" },
        .{ .id = "radar_anime", .label = "Anime" },
    };

    /// The first place in Collections. The others are smart playlists, by their own id.
    const LIBRARY_FOLDERS = [_]CategoryRef{.{ .id = "", .label = "Folders" }};

    pub fn categories(self: *const AppState, tab: types.FilterTab) CategoryIterator {
        if (self.isSavedRadarTab()) {
            return .{
                .discovered = &.{},
                .static_items = &RADAR_FILTERS,
                .section = "saved",
                .group = "radar",
            };
        }
        if (self.section == .library) {
            const row = self.hasLibraryPlaces();
            return .{
                .discovered = &.{},
                .static_items = if (row and self.libraryHasCollections()) &LIBRARY_FOLDERS else &.{},
                .places = if (row) self.libraryShelves() else &.{},
                .section = "library",
                .group = "places",
            };
        }
        const discovered = if (self.discovery) |d| d.categories else &.{};
        return .{
            .discovered = discovered,
            .section = self.section.railSectionKey(),
            .group = self.groupKey(tab),
            .hide_ends_before = self.lights_out.isOff(),
            .hide_library_lists = self.library_enabled,
        };
    }

    /// The strip with every lens, Ends Before included even when Lights out is Off.
    fn categoriesUnfiltered(self: *const AppState, tab: types.FilterTab) CategoryIterator {
        var it = self.categories(tab);
        it.hide_ends_before = false;
        return it;
    }

    pub const CategoryIterator = struct {
        discovered: []const types.DiscoveryCategory,
        static_items: ?[]const CategoryRef = null,
        /// Smart playlists of the Library, after `static_items`.
        places: []const types.LibraryPlace = &.{},
        section: []const u8,
        group: []const u8,
        /// Lights out is Off: the Ends Before lens leaves the strip (Under 95 / Miniseries stay).
        hide_ends_before: bool = false,
        /// Dedicated Library drawer section is active: hide backwards-compat `library:*` chips from Lists.
        hide_library_lists: bool = false,
        index: usize = 0,

        pub fn next(self: *CategoryIterator) ?CategoryRef {
            if (self.static_items) |items| {
                const i = self.index;
                if (i >= items.len + self.places.len) return null;
                self.index += 1;
                if (i < items.len) return items[i];
                const place = &self.places[i - items.len];
                return .{ .id = place.id, .label = place.label };
            }
            if (self.discovered.len > 0) {
                while (self.index < self.discovered.len) {
                    const cat = self.discovered[self.index];
                    self.index += 1;
                    if (self.matches(cat.section, cat.group, cat.id)) return .{ .id = cat.id, .label = cat.label };
                }
            } else {
                while (self.index < BUILTIN_CATEGORIES.len) {
                    const cat = BUILTIN_CATEGORIES[self.index];
                    self.index += 1;
                    if (self.matches(cat.section, cat.group, cat.id)) return .{ .id = cat.id, .label = cat.label };
                }
            }
            return null;
        }

        fn matches(self: *const CategoryIterator, section: []const u8, group: []const u8, id: []const u8) bool {
            if (self.hide_ends_before and std.mem.eql(u8, id, ENDS_BEFORE_FEED)) return false;
            if (self.hide_library_lists and std.mem.startsWith(u8, id, "library:")) return false;
            return std.mem.eql(u8, self.section, section) and std.mem.eql(u8, self.group, group);
        }
    };

    pub fn categoryCount(self: *const AppState, tab: types.FilterTab) usize {
        var it = self.categories(tab);
        var n: usize = 0;
        while (it.next() != null) n += 1;
        return n;
    }

    pub fn categoryAt(self: *const AppState, tab: types.FilterTab, idx: usize) ?CategoryRef {
        var it = self.categories(tab);
        for (0..idx) |_| _ = it.next() orelse return null;
        return it.next();
    }

    pub fn categoryIndex(self: *const AppState, tab: types.FilterTab) usize {
        if (self.section == .saved) return self.radar_filter_idx;
        if (self.section == .library) return self.libraryPlaceIndex();
        return switch (tab) {
            .lists => self.list_idx,
            .trending => self.trending_strip_idx,
            .popular => self.popular_strip_idx,
            else => self.genre_idx,
        };
    }

    pub fn selectedCategory(self: *const AppState, tab: types.FilterTab) ?CategoryRef {
        return self.categoryAt(tab, self.categoryIndex(tab));
    }

    /// The Home rail behind `section`'s Continue Watching tab.
    fn continueRail(self: *const AppState, section: types.Section) ?*const types.HomeRail {
        const home = &(self.home orelse return null);
        // Movies / TV Shows / Anime each have their own Continue Watching.
        for (home.rails) |*r| {
            if (std.mem.eql(u8, r.section, section.railSectionKey()) and isContinueWatchingRail(r)) return r;
        }
        // Legacy single "continue" rail (never pull Movies/generic items into Wrestling).
        if (section == .wrestling) return null;
        for (home.rails) |*r| {
            if (std.mem.eql(u8, r.section, "continue") or std.mem.eql(u8, r.section, "all")) return r;
        }
        return null;
    }

    /// Returns the active rail for the current (section, tab) selection.
    pub fn activeRail(self: *const AppState) ?*const types.HomeRail {
        if (self.section == .settings) return null;
        if (self.section == .search) {
            const home = &(self.home orelse return null);
            for (home.rails) |*r| {
                if (std.mem.eql(u8, r.section, "search") or std.mem.eql(u8, r.id, "search")) return r;
            }
            return null;
        }

        if (self.section == .library) {
            if (self.activeLibraryTabKind() == .continue_watching) {
                return &self.library_continue_rail;
            }
            var key_buf: [FEED_KEY_BYTES]u8 = undefined;
            const want = self.desiredFeedKey(&key_buf);
            if (self.feed) |*f| {
                if (want.len > 0 and std.mem.eql(u8, f.id, want)) return f;
            }
            return null;
        }

        if (self.tab == .newly_ready and self.section != .saved) return self.readyRail();
        if (self.section == .saved or self.tab != .continue_watching) {
            var key_buf: [FEED_KEY_BYTES]u8 = undefined;
            const want = self.desiredFeedKey(&key_buf);
            if (self.feed) |*f| {
                if (want.len > 0 and std.mem.eql(u8, f.id, want)) return f;
            }
            if (self.section == .saved or self.tabHasCategoryStrip(self.tab) or self.tab == .history) return null; // awaiting feed; never fall through to warm Trending/Popular on History/Saved
        }

        if (self.tab == .continue_watching) return self.continueRail(self.section);

        const home = &(self.home orelse return null);
        const sec_key = self.section.railSectionKey();

        // Pass 1: exact section + tab match
        for (home.rails) |*r| {
            if (!std.mem.eql(u8, r.section, sec_key)) continue;
            if (self.tab == .trending and r.card_style == .poster and
                (std.mem.find(u8, r.id, "trending") != null or std.mem.find(u8, r.id, "warm") != null))
            {
                return r;
            }
            if (self.tab == .popular and r.card_style == .poster and std.mem.find(u8, r.id, "popular") != null) {
                return r;
            }
        }

        // Pass 2: any poster rail for this section
        for (home.rails) |*r| {
            if (std.mem.eql(u8, r.section, sec_key) and r.card_style == .poster and !std.mem.startsWith(u8, r.id, "newly_ready_")) return r;
        }
        // Pass 3: first non-search poster rail
        for (home.rails) |*r| {
            if (r.card_style == .poster and !std.mem.eql(u8, r.id, "search") and !std.mem.startsWith(u8, r.id, "newly_ready_")) return r;
        }
        return null;
    }

    pub fn isFeedActive(self: *const AppState) bool {
        const rail = self.activeRail() orelse return false;
        if (self.feed) |*f| return rail == f;
        return false;
    }

    pub fn isLandscapeMode(self: *const AppState) bool {
        if (self.section == .saved) return false;
        if (self.section == .library) return self.activeLibraryTabKind() == .continue_watching;
        return self.usesLandscapeRail(if (self.tab == .continue_watching) self.activeRail() else null);
    }

    pub fn usesLandscapeRail(self: *const AppState, rail: ?*const types.HomeRail) bool {
        if (!self.section.isBrowsable() or self.section == .saved) return false;
        if (self.section == .library) return self.activeLibraryTabKind() == .continue_watching;
        if (self.tab == .continue_watching) {
            if (rail) |r| return r.card_style == .landscape or std.mem.find(u8, r.id, "continue") != null;
            return true;
        }
        return false;
    }

    pub fn gridColumns(self: *const AppState) usize {
        if (self.section == .search) return SEARCH_COLS;
        if (self.isLandscapeMode()) return 3;
        return self.poster_size.columns();
    }

    pub fn wallColumns(self: *const AppState) usize {
        return self.poster_size.columns();
    }

    /// Number of items in the current grid (Search applies the kind filter).
    pub fn gridCount(self: *const AppState) usize {
        const rail = self.activeRail() orelse return 0;
        if (self.section != .search or self.search_filter == .all) return rail.items.len;
        var n: usize = 0;
        for (rail.items) |*it| {
            if (self.search_filter.matches(it.kind)) n += 1;
        }
        return n;
    }

    pub fn gridItem(self: *const AppState, idx: usize) ?*const types.MediaItem {
        const rail = self.activeRail() orelse return null;
        if (self.section != .search or self.search_filter == .all) {
            if (idx >= rail.items.len) return null;
            return &rail.items[idx];
        }
        var n: usize = 0;
        for (rail.items) |*it| {
            if (!self.search_filter.matches(it.kind)) continue;
            if (n == idx) return it;
            n += 1;
        }
        return null;
    }

    pub fn focusedItem(self: *const AppState) ?*const types.MediaItem {
        const count = self.gridCount();
        if (count == 0) return null;
        return self.gridItem(@min(self.focused_item_idx, count - 1));
    }

    /// The item whose artwork/metadata currently owns the hero / backdrop.
    pub fn heroItem(self: *const AppState) ?*const types.MediaItem {
        switch (self.screen_mode) {
            .detail => if (self.detail_item) |*d| return d,
            .series_detail => if (self.series.item) |*s| return s,
            // The wall stands on the Monolith canvas: no art backdrop.
            .connection_wall => return null,
            .collection => if (self.collection.card) |*card| return card,
            .browse => {},
        }
        if (self.section == .settings) return null;
        return self.focusedItem();
    }

    /// Item the OSD "Sources" / long-press acts on outside the grid.
    pub fn contextItem(self: *const AppState) ?*const types.MediaItem {
        if (self.screen_mode == .detail) {
            if (self.detail_item) |*d| return d;
        }
        if (self.screen_mode == .series_detail) {
            if (self.series.item) |*s| return s;
        }
        return self.focusedItem();
    }

    pub fn detailActions(self: *const AppState, out: *types.DetailActions) []const types.DetailAction {
        const item: *const types.MediaItem = if (self.detail_item) |*d| d else return out[0..0];
        var n: usize = 0;
        out[n] = .play;
        n += 1;
        out[n] = .choose_source;
        n += 1;
        if (item.hasResume()) {
            out[n] = .play_from_beginning;
            n += 1;
        }
        if (item.isEpisodic()) {
            out[n] = .episodes;
            n += 1;
        }
        if (item.hasTrailer()) {
            out[n] = .trailer_audio;
            n += 1;
        }
        // Movies mark themselves; a show marks seasons and episodes on Seasons & Episodes.
        if (!item.isEpisodic() and !self.household.guest()) {
            out[n] = .mark_watched;
            n += 1;
        }
        if (!self.household.guest()) {
            out[n] = .toggle_saved;
            n += 1;
        }
        if (self.showRadar(item)) {
            out[n] = .radar;
            n += 1;
        }
        if (!self.household.guest() and (item.hasHistory() or self.detail_history_state != .idle)) {
            out[n] = .remove_history;
            n += 1;
        }
        return out[0..n];
    }

    pub fn prevBackdropKey(self: *const AppState) []const u8 {
        return self.prev_backdrop_key_buf[0..self.prev_backdrop_key_len];
    }

    pub fn currBackdropKey(self: *const AppState) []const u8 {
        return self.curr_backdrop_key_buf[0..self.curr_backdrop_key_len];
    }

    /// Enqueues a JSON command string for the platform host (`nativePollCommand`).
    /// Commands are stored as pure-ASCII JSON (non-ASCII escaped as \uXXXX / surrogate pairs) so the
    /// JNI `NewStringUTF` (Modified UTF-8) can never abort on emoji or 4-byte characters in titles.
    pub fn pushCommand(self: *AppState, json_str: []const u8) void {
        const copy = escapeJsonNonAscii(self.allocator, json_str) catch return;
        self.commands.append(self.allocator, copy) catch {
            // The command can carry PIN digits.
            std.crypto.secureZero(u8, copy);
            self.allocator.free(copy);
        };
    }

    /// Pops the oldest queued command (caller owns returned slice and must free with `allocator`).
    pub fn popCommand(self: *AppState) ?[:0]u8 {
        if (self.commands.items.len == 0) return null;
        return self.commands.orderedRemove(0);
    }

    // =============================================================================
    // D-pad dispatch
    // =============================================================================

    const FocusSnapshot = struct {
        screen_mode: types.ScreenMode,
        section: types.Section,
        tab: types.FilterTab,
        saved_tab_idx: usize,
        radar_filter_idx: usize,
        library_tab_idx: usize,
        library_place: usize,
        library_sort: types.LibrarySort,
        library_sort_focused: bool,
        library_filter_focused: bool,
        library_filter_open: bool,
        library_filter_row: library_filter.Row,
        library_filter_idx: usize,
        household_index: usize,
        focus_zone: types.FocusZone,
        drawer_open: bool,
        drawer_idx: usize,
        focused_item_idx: usize,
        genre_idx: usize,
        list_idx: usize,
        trending_strip_idx: usize,
        popular_strip_idx: usize,
        search_key_idx: usize,
        search_filter: types.SearchFilter,
        detail_action_idx: usize,
        detail_conn_idx: usize,
        extra_idx: usize,
        clip_idx: usize,
        clip_order: clips.Order,
        wall_focus_idx: usize,
        wall_strip_focus: usize,
        search_hop_idx: usize,
        season_idx: usize,
        episode_idx: usize,
        series_ep_focus: types.SeriesEpisodeFocus,
        settings_tab: types.SettingsTab,
        settings_idx: usize,
        settings_option_idx: usize,
        source_picker_open: bool,
        source_picker_idx: usize,
        source_picker_start_fresh: bool,
        pairing_open: bool,
        pairing_action_idx: usize,
        resume_prompt_open: bool,
        resume_prompt_choice: ResumePromptChoice,
        tray_open: bool,
        tray_season_idx: usize,
        tray_episode_idx: usize,
        post_episode_active: bool,
        post_action: PostEpisodeAction,
    };

    pub fn captureFocus(self: *const AppState) FocusSnapshot {
        return .{
            .screen_mode = self.screen_mode,
            .section = self.section,
            .tab = self.tab,
            .saved_tab_idx = self.saved_tab_idx,
            .radar_filter_idx = self.radar_filter_idx,
            .library_tab_idx = self.library_tab_idx,
            .library_place = self.libraryPlaceIndex(),
            .library_sort = self.library_sort,
            .library_sort_focused = self.library_sort_focused,
            .library_filter_focused = self.library_filter_focused,
            .library_filter_open = self.library_filter.open,
            .library_filter_row = self.library_filter.row,
            .library_filter_idx = self.library_filter.focusedIdx(),
            .household_index = self.household.index,
            .focus_zone = self.focus_zone,
            .drawer_open = self.drawer.open,
            .drawer_idx = self.drawer_idx,
            .focused_item_idx = self.focused_item_idx,
            .genre_idx = self.genre_idx,
            .list_idx = self.list_idx,
            .trending_strip_idx = self.trending_strip_idx,
            .popular_strip_idx = self.popular_strip_idx,
            .search_key_idx = self.search_key_idx,
            .search_filter = self.search_filter,
            .detail_action_idx = self.detail_action_idx,
            .detail_conn_idx = self.detail_conn_idx,
            .extra_idx = self.extra_idx,
            .clip_idx = self.collection.idx,
            .clip_order = self.collection.order,
            .wall_focus_idx = self.wall.focus_idx,
            .wall_strip_focus = self.wall.strip_focus,
            .search_hop_idx = self.search_hop_idx,
            .season_idx = self.season_idx,
            .episode_idx = self.episode_idx,
            .series_ep_focus = self.series_ep_focus,
            .settings_tab = self.settings_tab,
            .settings_idx = self.settings_idx,
            .settings_option_idx = self.settings_option_idx,
            .source_picker_open = self.source_picker.open,
            .source_picker_idx = self.source_picker.selected_idx,
            .source_picker_start_fresh = self.source_picker.start_fresh,
            .pairing_open = self.pairing.open,
            .pairing_action_idx = self.pairing.action_idx,
            .resume_prompt_open = self.resume_prompt.open,
            .resume_prompt_choice = self.resume_prompt.choice,
            .tray_open = self.episode_tray.open,
            .tray_season_idx = self.episode_tray.season_idx,
            .tray_episode_idx = self.episode_tray.episode_idx,
            .post_episode_active = self.post_episode.active,
            .post_action = self.post_episode.action,
        };
    }

    pub fn onDpad(self: *AppState, action: types.DpadAction) void {
        self.onDpadRepeat(action, false);
    }

    pub fn onDpadRepeat(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        // Number keys belong to the PIN keypad alone, and holding a digit never repeats.
        if (action.digit() != null and (is_repeat or self.household.menu != .pin)) return;
        self.focus_from_pointer = false;
        if (is_repeat) {
            if (self.repeat_latch) |latched| {
                if (latched == action) return;
            }
        } else {
            self.repeat_latch = null;
        }
        // Any key press is input: the House Lights idle timer starts over.
        self.house_idle_secs = 0.0;
        self.forgetLibraryPlace();
        const directional = action == .up or action == .down or action == .left or action == .right;
        const was_playing = self.playback.active;
        const before: ?FocusSnapshot = if (directional and !was_playing and self.nav_sound != .off)
            self.captureFocus()
        else
            null;
        self.dispatchDpad(action, is_repeat);
        if (before) |prev| {
            if (!self.playback.active and self.nav_sound != .off and !std.meta.eql(prev, self.captureFocus())) {
                self.pending_nav_sound = self.nav_sound;
            }
        }
    }

    /// Dedicated Fast Forward / Rewind remote key input: wakes the OSD onto the scrub bar and
    /// applies progressive tap-to-skip (on taps) or continuous hold-to-scrub (on repeats).
    pub fn onSeekInput(self: *AppState, dir: i8, is_repeat: bool) void {
        if (dir == 0) return;
        self.house_idle_secs = 0.0;
        // House Lights never swallows FF / RW (BREAD's scanning guardrail): the wakeOsd() below
        // lifts it and this same press or hold seeks.
        if (self.household.open() or self.source_picker.open or self.pairing.open) return;
        if (self.resume_prompt.open) {
            if (!self.resume_prompt.resolving) {
                if (dir < 0) {
                    self.resume_prompt.choice = .start_fresh;
                    self.resume_prompt.lamp_frac.setTarget(0.0, self.reduced_motion);
                } else {
                    self.resume_prompt.choice = .resume_play;
                    self.resume_prompt.lamp_frac.setTarget(self.resume_prompt.progressFraction(), self.reduced_motion);
                }
            }
            return;
        }
        if (!self.playback.active) return;
        if (self.playback_rail.open) self.closePlaybackRail();
        if (self.episode_tray.open) self.closeEpisodeTrayEx(false);
        const step_dir: i8 = if (dir < 0) -1 else 1;
        self.focus_zone = .playback_osd;
        self.wakeOsd();
        self.playback.osd_control = .scrub;
        if (is_repeat) {
            self.applyHoldScrub(step_dir);
        } else {
            self.applyTapSkip(step_dir);
        }
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    /// Whether input goes to the screen itself, not to the player or a modal over it.
    pub fn screenTakesInput(self: *const AppState) bool {
        return !self.playback.active and !self.household.open() and !self.source_picker.open and
            !self.pairing.open and !self.resume_prompt.open;
    }

    pub fn dispatchDpad(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        if (action == .home) {
            self.user_navigated = true;
            self.goHome();
            return;
        }
        // A key that changed nothing (Down before Home is here) leaves the landing to come.
        const before: ?FocusSnapshot = if (!self.user_navigated and self.screenTakesInput()) self.captureFocus() else null;
        // Playing a card moves no focus until the shell answers.
        const plays = self.focus_zone == .content_grid and (action == .select or action == .play_pause);
        defer if (before) |prev| {
            if (plays or !std.meta.eql(prev, self.captureFocus())) self.user_navigated = true;
        };
        if (self.household.open()) {
            // A held OK or number key must not repeat into a second choice or digit.
            if (!is_repeat or (action != .select and action.digit() == null)) self.handleHouseholdDpad(action);
            return;
        }
        if (self.house_veil.on and self.playback.active) {
            if (action == .left or action == .right) {
                // "Holding Left / Right MUST still allow smooth continuous scanning!" Lift onto
                // the scrub bar and fall through to the ordinary tap / hold seek, no latch.
                self.wakeOsd();
                self.focus_zone = .playback_osd;
                self.playback.osd_control = .scrub;
            } else {
                self.handleHouseLightsKey(action);
                return;
            }
        }
        if (action == .media_next or action == .media_prev) {
            // One hop per press: the shell swallows repeats, and so does the engine.
            if (is_repeat or self.source_picker.open or self.pairing.open or self.resume_prompt.open) return;
            self.chapterHop(if (action == .media_next) 1 else -1);
            return;
        }
        if (self.resume_prompt.open) {
            self.handleResumePromptDpad(action, is_repeat);
            return;
        }
        if (self.source_picker.open) {
            self.handleSourcePickerDpad(action);
            return;
        }
        if (self.pairing.open) {
            self.handlePairingModalDpad(action);
            return;
        }
        if (self.playback_rail.open) {
            self.handlePlaybackRailDpad(action);
            return;
        }
        if (self.episode_tray.open) {
            self.handleEpisodeTrayDpad(action);
            return;
        }
        if (self.playback.active) {
            if (self.focus_zone == .playback_up_next and self.isUpNextVisible()) {
                self.handleUpNextDpad(action, is_repeat);
            } else if (self.focus_zone == .playback_skip_segment and self.isSkipChipVisible()) {
                self.handleSkipSegmentDpad(action, is_repeat);
            } else {
                self.handlePlaybackOsdDpad(action, is_repeat);
            }
            return;
        }
        if (self.post_episode.active) {
            self.handlePostEpisodeDpad(action);
            return;
        }
        if (self.drawer.open) {
            self.handleDrawerDpad(action);
            return;
        }
        if (self.libraryFiltersOpen()) return self.handleLibraryFilterDpad(action);
        if (!self.isValidScreenZone(self.focus_zone)) {
            self.restoreScreenFocus(self.focus_zone);
        }
        switch (self.focus_zone) {
            .drawer => self.handleDrawerDpad(action),
            .top_tabs => self.handleTopTabsDpad(action),
            .category_strip => self.handleCategoryStripDpad(action),
            .content_grid => {
                if (self.section == .settings) self.handleSettingsDpad(action) else self.handleContentGridDpad(action);
            },
            .settings_tabs => self.handleSettingsTabsDpad(action),
            .settings_options => self.handleSettingsOptionsDpad(action),
            .search_keyboard => self.handleSearchKeyboardDpad(action),
            .search_filters => self.handleSearchFiltersDpad(action),
            .search_results => self.handleContentGridDpad(action),
            .search_hops => self.handleSearchHopsDpad(action),
            .detail_actions => self.handleDetailDpad(action),
            .detail_connections => self.handleDetailConnectionsDpad(action),
            .wall_siblings, .wall_grid => self.handleWallDpad(action),
            .series_seasons => self.handleSeasonsDpad(action),
            .series_episodes => self.handleEpisodesDpad(action),
            .source_picker => self.handleSourcePickerDpad(action),
            .pairing_modal => self.handlePairingModalDpad(action),
            .resume_prompt => self.handleResumePromptDpad(action, is_repeat),
            .playback_osd => self.handlePlaybackOsdDpad(action, is_repeat),
            .playback_rail_tabs, .playback_rail_list => self.handlePlaybackRailDpad(action),
            .playback_up_next => self.handleUpNextDpad(action, is_repeat),
            .playback_skip_segment => self.handleSkipSegmentDpad(action, is_repeat),
            .playback_tray_seasons, .playback_tray_episodes => self.handleEpisodeTrayDpad(action),
            .post_episode_actions => self.handlePostEpisodeDpad(action),
            .household => self.handleHouseholdDpad(action),
            .library_filter => self.handleLibraryFilterDpad(action),
            .detail_extras => self.handleDetailExtrasDpad(action),
            .series_extras => self.handleSeriesExtrasDpad(action),
            .collection_sort, .collection_list => self.handleCollectionDpad(action),
        }
    }

    fn goHome(self: *AppState) void {
        self.household.close();
        self.stopTrailerIfActive();
        self.closeSourcePicker();
        self.closePairingModal();
        if (self.resume_prompt.open or (!self.playback.active and self.detail_item != null)) {
            self.emitCancelPreparePlay();
        }
        if (self.resume_prompt.open) {
            self.resume_prompt.open = false;
            self.resume_prompt.tween.snap(false);
            self.resume_prompt.overlay_alpha.snap(0.0);
            self.resume_prompt.clearPayload();
        }
        if (self.playback.active) {
            self.pushCommand("{\"cmd\":\"stop\"}");
            self.playback.active = false;
            self.playback.paused = false;
            self.playback_stop_pending = true;
            self.playback_stop_pending_secs = 0.0;
            self.refreshLibraryShelves();
        }
        self.teardownPlaybackState(true);
        if (self.detail_item) |*d| d.deinit(self.allocator);
        self.detail_item = null;
        self.resetDetailHistory();
        // Home collapses the Detail ⇄ Wall trail.
        self.clearTrail();
        self.resetWallData();
        self.detail_conn_count = 0;
        self.dropDetailExtras();
        self.series.clear(self.allocator);
        self.collection.clear(self.allocator);
        self.screen_mode = .browse;
        self.drawer.set(false, self.reduced_motion);
        self.resetLibraryFilters();
        self.focused_item_idx = 0;
        self.tab = .continue_watching;
        if (self.library_only) {
            self.section = .library;
            self.library_tab_idx = self.defaultLibraryTabIndex();
            self.loadLibraryTab();
        } else {
            self.section = self.landing_section;
        }
        self.drawer_idx = self.drawerIndexOf(self.section);
        self.focus_zone = .content_grid;
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    // ---------------------------------------------------------------- Wrestling (opt-in)
    /// The drawer's sections in order: the exact pre-wrestling five while wrestling is off,
    /// with `.wrestling` right after `.anime` once the household opts in.
    pub fn drawerSections(self: *const AppState) []const types.Section {
        return types.Section.drawerSections(self.wrestling_enabled, self.library_enabled);
    }

    pub fn drawerCount(self: *const AppState) usize {
        return self.drawerSections().len + @as(usize, @intFromBool(self.household.available()));
    }

    const RadarTarget = struct {
        id: []const u8,
        title: []const u8,
        kind: types.MediaKind,
        work_id: ?i64,
        season: ?u16 = null,
    };

    /// Use the same coordinates for the status, picker and mutation. A native
    /// cour owns season one of its own work. A film has no season at all.
    fn radarTarget(self: *const AppState, item: *const types.MediaItem) ?RadarTarget {
        var target = RadarTarget{ .id = item.id, .title = item.title, .kind = item.kind, .work_id = item.work_id };
        if (self.screen_mode != .series_detail) return target;
        const number = self.series.active_season;
        if (number == 0) return null; // Specials are not a regular season.
        if (!self.series.work_native and !isNativeWorkId(item.id)) {
            if (item.isEpisodic()) target.season = number;
            return target;
        }
        const parts = self.series.seasons;
        const index = findSeasonIndex(parts, number) orelse return null;
        const part = &parts[index];
        if (part.is_optional) return null;
        // Older adapters have no part metadata. Only an unambiguous single
        // work can safely fall back to the parent card.
        if (part.media_id) |id| {
            if (id.len == 0) return null;
            target.id = id;
            target.work_id = part.work_id;
            target.title = part.work_title orelse if (parts.len == 1) item.title else part.name;
            target.kind = if (part.is_movie) .movie else .anime;
        } else if (parts.len != 1) return null;
        if (target.kind != .movie) target.season = 1;
        return target;
    }

    pub fn canMonitorSeries(self: *const AppState) bool {
        const item = if (self.series.item) |*it| it else return false;
        return self.showRadar(item);
    }

    fn showRadar(self: *const AppState, item: *const types.MediaItem) bool {
        if (!self.household.canMonitor()) return false;
        const target = self.radarTarget(item) orelse return false;
        if (!item.isEpisodic() or self.household.radarFor(target.id) != null) return true;
        if (parseLocalShowId(target.id) != null or std.mem.startsWith(u8, target.id, "local:")) return false;
        // A different cour in the franchise has its own ownership and release status.
        if (!mediaIdsMatch(target.id, item.id) or item.owned != true) return true;
        if (item.airing) |info| {
            if (info.next_episode != null or info.next_airing_at != null) return true;
            if (info.ended and item.ended == null) return false;
        }
        return !(item.ended orelse (item.run != null));
    }

    pub fn radarLabel(self: *const AppState, item: *const types.MediaItem) []const u8 {
        return if (self.radarSummary(item) != null) "On Radar" else "Radar";
    }

    pub fn radarSummary(self: *const AppState, item: *const types.MediaItem) ?[]const u8 {
        const target = self.radarTarget(item) orelse return null;
        const row = self.household.radarFor(target.id) orelse return null;
        return row.summary.get();
    }

    fn openRadar(self: *AppState, item: *const types.MediaItem) void {
        const target = self.radarTarget(item) orelse return;
        self.household.openRadar(target.id, target.kind != .movie, target.season, self.focus_zone);
        if (self.household.open()) self.focus_zone = .household;
    }

    fn openProfiles(self: *AppState) void {
        const h = &self.household;
        if (!h.available()) return;
        h.close();
        h.return_zone = self.focus_zone;
        h.menu = .profiles;
        h.focus(h.active);
        self.focus_zone = .household;
    }

    fn closeHousehold(self: *AppState) void {
        if (!self.household.open()) return;
        self.household.close();
        if (self.playback.active) {
            self.focus_zone = .playback_osd;
            self.wakeOsd();
            self.syncCaptionSafeRect();
            return;
        }
        self.restoreScreenFocus(self.household.return_zone);
    }

    fn handleHouseholdDpad(self: *AppState, action: types.DpadAction) void {
        const h = &self.household;
        if (!h.open()) return;
        if (h.menu == .pin) return self.handlePinDpad(action);
        if (action == .back) return self.closeHousehold();
        if (h.pending) return;
        switch (action) {
            .up => h.focus(h.index -| 1),
            .down => h.focus(@min(h.index + 1, h.count() - 1)),
            .select => {
                if (h.row(h.index).selected or (h.menu == .confirm and h.index == 0)) return self.closeHousehold();
                if (h.menu == .profiles) {
                    h.target = h.profiles[h.index].id;
                    // A local player is authoritative even before the Brain has seen its first progress update.
                    if (self.playback.active) return h.confirmSwitch();
                    if (h.pinNeedFor(h.index)) |need| return h.openPin(need, false);
                } else if (h.menu == .confirm) {
                    // "Stop and switch" keeps its intent through the keypad.
                    if (h.indexOf(h.target.get())) |i| {
                        if (h.pinNeedFor(i)) |need| return h.openPin(need, true);
                    }
                }
                self.sendHouseholdCommand();
            },
            else => {},
        }
    }

    fn sendHouseholdCommand(self: *AppState) void {
        const h = &self.household;
        h.failed = false;
        h.elapsed = 0;
        var buf: [4096]u8 = undefined;
        // The command can carry PIN digits. Leave none on the stack.
        defer std.crypto.secureZero(u8, &buf);
        var w: std.Io.Writer = .fixed(&buf);
        const written = self.writeHouseholdCommand(&w);
        if (h.menu == .pin) {
            h.pin_sent = h.pin_len;
            h.wipePin();
        }
        written catch {
            h.failed = true;
            h.pin_sent = 0;
            return;
        };
        h.pending = true;
        h.pending_mode = if (h.menu == .radar) h.modes[h.index] else null;
        self.pushCommand(w.buffered());
    }

    fn handlePinDpad(self: *AppState, action: types.DpadAction) void {
        const h = &self.household;
        if (action == .back) {
            // Back edits first, then leaves.
            if (h.pin_len > 0 and !h.pending) return h.popDigit();
            return self.closeHousehold();
        }
        if (h.pending) return;
        if (action.digit()) |d| {
            if (h.pushDigit(d)) self.sendHouseholdCommand();
            return;
        }
        switch (action) {
            .up, .down, .left, .right => h.pinMove(action),
            .select => {
                if (!h.pinKeyEnabled(h.index)) return;
                switch (h.index) {
                    personal.PIN_CANCEL => self.closeHousehold(),
                    personal.PIN_DELETE => h.popDigit(),
                    personal.PIN_SUBMIT => self.sendHouseholdCommand(),
                    else => if (personal.pinKeyDigit(h.index)) |d| {
                        if (h.pushDigit(d)) self.sendHouseholdCommand();
                    },
                }
            },
            else => {},
        }
    }

    fn writeHouseholdCommand(self: *const AppState, w: *std.Io.Writer) !void {
        const h = &self.household;
        if (h.menu == .radar) {
            const item = self.radarTarget(self.contextItem() orelse return error.StaleTitle) orelse return error.StaleTitle;
            if (!h.canMonitor() or !mediaIdsMatch(item.id, h.media_id.get()) or item.season != h.season)
                return error.StaleTitle;
            const mode = h.modes[h.index];
            try w.writeAll("{\"cmd\":\"set_radar\",\"media_id\":");
            try std.json.Stringify.encodeJsonString(item.id, .{}, w);
            try w.print(",\"kind\":\"{s}\",\"title\":", .{@tagName(item.kind)});
            try std.json.Stringify.encodeJsonString(item.title[0..types.utf8FloorLen(item.title, 512)], .{}, w);
            if (item.work_id) |wid| {
                if (wid > 0) try w.print(",\"work_id\":{d}", .{wid});
            }
            if (mode == .season or mode == .copy) {
                if (h.season) |sn| try w.print(",\"season\":{d}", .{sn});
            } else if (mode == .dismiss) {
                const arrival = h.arrivalFor(item.id) orelse return error.StaleTitle;
                if (arrival.revision.len != 0) {
                    try w.writeAll(",\"revision\":");
                    try std.json.Stringify.encodeJsonString(arrival.revision.get(), .{}, w);
                }
                // Send `milestone:"found"` only for Source found arrivals (which
                // only new Brains emit); omit for Ready to stay compatible with
                // older Brains using `deny_unknown_fields`.
                if (!arrival.newly_ready) {
                    try w.writeAll(",\"milestone\":\"found\"");
                }
            }
            try w.print(",\"mode\":\"{s}\"}}", .{@tagName(mode)});
        } else {
            try w.writeAll("{\"cmd\":\"select_profile\",\"profile_id\":");
            try std.json.Stringify.encodeJsonString(h.target.get(), .{}, w);
            try w.writeAll(",\"expected_profile_id\":");
            try std.json.Stringify.encodeJsonString(h.activeId(), .{}, w);
            const stop = h.menu == .confirm or (h.menu == .pin and h.pin_stop);
            try w.print(",\"stop_playback\":{}", .{stop});
            // Only a keypad submit carries digits; a plain switch keeps the original shape.
            if (h.menu == .pin) {
                try w.writeAll(",\"pin\":\"");
                try w.writeAll(h.pinDigits());
                try w.writeByte('"');
            }
            try w.writeByte('}');
        }
    }

    fn drawerIndexOf(self: *const AppState, section: types.Section) usize {
        for (self.drawerSections(), 0..) |s, i| {
            if (s == section) return i;
        }
        return 0;
    }

    /// Applies the household wrestling flag (from the shell's settings sync or the System row).
    /// Turning it off while Wrestling is on screen lands on Movies immediately; `emit` asks the
    /// shell to store the change on the Brain.
    pub fn setWrestlingEnabled(self: *AppState, enabled: bool, emit: bool) void {
        const changed = self.wrestling_enabled != enabled;
        // The row the drawer highlighted, by section: Wrestling inserting or vanishing shifts
        // every row after Anime, and the highlight must stay on the same section (Search stays
        // Search), falling back to Movies only when Wrestling itself was highlighted.
        const before = self.drawerSections();
        const on_profiles = self.household.available() and self.drawer_idx == before.len;
        const highlighted = before[@min(self.drawer_idx, before.len - 1)];
        const was_radar = self.isSavedRadarTab();
        const was_wrestling = self.section == .saved and self.wrestling_enabled and self.saved_tab_idx == 4;
        self.wrestling_enabled = enabled;
        if (changed and !enabled and self.section == .wrestling) {
            self.changeSection(.movies);
            if (self.drawer.open) self.focus_zone = .drawer else self.focus_zone = self.sectionHomeZone();
        }
        if (changed and self.section == .saved) {
            if (was_radar) {
                self.saved_tab_idx = self.savedRadarTabIndex() orelse 0;
            } else if ((!enabled and was_wrestling) or self.saved_tab_idx >= self.topTabCount()) {
                self.saved_tab_idx = 0;
                self.radar_filter_idx = 0;
                self.acknowledged_arrival = null;
                self.requestFeed(1, false);
            }
        }
        if (self.drawer.open) {
            const keep: types.Section = if (!enabled and highlighted == .wrestling) .movies else highlighted;
            self.drawer_idx = if (on_profiles) self.drawerSections().len else self.drawerIndexOf(keep);
            if (self.household.open()) self.focus_zone = .household;
        } else {
            self.drawer_idx = self.drawerIndexOf(self.section);
        }
        if (emit) {
            var buf: [64]u8 = undefined;
            const msg = std.fmt.bufPrint(&buf, "{{\"cmd\":\"set_wrestling_enabled\",\"enabled\":{s}}}", .{if (enabled) "true" else "false"}) catch return;
            self.pushCommand(msg);
        }
        if (changed) self.syncFocusTargets(false);
    }

    // ---------------------------------------------------------------- Drawer
    pub fn openDrawer(self: *AppState) void {
        if (self.screen_mode != .browse) return;
        self.stopTrailerIfActive();
        self.settings_reset_armed = false;
        self.drawer.set(true, self.reduced_motion);
        self.drawer_idx = self.drawerIndexOf(self.section);
        self.focus_zone = .drawer;
        self.syncFocusTargets(false);
        self.syncCaptionSafeRect();
    }

    pub fn closeDrawer(self: *AppState) void {
        self.drawer.set(false, self.reduced_motion);
        self.focus_zone = self.sectionHomeZone();
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
        self.syncCaptionSafeRect();
    }

    fn sectionHomeZone(self: *const AppState) types.FocusZone {
        return switch (self.section) {
            .search => .search_keyboard,
            .settings => .content_grid,
            .movies, .tv_shows, .anime, .wrestling, .saved, .library => .top_tabs,
        };
    }

    /// Never leave focus stranded on a zone that does not exist on the current screen.
    pub fn ensureValidBrowseFocus(self: *AppState) void {
        if (self.household.open()) {
            self.focus_zone = .household;
            return;
        }
        if (self.playback.active or self.post_episode.active or
            self.episode_tray.open or self.playback_rail.open or
            self.source_picker.open or self.pairing.open or self.resume_prompt.open) return;
        if (!self.isValidScreenZone(self.focus_zone)) {
            self.focus_zone = self.defaultScreenZone();
        }
    }

    fn handleDrawerDpad(self: *AppState, action: types.DpadAction) void {
        switch (action) {
            .up => {
                if (self.drawer_idx > 0) self.drawer_idx -= 1;
            },
            .down => {
                if (self.drawer_idx + 1 < self.drawerCount()) self.drawer_idx += 1;
            },
            .select => {
                const sections = self.drawerSections();
                if (self.household.available() and self.drawer_idx == sections.len) return self.openProfiles();
                const next = sections[@min(self.drawer_idx, sections.len - 1)];
                self.user_navigated = true; // picking the section already open is a choice too
                if (next != self.section) self.changeSection(next);
                self.closeDrawer();
            },
            .right, .back, .long_select => self.closeDrawer(),
            else => {},
        }
    }

    fn changeSection(self: *AppState, next: types.Section) void {
        self.user_navigated = true;
        self.stopTrailerIfActive();
        self.browse_feed_stale = false;
        self.section = next;
        self.resetLibraryFilters();
        if (next == .settings) self.pushCommand("{\"cmd\":\"fetch_service_status\"}");
        if (self.tab == .newly_ready and self.readyRail() == null) self.tab = .continue_watching;
        self.focused_item_idx = 0;
        self.genre_idx = 0;
        self.list_idx = 0;
        self.trending_strip_idx = 0;
        self.popular_strip_idx = 0;
        self.settings_tab = .audio;
        self.settings_idx = 0;
        self.settings_option_idx = 0;
        self.settings_reset_armed = false;
        self.settings_scroll_y.snap(0.0);
        if (next == .library) {
            self.library_tab_idx = self.defaultLibraryTabIndex();
            self.loadLibraryTab();
        } else if (next == .saved or (next.isBrowsable() and self.tab != .continue_watching and self.tab != .newly_ready)) {
            self.requestFeed(1, false);
        }
        self.clampSelection();
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    // ---------------------------------------------------------------- Tabs & category strip
    fn setTab(self: *AppState, t: types.FilterTab) void {
        if (t == self.tab) return;
        self.user_navigated = true;
        self.stopTrailerIfActive();
        self.tab = t;
        self.focused_item_idx = 0;
        if (t != .continue_watching and t != .newly_ready) {
            if (t == .history) {
                self.requestFeed(1, false);
            } else {
                var key_buf: [FEED_KEY_BYTES]u8 = undefined;
                const want = self.desiredFeedKey(&key_buf);
                const cached = if (self.feed) |*f| std.mem.eql(u8, f.id, want) else false;
                if (!cached) self.requestFeed(1, false);
            }
        }
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    fn handleTopTabsDpad(self: *AppState, action: types.DpadAction) void {
        const cur = self.activeTopTabIndex();
        const count = self.topTabCount();
        if (self.hasLibrarySortControl() and self.libraryControlFocused()) {
            switch (action) {
                // Filter, Sort, then back onto the active tab.
                .left => if (self.library_filter_focused) self.focusLibrarySortPill() else self.blurLibraryControls(),
                .right => if (self.library_sort_focused) self.focusLibraryFilterPill(),
                .select => if (self.library_filter_focused) self.openLibraryFilters() else self.toggleLibrarySort(),
                .down => self.blurLibraryControls(),
                .back, .long_select => {
                    self.blurLibraryControls();
                    self.openDrawer();
                },
                else => {},
            }
            return;
        }
        switch (action) {
            .left => {
                if (cur > 0) self.setTopTabIndex(cur - 1) else self.openDrawer();
            },
            .right => {
                if (cur + 1 < count) {
                    self.setTopTabIndex(cur + 1);
                } else if (self.hasLibrarySortControl()) {
                    self.focusLibrarySortPill();
                }
            },
            // Left and Right open the next tab on the way, so this is how a tab keeps its place.
            .up => if (self.hasLibrarySortControl()) self.focusLibrarySortPill(),
            .down, .select => {
                if (action == .select and self.libraryFilteredEmpty()) return self.clearLibraryFilters();
                if (self.tabHasCategoryStrip(self.tab)) {
                    self.focus_zone = .category_strip;
                } else if (self.gridCount() > 0) {
                    self.focus_zone = .content_grid;
                    self.clampSelection();
                } else {
                    self.maybeLoadMore();
                    self.retryFeedIfMissing();
                }
                self.syncFocusTargets(false);
            },
            .back, .long_select => self.openDrawer(),
            .trailer => if (self.focusedItem()) |item| self.openDetailForTrailer(item, .browse),
            else => {},
        }
    }

    fn handleCategoryStripDpad(self: *AppState, action: types.DpadAction) void {
        const count = self.categoryCount(self.tab);
        if (self.section == .library) {
            const at = self.libraryPlaceIndex();
            switch (action) {
                .left => return if (at > 0) self.openLibraryPlace(at - 1) else self.openDrawer(),
                .right => return if (at + 1 < count) self.openLibraryPlace(at + 1),
                .select => if (self.libraryFilteredEmpty()) return self.clearLibraryFilters(),
                else => {},
            }
        }
        const idx_ptr: *usize = if (self.section == .saved)
            &self.radar_filter_idx
        else switch (self.tab) {
            .lists => &self.list_idx,
            .trending => &self.trending_strip_idx,
            .popular => &self.popular_strip_idx,
            else => &self.genre_idx,
        };
        switch (action) {
            .left => {
                if (idx_ptr.* > 0) {
                    idx_ptr.* -= 1;
                    self.onCategoryChanged();
                } else {
                    self.openDrawer();
                }
            },
            .right => {
                if (idx_ptr.* + 1 < count) {
                    idx_ptr.* += 1;
                    self.onCategoryChanged();
                }
            },
            .up, .back => {
                self.focus_zone = .top_tabs;
                self.syncFocusTargets(false);
            },
            .down, .select => {
                if (self.gridCount() > 0) {
                    self.focus_zone = .content_grid;
                    self.clampSelection();
                } else {
                    self.maybeLoadMore();
                    self.retryFeedIfMissing();
                }
                self.syncFocusTargets(false);
            },
            .long_select => self.openDrawer(),
            .trailer => if (self.focusedItem()) |item| self.openDetailForTrailer(item, .browse),
            else => {},
        }
    }

    fn onCategoryChanged(self: *AppState) void {
        self.focused_item_idx = 0;
        self.requestFeed(1, false);
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    // ---------------------------------------------------------------- Grid (Browse & Search results)
    fn handleContentGridDpad(self: *AppState, action: types.DpadAction) void {
        const count = self.gridCount();
        const cols = self.gridColumns();
        const in_search = (self.section == .search);

        switch (action) {
            .left => {
                if (count == 0 or (self.focused_item_idx % cols) == 0) {
                    self.stopTrailerIfActive();
                    if (in_search) {
                        self.focus_zone = .search_keyboard;
                        self.syncFocusTargets(false);
                    } else {
                        self.openDrawer();
                    }
                } else {
                    self.focused_item_idx -= 1;
                    self.onFocusedCardMoved();
                    self.syncFocusTargets(false);
                }
            },
            .right => {
                if (count > 0 and self.focused_item_idx + 1 < count and ((self.focused_item_idx + 1) % cols) != 0) {
                    self.focused_item_idx += 1;
                    self.onFocusedCardMoved();
                    self.syncFocusTargets(false);
                    self.maybeLoadMore();
                }
            },
            .up => {
                if (self.focused_item_idx < cols) {
                    if (in_search) return;
                    self.stopTrailerIfActive();
                    self.focus_zone = if (self.tabHasCategoryStrip(self.tab)) .category_strip else .top_tabs;
                } else {
                    self.focused_item_idx -= cols;
                    self.onFocusedCardMoved();
                }
                self.syncFocusTargets(false);
            },
            .down => {
                if (count == 0) {
                    self.maybeLoadMore();
                    self.retryFeedIfMissing();
                } else {
                    const next_row = self.focused_item_idx + cols;
                    if (next_row < count) {
                        self.focused_item_idx = next_row;
                        self.onFocusedCardMoved();
                        self.syncFocusTargets(false);
                    } else if ((self.focused_item_idx / cols) < ((count - 1) / cols)) {
                        self.focused_item_idx = count - 1;
                        self.onFocusedCardMoved();
                        self.syncFocusTargets(false);
                    }
                    self.maybeLoadMore();
                }
            },
            .select => {
                if (self.focusedItem()) |item| {
                    self.stopTrailerIfActive();
                    const from_cw = !in_search and self.isContinueWatchingTab();
                    if (selectPlaysDirectly(item, from_cw)) {
                        self.requestPlayMedia(item);
                    } else {
                        self.openSeries(item, .browse);
                    }
                }
            },
            .play_pause => {
                if (self.focusedItem()) |item| {
                    self.stopTrailerIfActive();
                    self.requestPlayMedia(item);
                }
            },
            .long_select => {
                if (self.focusedItem()) |item| self.openDetail(item);
            },
            .trailer => {
                if (self.focusedItem()) |item| self.openDetailForTrailer(item, .browse);
            },
            .back => {
                if (self.trailer_active) {
                    self.stopTrailerIfActive();
                } else if (in_search) {
                    self.focus_zone = .search_keyboard;
                    self.syncFocusTargets(false);
                } else {
                    // Climb exactly one tier: grid → category strip (keeping the selected
                    // category, its feed and scroll) → top tabs; tabs without a strip go
                    // straight to the tabs, same as Up from the top row.
                    self.focus_zone = if (self.tabHasCategoryStrip(self.tab)) .category_strip else .top_tabs;
                    self.syncFocusTargets(false);
                }
            },
            else => {},
        }
    }

    /// Seamless infinite scroll: request the next page when focus is within 2 rows of the bottom.
    fn maybeLoadMore(self: *AppState) void {
        if (!self.isFeedActive()) return;
        if (!self.feed_has_more or self.feedPendingForCurrent()) return;
        const count = self.gridCount();
        if (count == 0) {
            // An empty first page that still reports has_more must not halt pagination.
            self.requestFeed(self.feed_page + 1, true);
            return;
        }
        const cols = self.gridColumns();
        const rows = (count + cols - 1) / cols;
        const row = self.focused_item_idx / cols;
        if (rows - 1 - @min(row, rows - 1) <= 2) {
            if ((self.history_spliced_dirty and self.isHistoryTab()) or
                (self.saved_spliced_dirty and self.section == .saved))
            {
                // Local removals shifted server offsets; reload page 1 cleanly so no title is skipped.
                self.requestFeed(1, false);
            } else {
                self.requestFeed(self.feed_page + 1, true);
            }
        }
    }

    /// The current genre/list/trending/saved/library feed never arrived (failed or timed out): ask again.
    fn retryFeedIfMissing(self: *AppState) void {
        if (!self.section.isBrowsable()) return;
        if (self.feedPendingForCurrent()) return;
        var key_buf: [FEED_KEY_BYTES]u8 = undefined;
        const want = self.desiredFeedKey(&key_buf);
        if (want.len == 0) return;
        const cached = if (self.feed) |*f| std.mem.eql(u8, f.id, want) else false;
        if (!cached or self.feed_failed) self.requestFeed(1, false);
    }

    fn requestFeed(self: *AppState, page: u32, append: bool) void {
        var key_buf: [FEED_KEY_BYTES]u8 = undefined;
        const key = self.desiredFeedKey(&key_buf);
        if (key.len == 0) return;
        // Room for three filter values even when every byte has to be escaped as \u00XX.
        var buf: [256 + 3 * 6 * library_filter.VALUE_BYTES]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"load_feed\",\"feed\":") catch return;
        std.json.Stringify.encodeJsonString(key, .{}, w) catch return;
        const gen = if (append) self.feed_gen else self.feed_gen +% 1;
        w.print(",\"page\":{d},\"append\":{s},\"gen\":{d}", .{ page, if (append) "true" else "false", gen }) catch return;
        if (self.libraryScope() != null) self.library_filter.writeParams(w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
        self.feed_gen = gen;
        self.feed_loading = true;
        self.feed_loading_secs = 0.0;
        self.feed_failed = false;
        self.pending_feed_replaces = !append;
        if (!append) self.browse_feed_stale = false; // this is the reload it asks for
        const n = @min(key.len, self.pending_feed_key_buf.len);
        @memcpy(self.pending_feed_key_buf[0..n], key[0..n]);
        self.pending_feed_key_len = n;
    }

    // ---------------------------------------------------------------- Settings
    /// Builds the visible rows for the active Settings category, tucking child options cleanly
    /// under their parent gate (`sub_lang` under `sub_default != off`, `sub_opacity` under
    /// `sub_style == glass`, and `sub_speaker_sfx` under `stream_styling == velvet`).
    pub fn settingsRows(self: *const AppState, buf: *[SETTINGS_MAX_ROWS]types.SettingsRowId) []const types.SettingsRowId {
        var n: usize = 0;
        switch (self.settings_tab) {
            .audio => {
                buf[n] = .audio_output;
                n += 1;
                if (self.web_platform == .none) {
                    buf[n] = .volume_leveling;
                    n += 1;
                }
                buf[n] = .audio_lang;
                n += 1;
                // HTML video and AVPlay do not expose independent audio/video release clocks.
                if (self.web_platform == .none) {
                    buf[n] = .audio_delay_ms;
                    n += 1;
                }
                buf[n] = .nav_sound;
                n += 1;
            },
            .playback => {
                buf[n] = .seek_step;
                n += 1;
                buf[n] = .auto_play_next;
                n += 1;
                buf[n] = .skip_segments;
                n += 1;
                buf[n] = .chapters;
                n += 1;
                if (self.web_platform == .none) {
                    buf[n] = .match_frame_rate;
                    n += 1;
                    buf[n] = .frame_rate_delay_secs;
                    n += 1;
                }
                buf[n] = .instant_trailer;
                n += 1;
                buf[n] = .trailer_sound;
                n += 1;
                buf[n] = .reduced_motion;
                n += 1;
                buf[n] = .lights_out;
                n += 1;
            },
            .subtitles => {
                buf[n] = .sub_default;
                n += 1;
                if (self.subtitle_default != .off) {
                    buf[n] = .sub_lang;
                    n += 1;
                }
                // Never tucked: Auto also covers Forced-only / Off defaults the moment the
                // viewer turns subtitles on from the playback bar.
                buf[n] = .sub_translate_foreign;
                n += 1;
                buf[n] = .sub_style;
                n += 1;
                if (self.subtitle_style == .glass) {
                    buf[n] = .sub_opacity;
                    n += 1;
                }
                buf[n] = .sub_color;
                n += 1;
                buf[n] = .sub_size;
                n += 1;
                buf[n] = .sub_position;
                n += 1;
                buf[n] = .sub_stream_styling;
                n += 1;
                if (self.stream_styling == .velvet) {
                    buf[n] = .sub_speaker_sfx;
                    n += 1;
                }
            },
            .remote => {
                buf[n] = .phone_pairing;
                n += 1;
                buf[n] = .brain_address;
                n += 1;
                buf[n] = .reconnect_brain;
                n += 1;
                buf[n] = .refresh_library;
                n += 1;
            },
            .system => {
                buf[n] = .default_felt;
                n += 1;
                buf[n] = .adaptive_color;
                n += 1;
                buf[n] = .poster_size;
                n += 1;
                buf[n] = .hide_watched;
                n += 1;
                if (self.library_enabled and !self.library_only) {
                    buf[n] = .owned_only;
                    n += 1;
                }
                buf[n] = .blur_unwatched;
                n += 1;
                buf[n] = .wrestling_section;
                n += 1;
                buf[n] = .device_codecs;
                n += 1;
                buf[n] = .service_status;
                n += 1;
                buf[n] = .about_velvet;
                n += 1;
                buf[n] = .clear_cache;
                n += 1;
                buf[n] = .reset_settings;
                n += 1;
            },
        }
        return buf[0..n];
    }

    pub fn focusedSettingsRow(self: *const AppState) types.SettingsRowId {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        if (rows.len == 0) return .audio_output;
        return rows[@min(self.settings_idx, rows.len - 1)];
    }

    /// Returns the index of the currently active choice within Column 3's option ladder.
    pub fn settingsActiveOptionIndex(self: *const AppState, row: types.SettingsRowId) usize {
        return switch (row) {
            .audio_output => switch (self.audio_output) {
                .auto => 0,
                .optical_spdif => 1,
                .hdmi_earc => 2,
                .stereo_pcm => 3,
            },
            .audio_lang => switch (self.audio_lang) {
                .original => 0,
                .device_default => 1,
                .en => 2,
                .ja => 3,
                .es => 4,
                .fr => 5,
            },
            .nav_sound => self.nav_sound.ladderIndex(),
            .default_felt => @backingInt(self.default_felt_dye),
            .poster_size => self.poster_size.index(),
            .frame_rate_delay_secs => std.mem.findScalar(u8, &types.frame_rate_delays, self.frame_rate_delay_secs) orelse 0,
            .audio_delay_ms => @intCast(@divTrunc(self.audio_delay_ms + 500, 25)),
            .seek_step => switch (self.seek_step) {
                .s10 => 0,
                .s15 => 1,
                .s30 => 2,
            },
            .lights_out => self.lights_out.index(),
            .skip_segments => switch (self.skip_segments_mode) {
                .ask => 0,
                .auto_intros => 1,
                .auto_all => 2,
                .off => 3,
            },
            .sub_default => switch (self.subtitle_default) {
                .on => 0,
                .forced_only => 1,
                .off => 2,
            },
            .sub_lang => switch (self.subtitle_lang) {
                .device_default => 0,
                .en => 1,
                .ja => 2,
                .es => 3,
                .fr => 4,
            },
            .sub_style => switch (self.subtitle_style) {
                .minimal => 0,
                .glass => 1,
                .cinema => 2,
                .high_contrast => 3,
            },
            .sub_opacity => switch (self.subtitle_opacity) {
                .subtle => 0,
                .default => 1,
                .solid => 2,
            },
            .sub_color => switch (self.subtitle_color) {
                .white => 0,
                .ivory => 1,
                .gold => 2,
            },
            .sub_size => switch (self.subtitle_size) {
                .small => 0,
                .default => 1,
                .large => 2,
            },
            .sub_position => switch (self.subtitle_position) {
                .low => 0,
                .default => 1,
                .raised => 2,
            },
            .sub_translate_foreign => if (self.sub_translate_foreign) 0 else 1,
            .sub_stream_styling => switch (self.stream_styling) {
                .velvet => 0,
                .as_authored => 1,
            },
            else => 0,
        };
    }

    /// Applies an explicit choice index from Column 3's option ladder and emits the same command
    /// as cycling, preserving live subtitle preview and live navigation-sound auditioning.
    pub fn selectSettingsOption(self: *AppState, row: types.SettingsRowId, idx: usize) void {
        switch (row) {
            .audio_output => {
                const opts = [_]types.AudioOutputSetting{ .auto, .optical_spdif, .hdmi_earc, .stereo_pcm };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.audio_output) return;
                self.audio_output = next;
                self.emitPlaybackSettings();
            },
            .audio_lang => {
                const opts = [_]types.AudioLanguagePref{ .original, .device_default, .en, .ja, .es, .fr };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.audio_lang) return;
                self.audio_lang = next;
                self.emitPlaybackSettings();
            },
            .nav_sound => {
                const opts = types.NavSound.LADDER_ORDER;
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.nav_sound) return;
                self.nav_sound = next;
                self.emitNavSoundSetting();
            },
            .default_felt => {
                const opts = [_]dye.DyeId{ .oxblood, .bottle, .ochre, .rust, .teal };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.default_felt_dye) return;
                self.setDefaultFeltDye(next, false);
                self.emitPlaybackSettings();
            },
            .poster_size => {
                const next = types.PosterSize.fromIndex(idx);
                if (next == self.poster_size) return;
                self.setPosterSize(next);
                self.emitPlaybackSettings();
            },
            .frame_rate_delay_secs => {
                const next = types.frame_rate_delays[@min(idx, types.frame_rate_delays.len - 1)];
                if (next == self.frame_rate_delay_secs) return;
                self.frame_rate_delay_secs = next;
                self.emitPlaybackSettings();
            },
            .audio_delay_ms => {
                const next = types.audioDelayAt(idx);
                if (next == self.audio_delay_ms) return;
                self.audio_delay_ms = next;
                self.emitPlaybackSettings();
            },
            .seek_step => {
                const opts = [_]types.SeekStep{ .s10, .s15, .s30 };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.seek_step) return;
                self.seek_step = next;
                self.emitPlaybackSettings();
            },
            .skip_segments => {
                const opts = [_]types.SkipSegmentsMode{ .ask, .auto_intros, .auto_all, .off };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.skip_segments_mode) return;
                self.skip_segments_mode = next;
                self.emitPlaybackSettings();
            },
            .lights_out => self.setLightsOut(types.LightsOut.fromIndex(@min(idx, types.LightsOut.LADDER_LEN - 1)), true),
            .sub_default => {
                const opts = [_]types.SubtitleDefaultMode{ .on, .forced_only, .off };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.subtitle_default) return;
                self.subtitle_default = next;
                self.clampSettingsIdx();
                self.emitSubtitleSettings();
            },
            .sub_lang => {
                const opts = [_]types.SubtitleLanguagePref{ .device_default, .en, .ja, .es, .fr };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.subtitle_lang) return;
                self.subtitle_lang = next;
                self.emitSubtitleSettings();
            },
            .sub_translate_foreign => {
                const next = idx == 0;
                if (next == self.sub_translate_foreign) return;
                self.sub_translate_foreign = next;
                self.emitSubtitleSettings();
            },
            .sub_style => {
                const opts = [_]types.SubtitleStyle{ .minimal, .glass, .cinema, .high_contrast };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.subtitle_style) return;
                self.subtitle_style = next;
                self.clampSettingsIdx();
                self.emitSubtitleSettings();
            },
            .sub_opacity => {
                const opts = [_]types.SubtitleOpacity{ .subtle, .default, .solid };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.subtitle_opacity) return;
                self.subtitle_opacity = next;
                self.emitSubtitleSettings();
            },
            .sub_color => {
                const opts = [_]types.SubtitleColor{ .white, .ivory, .gold };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.subtitle_color) return;
                self.subtitle_color = next;
                self.emitSubtitleSettings();
            },
            .sub_size => {
                const opts = [_]types.SubtitleSize{ .small, .default, .large };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.subtitle_size) return;
                self.subtitle_size = next;
                self.emitSubtitleSettings();
            },
            .sub_position => {
                const opts = [_]types.SubtitlePosition{ .low, .default, .raised };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.subtitle_position) return;
                self.subtitle_position = next;
                self.emitSubtitleSettings();
                self.syncCaptionSafeRect();
            },
            .sub_stream_styling => {
                const opts = [_]types.StreamStyling{ .velvet, .as_authored };
                const next = opts[@min(idx, opts.len - 1)];
                if (next == self.stream_styling) return;
                self.stream_styling = next;
                self.clampSettingsIdx();
                self.emitSubtitleSettings();
            },
            else => {},
        }
    }

    fn clampSettingsIdx(self: *AppState) void {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        if (rows.len == 0) {
            self.settings_idx = 0;
        } else if (self.settings_idx >= rows.len) {
            self.settings_idx = rows.len - 1;
        }
        const cur_row = self.focusedSettingsRow();
        if (self.focus_zone == .settings_options) {
            const count = cur_row.optionCount();
            const row_changed = if (self.settings_options_row) |r| r != cur_row else false;
            if (count == 0 or row_changed) {
                self.focus_zone = .content_grid;
                self.settings_option_idx = 0;
                self.settings_options_row = null;
            } else {
                self.settings_option_idx = @min(self.settings_option_idx, count - 1);
            }
        }
        self.updateSettingsScroll(false);
    }

    pub fn settingsRowHeight(row: types.SettingsRowId) f32 {
        return if (row.isTucked()) SETTINGS_SUBROW_H else SETTINGS_ROW_H;
    }

    fn settingsRowTopAndHeight(rows: []const types.SettingsRowId, idx: usize) struct { top: f32, height: f32 } {
        var y: f32 = 0.0;
        for (rows, 0..) |r, i| {
            if (r.groupHeader() != null) {
                if (i > 0) y += 22.0;
                y += 28.0 + 6.0;
            }
            const rh = settingsRowHeight(r);
            if (i == idx) return .{ .top = y, .height = rh };
            y += rh;
            if (i + 1 < rows.len and rows[i + 1].groupHeader() == null) {
                y += SETTINGS_ROW_GAP;
            }
        }
        return .{ .top = y, .height = 0.0 };
    }

    pub fn settingsContentHeight(self: *const AppState) f32 {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        var h: f32 = 0.0;
        for (rows, 0..) |r, i| {
            if (r.groupHeader() != null) {
                if (i > 0) h += 22.0;
                h += 28.0 + 6.0;
            }
            h += settingsRowHeight(r);
            if (i + 1 < rows.len and rows[i + 1].groupHeader() == null) {
                h += SETTINGS_ROW_GAP;
            }
        }
        return h;
    }

    pub fn updateSettingsScroll(self: *AppState, snap: bool) void {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        const total_h = self.settingsContentHeight();
        const max_scroll = @max(0.0, total_h - SETTINGS_LIST_HEIGHT);
        if (max_scroll <= 0.5 or rows.len == 0) {
            if (snap or self.reduced_motion) self.settings_scroll_y.snap(0.0) else self.settings_scroll_y.setTarget(0.0, false);
            return;
        }
        const idx = @min(self.settings_idx, rows.len - 1);
        const geom = settingsRowTopAndHeight(rows, idx);
        const row_top = geom.top;
        const row_bot = row_top + geom.height;
        var target = self.settings_scroll_y.target;
        const margin: f32 = 24.0;
        if (idx == 0) {
            target = 0.0;
        } else if (row_top < target + margin) {
            target = @max(0.0, row_top - margin);
        } else if (row_bot > target + SETTINGS_LIST_HEIGHT - margin) {
            target = row_bot - (SETTINGS_LIST_HEIGHT - margin);
        }
        target = std.math.clamp(target, 0.0, max_scroll);
        if (snap or self.reduced_motion) self.settings_scroll_y.snap(target) else self.settings_scroll_y.setTarget(target, false);
    }

    pub fn setSettingsTab(self: *AppState, next: types.SettingsTab) void {
        if (next == self.settings_tab) return;
        self.settings_tab = next;
        self.settings_idx = 0;
        self.settings_option_idx = 0;
        self.settings_reset_armed = false;
        self.updateSettingsScroll(true);
    }

    /// Column 1 (Left Category Rail): Up/Down switch category live; Right/OK enter Column 2;
    /// Left/Back open the Velvet navigation drawer.
    fn handleSettingsTabsDpad(self: *AppState, action: types.DpadAction) void {
        const cur = @backingInt(self.settings_tab);
        switch (action) {
            .up => {
                if (cur > 0) {
                    self.setSettingsTab(@fromBackingInt(@intCast(cur - 1)));
                }
            },
            .down => {
                if (cur + 1 < types.SettingsTab.count) {
                    self.setSettingsTab(@fromBackingInt(@intCast(cur + 1)));
                }
            },
            .right, .select => {
                self.focus_zone = .content_grid;
                self.clampSettingsIdx();
            },
            .left, .back, .long_select => self.openDrawer(),
            else => {},
        }
    }

    pub fn activateSettingsRow(self: *AppState, row: types.SettingsRowId, allow_actions: bool) void {
        if (row != .reset_settings) self.settings_reset_armed = false;
        switch (row) {
            .audio_output => {
                self.audio_output = self.audio_output.next();
                self.emitPlaybackSettings();
            },
            .volume_leveling => {
                self.volume_leveling_enabled = !self.volume_leveling_enabled;
                self.emitPlaybackSettings();
            },
            .frame_rate_delay_secs, .audio_delay_ms => self.selectSettingsOption(row, (self.settingsActiveOptionIndex(row) + 1) % row.optionCount()),
            .owned_only => {
                self.owned_only = !self.owned_only;
                self.emitPlaybackSettings();
            },
            .match_frame_rate => {
                self.match_frame_rate = !self.match_frame_rate;
                self.emitPlaybackSettings();
            },
            .audio_lang => {
                self.audio_lang = self.audio_lang.next();
                self.emitPlaybackSettings();
            },
            .nav_sound => {
                self.nav_sound = self.nav_sound.next();
                self.emitNavSoundSetting();
            },
            .seek_step => {
                self.seek_step = self.seek_step.next();
                self.emitPlaybackSettings();
            },
            .instant_trailer => {
                self.instant_trailer_enabled = !self.instant_trailer_enabled;
                self.emitPlaybackSettings();
            },
            .trailer_sound => {
                self.trailer_sound_enabled = !self.trailer_sound_enabled;
                self.emitPlaybackSettings();
            },
            .default_felt => {
                self.setDefaultFeltDye(self.default_felt_dye.next(), false);
                self.emitPlaybackSettings();
            },
            .adaptive_color => {
                self.setAdaptiveColor(!self.adaptive_color, false);
                self.emitPlaybackSettings();
            },
            .poster_size => {
                self.setPosterSize(self.poster_size.next());
                self.emitPlaybackSettings();
            },
            .hide_watched => {
                self.setHideWatched(!self.hide_watched);
                self.emitPlaybackSettings();
            },
            .blur_unwatched => {
                self.blur_unwatched_episodes = !self.blur_unwatched_episodes;
                self.emitPlaybackSettings();
            },
            .wrestling_section => self.setWrestlingEnabled(!self.wrestling_enabled, true),
            .auto_play_next => {
                self.auto_play_next_enabled = !self.auto_play_next_enabled;
                self.emitPlaybackSettings();
            },
            .skip_segments => {
                self.skip_segments_mode = self.skip_segments_mode.next();
                self.emitPlaybackSettings();
            },
            .chapters => {
                self.setChaptersEnabled(!self.chapters_enabled);
                self.emitPlaybackSettings();
            },
            .lights_out => self.setLightsOut(self.lights_out.next(), true),
            .reduced_motion => {
                self.setReducedMotion(!self.reduced_motion);
                self.emitPlaybackSettings();
                self.emitSubtitleSettings();
            },
            .sub_default => {
                self.subtitle_default = self.subtitle_default.next();
                self.clampSettingsIdx();
                self.emitSubtitleSettings();
            },
            .sub_lang => {
                self.subtitle_lang = self.subtitle_lang.next();
                self.emitSubtitleSettings();
            },
            .sub_translate_foreign => {
                self.sub_translate_foreign = !self.sub_translate_foreign;
                self.emitSubtitleSettings();
            },
            .sub_style => {
                self.subtitle_style = self.subtitle_style.next();
                self.clampSettingsIdx();
                self.emitSubtitleSettings();
            },
            .sub_opacity => {
                self.subtitle_opacity = self.subtitle_opacity.next();
                self.emitSubtitleSettings();
            },
            .sub_color => {
                self.subtitle_color = self.subtitle_color.next();
                self.emitSubtitleSettings();
            },
            .sub_size => {
                self.subtitle_size = self.subtitle_size.next();
                self.emitSubtitleSettings();
            },
            .sub_position => {
                self.subtitle_position = self.subtitle_position.next();
                self.emitSubtitleSettings();
                self.syncCaptionSafeRect();
            },
            .sub_stream_styling => {
                self.stream_styling = self.stream_styling.next();
                self.clampSettingsIdx();
                self.emitSubtitleSettings();
            },
            .sub_speaker_sfx => {
                self.speaker_sfx_styling = !self.speaker_sfx_styling;
                self.emitSubtitleSettings();
            },
            .phone_pairing => if (allow_actions) self.openPairingModal(),
            // The Android shell owns the address dialog (validation, `/health` probe, prefs);
            // it stays reachable offline so a wrong address can always be corrected.
            .brain_address => if (allow_actions) self.pushCommand("{\"cmd\":\"edit_brain_url\"}"),
            .reconnect_brain => if (allow_actions) self.pushCommand("{\"cmd\":\"reconnect_brain\"}"),
            .refresh_library => if (allow_actions) self.pushCommand("{\"cmd\":\"refresh_home\"}"),
            .clear_cache => if (allow_actions) self.pushCommand("{\"cmd\":\"clear_cache\"}"),
            .reset_settings => if (allow_actions) {
                if (!self.settings_reset_armed) {
                    self.settings_reset_armed = true;
                } else {
                    self.settings_reset_armed = false;
                    self.resetAllSettings();
                }
            },
            .service_status => self.service_status.advance(),
            .device_codecs, .about_velvet => {},
        }
    }

    pub fn resetAllSettings(self: *AppState) void {
        self.audio_output = .auto;
        self.volume_leveling_enabled = false;
        self.match_frame_rate = false;
        self.frame_rate_delay_secs = 0;
        self.audio_delay_ms = 0;
        self.owned_only = false;
        self.audio_lang = .original;
        self.nav_sound = .velvet_felt;
        self.seek_step = .s15;
        self.instant_trailer_enabled = false;
        self.trailer_sound_enabled = true;
        self.auto_play_next_enabled = true;
        self.skip_segments_mode = .ask;
        self.setChaptersEnabled(false);
        self.tray_hint_uses = 0;
        self.setReducedMotion(false);
        self.setDefaultFeltDye(.oxblood, false);
        self.setAdaptiveColor(false, false);
        self.setPosterSize(.regular);
        self.setLibrarySort(.recent);
        self.setHideWatched(false);
        self.blur_unwatched_episodes = false;
        self.setLightsOut(.default, false);
        self.subtitle_default = .on;
        self.subtitle_lang = .device_default;
        self.subtitle_style = .minimal;
        self.subtitle_color = .white;
        self.subtitle_opacity = .default;
        self.subtitle_size = .default;
        self.subtitle_position = .default;
        self.stream_styling = .velvet;
        self.speaker_sfx_styling = true;
        self.sub_translate_foreign = true;
        self.pushCommand("{\"cmd\":\"reset_settings\"}");
        self.emitPlaybackSettings();
        self.emitSubtitleSettings();
        self.emitNavSoundSetting();
        self.syncCaptionSafeRect();
        self.clampSettingsIdx();
    }

    /// Column 2 (Settings Ledger): Up/Down move rows; Right enters Column 3 option ladder
    /// on choice rows (never firing actions); OK cycles/toggles/runs immediately; Left/Back
    /// step back one column to the Category Rail.
    fn handleSettingsDpad(self: *AppState, action: types.DpadAction) void {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        const count = rows.len;
        switch (action) {
            .up => {
                self.settings_reset_armed = false;
                if (self.settings_idx > 0) {
                    self.settings_idx -= 1;
                    self.updateSettingsScroll(false);
                }
            },
            .down => {
                self.settings_reset_armed = false;
                if (count > 0 and self.settings_idx + 1 < count) {
                    self.settings_idx += 1;
                    self.updateSettingsScroll(false);
                }
            },
            .right => {
                if (count > 0) {
                    const row = rows[@min(self.settings_idx, count - 1)];
                    if (row.isChoice()) {
                        self.settings_reset_armed = false;
                        self.settings_option_idx = self.settingsActiveOptionIndex(row);
                        self.settings_options_row = row;
                        self.focus_zone = .settings_options;
                    }
                }
            },
            .select => {
                if (count > 0) {
                    const row = rows[@min(self.settings_idx, count - 1)];
                    self.activateSettingsRow(row, true);
                }
            },
            .left, .back => {
                self.settings_reset_armed = false;
                self.focus_zone = .settings_tabs;
            },
            .long_select => self.openDrawer(),
            else => {},
        }
    }

    /// Column 3 (Interactive Inspector Option Ladder): Up/Down step in both directions with
    /// immediate live apply & audition; Left/Back/OK return cleanly to the parent row.
    fn handleSettingsOptionsDpad(self: *AppState, action: types.DpadAction) void {
        const row = self.focusedSettingsRow();
        const opt_count = row.optionCount();
        if (opt_count == 0) {
            self.focus_zone = .content_grid;
            return;
        }
        switch (action) {
            .up => {
                if (self.settings_option_idx > 0) {
                    self.settings_option_idx -= 1;
                    self.selectSettingsOption(row, self.settings_option_idx);
                }
            },
            .down => {
                if (self.settings_option_idx + 1 < opt_count) {
                    self.settings_option_idx += 1;
                    self.selectSettingsOption(row, self.settings_option_idx);
                }
            },
            .left, .back, .select => {
                self.focus_zone = .content_grid;
            },
            .long_select => self.openDrawer(),
            else => {},
        }
    }

    pub fn openPairingModal(self: *AppState) void {
        if (!self.pairing.open) self.pairing.return_zone = self.focus_zone;
        self.pairing.open = true;
        self.pairing.loading = true;
        self.pairing.loading_secs = 0.0;
        self.pairing.load_failed = false;
        self.pairing.action_idx = 1;
        self.pairing.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.focus_zone = .pairing_modal;
        self.pushCommand("{\"cmd\":\"fetch_pairing\"}");
        self.syncCaptionSafeRect();
    }

    pub fn closePairingModal(self: *AppState) void {
        const was_open = self.pairing.open;
        self.pairing.open = false;
        self.pairing.loading = false;
        self.pairing.loading_secs = 0.0;
        self.pairing.overlay_alpha.setTarget(0.0, self.reduced_motion);
        if (was_open) {
            if (self.playback.active) {
                self.focus_zone = .playback_osd;
            } else if (self.post_episode.active) {
                self.focus_zone = .post_episode_actions;
            } else {
                self.restoreScreenFocus(self.pairing.return_zone);
            }
        }
        self.syncCaptionSafeRect();
    }

    /// Formats `{remote_url}#pair={pair_code}` (or `remote_url` if no pair code is present) into `buf`.
    pub fn pairingQrUrl(self: *const AppState, buf: []u8) []const u8 {
        const info = if (self.pairing.info) |*i| i else return "";
        if (info.remote_url.len == 0) return "";
        if (info.pair_code.len > 0) {
            return std.fmt.bufPrint(buf, "{s}#pair={s}", .{ info.remote_url, info.pair_code }) catch info.remote_url;
        }
        return info.remote_url;
    }

    fn handlePairingModalDpad(self: *AppState, action: types.DpadAction) void {
        switch (action) {
            .left => {
                if (self.pairing.action_idx > 0) self.pairing.action_idx -= 1;
            },
            .right => {
                if (self.pairing.action_idx + 1 < PairingAction.count) self.pairing.action_idx += 1;
            },
            .select => switch (@as(PairingAction, @fromBackingInt(@intCast(@min(self.pairing.action_idx, PairingAction.count - 1))))) {
                .refresh => {
                    self.pairing.loading = true;
                    self.pairing.loading_secs = 0.0;
                    self.pairing.load_failed = false;
                    self.pushCommand("{\"cmd\":\"fetch_pairing\"}");
                },
                .close => self.closePairingModal(),
            },
            .back => self.closePairingModal(),
            else => {},
        }
    }

    // ---------------------------------------------------------------- Search
    fn handleSearchKeyboardDpad(self: *AppState, action: types.DpadAction) void {
        const idx = self.search_key_idx;
        const on_grid = idx < KEYBOARD_GRID_KEYS;
        const row = idx / KEYBOARD_COLS;
        const col = idx % KEYBOARD_COLS;
        const act = idx -| KEYBOARD_GRID_KEYS;
        switch (action) {
            .up => {
                if (on_grid) {
                    if (row > 0) self.search_key_idx -= KEYBOARD_COLS;
                } else {
                    self.search_key_idx = KEYBOARD_GRID_KEYS - KEYBOARD_COLS + act * 2;
                }
            },
            .down => {
                if (on_grid) {
                    if (row + 1 < KEYBOARD_GRID_KEYS / KEYBOARD_COLS) {
                        self.search_key_idx += KEYBOARD_COLS;
                    } else {
                        self.search_key_idx = KEYBOARD_GRID_KEYS + col / 2;
                    }
                } else {
                    self.focus_zone = .search_filters;
                }
            },
            .left => {
                if (on_grid) {
                    if (col > 0) self.search_key_idx -= 1 else self.openDrawer();
                } else {
                    if (act > 0) self.search_key_idx -= 1 else self.openDrawer();
                }
            },
            .right => {
                const at_edge = if (on_grid) col + 1 == KEYBOARD_COLS else act + 1 == KEYBOARD_ACTIONS.len;
                if (!at_edge) {
                    self.search_key_idx += 1;
                } else {
                    self.enterSearchResults();
                }
            },
            .select => self.pressSearchKey(idx),
            .back, .long_select => self.openDrawer(),
            else => {},
        }
    }

    fn enterSearchResults(self: *AppState) void {
        if (self.gridCount() == 0) return;
        self.focus_zone = .search_results;
        self.clampSelection();
        self.syncFocusTargets(false);
    }

    pub fn pressSearchKey(self: *AppState, idx: usize) void {
        if (idx < KEYBOARD_GRID_KEYS) {
            if (self.search_query_len < self.search_query_buf.len) {
                const ch = KEYBOARD_KEYS[idx];
                self.search_query_buf[self.search_query_len] = std.ascii.toLower(ch);
                self.search_query_len += 1;
            }
        } else switch (idx - KEYBOARD_GRID_KEYS) {
            0 => {
                if (self.search_query_len > 0 and self.search_query_len < self.search_query_buf.len and
                    self.search_query_buf[self.search_query_len - 1] != ' ')
                {
                    self.search_query_buf[self.search_query_len] = ' ';
                    self.search_query_len += 1;
                }
            },
            1 => {
                if (self.search_query_len > 0) {
                    var n = self.search_query_len - 1;
                    while (n > 0 and (self.search_query_buf[n] & 0xC0) == 0x80) n -= 1;
                    self.search_query_len = n;
                }
            },
            else => self.search_query_len = 0,
        }
        self.focused_item_idx = 0;
        self.emitSearch();
    }

    fn emitSearch(self: *AppState) void {
        var buf: [320]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"search\",\"query\":") catch return;
        std.json.Stringify.encodeJsonString(self.searchQuery(), .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn handleSearchFiltersDpad(self: *AppState, action: types.DpadAction) void {
        const cur = @backingInt(self.search_filter);
        switch (action) {
            .left => {
                if (cur > 0) {
                    self.search_filter = @fromBackingInt(@intCast(cur - 1));
                    self.focused_item_idx = 0;
                    self.syncFocusTargets(false);
                    self.snapGridScroll();
                } else {
                    self.openDrawer();
                }
            },
            .right => {
                if (cur + 1 < types.SearchFilter.count) {
                    self.search_filter = @fromBackingInt(@intCast(cur + 1));
                    self.focused_item_idx = 0;
                    self.syncFocusTargets(false);
                    self.snapGridScroll();
                } else {
                    self.enterSearchResults();
                }
            },
            .up, .back => self.focus_zone = .search_keyboard,
            .down => if (self.searchHops().len > 0) {
                self.search_hop_idx = @min(self.search_hop_idx, self.searchHops().len - 1);
                self.focus_zone = .search_hops;
            },
            .select => self.enterSearchResults(),
            else => {},
        }
    }

    // ---------------------------------------------------------------- Detail & Trailer sheet
    pub fn openDetail(self: *AppState, item: *const types.MediaItem) void {
        self.openDetailEx(item, .browse, !self.trailer_sound_enabled);
    }

    pub fn openDetailForTrailer(self: *AppState, item: *const types.MediaItem, return_mode: types.ScreenMode) void {
        self.openDetailEx(item, return_mode, false);
    }

    fn emitSilentRadarDismiss(self: *AppState, item: *const types.MediaItem, revision: []const u8, found_only: bool) void {
        if (!self.household.canMonitor() or item.id.len == 0 or revision.len == 0) return;
        var buf: [1024]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"set_radar\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(item.id, .{}, w) catch return;
        w.print(",\"kind\":\"{s}\",\"title\":", .{@tagName(item.kind)}) catch return;
        std.json.Stringify.encodeJsonString(item.title[0..types.utf8FloorLen(item.title, 512)], .{}, w) catch return;
        if (item.work_id) |wid| {
            if (wid > 0) w.print(",\"work_id\":{d}", .{wid}) catch return;
        }
        w.writeAll(",\"revision\":") catch return;
        std.json.Stringify.encodeJsonString(revision, .{}, w) catch return;
        if (found_only) {
            w.writeAll(",\"milestone\":\"found\"") catch return;
        }
        w.writeAll(",\"mode\":\"dismiss\"}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn acknowledgeArrivalOnOpen(self: *AppState, item: *const types.MediaItem) void {
        const arrival = self.household.arrivalFor(item.id) orelse return;
        self.acknowledged_arrival = arrival.*;
        if (arrival.revision.len > 0) {
            self.emitSilentRadarDismiss(item, arrival.revision.get(), !arrival.newly_ready);
        }
        self.household.markDismissed(item.id);
        self.saved_needs_refresh_on_detail_close = true;
    }

    pub fn activeRadarStatus(self: *const AppState, item: *const types.MediaItem) ?*const personal.RadarItem {
        if (self.screen_mode == .detail or self.screen_mode == .series_detail) {
            if (self.acknowledged_arrival) |*ack| {
                if (mediaIdsMatch(ack.id.get(), item.id)) return ack;
            }
        }
        return self.household.radarFor(item.id);
    }

    fn resolveOpenedArrival(self: *AppState, copy: *types.MediaItem, return_mode: types.ScreenMode) void {
        const arrival = self.household.arrivalFor(copy.id) orelse return;
        if (copy.isEpisodic()) {
            if (!arrival.newly_ready) {
                const matches = arrival.season == null or (copy.up_next != null and matchesArrivalUpNext(arrival, copy.up_next.?));
                if (return_mode == .browse and matches) self.acknowledgeArrivalOnOpen(copy);
                return;
            }
            if (!copy.newly_ready_episode) {
                if (copy.up_next) |next| {
                    if (arrival.season != null and matchesArrivalUpNext(arrival, next)) {
                        copy.newly_ready_episode = true;
                    }
                }
            }
            if (return_mode == .browse and copy.newly_ready_episode) {
                self.acknowledgeArrivalOnOpen(copy);
            }
        } else if (return_mode == .browse) {
            self.acknowledgeArrivalOnOpen(copy);
        }
    }

    fn openDetailEx(
        self: *AppState,
        item: *const types.MediaItem,
        return_mode: types.ScreenMode,
        trailer_muted: bool,
    ) void {
        // A folder has no details of its own: whatever opens them opens the folder.
        if (clips.isCollection(item.id)) return self.openCollection(item);
        self.stopTrailerIfActive();
        var copy = item.clone(self.allocator) catch return;
        self.resolveOpenedArrival(&copy, return_mode);
        if (self.detail_item) |*old| old.deinit(self.allocator);
        self.detail_item = copy;
        self.resetDetailHistory();
        self.detail_return_mode = return_mode;
        if (return_mode == .browse and self.screen_mode == .browse and self.isValidScreenZone(self.focus_zone)) {
            self.detail_return_zone = self.focus_zone;
        }
        self.screen_mode = .detail;
        self.focus_zone = .detail_actions;
        self.detail_action_idx = 0;
        self.trailer_muted = trailer_muted;
        // A fresh Detail starts a fresh trail.
        self.clearTrail();
        self.resetWallData();
        self.beginDetailConnections();
        if (self.detail_item.?.hasTrailer()) self.emitPlayTrailer(&self.detail_item.?, trailer_muted, true);
        self.emitDetailPreparePlay(&self.detail_item.?);
        self.syncFocusTargets(false);
    }

    fn emitDetailPreparePlay(self: *AppState, item: *const types.MediaItem) void {
        if (item.id.len == 0) return;
        if (!item.isEpisodic()) {
            self.emitPreparePlay(item.id, null, null, .{});
        } else if (item.up_next) |next| {
            self.emitPreparePlay(item.id, next.season, next.episode, next.host());
        } else if (item.hasResume()) {
            if (item.progress) |prog| {
                if (prog.season != null and prog.episode != null) {
                    self.emitPreparePlay(item.id, prog.season, prog.episode, .{});
                }
            }
        }
    }

    pub fn closeDetail(self: *AppState) void {
        self.stopTrailerIfActive();
        if (!self.playback.active) self.emitCancelPreparePlay();
        if (self.detail_item) |*d| d.deinit(self.allocator);
        self.detail_item = null;
        self.resetDetailHistory();
        self.detail_conn_count = 0;
        self.dropDetailExtras();
        self.clearTrail();
        if (self.detail_return_mode == .series_detail and self.series.item != null) {
            self.screen_mode = .series_detail;
            self.focus_zone = .series_episodes;
            self.requestExtras(); // one of them may have played on Detail
            self.syncSeriesTargets(false);
            return;
        }
        self.screen_mode = .browse;
        self.acknowledged_arrival = null;
        self.focus_zone = self.detail_return_zone;
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.reloadStaleBrowseFeed();
        if (self.history_needs_refresh_on_detail_close and self.isHistoryTab()) {
            self.history_needs_refresh_on_detail_close = false;
            self.requestFeed(1, false);
        }
        if (self.saved_needs_refresh_on_detail_close and self.section == .saved) {
            self.saved_needs_refresh_on_detail_close = false;
            self.requestFeed(1, false);
        }
        self.syncFocusTargets(false);
    }

    // ---------------------------------------------------------------- Connection Strip & Wall (Wave 3A)
    /// Clears the strip and asks the shell for this Detail's connections.
    fn beginDetailConnections(self: *AppState) void {
        self.detail_conn_count = 0;
        self.detail_conn_idx = 0;
        self.detail_conn_return_action = 0;
        self.detail_conns_want = true;
        self.dropDetailExtras();
    }

    /// Next-frame half of `beginDetailConnections`: the trailer cue always leaves first.
    fn flushDetailConnectionsRequest(self: *AppState) void {
        if (!self.detail_conns_want) return;
        self.detail_conns_want = false;
        if (self.screen_mode != .detail) return;
        if (self.detail_item) |*d| self.emitLoadConnections(d.id);
        self.requestExtras();
    }

    fn emitLoadConnections(self: *AppState, media_id: []const u8) void {
        var buf: [256]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"load_connections\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn emitOpenConnection(self: *AppState, c: *const types.ConnectionRef) void {
        var buf: [384]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"open_connection\",\"kind\":") catch return;
        std.json.Stringify.encodeJsonString(c.kind(), .{}, w) catch return;
        w.writeAll(",\"id\":") catch return;
        std.json.Stringify.encodeJsonString(c.id(), .{}, w) catch return;
        w.writeAll(",\"role\":") catch return;
        std.json.Stringify.encodeJsonString(c.role.wire(), .{}, w) catch return;
        w.writeAll(",\"name\":") catch return;
        std.json.Stringify.encodeJsonString(c.name(), .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    /// `{media_id, connections}` from the shell. Only the open Detail takes it, and a late answer
    /// never moves focus.
    pub fn setConnectionsJson(self: *AppState, json_bytes: []const u8) !void {
        const payload = try json_parse.parseConnectionsPayload(self.allocator, json_bytes);
        const item = if (self.detail_item) |*d| d else return;
        if (!mediaIdsMatch(item.id, payload.mediaId())) return;
        var n: usize = 0;
        for (payload.slice()) |c| {
            if (c.titles < MIN_CONNECTION_TITLES) continue;
            if (n == self.detail_conns.len) break;
            self.detail_conns[n] = c;
            n += 1;
        }
        self.detail_conn_count = n;
        if (n == 0) {
            if (self.focus_zone == .detail_connections) self.returnToDetailActions();
            self.detail_conn_idx = 0;
        } else if (self.detail_conn_idx >= n) {
            self.detail_conn_idx = n - 1;
        }
    }

    pub fn detailConnections(self: *const AppState) []const types.ConnectionRef {
        return self.detail_conns[0..self.detail_conn_count];
    }

    fn enterDetailConnections(self: *AppState, action_idx: usize) void {
        if (self.detail_conn_count == 0) return self.enterDetailExtras(action_idx);
        self.detail_conn_return_action = action_idx;
        self.detail_conn_idx = 0;
        self.focus_zone = .detail_connections;
    }

    fn returnToDetailActions(self: *AppState) void {
        self.focus_zone = .detail_actions;
        self.detail_action_idx = self.detail_conn_return_action;
    }

    fn handleDetailConnectionsDpad(self: *AppState, action: types.DpadAction) void {
        const n = self.detail_conn_count;
        if (n == 0) {
            self.returnToDetailActions();
            if (action == .back and !self.trailBack()) self.closeDetail();
            return;
        }
        const idx = @min(self.detail_conn_idx, n - 1);
        switch (action) {
            .left => if (idx > 0) {
                self.detail_conn_idx = idx - 1;
            } else {
                self.returnToDetailActions();
            },
            .right => if (idx + 1 < n) {
                self.detail_conn_idx = idx + 1;
            },
            .up => self.returnToDetailActions(),
            .down => self.enterDetailExtras(self.detail_conn_return_action),
            .select => self.openDetailConnection(idx),
            .play_pause => self.runDetailAction(.play),
            .trailer => self.runDetailAction(.trailer_audio),
            .back => if (!self.trailBack()) self.closeDetail(),
            else => {},
        }
    }

    /// Detail → Wall: the Detail item moves into the trail, the trailer's video hole comes down
    /// BEFORE the first wall frame, and any pending Remove/Undo is final.
    fn openDetailConnection(self: *AppState, idx: usize) void {
        if (idx >= self.detail_conn_count) return;
        const item = self.detail_item orelse return;
        self.stopTrailerIfActive();
        self.pushTrail(.{ .detail = .{
            .item = item,
            .action_idx = self.detail_action_idx,
            .conns = self.detail_conns,
            .conn_count = self.detail_conn_count,
            .conn_idx = idx,
            .conn_return_action = self.detail_conn_return_action,
            .trailer_muted = self.trailer_muted,
        } });
        self.detail_item = null;
        self.resetDetailHistory();
        self.dropDetailExtras();
        const conn = self.detail_conns[idx];
        self.enterWall(conn, item.id, item.title, self.detail_conns[0..self.detail_conn_count]);
    }

    fn pushTrail(self: *AppState, frame: TrailFrame) void {
        if (self.trail_len == TRAIL_MAX) {
            // Deepest history goes first; Home and Back still work on what is left.
            freeTrailFrame(self.allocator, &self.trail[0]);
            std.mem.copyForwards(TrailFrame, self.trail[0 .. TRAIL_MAX - 1], self.trail[1..TRAIL_MAX]);
            self.trail_len -= 1;
        }
        self.trail[self.trail_len] = frame;
        self.trail_len += 1;
    }

    fn freeTrailFrame(allocator: std.mem.Allocator, frame: *TrailFrame) void {
        switch (frame.*) {
            .detail => |*f| f.item.deinit(allocator),
            .wall => {},
        }
    }

    fn clearTrail(self: *AppState) void {
        for (self.trail[0..self.trail_len]) |*f| freeTrailFrame(self.allocator, f);
        self.trail_len = 0;
    }

    /// `Back  Dune: Part Two` / `Back  Denis Villeneuve`: where Back goes on the trail.
    pub fn trailBackLabel(self: *const AppState) ?[]const u8 {
        if (self.trail_len == 0) return null;
        return switch (self.trail[self.trail_len - 1]) {
            .detail => |*f| f.item.title,
            .wall => |*f| f.conn.name(),
        };
    }

    fn resetWallData(self: *AppState) void {
        if (self.wall.data) |*d| d.deinit(self.allocator);
        if (self.wall.pending) |*p| p.deinit(self.allocator);
        self.wall.data = null;
        self.wall.pending = null;
        self.wall.swapping = false;
        self.wall.want = .{};
        self.wall.strip_count = 0;
        self.wall.strip_active = 0;
        self.wall.strip_focus = 0;
        self.wall.origin_title = .{};
        self.wall.content.snap(false);
    }

    /// Opens the wall for `conn`. `strip` is the originating film's Detail strip, copied whole
    /// and in order (the active connection stays in its own slot); empty from Search's hops,
    /// where the strip is just `conn`.
    fn enterWall(self: *AppState, conn: types.ConnectionRef, origin_id: []const u8, origin_title: []const u8, strip: []const types.ConnectionRef) void {
        if (self.screen_mode == .browse) self.wall_return_zone = self.focus_zone;
        self.stopTrailerIfActive();
        self.resetWallData();
        self.wall.want = conn;
        self.wall.origin.set(origin_id);
        self.wall.origin_title.set(origin_title);
        var active: ?usize = null;
        for (strip) |*c| {
            if (self.wall.strip_count == self.wall.strip.len) break;
            if (active == null and c.sameAs(&conn)) active = self.wall.strip_count;
            self.wall.strip[self.wall.strip_count] = c.*;
            self.wall.strip_count += 1;
        }
        if (active == null) {
            // Not on the strip (Search hop): the wall's own chip, appended (or in the last slot).
            const slot = @min(self.wall.strip_count, self.wall.strip.len - 1);
            self.wall.strip[slot] = conn;
            self.wall.strip_count = slot + 1;
            active = slot;
        }
        self.wall.strip_active = active.?;
        self.wall.strip_focus = active.?;
        self.wall.focus_idx = 0;
        self.wall.user_moved = false;
        self.wall.restore_focus.clear();
        self.wall.scroll_y.snap(0.0);
        self.screen_mode = .connection_wall;
        self.focus_zone = .wall_grid;
        self.emitOpenConnection(&conn);
        self.syncFocusTargets(true);
    }

    /// One Connection Wall answer from the shell (`?local=1` first, then the enriched one).
    pub fn setConnectionWallJson(self: *AppState, json_bytes: []const u8) !void {
        var data = try json_parse.parseConnectionWall(self.allocator, json_bytes);
        if (self.wall.want.id_len == 0 or !data.conn.sameAs(&self.wall.want)) {
            data.deinit(self.allocator);
            return;
        }
        if (self.wall.swapping) {
            if (self.wall.pending) |*p| p.deinit(self.allocator);
            self.wall.pending = data;
            return;
        }
        self.installWallData(data);
    }

    fn installWallData(self: *AppState, data: types.ConnectionWallData) void {
        // A richer answer keeps the viewer on the same film (never yanks focus).
        var keep = IdBuf{};
        if (self.wall.restore_focus.len > 0) {
            keep = self.wall.restore_focus;
        } else if (self.wall.user_moved) {
            if (self.wallFocusedItem()) |it| keep.set(it.id);
        }
        if (self.wall.data) |*old| old.deinit(self.allocator);
        self.wall.data = data;
        const items = self.wall.items();
        var found = false;
        if (keep.len > 0) {
            for (items, 0..) |*it, i| {
                if (mediaIdsMatch(it.id, keep.get())) {
                    self.wall.focus_idx = i;
                    found = true;
                    break;
                }
            }
            if (found) self.wall.restore_focus.clear();
        } else if (!self.wall.user_moved) {
            // First answer: land on the film you came from, if it is on this wall.
            self.wall.focus_idx = 0;
            for (items, 0..) |*it, i| {
                if (self.wall.isOrigin(it)) {
                    self.wall.focus_idx = i;
                    break;
                }
            }
        }
        if (items.len == 0) {
            self.wall.focus_idx = 0;
        } else if (self.wall.focus_idx >= items.len) {
            self.wall.focus_idx = items.len - 1;
        }
        self.wall.content.set(true, false);
        if (self.screen_mode == .connection_wall) self.syncFocusTargets(false);
    }

    pub fn wallItems(self: *const AppState) []const types.MediaItem {
        return self.wall.items();
    }

    pub fn wallFocusedItem(self: *const AppState) ?*const types.MediaItem {
        const items = self.wall.items();
        if (items.len == 0) return null;
        return &items[@min(self.wall.focus_idx, items.len - 1)];
    }

    /// Every chip on the wall's strip, in Detail order (the active one included).
    pub fn wallStrip(self: *const AppState) []const types.ConnectionRef {
        return self.wall.strip[0..self.wall.strip_count];
    }

    /// The strip only takes focus when there is another wall to pick.
    pub fn wallStripNavigable(self: *const AppState) bool {
        return self.wall.strip_count > 1;
    }

    /// `DUNE: PART TWO` source for the `FROM …` caption ("" when opened from Search).
    pub fn wallOriginTitle(self: *const AppState) []const u8 {
        return self.wall.origin_title.get();
    }

    /// The node on screen: the answer's own name once it lands, the request's until then.
    pub fn wallConn(self: *const AppState) *const types.ConnectionRef {
        if (self.wall.data) |*d| return &d.conn;
        return &self.wall.want;
    }

    /// Content opacity for the sibling swap crossfade.
    pub fn wallContentAlpha(self: *const AppState) f32 {
        return self.wall.content.eased();
    }

    fn stepWall(self: *AppState, dt: f32) void {
        self.wall.content.stepFade(dt, self.reduced_motion);
        self.wall.scroll_y.step(dt, self.reduced_motion);
        if (self.wall.swapping and self.wall.content.progress <= 0.0) {
            // The old wall is fully out: show the new one (or wait for it on the bare canvas).
            self.wall.swapping = false;
            if (self.wall.data) |*d| d.deinit(self.allocator);
            self.wall.data = null;
            if (self.wall.pending) |p| {
                self.wall.pending = null;
                self.installWallData(p);
            }
        }
    }

    fn syncWallTargets(self: *AppState, snap: bool) void {
        const items = self.wall.items();
        const in_grid = self.focus_zone == .wall_grid;
        const focus_slot = cardSlot(self.wall.focus_idx);
        const s = snap or self.reduced_motion;
        for (0..MAX_CARD_ANIM) |i| {
            const is_focused = in_grid and items.len > 0 and i == focus_slot;
            self.card_anims[i].scale.setTarget(if (is_focused) FOCUS_SCALE_TARGET else 1.0, s);
            self.card_anims[i].luminance.setTarget(if (is_focused) 1.0 else if (in_grid) UNFOCUSED_DIM else OUT_OF_GRID_DIM, s);
            self.card_anims[i].halo.setTarget(if (is_focused) 1.0 else 0.0, s);
        }
        const cols = self.wallColumns();
        const row = if (items.len == 0) 0 else @min(self.wall.focus_idx, items.len - 1) / cols;
        self.wall.scroll_y.setTarget(@as(f32, @floatFromInt(row)) * self.poster_size.rowPitch(), s);
        self.syncBackdrop(snap);
    }

    fn handleWallDpad(self: *AppState, action: types.DpadAction) void {
        const items = self.wall.items();
        const n = items.len;
        if (self.focus_zone == .wall_siblings) {
            const sc = self.wall.strip_count;
            if (sc <= 1) {
                self.focus_zone = .wall_grid;
                return;
            }
            const si = @min(self.wall.strip_focus, sc - 1);
            switch (action) {
                .left => if (si > 0) {
                    self.wall.strip_focus = si - 1;
                },
                .right => if (si + 1 < sc) {
                    self.wall.strip_focus = si + 1;
                },
                .down => if (n > 0) {
                    self.focus_zone = .wall_grid;
                    self.syncFocusTargets(false);
                },
                .select => if (si == self.wall.strip_active) {
                    // The wall already on screen: OK steps into its titles.
                    if (n > 0) {
                        self.focus_zone = .wall_grid;
                        self.syncFocusTargets(false);
                    }
                } else self.swapWall(si),
                .back => self.wallBack(),
                else => {},
            }
            return;
        }
        const cols = self.wallColumns();
        const idx = if (n == 0) 0 else @min(self.wall.focus_idx, n - 1);
        const before = idx;
        switch (action) {
            .left => if (idx % cols > 0) {
                self.wall.focus_idx = idx - 1;
            },
            .right => if (idx % cols + 1 < cols and idx + 1 < n) {
                self.wall.focus_idx = idx + 1;
            },
            .up => if (idx >= cols) {
                self.wall.focus_idx = idx - cols;
            } else if (self.wallStripNavigable()) {
                // Up lands on the chip whose wall is on screen.
                self.wall.strip_focus = self.wall.strip_active;
                self.focus_zone = .wall_siblings;
                self.syncFocusTargets(false);
            },
            .down => if (n > 0) {
                if (idx + cols < n) {
                    self.wall.focus_idx = idx + cols;
                } else if (idx / cols < (n - 1) / cols) {
                    self.wall.focus_idx = n - 1;
                }
            },
            .select => self.openWallItem(),
            .back => self.wallBack(),
            else => {},
        }
        if (self.wall.focus_idx != before) {
            self.wall.user_moved = true;
            self.wall.restore_focus.clear();
            self.syncFocusTargets(false);
        }
    }

    /// Strip chip selected: swap the wall in place (no trail push), crossfading through the
    /// canvas. The chips hold still; only the active mark moves to chip `si`.
    fn swapWall(self: *AppState, si: usize) void {
        if (si >= self.wall.strip_count or si == self.wall.strip_active) return;
        const next = self.wall.strip[si];
        self.wall.strip_active = si;
        self.wall.strip_focus = si;
        self.wall.want = next;
        if (self.wall.pending) |*p| p.deinit(self.allocator);
        self.wall.pending = null;
        self.wall.swapping = true;
        self.wall.content.set(false, false);
        self.wall.focus_idx = 0;
        self.wall.user_moved = false;
        self.wall.restore_focus.clear();
        self.emitOpenConnection(&next);
    }

    /// Wall → Detail of the focused film; Back returns to this exact poster.
    fn openWallItem(self: *AppState) void {
        const focused = self.wallFocusedItem() orelse return;
        const copy = focused.clone(self.allocator) catch return;
        var frame = WallFrame{
            .conn = self.wallConn().*,
            .strip = self.wall.strip,
            .strip_count = self.wall.strip_count,
            .strip_active = self.wall.strip_active,
            .strip_focus = self.wall.strip_focus,
            .origin = self.wall.origin,
            .origin_title = self.wall.origin_title,
            .focus = .{},
            .focus_idx = self.wall.focus_idx,
            .zone = self.focus_zone,
        };
        frame.focus.set(focused.id);
        self.pushTrail(.{ .wall = frame });
        if (self.detail_item) |*old| old.deinit(self.allocator);
        self.detail_item = copy;
        self.resetDetailHistory();
        // detail_return_mode / detail_return_zone still point where the trail began.
        self.screen_mode = .detail;
        self.focus_zone = .detail_actions;
        self.detail_action_idx = 0;
        const muted = !self.trailer_sound_enabled;
        self.trailer_muted = muted;
        self.beginDetailConnections();
        if (self.detail_item.?.hasTrailer()) self.emitPlayTrailer(&self.detail_item.?, muted, true);
        self.syncFocusTargets(false);
    }

    fn wallBack(self: *AppState) void {
        if (self.trailBack()) return;
        // Opened from Search's Entity Hops: step back out to Browse.
        self.resetWallData();
        self.screen_mode = .browse;
        self.restoreScreenFocus(self.wall_return_zone);
        self.syncFocusTargets(false);
    }

    /// Pops one trail frame, restoring that screen's exact focus. False when the trail is empty.
    fn trailBack(self: *AppState) bool {
        if (self.trail_len == 0) return false;
        self.trail_len -= 1;
        switch (self.trail[self.trail_len]) {
            .detail => |f| self.restoreDetailFrame(f),
            .wall => |f| self.restoreWallFrame(f),
        }
        return true;
    }

    fn restoreDetailFrame(self: *AppState, f: DetailFrame) void {
        self.stopTrailerIfActive();
        self.resetWallData();
        if (self.detail_item) |*old| old.deinit(self.allocator);
        self.detail_item = f.item;
        self.resetDetailHistory();
        self.detail_action_idx = f.action_idx;
        self.detail_conns = f.conns;
        self.detail_conn_count = f.conn_count;
        self.detail_conn_idx = @min(f.conn_idx, f.conn_count -| 1);
        self.detail_conn_return_action = f.conn_return_action;
        self.trailer_muted = f.trailer_muted;
        self.screen_mode = .detail;
        self.focus_zone = if (f.conn_count > 0) .detail_connections else .detail_actions;
        self.dropDetailExtras();
        self.requestExtras();
        if (self.detail_item.?.hasTrailer()) self.emitPlayTrailer(&self.detail_item.?, self.trailer_muted, true);
        self.syncFocusTargets(false);
    }

    fn restoreWallFrame(self: *AppState, f: WallFrame) void {
        self.stopTrailerIfActive();
        if (self.detail_item) |*d| d.deinit(self.allocator);
        self.detail_item = null;
        self.resetDetailHistory();
        self.detail_conn_count = 0;
        self.dropDetailExtras();
        const warm = if (self.wall.data) |*d| d.conn.sameAs(&f.conn) and !self.wall.swapping else false;
        if (!warm) {
            self.resetWallData();
            self.emitOpenConnection(&f.conn);
        }
        self.wall.want = f.conn;
        self.wall.strip = f.strip;
        self.wall.strip_count = f.strip_count;
        self.wall.strip_active = f.strip_active;
        self.wall.strip_focus = f.strip_focus;
        self.wall.origin = f.origin;
        self.wall.origin_title = f.origin_title;
        self.wall.focus_idx = f.focus_idx;
        self.wall.user_moved = true;
        self.wall.restore_focus = f.focus;
        if (warm) {
            const items = self.wall.items();
            for (items, 0..) |*it, i| {
                if (mediaIdsMatch(it.id, f.focus.get())) {
                    self.wall.focus_idx = i;
                    break;
                }
            }
            self.wall.restore_focus.clear();
            self.wall.content.snap(true);
        }
        self.screen_mode = .connection_wall;
        self.focus_zone = if (f.zone == .wall_siblings and f.strip_count > 1) .wall_siblings else .wall_grid;
        self.syncFocusTargets(true);
    }

    // ---------------------------------------------------------------- Search Entity Hops
    pub fn searchHops(self: *const AppState) []const types.ConnectionRef {
        if (self.home) |*h| return h.search_hops[0..h.search_hop_count];
        return &.{};
    }

    fn handleSearchHopsDpad(self: *AppState, action: types.DpadAction) void {
        const hops = self.searchHops();
        if (hops.len == 0) {
            self.focus_zone = .search_filters;
            return;
        }
        const idx = @min(self.search_hop_idx, hops.len - 1);
        switch (action) {
            .up => if (idx > 0) {
                self.search_hop_idx = idx - 1;
            } else {
                self.focus_zone = .search_filters;
            },
            .down => if (idx + 1 < hops.len) {
                self.search_hop_idx = idx + 1;
            },
            .left => self.openDrawer(),
            .right => self.enterSearchResults(),
            .select => {
                self.search_hop_idx = idx;
                self.enterWall(hops[idx], "", "", &.{});
            },
            .back => self.focus_zone = .search_keyboard,
            else => {},
        }
    }

    // ---------------------------------------------------------------- Tonight's Screening Plan
    /// The lens the Lists strip has selected (Browse only).
    pub fn tonightLens(self: *const AppState) TonightLens {
        if (!self.section.isBrowsable() or !self.tabHasCategoryStrip(self.tab)) return .none;
        const cat = self.selectedCategory(self.tab) orelse return .none;
        return tonightLensFor(cat.id);
    }

    /// Strip label: the Ends Before lens follows `Lights out`.
    pub fn categoryLabel(self: *const AppState, cat: CategoryRef) []const u8 {
        if (std.mem.eql(u8, cat.id, ENDS_BEFORE_FEED)) return self.lightsOutLensLabel();
        return cat.label;
    }

    /// `Ends Before 10:30 PM` (follows Lights out).
    pub fn lightsOutLensLabel(self: *const AppState) []const u8 {
        return self.lights_out_lens_buf[0..self.lights_out_lens_len];
    }

    /// `Nothing ends before 10:30 tonight` (the Ends Before empty state).
    pub fn lightsOutEmptyLabel(self: *const AppState) []const u8 {
        return self.lights_out_empty_buf[0..self.lights_out_empty_len];
    }

    fn refreshLightsOutLabels(self: *AppState) void {
        var lens_tmp: [40]u8 = undefined;
        const lens = self.lights_out.formatLens(&lens_tmp);
        const ln = @min(lens.len, self.lights_out_lens_buf.len);
        @memcpy(self.lights_out_lens_buf[0..ln], lens[0..ln]);
        self.lights_out_lens_len = ln;
        var empty_tmp: [48]u8 = undefined;
        const empty = self.lights_out.formatEmpty(&empty_tmp);
        const en = @min(empty.len, self.lights_out_empty_buf.len);
        @memcpy(self.lights_out_empty_buf[0..en], empty[0..en]);
        self.lights_out_empty_len = en;
    }

    fn nowMinutes(self: *const AppState) u16 {
        return @as(u16, self.clock.hour) * 60 + self.clock.minute;
    }

    /// Minutes a film may run tonight (frozen while the grid has focus).
    pub fn endsBeforeBudget(self: *const AppState) ?u16 {
        if (self.tonight_budget_init) return self.tonight_budget;
        return self.lights_out.budget(self.nowMinutes());
    }

    fn refreshTonightBudget(self: *AppState, force: bool) void {
        // Frozen while the viewer is in the grid or anything above it, so the wall under them
        // never reshuffles as the clock ticks.
        if (!force and !(self.screen_mode == .browse and self.focus_zone != .content_grid)) return;
        const next = self.lights_out.budget(self.nowMinutes());
        if (self.tonight_budget_init and next == self.tonight_budget) return;
        const had = self.tonight_budget_init;
        self.tonight_budget = next;
        self.tonight_budget_init = true;
        if (had and self.screen_mode == .browse and self.tonightLens() == .ends_before) self.onCategoryChanged();
    }

    /// Sets Lights out (a 15-minute rung or Off). `emit` persists it through the shell (which
    /// also tells the Brain): `{"cmd":"set_lights_out","mins":1200}` / `"mins":null` for Off.
    pub fn setLightsOut(self: *AppState, v: types.LightsOut, emit: bool) void {
        const changed = !v.eql(self.lights_out);
        const was_off = self.lights_out.isOff();
        var old_key_buf: [FEED_KEY_BYTES]u8 = undefined;
        const old_key = self.desiredFeedKey(&old_key_buf);
        var old_key_copy: [FEED_KEY_BYTES]u8 = undefined;
        @memcpy(old_key_copy[0..old_key.len], old_key);
        const old_key_len = old_key.len;

        self.lights_out = v;
        self.refreshLightsOutLabels();
        if (emit and changed) {
            var buf: [64]u8 = undefined;
            const msg = if (v.mins) |m|
                std.fmt.bufPrint(&buf, "{{\"cmd\":\"set_lights_out\",\"mins\":{d}}}", .{m}) catch return
            else
                "{\"cmd\":\"set_lights_out\",\"mins\":null}";
            self.pushCommand(msg);
        }
        if (!changed) return;
        if (was_off == v.isOff()) {
            self.refreshTonightBudget(true);
            return;
        }
        self.remapEndsBeforeStrip(.lists, &self.list_idx, v.isOff());
        self.remapEndsBeforeStrip(.genres, &self.genre_idx, v.isOff());
        self.remapEndsBeforeStrip(.trending, &self.trending_strip_idx, v.isOff());
        self.remapEndsBeforeStrip(.popular, &self.popular_strip_idx, v.isOff());
        self.refreshTonightBudget(true);
        if (self.screen_mode == .browse and self.section.isBrowsable() and self.tabHasCategoryStrip(self.tab)) {
            var new_key_buf: [FEED_KEY_BYTES]u8 = undefined;
            const new_key = self.desiredFeedKey(&new_key_buf);
            if (!std.mem.eql(u8, new_key, old_key_copy[0..old_key_len])) self.onCategoryChanged();
        }
    }

    /// Ends Before left (Off) or rejoined the strip: keep the same lens selected, and when Ends
    /// Before itself was selected land on Under 95 (its neighbour) instead.
    fn remapEndsBeforeStrip(self: *AppState, tab: types.FilterTab, idx: *usize, now_hidden: bool) void {
        var it = self.categoriesUnfiltered(tab);
        var pos: ?usize = null;
        var under95: ?usize = null;
        var n: usize = 0;
        while (it.next()) |c| : (n += 1) {
            if (std.mem.eql(u8, c.id, ENDS_BEFORE_FEED)) pos = n;
            if (std.mem.eql(u8, c.id, UNDER_95_FEED)) under95 = n;
        }
        const p = pos orelse return;
        if (now_hidden) {
            if (idx.* == p) {
                // Under 95, counted in the filtered strip.
                idx.* = if (under95) |u| (if (u > p) u - 1 else u) else p;
            } else if (idx.* > p) {
                idx.* -= 1;
            }
            const visible = n -| 1;
            if (visible == 0) idx.* = 0 else if (idx.* >= visible) idx.* = visible - 1;
        } else if (idx.* >= p) {
            idx.* += 1;
        }
    }

    fn handleDetailDpad(self: *AppState, action: types.DpadAction) void {
        var abuf: types.DetailActions = undefined;
        const actions = self.detailActions(&abuf);
        if (actions.len == 0) {
            if (action == .back) self.closeDetail();
            return;
        }
        const idx = @min(self.detail_action_idx, actions.len - 1);
        const has_remove = actions[actions.len - 1] == .remove_history;
        const grid_count = if (has_remove) actions.len - 1 else actions.len;
        const on_remove = has_remove and idx == grid_count;
        switch (action) {
            .left => {
                if (!on_remove and idx % 2 == 1) self.detail_action_idx = idx - 1;
            },
            .right => {
                if (!on_remove and idx % 2 == 0 and idx + 1 < grid_count) {
                    self.detail_action_idx = idx + 1;
                } else {
                    // Right from the right action column, a lone button on an odd last row, or
                    // the Remove row steps onto the Connection Strip.
                    self.enterDetailConnections(idx);
                }
            },
            .up => {
                if (on_remove) {
                    if (grid_count > 0) {
                        self.detail_action_idx = ((grid_count - 1) / 2) * 2;
                    }
                } else if (idx >= 2) {
                    self.detail_action_idx = idx - 2;
                }
            },
            .down => {
                var moved = false;
                if (!on_remove and grid_count > 0) {
                    const last_grid_row = (grid_count - 1) / 2;
                    moved = true;
                    if (idx + 2 < grid_count) {
                        self.detail_action_idx = idx + 2;
                    } else if (idx / 2 < last_grid_row) {
                        // Last playback row has a single button: drop straight down into it.
                        self.detail_action_idx = grid_count - 1;
                    } else if (has_remove) {
                        // Drop from the last playback row onto the full-width bottom Remove/Undo row.
                        self.detail_action_idx = grid_count;
                    } else {
                        moved = false;
                    }
                }
                // Down from the bottom action row steps onto the Connection Strip.
                if (!moved) self.enterDetailConnections(idx);
            },
            .select => self.runDetailAction(actions[idx]),
            .play_pause => self.runDetailAction(.play),
            .trailer => self.runDetailAction(.trailer_audio),
            .back => if (!self.trailBack()) self.closeDetail(),
            else => {},
        }
    }

    fn runDetailAction(self: *AppState, act: types.DetailAction) void {
        const item: *const types.MediaItem = if (self.detail_item) |*d| d else return;
        switch (act) {
            .play => {
                self.stopTrailerIfActive();
                // Detail Sheet already exposes "Resume" alongside "From Beginning", so clicking "Resume" is an explicit choice.
                self.emitPlayMedia(item, false, item.hasResume());
            },
            .play_from_beginning => {
                self.stopTrailerIfActive();
                self.emitPlayMedia(item, true, false);
            },
            .choose_source => {
                self.stopTrailerIfActive();
                self.openSourcePickerFor(item);
            },
            .episodes => {
                self.stopTrailerIfActive();
                self.openSeries(item, .detail);
            },
            .trailer_audio => {
                if (!item.hasTrailer()) return;
                self.trailer_muted = !self.trailer_muted;
                if (self.trailer_active) {
                    var buf: [64]u8 = undefined;
                    const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"set_trailer_muted\",\"muted\":{s}}}", .{if (self.trailer_muted) "true" else "false"}) catch return;
                    self.pushCommand(cmd);
                } else {
                    self.emitPlayTrailer(item, self.trailer_muted, true);
                }
            },
            .mark_watched => self.toggleDetailWatched(),
            .toggle_saved => self.toggleDetailSaved(),
            .radar => self.openRadar(item),
            .remove_history => {
                switch (self.detail_history_state) {
                    .idle => {
                        var abuf: types.DetailActions = undefined;
                        const cur_actions = self.detailActions(&abuf);
                        const has_rem = cur_actions.len > 0 and cur_actions[cur_actions.len - 1] == .remove_history;
                        const grid_cnt = if (has_rem) cur_actions.len - 1 else cur_actions.len;
                        const grid_rows = (grid_cnt + 1) / 2;
                        self.detail_dense_latched = has_rem and grid_rows >= 3;
                        self.detail_history_state = .removing;
                        self.detail_history_error = null;
                        self.detail_history_pending_secs = 0.0;
                        self.emitRemoveHistory(item.id);
                    },
                    .removed => {
                        if (self.detail_history_removal_id_len == 0) return;
                        self.detail_history_state = .restoring;
                        self.detail_history_error = null;
                        self.detail_history_pending_secs = 0.0;
                        var rid_buf: [64]u8 = undefined;
                        const rid_len = self.detail_history_removal_id_len;
                        @memcpy(rid_buf[0..rid_len], self.detail_history_removal_id_buf[0..rid_len]);
                        self.emitRestoreHistory(rid_buf[0..rid_len], item.id);
                    },
                    .removing, .restoring => {},
                }
            },
        }
    }

    // ---------------------------------------------------------------- Mark Watched / Unwatched
    /// Progress a fresh mark leaves behind: watched at 100%, keeping what is known of the runtime.
    fn markedProgress(prev: ?types.WatchProgress, runtime_mins: ?u16, season: ?u16, episode: ?u16) types.WatchProgress {
        var p = types.WatchProgress{ .season = season, .episode = episode, .percent = 100.0, .watched = true };
        if (prev) |pp| {
            p.duration_secs = pp.duration_secs;
            p.last_played_epoch = pp.last_played_epoch;
        }
        if (p.duration_secs == null) {
            if (runtime_mins) |m| p.duration_secs = @as(f64, @floatFromInt(m)) * 60.0;
        }
        p.position_secs = p.duration_secs orelse 0.0;
        return p;
    }

    /// `{"cmd":"mark_watched",...}` for the shell, which posts it to the Brain's `/api/v1/watched`.
    fn emitMarkWatched(
        self: *AppState,
        media_id: []const u8,
        kind: types.MediaKind,
        title: []const u8,
        scope: types.MarkWatchedScope,
        watched: bool,
        season: ?u16,
        episode: ?u16,
        work_id: ?i64,
    ) void {
        var buf: [1024]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"mark_watched\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        w.print(",\"kind\":\"{s}\",\"title\":", .{@tagName(kind)}) catch return;
        std.json.Stringify.encodeJsonString(title, .{}, w) catch return;
        w.print(",\"scope\":\"{s}\",\"watched\":{s}", .{ scope.wire(), if (watched) "true" else "false" }) catch return;
        if (season) |sn| w.print(",\"season\":{d}", .{sn}) catch return;
        if (episode) |e| w.print(",\"episode\":{d}", .{e}) catch return;
        if (work_id) |wid| {
            if (wid > 0) w.print(",\"work_id\":{d}", .{wid}) catch return;
        }
        if (scope == .episode and season == 0 and self.series.work_native) {
            w.print(",\"display_season\":{d}", .{self.series.active_season}) catch return;
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn focusDetailAction(self: *AppState, want: types.DetailAction) void {
        var abuf: types.DetailActions = undefined;
        const actions = self.detailActions(&abuf);
        for (actions, 0..) |act, i| {
            if (act == want) {
                self.detail_action_idx = i;
                return;
            }
        }
        if (actions.len == 0) {
            self.detail_action_idx = 0;
        } else if (self.detail_action_idx >= actions.len) {
            self.detail_action_idx = actions.len - 1;
        }
    }

    /// Detail's `Mark watched` / `Mark unwatched`: flips the film at once (badges on every cached
    /// card follow) and asks the shell to tell the Brain; a failed post rolls it back.
    fn toggleDetailWatched(self: *AppState) void {
        const d = if (self.detail_item) |*d| d else return;
        if (d.isEpisodic()) return;
        const want = !d.isWatched();
        self.emitMarkWatched(d.id, d.kind, d.title, .title, want, null, null, d.work_id);
        self.mark_undo.clear(self.allocator);
        self.mark_undo = .{
            .active = true,
            .scope = .title,
            .watched = want,
            .progress = d.progress,
            .prev_title_watched = d.watched,
        };
        self.mark_undo.media_id.set(d.id);
        const next: ?types.WatchProgress = if (want) markedProgress(d.progress, d.runtime_mins, null, null) else null;
        d.progress = next;
        d.watched = want;
        self.mirrorTitleProgress(d.id, next, want);
        // `From Beginning` / `Remove from History` may come or go: OK stays on the same button.
        self.focusDetailAction(.mark_watched);
    }

    // ---------------------------------------------------------------- Saved ("save for later")
    /// `{"cmd":"set_saved",...}` for the shell, which posts it to `POST /api/v1/saved`.
    fn emitSetSaved(
        self: *AppState,
        media_id: []const u8,
        kind: types.MediaKind,
        title: []const u8,
        saved: bool,
        work_id: ?i64,
    ) void {
        var buf: [1024]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"set_saved\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        w.print(",\"kind\":\"{s}\",\"title\":", .{@tagName(kind)}) catch return;
        std.json.Stringify.encodeJsonString(title, .{}, w) catch return;
        w.print(",\"saved\":{s}", .{if (saved) "true" else "false"}) catch return;
        if (work_id) |wid| {
            if (wid > 0) w.print(",\"work_id\":{d}", .{wid}) catch return;
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn toggleDetailSaved(self: *AppState) void {
        const d = if (self.detail_item) |*d| d else return;
        const prev = d.saved;
        const want = !prev;
        self.emitSetSaved(d.id, d.kind, d.title, want, d.work_id);
        self.saved_undo = .{ .active = true, .wanted_saved = want, .prev_saved = prev };
        self.saved_undo.media_id.set(d.id);
        self.applyLocalSavedChange(d.id, want);
    }

    fn toggleSeriesSaved(self: *AppState) void {
        const item = if (self.series.item) |*it| it else return;
        const prev = item.saved;
        const want = !prev;
        self.emitSetSaved(item.id, item.kind, item.title, want, item.work_id);
        self.saved_undo = .{ .active = true, .wanted_saved = want, .prev_saved = prev };
        self.saved_undo.media_id.set(item.id);
        self.applyLocalSavedChange(item.id, want);
    }

    fn mirrorTitleSaved(self: *AppState, media_id: []const u8, saved: bool) void {
        if (self.detail_item) |*d| {
            if (mediaIdsMatch(d.id, media_id)) d.saved = saved;
        }
        if (self.series.item) |*s| {
            if (mediaIdsMatch(s.id, media_id)) s.saved = saved;
        }
        if (self.feed) |*f| {
            for (f.items) |*it| {
                if (mediaIdsMatch(it.id, media_id)) it.saved = saved;
            }
        }
        if (self.home) |*h| {
            for (h.rails) |*r| {
                for (r.items) |*it| {
                    if (mediaIdsMatch(it.id, media_id)) it.saved = saved;
                }
            }
            self.rebuildLibraryContinueRail();
        }
        const walls = [_]*?types.ConnectionWallData{ &self.wall.data, &self.wall.pending };
        for (walls) |slot| {
            const wd = if (slot.*) |*wd| wd else continue;
            for (wd.items) |*it| {
                if (mediaIdsMatch(it.id, media_id)) it.saved = saved;
            }
        }
    }

    fn applyLocalSavedChange(self: *AppState, media_id: []const u8, saved: bool) void {
        self.mirrorTitleSaved(media_id, saved);
        if (self.feed) |*f| {
            const is_saved_feed = std.mem.startsWith(u8, f.id, "saved_");
            const is_radar_feed = std.mem.startsWith(u8, f.id, "radar_");
            if (is_saved_feed or is_radar_feed) {
                if (!saved) {
                    const active_is_feed = self.activeRail() == @as(?*const types.HomeRail, f);
                    const old_count = self.gridCount();
                    var removed_before_focus: usize = 0;
                    if (active_is_feed) {
                        for (f.items, 0..) |*it, i| {
                            if (i < self.focused_item_idx and mediaIdsMatch(it.id, media_id)) removed_before_focus += 1;
                        }
                    }
                    const rem = spliceMatchingFromRail(self.allocator, f, media_id, &self.feed_ids);
                    if (rem != null) {
                        self.saved_spliced_dirty = true;
                        if (active_is_feed) {
                            self.focused_item_idx -|= removed_before_focus;
                            self.clampSelection();
                            self.ensureValidBrowseFocus();
                            const in_grid = self.focus_zone == .content_grid and self.section.isBrowsable();
                            const new_count = self.gridCount();
                            const focus_slot = cardSlot(self.focused_item_idx);
                            const end_idx = @min(old_count, rem.? + MAX_CARD_ANIM);
                            for (rem.?..end_idx) |k| {
                                const slot = cardSlot(k);
                                const is_focused = in_grid and new_count > 0 and slot == focus_slot;
                                self.card_anims[slot].scale.setTarget(if (is_focused) FOCUS_SCALE_TARGET else 1.0, true);
                                self.card_anims[slot].luminance.setTarget(if (is_focused) 1.0 else if (in_grid) UNFOCUSED_DIM else OUT_OF_GRID_DIM, true);
                                self.card_anims[slot].halo.setTarget(if (is_focused) 1.0 else 0.0, true);
                            }
                            self.syncFocusTargets(false);
                        }
                    }
                } else if (self.section == .saved and is_saved_feed) {
                    if (self.screen_mode == .detail or self.screen_mode == .series_detail) {
                        self.saved_needs_refresh_on_detail_close = true;
                    } else {
                        self.requestFeed(1, false);
                    }
                }
            }
        }
    }

    /// Mirrors a title's new progress and watched check onto every cached card (Home rails,
    /// the Browse feed, the Connection Wall and its watched count, and any Detail frames in
    /// the Back trail) so badges change without waiting on the network.
    fn mirrorTitleProgress(self: *AppState, media_id: []const u8, prog: ?types.WatchProgress, watched: bool) void {
        if (self.feed) |*f| {
            for (f.items) |*it| {
                if (mediaIdsMatch(it.id, media_id)) {
                    it.setProgress(prog);
                    it.watched = watched;
                }
            }
        }
        if (self.home) |*h| {
            for (h.rails) |*r| {
                for (r.items) |*it| {
                    if (mediaIdsMatch(it.id, media_id)) {
                        it.setProgress(prog);
                        it.watched = watched;
                    }
                }
            }
            self.rebuildLibraryContinueRail();
        }
        const walls = [_]*?types.ConnectionWallData{ &self.wall.data, &self.wall.pending };
        for (walls) |slot| {
            const d = if (slot.*) |*d| d else continue;
            for (d.items) |*it| {
                if (!mediaIdsMatch(it.id, media_id)) continue;
                const was = it.isWatched();
                it.progress = prog;
                it.watched = watched;
                const now = it.isWatched();
                if (now and !was) d.watched +|= 1;
                if (was and !now) d.watched -|= 1;
            }
        }
        for (self.trail[0..self.trail_len]) |*frame| {
            if (frame.* == .detail and mediaIdsMatch(frame.detail.item.id, media_id)) {
                frame.detail.item.setProgress(prog);
                frame.detail.item.watched = watched;
            }
        }
    }

    /// Mirrors an external `watched = true` broadcast onto cached cards, filling fallback progress
    /// only when a card is not already watched so a prior `watch_progress` timestamp is preserved.
    fn mirrorTitleWatchedKeepProgress(self: *AppState, media_id: []const u8, fallback_prog: ?types.WatchProgress) void {
        if (self.feed) |*f| {
            for (f.items) |*it| {
                if (!mediaIdsMatch(it.id, media_id)) continue;
                if (!it.isWatched()) it.progress = fallback_prog;
                it.watched = true;
            }
        }
        if (self.home) |*h| {
            for (h.rails) |*r| {
                for (r.items) |*it| {
                    if (!mediaIdsMatch(it.id, media_id)) continue;
                    if (!it.isWatched()) it.setProgress(fallback_prog);
                    it.watched = true;
                }
            }
            self.rebuildLibraryContinueRail();
        }
        const walls = [_]*?types.ConnectionWallData{ &self.wall.data, &self.wall.pending };
        for (walls) |slot| {
            const d = if (slot.*) |*d| d else continue;
            for (d.items) |*it| {
                if (!mediaIdsMatch(it.id, media_id)) continue;
                const was = it.isWatched();
                if (!was) it.progress = fallback_prog;
                it.watched = true;
                const now = it.isWatched();
                if (now and !was) d.watched +|= 1;
            }
        }
        for (self.trail[0..self.trail_len]) |*frame| {
            if (frame.* == .detail and mediaIdsMatch(frame.detail.item.id, media_id)) {
                if (!frame.detail.item.isWatched()) frame.detail.item.setProgress(fallback_prog);
                frame.detail.item.watched = true;
            }
        }
    }

    /// Mirrors a title's `watched` check flag across every cached card without altering progress.
    fn mirrorTitleWatched(self: *AppState, media_id: []const u8, watched: bool) void {
        if (self.detail_item) |*d| {
            if (mediaIdsMatch(d.id, media_id)) d.watched = watched;
        }
        if (self.series.item) |*s| {
            if (mediaIdsMatch(s.id, media_id)) s.watched = watched;
        }
        if (self.feed) |*f| {
            for (f.items) |*it| {
                if (mediaIdsMatch(it.id, media_id)) it.watched = watched;
            }
        }
        if (self.home) |*h| {
            for (h.rails) |*r| {
                for (r.items) |*it| {
                    if (mediaIdsMatch(it.id, media_id)) it.watched = watched;
                }
            }
            self.rebuildLibraryContinueRail();
        }
        const walls = [_]*?types.ConnectionWallData{ &self.wall.data, &self.wall.pending };
        for (walls) |slot| {
            const d = if (slot.*) |*d| d else continue;
            for (d.items) |*it| {
                if (mediaIdsMatch(it.id, media_id)) it.watched = watched;
            }
        }
        for (self.trail[0..self.trail_len]) |*frame| {
            if (frame.* == .detail and mediaIdsMatch(frame.detail.item.id, media_id)) {
                frame.detail.item.watched = watched;
            }
        }
    }

    fn currentTitleWatched(self: *const AppState, media_id: []const u8) bool {
        if (self.series.item) |*s| {
            if (mediaIdsMatch(s.id, media_id)) return s.watched;
        }
        if (self.detail_item) |*d| {
            if (mediaIdsMatch(d.id, media_id)) return d.watched;
        }
        if (self.feed) |*f| {
            for (f.items) |*it| {
                if (mediaIdsMatch(it.id, media_id)) return it.watched;
            }
        }
        if (self.home) |*h| {
            for (h.rails) |*r| {
                for (r.items) |*it| {
                    if (mediaIdsMatch(it.id, media_id)) return it.watched;
                }
            }
        }
        return false;
    }

    /// Best-effort title-level `watched` verdict for the loaded regular final season after an
    /// episode or season toggle, matching Brain's `title_watched` / `pick_up_next` rule:
    /// - Check the aired entries after the marked row in display order.
    /// - A season mark leaves trailing specials alone.
    /// - Unmarking clears the checkmark when the last aired episode of the final regular season
    ///   is now unwatched.
    fn seriesOptimisticTitleWatched(self: *const AppState, want: bool, marked_episode: ?usize) ?bool {
        if (self.series.work_native or self.series.active_season == 0 or self.series.seasons.len == 0) return null;
        for (self.series.seasons) |*s| {
            if (s.season_number > self.series.active_season) return null;
        }
        var last_aired: ?*const types.EpisodeItem = null;
        for (self.series.episodes) |*e| {
            if (!self.episodeAired(e)) continue;
            last_aired = e;
        }
        const last = last_aired orelse return null;
        if (want) {
            if (marked_episode) |index| {
                for (self.series.episodes[index + 1 ..]) |*e| {
                    if (self.episodeAired(e) and !e.isWatched()) return false;
                }
                return true;
            }
            return last.isWatched();
        }
        if (!last.isWatched()) return false;
        return null;
    }

    /// An episode with no (or an unreadable) air date counts as aired; a future date does not.
    pub fn episodeAired(self: *const AppState, e: *const types.EpisodeItem) bool {
        const d = e.air_date orelse return true;
        if (d.len < 10 or d[4] != '-' or d[7] != '-') return true;
        const y = std.fmt.parseInt(i32, d[0..4], 10) catch return true;
        const m = std.fmt.parseInt(u8, d[5..7], 10) catch return true;
        const day = std.fmt.parseInt(u8, d[8..10], 10) catch return true;
        if (m < 1 or m > 12 or day < 1 or day > 31) return true;
        return clock.daysFromCivil(y, m, day) <= clock.daysFromCivil(self.clock.year, self.clock.month, self.clock.day);
    }

    /// The loaded season has aired episodes and every one of them is watched.
    pub fn seasonAllAiredWatched(self: *const AppState) bool {
        var aired: usize = 0;
        for (self.series.episodes) |*e| {
            if (e.season != self.series.active_season or !self.episodeAired(e)) continue;
            aired += 1;
            if (!e.isWatched()) return false;
        }
        return aired > 0;
    }

    /// Whether the loaded season has an episode to mark. The specials of an anime franchise can
    /// belong to several works, so those are marked one by one.
    pub fn canMarkSeason(self: *const AppState) bool {
        if (self.series.work_native and self.series.active_season == 0) return false;
        for (self.series.episodes) |*e| {
            if (e.season == self.series.active_season and self.episodeAired(e)) return true;
        }
        return false;
    }

    fn activeSeasonSummary(self: *AppState) ?*types.SeasonSummary {
        for (self.series.seasons) |*s| {
            if (s.season_number == self.series.active_season) return s;
        }
        return null;
    }

    /// The Brain says how many specials an anime has, not how many are watched. Their list does.
    fn countSpecials(self: *AppState) void {
        if (!self.series.work_native or self.series.active_season != 0) return;
        if (self.activeSeasonSummary()) |summary| {
            summary.episode_count = @intCast(@min(self.series.episodes.len, std.math.maxInt(u16)));
        }
        self.syncActiveSeasonWatchedCount();
    }

    /// The season stack's `8 of 10` ring follows the loaded season's watched episodes.
    fn syncActiveSeasonWatchedCount(self: *AppState) void {
        const summary = self.activeSeasonSummary() orelse return;
        var watched: usize = 0;
        for (self.series.episodes) |*e| {
            if (e.season == self.series.active_season and e.isWatched()) watched += 1;
        }
        var count: u16 = @intCast(@min(watched, std.math.maxInt(u16)));
        if (summary.episode_count > 0) count = @min(count, summary.episode_count);
        summary.watched_count = count;
    }

    /// The work a mark names, and its verdict repeats. A special is saved under its own, whichever
    /// one this page is of.
    fn markWork(self: *const AppState, ep: ?*const types.EpisodeItem) ?i64 {
        const own = if (ep) |e| (if (e.season == 0) e.work_id else null) else null;
        const work = own orelse self.series.work_id orelse return null;
        return if (work > 0) work else null;
    }

    /// `ep` is null for the whole `season`.
    fn emitSeriesMark(self: *AppState, scope: types.MarkWatchedScope, watched: bool, season: u16, ep: ?*const types.EpisodeItem) void {
        const item: ?*const types.MediaItem = if (self.series.item) |*it| it else null;
        const kind: types.MediaKind = if (item) |it| (if (it.kind == .movie) .series else it.kind) else .series;
        const title: []const u8 = if (item) |it| it.title else "";
        self.emitMarkWatched(self.series.mediaId(), kind, title, scope, watched, season, if (ep) |e| e.episode else null, self.markWork(ep));
        // The shell re-syncs the season once the Brain answers; that refresh keeps this focus.
        self.series_mark_keep_focus = true;
    }

    /// OK on the focused episode's inline chip: marks it watched / unwatched at once.
    fn toggleFocusedEpisodeWatched(self: *AppState) void {
        const n = self.series.episodes.len;
        if (n == 0) return;
        const ep = &self.series.episodes[@min(self.episode_idx, n - 1)];
        if (!self.episodeAired(ep)) return;
        const want = !ep.isWatched();
        self.emitSeriesMark(.episode, want, ep.season, ep);
        self.mark_undo.clear(self.allocator);
        self.mark_undo = .{
            .active = true,
            .scope = .episode,
            .watched = want,
            .season = ep.season,
            .episode = ep.episode,
            .work_id = self.markWork(ep),
            .progress = ep.progress,
            .season_watched_count = if (self.activeSeasonSummary()) |sm| sm.watched_count else null,
        };
        self.mark_undo.media_id.set(self.series.mediaId());
        ep.progress = if (want) markedProgress(ep.progress, ep.runtime_mins, ep.season, ep.episode) else null;
        self.syncActiveSeasonWatchedCount();
        if (self.seriesOptimisticTitleWatched(want, @min(self.episode_idx, n - 1))) |next_watched| {
            self.mark_undo.prev_title_watched = self.currentTitleWatched(self.series.mediaId());
            self.mirrorTitleWatched(self.series.mediaId(), next_watched);
        }
    }

    /// OK on `Mark season watched`: completes (or clears) every aired episode of the loaded season.
    fn toggleSeasonWatched(self: *AppState) void {
        const eps = self.series.episodes;
        if (eps.len == 0 or !self.canMarkSeason()) return;
        const want = !self.seasonAllAiredWatched();
        const season = self.series.active_season;
        self.emitSeriesMark(.season, want, season, null);
        self.mark_undo.clear(self.allocator);
        const saved: []?types.WatchProgress = self.allocator.alloc(?types.WatchProgress, eps.len) catch &.{};
        for (saved, 0..) |*slot, i| slot.* = eps[i].progress;
        self.mark_undo = .{
            .active = saved.len == eps.len,
            .scope = .season,
            .watched = want,
            .season = season,
            .season_progress = saved,
            .season_watched_count = if (self.activeSeasonSummary()) |sm| sm.watched_count else null,
        };
        self.mark_undo.media_id.set(self.series.mediaId());
        for (eps) |*e| {
            if (e.season != self.series.active_season or !self.episodeAired(e)) continue;
            if (want and !e.isWatched()) {
                e.progress = markedProgress(e.progress, e.runtime_mins, e.season, e.episode);
            } else if (!want and e.isWatched()) {
                e.progress = null;
            }
        }
        self.syncActiveSeasonWatchedCount();
        if (self.seriesOptimisticTitleWatched(want, null)) |next_watched| {
            self.mark_undo.prev_title_watched = self.currentTitleWatched(self.series.mediaId());
            self.mirrorTitleWatched(self.series.mediaId(), next_watched);
        }
    }

    /// The Brain refused a mark: put back exactly what the viewer saw before it.
    fn rollbackMark(self: *AppState) void {
        const u = &self.mark_undo;
        switch (u.scope) {
            .title => {
                const prev_watched = u.prev_title_watched orelse (if (u.progress) |p| p.watched else false);
                if (self.detail_item) |*d| {
                    if (mediaIdsMatch(d.id, u.media_id.get())) {
                        d.progress = u.progress;
                        d.watched = prev_watched;
                        if (self.screen_mode == .detail) self.focusDetailAction(.mark_watched);
                    }
                }
                self.mirrorTitleProgress(u.media_id.get(), u.progress, prev_watched);
            },
            .episode, .season => {
                if (u.prev_title_watched) |prev_watched| {
                    self.mirrorTitleWatched(u.media_id.get(), prev_watched);
                }
                const showing = self.screen_mode == .series_detail and
                    mediaIdsMatch(self.series.mediaId(), u.media_id.get()) and
                    (u.scope == .episode or self.series.active_season == u.season);
                if (!showing) return;
                if (u.scope == .episode) {
                    for (self.series.episodes) |*e| {
                        if (e.unit().eql(.{ .season = u.season, .episode = u.episode, .work_id = u.work_id })) e.progress = u.progress;
                    }
                } else if (u.season_progress.len == self.series.episodes.len) {
                    for (self.series.episodes, 0..) |*e, i| {
                        if (e.season == u.season) e.progress = u.season_progress[i];
                    }
                } else return;
                if (u.scope == .episode) {
                    self.syncActiveSeasonWatchedCount();
                } else if (u.season_watched_count) |c| {
                    if (self.activeSeasonSummary()) |sm| sm.watched_count = c;
                }
            },
        }
    }

    // ---------------------------------------------------------------- Seasons & Episodes
    pub fn openSeries(self: *AppState, item: *const types.MediaItem, return_mode: types.ScreenMode) void {
        if (clips.isCollection(item.id)) return self.openCollection(item);
        self.stopTrailerIfActive();
        var copy = item.clone(self.allocator) catch return;
        self.resolveOpenedArrival(&copy, return_mode);
        self.series.clear(self.allocator);
        self.series.item = copy;
        const is_native_work = isNativeWorkId(item.id);
        // Only the Brain's own files know this show: no TMDb seasons, and no AniList spine.
        const is_local = parseLocalShowId(item.id) != null;
        const legacy_tmdb: u64 = if (is_local) 0 else item.ids.tmdb orelse parseTrailingId(item.id);
        // Anime normally opens on the AniList franchise spine with a TMDb fallback.
        // A legacy arrival names an exact TMDb season. A franchise position
        // cannot stand in for that number.
        const route_work = !is_local and (is_native_work or (item.kind == .anime and !copy.newly_ready_episode));
        self.series.tmdb_id = if (route_work) 0 else legacy_tmdb;
        self.series.fallback_tmdb_id = if (route_work and !is_native_work) legacy_tmdb else 0;
        self.series.work_id = item.work_id;
        self.series.setMediaId(item.id);
        self.series.loading = true;
        self.series.loading_secs = 0.0;
        self.extras_gen +%= 1;
        self.series_return_mode = return_mode;
        if (return_mode == .browse and self.screen_mode == .browse and self.isValidScreenZone(self.focus_zone)) {
            self.series_return_zone = self.focus_zone;
        }
        self.screen_mode = .series_detail;
        self.focus_zone = .series_episodes;
        self.season_idx = 0;
        self.episode_idx = 0;
        self.series_ep_focus = .row;
        self.series_mark_keep_focus = false;
        self.syncSeriesTargets(true);
        self.emitLoadSeries();
    }

    fn emitLoadSeries(self: *AppState) void {
        var buf: [256]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        const imdb = parseImdbId(self.series.mediaId());
        if (parseLocalShowId(self.series.mediaId())) |show| {
            w.print("{{\"cmd\":\"load_series\",\"show_id\":\"{s}\",\"media_id\":", .{show}) catch return;
            std.json.Stringify.encodeJsonString(self.series.mediaId(), .{}, w) catch return;
            w.writeAll("}") catch return;
        } else if (self.series.tmdb_id == 0 and imdb != null and !std.mem.startsWith(u8, self.series.mediaId(), "anime:")) {
            // An addon card known only by its IMDb id: the Brain finds the show, and its answer names it.
            w.print("{{\"cmd\":\"load_series\",\"imdb_id\":\"{s}\",\"media_id\":", .{imdb.?}) catch return;
            std.json.Stringify.encodeJsonString(self.series.mediaId(), .{}, w) catch return;
            w.writeAll("}") catch return;
        } else if (self.series.tmdb_id == 0) {
            // Work-native anime (`al:<id>` / `work:<id>`): NEVER emit `load_series` with a bogus TMDb id.
            w.writeAll("{\"cmd\":\"load_work\",\"media_id\":") catch return;
            std.json.Stringify.encodeJsonString(self.series.mediaId(), .{}, w) catch return;
            if (self.series.work_id) |wid| {
                if (wid > 0) w.print(",\"work_id\":{d}", .{wid}) catch return;
            }
            if (self.series.fallback_tmdb_id > 0) {
                w.print(",\"tmdb_id\":{d}", .{self.series.fallback_tmdb_id}) catch return;
            } else if (imdb) |id| {
                w.print(",\"imdb_id\":\"{s}\"", .{id}) catch return;
            }
            w.writeAll("}") catch return;
        } else {
            w.print("{{\"cmd\":\"load_series\",\"tmdb_id\":{d},\"media_id\":", .{self.series.tmdb_id}) catch return;
            std.json.Stringify.encodeJsonString(self.series.mediaId(), .{}, w) catch return;
            w.writeAll("}") catch return;
        }
        self.pushCommand(fbs.buffered());
        self.series.loading = true;
        self.series.load_failed = false;
        self.series.loading_secs = 0.0;
    }

    /// Re-asks for whatever the episode pane is missing (series detail or the active season).
    fn retrySeriesLoad(self: *AppState) void {
        if (self.series.loading) return;
        if (self.series.seasons.len == 0) {
            self.emitLoadSeries();
        } else {
            self.selectSeason(self.series.active_season);
        }
    }

    pub fn closeSeries(self: *AppState) void {
        self.series.clear(self.allocator);
        self.series_ep_focus = .row;
        self.series_mark_keep_focus = false;
        if (self.series_return_mode == .detail and self.detail_item != null) {
            self.screen_mode = .detail;
            self.focus_zone = .detail_actions;
            self.requestExtras();
            if (self.detail_item.?.hasTrailer()) self.emitPlayTrailer(&self.detail_item.?, self.trailer_muted, true);
        } else {
            self.screen_mode = .browse;
            self.extras_gen +%= 1; // nobody waits for the answer any more
            self.acknowledged_arrival = null;
            self.focus_zone = self.series_return_zone;
            self.reloadStaleBrowseFeed();
            if (self.saved_needs_refresh_on_detail_close and self.section == .saved) {
                self.saved_needs_refresh_on_detail_close = false;
                self.requestFeed(1, false);
            }
        }
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
    }

    /// Back on Browse after discovery re-keyed or refreshed a feed underneath Details / Seasons.
    fn reloadStaleBrowseFeed(self: *AppState) void {
        if (!self.browse_feed_stale) return;
        self.browse_feed_stale = false;
        if (self.section.isBrowsable()) self.requestFeed(1, false);
        self.followLibraryPlace();
    }

    // ---------------------------------------------------------------- Folder cards
    /// OK on a `collection:*` card: the videos behind it, in a list of their own.
    pub fn openCollection(self: *AppState, item: *const types.MediaItem) void {
        self.stopTrailerIfActive();
        const copy = item.clone(self.allocator) catch return;
        const c = &self.collection;
        c.clear(self.allocator);
        c.card = copy;
        if (self.screen_mode == .browse and self.isValidScreenZone(self.focus_zone)) c.return_zone = self.focus_zone;
        self.screen_mode = .collection;
        self.focus_zone = .collection_list;
        self.requestCollection();
        self.syncFocusTargets(false);
    }

    /// Back on the wall, on the card and the scroll it was opened from.
    fn closeCollection(self: *AppState) void {
        const zone = self.collection.return_zone;
        self.collection.clear(self.allocator);
        self.screen_mode = .browse;
        self.focus_zone = zone;
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.reloadStaleBrowseFeed();
        self.syncFocusTargets(false);
    }

    /// Asks for the open folder, for the first time or again. What is listed stays until the answer.
    fn requestCollection(self: *AppState) void {
        const c = &self.collection;
        const card = if (c.card) |*card| card else return;
        c.gen +%= 1;
        c.loading = true;
        c.loading_secs = 0.0;
        c.load_failed = false;
        self.pushClipRequest("load_collection", "id", card.id, c.gen, null, null);
    }

    fn pushClipRequest(self: *AppState, cmd: []const u8, key: []const u8, id: []const u8, gen: u31, show_id: ?[]const u8, work_id: ?i64) void {
        var out: std.Io.Writer.Allocating = .init(self.allocator);
        defer out.deinit();
        const w = &out.writer;
        w.print("{{\"cmd\":\"{s}\",\"{s}\":", .{ cmd, key }) catch return;
        std.json.Stringify.encodeJsonString(id, .{}, w) catch return;
        if (show_id) |show| {
            w.writeAll(",\"show_id\":") catch return;
            std.json.Stringify.encodeJsonString(show, .{}, w) catch return;
        }
        if (work_id) |work| w.print(",\"work_id\":{d}", .{work}) catch return;
        w.print(",\"gen\":{d}}}", .{gen}) catch return;
        self.pushCommand(out.written());
    }

    /// `GET /api/v1/library/collection/{id}`. `gen` is the one its `load_collection` carried: an
    /// answer for a folder left, asked for again, or opened by another viewer is dropped.
    pub fn answerCollection(self: *AppState, json_bytes: []const u8, gen: u32) !void {
        const c = &self.collection;
        if (gen != c.gen or c.card == null) return;
        const folder = clips.parseFolder(self.allocator, json_bytes) catch |err| {
            self.failCollection(gen);
            return err;
        };
        const first = !c.loaded;
        var old = c.folder;
        defer old.deinit(self.allocator);
        c.folder = folder;
        c.order.apply(c.folder.clips);
        c.loaded = true;
        c.loading = false;
        const kept = if (c.idx < old.clips.len) clips.indexOf(c.folder.clips, old.clips[c.idx].id) else null;
        c.idx = kept orelse @min(c.idx, c.folder.clips.len -| 1);
        // Its card on the wall leads nowhere now.
        if (folder.missing) self.browse_feed_stale = true;
        if (self.focus_zone == .collection_sort and !c.sortable()) self.focus_zone = .collection_list;
        self.syncCollectionScroll(first);
    }

    pub fn failCollection(self: *AppState, gen: u32) void {
        const c = &self.collection;
        if (gen != c.gen or !c.loading) return;
        c.loading = false;
        c.load_failed = true;
    }

    fn syncCollectionScroll(self: *AppState, snap: bool) void {
        const c = &self.collection;
        // Whole rows only, and no further than the last one.
        const visible: usize = @intFromFloat((CLIP_LIST_H + CLIP_ROW_GAP) / (CLIP_ROW_H + CLIP_ROW_GAP));
        const first = @min(c.idx -| 2, c.folder.clips.len -| visible);
        c.scroll_y.setTarget(@as(f32, @floatFromInt(first)) * (CLIP_ROW_H + CLIP_ROW_GAP), snap or self.reduced_motion);
    }

    fn toggleCollectionOrder(self: *AppState) void {
        const c = &self.collection;
        if (!c.sortable()) return;
        c.order = if (c.order == .name) .added else .name;
        c.order.apply(c.folder.clips);
        c.idx = 0;
        self.syncCollectionScroll(true);
    }

    fn handleCollectionDpad(self: *AppState, action: types.DpadAction) void {
        const c = &self.collection;
        const n = c.folder.clips.len;
        if (action == .back) return self.closeCollection();
        if (self.focus_zone == .collection_sort) {
            switch (action) {
                .down => self.focus_zone = .collection_list,
                .select => self.toggleCollectionOrder(),
                else => {},
            }
            return;
        }
        switch (action) {
            .up => if (c.idx > 0) {
                c.idx -= 1;
                self.syncCollectionScroll(false);
            } else if (c.sortable()) {
                self.focus_zone = .collection_sort;
            },
            .down => if (c.idx + 1 < n) {
                c.idx += 1;
                self.syncCollectionScroll(false);
            },
            .select, .play_pause => if (c.idx < n)
                self.playClip(&c.folder.clips[c.idx])
            else if (c.load_failed)
                self.requestCollection(),
            else => {},
        }
    }

    // ---------------------------------------------------------------- Extras
    /// A clip plays under its own id, like a film, and asks about its bookmark the same way.
    fn playClip(self: *AppState, clip: *const clips.Clip) void {
        self.stopTrailerIfActive();
        const movie = clip.asMovie();
        self.requestPlayMedia(&movie);
    }

    fn dropDetailExtras(self: *AppState) void {
        clips.free(self.allocator, self.detail_extras);
        self.detail_extras = &.{};
        self.extra_idx = 0;
        self.extras_gen +%= 1; // nobody waits for the answer any more
    }

    /// The extras of the title on screen. Seasons & Episodes gets its first ones with the show.
    /// Only the Brain's own folders hold extras, so without a Library there is nothing to ask for.
    fn requestExtras(self: *AppState) void {
        const on_series = self.screen_mode == .series_detail;
        const shown = (if (on_series) self.series.item else self.detail_item) orelse return;
        self.extras_gen +%= 1;
        self.extras_for = self.screen_mode;
        if (!self.library_enabled) return self.installExtras(&.{});
        const id = if (on_series) self.series.mediaId() else shown.id;
        const native = isNativeWorkId(id);
        var digits: [20]u8 = undefined;
        const show: ?[]const u8 = if (!on_series or native)
            null
        else if (parseLocalShowId(id)) |local|
            local
        else if (self.series.tmdb_id != 0)
            (std.fmt.bufPrint(&digits, "{d}", .{self.series.tmdb_id}) catch unreachable)
        else
            parseImdbId(id);
        const work = if (on_series) self.series.work_id else shown.work_id;
        self.pushClipRequest("load_extras", "media_id", id, self.extras_gen, show, if (native and (work orelse 0) > 0) work else null);
    }

    /// The `extras` of a detail body, for the `load_extras` that carried `gen`.
    pub fn answerExtras(self: *AppState, json_bytes: []const u8, gen: u32) !void {
        if (gen != self.extras_gen) return;
        self.installExtras(try clips.parseExtras(self.allocator, json_bytes));
    }

    fn installExtras(self: *AppState, next: []clips.Clip) void {
        const slot = if (self.extras_for == .series_detail) &self.series.extras else &self.detail_extras;
        const old = slot.*;
        defer clips.free(self.allocator, old);
        slot.* = next;
        if (self.extra_idx < old.len) {
            if (clips.indexOf(next, old[self.extra_idx].id)) |i| self.extra_idx = i;
        }
        self.settleExtraFocus();
    }

    /// Keeps focus on an extra that is there, or hands it back to the controls above.
    fn settleExtraFocus(self: *AppState) void {
        switch (self.focus_zone) {
            .detail_extras => {
                self.extra_idx = @min(self.extra_idx, self.detail_extras.len -| 1);
                if (self.detail_extras.len == 0) self.returnToDetailActions();
            },
            .series_extras => {
                self.extra_idx = @min(self.extra_idx, self.series.extras.len -| 1);
                if (self.series.extras.len == 0) self.focus_zone = .series_episodes;
                self.syncSeriesTargets(false);
            },
            else => {},
        }
    }

    fn enterDetailExtras(self: *AppState, action_idx: usize) void {
        if (self.detail_extras.len == 0) return;
        self.detail_conn_return_action = action_idx;
        self.extra_idx = 0;
        self.focus_zone = .detail_extras;
    }

    fn handleDetailExtrasDpad(self: *AppState, action: types.DpadAction) void {
        const n = self.detail_extras.len;
        const idx = @min(self.extra_idx, n - 1);
        switch (action) {
            .left => if (idx > 0) {
                self.extra_idx = idx - 1;
            } else self.returnToDetailActions(),
            .right => if (idx + 1 < n) {
                self.extra_idx = idx + 1;
            },
            .up => if (self.detail_conn_count > 0) {
                self.focus_zone = .detail_connections;
            } else self.returnToDetailActions(),
            .select, .play_pause => self.playClip(&self.detail_extras[idx]),
            .trailer => self.runDetailAction(.trailer_audio),
            .back => if (!self.trailBack()) self.closeDetail(),
            else => {},
        }
    }

    fn handleSeriesExtrasDpad(self: *AppState, action: types.DpadAction) void {
        const n = self.series.extras.len;
        const idx = @min(self.extra_idx, n - 1);
        switch (action) {
            .up => {
                if (idx > 0) {
                    self.extra_idx = idx - 1;
                } else {
                    self.focus_zone = .series_episodes;
                    self.series_ep_focus = .row;
                    self.episode_idx = self.series.episodes.len -| 1;
                }
                self.syncSeriesTargets(false);
            },
            .down => if (idx + 1 < n) {
                self.extra_idx = idx + 1;
                self.syncSeriesTargets(false);
            },
            .left => if (self.series.seasons.len > 0) {
                self.focus_zone = .series_seasons;
                self.season_idx = self.series.activeSeasonIndex();
                self.syncSeriesTargets(false);
            },
            .select, .play_pause => self.playClip(&self.series.extras[idx]),
            .back => self.closeSeries(),
            .trailer => if (self.series.item) |item| self.openDetailForTrailer(&item, .series_detail),
            else => {},
        }
    }

    /// Reads the clips on screen again: playback may have moved their progress, or ended. No extras
    /// may only mean that the last answer never came, so those are asked for again too.
    fn refreshClips(self: *AppState) void {
        switch (self.screen_mode) {
            .collection => self.requestCollection(),
            .detail, .series_detail => self.requestExtras(),
            else => {},
        }
    }

    /// Another screen plays `media_id`: its new place shows, and resumes, without reading the list again.
    fn moveClipProgress(self: *AppState, media_id: []const u8, progress: types.WatchProgress) void {
        for ([_][]clips.Clip{ self.collection.folder.clips, self.detail_extras, self.series.extras }) |list| {
            if (clips.indexOf(list, media_id)) |i| list[i].progress = progress;
        }
    }

    /// Another screen watched `media_id`. What plays here now is read again once it ends.
    fn refreshClipsWith(self: *AppState, media_id: []const u8) void {
        if (self.playback.active) return;
        const listed = switch (self.screen_mode) {
            .collection => if (self.collection.loaded) self.collection.folder.clips else return self.requestCollection(),
            .detail => self.detail_extras,
            .series_detail => self.series.extras,
            else => return,
        };
        const unread = listed.len == 0 and self.screen_mode != .collection;
        if (unread or clips.indexOf(listed, media_id) != null) self.refreshClips();
    }

    fn seriesMatches(self: *const AppState, media_id: []const u8, tmdb: u64, imdb: ?[]const u8, request_id: ?[]const u8) bool {
        if (self.screen_mode != .series_detail) return false;
        // A show asked for by IMDb id is answered under its TMDb id, with the asked id among its `ids`.
        if (parseImdbId(self.series.mediaId())) |asked| {
            if (imdb) |answered| if (std.mem.eql(u8, asked, answered)) return true;
        }
        if (self.series.media_id_len == 0 and self.series.tmdb_id == 0) return true;
        if (tmdb != 0 and tmdb == self.series.tmdb_id) return true;
        // A legacy anime card's legacy-fallback detail may answer as `series:<tmdb>`.
        if (tmdb != 0 and tmdb == self.series.fallback_tmdb_id) return true;
        if (request_id) |r| {
            if (std.mem.eql(u8, r, self.series.mediaId())) return true;
        }
        return std.mem.eql(u8, media_id, self.series.mediaId());
    }

    fn pickInitialEpisode(self: *const AppState) usize {
        const eps = self.series.episodes;
        if (eps.len == 0) return 0;
        if (self.series.next_up) |n| {
            // A season read again after playback can be newer than the show's own Up Next.
            if (findEpisodeIndex(eps, n.unit())) |i| if (!eps[i].isWatched()) return i;
        }
        for (eps, 0..) |*e, i| if (e.inProgress()) return i;
        for (eps, 0..) |*e, i| if (!e.isWatched()) return i;
        return 0;
    }

    pub fn focusedEpisode(self: *const AppState) ?*const types.EpisodeItem {
        if (self.series.episodes.len == 0) return null;
        return &self.series.episodes[@min(self.episode_idx, self.series.episodes.len - 1)];
    }

    fn handleEpisodesDpad(self: *AppState, action: types.DpadAction) void {
        const n = self.series.episodes.len;
        if (self.household.guest() or (n == 0 and self.series_ep_focus != .save_title and self.series_ep_focus != .radar)) self.series_ep_focus = .row;
        switch (self.series_ep_focus) {
            .radar => {
                switch (action) {
                    .down, .back => self.series_ep_focus = .row,
                    .right => self.series_ep_focus = .save_title,
                    .left => {
                        if (self.series.seasons.len > 0) {
                            self.series_ep_focus = .row;
                            self.focus_zone = .series_seasons;
                            self.season_idx = self.series.activeSeasonIndex();
                        }
                    },
                    .select => if (self.series.item) |*it| self.openRadar(it),
                    else => {},
                }
                return;
            },
            .save_title => {
                switch (action) {
                    .down => self.series_ep_focus = .row,
                    .right => {
                        if (n > 0 and self.canMarkSeason()) self.series_ep_focus = .mark_season;
                    },
                    .left => {
                        if (self.canMonitorSeries()) {
                            self.series_ep_focus = .radar;
                        } else if (self.series.seasons.len > 0) {
                            self.series_ep_focus = .row;
                            self.focus_zone = .series_seasons;
                            self.season_idx = self.series.activeSeasonIndex();
                        } else self.series_ep_focus = .row;
                    },
                    .select => self.toggleSeriesSaved(),
                    .back => self.series_ep_focus = .row,
                    .trailer => if (self.series.item) |item| self.openDetailForTrailer(&item, .series_detail),
                    else => {},
                }
                return;
            },
            .mark_season => {
                switch (action) {
                    .down => self.series_ep_focus = .row,
                    .left => self.series_ep_focus = .save_title,
                    .select => self.toggleSeasonWatched(),
                    .back => self.series_ep_focus = .row,
                    .trailer => if (self.series.item) |item| self.openDetailForTrailer(&item, .series_detail),
                    else => {},
                }
                return;
            },
            .mark_episode => {
                switch (action) {
                    // Up / Down walk the episodes on the chip, so a run is marked one OK at a time.
                    .up => {
                        if (self.episode_idx > 0) {
                            self.episode_idx -= 1;
                            self.syncSeriesTargets(false);
                            if (self.focusedEpisode()) |ep| {
                                if (!self.episodeAired(ep)) self.series_ep_focus = .row;
                            }
                        } else if (self.canMarkSeason()) {
                            self.series_ep_focus = .mark_season;
                        }
                    },
                    .down => {
                        if (self.episode_idx + 1 < n) {
                            self.episode_idx += 1;
                            self.syncSeriesTargets(false);
                            if (self.focusedEpisode()) |ep| {
                                if (!self.episodeAired(ep)) self.series_ep_focus = .row;
                            }
                        }
                    },
                    .left, .back => self.series_ep_focus = .row,
                    .select => self.toggleFocusedEpisodeWatched(),
                    .play_pause => if (self.focusedEpisode()) |ep| self.requestPlayEpisode(ep),
                    .long_select => self.openFocusedEpisodeSources(),
                    .trailer => if (self.series.item) |item| self.openDetailForTrailer(&item, .series_detail),
                    else => {},
                }
                return;
            },
            .row => {},
        }
        switch (action) {
            .up => {
                if (self.episode_idx > 0) {
                    self.episode_idx -= 1;
                    self.syncSeriesTargets(false);
                } else if (self.household.guest()) {
                    return;
                } else if (n > 0 and self.canMarkSeason()) {
                    // Up from the first episode reaches the header's `Mark season watched` (and Left steps to `Save`).
                    self.series_ep_focus = .mark_season;
                } else if (self.series.item != null) {
                    self.series_ep_focus = .save_title;
                }
            },
            .down => {
                if (self.episode_idx + 1 < n) {
                    self.episode_idx += 1;
                    self.syncSeriesTargets(false);
                } else if (self.series.extras.len > 0) {
                    self.extra_idx = 0;
                    self.focus_zone = .series_extras;
                    self.syncSeriesTargets(false);
                }
            },
            .left => {
                if (self.series.seasons.len > 0) {
                    self.focus_zone = .series_seasons;
                    self.season_idx = self.series.activeSeasonIndex();
                }
            },
            .right => {
                // Right steps onto the expanded row's inline `Mark watched` chip when aired.
                if (self.focusedEpisode()) |ep| {
                    if (!self.household.guest() and self.episodeAired(ep)) self.series_ep_focus = .mark_episode;
                }
            },
            .select, .play_pause => {
                if (self.focusedEpisode()) |ep| {
                    self.requestPlayEpisode(ep);
                } else if (self.series.load_failed) {
                    self.retrySeriesLoad();
                }
            },
            .long_select => self.openFocusedEpisodeSources(),
            .back => self.closeSeries(),
            .trailer => if (self.series.item) |item| self.openDetailForTrailer(&item, .series_detail),
            else => {},
        }
    }

    /// Long-OK on an episode row (or its Mark chip): the Source Picker for that episode.
    fn openFocusedEpisodeSources(self: *AppState) void {
        const ep = self.focusedEpisode() orelse return;
        const show = if (self.series.item) |*it| it.title else "";
        var tbuf: [160]u8 = undefined;
        const title = formatPickerTitle(show, ep.season, ep.episode, ep.title, &tbuf);
        var sbuf: [256]u8 = undefined;
        const subtitle = episodeSubtitle(&sbuf, ep, true);
        var prog = ep.progress;
        if (prog) |*p| {
            if (p.duration_secs == null) {
                if (ep.runtime_mins) |rm| p.duration_secs = @as(f64, @floatFromInt(rm)) * 60.0;
            }
        }
        self.openSourcePickerEx(self.series.mediaId(), title, subtitle, ep.season, ep.episode, prog, false, ep.host(self.series.active_season));
        self.source_picker.newly_ready_episode = self.series.isArrivalEpisode(ep);
    }

    fn handleSeasonsDpad(self: *AppState, action: types.DpadAction) void {
        const n = self.series.seasons.len;
        switch (action) {
            .up => {
                if (self.season_idx > 0) self.season_idx -= 1;
            },
            .down => {
                if (self.season_idx + 1 < n) self.season_idx += 1;
            },
            .select, .right => {
                if (n > 0) {
                    const want = self.series.seasons[@min(self.season_idx, n - 1)].season_number;
                    // Reselecting a season whose load failed retries it.
                    if (want != self.series.active_season or (self.series.episodes.len == 0 and !self.series.loading)) self.selectSeason(want);
                }
                self.focus_zone = .series_episodes;
                self.syncSeriesTargets(false);
            },
            .back => self.closeSeries(),
            .trailer => if (self.series.item) |item| self.openDetailForTrailer(&item, .series_detail),
            else => {},
        }
    }

    fn selectSeason(self: *AppState, season: u16) void {
        self.series.active_season = season;
        self.season_idx = self.series.activeSeasonIndex();
        self.series_ep_focus = .row;
        self.series_mark_keep_focus = false;
        types.freeEpisodes(self.allocator, self.series.episodes);
        self.series.episodes = &.{};
        self.series.loading = true;
        self.series.load_failed = false;
        self.series.loading_secs = 0.0;
        self.episode_idx = 0;
        self.syncSeriesTargets(true);
        var buf: [256]u8 = undefined;
        if (self.series.tmdb_id == 0) {
            var fbs: std.Io.Writer = .fixed(&buf);
            const w = &fbs;
            if (parseLocalShowId(self.series.mediaId())) |show| {
                w.print("{{\"cmd\":\"load_season\",\"show_id\":\"{s}\",\"season\":{d}}}", .{ show, season }) catch return;
                self.pushCommand(fbs.buffered());
                return;
            }
            if (parseImdbId(self.series.mediaId())) |imdb| {
                w.print("{{\"cmd\":\"load_season\",\"imdb_id\":\"{s}\",\"season\":{d}}}", .{ imdb, season }) catch return;
                self.pushCommand(fbs.buffered());
                return;
            }
            w.writeAll("{\"cmd\":\"load_work_season\",\"media_id\":") catch return;
            std.json.Stringify.encodeJsonString(self.series.mediaId(), .{}, w) catch return;
            w.print(",\"season\":{d}}}", .{season}) catch return;
            self.pushCommand(fbs.buffered());
        } else {
            const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"load_season\",\"tmdb_id\":{d},\"season\":{d}}}", .{ self.series.tmdb_id, season }) catch return;
            self.pushCommand(cmd);
        }
    }

    /// Expansion (0..1) of absolute episode row `idx`; slots alias every 64 rows, so a slot only counts
    /// for the row that currently owns it (One Piece: row 64 never expands row 0).
    pub fn episodeExpand(self: *const AppState, idx: usize) f32 {
        const slot = idx % MAX_EPISODE_ANIM;
        if (self.episode_expand_tag[slot] != idx) return 0.0;
        return self.episode_expand[slot].value;
    }

    /// Where the extras start in the list: below every episode, or below the line that stands in for them.
    pub fn seriesExtrasTop(self: *const AppState) f32 {
        const n = self.series.episodes.len;
        if (n == 0) return EXTRAS_HEAD_H;
        return @as(f32, @floatFromInt(n)) * (EPISODE_ROW_COMPACT + EPISODE_ROW_GAP);
    }

    fn syncSeriesTargets(self: *AppState, snap: bool) void {
        const s = snap or self.reduced_motion;
        const focus_slot = self.episode_idx % MAX_EPISODE_ANIM;
        if (self.series.episodes.len > 0 and self.episode_expand_tag[focus_slot] != self.episode_idx) {
            // Re-tag the slot for the newly focused row, starting collapsed so it springs open cleanly.
            self.episode_expand_tag[focus_slot] = self.episode_idx;
            self.episode_expand[focus_slot].snap(0.0);
        }
        const on_extras = self.focus_zone == .series_extras and self.series.extras.len > 0;
        for (0..MAX_EPISODE_ANIM) |i| {
            const target: f32 = if (i == focus_slot and self.series.episodes.len > 0 and !on_extras) 1.0 else 0.0;
            if (s) self.episode_expand[i].snap(target) else self.episode_expand[i].setTarget(target, false);
        }
        const pitch = EPISODE_ROW_COMPACT + EPISODE_ROW_GAP;
        var target_scroll: f32 = if (self.episode_idx >= 2) @as(f32, @floatFromInt(self.episode_idx - 1)) * pitch else 0.0;
        if (on_extras) {
            // Only as far as it takes to show the row whole, with a little of the next one.
            const idx: f32 = @floatFromInt(@min(self.extra_idx, self.series.extras.len - 1));
            const bottom = self.seriesExtrasTop() + EXTRAS_HEAD_H + idx * (EXTRA_ROW_H + EXTRA_ROW_GAP) + EXTRA_ROW_H;
            target_scroll = @max(0.0, bottom + 60.0 - SERIES_LIST_H);
        }
        if (s) self.episode_scroll_y.snap(target_scroll) else self.episode_scroll_y.setTarget(target_scroll, false);
        self.syncBackdrop(snap);
    }

    // ---------------------------------------------------------------- Source picker
    fn handleSourcePickerDpad(self: *AppState, action: types.DpadAction) void {
        const count = if (self.source_picker.response) |r| r.candidates.len else 0;
        switch (action) {
            .up => {
                if (self.source_picker.selected_idx > 0) {
                    self.source_picker.selected_idx -= 1;
                    self.updateSourcePickerScroll();
                }
            },
            .down => {
                if (count > 0 and self.source_picker.selected_idx + 1 < count) {
                    self.source_picker.selected_idx += 1;
                    self.updateSourcePickerScroll();
                }
            },
            .left => {
                if (self.source_picker.hasInlineCue()) {
                    self.source_picker.start_fresh = true;
                    self.source_picker.cue_lamp.setTarget(0.0, self.reduced_motion);
                }
            },
            .right => {
                if (self.source_picker.hasInlineCue()) {
                    self.source_picker.start_fresh = false;
                    self.source_picker.cue_lamp.setTarget(self.source_picker.progressFraction(), self.reduced_motion);
                }
            },
            .select => {
                if (self.source_picker.response) |resp| {
                    if (self.source_picker.selected_idx < resp.candidates.len) {
                        const cand = &resp.candidates[self.source_picker.selected_idx];
                        const has_cue = self.source_picker.hasInlineCue();
                        const from_beginning = if (has_cue) self.source_picker.start_fresh else self.source_picker.newly_ready_episode;
                        const resume_confirmed = has_cue and !self.source_picker.start_fresh;
                        self.emitPlayStream(cand, from_beginning, resume_confirmed);
                        self.closeSourcePicker();
                    }
                }
            },
            .long_select => {
                if (!self.source_picker.canForgetPrint()) return;
                var buf: [96]u8 = undefined;
                const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"forget_print\",\"resolve_id\":{d}}}", .{self.source_picker.resolve_id.?}) catch return;
                self.pushCommand(cmd);
                self.closeSourcePicker();
            },
            .back => self.closeSourcePicker(),
            else => {},
        }
    }

    fn copyPlaybackSeriesId(self: *const AppState, buf: *[64]u8) ?[]const u8 {
        const q = if (self.playback_queue.payload) |*p| p else return null;
        if (!q.active or q.series_id.len == 0) return null;
        const n = copyClipped(buf, q.series_id);
        return buf[0..n];
    }

    fn postEpisodeActions(self: *const AppState, buf: *[3]PostEpisodeAction) []const PostEpisodeAction {
        var n: usize = 0;
        if (self.post_episode.has_next) {
            buf[n] = .play_next;
            n += 1;
        }
        if (self.post_episode.has_seasons_or_episodes) {
            buf[n] = .episodes;
            n += 1;
        }
        buf[n] = .back_to_show;
        n += 1;
        return buf[0..n];
    }

    fn applyTapSkip(self: *AppState, dir: i8) void {
        // A fresh press always releases a hold-scrub detent.
        self.playback.scrub_detent_secs = 0.0;
        self.playback.scrub_detent_dir = 0;
        self.playback.scrub_detent_chapter = null;
        defer self.recomputeSkipSnap();
        if (!self.playback.skip_active) {
            self.playback.skip_anchor_secs = self.playback.displayPosSecs(self.seek_step);
            self.playback.skip_active = true;
            self.playback.skip_step_idx = dir;
            self.playback.skip_commit_timer = SKIP_COMMIT_DELAY_SECS;
            self.playback.skip_linger_secs = 0.0;
            self.playback.skip_last_delta_secs = self.seek_step.tapDeltaSecs(dir);
            return;
        }
        const cur_delta: f32 = @floatFromInt(self.seek_step.tapDeltaSecs(self.playback.skip_step_idx));
        const cur_raw = self.playback.skip_anchor_secs + cur_delta;
        const already_at_min = dir < 0 and self.playback.skip_step_idx <= 0 and cur_raw <= 0.0;
        const already_at_max = dir > 0 and self.playback.skip_step_idx >= 0 and
            self.playback.dur_secs > 0.0 and cur_raw >= self.playback.dur_secs;
        if (!already_at_min and !already_at_max) {
            self.playback.skip_step_idx += dir;
        }
        self.playback.skip_commit_timer = SKIP_COMMIT_DELAY_SECS;
        self.playback.skip_last_delta_secs = self.seek_step.tapDeltaSecs(self.playback.skip_step_idx);
    }

    fn applyHoldScrub(self: *AppState, dir: i8) void {
        if (self.playback.scrub_detent_secs > 0.0) {
            // Resting in a chapter detent: same-direction repeats are swallowed until it expires.
            if (dir == self.playback.scrub_detent_dir) return;
            self.playback.scrub_detent_secs = 0.0;
            self.playback.scrub_detent_dir = 0;
            self.playback.scrub_detent_chapter = null;
        }
        const base_pos = self.playback.displayPosSecs(self.seek_step);
        const step_f: f32 = @floatFromInt(self.seek_step.secs());
        var target = self.playback.clampPos(base_pos + @as(f32, @floatFromInt(dir)) * step_f);
        if (self.chapterCrossed(base_pos, target, dir)) |ci| {
            // Crossing a chapter start: land exactly on it and arm the tactile detent.
            target = self.playback.clampPos(self.playback_info.chapters[ci].start_secs);
            self.playback.scrub_detent_secs = SCRUB_DETENT_SECS;
            self.playback.scrub_detent_dir = dir;
            self.playback.scrub_detent_chapter = @intCast(ci);
        } else {
            self.playback.scrub_detent_chapter = null;
        }
        self.playback.skip_snap_secs = null;
        self.playback.skip_snap_chapter = null;
        self.playback.skip_active = false;
        self.playback.skip_step_idx = 0;
        self.playback.skip_commit_timer = 0.0;
        self.playback.skip_linger_secs = 0.0;
        self.playback.skip_last_delta_secs = 0;
        self.playback.pos_secs = target;
        self.playback.seek_settle_target_secs = target;
        self.playback.seek_settle_secs = SEEK_SETTLE_SECS;
        self.rearmSegmentsOnUserSeek(target);
        var buf: [64]u8 = undefined;
        const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.2},\"relative\":false}}", .{target}) catch return;
        self.pushCommand(cmd);
    }

    fn commitPendingSkip(self: *AppState, keep_linger: bool) void {
        if (!self.playback.skip_active) return;
        const delta = self.seek_step.tapDeltaSecs(self.playback.skip_step_idx);
        // A snapped jump lands exactly on its chapter start.
        const target = self.playback.displayPosSecs(self.seek_step);
        self.playback.skip_active = false;
        self.playback.skip_step_idx = 0;
        self.playback.skip_commit_timer = 0.0;
        self.playback.skip_snap_secs = null;
        self.playback.skip_snap_chapter = null;
        if (delta == 0) {
            self.playback.skip_linger_secs = 0.0;
            self.playback.skip_last_delta_secs = 0;
            return;
        }
        self.playback.pos_secs = target;
        self.playback.seek_settle_target_secs = target;
        self.playback.seek_settle_secs = SEEK_SETTLE_SECS;
        self.rearmSegmentsOnUserSeek(target);
        self.playback.skip_last_delta_secs = delta;
        self.playback.skip_linger_secs = if (keep_linger) SKIP_LINGER_SECS else 0.0;
        var buf: [64]u8 = undefined;
        const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.2},\"relative\":false}}", .{target}) catch return;
        self.pushCommand(cmd);
    }

    pub fn osdControlAvailable(self: *const AppState, control: types.OsdControl) bool {
        return switch (control) {
            .chapters => self.chaptersUsable(),
            .watching => self.household.available(),
            else => true,
        };
    }

    /// Control-row pills in visual order, independent of the stable shell pointer IDs.
    pub fn osdControlOrder(self: *const AppState, buf: *[types.OsdControl.count - 1]types.OsdControl) []const types.OsdControl {
        var n: usize = 0;
        for ([_]types.OsdControl{ .play_pause, .subtitles, .audio, .chapters, .sources, .watching, .stop }) |c| {
            if (!self.osdControlAvailable(c)) continue;
            buf[n] = c;
            n += 1;
        }
        return buf[0..n];
    }

    fn stepOsdControl(self: *AppState, dir: i8) void {
        var buf: [types.OsdControl.count - 1]types.OsdControl = undefined;
        const order = self.osdControlOrder(&buf);
        // A Chapters pill that vanished (chapters cleared) steps from where Audio sits.
        const cur: types.OsdControl = if (self.playback.osd_control == .chapters and !self.chaptersUsable()) .audio else self.playback.osd_control;
        var idx: usize = 0;
        for (order, 0..) |c, i| {
            if (c == cur) idx = i;
        }
        if (dir < 0 and idx > 0) idx -= 1;
        if (dir > 0 and idx + 1 < order.len) idx += 1;
        self.playback.osd_control = order[idx];
    }

    fn handlePlaybackOsdDpad(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        if (action == .back) {
            if (self.isOsdVisible()) {
                self.dismissOsd();
            } else if (self.seg_back_retire_guard_secs > 0.0) {
                // Brief 0.6s post-retire guard so a late dismiss right as Skip Intro fades never stops playback.
                self.seg_back_retire_guard_secs = 0.0;
            } else {
                self.stopPlayback();
            }
            return;
        }
        const was_visible = self.isOsdVisible();
        // Bare video + Up opens the right-edge Projectionist Rail directly (Subtitles/Audio/Style)
        // without waking the bottom OSD. While the OSD is visible on the scrub bar, Up dismisses
        // the overlay back to bare video (fresh press only, so holding Up never strobes or overshoots).
        if (!was_visible and action == .up) {
            if (!is_repeat) {
                self.openPlaybackRail(.subtitles);
                self.repeat_latch = .up;
            }
            return;
        }
        if (action == .up and was_visible and self.playback.osd_control == .scrub) {
            if (!is_repeat) {
                self.dismissOsd();
                self.repeat_latch = .up;
            }
            return;
        }
        self.wakeOsd();
        // Bare video + Down wakes Tier 1 OSD on the progress/scrub bar so focus descends in visual
        // top-to-bottom order: Scrub Bar -> Control Pills -> Bottom Episode Tray.
        if (!was_visible and action == .down) {
            self.playback.osd_control = .scrub;
            self.syncCaptionSafeRect();
            self.syncPlaybackOverlayState();
            return;
        }
        switch (action) {
            .play_pause => {
                self.commitPendingSkip(false);
                self.playback.paused = !self.playback.paused;
                self.pushCommand("{\"cmd\":\"playback_toggle\"}");
            },
            .left => {
                if (self.playback.osd_control == .scrub) {
                    if (is_repeat) self.applyHoldScrub(-1) else self.applyTapSkip(-1);
                } else {
                    self.stepOsdControl(-1);
                }
            },
            .right => {
                if (self.playback.osd_control == .scrub) {
                    if (is_repeat) self.applyHoldScrub(1) else self.applyTapSkip(1);
                } else {
                    self.stepOsdControl(1);
                }
            },
            .down => {
                self.commitPendingSkip(false);
                if (self.playback.osd_control == .scrub) {
                    self.playback.osd_control = .play_pause;
                } else if (self.playback_queue.active()) {
                    self.openEpisodeTray();
                    return;
                }
            },
            .up => {
                if (self.playback.osd_control != .scrub) self.playback.osd_control = .scrub;
            },
            .select => {
                self.commitPendingSkip(false);
                switch (self.playback.osd_control) {
                    .scrub, .play_pause => {
                        self.playback.paused = !self.playback.paused;
                        self.pushCommand("{\"cmd\":\"playback_toggle\"}");
                    },
                    .subtitles => self.openPlaybackRail(.subtitles),
                    .audio => self.openPlaybackRail(.audio),
                    .chapters => self.openChapterRail(),
                    .sources => self.openSourcePickerForPlayback(),
                    .watching => if (!is_repeat) self.openProfiles(),
                    .stop => self.stopPlayback(),
                }
            },
            .long_select => {
                self.commitPendingSkip(false);
                self.openSourcePickerForPlayback();
            },
            else => {},
        }
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    fn handleUpNextDpad(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        switch (action) {
            .select => {
                // Brief 0.6s grace guard so pressing OK to pause right as credits roll never skips accidentally.
                if (self.up_next_visible_secs < UP_NEXT_OK_GUARD_SECS) {
                    if (self.up_next_countdown_active) {
                        self.up_next_countdown_cancelled = true;
                    }
                    self.resetUpNextCountdown(false);
                    self.focus_zone = .playback_osd;
                    self.handlePlaybackOsdDpad(.select, false);
                    return;
                }
                const q = if (self.playback_queue.payload) |*p| p else {
                    self.focus_zone = .playback_osd;
                    return;
                };
                if (q.next_episode) |*nxt| {
                    var sid_buf: [64]u8 = undefined;
                    const sid = sid_buf[0..copyClipped(&sid_buf, q.series_id)];
                    const ns = nxt.season;
                    const ne = nxt.episode;
                    self.up_next_dismissed = true;
                    self.up_next_countdown_active = false;
                    self.up_next_countdown_emitted = true;
                    self.up_next_tween.snap(false);
                    self.up_next_visible_secs = 0.0;
                    self.focus_zone = .playback_osd;
                    self.emitPlayNextEpisode(sid, ns, ne, true, true, false, true, nxt.host());
                    self.syncCaptionSafeRect();
                    self.syncPlaybackOverlayState();
                } else {
                    self.focus_zone = .playback_osd;
                }
            },
            .back => {
                self.up_next_dismissed = true;
                self.up_next_countdown_cancelled = true;
                self.resetUpNextCountdown(false);
                self.up_next_tween.open = false;
                self.up_next_visible_secs = 0.0;
                self.focus_zone = .playback_osd;
                self.syncCaptionSafeRect();
                self.syncPlaybackOverlayState();
            },
            .down => {
                // Consistent 3-step Down ladder: first Down wakes Tier 1 OSD on scrub bar,
                // second Down moves to control pills, third Down opens Episode Tray.
                self.focus_zone = .playback_osd;
                self.playback.osd_control = .scrub;
                self.wakeOsd();
                self.syncCaptionSafeRect();
                self.syncPlaybackOverlayState();
            },
            .left, .right, .up, .play_pause => {
                if (self.up_next_countdown_active) {
                    self.up_next_countdown_cancelled = true;
                }
                self.resetUpNextCountdown(false);
                self.focus_zone = .playback_osd;
                self.handlePlaybackOsdDpad(action, is_repeat);
            },
            .long_select => {
                if (self.up_next_countdown_active) {
                    self.up_next_countdown_cancelled = true;
                }
                self.resetUpNextCountdown(false);
                self.openSourcePickerForPlayback();
            },
            else => {},
        }
    }

    fn handleSkipSegmentDpad(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        switch (action) {
            .select => {
                if (self.seg_undo_active) {
                    if (self.seg_undo_visible_secs < UP_NEXT_OK_GUARD_SECS) {
                        self.hideSkipOverlaysSoft();
                        self.handlePlaybackOsdDpad(.select, false);
                        return;
                    }
                    self.undoAutoSkip();
                    return;
                }
                if (self.seg_pill_visible_secs < UP_NEXT_OK_GUARD_SECS) {
                    self.hideSkipOverlaysSoft();
                    self.handlePlaybackOsdDpad(.select, false);
                    return;
                }
                if (self.activeSkipSegment(false)) |seg| {
                    self.executeSkipSegment(seg, false);
                } else {
                    self.focus_zone = .playback_osd;
                }
            },
            .back => {
                if (self.seg_undo_active) {
                    self.seg_undo_active = false;
                    self.seg_undo_kind = null;
                    self.seg_undo_remaining_secs = 0.0;
                    self.seg_undo_visible_secs = 0.0;
                    self.seg_undo_tween.open = false;
                } else {
                    if (self.seg_pill_kind) |k| {
                        self.seg_consumed_mask |= k.bit();
                    }
                    self.seg_pill_tween.open = false;
                    self.seg_pill_visible_secs = 0.0;
                    self.seg_pill_shown_secs = 0.0;
                }
                self.focus_zone = .playback_osd;
                self.syncPlaybackOverlayState();
            },
            .down => {
                // Consistent 3-step Down ladder (PR #35): first Down wakes Tier 1 OSD on scrub bar.
                self.hideSkipOverlaysSoft();
                self.playback.osd_control = .scrub;
                self.wakeOsd();
                self.syncCaptionSafeRect();
                self.syncPlaybackOverlayState();
            },
            .left, .right, .up, .play_pause => {
                if (action == .left or action == .right) {
                    if (self.seg_undo_active) {
                        self.seg_undo_active = false;
                        self.seg_undo_kind = null;
                        self.seg_undo_remaining_secs = 0.0;
                        self.seg_undo_tween.snap(false);
                    }
                }
                self.hideSkipOverlaysSoft();
                self.handlePlaybackOsdDpad(action, is_repeat);
            },
            .long_select => {
                self.hideSkipOverlaysSoft();
                self.openSourcePickerForPlayback();
            },
            else => {},
        }
    }

    fn selectTraySeason(self: *AppState, q: *const types.PlaybackQueuePayload, idx: usize) void {
        const tray = &self.episode_tray;
        tray.season_idx = idx;
        const want = q.seasons[idx].season_number;
        // Returning to the loaded rows supersedes a request without another fetch.
        const pending: ?u16 = if (want == q.loaded_season) null else want;
        if (tray.loading_season == pending) return;
        tray.loading_season = pending;
        tray.loading_secs = 0;
        if (pending) |season| self.emitLoadPlaybackSeason(q.series_id, season);
    }

    fn handleEpisodeTrayDpad(self: *AppState, action: types.DpadAction) void {
        const q = if (self.playback_queue.payload) |*p| p else {
            self.closeEpisodeTrayEx(false);
            return;
        };
        if (action == .back) {
            self.closeEpisodeTrayEx(false);
            return;
        }
        if (action == .play_pause and self.playback.active) {
            self.playback.paused = !self.playback.paused;
            self.pushCommand("{\"cmd\":\"playback_toggle\"}");
            return;
        }
        if (self.focus_zone == .playback_tray_seasons) {
            const sn = q.seasons.len;
            switch (action) {
                .left => if (sn > 0 and self.episode_tray.season_idx > 0) {
                    self.selectTraySeason(q, @min(self.episode_tray.season_idx - 1, sn - 1));
                },
                .right => if (self.episode_tray.season_idx + 1 < sn) {
                    self.selectTraySeason(q, self.episode_tray.season_idx + 1);
                },
                .down, .select => {
                    if (sn > 0) self.selectTraySeason(q, @min(self.episode_tray.season_idx, sn - 1));
                    self.focus_zone = .playback_tray_episodes;
                    self.syncTrayCardAnims(false);
                },
                .up => self.closeEpisodeTrayEx(true),
                else => {},
            }
            return;
        }

        const en = q.episodes.len;
        switch (action) {
            .left => if (en > 0 and self.episode_tray.episode_idx > 0) {
                self.episode_tray.episode_idx -= 1;
                self.syncTrayScroll(false);
                self.syncTrayCardAnims(false);
            },
            .right => if (en > 0 and self.episode_tray.episode_idx + 1 < en) {
                self.episode_tray.episode_idx += 1;
                self.syncTrayScroll(false);
                self.syncTrayCardAnims(false);
            },
            .up => if (q.seasons.len > 1) {
                self.focus_zone = .playback_tray_seasons;
                self.syncTrayCardAnims(false);
            } else {
                self.closeEpisodeTrayEx(true);
            },
            .select => {
                if (en == 0 or self.episode_tray.loading_season != null) return;
                const ep = &q.episodes[@min(self.episode_tray.episode_idx, en - 1)];
                if (self.playback.active and ep.unit().eql(q.currentUnit())) {
                    self.closeEpisodeTrayEx(false);
                } else if (ep.progress != null and ep.progress.?.isResumable()) {
                    self.openResumePromptForTrayEpisode(q, ep, ep.progress.?);
                } else {
                    var sid_buf: [64]u8 = undefined;
                    const sid = sid_buf[0..copyClipped(&sid_buf, q.series_id)];
                    const s_num = ep.season;
                    const e_num = ep.episode;
                    self.emitPlayNextEpisode(sid, s_num, e_num, false, true, false, false, ep.host(q.loaded_season));
                    self.post_episode.active = false;
                    self.post_episode.countdown_active = false;
                    self.post_episode.countdown_emitted = false;
                    self.post_episode.tween.snap(false);
                    self.closeEpisodeTrayEx(false);
                    self.syncCaptionSafeRect();
                    self.syncPlaybackOverlayState();
                }
            },
            .long_select => {
                if (en == 0 or self.episode_tray.loading_season != null) return;
                const ep = &q.episodes[@min(self.episode_tray.episode_idx, en - 1)];
                var sid_buf: [64]u8 = undefined;
                const sid = sid_buf[0..copyClipped(&sid_buf, q.series_id)];
                var title_buf: [160]u8 = undefined;
                const show = if (q.show_title.len > 0) q.show_title else ep.title;
                const ep_title = formatPickerTitle(show, ep.season, ep.episode, ep.title, &title_buf);
                var sub_buf: [256]u8 = undefined;
                const sub = episodeSubtitle(&sub_buf, ep, true);
                const is_current = self.playback.active and ep.unit().eql(q.currentUnit());
                var prog = ep.progress;
                if (prog) |*p| {
                    if (p.duration_secs == null) {
                        if (ep.runtime_mins) |rm| p.duration_secs = @as(f64, @floatFromInt(rm)) * 60.0;
                    }
                }
                self.openSourcePickerEx(sid, ep_title, sub, ep.season, ep.episode, prog, is_current, ep.host(q.loaded_season));
            },
            else => {},
        }
    }

    fn handlePostEpisodeDpad(self: *AppState, action: types.DpadAction) void {
        var abuf: [3]PostEpisodeAction = undefined;
        const actions = self.postEpisodeActions(&abuf);
        var cur: usize = 0;
        for (actions, 0..) |act, i| {
            if (act == self.post_episode.action) {
                cur = i;
                break;
            }
        }
        switch (action) {
            .left, .up => {
                self.post_episode.countdown_active = false;
                if (cur > 0) self.post_episode.action = actions[cur - 1];
            },
            .right, .down => {
                self.post_episode.countdown_active = false;
                if (cur + 1 < actions.len) self.post_episode.action = actions[cur + 1];
            },
            .back => {
                if (self.post_episode.countdown_active) {
                    self.post_episode.countdown_active = false;
                } else {
                    self.exitPostEpisode();
                }
            },
            .select => {
                self.post_episode.countdown_active = false;
                switch (actions[cur]) {
                    .play_next => if (self.post_episode.has_next and self.post_episode.series_id_len > 0) {
                        var sid_buf: [64]u8 = undefined;
                        const sid = sid_buf[0..copyClipped(&sid_buf, self.post_episode.seriesId())];
                        self.post_episode.countdown_emitted = true;
                        self.emitPlayNextEpisode(sid, self.post_episode.next_season, self.post_episode.next_episode, true, true, false, true, self.post_episode.next_host);
                    },
                    .episodes => self.openEpisodeTray(),
                    .back_to_show => self.exitPostEpisode(),
                }
            },
            else => {},
        }
    }

    // =========================================================================
    // The Projectionist Rail (right-edge 600px in-playback panel)
    // =========================================================================

    pub fn playbackRailT(self: *const AppState) f32 {
        return self.playback_rail.slide.eased();
    }

    pub fn railPreferredSubCount(self: *const AppState) usize {
        var n: usize = 0;
        for (self.playback.subtitle_tracks) |t| {
            if (t.preferred) n += 1;
        }
        return n;
    }

    pub fn railOtherSubCount(self: *const AppState) usize {
        var n: usize = 0;
        for (self.playback.subtitle_tracks) |t| {
            if (!t.preferred) n += 1;
        }
        return n;
    }

    /// True when `ti` is the active subtitle the brain timed (sub-sync escape row target).
    pub fn railTrackHasSyncRow(self: *const AppState, ti: usize) bool {
        if (!self.playback.sync_timing_available or self.playback.text_disabled) return false;
        if (ti >= self.playback.subtitle_tracks.len) return false;
        const t = self.playback.subtitle_tracks[ti];
        return t.selected;
    }

    pub fn railSubtitleRows(self: *const AppState, buf: *[RAIL_MAX_ROWS]RailSubRow) []const RailSubRow {
        var n: usize = 0;
        const tracks = self.playback.subtitle_tracks;
        const pref_count = self.railPreferredSubCount();
        const other_count = self.railOtherSubCount();
        const Push = struct {
            fn track(app: *const AppState, out: *[RAIL_MAX_ROWS]RailSubRow, len: *usize, ti: usize) void {
                if (len.* >= RAIL_MAX_ROWS) return;
                out[len.*] = .{ .track = ti };
                len.* += 1;
                if (app.railTrackHasSyncRow(ti) and len.* < RAIL_MAX_ROWS) {
                    out[len.*] = .sync_timing;
                    len.* += 1;
                }
            }
        };

        if (tracks.len > 0) {
            buf[n] = .off;
            n += 1;
            for (tracks, 0..) |t, i| {
                if (t.preferred) Push.track(self, buf, &n, i);
            }
            if (pref_count > 0) {
                if (other_count > 0 and n < RAIL_MAX_ROWS) {
                    buf[n] = .toggle_other;
                    n += 1;
                    if (self.playback_rail.other_langs_expanded) {
                        for (tracks, 0..) |t, i| {
                            if (!t.preferred) Push.track(self, buf, &n, i);
                        }
                    }
                }
            } else {
                // Zero preferred-language tracks (e.g. Chinese-only release): show all languages immediately.
                for (tracks, 0..) |_, i| Push.track(self, buf, &n, i);
            }
            if (self.playback.external_status != .unavailable and n < RAIL_MAX_ROWS) {
                buf[n] = .fetch_external;
                n += 1;
            }
            if (pref_count == 0 and n < RAIL_MAX_ROWS) {
                buf[n] = .switch_source;
                n += 1;
            }
        } else {
            if (self.playback.external_status != .unavailable and n < RAIL_MAX_ROWS) {
                buf[n] = .fetch_external;
                n += 1;
            }
            if (n < RAIL_MAX_ROWS) {
                buf[n] = .switch_source;
                n += 1;
            }
        }
        return buf[0..n];
    }

    pub fn railAudioRowCount(self: *const AppState) usize {
        return self.playback.audio_tracks.len + 1; // +1 for "Switch video source…"
    }

    pub fn railStyleRows(self: *const AppState, buf: *[RAIL_STYLE_MAX_ROWS]RailStyleRow) []const RailStyleRow {
        var n: usize = 0;
        buf[n] = .style;
        n += 1;
        if (self.subtitle_style == .glass) {
            buf[n] = .opacity;
            n += 1;
        }
        buf[n] = .color;
        n += 1;
        buf[n] = .size;
        n += 1;
        buf[n] = .position;
        n += 1;
        buf[n] = .stream_styling;
        n += 1;
        if (self.stream_styling == .velvet) {
            buf[n] = .speaker_sfx;
            n += 1;
        }
        return buf[0..n];
    }

    pub fn railSubtitleStyleStatus(self: *const AppState) SubtitleStyleStatus {
        if (!self.playback.tracks_hydrated and self.playback.subtitle_tracks.len == 0) {
            return .loading;
        }
        if (self.playback.subtitle_tracks.len == 0) {
            return .no_tracks;
        }
        if (self.playback.text_disabled) {
            return .subtitles_off;
        }
        var has_selected = false;
        for (self.playback.subtitle_tracks) |t| {
            if (t.selected) {
                has_selected = true;
                break;
            }
        }
        if (!has_selected) return .subtitles_off;
        if (self.playback.active_is_bitmap) return .bitmap_limited;
        return .live_text;
    }

    /// Format tag (`"PGS"`, `"DVB"`, `"ASS"`, `"SRT"`, etc.) of the currently active subtitle track, or `""`.
    pub fn railActiveSubtitleFormat(self: *const AppState) []const u8 {
        if (self.playback.text_disabled) return "";
        for (self.playback.subtitle_tracks) |t| {
            if (t.selected) return t.format;
        }
        return "";
    }

    /// True when changing [row] visibly updates the currently active subtitle track on screen.
    pub fn railStyleRowAppliesLive(self: *const AppState, row: RailStyleRow) bool {
        return switch (self.railSubtitleStyleStatus()) {
            .live_text => true,
            .bitmap_limited => row == .position or row == .stream_styling,
            .loading, .subtitles_off, .no_tracks => false,
        };
    }

    fn railNeedsOtherLangsExpanded(self: *const AppState) bool {
        for (self.playback.subtitle_tracks) |t| {
            if (t.selected and !t.preferred) return true;
        }
        return self.railPreferredSubCount() == 0 and self.playback.subtitle_tracks.len > 0;
    }

    pub fn openPlaybackRail(self: *AppState, tab: types.PlaybackRailTab) void {
        self.openPlaybackRailEx(tab, false);
    }

    /// Chapters list: the Projectionist Rail variant, opened focused on the current chapter.
    pub fn openChapterRail(self: *AppState) void {
        if (!self.playback.active or !self.chaptersUsable()) return;
        self.openPlaybackRailEx(.subtitles, true);
    }

    fn openPlaybackRailEx(self: *AppState, tab: types.PlaybackRailTab, chapter_list: bool) void {
        self.commitPendingSkip(false);
        self.playback_rail.chapters = chapter_list;
        if (self.episode_tray.open) self.closeEpisodeTrayEx(false);
        self.up_next_tween.open = false;
        self.up_next_visible_secs = 0.0;
        self.hideSkipOverlaysSoft();
        if (self.up_next_countdown_active) {
            self.up_next_countdown_cancelled = true;
        }
        self.resetUpNextCountdown(false);
        self.playback_rail.open = true;
        self.playback_rail.tab = tab;
        self.playback_rail.slide.set(true, self.reduced_motion);
        // Hide bottom OSD so the movie stays clean while the right rail is open.
        self.playback.osd_timer = 0.0;
        self.osd_dismissed_by_back = true;
        self.seg_retired_mask = 0;
        self.osd_alpha.setTarget(0.0, self.reduced_motion);
        self.focus_zone = .playback_rail_list;

        // Auto-expand Other languages if the active track lives there or if no preferred track exists.
        self.playback_rail.other_langs_expanded = self.railNeedsOtherLangsExpanded();

        self.playback_rail.scroll_y.target = 0.0;
        self.focusActiveRailRow();
        self.playback_rail.scroll_y.snap(self.playback_rail.scroll_y.target);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    pub fn setPlaybackRailTab(self: *AppState, tab: types.PlaybackRailTab) void {
        if (self.playback_rail.tab == tab) return;
        self.playback_rail.tab = tab;
        if (tab == .subtitles and self.railNeedsOtherLangsExpanded()) {
            self.playback_rail.other_langs_expanded = true;
        }
        self.playback_rail.scroll_y.target = 0.0;
        self.focusActiveRailRow();
        self.playback_rail.scroll_y.snap(self.playback_rail.scroll_y.target);
    }

    pub fn closePlaybackRail(self: *AppState) void {
        if (!self.playback_rail.open) return;
        self.playback_rail.open = false;
        self.playback_rail.slide.set(false, self.reduced_motion);
        self.playback.osd_control = .scrub;
        self.playback.osd_timer = 0.0;
        self.osd_alpha.setTarget(0.0, self.reduced_motion);
        if (self.playback.active) {
            self.focus_zone = .playback_osd;
            self.syncUpNextVisibility(false);
        }
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    fn focusActiveRailRow(self: *AppState) void {
        if (self.playback_rail.chapters) {
            self.playback_rail.selected_idx = self.currentChapterIndex();
            self.updatePlaybackRailScroll();
            return;
        }
        switch (self.playback_rail.tab) {
            .subtitles => {
                var rows_buf: [RAIL_MAX_ROWS]RailSubRow = undefined;
                const rows = self.railSubtitleRows(&rows_buf);
                self.playback_rail.selected_idx = 0;
                if (!self.playback.text_disabled) {
                    for (rows, 0..) |row, idx| {
                        switch (row) {
                            .track => |ti| {
                                if (self.playback.subtitle_tracks[ti].selected) {
                                    self.playback_rail.selected_idx = idx;
                                    break;
                                }
                            },
                            else => {},
                        }
                    }
                }
            },
            .audio => {
                self.playback_rail.selected_idx = 0;
                for (self.playback.audio_tracks, 0..) |t, i| {
                    if (t.selected) {
                        self.playback_rail.selected_idx = i;
                        break;
                    }
                }
            },
            .style => {
                self.playback_rail.selected_idx = 0;
            },
            .picture => {
                self.playback_rail.selected_idx = if (self.playback.video_fit == .fill) 1 else 0;
            },
        }
        self.updatePlaybackRailScroll();
    }

    pub fn railCurrentRowCount(self: *const AppState) usize {
        if (self.playback_rail.chapters) return self.playback_info.chapters.len;
        return switch (self.playback_rail.tab) {
            .subtitles => blk: {
                var buf: [RAIL_MAX_ROWS]RailSubRow = undefined;
                break :blk self.railSubtitleRows(&buf).len;
            },
            .audio => self.railAudioRowCount(),
            .style => blk: {
                var buf: [RAIL_STYLE_MAX_ROWS]RailStyleRow = undefined;
                break :blk self.railStyleRows(&buf).len;
            },
            .picture => 2,
        };
    }

    fn clampPlaybackRailSelection(self: *AppState) void {
        const count = self.railCurrentRowCount();
        if (count == 0) {
            self.playback_rail.selected_idx = 0;
        } else if (self.playback_rail.selected_idx >= count) {
            self.playback_rail.selected_idx = count - 1;
        }
        self.updatePlaybackRailScroll();
    }

    fn updatePlaybackRailScroll(self: *AppState) void {
        const count = self.railCurrentRowCount();
        if (count == 0) {
            self.playback_rail.scroll_y.setTarget(0.0, self.reduced_motion);
            return;
        }
        const idx = @min(self.playback_rail.selected_idx, count - 1);
        const window: f32 = if (self.playback_rail.chapters) CHAPTER_RAIL_LIST_HEIGHT else RAIL_LIST_HEIGHT;
        const total_h = @as(f32, @floatFromInt(count)) * RAIL_ROW_PITCH + 88.0;
        const max_scroll = @max(0.0, total_h - window);
        const row_top = @as(f32, @floatFromInt(idx)) * RAIL_ROW_PITCH;
        const row_bot = row_top + RAIL_ROW_H + 36.0;
        var target = self.playback_rail.scroll_y.target;
        if (row_top < target) target = row_top;
        if (row_bot > target + window) target = row_bot - window;
        self.playback_rail.scroll_y.setTarget(std.math.clamp(target, 0.0, max_scroll), self.reduced_motion);
    }

    /// Leaves the chapters list for the awake OSD: back on the Chapters pill (no seek) or, after a
    /// jump, on the scrub bar.
    fn closeChapterRail(self: *AppState, control: types.OsdControl) void {
        self.playback_rail.open = false;
        self.playback_rail.slide.set(false, self.reduced_motion);
        self.focus_zone = .playback_osd;
        self.playback.osd_control = control;
        self.wakeOsd();
        self.syncUpNextVisibility(false);
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    fn handleChapterRailDpad(self: *AppState, action: types.DpadAction) void {
        const count = self.playback_info.chapters.len;
        switch (action) {
            .back, .left => {
                self.closeChapterRail(if (self.chaptersUsable()) .chapters else .scrub);
                if (action == .left) self.repeat_latch = .left;
            },
            .up => {
                if (self.playback_rail.selected_idx > 0) {
                    self.playback_rail.selected_idx -= 1;
                    self.updatePlaybackRailScroll();
                }
            },
            .down => {
                if (count > 0 and self.playback_rail.selected_idx + 1 < count) {
                    self.playback_rail.selected_idx += 1;
                    self.updatePlaybackRailScroll();
                }
            },
            .select => {
                if (self.playback_rail.selected_idx >= count) return;
                const target = self.playback.clampPos(self.playback_info.chapters[self.playback_rail.selected_idx].start_secs);
                self.closeChapterRail(.scrub);
                self.emitAbsoluteSeek3(target, null);
                self.rearmSegmentsOnUserSeek(target);
                self.syncPlaybackOverlayState();
            },
            .play_pause => {
                self.playback.paused = !self.playback.paused;
                self.pushCommand("{\"cmd\":\"playback_toggle\"}");
            },
            else => {},
        }
    }

    fn handlePlaybackRailDpad(self: *AppState, action: types.DpadAction) void {
        if (self.playback_rail.chapters) {
            self.handleChapterRailDpad(action);
            return;
        }
        if (action == .back) {
            self.closePlaybackRail();
            return;
        }
        if (action == .play_pause) {
            self.playback.paused = !self.playback.paused;
            self.pushCommand("{\"cmd\":\"playback_toggle\"}");
            return;
        }
        if (action == .left) {
            var idx = @backingInt(self.playback_rail.tab);
            while (idx > 0) {
                idx -= 1;
                const prev: types.PlaybackRailTab = @fromBackingInt(@intCast(idx));
                if (self.railTabAvailable(prev)) {
                    self.setPlaybackRailTab(prev);
                    return;
                }
            }
            self.closePlaybackRail();
            self.repeat_latch = .left;
            return;
        }
        if (action == .right) {
            var idx = @backingInt(self.playback_rail.tab) + 1;
            while (idx < types.PlaybackRailTab.count) : (idx += 1) {
                const nxt: types.PlaybackRailTab = @fromBackingInt(@intCast(idx));
                if (self.railTabAvailable(nxt)) {
                    self.setPlaybackRailTab(nxt);
                    return;
                }
            }
            return;
        }

        if (self.focus_zone == .playback_rail_tabs) {
            switch (action) {
                .down, .select => {
                    self.focus_zone = .playback_rail_list;
                    self.clampPlaybackRailSelection();
                },
                else => {},
            }
            return;
        }

        // Inside `.playback_rail_list`
        const count = self.railCurrentRowCount();
        switch (action) {
            .up => {
                if (self.playback_rail.selected_idx > 0) {
                    self.playback_rail.selected_idx -= 1;
                    self.updatePlaybackRailScroll();
                } else {
                    self.focus_zone = .playback_rail_tabs;
                }
            },
            .down => {
                if (count > 0 and self.playback_rail.selected_idx + 1 < count) {
                    self.playback_rail.selected_idx += 1;
                    self.updatePlaybackRailScroll();
                }
            },
            .select => self.activatePlaybackRailRow(),
            .long_select => {
                self.closePlaybackRail();
                self.openSourcePickerForPlayback();
            },
            else => {},
        }
    }

    fn activatePlaybackRailRow(self: *AppState) void {
        switch (self.playback_rail.tab) {
            .subtitles => {
                var buf: [RAIL_MAX_ROWS]RailSubRow = undefined;
                const rows = self.railSubtitleRows(&buf);
                if (self.playback_rail.selected_idx >= rows.len) return;
                switch (rows[self.playback_rail.selected_idx]) {
                    .off => {
                        self.playback.text_disabled = true;
                        self.playback.active_is_bitmap = false;
                        for (self.playback.subtitle_tracks) |*t| t.selected = false;
                        self.playback.setSubtitleLabel("Off");
                        self.emitSelectSubtitle("off");
                        // Nobody needs to audition "no subtitles": auto-close immediately.
                        self.closePlaybackRail();
                    },
                    .track => |ti| {
                        const track = &self.playback.subtitle_tracks[ti];
                        if (track.selected and !self.playback.text_disabled) {
                            // Already active: OK confirms & closes the rail.
                            self.closePlaybackRail();
                            return;
                        }
                        self.playback.text_disabled = false;
                        self.playback.active_is_bitmap = track.is_bitmap;
                        for (self.playback.subtitle_tracks, 0..) |*t, idx| {
                            t.selected = (idx == ti);
                        }
                        self.playback.setSubtitleLabel(track.label);
                        self.emitSelectSubtitle(track.id);
                        // Keep Rail open so the viewer sees live captions on the unobstructed left stage.
                    },
                    .toggle_other => {
                        self.playback_rail.other_langs_expanded = !self.playback_rail.other_langs_expanded;
                        self.clampPlaybackRailSelection();
                    },
                    .fetch_external => {
                        if (self.playback.external_status != .loading) {
                            self.playback.external_status = .loading;
                            self.playback.setExternalMessage("Searching online subtitles…");
                            self.pushCommand("{\"cmd\":\"fetch_external_subtitles\"}");
                        }
                    },
                    .switch_source => {
                        self.closePlaybackRail();
                        self.openSourcePickerForPlayback();
                    },
                    .sync_timing => {
                        // Live toggle; the rail stays open and the shell re-pushes tracks JSON.
                        const want_original = !self.playback.sync_timing_original;
                        self.playback.sync_timing_original = want_original;
                        self.pushCommand(if (want_original)
                            "{\"cmd\":\"subtitle_timing\",\"original\":true}"
                        else
                            "{\"cmd\":\"subtitle_timing\",\"original\":false}");
                    },
                }
            },
            .audio => {
                const idx = self.playback_rail.selected_idx;
                if (idx >= self.playback.audio_tracks.len) {
                    self.closePlaybackRail();
                    self.openSourcePickerForPlayback();
                    return;
                }
                const track = &self.playback.audio_tracks[idx];
                if (track.selected) {
                    self.closePlaybackRail();
                    return;
                }
                for (self.playback.audio_tracks, 0..) |*t, i| {
                    t.selected = (i == idx);
                }
                if (track.codec.len > 0) {
                    var label_buf: [96]u8 = undefined;
                    const combined = std.fmt.bufPrint(&label_buf, "{s} · {s}", .{ track.label, track.codec }) catch track.label;
                    self.playback.setAudioLabel(combined);
                } else {
                    self.playback.setAudioLabel(track.label);
                }
                self.emitSelectAudio(track.id);
            },
            .style => self.activateRailStyleRow(),
            .picture => {
                const fit: types.VideoFit = if (self.playback_rail.selected_idx == 1) .fill else .fit;
                if (fit == self.playback.video_fit) {
                    // Already showing: OK confirms & closes, like a selected track.
                    self.closePlaybackRail();
                    return;
                }
                // Stays open so the viewer sees the picture change on the stage.
                self.setVideoFit(fit);
            },
        }
    }

    fn activateRailStyleRow(self: *AppState) void {
        var buf: [RAIL_STYLE_MAX_ROWS]RailStyleRow = undefined;
        const rows = self.railStyleRows(&buf);
        if (self.playback_rail.selected_idx >= rows.len) return;
        switch (rows[self.playback_rail.selected_idx]) {
            .style => self.subtitle_style = self.subtitle_style.next(),
            .opacity => self.subtitle_opacity = self.subtitle_opacity.next(),
            .color => self.subtitle_color = self.subtitle_color.next(),
            .size => self.subtitle_size = self.subtitle_size.next(),
            .position => self.subtitle_position = self.subtitle_position.next(),
            .stream_styling => self.stream_styling = self.stream_styling.next(),
            .speaker_sfx => self.speaker_sfx_styling = !self.speaker_sfx_styling,
        }
        self.emitSubtitleSettings();
        self.clampPlaybackRailSelection();
        self.syncCaptionSafeRect();
    }

    fn emitSelectSubtitle(self: *AppState, id: []const u8) void {
        var buf: [256]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"select_subtitle\",\"id\":") catch return;
        std.json.Stringify.encodeJsonString(id, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn emitSelectAudio(self: *AppState, id: []const u8) void {
        var buf: [256]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"select_audio\",\"id\":") catch return;
        std.json.Stringify.encodeJsonString(id, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    pub fn lastPlayMediaId(self: *const AppState) []const u8 {
        return self.last_play_media_buf[0..self.last_play_media_len];
    }

    fn pickerTag(buf: []u8, season: u16, episode: u16, title: []const u8) []const u8 {
        if (season == 0) return types.unitBadge(buf, "", season, episode, title);
        if (types.titleHasNumber(season, episode, title)) return types.unitTag(buf, season, episode, title);
        return std.fmt.bufPrint(buf, "S{d} E{d}", .{ season, episode }) catch "";
    }

    fn episodeSubtitle(buf: []u8, ep: *const types.EpisodeItem, comptime compact: bool) []const u8 {
        const formatTag = if (compact) pickerTag else types.unitTag;
        if (types.titleHasNumber(ep.season, ep.episode, ep.title)) {
            const n = types.utf8FloorLen(ep.title, buf.len);
            @memcpy(buf[0..n], ep.title[0..n]);
            return buf[0..n];
        }
        if (ep.title.len == 0) return formatTag(buf, ep.season, ep.episode, "");
        var tag_buf: [32]u8 = undefined;
        const tag = formatTag(&tag_buf, ep.season, ep.episode, "");
        return std.fmt.bufPrint(buf, "{s}  ·  {s}", .{ tag, ep.title }) catch formatTag(buf, ep.season, ep.episode, "");
    }

    fn formatPickerTitle(base: []const u8, season: ?u16, episode: ?u16, episode_title: []const u8, buf: *[160]u8) []const u8 {
        if (season) |s| {
            if (episode) |e| {
                if (base.len > 0 and std.mem.find(u8, base, " · S") == null) {
                    var tag_buf: [32]u8 = undefined;
                    return std.fmt.bufPrint(buf, "{s} · {s}", .{ base, pickerTag(&tag_buf, s, e, episode_title) }) catch base[0..types.utf8FloorLen(base, buf.len)];
                }
            }
        }
        const n = types.utf8FloorLen(base, buf.len);
        @memcpy(buf[0..n], base[0..n]);
        return buf[0..n];
    }

    /// OSD "Sources": resolve for the session that is actually playing (title/episode started from the
    /// phone or a different season than the browse focus), falling back to the context item.
    fn openSourcePickerForPlayback(self: *AppState) void {
        if (self.playback_queue.payload) |*q| {
            if (q.active and q.series_id.len > 0) {
                var mbuf: [64]u8 = undefined;
                const sid = mbuf[0..copyClipped(&mbuf, q.series_id)];
                const base_title = if (q.show_title.len > 0) q.show_title else if (self.playback.title().len > 0) self.playback.title() else q.episode_title;
                var tbuf: [160]u8 = undefined;
                const ep_title = formatPickerTitle(base_title, q.current_season, q.current_episode, q.episode_title, &tbuf);
                self.openSourcePickerEx(sid, ep_title, "", q.current_season, q.current_episode, null, true, .{
                    .display_season = if (q.current_season == 0) q.container_season else null,
                    .work_id = q.current_work_id,
                });
                return;
            }
        }
        if (self.last_play_media_len > 0) {
            const raw_title = if (self.playback.title().len > 0) self.playback.title() else self.lastPlayMediaId();
            var tbuf: [160]u8 = undefined;
            const t = formatPickerTitle(raw_title, self.last_play_season, self.last_play_episode, "", &tbuf);
            var mbuf: [96]u8 = undefined;
            const m = mbuf[0..self.last_play_media_len];
            @memcpy(m, self.lastPlayMediaId());
            self.openSourcePickerEx(m, t, "", self.last_play_season, self.last_play_episode, null, true, self.last_play_host);
            return;
        }
        if (self.playback.active) {
            // Playback started outside the engine (e.g. phone remote on fresh boot): open using the
            // playing title, never an unrelated browse card, and let Kotlin's reply supply the exact target.
            const raw_title = if (self.playback.title().len > 0) self.playback.title() else "Current playback";
            var tbuf: [160]u8 = undefined;
            const t = formatPickerTitle(raw_title, null, null, "", &tbuf);
            const fallback_id = if (self.contextItem()) |item| item.id else "playing";
            var mbuf: [96]u8 = undefined;
            const mn = @min(fallback_id.len, mbuf.len);
            @memcpy(mbuf[0..mn], fallback_id[0..mn]);
            self.openSourcePickerEx(mbuf[0..mn], t, "", null, null, null, true, .{});
            return;
        }
        if (self.contextItem()) |item| self.openSourcePickerFor(item);
    }

    pub fn openSourcePickerFor(self: *AppState, item: *const types.MediaItem) void {
        var season: ?u16 = null;
        var episode: ?u16 = null;
        var prog = item.progress;
        if (prog) |*p| {
            season = p.season;
            episode = p.episode;
            if (p.duration_secs == null) {
                if (item.runtime_mins) |rm| p.duration_secs = @as(f64, @floatFromInt(rm)) * 60.0;
            }
        }
        if (item.up_next) |next| {
            season = next.season;
            episode = next.episode;
            if (!item.resumesOnPlay()) prog = null;
        }
        var tbuf: [160]u8 = undefined;
        const title = formatPickerTitle(item.title, season, episode, "", &tbuf);
        var sbuf: [64]u8 = undefined;
        const subtitle = if (season != null and episode != null)
            pickerTag(&sbuf, season.?, episode.?, "")
        else
            "";
        self.openSourcePickerEx(item.id, title, subtitle, season, episode, prog, false, if (item.up_next) |next| next.host() else .{});
        self.source_picker.newly_ready_episode = item.newly_ready_episode;
    }

    pub fn openSourcePicker(self: *AppState, media_id: []const u8, title: []const u8, season: ?u16, episode: ?u16) void {
        self.openSourcePickerEx(media_id, title, "", season, episode, null, false, .{});
    }

    fn openSourcePickerEx(
        self: *AppState,
        media_id: []const u8,
        title: []const u8,
        subtitle: []const u8,
        season: ?u16,
        episode: ?u16,
        progress: ?types.WatchProgress,
        is_playback_switch: bool,
        host: types.EpisodeHost,
    ) void {
        if (self.resume_prompt.open) self.closeResumePrompt();
        if (!self.source_picker.open) self.source_picker.return_zone = self.focus_zone;
        const req_id = self.source_picker.nextRequestId();
        self.source_picker.open = true;
        self.source_picker.loading = true;
        self.source_picker.load_failed = false;
        self.source_picker.dismissed_pending = false;
        self.source_picker.pending_request_id = req_id;
        self.source_picker.resolve_id = null;
        self.source_picker.season = season;
        self.source_picker.episode = episode;
        self.source_picker.host = host;
        self.source_picker.progress = progress;
        self.source_picker.newly_ready_episode = false;
        self.source_picker.is_playback_switch = is_playback_switch;
        self.source_picker.skip_resume_prompt = false;
        self.source_picker.start_fresh = false;
        self.source_picker.cue_lamp.snap(if (self.source_picker.hasInlineCue()) self.source_picker.progressFraction() else 0.0);
        self.source_picker.selected_idx = 0;
        self.source_picker.resetPrintDwell(true);
        self.source_picker.scroll_y.snap(0.0);
        if (self.source_picker.response) |*old| old.deinit(self.allocator);
        self.source_picker.response = null;
        self.source_picker.setTargetMedia(media_id, title);
        self.source_picker.setSubtitle(subtitle);
        self.source_picker.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.focus_zone = .source_picker;
        self.syncCaptionSafeRect();

        var buf: [512]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"fetch_streams\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        if (season) |s| w.print(",\"season\":{d}", .{s}) catch return;
        if (episode) |e| w.print(",\"episode\":{d}", .{e}) catch return;
        writeHost(w, host) catch return;
        if (season != null and self.seasonIsSpineContext(media_id)) w.writeAll(",\"season_is_spine\":true") catch return;
        w.print(",\"request_id\":{d}}}", .{req_id}) catch return;
        self.pushCommand(fbs.buffered());
    }

    pub fn closeSourcePicker(self: *AppState) void {
        const was_open = self.source_picker.open;
        // Back while still resolving: remember to drop a legacy late reply instead of reopening,
        // and revoke the active request_id so correlated late replies are ignored too.
        if (was_open and self.source_picker.loading) self.source_picker.dismissed_pending = true;
        self.source_picker.open = false;
        self.source_picker.loading = false;
        self.source_picker.pending_request_id = 0;
        self.source_picker.resolve_id = null;
        self.source_picker.overlay_alpha.setTarget(0.0, self.reduced_motion);
        if (self.episode_tray.open) {
            self.focus_zone = .playback_tray_episodes;
        } else if (self.playback.active) {
            self.focus_zone = .playback_osd;
        } else if (self.post_episode.active) {
            self.focus_zone = .post_episode_actions;
        } else if (was_open) {
            self.restoreScreenFocus(self.source_picker.return_zone);
        }
        self.syncCaptionSafeRect();
    }

    fn updateSourcePickerScroll(self: *AppState) void {
        // Focus moved to another row: the Print slot empties (100 ms out) and waits for a new dwell.
        self.source_picker.resetPrintDwell(self.reduced_motion);
        const visible_rows: usize = 5;
        if (self.source_picker.selected_idx >= visible_rows) {
            const scroll = @as(f32, @floatFromInt(self.source_picker.selected_idx - visible_rows + 1)) * SOURCE_ROW_PITCH;
            self.source_picker.scroll_y.setTarget(scroll, self.reduced_motion);
        } else {
            self.source_picker.scroll_y.setTarget(0.0, self.reduced_motion);
        }
    }

    pub fn onFocusedCardMoved(self: *AppState) void {
        self.stopTrailerIfActive();
        self.trailer_dwell_secs = 0.0;
        self.trailer_requested_for_focus = false;
        self.focus_dwell_secs = 0.0;
        self.focus_prefetched = false;
        self.focus_dwelling = false;
    }

    fn stopTrailerIfActive(self: *AppState) void {
        if (self.trailer_active or self.trailer_surface_ready) {
            self.trailer_active = false;
            self.trailer_surface_ready = false;
            self.pushCommand("{\"cmd\":\"stop_trailer\"}");
        }
        self.trailer_dwell_secs = 0.0;
        self.trailer_requested_for_focus = false;
    }

    fn clampSelection(self: *AppState) void {
        const count = self.gridCount();
        if (count == 0) {
            self.focused_item_idx = 0;
        } else if (self.focused_item_idx >= count) {
            self.focused_item_idx = count - 1;
        }
    }

    pub fn cardSlot(idx: usize) usize {
        return idx % MAX_CARD_ANIM;
    }

    pub fn syncFocusTargets(self: *AppState, snap: bool) void {
        if (self.screen_mode == .connection_wall) {
            self.syncWallTargets(snap);
            return;
        }
        const in_grid = (self.focus_zone == .content_grid and self.section.isBrowsable()) or
            self.focus_zone == .search_results;
        const count = self.gridCount();
        const focus_slot = cardSlot(self.focused_item_idx);
        const s = snap or self.reduced_motion;
        const landscape = self.isLandscapeMode();

        for (0..MAX_CARD_ANIM) |i| {
            const is_focused = in_grid and count > 0 and i == focus_slot;
            const target_scale: f32 = if (!is_focused) 1.0 else if (landscape) FOCUS_SCALE_LANDSCAPE else FOCUS_SCALE_TARGET;
            const target_lum: f32 = if (is_focused) 1.0 else if (in_grid) UNFOCUSED_DIM else OUT_OF_GRID_DIM;
            const target_halo: f32 = if (is_focused) 1.0 else 0.0;
            self.card_anims[i].scale.setTarget(target_scale, s);
            self.card_anims[i].luminance.setTarget(target_lum, s);
            self.card_anims[i].halo.setTarget(target_halo, s);
        }

        // Scroll so the focused row is always fully framed (one row visible under the hero,
        // the next row peeking below so the wall reads as infinite). Pointer hover keeps the
        // grid stationary so a parked Magic Remote cursor never triggers a scroll feedback loop.
        if (!self.focus_from_pointer) {
            self.grid_scroll_y.setTarget(self.gridScrollTarget(), s);
        }
        self.syncBackdrop(snap);
    }

    pub fn gridRowPitch(self: *const AppState) f32 {
        if (self.section == .search) return SEARCH_ROW_PITCH;
        if (self.isLandscapeMode()) return LANDSCAPE_ROW_PITCH;
        return self.poster_size.rowPitch();
    }

    /// Scroll that frames the focused row (one row under the hero, the next peeking below).
    pub fn gridScrollTarget(self: *const AppState) f32 {
        const count = self.gridCount();
        if (count == 0) return 0.0;
        const cols = self.gridColumns();
        const row = @min(self.focused_item_idx, count - 1) / cols;
        const pitch = self.gridRowPitch();
        if (self.section == .search) return if (row >= 1) @as(f32, @floatFromInt(row - 1)) * pitch else 0.0;
        return @as(f32, @floatFromInt(row)) * pitch;
    }

    /// Largest scroll offset that still shows a row of the current grid.
    pub fn gridMaxScroll(self: *const AppState) f32 {
        const count = self.gridCount();
        if (count == 0) return 0.0;
        const rows = (count + self.gridColumns() - 1) / self.gridColumns();
        return @as(f32, @floatFromInt(rows - 1)) * self.gridRowPitch();
    }

    /// Dataset / tab / screen swap: jump straight to the new target (no stale deep scroll animating
    /// over a shorter grid).
    pub fn snapGridScroll(self: *AppState) void {
        self.grid_scroll_y.snap(self.gridScrollTarget());
    }

    fn setBackdropKey(self: *AppState, next_key: []const u8, next_seed: u32, snap: bool) void {
        if (std.mem.eql(u8, next_key, self.currBackdropKey()) and next_seed == self.curr_backdrop_seed) return;
        @memcpy(self.prev_backdrop_key_buf[0..self.curr_backdrop_key_len], self.curr_backdrop_key_buf[0..self.curr_backdrop_key_len]);
        self.prev_backdrop_key_len = self.curr_backdrop_key_len;
        self.prev_backdrop_seed = self.curr_backdrop_seed;
        const n = @min(next_key.len, self.curr_backdrop_key_buf.len);
        @memcpy(self.curr_backdrop_key_buf[0..n], next_key[0..n]);
        self.curr_backdrop_key_len = n;
        self.curr_backdrop_seed = next_seed;
        if (snap) {
            self.prev_backdrop_key_len = 0;
            self.prev_backdrop_seed = 0;
            self.backdrop_crossfade.snap(1.0);
        } else {
            self.backdrop_crossfade.snap(0.0);
            self.backdrop_crossfade.setTarget(1.0, self.reduced_motion);
        }
    }

    /// Resolves a poster's `focus_rgb` into the active Swatch Book dye, honoring
    /// `adaptive_color` (when off, every screen locks to `default_felt_dye`) and
    /// falling back to `default_felt_dye` for neutral/untinted art.
    pub fn resolveDyeForRgb(self: *const AppState, rgb: [3]u8) dye.DyeId {
        if (!self.adaptive_color) return self.default_felt_dye;
        if (dye.isNeutralRgb(rgb)) return self.default_felt_dye;
        return dye.swatchFor(rgb);
    }

    pub fn setDefaultFeltDye(self: *AppState, id: dye.DyeId, snap: bool) void {
        self.default_felt_dye = id;
        if (!self.adaptive_color) {
            self.playback_dye = id;
        } else if (self.playback.active or self.post_episode.active) {
            self.playback_dye = self.resolveDyeForTitle(self.playback.title());
        } else {
            self.playback_dye = id;
        }
        self.syncBackdrop(snap);
    }

    pub fn setAdaptiveColor(self: *AppState, enabled: bool, snap: bool) void {
        self.adaptive_color = enabled;
        if (!enabled) {
            self.playback_dye = self.default_felt_dye;
        } else if (self.playback.active or self.post_episode.active) {
            self.playback_dye = self.resolveDyeForTitle(self.playback.title());
        } else {
            self.playback_dye = self.default_felt_dye;
        }
        self.syncBackdrop(snap);
    }

    /// Resolves the Swatch Book dye for an active playback title from loaded catalog items,
    /// falling back to `default_felt_dye` when adaptive color is off or the title isn't matched.
    fn resolveDyeForTitle(self: *const AppState, title: []const u8) dye.DyeId {
        if (!self.adaptive_color) return self.default_felt_dye;
        if (title.len == 0) {
            return if (self.heroItem() != null) self.focus_dye.target_id else self.default_felt_dye;
        }
        if (self.detail_item) |*it| {
            if (std.mem.eql(u8, it.title, title)) return self.resolveDyeForRgb(it.palette.focus_rgb);
        }
        if (self.series.item) |*it| {
            if (std.mem.eql(u8, it.title, title)) return self.resolveDyeForRgb(it.palette.focus_rgb);
        }
        if (self.heroItem()) |it| {
            if (std.mem.eql(u8, it.title, title)) return self.resolveDyeForRgb(it.palette.focus_rgb);
        }
        if (self.feed) |*f| {
            for (f.items) |*it| {
                if (std.mem.eql(u8, it.title, title)) return self.resolveDyeForRgb(it.palette.focus_rgb);
            }
        }
        if (self.home) |*h| {
            for (h.rails) |*r| {
                for (r.items) |*it| {
                    if (std.mem.eql(u8, it.title, title)) return self.resolveDyeForRgb(it.palette.focus_rgb);
                }
            }
        }
        return self.default_felt_dye;
    }

    /// Browse, Search, Settings, Drawer, Pairing, and Connection Wall stay anchored in `default_felt_dye`;
    /// title-scoped screens (Detail, Series, Source Picker, Resume, Playback OSD/Rail/UpNext/Slate)
    /// take the active title's Swatch Book dye when `adaptive_color` is enabled, or `default_felt_dye` when off.
    pub fn activeUiDyeId(self: *const AppState) dye.DyeId {
        if (!self.adaptive_color) return self.default_felt_dye;
        if (self.drawer.open or self.pairing.open) return self.default_felt_dye;
        if (self.playback.active or self.post_episode.active or self.house_veil.on or self.episode_tray.open) {
            return self.playback_dye;
        }
        if (self.source_picker.open or self.resume_prompt.open or
            self.screen_mode == .detail or self.screen_mode == .series_detail)
        {
            return self.focus_dye.target_id;
        }
        return self.default_felt_dye;
    }

    fn syncBackdrop(self: *AppState, snap: bool) void {
        if (self.heroItem()) |item| {
            const next_dye = self.resolveDyeForRgb(item.palette.focus_rgb);
            self.focus_neutral = if (self.adaptive_color) dye.isNeutralRgb(item.palette.focus_rgb) else false;
            if (snap) {
                self.palette.snap(item.palette);
                self.focus_dye.snap(next_dye);
                self.ui_dye.snap(self.activeUiDyeId());
            } else {
                self.palette.setTarget(item.palette);
                self.focus_dye.setTarget(next_dye);
                self.ui_dye.setTarget(self.activeUiDyeId());
            }
            const next_key = item.backdrop_path orelse item.landscape_path orelse item.poster_path orelse item.id;
            const next_seed = hashSeed(item.id);
            self.setBackdropKey(next_key, next_seed, snap);
            self.backdrop_section = self.section;
        } else {
            self.focus_neutral = true;
            if (snap) {
                self.palette.snap(types.AdaptivePalette.default);
                self.focus_dye.snap(self.default_felt_dye);
                self.ui_dye.snap(self.default_felt_dye);
            } else {
                self.palette.setTarget(types.AdaptivePalette.default);
                self.focus_dye.setTarget(self.default_felt_dye);
                self.ui_dye.setTarget(self.default_felt_dye);
            }
            // Hold art briefly while waiting for another tab inside the same section,
            // but clear to the bare room on section change, feed failure, or settled empty state.
            if (self.section != self.backdrop_section or !self.browseWaiting()) {
                self.setBackdropKey("", 0, snap);
                self.backdrop_section = self.section;
            }
        }
    }

    pub fn update(self: *AppState, dt_raw: f32) void {
        self.updateWithMotionCap(dt_raw, 0.1);
    }

    pub fn updateWithMotionCap(self: *AppState, dt_raw: f32, max_motion_dt: f32) void {
        const dt = std.math.clamp(dt_raw, 0.0, max_motion_dt);
        // Wall-clock deadlines (countdowns, House Lights, living-room clock) count a hitched
        // or low-rate frame's real elapsed time; animation steps keep `max_motion_dt`.
        const dt_wall = std.math.clamp(dt_raw, 0.0, 1.0);
        if (self.household.pending) {
            self.household.elapsed += dt_wall;
            if (self.household.elapsed >= REQUEST_TIMEOUT_SECS) {
                self.household.pending = false;
                self.household.pin_sent = 0;
                self.household.failed = true;
            }
        }
        self.household.saved_toast_secs = @max(0, self.household.saved_toast_secs - dt_wall);
        self.household.tickCooldown(dt_wall);
        self.elapsed_secs += dt_wall;
        self.clock.advance(dt_wall);

        for (&self.card_anims) |*ca| {
            ca.scale.step(dt, self.reduced_motion);
            ca.luminance.step(dt, self.reduced_motion);
            ca.halo.step(dt, self.reduced_motion);
        }
        self.stepWall(dt);
        self.flushDetailConnectionsRequest();
        self.refreshTonightBudget(false);
        for (&self.episode_expand) |*e| e.step(dt, self.reduced_motion);
        self.episode_scroll_y.step(dt, self.reduced_motion);
        self.collection.scroll_y.step(dt, self.reduced_motion);
        self.drawer.step(dt, self.reduced_motion);

        self.palette.step(dt, self.reduced_motion);
        self.ui_dye.setTarget(self.activeUiDyeId());
        self.focus_dye.step(dt, self.reduced_motion);
        self.ui_dye.step(dt, self.reduced_motion);
        self.grid_scroll_y.step(dt, self.reduced_motion);
        self.settings_scroll_y.step(dt, self.reduced_motion);
        self.backdrop_crossfade.step(dt, self.reduced_motion);
        if (self.backdrop_crossfade.value >= 0.999 and (self.prev_backdrop_key_len > 0 or self.prev_backdrop_seed != 0)) {
            self.prev_backdrop_key_len = 0;
            self.prev_backdrop_seed = 0;
        }
        self.source_picker.scroll_y.step(dt, self.reduced_motion);
        self.source_picker.overlay_alpha.step(dt, self.reduced_motion);
        self.source_picker.cue_lamp.step(dt, self.reduced_motion);
        // Once the modal has fully faded past the draw cutoff, release stale target/response data.
        if (!self.source_picker.open and self.source_picker.overlay_alpha.value <= 0.02 and
            (self.source_picker.response != null or self.source_picker.title_len > 0 or
                self.source_picker.media_id_len > 0 or self.source_picker.season != null or
                self.source_picker.episode != null or self.source_picker.resolve_id != null or
                self.source_picker.load_failed))
        {
            self.source_picker.clearData(self.allocator);
        }
        self.pairing.overlay_alpha.step(dt, self.reduced_motion);
        self.resume_prompt.tween.stepFade(dt, self.reduced_motion);
        self.resume_prompt.overlay_alpha.step(dt, self.reduced_motion);
        self.resume_prompt.lamp_frac.step(dt, self.reduced_motion);
        if (self.resume_prompt.open and self.resume_prompt.resolving) {
            self.resume_prompt.resolving_secs += dt_wall;
            if (self.resume_prompt.resolving_secs >= REQUEST_TIMEOUT_SECS) {
                self.closeResumePromptInternal(false, false);
            }
        }
        if (!self.resume_prompt.open and self.resume_prompt.tween.progress <= 0.02 and
            self.resume_prompt.overlay_alpha.value <= 0.02 and
            (self.resume_prompt.title_len > 0 or self.resume_prompt.media_id_len > 0 or self.resume_prompt.stream_id_len > 0))
        {
            self.resume_prompt.clearPayload();
        }
        self.osd_alpha.step(dt, self.reduced_motion);
        self.episode_tray.tween.stepFade(dt, self.reduced_motion);
        self.episode_tray.scroll_x.step(dt, self.reduced_motion);
        for (&self.episode_tray.card_anims) |*ca| {
            ca.scale.step(dt, self.reduced_motion);
            ca.luminance.step(dt, self.reduced_motion);
            ca.halo.step(dt, self.reduced_motion);
        }
        self.up_next_tween.stepFade(dt, self.reduced_motion);
        if (self.focus_zone == .playback_up_next and self.up_next_tween.open) {
            self.up_next_visible_secs += dt;
        } else {
            self.up_next_visible_secs = 0.0;
        }
        self.seg_pill_tween.stepFade(dt, self.reduced_motion);
        self.seg_undo_tween.stepFade(dt, self.reduced_motion);
        if (self.seg_back_retire_guard_secs > 0.0) {
            self.seg_back_retire_guard_secs = @max(0.0, self.seg_back_retire_guard_secs - dt);
        }
        if (self.seg_press_flash_secs > 0.0) {
            self.seg_press_flash_secs = @max(0.0, self.seg_press_flash_secs - dt);
            if (self.seg_press_flash_secs <= 0.0) self.seg_press_kind = null;
        }
        if (self.focus_zone == .playback_skip_segment and self.seg_pill_tween.open and !self.seg_undo_active) {
            self.seg_pill_visible_secs += dt;
            if (!self.playback.paused) {
                self.seg_pill_shown_secs += dt;
                if (self.seg_pill_shown_secs >= SEG_PILL_RETIRE_SECS) {
                    if (self.seg_pill_kind) |k| self.seg_retired_mask |= k.bit();
                    self.seg_pill_tween.open = false;
                    self.seg_pill_visible_secs = 0.0;
                    self.seg_pill_shown_secs = 0.0;
                    self.seg_back_retire_guard_secs = SEG_BACK_RETIRE_GUARD_SECS;
                    self.focus_zone = .playback_osd;
                }
            }
        } else {
            self.seg_pill_visible_secs = 0.0;
        }
        if (self.seg_undo_active) {
            if (self.focus_zone == .playback_skip_segment and self.seg_undo_tween.open) {
                self.seg_undo_visible_secs += dt;
            } else {
                self.seg_undo_visible_secs = 0.0;
            }
            // Monotonic 5s deadline regardless of OSD/rail/pause so Undo never resurrects later.
            self.seg_undo_remaining_secs = @max(0.0, self.seg_undo_remaining_secs - dt);
            if (self.seg_undo_remaining_secs <= 0.0) {
                const was_open = self.seg_undo_tween.open;
                self.seg_undo_active = false;
                self.seg_undo_kind = null;
                self.seg_undo_skip_end_secs = 0.0;
                self.seg_undo_tween.open = false;
                self.seg_undo_visible_secs = 0.0;
                if (was_open) self.seg_back_retire_guard_secs = SEG_BACK_RETIRE_GUARD_SECS;
                if (self.focus_zone == .playback_skip_segment) {
                    self.focus_zone = .playback_osd;
                }
            }
        } else {
            self.seg_undo_visible_secs = 0.0;
        }
        self.post_episode.tween.stepFade(dt, self.reduced_motion);
        self.playback_rail.slide.step(dt, self.reduced_motion);
        self.playback_rail.scroll_y.step(dt, self.reduced_motion);
        // House Lights' arm timer and drift read wall time: in its steady states the shell
        // renders at ~4 Hz (frame status bit 8) and passes the real elapsed time.
        self.updateWave2aOverlays(dt, dt_wall);

        // Request deadlines: dropped network replies never deadlock paging, seasons, pairing or the trailer stage.
        if (self.episode_tray.loading_season != null) {
            self.episode_tray.loading_secs += dt_wall;
            if (self.episode_tray.loading_secs >= REQUEST_TIMEOUT_SECS) {
                self.episode_tray.loading_season = null;
                self.episode_tray.loading_secs = 0.0;
                if (self.playback_queue.payload) |*q| {
                    self.episode_tray.season_idx = findSeasonIndex(q.seasons, q.loaded_season) orelse 0;
                }
            }
        }
        if (self.feed_loading) {
            self.feed_loading_secs += dt_wall;
            if (self.feed_loading_secs >= REQUEST_TIMEOUT_SECS) self.onFeedFailed();
        }
        if (self.library_filter.pending != null) {
            self.library_filter.pending_secs += dt_wall;
            if (self.library_filter.pending_secs >= REQUEST_TIMEOUT_SECS) self.onLibraryFacetsFailed();
        }
        if (self.series.loading) {
            self.series.loading_secs += dt_wall;
            if (self.series.loading_secs >= REQUEST_TIMEOUT_SECS) self.onSeriesFailed();
        }
        if (self.collection.loading) {
            self.collection.loading_secs += dt_wall;
            if (self.collection.loading_secs >= REQUEST_TIMEOUT_SECS) self.failCollection(self.collection.gen);
        }
        if (self.pairing.loading) {
            self.pairing.loading_secs += dt_wall;
            if (self.pairing.loading_secs >= REQUEST_TIMEOUT_SECS) {
                self.pairing.loading = false;
                self.pairing.loading_secs = 0.0;
                self.pairing.load_failed = true;
            }
        }
        if (self.trailer_active and !self.trailer_surface_ready) {
            self.trailer_wait_secs += dt_wall;
            if (self.trailer_wait_secs >= REQUEST_TIMEOUT_SECS) {
                self.trailer_active = false;
                self.trailer_wait_secs = 0.0;
            }
        }
        if (self.detail_history_state == .removing or self.detail_history_state == .restoring) {
            self.detail_history_pending_secs += dt;
            if (self.detail_history_pending_secs >= REQUEST_TIMEOUT_SECS) {
                self.detail_history_pending_secs = 0.0;
                if (self.detail_history_state == .removing) {
                    self.detail_history_state = .idle;
                    self.detail_history_error = .remove_failed;
                } else {
                    self.detail_history_state = .removed;
                    self.detail_history_error = .restore_failed;
                }
            }
        }

        // Speculative focus-dwell prefetch (Browse grid cards): fires once after resting
        // 450 ms on a card so opening Detail or Series hits a warm cache; rapid D-pad flinging
        // resets `focus_dwell_secs` via `onFocusedCardMoved` and emits zero requests.
        self.focus_dwelling = false;
        if (self.screen_mode == .browse and
            !self.drawer.open and
            !self.playback.active and
            !self.source_picker.open and
            !self.resume_prompt.open and
            self.focus_zone == .content_grid and
            self.section.isBrowsable())
        {
            if (!self.focus_prefetched) {
                if (self.focusedItem()) |item| {
                    if (item.id.len > 0 and !clips.isCollection(item.id)) {
                        self.focus_dwell_secs += dt_wall;
                        if (self.focus_dwell_secs >= FOCUS_DWELL_THRESHOLD_SECS) {
                            self.focus_prefetched = true;
                            self.emitPrefetchFocus(item);
                        } else self.focus_dwelling = true;
                    }
                }
            }
        } else {
            self.focus_dwell_secs = 0.0;
            self.focus_prefetched = false;
        }

        // Instant Trailer dwell timer (Browse poster wall only)
        self.trailer_dwelling = false;
        if (self.instant_trailer_enabled and
            self.section != .wrestling and
            !self.trailer_requested_for_focus and
            self.screen_mode == .browse and
            !self.drawer.open and
            !self.playback.active and
            !self.source_picker.open and
            !self.resume_prompt.open and
            self.focus_zone == .content_grid and
            self.section.isBrowsable() and
            !self.isLandscapeMode())
        {
            if (self.focusedItem()) |item| {
                if (item.hasTrailer()) {
                    self.trailer_dwell_secs += dt_wall;
                    if (self.trailer_dwell_secs >= TRAILER_DWELL_THRESHOLD_SECS) {
                        self.trailer_requested_for_focus = true;
                        self.emitPlayTrailer(item, true, false);
                    } else self.trailer_dwelling = true;
                }
            }
        }

        if (self.osd_resume_pending) {
            self.osd_resume_pending_secs += dt;
            if (self.osd_resume_pending_secs >= RESUME_PENDING_TIMEOUT_SECS) {
                self.osd_resume_pending = false;
                self.osd_resume_pending_secs = 0.0;
            }
        }
        if (self.playback_stop_pending) {
            self.playback_stop_pending_secs += dt;
            if (self.playback_stop_pending_secs >= STOP_PENDING_TIMEOUT_SECS) {
                self.playback_stop_pending = false;
                self.playback_stop_pending_secs = 0.0;
            }
        }

        // Playback OSD 4-second auto-hide + progressive tap-skip commit timer + peripheral Up Next credits window
        if (self.playback.active) {
            if (self.playback.skip_active) {
                self.playback.osd_timer = OSD_AUTO_HIDE_SECS;
                self.playback.skip_commit_timer -= dt;
                if (self.playback.skip_commit_timer <= 0.0) {
                    self.commitPendingSkip(true);
                }
            }
            if (self.playback.skip_linger_secs > 0.0) {
                self.playback.skip_linger_secs = @max(0.0, self.playback.skip_linger_secs - dt);
            }
            if (self.playback.scrub_detent_secs > 0.0) {
                // A wall-clock deadline: key repeats arrive in real time, not clamped frames.
                self.playback.scrub_detent_secs = @max(0.0, self.playback.scrub_detent_secs - dt_wall);
                if (self.playback.scrub_detent_secs <= 0.0) {
                    self.playback.scrub_detent_dir = 0;
                    self.playback.scrub_detent_chapter = null;
                }
            }
            if (self.playback.seek_settle_secs > 0.0) {
                self.playback.seek_settle_secs = @max(0.0, self.playback.seek_settle_secs - dt);
            }
            if (!self.household.open() and !self.playback_rail.open and !self.episode_tray.open) {
                if (!self.playback.paused and self.playback.osd_timer > 0.0) {
                    self.playback.osd_timer -= dt_wall;
                    if (self.playback.osd_timer <= 0.0) {
                        self.playback.osd_timer = 0.0;
                        self.playback.osd_control = .scrub;
                        self.seg_retired_mask = 0;
                        self.osd_alpha.setTarget(0.0, self.reduced_motion);
                    }
                } else if (self.playback.paused) {
                    self.osd_alpha.setTarget(1.0, self.reduced_motion);
                }
            }
            self.syncUpNextVisibility(false);
            const buffering = if (self.playback_queue.payload) |*q| q.buffering else false;
            if (self.up_next_countdown_active and !self.playback.paused and !buffering and
                self.up_next_tween.open and self.focus_zone == .playback_up_next and
                !self.up_next_countdown_emitted)
            {
                if (self.up_next_countdown_secs > 0.0) {
                    self.up_next_countdown_secs = @max(0.0, self.up_next_countdown_secs - dt_wall);
                }
                if (self.up_next_countdown_secs <= 0.0) {
                    self.up_next_countdown_active = false;
                    self.up_next_countdown_emitted = true;
                    self.up_next_dismissed = true;
                    self.up_next_tween.snap(false);
                    self.up_next_visible_secs = 0.0;
                    self.focus_zone = .playback_osd;
                    if (self.playback_queue.payload) |*q| {
                        if (q.next_episode) |*nxt| {
                            var sid_buf: [64]u8 = undefined;
                            const sid = sid_buf[0..copyClipped(&sid_buf, q.series_id)];
                            self.emitPlayNextEpisode(sid, nxt.season, nxt.episode, true, true, false, true, nxt.host());
                        }
                    }
                }
            }
        } else if (self.post_episode.active and self.post_episode.countdown_active and
            !self.episode_tray.open and !self.source_picker.open and !self.pairing.open and !self.resume_prompt.open)
        {
            if (self.post_episode.countdown_secs > 0.0) {
                self.post_episode.countdown_secs = @max(0.0, self.post_episode.countdown_secs - dt_wall);
            }
            if (self.post_episode.countdown_secs <= 0.0 and !self.post_episode.countdown_emitted) {
                self.post_episode.countdown_emitted = true;
                self.post_episode.countdown_active = false;
                if (self.post_episode.has_next and self.post_episode.series_id_len > 0) {
                    var sid_buf: [64]u8 = undefined;
                    const sid = sid_buf[0..copyClipped(&sid_buf, self.post_episode.seriesId())];
                    self.emitPlayNextEpisode(sid, self.post_episode.next_season, self.post_episode.next_episode, true, true, false, true, self.post_episode.next_host);
                }
            }
        }
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    /// House Lights, Credit Dark and the Print dwell slot (Wave 2A).
    fn updateWave2aOverlays(self: *AppState, dt: f32, dt_wall: f32) void {
        const rm = self.reduced_motion;
        // House Lights: arm after 25 s paused with no input; lift the moment it stops being eligible.
        const eligible = self.houseLightsEligible();
        if (self.house_veil.on) {
            if (!eligible) {
                self.liftHouseLights();
            } else {
                self.house_drift_secs = @mod(self.house_drift_secs + dt_wall, 180.0 * 127.0);
            }
        } else if (eligible) {
            self.house_idle_secs += dt_wall;
            if (self.house_idle_secs >= HOUSE_LIGHTS_ARM_SECS) self.lightHouseLights();
        } else {
            self.house_idle_secs = 0.0;
        }
        self.house_veil.step(dt, 0.0, if (rm) 0.08 else 1.2, if (rm) 0.08 else 0.18);
        self.house_text.step(dt, if (rm) 0.0 else 0.4, if (rm) 0.08 else 0.8, if (rm) 0.08 else 0.18);
        self.house_chrome.step(dt, 0.0, if (rm) 0.08 else 0.2, if (rm) 0.08 else 0.18);

        // Credit Dark: follows the exact-credits Up Next card in (240 ms late, 700 ms) and lifts
        // within 160 ms the moment the card is dismissed, suppressed, seeked out of, or the OSD wakes.
        self.credit_dark.set(self.creditDarkWanted());
        self.credit_dark.step(dt, if (rm) 0.0 else 0.24, if (rm) 0.08 else 0.7, if (rm) 0.08 else 0.16);

        // The Print: 700 ms dwell on one Source Picker row, then 220 ms in (100 ms out; RM 80/0).
        const sp = &self.source_picker;
        if (sp.open and !sp.loading) {
            const resp_len = if (sp.response) |r| r.candidates.len else 0;
            const has_print = sp.selected_idx < resp_len and sp.response.?.candidates[sp.selected_idx].print != null;
            if (sp.print_fade.on and sp.print_idx != sp.selected_idx) sp.resetPrintDwell(rm);
            if (has_print and !sp.print_fade.on) {
                sp.print_dwell_secs += dt;
                if (sp.print_dwell_secs >= PRINT_DWELL_SECS) {
                    sp.print_idx = sp.selected_idx;
                    sp.print_fade.set(true);
                }
            }
        } else if (sp.print_fade.visible()) {
            sp.resetPrintDwell(rm);
        }
        sp.print_fade.step(dt, 0.0, if (rm) 0.08 else 0.22, if (rm) 0.0 else 0.10);
    }

    pub fn transparentPlayback(self: *const AppState) bool {
        return self.playback.active and !self.household.open() and self.osd_alpha.value <= OVERLAY_VISIBLE_EPS and
            !self.house_veil.visible() and !self.credit_dark.visible() and
            !self.playback.skip_active and self.playback.skip_linger_secs <= 0.0 and
            !self.playback_rail.open and self.playback_rail.slide.progress <= OVERLAY_VISIBLE_EPS and
            !self.episode_tray.open and self.episode_tray.tween.progress <= OVERLAY_VISIBLE_EPS and
            self.up_next_tween.progress <= OVERLAY_VISIBLE_EPS and
            self.seg_pill_tween.progress <= OVERLAY_VISIBLE_EPS and
            self.seg_undo_tween.progress <= OVERLAY_VISIBLE_EPS and
            self.seg_press_flash_secs <= 0.0 and
            !self.source_picker.open and self.source_picker.overlay_alpha.value <= OVERLAY_VISIBLE_EPS and
            !self.pairing.open and self.pairing.overlay_alpha.value <= OVERLAY_VISIBLE_EPS and
            !self.resume_prompt.open and self.resume_prompt.tween.progress <= OVERLAY_VISIBLE_EPS and
            self.resume_prompt.overlay_alpha.value <= OVERLAY_VISIBLE_EPS;
    }

    /// Wave 2A transitions that need full-rate frames: the veils fading and the Print's 700 ms
    /// dwell. House Lights' steady states (arming, lit) only need [`wantsLowRateFrames`].
    fn wave2aNeedsFrame(self: *const AppState) bool {
        if (!self.house_veil.isSettled() or !self.house_text.isSettled() or !self.house_chrome.isSettled()) return true;
        if (!self.credit_dark.isSettled()) return true;
        const sp = &self.source_picker;
        if (!sp.print_fade.isSettled()) return true;
        if (sp.open and !sp.loading and !sp.print_fade.on) {
            if (sp.response) |r| {
                if (sp.selected_idx < r.candidates.len and r.candidates[sp.selected_idx].print != null) return true;
            }
        }
        return false;
    }

    /// Wave 3A transitions that need full-rate frames: a Connection Wall fading out for a
    /// sibling swap (including the dip while the new answer waits in `pending`), fading in,
    /// or scrolling. Without these, a dirty-mode shell would stall on the old wall.
    fn wave3aNeedsFrame(self: *const AppState) bool {
        return self.wall.swapping or !self.wall.content.isSettled() or !self.wall.scroll_y.isSettled();
    }

    /// Wall-clock work other than the search caret, whose visible phase can
    /// be keyed separately when retaining a settled presentation.
    pub fn hasLowRateDeadlines(self: *const AppState) bool {
        return self.house_veil.on or self.houseLightsEligible() or self.osdAutoHideRunning() or
            self.trailer_dwelling or self.focus_dwelling or
            (self.trailer_active and !self.trailer_surface_ready) or
            self.household.saved_toast_secs > 0 or self.household.pending or self.household.locked() or self.feed_loading or self.library_filter.pending != null or self.series.loading or self.collection.loading or self.pairing.loading or
            self.episode_tray.loading_season != null or (self.resume_prompt.open and self.resume_prompt.resolving);
    }

    pub fn showsSearchCaret(self: *const AppState) bool {
        return (self.focus_zone == .search_keyboard and !self.drawerOpen()) or self.searchQuery().len > 0;
    }

    pub fn searchCaretLit(self: *const AppState) bool {
        return self.showsSearchCaret() and (self.reduced_motion or @mod(self.elapsed_secs, 1.06) < 0.62);
    }

    /// Slow visual changes and deadlines can tick at ~4 Hz once transitions settle.
    pub fn wantsLowRateFrames(self: *const AppState) bool {
        return self.hasLowRateDeadlines() or
            (!self.playback.active and !self.post_episode.active and self.screen_mode == .browse and
                self.section == .search and !self.reduced_motion and self.showsSearchCaret());
    }

    fn osdAutoHideRunning(self: *const AppState) bool {
        return self.playback.active and !self.household.open() and !self.playback_rail.open and !self.episode_tray.open and
            !self.playback.paused and self.playback.osd_timer > 0.0;
    }

    pub fn needsNextFrame(self: *const AppState) bool {
        if (self.detail_history_state == .removing or self.detail_history_state == .restoring or
            self.osd_resume_pending or self.playback_stop_pending) return true;

        if (self.wave2aNeedsFrame()) return true;
        if (self.wave3aNeedsFrame()) return true;

        if (!self.source_picker.scroll_y.isSettled() or !self.source_picker.overlay_alpha.isSettled() or
            !self.source_picker.cue_lamp.isSettled() or
            !self.pairing.overlay_alpha.isSettled() or !self.resume_prompt.overlay_alpha.isSettled() or
            !self.resume_prompt.tween.isSettled() or !self.resume_prompt.lamp_frac.isSettled() or
            !self.episode_tray.tween.isSettled() or !self.episode_tray.scroll_x.isSettled() or
            !self.up_next_tween.isSettled() or !self.seg_pill_tween.isSettled() or
            !self.seg_undo_tween.isSettled() or !self.post_episode.tween.isSettled() or
            (self.source_picker.open and self.source_picker.loading)) return true;

        if (self.episode_tray.open) {
            for (&self.episode_tray.card_anims) |*card| {
                if (!card.scale.isSettled() or !card.luminance.isSettled() or !card.halo.isSettled()) return true;
            }
        }

        if (self.playback.active) {
            return self.playback.skip_active or self.playback.skip_linger_secs > 0.0 or
                self.playback.scrub_detent_secs > 0.0 or
                self.playback.seek_settle_secs > 0.0 or
                (!self.osd_alpha.isSettled() and (self.osd_alpha.value > OVERLAY_VISIBLE_EPS or self.osd_alpha.target > OVERLAY_VISIBLE_EPS)) or
                !self.playback_rail.slide.isSettled() or
                !self.playback_rail.scroll_y.isSettled() or
                (self.up_next_tween.open and self.focus_zone == .playback_up_next and
                    (self.up_next_visible_secs < UP_NEXT_OK_GUARD_SECS or
                        (self.up_next_countdown_active and !self.playback.paused))) or
                (self.seg_pill_tween.open and self.focus_zone == .playback_skip_segment and
                    !self.seg_undo_active and (!self.playback.paused or self.seg_pill_visible_secs < UP_NEXT_OK_GUARD_SECS)) or
                self.seg_undo_active or
                self.seg_press_flash_secs > 0.0 or
                self.seg_back_retire_guard_secs > 0.0;
        }

        if (self.post_episode.active) {
            return (self.post_episode.countdown_active and !self.episode_tray.open and !self.source_picker.open and !self.pairing.open and !self.resume_prompt.open) or
                !self.post_episode.tween.isSettled();
        }

        if (!self.drawer.isSettled() or !self.palette.focus.isSettled() or !self.palette.ambient.isSettled() or
            !self.focus_dye.isSettled() or !self.ui_dye.isSettled() or
            !self.backdrop_crossfade.isSettled() or !self.grid_scroll_y.isSettled() or
            !self.episode_scroll_y.isSettled() or !self.collection.scroll_y.isSettled() or !self.settings_scroll_y.isSettled()) return true;
        for (&self.card_anims) |*card| {
            if (!card.scale.isSettled() or !card.luminance.isSettled() or !card.halo.isSettled()) return true;
        }
        for (&self.episode_expand) |*expand| {
            if (!expand.isSettled()) return true;
        }
        return false;
    }

    // =============================================================================
    // Resume / Start Fresh modal
    // =============================================================================

    fn requestPlayMedia(self: *AppState, item: *const types.MediaItem) void {
        if (clips.isCollection(item.id)) return self.openCollection(item);
        if (item.resumesOnPlay()) {
            self.openResumePromptForMedia(item, item.progress.?);
            return;
        }
        self.emitPlayMedia(item, false, false);
    }

    fn requestPlayEpisode(self: *AppState, ep: *const types.EpisodeItem) void {
        if (ep.progress) |p| {
            if (p.isResumable()) {
                self.openResumePromptForEpisode(ep, p);
                return;
            }
        }
        self.emitPlayEpisode(ep, self.series.isArrivalEpisode(ep), false);
    }

    fn openResumePromptForMedia(self: *AppState, item: *const types.MediaItem, prog: types.WatchProgress) void {
        if (!self.resume_prompt.open) self.resume_prompt.return_zone = self.focus_zone;
        self.resume_prompt.clearPayload();
        self.resume_prompt.target = .play_media;
        self.resume_prompt.choice = .resume_play;
        self.resume_prompt.setMediaId(item.id);
        self.resume_prompt.setTitle(item.title);
        self.resume_prompt.season = prog.season;
        self.resume_prompt.host = if (item.up_next) |next| next.host() else .{};
        self.resume_prompt.episode = prog.episode;
        if (prog.season != null and prog.episode != null) {
            var sbuf: [64]u8 = undefined;
            const sub = types.episodeTag(&sbuf, prog.season.?, prog.episode.?);
            self.resume_prompt.setSubtitle(sub);
        }
        self.resume_prompt.position_secs = prog.position_secs;
        self.resume_prompt.duration_secs = prog.duration_secs orelse if (item.runtime_mins) |rm|
            @as(f64, @floatFromInt(rm)) * 60.0
        else
            null;
        self.resume_prompt.percent = prog.percent;
        self.resume_prompt.open = true;
        self.resume_prompt.tween.set(true, self.reduced_motion);
        self.resume_prompt.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.resume_prompt.lamp_frac.snap(self.resume_prompt.progressFraction());
        self.focus_zone = .resume_prompt;
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
        self.emitPreparePlay(item.id, prog.season, prog.episode, self.resume_prompt.host);
    }

    fn openResumePromptForEpisode(self: *AppState, ep: *const types.EpisodeItem, prog: types.WatchProgress) void {
        if (!self.resume_prompt.open) self.resume_prompt.return_zone = self.focus_zone;
        self.resume_prompt.clearPayload();
        self.resume_prompt.target = .play_media;
        self.resume_prompt.choice = .resume_play;
        self.resume_prompt.setMediaId(self.series.mediaId());
        const show_title = if (self.series.item) |*it| it.title else if (ep.title.len > 0) ep.title else "Episode";
        self.resume_prompt.setTitle(show_title);
        var sbuf: [256]u8 = undefined;
        self.resume_prompt.setSubtitle(episodeSubtitle(&sbuf, ep, false));
        self.resume_prompt.season = ep.season;
        self.resume_prompt.host = ep.host(self.series.active_season);
        self.resume_prompt.episode = ep.episode;
        self.resume_prompt.position_secs = prog.position_secs;
        self.resume_prompt.duration_secs = prog.duration_secs orelse if (ep.runtime_mins) |rm|
            @as(f64, @floatFromInt(rm)) * 60.0
        else
            null;
        self.resume_prompt.percent = prog.percent;
        self.resume_prompt.open = true;
        self.resume_prompt.tween.set(true, self.reduced_motion);
        self.resume_prompt.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.resume_prompt.lamp_frac.snap(self.resume_prompt.progressFraction());
        self.focus_zone = .resume_prompt;
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
        self.emitPreparePlay(self.series.mediaId(), ep.season, ep.episode, self.resume_prompt.host);
    }

    fn openResumePromptForTrayEpisode(self: *AppState, q: *const types.PlaybackQueuePayload, ep: *const types.EpisodeItem, prog: types.WatchProgress) void {
        if (!self.resume_prompt.open) self.resume_prompt.return_zone = self.focus_zone;
        self.resume_prompt.clearPayload();
        self.resume_prompt.target = .play_next_episode;
        self.resume_prompt.choice = .resume_play;
        self.resume_prompt.setMediaId(q.series_id);
        const show_title = if (q.show_title.len > 0) q.show_title else if (ep.title.len > 0) ep.title else "Episode";
        self.resume_prompt.setTitle(show_title);
        var sbuf: [256]u8 = undefined;
        self.resume_prompt.setSubtitle(episodeSubtitle(&sbuf, ep, false));
        self.resume_prompt.season = ep.season;
        self.resume_prompt.host = ep.host(q.loaded_season);
        self.resume_prompt.episode = ep.episode;
        self.resume_prompt.position_secs = prog.position_secs;
        self.resume_prompt.duration_secs = prog.duration_secs orelse if (ep.runtime_mins) |rm|
            @as(f64, @floatFromInt(rm)) * 60.0
        else
            null;
        self.resume_prompt.percent = prog.percent;
        self.resume_prompt.close_episode_tray_on_confirm = true;
        self.resume_prompt.reopen_episode_tray_on_cancel = self.episode_tray.open;
        // Slide the Episode Tray out so The Cue takes the same lower-third band cleanly.
        if (self.episode_tray.open) {
            self.episode_tray.open = false;
            self.episode_tray.tween.set(false, self.reduced_motion);
            self.playback.osd_control = .scrub;
        }
        self.resume_prompt.open = true;
        self.resume_prompt.tween.set(true, self.reduced_motion);
        self.resume_prompt.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.resume_prompt.lamp_frac.snap(self.resume_prompt.progressFraction());
        self.focus_zone = .resume_prompt;
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
        self.emitPreparePlay(q.series_id, ep.season, ep.episode, self.resume_prompt.host);
    }

    pub fn closeResumePrompt(self: *AppState) void {
        self.closeResumePromptInternal(true, true);
    }

    fn closeResumePromptInternal(self: *AppState, restore_tray: bool, cancel_prepare: bool) void {
        const was_open = self.resume_prompt.open;
        const should_restore_tray = restore_tray and self.resume_prompt.reopen_episode_tray_on_cancel;
        self.resume_prompt.open = false;
        self.resume_prompt.resolving = false;
        self.resume_prompt.resolving_secs = 0.0;
        self.resume_prompt.reopen_episode_tray_on_cancel = false;
        self.resume_prompt.tween.set(false, self.reduced_motion);
        self.resume_prompt.overlay_alpha.setTarget(0.0, self.reduced_motion);
        if (was_open) {
            if (cancel_prepare) self.emitCancelPreparePlay();
            if (should_restore_tray) {
                self.episode_tray.open = true;
                self.episode_tray.tween.set(true, self.reduced_motion);
                self.focus_zone = .playback_tray_episodes;
            } else if (self.source_picker.open) {
                self.focus_zone = .source_picker;
            } else if (self.episode_tray.open) {
                self.focus_zone = .playback_tray_episodes;
            } else if (self.playback.active) {
                self.focus_zone = .playback_osd;
            } else if (self.post_episode.active) {
                self.focus_zone = .post_episode_actions;
            } else {
                self.restoreScreenFocus(self.resume_prompt.return_zone);
            }
        }
        self.syncCaptionSafeRect();
        self.syncPlaybackOverlayState();
    }

    fn handleResumePromptDpad(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        if (self.resume_prompt.resolving) {
            if (action == .back) self.closeResumePromptInternal(true, true);
            return;
        }
        switch (action) {
            // Timeline-true mapping: Left = head of reel (0:00), Right = saved mark. Up/Down ignored.
            .left => {
                self.resume_prompt.choice = .start_fresh;
                self.resume_prompt.lamp_frac.setTarget(0.0, self.reduced_motion);
            },
            .right => {
                self.resume_prompt.choice = .resume_play;
                self.resume_prompt.lamp_frac.setTarget(self.resume_prompt.progressFraction(), self.reduced_motion);
            },
            .select, .play_pause => {
                if (!is_repeat) self.confirmResumePrompt();
            },
            .back => self.closeResumePromptInternal(true, true),
            else => {},
        }
    }

    fn confirmResumePrompt(self: *AppState) void {
        const start_fresh = self.resume_prompt.choice == .start_fresh;
        const resume_confirmed = !start_fresh;
        const target = self.resume_prompt.target;
        const close_tray = self.resume_prompt.close_episode_tray_on_confirm;

        var media_buf: [96]u8 = undefined;
        const media_id = media_buf[0..copyClipped(&media_buf, self.resume_prompt.mediaId())];
        const season = self.resume_prompt.season;
        const episode = self.resume_prompt.episode;

        var sid_buf: [256]u8 = undefined;
        const stream_id = sid_buf[0..copyClipped(&sid_buf, self.resume_prompt.streamId())];

        // Keep The Cue strip mounted in its resolving state ("Finding the best stream…") so it
        // hands off directly to the OSD scrub bar when playback starts (Back still cancels).
        self.resume_prompt.resolving = true;
        self.resume_prompt.resolving_secs = 0.0;
        self.resume_prompt.reopen_episode_tray_on_cancel = false;

        switch (target) {
            .play_media => {
                self.emitPlayMediaRaw(media_id, season, episode, start_fresh, resume_confirmed, if (stream_id.len > 0) stream_id else null, self.resume_prompt.host);
            },
            .play_stream => {
                // Source Picker now uses its inline cue row; keep fallback safe if ever reached.
                var url_buf: [4096]u8 = undefined;
                const stream_url = url_buf[0..copyClipped(&url_buf, self.resume_prompt.streamUrl())];
                var stitle_buf: [256]u8 = undefined;
                const stream_title = stitle_buf[0..copyClipped(&stitle_buf, self.resume_prompt.streamTitle())];
                var badge_buf: [160]u8 = undefined;
                const stream_badge = badge_buf[0..copyClipped(&badge_buf, self.resume_prompt.streamBadge())];
                const resolve_id = self.resume_prompt.resolve_id;
                self.closeResumePromptInternal(false, false);
                self.emitPlayStreamRaw(media_id, season, episode, stream_id, stream_url, stream_title, stream_badge, resolve_id, start_fresh, resume_confirmed);
                if (self.source_picker.open) self.closeSourcePicker();
            },
            .play_next_episode => {
                if (season != null and episode != null) {
                    self.emitPlayNextEpisode(media_id, season.?, episode.?, false, start_fresh, resume_confirmed, false, self.resume_prompt.host);
                }
                self.post_episode.active = false;
                self.post_episode.countdown_active = false;
                self.post_episode.countdown_emitted = false;
                self.post_episode.tween.snap(false);
                if (close_tray and self.episode_tray.open) {
                    self.closeEpisodeTrayEx(false);
                } else if (!self.playback.active and self.focus_zone == .post_episode_actions) {
                    self.restoreScreenFocus(self.playback_return_zone);
                }
                self.syncCaptionSafeRect();
                self.syncPlaybackOverlayState();
            },
        }
    }

    fn seasonIsSpineContext(self: *const AppState, media_id: []const u8) bool {
        const is_native = std.mem.startsWith(u8, media_id, "al:") or std.mem.startsWith(u8, media_id, "work:");
        if (!is_native) return false;
        if (self.screen_mode == .series_detail and self.series.tmdb_id == 0 and std.mem.eql(u8, self.series.mediaId(), media_id)) {
            return true;
        }
        if (self.playback.active) {
            if (self.playback_queue.payload) |*q| {
                if (q.active and std.mem.eql(u8, q.series_id, media_id)) return true;
            }
        }
        return false;
    }

    fn writeHost(w: *std.Io.Writer, host: types.EpisodeHost) !void {
        if (host.display_season) |season| try w.print(",\"display_season\":{d}", .{season});
        if (host.work_id) |work| if (work > 0) try w.print(",\"work_id\":{d}", .{work});
    }

    fn emitPreparePlay(self: *AppState, media_id: []const u8, season: ?u16, episode: ?u16, host: types.EpisodeHost) void {
        if (media_id.len == 0) return;
        var buf: [512]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"prepare_play\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        if (season) |s| w.print(",\"season\":{d}", .{s}) catch return;
        if (episode) |e| w.print(",\"episode\":{d}", .{e}) catch return;
        writeHost(w, host) catch return;
        if (season != null and self.seasonIsSpineContext(media_id)) w.writeAll(",\"season_is_spine\":true") catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn emitCancelPreparePlay(self: *AppState) void {
        self.pushCommand("{\"cmd\":\"cancel_prepare_play\"}");
    }

    fn emitPrefetchFocus(self: *AppState, item: *const types.MediaItem) void {
        if (item.id.len == 0) return;
        var buf: [512]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"prefetch_focus\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(item.id, .{}, w) catch return;
        const kind_str: []const u8 = switch (item.kind) {
            .movie => "movie",
            .series => "series",
            .anime => "anime",
        };
        w.print(",\"kind\":\"{s}\"", .{kind_str}) catch return;
        if (item.ids.tmdb) |tid| {
            if (tid > 0) w.print(",\"tmdb_id\":{d}", .{tid}) catch return;
        }
        if (item.up_next) |next| {
            w.print(",\"season\":{d},\"episode\":{d}", .{ next.season, next.episode }) catch return;
        } else if (item.progress) |prog| {
            if (prog.season) |s| {
                if (prog.episode) |e| {
                    w.print(",\"season\":{d},\"episode\":{d}", .{ s, e }) catch return;
                }
            }
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    // =============================================================================
    // Outbound commands
    // =============================================================================

    fn emitPlayMedia(self: *AppState, item: *const types.MediaItem, from_beginning: bool, resume_confirmed: bool) void {
        if (item.up_next) |next| {
            const confirmed = resume_confirmed and item.resumesOnPlay();
            self.emitPlayMediaRaw(item.id, next.season, next.episode, !confirmed, confirmed, null, next.host());
            return;
        }
        var season: ?u16 = null;
        var episode: ?u16 = null;
        if (item.progress) |p| {
            season = p.season;
            episode = p.episode;
        }
        self.emitPlayMediaRaw(item.id, season, episode, from_beginning, resume_confirmed, null, .{});
    }

    fn emitPlayEpisode(self: *AppState, ep: *const types.EpisodeItem, from_beginning: bool, resume_confirmed: bool) void {
        self.emitPlayMediaRaw(self.series.mediaId(), ep.season, ep.episode, from_beginning, resume_confirmed, null, ep.host(self.series.active_season));
    }

    fn rememberPlay(self: *AppState, media_id: []const u8, season: ?u16, episode: ?u16, host: types.EpisodeHost) void {
        if (media_id.len == 0) return;
        const n = @min(media_id.len, self.last_play_media_buf.len);
        std.mem.copyForwards(u8, self.last_play_media_buf[0..n], media_id[0..n]);
        self.last_play_media_len = n;
        self.last_play_season = season;
        self.last_play_episode = episode;
        self.last_play_host = host;
    }

    /// Test hook: record a play started outside the browse grid (phone remote, episode row).
    pub fn rememberPlayForTest(self: *AppState, media_id: []const u8, season: ?u16, episode: ?u16) void {
        self.rememberPlay(media_id, season, episode, .{});
    }

    fn emitPlayMediaRaw(
        self: *AppState,
        media_id: []const u8,
        season: ?u16,
        episode: ?u16,
        from_beginning: bool,
        resume_confirmed: bool,
        stream_id: ?[]const u8,
        host: types.EpisodeHost,
    ) void {
        // Starting playback may trigger an unsolicited "choose a source" picker if no stream auto-plays.
        self.source_picker.dismissed_pending = false;
        // After playback the series refresh lands on Up Next again, not on the last marked row.
        self.series_mark_keep_focus = false;
        self.playback_stop_pending = false;
        self.playback_stop_pending_secs = 0.0;
        self.rememberPlay(media_id, season, episode, host);
        var buf: [768]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"play_media\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        if (season) |s| w.print(",\"season\":{d}", .{s}) catch return;
        if (episode) |e| w.print(",\"episode\":{d}", .{e}) catch return;
        writeHost(w, host) catch return;
        if (season != null and self.seasonIsSpineContext(media_id)) w.writeAll(",\"season_is_spine\":true") catch return;
        if (stream_id) |sid| {
            w.writeAll(",\"stream_id\":") catch return;
            std.json.Stringify.encodeJsonString(sid, .{}, w) catch return;
        }
        if (from_beginning) w.writeAll(",\"start_from_beginning\":true") catch return;
        if (resume_confirmed) w.writeAll(",\"resume_confirmed\":true") catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    /// `binge` marks a Play Next press or countdown expiry on the queue's own next episode: only
    /// those may be adopted into the live player (seamless binge), and they carry the outgoing
    /// `playback_id` so a late command can never bind to a newer item. Tray and resume picks
    /// always start fresh.
    fn emitPlayNextEpisode(
        self: *AppState,
        media_id: []const u8,
        season: u16,
        episode: u16,
        mark_current_watched: bool,
        start_from_beginning: bool,
        resume_confirmed: bool,
        binge: bool,
        host: types.EpisodeHost,
    ) void {
        self.source_picker.dismissed_pending = false;
        self.playback_stop_pending = false;
        self.playback_stop_pending_secs = 0.0;
        self.rememberPlay(media_id, season, episode, host);
        var buf: [512]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"play_next_episode\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        w.print(",\"season\":{d},\"episode\":{d},\"mark_current_watched\":{s}", .{
            season,
            episode,
            if (mark_current_watched) "true" else "false",
        }) catch return;
        writeHost(w, host) catch return;
        if (!start_from_beginning) w.writeAll(",\"start_from_beginning\":false") catch return;
        if (resume_confirmed) w.writeAll(",\"resume_confirmed\":true") catch return;
        if (binge) {
            w.writeAll(",\"binge\":true") catch return;
            if (self.playback_queue.payload) |*q| {
                if (q.playbackId().len > 0) {
                    w.writeAll(",\"playback_id\":") catch return;
                    std.json.Stringify.encodeJsonString(q.playbackId(), .{}, w) catch return;
                }
            }
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn emitLoadPlaybackSeason(self: *AppState, media_id: []const u8, season: u16) void {
        var buf: [384]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"load_playback_season\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        w.print(",\"season\":{d}}}", .{season}) catch return;
        self.pushCommand(fbs.buffered());
    }

    fn emitPlayStream(self: *AppState, cand: *const types.StreamCandidate, from_beginning: bool, resume_confirmed: bool) void {
        var badge_buf: [160]u8 = undefined;
        const badge = formatStreamBadge(cand, &badge_buf);
        self.emitPlayStreamRaw(
            self.source_picker.mediaId(),
            self.source_picker.season,
            self.source_picker.episode,
            cand.id,
            cand.direct_url orelse "",
            self.source_picker.title(),
            badge,
            self.source_picker.resolve_id,
            from_beginning,
            resume_confirmed,
        );
    }

    fn emitPlayStreamRaw(
        self: *AppState,
        media_id: []const u8,
        season: ?u16,
        episode: ?u16,
        stream_id: []const u8,
        url: []const u8,
        title: []const u8,
        badge: []const u8,
        resolve_id: ?u64,
        from_beginning: bool,
        resume_confirmed: bool,
    ) void {
        // 4 KB: signed Debrid URLs routinely exceed 1 KB and must never truncate.
        var buf: [4608]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"play_stream\",\"stream_id\":") catch return;
        std.json.Stringify.encodeJsonString(stream_id, .{}, w) catch return;
        w.writeAll(",\"url\":") catch return;
        std.json.Stringify.encodeJsonString(url, .{}, w) catch return;
        w.writeAll(",\"title\":") catch return;
        std.json.Stringify.encodeJsonString(title, .{}, w) catch return;
        w.writeAll(",\"badge\":") catch return;
        std.json.Stringify.encodeJsonString(badge, .{}, w) catch return;
        if (resolve_id) |rid| w.print(",\"resolve_id\":{d}", .{rid}) catch return;
        if (from_beginning) w.writeAll(",\"start_from_beginning\":true") catch return;
        if (resume_confirmed) w.writeAll(",\"resume_confirmed\":true") catch return;
        w.writeAll("}") catch return;
        self.playback_stop_pending = false;
        self.playback_stop_pending_secs = 0.0;
        self.rememberPlay(media_id, season, episode, self.source_picker.host);
        self.pushCommand(fbs.buffered());
    }

    /// `framed == true` targets the Detail sheet's 16:9 cinema stage (`rect` in 1920x1080 virtual coords).
    fn emitPlayTrailer(self: *AppState, item: *const types.MediaItem, muted: bool, framed: bool) void {
        self.trailer_active = true;
        self.trailer_wait_secs = 0.0;
        var buf: [512]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"play_trailer\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(item.id, .{}, w) catch return;
        w.print(",\"muted\":{s}", .{if (muted) "true" else "false"}) catch return;
        if (framed) {
            const r = TRAILER_STAGE_RECT;
            w.print(",\"rect\":[{d},{d},{d},{d}]", .{
                @as(i32, @intFromFloat(r[0])), @as(i32, @intFromFloat(r[1])),
                @as(i32, @intFromFloat(r[2])), @as(i32, @intFromFloat(r[3])),
            }) catch return;
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn emitRemoveHistory(self: *AppState, media_id: []const u8) void {
        var buf: [256]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"remove_history\",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }

    fn emitRestoreHistory(self: *AppState, removal_id: []const u8, media_id: []const u8) void {
        var buf: [384]u8 = undefined;
        var fbs: std.Io.Writer = .fixed(&buf);
        const w = &fbs;
        w.writeAll("{\"cmd\":\"restore_history\",\"removal_id\":") catch return;
        std.json.Stringify.encodeJsonString(removal_id, .{}, w) catch return;
        w.writeAll(",\"media_id\":") catch return;
        std.json.Stringify.encodeJsonString(media_id, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.buffered());
    }
};

pub const mediaIdsMatch = types.mediaIdsMatch;

fn isContinueWatchingRail(r: *const types.HomeRail) bool {
    return r.card_style == .landscape or
        std.mem.find(u8, r.id, "continue") != null or
        std.mem.eql(u8, r.section, "continue");
}

fn spliceMatchingFromRail(allocator: std.mem.Allocator, rail: *types.HomeRail, media_id: []const u8, ids: ?*std.StringHashMapUnmanaged(void)) ?usize {
    var first_removed: ?usize = null;
    var keep: usize = 0;
    for (rail.items, 0..) |*it, i| {
        if (mediaIdsMatch(it.id, media_id)) {
            if (first_removed == null) first_removed = i;
            if (ids) |index| _ = index.remove(it.id);
            it.deinit(allocator);
        } else {
            if (keep != i) rail.items[keep] = it.*;
            keep += 1;
        }
    }
    if (first_removed == null) return null;
    rail.items_capacity = rail.items_capacity orelse rail.items.len;
    rail.items.len = keep;
    return first_removed;
}

/// Work-graph media ids (`al:<anilist>` / `work:<velvet work>`): the AniList Franchise Spine.
pub fn isNativeWorkId(id: []const u8) bool {
    return std.mem.startsWith(u8, id, "al:") or std.mem.startsWith(u8, id, "work:");
}

/// Extracts the trailing numeric id from keys like "series:105248" (0 if none).
/// Parses a TMDb id ONLY from TMDb-prefixed legacy media ids (`movie:`, `series:`, `anime:`, `tv:`, `show:`).
/// Never parses AniList (`al:`) or canonical work (`work:`) ids as TMDb ids.
pub fn parseTrailingId(s: []const u8) u64 {
    const colon = std.mem.findScalar(u8, s, ':') orelse {
        return std.fmt.parseInt(u64, s, 10) catch 0;
    };
    const prefix = s[0..colon];
    if (!std.mem.eql(u8, prefix, "movie") and
        !std.mem.eql(u8, prefix, "series") and
        !std.mem.eql(u8, prefix, "anime") and
        !std.mem.eql(u8, prefix, "tv") and
        !std.mem.eql(u8, prefix, "show"))
    {
        return 0;
    }
    const rest = s[colon + 1 ..];
    if (rest.len == 0) return 0;
    return std.fmt.parseInt(u64, rest, 10) catch 0;
}

/// What follows the kind in an episodic media id (`series:…`).
fn episodicId(s: []const u8) ?[]const u8 {
    const colon = std.mem.findScalar(u8, s, ':') orelse return null;
    for ([_][]const u8{ "series", "anime", "tv", "show" }) |prefix| {
        if (std.mem.eql(u8, s[0..colon], prefix)) return s[colon + 1 ..];
    }
    return null;
}

/// The `lshow_<16 hex>` of a show that only a local `tvshow.nfo` describes.
pub fn parseLocalShowId(s: []const u8) ?[]const u8 {
    const id = episodicId(s) orelse return null;
    const prefix = "lshow_";
    if (!std.mem.startsWith(u8, id, prefix) or id.len != prefix.len + 16) return null;
    for (id[prefix.len..]) |c| if (!std.ascii.isDigit(c) and (c < 'a' or c > 'f')) return null;
    return id;
}

/// The `tt…` of an episodic card known only by its IMDb id (`series:tt0944947`, as addon catalogs list them).
pub fn parseImdbId(s: []const u8) ?[]const u8 {
    const id = episodicId(s) orelse return null;
    if (!std.mem.startsWith(u8, id, "tt") or id.len < 3 or id.len > 14) return null;
    for (id[2..]) |c| if (!std.ascii.isDigit(c)) return null;
    return id;
}

/// Largest prefix length <= max that ends on a UTF-8 boundary.
pub const utf8Floor = types.utf8FloorLen;

pub fn formatStreamBadge(cand: *const types.StreamCandidate, buf: []u8) []const u8 {
    const res: []const u8 = switch (cand.parsed.resolution) {
        2160 => "4K",
        1080 => "1080p",
        720 => "720p",
        else => "HD",
    };
    return std.fmt.bufPrint(buf, "{s} · {s} · {s} · {s} {s}", .{
        res,
        cand.parsed.hdr,
        cand.parsed.codec,
        cand.parsed.audio,
        cand.parsed.channels,
    }) catch "4K HDR";
}

pub fn hashSeed(s: []const u8) u32 {
    var h: u32 = 2166136261;
    for (s) |b| {
        h ^= b;
        h *%= 16777619;
    }
    return h;
}

/// Re-encodes JSON text as pure ASCII: every non-ASCII codepoint becomes `\uXXXX` (UTF-16 surrogate
/// pairs above U+FFFF); invalid UTF-8 becomes `�`. Safe for JNI `NewStringUTF` (Modified UTF-8),
/// which aborts the process on 4-byte sequences. Only valid for JSON whose non-ASCII lives in strings.
pub fn escapeJsonNonAscii(allocator: std.mem.Allocator, src: []const u8) ![:0]u8 {
    var ascii = true;
    for (src) |b| {
        if (b >= 0x80) {
            ascii = false;
            break;
        }
    }
    if (ascii) return allocator.dupeSentinel(u8, src, 0);

    var out: std.ArrayList(u8) = try .initCapacity(allocator, src.len + 32);
    errdefer out.deinit(allocator);
    var i: usize = 0;
    while (i < src.len) {
        const b = src[i];
        if (b < 0x80) {
            try out.append(allocator, b);
            i += 1;
            continue;
        }
        const n = std.unicode.utf8ByteSequenceLength(b) catch {
            try out.appendSlice(allocator, "\\ufffd");
            i += 1;
            continue;
        };
        if (i + n > src.len) {
            try out.appendSlice(allocator, "\\ufffd");
            i += 1;
            continue;
        }
        const cp = std.unicode.utf8Decode(src[i .. i + n]) catch {
            try out.appendSlice(allocator, "\\ufffd");
            i += 1;
            continue;
        };
        if (cp <= 0xFFFF) {
            try out.print(allocator, "\\u{x:0>4}", .{@as(u16, @intCast(cp))});
        } else {
            const v = cp - 0x10000;
            const hi: u16 = @intCast(0xD800 + (v >> 10));
            const lo: u16 = @intCast(0xDC00 + (v & 0x3FF));
            try out.print(allocator, "\\u{x:0>4}\\u{x:0>4}", .{ hi, lo });
        }
        i += n;
    }
    return out.toOwnedSliceSentinel(allocator, 0);
}

/// Converts JNI Modified UTF-8 (`GetStringUTFChars`: supplementary characters as CESU-8 surrogate
/// pairs, NUL as C0 80) to standard UTF-8 so std.json accepts emoji in titles/overviews.
/// Returns null when the input needs no conversion (the common, allocation-free path).
pub fn modifiedUtf8ToUtf8(allocator: std.mem.Allocator, src: []const u8) !?[]u8 {
    var needs = false;
    for (src) |b| {
        if (b == 0xED or b == 0xC0) {
            needs = true;
            break;
        }
    }
    if (!needs) return null;
    var out: std.ArrayList(u8) = try .initCapacity(allocator, src.len);
    errdefer out.deinit(allocator);
    var i: usize = 0;
    while (i < src.len) {
        const b = src[i];
        if (b == 0xC0 and i + 1 < src.len and src[i + 1] == 0x80) {
            try out.append(allocator, ' '); // embedded NUL: never valid raw inside JSON
            i += 2;
            continue;
        }
        if (b == 0xED and i + 2 < src.len and (src[i + 1] & 0xF0) == 0xA0) {
            // High surrogate; expect a low surrogate right after.
            if (i + 5 < src.len and src[i + 3] == 0xED and (src[i + 4] & 0xF0) == 0xB0) {
                const hi: u21 = 0xD000 | (@as(u21, src[i + 1] & 0x3F) << 6) | (src[i + 2] & 0x3F);
                const lo: u21 = 0xD000 | (@as(u21, src[i + 4] & 0x3F) << 6) | (src[i + 5] & 0x3F);
                const cp: u21 = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                var enc: [4]u8 = undefined;
                const n = std.unicode.utf8Encode(cp, &enc) catch 0;
                try out.appendSlice(allocator, enc[0..n]);
                i += 6;
                continue;
            }
            try out.appendSlice(allocator, "\xEF\xBF\xBD");
            i += 3;
            continue;
        }
        if (b == 0xED and i + 2 < src.len and (src[i + 1] & 0xF0) == 0xB0) {
            try out.appendSlice(allocator, "\xEF\xBF\xBD"); // lone low surrogate
            i += 3;
            continue;
        }
        try out.append(allocator, b);
        i += 1;
    }
    return try out.toOwnedSlice(allocator);
}
