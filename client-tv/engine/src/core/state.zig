const std = @import("std");
const types = @import("types.zig");
const motion = @import("motion.zig");
const clock = @import("clock.zig");
const json_parse = @import("json_parse.zig");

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
pub const OSD_AUTO_HIDE_SECS: f32 = 4.0;
pub const SKIP_COMMIT_DELAY_SECS: f32 = 0.75;
pub const SKIP_LINGER_SECS: f32 = 0.65;
pub const SEEK_SETTLE_SECS: f32 = 1.0;
pub const RESUME_PENDING_TIMEOUT_SECS: f32 = 1.0;
pub const STOP_PENDING_TIMEOUT_SECS: f32 = 1.5;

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
pub const SOURCE_ROW_PITCH: f32 = 98.0; // 86px row + 12px gap

/// Right-hand 16:9 cinema trailer stage on the Detail sheet (x, y, w, h in 1920x1080 virtual coords).
pub const TRAILER_STAGE_RECT = [4]f32{ 750.0, 150.0, 1080.0, 608.0 };

/// On-screen keyboard: 6x6 grid + SPACE / DEL / CLEAR action row.
pub const KEYBOARD_KEYS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
pub const KEYBOARD_COLS: usize = 6;
pub const KEYBOARD_GRID_KEYS: usize = 36;
pub const KEYBOARD_ACTIONS = [_][]const u8{ "SPACE", "DEL", "CLEAR" };
pub const SEARCH_COLS: usize = 5;

pub const SETTINGS_ROW_H: f32 = 64.0;
pub const SETTINGS_SUBROW_H: f32 = 54.0;
pub const SETTINGS_ROW_GAP: f32 = 10.0;
pub const SETTINGS_LIST_HEIGHT: f32 = 696.0;
pub const SETTINGS_MAX_ROWS: usize = 8;

pub const RAIL_W: f32 = 600.0;
pub const RAIL_LIST_HEIGHT: f32 = 776.0;
pub const RAIL_ROW_H: f32 = 74.0;
pub const RAIL_ROW_GAP: f32 = 8.0;
pub const RAIL_ROW_PITCH: f32 = RAIL_ROW_H + RAIL_ROW_GAP;
pub const RAIL_MAX_ROWS: usize = 128;

pub const RailSubRow = union(enum) {
    off,
    track: usize,
    toggle_other,
    fetch_external,
    switch_source,
};

pub const RailStyleRow = enum {
    style,
    opacity,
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
    scroll_y: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.20),
    other_langs_expanded: bool = false,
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

/// Sensible defaults mirroring `velvet-brain::series::discovery_catalog()` until `nativeSetDiscoveryJson` arrives.
const BUILTIN_CATEGORIES = [_]BuiltinCategory{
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
    scroll_y: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.20),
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

    pub fn mediaId(self: *const SourcePickerState) []const u8 {
        return self.media_id_buf[0..self.media_id_len];
    }

    pub fn title(self: *const SourcePickerState) []const u8 {
        return self.title_buf[0..self.title_len];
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

    pub fn setTargetMedia(self: *SourcePickerState, media_id: []const u8, title_str: []const u8) void {
        self.setMediaId(media_id);
        self.setTitle(title_str);
    }

    pub fn clearTarget(self: *SourcePickerState) void {
        self.media_id_len = 0;
        self.title_len = 0;
        self.season = null;
        self.episode = null;
        self.resolve_id = null;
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

pub const CardAnim = struct {
    scale: motion.Spring = motion.Spring.init(1.0),
    luminance: motion.SmoothFloat = motion.SmoothFloat.init(1.0, 0.18),
    halo: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),
};

/// Owned Seasons & Episodes data for the active series screen.
pub const SeriesState = struct {
    item: ?types.MediaItem = null,
    seasons: []types.SeasonSummary = &.{},
    episodes: []types.EpisodeItem = &.{},
    next_up: ?types.NextUpEpisode = null,
    active_season: u16 = 1,
    loading: bool = false,
    /// The last series/season request failed or timed out (distinct from a successful empty season).
    load_failed: bool = false,
    loading_secs: f32 = 0.0,
    tmdb_id: u64 = 0,
    media_id_buf: [96]u8 = undefined,
    media_id_len: usize = 0,

    pub fn mediaId(self: *const SeriesState) []const u8 {
        return self.media_id_buf[0..self.media_id_len];
    }

    fn setMediaId(self: *SeriesState, s: []const u8) void {
        const n = @min(s.len, self.media_id_buf.len);
        @memcpy(self.media_id_buf[0..n], s[0..n]);
        self.media_id_len = n;
    }

    pub fn clear(self: *SeriesState, allocator: std.mem.Allocator) void {
        if (self.item) |*it| it.deinit(allocator);
        self.item = null;
        for (self.seasons) |*s| s.deinit(allocator);
        if (self.seasons.len > 0) allocator.free(self.seasons);
        self.seasons = &.{};
        types.freeEpisodes(allocator, self.episodes);
        self.episodes = &.{};
        if (self.next_up) |*n| n.deinit(allocator);
        self.next_up = null;
        self.active_season = 1;
        self.loading = false;
        self.load_failed = false;
        self.loading_secs = 0.0;
        self.tmdb_id = 0;
        self.media_id_len = 0;
    }

    pub fn activeSeasonIndex(self: *const SeriesState) usize {
        for (self.seasons, 0..) |s, i| {
            if (s.season_number == self.active_season) return i;
        }
        return 0;
    }
};

/// Renderer-agnostic, Clay-agnostic TV client state machine.
pub const AppState = struct {
    allocator: std.mem.Allocator,

    // Navigation & sections
    screen_mode: types.ScreenMode = .browse,
    section: types.Section = .movies,
    tab: types.FilterTab = .continue_watching,
    focus_zone: types.FocusZone = .top_tabs,
    focused_item_idx: usize = 0,

    // Collapsible left drawer (240ms in / 180ms out)
    drawer: motion.Tween = motion.Tween.init(0.24, 0.18),
    drawer_idx: usize = 0,

    // Data from Velvet Brain
    home: ?types.HomeSnapshot = null,
    initial_home_loaded: bool = false,
    feed: ?types.HomeRail = null, // active paginated feed (id = feed key)
    feed_page: u32 = 0,
    feed_has_more: bool = false,
    feed_loading: bool = false,
    feed_loading_secs: f32 = 0.0,
    /// Key of the feed request in flight (a reply for it clears `feed_loading` even if the tab moved on).
    pending_feed_key_buf: [96]u8 = undefined,
    pending_feed_key_len: usize = 0,
    feed_failed: bool = false,
    discovery: ?types.DiscoveryCatalog = null,
    genre_idx: usize = 0,
    list_idx: usize = 0,

    // Detail & Trailer sheet
    detail_item: ?types.MediaItem = null,
    detail_action_idx: usize = 0,
    detail_return_mode: types.ScreenMode = .browse,
    detail_return_zone: types.FocusZone = .content_grid,
    trailer_muted: bool = true,

    // Seasons & Episodes
    series: SeriesState = .{},
    season_idx: usize = 0,
    episode_idx: usize = 0,
    series_return_mode: types.ScreenMode = .browse,
    series_return_zone: types.FocusZone = .content_grid,
    episode_expand: [MAX_EPISODE_ANIM]motion.SmoothFloat = [_]motion.SmoothFloat{motion.SmoothFloat.init(0.0, 0.22)} ** MAX_EPISODE_ANIM,
    /// Absolute episode row owning each expansion slot (slots are idx % 64; untagged rows read as collapsed).
    episode_expand_tag: [MAX_EPISODE_ANIM]usize = [_]usize{std.math.maxInt(usize)} ** MAX_EPISODE_ANIM,
    episode_scroll_y: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.22),

    // On-screen search
    search_query_buf: [128]u8 = undefined,
    search_query_len: usize = 0,
    search_key_idx: usize = 0,
    search_filter: types.SearchFilter = .all,

    // Settings
    settings_tab: types.SettingsTab = .playback,
    settings_idx: usize = 0,
    settings_scroll_y: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.20),
    settings_reset_armed: bool = false,

    // Motion & physics
    reduced_motion: bool = false,
    elapsed_secs: f32 = 0.0,
    card_anims: [MAX_CARD_ANIM]CardAnim = [_]CardAnim{.{}} ** MAX_CARD_ANIM,
    palette: motion.AnimatedPalette = motion.AnimatedPalette.init(types.AdaptivePalette.default),
    grid_scroll_y: motion.SmoothFloat = motion.SmoothFloat.init(0.0, 0.24),
    backdrop_crossfade: motion.SmoothFloat = motion.SmoothFloat.init(1.0, 0.28),
    prev_backdrop_key_buf: [160]u8 = undefined,
    prev_backdrop_key_len: usize = 0,
    curr_backdrop_key_buf: [160]u8 = undefined,
    curr_backdrop_key_len: usize = 0,
    prev_backdrop_seed: u32 = 0,
    curr_backdrop_seed: u32 = 0,

    // Wall clock ("Ends at HH:MM")
    clock: clock.WallClock = .{},

    // Trailer state (dwell preview in Browse, framed stage on Detail sheet)
    trailer_dwell_secs: f32 = 0.0,
    trailer_active: bool = false,
    trailer_surface_ready: bool = false,
    trailer_requested_for_focus: bool = false,
    /// Seconds since play_trailer was sent without the surface going live (startup deadline).
    trailer_wait_secs: f32 = 0.0,

    // Source Picker modal overlay
    source_picker: SourcePickerState = .{},

    // Phone Pairing modal overlay
    pairing: PairingModalState = .{},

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
    last_play_episode: ?u16 = null,

    // Settings values (hydrated from Android SharedPreferences via `nativeSetSettingsJson`)
    audio_output: types.AudioOutputSetting = .auto,
    audio_lang: types.AudioLanguagePref = .device_default,
    seek_step: types.SeekStep = .s15,
    instant_trailer_enabled: bool = false,
    nav_sound: types.NavSound = .velvet_felt,
    /// Pending tile-navigation sound cue polled by the platform host once per frame (`off` = none).
    pending_nav_sound: types.NavSound = .off,
    subtitle_default: types.SubtitleDefaultMode = .on,
    subtitle_lang: types.SubtitleLanguagePref = .device_default,
    subtitle_style: types.SubtitleStyle = .glass,
    subtitle_opacity: types.SubtitleOpacity = .default,
    subtitle_size: types.SubtitleSize = .default,
    subtitle_position: types.SubtitlePosition = .default,
    stream_styling: types.StreamStyling = .velvet,
    speaker_sfx_styling: bool = true,
    runtime: types.RuntimeInfo = .{},
    last_caption_safe_state: u8 = 0,
    last_caption_safe_bottom: i32 = 980,

    // Outgoing JSON command queue for Kotlin/Platform host
    commands: std.ArrayList([:0]u8),
    trailer_dwelling: bool = false,

    pub fn init(allocator: std.mem.Allocator) AppState {
        var st = AppState{
            .allocator = allocator,
            .commands = std.ArrayList([:0]u8).init(allocator),
        };
        st.syncFocusTargets(true);
        return st;
    }

    pub fn deinit(self: *AppState) void {
        if (self.home) |*h| h.deinit(self.allocator);
        self.home = null;
        if (self.feed) |*f| f.deinit(self.allocator);
        self.feed = null;
        if (self.discovery) |*d| d.deinit(self.allocator);
        self.discovery = null;
        if (self.detail_item) |*d| d.deinit(self.allocator);
        self.detail_item = null;
        self.series.clear(self.allocator);
        self.source_picker.deinit(self.allocator);
        self.pairing.deinit(self.allocator);
        self.playback.clearTracks(self.allocator);
        for (self.commands.items) |cmd| self.allocator.free(cmd);
        self.commands.deinit();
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
        if (patch.audio_lang) |v| self.audio_lang = v;
        if (patch.nav_sound) |v| self.nav_sound = v;
        if (patch.seek_step) |v| self.seek_step = v;
        if (patch.instant_trailer) |v| self.instant_trailer_enabled = v;
        if (patch.reduced_motion) |v| self.setReducedMotion(v);

        if (patch.sub_default) |v| self.subtitle_default = v;
        if (patch.sub_lang) |v| self.subtitle_lang = v;
        if (patch.sub_style) |v| self.subtitle_style = v;
        if (patch.sub_opacity) |v| self.subtitle_opacity = v;
        if (patch.sub_size) |v| self.subtitle_size = v;
        if (patch.sub_position) |v| self.subtitle_position = v;
        if (patch.sub_stream_styling) |v| self.stream_styling = v;
        if (patch.sub_speaker_sfx) |v| self.speaker_sfx_styling = v;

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

    fn emitPlaybackSettings(self: *AppState) void {
        var buf: [256]u8 = undefined;
        const msg = std.fmt.bufPrint(
            &buf,
            "{{\"cmd\":\"set_playback_settings\",\"audio_output\":\"{s}\",\"audio_lang\":\"{s}\",\"seek_step_secs\":{d},\"instant_trailer\":{s},\"reduced_motion\":{s}}}",
            .{
                self.audio_output.wire(),
                self.audio_lang.wire(),
                self.seek_step.secs(),
                if (self.instant_trailer_enabled) "true" else "false",
                if (self.reduced_motion) "true" else "false",
            },
        ) catch return;
        self.pushCommand(msg);
    }

    fn emitSubtitleSettings(self: *AppState) void {
        var buf: [384]u8 = undefined;
        const msg = std.fmt.bufPrint(
            &buf,
            "{{\"cmd\":\"set_subtitle_settings\",\"style\":\"{s}\",\"size\":\"{s}\",\"stream_styling\":\"{s}\",\"reduced_motion\":{s},\"default_mode\":\"{s}\",\"lang\":\"{s}\",\"opacity\":\"{s}\",\"position\":\"{s}\",\"speaker_sfx\":{s}}}",
            .{
                self.subtitle_style.wire(),
                self.subtitle_size.wire(),
                self.stream_styling.wire(),
                if (self.reduced_motion) "true" else "false",
                self.subtitle_default.wire(),
                self.subtitle_lang.wire(),
                self.subtitle_opacity.wire(),
                self.subtitle_position.wire(),
                if (self.speaker_sfx_styling) "true" else "false",
            },
        ) catch return;
        self.pushCommand(msg);
    }

    fn syncCaptionSafeRect(self: *AppState) void {
        const modal = self.source_picker.open or self.drawer.open or self.pairing.open;
        const rail = self.playback_rail.open;
        const osd = self.isOsdVisible();
        const code: u8 = if (!self.playback.active)
            0
        else if (modal)
            2
        else if (rail)
            3
        else if (osd)
            1
        else
            0;
        const left: i32 = if (code == 3) 48 else 0;
        const right: i32 = if (code == 3) 1280 else 1920;
        const top: i32 = if (code == 0 or code == 3) 96 else 196;
        const bottom: i32 = if (code == 0 or code == 3) self.subtitle_position.restingBottomPx() else 868;
        if (code == self.last_caption_safe_state and bottom == self.last_caption_safe_bottom) return;
        self.last_caption_safe_state = code;
        self.last_caption_safe_bottom = bottom;

        const osd_visible = code != 0;
        const hidden = code == 2;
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
    // Inbound data
    // =============================================================================

    pub fn setHomeJson(self: *AppState, json_bytes: []const u8) !void {
        const next = try json_parse.parseHomeSnapshot(self.allocator, json_bytes);
        if (self.home) |*old| old.deinit(self.allocator);
        self.home = next;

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
                    if (self.pairing.open) self.closePairingModal();
                    self.section = .search;
                    self.drawer.set(false, self.reduced_motion);
                    self.focus_zone = .search_keyboard;
                    self.focused_item_idx = 0;
                }
            }
        }
        const first_home = !self.initial_home_loaded;
        self.initial_home_loaded = true;
        if (first_home and self.screen_mode == .browse and !self.drawer.open and
            !self.playback.active and !self.source_picker.open and !self.pairing.open and
            self.section == .movies and self.tab == .continue_watching and
            self.focus_zone == .top_tabs and self.gridCount() > 0)
        {
            self.focus_zone = .content_grid;
        }
        self.clampSelection();
        self.ensureValidBrowseFocus();
        if (self.section == .search and self.focus_zone == .search_results and self.gridCount() == 0) {
            // Results replaced: leave an emptied results grid.
            self.focus_zone = .search_keyboard;
        }
        self.syncFocusTargets(false);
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
        var want_buf: [96]u8 = undefined;
        const want = self.desiredFeedKey(&want_buf);
        return want.len > 0 and std.mem.eql(u8, want, self.pendingFeedKey());
    }

    /// Shell reported (or timed out) a failed feed request: release paging so the next move can retry.
    pub fn onFeedFailed(self: *AppState) void {
        self.feed_loading = false;
        self.feed_loading_secs = 0.0;
        self.pending_feed_key_len = 0;
        self.feed_failed = true;
    }

    /// `velvet_proto::FeedPageResponse` — replaces (append=false) or extends (append=true) the active feed.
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

        var want_buf: [96]u8 = undefined;
        const want = self.desiredFeedKey(&want_buf);
        if (want.len == 0 or !std.mem.eql(u8, page.feed, want)) return; // stale page for another tab/section
        self.feed_failed = false;

        if (append) {
            const feed: *types.HomeRail = if (self.feed) |*f| f else return;
            if (!std.mem.eql(u8, feed.id, page.feed)) return;
            var fresh: usize = 0;
            for (page.items, 0..) |*it, i| {
                if (!railContains(feed.items, it.id) and !railContains(page.items[0..i], it.id)) fresh += 1;
            }
            if (fresh > 0) {
                const old_len = feed.items.len;
                const grown = if (old_len == 0)
                    try self.allocator.alloc(types.MediaItem, fresh)
                else
                    try self.allocator.realloc(feed.items, old_len + fresh);
                var w = old_len;
                for (page.items) |*it| {
                    if (railContains(grown[0..w], it.id)) {
                        it.deinit(self.allocator);
                    } else {
                        grown[w] = it.*;
                        w += 1;
                    }
                }
                feed.items = grown;
            } else {
                for (page.items) |*it| it.deinit(self.allocator);
            }
            // Items moved/freed individually: release only the container slices.
            if (page.items.len > 0) self.allocator.free(page.items);
            page.items = &.{};
            self.feed_page = @max(self.feed_page, page.page);
            self.feed_has_more = page.has_more;
            self.feed_loading = false;
            return;
        }

        if (self.feed) |*old| old.deinit(self.allocator);
        self.feed = .{
            .id = page.feed,
            .section = page.section,
            .title = page.title,
            .card_style = .poster,
            .items = page.items,
        };
        page_owned = false;
        self.feed_page = page.page;
        self.feed_has_more = page.has_more;
        self.feed_loading = false;
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
        self.snapGridScroll(); // dataset replaced: never animate from a deep scroll into a short grid
    }

    pub fn setDiscoveryJson(self: *AppState, json_bytes: []const u8) !void {
        const cat = try json_parse.parseDiscovery(self.allocator, json_bytes);
        if (self.discovery) |*old| old.deinit(self.allocator);
        self.discovery = cat;
        self.genre_idx = @min(self.genre_idx, self.categoryCount(.genres) -| 1);
        self.list_idx = @min(self.list_idx, self.categoryCount(.lists) -| 1);
    }

    /// Accepts EITHER `SeriesDetailResponse` or `SeasonEpisodesResponse`.
    pub fn setSeriesJson(self: *AppState, json_bytes: []const u8) !void {
        var payload = json_parse.parseSeriesPayload(self.allocator, json_bytes) catch |err| {
            self.onSeriesFailed();
            return err;
        };
        switch (payload) {
            .detail => |*d| {
                if (!self.seriesMatches(d.item.id, d.item.ids.tmdb orelse 0)) {
                    payload.deinit(self.allocator);
                    return;
                }
                const tmdb = d.item.ids.tmdb orelse self.series.tmdb_id;
                const keep_id_buf = self.series.media_id_buf;
                const keep_id_len = self.series.media_id_len;
                self.series.clear(self.allocator);
                self.series.item = d.item;
                self.series.seasons = d.seasons;
                self.series.episodes = d.episodes;
                self.series.next_up = d.next_up;
                self.series.active_season = d.active_season;
                self.series.tmdb_id = tmdb;
                if (keep_id_len > 0) {
                    self.series.media_id_buf = keep_id_buf;
                    self.series.media_id_len = keep_id_len;
                } else {
                    self.series.setMediaId(d.item.id);
                }
                self.season_idx = self.series.activeSeasonIndex();
                self.episode_idx = self.pickInitialEpisode();
                self.syncSeriesTargets(true);
            },
            .season => |*s| {
                const matches = (s.tmdb_id != 0 and s.tmdb_id == self.series.tmdb_id) or
                    (s.media_id.len > 0 and std.mem.eql(u8, s.media_id, self.series.mediaId()));
                if (!matches or s.season != self.series.active_season) {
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
                self.episode_idx = self.pickInitialEpisode();
                self.syncSeriesTargets(true);
            },
        }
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
            self.source_picker.season = resp.season;
            self.source_picker.episode = resp.episode;
        } else {
            // Solicited reply answering our open loading picker: apply authoritative shell metadata when present.
            if (resp.media_id) |mid| self.source_picker.setMediaId(mid);
            if (resp.title) |t| self.source_picker.setTitle(t);
            if (resp.media_id != null or resp.title != null or resp.season != null or resp.episode != null) {
                self.source_picker.season = resp.season;
                self.source_picker.episode = resp.episode;
            }
        }

        self.source_picker.dismissed_pending = false;
        self.source_picker.pending_request_id = 0;
        self.source_picker.resolve_id = resp.resolve_id;
        if (self.source_picker.response) |*old| old.deinit(self.allocator);
        self.source_picker.response = resp;
        self.source_picker.loading = false;
        self.source_picker.load_failed = false;
        if (!was_open) {
            self.source_picker.return_zone = self.focus_zone;
        }
        self.source_picker.open = true;
        self.source_picker.selected_idx = 0;
        self.source_picker.scroll_y.snap(0.0);
        self.source_picker.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.focus_zone = .source_picker;
        self.syncCaptionSafeRect();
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
        // Feature starting from idle (e.g. phone-remote auto-play) closes any open browse picker
        // before `playback.active` flips so `closeSourcePicker` restores the underlying browse zone
        // and `playback_return_zone` captures it cleanly.
        if (playing and !was_active and self.source_picker.open) {
            self.closeSourcePicker();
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
        self.playback.pos_secs = types.sanitizeSecs(pos_secs);
        self.playback.dur_secs = types.sanitizeSecs(dur_secs);
        if (self.playback.seek_settle_secs > 0.0 and
            @abs(self.playback.pos_secs - self.playback.seek_settle_target_secs) <= 5.0)
        {
            self.playback.seek_settle_secs = 0.0;
        }
        self.playback.setTitle(title);
        self.playback.setBadge(badge);

        if (playing) {
            self.trailer_surface_ready = false;
            self.trailer_active = false;
            if (self.pairing.open) self.closePairingModal();
            if (!was_active) {
                self.playback.clearSkip();
                self.playback.osd_control = .scrub;
                self.playback_rail.open = false;
                self.playback_rail.slide.set(false, true);
                self.playback_rail.other_langs_expanded = false;
                self.osd_dismissed_by_back = false;
                self.osd_resume_pending = false;
                self.osd_resume_pending_secs = 0.0;
                if (self.focus_zone != .playback_osd and
                    self.focus_zone != .playback_rail_tabs and
                    self.focus_zone != .playback_rail_list and
                    self.focus_zone != .source_picker)
                {
                    self.playback_return_zone = self.focus_zone;
                }
            }
            if (!self.playback_rail.open and (!was_active or (!suppress_wake and self.playback.paused != was_paused))) {
                self.wakeOsd();
            }
            if (!self.source_picker.open and !self.playback_rail.open) {
                self.focus_zone = .playback_osd;
            }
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
                self.playback.clearSkip();
                self.playback.osd_timer = 0.0;
                self.playback.osd_control = .scrub;
                self.playback.clearTracks(self.allocator);
                self.playback_rail.open = false;
                self.playback_rail.slide.set(false, true);
                self.playback_rail.other_langs_expanded = false;
                self.osd_dismissed_by_back = false;
                self.osd_resume_pending = false;
                self.osd_resume_pending_secs = 0.0;
                self.osd_alpha.setTarget(0.0, self.reduced_motion);
                if (self.source_picker.open) {
                    // Playback stopped underneath the picker: close it and return to the screen below.
                    self.closeSourcePicker();
                }
                self.focus_zone = self.playback_return_zone;
                self.ensureValidBrowseFocus();
            }
        }
        self.syncCaptionSafeRect();
    }

    /// True while the playback overlay is on screen (awake, paused, or still visibly fading from
    /// auto-hide). Once explicitly dismissed with Back, returns false immediately so a second Back
    /// stops playback without waiting out the ~200ms fade tail.
    pub fn isOsdVisible(self: *const AppState) bool {
        if (self.osd_alpha.target > 0.01) return true;
        if (!self.osd_dismissed_by_back and self.osd_alpha.value > 0.01) return true;
        return false;
    }

    pub fn wakeOsd(self: *AppState) void {
        self.playback.osd_timer = OSD_AUTO_HIDE_SECS;
        self.osd_dismissed_by_back = false;
        self.osd_resume_pending = false;
        self.osd_resume_pending_secs = 0.0;
        self.osd_alpha.setTarget(1.0, self.reduced_motion);
    }

    fn dismissOsd(self: *AppState) void {
        self.commitPendingSkip(false);
        self.playback.skip_linger_secs = 0.0;
        self.playback.osd_timer = 0.0;
        self.playback.osd_control = .scrub;
        self.osd_dismissed_by_back = true;
        self.osd_alpha.setTarget(0.0, self.reduced_motion);
        if (self.playback.paused) {
            self.playback.paused = false;
            self.osd_resume_pending = true;
            self.osd_resume_pending_secs = 0.0;
            self.pushCommand("{\"cmd\":\"playback_play\"}");
        }
        self.syncCaptionSafeRect();
    }

    fn stopPlayback(self: *AppState) void {
        self.playback.clearSkip();
        self.pushCommand("{\"cmd\":\"stop\"}");
        self.playback.active = false;
        self.playback.paused = false;
        self.playback.osd_timer = 0.0;
        self.playback.osd_control = .scrub;
        self.playback.clearTracks(self.allocator);
        self.playback_rail.open = false;
        self.playback_rail.slide.set(false, true);
        self.playback_rail.other_langs_expanded = false;
        self.osd_dismissed_by_back = false;
        self.osd_resume_pending = false;
        self.osd_resume_pending_secs = 0.0;
        self.playback_stop_pending = true;
        self.playback_stop_pending_secs = 0.0;
        self.osd_alpha.setTarget(0.0, self.reduced_motion);
        self.focus_zone = self.playback_return_zone;
        self.ensureValidBrowseFocus();
        self.syncCaptionSafeRect();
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

    /// Writes the feed key the current (section, tab, category) wants into `buf`; "" for Continue Watching.
    pub fn desiredFeedKey(self: *const AppState, buf: []u8) []const u8 {
        if (!self.section.isBrowsable()) return "";
        const sec = self.section.railSectionKey();
        return switch (self.tab) {
            .continue_watching => "",
            .trending => std.fmt.bufPrint(buf, "trending_{s}", .{sec}) catch "",
            .popular => std.fmt.bufPrint(buf, "popular_{s}", .{sec}) catch "",
            .genres, .lists => blk: {
                const cat = self.selectedCategory(self.tab) orelse break :blk "";
                const n = @min(cat.id.len, buf.len);
                @memcpy(buf[0..n], cat.id[0..n]);
                break :blk buf[0..n];
            },
        };
    }

    fn groupKey(tab: types.FilterTab) []const u8 {
        return if (tab == .lists) "list" else "genre";
    }

    pub fn categories(self: *const AppState, tab: types.FilterTab) CategoryIterator {
        const discovered = if (self.discovery) |d| d.categories else &.{};
        return .{ .discovered = discovered, .section = self.section.railSectionKey(), .group = groupKey(tab) };
    }

    pub const CategoryIterator = struct {
        discovered: []const types.DiscoveryCategory,
        section: []const u8,
        group: []const u8,
        index: usize = 0,

        pub fn next(self: *CategoryIterator) ?CategoryRef {
            if (self.discovered.len > 0) {
                while (self.index < self.discovered.len) {
                    const cat = self.discovered[self.index];
                    self.index += 1;
                    if (self.matches(cat.section, cat.group)) return .{ .id = cat.id, .label = cat.label };
                }
            } else {
                while (self.index < BUILTIN_CATEGORIES.len) {
                    const cat = BUILTIN_CATEGORIES[self.index];
                    self.index += 1;
                    if (self.matches(cat.section, cat.group)) return .{ .id = cat.id, .label = cat.label };
                }
            }
            return null;
        }

        fn matches(self: *const CategoryIterator, section: []const u8, group: []const u8) bool {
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
        return if (tab == .lists) self.list_idx else self.genre_idx;
    }

    pub fn selectedCategory(self: *const AppState, tab: types.FilterTab) ?CategoryRef {
        return self.categoryAt(tab, self.categoryIndex(tab));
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

        if (self.tab != .continue_watching) {
            var key_buf: [96]u8 = undefined;
            const want = self.desiredFeedKey(&key_buf);
            if (self.feed) |*f| {
                if (want.len > 0 and std.mem.eql(u8, f.id, want)) return f;
            }
            if (self.tab.hasCategoryStrip()) return null; // awaiting the genre/list feed
        }

        const home = &(self.home orelse return null);
        if (home.rails.len == 0) return null;
        const sec_key = self.section.railSectionKey();
        const want_landscape = (self.tab == .continue_watching);

        // Pass 1: exact section + tab match (Movies / TV Shows / Anime each have their own Continue Watching)
        for (home.rails) |*r| {
            if (!std.mem.eql(u8, r.section, sec_key)) continue;
            if (want_landscape and (r.card_style == .landscape or std.mem.indexOf(u8, r.id, "continue") != null)) {
                return r;
            }
            if (self.tab == .trending and r.card_style == .poster and
                (std.mem.indexOf(u8, r.id, "trending") != null or std.mem.indexOf(u8, r.id, "warm") != null))
            {
                return r;
            }
            if (self.tab == .popular and r.card_style == .poster and std.mem.indexOf(u8, r.id, "popular") != null) {
                return r;
            }
        }

        // Pass 2: legacy single "continue" rail
        if (want_landscape) {
            for (home.rails) |*r| {
                if (std.mem.eql(u8, r.section, "continue") or std.mem.eql(u8, r.section, "all")) return r;
            }
            return null;
        }

        // Pass 3: any poster rail for this section
        for (home.rails) |*r| {
            if (std.mem.eql(u8, r.section, sec_key) and r.card_style == .poster) return r;
        }
        // Pass 4: first non-search poster rail
        for (home.rails) |*r| {
            if (r.card_style == .poster and !std.mem.eql(u8, r.id, "search")) return r;
        }
        return null;
    }

    pub fn isFeedActive(self: *const AppState) bool {
        const rail = self.activeRail() orelse return false;
        if (self.feed) |*f| return rail == f;
        return false;
    }

    pub fn isLandscapeMode(self: *const AppState) bool {
        return self.usesLandscapeRail(if (self.tab == .continue_watching) self.activeRail() else null);
    }

    pub fn usesLandscapeRail(self: *const AppState, rail: ?*const types.HomeRail) bool {
        if (!self.section.isBrowsable()) return false;
        if (self.tab == .continue_watching) {
            if (rail) |r| return r.card_style == .landscape or std.mem.indexOf(u8, r.id, "continue") != null;
            return true;
        }
        return false;
    }

    pub fn gridColumns(self: *const AppState) usize {
        if (self.section == .search) return SEARCH_COLS;
        if (self.isLandscapeMode()) return 3;
        return 6;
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

    pub fn detailActions(self: *const AppState, out: *[5]types.DetailAction) []const types.DetailAction {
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
        self.commands.append(copy) catch {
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
        focus_zone: types.FocusZone,
        drawer_open: bool,
        drawer_idx: usize,
        focused_item_idx: usize,
        genre_idx: usize,
        list_idx: usize,
        search_key_idx: usize,
        search_filter: types.SearchFilter,
        detail_action_idx: usize,
        season_idx: usize,
        episode_idx: usize,
        settings_tab: types.SettingsTab,
        settings_idx: usize,
        source_picker_open: bool,
        source_picker_idx: usize,
        pairing_open: bool,
        pairing_action_idx: usize,
    };

    fn captureFocus(self: *const AppState) FocusSnapshot {
        return .{
            .screen_mode = self.screen_mode,
            .section = self.section,
            .tab = self.tab,
            .focus_zone = self.focus_zone,
            .drawer_open = self.drawer.open,
            .drawer_idx = self.drawer_idx,
            .focused_item_idx = self.focused_item_idx,
            .genre_idx = self.genre_idx,
            .list_idx = self.list_idx,
            .search_key_idx = self.search_key_idx,
            .search_filter = self.search_filter,
            .detail_action_idx = self.detail_action_idx,
            .season_idx = self.season_idx,
            .episode_idx = self.episode_idx,
            .settings_tab = self.settings_tab,
            .settings_idx = self.settings_idx,
            .source_picker_open = self.source_picker.open,
            .source_picker_idx = self.source_picker.selected_idx,
            .pairing_open = self.pairing.open,
            .pairing_action_idx = self.pairing.action_idx,
        };
    }

    pub fn onDpad(self: *AppState, action: types.DpadAction) void {
        self.onDpadRepeat(action, false);
    }

    pub fn onDpadRepeat(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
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
        if (dir == 0 or !self.playback.active or self.source_picker.open or self.pairing.open) return;
        if (self.playback_rail.open) self.closePlaybackRail();
        const step_dir: i8 = if (dir < 0) -1 else 1;
        self.wakeOsd();
        self.playback.osd_control = .scrub;
        if (is_repeat) {
            self.applyHoldScrub(step_dir);
        } else {
            self.applyTapSkip(step_dir);
        }
        self.syncCaptionSafeRect();
    }

    fn dispatchDpad(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        if (action == .home) {
            self.goHome();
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
        if (self.playback.active) {
            if (self.playback_rail.open) {
                self.handlePlaybackRailDpad(action);
            } else {
                self.handlePlaybackOsdDpad(action, is_repeat);
            }
            return;
        }
        if (self.drawer.open) {
            self.handleDrawerDpad(action);
            return;
        }
        switch (self.focus_zone) {
            .drawer => self.handleDrawerDpad(action),
            .top_tabs => self.handleTopTabsDpad(action),
            .category_strip => self.handleCategoryStripDpad(action),
            .content_grid => {
                if (self.section == .settings) self.handleSettingsDpad(action) else self.handleContentGridDpad(action);
            },
            .settings_tabs => self.handleSettingsTabsDpad(action),
            .search_keyboard => self.handleSearchKeyboardDpad(action),
            .search_filters => self.handleSearchFiltersDpad(action),
            .search_results => self.handleContentGridDpad(action),
            .detail_actions => self.handleDetailDpad(action),
            .series_seasons => self.handleSeasonsDpad(action),
            .series_episodes => self.handleEpisodesDpad(action),
            .source_picker => self.handleSourcePickerDpad(action),
            .pairing_modal => self.handlePairingModalDpad(action),
            .playback_osd => self.handlePlaybackOsdDpad(action, is_repeat),
            .playback_rail_tabs, .playback_rail_list => self.handlePlaybackRailDpad(action),
        }
    }

    fn goHome(self: *AppState) void {
        self.stopTrailerIfActive();
        self.closeSourcePicker();
        self.closePairingModal();
        if (self.playback.active) {
            self.playback.clearSkip();
            self.pushCommand("{\"cmd\":\"stop\"}");
            self.playback.active = false;
            self.playback.paused = false;
            self.playback.osd_timer = 0.0;
            self.playback.osd_control = .scrub;
            self.playback.clearTracks(self.allocator);
            self.playback_rail.open = false;
            self.playback_rail.slide.set(false, true);
            self.playback_rail.other_langs_expanded = false;
            self.osd_dismissed_by_back = false;
            self.osd_resume_pending = false;
            self.osd_resume_pending_secs = 0.0;
            self.playback_stop_pending = true;
            self.playback_stop_pending_secs = 0.0;
            self.osd_alpha.setTarget(0.0, self.reduced_motion);
        }
        if (self.detail_item) |*d| d.deinit(self.allocator);
        self.detail_item = null;
        self.series.clear(self.allocator);
        self.screen_mode = .browse;
        self.drawer.set(false, self.reduced_motion);
        self.section = .movies;
        self.tab = .continue_watching;
        self.focus_zone = .content_grid;
        self.focused_item_idx = 0;
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
        self.syncCaptionSafeRect();
    }

    // ---------------------------------------------------------------- Drawer
    pub fn openDrawer(self: *AppState) void {
        if (self.screen_mode != .browse) return;
        self.stopTrailerIfActive();
        self.settings_reset_armed = false;
        self.drawer.set(true, self.reduced_motion);
        self.drawer_idx = @intFromEnum(self.section);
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
            .movies, .tv_shows, .anime => .top_tabs,
        };
    }

    /// Never leave focus stranded inside an empty browsable grid (no cards = no focus indicator).
    fn ensureValidBrowseFocus(self: *AppState) void {
        if (self.screen_mode != .browse or self.drawer.open or self.playback.active or
            self.source_picker.open or self.pairing.open) return;
        if (self.section.isBrowsable() and self.focus_zone == .content_grid and self.gridCount() == 0) {
            self.focus_zone = if (self.tab.hasCategoryStrip()) .category_strip else .top_tabs;
        }
    }

    fn handleDrawerDpad(self: *AppState, action: types.DpadAction) void {
        switch (action) {
            .up => {
                if (self.drawer_idx > 0) self.drawer_idx -= 1;
            },
            .down => {
                if (self.drawer_idx + 1 < types.Section.count) self.drawer_idx += 1;
            },
            .select => {
                const next: types.Section = @enumFromInt(self.drawer_idx);
                if (next != self.section) self.changeSection(next);
                self.closeDrawer();
            },
            .right, .back, .long_select => self.closeDrawer(),
            else => {},
        }
    }

    fn changeSection(self: *AppState, next: types.Section) void {
        self.stopTrailerIfActive();
        self.section = next;
        self.focused_item_idx = 0;
        self.genre_idx = 0;
        self.list_idx = 0;
        self.settings_tab = .playback;
        self.settings_idx = 0;
        self.settings_reset_armed = false;
        self.settings_scroll_y.snap(0.0);
        if (next.isBrowsable() and self.tab != .continue_watching) self.requestFeed(1, false);
        self.clampSelection();
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    // ---------------------------------------------------------------- Tabs & category strip
    fn setTab(self: *AppState, t: types.FilterTab) void {
        if (t == self.tab) return;
        self.stopTrailerIfActive();
        self.tab = t;
        self.focused_item_idx = 0;
        if (t != .continue_watching) {
            var key_buf: [96]u8 = undefined;
            const want = self.desiredFeedKey(&key_buf);
            const cached = if (self.feed) |*f| std.mem.eql(u8, f.id, want) else false;
            if (!cached) self.requestFeed(1, false);
        }
        self.syncFocusTargets(false);
        self.snapGridScroll();
    }

    fn handleTopTabsDpad(self: *AppState, action: types.DpadAction) void {
        const cur = @intFromEnum(self.tab);
        switch (action) {
            .left => {
                if (cur > 0) self.setTab(@enumFromInt(cur - 1)) else self.openDrawer();
            },
            .right => {
                if (cur + 1 < types.FilterTab.count) self.setTab(@enumFromInt(cur + 1));
            },
            .down, .select => {
                if (self.tab.hasCategoryStrip()) {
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
        const idx_ptr: *usize = if (self.tab == .lists) &self.list_idx else &self.genre_idx;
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
                    self.focus_zone = if (self.tab.hasCategoryStrip()) .category_strip else .top_tabs;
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
                    const from_cw = !in_search and self.tab == .continue_watching;
                    if (from_cw or !item.isEpisodic()) {
                        self.emitPlayMedia(item, false);
                    } else {
                        self.openSeries(item, .browse);
                    }
                }
            },
            .play_pause => {
                if (self.focusedItem()) |item| {
                    self.stopTrailerIfActive();
                    self.emitPlayMedia(item, false);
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
                    self.focus_zone = .top_tabs;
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
            self.requestFeed(self.feed_page + 1, true);
        }
    }

    /// The current genre/list/trending feed never arrived (failed or timed out): ask again.
    fn retryFeedIfMissing(self: *AppState) void {
        if (self.tab == .continue_watching or !self.section.isBrowsable()) return;
        if (self.feedPendingForCurrent()) return;
        var key_buf: [96]u8 = undefined;
        const want = self.desiredFeedKey(&key_buf);
        if (want.len == 0) return;
        const cached = if (self.feed) |*f| std.mem.eql(u8, f.id, want) else false;
        if (!cached) self.requestFeed(1, false);
    }

    fn requestFeed(self: *AppState, page: u32, append: bool) void {
        var key_buf: [96]u8 = undefined;
        const key = self.desiredFeedKey(&key_buf);
        if (key.len == 0) return;
        var buf: [256]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"load_feed\",\"feed\":") catch return;
        std.json.encodeJsonString(key, .{}, w) catch return;
        std.fmt.format(w, ",\"page\":{d},\"append\":{s}}}", .{ page, if (append) "true" else "false" }) catch return;
        self.pushCommand(fbs.getWritten());
        self.feed_loading = true;
        self.feed_loading_secs = 0.0;
        self.feed_failed = false;
        const n = @min(key.len, self.pending_feed_key_buf.len);
        @memcpy(self.pending_feed_key_buf[0..n], key[0..n]);
        self.pending_feed_key_len = n;
    }

    // ---------------------------------------------------------------- Settings
    /// Builds the visible rows for the active Settings tab, tucking child options cleanly
    /// under their parent gate (`sub_lang` under `sub_default != off`, `sub_opacity` under
    /// `sub_style == glass`, and `sub_speaker_sfx` under `stream_styling == velvet`).
    pub fn settingsRows(self: *const AppState, buf: *[SETTINGS_MAX_ROWS]types.SettingsRowId) []const types.SettingsRowId {
        var n: usize = 0;
        switch (self.settings_tab) {
            .playback => {
                buf[n] = .audio_output;
                n += 1;
                buf[n] = .audio_lang;
                n += 1;
                buf[n] = .nav_sound;
                n += 1;
                buf[n] = .seek_step;
                n += 1;
                buf[n] = .instant_trailer;
                n += 1;
                buf[n] = .reduced_motion;
                n += 1;
            },
            .subtitles => {
                buf[n] = .sub_default;
                n += 1;
                if (self.subtitle_default != .off) {
                    buf[n] = .sub_lang;
                    n += 1;
                }
                buf[n] = .sub_style;
                n += 1;
                if (self.subtitle_style == .glass) {
                    buf[n] = .sub_opacity;
                    n += 1;
                }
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
                buf[n] = .reconnect_brain;
                n += 1;
                buf[n] = .refresh_library;
                n += 1;
            },
            .system => {
                buf[n] = .clear_cache;
                n += 1;
                buf[n] = .reset_settings;
                n += 1;
                buf[n] = .device_codecs;
                n += 1;
                buf[n] = .about_velvet;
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

    fn clampSettingsIdx(self: *AppState) void {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        if (rows.len == 0) {
            self.settings_idx = 0;
        } else if (self.settings_idx >= rows.len) {
            self.settings_idx = rows.len - 1;
        }
        self.updateSettingsScroll(false);
    }

    pub fn settingsRowHeight(row: types.SettingsRowId) f32 {
        return if (row.isTucked()) SETTINGS_SUBROW_H else SETTINGS_ROW_H;
    }

    pub fn settingsContentHeight(self: *const AppState) f32 {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        var h: f32 = 0.0;
        for (rows, 0..) |r, i| {
            if (i > 0) h += SETTINGS_ROW_GAP;
            h += settingsRowHeight(r);
        }
        return h;
    }

    fn updateSettingsScroll(self: *AppState, snap: bool) void {
        var buf: [SETTINGS_MAX_ROWS]types.SettingsRowId = undefined;
        const rows = self.settingsRows(&buf);
        const total_h = self.settingsContentHeight();
        const max_scroll = @max(0.0, total_h - SETTINGS_LIST_HEIGHT);
        if (max_scroll <= 0.5 or rows.len == 0) {
            if (snap or self.reduced_motion) self.settings_scroll_y.snap(0.0) else self.settings_scroll_y.setTarget(0.0, false);
            return;
        }
        const idx = @min(self.settings_idx, rows.len - 1);
        var row_top: f32 = 0.0;
        for (rows[0..idx]) |r| row_top += settingsRowHeight(r) + SETTINGS_ROW_GAP;
        const row_bot = row_top + settingsRowHeight(rows[idx]);
        var target = self.settings_scroll_y.target;
        const margin: f32 = 24.0;
        if (row_top < target + margin) {
            target = @max(0.0, row_top - margin);
        } else if (row_bot > target + SETTINGS_LIST_HEIGHT - margin) {
            target = row_bot - (SETTINGS_LIST_HEIGHT - margin);
        }
        target = std.math.clamp(target, 0.0, max_scroll);
        if (snap or self.reduced_motion) self.settings_scroll_y.snap(target) else self.settings_scroll_y.setTarget(target, false);
    }

    fn setSettingsTab(self: *AppState, next: types.SettingsTab) void {
        if (next == self.settings_tab) return;
        self.settings_tab = next;
        self.settings_idx = 0;
        self.settings_reset_armed = false;
        self.updateSettingsScroll(true);
    }

    fn handleSettingsTabsDpad(self: *AppState, action: types.DpadAction) void {
        const cur = @intFromEnum(self.settings_tab);
        switch (action) {
            .left => {
                if (cur > 0) {
                    self.setSettingsTab(@enumFromInt(cur - 1));
                } else {
                    self.openDrawer();
                }
            },
            .right => {
                if (cur + 1 < types.SettingsTab.count) {
                    self.setSettingsTab(@enumFromInt(cur + 1));
                }
            },
            .down, .select => {
                self.focus_zone = .content_grid;
                self.clampSettingsIdx();
            },
            .back, .long_select => self.openDrawer(),
            else => {},
        }
    }

    fn activateSettingsRow(self: *AppState, row: types.SettingsRowId, allow_actions: bool) void {
        if (row != .reset_settings) self.settings_reset_armed = false;
        switch (row) {
            .audio_output => {
                self.audio_output = self.audio_output.next();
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
            .sub_style => {
                self.subtitle_style = self.subtitle_style.next();
                self.clampSettingsIdx();
                self.emitSubtitleSettings();
            },
            .sub_opacity => {
                self.subtitle_opacity = self.subtitle_opacity.next();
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
            .device_codecs, .about_velvet => {},
        }
    }

    fn resetAllSettings(self: *AppState) void {
        self.audio_output = .auto;
        self.audio_lang = .device_default;
        self.nav_sound = .velvet_felt;
        self.seek_step = .s15;
        self.instant_trailer_enabled = false;
        self.setReducedMotion(false);
        self.subtitle_default = .on;
        self.subtitle_lang = .device_default;
        self.subtitle_style = .glass;
        self.subtitle_opacity = .default;
        self.subtitle_size = .default;
        self.subtitle_position = .default;
        self.stream_styling = .velvet;
        self.speaker_sfx_styling = true;
        self.pushCommand("{\"cmd\":\"reset_settings\"}");
        self.emitPlaybackSettings();
        self.emitSubtitleSettings();
        self.emitNavSoundSetting();
        self.syncCaptionSafeRect();
        self.clampSettingsIdx();
    }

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
                } else {
                    self.focus_zone = .settings_tabs;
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
                    self.activateSettingsRow(row, false);
                }
            },
            .select => {
                if (count > 0) {
                    const row = rows[@min(self.settings_idx, count - 1)];
                    self.activateSettingsRow(row, true);
                }
            },
            .back => {
                self.settings_reset_armed = false;
                self.focus_zone = .settings_tabs;
            },
            .left, .long_select => self.openDrawer(),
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
            var z = self.pairing.return_zone;
            if (z == .pairing_modal or z == .source_picker or z == .playback_osd) z = self.sectionHomeZone();
            self.focus_zone = z;
            self.ensureValidBrowseFocus();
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
            .select => switch (@as(PairingAction, @enumFromInt(@min(self.pairing.action_idx, PairingAction.count - 1)))) {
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
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"search\",\"query\":") catch return;
        std.json.encodeJsonString(self.searchQuery(), .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }

    fn handleSearchFiltersDpad(self: *AppState, action: types.DpadAction) void {
        const cur = @intFromEnum(self.search_filter);
        switch (action) {
            .left => {
                if (cur > 0) {
                    self.search_filter = @enumFromInt(cur - 1);
                    self.focused_item_idx = 0;
                    self.syncFocusTargets(false);
                    self.snapGridScroll();
                } else {
                    self.openDrawer();
                }
            },
            .right => {
                if (cur + 1 < types.SearchFilter.count) {
                    self.search_filter = @enumFromInt(cur + 1);
                    self.focused_item_idx = 0;
                    self.syncFocusTargets(false);
                    self.snapGridScroll();
                } else {
                    self.enterSearchResults();
                }
            },
            .up, .back => self.focus_zone = .search_keyboard,
            .select => self.enterSearchResults(),
            else => {},
        }
    }

    // ---------------------------------------------------------------- Detail & Trailer sheet
    pub fn openDetail(self: *AppState, item: *const types.MediaItem) void {
        self.openDetailEx(item, .browse, true);
    }

    pub fn openDetailForTrailer(self: *AppState, item: *const types.MediaItem, return_mode: types.ScreenMode) void {
        self.openDetailEx(item, return_mode, false);
    }

    fn openDetailEx(
        self: *AppState,
        item: *const types.MediaItem,
        return_mode: types.ScreenMode,
        trailer_muted: bool,
    ) void {
        self.stopTrailerIfActive();
        const copy = item.clone(self.allocator) catch return;
        if (self.detail_item) |*old| old.deinit(self.allocator);
        self.detail_item = copy;
        self.detail_return_mode = return_mode;
        if (return_mode == .browse and self.screen_mode == .browse) self.detail_return_zone = self.focus_zone;
        self.screen_mode = .detail;
        self.focus_zone = .detail_actions;
        self.detail_action_idx = 0;
        self.trailer_muted = trailer_muted;
        if (self.detail_item.?.hasTrailer()) self.emitPlayTrailer(&self.detail_item.?, trailer_muted, true);
        self.syncFocusTargets(false);
    }

    pub fn closeDetail(self: *AppState) void {
        self.stopTrailerIfActive();
        if (self.detail_item) |*d| d.deinit(self.allocator);
        self.detail_item = null;
        if (self.detail_return_mode == .series_detail and self.series.item != null) {
            self.screen_mode = .series_detail;
            self.focus_zone = .series_episodes;
            self.syncSeriesTargets(false);
            return;
        }
        self.screen_mode = .browse;
        self.focus_zone = self.detail_return_zone;
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
    }

    fn handleDetailDpad(self: *AppState, action: types.DpadAction) void {
        var abuf: [5]types.DetailAction = undefined;
        const actions = self.detailActions(&abuf);
        if (actions.len == 0) {
            if (action == .back) self.closeDetail();
            return;
        }
        const idx = @min(self.detail_action_idx, actions.len - 1);
        switch (action) {
            .left => {
                if (idx % 2 == 1) self.detail_action_idx = idx - 1;
            },
            .right => {
                if (idx % 2 == 0 and idx + 1 < actions.len) self.detail_action_idx = idx + 1;
            },
            .up => {
                if (idx >= 2) self.detail_action_idx = idx - 2;
            },
            .down => {
                if (idx + 2 < actions.len) {
                    self.detail_action_idx = idx + 2;
                } else if (idx / 2 < (actions.len - 1) / 2) {
                    // Last row has a single button: drop straight down into it.
                    self.detail_action_idx = actions.len - 1;
                }
            },
            .select => self.runDetailAction(actions[idx]),
            .play_pause => self.runDetailAction(.play),
            .trailer => self.runDetailAction(.trailer_audio),
            .back => self.closeDetail(),
            else => {},
        }
    }

    fn runDetailAction(self: *AppState, act: types.DetailAction) void {
        const item: *const types.MediaItem = if (self.detail_item) |*d| d else return;
        switch (act) {
            .play => {
                self.stopTrailerIfActive();
                self.emitPlayMedia(item, false);
            },
            .play_from_beginning => {
                self.stopTrailerIfActive();
                self.emitPlayMedia(item, true);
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
        }
    }

    // ---------------------------------------------------------------- Seasons & Episodes
    pub fn openSeries(self: *AppState, item: *const types.MediaItem, return_mode: types.ScreenMode) void {
        self.stopTrailerIfActive();
        const copy = item.clone(self.allocator) catch return;
        self.series.clear(self.allocator);
        self.series.item = copy;
        self.series.tmdb_id = item.ids.tmdb orelse parseTrailingId(item.id);
        self.series.setMediaId(item.id);
        self.series.loading = true;
        self.series.loading_secs = 0.0;
        self.series_return_mode = return_mode;
        if (return_mode == .browse) self.series_return_zone = self.focus_zone;
        self.screen_mode = .series_detail;
        self.focus_zone = .series_episodes;
        self.season_idx = 0;
        self.episode_idx = 0;
        self.syncSeriesTargets(true);
        self.emitLoadSeries();
    }

    fn emitLoadSeries(self: *AppState) void {
        var buf: [256]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        std.fmt.format(w, "{{\"cmd\":\"load_series\",\"tmdb_id\":{d},\"media_id\":", .{self.series.tmdb_id}) catch return;
        std.json.encodeJsonString(self.series.mediaId(), .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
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
        if (self.series_return_mode == .detail and self.detail_item != null) {
            self.screen_mode = .detail;
            self.focus_zone = .detail_actions;
            if (self.detail_item.?.hasTrailer()) self.emitPlayTrailer(&self.detail_item.?, self.trailer_muted, true);
        } else {
            self.screen_mode = .browse;
            self.focus_zone = self.series_return_zone;
        }
        self.clampSelection();
        self.ensureValidBrowseFocus();
        self.syncFocusTargets(false);
    }

    fn seriesMatches(self: *const AppState, media_id: []const u8, tmdb: u64) bool {
        if (self.screen_mode != .series_detail) return false;
        if (self.series.media_id_len == 0 and self.series.tmdb_id == 0) return true;
        if (tmdb != 0 and tmdb == self.series.tmdb_id) return true;
        return std.mem.eql(u8, media_id, self.series.mediaId());
    }

    fn pickInitialEpisode(self: *const AppState) usize {
        const eps = self.series.episodes;
        if (eps.len == 0) return 0;
        if (self.series.next_up) |n| {
            if (n.season == self.series.active_season) {
                for (eps, 0..) |e, i| if (e.episode == n.episode) return i;
            }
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
        switch (action) {
            .up => {
                if (self.episode_idx > 0) {
                    self.episode_idx -= 1;
                    self.syncSeriesTargets(false);
                }
            },
            .down => {
                if (self.episode_idx + 1 < n) {
                    self.episode_idx += 1;
                    self.syncSeriesTargets(false);
                }
            },
            .left => {
                if (self.series.seasons.len > 0) {
                    self.focus_zone = .series_seasons;
                    self.season_idx = self.series.activeSeasonIndex();
                }
            },
            .select, .play_pause => {
                if (self.focusedEpisode()) |ep| {
                    self.emitPlayEpisode(ep);
                } else if (self.series.load_failed) {
                    self.retrySeriesLoad();
                }
            },
            .long_select => {
                if (self.focusedEpisode()) |ep| {
                    const show = if (self.series.item) |*it| it.title else "";
                    var tbuf: [160]u8 = undefined;
                    const title = std.fmt.bufPrint(&tbuf, "{s} · S{d} E{d}", .{ show, ep.season, ep.episode }) catch show;
                    self.openSourcePicker(self.series.mediaId(), title, ep.season, ep.episode);
                }
            },
            .back => self.closeSeries(),
            .trailer => if (self.series.item) |item| self.openDetailForTrailer(&item, .series_detail),
            else => {},
        }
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
        types.freeEpisodes(self.allocator, self.series.episodes);
        self.series.episodes = &.{};
        self.series.loading = true;
        self.series.load_failed = false;
        self.series.loading_secs = 0.0;
        self.episode_idx = 0;
        self.syncSeriesTargets(true);
        var buf: [128]u8 = undefined;
        const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"load_season\",\"tmdb_id\":{d},\"season\":{d}}}", .{ self.series.tmdb_id, season }) catch return;
        self.pushCommand(cmd);
    }

    /// Expansion (0..1) of absolute episode row `idx`; slots alias every 64 rows, so a slot only counts
    /// for the row that currently owns it (One Piece: row 64 never expands row 0).
    pub fn episodeExpand(self: *const AppState, idx: usize) f32 {
        const slot = idx % MAX_EPISODE_ANIM;
        if (self.episode_expand_tag[slot] != idx) return 0.0;
        return self.episode_expand[slot].value;
    }

    fn syncSeriesTargets(self: *AppState, snap: bool) void {
        const s = snap or self.reduced_motion;
        const focus_slot = self.episode_idx % MAX_EPISODE_ANIM;
        if (self.series.episodes.len > 0 and self.episode_expand_tag[focus_slot] != self.episode_idx) {
            // Re-tag the slot for the newly focused row, starting collapsed so it springs open cleanly.
            self.episode_expand_tag[focus_slot] = self.episode_idx;
            self.episode_expand[focus_slot].snap(0.0);
        }
        for (0..MAX_EPISODE_ANIM) |i| {
            const target: f32 = if (i == focus_slot and self.series.episodes.len > 0) 1.0 else 0.0;
            if (s) self.episode_expand[i].snap(target) else self.episode_expand[i].setTarget(target, false);
        }
        const pitch = EPISODE_ROW_COMPACT + EPISODE_ROW_GAP;
        const target_scroll: f32 = if (self.episode_idx >= 2) @as(f32, @floatFromInt(self.episode_idx - 1)) * pitch else 0.0;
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
            .select => {
                if (self.source_picker.response) |resp| {
                    if (self.source_picker.selected_idx < resp.candidates.len) {
                        const cand = &resp.candidates[self.source_picker.selected_idx];
                        self.emitPlayStream(cand);
                        self.closeSourcePicker();
                    }
                }
            },
            .back => self.closeSourcePicker(),
            else => {},
        }
    }

    fn applyTapSkip(self: *AppState, dir: i8) void {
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
        const base_pos = self.playback.displayPosSecs(self.seek_step);
        const step_f: f32 = @floatFromInt(self.seek_step.secs());
        const target = self.playback.clampPos(base_pos + @as(f32, @floatFromInt(dir)) * step_f);
        self.playback.skip_active = false;
        self.playback.skip_step_idx = 0;
        self.playback.skip_commit_timer = 0.0;
        self.playback.skip_linger_secs = 0.0;
        self.playback.skip_last_delta_secs = 0;
        self.playback.pos_secs = target;
        self.playback.seek_settle_target_secs = target;
        self.playback.seek_settle_secs = SEEK_SETTLE_SECS;
        var buf: [64]u8 = undefined;
        const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.2},\"relative\":false}}", .{target}) catch return;
        self.pushCommand(cmd);
    }

    fn commitPendingSkip(self: *AppState, keep_linger: bool) void {
        if (!self.playback.skip_active) return;
        const delta = self.seek_step.tapDeltaSecs(self.playback.skip_step_idx);
        const target = self.playback.displayPosSecs(self.seek_step);
        self.playback.skip_active = false;
        self.playback.skip_step_idx = 0;
        self.playback.skip_commit_timer = 0.0;
        if (delta == 0) {
            self.playback.skip_linger_secs = 0.0;
            self.playback.skip_last_delta_secs = 0;
            return;
        }
        self.playback.pos_secs = target;
        self.playback.seek_settle_target_secs = target;
        self.playback.seek_settle_secs = SEEK_SETTLE_SECS;
        self.playback.skip_last_delta_secs = delta;
        self.playback.skip_linger_secs = if (keep_linger) SKIP_LINGER_SECS else 0.0;
        var buf: [64]u8 = undefined;
        const cmd = std.fmt.bufPrint(&buf, "{{\"cmd\":\"seek\",\"secs\":{d:.2},\"relative\":false}}", .{target}) catch return;
        self.pushCommand(cmd);
    }

    fn handlePlaybackOsdDpad(self: *AppState, action: types.DpadAction, is_repeat: bool) void {
        if (action == .back) {
            if (self.isOsdVisible()) {
                self.dismissOsd();
            } else {
                self.stopPlayback();
            }
            return;
        }
        self.wakeOsd();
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
                    const idx = @intFromEnum(self.playback.osd_control);
                    if (idx > 1) self.playback.osd_control = @enumFromInt(idx - 1);
                }
            },
            .right => {
                if (self.playback.osd_control == .scrub) {
                    if (is_repeat) self.applyHoldScrub(1) else self.applyTapSkip(1);
                } else {
                    const idx = @intFromEnum(self.playback.osd_control);
                    if (idx + 1 < types.OsdControl.count) self.playback.osd_control = @enumFromInt(idx + 1);
                }
            },
            .down => {
                self.commitPendingSkip(false);
                if (self.playback.osd_control == .scrub) self.playback.osd_control = .play_pause;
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
                    .sources => self.openSourcePickerForPlayback(),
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

    pub fn railSubtitleRows(self: *const AppState, buf: *[RAIL_MAX_ROWS]RailSubRow) []const RailSubRow {
        var n: usize = 0;
        const tracks = self.playback.subtitle_tracks;
        const pref_count = self.railPreferredSubCount();
        const other_count = self.railOtherSubCount();

        if (tracks.len > 0) {
            buf[n] = .off;
            n += 1;
            for (tracks, 0..) |t, i| {
                if (t.preferred and n < RAIL_MAX_ROWS) {
                    buf[n] = .{ .track = i };
                    n += 1;
                }
            }
            if (pref_count > 0) {
                if (other_count > 0 and n < RAIL_MAX_ROWS) {
                    buf[n] = .toggle_other;
                    n += 1;
                    if (self.playback_rail.other_langs_expanded) {
                        for (tracks, 0..) |t, i| {
                            if (!t.preferred and n < RAIL_MAX_ROWS) {
                                buf[n] = .{ .track = i };
                                n += 1;
                            }
                        }
                    }
                }
            } else {
                // Zero preferred-language tracks (e.g. Chinese-only release): show all languages immediately.
                for (tracks, 0..) |_, i| {
                    if (n < RAIL_MAX_ROWS) {
                        buf[n] = .{ .track = i };
                        n += 1;
                    }
                }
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

    pub fn railStyleRows(self: *const AppState, buf: *[6]RailStyleRow) []const RailStyleRow {
        var n: usize = 0;
        buf[n] = .style;
        n += 1;
        if (self.subtitle_style == .glass) {
            buf[n] = .opacity;
            n += 1;
        }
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

    pub fn openPlaybackRail(self: *AppState, tab: types.PlaybackRailTab) void {
        self.commitPendingSkip(false);
        self.playback_rail.open = true;
        self.playback_rail.tab = tab;
        self.playback_rail.slide.set(true, self.reduced_motion);
        // Hide bottom OSD so the movie stays clean while the right rail is open.
        self.playback.osd_timer = 0.0;
        self.osd_alpha.setTarget(0.0, self.reduced_motion);
        self.focus_zone = .playback_rail_list;

        if (tab == .subtitles) {
            // Auto-expand Other languages if the active track lives there or if no preferred track exists.
            var active_in_other = false;
            for (self.playback.subtitle_tracks) |t| {
                if (t.selected and !t.preferred) active_in_other = true;
            }
            self.playback_rail.other_langs_expanded = active_in_other or
                (self.railPreferredSubCount() == 0 and self.playback.subtitle_tracks.len > 0);
        }

        self.focusActiveRailRow();
        self.playback_rail.scroll_y.snap(self.playback_rail.scroll_y.target);
        self.syncCaptionSafeRect();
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
        }
        self.syncCaptionSafeRect();
    }

    fn focusActiveRailRow(self: *AppState) void {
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
        }
        self.updatePlaybackRailScroll();
    }

    fn railCurrentRowCount(self: *const AppState) usize {
        return switch (self.playback_rail.tab) {
            .subtitles => blk: {
                var buf: [RAIL_MAX_ROWS]RailSubRow = undefined;
                break :blk self.railSubtitleRows(&buf).len;
            },
            .audio => self.railAudioRowCount(),
            .style => blk: {
                var buf: [6]RailStyleRow = undefined;
                break :blk self.railStyleRows(&buf).len;
            },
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
        const total_h = @as(f32, @floatFromInt(count)) * RAIL_ROW_PITCH + 88.0;
        const max_scroll = @max(0.0, total_h - RAIL_LIST_HEIGHT);
        const row_top = @as(f32, @floatFromInt(idx)) * RAIL_ROW_PITCH;
        const row_bot = row_top + RAIL_ROW_H + 36.0;
        var target = self.playback_rail.scroll_y.target;
        if (row_top < target) target = row_top;
        if (row_bot > target + RAIL_LIST_HEIGHT) target = row_bot - RAIL_LIST_HEIGHT;
        self.playback_rail.scroll_y.setTarget(std.math.clamp(target, 0.0, max_scroll), self.reduced_motion);
    }

    fn handlePlaybackRailDpad(self: *AppState, action: types.DpadAction) void {
        if (action == .back) {
            self.closePlaybackRail();
            return;
        }
        if (action == .play_pause) {
            self.playback.paused = !self.playback.paused;
            self.pushCommand("{\"cmd\":\"playback_toggle\"}");
            return;
        }

        if (self.focus_zone == .playback_rail_tabs) {
            switch (action) {
                .left => {
                    const idx = @intFromEnum(self.playback_rail.tab);
                    if (idx > 0) {
                        self.playback_rail.tab = @enumFromInt(idx - 1);
                        self.focusActiveRailRow();
                    } else {
                        self.closePlaybackRail();
                    }
                },
                .right => {
                    const idx = @intFromEnum(self.playback_rail.tab);
                    if (idx + 1 < types.PlaybackRailTab.count) {
                        self.playback_rail.tab = @enumFromInt(idx + 1);
                        self.focusActiveRailRow();
                    }
                },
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
            .left => self.closePlaybackRail(),
            .right => {
                if (self.playback_rail.tab == .style) {
                    self.activateRailStyleRow();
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
        }
    }

    fn activateRailStyleRow(self: *AppState) void {
        var buf: [6]RailStyleRow = undefined;
        const rows = self.railStyleRows(&buf);
        if (self.playback_rail.selected_idx >= rows.len) return;
        switch (rows[self.playback_rail.selected_idx]) {
            .style => self.subtitle_style = self.subtitle_style.next(),
            .opacity => self.subtitle_opacity = self.subtitle_opacity.next(),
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
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"select_subtitle\",\"id\":") catch return;
        std.json.encodeJsonString(id, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }

    fn emitSelectAudio(self: *AppState, id: []const u8) void {
        var buf: [256]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"select_audio\",\"id\":") catch return;
        std.json.encodeJsonString(id, .{}, w) catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }

    pub fn lastPlayMediaId(self: *const AppState) []const u8 {
        return self.last_play_media_buf[0..self.last_play_media_len];
    }

    fn formatPickerTitle(base: []const u8, season: ?u16, episode: ?u16, buf: *[160]u8) []const u8 {
        if (season) |s| {
            if (episode) |e| {
                if (base.len > 0 and std.mem.indexOf(u8, base, " · S") == null) {
                    return std.fmt.bufPrint(buf, "{s} · S{d} E{d}", .{ base, s, e }) catch base[0..types.utf8FloorLen(base, buf.len)];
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
        if (self.last_play_media_len > 0) {
            const raw_title = if (self.playback.title().len > 0) self.playback.title() else self.lastPlayMediaId();
            var tbuf: [160]u8 = undefined;
            const t = formatPickerTitle(raw_title, self.last_play_season, self.last_play_episode, &tbuf);
            var mbuf: [96]u8 = undefined;
            const m = mbuf[0..self.last_play_media_len];
            @memcpy(m, self.lastPlayMediaId());
            self.openSourcePicker(m, t, self.last_play_season, self.last_play_episode);
            return;
        }
        if (self.playback.active) {
            // Playback started outside the engine (e.g. phone remote on fresh boot): open using the
            // playing title, never an unrelated browse card, and let Kotlin's reply supply the exact target.
            const raw_title = if (self.playback.title().len > 0) self.playback.title() else "Current playback";
            var tbuf: [160]u8 = undefined;
            const t = formatPickerTitle(raw_title, null, null, &tbuf);
            const fallback_id = if (self.contextItem()) |item| item.id else "playing";
            var mbuf: [96]u8 = undefined;
            const mn = @min(fallback_id.len, mbuf.len);
            @memcpy(mbuf[0..mn], fallback_id[0..mn]);
            self.openSourcePicker(mbuf[0..mn], t, null, null);
            return;
        }
        if (self.contextItem()) |item| self.openSourcePickerFor(item);
    }

    pub fn openSourcePickerFor(self: *AppState, item: *const types.MediaItem) void {
        var season: ?u16 = null;
        var episode: ?u16 = null;
        if (item.progress) |p| {
            season = p.season;
            episode = p.episode;
        }
        var tbuf: [160]u8 = undefined;
        const title = formatPickerTitle(item.title, season, episode, &tbuf);
        self.openSourcePicker(item.id, title, season, episode);
    }

    pub fn openSourcePicker(self: *AppState, media_id: []const u8, title: []const u8, season: ?u16, episode: ?u16) void {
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
        self.source_picker.selected_idx = 0;
        self.source_picker.scroll_y.snap(0.0);
        if (self.source_picker.response) |*old| old.deinit(self.allocator);
        self.source_picker.response = null;
        self.source_picker.setTargetMedia(media_id, title);
        self.source_picker.overlay_alpha.setTarget(1.0, self.reduced_motion);
        self.focus_zone = .source_picker;
        self.syncCaptionSafeRect();

        var buf: [512]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"fetch_streams\",\"media_id\":") catch return;
        std.json.encodeJsonString(media_id, .{}, w) catch return;
        if (season) |s| std.fmt.format(w, ",\"season\":{d}", .{s}) catch return;
        if (episode) |e| std.fmt.format(w, ",\"episode\":{d}", .{e}) catch return;
        std.fmt.format(w, ",\"request_id\":{d}}}", .{req_id}) catch return;
        self.pushCommand(fbs.getWritten());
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
        if (self.playback.active) {
            self.focus_zone = .playback_osd;
        } else if (was_open) {
            var z = self.source_picker.return_zone;
            // Opened from the OSD but playback has since ended: never strand focus on an invisible OSD.
            if (z == .playback_osd or z == .source_picker) z = self.playback_return_zone;
            if (z == .playback_osd or z == .source_picker) z = self.sectionHomeZone();
            self.focus_zone = z;
            self.ensureValidBrowseFocus();
        }
        self.syncCaptionSafeRect();
    }

    fn updateSourcePickerScroll(self: *AppState) void {
        const visible_rows: usize = 5;
        if (self.source_picker.selected_idx >= visible_rows) {
            const scroll = @as(f32, @floatFromInt(self.source_picker.selected_idx - visible_rows + 1)) * SOURCE_ROW_PITCH;
            self.source_picker.scroll_y.setTarget(scroll, self.reduced_motion);
        } else {
            self.source_picker.scroll_y.setTarget(0.0, self.reduced_motion);
        }
    }

    fn onFocusedCardMoved(self: *AppState) void {
        self.stopTrailerIfActive();
        self.trailer_dwell_secs = 0.0;
        self.trailer_requested_for_focus = false;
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

    fn syncFocusTargets(self: *AppState, snap: bool) void {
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
        // the next row peeking below so the wall reads as infinite).
        self.grid_scroll_y.setTarget(self.gridScrollTarget(), s);
        self.syncBackdrop(snap);
    }

    pub fn gridRowPitch(self: *const AppState) f32 {
        if (self.section == .search) return SEARCH_ROW_PITCH;
        if (self.isLandscapeMode()) return LANDSCAPE_ROW_PITCH;
        return POSTER_ROW_PITCH;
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

    fn syncBackdrop(self: *AppState, snap: bool) void {
        if (self.heroItem()) |item| {
            if (snap) self.palette.snap(item.palette) else self.palette.setTarget(item.palette);
            const next_key = item.backdrop_path orelse item.landscape_path orelse item.poster_path orelse item.id;
            const next_seed = hashSeed(item.id);
            if (!std.mem.eql(u8, next_key, self.currBackdropKey()) or next_seed != self.curr_backdrop_seed) {
                @memcpy(self.prev_backdrop_key_buf[0..self.curr_backdrop_key_len], self.curr_backdrop_key_buf[0..self.curr_backdrop_key_len]);
                self.prev_backdrop_key_len = self.curr_backdrop_key_len;
                self.prev_backdrop_seed = self.curr_backdrop_seed;
                const n = @min(next_key.len, self.curr_backdrop_key_buf.len);
                @memcpy(self.curr_backdrop_key_buf[0..n], next_key[0..n]);
                self.curr_backdrop_key_len = n;
                self.curr_backdrop_seed = next_seed;
                if (snap) {
                    self.backdrop_crossfade.snap(1.0);
                } else {
                    self.backdrop_crossfade.snap(0.0);
                    self.backdrop_crossfade.setTarget(1.0, self.reduced_motion);
                }
            }
        } else {
            if (snap) self.palette.snap(types.AdaptivePalette.default) else self.palette.setTarget(types.AdaptivePalette.default);
        }
    }

    pub fn update(self: *AppState, dt_raw: f32) void {
        const dt = std.math.clamp(dt_raw, 0.0, 0.1);
        self.elapsed_secs += dt;
        self.clock.advance(dt);

        for (&self.card_anims) |*ca| {
            ca.scale.step(dt, self.reduced_motion);
            ca.luminance.step(dt, self.reduced_motion);
            ca.halo.step(dt, self.reduced_motion);
        }
        for (&self.episode_expand) |*e| e.step(dt, self.reduced_motion);
        self.episode_scroll_y.step(dt, self.reduced_motion);
        self.drawer.step(dt, self.reduced_motion);

        self.palette.step(dt, self.reduced_motion);
        self.grid_scroll_y.step(dt, self.reduced_motion);
        self.settings_scroll_y.step(dt, self.reduced_motion);
        self.backdrop_crossfade.step(dt, self.reduced_motion);
        self.source_picker.scroll_y.step(dt, self.reduced_motion);
        self.source_picker.overlay_alpha.step(dt, self.reduced_motion);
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
        self.osd_alpha.step(dt, self.reduced_motion);
        self.playback_rail.slide.step(dt, self.reduced_motion);
        self.playback_rail.scroll_y.step(dt, self.reduced_motion);

        // Request deadlines: dropped network replies never deadlock paging, seasons, pairing or the trailer stage.
        if (self.feed_loading) {
            self.feed_loading_secs += dt;
            if (self.feed_loading_secs >= REQUEST_TIMEOUT_SECS) self.onFeedFailed();
        }
        if (self.series.loading) {
            self.series.loading_secs += dt;
            if (self.series.loading_secs >= REQUEST_TIMEOUT_SECS) self.onSeriesFailed();
        }
        if (self.pairing.loading) {
            self.pairing.loading_secs += dt;
            if (self.pairing.loading_secs >= REQUEST_TIMEOUT_SECS) {
                self.pairing.loading = false;
                self.pairing.loading_secs = 0.0;
                self.pairing.load_failed = true;
            }
        }
        if (self.trailer_active and !self.trailer_surface_ready) {
            self.trailer_wait_secs += dt;
            if (self.trailer_wait_secs >= REQUEST_TIMEOUT_SECS) {
                self.trailer_active = false;
                self.trailer_wait_secs = 0.0;
            }
        }

        // Instant Trailer dwell timer (Browse poster wall only)
        self.trailer_dwelling = false;
        if (self.instant_trailer_enabled and
            !self.trailer_requested_for_focus and
            self.screen_mode == .browse and
            !self.drawer.open and
            !self.playback.active and
            !self.source_picker.open and
            self.focus_zone == .content_grid and
            self.section.isBrowsable() and
            !self.isLandscapeMode())
        {
            if (self.focusedItem()) |item| {
                if (item.hasTrailer()) {
                    self.trailer_dwell_secs += dt;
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

        // Playback OSD 4-second auto-hide + progressive tap-skip commit timer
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
            if (self.playback.seek_settle_secs > 0.0) {
                self.playback.seek_settle_secs = @max(0.0, self.playback.seek_settle_secs - dt);
            }
            if (!self.playback_rail.open) {
                if (!self.playback.paused and self.playback.osd_timer > 0.0) {
                    self.playback.osd_timer -= dt;
                    if (self.playback.osd_timer <= 0.0) {
                        self.playback.osd_timer = 0.0;
                        self.playback.osd_control = .scrub;
                        self.osd_alpha.setTarget(0.0, self.reduced_motion);
                    }
                } else if (self.playback.paused) {
                    self.osd_alpha.setTarget(1.0, self.reduced_motion);
                }
            }
        }
        self.syncCaptionSafeRect();
    }

    pub fn transparentPlayback(self: *const AppState) bool {
        return self.playback.active and self.osd_alpha.value <= 0.01 and
            !self.playback.skip_active and self.playback.skip_linger_secs <= 0.0 and
            !self.playback_rail.open and self.playback_rail.slide.progress <= 0.01 and
            !self.source_picker.open and self.source_picker.overlay_alpha.value <= 0.02 and
            !self.pairing.open and self.pairing.overlay_alpha.value <= 0.02;
    }

    pub fn needsNextFrame(self: *const AppState) bool {
        if (self.feed_loading or self.series.loading or self.pairing.loading or
            (self.trailer_active and !self.trailer_surface_ready) or self.trailer_dwelling or
            self.osd_resume_pending or self.playback_stop_pending) return true;

        if (!self.source_picker.scroll_y.isSettled() or !self.source_picker.overlay_alpha.isSettled() or
            !self.pairing.overlay_alpha.isSettled() or
            (self.source_picker.open and self.source_picker.loading)) return true;

        if (self.playback.active) {
            return self.playback.skip_active or self.playback.skip_linger_secs > 0.0 or
                self.playback.seek_settle_secs > 0.0 or
                (!self.playback_rail.open and !self.playback.paused and self.playback.osd_timer > 0.0) or
                (!self.osd_alpha.isSettled() and (self.osd_alpha.value > 0.01 or self.osd_alpha.target > 0.01)) or
                !self.playback_rail.slide.isSettled() or
                !self.playback_rail.scroll_y.isSettled();
        }

        if (!self.drawer.isSettled() or !self.palette.focus.isSettled() or !self.palette.ambient.isSettled() or
            !self.backdrop_crossfade.isSettled() or !self.grid_scroll_y.isSettled() or
            !self.episode_scroll_y.isSettled() or !self.settings_scroll_y.isSettled()) return true;
        for (&self.card_anims) |*card| {
            if (!card.scale.isSettled() or !card.luminance.isSettled() or !card.halo.isSettled()) return true;
        }
        for (&self.episode_expand) |*expand| {
            if (!expand.isSettled()) return true;
        }
        return self.screen_mode == .browse and self.section == .search and !self.reduced_motion and
            ((self.focus_zone == .search_keyboard and !self.drawerOpen()) or self.searchQuery().len > 0);
    }

    // =============================================================================
    // Outbound commands
    // =============================================================================

    fn emitPlayMedia(self: *AppState, item: *const types.MediaItem, from_beginning: bool) void {
        var season: ?u16 = null;
        var episode: ?u16 = null;
        if (item.progress) |p| {
            season = p.season;
            episode = p.episode;
        }
        self.emitPlayMediaRaw(item.id, season, episode, from_beginning);
    }

    fn emitPlayEpisode(self: *AppState, ep: *const types.EpisodeItem) void {
        self.emitPlayMediaRaw(self.series.mediaId(), ep.season, ep.episode, false);
    }

    fn rememberPlay(self: *AppState, media_id: []const u8, season: ?u16, episode: ?u16) void {
        if (media_id.len == 0) return;
        const n = @min(media_id.len, self.last_play_media_buf.len);
        std.mem.copyForwards(u8, self.last_play_media_buf[0..n], media_id[0..n]);
        self.last_play_media_len = n;
        self.last_play_season = season;
        self.last_play_episode = episode;
    }

    /// Test hook: record a play started outside the browse grid (phone remote, episode row).
    pub fn rememberPlayForTest(self: *AppState, media_id: []const u8, season: ?u16, episode: ?u16) void {
        self.rememberPlay(media_id, season, episode);
    }

    fn emitPlayMediaRaw(self: *AppState, media_id: []const u8, season: ?u16, episode: ?u16, from_beginning: bool) void {
        // Starting playback may trigger an unsolicited "choose a source" picker if no stream auto-plays.
        self.source_picker.dismissed_pending = false;
        self.playback_stop_pending = false;
        self.playback_stop_pending_secs = 0.0;
        self.rememberPlay(media_id, season, episode);
        var buf: [512]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"play_media\",\"media_id\":") catch return;
        std.json.encodeJsonString(media_id, .{}, w) catch return;
        if (season) |s| std.fmt.format(w, ",\"season\":{d}", .{s}) catch return;
        if (episode) |e| std.fmt.format(w, ",\"episode\":{d}", .{e}) catch return;
        if (from_beginning) w.writeAll(",\"start_from_beginning\":true") catch return;
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }

    fn emitPlayStream(self: *AppState, cand: *const types.StreamCandidate) void {
        // 4 KB: signed Debrid URLs routinely exceed 1 KB and must never truncate.
        var buf: [4096]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"play_stream\",\"stream_id\":") catch return;
        std.json.encodeJsonString(cand.id, .{}, w) catch return;
        w.writeAll(",\"url\":") catch return;
        std.json.encodeJsonString(cand.direct_url orelse "", .{}, w) catch return;
        w.writeAll(",\"title\":") catch return;
        std.json.encodeJsonString(self.source_picker.title(), .{}, w) catch return;
        var badge_buf: [160]u8 = undefined;
        const badge = formatStreamBadge(cand, &badge_buf);
        w.writeAll(",\"badge\":") catch return;
        std.json.encodeJsonString(badge, .{}, w) catch return;
        if (self.source_picker.resolve_id) |rid| std.fmt.format(w, ",\"resolve_id\":{d}", .{rid}) catch return;
        w.writeAll("}") catch return;
        self.playback_stop_pending = false;
        self.playback_stop_pending_secs = 0.0;
        self.rememberPlay(self.source_picker.mediaId(), self.source_picker.season, self.source_picker.episode);
        self.pushCommand(fbs.getWritten());
    }

    /// `framed == true` targets the Detail sheet's 16:9 cinema stage (`rect` in 1920x1080 virtual coords).
    fn emitPlayTrailer(self: *AppState, item: *const types.MediaItem, muted: bool, framed: bool) void {
        self.trailer_active = true;
        self.trailer_wait_secs = 0.0;
        var buf: [512]u8 = undefined;
        var fbs = std.io.fixedBufferStream(&buf);
        const w = fbs.writer();
        w.writeAll("{\"cmd\":\"play_trailer\",\"media_id\":") catch return;
        std.json.encodeJsonString(item.id, .{}, w) catch return;
        std.fmt.format(w, ",\"muted\":{s}", .{if (muted) "true" else "false"}) catch return;
        if (framed) {
            const r = TRAILER_STAGE_RECT;
            std.fmt.format(w, ",\"rect\":[{d},{d},{d},{d}]", .{
                @as(i32, @intFromFloat(r[0])), @as(i32, @intFromFloat(r[1])),
                @as(i32, @intFromFloat(r[2])), @as(i32, @intFromFloat(r[3])),
            }) catch return;
        }
        w.writeAll("}") catch return;
        self.pushCommand(fbs.getWritten());
    }
};

fn railContains(items: []const types.MediaItem, id: []const u8) bool {
    for (items) |*it| {
        if (std.mem.eql(u8, it.id, id)) return true;
    }
    return false;
}

/// Extracts the trailing numeric id from keys like "series:105248" (0 if none).
pub fn parseTrailingId(s: []const u8) u64 {
    var i = s.len;
    while (i > 0 and std.ascii.isDigit(s[i - 1])) i -= 1;
    if (i == s.len) return 0;
    return std.fmt.parseInt(u64, s[i..], 10) catch 0;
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
    if (ascii) return allocator.dupeZ(u8, src);

    var out = try std.ArrayList(u8).initCapacity(allocator, src.len + 32);
    errdefer out.deinit();
    const w = out.writer();
    var i: usize = 0;
    while (i < src.len) {
        const b = src[i];
        if (b < 0x80) {
            try out.append(b);
            i += 1;
            continue;
        }
        const n = std.unicode.utf8ByteSequenceLength(b) catch {
            try w.writeAll("\\ufffd");
            i += 1;
            continue;
        };
        if (i + n > src.len) {
            try w.writeAll("\\ufffd");
            i += 1;
            continue;
        }
        const cp = std.unicode.utf8Decode(src[i .. i + n]) catch {
            try w.writeAll("\\ufffd");
            i += 1;
            continue;
        };
        if (cp <= 0xFFFF) {
            try std.fmt.format(w, "\\u{x:0>4}", .{@as(u16, @intCast(cp))});
        } else {
            const v = cp - 0x10000;
            const hi: u16 = @intCast(0xD800 + (v >> 10));
            const lo: u16 = @intCast(0xDC00 + (v & 0x3FF));
            try std.fmt.format(w, "\\u{x:0>4}\\u{x:0>4}", .{ hi, lo });
        }
        i += n;
    }
    return out.toOwnedSliceSentinel(0);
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
    var out = try std.ArrayList(u8).initCapacity(allocator, src.len);
    errdefer out.deinit();
    var i: usize = 0;
    while (i < src.len) {
        const b = src[i];
        if (b == 0xC0 and i + 1 < src.len and src[i + 1] == 0x80) {
            try out.append(' '); // embedded NUL: never valid raw inside JSON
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
                try out.appendSlice(enc[0..n]);
                i += 6;
                continue;
            }
            try out.appendSlice("\xEF\xBF\xBD");
            i += 3;
            continue;
        }
        if (b == 0xED and i + 2 < src.len and (src[i + 1] & 0xF0) == 0xB0) {
            try out.appendSlice("\xEF\xBF\xBD"); // lone low surrogate
            i += 3;
            continue;
        }
        try out.append(b);
        i += 1;
    }
    return try out.toOwnedSlice();
}
