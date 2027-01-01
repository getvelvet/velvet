//! Fixed-layout `extern struct` read directly from Wasm linear memory by the web shell.
//! Uses ONLY `u32` and `f32` (never `i64`) for Chromium 68 / webOS 5 / Tizen 5.5 compatibility.

const std = @import("std");
const state_mod = @import("../core/state.zig");
const AppState = state_mod.AppState;

/// Bumped whenever the FrameBlock layout, the region list, or a region's JSON shape changes.
/// v2: `hero` and `grid` split out of `browse`; `prev_backdrop` dropped from `chrome`.
/// v3: personal viewer switcher, Radar actions, conditional Newly Ready tab.
/// v4: the `feed` argument and `velvet_feed_failed` carry the `gen` of the answered `load_feed`.
/// v5: folder cards (`collection` screen and region), and extras in `detail` and `series`.
pub const ABI_VERSION: u32 = 5;
pub const REGION_COUNT: usize = 13;

pub const Region = enum(u5) {
    chrome = 0,
    browse = 1,
    detail = 2,
    series = 3,
    picker = 4,
    overlays = 5,
    playback = 6,
    settings = 7,
    search = 8,
    wall = 9,
    /// Focused title (full item + "Ends at"); the only content region a wall focus move dirties.
    hero = 10,
    /// Slim poster-wall cards; null outside browsable sections.
    grid = 11,
    /// The videos behind a folder card.
    collection = 12,

    pub fn bit(self: Region) u32 {
        return @as(u32, 1) << @backingInt(self);
    }
};

pub const OVERLAY_DRAWER: u32 = 1 << 0;
pub const OVERLAY_SOURCE_PICKER: u32 = 1 << 1;
pub const OVERLAY_PAIRING: u32 = 1 << 2;
pub const OVERLAY_RESUME: u32 = 1 << 3;
pub const OVERLAY_PLAYBACK: u32 = 1 << 4;
pub const OVERLAY_PLAYBACK_RAIL: u32 = 1 << 5;
pub const OVERLAY_UP_NEXT: u32 = 1 << 6;
pub const OVERLAY_SKIP_SEG: u32 = 1 << 7;
pub const OVERLAY_EPISODE_TRAY: u32 = 1 << 8;
pub const OVERLAY_POST_EPISODE: u32 = 1 << 9;
pub const OVERLAY_HOUSE_LIGHTS: u32 = 1 << 10;
pub const OVERLAY_TRANSPARENT: u32 = 1 << 11;
pub const OVERLAY_HOUSEHOLD: u32 = 1 << 12;
pub const OVERLAY_LIBRARY_FILTER: u32 = 1 << 13;

pub const FrameBlock = extern struct {
    abi_version: u32 = ABI_VERSION,
    screen_mode: u32 = 0,
    section: u32 = 0,
    tab: u32 = 0,
    focus_zone: u32 = 0,
    focused_index: u32 = 0,
    drawer_idx: u32 = 0,
    overlay_mask: u32 = 0,
    clock_hour: u32 = 0,
    clock_minute: u32 = 0,
    playback_flags: u32 = 0, // bit0=active, bit1=paused, bit2=osd_visible, bit3=rail_open
    osd_control: u32 = 0,
    grid_count: u32 = 0,
    grid_cols: u32 = 6,
    is_landscape: u32 = 0,
    reduced_motion: u32 = 0,
    ui_dye: u32 = 0,
    focus_dye: u32 = 0,
    focus_neutral: u32 = 1,
    /// Focused row of an open folder card. Here, so moving it leaves the `collection` region alone.
    clip_idx: u32 = 0,

    // Per-region monotonically increasing revisions (bumped only on content hash change)
    region_rev: [REGION_COUNT]u32 = @splat(0),

    // Scroll offsets (virtual 1920x1080 px)
    grid_scroll_y: f32 = 0.0,
    episode_scroll_y: f32 = 0.0,
    settings_scroll_y: f32 = 0.0,
    picker_scroll_y: f32 = 0.0,
    rail_scroll_y: f32 = 0.0,
    wall_scroll_y: f32 = 0.0,
    collection_scroll_y: f32 = 0.0,
    tray_scroll_x: f32 = 0.0,

    // Animated tweens & alphas (0..1)
    drawer_t: f32 = 0.0,
    osd_alpha: f32 = 0.0,
    rail_t: f32 = 0.0,
    backdrop_crossfade: f32 = 1.0,
    up_next_t: f32 = 0.0,
    seg_pill_t: f32 = 0.0,
    post_episode_t: f32 = 0.0,
    picker_alpha: f32 = 0.0,
    pairing_alpha: f32 = 0.0,
    resume_alpha: f32 = 0.0,
    house_veil: f32 = 0.0,
    house_text: f32 = 0.0,
    house_chrome: f32 = 0.0,
    credit_dark: f32 = 0.0,

    // Adaptive palette RGB (0..1): focus[0..3], ambient[3..6], on_focus[6..9]
    palette: [9]f32 = .{
        122.0 / 255.0, 30.0 / 255.0,  46.0 / 255.0,
        28.0 / 255.0,  25.0 / 255.0,  23.0 / 255.0,
        245.0 / 255.0, 239.0 / 255.0, 234.0 / 255.0,
    },

    // Playback timing
    playback_pos: f32 = 0.0,
    playback_dur: f32 = 0.0,
    up_next_countdown: f32 = 0.0,

    // Card animation slots (indexed by item_idx % 64)
    card_scale: [state_mod.MAX_CARD_ANIM]f32 = @splat(1.0),
    card_dim: [state_mod.MAX_CARD_ANIM]f32 = @splat(1.0),
    episode_expand: [state_mod.MAX_EPISODE_ANIM]f32 = @splat(0.0),

    pub fn syncFromState(self: *FrameBlock, s: *const AppState) void {
        self.screen_mode = @backingInt(s.screen_mode);
        self.section = @intCast(@backingInt(s.section));
        self.tab = @intCast(s.activeTopTabIndex());
        self.focus_zone = @backingInt(s.focus_zone);
        self.focused_index = @intCast(s.focused_item_idx);
        self.drawer_idx = @intCast(s.drawer_idx);

        var mask: u32 = 0;
        if (s.drawer.open or s.drawer.progress > 0.001) mask |= OVERLAY_DRAWER;
        if (s.source_picker.open or s.source_picker.overlay_alpha.value > 0.001) mask |= OVERLAY_SOURCE_PICKER;
        if (s.pairing.open or s.pairing.overlay_alpha.value > 0.001) mask |= OVERLAY_PAIRING;
        if (s.resume_prompt.open or s.resume_prompt.overlay_alpha.value > 0.001) mask |= OVERLAY_RESUME;
        if (s.playback.active) mask |= OVERLAY_PLAYBACK;
        if (s.playback_rail.open or s.playback_rail.slide.progress > 0.001) mask |= OVERLAY_PLAYBACK_RAIL;
        if (s.up_next_tween.open or s.up_next_tween.progress > 0.001) mask |= OVERLAY_UP_NEXT;
        if (s.seg_pill_tween.open or s.seg_pill_tween.progress > 0.001) mask |= OVERLAY_SKIP_SEG;
        if (s.episode_tray.open or s.episode_tray.tween.progress > 0.001) mask |= OVERLAY_EPISODE_TRAY;
        if (s.post_episode.active or s.post_episode.tween.progress > 0.001) mask |= OVERLAY_POST_EPISODE;
        if (s.house_veil.on or s.house_veil.level > 0.001) mask |= OVERLAY_HOUSE_LIGHTS;
        if (s.transparentPlayback()) mask |= OVERLAY_TRANSPARENT;
        if (s.household.open()) mask |= OVERLAY_HOUSEHOLD;
        if (s.libraryFiltersOpen()) mask |= OVERLAY_LIBRARY_FILTER;
        self.overlay_mask = mask;

        self.clock_hour = s.clock.hour;
        self.clock_minute = s.clock.minute;

        var pflags: u32 = 0;
        if (s.playback.active) pflags |= 1;
        if (s.playback.paused) pflags |= 2;
        if (s.osd_alpha.value > 0.01) pflags |= 4;
        if (s.playback_rail.open) pflags |= 8;
        self.playback_flags = pflags;
        self.osd_control = @intCast(@backingInt(s.playback.osd_control));

        self.grid_count = @intCast(s.gridCount());
        self.grid_cols = @intCast(s.gridColumns());
        self.is_landscape = if (s.isLandscapeMode()) 1 else 0;
        self.reduced_motion = if (s.reduced_motion) 1 else 0;
        self.ui_dye = @backingInt(s.activeUiDyeId());
        self.focus_dye = @backingInt(s.focus_dye.target_id);
        self.focus_neutral = if (s.focus_neutral) 1 else 0;
        self.clip_idx = @intCast(s.collection.idx);

        self.grid_scroll_y = s.grid_scroll_y.value;
        self.episode_scroll_y = s.episode_scroll_y.value;
        self.settings_scroll_y = s.settings_scroll_y.value;
        self.picker_scroll_y = s.source_picker.scroll_y.value;
        self.rail_scroll_y = s.playback_rail.scroll_y.value;
        self.wall_scroll_y = s.wall.scroll_y.value;
        self.collection_scroll_y = s.collection.scroll_y.value;
        self.tray_scroll_x = s.episode_tray.scroll_x.value;

        self.drawer_t = s.drawer.eased();
        self.osd_alpha = s.osd_alpha.value;
        self.rail_t = s.playback_rail.slide.eased();
        self.backdrop_crossfade = s.backdrop_crossfade.value;
        self.up_next_t = s.up_next_tween.eased();
        self.seg_pill_t = s.seg_pill_tween.eased();
        self.post_episode_t = s.post_episode.tween.eased();
        self.picker_alpha = s.source_picker.overlay_alpha.value;
        self.pairing_alpha = s.pairing.overlay_alpha.value;
        self.resume_alpha = s.resume_prompt.overlay_alpha.value;
        self.house_veil = s.house_veil.level;
        self.house_text = s.house_text.level;
        self.house_chrome = s.house_chrome.level;
        self.credit_dark = s.credit_dark.level;

        self.palette = .{
            s.palette.focus.current.r,   s.palette.focus.current.g,   s.palette.focus.current.b,
            s.palette.ambient.current.r, s.palette.ambient.current.g, s.palette.ambient.current.b,
            18.0 / 255.0,                16.0 / 255.0,                14.0 / 255.0,
        };

        self.playback_pos = s.playback.displayPosSecs(s.seek_step);
        self.playback_dur = s.playback.dur_secs;
        self.up_next_countdown = s.up_next_countdown_secs;

        for (0..state_mod.MAX_CARD_ANIM) |i| {
            self.card_scale[i] = s.card_anims[i].scale.value;
            self.card_dim[i] = s.card_anims[i].luminance.value;
        }
        for (0..state_mod.MAX_EPISODE_ANIM) |i| {
            self.episode_expand[i] = s.episode_expand[i].value;
        }
    }
};
